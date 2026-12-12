//! The decoder that feeds the owner's voice embedding (symphonia). Built only
//! with the cargo feature `owner-voice`.

use std::fs::File;
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use sherpa_onnx::LinearResampler;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::probe::Hint;

/// Decodes an audio file to mono float samples at `rate`.
pub fn decode_mono(path: &Path, rate: i32) -> Result<Vec<f32>> {
    let source = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .format(&hint, source, &Default::default(), &Default::default())
        .context("unsupported container")?
        .format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("no audio track"))?;
    let track_id = track.id;
    // Room for the whole recording when the container states its length
    // (at most four hours, in case the stated length is wrong).
    let capacity = track
        .codec_params
        .n_frames
        .zip(track.codec_params.sample_rate)
        .map_or(0, |(frames, from)| frames * rate as u64 / u64::from(from.max(1)))
        .min(4 * 3600 * rate as u64) as usize;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .context("unsupported codec")?;

    // The resampler is flushed with the last block, so one block is held back.
    let mut resampler: Option<LinearResampler> = None;
    let mut held: Vec<f32> = Vec::new();
    let mut out: Vec<f32> = Vec::with_capacity(capacity);
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(DecodeError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(anyhow::Error::new(e).context("reading audio")),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(DecodeError::DecodeError(_)) => continue,
            Err(e) => return Err(anyhow::Error::new(e).context("decoding audio")),
        };
        let spec = *decoded.spec();
        let channels = spec.channels.count().max(1);
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buf.copy_interleaved_ref(decoded);
        let mono: Vec<f32> =
            buf.samples().chunks(channels).map(|c| c.iter().sum::<f32>() / channels as f32).collect();
        if spec.rate as i32 == rate {
            out.extend(mono);
            continue;
        }
        if resampler.is_none() {
            resampler = LinearResampler::create(spec.rate as i32, rate);
        }
        let Some(r) = &resampler else { bail!("no resampler for {} Hz", spec.rate) };
        if !held.is_empty() {
            out.extend(r.resample(&held, false));
        }
        held = mono;
    }
    if let Some(r) = &resampler {
        out.extend(r.resample(&held, true));
    }
    if out.is_empty() {
        bail!("no audio decoded");
    }
    Ok(out)
}
