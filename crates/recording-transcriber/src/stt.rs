//! Client for the local speech-to-text server (speaches).

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::blocking::multipart::{Form, Part};
use reqwest::blocking::{Client, Response};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::config::Config;

/// A failed attempt. `code` is one of the error codes of spec 6.1; `detail`
/// never holds a file name or text, only what kind of answer came back.
pub struct Failure {
    pub code: &'static str,
    pub detail: String,
}

impl Failure {
    pub fn new(code: &'static str, detail: impl Into<String>) -> Failure {
        Failure { code, detail: detail.into() }
    }

    /// Only undecodable audio is permanent (spec F2); everything else is retried.
    pub fn permanent(&self) -> bool {
        self.code == "bad_audio"
    }
}

#[derive(Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub avg_logprob: Option<f64>,
}

#[derive(Deserialize)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub word: String,
}

#[derive(Deserialize, Default)]
pub struct Transcript {
    pub duration: Option<f64>,
    #[serde(default)]
    pub segments: Vec<Segment>,
    #[serde(default)]
    pub words: Option<Vec<Word>>,
    /// Who spoke when, when the transcription was asked for it (`speakers`)
    /// and the server can give it. An empty list: the server found no speech
    /// and did not transcribe.
    #[serde(default)]
    pub speaker_turns: Option<Vec<crate::diarize::Turn>>,
    /// What produced the transcript, as the server names itself.
    #[serde(default)]
    pub engine: Option<String>,
}

pub struct Stt<'a> {
    client: Client,
    cfg: &'a Config,
}

impl<'a> Stt<'a> {
    pub fn new(cfg: &'a Config) -> Result<Stt<'a>> {
        let client = Client::builder()
            .timeout(Duration::from_secs(cfg.request_timeout_secs))
            .connect_timeout(Duration::from_secs(10))
            // Audio goes to the local server only (R10): no proxy, no redirect.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building http client")?;
        Ok(Stt { client, cfg })
    }

    /// One request for everything a note needs: the server separates the
    /// speakers first, transcribes only when it found speech, and returns
    /// both (`speakers=true`).
    pub fn transcribe(&self, path: &Path) -> Result<Transcript, Failure> {
        // The word list is read for every request, so an edit needs no restart.
        // One term per line; `#` lines are comments; no file means no hotwords.
        let list = std::fs::read_to_string(&self.cfg.hotwords_file).unwrap_or_default();
        let hotwords: Vec<&str> =
            list.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        let mut form = audio_form(path)?
            .text("model", self.cfg.model.clone())
            .text("language", "ko")
            .text("response_format", "verbose_json")
            .text("timestamp_granularities[]", "segment")
            .text("timestamp_granularities[]", "word")
            .text("without_timestamps", "false")
            .text("temperature", "0");
        if !hotwords.is_empty() {
            form = form.text("hotwords", hotwords.join(", "));
        }
        form = form.text("speakers", "true");
        self.post("/v1/audio/transcriptions", form)
    }

    /// Speaker turns without a transcript: `enroll` only (feature `owner-voice`).
    #[cfg_attr(not(feature = "owner-voice"), allow(dead_code))]
    pub fn diarize(&self, path: &Path) -> Result<Vec<crate::diarize::Turn>, Failure> {
        let form = audio_form(path)?;
        self.post("/v1/audio/diarize", form)
    }

    fn post<T: DeserializeOwned>(&self, route: &str, form: Form) -> Result<T, Failure> {
        let url = format!("{}{}", self.cfg.server_url.trim_end_matches('/'), route);
        let resp: Response = self.client.post(url).multipart(form).send().map_err(|e| {
            // No answer at all: either too slow or not reachable.
            if e.is_timeout() {
                Failure::new("timeout", "request timed out")
            } else {
                Failure::new("server_unreachable", "no answer from the server")
            }
        })?;
        let status = resp.status();
        if status == StatusCode::UNSUPPORTED_MEDIA_TYPE {
            // The server's answer for a file it cannot decode as audio.
            return Err(Failure::new("bad_audio", "http 415"));
        }
        if !status.is_success() {
            return Err(Failure::new("server_error", format!("http {}", status.as_u16())));
        }
        resp.json().map_err(|e| {
            if e.is_timeout() {
                Failure::new("timeout", "response timed out")
            } else {
                Failure::new("server_error", "unreadable response")
            }
        })
    }
}

/// The audio part, under a neutral name so that the server's logs never see
/// the recording's own file name.
fn audio_form(path: &Path) -> Result<Form, Failure> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("bin").to_ascii_lowercase();
    let part = Part::file(path)
        .map_err(|e| Failure::new("io_error", format!("reading recording: {}", e.kind())))?
        .file_name(format!("audio.{ext}"));
    Ok(Form::new().part("file", part))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn test_config(server_url: String) -> Config {
        let toml = format!(
            r#"
call_mirror = "/tmp/rt-stt-test/call"
voice_mirror = "/tmp/rt-stt-test/voice"
archive_dir = "/tmp/rt-stt-test/archive"
notes_dir = "/tmp/rt-stt-test/notes"
index_path = "/tmp/rt-stt-test/index/index.sqlite"
server_url = "{server_url}"
model = "test-model"
hotwords_file = "/tmp/rt-stt-test/hotwords.txt"

"#
        );
        toml::from_str(&toml).unwrap()
    }

    fn serve_once(status: &str, body: &str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_string();
        let body = body.to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            req
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn diarize_posts_audio_and_parses_turns() {
        let tmp = std::env::temp_dir().join(format!("rt-diarize-test-{}.m4a", std::process::id()));
        std::fs::write(&tmp, b"fake-audio").unwrap();

        let (url, handle) = serve_once(
            "200 OK",
            r#"[{"start": 0.0, "end": 1.0, "speaker": 1}, {"start": 1.0, "end": 2.5, "speaker": 0}]"#,
        );
        let cfg = test_config(url);
        let stt = Stt::new(&cfg).unwrap();
        let turns = stt.diarize(&tmp).unwrap_or_else(|e| panic!("unexpected failure: {}", e.detail));
        let req = handle.join().unwrap();

        assert!(req.starts_with("POST /v1/audio/diarize "));
        assert_eq!(turns.len(), 2);
        assert_eq!((turns[0].start, turns[0].end, turns[0].speaker), (0.0, 1.0, 1));
        assert_eq!((turns[1].start, turns[1].end, turns[1].speaker), (1.0, 2.5, 0));

        let (err_url, err_handle) = serve_once("500 Internal Server Error", "{}");
        let err_cfg = test_config(err_url);
        let err_stt = Stt::new(&err_cfg).unwrap();
        let err = err_stt.diarize(&tmp).err().expect("expected error on 500");
        let _ = err_handle.join().unwrap();
        assert_eq!(err.code, "server_error");

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn one_request_asks_for_the_speakers_too() {
        let tmp = std::env::temp_dir().join(format!("rt-transcribe-test-{}.m4a", std::process::id()));
        std::fs::write(&tmp, b"fake-audio").unwrap();
        let (url, handle) = serve_once(
            "200 OK",
            r#"{"duration": 2.5, "segments": [], "words": [], "engine": "e/r1", "speaker_turns": [{"start": 0.0, "end": 1.0, "speaker": 0}]}"#,
        );
        let cfg = test_config(url);
        let t = Stt::new(&cfg).unwrap().transcribe(&tmp).unwrap_or_else(|e| panic!("unexpected failure: {}", e.detail));
        let req = handle.join().unwrap();
        assert!(req.starts_with("POST /v1/audio/transcriptions "));
        assert!(req.contains("name=\"speakers\"\r\n\r\ntrue"), "{req}");
        assert_eq!(t.speaker_turns.map(|turns| turns.len()), Some(1));
        assert_eq!(t.engine.as_deref(), Some("e/r1"));
        let _ = std::fs::remove_file(&tmp);
    }
}
