//! What the watcher keeps of speaker separation: the turn the server returns.
//! The separation itself is the server's (the local one was removed in 0.10.0).
//! The decoder that feeds the owner's voice embedding is in `decode`.

use serde::Deserialize;

#[cfg(feature = "owner-voice")]
pub use crate::decode::decode_mono;

#[derive(Deserialize, Clone)]
pub struct Turn {
    pub start: f64,
    pub end: f64,
    pub speaker: i32,
}
