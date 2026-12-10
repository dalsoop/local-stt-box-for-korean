//! `local-stt-box doctor` — 이 컴퓨터에서 돌릴 준비가 됐는지 점검하고, 안 된 항목마다 고치는 방법을 알려 줍니다.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::client::{Client, Health};
use crate::paths::{is_executable, which};

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
    /// 실패했을 때 고치는 방법.
    pub hint: Option<String>,
}

fn pass(name: &'static str, detail: impl Into<String>) -> Check {
    Check { name, ok: true, detail: detail.into(), hint: None }
}

fn fail(name: &'static str, detail: impl Into<String>, hint: impl Into<String>) -> Check {
    Check { name, ok: false, detail: detail.into(), hint: Some(hint.into()) }
}

/// 명령을 실행해 표준 출력의 첫 줄을 돌려줍니다. 실행에 실패하면 `None`.
fn first_line(program: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).stdin(Stdio::null()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Some(text.lines().next().unwrap_or_default().trim().to_string())
}

pub fn check_os(os: &str, arch: &str) -> Check {
    if os == "linux" && arch == "x86_64" {
        pass("운영체제", "Linux x86_64")
    } else {
        fail(
            "운영체제",
            format!("{os} {arch}"),
            "받아쓰기 서버는 Linux x86_64 + NVIDIA 그래픽카드에서만 돕니다. 그런 PC에서 실행하세요.",
        )
    }
}

fn check_gpu() -> Check {
    const NAME: &str = "NVIDIA 그래픽카드";
    const HINT: &str = "NVIDIA 드라이버를 설치하고 `nvidia-smi` 가 그래픽카드를 보여 주는지 확인하세요. (Ubuntu: `sudo ubuntu-drivers install` 뒤 재부팅)";
    let Some(smi) = which("nvidia-smi") else {
        return fail(NAME, "nvidia-smi 명령이 없습니다", HINT);
    };
    match first_line(&smi, &["--query-gpu=name,memory.total", "--format=csv,noheader"]) {
        Some(gpu) if !gpu.is_empty() => pass(NAME, gpu),
        _ => fail(NAME, "nvidia-smi 가 그래픽카드를 찾지 못했습니다", HINT),
    }
}

fn check_uv() -> Check {
    match which("uv") {
        Some(uv) => pass("uv", first_line(&uv, &["--version"]).unwrap_or_else(|| uv.display().to_string())),
        None => fail(
            "uv",
            "uv 명령이 없습니다",
            "`curl -LsSf https://astral.sh/uv/install.sh | sh` 로 설치한 뒤 터미널을 새로 여세요.",
        ),
    }
}

fn check_download_tools() -> Check {
    const NAME: &str = "curl, tar, sha256sum";
    let missing: Vec<&str> =
        ["curl", "tar", "sha256sum"].into_iter().filter(|tool| which(tool).is_none()).collect();
    if missing.is_empty() {
        pass(NAME, "있음")
    } else {
        fail(
            NAME,
            format!("없는 명령: {}", missing.join(", ")),
            "화자 구분 도구를 받는 데 필요합니다. (Ubuntu: `sudo apt install curl tar coreutils`)",
        )
    }
}

/// `Python 3.12.4` 같은 글에서 (3, 12) 를 뽑습니다.
pub fn parse_python_version(text: &str) -> Option<(u32, u32)> {
    let version = text.trim().strip_prefix("Python ")?;
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor: String = parts.next()?.chars().take_while(char::is_ascii_digit).collect();
    Some((major, minor.parse().ok()?))
}

fn python_version(python: &Path) -> Option<(u32, u32)> {
    parse_python_version(&first_line(python, &["--version"])?)
}

pub fn python_is_new_enough(python: &Path) -> bool {
    python_version(python).is_some_and(|v| v >= (3, 12))
}

fn check_python(root: Option<&Path>) -> Check {
    const NAME: &str = "Python 3.12 이상";
    let venv = root.map(|r| r.join(".venv/bin/python")).filter(|p| p.exists());
    if let Some(python) = &venv {
        return match python_version(python) {
            Some((major, minor)) if (major, minor) >= (3, 12) => {
                pass(NAME, format!(".venv 의 Python {major}.{minor}"))
            }
            Some((major, minor)) => fail(
                NAME,
                format!(".venv 가 Python {major}.{minor} 입니다"),
                "`.venv` 폴더를 지우고 `local-stt-box init` 을 다시 실행하세요.",
            ),
            None => fail(
                NAME,
                ".venv 의 python 이 실행되지 않습니다",
                "`.venv` 폴더를 지우고 `local-stt-box init` 을 다시 실행하세요.",
            ),
        };
    }
    let system = ["python3.12", "python3"].into_iter().filter_map(which).find_map(|p| {
        python_version(&p).filter(|v| *v >= (3, 12))
    });
    match system {
        Some((major, minor)) => pass(NAME, format!("시스템 Python {major}.{minor} (.venv 는 아직 없음)")),
        None => fail(
            NAME,
            "Python 3.12 이상을 찾지 못했습니다",
            "따로 설치할 필요는 없습니다. uv 가 있으면 `local-stt-box init` 이 받아서 `.venv` 를 만듭니다.",
        ),
    }
}

fn check_syncthing() -> Check {
    match which("syncthing") {
        Some(bin) => pass(
            "Syncthing",
            first_line(&bin, &["--version"]).unwrap_or_else(|| bin.display().to_string()),
        ),
        None => fail(
            "Syncthing",
            "syncthing 명령이 없습니다",
            "`sudo apt install syncthing` 뒤 `systemctl --user enable --now syncthing` (Ubuntu / Debian 기준). 폰과 잇는 데 필요합니다.",
        ),
    }
}

/// 서버가 쓸 `nemo-speech` 를 찾습니다. `NEMO_SPEECH_BIN`, 저장소의 `bin/`, `PATH` 순서.
pub fn find_nemo_speech(root: Option<&Path>) -> Option<PathBuf> {
    let from_env = env::var_os("NEMO_SPEECH_BIN").map(PathBuf::from);
    let from_root = root.map(|r| r.join("bin/nemo-speech"));
    [from_env, from_root].into_iter().flatten().find(|p| is_executable(p)).or_else(|| which("nemo-speech"))
}

fn check_nemo_speech(root: Option<&Path>) -> Check {
    match find_nemo_speech(root) {
        Some(bin) => pass("nemo-speech (화자 구분)", bin.display().to_string()),
        None => fail(
            "nemo-speech (화자 구분)",
            "nemo-speech 실행 파일이 없습니다",
            "`local-stt-box init` 이 받아서 `./bin/nemo-speech` 에 둡니다.",
        ),
    }
}

pub fn check_server(server_url: &str) -> Check {
    let name = "받아쓰기 서버 (/health)";
    let client = match Client::new(server_url, Duration::from_secs(5)) {
        Ok(client) => client,
        Err(e) => return fail(name, e.to_string(), "`--server-url` 값을 확인하세요."),
    };
    match client.health() {
        Health::Ready => pass(name, format!("{server_url} 준비됨")),
        Health::NotReady => fail(
            name,
            format!("{server_url} 는 떴지만 아직 모델을 올리는 중입니다"),
            "잠시 뒤 다시 확인하세요. 처음에는 모델을 받느라 오래 걸립니다.",
        ),
        Health::Unreachable(why) => fail(
            name,
            format!("{server_url} 에 닿지 않습니다 ({why})"),
            "`local-stt-box serve` 로 서버를 켜세요. (서비스로 돌린다면 `systemctl --user start local-stt-server.service`)",
        ),
    }
}

pub fn run_checks(root: Option<&Path>, server_url: &str) -> Vec<Check> {
    vec![
        check_os(env::consts::OS, env::consts::ARCH),
        check_gpu(),
        check_uv(),
        check_download_tools(),
        check_python(root),
        check_syncthing(),
        check_nemo_speech(root),
        check_server(server_url),
    ]
}

pub fn render(checks: &[Check]) -> String {
    let mut out = String::from("local-stt-box doctor — 이 컴퓨터 점검\n\n");
    for check in checks {
        let mark = if check.ok { "[통과]" } else { "[실패]" };
        out.push_str(&format!("{mark} {}: {}\n", check.name, check.detail));
        if let (false, Some(hint)) = (check.ok, &check.hint) {
            out.push_str(&format!("       고치기: {hint}\n"));
        }
    }
    let failed = checks.iter().filter(|c| !c.ok).count();
    out.push('\n');
    if failed == 0 {
        out.push_str(&format!("{}개 항목 모두 통과했습니다.\n", checks.len()));
    } else {
        out.push_str(&format!(
            "{}개 항목 중 {}개 통과, {failed}개 실패. 위의 \"고치기\"를 따라 한 뒤 다시 실행하세요.\n",
            checks.len(),
            checks.len() - failed
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_version_parsing() {
        assert_eq!(parse_python_version("Python 3.12.4\n"), Some((3, 12)));
        assert_eq!(parse_python_version("Python 3.15.0a2"), Some((3, 15)));
        assert_eq!(parse_python_version("Python 3.13rc1"), Some((3, 13)));
        assert_eq!(parse_python_version("Python 2.7.18"), Some((2, 7)));
        assert_eq!(parse_python_version("zsh: command not found"), None);
        assert!((3, 9) < (3, 12) && (4, 0) >= (3, 12));
    }

    #[test]
    fn os_check_only_passes_on_linux_x86_64() {
        assert!(check_os("linux", "x86_64").ok);
        for (os, arch) in [("macos", "aarch64"), ("linux", "aarch64"), ("windows", "x86_64")] {
            let check = check_os(os, arch);
            assert!(!check.ok && check.hint.is_some(), "{os} {arch}");
        }
    }

    #[test]
    fn render_shows_hint_only_for_failures_and_counts() {
        let checks = [pass("uv", "uv 0.9"), fail("Syncthing", "없음", "설치하세요")];
        let text = render(&checks);
        assert!(text.contains("[통과] uv: uv 0.9\n"));
        assert!(text.contains("[실패] Syncthing: 없음\n       고치기: 설치하세요\n"));
        assert!(text.contains("2개 항목 중 1개 통과, 1개 실패"));
        assert!(render(&checks[..1]).contains("1개 항목 모두 통과"));
    }

    #[test]
    fn server_check_reports_unreachable_with_a_fix() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let check = check_server(&format!("http://127.0.0.1:{port}"));
        assert!(!check.ok);
        assert!(check.hint.unwrap().contains("local-stt-box serve"));
    }
}
