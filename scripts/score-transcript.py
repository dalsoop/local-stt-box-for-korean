#!/usr/bin/env python3
"""받아쓰기 결과를 사람이 고친 대화록과 비교해 글자 오류율을 계산합니다.

    python3 scripts/score-transcript.py 고친대화록.md 원래대화록.md

고친대화록(정답)의 본문 줄 `[mm:ss] 화자 N: 말` 에서 말만 모으고, 원래대화록(받아쓰기 결과)에서도 같게 모아
글자 오류율(치환·삭제·삽입의 합 / 정답 글자 수)을 계산합니다. 띄어쓰기와 문장부호는 버리고 글자와 숫자만 비교합니다.
화자 번호와 시각은 채점에 넣지 않습니다: 화자가 맞았는지는 따로 봅니다.

대화 내용은 인쇄하지 않고 숫자만 내놓습니다.
"""
import re
import sys
import unicodedata

LINE = re.compile(r"^\[\d+(?::\d+)?\]\s*(?:화자\s*\d+)?\s*[:：]\s*(.*)$")


def body(path):
    text = open(path, encoding="utf-8").read()
    if text.startswith("---"):
        parts = text.split("\n---\n", 1)
        if len(parts) == 2:
            text = parts[1]
    lines = [m.group(1) for l in text.splitlines() if (m := LINE.match(l.strip()))]
    return lines


def norm(s):
    s = unicodedata.normalize("NFC", s).lower()
    return "".join(c for c in s if unicodedata.category(c)[0] in "LN")


def edit_distance(a, b):
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        cur = [i]
        for j, cb in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ca != cb)))
        prev = cur
    return prev[-1]


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__.strip())
    ref_lines, hyp_lines = body(sys.argv[1]), body(sys.argv[2])
    ref, hyp = norm("".join(ref_lines)), norm("".join(hyp_lines))
    if not ref:
        sys.exit("고친대화록에서 말을 찾지 못했습니다. 줄 모양은 `[00:05] 화자 1: 말` 입니다.")
    errors = edit_distance(ref, hyp)
    print(f"정답 글자 {len(ref)}자, 받아쓴 글자 {len(hyp)}자, 줄 {len(ref_lines)}개 vs {len(hyp_lines)}개")
    print(f"글자 오류율 {100 * errors / len(ref):.2f}% (틀린 글자 {errors}자)")
    if len(ref_lines) != len(hyp_lines):
        print("주의: 줄 수가 달라 화자가 나뉜 위치는 이 계산에 들어가지 않았습니다.")


if __name__ == "__main__":
    main()
