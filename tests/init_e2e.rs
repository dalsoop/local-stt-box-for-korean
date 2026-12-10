//! `init` 의 흐름을 가짜 `uv` 와 가짜 설치 스크립트로 확인합니다. 아무것도 내려받지 않습니다.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use local_stt_box::init::{run_init, InitEnv, SERVER_UNIT, WATCH_UNIT};
use tempfile::TempDir;

fn script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// 가짜 저장소와 가짜 도구를 만듭니다. 도구가 불릴 때마다 `calls.log` 에 한 줄씩 남습니다.
fn fixture(python_version: &str) -> (TempDir, InitEnv, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root = base.join("my repo");
    let log = base.join("calls.log");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("pyproject.toml"), "").unwrap();

    script(
        &base.join("tools/uv"),
        &format!(
            r#"echo "uv $*" >> "{log}"
case "$1" in
  venv)
    mkdir -p .venv/bin
    printf '#!/bin/sh\necho "Python {python_version}"\n' > .venv/bin/python
    chmod +x .venv/bin/python ;;
  pip)
    printf '#!/bin/sh\n' > .venv/bin/onprem-stt-server
    chmod +x .venv/bin/onprem-stt-server ;;
esac
"#,
            log = log.display()
        ),
    );
    script(
        &root.join("scripts/bootstrap-nemo-diar.sh"),
        &format!(
            r#"echo "bootstrap in $(pwd)" >> "{log}"
mkdir -p bin vendor/nemo-speech
printf '#!/bin/sh\n' > bin/nemo-speech
chmod +x bin/nemo-speech
"#,
            log = log.display()
        ),
    );
    let env = InitEnv {
        root,
        os: "linux".into(),
        arch: "x86_64".into(),
        uv: Some(base.join("tools/uv")),
        missing_tools: vec![],
        exe: base.join("target/release/local-stt-box"),
        unit_dir: base.join("config/systemd/user"),
    };
    (tmp, env, log)
}

fn calls(log: &Path) -> Vec<String> {
    fs::read_to_string(log).unwrap_or_default().lines().map(str::to_string).collect()
}

#[test]
fn init_sets_everything_up_and_second_run_skips_finished_steps() {
    let (_tmp, env, log) = fixture("3.12.4");
    run_init(&env, false).unwrap();

    for dir in ["incoming", "notes", "state"] {
        assert!(env.root.join(dir).is_dir(), "{dir}");
    }
    assert!(env.root.join(".venv/bin/onprem-stt-server").is_file());
    assert!(env.root.join("bin/nemo-speech").is_file());
    assert!(env.root.join("vendor/nemo-speech/.setup-done").is_file());
    assert!(!env.unit_dir.exists(), "--systemd 없이는 서비스 파일을 만들지 않습니다");
    assert_eq!(
        calls(&log),
        [
            "uv venv --python 3.12 .venv".to_string(),
            "uv pip install --python .venv/bin/python -e .".to_string(),
            format!("bootstrap in {}", env.root.display()),
        ]
    );

    // 사용자가 넣어 둔 녹음과 대화록은 다시 실행해도 그대로입니다.
    fs::write(env.root.join("incoming/a.m4a"), b"AUDIO").unwrap();
    fs::write(env.root.join("notes/a.md"), "x").unwrap();
    run_init(&env, true).unwrap();
    assert_eq!(calls(&log).len(), 4, "두 번째에는 pip install 만 다시 합니다");
    assert_eq!(calls(&log)[3], "uv pip install --python .venv/bin/python -e .");
    assert_eq!(fs::read(env.root.join("incoming/a.m4a")).unwrap(), b"AUDIO");
    assert_eq!(fs::read_to_string(env.root.join("notes/a.md")).unwrap(), "x");

    let server = fs::read_to_string(env.unit_dir.join(SERVER_UNIT)).unwrap();
    let watch = fs::read_to_string(env.unit_dir.join(WATCH_UNIT)).unwrap();
    let exe = env.exe.display();
    let root = env.root.display();
    assert!(server.contains(&format!("ExecStart=\"{exe}\" --root \"{root}\" serve\n")), "{server}");
    assert!(watch.contains(&format!("ExecStart=\"{exe}\" --root \"{root}\" watch\n")), "{watch}");
    assert!(watch.contains(&format!("WorkingDirectory={root}\n")));
}

#[test]
fn init_stops_with_a_fix_when_the_machine_cannot_run_it() {
    let (_tmp, env, log) = fixture("3.12.4");

    let mac = InitEnv { os: "macos".into(), arch: "aarch64".into(), ..env.clone() };
    let err = run_init(&mac, false).unwrap_err().to_string();
    assert!(err.contains("Linux x86_64") && err.contains("macos aarch64"), "{err}");

    let no_uv = InitEnv { uv: None, ..env.clone() };
    let err = run_init(&no_uv, false).unwrap_err().to_string();
    assert!(err.contains("astral.sh/uv/install.sh"), "{err}");

    let no_curl = InitEnv { missing_tools: vec!["curl".into()], ..env.clone() };
    let err = run_init(&no_curl, false).unwrap_err().to_string();
    assert!(err.contains("curl"), "{err}");

    assert!(calls(&log).is_empty(), "확인에서 멈추면 아무것도 설치하지 않습니다");
    assert!(!env.root.join("incoming").exists());
}

#[test]
fn init_refuses_an_old_venv_and_reports_a_failed_step() {
    let (_tmp, env, _log) = fixture("3.9.6");
    let err = run_init(&env, false).unwrap_err().to_string();
    assert!(err.contains("Python 3.12 이상으로 .venv 를 만들지 못했습니다"), "{err}");
    // 이제 낡은 .venv 가 남아 있습니다.
    let err = run_init(&env, false).unwrap_err().to_string();
    assert!(err.contains(".venv 폴더를 지우고"), "{err}");

    let (_tmp, env, _log) = fixture("3.13.1");
    fs::write(env.root.join("scripts/bootstrap-nemo-diar.sh"), "#!/bin/sh\nexit 7\n").unwrap();
    let err = run_init(&env, false).unwrap_err().to_string();
    assert!(err.contains("bootstrap-nemo-diar.sh") && err.contains("실패"), "{err}");
    assert!(!env.root.join("vendor/nemo-speech/.setup-done").exists());
}
