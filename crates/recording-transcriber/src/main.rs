//! recording-transcriber: the command line of the watcher. What it does is in
//! the library (`lib.rs`).

use std::path::Path;
use std::process::ExitCode;

use anyhow::Result;
use recording_transcriber::Config;

const USAGE: &str = "usage:
  recording-transcriber run <config.toml>
  recording-transcriber process <config.toml> <call|voice> <file name in a mirror of that kind> [mirror number]
  recording-transcriber status <config.toml>
  recording-transcriber enroll <config.toml> [most calls to sample]
  recording-transcriber --version";

fn main() -> ExitCode {
    // An argument that is not valid text (a file name can be one) is refused
    // without being printed.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let Some(args) = args.iter().map(|a| a.to_str()).collect::<Option<Vec<&str>>>() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let result = match *args.as_slice() {
        ["run", config] => run(config),
        ["process", config, kind, file] => process_one(config, kind, file, None),
        ["process", config, kind, file, mirror] => process_one(config, kind, file, Some(mirror)),
        ["status", config] => status(config),
        ["enroll", config] => enroll(config, 200),
        ["enroll", config, most] => match most.parse::<usize>() {
            Ok(most) if most > 0 => enroll(config, most),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        },
        ["--version"] => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("[fatal] {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(config: &str) -> Result<ExitCode> {
    let cfg = Config::load(Path::new(config))?;
    match recording_transcriber::run(&cfg)? {}
}

fn process_one(config: &str, kind: &str, file: &str, mirror: Option<&str>) -> Result<ExitCode> {
    let cfg = Config::load(Path::new(config))?;
    let status = recording_transcriber::process(&cfg, kind, file, mirror)?;
    println!("{status}");
    Ok(if matches!(status, "done" | "no-speech") { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Prints the report only when all of it could be collected: otherwise there
/// is no output, only a non-zero exit code.
fn status(config: &str) -> Result<ExitCode> {
    let cfg = Config::load(Path::new(config))?;
    print!("{}", recording_transcriber::status(&cfg)?);
    Ok(ExitCode::SUCCESS)
}

#[cfg(feature = "owner-voice")]
fn enroll(config: &str, most: usize) -> Result<ExitCode> {
    let cfg = Config::load(Path::new(config))?;
    recording_transcriber::enroll(&cfg, most)?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(not(feature = "owner-voice"))]
fn enroll(_config: &str, _most: usize) -> Result<ExitCode> {
    anyhow::bail!("this build cannot learn the owner's voice (built without the cargo feature `owner-voice`)")
}
