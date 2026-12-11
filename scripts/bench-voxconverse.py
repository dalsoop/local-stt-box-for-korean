#!/usr/bin/env python3
"""공개 대화 음성(VoxConverse 개발 세트 216건)으로 화자 구분의 오류율(DER)을 측정합니다.

서버가 켜져 있어야 합니다. pyarrow, numpy, scipy 가 필요해서 uv 로 실행합니다. 음성 데이터 약 2.3 GB 를 받습니다.

    uv run --no-project --with pyarrow --with numpy --with scipy python scripts/bench-voxconverse.py
    uv run ... python scripts/bench-voxconverse.py http://127.0.0.1:9010 ./voxconverse --limit 10

측정 방법: 시간을 0.01초 단위로 나누고, 정답 화자와 서버가 구분한 화자를 가장 많이 겹치도록 짝지은 뒤,
놓친 말(missed), 말이 없는데 있다고 한 것(false alarm), 다른 화자로 붙인 것(confusion)의 시간을 더해
정답에서 사람이 말한 시간으로 나눕니다. 정답 구간의 시작과 끝 앞뒤 0.25초는 계산에서 뺍니다.
겹쳐 말한 구간도 계산에 넣습니다. 다른 도구로 계산한 값과는 조금 다를 수 있습니다.
"""

import glob
import json
import os
import subprocess
import sys
import tempfile
import time

import numpy as np
import pyarrow.parquet as pq
from scipy.optimize import linear_sum_assignment

BASE = "https://huggingface.co/datasets/diarizers-community/voxconverse/resolve/main/data"
FRAME = 0.01
COLLAR = 0.25


def grid(segments, frames):
    speakers = sorted({s for _, _, s in segments})
    out = np.zeros((frames, max(len(speakers), 1)), bool)
    for start, end, speaker in segments:
        out[int(round(start / FRAME)) : int(round(end / FRAME)), speakers.index(speaker)] = True
    return out


def score(ref, hyp):
    """(정답에서 말한 시간, 놓친 시간, 잘못 있다고 한 시간, 다른 화자로 붙인 시간) 을 초로 돌려줍니다."""
    end = max([e for _, e, _ in ref] + [e for _, e, _ in hyp] + [0.0])
    frames = int(end / FRAME) + 2
    r, h = grid(ref, frames), grid(hyp, frames)
    keep = np.ones(frames, bool)
    width = int(COLLAR / FRAME)
    for start, stop, _ in ref:
        for edge in (start, stop):
            i = int(round(edge / FRAME))
            keep[max(0, i - width) : i + width] = False
    r, h = r[keep], h[keep]
    rows, cols = linear_sum_assignment(-(r.T.astype(np.int32) @ h.astype(np.int32)))
    correct = np.zeros(len(r), np.int32)
    for a, b in zip(rows, cols):
        correct += r[:, a] & h[:, b]
    nr, nh = r.sum(1), h.sum(1)
    return (
        nr.sum() * FRAME,
        np.maximum(0, nr - nh).sum() * FRAME,
        np.maximum(0, nh - nr).sum() * FRAME,
        (np.minimum(nr, nh) - correct).sum() * FRAME,
        end,
    )


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    limit = int(sys.argv[sys.argv.index("--limit") + 1]) if "--limit" in sys.argv else None
    if limit is not None:
        args = [a for a in args if a != str(limit)]
    url = args[0] if args else "http://127.0.0.1:9010"
    data = args[1] if len(args) > 1 else "./voxconverse"
    os.makedirs(data, exist_ok=True)
    for i in range(5):
        path = os.path.join(data, f"dev-{i:05d}.parquet")
        if not os.path.exists(path):
            subprocess.run(["curl", "-fL", "-o", path, f"{BASE}/dev-{i:05d}-of-00005.parquet"], check=True)

    total = missed = false_alarm = confusion = audio = 0.0
    done = failed = same_count = 0
    started = time.time()
    for parquet in sorted(glob.glob(os.path.join(data, "dev-*.parquet"))):
        for batch in pq.ParquetFile(parquet).iter_batches(batch_size=4):
            for row in batch.to_pylist():
                if limit is not None and done >= limit:
                    break
                ref = [(float(a), float(b), s) for a, b, s in zip(row["timestamps_start"], row["timestamps_end"], row["speakers"])]
                with tempfile.NamedTemporaryFile(suffix=".wav", delete=False) as tmp:
                    tmp.write(row["audio"]["bytes"])
                try:
                    proc = subprocess.run(
                        ["curl", "-s", "-m", "900", "-F", f"file=@{tmp.name}", f"{url}/v1/audio/diarize"],
                        capture_output=True,
                        text=True,
                    )
                    hyp = [(float(s["start"]), float(s["end"]), s["speaker"]) for s in json.loads(proc.stdout)]
                except (ValueError, KeyError, TypeError):
                    failed += 1
                    continue
                finally:
                    os.unlink(tmp.name)
                t, m, f, c, seconds = score(ref, hyp)
                total += t
                missed += m
                false_alarm += f
                confusion += c
                audio += seconds
                done += 1
                same_count += len({s for *_, s in ref}) == len({s for *_, s in hyp})
    if not total:
        sys.exit("측정한 녹음이 없습니다. 서버가 켜져 있는지 확인하세요.")
    print(f"녹음 {done}건 (요청 실패 {failed}건), 길이 {audio / 3600:.1f}시간, 걸린 시간 {(time.time() - started) / 60:.0f}분")
    print(f"화자 구분 오류율 {100 * (missed + false_alarm + confusion) / total:.2f}%")
    print(f"  놓친 말 {100 * missed / total:.2f}%, 말이 없는데 있다고 한 것 {100 * false_alarm / total:.2f}%, 다른 화자로 붙인 것 {100 * confusion / total:.2f}%")
    print(f"화자 수를 정확히 맞힌 녹음 {same_count}건")


if __name__ == "__main__":
    main()
