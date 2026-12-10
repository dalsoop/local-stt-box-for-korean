//! 처리 기록 (`state/seen.json`). 어떤 녹음을 이미 처리했는지 경로·크기·수정 시각으로 적어 둡니다.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// 대화록을 썼습니다.
    Done,
    /// 말소리가 없어 대화록을 쓰지 않았습니다.
    NoSpeech,
    /// 받아쓴 글자가 없어 대화록을 쓰지 않았습니다.
    NoText,
    /// 포기했습니다. 이유는 `reason` 에 있습니다.
    Failed,
    /// `--skip-existing` 으로 건너뛰었습니다.
    Skipped,
    /// 실패했지만 다음 차례에 다시 해 봅니다.
    Retry,
}

impl Status {
    /// 다시 처리하지 않는 상태인지.
    pub fn is_final(self) -> bool {
        self != Status::Retry
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub size: u64,
    pub mtime_ns: i64,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u32>,
    #[serde(default)]
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    pub files: BTreeMap<String, Entry>,
}

impl Default for State {
    fn default() -> Self {
        State { version: 1, files: BTreeMap::new() }
    }
}

impl State {
    /// 기록 파일을 읽습니다. 파일이 없으면 빈 기록입니다. 읽을 수 없는 내용이면 오류입니다
    /// (조용히 비우면 모든 녹음을 다시 처리하게 되므로).
    pub fn load(path: &Path) -> Result<State> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(State::default()),
            Err(e) => bail!("처리 기록 파일을 읽지 못했습니다: {} — {e}", path.display()),
        };
        serde_json::from_str(&text).with_context(|| {
            format!(
                "처리 기록 파일을 읽을 수 없습니다: {}\n내용을 확인하거나, 처음부터 다시 처리해도 괜찮다면 이 파일을 지우고 다시 실행하세요.",
                path.display()
            )
        })
    }

    /// 임시 파일에 쓴 뒤 이름을 바꿔, 쓰다 멈춰도 기록이 깨지지 않게 합니다.
    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)
            .with_context(|| format!("폴더를 만들지 못했습니다: {}", dir.display()))?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let text = serde_json::to_string_pretty(self)? + "\n";
        fs::write(&tmp, text)
            .and_then(|()| fs::rename(&tmp, path))
            .with_context(|| format!("처리 기록을 쓰지 못했습니다: {}", path.display()))
    }

    /// 같은 파일(크기·수정 시각이 같음)을 이미 끝까지 처리했는지.
    pub fn is_seen(&self, key: &str, size: u64, mtime_ns: i64) -> bool {
        self.files
            .get(key)
            .is_some_and(|e| e.size == size && e.mtime_ns == mtime_ns && e.status.is_final())
    }

    /// `notes/` 안에서 쓸 파일 이름. 다른 녹음이 같은 이름을 이미 쓰고 있으면 번호를 붙입니다.
    pub fn pick_note_name(&self, key: &str, stem: &str) -> String {
        if let Some(previous) = self.files.get(key).and_then(|e| e.note.clone()) {
            return previous;
        }
        let taken = |name: &str| {
            self.files.iter().any(|(other, e)| other != key && e.note.as_deref() == Some(name))
        };
        let mut name = format!("{stem}.md");
        let mut counter = 2;
        while taken(&name) {
            name = format!("{stem}-{counter}.md");
            counter += 1;
        }
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(status: Status, note: Option<&str>) -> Entry {
        Entry {
            size: 5,
            mtime_ns: 1_700_000_000_000_000_000,
            status,
            note: note.map(str::to_string),
            reason: None,
            attempts: None,
            at: "2026-12-11T15:30:00".into(),
        }
    }

    #[test]
    fn missing_file_is_empty_and_roundtrip_keeps_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state/seen.json");
        assert_eq!(State::load(&path).unwrap(), State::default());

        let mut state = State::default();
        state.files.insert("통화 녹음.m4a".into(), entry(Status::Done, Some("통화 녹음.md")));
        state.files.insert("x.wav".into(), entry(Status::NoSpeech, None));
        state.save(&path).unwrap();
        assert_eq!(State::load(&path).unwrap(), state);
        assert!(!tmp.path().join("state/seen.json.tmp").exists());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"통화 녹음.m4a\""), "한글은 그대로 적습니다");
        assert!(text.contains("\"status\": \"no_speech\""));
    }

    #[test]
    fn reads_the_format_the_old_python_watcher_wrote() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("seen.json");
        fs::write(
            &path,
            r#"{"version": 1, "files": {"a.m4a": {"size": 5, "mtime_ns": 1700000000000000000,
               "status": "retry", "reason": "x", "attempts": 2, "at": "2026-12-11T15:30:00"}}}"#,
        )
        .unwrap();
        let state = State::load(&path).unwrap();
        assert_eq!(state.files["a.m4a"].attempts, Some(2));
        assert!(!state.is_seen("a.m4a", 5, 1_700_000_000_000_000_000), "retry 는 다시 봅니다");
    }

    #[test]
    fn broken_file_is_an_error_not_a_silent_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("seen.json");
        fs::write(&path, "[1, 2").unwrap();
        let err = State::load(&path).unwrap_err().to_string();
        assert!(err.contains("처리 기록 파일을 읽을 수 없습니다"), "{err}");
    }

    #[test]
    fn seen_only_when_size_and_mtime_match() {
        let mut state = State::default();
        state.files.insert("a.m4a".into(), entry(Status::Failed, None));
        assert!(state.is_seen("a.m4a", 5, 1_700_000_000_000_000_000));
        assert!(!state.is_seen("a.m4a", 6, 1_700_000_000_000_000_000));
        assert!(!state.is_seen("a.m4a", 5, 1));
        assert!(!state.is_seen("b.m4a", 5, 1_700_000_000_000_000_000));
    }

    #[test]
    fn note_name_is_reused_for_same_file_and_numbered_on_clash() {
        let mut state = State::default();
        state.files.insert("a.m4a".into(), entry(Status::Done, Some("a.md")));
        state.files.insert("sub/a.wav".into(), entry(Status::Done, Some("a-2.md")));
        assert_eq!(state.pick_note_name("a.m4a", "a"), "a.md");
        assert_eq!(state.pick_note_name("a.mp3", "a"), "a-3.md");
        assert_eq!(state.pick_note_name("b.mp3", "b"), "b.md");
    }
}
