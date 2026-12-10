//! 워처의 폴더 처리 흐름을 가짜 서버로 확인합니다.

mod common;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use common::FakeServer;
use local_stt_box::state::{State, Status};
use local_stt_box::watch::{self, Config, Outcome, RunOptions};
use tempfile::TempDir;

struct Fixture {
    _tmp: TempDir,
    incoming: PathBuf,
    notes: PathBuf,
    state_file: PathBuf,
}

fn put(path: &Path, data: &[u8], age: Duration) {
    fs::write(path, data).unwrap();
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - age).unwrap();
}

impl Fixture {
    fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let incoming = root.join("incoming");
        fs::create_dir(&incoming).unwrap();
        for (name, data) in [
            ("통화 녹음 홍길동.m4a", &b"AUDIO"[..]),
            ("silent.wav", b"SILENT"),
            ("broken.mp3", b"BROKEN"),
            (".syncthing.new.m4a.tmp", b"AUDIO"),
            ("memo.txt", b"x"),
        ] {
            put(&incoming.join(name), data, Duration::from_secs(60));
        }
        Fixture {
            incoming,
            notes: root.join("notes"),
            state_file: root.join("state/seen.json"),
            _tmp: tmp,
        }
    }

    fn config(&self, server_url: &str) -> Config {
        Config {
            incoming: self.incoming.clone(),
            notes: self.notes.clone(),
            state_file: self.state_file.clone(),
            server_url: server_url.to_string(),
            settle: Duration::from_secs(10),
            timeout: Duration::from_secs(10),
        }
    }

    fn statuses(&self) -> BTreeMap<String, Status> {
        let state = State::load(&self.state_file).unwrap();
        state.files.into_iter().map(|(key, entry)| (key, entry.status)).collect()
    }

    fn note_names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.notes)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

/// 폴더 안 모든 파일의 (크기, 수정 시각, 내용). 워처가 아무것도 건드리지 않았는지 볼 때 씁니다.
fn snapshot(dir: &Path) -> BTreeMap<String, (u64, SystemTime, Vec<u8>)> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, (meta.len(), meta.modified().unwrap(), fs::read(entry.path()).unwrap()))
        })
        .collect()
}

fn written(outcome: Outcome) -> usize {
    assert!(!outcome.waiting_for_server);
    outcome.written
}

#[test]
fn writes_note_skips_silence_and_never_touches_incoming() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let cfg = fx.config(&server.url);
    let before = snapshot(&fx.incoming);

    assert_eq!(written(watch::run_once(&cfg).unwrap()), 1);
    assert_eq!(snapshot(&fx.incoming), before, "incoming 은 읽기만 합니다");

    assert_eq!(fx.note_names(), ["통화 녹음 홍길동.md"], "임시 파일이 남지 않습니다");
    let md = fs::read_to_string(fx.notes.join("통화 녹음 홍길동.md")).unwrap();
    assert!(md.starts_with("# 통화 녹음 홍길동\n"), "{md}");
    assert!(md.contains("- 녹음 파일: `통화 녹음 홍길동.m4a`"));
    assert!(md.contains("- 길이: 4초"));
    assert!(md.contains("- 화자: 2명"));
    assert!(md.contains("[00:00] 화자 1: 여보세요"));
    assert!(md.contains("[00:02] 화자 2: 네 안녕하세요"));

    assert_eq!(
        fx.statuses(),
        BTreeMap::from([
            ("broken.mp3".to_string(), Status::Failed),
            ("silent.wav".to_string(), Status::NoSpeech),
            ("통화 녹음 홍길동.m4a".to_string(), Status::Done),
        ])
    );
    // 말소리 없는 파일은 말소리 확인 한 번만 부르고 끝, 읽지 못하는 파일도 한 번만.
    assert_eq!(server.calls_containing(b"SILENT"), 1);
    assert_eq!(server.calls_containing(b"BROKEN"), 1);
    // 녹음 하나는 말소리 확인 → 받아쓰기 → 화자 구분 순서로 부릅니다.
    let audio_calls: Vec<String> = server
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, body)| body.windows(5).any(|w| w == b"AUDIO"))
        .map(|(path, _)| path.clone())
        .collect();
    assert_eq!(
        audio_calls,
        ["/v1/audio/speech/timestamps", "/v1/audio/transcriptions", "/v1/audio/diarize"]
    );

    // 두 번째 바퀴: 새 일이 없으므로 서버를 부르지 않습니다.
    let calls = server.call_count();
    assert_eq!(written(watch::run_once(&cfg).unwrap()), 0);
    assert_eq!(server.call_count(), calls);
    assert_eq!(snapshot(&fx.incoming), before);
}

#[test]
fn waits_while_server_is_not_ready_or_down() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let cfg = fx.config(&server.url);

    server.ready.store(false, Ordering::SeqCst);
    let outcome = watch::run_once(&cfg).unwrap();
    assert_eq!(outcome, Outcome { written: 0, waiting_for_server: true });
    assert!(!fx.state_file.exists());
    assert_eq!(server.call_count(), 0);

    drop(server);
    let outcome = watch::run_once(&cfg).unwrap();
    assert_eq!(outcome, Outcome { written: 0, waiting_for_server: true });
    assert!(!fx.state_file.exists(), "서버 탓일 때는 파일을 실패로 적지 않습니다");

    let server = FakeServer::start();
    assert_eq!(written(watch::run_once(&fx.config(&server.url)).unwrap()), 1);
}

#[test]
fn recent_file_waits_and_same_stem_gets_its_own_note() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let mut cfg = fx.config(&server.url);
    fs::write(fx.incoming.join("통화 녹음 홍길동.mp3"), b"AUDIO").unwrap(); // 방금 쓴 파일

    assert_eq!(written(watch::run_once(&cfg).unwrap()), 1);
    assert_eq!(fx.note_names(), ["통화 녹음 홍길동.md"]);

    cfg.settle = Duration::ZERO;
    assert_eq!(written(watch::run_once(&cfg).unwrap()), 1);
    assert_eq!(fx.note_names(), ["통화 녹음 홍길동-2.md", "통화 녹음 홍길동.md"]);
}

#[test]
fn server_errors_are_retried_three_times_then_given_up() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let cfg = fx.config(&server.url);
    put(&fx.incoming.join("flaky.m4a"), b"FLAKY", Duration::from_secs(60));

    watch::run_once(&cfg).unwrap();
    assert_eq!(fx.statuses()["flaky.m4a"], Status::Retry);
    watch::run_once(&cfg).unwrap();
    assert_eq!(fx.statuses()["flaky.m4a"], Status::Retry);
    watch::run_once(&cfg).unwrap();
    assert_eq!(fx.statuses()["flaky.m4a"], Status::Failed);
    let entry = State::load(&fx.state_file).unwrap().files["flaky.m4a"].clone();
    assert_eq!(entry.attempts, Some(3));
    assert!(entry.reason.unwrap().contains("500"));

    watch::run_once(&cfg).unwrap();
    assert_eq!(server.calls_containing(b"FLAKY"), 3, "포기한 뒤에는 다시 부르지 않습니다");
}

#[test]
fn changed_recording_is_processed_again_into_the_same_note() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let cfg = fx.config(&server.url);
    assert_eq!(written(watch::run_once(&cfg).unwrap()), 1);

    put(&fx.incoming.join("통화 녹음 홍길동.m4a"), b"AUDIO-LONGER", Duration::from_secs(30));
    assert_eq!(written(watch::run_once(&cfg).unwrap()), 1);
    assert_eq!(fx.note_names(), ["통화 녹음 홍길동.md"]);
}

#[test]
fn skip_existing_marks_without_calling_server() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let cfg = fx.config(&server.url);
    let before = snapshot(&fx.incoming);

    let opts = RunOptions { skip_existing: true, once: true, poll: Duration::from_secs(5) };
    watch::run(&cfg, &opts).unwrap();
    assert!(fx.statuses().values().all(|s| *s == Status::Skipped));
    assert_eq!(fx.statuses().len(), 3);

    assert_eq!(written(watch::run_once(&cfg).unwrap()), 0);
    assert_eq!(server.call_count(), 0);
    assert!(!fx.notes.exists());
    assert_eq!(snapshot(&fx.incoming), before);

    // 그 뒤에 들어온 녹음만 처리합니다.
    put(&fx.incoming.join("새 통화.m4a"), b"AUDIO", Duration::from_secs(60));
    assert_eq!(written(watch::run_once(&cfg).unwrap()), 1);
    assert_eq!(fx.note_names(), ["새 통화.md"]);
}

#[test]
fn once_fails_loudly_when_server_is_down() {
    let fx = Fixture::new();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = fx.config(&format!("http://127.0.0.1:{port}"));
    let opts = RunOptions { skip_existing: false, once: true, poll: Duration::from_secs(5) };
    let err = watch::run(&cfg, &opts).unwrap_err().to_string();
    assert!(err.contains("준비되지 않았습니다"), "{err}");
}

#[test]
fn refuses_to_start_when_notes_or_state_is_inside_incoming() {
    let fx = Fixture::new();
    let base = fx.config("http://127.0.0.1:9");
    let opts = RunOptions { skip_existing: false, once: true, poll: Duration::from_secs(5) };
    let before = snapshot(&fx.incoming);

    let inside_notes = Config { notes: fx.incoming.join("notes"), ..base.clone() };
    let inside_state = Config { state_file: fx.incoming.join("state/seen.json"), ..base.clone() };
    let same_folder = Config { notes: fx.incoming.clone(), ..base.clone() };
    let dotdot = Config { notes: fx.incoming.join("sub/../../incoming/notes"), ..base.clone() };
    for cfg in [inside_notes, inside_state, same_folder, dotdot] {
        let err = watch::run(&cfg, &opts).unwrap_err().to_string();
        assert!(err.contains("읽기만 합니다"), "{err}");
    }
    #[cfg(unix)]
    {
        let link = fx.incoming.parent().unwrap().join("link-to-incoming");
        std::os::unix::fs::symlink(&fx.incoming, &link).unwrap();
        let cfg = Config { notes: link.join("notes"), ..base.clone() };
        assert!(watch::run(&cfg, &opts).is_err(), "심볼릭 링크로 돌아 들어가도 거부합니다");
    }
    assert_eq!(snapshot(&fx.incoming), before);

    let missing = Config { incoming: fx.incoming.join("nope"), ..base };
    let err = watch::run(&missing, &opts).unwrap_err().to_string();
    assert!(err.contains("폴더가 없습니다"), "{err}");
}
