//! Which speaker of a call is the owner of the phone.
//!
//! The owner is in nearly every call; everybody else changes. So the owner's
//! voice can be learnt from the calls themselves (`enroll`): every speaker of
//! a sample of calls gets a voice embedding, the one voice that recurs across
//! the calls of many different counterparts is the owner's, and the mean of
//! its embeddings is stored as the voiceprint. Only that one vector is kept;
//! the other speakers' embeddings exist in memory during the run and nowhere
//! else. A call is then labelled when one of its speakers is close to the
//! voiceprint and clearly closer than every other speaker; otherwise the note
//! keeps its numbered speakers.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};

use crate::diarize::{decode_mono, Turn};

const RATE: i32 = 16000;
/// Turns shorter than this are left out (back-channels carry little voice).
const MIN_TURN_SECS: f64 = 0.5;
/// A speaker with less speech than this gets no embedding.
const MIN_SPEECH_SECS: f64 = 3.0;
/// At most this much speech of a speaker is used.
const MAX_SPEECH_SECS: f64 = 40.0;
/// While the voiceprint is built: a call's closest speaker counts as the
/// owner's voice from this similarity on.
const BUILD_SIMILARITY: f32 = 0.45;

#[derive(Serialize, Deserialize)]
pub struct Voiceprint {
    /// File name of the embedding model the vector belongs to.
    pub model: String,
    /// Calls the voice was found in.
    pub calls: usize,
    pub embedding: Vec<f32>,
}

impl Voiceprint {
    /// `None` when there is no voiceprint yet.
    pub fn load(path: &Path, model: &Path) -> Result<Option<Voiceprint>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => bail!("reading the voiceprint: {}", e.kind()),
        };
        let vp: Voiceprint = toml::from_str(&text).context("parsing the voiceprint")?;
        if vp.model != model_name(model) {
            bail!("the voiceprint was made with another embedding model: enroll again");
        }
        Ok(Some(vp))
    }
}

pub fn model_name(model: &Path) -> String {
    model.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub struct Embedder(SpeakerEmbeddingExtractor);

impl Embedder {
    pub fn load(model: &Path, threads: i32) -> Result<Embedder> {
        let config = SpeakerEmbeddingExtractorConfig {
            model: Some(model.to_string_lossy().into()),
            num_threads: threads,
            ..Default::default()
        };
        SpeakerEmbeddingExtractor::create(&config)
            .map(Embedder)
            .ok_or_else(|| anyhow!("loading the speaker embedding model failed"))
    }

    /// One unit-length embedding per speaker that has enough speech.
    pub fn speakers(&self, path: &Path, turns: &[Turn]) -> Result<BTreeMap<i32, Vec<f32>>> {
        let samples = decode_mono(path, RATE)?;
        let mut speech: BTreeMap<i32, Vec<f32>> = BTreeMap::new();
        let limit = (MAX_SPEECH_SECS * RATE as f64) as usize;
        for t in turns.iter().filter(|t| t.end - t.start >= MIN_TURN_SECS) {
            let from = ((t.start.max(0.0) * RATE as f64) as usize).min(samples.len());
            let to = ((t.end.max(0.0) * RATE as f64) as usize).min(samples.len());
            let buf = speech.entry(t.speaker).or_default();
            let room = limit.saturating_sub(buf.len());
            buf.extend_from_slice(&samples[from..to.min(from + room)]);
        }
        let mut out = BTreeMap::new();
        for (speaker, audio) in speech {
            if (audio.len() as f64) < MIN_SPEECH_SECS * RATE as f64 {
                continue;
            }
            let stream = self.0.create_stream().ok_or_else(|| anyhow!("no embedding stream"))?;
            stream.accept_waveform(RATE, &audio);
            stream.input_finished();
            if let Some(e) = self.0.compute(&stream) {
                out.insert(speaker, unit(e));
            }
        }
        Ok(out)
    }
}

fn unit(mut v: Vec<f32>) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
    v
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The speaker that is the owner: the one closest to the voiceprint, when it
/// is at least `min_similarity` close and `min_margin` closer than the next.
pub fn pick(
    speakers: &BTreeMap<i32, Vec<f32>>,
    voiceprint: &[f32],
    min_similarity: f32,
    min_margin: f32,
) -> Option<i32> {
    let mut scored: Vec<(f32, i32)> = speakers.iter().map(|(s, e)| (dot(e, voiceprint), *s)).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (best, speaker) = *scored.first()?;
    let clear = scored.get(1).is_none_or(|(next, _)| best - next >= min_margin);
    (best >= min_similarity && clear).then_some(speaker)
}

/// What `build` found, in numbers only.
pub struct Built {
    pub voiceprint: Vec<f32>,
    /// Calls whose closest speaker is the voice (similarity `BUILD_SIMILARITY` or more).
    pub calls_with_voice: usize,
    /// The median, over all calls, of the closest speaker's similarity.
    pub median_similarity: f32,
}

/// The voice that recurs across the calls. `calls` holds each call's speaker
/// embeddings (unit length). `None` when there is nothing to build from.
pub fn build(calls: &[Vec<Vec<f32>>]) -> Option<Built> {
    let all: Vec<(usize, &Vec<f32>)> =
        calls.iter().enumerate().flat_map(|(i, c)| c.iter().map(move |e| (i, e))).collect();
    // Start from the embedding that the other calls agree with most: the
    // median, over the other calls, of their closest speaker's similarity.
    let mut start: Option<(f32, &Vec<f32>)> = None;
    for (call, candidate) in &all {
        let mut closest: Vec<f32> = calls
            .iter()
            .enumerate()
            .filter(|(i, c)| i != call && !c.is_empty())
            .map(|(_, c)| c.iter().map(|e| dot(e, candidate)).fold(f32::MIN, f32::max))
            .collect();
        if closest.is_empty() {
            continue;
        }
        closest.sort_by(f32::total_cmp);
        let median = closest[closest.len() / 2];
        if start.is_none_or(|(best, _)| median > best) {
            start = Some((median, candidate));
        }
    }
    let mut centre = start?.1.clone();
    fn closest_in<'a>(call: &'a [Vec<f32>], centre: &[f32]) -> Option<(f32, &'a Vec<f32>)> {
        call.iter().map(|e| (dot(e, centre), e)).max_by(|a, b| a.0.total_cmp(&b.0))
    }
    let mut calls_with_voice = 0;
    for _ in 0..5 {
        let members: Vec<&Vec<f32>> = calls
            .iter()
            .filter_map(|c| closest_in(c, &centre))
            .filter(|(sim, _)| *sim >= BUILD_SIMILARITY)
            .map(|(_, e)| e)
            .collect();
        if members.is_empty() {
            return None;
        }
        calls_with_voice = members.len();
        let mut mean = vec![0f32; centre.len()];
        for m in &members {
            mean.iter_mut().zip(m.iter()).for_each(|(a, b)| *a += b);
        }
        centre = unit(mean);
    }
    let mut tops: Vec<f32> = calls.iter().filter_map(|c| closest_in(c, &centre)).map(|(sim, _)| sim).collect();
    tops.sort_by(f32::total_cmp);
    let median_similarity = *tops.get(tops.len() / 2)?;
    Some(Built { voiceprint: centre, calls_with_voice, median_similarity })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f32, y: f32, z: f32) -> Vec<f32> {
        unit(vec![x, y, z])
    }

    #[test]
    fn the_owner_is_the_close_and_clearly_closest_speaker() {
        let voiceprint = v(1.0, 0.0, 0.0);
        let mut speakers = BTreeMap::new();
        speakers.insert(3, v(0.9, 0.3, 0.0));
        speakers.insert(5, v(0.1, 1.0, 0.0));
        assert_eq!(pick(&speakers, &voiceprint, 0.6, 0.2), Some(3));
        // Two speakers both close: no label rather than a wrong one.
        speakers.insert(5, v(0.9, 0.35, 0.0));
        assert_eq!(pick(&speakers, &voiceprint, 0.6, 0.2), None);
        // Nobody close enough (the owner did not speak, or was not separated).
        let mut far = BTreeMap::new();
        far.insert(1, v(0.3, 1.0, 0.0));
        assert_eq!(pick(&far, &voiceprint, 0.6, 0.2), None);
        assert_eq!(pick(&BTreeMap::new(), &voiceprint, 0.6, 0.2), None);
        // A single speaker needs no margin.
        let mut one = BTreeMap::new();
        one.insert(1, v(0.95, 0.1, 0.0));
        assert_eq!(pick(&one, &voiceprint, 0.6, 0.2), Some(1));
    }

    #[test]
    fn the_voice_that_recurs_across_calls_is_found() {
        // The owner (near the x axis) is in every call; each counterpart is somewhere else.
        let calls: Vec<Vec<Vec<f32>>> = (0..12)
            .map(|i| {
                let a = i as f32;
                vec![v(1.0, 0.05 * a.sin(), 0.05 * a.cos()), v(0.1, a.cos(), a.sin())]
            })
            .collect();
        let built = build(&calls).unwrap();
        assert!(dot(&built.voiceprint, &v(1.0, 0.0, 0.0)) > 0.99);
        assert_eq!(built.calls_with_voice, 12);
        assert!(built.median_similarity > 0.95);
        assert!(build(&[]).is_none());
    }
}
