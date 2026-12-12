//! 테스트용 가짜 받아쓰기 서버. 그래픽카드나 모델 없이 돕니다.
//!
//! `/v1/audio/transcriptions` 만 답합니다. 파일 내용에 `SILENT` 가 있으면 말소리 없음(화자 구간 없음),
//! `BROKEN` 이면 415, `FLAKY` 면 500 을 돌려줍니다. 그 밖에는 단어와 화자 구간을 함께 돌려줍니다.

#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tiny_http::{Header, Method, Response, Server};

/// 받은 POST 요청의 (경로, 본문).
pub type Calls = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

pub struct FakeServer {
    pub url: String,
    pub calls: Calls,
    pub ready: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn answer(path: &str, body: &[u8]) -> (u16, String) {
    if path != "/v1/audio/transcriptions" {
        return (404, "{}".into());
    }
    if contains(body, b"BROKEN") {
        return (415, r#"{"detail":"unsupported audio"}"#.into());
    }
    if contains(body, b"FLAKY") {
        return (500, r#"{"detail":"diarization failed"}"#.into());
    }
    // 워처는 녹음 하나를 요청 한 번으로 보냅니다: 한국어, 화자 구간도 함께.
    for field in ["name=\"language\"\r\n\r\nko\r\n", "name=\"speakers\"\r\n\r\ntrue\r\n"] {
        if !contains(body, field.as_bytes()) {
            return (422, r#"{"detail":"language=ko 또는 speakers=true 가 없습니다"}"#.into());
        }
    }
    if contains(body, b"SILENT") {
        // 화자 구간이 하나도 없으면 말소리가 없는 녹음입니다. 서버는 받아쓰지 않습니다.
        return (200, r#"{"duration":3.0,"segments":[],"words":[],"engine":"fake-engine/1","speaker_turns":[]}"#.into());
    }
    (
        200,
        r#"{"duration":4.0,"engine":"fake-engine/1",
            "segments":[
                {"start":0.2,"end":0.9,"text":"여보세요","avg_logprob":0.0},
                {"start":2.1,"end":3.5,"text":"네 안녕하세요","avg_logprob":0.0}],
            "words":[
                {"start":0.2,"end":0.9,"word":" 여보세요"},
                {"start":2.1,"end":2.6,"word":" 네"},
                {"start":2.7,"end":3.5,"word":" 안녕하세요"}],
            "speaker_turns":[
                {"start":0.0,"end":2.0,"speaker":0},
                {"start":2.0,"end":4.0,"speaker":1}]}"#
            .into(),
    )
}

impl FakeServer {
    pub fn start() -> FakeServer {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let ready = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let (calls2, ready2, stop2) = (calls.clone(), ready.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                let Ok(Some(mut request)) = server.recv_timeout(Duration::from_millis(20)) else {
                    continue;
                };
                let path = request.url().to_string();
                let (code, text) = if *request.method() == Method::Get {
                    let ready = ready2.load(Ordering::SeqCst);
                    (200, format!(r#"{{"status":"ok","ready":{ready}}}"#))
                } else {
                    let mut body = Vec::new();
                    request.as_reader().read_to_end(&mut body).unwrap();
                    let result = answer(&path, &body);
                    calls2.lock().unwrap().push((path, body));
                    result
                };
                let header = Header::from_bytes("Content-Type", "application/json").unwrap();
                let _ = request.respond(Response::from_string(text).with_status_code(code).with_header(header));
            }
        });
        FakeServer { url, calls, ready, stop, thread: Some(thread) }
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    pub fn paths(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|(p, _)| p.clone()).collect()
    }

    pub fn calls_containing(&self, needle: &[u8]) -> usize {
        self.calls.lock().unwrap().iter().filter(|(_, body)| contains(body, needle)).count()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
