//! The note contract (spec 5) and the post-decoding segment filter (spec 4.4).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate, SecondsFormat, TimeZone};

use crate::config::Config;
use crate::diarize::Turn;
use crate::stt::{Segment, Word};

pub const NO_SPEECH_BODY: &str = "말소리 없음";

/// Drops segments the model was unsure of or that are not Korean (spec 4.4).
pub fn keep_segments(segments: Vec<Segment>, cfg: &Config) -> Vec<Segment> {
    segments
        .into_iter()
        .filter(|s| {
            let letters = s.text.chars().filter(|c| c.is_alphanumeric()).count();
            let hangul = s.text.chars().filter(|c| is_hangul(*c)).count();
            letters > 0
                && s.avg_logprob.unwrap_or(0.0) >= cfg.min_avg_logprob
                && hangul as f64 >= cfg.min_hangul_ratio * letters as f64
        })
        .collect()
}

fn is_hangul(c: char) -> bool {
    matches!(c, '\u{AC00}'..='\u{D7A3}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}')
}

/// Timestamped paragraphs from the server's segments (spec 5.2).
pub fn paragraphs(segments: &[Segment], cfg: &Config) -> Vec<String> {
    let mut out: Vec<(f64, String)> = Vec::new();
    let mut prev_end = 0.0;
    for s in segments {
        match out.last_mut() {
            Some((start, text))
                if s.start - prev_end < cfg.paragraph_gap_secs
                    && prev_end - *start < cfg.paragraph_max_secs =>
            {
                text.push(' ');
                text.push_str(s.text.trim());
            }
            _ => out.push((s.start, s.text.trim().to_string())),
        }
        prev_end = s.end;
    }
    out.iter().map(|(start, text)| format!("[{}] {}", clock(*start), text)).collect()
}

/// One line per speaker turn (spec 4.5, 5.4). Words of dropped segments are
/// left out; each word goes to the turn that overlaps it most (the nearest one
/// when none overlaps); speakers are numbered in order of first appearance.
///
/// With `owner` (the turn speaker that is the phone's owner) that speaker's
/// lines carry `names.0`; in a call of exactly two speakers the other one
/// carries `names.1`. Everybody else keeps a number.
pub fn speaker_lines(
    words: &[Word],
    kept: &[Segment],
    turns: &[Turn],
    owner: Option<i32>,
    names: (&str, &str),
) -> (Vec<String>, bool) {
    let mut order: Vec<i32> = Vec::new();
    let mut lines: Vec<(f64, usize, String)> = Vec::new();
    for w in words {
        let mid = (w.start + w.end) / 2.0;
        if !kept.iter().any(|s| s.start - 0.01 <= mid && mid <= s.end + 0.01) {
            continue;
        }
        let overlap = |t: &Turn| w.end.min(t.end) - w.start.max(t.start);
        let Some(turn) = turns.iter().max_by(|a, b| overlap(a).total_cmp(&overlap(b))) else {
            return (Vec::new(), false);
        };
        let speaker = order.iter().position(|s| *s == turn.speaker).unwrap_or_else(|| {
            order.push(turn.speaker);
            order.len() - 1
        });
        match lines.last_mut() {
            Some((_, last, text)) if *last == speaker => text.push_str(&w.word),
            _ => lines.push((w.start, speaker, w.word.clone())),
        }
    }
    let owner_at = owner.and_then(|o| order.iter().position(|s| *s == o));
    // Two speakers in the call itself (the separation's turns), not merely two with lines:
    // a third one whose words were all filtered out must not lend its lines the counterpart's name.
    let mut in_call: Vec<i32> = turns.iter().map(|t| t.speaker).collect();
    in_call.sort_unstable();
    in_call.dedup();
    let label = |speaker: usize| match owner_at {
        Some(at) if at == speaker => names.0.to_string(),
        Some(_) if in_call.len() == 2 => names.1.to_string(),
        _ => format!("화자 {}", speaker + 1),
    };
    let text = lines
        .iter()
        .map(|(start, speaker, text)| format!("[{}] {}: {}", clock(*start), label(*speaker), text.trim()))
        .collect();
    // Named only when the owner has a line: a matched speaker without one changes nothing.
    (text, owner_at.is_some())
}

/// `mm:ss`, or `h:mm:ss` from one hour on.
fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// What a recording's file name says about it (README "Where data lives",
/// note header). The name ends in the start time, `_<yymmdd>_<hhmmss>` or
/// `_<yyyymmddhhmmss>` (a name without one says nothing); before it comes the
/// other party, after an optional `통화 녹음 ` or `통화 `: `<who>`, `<number>`
/// or `<who>_<number>`, where a number is 7 to 15 digits with an optional
/// leading `+` (anything else is part of `<who>`).
#[derive(Debug, Default, PartialEq)]
pub struct NameInfo {
    /// The other party as the phone named it (a contact name), if any.
    pub who: Option<String>,
    /// The other party's number, when the name carries one.
    pub number: Option<String>,
    /// The start of the recording, when the name carries it.
    pub started: Option<chrono::NaiveDateTime>,
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_number(s: &str) -> bool {
    let digits = s.strip_prefix('+').unwrap_or(s);
    (7..=15).contains(&digits.len()) && all_digits(digits)
}

pub fn name_info(file_name: &str) -> NameInfo {
    let mut rest = stem(file_name);
    let mut info = NameInfo::default();
    let date = |y: i32, mo: &str, d: &str, h: &str, mi: &str, s: &str| {
        let n = |v: &str| v.parse::<u32>().ok();
        NaiveDate::from_ymd_opt(y, n(mo)?, n(d)?)?.and_hms_opt(n(h)?, n(mi)?, n(s)?)
    };
    // The time is the last part: `_yyyymmddhhmmss` or `_yymmdd_hhmmss`.
    if let Some((head, tail)) = rest.rsplit_once('_') {
        if tail.len() == 14 && all_digits(tail) {
            let year = tail[..4].parse().unwrap_or(0);
            if let Some(t) = date(year, &tail[4..6], &tail[6..8], &tail[8..10], &tail[10..12], &tail[12..14]) {
                info.started = Some(t);
                rest = head;
            }
        } else if tail.len() == 6 && all_digits(tail) {
            if let Some((head2, day)) = head.rsplit_once('_') {
                if day.len() == 6 && all_digits(day) {
                    let year = 2000 + day[..2].parse::<i32>().unwrap_or(0);
                    if let Some(t) = date(year, &day[2..4], &day[4..6], &tail[..2], &tail[2..4], &tail[4..6]) {
                        info.started = Some(t);
                        rest = head2;
                    }
                }
            }
        }
    }
    if info.started.is_none() {
        // A name without a time in it says nothing reliable about the other party.
        return info;
    }
    let rest = rest.strip_prefix("통화 녹음 ").or_else(|| rest.strip_prefix("통화 ")).unwrap_or(rest);
    let rest = rest.trim_matches(|c: char| c == '_' || c.is_whitespace());
    let (who, number) = match rest.rsplit_once('_') {
        Some((who, number)) if is_number(number) => (who.trim_matches(|c: char| c == '_' || c.is_whitespace()), Some(number)),
        _ if is_number(rest) => ("", Some(rest)),
        _ => (rest, None),
    };
    info.who = (!who.is_empty()).then(|| who.to_string());
    info.number = number.map(str::to_string);
    info
}

/// When the recording was made: the file's time, unless the name carries a
/// time more than a day away from it. A file copied from an older phone keeps
/// the copy's time, not the recording's; the phone's own files (name = start,
/// file time = end of the call) keep the file time, as before.
pub fn recorded_at(file_name: &str, file_time: DateTime<Local>) -> DateTime<Local> {
    let named = name_info(file_name).started.and_then(|t| Local.from_local_datetime(&t).earliest());
    match named {
        Some(named) if (named - file_time).num_hours().abs() > 24 => named,
        _ => file_time,
    }
}

pub struct Note<'a> {
    pub source: &'a str,
    pub kind: &'a str,
    pub recorded_at: DateTime<Local>,
    pub duration_secs: Option<f64>,
    pub sha256: &'a str,
    pub status: &'a str,
    /// What transcribed it, as the server names itself (absent from an old server).
    pub engine: Option<&'a str>,
    /// The device folder the recording came from (a recording from a tree).
    pub device: Option<&'a str>,
    /// The owner's voice was found among the speakers, so the lines carry names.
    pub owner_identified: bool,
    pub body: &'a [String],
}

impl Note<'_> {
    pub fn render(&self) -> String {
        let duration = match self.duration_secs {
            Some(d) => {
                let s = d.round() as u64;
                format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
            }
            None => "unknown".to_string(),
        };
        // Facts first (from the phone's file name), then what made the note: a
        // later engine can find the notes of an earlier one by this line.
        let mut extra = String::new();
        if self.kind == "call" {
            let info = name_info(self.source);
            if let Some(who) = &info.who {
                extra.push_str(&format!("counterpart: {}\n", header_value(who)));
            }
            if let Some(number) = &info.number {
                extra.push_str(&format!("counterpart_number: \"{number}\"\n"));
            }
        }
        if let Some(device) = self.device {
            extra.push_str(&format!("device: {}\n", header_value(device)));
        }
        if let Some(engine) = self.engine {
            extra.push_str(&format!("engine: {}\n", header_value(engine)));
        }
        if self.owner_identified {
            extra.push_str("owner_identified: true\n");
        }
        extra.push_str(concat!("watcher: ", env!("CARGO_PKG_VERSION"), "\n"));
        format!(
            "---\nsource: {}\nkind: {}\nrecorded_at: {}\nduration: {}\nsha256: {}\nstatus: {}\n{}---\n\n# {} {}\n\n{}\n",
            header_value(self.source),
            self.kind,
            self.recorded_at.to_rfc3339_opts(SecondsFormat::Secs, false),
            duration,
            self.sha256,
            self.status,
            extra,
            self.recorded_at.format("%Y-%m-%d %H:%M"),
            stem(self.source),
            self.body.join("\n\n"),
        )
    }
}

pub fn stem(file_name: &str) -> &str {
    Path::new(file_name).file_stem().and_then(|s| s.to_str()).unwrap_or(file_name)
}

/// Cuts `s` at a character boundary so that it takes at most `max_bytes`.
pub fn fit(s: &str, max_bytes: usize) -> &str {
    let mut end = s.len().min(max_bytes);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Longest stem in a note name, so that the name stays within 255 bytes with
/// its 16-byte time prefix, `.md` and room for a ` (N)` suffix.
const NOTE_STEM_BYTES: usize = 255 - 16 - 3 - 8;

/// Quotes a header value that holds characters with a meaning in YAML.
fn header_value(s: &str) -> String {
    let special = s.is_empty()
        || s.contains([':', '#', '"', '\'', '\\', '\n'])
        || s.starts_with(|c: char| "-?[]{},&*!|>%@` ".contains(c))
        || s.ends_with(' ');
    if special {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " "))
    } else {
        s.to_string()
    }
}

/// Where a new note of this recording goes inside `dir` (spec 5.1). The caller
/// first looks for a note that already carries the recording's `sha256`
/// (`find_by_sha`) and overwrites that one instead (spec 4.1 step 4).
pub fn note_path(dir: &Path, recorded_at: DateTime<Local>, source: &str) -> PathBuf {
    let safe: String = fit(stem(source), NOTE_STEM_BYTES)
        .chars()
        .map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    let base = format!("{} {}", recorded_at.format("%Y-%m-%d %H%M"), safe);
    let mut path = dir.join(format!("{base}.md"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{base} ({n}).md"));
        n += 1;
    }
    path
}

/// The note in `dir` that carries this `sha256` in its header, if there is one.
/// Only regular files are looked at. A folder that is not there holds no note;
/// any other failure to list the folder is an error, so that a folder that
/// could not be searched is never taken for "no note yet". A single note
/// that cannot be read is passed over: it must not hold up the notes of
/// other recordings (F3).
pub fn find_by_sha(dir: &Path, sha256: &str) -> io::Result<Option<PathBuf>> {
    let wanted = format!("\nsha256: {sha256}\n");
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || path.extension().is_none_or(|e| e != "md") {
            continue;
        }
        let mut head = Vec::new();
        let read = fs::File::open(&path).and_then(|f| f.take(4096).read_to_end(&mut head));
        // Only the header counts (it ends at the second `---` line), never a
        // line of the transcript that happens to look like it.
        let head = String::from_utf8_lossy(&head);
        let header = head
            .trim_start_matches('\u{feff}')
            .strip_prefix("---\n")
            .and_then(|rest| rest.split("\n---\n").next());
        if read.is_ok() && header.is_some_and(|h| format!("\n{h}\n").contains(&wanted)) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> chrono::NaiveDateTime {
        NaiveDate::from_ymd_opt(y, mo, d).unwrap().and_hms_opt(h, mi, s).unwrap()
    }

    #[test]
    fn names_of_the_phones_are_read() {
        let i = name_info("통화 녹음 홍길동_261211_153000.m4a");
        assert_eq!((i.who.as_deref(), i.number.as_deref(), i.started), (Some("홍길동"), None, Some(at(2026, 12, 11, 15, 30, 0))));
        let i = name_info("통화 홍 길동 대리_261210_155543.m4a");
        assert_eq!((i.who.as_deref(), i.number.as_deref()), (Some("홍 길동 대리"), None));
        let i = name_info("통화 01012345678_261125_114433.m4a");
        assert_eq!((i.who.as_deref(), i.number.as_deref()), (None, Some("01012345678")));
        // The older phone: name, number and a 14-digit time; or the number alone.
        let i = name_info("홍길동_01012345678_20250612170255.m4a");
        assert_eq!((i.who.as_deref(), i.number.as_deref(), i.started), (Some("홍길동"), Some("01012345678"), Some(at(2025, 6, 12, 17, 2, 55))));
        let i = name_info("홍길동__01012345678_20250612170255.m4a");
        assert_eq!((i.who.as_deref(), i.number.as_deref()), (Some("홍길동"), Some("01012345678")));
        let i = name_info("01012345678_20250612170255.m4a");
        assert_eq!((i.who.as_deref(), i.number.as_deref()), (None, Some("01012345678")));
        // A voice memo, a name without a time, an impossible date: nothing is claimed.
        assert_eq!(name_info("음성 261202_191324.m4a").who, None);
        assert_eq!(name_info("회의-메모.m4a"), NameInfo::default());
        assert_eq!(name_info("통화 홍길동_261341_990000.m4a"), NameInfo::default());
    }

    #[test]
    fn recorded_at_follows_the_name_only_when_the_file_time_is_a_copy() {
        let named = Local.from_local_datetime(&at(2025, 6, 12, 17, 2, 55)).unwrap();
        let copied = Local.from_local_datetime(&at(2026, 4, 9, 18, 26, 0)).unwrap();
        assert_eq!(recorded_at("홍길동_01012345678_20250612170255.m4a", copied), named);
        // The phone's own file: the name is the start, the file time the end of the call.
        let end = Local.from_local_datetime(&at(2026, 12, 10, 16, 4, 7)).unwrap();
        assert_eq!(recorded_at("통화 홍길동_261210_155543.m4a", end), end);
        assert_eq!(recorded_at("회의-메모.m4a", end), end);
    }

    #[test]
    fn lines_carry_names_only_when_the_owner_is_known() {
        let w = |start: f64, end: f64, word: &str| Word { start, end, word: word.to_string() };
        let words = [w(0.0, 1.0, " 여보세요"), w(2.0, 3.0, " 네"), w(4.0, 5.0, " 그럼")];
        let kept = [Segment { start: 0.0, end: 5.0, text: "x".into(), avg_logprob: None }];
        let t = |start: f64, end: f64, speaker: i32| Turn { start, end, speaker };
        let two = [t(0.0, 1.5, 7), t(1.5, 3.5, 4), t(3.5, 5.0, 7)];
        let names = ("나", "홍길동");
        let (lines, named) = speaker_lines(&words, &kept, &two, Some(4), names);
        assert_eq!(lines, ["[00:00] 홍길동: 여보세요", "[00:02] 나: 네", "[00:04] 홍길동: 그럼"]);
        assert!(named);
        let (lines, named) = speaker_lines(&words, &kept, &two, None, names);
        assert_eq!(lines, ["[00:00] 화자 1: 여보세요", "[00:02] 화자 2: 네", "[00:04] 화자 1: 그럼"]);
        assert!(!named);
        // Three speakers: only the owner is named.
        let three = [t(0.0, 1.5, 7), t(1.5, 3.5, 4), t(3.5, 5.0, 9)];
        assert_eq!(
            speaker_lines(&words, &kept, &three, Some(4), names).0,
            ["[00:00] 화자 1: 여보세요", "[00:02] 나: 네", "[00:04] 화자 3: 그럼"]
        );
        // A third speaker in the call whose words got no line: the other one is still not named.
        let quiet_third = [t(0.0, 1.5, 7), t(1.5, 3.5, 4), t(3.5, 5.0, 7), t(9.0, 9.5, 9)];
        assert_eq!(
            speaker_lines(&words, &kept, &quiet_third, Some(4), names).0,
            ["[00:00] 화자 1: 여보세요", "[00:02] 나: 네", "[00:04] 화자 1: 그럼"]
        );
        // The owner is not among the speakers that got a line: numbers stay, and it is not called identified.
        let (lines, named) = speaker_lines(&words, &kept, &two, Some(99), names);
        assert_eq!(lines[0], "[00:00] 화자 1: 여보세요");
        assert!(!named);
    }

    #[test]
    fn the_header_names_the_other_party_and_what_made_the_note() {
        let when = Local.from_local_datetime(&at(2026, 12, 10, 16, 4, 7)).unwrap();
        let body = vec!["[00:00] 화자 1: 여보세요".to_string()];
        let note = |source: &str, kind: &str, engine: Option<&str>| {
            Note { source, kind, recorded_at: when, duration_secs: Some(5.0), sha256: "abc", status: "done", engine, device: None, owner_identified: false, body: &body }.render()
        };
        let text = note("통화 홍길동_261210_155543.m4a", "call", Some("engine-x/r1"));
        assert!(text.contains("\nstatus: done\ncounterpart: 홍길동\nengine: engine-x/r1\nwatcher: "), "{text}");
        assert!(text.contains("\nsha256: abc\n"));
        let text = note("01012345678_20250612170255.m4a", "call", None);
        assert!(text.contains("\ncounterpart_number: \"01012345678\"\nwatcher: "), "{text}");
        assert!(!text.contains("engine:"));
        assert!(!text.contains("device:"));
        let from_tree = Note { source: "통화 홍길동_261210_155543.m4a", kind: "call", recorded_at: when, duration_secs: None, sha256: "abc", status: "done", engine: Some("e/r1"), device: Some("261204_S25plus"), owner_identified: false, body: &body }.render();
        assert!(from_tree.contains("\ncounterpart: 홍길동\ndevice: 261204_S25plus\nengine: e/r1\n"), "{from_tree}");
        // A voice memo names nobody.
        assert!(!note("음성 261202_191324.m4a", "voice", None).contains("counterpart"));
    }
}
