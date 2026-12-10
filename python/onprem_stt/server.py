"""Local STT Box for Korean — 한국어 받아쓰기와 화자 구분을 해 주는 로컬 HTTP 서버.

Endpoints (OpenAI-compatible request shape):
  - GET  /health
  - POST /v1/audio/transcriptions      받아쓰기: duration, segments, words (단어별 시각)
  - POST /v1/audio/diarize             화자 구분: 화자별 start / end / speaker
  - POST /v1/audio/speech/timestamps   말소리 구간: start / end

Models: Cohere Transcribe 2.0 (받아쓰기) + NVIDIA Nemotron 3 Diarization (화자 구분).
Runs on a single NVIDIA GPU. Long recordings are transcribed a few 35-second pieces at a time,
so GPU memory does not grow with the length of the recording.
Set HF_HUB_OFFLINE=1 to run fully offline once the models are downloaded.
"""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
import threading
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

import av
import numpy as np
import soundfile as sf
import torch
import uvicorn
from fastapi import FastAPI, File, Form, HTTPException, UploadFile
from transformers import AutoModelForSpeechSeq2Seq, AutoProcessor

MODEL_PATH = os.environ.get("COHERE_MODEL_PATH", "CohereLabs/cohere-transcribe-2.0")
NEMO_SPEECH_BIN = os.environ.get("NEMO_SPEECH_BIN", "nemo-speech")
DIAR_MODEL_PATH = os.environ.get("DIAR_MODEL_PATH", "")
HOST = os.environ.get("UVICORN_HOST", "127.0.0.1")
PORT = int(os.environ.get("UVICORN_PORT", "9010"))

# A long recording becomes many pieces of about 35 seconds (one batch row each). Only this many rows
# go to the GPU at a time: sending every row at once took 18 GB for a one-hour call.
ROWS_PER_BATCH = 8

_gpu_lock = threading.Lock()
_state: dict[str, Any] = {}


def decode_to_wav16k(raw_bytes: bytes, suffix: str) -> tuple[str, float]:
    """Decode any audio container (m4a/mp3/wav/ogg) into a 16kHz mono PCM16 temp WAV."""
    in_fd, in_path = tempfile.mkstemp(suffix=suffix or ".bin")
    out_fd, out_path = tempfile.mkstemp(suffix=".wav")
    os.close(in_fd)
    os.close(out_fd)
    try:
        Path(in_path).write_bytes(raw_bytes)
        try:
            container = av.open(in_path)
            if not container.streams.audio:
                raise ValueError("no audio stream")
            resampler = av.AudioResampler(format="s16", layout="mono", rate=16000)
            chunks = []
            for frame in container.decode(audio=0):
                for resampled in resampler.resample(frame):
                    chunks.append(resampled.to_ndarray().reshape(-1))
            container.close()
        except Exception as exc:
            if os.path.exists(out_path):
                os.unlink(out_path)
            raise HTTPException(status_code=415, detail="unsupported audio") from exc
        if not chunks:
            sf.write(out_path, np.zeros(1600, dtype=np.int16), 16000, subtype="PCM_16")
            return out_path, 0.1
        pcm = np.concatenate(chunks)
        sf.write(out_path, pcm, 16000, subtype="PCM_16")
        return out_path, float(len(pcm)) / 16000.0
    finally:
        if os.path.exists(in_path):
            os.unlink(in_path)


def run_diarize(wav_path: str) -> list[dict[str, Any]]:
    """Run NVIDIA Nemotron 3 Diarization via the nemo-speech CLI."""
    cmd = [NEMO_SPEECH_BIN, "diarize", wav_path, "--format", "json"]
    if DIAR_MODEL_PATH:
        cmd.extend(["--model", DIAR_MODEL_PATH])
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=600)
    if proc.returncode != 0:
        raise RuntimeError(f"nemo-speech diarize exited {proc.returncode}")
    data = json.loads(proc.stdout)
    segs = data.get("segments", [])
    return [
        {"start": float(s["start"]), "end": float(s["end"]), "speaker": int(s["speaker"])}
        for s in segs
    ]


def transcribe_words(wav_path: str, language: str) -> list[dict[str, Any]]:
    """Transcribe one recording into words with start and end times (seconds from the start)."""
    processor = _state["processor"]
    model = _state["model"]
    inputs = processor.apply_transcription_request(wav_path, language=language)
    feature_extractor = processor.feature_extractor
    hop_seconds = feature_extractor.hop_length / feature_extractor.sampling_rate
    words: list[dict[str, Any]] = []
    offset = 0.0
    try:
        for first in range(0, len(inputs["audio_chunk_index"]), ROWS_PER_BATCH):
            rows = slice(first, first + ROWS_PER_BATCH)
            mask = inputs["attention_mask"][rows].to(model.device)
            with torch.inference_mode():
                outputs = model.generate(
                    input_features=inputs["input_features"][rows].to(model.device, dtype=model.dtype),
                    attention_mask=mask,
                    decoder_input_ids=inputs["decoder_input_ids"][rows].to(model.device),
                    return_alignment_logits=True,
                )
            texts = processor.decode(outputs.sequences, skip_special_tokens=True)
            # Without `audio_chunk_index` every row is timed from its own start; the rows are laid end to end here.
            timed_rows = processor.align_word_timestamps(texts, outputs.alignment_logits, mask, language=language)
            for timed, row_seconds in zip(timed_rows, (mask.sum(-1) * hop_seconds).tolist()):
                for chunk in timed.get("chunks", []):
                    text = (chunk.get("text") or "").strip()
                    ts = chunk.get("timestamp")
                    if not text or not ts or ts[0] is None or ts[1] is None:
                        continue
                    # Leading space matches OpenAI Whisper word token convention
                    words.append(
                        {
                            "start": round(offset + float(ts[0]), 2),
                            "end": round(offset + float(ts[1]), 2),
                            "word": f" {text}",
                        }
                    )
                offset += row_seconds
            del outputs
    finally:
        # Hand cached GPU memory back so the idle server stays at the size of the model.
        torch.cuda.empty_cache()
    return words


@asynccontextmanager
async def lifespan(_app: FastAPI):
    offline = bool(os.environ.get("HF_HUB_OFFLINE"))
    processor = AutoProcessor.from_pretrained(MODEL_PATH, local_files_only=offline)
    model = (
        AutoModelForSpeechSeq2Seq.from_pretrained(
            MODEL_PATH,
            dtype=torch.bfloat16,
            local_files_only=offline,
        )
        .to("cuda")
        .eval()
    )
    _state["processor"] = processor
    _state["model"] = model
    yield
    _state.clear()
    if torch.cuda.is_available():
        torch.cuda.empty_cache()


app = FastAPI(title="local-stt-box-for-korean", lifespan=lifespan)


@app.get("/health")
def health():
    return {"status": "ok", "ready": "model" in _state}


@app.post("/v1/audio/speech/timestamps")
async def speech_timestamps(file: UploadFile = File(...), threshold: str = Form("0.5")):
    raw = await file.read()
    suffix = Path(file.filename or "audio.bin").suffix
    wav_path, _dur = decode_to_wav16k(raw, suffix)
    try:
        with _gpu_lock:
            segs = run_diarize(wav_path)
        return [{"start": s["start"], "end": s["end"]} for s in segs]
    finally:
        if os.path.exists(wav_path):
            os.unlink(wav_path)


@app.post("/v1/audio/diarize")
async def diarize(file: UploadFile = File(...)):
    raw = await file.read()
    suffix = Path(file.filename or "audio.bin").suffix
    wav_path, _dur = decode_to_wav16k(raw, suffix)
    try:
        with _gpu_lock:
            return run_diarize(wav_path)
    finally:
        if os.path.exists(wav_path):
            os.unlink(wav_path)


@app.post("/v1/audio/transcriptions")
async def transcriptions(
    file: UploadFile = File(...),
    language: str = Form("ko"),
):
    raw = await file.read()
    suffix = Path(file.filename or "audio.bin").suffix
    wav_path, duration = decode_to_wav16k(raw, suffix)
    try:
        with _gpu_lock:
            words = transcribe_words(wav_path, language or "ko")
        segments = []
        cur_words: list[str] = []
        cur_start: float | None = None
        cur_end: float = 0.0
        for word in words:
            ws, we, text = word["start"], word["end"], word["word"].strip()
            if cur_start is None:
                cur_start = ws
            elif ws - cur_end > 1.5 or (cur_end - cur_start) > 15.0:
                segments.append(
                    {
                        "start": cur_start,
                        "end": cur_end,
                        "text": " ".join(cur_words),
                        "avg_logprob": 0.0,
                    }
                )
                cur_words = []
                cur_start = ws
            cur_words.append(text)
            cur_end = we
        if cur_words and cur_start is not None:
            segments.append(
                {
                    "start": cur_start,
                    "end": cur_end,
                    "text": " ".join(cur_words),
                    "avg_logprob": 0.0,
                }
            )
        return {"duration": duration, "segments": segments, "words": words}
    finally:
        if os.path.exists(wav_path):
            os.unlink(wav_path)


def main() -> None:
    uvicorn.run(app, host=HOST, port=PORT, log_level="warning")


if __name__ == "__main__":
    main()
