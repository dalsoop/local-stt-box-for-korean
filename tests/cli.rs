//! 빌드된 `local-stt-box` 실행 파일을 직접 돌려 봅니다.

mod common;

use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use common::FakeServer;

fn bin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_local-stt-box"));
    for name in ["LOCAL_STT_BOX_ROOT", "STT_SERVER_URL", "STT_INCOMING_DIR", "STT_NOTES_DIR", "STT_POLL_SECS"] {
        command.env_remove(name);
    }
    command
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn old_file(path: &Path, data: &[u8]) {
    fs::write(path, data).unwrap();
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
}

#[test]
fn help_lists_the_subcommands() {
    let output = bin().arg("--help").output().unwrap();
    assert!(output.status.success());
    let help = text(&output);
    for name in ["doctor", "init", "serve", "watch", "status"] {
        assert!(help.contains(name), "{name} 이 도움말에 없습니다:\n{help}");
    }
    let watch_help = text(&bin().args(["watch", "--help"]).output().unwrap());
    for flag in ["--skip-existing", "--once", "--settle-secs", "--poll-secs", "--timeout", "--server-url", "--incoming", "--notes"] {
        assert!(watch_help.contains(flag), "{flag}");
    }
    assert!(watch_help.contains("[default: 10]") && watch_help.contains("[default: 5]"));
    assert!(watch_help.contains("[default: 1800]"));
    // 처리 기록은 늘 <저장소>/state 에 둡니다. 예전의 seen.json 경로 옵션은 없습니다.
    assert!(!watch_help.contains("--state-file"));
}

/// `dir` 아래 `notes/통화/` 의 대화록 내용.
fn call_notes(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir.join("notes/통화")) else { return Vec::new() };
    entries.map(|e| fs::read_to_string(e.unwrap().path()).unwrap()).collect()
}

#[test]
fn watch_once_writes_a_note_using_folders_under_root_and_status_reads_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("incoming")).unwrap();
    old_file(&dir.join("incoming/통화 녹음 홍길동.m4a"), b"AUDIO");
    let server = FakeServer::start();

    let output = bin()
        .current_dir(dir)
        .args(["--root", dir.to_str().unwrap()])
        .args(["watch", "--once", "--settle-secs", "0", "--server-url", &server.url])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("대화록 1개를 썼습니다"), "{}", text(&output));
    let notes = call_notes(dir);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].starts_with("---\nsource: 통화 녹음 홍길동.m4a\nkind: call\n"), "{}", notes[0]);
    assert!(notes[0].contains("[00:02] 화자 2: 네 안녕하세요"), "{}", notes[0]);
    assert!(dir.join("state/index.sqlite").is_file());
    assert!(!dir.join("state/seen.json").exists());
    assert_eq!(server.paths(), ["/v1/audio/transcriptions"]);

    let output = bin()
        .current_dir(dir)
        .args(["--root", dir.to_str().unwrap()])
        .args(["status", "--server-url", &server.url])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let report = text(&output);
    assert!(report.contains("받아쓰기 서버  준비됨"), "{report}");
    assert!(report.contains("       1  대화록을 썼습니다\n"), "{report}");
    assert!(report.contains("밀린 녹음이 없습니다."), "{report}");
}

#[test]
fn watch_skip_existing_once_marks_and_exits_without_a_server() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("incoming")).unwrap();
    old_file(&dir.join("incoming/old.m4a"), b"AUDIO");

    let output = bin()
        .current_dir(dir)
        .args(["--root", dir.to_str().unwrap()])
        .args(["watch", "--skip-existing", "--once", "--server-url", "http://127.0.0.1:9"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    assert!(text(&output).contains("1개를 건너뛰기로"));
    assert!(call_notes(dir).is_empty());

    // 서버가 꺼져 있으므로 1 로 끝나지만, 건너뛴 녹음은 밀린 것으로 세지 않습니다.
    let output = bin()
        .current_dir(dir)
        .args(["--root", dir.to_str().unwrap()])
        .args(["status", "--server-url", "http://127.0.0.1:9"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    let report = text(&output);
    assert!(report.contains("       1  예전 녹음이라 건너뛰었습니다"), "{report}");
    assert!(report.contains("밀린 녹음이 없습니다."), "{report}");
}

#[test]
fn watch_refuses_when_notes_is_inside_incoming() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("incoming")).unwrap();
    let output = bin()
        .current_dir(dir)
        .args(["--root", dir.to_str().unwrap()])
        .args(["watch", "--once", "--notes", "incoming/notes"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output).contains("읽기만 합니다"), "{}", text(&output));
    assert!(!dir.join("incoming/notes").exists());
    assert!(!dir.join("state").exists());
}

#[test]
fn doctor_prints_every_check_and_fails_when_the_server_is_down() {
    let output = bin()
        .args(["doctor", "--server-url", "http://127.0.0.1:9"])
        .output()
        .unwrap();
    let report = text(&output);
    for name in ["운영체제", "NVIDIA 그래픽카드", "uv", "Python 3.12 이상", "Syncthing", "nemo-speech", "/health"] {
        assert!(report.contains(name), "{name} 항목이 없습니다:\n{report}");
    }
    assert_eq!(output.status.code(), Some(1));
    assert!(report.contains("[실패] 받아쓰기 서버 (/health)"));
    assert!(report.contains("고치기: `local-stt-box serve`"));
}

#[test]
fn doctor_passes_the_health_check_against_a_ready_server() {
    let server = FakeServer::start();
    let output = bin().args(["doctor", "--server-url", &server.url]).output().unwrap();
    assert!(text(&output).contains("[통과] 받아쓰기 서버 (/health)"), "{}", text(&output));
}

#[test]
fn init_and_serve_need_the_repository_folder() {
    let tmp = tempfile::tempdir().unwrap();
    for sub in ["init", "serve"] {
        let output = bin().args(["--root", tmp.path().to_str().unwrap(), sub]).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{sub}");
        assert!(text(&output).contains("저장소 폴더가 아닙니다"), "{}", text(&output));
    }
}
