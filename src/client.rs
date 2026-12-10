//! 받아쓰기 서버(HTTP) 호출.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use serde::de::DeserializeOwned;
use serde::Deserialize;

#[derive(Debug)]
pub enum ClientError {
    /// 서버에 닿지 않음. 파일 탓이 아니므로 다음 차례에 그대로 다시 시도합니다.
    Unavailable(String),
    /// 서버가 이 파일에 대해 오류를 돌려줌. `permanent` 면 다시 해도 소용없습니다.
    Failed { message: String, permanent: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Health {
    Ready,
    /// 서버는 떴지만 아직 모델을 올리는 중.
    NotReady,
    Unreachable(String),
}

pub struct Client {
    agent: ureq::Agent,
    base: String,
    timeout: Duration,
}

#[derive(Deserialize)]
struct HealthBody {
    #[serde(default)]
    ready: bool,
}

impl Client {
    /// `timeout` 은 요청 하나(보내기부터 응답 끝까지)를 기다리는 최대 시간입니다.
    pub fn new(server_url: &str, timeout: Duration) -> Result<Client> {
        let base = server_url.trim_end_matches('/').to_string();
        if !base.starts_with("http://") {
            bail!(
                "서버 주소는 http:// 로 시작해야 합니다: {server_url}\n\
                 (이 도구는 같은 컴퓨터나 집 안 네트워크의 서버만 부르며, https 는 지원하지 않습니다.)"
            );
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(timeout)
            .build();
        Ok(Client { agent, base, timeout })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub fn health(&self) -> Health {
        let url = format!("{}/health", self.base);
        match self.agent.get(&url).timeout(Duration::from_secs(5)).call() {
            Ok(response) => match serde_json::from_reader::<_, HealthBody>(response.into_reader()) {
                Ok(HealthBody { ready: true }) => Health::Ready,
                Ok(_) => Health::NotReady,
                Err(e) => Health::Unreachable(format!("/health 응답을 읽지 못했습니다: {e}")),
            },
            Err(ureq::Error::Status(code, _)) => {
                Health::Unreachable(format!("/health 가 {code} 을 돌려줬습니다"))
            }
            Err(ureq::Error::Transport(t)) => Health::Unreachable(t.to_string()),
        }
    }

    /// 녹음 파일을 `multipart/form-data` 의 `file` 항목으로 보내고 JSON 응답을 읽습니다.
    pub fn post_audio<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        data: &[u8],
        suffix: &str,
        fields: &[(&str, &str)],
    ) -> Result<T, ClientError> {
        // 서버는 파일 이름에서 확장자만 봅니다. 한글 이름은 보내지 않습니다.
        let (body, content_type) = multipart(fields, &format!("audio{suffix}"), data);
        let failed = |message: String, permanent| ClientError::Failed { message, permanent };
        let response = self
            .agent
            .post(&format!("{}{endpoint}", self.base))
            .set("Content-Type", &content_type)
            .send_bytes(&body)
            .map_err(|err| match err {
                ureq::Error::Status(code, response) => {
                    let detail: String =
                        response.into_string().unwrap_or_default().chars().take(200).collect();
                    failed(
                        format!("{endpoint} 가 {code} 을 돌려줬습니다. {detail}").trim().to_string(),
                        (400..500).contains(&code),
                    )
                }
                ureq::Error::Transport(t) => match t.kind() {
                    ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::Dns => {
                        ClientError::Unavailable(t.to_string())
                    }
                    _ => failed(
                        format!(
                            "{endpoint} 요청이 끝나지 않았습니다 (제한 시간 {}초): {t}",
                            self.timeout.as_secs()
                        ),
                        false,
                    ),
                },
            })?;
        serde_json::from_reader(response.into_reader())
            .map_err(|e| failed(format!("{endpoint} 응답을 읽지 못했습니다: {e}"), false))
    }
}

fn multipart(fields: &[(&str, &str)], filename: &str, data: &[u8]) -> (Vec<u8>, String) {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let boundary = format!("----local-stt-box-{nanos:x}-{:x}", std::process::id());
    let mut body = Vec::with_capacity(data.len() + 512);
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_body_has_fields_then_file() {
        let (body, content_type) = multipart(&[("language", "ko")], "audio.m4a", b"\x00AUDIO\xff");
        let boundary = content_type.strip_prefix("multipart/form-data; boundary=").unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("name=\"language\"\r\n\r\nko\r\n"));
        assert!(text.contains("name=\"file\"; filename=\"audio.m4a\"\r\n"));
        assert!(text.ends_with(&format!("\r\n--{boundary}--\r\n")));
        let needle = b"\r\n\r\n\x00AUDIO\xff\r\n--";
        assert!(body.windows(needle.len()).any(|w| w == needle), "파일 내용은 바이트 그대로");
    }

    #[test]
    fn rejects_non_http_urls() {
        assert!(Client::new("https://example.invalid", Duration::from_secs(1)).is_err());
        assert!(Client::new("127.0.0.1:9010", Duration::from_secs(1)).is_err());
        let client = Client::new("http://127.0.0.1:9010/", Duration::from_secs(1)).unwrap();
        assert_eq!(client.base_url(), "http://127.0.0.1:9010");
    }

    #[test]
    fn closed_port_is_unreachable_and_unavailable() {
        // 포트를 잡았다가 놓아, 아무도 듣지 않는 주소를 만듭니다.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let client = Client::new(&format!("http://127.0.0.1:{port}"), Duration::from_secs(2)).unwrap();
        assert!(matches!(client.health(), Health::Unreachable(_)));
        let result = client.post_audio::<serde_json::Value>("/v1/audio/diarize", b"x", ".m4a", &[]);
        assert!(matches!(result, Err(ClientError::Unavailable(_))));
    }
}
