//! 받아쓰기 서버가 준비됐는지 묻습니다 (`/health`). 녹음을 보내는 일은 워처 라이브러리가 합니다.

use std::time::Duration;

use anyhow::{bail, Result};
use serde::Deserialize;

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
                 (https 는 지원하지 않습니다.)"
            );
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(timeout)
            .build();
        Ok(Client { agent, base })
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_http_urls() {
        assert!(Client::new("https://example.invalid", Duration::from_secs(1)).is_err());
        assert!(Client::new("127.0.0.1:9010", Duration::from_secs(1)).is_err());
        let client = Client::new("http://127.0.0.1:9010/", Duration::from_secs(1)).unwrap();
        assert_eq!(client.base_url(), "http://127.0.0.1:9010");
    }

    #[test]
    fn closed_port_is_unreachable() {
        // 포트를 잡았다가 놓아, 아무도 듣지 않는 주소를 만듭니다.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let client = Client::new(&format!("http://127.0.0.1:{port}"), Duration::from_secs(2)).unwrap();
        assert!(matches!(client.health(), Health::Unreachable(_)));
    }
}
