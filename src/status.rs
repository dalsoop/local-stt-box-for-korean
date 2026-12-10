//! `local-stt-box status` — 녹음과 대화록이 어디에 얼마나 쌓였고, 밀린 것이 있는지 보여 줍니다. 읽기만 합니다.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use chrono::{Local, TimeZone};

use crate::client::{Client, Health};
use crate::scan::{scan_incoming, Found};
use crate::state::{State, Status};
use crate::watch::Config;

/// 포기한 녹음을 몇 개까지 이름으로 보여 줄지.
const MAX_LISTED: usize = 5;

/// `incoming/` 의 녹음이 각각 어떻게 됐는지 센 것.
#[derive(Debug, Default, PartialEq)]
pub struct Summary {
    pub recordings: usize,
    pub done: usize,
    pub no_speech: usize,
    pub no_text: usize,
    pub skipped: usize,
    pub failed: usize,
    pub retry: usize,
    /// 아직 한 번도 처리하지 않았거나, 처리한 뒤 파일이 바뀐 녹음.
    pub waiting: usize,
    /// 가장 최근 녹음의 수정 시각.
    pub newest_recording_ns: Option<i64>,
    /// 마지막으로 처리를 끝낸 시각 (기록 파일에 적힌 그대로).
    pub last_processed: Option<String>,
    /// 포기한 녹음의 이름과 이유.
    pub failures: Vec<(String, String)>,
}

pub fn summarize(found: &[Found], state: &State) -> Summary {
    let mut summary = Summary { recordings: found.len(), ..Summary::default() };
    for file in found {
        summary.newest_recording_ns = summary.newest_recording_ns.max(Some(file.mtime_ns));
        let entry = state
            .files
            .get(&file.key)
            .filter(|e| e.size == file.size && e.mtime_ns == file.mtime_ns);
        let Some(entry) = entry else {
            summary.waiting += 1;
            continue;
        };
        match entry.status {
            Status::Done => summary.done += 1,
            Status::NoSpeech => summary.no_speech += 1,
            Status::NoText => summary.no_text += 1,
            Status::Skipped => summary.skipped += 1,
            Status::Retry => summary.retry += 1,
            Status::Failed => {
                summary.failed += 1;
                let reason = entry.reason.clone().unwrap_or_else(|| "이유가 적혀 있지 않습니다".into());
                summary.failures.push((file.key.clone(), reason));
            }
        }
        if entry.status != Status::Skipped && !entry.at.is_empty() {
            summary.last_processed = summary.last_processed.take().max(Some(entry.at.clone()));
        }
    }
    summary
}

fn count_notes(notes: &Path) -> usize {
    let Ok(entries) = fs::read_dir(notes) else { return 0 };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "md"))
        .filter(|e| e.file_type().is_ok_and(|kind| kind.is_file()))
        .count()
}

fn clock_from_ns(ns: i64) -> String {
    Local.timestamp_nanos(ns).format("%Y-%m-%d %H:%M").to_string()
}

/// 기록 파일의 `2026-12-11T03:05:04` 를 `2026-12-11 03:05` 로.
fn clock_from_record(at: &str) -> String {
    at.replace('T', " ").chars().take(16).collect()
}

pub fn render(cfg: &Config, health: &Health, notes: usize, s: &Summary) -> String {
    let server = match health {
        Health::Ready => "준비됨".to_string(),
        Health::NotReady => "떴지만 아직 모델을 올리는 중".to_string(),
        Health::Unreachable(_) => "꺼져 있거나 아직 모델을 받는 중 (연결되지 않음)".to_string(),
    };
    let newest = s.newest_recording_ns.map_or("없음".to_string(), clock_from_ns);
    let last = s.last_processed.as_deref().map_or("없음".to_string(), clock_from_record);
    let mut out = String::from("local-stt-box status — 지금 상태\n\n");
    out += &format!("받아쓰기 서버  {server}  ({})\n", cfg.server_url);
    out += &format!("녹음          {}개, 가장 최근 녹음 {newest}  ({})\n", s.recordings, cfg.incoming.display());
    out += &format!("대화록        {notes}개, 마지막 처리 {last}  ({})\n", cfg.notes.display());
    out += &format!("\n녹음 {}개가 각각 어떻게 됐나\n", s.recordings);
    for (label, count) in [
        ("대화록을 썼습니다", s.done),
        ("말소리가 없어 쓰지 않았습니다", s.no_speech),
        ("받아쓴 글자가 없어 쓰지 않았습니다", s.no_text),
        ("예전 녹음이라 건너뛰었습니다 (--skip-existing)", s.skipped),
        ("포기했습니다", s.failed),
        ("실패해서 다시 해 볼 예정입니다", s.retry),
        ("아직 처리하지 않았습니다", s.waiting),
    ] {
        out += &format!("  {count:>6}  {label}\n");
    }
    if !s.failures.is_empty() {
        out += "\n포기한 녹음\n";
        for (name, reason) in s.failures.iter().take(MAX_LISTED) {
            out += &format!("  - {name}: {reason}\n");
        }
        if s.failures.len() > MAX_LISTED {
            out += &format!("  … 그 밖에 {}개 (전체는 {})\n", s.failures.len() - MAX_LISTED, cfg.state_file.display());
        }
    }
    let backlog = s.waiting + s.retry;
    out += "\n";
    out += &match (backlog, health) {
        (0, _) => "밀린 녹음이 없습니다.\n".to_string(),
        (n, Health::Ready) => format!("밀린 녹음이 {n}개 있습니다. 워처(`local-stt-box watch`)가 돌고 있는지 확인하세요.\n"),
        (n, _) => format!("밀린 녹음이 {n}개 있습니다. 서버가 준비되면 워처가 처리합니다.\n"),
    };
    out
}

/// 지금 상태를 글로 돌려줍니다. 밀린 녹음이나 포기한 녹음이 있는지도 함께 알려 줍니다.
pub fn report(cfg: &Config) -> Result<(String, bool)> {
    let state = State::load(&cfg.state_file)?;
    // 복사 중인 파일도 "들어온 녹음"으로 셉니다.
    let found = scan_incoming(&cfg.incoming, Duration::ZERO, SystemTime::now());
    let summary = summarize(&found, &state);
    let health = Client::new(&cfg.server_url, Duration::from_secs(5))?.health();
    let clean = summary.waiting + summary.retry + summary.failed == 0 && health == Health::Ready;
    Ok((render(cfg, &health, count_notes(&cfg.notes), &summary), clean))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Entry;
    use std::path::PathBuf;

    fn found(key: &str, mtime_ns: i64) -> Found {
        Found { path: PathBuf::from(key), key: key.to_string(), size: 10, mtime_ns }
    }

    fn entry(status: Status, mtime_ns: i64, at: &str) -> Entry {
        Entry { size: 10, mtime_ns, status, note: None, reason: None, attempts: None, at: at.to_string() }
    }

    #[test]
    fn counts_each_outcome_and_what_is_still_waiting() {
        let mut state = State::default();
        state.files.insert("a.m4a".into(), entry(Status::Done, 1, "2026-12-11T03:05:04"));
        state.files.insert("b.m4a".into(), entry(Status::NoSpeech, 2, "2026-12-11T02:00:00"));
        state.files.insert("old.m4a".into(), entry(Status::Skipped, 3, "2026-12-11T09:00:00"));
        let mut failed = entry(Status::Failed, 4, "2026-12-10T10:00:00");
        failed.reason = Some("서버가 읽지 못하는 파일".into());
        state.files.insert("bad.m4a".into(), failed);
        // 처리한 뒤 파일이 바뀌었으면 다시 처리할 녹음입니다.
        state.files.insert("changed.m4a".into(), entry(Status::Done, 5, "2026-12-11T01:00:00"));
        let files = [
            found("a.m4a", 1),
            found("b.m4a", 2),
            found("old.m4a", 3),
            found("bad.m4a", 4),
            found("changed.m4a", 6),
            found("new.m4a", 7),
        ];

        let s = summarize(&files, &state);

        assert_eq!((s.recordings, s.done, s.no_speech, s.skipped, s.failed, s.waiting), (6, 1, 1, 1, 1, 2));
        assert_eq!(s.newest_recording_ns, Some(7));
        // 건너뛴 녹음은 "처리"가 아니므로 마지막 처리 시각에 들어가지 않습니다.
        assert_eq!(s.last_processed.as_deref(), Some("2026-12-11T03:05:04"));
        assert_eq!(s.failures, vec![("bad.m4a".to_string(), "서버가 읽지 못하는 파일".to_string())]);
    }

    #[test]
    fn says_plainly_when_nothing_is_waiting_and_when_something_is() {
        let cfg = Config {
            incoming: "/box/incoming".into(),
            notes: "/box/notes".into(),
            state_file: "/box/state/seen.json".into(),
            server_url: "http://127.0.0.1:9010".into(),
            settle: Duration::ZERO,
            timeout: Duration::ZERO,
        };
        let idle = render(&cfg, &Health::Ready, 3, &Summary { recordings: 3, done: 3, ..Summary::default() });
        assert!(idle.contains("밀린 녹음이 없습니다."), "{idle}");
        assert!(idle.contains("대화록        3개"), "{idle}");

        let behind = Summary { recordings: 4, done: 3, waiting: 1, ..Summary::default() };
        let text = render(&cfg, &Health::Unreachable("refused".into()), 3, &behind);
        assert!(text.contains("밀린 녹음이 1개 있습니다. 서버가 준비되면"), "{text}");
        assert!(text.contains("연결되지 않음"), "{text}");
        assert_eq!(clock_from_record("2026-12-11T03:05:04"), "2026-12-11 03:05");
    }
}
