# lauschwerk-capture

The Swift command-line helper that does the audio capture for Lauschwerk. The Rust
app runs it as a child process and reads audio from its stdout. `src-tauri/build.rs`
builds it automatically; to build it alone:

```sh
swift build -c release
.build/release/lauschwerk-capture list
```

## Commands

| Command | What it does |
| --- | --- |
| `permission [--request]` | Prints `{"screenRecording": bool, "microphone": bool}`. With `--request`, macOS shows its permission prompts. |
| `list` | Prints the running apps as JSON (`pid`, `name`, `bundleId`). |
| `probe --file PATH` | Prints `{"seconds": n}`, the length of the audio in a sound or video file. Fails if macOS cannot decode it. |
| `decode --file PATH` | Streams the file's audio as `A` frames, all tracks mixed to mono, then exits. Accepts `--exit-on-stdin-close`. |
| `capture (--pid N \| --bundle ID \| --system)` | Captures one app, or all system audio, plus the microphone. |

Options for `capture`:

| Option | Meaning |
| --- | --- |
| `--no-mic` | Do not capture the microphone. |
| `--mic-device ID` | Use a specific input device instead of the default. |
| `--exit-on-stdin-close` | Stop when stdin closes. The app uses this so the helper never outlives it. |
| `--wav-dir DIR --seconds S` | Test mode: record for `S` seconds into `DIR/app.wav` and `DIR/mic.wav` instead of streaming. |

## Output

Audio goes to **stdout** as binary frames, 16 kHz mono:

```
tag    u8        'A' = app audio, 'M' = microphone
pts    f64 LE    start of the frame in seconds, on the host clock
count  u32 LE    number of samples
data   count × f32 LE
```

Both streams carry timestamps from the same clock, so the app can line them up.

Status goes to **stderr** as one JSON object per line, for example
`{"event":"started"}`, `{"event":"restarted"}`, `{"event":"stopped"}` or
`{"event":"error","message":"…"}`.

## Notes

- App audio comes from ScreenCaptureKit, the microphone from a separate
  `AVCaptureSession`.
- `list` deliberately uses `NSWorkspace` rather than ScreenCaptureKit, because a
  second process querying ScreenCaptureKit was seen to interrupt a running capture.
- If macOS stops the stream with an error, the helper restarts it (up to five times
  per minute) and reports `restarted`.
- Command-line players such as `afplay` and `say` are not visible to
  ScreenCaptureKit, so they cannot be used as a test source.
