//! 예전 워처의 처리 기록 (`state/seen.json`) 읽기. 지금 워처는 이 파일에 쓰지 않습니다.
//!
//! 예전 워처는 어떤 녹음을 처리했는지 경로·크기·수정 시각으로 여기에 적었습니다. 지금 워처는 녹음 내용의
//! 해시로 색인(`state/index.sqlite`)에 적습니다. 처음 한 번, 여기 적힌 녹음을 색인에 "이미 처리한 것"으로
//! 옮겨 적어 다시 받아쓰지 않게 합니다 (`watch::import_seen`).

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// 대화록을 썼습니다.
    Done,
    /// 말소리가 없어 대화록을 쓰지 않았습니다.
    NoSpeech,
    /// 받아쓴 글자가 없어 대화록을 쓰지 않았습니다.
    NoText,
    /// 포기했습니다.
    Failed,
    /// `--skip-existing` 으로 건너뛰었습니다.
    Skipped,
    /// 실패했지만 다음 차례에 다시 해 보려던 것.
    Retry,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Entry {
    pub size: u64,
    pub mtime_ns: i64,
    pub status: Status,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Seen {
    /// 열쇠는 `incoming/` 기준 상대 경로이고 `/` 로 이어져 있습니다.
    pub files: BTreeMap<String, Entry>,
}

/// 수정 시각을 예전 워처가 적던 값(1970년부터의 나노초)으로 바꿉니다.
pub fn mtime_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i64,
        Err(e) => -(e.duration().as_nanos() as i64),
    }
}

impl Seen {
    /// 기록 파일을 읽습니다. 파일이 없으면 `None` 입니다. 읽을 수 없는 내용이면 오류입니다
    /// (조용히 넘어가면 모든 녹음을 다시 받아쓰게 되므로).
    pub fn load(path: &Path) -> Result<Option<Seen>> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => bail!("예전 처리 기록 파일을 읽지 못했습니다: {} — {e}", path.display()),
        };
        let seen = serde_json::from_str(&text).with_context(|| {
            format!(
                "예전 처리 기록 파일을 읽을 수 없습니다: {}\n내용을 확인하거나, 예전 녹음을 모두 다시 받아써도 괜찮다면 이 파일을 지우고 다시 실행하세요.",
                path.display()
            )
        })?;
        Ok(Some(seen))
    }

    /// 예전 워처가 끝까지 처리했고(대화록을 썼거나, 말소리·글자가 없었거나, 건너뛴 것) 그 뒤로 바뀌지 않은 파일인지.
    /// 포기했거나 다시 해 보려던 녹음은 아니라고 답합니다. 그런 녹음은 지금 워처가 다시 해 봅니다.
    pub fn handled(&self, key: &str, size: u64, mtime_ns: i64) -> bool {
        self.files.get(key).is_some_and(|e| {
            e.size == size
                && e.mtime_ns == mtime_ns
                && matches!(e.status, Status::Done | Status::NoSpeech | Status::NoText | Status::Skipped)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_old_watcher_wrote_and_ignores_the_fields_it_does_not_need() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("seen.json");
        assert_eq!(Seen::load(&path).unwrap(), None);
        fs::write(
            &path,
            r#"{"version": 1, "files": {
               "통화 녹음.m4a": {"size": 5, "mtime_ns": 1700000000000000000, "status": "done", "note": "통화 녹음.md", "at": "2026-12-11T15:30:00"},
               "sub/b.wav": {"size": 5, "mtime_ns": 1700000000000000000, "status": "no_speech", "at": ""},
               "bad.m4a": {"size": 5, "mtime_ns": 1700000000000000000, "status": "failed", "reason": "x", "attempts": 3, "at": ""},
               "again.m4a": {"size": 5, "mtime_ns": 1700000000000000000, "status": "retry", "reason": "x", "attempts": 2, "at": ""}}}"#,
        )
        .unwrap();
        let seen = Seen::load(&path).unwrap().unwrap();
        let at = 1_700_000_000_000_000_000;
        assert!(seen.handled("통화 녹음.m4a", 5, at));
        assert!(seen.handled("sub/b.wav", 5, at));
        assert!(!seen.handled("통화 녹음.m4a", 6, at), "크기가 바뀐 파일");
        assert!(!seen.handled("통화 녹음.m4a", 5, 1), "수정 시각이 바뀐 파일");
        assert!(!seen.handled("bad.m4a", 5, at), "포기했던 녹음은 다시 해 봅니다");
        assert!(!seen.handled("again.m4a", 5, at));
        assert!(!seen.handled("none.m4a", 5, at));
    }

    #[test]
    fn broken_file_is_an_error_not_a_silent_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("seen.json");
        fs::write(&path, "[1, 2").unwrap();
        let err = Seen::load(&path).unwrap_err().to_string();
        assert!(err.contains("예전 처리 기록 파일을 읽을 수 없습니다"), "{err}");
    }
}
