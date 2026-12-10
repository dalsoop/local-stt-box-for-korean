//! `incoming/` 폴더를 훑어 처리해 볼 녹음 파일을 찾습니다. 읽기만 합니다.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const AUDIO_SUFFIXES: [&str; 5] = ["m4a", "mp3", "wav", "ogg", "flac"];
const PARTIAL_SUFFIXES: [&str; 4] = [".tmp", ".part", ".partial", ".crdownload"];

/// 찾은 녹음 파일 하나.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub path: PathBuf,
    /// `incoming/` 기준 상대 경로. `/` 로 잇습니다. 처리 기록의 열쇠로 씁니다.
    pub key: String,
    pub size: u64,
    pub mtime_ns: i64,
}

/// 녹음 파일로 볼지 판단합니다. Syncthing 이 받는 중인 임시 파일은 거릅니다.
pub fn is_candidate(rel: &Path) -> bool {
    let mut names = rel.components().map(|c| match c {
        Component::Normal(name) => name.to_string_lossy(),
        _ => "".into(),
    });
    // .syncthing.*.tmp, .stfolder/, .stversions/ 등
    if names.any(|name| name.is_empty() || name.starts_with('.')) {
        return false;
    }
    let Some(name) = rel.file_name().map(|n| n.to_string_lossy().to_lowercase()) else {
        return false;
    };
    if name.starts_with("~syncthing~") || PARTIAL_SUFFIXES.iter().any(|s| name.ends_with(s)) {
        return false;
    }
    name.rsplit_once('.').is_some_and(|(_, ext)| AUDIO_SUFFIXES.contains(&ext))
}

fn mtime_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i64,
        Err(e) => -(e.duration().as_nanos() as i64),
    }
}

/// 처리해 볼 만한 녹음 파일을 오래된 것부터 돌려줍니다.
///
/// 수정된 지 `settle` 이 안 된 파일은 아직 복사 중일 수 있어 이번에는 넘깁니다.
/// 읽을 수 없는 폴더나 파일은 조용히 건너뛰고 다음 차례에 다시 봅니다.
pub fn scan_incoming(incoming: &Path, settle: Duration, now: SystemTime) -> Vec<Found> {
    let mut found = Vec::new();
    let mut dirs = vec![incoming.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(incoming) else { continue };
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !entry.file_name().to_string_lossy().starts_with('.') {
                    dirs.push(path);
                }
                continue;
            }
            if !kind.is_file() || !is_candidate(rel) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(modified) = meta.modified() else { continue };
            // 수정 시각이 미래면(시계 차이) 아직 안정되지 않은 것으로 봅니다.
            let settled = now.duration_since(modified).is_ok_and(|age| age >= settle);
            if meta.len() == 0 || !settled {
                continue;
            }
            let key = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            found.push(Found { path, key, size: meta.len(), mtime_ns: mtime_ns(modified) });
        }
    }
    found.sort_by(|a, b| (a.mtime_ns, &a.key).cmp(&(b.mtime_ns, &b.key)));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn partial_and_hidden_files_are_ignored() {
        let ok = ["a.m4a", "통화 녹음.M4A", "sub/b.flac", "c.mp3", "d.wav", "e.ogg"];
        let bad = [
            ".syncthing.a.m4a.tmp",
            "~syncthing~a.m4a.tmp",
            "a.m4a.tmp",
            ".hidden.m4a",
            ".stversions/a.m4a",
            ".stfolder/x",
            "notes.txt",
            "a.m4a.part",
            "m4a",
        ];
        for name in ok {
            assert!(is_candidate(Path::new(name)), "{name}");
        }
        for name in bad {
            assert!(!is_candidate(Path::new(name)), "{name}");
        }
    }

    fn put(path: &Path, data: &[u8], modified: SystemTime) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
        File::options().write(true).open(path).unwrap().set_modified(modified).unwrap();
    }

    #[test]
    fn scan_skips_unsettled_empty_and_hidden_and_sorts_oldest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let now = SystemTime::now();
        let ago = |secs| now - Duration::from_secs(secs);
        put(&root.join("new.m4a"), b"x", ago(60));
        put(&root.join("sub/old.wav"), b"xy", ago(600));
        put(&root.join("fresh.m4a"), b"x", ago(2));
        put(&root.join("future.m4a"), b"x", now + Duration::from_secs(300));
        put(&root.join("empty.m4a"), b"", ago(60));
        put(&root.join(".stversions/gone.m4a"), b"x", ago(60));
        put(&root.join(".syncthing.part.m4a.tmp"), b"x", ago(60));

        let found = scan_incoming(root, Duration::from_secs(10), now);
        let keys: Vec<&str> = found.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["sub/old.wav", "new.m4a"]);
        assert_eq!(found[0].size, 2);

        let all = scan_incoming(root, Duration::ZERO, now);
        assert_eq!(all.len(), 3, "settle 0 이면 방금 쓴 파일도 포함, 미래 시각은 제외");
    }
}
