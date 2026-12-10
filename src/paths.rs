//! 저장소 폴더 찾기와 경로 다루기.

use std::env;
use std::path::{Component, Path, PathBuf};

/// 이 두 파일이 있으면 저장소 폴더로 봅니다.
const ROOT_MARKERS: [&str; 2] = ["pyproject.toml", "scripts/bootstrap-nemo-diar.sh"];

pub fn is_root(dir: &Path) -> bool {
    ROOT_MARKERS.iter().all(|marker| dir.join(marker).is_file())
}

/// 저장소 폴더를 찾습니다. `--root` 로 준 값, 지금 폴더와 그 위, 실행 파일이 있는 폴더와 그 위 순서로 봅니다.
/// (`target/release/local-stt-box` 를 어느 폴더에서 실행해도 찾을 수 있게 하려는 것입니다.)
pub fn find_root(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return Some(resolve(dir));
    }
    let cwd = env::current_dir().ok();
    let exe = env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    [cwd, exe]
        .into_iter()
        .flatten()
        .find_map(|start| start.ancestors().find(|dir| is_root(dir)).map(Path::to_path_buf))
}

/// 절대 경로로 바꾸고 심볼릭 링크를 풉니다. 아직 없는 경로도 다룹니다
/// (있는 데까지만 풀고 나머지는 그대로 붙입니다).
pub fn resolve(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().unwrap_or_default().join(path)
    };
    // `..` 과 `.` 을 글자 그대로 정리합니다.
    let mut clean = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    let mut missing = Vec::new();
    let mut existing = clean.as_path();
    loop {
        if let Ok(real) = existing.canonicalize() {
            return missing.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_owned());
                existing = parent;
            }
            _ => return clean,
        }
    }
}

/// `PATH` 에서 실행 파일을 찾습니다.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).map(|dir| dir.join(name)).find(|p| is_executable(p))
}

pub fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn resolve_handles_missing_tail_and_dotdot() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().canonicalize().unwrap();
        fs::create_dir(real.join("incoming")).unwrap();
        assert_eq!(resolve(&real.join("incoming/../notes/deep")), real.join("notes/deep"));
        assert_eq!(resolve(&real.join("incoming/./x/..")), real.join("incoming"));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_follows_symlinks_so_a_link_into_incoming_is_caught() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().canonicalize().unwrap();
        fs::create_dir(real.join("incoming")).unwrap();
        std::os::unix::fs::symlink(real.join("incoming"), real.join("link")).unwrap();
        assert_eq!(resolve(&real.join("link/notes")), real.join("incoming/notes"));
    }

    #[test]
    fn root_needs_both_markers() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!is_root(tmp.path()));
        fs::write(tmp.path().join("pyproject.toml"), "").unwrap();
        assert!(!is_root(tmp.path()));
        fs::create_dir(tmp.path().join("scripts")).unwrap();
        fs::write(tmp.path().join("scripts/bootstrap-nemo-diar.sh"), "").unwrap();
        assert!(is_root(tmp.path()));
        assert!(is_root(Path::new(env!("CARGO_MANIFEST_DIR"))), "이 저장소 자체");
    }
}
