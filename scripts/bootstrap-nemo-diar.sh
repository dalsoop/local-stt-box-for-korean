#!/usr/bin/env bash
set -euo pipefail

NEMO_VERSION="0.3.1"
NEMO_ARCHIVE="nemo-speech-${NEMO_VERSION}-linux-x86_64-cuda.tar.gz"
NEMO_SHA256="b9e5e436bb0e1b1958f1a1ddaacf99f68631f0dde7cfb11ecba33464b4f6396a"
INSTALL_DIR="${1:-./vendor/nemo-speech}"

mkdir -p "$INSTALL_DIR" ./bin
TMP_ARCHIVE="$(mktemp)"
trap 'rm -f "$TMP_ARCHIVE"' EXIT

curl -fSL -o "$TMP_ARCHIVE" "https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v${NEMO_VERSION}/${NEMO_ARCHIVE}"
echo "${NEMO_SHA256}  ${TMP_ARCHIVE}" | sha256sum -c -
tar -xzf "$TMP_ARCHIVE" -C "$INSTALL_DIR" --strip-components=1
ln -sf "$(cd "$INSTALL_DIR" && pwd)/bin/nemo-speech" ./bin/nemo-speech

./bin/nemo-speech pull nemotron-3-diarization
echo "Done: ./bin/nemo-speech + Nemotron-3-Diarization ready."
