//! 워처의 폴더 처리 흐름을 가짜 서버로 확인합니다: `incoming/` 에 녹음을 넣고, 워처를 한 번 돌리고,
//! `notes/` 에 생긴 대화록을 봅니다.
#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::FakeServer;
use local_stt_box::watch::{self, Options, RunOptions};
use local_stt_box::{seen, status};
use tempfile::TempDir;

const ONCE: RunOptions = RunOptions { skip_existing: false, once: true };

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    incoming: PathBuf,
    notes: PathBuf,
}

fn put(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
}

impl Fixture {
    fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let incoming = root.join("incoming");
        fs::create_dir(&incoming).unwrap();
        Fixture { incoming, notes: root.join("notes"), root, _tmp: tmp }
    }

    /// 파일이 다 들어왔는지 기다리지 않도록 `settle` 을 0 으로 둡니다.
    fn options(&self, server_url: &str) -> Options {
        Options {
            incoming: self.incoming.clone(),
            notes: self.notes.clone(),
            state_dir: self.root.join("state"),
            server_url: server_url.to_string(),
            settle: Duration::ZERO,
            poll: Duration::from_secs(1),
            timeout: Duration::from_secs(10),
        }
    }

    /// `notes/<folder>/` 의 대화록 이름.
    fn note_names(&self, folder: &str) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.notes.join(folder)) else { return Vec::new() };
        let mut names: Vec<String> = entries.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn note(&self, folder: &str, name: &str) -> String {
        fs::read_to_string(self.notes.join(folder).join(name)).unwrap()
    }
}

/// 폴더 아래 모든 파일의 (크기, 수정 시각, 내용). 워처가 아무것도 건드리지 않았는지 볼 때 씁니다.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (u64, SystemTime, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                dirs.push(entry.path());
            } else {
                found.insert(entry.path(), (meta.len(), meta.modified().unwrap(), fs::read(entry.path()).unwrap()));
            }
        }
    }
    found
}

#[test]
fn a_recording_dropped_into_incoming_becomes_a_note_with_speakers() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let opts = fx.options(&server.url);
    // 이름에 통화 시각이 있고 파일 시각과 하루 넘게 다르면, 대화록은 이름의 시각을 따릅니다.
    put(&fx.incoming.join("통화 녹음 홍길동_250612_170255.m4a"), b"AUDIO-1");
    put(&fx.incoming.join("내폰/Call/통화 김철수_250613_101500.m4a"), b"AUDIO-2");
    put(&fx.incoming.join("내폰/Voice Recorder/음성 250614_090000.m4a"), b"AUDIO-3");
    put(&fx.incoming.join("silent.wav"), b"SILENT");
    put(&fx.incoming.join("broken.mp3"), b"BROKEN");
    put(&fx.incoming.join(".syncthing.new.m4a.tmp"), b"AUDIO-4");
    put(&fx.incoming.join("memo.txt"), b"x");
    let before = snapshot(&fx.incoming);

    watch::run(&opts, &ONCE).unwrap();
    assert_eq!(snapshot(&fx.incoming), before, "incoming 은 읽기만 합니다");

    // 통화: 머리말(YAML)과 화자별 줄.
    let calls = fx.note_names("통화");
    assert_eq!(calls.len(), 3, "{calls:?}");
    let md = fx.note("통화", "2025-06-12 1702 통화 녹음 홍길동_250612_170255.md");
    assert!(
        md.starts_with("---\nsource: 통화 녹음 홍길동_250612_170255.m4a\nkind: call\nrecorded_at: 2025-06-12T17:02:55"),
        "{md}"
    );
    assert!(md.contains("\nduration: 0:00:04\nsha256: "), "{md}");
    assert!(md.contains("\nstatus: done\ncounterpart: 홍길동\nengine: fake-engine/1\nwatcher: "), "{md}");
    assert!(
        md.ends_with(
            "\n---\n\n# 2025-06-12 17:02 통화 녹음 홍길동_250612_170255\n\n[00:00] 화자 1: 여보세요\n\n[00:02] 화자 2: 네 안녕하세요\n"
        ),
        "{md}"
    );
    // incoming 바로 아래 폴더의 이름은 기기 이름으로 머리말에 적힙니다.
    let md = fx.note("통화", "2025-06-13 1015 통화 김철수_250613_101500.md");
    assert!(md.contains("\nstatus: done\ncounterpart: 김철수\ndevice: 내폰\nengine: fake-engine/1\n"), "{md}");
    // 말소리가 없는 녹음은 그렇게 적은 대화록이 됩니다.
    let silent = calls.iter().find(|name| name.ends_with(" silent.md")).expect("말소리 없는 녹음의 대화록");
    let md = fx.note("통화", silent);
    assert!(md.contains("\nstatus: no-speech\n") && md.ends_with("\n\n말소리 없음\n"), "{md}");

    // 음성 녹음 폴더의 파일은 화자 없이 문단으로 적습니다.
    let voices = fx.note_names("음성녹음");
    assert!(voices.len() == 1 && voices[0].ends_with(" 음성 250614_090000.md"), "{voices:?}");
    let md = fx.note("음성녹음", &voices[0]);
    assert!(md.contains("\nkind: voice\n") && md.contains("\ndevice: 내폰\n"), "{md}");
    assert!(md.ends_with("\n\n[00:00] 여보세요 네 안녕하세요\n"), "{md}");

    // 녹음 하나에 요청 한 번. 임시 파일과 녹음이 아닌 파일은 보내지 않습니다.
    assert_eq!(server.paths(), vec!["/v1/audio/transcriptions"; 5]);
    for sent_once in [&b"AUDIO-1"[..], b"AUDIO-2", b"AUDIO-3", b"SILENT", b"BROKEN"] {
        assert_eq!(server.calls_containing(sent_once), 1);
    }
    assert_eq!(server.calls_containing(b"AUDIO-4"), 0);
    // 서버는 녹음의 이름을 받지 않습니다.
    assert_eq!(server.calls_containing("홍길동".as_bytes()), 0);

    // 현황: 서버가 읽지 못한 녹음은 포기한 것으로 이름과 함께 보입니다.
    let (text, clean) = status::report(&opts).unwrap();
    assert!(!clean);
    assert!(text.contains("녹음          5개"), "{text}");
    assert!(text.contains("대화록        4개"), "{text}");
    assert!(text.contains("       3  대화록을 썼습니다\n"), "{text}");
    assert!(text.contains("       1  말소리가 없어"), "{text}");
    assert!(text.contains("       1  포기했습니다\n"), "{text}");
    assert!(text.contains("  - broken.mp3: 서버가 읽지 못하는 파일입니다"), "{text}");
    assert!(text.contains("밀린 녹음이 없습니다."), "{text}");

    // 두 번째 바퀴: 새 일이 없으므로 서버를 부르지 않습니다. 이름만 바뀐 녹음도 다시 보내지 않습니다.
    fs::rename(fx.incoming.join("통화 녹음 홍길동_250612_170255.m4a"), fx.incoming.join("이름 바꿈.m4a")).unwrap();
    watch::run(&opts, &ONCE).unwrap();
    assert_eq!(server.call_count(), 5);
    assert_eq!(fx.note_names("통화"), calls);
}

#[test]
fn once_fails_loudly_when_server_is_down_and_a_server_error_is_tried_again_later() {
    let fx = Fixture::new();
    put(&fx.incoming.join("a.m4a"), b"AUDIO-1");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let opts = fx.options(&format!("http://127.0.0.1:{port}"));
    let err = watch::run(&opts, &ONCE).unwrap_err().to_string();
    assert!(err.contains("준비되지 않았습니다"), "{err}");
    assert!(fx.note_names("통화").is_empty());

    // 서버가 500 을 돌려준 녹음은 포기하지 않고 남겨 둡니다 (1분 뒤부터 다시 해 봅니다).
    let fx = Fixture::new();
    put(&fx.incoming.join("flaky.m4a"), b"FLAKY");
    let server = FakeServer::start();
    let opts = fx.options(&server.url);
    watch::run(&opts, &ONCE).unwrap();
    watch::run(&opts, &ONCE).unwrap();
    assert_eq!(server.calls_containing(b"FLAKY"), 1, "기다리는 동안에는 다시 보내지 않습니다");
    let (text, clean) = status::report(&opts).unwrap();
    assert!(!clean);
    assert!(text.contains("       1  실패해서 다시 해 볼 예정입니다\n"), "{text}");
    assert!(text.contains("밀린 녹음이 1개 있습니다."), "{text}");
}

#[test]
fn skip_existing_marks_without_calling_server() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let opts = fx.options(&server.url);
    put(&fx.incoming.join("old-1.m4a"), b"AUDIO-1");
    put(&fx.incoming.join("내폰/old-2.m4a"), b"AUDIO-2");
    let before = snapshot(&fx.incoming);

    watch::run(&opts, &RunOptions { skip_existing: true, once: true }).unwrap();
    watch::run(&opts, &ONCE).unwrap();
    assert_eq!(server.call_count(), 0);
    assert!(fx.note_names("통화").is_empty());
    assert_eq!(snapshot(&fx.incoming), before);
    let (text, _) = status::report(&opts).unwrap();
    assert!(text.contains("       2  예전 녹음이라 건너뛰었습니다"), "{text}");
    assert!(text.contains("       0  대화록을 썼습니다\n"), "{text}");
    assert!(text.contains("밀린 녹음이 없습니다."), "{text}");

    // 그 뒤에 들어온 녹음만 처리합니다.
    put(&fx.incoming.join("새 통화.m4a"), b"AUDIO-3");
    watch::run(&opts, &ONCE).unwrap();
    assert_eq!(server.call_count(), 1);
    assert_eq!(fx.note_names("통화").len(), 1);
}

#[test]
fn recordings_the_old_watcher_handled_are_not_transcribed_again() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    let opts = fx.options(&server.url);
    put(&fx.incoming.join("a.m4a"), b"AUDIO-A");
    put(&fx.incoming.join("내폰/b.m4a"), b"AUDIO-B");
    put(&fx.incoming.join("changed.m4a"), b"AUDIO-C");
    put(&fx.incoming.join("failed.m4a"), b"AUDIO-D");
    put(&fx.incoming.join("new.m4a"), b"AUDIO-E");
    let mtime_ns = |name: &str| seen::mtime_ns(fs::metadata(fx.incoming.join(name)).unwrap().modified().unwrap());
    // 예전 워처가 남긴 것: notes/ 바로 아래의 대화록과 state/seen.json.
    let old_note = fx.notes.join("a.md");
    put(&old_note, "# a\n\n- 녹음 파일: `a.m4a`\n".as_bytes());
    let seen_json = format!(
        r#"{{"version": 1, "files": {{
            "a.m4a": {{"size": 7, "mtime_ns": {}, "status": "done", "note": "a.md", "at": "2026-12-11T15:30:00"}},
            "내폰/b.m4a": {{"size": 7, "mtime_ns": {}, "status": "no_speech", "at": "2026-12-11T15:31:00"}},
            "changed.m4a": {{"size": 99, "mtime_ns": {}, "status": "done", "note": "changed.md", "at": "2026-12-11T15:32:00"}},
            "failed.m4a": {{"size": 7, "mtime_ns": {}, "status": "failed", "reason": "x", "attempts": 3, "at": "2026-12-11T15:33:00"}},
            "gone.m4a": {{"size": 7, "mtime_ns": 1, "status": "done", "note": "gone.md", "at": "2026-12-11T15:34:00"}}}}}}"#,
        mtime_ns("a.m4a"),
        mtime_ns("내폰/b.m4a"),
        mtime_ns("changed.m4a"),
        mtime_ns("failed.m4a"),
    );
    let seen_path = fx.root.join("state/seen.json");
    put(&seen_path, seen_json.as_bytes());
    let old = snapshot(&fx.notes);

    watch::run(&opts, &ONCE).unwrap();

    // 예전에 끝낸 두 녹음은 보내지 않고, 바뀐 녹음·포기했던 녹음·새 녹음만 보냅니다.
    assert_eq!(server.calls_containing(b"AUDIO-A"), 0);
    assert_eq!(server.calls_containing(b"AUDIO-B"), 0);
    assert_eq!(server.call_count(), 3);
    assert_eq!(fx.note_names("통화").len(), 3);
    // 예전 대화록과 seen.json 은 그대로입니다.
    assert_eq!(snapshot(&fx.notes).get(&old_note), old.get(&old_note));
    assert_eq!(fs::read_to_string(&seen_path).unwrap(), seen_json);
    assert!(fx.root.join("state/seen.json.imported").is_file());
    let (text, clean) = status::report(&opts).unwrap();
    assert!(clean, "{text}");
    assert!(text.contains("       2  예전 녹음이라 건너뛰었습니다"), "{text}");
    assert!(text.contains("       3  대화록을 썼습니다\n"), "{text}");
    assert!(text.contains("대화록        4개"), "예전 대화록도 셉니다: {text}");

    // 옮겨 적는 일은 한 번뿐입니다: 그 뒤에 seen.json 에 적힌 것과 같은 파일이 생겨도 새 녹음으로 봅니다.
    put(&fx.incoming.join("gone.m4a"), b"AUDIO-G");
    let gone = File::options().write(true).open(fx.incoming.join("gone.m4a")).unwrap();
    gone.set_modified(SystemTime::UNIX_EPOCH + Duration::from_nanos(1)).unwrap();
    assert_eq!(mtime_ns("gone.m4a"), 1);
    watch::run(&opts, &ONCE).unwrap();
    assert_eq!(server.calls_containing(b"AUDIO-G"), 1);
}

#[test]
fn a_broken_seen_json_stops_the_watcher_instead_of_transcribing_everything_again() {
    let fx = Fixture::new();
    let server = FakeServer::start();
    put(&fx.incoming.join("a.m4a"), b"AUDIO-A");
    put(&fx.root.join("state/seen.json"), b"[1, 2");
    let err = watch::run(&fx.options(&server.url), &ONCE).unwrap_err().to_string();
    assert!(err.contains("예전 처리 기록 파일을 읽을 수 없습니다"), "{err}");
    assert_eq!(server.call_count(), 0);
}

#[test]
fn refuses_to_start_when_notes_is_inside_incoming_or_the_server_is_not_this_computer() {
    let fx = Fixture::new();
    put(&fx.incoming.join("a.m4a"), b"AUDIO-A");
    let base = fx.options("http://127.0.0.1:9");
    let before = snapshot(&fx.incoming);

    let inside_notes = Options { notes: fx.incoming.join("notes"), ..base.clone() };
    let inside_state = Options { state_dir: fx.incoming.join("state"), ..base.clone() };
    let same_folder = Options { notes: fx.incoming.clone(), ..base.clone() };
    let dotdot = Options { notes: fx.incoming.join("sub/../../incoming/notes"), ..base.clone() };
    for opts in [inside_notes, inside_state, same_folder, dotdot] {
        let err = watch::run(&opts, &ONCE).unwrap_err().to_string();
        assert!(err.contains("읽기만 합니다"), "{err}");
    }
    let link = fx.root.join("link-to-incoming");
    std::os::unix::fs::symlink(&fx.incoming, &link).unwrap();
    let opts = Options { notes: link.join("notes"), ..base.clone() };
    assert!(watch::run(&opts, &ONCE).is_err(), "심볼릭 링크로 돌아 들어가도 거부합니다");

    // 녹음은 이 컴퓨터의 서버에만 보냅니다.
    let remote = Options { server_url: "http://192.0.2.1:9010".into(), ..base.clone() };
    let err = watch::run(&remote, &ONCE).unwrap_err().to_string();
    assert!(err.contains("이 컴퓨터(127.0.0.1 또는 localhost)"), "{err}");
    assert_eq!(snapshot(&fx.incoming), before);
    assert!(!fx.root.join("state").exists() && !fx.notes.exists());

    let missing = Options { incoming: fx.incoming.join("nope"), ..base };
    let err = watch::run(&missing, &ONCE).unwrap_err().to_string();
    assert!(err.contains("폴더가 없습니다"), "{err}");
}
