//! 받아쓴 단어와 화자 구간을 맞춰 대화록(Markdown)으로 만듭니다. 파일이나 네트워크를 건드리지 않습니다.

use std::collections::HashMap;
use std::path::Path;

use chrono::NaiveDateTime;
use serde::Deserialize;

/// 한 줄이 이보다 길어지거나, 말 사이가 이만큼 비면 줄을 바꿉니다.
const LINE_MAX_SECS: f64 = 30.0;
const LINE_GAP_SECS: f64 = 2.0;

/// `/v1/audio/transcriptions` 의 `words` 항목 하나.
#[derive(Debug, Clone, Deserialize)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub word: String,
}

/// `/v1/audio/diarize` 의 화자 구간 하나.
#[derive(Debug, Clone, Deserialize)]
pub struct Turn {
    pub start: f64,
    pub end: f64,
    pub speaker: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LabeledWord {
    pub start: f64,
    pub end: f64,
    pub word: String,
    pub speaker: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub start: f64,
    pub end: f64,
    pub speaker: i64,
    pub words: Vec<String>,
}

/// 단어마다 화자 번호를 붙입니다.
///
/// 단어 구간과 가장 길게 겹치는 화자 구간을 고릅니다. 겹치는 구간이 하나도 없으면
/// 시간상 가장 가까운 구간을 고릅니다. 화자 구간이 아예 없으면 모두 0번 화자로 둡니다.
pub fn assign_speakers(words: &[Word], turns: &[Turn]) -> Vec<LabeledWord> {
    words
        .iter()
        .map(|word| {
            let (mut best_speaker, mut best_overlap) = (0, 0.0);
            let (mut nearest_speaker, mut nearest_gap) = (0, f64::INFINITY);
            for turn in turns {
                let overlap = word.end.min(turn.end) - word.start.max(turn.start);
                if overlap > best_overlap {
                    best_overlap = overlap;
                    best_speaker = turn.speaker;
                }
                let gap = (turn.start - word.end).max(word.start - turn.end).max(0.0);
                if gap < nearest_gap {
                    nearest_gap = gap;
                    nearest_speaker = turn.speaker;
                }
            }
            LabeledWord {
                start: word.start,
                end: word.end,
                word: word.word.trim().to_string(),
                speaker: if best_overlap > 0.0 { best_speaker } else { nearest_speaker },
            }
        })
        .collect()
}

/// 화자가 바뀌거나, 말이 한동안 끊기거나, 한 줄이 너무 길어지면 줄을 나눕니다.
pub fn build_lines(words: &[LabeledWord]) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for word in words.iter().filter(|w| !w.word.is_empty()) {
        match lines.last_mut() {
            Some(last)
                if last.speaker == word.speaker
                    && word.start - last.end <= LINE_GAP_SECS
                    && word.end - last.start <= LINE_MAX_SECS =>
            {
                last.words.push(word.word.clone());
                last.end = word.end;
            }
            _ => lines.push(Line {
                start: word.start,
                end: word.end,
                speaker: word.speaker,
                words: vec![word.word.clone()],
            }),
        }
    }
    lines
}

/// 줄 앞에 붙는 시각. `01:05`, 한 시간이 넘으면 `1:01:40`.
pub fn format_clock(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (hours, minutes, secs) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

/// 녹음 길이. `3분 12초`.
pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let (hours, minutes, secs) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}시간 {minutes}분 {secs}초")
    } else if minutes > 0 {
        format!("{minutes}분 {secs}초")
    } else {
        format!("{secs}초")
    }
}

/// 대화록 Markdown 을 만듭니다. 화자 번호는 처음 말한 순서대로 1번부터 매깁니다.
pub fn render_markdown(
    filename: &str,
    recorded_at: NaiveDateTime,
    duration: f64,
    lines: &[Line],
) -> String {
    let mut numbering: HashMap<i64, usize> = HashMap::new();
    for line in lines {
        let next = numbering.len() + 1;
        numbering.entry(line.speaker).or_insert(next);
    }
    let stem = Path::new(filename)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| filename.to_string());

    let mut out = format!(
        "# {stem}\n\n- 녹음 파일: `{filename}`\n- 녹음 날짜: {}\n- 길이: {}\n- 화자: {}명\n\n---\n\n",
        recorded_at.format("%Y-%m-%d %H:%M"),
        format_duration(duration),
        numbering.len(),
    );
    for line in lines {
        out.push_str(&format!(
            "[{}] 화자 {}: {}\n\n",
            format_clock(line.start),
            numbering[&line.speaker],
            line.words.join(" "),
        ));
    }
    out.truncate(out.trim_end_matches('\n').len());
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn w(start: f64, end: f64, text: &str) -> Word {
        Word { start, end, word: format!(" {text}") }
    }

    fn t(start: f64, end: f64, speaker: i64) -> Turn {
        Turn { start, end, speaker }
    }

    fn speakers(words: &[LabeledWord]) -> Vec<i64> {
        words.iter().map(|w| w.speaker).collect()
    }

    #[test]
    fn picks_turn_with_largest_overlap() {
        let turns = [t(0.0, 2.0, 0), t(2.0, 5.0, 1)];
        // 1.8~2.6: 0번과 0.2초, 1번과 0.6초 겹침 → 1번
        let out = assign_speakers(&[w(0.5, 1.0, "여보세요"), w(1.8, 2.6, "네")], &turns);
        assert_eq!(speakers(&out), [0, 1]);
        assert_eq!(out[0].word, "여보세요");
    }

    #[test]
    fn falls_back_to_nearest_turn_when_nothing_overlaps() {
        let turns = [t(0.0, 1.0, 0), t(5.0, 6.0, 1)];
        let out = assign_speakers(
            &[w(1.2, 1.5, "가"), w(4.4, 4.8, "나"), w(9.0, 9.5, "다")],
            &turns,
        );
        assert_eq!(speakers(&out), [0, 1, 1]);
    }

    #[test]
    fn overlapping_turns_prefer_longer_overlap() {
        let turns = [t(0.0, 10.0, 3), t(4.0, 4.2, 7)];
        let out = assign_speakers(&[w(4.0, 5.0, "말")], &turns);
        assert_eq!(out[0].speaker, 3);
    }

    #[test]
    fn no_turns_puts_everything_on_one_speaker() {
        let out = assign_speakers(&[w(0.0, 1.0, "가"), w(1.0, 2.0, "나")], &[]);
        assert_eq!(speakers(&out), [0, 0]);
    }

    #[test]
    fn lines_split_on_speaker_change_and_long_pause() {
        let labeled = assign_speakers(
            &[
                w(0.0, 0.5, "여보세요"),
                w(0.6, 1.0, "네"),
                w(3.0, 3.5, "안녕하세요"),
                w(10.0, 10.5, "그런데요"),
            ],
            &[t(0.0, 1.1, 0), t(2.9, 11.0, 1)],
        );
        let lines: Vec<(i64, String)> = build_lines(&labeled)
            .into_iter()
            .map(|l| (l.speaker, l.words.join(" ")))
            .collect();
        assert_eq!(
            lines,
            [
                (0, "여보세요 네".to_string()),
                (1, "안녕하세요".to_string()),
                (1, "그런데요".to_string()),
            ]
        );
    }

    #[test]
    fn lines_split_when_one_speaker_talks_too_long_and_skip_blank_words() {
        let words: Vec<Word> = (0..40).map(|i| w(i as f64, i as f64 + 0.9, "말")).collect();
        let mut labeled = assign_speakers(&words, &[t(0.0, 40.0, 0)]);
        labeled.push(LabeledWord { start: 40.0, end: 40.5, word: String::new(), speaker: 0 });
        let lines = build_lines(&labeled);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].words.len() + lines[1].words.len(), 40);
        assert!(lines[0].end - lines[0].start <= LINE_MAX_SECS);
    }

    #[test]
    fn clock_and_duration_formats() {
        assert_eq!(format_clock(4.9), "00:04");
        assert_eq!(format_clock(65.2), "01:05");
        assert_eq!(format_clock(3700.0), "1:01:40");
        assert_eq!(format_clock(-3.0), "00:00");
        assert_eq!(format_duration(7.4), "7초");
        assert_eq!(format_duration(192.0), "3분 12초");
        assert_eq!(format_duration(3701.0), "1시간 1분 41초");
    }

    #[test]
    fn markdown_numbers_speakers_by_first_appearance() {
        let line = |start: f64, speaker: i64, words: &[&str]| Line {
            start,
            end: start + 1.0,
            speaker,
            words: words.iter().map(|s| s.to_string()).collect(),
        };
        let lines = [
            line(4.0, 5, &["여보세요"]),
            line(65.2, 2, &["네", "말씀하세요"]),
            line(3700.0, 5, &["끊을게요"]),
        ];
        let at = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap().and_hms_opt(15, 30, 0).unwrap();
        let md = render_markdown("통화 녹음 홍길동_261211.m4a", at, 3701.0, &lines);
        assert!(md.starts_with("# 통화 녹음 홍길동_261211\n"));
        assert!(md.contains("- 녹음 파일: `통화 녹음 홍길동_261211.m4a`"));
        assert!(md.contains("- 녹음 날짜: 2026-12-11 15:30"));
        assert!(md.contains("- 길이: 1시간 1분 41초"));
        assert!(md.contains("- 화자: 2명"));
        assert!(md.contains("[00:04] 화자 1: 여보세요"));
        assert!(md.contains("[01:05] 화자 2: 네 말씀하세요"));
        assert!(md.contains("[1:01:40] 화자 1: 끊을게요"));
        assert!(md.ends_with("끊을게요\n") && !md.ends_with("\n\n"));
    }
}
