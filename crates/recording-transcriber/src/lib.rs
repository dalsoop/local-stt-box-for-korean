//! recording-transcriber: watches the read-only mirrors of the phones'
//! recording folders (one or more per kind) and turns each new recording
//! into a Korean text note.
//! It never writes inside a mirror; all state lives in the index.
//!
//! This is the library behind the `recording-transcriber` binary: load a
//! `Config`, then `run`, `process`, `status` or (with the cargo feature
//! `owner-voice`) `enroll`.

mod config;
#[cfg(feature = "owner-voice")]
mod decode;
mod diarize;
mod index;
mod note;
#[cfg(feature = "owner-voice")]
mod owner;
mod stt;

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, Local};
use sha2::{Digest, Sha256};

pub use config::Config;
use config::{Kind, Source};
use index::{Entry, Index};
use stt::{Failure, Stt};

/// Extensions of accepted recordings (spec 6.3).
const EXTENSIONS: [&str; 11] =
    ["m4a", "mp3", "wav", "flac", "amr", "3gp", "3gpp", "aac", "ogg", "opus", "mp4"];

struct App<'a> {
    cfg: &'a Config,
    index: Index,
    stt: Stt<'a>,
}

/// One stable mirror file, identified by its content hash.
struct Recording<'a> {
    kind: Kind,
    path: &'a Path,
    name: &'a str,
    bytes: u64,
    recorded_at: DateTime<Local>,
    sha256: String,
    /// The device folder it was found in, for a recording from a tree.
    device: Option<&'a str>,
}

impl Recording<'_> {
    /// How logs name a recording: kind and short hash, never its name (spec 6.4).
    fn id(&self) -> String {
        format!("kind={} id={}", self.kind.as_str(), &self.sha256[..12])
    }
}

/// What a successful attempt produced.
struct Handled {
    status: &'static str,
    duration_secs: Option<f64>,
    note_path: String,
    archive_path: String,
}

fn open<'a>(cfg: &'a Config) -> Result<App<'a>> {
    let app = App { cfg, index: Index::open(&cfg.index_path)?, stt: Stt::new(cfg)? };
    // A note is written next to the index and then renamed into place, so it
    // never appears half-written in the folder that is synced to the phone.
    let tmp = tmp_dir(cfg);
    fs::create_dir_all(&tmp).context("creating the folder for notes being written")?;
    fs::create_dir_all(&cfg.notes_dir).context("creating the notes folder")?;
    if fs::metadata(&tmp)?.dev() != fs::metadata(&cfg.notes_dir)?.dev() {
        bail!("notes_dir and the folder of index_path must be on the same filesystem");
    }
    Ok(app)
}

fn tmp_dir(cfg: &Config) -> PathBuf {
    cfg.state_dir().join("tmp")
}

// ---------------------------------------------------------------- automatic path

/// What the watcher remembers about a mirror file between passes.
#[derive(Clone, Copy)]
struct Tracked {
    bytes: u64,
    modified: SystemTime,
    unchanged_since: Instant,
    seen: Instant,
    /// Nothing more to do for this file as it is now.
    settled: bool,
    /// Passes that could not even record a result (unreadable file, index failure).
    failures: u32,
    not_before: Instant,
}

/// The automatic path: what is remembered about the mirror files between
/// passes, and the open index.
pub struct Watcher<'a> {
    app: App<'a>,
    cutoff: SystemTime,
    tracked: HashMap<PathBuf, Tracked>,
    /// Mirror entries whose first sight is known to be in the index.
    noted: HashSet<(Kind, String)>,
}

impl<'a> Watcher<'a> {
    pub fn open(cfg: &'a Config) -> Result<Watcher<'a>> {
        let app = open(cfg)?;
        // Without a cutoff every recording is handled: what was handled is known by content.
        let cutoff: SystemTime = cfg.baseline_cutoff.map_or(SystemTime::UNIX_EPOCH, Into::into);
        Ok(Watcher { app, cutoff, tracked: HashMap::new(), noted: HashSet::new() })
    }

    /// One pass over every mirror of every kind. A file is handled once it
    /// has been seen unchanged for `stable_secs`, so the pass that first
    /// sees a file only starts its window (unless `stable_secs` is 0).
    pub fn pass(&mut self) {
        let pass = Instant::now();
        for kind in Kind::ALL {
            scan(&self.app, kind, self.cutoff, &mut self.tracked, &mut self.noted);
        }
        // Forget files that are no longer in a mirror.
        self.tracked.retain(|_, t| t.seen >= pass);
    }
}

/// Runs until the process is stopped: a pass every `scan_secs`.
pub fn run(cfg: &Config) -> Result<std::convert::Infallible> {
    let mut watcher = Watcher::open(cfg)?;
    match cfg.baseline_cutoff {
        Some(cutoff) => println!("[start] baseline cutoff {cutoff}, server {}", cfg.server_url),
        None => println!("[start] no baseline cutoff (every recording), server {}", cfg.server_url),
    }
    loop {
        watcher.pass();
        std::thread::sleep(Duration::from_secs(cfg.scan_secs));
    }
}

/// One pass over every mirror of a kind: the stable, unsettled files of all
/// of them are handled together, oldest first. A mirror that cannot be
/// listed is logged (by its number, never its content) and does not stop
/// the others.
fn scan(
    app: &App,
    kind: Kind,
    cutoff: SystemTime,
    tracked: &mut HashMap<PathBuf, Tracked>,
    noted: &mut HashSet<(Kind, String)>,
) {
    let mut due: Vec<(SystemTime, PathBuf, String, u64, Option<String>)> = Vec::new();
    let mut sources = app.cfg.mirror_sources(kind);
    // A tree that cannot be walked to its end is left out of this pass whole, and said so; the mirrors go on.
    match app.cfg.tree_sources(kind) {
        Ok(found) => sources.extend(found),
        Err(e) => eprintln!("[scan-failed] kind={} recording tree ({})", kind.as_str(), e.kind()),
    }
    for (i, source) in sources.iter().enumerate() {
        if let Err(e) = scan_mirror(app, kind, source, cutoff, tracked, noted, &mut due) {
            eprintln!("[scan-failed] kind={} mirror={} {e:#}", kind.as_str(), i + 1);
        }
    }
    due.sort();
    for (modified, path, name, bytes, device) in due {
        let settled = match attempt(app, kind, &path, &name, bytes, modified, device.as_deref()) {
            Ok(settled) => settled,
            Err(e) => {
                // No result could be recorded (the file is unreadable, F5, or the
                // index cannot be written): try again later, with growing waits.
                eprintln!("[pass-failed] kind={} {e:#}", kind.as_str());
                if let Some(t) = tracked.get_mut(&path) {
                    t.failures += 1;
                    let wait = app.cfg.retry_wait(t.failures).to_std().unwrap_or_default();
                    t.not_before = Instant::now() + wait;
                }
                false
            }
        };
        if let Some(t) = tracked.get_mut(&path) {
            t.settled = settled;
        }
    }
}

/// Lists one mirror and adds its files that are due to `due`.
fn scan_mirror(
    app: &App,
    kind: Kind,
    source: &Source,
    cutoff: SystemTime,
    tracked: &mut HashMap<PathBuf, Tracked>,
    noted: &mut HashSet<(Kind, String)>,
    due: &mut Vec<(SystemTime, PathBuf, String, u64, Option<String>)>,
) -> Result<()> {
    let mirror = source.dir.as_path();
    for entry in fs::read_dir(mirror).context("reading mirror")? {
        // A listing that breaks off is logged as a failed scan of this mirror;
        // what was listed before is still handled, the rest on a later pass.
        let entry = entry.context("reading mirror")?;
        let raw_name = entry.file_name();
        let meta = entry.metadata();
        // For monitoring only (see `note_first_sight`); no decision below depends on it.
        note_first_sight(app, kind, mirror, &raw_name, meta.as_ref().ok(), cutoff, noted);
        let Ok(name) = raw_name.into_string() else { continue };
        let Ok(meta) = meta else { continue };
        let Ok(modified) = meta.modified() else { continue };
        // Recordings before the baseline cutoff are ignored (R6).
        if !meta.is_file() || !accepted(&name) || modified < cutoff {
            continue;
        }
        let now = Instant::now();
        let fresh = Tracked {
            bytes: meta.len(),
            modified,
            unchanged_since: now,
            seen: now,
            settled: false,
            failures: 0,
            not_before: now,
        };
        let t = tracked.entry(entry.path()).or_insert(fresh);
        t.seen = now;
        if t.bytes != meta.len() || t.modified != modified {
            // Still changing: the stability window starts again (spec 4.1).
            *t = fresh;
        }
        let stable = now.duration_since(t.unchanged_since).as_secs() >= app.cfg.stable_secs;
        if stable && !t.settled && now >= t.not_before {
            due.push((modified, entry.path(), name, meta.len(), source.device.clone()));
        }
    }
    Ok(())
}

fn accepted(name: &str) -> bool {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("");
    // Hidden files and the sync tool's temporary files are not recordings.
    !name.starts_with('.')
        && !name.starts_with("~syncthing~")
        && EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

/// Handles one stable file of the automatic path. Returns whether the file
/// needs no further attempt (final status reached).
fn attempt(
    app: &App,
    kind: Kind,
    path: &Path,
    name: &str,
    bytes: u64,
    modified: SystemTime,
    device: Option<&str>,
) -> Result<bool> {
    // The file must still be the one the scan judged (a regular file of that
    // size and modification time): the sync tool may have replaced it since,
    // and the cutoff and the stability window were decided for the old one.
    // A changed file is left to the next pass, which starts its window again.
    let same = fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && m.len() == bytes && m.modified().is_ok_and(|t| t == modified));
    if !same {
        return Ok(false);
    }
    let recorded_at = note::recorded_at(name, DateTime::<Local>::from(modified));
    let sha256 = content_hash(app, path, bytes, modified)?;
    let rec = Recording { kind, path, name, bytes, recorded_at, sha256, device };
    Ok(matches!(handle(app, &rec, false)?, "done" | "no-speech" | "error"))
}

/// The content hash of a mirror file: from the hash cache when the file is
/// as it was hashed (same size and modification time), else the file is
/// read and the cache updated.
fn content_hash(app: &App, path: &Path, bytes: u64, modified: SystemTime) -> Result<String> {
    let mtime_ns = DateTime::<Local>::from(modified).timestamp_nanos_opt().unwrap_or(0);
    let key = path.to_string_lossy();
    if let Some(sha) = app.index.cached_hash(&key, bytes, mtime_ns)? {
        return Ok(sha);
    }
    let sha = copy_hashing(path, io::sink()).map_err(|e| anyhow::anyhow!("mirror file unreadable ({})", e.kind()))?;
    app.index.store_hash(&key, bytes, mtime_ns, &sha)?;
    Ok(sha)
}

/// Records mirror files as handled without transcribing them: every
/// accepted recording that `select` says yes to (it is given the file's path
/// and metadata) and whose content has no index row yet gets a `done` row
/// without a note. Such content is never sent to the server afterwards, as
/// any `done` row; `status` counts these rows in `done` and, as data, in
/// `done_without_note`. For a setup that starts with recordings it does not
/// want transcribed (or that another tool already transcribed). Returns how
/// many rows were written. The service does not call this.
pub fn mark_handled(cfg: &Config, mut select: impl FnMut(&Path, &fs::Metadata) -> bool) -> Result<usize> {
    let app = open(cfg)?;
    // As in `handle`: never while a recording is being processed.
    let lock = File::create(cfg.state_dir().join("lock")).context("opening the lock file")?;
    lock.lock().context("taking the lock")?;
    let mut marked = 0;
    for kind in Kind::ALL {
        for source in cfg.sources(kind).context("reading a recording tree")? {
            for entry in fs::read_dir(&source.dir).context("reading mirror")? {
                let entry = entry.context("reading mirror")?;
                let path = entry.path();
                let Ok(name) = entry.file_name().into_string() else { continue };
                let Ok(meta) = entry.metadata() else { continue };
                let Ok(modified) = meta.modified() else { continue };
                if !meta.is_file() || !accepted(&name) || !select(&path, &meta) {
                    continue;
                }
                let sha256 = content_hash(&app, &path, meta.len(), modified)?;
                if app.index.get(&sha256)?.is_some() {
                    continue;
                }
                let row = Entry {
                    sha256: &sha256,
                    kind: kind.as_str(),
                    source_name: &name,
                    bytes: meta.len(),
                    recorded_at: note::recorded_at(&name, modified.into()),
                    duration_secs: None,
                    status: "done",
                    attempts: 0,
                    next_attempt_at: None,
                    error_code: None,
                    note_path: None,
                    archive_path: None,
                };
                app.index.put(&row).context("writing the index")?;
                marked += 1;
            }
        }
    }
    Ok(marked)
}

// ---------------------------------------------------------------- operator command

/// Processes one named mirror file now, ignoring the baseline cutoff (spec 6.5).
/// The name is looked for in every mirror of the kind. When it is in more
/// than one, the mirror's number (its place among the kind's mirrors in the
/// configuration, from 1) says which file is meant.
/// Returns the recording's status afterwards (`done`, `no-speech`,
/// `retrying` or `error`).
pub fn process(cfg: &Config, kind: &str, file: &str, mirror: Option<&str>) -> Result<&'static str> {
    let Some(kind) = Kind::parse(kind) else { bail!("kind must be call or voice") };
    let Some(name) = Path::new(file).file_name().and_then(|n| n.to_str()) else {
        bail!("not a file name")
    };
    if name != file {
        bail!("give the file's name only, without a folder");
    }
    let sources = cfg.sources(kind).context("reading a recording tree")?;
    let mirrors: Vec<&Path> = sources.iter().map(|s| s.dir.as_path()).collect();
    let path = match mirror {
        Some(number) => {
            let chosen = number.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|i| mirrors.get(i));
            let Some(chosen) = chosen else {
                bail!("mirror number must be 1 to {} for that kind", mirrors.len())
            };
            chosen.join(name)
        }
        None => {
            // Only a regular file of this name counts, as in the automatic path
            // (links are not followed). A mirror that cannot be searched is not
            // taken as "not there".
            let mut found = Vec::new();
            for (i, mirror) in mirrors.iter().enumerate() {
                let path = mirror.join(name);
                // The mirror folder itself must be there and listable: a missing
                // mirror would otherwise look like a mirror without that file.
                let looked = fs::read_dir(mirror).and_then(|_| path.symlink_metadata());
                match looked {
                    Ok(meta) if meta.is_file() => found.push(path),
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound && mirror.is_dir() => {}
                    Err(e) => bail!(
                        "mirror {} of that kind could not be searched ({}): add the mirror's number (1 to {})",
                        i + 1,
                        e.kind(),
                        mirrors.len()
                    ),
                }
            }
            if found.len() > 1 {
                bail!(
                    "that name is in more than one mirror of that kind: add the mirror's number (1 to {})",
                    mirrors.len()
                );
            }
            let Some(path) = found.pop() else { bail!("no such file in a mirror of that kind") };
            path
        }
    };
    // As in the automatic path, only a regular file directly inside the mirror: a link is not followed.
    let meta = fs::symlink_metadata(&path).context("no such file in that mirror")?;
    if !meta.is_file() || !accepted(name) {
        bail!("not an accepted recording file");
    }
    let app = open(cfg)?;
    let rec = Recording {
        kind,
        path: &path,
        name,
        bytes: meta.len(),
        recorded_at: note::recorded_at(name, meta.modified()?.into()),
        sha256: copy_hashing(&path, io::sink()).context("reading the file")?,
        device: sources.iter().find(|s| path.parent() == Some(s.dir.as_path())).and_then(|s| s.device.as_deref()),
    };
    handle(&app, &rec, true)
}

// ---------------------------------------------------------------- status report

/// How a mirror entry is keyed in the index's `seen_files` table, together
/// with the kind: by the hash of its mirror's real location (as the
/// configuration check resolved it, so another spelling of the same folder
/// gives the same key), a zero byte, and its file name (the raw bytes, so a
/// name that is not valid text has a key too). The mirror is part of the key
/// because two mirrors of one kind may each hold a file of the same name
/// (two phones number their recordings alike), and each has been waiting
/// since its own arrival.
fn entry_key(mirror: &Path, name: &OsStr) -> String {
    let mut hasher = Sha256::new();
    hasher.update(mirror.as_os_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(name.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Whether a mirror entry is a recording by its name, also for a name that
/// is not valid text (judged by its readable form).
fn accepted_raw(name: &OsStr) -> bool {
    accepted(&name.to_string_lossy())
}

/// Remembers in the index, once per mirror entry, the earliest moment the
/// entry is known to have been in the mirror: its change time on the host
/// (set when the sync tool put it there, so it also covers the time the
/// watcher was not running) or, when that cannot be read or lies ahead, now.
/// Entries before the cutoff and entries that are not recordings by name are
/// left out. The row is never changed afterwards. Until the write is known to
/// have succeeded it is tried again on every pass, also after a restart. For
/// monitoring only: nothing here changes what is processed, and a failure is
/// logged without the error's text.
fn note_first_sight(
    app: &App,
    kind: Kind,
    mirror: &Path,
    name: &OsStr,
    meta: Option<&fs::Metadata>,
    cutoff: SystemTime,
    noted: &mut HashSet<(Kind, String)>,
) {
    if !accepted_raw(name) {
        return;
    }
    if let Some(meta) = meta {
        // A readable entry that is no file, or is before the cutoff, is not waiting for anything.
        if !meta.is_file() || meta.modified().is_ok_and(|m| m < cutoff) {
            return;
        }
    }
    let key = (kind, entry_key(mirror, name));
    if noted.contains(&key) {
        return;
    }
    let now = unix_now();
    // A clock that cannot give a time (before 1970) records nothing; the next pass tries again.
    if now <= 0 {
        return;
    }
    // The change time when it is a real past moment, else now.
    let since = meta.map(|m| m.ctime()).filter(|c| (1..=now).contains(c)).unwrap_or(now);
    match app.index.note_seen(kind.as_str(), &key.1, since) {
        Ok(()) => {
            noted.insert(key);
        }
        Err(_) => eprintln!("[seen-failed] kind={} the index could not be written", kind.as_str()),
    }
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// What `status` found. Its text form (`Display`) is the report monitoring
/// reads, one `key=value` per line; the fields after `waiting_oldest_secs`
/// are not part of that text.
pub struct StatusReport {
    /// Whether the index file exists.
    pub index: bool,
    /// Index rows per status.
    pub done: u64,
    pub no_speech: u64,
    pub retrying: u64,
    pub error: u64,
    /// The recordings in `error`, oldest first.
    pub errors: Vec<ErrorRow>,
    /// How many configured folders the report covers.
    pub mirrors: usize,
    /// Whether a baseline cutoff is configured.
    pub cutoff: bool,
    pub waiting: u64,
    pub unreadable: u64,
    pub waiting_oldest_secs: i64,
    /// `done` rows that have no note (see `mark_handled`).
    pub done_without_note: u64,
    /// Recording files at or after the cutoff in the mirrors, handled or not.
    pub files: u64,
    /// The latest modification time among those files.
    pub newest_modified: Option<SystemTime>,
    /// When a note was last written.
    pub last_note_at: Option<DateTime<Local>>,
}

pub use index::ErrorRow;

impl std::fmt::Display for StatusReport {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(out, "index={}", if self.index { "ok" } else { "missing" })?;
        writeln!(out, "done={}", self.done)?;
        writeln!(out, "no_speech={}", self.no_speech)?;
        writeln!(out, "retrying={}", self.retrying)?;
        writeln!(out, "error={}", self.error)?;
        let error_ids: Vec<&str> = self.errors.iter().map(|e| e.id.as_str()).collect();
        writeln!(out, "error_ids={}", error_ids.join(","))?;
        writeln!(out, "mirrors={}", self.mirrors)?;
        writeln!(out, "cutoff={}", if self.cutoff { "set" } else { "unset" })?;
        writeln!(out, "waiting={}", self.waiting)?;
        writeln!(out, "unreadable={}", self.unreadable)?;
        writeln!(out, "waiting_oldest_secs={}", self.waiting_oldest_secs)
    }
}

/// Collects what monitoring needs (printed as `key=value` lines) and changes nothing:
/// the index is opened read-only, the mirrors are listed and, where the hash
/// cache has no answer, read; no lock is taken and nothing is written (not
/// even the hash cache). A recording is named only by kind and short hash,
/// never by file name (spec 6.4).
///
/// Every mirror of every kind is read; the counts are totals over all of
/// them, and `mirrors` says how many folders that was.
///
/// `waiting` counts the mirror files at or after the cutoff whose content has
/// no final row (`done`, `no-speech`, `error`): the same test the processing
/// path applies, by content hash, so a handled recording under a new name or
/// with a new modification time is not waiting (R1). A mirror entry that
/// cannot be read (its metadata or its content) is waiting too (F5) and is
/// also counted in `unreadable`. Files before the cutoff are never read.
/// A mirror whose listing fails, at the start or part-way, and also when no
/// cutoff is set, is a mirror folder that could not be read.
///
/// There is a report only when the configuration, the index and every
/// mirror folder could be read: if one of them cannot, the result is an
/// error (the binary then prints nothing and exits non-zero).
pub fn status(cfg: &Config) -> Result<StatusReport> {
    let index = Index::open_read_only(&cfg.index_path)?;
    let counts: HashMap<String, u64> = match &index {
        Some(index) => index.status_counts()?.into_iter().collect(),
        None => HashMap::new(),
    };
    let count = |status: &str| counts.get(status).copied().unwrap_or(0);
    let errors = match &index {
        Some(index) => index.errors()?,
        None => Vec::new(),
    };
    let (done_without_note, last_note_at) = match &index {
        Some(index) => (index.done_without_note()?, index.last_note_at()?),
        None => (0, None),
    };

    let now = unix_now();
    let (mut waiting, mut unreadable, mut oldest_secs) = (0u64, 0u64, 0i64);
    let (mut files, mut newest_modified) = (0u64, None::<SystemTime>);
    {
        let cutoff: SystemTime = cfg.baseline_cutoff.map_or(SystemTime::UNIX_EPOCH, Into::into);
        let mut mirrors: Vec<(Kind, PathBuf)> = Vec::new();
        for kind in Kind::ALL {
            // A tree that cannot be walked is a folder that could not be read: no report.
            mirrors.extend(cfg.sources(kind).context("reading a recording tree")?.into_iter().map(|s| (kind, s.dir)));
        }
        for (kind, mirror) in &mirrors {
            let (kind, mirror) = (*kind, mirror.as_path());
            for entry in fs::read_dir(mirror).context("reading mirror")? {
                // A listing that fails part-way is a mirror that could not be read.
                let entry = entry.context("reading mirror")?;
                // Not a recording by its name.
                let raw_name = entry.file_name();
                if !accepted_raw(&raw_name) {
                    continue;
                }
                let path = entry.path();
                // How long this entry has been in the mirror: since the
                // moment the watcher recorded for it, else since its change
                // time on the host (set when the sync tool put it there;
                // never its modification time, which comes from the phone).
                let first_seen = match &index {
                    Some(index) => index.first_seen(kind.as_str(), &entry_key(mirror, &raw_name))?,
                    None => None,
                };
                let age = |ctime: Option<i64>| (now - first_seen.or(ctime).unwrap_or(now).min(now)).max(0);
                let meta = match entry.metadata() {
                    Ok(meta) => meta,
                    Err(_) => {
                        waiting += 1;
                        unreadable += 1;
                        oldest_secs = oldest_secs.max(age(None));
                        continue;
                    }
                };
                if !meta.is_file() {
                    continue;
                }
                let Ok(modified) = meta.modified() else {
                    waiting += 1;
                    unreadable += 1;
                    oldest_secs = oldest_secs.max(age(Some(meta.ctime())));
                    continue;
                };
                // Before the cutoff: ignored, and never read (R6).
                if modified < cutoff {
                    continue;
                }
                files += 1;
                newest_modified = newest_modified.max(Some(modified));
                // A file at or after the cutoff whose name is not valid text:
                // the watcher cannot process it, so it waits (F5).
                if raw_name.to_str().is_none() {
                    waiting += 1;
                    unreadable += 1;
                    oldest_secs = oldest_secs.max(age(Some(meta.ctime())));
                    continue;
                }
                // The recording is its content: the cached hash when the file
                // is as it was hashed, else the file is read (nothing is stored).
                let mtime_ns = DateTime::<Local>::from(modified).timestamp_nanos_opt().unwrap_or(0);
                let cached = match &index {
                    Some(index) => index.cached_hash(&path.to_string_lossy(), meta.len(), mtime_ns)?,
                    None => None,
                };
                let sha256 = match cached {
                    Some(sha256) => sha256,
                    None => match copy_hashing(&path, io::sink()) {
                        Ok(sha256) => sha256,
                        Err(_) => {
                            waiting += 1;
                            unreadable += 1;
                            oldest_secs = oldest_secs.max(age(Some(meta.ctime())));
                            continue;
                        }
                    },
                };
                let row = match &index {
                    Some(index) => index.get(&sha256)?,
                    None => None,
                };
                let handled = row.is_some_and(|r| matches!(r.status.as_str(), "done" | "no-speech" | "error"));
                if !handled {
                    waiting += 1;
                    oldest_secs = oldest_secs.max(age(Some(meta.ctime())));
                }
            }
        }
    }
    Ok(StatusReport {
        index: index.is_some(),
        done: count("done"),
        no_speech: count("no-speech"),
        retrying: count("retrying"),
        error: count("error"),
        errors,
        mirrors: cfg.root_count(),
        cutoff: cfg.baseline_cutoff.is_some(),
        waiting,
        unreadable,
        waiting_oldest_secs: oldest_secs,
        done_without_note,
        files,
        newest_modified,
        last_note_at,
    })
}

// ---------------------------------------------------------------- one recording

/// Runs one attempt for a recording and records the result in the index.
/// Returns the recording's status afterwards. `Err` only when the index itself
/// could not be read or written.
fn handle(app: &App, rec: &Recording, operator: bool) -> Result<&'static str> {
    // One recording at a time across the service and the operator command;
    // the lock is released when this function returns or the process ends.
    let lock = File::create(app.cfg.state_dir().join("lock")).context("opening the lock file")?;
    lock.lock().context("taking the lock")?;
    let row = app.index.get(&rec.sha256)?;
    let mut attempts = 0;
    if let Some(row) = &row {
        match row.status.as_str() {
            // Final: content that was handled once is never handled again (R1).
            "done" => return Ok("done"),
            "no-speech" => return Ok("no-speech"),
            // Left `error` only through the operator command (spec 6.1).
            "error" if !operator => return Ok("error"),
            _ if !operator && row.next_attempt_at.is_some_and(|t| t > Local::now()) => {
                return Ok("retrying")
            }
            _ => attempts = row.attempts,
        }
    }
    attempts += 1;
    // A recording whose earlier attempt did not finish keeps the kind, name and
    // recorded time of that first attempt (the row keeps them, spec 6.1), whichever
    // mirror file is tried now. That attempt may have written the archive copy and
    // the note already, and they are found again only under that identity: the
    // same content retried from a mirror of the other kind, or under another name
    // or time, must not get a second note or a second archive copy (R1).
    let first = row.as_ref();
    let rec = &Recording {
        kind: first.and_then(|r| Kind::parse(&r.kind)).unwrap_or(rec.kind),
        path: rec.path,
        name: first.map_or(rec.name, |r| r.source_name.as_str()),
        bytes: rec.bytes,
        recorded_at: first.and_then(|r| r.recorded_at).unwrap_or(rec.recorded_at),
        sha256: rec.sha256.clone(),
        device: rec.device,
    };
    let id = rec.id();
    println!("[attempt] {id} bytes={} attempt={attempts}", rec.bytes);
    let started = Instant::now();

    let mut entry = Entry {
        sha256: &rec.sha256,
        kind: rec.kind.as_str(),
        source_name: rec.name,
        bytes: rec.bytes,
        recorded_at: rec.recorded_at,
        duration_secs: None,
        status: "retrying",
        attempts,
        next_attempt_at: None,
        error_code: None,
        note_path: None,
        archive_path: None,
    };
    // Recorded before the work starts: if this attempt takes the whole process
    // down (a crash inside the native speaker-separation library), a restart
    // waits like after any failure instead of taking the same file at once.
    entry.next_attempt_at = Some(Local::now() + app.cfg.retry_wait(attempts));
    app.index.put(&entry).context("writing the index")?;
    entry.next_attempt_at = None;
    match produce(app, rec) {
        Ok(h) => {
            entry.status = h.status;
            entry.duration_secs = h.duration_secs;
            entry.note_path = Some(h.note_path);
            entry.archive_path = Some(h.archive_path).filter(|p| !p.is_empty());
            println!("[{}] {id} secs={:.1}", h.status, started.elapsed().as_secs_f64());
        }
        // A permanent verdict is recorded only against the content it was given
        // for: if the mirror file is no longer this recording (the sync tool
        // replaced it meanwhile), the attempt counts as a temporary failure.
        Err(f) if f.permanent() && copy_hashing(rec.path, io::sink()).is_ok_and(|sha| sha == rec.sha256) => {
            entry.status = "error";
            entry.error_code = Some(f.code);
            eprintln!("[error] {id} code={} ({})", f.code, f.detail);
        }
        Err(f) => {
            let next = Local::now() + app.cfg.retry_wait(attempts);
            entry.next_attempt_at = Some(next);
            entry.error_code = Some(f.code);
            // A permanent verdict that reaches this arm was not confirmed against the file.
            let unconfirmed = if f.permanent() { " file changed or unreadable since" } else { "" };
            eprintln!("[retrying] {id} code={} ({}){unconfirmed} next={}", f.code, f.detail, next.to_rfc3339());
        }
    }
    app.index.put(&entry).context("writing the index")?;
    Ok(entry.status)
}

/// Transcribes, then writes the archive copy and the note, in that order
/// (spec 4.1 step 4). What an interrupted run left is used again: its note
/// is written anew in place, its archive copy is kept as it is.
fn produce(app: &App, rec: &Recording) -> Result<Handled, Failure> {
    let cfg = app.cfg;
    // One request does it all: the server separates the speakers, transcribes
    // only when it found speech and returns both. No turns at all is a
    // recording without speech, whatever else the answer holds. An answer
    // without the turns cannot be used (a server too old for this watcher, or
    // one whose separation failed without saying so): `server_error`, as every
    // answer that cannot be read (spec 6.1), so the recording waits and is
    // tried again rather than getting a note without speakers.
    let mut transcript = app.stt.transcribe(rec.path)?;
    let Some(turns) = transcript.speaker_turns.take() else {
        return Err(Failure::new("server_error", "the answer has no speaker_turns".to_string()));
    };
    if turns.is_empty() {
        transcript = Default::default();
    }
    let engine = transcript.engine.take();
    let duration_secs = transcript.duration.or(transcript.segments.last().map(|s| s.end));
    let kept = note::keep_segments(transcript.segments, cfg);

    let mut body = Vec::new();
    let mut owner_identified = false;
    if rec.kind == Kind::Call && !kept.is_empty() {
        // Not finding the owner is not a failure: the note keeps numbered speakers.
        let owner = std::panic::catch_unwind(|| owner_speaker(cfg, rec.path, &turns))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("speaker embedding panicked")))
            .unwrap_or_else(|e| {
                eprintln!("[no-owner] {} {e:#}", rec.id());
                None
            });
        let info = note::name_info(rec.name);
        let other = info.who.as_deref().unwrap_or(&cfg.owner.other_label);
        (body, owner_identified) = note::speaker_lines(
            &transcript.words.unwrap_or_default(),
            &kept,
            &turns,
            owner,
            (&cfg.owner.label, other),
        );
    }
    if body.is_empty() {
        body = note::paragraphs(&kept, cfg);
    }
    let status = if body.is_empty() { "no-speech" } else { "done" };
    if body.is_empty() {
        body.push(note::NO_SPEECH_BODY.to_string());
    }

    // An io::Error's text names the kind of failure, never a path.
    let io_error = |what: &str, e: io::Error| Failure::new("io_error", format!("{what}: {e}"));
    // Before anything is written: a note of this content that is already there
    // is the one to overwrite, where it is: in this kind's folder, or in the
    // other kind's, where an interrupted earlier run may have written it (R1).
    // A folder that could not be searched is a temporary failure, never "no
    // note yet".
    let mut existing = None;
    for kind in [rec.kind].into_iter().chain(Kind::ALL.into_iter().filter(|k| *k != rec.kind)) {
        if existing.is_none() {
            existing = note::find_by_sha(&cfg.notes_dir.join(kind.notes_folder()), &rec.sha256)
                .map_err(|e| io_error("note lookup", e))?;
        }
    }
    // Where the source keeps the recordings itself (`archive_copies = false`) no copy is made, but a copy made
    // earlier is still found and named in the row; without one the row's path is empty.
    let archive_path = archive(cfg, rec)
        .map_err(|e| io_error("archive", e))?
        .map(|path| relative(&path, &cfg.archive_dir))
        .unwrap_or_default();

    let notes_dir = cfg.notes_dir.join(rec.kind.notes_folder());
    fs::create_dir_all(&notes_dir).map_err(|e| io_error("notes folder", e))?;
    let note_path = existing.unwrap_or_else(|| note::note_path(&notes_dir, rec.recorded_at, rec.name));
    let text = note::Note {
        source: rec.name,
        kind: rec.kind.as_str(),
        recorded_at: rec.recorded_at,
        duration_secs,
        sha256: &rec.sha256,
        status,
        engine: engine.as_deref(),
        device: rec.device,
        owner_identified,
        body: &body,
    }
    .render();
    let tmp = tmp_dir(cfg).join(format!("{}.md", &rec.sha256[..12]));
    File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all()))
        .and_then(|_| fs::rename(&tmp, &note_path))
        .map_err(|e| io_error("note", e))?;

    Ok(Handled {
        status,
        duration_secs,
        note_path: relative(&note_path, &cfg.notes_dir),
        archive_path,
    })
}

/// The turn speaker that is the phone's owner, when a voiceprint is there and
/// one speaker matches it clearly (see `owner`). `None` without a voiceprint.
#[cfg(feature = "owner-voice")]
fn owner_speaker(cfg: &Config, path: &Path, turns: &[diarize::Turn]) -> Result<Option<i32>> {
    let Some(voiceprint_path) = &cfg.owner.voiceprint else { return Ok(None) };
    let model = &cfg.diarization.embedding_model;
    let Some(voiceprint) = owner::Voiceprint::load(voiceprint_path, model)? else { return Ok(None) };
    let speakers = owner::Embedder::load(model, cfg.diarization.threads)?.speakers(path, turns)?;
    Ok(owner::pick(&speakers, &voiceprint.embedding, cfg.owner.min_similarity, cfg.owner.min_margin))
}

/// A build without the cargo feature `owner-voice` names nobody (and its
/// configuration check refuses a voiceprint): calls keep numbered speakers.
#[cfg(not(feature = "owner-voice"))]
fn owner_speaker(_cfg: &Config, _path: &Path, _turns: &[diarize::Turn]) -> Result<Option<i32>> {
    Ok(None)
}

/// Learns the owner's voiceprint from the calls in the mirrors and writes it
/// to `owner.voiceprint` (see `owner`). A sample of calls spread over as many
/// different counterparts as possible is sent to the server's speaker
/// separation; nothing is transcribed and no note or index row changes. The
/// voiceprint is written only when the voice was found clearly: in at least
/// 30 calls and with a median similarity of `owner.min_similarity` or more.
/// Prints counts and similarities only.
#[cfg(feature = "owner-voice")]
pub fn enroll(cfg: &Config, most: usize) -> Result<()> {
    let Some(out) = &cfg.owner.voiceprint else { bail!("owner.voiceprint is not configured") };
    let model = &cfg.diarization.embedding_model;
    let stt = Stt::new(cfg)?;
    let embedder = owner::Embedder::load(model, cfg.diarization.threads)?;

    // Calls of a size that holds a real conversation, grouped by the other party.
    let mut by_party: std::collections::BTreeMap<String, Vec<PathBuf>> = Default::default();
    for source in cfg.sources(Kind::Call).context("reading a recording tree")? {
        for entry in fs::read_dir(&source.dir).context("reading mirror")? {
            let entry = entry.context("reading mirror")?;
            let Ok(name) = entry.file_name().into_string() else { continue };
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() || !accepted(&name) || !(300_000..8_000_000).contains(&meta.len()) {
                continue;
            }
            let info = note::name_info(&name);
            let party = info.who.or(info.number).unwrap_or_else(|| note::stem(&name).to_string());
            by_party.entry(party).or_default().push(entry.path());
        }
    }
    // Round-robin over the counterparts, so that no single one dominates.
    let mut sample = Vec::new();
    for round in 0.. {
        let before = sample.len();
        for files in by_party.values_mut() {
            files.sort();
            if let Some(path) = files.get(round) {
                sample.push(path.clone());
            }
        }
        if sample.len() == before || sample.len() >= most {
            break;
        }
    }
    sample.truncate(most);
    println!("[enroll] counterparts={} sample={}", by_party.len(), sample.len());

    let mut calls: Vec<Vec<Vec<f32>>> = Vec::new();
    let mut failed = 0;
    for (i, path) in sample.iter().enumerate() {
        let speakers = stt
            .diarize(path)
            .map_err(|f| anyhow::anyhow!("{} ({})", f.code, f.detail))
            .and_then(|turns| embedder.speakers(path, &turns));
        match speakers {
            Ok(speakers) if !speakers.is_empty() => calls.push(speakers.into_values().collect()),
            Ok(_) => {}
            Err(_) => failed += 1,
        }
        if (i + 1) % 20 == 0 {
            println!("[enroll] {}/{}", i + 1, sample.len());
        }
    }
    let Some(built) = owner::build(&calls) else { bail!("no speaker embeddings to learn from") };
    println!(
        "[enroll] calls={} failed={} voice_in={} median_similarity={:.2}",
        calls.len(),
        failed,
        built.calls_with_voice,
        built.median_similarity
    );
    if built.calls_with_voice < 30 || built.median_similarity < cfg.owner.min_similarity {
        bail!("the owner's voice was not found clearly enough: nothing written");
    }
    let voiceprint = owner::Voiceprint {
        model: owner::model_name(model),
        calls: built.calls_with_voice,
        embedding: built.voiceprint,
    };
    let text = toml::to_string(&voiceprint).context("writing the voiceprint")?;
    let tmp = out.with_extension("tmp");
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&tmp, out).context("placing the voiceprint")?;
    println!("[enroll] voiceprint written");
    Ok(())
}

/// The entries of a folder as (path, is a real folder, is a regular file),
/// links not followed. A folder that is not there has none; any other
/// failure is an error.
fn entries(dir: &Path) -> io::Result<Vec<(PathBuf, bool, bool)>> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in listing {
        let entry = entry?;
        let kind = entry.file_type()?;
        out.push((entry.path(), kind.is_dir(), kind.is_file()));
    }
    Ok(out)
}

/// The regular files in one archive folder whose name starts with `prefix`.
/// Copies in progress are left out, and so is anything that is not a regular
/// file (a link is never followed); `others` says whether there was such an
/// entry with that prefix.
fn archived_in(month: &Path, prefix: &str, others: &mut bool) -> io::Result<Vec<PathBuf>> {
    let named = |p: &Path| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(prefix) && !n.ends_with(".part"))
    };
    let mut files = Vec::new();
    for (path, _, is_file) in entries(month)? {
        if named(&path) {
            if is_file {
                files.push(path);
            } else {
                *others = true;
            }
        }
    }
    Ok(files)
}

/// The same in every kind's, year's and month's folder except `own`. An
/// archive that cannot be searched completely is an error, so that an
/// incomplete search is never taken for "not archived yet".
fn archived_elsewhere(cfg: &Config, own: &Path, prefix: &str) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for kind in Kind::ALL {
        for (year, is_dir, _) in entries(&cfg.archive_dir.join(kind.as_str()))? {
            if !is_dir {
                continue;
            }
            for (month, is_dir, _) in entries(&year)? {
                if is_dir && month != own {
                    found.extend(archived_in(&month, prefix, &mut false)?);
                }
            }
        }
    }
    Ok(found)
}

/// Copies the recording into the archive (spec 6.2) as a full, separate copy,
/// and checks that the copy has the recording's hash. A copy that is already
/// there with the same hash, in any kind's or month's folder, is kept as it is.
/// With `archive_copies = false` nothing is created or copied: the result is
/// the copy an earlier run made, or none.
fn archive(cfg: &Config, rec: &Recording) -> io::Result<Option<PathBuf>> {
    let dir = cfg
        .archive_dir
        .join(rec.kind.as_str())
        .join(format!("{:04}", rec.recorded_at.year()))
        .join(format!("{:02}", rec.recorded_at.month()));
    if cfg.archive_copies {
        fs::create_dir_all(&dir)?;
    }
    let prefix = format!("{}_", &rec.sha256[..12]);
    // An earlier, interrupted run may have archived this content already,
    // also under another kind or month than this attempt would use.
    // This attempt's own folder first: a copy there settles it without reading
    // the rest of the archive. Never overwritten: it is this recording's copy
    // already, or it is another recording's, whose id the new copy would take.
    let mut taken = false;
    for existing in archived_in(&dir, &prefix, &mut taken)? {
        if copy_hashing(&existing, io::sink())? == rec.sha256 {
            return Ok(Some(existing));
        }
        taken = true;
    }
    // Then the other folders, read only now: a copy of this content there is
    // kept where it is; a file that only shares the id is another recording.
    for existing in archived_elsewhere(cfg, &dir, &prefix)? {
        if copy_hashing(&existing, io::sink())? == rec.sha256 {
            return Ok(Some(existing));
        }
    }
    if !cfg.archive_copies {
        return Ok(None);
    }
    // No copy anywhere, and the id is taken in this folder by other content or
    // by something that is not a regular file: nothing is replaced.
    if taken {
        return Err(io::Error::other("an archive entry with this id holds other content"));
    }
    // The name stays within 255 bytes: a long stem is cut, the extension kept.
    let ext = Path::new(rec.name).extension().and_then(|e| e.to_str());
    let ext = ext.map(|e| format!(".{e}")).unwrap_or_default();
    let stem = note::fit(note::stem(rec.name), 255usize.saturating_sub(prefix.len() + ext.len()));
    let dest = dir.join(format!("{prefix}{stem}{ext}"));
    let part = dir.join(format!("{prefix}.part"));
    let file = File::create(&part)?;
    let copied = copy_hashing(rec.path, &file).and_then(|sha| file.sync_all().map(|_| sha));
    if !matches!(&copied, Ok(sha) if *sha == rec.sha256) {
        let _ = fs::remove_file(&part);
        return Err(copied.err().unwrap_or_else(|| io::Error::other("the recording changed while it was copied")));
    }
    fs::rename(&part, &dest)?;
    Ok(Some(dest))
}

/// Copies a file into `out` and returns the SHA-256 of what was read.
fn copy_hashing(src: &Path, mut out: impl Write) -> io::Result<String> {
    let mut file = File::open(src)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(format!("{:x}", hasher.finalize()));
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
}

fn relative(path: &Path, root: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree with two recordings, and the configuration that reads it.
    fn fixture(name: &str) -> (PathBuf, Config) {
        let root = std::env::temp_dir().join(format!("rt-lib-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("tree/phone/Call")).unwrap();
        fs::write(root.join("tree/phone/Call/a.m4a"), b"first").unwrap();
        fs::write(root.join("tree/phone/Call/b.m4a"), b"second").unwrap();
        fs::write(root.join("tree/phone/Call/notes.txt"), b"not a recording").unwrap();
        let text = format!(
            "recording_trees = [\"{0}/tree\"]\narchive_dir = \"{0}/archive\"\narchive_copies = false\nnotes_dir = \"{0}/notes\"\nindex_path = \"{0}/index/index.sqlite\"\nserver_url = \"http://127.0.0.1:9\"\nmodel = \"m\"\nhotwords_file = \"{0}/hot.txt\"\n",
            root.display()
        );
        (root, Config::parse(&text).unwrap())
    }

    #[test]
    fn the_status_text_is_the_lines_monitoring_reads() {
        let (root, cfg) = fixture("status");
        // Nothing was handled yet, and the report creates nothing.
        let report = status(&cfg).unwrap();
        // The files were written a moment ago: their age is whatever the clock says, the rest is fixed.
        let report = StatusReport { waiting_oldest_secs: 0, ..report };
        assert_eq!(
            report.to_string(),
            "index=missing\ndone=0\nno_speech=0\nretrying=0\nerror=0\nerror_ids=\nmirrors=1\ncutoff=unset\nwaiting=2\nunreadable=0\nwaiting_oldest_secs=0\n"
        );
        assert_eq!((report.files, report.done_without_note), (2, 0));
        assert!(report.newest_modified.is_some() && report.last_note_at.is_none());
        assert!(!root.join("index").exists() && !root.join("notes").exists());
        let errors = vec![
            ErrorRow { id: "call:0123456789ab".into(), source_name: "x.m4a".into(), error_code: Some("bad_audio".into()) },
            ErrorRow { id: "voice:ba9876543210".into(), source_name: "y.m4a".into(), error_code: None },
        ];
        let text = StatusReport { index: true, done: 5, no_speech: 1, retrying: 2, error: 2, errors, cutoff: true, ..report }.to_string();
        assert_eq!(
            text,
            "index=ok\ndone=5\nno_speech=1\nretrying=2\nerror=2\nerror_ids=call:0123456789ab,voice:ba9876543210\nmirrors=1\ncutoff=set\nwaiting=2\nunreadable=0\nwaiting_oldest_secs=0\n"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn files_marked_as_handled_are_done_without_a_note_and_no_longer_wait() {
        let (root, cfg) = fixture("mark");
        let only_a = |path: &Path, _: &fs::Metadata| path.file_name().is_some_and(|n| n == "a.m4a");
        assert_eq!(mark_handled(&cfg, only_a).unwrap(), 1);
        let report = status(&cfg).unwrap();
        assert_eq!((report.done, report.done_without_note, report.waiting, report.files), (1, 1, 1, 2));
        assert!(report.last_note_at.is_none());
        // A second call writes nothing for content that has a row; the same content under another name has one too.
        fs::write(root.join("tree/phone/Call/a-copy.m4a"), b"first").unwrap();
        assert_eq!(mark_handled(&cfg, |_, _| true).unwrap(), 1);
        let report = status(&cfg).unwrap();
        assert_eq!((report.done, report.done_without_note, report.waiting, report.files), (2, 2, 0, 3));
        assert!(fs::read_dir(root.join("notes")).unwrap().next().is_none(), "no note is written");
        fs::remove_dir_all(&root).unwrap();
    }
}
