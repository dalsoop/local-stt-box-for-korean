//! 테스트용 가짜 받아쓰기 서버. 그래픽카드나 모델 없이 돕니다.
//!
//! 파일 내용에 `SILENT` 가 있으면 말소리 없음, `BROKEN` 이면 415, `FLAKY` 면 500 을 돌려줍니다.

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
    if contains(body, b"BROKEN") {
        return (415, r#"{"detail":"unsupported audio"}"#.into());
    }
    if contains(body, b"FLAKY") {
        return (500, r#"{"detail":"diarization failed"}"#.into());
    }
    let silent = contains(body, b"SILENT");
    match path {
        "/v1/audio/speech/timestamps" if silent => (200, "[]".into()),
        "/v1/audio/speech/timestamps" => (200, r#"[{"start":0.0,"end":4.0}]"#.into()),
        "/v1/audio/diarize" => (
            200,
            r#"[{"start":0.0,"end":2.0,"speaker":0},{"start":2.0,"end":4.0,"speaker":1}]"#.into(),
        ),
        "/v1/audio/transcriptions" => {
            if !contains(body, b"name=\"language\"\r\n\r\nko\r\n") {
                return (422, r#"{"detail":"language=ko 가 없습니다"}"#.into());
            }
            (
                200,
                r#"{"duration":4.0,"segments":[],"words":[
                    {"start":0.2,"end":0.9,"word":" 여보세요"},
                    {"start":2.1,"end":2.6,"word":" 네"},
                    {"start":2.7,"end":3.5,"word":" 안녕하세요"}]}"#
                    .into(),
            )
        }
        _ => (404, "{}".into()),
    }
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
