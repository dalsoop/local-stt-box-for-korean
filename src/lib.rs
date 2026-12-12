//! Local STT Box for Korean — 설치(`init`), 점검(`doctor`), 서버 실행(`serve`), 폴더 워처(`watch`), 현황(`status`).
//!
//! 폴더 워처의 본체는 `crates/recording-transcriber` 라이브러리입니다. `watch` 와 `status` 는 그 라이브러리에
//! 이 저장소의 폴더(`incoming/`, `notes/`, `state/`)를 알려 주고 부릅니다.

pub mod client;
pub mod doctor;
pub mod init;
pub mod paths;
pub mod seen;
pub mod serve;
pub mod status;
pub mod watch;
