# 명령, 설정, 한계

[README](../README.md)에 싣지 않은 자세한 내용입니다. 설치는 [AGENT_SETUP.md](../AGENT_SETUP.md)(에이전트용)나 [갤럭시 자동 연결 가이드](galaxy-guide.md)(직접 설치할 때)를 보세요.

## 명령 다섯 개

```bash
git clone https://github.com/dalsoop/local-stt-box-for-korean.git
cd local-stt-box-for-korean
cargo build --release          # ./target/release/local-stt-box 가 생깁니다
```

아래에서 `local-stt-box` 는 `./target/release/local-stt-box` 를 뜻합니다.

| 명령 | 하는 일 |
|---|---|
| `local-stt-box doctor` | 이 PC에서 돌릴 준비가 됐는지 점검합니다. |
| `local-stt-box init [--systemd]` | 처음 한 번 실행하는 설치 명령입니다. |
| `local-stt-box serve` | 받아쓰기·화자 구분 서버를 띄웁니다. |
| `local-stt-box watch` | `incoming/` 을 지켜보다가 `notes/` 에 대화록을 씁니다. |
| `local-stt-box status` | 녹음과 대화록이 얼마나 쌓였고 밀린 것이 있는지 보여 줍니다. |

### `doctor`

운영체제, NVIDIA 그래픽카드(`nvidia-smi`), `uv`, 내려받기 도구, Python 3.12 이상, Syncthing, `nemo-speech`, 서버(`127.0.0.1:9010/health`)를 차례로 점검하고, 항목마다 `[통과]` / `[실패]` 로 알려 줍니다. 실패한 항목에는 고치는 방법이 함께 나옵니다. 실패가 하나라도 있으면 종료 코드가 1입니다. 설치 전에는 `nemo-speech` 와 서버 항목이 실패로 나오는 것이 정상입니다.

### `init [--systemd]`

여러 번 실행해도 괜찮습니다. 이미 된 단계는 건너뜁니다.

1. Linux x86_64 인지, `uv`·`curl`·`tar`·`sha256sum` 이 있는지 확인합니다. 조건에 맞지 않으면 여기서 멈춥니다.
2. `incoming/`, `notes/`, `state/` 폴더를 만듭니다.
3. `.venv` 를 만들고(`uv venv`, Python 3.12 이상) 서버를 설치합니다(`uv pip install -e .`).
4. `./scripts/bootstrap-nemo-diar.sh` 를 실행합니다. NVIDIA NeMo-Speech.cpp 0.3.1 배포 파일을 GitHub에서 받아 SHA-256을 확인한 뒤 `./vendor/nemo-speech` 에 풀고, `./bin/nemo-speech` 링크를 만들고, 화자 구분 모델을 받습니다.
5. `--systemd` 옵션을 주면 systemd 사용자 서비스 파일 두 개(`local-stt-server.service`, `local-stt-watch.service`)를 `~/.config/systemd/user/` 에 쓰고, 서비스를 켜는 명령을 알려 줍니다. 서비스를 대신 켜지는 않습니다.

받아쓰기 모델은 서버를 처음 실행할 때 Hugging Face에서 받습니다.

### `serve`

`.venv/bin/onprem-stt-server` (파이썬, [`python/onprem_stt/server.py`](../python/onprem_stt/server.py))를 띄웁니다. `NEMO_SPEECH_BIN` 을 따로 주지 않으면 `./bin/nemo-speech` 를 씁니다. 그 밖의 설정은 [서버 설정](#서버-설정)에 적힌 환경 변수를 그대로 따릅니다.

### `watch`

녹음 하나마다 다음 순서로 처리합니다.

1. `/v1/audio/speech/timestamps` 로 말소리가 있는지 봅니다. 말소리가 없으면 대화록을 쓰지 않습니다. 말소리가 없는 녹음에서 하지 않은 말을 지어내 적는 일을 막기 위해서입니다.
2. `/v1/audio/transcriptions`(`language=ko`)와 `/v1/audio/diarize` 를 호출합니다.
3. 받아쓴 단어마다, 그 단어의 시각과 가장 길게 겹치는 화자 구간을 찾아 그 구간의 화자를 붙입니다. 겹치는 구간이 없으면 가장 가까운 구간의 화자를 붙입니다.
4. `notes/<녹음 이름>.md` 를 씁니다.

- **`incoming/` 의 파일은 읽기만 합니다.** 고치거나 지우거나 옮기지 않습니다. 대화록 폴더나 처리 기록을 `incoming/` 안에 두도록 설정하면 시작을 거부합니다.
- 처리한 파일은 `state/seen.json` 에 경로·크기·수정 시각으로 적어 두고 다시 처리하지 않습니다. 이 파일을 지우면 모든 녹음을 다시 처리합니다.
- Syncthing이 받는 중인 파일(`.syncthing.*`, `*.tmp`), 숨김 파일과 숨김 폴더, 수정된 지 10초가 안 된 파일은 건너뜁니다.
- 서버가 꺼져 있으면 기다렸다가 다시 시도합니다. 서버가 읽지 못하는 파일은 바로 포기하고, 그 밖의 오류는 세 번까지 시도한 뒤 포기합니다. 포기한 파일도 `state/seen.json` 에 이유와 함께 남습니다.
- 화자 번호는 그 녹음에서 먼저 말한 순서(화자 1, 화자 2, …)입니다. 누가 누구인지는 알지 못합니다.

| 옵션 | 환경 변수 | 기본값 | 뜻 |
|---|---|---|---|
| `--skip-existing` | | | 시작할 때, 지금 있는 녹음은 처리하지 않고 "이미 본 것"으로만 적습니다 |
| `--once` | | | 한 번만 훑고 끝냅니다. `--skip-existing --once` 를 함께 쓰면 지금 있는 녹음을 적기만 하고 끝납니다 |
| `--settle-secs` | | `10` | 수정된 지 이 시간이 안 된 파일은 복사 중으로 보고 기다립니다 |
| `--poll-secs` | `STT_POLL_SECS` | `5` | 폴더를 다시 훑는 간격(초) |
| `--timeout` | | `600` | 서버 요청 하나를 기다리는 최대 시간(초) |
| `--server-url` | `STT_SERVER_URL` | `http://127.0.0.1:9010` | 서버 주소 (`http://` 주소만 쓸 수 있습니다) |
| `--incoming` | `STT_INCOMING_DIR` | `<저장소>/incoming` | 녹음이 들어오는 폴더 |
| `--notes` | `STT_NOTES_DIR` | `<저장소>/notes` | 대화록을 쓸 폴더 |
| `--state-file` | `STT_STATE_FILE` | `<저장소>/state/seen.json` | 처리 기록 파일 |

저장소 폴더는 현재 폴더와 실행 파일 위치를 기준으로 찾습니다. 다른 폴더를 쓰려면 모든 명령 앞에 `--root <폴더>` 를 줍니다.

### `status`

읽기만 하는 명령입니다. `incoming/` 의 녹음 수와 가장 최근 녹음 시각, `notes/` 의 대화록 수와 마지막 처리 시각, 서버가 준비됐는지를 보여 주고, 녹음이 각각 어떻게 됐는지(대화록을 씀, 말소리 없음, 건너뜀, 포기, 다시 시도 예정, 아직 처리 안 함)를 나누어 셉니다. 포기한 녹음은 이름과 이유를 다섯 개까지 보여 줍니다.

밀렸거나 포기한 녹음이 있거나 서버가 준비되지 않았으면 종료 코드가 1입니다. `--server-url`, `--incoming`, `--notes`, `--state-file` 옵션과 각 옵션에 해당하는 환경 변수는 `watch` 의 것과 같습니다.

## 서버가 하는 일

서버 하나가 모델 두 개를 일에 따라 나눠 씁니다.

| 하는 일 | 모델 | 실행 방식 |
|---|---|---|
| 받아쓰기 | Cohere Transcribe 2.0 | 서버가 뜰 때 그래픽카드에 올려 둡니다 (bfloat16) |
| 화자 구분 | NVIDIA Nemotron 3 Diarization | 요청마다 `nemo-speech` 명령을 실행합니다 |

- 받아쓰기 결과에는 단어마다 시작·끝 시각이 붙습니다.
- 화자 구분 결과는 "몇 번 화자가 몇 초부터 몇 초까지 말했다"는 구간의 목록입니다. 화자 구분 모델은 한 녹음에서 최대 8명까지 나눕니다.
- 긴 녹음은 약 35초 길이의 조각으로 나눠 한 번에 여덟 조각씩 받아씁니다. 그래서 녹음이 길어져도 그래픽카드 메모리 사용량이 함께 늘어나지 않습니다.
- 모델을 한 번 받아 둔 뒤 `HF_HUB_OFFLINE=1`로 실행하면 인터넷 없이 실행됩니다.

## 알아 둘 점

실제 통화에서의 정확도를 잰 수치는 없습니다. 정확도, 속도, 메모리는 [재 본 것](#재-본-것)에 있는 한 번씩의 측정이 전부입니다.

- **서버는 Linux x86_64 + NVIDIA 그래픽카드에서만 실행됩니다.** `doctor` 와 `watch` 는 다른 컴퓨터에서도 실행됩니다.
- **워처는 화자 구분을 녹음마다 두 번 돌립니다.** 말소리 확인(`/v1/audio/speech/timestamps`)이 내부적으로는 화자 구분을 실행하기 때문입니다. 그만큼 처리 시간이 더 걸립니다.
- **아주 긴 녹음은 실패할 수 있습니다.** 화자 구분이 한 요청에 10분 넘게 걸리면 서버가 오류를 냅니다. 워처는 세 번 시도한 뒤 그 녹음을 포기합니다. 1시간짜리 녹음까지는 처리해 봤고, 그보다 긴 녹음은 시험해 보지 않았습니다.
- **한 번에 한 요청만 처리합니다.** 그래픽카드를 쓰는 구간에는 잠금이 걸려 있어서, 요청이 겹치면 뒤에 온 요청은 차례를 기다립니다.
- **워처는 녹음 파일을 통째로 메모리에 읽습니다.** 실시간 스트리밍은 지원하지 않습니다.
- **인증이 없습니다.** 기본 주소가 `127.0.0.1` 이라 같은 컴퓨터에서만 접속됩니다. 주소를 바꿔 외부에서 접속할 수 있게 하면 누구나 서버를 쓸 수 있습니다.
- **`/v1/audio/speech/timestamps` 는 별도의 말소리 감지가 아닙니다.** 화자 구분 결과에서 화자 번호만 뺀 것이고, `threshold` 값은 받기만 하고 쓰지 않습니다.
- **`avg_logprob` 는 항상 `0.0` 입니다.** OpenAI 응답 형식에 맞추려고 넣은 자리 채움 값입니다.
- **통화 녹음이 막힌 갤럭시(출시 국가나 통신사 설정)에서는 폰 쪽 자동 연결을 쓸 수 없습니다.**
- **상대방 동의 없는 통화 녹음과 그 활용에 관한 법은 나라마다 다릅니다.** 사용하는 나라의 법을 확인하세요.

## 서버 직접 쓰기

워처 없이 서버만 HTTP로 호출해 쓸 수도 있습니다. 서버가 떴는지는 이렇게 확인합니다.

```bash
curl -s http://127.0.0.1:9010/health
# {"status":"ok","ready":true}
```

### 서버 설정

서버 설정은 모두 환경 변수로 합니다.

| 변수 | 기본값 | 뜻 |
|---|---|---|
| `COHERE_MODEL_PATH` | `CohereLabs/cohere-transcribe-2.0` | 받아쓰기 모델. Hugging Face 이름이나 로컬 폴더 경로 |
| `NEMO_SPEECH_BIN` | `nemo-speech` | `nemo-speech` 실행 파일 경로 |
| `DIAR_MODEL_PATH` | (없음) | 값을 주면 화자 구분 모델 경로로 넘깁니다 |
| `UVICORN_HOST` | `127.0.0.1` | 서버 주소 |
| `UVICORN_PORT` | `9010` | 서버 포트 |
| `HF_HUB_OFFLINE` | (없음) | 값이 있으면 받아쓰기 모델을 로컬 파일에서만 읽습니다 |

### 인터넷 없이 실행

모델을 한 번 받아 둔 뒤에는 이렇게 실행합니다.

```bash
HF_HUB_OFFLINE=1 ./target/release/local-stt-box serve
```

### 주소별 사용법

녹음 파일은 `multipart/form-data`의 `file` 항목으로 보냅니다. m4a, mp3, wav, ogg처럼 PyAV가 읽을 수 있는 형식이면 되고, 서버가 16 kHz 모노로 바꿔서 씁니다. 읽지 못하는 파일에는 `415`를 돌려줍니다.

#### 받아쓰기 — `POST /v1/audio/transcriptions`

```bash
curl -s -F file=@sample.m4a -F language=ko http://127.0.0.1:9010/v1/audio/transcriptions
```

`language`를 생략하면 `ko`로 처리합니다. 응답 형식은 다음과 같습니다.

```json
{
  "duration": 12.3,
  "segments": [
    { "start": 0.4, "end": 3.1, "text": "…", "avg_logprob": 0.0 }
  ],
  "words": [
    { "start": 0.4, "end": 0.9, "word": " …" }
  ]
}
```

- `words`: 단어별 시작·끝 시각(초). `word` 앞의 공백은 OpenAI Whisper 형식을 따른 것입니다.
- `segments`: 단어를 이어 붙인 문단. 단어 사이가 1.5초 넘게 비거나 문단이 15초를 넘으면 새 문단으로 나눕니다.

#### 화자 구분 — `POST /v1/audio/diarize`

```bash
curl -s -F file=@sample.m4a http://127.0.0.1:9010/v1/audio/diarize
```

```json
[
  { "start": 0.3, "end": 3.2, "speaker": 0 },
  { "start": 3.4, "end": 7.8, "speaker": 1 }
]
```

#### 말소리 구간 — `POST /v1/audio/speech/timestamps`

```bash
curl -s -F file=@sample.m4a http://127.0.0.1:9010/v1/audio/speech/timestamps
```

화자 구분 결과에서 `start`와 `end`만 돌려줍니다.

## 재 본 것

2026-12-11에 한 번 잰 값입니다. 다른 컴퓨터, 다른 녹음에서는 값이 달라집니다.

- **컴퓨터**: Pop!_OS 24.04, NVIDIA RTX 3090 (24 GB)
- **녹음**: 컴퓨터가 읽어 만든 한국어 목소리 두 개가 번갈아 말하는 17초짜리 녹음을 이어 붙여 20분, 60분 길이로 만든 것입니다. 실제 통화가 아니고 잡음도 없습니다.

| 잰 것 | 값 |
|---|---|
| 처음 받는 양 | 약 11 GB (파이썬 패키지 5.5 GB, 받아쓰기 모델 4.1 GB, 화자 구분 도구와 모델 1 GB) |
| `init` 에 걸린 시간 | 74초 (받는 속도에 따라 크게 달라집니다) |
| 그래픽카드 메모리, 서버가 대기 중일 때 | 약 4.7 GB |
| 그래픽카드 메모리, 60분 녹음을 처리하는 동안 가장 높았을 때 | 약 5.6 GB (화자 구분 포함) |
| 20분 녹음 한 건을 대화록으로 만드는 시간 | 22초 |
| 60분 녹음 한 건을 대화록으로 만드는 시간 | 64초 |

### 받아쓰기 정확도

같은 날 같은 컴퓨터에서, 공개 음성 자료 [FLEURS](https://huggingface.co/datasets/google/fleurs)의 한국어 시험 세트(382문장, 80.1분)를 받아쓰기 주소(`/v1/audio/transcriptions`, `language=ko`)에 한 문장씩 보내 측정했습니다.

| 잰 것 | 값 |
|---|---|
| 글자 오류율 | 3.99% (정답 글자 17,680자 중 705자) |
| 정답과 글자가 모두 같은 문장 | 382문장 중 254문장 |
| 382문장을 모두 받아쓰는 데 걸린 시간 | 87초 |

- **재는 방법**: 정답과 받아쓴 글에서 글자와 숫자만 남기고(띄어쓰기와 문장부호는 버림) 편집 거리를 구해 정답 글자 수로 나눴습니다. 다른 곳에서 발표한 수치와는 글을 다듬는 방법이 달라 그대로 비교할 수 없습니다.
- **정답 쪽의 문제**: 정답 382문장 중 48문장에는 실제로 읽지 않은 영어 표기가 섞여 있습니다(예: "그레이트 야머스great yarmouth"). 이런 문장은 받아쓰기가 맞아도 오류로 잡혔고, 그대로 두고 계산했습니다.
- **이 수치가 말해 주지 않는 것**: 이 자료는 조용한 곳에서 한 사람이 문장을 읽은 녹음입니다. 통화 음질, 겹쳐 말하기, 화자 구분의 정확도는 이 측정에 들어 있지 않습니다.
- **다시 재기**: 서버를 켠 뒤 `python3 scripts/bench-fleurs.py` 를 실행합니다. 음성 자료 약 200 MB를 `./fleurs-ko` 에 받고, 문장별 결과를 `./fleurs-ko/result.jsonl` 에 씁니다.

## 테스트

```bash
cargo test
```

이 테스트는 그래픽카드나 모델 없이 실행됩니다. 화자 맞추기, 폴더 훑기, 처리 기록은 단위 테스트로, 워처의 전체 흐름은 가짜 HTTP 서버를 띄워, `init` 은 가짜 `uv` 와 가짜 설치 스크립트로 확인합니다.
**실제 서버·그래픽카드·Syncthing·폰을 연결한 전체 흐름은 이 테스트에 들어 있지 않습니다.**
