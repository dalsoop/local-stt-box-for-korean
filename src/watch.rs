//! `local-stt-box watch` — 녹음 폴더를 지켜보다가 새 녹음이 들어오면 화자별 대화록(Markdown)을 만듭니다.
//!
//! 지켜보고, 서버에 보내고, 대화록을 쓰는 일은 `recording-transcriber` 라이브러리가 합니다. 여기서는
//! 이 저장소의 폴더를 그 라이브러리의 설정으로 바꿔 넘깁니다.
//!
//!   - 녹음: `incoming/` 과 그 아래 폴더. 읽기만 합니다. 고치거나 지우거나 옮기지 않습니다.
//!   - 대화록: `notes/통화/`, `notes/음성녹음/`
//!   - 처리 기록: `state/index.sqlite` (녹음 내용의 해시로 적습니다. 이름을 바꾼 녹음을 다시 받아쓰지 않습니다.)
//!
//! 녹음 하나는 `POST /v1/audio/transcriptions` (`speakers=true`) 한 번으로 처리합니다.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::Local;
use recording_transcriber as watcher;
use serde::Serialize;

use crate::client::{Client, Health};
use crate::paths::resolve;
use crate::seen::{self, Seen};

/// 예전 워처의 처리 기록. `state/` 안에 있으면 처음 한 번 색인으로 옮겨 적습니다.
const SEEN_FILE: &str = "seen.json";
/// 옮겨 적었다는 표시. 이 파일이 있으면 `seen.json` 을 다시 읽지 않습니다.
const SEEN_IMPORTED: &str = "seen.json.imported";

/// `watch` 와 `status` 가 함께 쓰는 폴더와 서버 주소.
#[derive(Debug, Clone)]
pub struct Options {
    pub incoming: PathBuf,
    pub notes: PathBuf,
    /// 색인과 임시 파일을 두는 폴더.
    pub state_dir: PathBuf,
    pub server_url: String,
    /// 크기와 수정 시각이 이 시간 동안 그대로인 파일만 다 들어온 것으로 봅니다.
    pub settle: Duration,
    /// 폴더를 다시 훑는 간격.
    pub poll: Duration,
    /// 서버 요청 하나를 기다리는 최대 시간.
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    /// 시작할 때 지금 있는 녹음을 처리하지 않고 '이미 처리한 것'으로만 적습니다.
    pub skip_existing: bool,
    /// 한 번만 훑고 끝냅니다.
    pub once: bool,
}

fn log(message: &str) {
    println!("[{}] {message}", Local::now().format("%Y-%m-%d %H:%M:%S"));
}

/// `incoming/` 에 아무것도 쓰지 않도록, 대화록 폴더와 처리 기록 폴더가 그 안에 있으면 거부합니다.
pub fn check_layout(opts: &Options) -> Result<()> {
    if !opts.incoming.is_dir() {
        bail!("녹음이 들어오는 폴더가 없습니다: {}", opts.incoming.display());
    }
    let incoming = resolve(&opts.incoming);
    for (label, other) in [("대화록 폴더", &opts.notes), ("처리 기록 폴더", &opts.state_dir)] {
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

/// 라이브러리가 읽는 설정 (TOML). 여기에 적지 않은 값은 라이브러리의 기본값입니다.
#[derive(Serialize)]
struct Generated<'a> {
    recording_trees: [&'a str; 1],
    archive_dir: &'a str,
    archive_copies: bool,
    notes_dir: &'a str,
    index_path: &'a str,
    server_url: &'a str,
    model: &'a str,
    hotwords_file: &'a str,
    stable_secs: u64,
    scan_secs: u64,
    request_timeout_secs: u64,
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("경로에 읽을 수 없는 글자가 있습니다: {}", path.display()))
}

/// 초 단위로 올림합니다. 라이브러리는 정수 초만 받습니다.
fn whole_secs(duration: Duration) -> u64 {
    duration.as_secs_f64().ceil() as u64
}

/// 이 저장소의 폴더를 라이브러리의 설정으로 바꿉니다. 아무것도 만들거나 쓰지 않습니다.
///
/// 녹음은 `incoming/` 에 그대로 두므로 따로 복사해 두지 않고(`archive_copies = false`),
/// 시각으로 거르지 않고 모든 녹음을 처리합니다(`baseline_cutoff` 없음).
pub fn library_config(opts: &Options) -> Result<watcher::Config> {
    check_layout(opts)?;
    let incoming = resolve(&opts.incoming);
    let notes = resolve(&opts.notes);
    let state = resolve(&opts.state_dir);
    let (index, archive, hotwords) =
        (state.join("index.sqlite"), state.join("archive"), state.join("hotwords.txt"));
    let generated = Generated {
        recording_trees: [text(&incoming)?],
        archive_dir: text(&archive)?,
        archive_copies: false,
        notes_dir: text(&notes)?,
        index_path: text(&index)?,
        server_url: &opts.server_url,
        // 이 저장소의 서버는 모델 이름을 받지 않습니다. 빈 값은 보낼 수 없어 이름만 채웁니다.
        model: "local-stt-box",
        hotwords_file: text(&hotwords)?,
        stable_secs: whole_secs(opts.settle),
        scan_secs: whole_secs(opts.poll).max(1),
        request_timeout_secs: whole_secs(opts.timeout).max(1),
    };
    let toml = toml::to_string(&generated).context("워처 설정을 만들지 못했습니다")?;
    watcher::Config::parse(&toml).map_err(|e| {
        anyhow::anyhow!(
            "워처를 시작할 수 없습니다: {e:#}\n\
             `--incoming`, `--notes`, `--server-url` 값을 확인하세요. 서버 주소는 이 컴퓨터(127.0.0.1 또는 localhost)여야 하고, \
             대화록 폴더는 처리 기록 폴더({})와 같은 디스크에 있어야 합니다.",
            state.display()
        )
    })
}

/// 예전 워처의 `state/seen.json` 이 있으면 처음 한 번, 거기 적힌 녹음 가운데 지금도 같은 크기·수정 시각으로
/// 남아 있는 것을 색인에 '이미 처리한 것'으로 옮겨 적습니다. 예전 대화록과 `seen.json` 은 건드리지 않습니다.
/// 옮겨 적은 개수를 돌려줍니다. 이미 옮겼거나 `seen.json` 이 없으면 `None` 입니다.
pub fn import_seen(opts: &Options, cfg: &watcher::Config) -> Result<Option<usize>> {
    let marker = opts.state_dir.join(SEEN_IMPORTED);
    if marker.exists() {
        return Ok(None);
    }
    let Some(seen) = Seen::load(&opts.state_dir.join(SEEN_FILE))? else {
        return Ok(None);
    };
    let incoming = resolve(&opts.incoming);
    let marked = watcher::mark_handled(cfg, |path, meta| {
        let Ok(rel) = path.strip_prefix(&incoming) else { return false };
        let key = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        meta.modified().is_ok_and(|modified| seen.handled(&key, meta.len(), seen::mtime_ns(modified)))
    })
    .context("예전 처리 기록을 옮겨 적지 못했습니다")?;
    fs::write(
        &marker,
        format!("seen.json 에 적힌 녹음 {marked}개를 index.sqlite 에 옮겨 적었습니다. 이 파일이 있으면 seen.json 을 다시 읽지 않습니다.\n"),
    )
    .with_context(|| format!("표시 파일을 쓰지 못했습니다: {}", marker.display()))?;
    Ok(Some(marked))
}

/// 한 번만 훑습니다. 파일이 `settle` 동안 그대로인지 보려고 두 번 훑고, 그 사이에 기다립니다.
fn run_once(opts: &Options, cfg: &watcher::Config) -> Result<()> {
    let written = |report: &watcher::StatusReport| report.done - report.done_without_note;
    let before = watcher::status(cfg).context("녹음 폴더나 처리 기록을 읽지 못했습니다")?;
    let mut passes = watcher::Watcher::open(cfg).context("워처를 시작할 수 없습니다")?;
    passes.pass();
    if cfg.stable_secs > 0 {
        thread::sleep(Duration::from_secs(cfg.stable_secs));
        passes.pass();
    }
    let after = watcher::status(cfg).context("녹음 폴더나 처리 기록을 읽지 못했습니다")?;
    log(&format!("대화록 {}개를 썼습니다.", written(&after).saturating_sub(written(&before))));
    if after.waiting > 0 {
        if Client::new(&opts.server_url, Duration::from_secs(5))?.health() != Health::Ready {
            bail!(
                "녹음 {}개를 처리하지 못했고 서버({})가 준비되지 않았습니다. `local-stt-box serve` 가 떠 있는지 확인하세요.",
                after.waiting,
                opts.server_url
            );
        }
        log(&format!(
            "녹음 {}개가 남았습니다 (아직 들어오는 중이거나, 실패해서 다시 해 볼 녹음). `local-stt-box status` 로 확인하세요.",
            after.waiting
        ));
    }
    Ok(())
}

/// `local-stt-box watch` 의 본체.
pub fn run(opts: &Options, run: &RunOptions) -> Result<()> {
    let cfg = library_config(opts)?;

    if let Some(imported) = import_seen(opts, &cfg)? {
        log(&format!(
            "예전 처리 기록(seen.json)의 녹음 {imported}개를 이미 처리한 것으로 옮겨 적었습니다. 다시 받아쓰지 않습니다."
        ));
    }
    if run.skip_existing {
        let marked = watcher::mark_handled(&cfg, |_, _| true).context("지금 있는 녹음을 적어 두지 못했습니다")?;
        log(&format!("지금 있는 녹음 {marked}개를 건너뛰기로 적어 두었습니다."));
        if run.once {
            return Ok(());
        }
    }
    if run.once {
        return run_once(opts, &cfg);
    }

    log(&format!("지켜보는 폴더: {} (읽기만 합니다)", resolve(&opts.incoming).display()));
    log(&format!("대화록 폴더: {}", resolve(&opts.notes).display()));
    log(&format!("서버: {} / {}초마다 확인합니다. 멈추려면 Ctrl+C.", opts.server_url, cfg.scan_secs));
    // 이 아래로는 라이브러리가 한 줄씩 적습니다 (`[attempt]`, `[done]`, `[retrying]` …).
    // 녹음은 이름 대신 종류와 해시 앞 12자로 적습니다.
    match watcher::run(&cfg).context("워처가 멈췄습니다")? {}
}
