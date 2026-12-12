use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, FixedOffset};
use serde::Deserialize;

/// The kind of a recording, decided only by the mirror it came from (spec 3).
/// A kind may have several mirrors, one per sending phone folder.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Call,
    Voice,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Call, Kind::Voice];

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Call => "call",
            Kind::Voice => "voice",
        }
    }

    /// Folder of this kind under the notes root (spec 5.1).
    pub fn notes_folder(self) -> &'static str {
        match self {
            Kind::Call => "통화",
            Kind::Voice => "음성녹음",
        }
    }
}

fn yes() -> bool {
    true
}

/// One folder recordings are read from: a mirror, or one folder of a tree.
pub struct Source {
    pub dir: PathBuf,
    /// The first folder under the tree's root; none for a mirror and for
    /// files directly in a tree's root.
    pub device: Option<String>,
}

/// How deep below a tree's root folders are still read.
const TREE_DEPTH: usize = 6;

/// The kind of a folder in a tree, from its path below the root. The first
/// folder is the device and says nothing about the kind (a device may be
/// named anything); below it, `voice` when a folder is named for a voice
/// recorder ("Voice Recorder", "음성 녹음"), `call` otherwise.
pub fn tree_kind(below_root: &Path) -> Kind {
    let voice = below_root.components().skip(1).any(|c| {
        let name = c.as_os_str().to_string_lossy().to_lowercase();
        name.contains("voice") || name.contains("음성")
    });
    if voice { Kind::Voice } else { Kind::Call }
}

/// Every folder of a tree with its path below the root, the root first, in
/// name order. Folders whose name starts with `.`, `@` or `#` (hidden ones,
/// the sync tool's and the storage's own) are left out, and links are not
/// followed. A folder whose listing fails, at the start or part-way, fails
/// the whole walk: a tree that was read only in part must not look complete.
fn tree_folders(root: &Path) -> std::io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut found = vec![(root.to_path_buf(), PathBuf::new())];
    let mut next = 0;
    while next < found.len() {
        let (dir, below) = found[next].clone();
        next += 1;
        if below.components().count() >= TREE_DEPTH {
            continue;
        }
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && !entry.file_name().to_string_lossy().starts_with(['.', '@', '#']) {
                names.push(entry.file_name());
            }
        }
        names.sort();
        found.extend(names.into_iter().map(|n| (dir.join(&n), below.join(&n))));
    }
    Ok(found)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// One mirror of the kind, the form of configurations written for one
    /// sender per kind. Read only by `check`, which moves it to the front
    /// of the list below.
    #[serde(default)]
    call_mirror: Option<PathBuf>,
    #[serde(default)]
    voice_mirror: Option<PathBuf>,
    /// Every mirror of the kind after `check`: the single form first, then
    /// the list as written. At least one per kind.
    #[serde(default)]
    call_mirrors: Vec<PathBuf>,
    #[serde(default)]
    voice_mirrors: Vec<PathBuf>,
    /// Folders whose every folder below, at any depth, is a place recordings
    /// arrive in: one folder per device, with that device's own layout under
    /// it. The kind of a folder is read from its path (`tree_kind`), and the
    /// first folder under the root names the device. With a tree, a kind
    /// needs no mirror of its own.
    #[serde(default)]
    recording_trees: Vec<PathBuf>,
    pub archive_dir: PathBuf,
    /// Whether each recording is copied into `archive_dir` before its note
    /// is written. Off where the place the recordings come from already
    /// keeps them for good: then nothing more is copied, and the copies
    /// already there stay.
    #[serde(default = "yes")]
    pub archive_copies: bool,
    pub notes_dir: PathBuf,
    pub index_path: PathBuf,
    /// Recordings before this moment are ignored. Unset (0.10.0): every
    /// recording is handled; what was handled is decided by content alone.
    pub baseline_cutoff: Option<DateTime<FixedOffset>>,

    pub server_url: String,
    pub model: String,
    pub hotwords_file: PathBuf,
    #[serde(default = "d_request_timeout_secs")]
    pub request_timeout_secs: u64,

    #[serde(default = "d_stable_secs")]
    pub stable_secs: u64,
    #[serde(default = "d_scan_secs")]
    pub scan_secs: u64,
    #[serde(default = "d_retry_minutes")]
    pub retry_minutes: Vec<u64>,

    #[serde(default = "d_min_avg_logprob")]
    pub min_avg_logprob: f64,
    #[serde(default = "d_min_hangul_ratio")]
    pub min_hangul_ratio: f64,
    #[serde(default = "d_paragraph_max_secs")]
    pub paragraph_max_secs: f64,
    #[serde(default = "d_paragraph_gap_secs")]
    pub paragraph_gap_secs: f64,

    #[serde(default)]
    pub diarization: Diarization,
    /// Labelling the owner's voice in calls. Without a voiceprint path, or
    /// while the file does not exist, calls keep their numbered speakers.
    #[serde(default)]
    pub owner: Owner,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    /// Where `enroll` writes the owner's voiceprint and `run` reads it.
    #[serde(default)]
    pub voiceprint: Option<PathBuf>,
    /// How the owner's lines are named in a note.
    #[serde(default = "d_owner_label")]
    pub label: String,
    /// How the other party is named when the phone's file name gives no name.
    #[serde(default = "d_other_label")]
    pub other_label: String,
    #[serde(default = "d_min_similarity")]
    pub min_similarity: f32,
    #[serde(default = "d_min_margin")]
    pub min_margin: f32,
}

impl Default for Owner {
    fn default() -> Owner {
        Owner {
            voiceprint: None,
            label: d_owner_label(),
            other_label: d_other_label(),
            min_similarity: d_min_similarity(),
            min_margin: d_min_margin(),
        }
    }
}

fn d_owner_label() -> String {
    "나".to_string()
}
fn d_other_label() -> String {
    "상대".to_string()
}
fn d_min_similarity() -> f32 {
    0.6
}
fn d_min_margin() -> f32 {
    0.2
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diarization {
    /// The speaker embedding model (sherpa-onnx), used only to find the
    /// owner's voice among the speakers the server separated.
    #[serde(default)]
    pub embedding_model: PathBuf,
    #[serde(default = "d_threads")]
    pub threads: i32,
}

fn d_request_timeout_secs() -> u64 {
    1800
}
fn d_stable_secs() -> u64 {
    30
}
fn d_scan_secs() -> u64 {
    10
}
fn d_retry_minutes() -> Vec<u64> {
    vec![1, 5, 15, 60]
}
fn d_min_avg_logprob() -> f64 {
    -1.0
}
fn d_min_hangul_ratio() -> f64 {
    0.3
}
fn d_paragraph_max_secs() -> f64 {
    60.0
}
fn d_paragraph_gap_secs() -> f64 {
    2.0
}
fn d_threads() -> i32 {
    4
}

impl Default for Diarization {
    fn default() -> Self {
        Diarization { embedding_model: PathBuf::new(), threads: d_threads() }
    }
}

/// The real location of an absolute path: symbolic links resolved from the
/// nearest ancestor that exists, the rest appended as written.
fn normalize(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!("{} must be an absolute path", path.display());
    }
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if let Ok(base) = current.canonicalize() {
            return Ok(missing.iter().rev().fold(base, |p, name| p.join(name)));
        }
        // Something is there but does not resolve: a dangling symbolic link,
        // which a later create or open would follow to wherever it points.
        if current.symlink_metadata().is_ok() {
            bail!("{} is or passes through a symbolic link that cannot be resolved", path.display());
        }
        let (Some(parent), Some(name)) = (current.parent(), current.file_name()) else {
            bail!("{} cannot be resolved", path.display());
        };
        missing.push(name);
        current = parent;
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        Config::parse(&text)
    }

    /// A configuration from its TOML text, checked like a loaded file.
    pub fn parse(text: &str) -> Result<Config> {
        let mut cfg: Config = toml::from_str(text).context("parsing config")?;
        cfg.check()?;
        Ok(cfg)
    }

    /// Refuses a configuration that could make the watcher write inside a
    /// mirror (R2) or talk to anything but the local server (R10). Every
    /// mirror of every kind is checked, whichever form named it.
    fn check(&mut self) -> Result<()> {
        if let Some(single) = self.call_mirror.take() {
            self.call_mirrors.insert(0, single);
        }
        if let Some(single) = self.voice_mirror.take() {
            self.voice_mirrors.insert(0, single);
        }
        for path in self
            .call_mirrors
            .iter_mut()
            .chain(self.voice_mirrors.iter_mut())
            .chain(self.recording_trees.iter_mut())
            .chain([&mut self.archive_dir, &mut self.notes_dir, &mut self.index_path])
            .chain(self.owner.voiceprint.iter_mut())
        {
            *path = normalize(path)?;
        }
        let overlap = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
        // Every folder recordings are read from, with the name errors give it.
        let mut mirrors: Vec<(String, &Path)> = Vec::new();
        for kind in Kind::ALL {
            if self.mirrors(kind).is_empty() && self.recording_trees.is_empty() {
                bail!("no {0} mirror configured ({0}_mirrors or recording_trees)", kind.as_str());
            }
            mirrors.extend(
                self.mirrors(kind).iter().enumerate().map(|(i, m)| (format!("{} mirror {}", kind.as_str(), i + 1), m.as_path())),
            );
        }
        mirrors.extend(self.recording_trees.iter().enumerate().map(|(i, t)| (format!("recording tree {}", i + 1), t.as_path())));
        // No mirror or tree is another one, is inside one or contains one: a
        // file is read from exactly one place, and so has exactly one kind.
        for (i, a) in mirrors.iter().enumerate() {
            for b in &mirrors[i + 1..] {
                if overlap(a.1, b.1) {
                    bail!("{} and {} must be separate folders", a.0, b.0);
                }
            }
        }
        let mut write_roots = vec![
            ("archive_dir", self.archive_dir.as_path()),
            ("notes_dir", self.notes_dir.as_path()),
            ("the folder of index_path", self.state_dir()),
        ];
        if let Some(voiceprint) = &self.owner.voiceprint {
            // Not silently ignored: the notes would keep numbered speakers without a word of why.
            if cfg!(not(feature = "owner-voice")) {
                bail!("owner.voiceprint is configured, but this build cannot name the owner's voice (built without the cargo feature `owner-voice`): remove the line, or use a build with that feature");
            }
            write_roots.push(("owner.voiceprint", voiceprint.as_path()));
            // The voiceprint is the owner's biometric data: never in the folder that is synced to the phones.
            if overlap(voiceprint, &self.notes_dir) {
                bail!("owner.voiceprint must not be inside notes_dir");
            }
            if self.diarization.embedding_model.as_os_str().is_empty() {
                bail!("diarization.embedding_model is required with owner.voiceprint");
            }
        }
        for (name, root) in write_roots {
            for (label, mirror) in &mirrors {
                if overlap(root, mirror) {
                    bail!("{name} overlaps {label}: nothing may be written inside a mirror");
                }
            }
        }
        // The index folder also holds the lock file and half-written notes,
        // and `notes_dir` is synced to the phone: the two never overlap.
        if overlap(self.state_dir(), &self.notes_dir) {
            bail!("the folder of index_path and notes_dir must not contain each other");
        }
        let host = reqwest::Url::parse(&self.server_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_string()));
        let loopback = host.is_some_and(|h| {
            h == "localhost" || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        });
        if !loopback {
            bail!("server_url must point at a loopback address");
        }
        Ok(())
    }

    /// The folder of the index, which also holds the lock file and the
    /// folder for notes being written. Never inside a mirror or `notes_dir`.
    pub fn state_dir(&self) -> &Path {
        self.index_path.parent().unwrap_or(Path::new("/"))
    }

    /// Every folder recordings of a kind are read from, as it is now: the
    /// kind's mirrors in configuration order, then the folders of that kind
    /// in each tree (found anew on every call, so a device folder added
    /// later is read without a restart). Fails when a tree cannot be walked
    /// to its end.
    pub fn sources(&self, kind: Kind) -> std::io::Result<Vec<Source>> {
        let mut found = self.mirror_sources(kind);
        found.extend(self.tree_sources(kind)?);
        Ok(found)
    }

    /// The kind's mirrors as sources, in configuration order.
    pub fn mirror_sources(&self, kind: Kind) -> Vec<Source> {
        self.mirrors(kind).iter().map(|m| Source { dir: m.clone(), device: None }).collect()
    }

    /// The folders of a kind in the trees. Files directly in a tree's root
    /// belong to no device.
    pub fn tree_sources(&self, kind: Kind) -> std::io::Result<Vec<Source>> {
        let mut found = Vec::new();
        for tree in &self.recording_trees {
            for (dir, below) in tree_folders(tree)? {
                if tree_kind(&below) == kind {
                    let device = below.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
                    found.push(Source { dir, device });
                }
            }
        }
        Ok(found)
    }

    /// How many configured folders recordings are read from: every mirror
    /// and every tree root.
    pub fn root_count(&self) -> usize {
        self.call_mirrors.len() + self.voice_mirrors.len() + self.recording_trees.len()
    }

    /// The mirrors of a kind, in configuration order. Empty only when a
    /// tree is configured. Paths are real locations (symbolic links resolved).
    pub fn mirrors(&self, kind: Kind) -> &[PathBuf] {
        match kind {
            Kind::Call => &self.call_mirrors,
            Kind::Voice => &self.voice_mirrors,
        }
    }

    /// Wait before the next attempt after `attempts` failed ones (spec F1).
    pub fn retry_wait(&self, attempts: u32) -> chrono::Duration {
        let i = (attempts.max(1) as usize - 1).min(self.retry_minutes.len().saturating_sub(1));
        chrono::Duration::minutes(self.retry_minutes.get(i).copied().unwrap_or(60) as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_and_check(diarization_toml: &str) -> Result<Config> {
        let text = format!(
            r#"
call_mirror = "/tmp/rt-test/call"
voice_mirror = "/tmp/rt-test/voice"
archive_dir = "/tmp/rt-test/archive"
notes_dir = "/tmp/rt-test/notes"
index_path = "/tmp/rt-test/index/index.sqlite"
server_url = "http://127.0.0.1:9010"
model = "test-model"
hotwords_file = "/tmp/rt-test/hotwords.txt"

[diarization]
{diarization_toml}
"#
        );
        let mut cfg: Config = toml::from_str(&text)?;
        cfg.check()?;
        Ok(cfg)
    }

    #[test]
    fn the_settings_of_the_local_speaker_separation_are_gone() {
        parse_and_check("").expect("no model is needed without a voiceprint");
        parse_and_check("embedding_model = \"/models/emb.onnx\"\nthreads = 2").expect("the embedding model alone");
        // Removed in 0.10.0: a configuration that still names them is refused, not silently ignored.
        for old in ["use_server = true", "segmentation_model = \"/models/seg.onnx\"", "min_duration_on = 0.3"] {
            assert!(parse_and_check(old).is_err(), "{old}");
        }
    }

    #[cfg(not(feature = "owner-voice"))]
    #[test]
    fn a_voiceprint_is_refused_by_a_build_without_the_owner_voice() {
        let refused = parse_and_check("embedding_model = \"/models/emb.onnx\"\n[owner]\nvoiceprint = \"/tmp/rt-test/index/o.toml\"");
        let message = format!("{:#}", refused.err().expect("refused"));
        assert!(message.contains("owner-voice"), "{message}");
        // The other owner settings alone (the labels) are not a voiceprint.
        parse_and_check("[owner]\nlabel = \"나\"").expect("labels without a voiceprint");
    }

    #[cfg(feature = "owner-voice")]
    #[test]
    fn the_voiceprint_is_never_inside_a_mirror_or_the_notes_folder() {
        let with = |voiceprint: &str| {
            parse_and_check(&format!(
                "embedding_model = \"/models/emb.onnx\"\n[owner]\nvoiceprint = \"{voiceprint}\""
            ))
        };
        assert!(with("/tmp/rt-test/index/owner-voiceprint.toml").is_ok());
        for inside in ["/tmp/rt-test/call/owner.toml", "/tmp/rt-test/voice/sub/owner.toml", "/tmp/rt-test/notes/owner.toml"] {
            assert!(with(inside).is_err(), "{inside} must be refused");
        }
        // It needs the embedding model, also with the server's speaker separation.
        assert!(parse_and_check("[owner]\nvoiceprint = \"/tmp/rt-test/index/o.toml\"").is_err());
    }

    #[test]
    fn a_tree_gives_each_folder_its_kind_and_its_device() {
        assert!(tree_kind(Path::new("")) == Kind::Call);
        assert!(tree_kind(Path::new("261204_S25plus/Call")) == Kind::Call);
        assert!(tree_kind(Path::new("261204_S25plus/Voice Recorder")) == Kind::Voice);
        assert!(tree_kind(Path::new("250408_폴드6/폰_동기화/Recordings/Voice Recorder")) == Kind::Voice);
        assert!(tree_kind(Path::new("기기/음성 녹음")) == Kind::Voice);
        // The device's own name decides nothing.
        assert!(tree_kind(Path::new("VoicePhone/Call")) == Kind::Call);
        assert!(tree_kind(Path::new("음성메모폰")) == Kind::Call);

        let root = std::env::temp_dir().join(format!("rt-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for sub in ["all/a/Call", "all/a/Voice Recorder", "all/b/deep/Recordings/Call", "all/.stversions/x", "all/@eaDir/y", "all/a/.hidden", "notes", "index"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        let text = format!(
            "recording_trees = [\"{0}/all\"]\narchive_dir = \"{0}/archive\"\nnotes_dir = \"{0}/notes\"\nindex_path = \"{0}/index/index.sqlite\"\nserver_url = \"http://127.0.0.1:9010\"\nmodel = \"m\"\nhotwords_file = \"{0}/hot.txt\"\n",
            root.display()
        );
        // No mirror of either kind is needed when a tree is there.
        let mut cfg: Config = toml::from_str(&text).unwrap();
        cfg.check().expect("a tree alone");
        assert_eq!(cfg.root_count(), 1);
        assert!(cfg.archive_copies, "copies are made unless switched off");
        let off: Config = toml::from_str(&format!("archive_copies = false\n{text}")).unwrap();
        assert!(!off.archive_copies);
        let real = normalize(&root.join("all")).unwrap();
        let list = |cfg: &Config, kind| -> Vec<(String, Option<String>)> {
            let sources = cfg.sources(kind).unwrap();
            sources.into_iter().map(|s| (s.dir.strip_prefix(&real).unwrap().display().to_string(), s.device)).collect()
        };
        let (a, b) = (Some("a".to_string()), Some("b".to_string()));
        assert_eq!(
            list(&cfg, Kind::Call),
            vec![
                (String::new(), None),
                ("a".to_string(), a.clone()),
                ("b".to_string(), b.clone()),
                ("a/Call".to_string(), a.clone()),
                ("b/deep".to_string(), b.clone()),
                ("b/deep/Recordings".to_string(), b.clone()),
                ("b/deep/Recordings/Call".to_string(), b.clone()),
            ]
        );
        assert_eq!(list(&cfg, Kind::Voice), vec![("a/Voice Recorder".to_string(), a.clone())]);

        // A folder of the tree that cannot be listed fails the walk: the tree is never read in part.
        use std::os::unix::fs::PermissionsExt;
        let locked = root.join("all/b/deep");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(&locked).is_err() {
            assert!(cfg.sources(Kind::Call).is_err());
            assert!(cfg.tree_sources(Kind::Voice).is_err());
            assert!(cfg.mirror_sources(Kind::Call).is_empty());
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

        // A tree may not hold a place that is written to, nor a mirror.
        let inside = text.replace(&format!("{}/notes", root.display()), &format!("{}/all/a/notes", root.display()));
        let mut cfg: Config = toml::from_str(&inside).unwrap();
        assert!(cfg.check().is_err());
        let twice = format!("call_mirrors = [\"{}/all/a/Call\"]\n{text}", root.display());
        let mut cfg: Config = toml::from_str(&twice).unwrap();
        assert!(cfg.check().is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
