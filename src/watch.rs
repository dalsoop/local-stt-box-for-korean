//! 녹음 폴더를 지켜보다가 새 녹음이 들어오면 화자별 대화록(Markdown)을 만듭니다.
//!
//! 녹음 파일 하나마다:
//!   1. `POST /v1/audio/speech/timestamps`  말소리가 없으면 여기서 멈추고 대화록을 쓰지 않습니다.
//!   2. `POST /v1/audio/transcriptions`     받아쓰기 (단어별 시각)
//!      `POST /v1/audio/diarize`            화자 구분
//!   3. 단어마다 가장 많이 겹치는 화자 구간을 찾아 붙이고 `notes/<녹음 이름>.md` 로 씁니다.
//!
//! 들어오는 폴더(`incoming`)의 파일은 읽기만 합니다. 고치거나 지우거나 옮기지 않습니다.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local};
use serde::Deserialize;

use crate::client::{Client, ClientError, Health};
use crate::paths::resolve;
use crate::scan::{scan_incoming, Found};
use crate::state::{Entry, State, Status};
use crate::transcript::{assign_speakers, build_lines, render_markdown, Turn, Word};

/// 서버가 5xx 를 돌려주거나 응답이 없을 때, 같은 파일을 몇 번까지 해 볼지.
const MAX_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone)]
pub struct Config {
    pub incoming: PathBuf,
    pub notes: PathBuf,
    pub state_file: PathBuf,
    pub server_url: String,
    /// 수정된 지 이 시간이 안 된 파일은 복사 중으로 보고 기다립니다.
    pub settle: Duration,
    /// 서버 요청 하나를 기다리는 최대 시간.
    pub timeout: Duration,
}

#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// 이번에 새로 쓴 대화록 수.
    pub written: usize,
    /// 새 녹음이 있지만 서버가 준비되지 않아 기다리는 중인지.
    pub waiting_for_server: bool,
}

#[derive(Deserialize)]
struct Transcript {
    duration: Option<f64>,
    #[serde(default)]
    words: Option<Vec<Word>>,
}

enum ProcessError {
    Client(ClientError),
    /// 녹음 파일이 그 사이 사라졌거나 읽을 수 없음.
    Read(io::Error),
    /// 대화록을 쓰지 못함 (디스크, 권한). 파일 탓이 아니므로 워처를 멈춥니다.
    Write(anyhow::Error),
}

impl From<ClientError> for ProcessError {
    fn from(e: ClientError) -> Self {
        ProcessError::Client(e)
    }
}

fn log(message: &str) {
    println!("[{}] {message}", Local::now().format("%Y-%m-%d %H:%M:%S"));
}

fn now_iso() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// `incoming/` 에 아무것도 쓰지 않도록, 대화록 폴더와 처리 기록이 그 안에 있으면 거부합니다.
pub fn check_layout(cfg: &Config) -> Result<()> {
    if !cfg.incoming.is_dir() {
        bail!("녹음이 들어오는 폴더가 없습니다: {}", cfg.incoming.display());
    }
    let incoming = resolve(&cfg.incoming);
    let state_dir = cfg.state_file.parent().unwrap_or(Path::new("."));
    for (label, other) in [("대화록 폴더", cfg.notes.as_path()), ("처리 기록 파일의 폴더", state_dir)] {
        let other = resolve(other);
        if other.starts_with(&incoming) {
            bail!(
                "{label}({})가 녹음이 들어오는 폴더({}) 안에 있습니다.\n\
                 들어오는 폴더는 읽기만 합니다. 대화록 폴더와 처리 기록은 그 밖에 두세요.",
                other.display(),
                incoming.display()
            );
        }
    }
    Ok(())
}

fn pending(cfg: &Config, state: &State, settle: Duration) -> Vec<Found> {
    scan_incoming(&cfg.incoming, settle, SystemTime::now())
        .into_iter()
        .filter(|f| !state.is_seen(&f.key, f.size, f.mtime_ns))
        .collect()
}

/// 서버를 부르지 않고, 지금 있는 녹음을 모두 '이미 본 것'으로만 적습니다. 적은 개수를 돌려줍니다.
pub fn mark_existing(cfg: &Config) -> Result<usize> {
    let mut state = State::load(&cfg.state_file)?;
    let files = pending(cfg, &state, Duration::ZERO);
    if files.is_empty() {
        return Ok(0);
    }
    for file in &files {
        state.files.insert(
            file.key.clone(),
            Entry {
                size: file.size,
                mtime_ns: file.mtime_ns,
                status: Status::Skipped,
                note: None,
                reason: None,
                attempts: None,
                at: now_iso(),
            },
        );
    }
    state.save(&cfg.state_file)?;
    Ok(files.len())
}

/// 대화록을 임시 파일에 쓴 뒤 이름을 바꿉니다. 반쯤 쓰인 대화록이 폰으로 넘어가지 않게 하려는 것이고,
/// 임시 이름은 Syncthing 이 스스로 무시하는 모양(`.syncthing.*.tmp`)을 씁니다.
fn write_note(notes: &Path, name: &str, markdown: &str) -> Result<()> {
    fs::create_dir_all(notes)
        .with_context(|| format!("대화록 폴더를 만들지 못했습니다: {}", notes.display()))?;
    let tmp = notes.join(format!(".syncthing.{name}.tmp"));
    let target = notes.join(name);
    fs::write(&tmp, markdown)
        .and_then(|()| fs::rename(&tmp, &target))
        .with_context(|| format!("대화록을 쓰지 못했습니다: {}", target.display()))
}

/// 녹음 하나를 처리합니다. `file.path` 는 읽기만 합니다.
fn process_file(
    cfg: &Config,
    client: &Client,
    state: &State,
    file: &Found,
) -> Result<(Status, Option<String>), ProcessError> {
    let data = fs::read(&file.path).map_err(ProcessError::Read)?;
    let suffix = file
        .path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();

    let speech: Vec<serde_json::Value> =
        client.post_audio("/v1/audio/speech/timestamps", &data, &suffix, &[])?;
    if speech.is_empty() {
        return Ok((Status::NoSpeech, None));
    }

    let transcript: Transcript =
        client.post_audio("/v1/audio/transcriptions", &data, &suffix, &[("language", "ko")])?;
    let words = transcript.words.unwrap_or_default();
    if words.is_empty() {
        return Ok((Status::NoText, None));
    }
    let turns: Vec<Turn> = client.post_audio("/v1/audio/diarize", &data, &suffix, &[])?;

    let lines = build_lines(&assign_speakers(&words, &turns));
    let Some(last) = lines.last() else {
        return Ok((Status::NoText, None));
    };

    let filename = file.path.file_name().unwrap_or_default().to_string_lossy();
    let stem = file.path.file_stem().unwrap_or_default().to_string_lossy();
    let recorded_at = fs::metadata(&file.path)
        .and_then(|m| m.modified())
        .map(|t| DateTime::<Local>::from(t).naive_local())
        .map_err(ProcessError::Read)?;
    let duration = transcript.duration.filter(|d| *d > 0.0).unwrap_or(last.end);
    let markdown = render_markdown(&filename, recorded_at, duration, &lines);

    let note = state.pick_note_name(&file.key, &stem);
    write_note(&cfg.notes, &note, &markdown).map_err(ProcessError::Write)?;
    Ok((Status::Done, Some(note)))
}

/// 새 녹음을 한 번 훑어 처리합니다.
pub fn run_once(cfg: &Config) -> Result<Outcome> {
    let client = Client::new(&cfg.server_url, cfg.timeout)?;
    let mut state = State::load(&cfg.state_file)?;
    let files = pending(cfg, &state, cfg.settle);
    let mut outcome = Outcome::default();
    if files.is_empty() {
        return Ok(outcome);
    }
    if client.health() != Health::Ready {
        outcome.waiting_for_server = true;
        return Ok(outcome);
    }

    for file in &files {
        let previous = state.files.get(&file.key);
        let same_file =
            previous.is_some_and(|p| p.size == file.size && p.mtime_ns == file.mtime_ns);
        let attempts =
            previous.filter(|_| same_file).and_then(|p| p.attempts).unwrap_or(0) + 1;
        let mut entry = Entry {
            size: file.size,
            mtime_ns: file.mtime_ns,
            status: Status::Retry,
            note: previous.and_then(|p| p.note.clone()),
            reason: None,
            attempts: None,
            at: String::new(),
        };

        log(&format!("처리 시작: {}", file.key));
        let started = Instant::now();
        match process_file(cfg, &client, &state, file) {
            Ok((status, note)) => {
                entry.status = status;
                match status {
                    Status::Done => {
                        outcome.written += 1;
                        entry.note = note;
                        log(&format!(
                            "대화록을 썼습니다: {} ({}초)",
                            cfg.notes.join(entry.note.as_deref().unwrap_or_default()).display(),
                            started.elapsed().as_secs()
                        ));
                    }
                    Status::NoSpeech => {
                        log(&format!("말소리가 없어 대화록을 쓰지 않았습니다: {}", file.key))
                    }
                    _ => log(&format!("받아쓴 글자가 없어 대화록을 쓰지 않았습니다: {}", file.key)),
                }
            }
            Err(ProcessError::Client(ClientError::Unavailable(why))) => {
                log(&format!("서버에 닿지 않습니다 ({why}). 다음 차례에 다시 시도합니다."));
                outcome.waiting_for_server = true;
                break;
            }
            Err(ProcessError::Client(ClientError::Failed { message, permanent })) => {
                if permanent || attempts >= MAX_ATTEMPTS {
                    entry.status = Status::Failed;
                    log(&format!("실패, 더 시도하지 않습니다: {} — {message}", file.key));
                } else {
                    log(&format!(
                        "실패 ({attempts}/{MAX_ATTEMPTS}), 다음 차례에 다시 시도합니다: {} — {message}",
                        file.key
                    ));
                }
                entry.reason = Some(message);
                entry.attempts = Some(attempts);
            }
            Err(ProcessError::Read(e)) => {
                // 기록하지 않고 다음 차례에 다시 봅니다.
                log(&format!("파일을 읽지 못했습니다: {} — {e}", file.key));
                continue;
            }
            Err(ProcessError::Write(e)) => return Err(e),
        }
        entry.at = now_iso();
        state.files.insert(file.key.clone(), entry);
        state.save(&cfg.state_file)?;
    }
    Ok(outcome)
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    /// 시작할 때 지금 있는 녹음을 처리하지 않고 '이미 본 것'으로만 적습니다.
    pub skip_existing: bool,
    /// 한 번만 훑고 끝냅니다.
    pub once: bool,
    pub poll: Duration,
}

/// `local-stt-box watch` 의 본체.
pub fn run(cfg: &Config, opts: &RunOptions) -> Result<()> {
    check_layout(cfg)?;
    Client::new(&cfg.server_url, cfg.timeout)?;

    if opts.skip_existing {
        let marked = mark_existing(cfg)?;
        log(&format!("지금 있는 녹음 {marked}개를 건너뛰기로 적어 두었습니다."));
        if opts.once {
            return Ok(());
        }
    }
    if opts.once {
        let outcome = run_once(cfg)?;
        if outcome.waiting_for_server {
            bail!(
                "새 녹음이 있지만 서버({})가 준비되지 않았습니다. `local-stt-box serve` 가 떠 있는지 확인하세요.",
                cfg.server_url
            );
        }
        log(&format!("대화록 {}개를 썼습니다.", outcome.written));
        return Ok(());
    }

    log(&format!("지켜보는 폴더: {} (읽기만 합니다)", resolve(&cfg.incoming).display()));
    log(&format!("대화록 폴더: {}", resolve(&cfg.notes).display()));
    log(&format!(
        "서버: {} / {}초마다 확인합니다. 멈추려면 Ctrl+C.",
        cfg.server_url,
        opts.poll.as_secs_f64()
    ));
    let mut was_waiting = false;
    loop {
        let outcome = run_once(cfg)?;
        // 서버를 기다리는 동안 같은 말을 되풀이해 적지 않습니다.
        if outcome.waiting_for_server && !was_waiting {
            log(&format!(
                "새 녹음이 있지만 서버({})가 아직 준비되지 않았습니다. 기다립니다.",
                cfg.server_url
            ));
        }
        was_waiting = outcome.waiting_for_server;
        thread::sleep(opts.poll.max(Duration::from_secs(1)));
    }
}
