//! `local-stt-box init` — 처음 한 번 하는 설치. 여러 번 실행해도 괜찮고, 이미 된 단계는 건너뜁니다.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use crate::doctor::python_is_new_enough;
use crate::paths::{is_executable, which};

pub const SERVER_UNIT: &str = "local-stt-server.service";
pub const WATCH_UNIT: &str = "local-stt-watch.service";

/// 설치가 기대는 바깥 사정. 테스트에서는 가짜 값을 넣습니다.
#[derive(Debug, Clone)]
pub struct InitEnv {
    /// 저장소 폴더.
    pub root: PathBuf,
    pub os: String,
    pub arch: String,
    pub uv: Option<PathBuf>,
    /// `curl`, `tar`, `sha256sum` 가운데 없는 것.
    pub missing_tools: Vec<String>,
    /// 서비스 파일의 `ExecStart` 에 적을 이 프로그램의 경로.
    pub exe: PathBuf,
    /// systemd 사용자 서비스 파일을 둘 폴더.
    pub unit_dir: PathBuf,
}

impl InitEnv {
    pub fn detect(root: PathBuf) -> Result<InitEnv> {
        let exe = env::current_exe()
            .and_then(|p| p.canonicalize())
            .context("이 프로그램의 경로를 알아내지 못했습니다")?;
        let config = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .context("홈 폴더를 알 수 없습니다 (HOME 환경 변수가 없음)")?;
        Ok(InitEnv {
            root,
            os: env::consts::OS.to_string(),
            arch: env::consts::ARCH.to_string(),
            uv: which("uv"),
            missing_tools: ["curl", "tar", "sha256sum"]
                .into_iter()
                .filter(|tool| which(tool).is_none())
                .map(str::to_string)
                .collect(),
            exe,
            unit_dir: config.join("systemd/user"),
        })
    }
}

fn step(title: &str) {
    println!("\n==> {title}");
}

fn run(command: &mut Command, what: &str) -> Result<()> {
    let status = command.status().with_context(|| format!("{what}: 명령을 실행하지 못했습니다"))?;
    if !status.success() {
        bail!("{what}: 실패했습니다 ({status}). 위의 출력을 확인하고, 고친 뒤 `local-stt-box init` 을 다시 실행하세요.");
    }
    Ok(())
}

pub fn run_init(env: &InitEnv, systemd: bool) -> Result<()> {
    let root = &env.root;

    step("1/5 컴퓨터 확인");
    if env.os != "linux" || env.arch != "x86_64" {
        bail!(
            "받아쓰기 서버는 Linux x86_64 + NVIDIA 그래픽카드에서만 돕니다. (지금: {} {})",
            env.os,
            env.arch
        );
    }
    if !env.missing_tools.is_empty() {
        bail!(
            "필요한 명령이 없습니다: {}. 먼저 설치해 주세요. (Ubuntu: sudo apt install curl tar coreutils)",
            env.missing_tools.join(", ")
        );
    }
    let Some(uv) = &env.uv else {
        bail!(
            "uv 가 없습니다. 아래 명령으로 설치한 뒤, 터미널을 새로 열고 다시 실행해 주세요.\n    curl -LsSf https://astral.sh/uv/install.sh | sh"
        );
    };
    println!("저장소 폴더: {}", root.display());

    step("2/5 폴더 만들기");
    for (dir, what) in [
        ("incoming", "녹음이 들어오는 곳 (읽기만 합니다)"),
        ("notes", "대화록이 나오는 곳"),
        ("state", "어떤 녹음을 이미 처리했는지 적어 두는 곳"),
    ] {
        fs::create_dir_all(root.join(dir))
            .with_context(|| format!("폴더를 만들지 못했습니다: {}", root.join(dir).display()))?;
        println!("{dir}/  {what}");
    }

    step("3/5 파이썬 가상 환경 (.venv, Python 3.12 이상)");
    let python = root.join(".venv/bin/python");
    if python_is_new_enough(&python) {
        println!("이미 있습니다.");
    } else {
        if root.join(".venv").exists() {
            bail!(".venv 가 있지만 Python 3.12 이상이 아닙니다. .venv 폴더를 지우고 다시 실행해 주세요.");
        }
        // 컴퓨터에 Python 3.12 가 없으면 uv 가 받아 옵니다.
        run(Command::new(uv).args(["venv", "--python", "3.12", ".venv"]).current_dir(root), "uv venv")?;
        if !python_is_new_enough(&python) {
            bail!("Python 3.12 이상으로 .venv 를 만들지 못했습니다.");
        }
    }

    step("4/5 받아쓰기 서버 설치 (처음에는 몇 GB 를 받습니다)");
    run(
        Command::new(uv)
            .args(["pip", "install", "--python", ".venv/bin/python", "-e", "."])
            .current_dir(root),
        "uv pip install -e .",
    )?;

    step("5/5 화자 구분 도구와 모델");
    let marker = root.join("vendor/nemo-speech/.setup-done");
    if is_executable(&root.join("bin/nemo-speech")) && marker.is_file() {
        println!("이미 있습니다: ./bin/nemo-speech");
    } else {
        run(
            Command::new(root.join("scripts/bootstrap-nemo-diar.sh")).current_dir(root),
            "scripts/bootstrap-nemo-diar.sh",
        )?;
        fs::write(&marker, "").with_context(|| format!("표시 파일을 쓰지 못했습니다: {}", marker.display()))?;
    }

    if systemd {
        step("systemd 사용자 서비스 파일");
        fs::create_dir_all(&env.unit_dir)
            .with_context(|| format!("폴더를 만들지 못했습니다: {}", env.unit_dir.display()))?;
        for (name, text) in [
            (SERVER_UNIT, server_unit(&env.exe, root)?),
            (WATCH_UNIT, watch_unit(&env.exe, root)?),
        ] {
            let path = env.unit_dir.join(name);
            fs::write(&path, text)
                .with_context(|| format!("서비스 파일을 쓰지 못했습니다: {}", path.display()))?;
            println!("만들었습니다: {}", path.display());
        }
    }

    println!("\n설치가 끝났습니다.");
    if systemd {
        println!(
            "\n서비스로 켜기:\n\n  \
             systemctl --user daemon-reload\n  \
             systemctl --user enable --now {SERVER_UNIT} {WATCH_UNIT}\n  \
             loginctl enable-linger \"$USER\"     # 로그인하지 않아도 켜져 있게\n\n\
             로그 보기: journalctl --user -u {WATCH_UNIT} -f\n\n\
             폰에 예전 녹음이 많다면, 서비스를 켜기 전에 녹음이 incoming/ 으로 다 넘어온 뒤\n\
             `local-stt-box watch --skip-existing --once` 를 한 번 실행하세요. 앞으로 생기는 녹음만 처리합니다."
        );
    } else {
        println!(
            "\n터미널 두 개에서 각각 실행하세요.\n\n  \
             1) 서버     local-stt-box serve\n  \
             2) 워처     local-stt-box watch\n\n\
             컴퓨터를 켜면 저절로 돌게 하려면: local-stt-box init --systemd"
        );
    }
    println!(
        "\n서버는 처음 실행할 때 받아쓰기 모델을 받느라 시간이 걸립니다.\n\
         그 뒤로는 incoming/ 에 녹음을 넣으면 notes/ 에 대화록이 생깁니다.\n\
         갤럭시 폰과 잇는 방법: AGENT_SETUP.md, docs/galaxy-guide.md"
    );
    Ok(())
}

fn unit_text(path: &Path) -> Result<&str> {
    let text = path
        .to_str()
        .with_context(|| format!("경로에 읽을 수 없는 글자가 있습니다: {}", path.display()))?;
    if text.contains(['\n', '\r']) {
        bail!("경로에 줄바꿈이 있어 서비스 파일에 적을 수 없습니다: {text:?}");
    }
    Ok(text)
}

/// `WorkingDirectory=` 에 적을 경로. 이 항목은 따옴표를 풀지 않으므로 그대로 적고,
/// systemd 의 치환 문자 `%` 만 피합니다.
fn unit_dir_value(path: &Path) -> Result<String> {
    Ok(unit_text(path)?.replace('%', "%%"))
}

/// `ExecStart=` 에 적을 낱말. 빈칸이 있어도 한 낱말이 되도록 따옴표로 감쌉니다.
fn unit_exec_word(path: &Path) -> Result<String> {
    // `%` 는 systemd 의 치환 문자, `$` 는 ExecStart 의 변수 문자입니다.
    let escaped = unit_text(path)?
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    Ok(format!("\"{escaped}\""))
}

pub fn server_unit(exe: &Path, root: &Path) -> Result<String> {
    Ok(format!(
        "[Unit]\n\
         Description=Local STT Box for Korean - server\n\
         \n\
         [Service]\n\
         WorkingDirectory={dir}\n\
         ExecStart={exe} --root {root} serve\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        dir = unit_dir_value(root)?,
        exe = unit_exec_word(exe)?,
        root = unit_exec_word(root)?,
    ))
}

pub fn watch_unit(exe: &Path, root: &Path) -> Result<String> {
    Ok(format!(
        "[Unit]\n\
         Description=Local STT Box for Korean - watcher\n\
         After={SERVER_UNIT}\n\
         \n\
         [Service]\n\
         WorkingDirectory={dir}\n\
         ExecStart={exe} --root {root} watch\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        dir = unit_dir_value(root)?,
        exe = unit_exec_word(exe)?,
        root = unit_exec_word(root)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_point_at_this_binary_and_repo() {
        let exe = Path::new("/home/me/box/target/release/local-stt-box");
        let root = Path::new("/home/me/my box");
        let server = server_unit(exe, root).unwrap();
        assert!(server.contains(
            "ExecStart=\"/home/me/box/target/release/local-stt-box\" --root \"/home/me/my box\" serve\n"
        ));
        assert!(server.contains("WorkingDirectory=/home/me/my box\n"));
        assert!(server.contains("WantedBy=default.target"));
        let watch = watch_unit(exe, root).unwrap();
        assert!(watch.contains("After=local-stt-server.service\n"));
        assert!(watch.contains("\" watch\n"));
    }

    #[test]
    fn unit_paths_escape_systemd_specials() {
        assert_eq!(unit_exec_word(Path::new("/a/100%/$x")).unwrap(), "\"/a/100%%/$$x\"");
        assert_eq!(unit_dir_value(Path::new("/a/100%/$x")).unwrap(), "/a/100%%/$x");
        assert!(unit_exec_word(Path::new("/a\nb")).is_err());
    }
}
