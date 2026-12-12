//! `local-stt-box status` — 녹음과 대화록이 어디에 얼마나 쌓였고, 밀린 것이 있는지 보여 줍니다. 읽기만 합니다.
//!
//! 숫자는 워처 라이브러리의 현황 보고(`recording_transcriber::status`)에서 옵니다.

use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use recording_transcriber::{self as watcher, StatusReport};

use crate::client::{Client, Health};
use crate::watch::{library_config, Options};

/// 포기한 녹음을 몇 개까지 이름으로 보여 줄지.
const MAX_LISTED: usize = 5;

fn md_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "md"))
        .filter(|e| e.file_type().is_ok_and(|kind| kind.is_file()))
        .count()
}

/// 대화록 폴더와 그 바로 아래 폴더(`통화/`, `음성녹음/`)의 `.md` 파일 수. 예전 워처가 쓴 대화록도 셉니다.
fn count_notes(notes: &Path) -> usize {
    let Ok(entries) = fs::read_dir(notes) else { return 0 };
    let below: usize = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| md_files(&e.path()))
        .sum();
    md_files(notes) + below
}

fn clock(time: DateTime<Local>) -> String {
    time.format("%Y-%m-%d %H:%M").to_string()
}

/// 라이브러리가 적어 둔 오류 이름을 풀어 씁니다.
fn reason(code: Option<&str>) -> String {
    match code {
        Some("bad_audio") => "서버가 읽지 못하는 파일입니다 (bad_audio)".to_string(),
        Some(code) => code.to_string(),
        None => "이유가 적혀 있지 않습니다".to_string(),
    }
}

pub fn render(opts: &Options, health: &Health, notes: usize, r: &StatusReport) -> String {
    let server = match health {
        Health::Ready => "준비됨".to_string(),
        Health::NotReady => "떴지만 아직 모델을 올리는 중".to_string(),
        Health::Unreachable(_) => "꺼져 있거나 아직 모델을 받는 중 (연결되지 않음)".to_string(),
    };
    let newest = r.newest_modified.map_or("없음".to_string(), |t| clock(t.into()));
    let last = r.last_note_at.map_or("없음".to_string(), clock);
    let mut out = String::from("local-stt-box status — 지금 상태\n\n");
    out += &format!("받아쓰기 서버  {server}  ({})\n", opts.server_url);
    out += &format!("녹음          {}개, 가장 최근 녹음 {newest}  ({})\n", r.files, opts.incoming.display());
    out += &format!("대화록        {notes}개, 마지막 처리 {last}  ({})\n", opts.notes.display());
    // 내용이 같은 녹음은 이름이 달라도 하나로 셉니다. 마지막 줄만 파일 수입니다.
    out += "\n지금까지 처리한 녹음 (내용이 같은 녹음은 하나로 셉니다)\n";
    for (label, count) in [
        ("대화록을 썼습니다", r.done.saturating_sub(r.done_without_note)),
        ("말소리가 없어 '말소리 없음'으로 적었습니다", r.no_speech),
        ("예전 녹음이라 건너뛰었습니다 (--skip-existing, 예전 처리 기록)", r.done_without_note),
        ("포기했습니다", r.error),
        ("실패해서 다시 해 볼 예정입니다", r.retrying),
    ] {
        out += &format!("  {count:>6}  {label}\n");
    }
    out += &format!("\n  {:>6}  아직 처리가 끝나지 않은 녹음 파일 (다시 해 볼 녹음 포함)\n", r.waiting);
    if r.unreadable > 0 {
        out += &format!("  {:>6}  그 가운데 읽지 못한 파일\n", r.unreadable);
    }
    if !r.errors.is_empty() {
        out += "\n포기한 녹음\n";
        for e in r.errors.iter().take(MAX_LISTED) {
            out += &format!("  - {}: {}\n", e.source_name, reason(e.error_code.as_deref()));
        }
        if r.errors.len() > MAX_LISTED {
            out += &format!("  … 그 밖에 {}개\n", r.errors.len() - MAX_LISTED);
        }
    }
    out += "\n";
    out += &match (r.waiting, health) {
        (0, _) => "밀린 녹음이 없습니다.\n".to_string(),
        (n, Health::Ready) => format!("밀린 녹음이 {n}개 있습니다. 워처(`local-stt-box watch`)가 돌고 있는지 확인하세요.\n"),
        (n, _) => format!("밀린 녹음이 {n}개 있습니다. 서버가 준비되면 워처가 처리합니다.\n"),
    };
    out
}

/// 지금 상태를 글로 돌려줍니다. 밀린 녹음이나 포기한 녹음이 없고 서버가 준비됐는지도 함께 알려 줍니다.
pub fn report(opts: &Options) -> Result<(String, bool)> {
    let cfg = library_config(opts)?;
    let report = watcher::status(&cfg).context("녹음 폴더나 처리 기록을 읽지 못했습니다")?;
    let health = Client::new(&opts.server_url, Duration::from_secs(5))?.health();
    let clean = report.waiting + report.error == 0 && health == Health::Ready;
    Ok((render(opts, &health, count_notes(&opts.notes), &report), clean))
}

#[cfg(test)]
mod tests {
    use super::*;
    use recording_transcriber::ErrorRow;

    fn options() -> Options {
        Options {
            incoming: "/box/incoming".into(),
            notes: "/box/notes".into(),
            state_dir: "/box/state".into(),
            server_url: "http://127.0.0.1:9010".into(),
            settle: Duration::ZERO,
            poll: Duration::ZERO,
            timeout: Duration::ZERO,
        }
    }

    fn numbers() -> StatusReport {
        StatusReport {
            index: true,
            done: 0,
            no_speech: 0,
            retrying: 0,
            error: 0,
            errors: Vec::new(),
            mirrors: 1,
            cutoff: false,
            waiting: 0,
            unreadable: 0,
            waiting_oldest_secs: 0,
            done_without_note: 0,
            files: 0,
            newest_modified: None,
            last_note_at: None,
        }
    }

    #[test]
    fn says_plainly_when_nothing_is_waiting_and_when_something_is() {
        let idle = render(&options(), &Health::Ready, 3, &StatusReport { files: 3, done: 3, ..numbers() });
        assert!(idle.contains("밀린 녹음이 없습니다."), "{idle}");
        assert!(idle.contains("대화록        3개, 마지막 처리 없음"), "{idle}");
        assert!(idle.contains("       3  대화록을 썼습니다\n"), "{idle}");

        let behind = StatusReport { files: 4, done: 3, waiting: 1, ..numbers() };
        let text = render(&options(), &Health::Unreachable("refused".into()), 3, &behind);
        assert!(text.contains("밀린 녹음이 1개 있습니다. 서버가 준비되면"), "{text}");
        assert!(text.contains("연결되지 않음"), "{text}");
        let text = render(&options(), &Health::Ready, 3, &behind);
        assert!(text.contains("워처(`local-stt-box watch`)가 돌고 있는지"), "{text}");
    }

    #[test]
    fn skipped_recordings_are_not_counted_as_written_and_given_up_ones_are_named() {
        let errors = (1..=7)
            .map(|n| ErrorRow {
                id: format!("call:{n:012}"),
                source_name: format!("bad{n}.m4a"),
                error_code: Some("bad_audio".to_string()),
            })
            .collect();
        let report = StatusReport { files: 20, done: 12, done_without_note: 10, no_speech: 1, error: 7, errors, ..numbers() };
        let text = render(&options(), &Health::Ready, 2, &report);
        assert!(text.contains("       2  대화록을 썼습니다\n"), "{text}");
        assert!(text.contains("      10  예전 녹음이라 건너뛰었습니다"), "{text}");
        assert!(text.contains("       7  포기했습니다\n"), "{text}");
        assert!(text.contains("  - bad1.m4a: 서버가 읽지 못하는 파일입니다 (bad_audio)\n"), "{text}");
        assert!(text.contains("  - bad5.m4a"), "{text}");
        assert!(!text.contains("bad6.m4a") && text.contains("… 그 밖에 2개"), "{text}");
    }

    #[test]
    fn notes_are_counted_in_the_folder_and_one_level_below() {
        let tmp = tempfile::tempdir().unwrap();
        let notes = tmp.path();
        for name in ["예전 대화록.md", "통화/a.md", "통화/b.md", "음성녹음/c.md", "통화/메모.txt", ".stfolder/x.md", "통화/깊은/d.md"] {
            fs::create_dir_all(notes.join(name).parent().unwrap()).unwrap();
            fs::write(notes.join(name), "").unwrap();
        }
        assert_eq!(count_notes(notes), 4);
        assert_eq!(count_notes(&notes.join("없는 폴더")), 0);
    }
}
