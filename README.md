# Lauschwerk

Local meeting transcription for macOS. Pick an app (or all system audio) and
Lauschwerk transcribes the meeting live. Your microphone is "Me", everything the
app plays is "Others", and after the meeting the remote speakers are told apart.
Audio and transcripts stay on the Mac.

Inspired by [Handy](https://github.com/cjpais/Handy) and built on the same speech
library, [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp).

## Features

- **Live transcript** while the meeting runs, in 25 European languages including
  English and German (Parakeet), running on the GPU.
- **Any source**: one app such as Zoom, Teams or a browser, or all system audio.
- **Files too**: transcribe an existing recording (wav, mp3, m4a, aac, aiff, caf,
  flac) or the sound of a video (mp4, mov).
- **Search** across titles and full transcripts.
- **Speaker detection** after the meeting for up to four remote speakers
  (Sortformer). Speakers can be renamed.
- **Recordings kept**: each meeting is a folder with `meeting.json`, `app.wav` and
  `mic.wav`.
- **Markdown export** of the finished transcript.

## Install

Requires macOS 15 or later on Apple Silicon.

1. Download the `.dmg` from the [latest release](https://github.com/florekio/Lauschwerk/releases/latest),
   open it and drag **Lauschwerk** into **Applications**.
2. The builds are not notarized, so clear the quarantine flag once:
   ```sh
   xattr -dr com.apple.quarantine /Applications/Lauschwerk.app
   ```
3. Start the app and follow the setup card: grant **Screen & System Audio
   Recording** (needed to hear another app; no video is used) and **Microphone**,
   then download the two models (about 880 MB together). The speech model is
   reused from Handy's Hugging Face cache if it is already there.

Because the builds are only ad-hoc signed, macOS may ask for the two permissions
again after an update.

## Use

1. **New recording**, then pick an app or **All system audio**.
2. Talk. The transcript fills in a few seconds behind the conversation.
3. **Stop**. Speaker detection runs and replaces "Others" with Speaker 1, 2, …
4. Click a speaker name to rename it, or copy the transcript as Markdown.

To transcribe a recording you already have, choose **Transcribe a file…** next to
the meeting list. It appears as a meeting, with all speakers detected from the one
audio track. Ogg, Opus and WebM files are not supported.

Use headphones. Without them the microphone also hears the other participants and
their words can appear twice.

## Develop

Requirements: Xcode, Rust, Node with pnpm, CMake.

```sh
pnpm install
pnpm tauri dev
```

The first build compiles the speech library and takes a few minutes. In
development the macOS permissions belong to the terminal you launch from, and the
terminal must be restarted after granting them.

Other commands:

```sh
pnpm tauri build --bundles app          # release build -> src-tauri/target/release/bundle/macos/
cd src-tauri && cargo test              # unit tests
```

Two examples exercise the pipeline without the UI:

```sh
cd src-tauri
# WAV files (16 kHz mono 16-bit) through transcription and speaker detection; needs no permissions
cargo run --release --example offline -- app.wav [mic.wav]
# a sound or video file, the way "Transcribe a file…" does it
cargo run --release --example file -- recording.mp3
# real capture for a few seconds
cargo run --release --example live -- <pid | system> <seconds>
```

### How it works

```
helper/ (Swift)      ScreenCaptureKit: app audio + microphone -> 16 kHz mono frames on stdout
src-tauri/ (Rust)    capture.rs    runs the helper, aligns both streams on one timeline
                     segmenter.rs  voice activity detection -> utterances
                     pipeline.rs   recordings to disk, utterances -> text (Parakeet)
                     diarize.rs    after the meeting: who spoke when (Sortformer)
                     meeting.rs    one folder per meeting: meeting.json, app.wav, mic.wav
                     models.rs     finds or downloads the models
src/ (React)         setup, source picker, live transcript, speaker renaming, Markdown export
```

The capture helper and its output format are described in
[helper/README.md](helper/README.md).

Data lives in `~/Library/Application Support/app.lauschwerk.desktop/`
(`meetings/` and `models/`).

### CI and releases

- **CI** (`.github/workflows/ci.yml`) runs on every push to `main` and on pull
  requests: type-check, unit tests, release build. The app is attached to the run
  as the `Lauschwerk-arm64` artifact.
- **Release** (`.github/workflows/release.yml`) runs when a `v*` tag is pushed and
  publishes a GitHub release with a `.dmg` and a `.zip`. The tag sets the version:
  ```sh
  git tag v0.1.0 && git push origin v0.1.0
  ```
  It can also be started by hand from the Actions tab with a version number.

## Known limits

- Speaker detection handles up to four remote speakers and runs only after the
  meeting ends.
- A single browser tab cannot be isolated; choosing a browser captures all of its tabs.
- No echo cancellation, hence the headphones.
- Apple Silicon and macOS 15+ only.
