#!/usr/bin/env python3
"""공개 한국어 음성(FLEURS ko_kr 시험 세트 382문장)으로 받아쓰기의 글자 오류율을 잽니다.

서버가 켜져 있어야 합니다. 표준 라이브러리와 curl, tar 만 씁니다.

    python3 scripts/bench-fleurs.py                 # http://127.0.0.1:9010
    python3 scripts/bench-fleurs.py http://127.0.0.1:9010 ./fleurs-ko

재는 방법: 정답과 받아쓴 글에서 글자와 숫자만 남기고(띄어쓰기와 문장부호는 버림) 편집 거리를 구해,
정답 글자 수로 나눕니다. 정답에는 실제로 읽지 않은 영어 표기가 괄호 없이 섞여 있는 문장이 있어서,
그런 문장은 받아쓰기가 맞아도 오류로 잡힙니다.
"""

import csv
import json
import subprocess
import sys
import time
import unicodedata
from pathlib import Path

BASE = "https://huggingface.co/datasets/google/fleurs/resolve/main/data/ko_kr"


def norm(text: str) -> str:
    text = unicodedata.normalize("NFC", text).lower()
    return "".join(c for c in text if unicodedata.category(c)[0] in "LN")


def edit_distance(a: str, b: str) -> int:
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        cur = [i]
        for j, cb in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ca != cb)))
        prev = cur
    return prev[-1]


def fetch(data: Path) -> None:
    data.mkdir(parents=True, exist_ok=True)
    if not (data / "test.tsv").exists():
        subprocess.run(["curl", "-fL", "-o", str(data / "test.tsv"), f"{BASE}/test.tsv"], check=True)
    if not (data / "test").is_dir():
        archive = data / "test.tar.gz"
        subprocess.run(["curl", "-fL", "-o", str(archive), f"{BASE}/audio/test.tar.gz"], check=True)
        subprocess.run(["tar", "-xzf", str(archive), "-C", str(data)], check=True)
        archive.unlink()


def main() -> None:
    url = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:9010"
    data = Path(sys.argv[2] if len(sys.argv) > 2 else "./fleurs-ko")
    fetch(data)
    rows = list(csv.reader(open(data / "test.tsv", encoding="utf-8"), delimiter="\t", quoting=csv.QUOTE_NONE))
    errors = ref_chars = done = exact = failed = 0
    audio_seconds = 0.0
    started = time.time()
    with open(data / "result.jsonl", "w", encoding="utf-8") as out:
        for row in rows:
            wav, ref = data / "test" / row[1], row[3]
            proc = subprocess.run(
                ["curl", "-s", "-m", "120", "-F", f"file=@{wav}", "-F", "language=ko", f"{url}/v1/audio/transcriptions"],
                capture_output=True,
                text=True,
            )
            try:
                body = json.loads(proc.stdout)
                hyp = "".join(word["word"] for word in body["words"]).strip()
            except (ValueError, KeyError):
                failed += 1
                continue
            a, b = norm(ref), norm(hyp)
            distance = edit_distance(a, b)
            errors += distance
            ref_chars += len(a)
            done += 1
            exact += a == b
            audio_seconds += body.get("duration", 0.0)
            out.write(json.dumps({"wav": row[1], "ref": ref, "hyp": hyp, "errors": distance, "chars": len(a)}, ensure_ascii=False) + "\n")
    if not ref_chars:
        sys.exit("받아쓴 문장이 없습니다. 서버가 켜져 있는지 확인하세요.")
    print(f"문장 {done}개 (요청 실패 {failed}개), 녹음 {audio_seconds / 60:.1f}분, 걸린 시간 {time.time() - started:.0f}초")
    print(f"글자 오류율 {100 * errors / ref_chars:.2f}% (정답 글자 {ref_chars}자 중 {errors}자)")
    print(f"정답과 글자가 모두 같은 문장 {exact}개")
    print(f"문장별 결과: {data / 'result.jsonl'}")


if __name__ == "__main__":
    main()
