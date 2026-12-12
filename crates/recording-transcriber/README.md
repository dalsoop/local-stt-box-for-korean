# recording-transcriber

A small watcher that turns phone call recordings and voice-recorder files into Korean text notes through a speech-to-text server on the same machine. It reads the recordings from folders it never writes to, sends each one to the server once, and writes one Markdown note per recording.

This file is the reference for the crate: what it does, its commands, its configuration, what it expects from the server and where it puts its data. The crate is both a binary (`recording-transcriber`) and a library (`recording_transcriber`); the tool of this repository, `local-stt-box`, uses it as a library (see [Library](#library)). A deployment may build the binary from a pinned commit of this repository.

## What it does

- Watches the **mirrors**: the copies of the phone's recording folders on this machine, kept by a file-sync tool. Each mirror has one kind, `call` or `voice`. A kind may have several mirrors (one per sending folder); all of them feed that kind's one notes folder under the same rules. A **recording tree** (`recording_trees`) is a folder that holds one folder per device, and is read the same way.
- A recording is a regular file directly inside a mirror with one of these extensions (any letter case): `m4a`, `mp3`, `wav`, `flac`, `amr`, `3gp`, `3gpp`, `aac`, `ogg`, `opus`, `mp4`. Names that start with `.` or `~syncthing~` are not recordings. Links are not followed.
- Identifies each recording by the SHA-256 of its content. A renamed recording never gets a second note, and neither does the same content arriving in a second mirror.
- Ignores every file whose modification time is before `baseline_cutoff`, when one is configured. Without a cutoff every recording is handled.
- Sends each recording to the server in one request (`speakers=true`). The server separates the speakers, transcribes as Korean when it found speech, and returns both. The watcher drops unsure and non-Korean segments and, for calls, lays the words out by speaker.
- Writes, in this order: the archive copy of the audio (unless `archive_copies = false`), the note, and the index row. A recording whose row is `done` or `no-speech` is never touched again.
- Retries temporary failures with growing waits that survive a restart, marks undecodable files `error`, and writes a "no speech" note for a recording without speech.

## Never write inside a mirror

**Never write, rename, move or delete anything inside a mirror or a recording tree**, by hand or in code. A mirror changes only through the sync tool; a change made there can delete recordings on the phone. All handling state lives in the index.

The watcher itself only reads the mirrors. Of what it wrote, it never deletes a finished archive copy, a note or a row of the index's `recordings` table. (A note is written again in place when an interrupted attempt is retried; an archive copy in progress that failed is removed.)

The configuration check covers the configured folders only: it refuses write locations that overlap a mirror, but it cannot see what is created later below them (a folder or link inside the archive or the notes). Run the watcher so that every mirror is read-only for its process at the mount level (with systemd, `ReadOnlyPaths=` over the mirrors); then no path, whatever it resolves to, can write into a mirror.

## Build

```
cargo build --release -p recording-transcriber
cargo test -p recording-transcriber
```

Rust 1.89 or newer (the lock uses `std::fs::File::lock`). Unix only.

### Cargo feature `owner-voice`

On by default for this crate. It adds the `enroll` subcommand, the voiceprint, and the audio decoder that feeds the voice embedding (dependencies `sherpa-onnx` and `symphonia`; the build script of `sherpa-onnx` downloads prebuilt static libraries). It is what lets the watcher name the user's own lines in a call.

A build without it (`--no-default-features`) refuses a configuration that sets `[owner] voiceprint`, its `enroll` ends with an error, and calls keep numbered speakers. `local-stt-box` uses the crate this way.

## Commands

```
recording-transcriber run <config.toml>
recording-transcriber process <config.toml> <call|voice> <file name in a mirror of that kind> [mirror number]
recording-transcriber status <config.toml>
recording-transcriber enroll <config.toml> [most calls to sample]
recording-transcriber --version
```

Any other call prints this usage to standard error and exits 2. A command that fails prints one `[fatal]` line to standard error and exits 1.

Every command that takes a configuration first loads and checks it, and refuses to go on when:

- a mirror, a tree, `archive_dir`, `notes_dir`, `index_path` or `owner.voiceprint` is a relative path, or is or passes through a symbolic link that cannot be resolved (other symbolic links are resolved, and the checks below apply to the real locations);
- a kind has no mirror and no recording tree is configured;
- any two mirrors or trees (of one kind or of different kinds) are the same folder, or one is inside the other;
- `archive_dir`, `notes_dir`, the folder of `index_path` or `owner.voiceprint` is a mirror or tree, is inside one, or contains one;
- the folder of `index_path` and `notes_dir` contain each other (the index folder holds the lock file and half-written notes, which must never be synced to the phone);
- `owner.voiceprint` is inside `notes_dir`, is set without `diarization.embedding_model`, or is set in a build without `owner-voice`;
- `server_url` is not `localhost` or a loopback IP address;
- the file has a key the watcher does not know.

### `run`

Runs until stopped. Every `scan_secs` it lists every mirror and every folder of every tree, and handles one recording at a time.

- A file is handled once the watcher has seen it with the same size and modification time for `stable_secs`. The window is counted from when this process first saw the file, so it starts again after a restart, and again whenever the file changes.
- Within a kind the due files of all its mirrors are taken together, oldest modification time first; calls are taken before voice recordings in each pass.
- A mirror that cannot be listed is logged by kind and number (`[scan-failed] kind=voice mirror=2`) and does not stop the others. A tree whose walk fails anywhere is left out of that pass whole (`[scan-failed] kind=call recording tree (…)`).
- At start it creates the index, its folder, `tmp/` next to the index, and `notes_dir`, and refuses to start when `notes_dir` and the folder of `index_path` are not on the same filesystem.

### `process`

Processes one named mirror file now. It ignores the baseline cutoff, the stability window and a pending retry time, and it is the only way to retry a recording in `error`. It follows every other rule (a `done` or `no-speech` recording is not handled again). Nothing calls it automatically.

- The name is a plain file name without a folder part. It is looked for in every mirror of the kind; only a regular file counts.
- When a regular file of that name is in more than one mirror, or a mirror could not be searched, the command refuses and asks for the mirror number: the mirror's place among that kind's mirrors in the configuration, counted from 1 (the single form `call_mirror` / `voice_mirror`, when present, is number 1). With `recording_trees`, the kind's folders found in the trees follow the mirrors in that count, in the order the walk finds them (tree by tree, level by level, names sorted within a folder).
- It prints the recording's status afterwards (`done`, `no-speech`, `retrying` or `error`) and exits 0 for `done` and `no-speech`, 1 otherwise.
- A file older than the cutoff that ends in `retrying` here is not picked up by `run`; run the command again.

### `status`

Prints a report for monitoring and changes nothing: the index is opened read-only, no lock is taken, and nothing is written or created (not the index, not the hash cache, no folder). One `key=value` per line, always these lines in this order:

```
index=ok
done=5
no_speech=1
retrying=2
error=2
error_ids=call:0123456789ab,voice:ba9876543210
mirrors=1
cutoff=set
waiting=2
unreadable=0
waiting_oldest_secs=0
```

| Line | Meaning |
|---|---|
| `index=ok` or `index=missing` | whether the index file exists |
| `done=`, `no_speech=`, `retrying=`, `error=` | number of index rows per status |
| `error_ids=` | the recordings in `error`, oldest first, comma-separated, each as `<kind>:<first 12 hex of the hash>`; empty when there are none |
| `mirrors=` | how many configured folders the report covers: every mirror of every kind and every tree root (the folders found inside a tree are read but not counted) |
| `cutoff=set` or `cutoff=unset` | whether a baseline cutoff is configured (`unset`: every recording counts) |
| `waiting=` | mirror files at or after the cutoff whose content has no `done`, `no-speech` or `error` row yet. The test is the one processing applies, by content hash: a handled recording that was renamed, or whose modification time changed, is not waiting. A file that cannot be read is waiting, and so is a file with a recording's extension whose name is not valid text (the watcher cannot process such a name). An unhandled recording that is in two mirrors counts once per file. The stability window is not applied |
| `unreadable=` | how many of the waiting entries could not be read (their metadata or their content) or have a name that is not valid text |
| `waiting_oldest_secs=` | how long the oldest waiting file has been in its mirror, in seconds (see below); 0 when nothing waits |

Every mirror of every kind is listed, and the counts are totals over all of them. A file at or after the cutoff that the hash cache does not know as it is now is read once to compute its hash; files before the cutoff are never read.

The age of a waiting entry is counted from the moment `run` recorded for it, or, for an entry it has not recorded, from the file's change time (ctime) on this machine. What `run` records, once per entry and never changed afterwards, is the earliest moment the entry is known to have been in the mirror: its change time when the watcher first sees it (so the time the watcher was down is counted), or the time of that first sight when the change time cannot be read or lies in the future. The record survives restarts, and a failed write is tried again on every pass. The modification time is never used for this: it comes from the phone and may lie in the future. An entry whose age cannot be known counts as 0.

The report never contains a file name, a note path or text. The command exits 0 when it could report. When the configuration, the index, a mirror folder or a tree could not be read (a listing that fails at the start or part-way) it prints no report at all and exits non-zero. A single file that cannot be read does not fail the report: it is counted in `waiting` and `unreadable`. A caller must check the exit code before it reads the output: an empty output is not "nothing waiting".

### `enroll` (feature `owner-voice`)

Learns the user's voiceprint from the calls themselves: the user is in nearly every call and everybody else changes.

- It takes a sample of calls from the call mirrors (and the call folders of the trees): files of 300 kB to 8 MB, round-robin over the counterparts that the file names give, at most the number given (200 by default; it must be a positive integer).
- For each call the server separates the speakers (`POST /v1/audio/diarize`); nothing is transcribed and no note or index row changes. The embedding model gives one voice embedding per speaker (turns shorter than 0.5 s are left out; a speaker needs 3 s of speech; at most 40 s are used).
- It finds the one voice that recurs across the calls and writes its mean embedding to `owner.voiceprint` (a TOML file, mode 0600) only when the voice was found in at least 30 calls and the median similarity is `owner.min_similarity` or more. Otherwise nothing is written and the exit code is non-zero.
- The other speakers' embeddings exist in memory during the run only. It prints counts and similarities (`[enroll] …`), never a name.

With a voiceprint, `run` and `process` compare the speakers of each call with it. When one speaker is at least `min_similarity` close and `min_margin` closer than every other speaker, that speaker's lines are named `label`. In a call of exactly two speakers (by the server's separation) the other one is named after the counterpart in the file name, or `other_label` when the name gives none. Everybody else keeps `화자 N`, and the note header says `owner_identified: true`. When no speaker matches clearly the note keeps its numbered speakers. The voiceprint file names the embedding model it was made with; with another model it is not used until `enroll` is run again.

## Configuration

A TOML file. [`config.example.toml`](config.example.toml) is a commented example. Keys without a default are required.

| Key | Default | Meaning |
|---|---|---|
| `call_mirrors`, `voice_mirrors` | empty | the mirrors of each kind (read only): a list of folders, one per sending folder. Never point two senders at one folder; give each its own mirror. Each kind needs at least one mirror unless a recording tree is configured |
| `call_mirror`, `voice_mirror` | unset | an older single form, still read: one mirror of the kind, counted as the first when the list is given too |
| `recording_trees` | empty | folders that hold one folder per device, each with that device's own layout below it. Every folder below the root, down to 6 levels, is read as a place recordings arrive in (and so is the root itself: files directly in it are calls without a device). The first folder under the root is the device: its name is written to the note header as `device:` and says nothing about the kind. Below it, a folder is `voice` when a folder on its path has `voice` (any letter case) or `음성` in its name, `call` otherwise. Folders whose name starts with `.`, `@` or `#` are not read, and links are not followed. A device folder added later is read without a restart. A tree may not overlap a mirror, another tree or any written location |
| `archive_dir` | required | where the permanent audio copies go |
| `archive_copies` | `true` | `false`: no archive copy is made. The note and the index row are written as before; the row's `archive_path` is empty for a recording that has no copy, and still names the copy when an earlier run made one (it is looked for as before, nothing is created). For a setup whose source keeps the recordings for good. Copies made earlier stay where they are; `archive_dir` must still be set |
| `notes_dir` | required | where the notes go |
| `index_path` | required | the SQLite index file. Its folder also holds the lock file and `tmp/`, and must be on the same filesystem as `notes_dir` |
| `baseline_cutoff` | unset | an RFC 3339 time, quoted. Files whose modification time is earlier are ignored by `run` and `status` (and never read). Unset: every recording is handled; what was handled is known by content. (Before 0.10.0 an absent cutoff meant "handle nothing".) |
| `server_url` | required | the speech-to-text server; must be a loopback address |
| `model` | required | sent to the server as `model` |
| `hotwords_file` | required | word list sent as hotwords: UTF-8, one term per line (a term may contain spaces), blank lines and lines starting with `#` ignored. Read for every transcription, so an edit needs no restart. A missing or empty file means no hotwords |
| `stable_secs` | `30` | a file counts as finished when its size and modification time have not changed for this long |
| `scan_secs` | `10` | the pause between two passes over the mirrors |
| `retry_minutes` | `[1, 5, 15, 60]` | waits after a failed attempt, in minutes; the last value repeats without end |
| `request_timeout_secs` | `1800` | longest wait for one answer of the server |
| `min_avg_logprob` | `-1.0` | a segment is dropped when its average log probability is below this (a segment without one counts as 0) |
| `min_hangul_ratio` | `0.3` | a segment is dropped when less than this share of its letters and digits is Hangul, or when it has no letter or digit at all |
| `paragraph_max_secs` | `60.0` | a new paragraph starts when the current one covers this many seconds |
| `paragraph_gap_secs` | `2.0` | a new paragraph starts when the gap to the next segment is at least this long |
| `[diarization]` `embedding_model` | empty | the sherpa-onnx speaker embedding model file that finds the user's voice among the speakers the server separated. Needed only with `[owner] voiceprint` |
| `[diarization]` `threads` | `4` | threads for the embedding model |
| `[owner]` `voiceprint` | unset | where `enroll` writes the voiceprint and `run` reads it. Unset, or the file not there yet: calls keep numbered speakers. Needs `diarization.embedding_model` and the feature `owner-voice`. It is biometric data: keep it next to the index; it is refused inside `notes_dir` or a mirror |
| `[owner]` `label` | `나` | how the user's lines are named |
| `[owner]` `other_label` | `상대` | how the other party is named when the file name gives no name |
| `[owner]` `min_similarity` | `0.6` | a speaker is the user when it is at least this close to the voiceprint |
| `[owner]` `min_margin` | `0.2` | and at least this much closer than every other speaker of the call |

An unknown key is refused, at the top level and in both sections. That includes the settings of the watcher's own speaker separation, which was removed in 0.10.0 (`use_server`, `segmentation_model`, `min_duration_on`, `min_duration_off`, `vad_threshold`).

The language is fixed to Korean. The number of speakers is what the server's separation finds.

## Server contract

- Every recording is sent once: `POST <server_url>/v1/audio/transcriptions`, multipart, with `file`, `model`, `language=ko`, `response_format=verbose_json`, `timestamp_granularities[]=segment` and `=word`, `without_timestamps=false`, `temperature=0`, `speakers=true`, and `hotwords` (the terms joined with `, `) when the word list is not empty.
- With `speakers=true` the server separates the speakers first, transcribes only when it found speech, and answers with `speaker_turns[]` (`start`, `end`, `speaker`) next to the transcript. From the answer the watcher uses `segments[]` (`start`, `end`, `text`, `avg_logprob`), `words[]` (`start`, `end`, `word`), `duration`, `speaker_turns` and `engine`.
- An empty `speaker_turns` is a recording without speech, whatever else the answer holds.
- An answer without the `speaker_turns` field cannot be used (a server that does not separate speakers in this request): it is a temporary failure with `error_code` `server_error`, retried with the usual waits, so the recording waits rather than getting a note without speakers.
- `engine` is how the server names what transcribed. It goes into the note's header, so the notes of one engine can be found later.
- HTTP 415 means audio the server cannot decode: `bad_audio`, the only permanent failure. No answer (`server_unreachable`), a timeout (`timeout`), any other error status and an answer that cannot be read (`server_error`) are temporary.
- `POST <server_url>/v1/audio/diarize` (multipart `file`) is used by `enroll` only. The answer is a list of turns (`start`, `end`, `speaker`) without a transcript.
- The file is sent under a neutral name (`audio.<extension>`), so the server's log never sees a recording's name. The client uses no proxy and follows no redirect.

## Notes

A note is a Markdown file in `<notes_dir>/통화/` (calls) or `<notes_dir>/음성녹음/` (voice recordings), named `<YYYY-MM-DD HHMM> <stem of the recording's name>.md`. Characters a file name may not hold are replaced with `_`, a long stem is cut so that the name stays within 255 bytes, and ` (2)`, ` (3)`… is added when the name is taken by another recording.

```markdown
---
source: 통화 녹음 홍길동_261211_153000.m4a
kind: call
recorded_at: 2026-12-11T15:30:17+09:00
duration: 0:00:17
sha256: 71c5e98c331a9eea4b8dbb0ec3605554ef172de2f1955145f0c1aac318ddc794
status: done
counterpart: 홍길동
engine: <what the server calls itself>
watcher: 0.10.2
---

# 2026-12-11 15:30 통화 녹음 홍길동_261211_153000

[00:00] 화자 1: 여보세요. 네 안녕하세요.

[00:05] 화자 2: 아네. 오늘 오후 세시까지 보내드리겠습니다.
```

Header lines, in this order:

| Line | Meaning |
|---|---|
| `source` | the recording's file name |
| `kind` | `call` or `voice` |
| `recorded_at` | the recording time (below), RFC 3339 |
| `duration` | `h:mm:ss` from the server's answer, or `unknown` |
| `sha256` | the content hash: this line is how an existing note of a recording is found again |
| `status` | `done` or `no-speech` |
| `counterpart`, `counterpart_number` | calls only, each only when the file name gives it |
| `device` | only for a recording from a recording tree: the device folder |
| `engine` | only when the server's answer named one |
| `owner_identified: true` | only when the user's lines carry `label` |
| `watcher` | the version of this crate that wrote the note |

The body:

- **Calls**: one line per stretch of one speaker, `[mm:ss] 화자 N: text` (`[h:mm:ss]` from one hour on). Each word goes to the speaker turn that overlaps it most (the nearest one when none overlaps), words of dropped segments are left out, and speakers are numbered in order of first appearance. A call whose answer has no words to lay out is written in paragraphs like a voice recording.
- **Voice recordings**: timestamped paragraphs, `[mm:ss] text`, built from the kept segments (`paragraph_max_secs`, `paragraph_gap_secs`).
- **No speech**: the single line `말소리 없음`, with `status: no-speech`. This is the result when the server found no speaker turn (then `duration` is `unknown` and there is no `engine` line), and also when every segment was dropped by the filter.

**The other party of a call** is read from the file name only when the name ends in a start time, `_<yymmdd>_<hhmmss>` or `_<yyyymmddhhmmss>`. What stands before it, after an optional `통화 녹음 ` or `통화 `, is `<who>`, `<number>` or `<who>_<number>`; a number is 7 to 15 digits with an optional leading `+`, and anything else belongs to `<who>`.

**The recording time** is the file's modification time. When the name carries a start time that is more than a day away from it (25 hours or more), the name's time is used instead: a file copied from an older phone carries the copy's time. That time names the note, the archive's year and month, and the index's `recorded_at`. The baseline cutoff always compares the file's modification time.

## Where data lives

| What | Where |
|---|---|
| Note | `<notes_dir>/통화/` or `<notes_dir>/음성녹음/` (above) |
| Archive copy | `<archive_dir>/<kind>/<YYYY>/<MM>/<first 12 hex of sha256>_<original file name>` (a name longer than 255 bytes is cut in the stem) |
| Index | the SQLite file at `index_path` |
| Lock | `lock` in the folder of the index: one recording is processed at a time across `run` and `process` |
| Notes being written | `tmp/` in the folder of the index: a note is written there and renamed into place, so a half-written note never appears in the folder that is synced to the phone |
| Voiceprint | the file at `owner.voiceprint` |

The index has three tables:

- `recordings`: one row per recording, key `sha256`, with `kind`, `source_name`, `bytes`, `recorded_at`, `duration_secs`, `status` (`done`, `no-speech`, `retrying`, `error`), `attempts`, `next_attempt_at`, `error_code`, `note_path` and `archive_path` (relative to `notes_dir` and `archive_dir`), and `processed_at`. A `done` or `no-speech` row never changes. Kind, name and recorded time stay as first written.
- `hashed_files`: the hash cache (path, size, modification time, hash), so a restart does not re-hash the mirrors.
- `seen_files`: since when each mirror entry at or after the cutoff is known to be in its mirror, keyed by kind and a hash of the mirror's location and the file name. Written once per entry and read only by `status`; no processing decision depends on it.

**The same content in two mirrors** (of one kind or of both kinds) is one recording. Whichever file is handled first gives the note, the archive copy and the row's `kind` and `source_name`; the other file is then already handled. This also holds while the first attempt has not finished: a retry keeps the kind, name and recorded time of the row, whichever mirror file it reads.

**What an interrupted attempt already wrote is reused where it is.** Before writing, an existing note with the recording's hash is looked for in both kinds' notes folders, and an existing archive copy (a regular file with the recording's full hash) in the recording's own month folder first and then in every kind's and month's archive folder. The note is written again in that place; the archive copy is kept as it is. A search that cannot be completed (a notes or archive folder that cannot be listed) is a temporary failure and is retried; it is never taken for "nothing there yet". A single note file that cannot be read is passed over.

**An archive file is never overwritten.** A file named `<12 hex>_.part` in the archive is a copy in progress; a backup job should skip it. The copy is checked against the recording's hash before it gets its final name. When no copy with the full hash exists anywhere and an entry in the recording's own month folder already has the same 12 characters (other content, or not a regular file), the recording fails with `io_error` instead of replacing it.

**The index is the record of what was handled, and a lost row is not repaired from the notes.** When the same content is in the mirrors under two names (or in mirrors of both kinds) and its row is lost before a later run, the existing note is written again from the file that is found first: the note file and the archive copy keep their place and name, but the note's `source` line, title and kind may switch to the other file's. There is still exactly one note.

## Failures and retries

| What happened | Result |
|---|---|
| The server cannot decode the audio (HTTP 415) | `error` with `error_code` `bad_audio`, if the mirror file still has the refused content. Left only through `process`. If the file was replaced or cannot be read again by then, the row stays `retrying` with `bad_audio` |
| No answer, timeout, another error status, an unreadable answer, an answer without `speaker_turns` | `retrying` with `server_unreachable`, `timeout` or `server_error` |
| The recording cannot be read for sending, or a note or archive step fails | `retrying` with `io_error` |
| The file cannot be hashed, or the index cannot be written | no row can be recorded: `[pass-failed]` in the log, and `run` tries the file again with the same growing waits (these are kept in memory only) |
| The file changed between the listing and the attempt | left to the next pass, which starts its stability window again |

- After the n-th failed attempt the recording waits `retry_minutes[n-1]` minutes; past the end of the list the last value repeats. The time of the next attempt is in the row, so the waits survive a restart.
- The `retrying` row with the next attempt time is written before the work starts. If an attempt ends the whole process, the recording waits its turn after the restart and the other recordings are handled first. A `retrying` row without an error code is such an attempt: in progress, or ended with the process.
- Not finding the user's voice in a call is not a failure. An error or a Rust panic in that step (the embedding model cannot be loaded; a format the built-in decoder does not read) is logged as `[no-owner]` and the note keeps numbered speakers.

Logs go to standard output and standard error, one line per event: `[start]`, `[attempt]`, `[done]`, `[no-speech]`, `[retrying]`, `[error]`, `[scan-failed]`, `[pass-failed]`, `[seen-failed]`, `[no-owner]`, `[enroll]`, `[fatal]`. They name a recording only by kind and the first 12 hex characters of its hash (`kind=call id=0123456789ab`), never by file name, phone number or text.

## Library

`local-stt-box` (the root package of this repository) depends on this crate with `default-features = false` and builds its `watch` and `status` commands on it. The public items:

| Item | What it is |
|---|---|
| `Config::load(path)`, `Config::parse(text)` | a checked configuration from a file or from TOML text |
| `run(&cfg)` | the `run` command: passes without end |
| `Watcher::open(&cfg)`, `Watcher::pass()` | the same, one pass at a time |
| `process(&cfg, kind, file, mirror)` | the `process` command; returns the status |
| `status(&cfg)` | returns a `StatusReport`. Its `Display` form is exactly the text of the `status` command. As data it also has `errors` (each `ErrorRow` with `id`, `source_name`, `error_code`), `done_without_note`, `files` (recording files at or after the cutoff, handled or not), `newest_modified` and `last_note_at` |
| `mark_handled(&cfg, select)` | records mirror files as handled without transcribing them: every recording that `select` accepts and whose content has no row yet gets a `done` row without a note, and is never sent to the server afterwards. Returns how many rows it wrote. `status` counts these rows in `done` and in `done_without_note`. The binary has no command for it |
| `enroll(&cfg, most)` | the `enroll` command (feature `owner-voice`) |
