//! `local-stt-box serve` — 받아쓰기·화자 구분 서버(파이썬)를 띄웁니다.

use std::env;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Result};

use crate::paths::is_executable;

/// 서버를 띄울 명령을 만듭니다. 서버 설정(환경 변수)은 그대로 물려주고,
/// `NEMO_SPEECH_BIN` 이 없으면 저장소의 `bin/nemo-speech` 를 가리키게 합니다.
pub fn command(root: &Path) -> Result<Command> {
    let server = root.join(".venv/bin/onprem-stt-server");
    if !is_executable(&server) {
        bail!(
            "서버가 설치되어 있지 않습니다: {}\n먼저 `local-stt-box init` 을 실행하세요.",
            server.display()
        );
    }
    let mut command = Command::new(server);
    command.current_dir(root);
    let nemo = root.join("bin/nemo-speech");
    if env::var_os("NEMO_SPEECH_BIN").is_none() && is_executable(&nemo) {
        command.env("NEMO_SPEECH_BIN", nemo);
    }
    Ok(command)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn refuses_before_init_and_runs_the_venv_server_after() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let err = command(root).unwrap_err().to_string();
        assert!(err.contains("local-stt-box init"), "{err}");

        let server = root.join(".venv/bin/onprem-stt-server");
        fs::create_dir_all(server.parent().unwrap()).unwrap();
        fs::write(&server, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).unwrap();
        let command = command(root).unwrap();
        assert_eq!(command.get_program(), server.as_os_str());
        assert_eq!(command.get_current_dir(), Some(root));
    }
}
