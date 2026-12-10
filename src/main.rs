use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};

use local_stt_box::{doctor, init, paths, serve, status, watch};

const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:9010";

#[derive(Parser)]
#[command(
    name = "local-stt-box",
    version,
    about = "갤럭시 통화 녹음을 이 컴퓨터 안에서 화자별 대화록(Markdown)으로 바꿉니다."
)]
struct Cli {
    /// 저장소 폴더. 생략하면 지금 폴더나 실행 파일 위치에서 찾습니다
    #[arg(long, global = true, env = "LOCAL_STT_BOX_ROOT", value_name = "폴더")]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 이 컴퓨터에서 돌릴 준비가 됐는지 점검하고 고치는 방법을 알려 줍니다
    Doctor {
        /// 받아쓰기 서버 주소
        #[arg(long, env = "STT_SERVER_URL", default_value = DEFAULT_SERVER_URL)]
        server_url: String,
    },
    /// 처음 한 번 하는 설치. 여러 번 실행해도 괜찮습니다
    Init {
        /// 컴퓨터를 켜면 저절로 돌도록 systemd 사용자 서비스 파일도 만듭니다
        #[arg(long)]
        systemd: bool,
    },
    /// 받아쓰기·화자 구분 서버를 띄웁니다 (NVIDIA 그래픽카드 사용)
    Serve,
    /// incoming/ 을 지켜보다가 새 녹음이 들어오면 notes/ 에 대화록을 씁니다
    Watch(WatchArgs),
    /// 녹음과 대화록이 얼마나 쌓였고 밀린 것이 있는지 보여 줍니다
    Status(StatusArgs),
}

#[derive(Args)]
struct StatusArgs {
    /// 받아쓰기 서버 주소
    #[arg(long, env = "STT_SERVER_URL", default_value = DEFAULT_SERVER_URL)]
    server_url: String,
    /// 녹음이 들어오는 폴더 [기본: <저장소>/incoming]
    #[arg(long, env = "STT_INCOMING_DIR", value_name = "폴더")]
    incoming: Option<PathBuf>,
    /// 대화록을 쓰는 폴더 [기본: <저장소>/notes]
    #[arg(long, env = "STT_NOTES_DIR", value_name = "폴더")]
    notes: Option<PathBuf>,
    /// 처리 기록 파일 [기본: <저장소>/state/seen.json]
    #[arg(long, env = "STT_STATE_FILE", value_name = "파일")]
    state_file: Option<PathBuf>,
}

#[derive(Args)]
struct WatchArgs {
    /// 지금 있는 녹음은 처리하지 않고 "이미 본 것"으로만 적습니다
    #[arg(long)]
    skip_existing: bool,
    /// 한 번만 훑고 끝냅니다
    #[arg(long)]
    once: bool,
    /// 수정된 지 이 시간(초)이 안 된 파일은 복사 중으로 보고 기다립니다
    #[arg(long, default_value_t = 10.0, value_name = "초")]
    settle_secs: f64,
    /// 폴더를 다시 훑는 간격(초)
    #[arg(long, env = "STT_POLL_SECS", default_value_t = 5.0, value_name = "초")]
    poll_secs: f64,
    /// 서버 요청 하나를 기다리는 최대 시간(초)
    #[arg(long, default_value_t = 600.0, value_name = "초")]
    timeout: f64,
    /// 받아쓰기 서버 주소
    #[arg(long, env = "STT_SERVER_URL", default_value = DEFAULT_SERVER_URL)]
    server_url: String,
    /// 녹음이 들어오는 폴더 [기본: <저장소>/incoming]
    #[arg(long, env = "STT_INCOMING_DIR", value_name = "폴더")]
    incoming: Option<PathBuf>,
    /// 대화록을 쓸 폴더 [기본: <저장소>/notes]
    #[arg(long, env = "STT_NOTES_DIR", value_name = "폴더")]
    notes: Option<PathBuf>,
    /// 처리 기록 파일 [기본: <저장소>/state/seen.json]
    #[arg(long, env = "STT_STATE_FILE", value_name = "파일")]
    state_file: Option<PathBuf>,
}

fn seconds(value: f64, name: &str) -> Result<Duration> {
    Duration::try_from_secs_f64(value)
        .ok()
        .with_context(|| format!("--{name} 값이 올바르지 않습니다: {value}"))
}

fn require_root(root: Option<PathBuf>) -> Result<PathBuf> {
    let Some(root) = root else {
        bail!(
            "저장소 폴더를 찾지 못했습니다. local-stt-box-for-korean 폴더 안에서 실행하거나 `--root <폴더>` 로 알려 주세요."
        );
    };
    if !paths::is_root(&root) {
        bail!("저장소 폴더가 아닙니다 (pyproject.toml, scripts/bootstrap-nemo-diar.sh 가 없음): {}", root.display());
    }
    Ok(root)
}

fn main_inner() -> Result<ExitCode> {
    let cli = Cli::parse();
    let root = paths::find_root(cli.root.as_deref());

    match cli.command {
        Cmd::Doctor { server_url } => {
            let checks = doctor::run_checks(root.as_deref(), &server_url);
            print!("{}", doctor::render(&checks));
            Ok(if checks.iter().all(|c| c.ok) { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Cmd::Init { systemd } => {
            let env = init::InitEnv::detect(require_root(root)?)?;
            init::run_init(&env, systemd)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Serve => {
            let mut command = serve::command(&require_root(root)?)?;
            #[cfg(unix)]
            {
                // 이 프로세스를 서버로 바꿉니다. systemd 가 보내는 신호가 서버에 바로 닿습니다.
                use std::os::unix::process::CommandExt;
                Err(command.exec()).context("서버를 실행하지 못했습니다")
            }
            #[cfg(not(unix))]
            {
                let status = command.status().context("서버를 실행하지 못했습니다")?;
                Ok(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
            }
        }
        Cmd::Watch(args) => {
            // 저장소 밖에서 워처만 돌릴 때는 지금 폴더를 기준으로 삼습니다.
            let base = match root {
                Some(root) => root,
                None => env::current_dir().context("지금 폴더를 알 수 없습니다")?,
            };
            let cfg = watch::Config {
                incoming: args.incoming.unwrap_or_else(|| base.join("incoming")),
                notes: args.notes.unwrap_or_else(|| base.join("notes")),
                state_file: args.state_file.unwrap_or_else(|| base.join("state/seen.json")),
                server_url: args.server_url,
                settle: seconds(args.settle_secs, "settle-secs")?,
                timeout: seconds(args.timeout, "timeout")?,
            };
            let opts = watch::RunOptions {
                skip_existing: args.skip_existing,
                once: args.once,
                poll: seconds(args.poll_secs, "poll-secs")?,
            };
            watch::run(&cfg, &opts)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Status(args) => {
            let base = match root {
                Some(root) => root,
                None => env::current_dir().context("지금 폴더를 알 수 없습니다")?,
            };
            let cfg = watch::Config {
                incoming: args.incoming.unwrap_or_else(|| base.join("incoming")),
                notes: args.notes.unwrap_or_else(|| base.join("notes")),
                state_file: args.state_file.unwrap_or_else(|| base.join("state/seen.json")),
                server_url: args.server_url,
                settle: Duration::ZERO,
                timeout: Duration::from_secs(5),
            };
            let (text, clean) = status::report(&cfg)?;
            print!("{text}");
            // 밀렸거나 포기한 녹음이 있거나 서버가 준비되지 않았으면 1 로 끝납니다.
            Ok(if clean { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
    }
}

fn main() -> ExitCode {
    match main_inner() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("[멈춤] {error:#}");
            ExitCode::from(2)
        }
    }
}
