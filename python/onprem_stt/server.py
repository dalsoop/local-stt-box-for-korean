"""Local STT Box for Korean — 한국어 받아쓰기와 화자 구분을 해 주는 로컬 HTTP 서버.

Endpoints (OpenAI-compatible request shape):
  - GET  /health                       상태와 엔진 이름
  - POST /v1/audio/transcriptions      받아쓰기: duration, segments, words (단어별 시각).
                                       speakers=true 를 함께 보내면 화자 구간(speaker_turns)도 한 번에 돌려준다
  - POST /v1/audio/diarize             화자 구분: 화자별 start / end / speaker
  - POST /v1/audio/speech/timestamps   말소리 구간: start / end

Models: Cohere Transcribe 2.0 (받아쓰기) + NVIDIA Nemotron 3 Diarization (화자 구분).
Runs on a single NVIDIA GPU. A long recording is handled in windows of about ten minutes, each cut at a quiet
moment, and each window a few 35-second pieces at a time: neither GPU memory nor main memory grows with the
length of the recording, and /health keeps answering while a long recording is being handled.
Set HF_HUB_OFFLINE=1 to run fully offline once the models are downloaded.
"""

from __future__ import annotations

import ctypes
import gc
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

# What a note records as its maker (the watcher writes it into the note's header). Change the part after the slash
# whenever a change here can change a transcript, so that notes of an earlier revision can be found and redone.
ENGINE = "cohere-transcribe-2.0+nemotron-3-diarization/r4"

_gpu_lock = threading.Lock()
_state: dict[str, Any] = {}


try:
    _libc = ctypes.CDLL("libc.so.6")
except OSError:  # not glibc
    _libc = None


def release_memory() -> None:
    """Give freed heap memory back to the system.

    glibc keeps freed memory inside the process: after the model is loaded (its weights pass through CPU memory on the
    way to the GPU) and after every long recording (raw bytes, decoded audio and features, about 1 GB for two hours)
    the process kept about 5 GB it no longer used. On a machine that limits the server's memory, that idle memory
    slowed the server until it stopped answering (seen with a recording of 1 h 51 min).
    """
    gc.collect()
    if _libc is not None:
        _libc.malloc_trim(0)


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
    """Run NVIDIA Nemotron 3 Diarization (Sortformer) via nemo-speech CLI."""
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


# The processor turns a whole recording into features at once, which took 5.7 GB of extra memory for a 1 h 51 min
# recording and stalled the server on a machine with a memory limit. A recording is therefore handed to it in
# windows of about WINDOW_SECS, each cut at the quietest 100 ms of its last CUT_SEARCH_SECS so that no word is split.
WINDOW_SECS = 600
CUT_SEARCH_SECS = 5.0


def window_bounds(audio: np.ndarray, rate: int) -> list[tuple[int, int]]:
    """(start, end) sample positions of the windows, each ending at a quiet point."""
    total = len(audio)
    size = int(WINDOW_SECS * rate)
    if total <= size:
        return [(0, total)]
    frame = int(0.1 * rate)
    search = int(CUT_SEARCH_SECS * rate)
    bounds, start = [], 0
    while total - start > size:
        lo, hi = start + size - search, start + size
        seg = audio[lo:hi].astype(np.float32)
        frames = seg[: len(seg) // frame * frame].reshape(-1, frame)
        quiet = int(np.argmin((frames * frames).mean(axis=1)))
        cut = lo + quiet * frame + frame // 2
        bounds.append((start, cut))
        start = cut
    bounds.append((start, total))
    return bounds


def transcribe_window(path: str, language: str, offset: float) -> list[dict[str, Any]]:
    """Words of one window file, timed from the start of the whole recording (offset seconds)."""
    processor = _state["processor"]
    model = _state["model"]
    inputs = processor.apply_transcription_request(path, language=language)
    feature_extractor = processor.feature_extractor
    hop_seconds = feature_extractor.hop_length / feature_extractor.sampling_rate
    words: list[dict[str, Any]] = []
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
    del inputs
    return words


def transcribe_words(wav_path: str, language: str) -> list[dict[str, Any]]:
    """Transcribe one recording into words with start and end times (seconds from the start)."""
    audio, rate = sf.read(wav_path, dtype="int16")
    words: list[dict[str, Any]] = []
    try:
        for start, end in window_bounds(audio, rate):
            fd, part = tempfile.mkstemp(suffix=".wav")
            os.close(fd)
            try:
                sf.write(part, audio[start:end], rate, subtype="PCM_16")
                words.extend(transcribe_window(part, language, start / rate))
            finally:
                os.unlink(part)
                release_memory()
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
    release_memory()
    yield
    _state.clear()
    if torch.cuda.is_available():
        torch.cuda.empty_cache()


app = FastAPI(title="local-stt-box-for-korean", lifespan=lifespan)


@app.get("/health")
def health():
    return {"status": "ok", "ready": "model" in _state, "engine": ENGINE}


# The three routes are plain functions, so FastAPI runs them in its worker threads and the event loop stays free:
# /health answers while a long recording is being handled (as `async def` they blocked the loop for the whole
# request). _gpu_lock keeps one recording on the GPU at a time.
@app.post("/v1/audio/speech/timestamps")
def speech_timestamps(file: UploadFile = File(...), threshold: str = Form("0.5")):
    raw = file.file.read()
    suffix = Path(file.filename or "audio.bin").suffix
    wav_path, _dur = decode_to_wav16k(raw, suffix)
    try:
        with _gpu_lock:
            segs = run_diarize(wav_path)
        return [{"start": s["start"], "end": s["end"]} for s in segs]
    finally:
        if os.path.exists(wav_path):
            os.unlink(wav_path)
        release_memory()


@app.post("/v1/audio/diarize")
def diarize(file: UploadFile = File(...)):
    raw = file.file.read()
    suffix = Path(file.filename or "audio.bin").suffix
    wav_path, _dur = decode_to_wav16k(raw, suffix)
    try:
        with _gpu_lock:
            return run_diarize(wav_path)
    finally:
        if os.path.exists(wav_path):
            os.unlink(wav_path)
        release_memory()


@app.post("/v1/audio/transcriptions")
def transcriptions(
    file: UploadFile = File(...),
    language: str = Form("ko"),
    speakers: str = Form(""),
):
    raw = file.file.read()
    suffix = Path(file.filename or "audio.bin").suffix
    wav_path, duration = decode_to_wav16k(raw, suffix)
    try:
        with _gpu_lock:
            # `speakers=true`: one request gives the watcher everything for a note. The speakers are separated first;
            # a recording without any speech is not transcribed at all (the model would otherwise be asked to
            # transcribe silence), and the turns come back with the words.
            turns = run_diarize(wav_path) if speakers.lower() == "true" else None
            words = transcribe_words(wav_path, language or "ko") if turns is None or turns else []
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
        body: dict[str, Any] = {"duration": duration, "segments": segments, "words": words, "engine": ENGINE}
        if turns is not None:
            body["speaker_turns"] = turns
        return body
    finally:
        if os.path.exists(wav_path):
            os.unlink(wav_path)
        release_memory()


def main() -> None:
    uvicorn.run(app, host=HOST, port=PORT, log_level="warning")


if __name__ == "__main__":
    main()
