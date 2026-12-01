//! Runs the `lauschwerk-capture` helper and turns its output into two gap-free
//! 16 kHz mono streams that share one timeline.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::segmenter::SAMPLE_RATE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    App,
    Mic,
}

pub struct Chunk {
    pub source: Source,
    pub samples: Vec<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub pid: i32,
    pub name: String,
    pub bundle_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    App { pid: i32, name: String },
    System,
}

impl Target {
    pub fn label(&self) -> String {
        match self {
            Target::App { name, .. } => name.clone(),
            Target::System => "All system audio".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Permissions {
    pub screen_recording: bool,
    pub microphone: bool,
}

/// Finds the helper: an explicit override, the bundled sidecar next to the
/// executable, or the Swift build output during development.
pub fn helper_path() -> PathBuf {
    if let Some(path) = std::env::var_os("LAUSCHWERK_HELPER") {
        return PathBuf::from(path);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(candidate) = exe.parent().map(|dir| dir.join("lauschwerk-capture")) {
            if candidate.exists() {
                return candidate;
            }
        }
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../helper/.build/release/lauschwerk-capture")
}

fn helper_error(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .rev()
        .find_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            Some(value.get("message")?.as_str()?.to_string())
        })
        .unwrap_or_else(|| "the capture helper failed".into())
}

fn run_helper(args: &[&str]) -> Result<Vec<u8>, String> {
    let mut child = Command::new(helper_path())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run the capture helper: {e}"))?;
    // The system capture service occasionally never answers; do not hang with it.
    // (These commands print far less than a pipe buffer, so waiting before reading is safe.)
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("macOS did not answer the capture request; try again".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(helper_error(&output.stderr))
    }
}

pub fn permissions(request: bool) -> Result<Permissions, String> {
    let args: &[&str] = if request { &["permission", "--request"] } else { &["permission"] };
    serde_json::from_slice(&run_helper(args)?).map_err(|e| e.to_string())
}

pub fn list_apps() -> Result<Vec<AppInfo>, String> {
    serde_json::from_slice(&run_helper(&["list"])?).map_err(|e| e.to_string())
}

/// Length in seconds of the audio in a sound or video file; an error if macOS cannot read it.
pub fn probe(file: &Path) -> Result<f64, String> {
    let file = file.to_str().ok_or("the file name is not valid text")?;
    let value: serde_json::Value =
        serde_json::from_slice(&run_helper(&["probe", "--file", file])?).map_err(|e| e.to_string())?;
    value.get("seconds").and_then(|s| s.as_f64()).ok_or_else(|| "could not read the file's length".into())
}

pub struct Capture {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Capture {
    /// Starts capturing. Audio arrives on `chunks`; a helper failure is reported
    /// once through `on_error`. The channel closes when the helper exits.
    pub fn start(
        target: &Target,
        chunks: Sender<Chunk>,
        on_error: impl Fn(String) + Send + 'static,
    ) -> Result<Capture, String> {
        let mut command = Command::new(helper_path());
        command.arg("capture");
        match target {
            Target::App { pid, .. } => command.arg("--pid").arg(pid.to_string()),
            Target::System => command.arg("--system"),
        };
        Capture::spawn(command, chunks, on_error)
    }

    /// Streams the audio of a sound or video file as if it were app audio. The
    /// channel closes when the whole file has been read.
    pub fn decode(
        file: &Path,
        chunks: Sender<Chunk>,
        on_error: impl Fn(String) + Send + 'static,
    ) -> Result<Capture, String> {
        let mut command = Command::new(helper_path());
        command.arg("decode").arg("--file").arg(file);
        Capture::spawn(command, chunks, on_error)
    }

    fn spawn(
        mut command: Command,
        chunks: Sender<Chunk>,
        on_error: impl Fn(String) + Send + 'static,
    ) -> Result<Capture, String> {
        command.arg("--exit-on-stdin-close");
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not start the capture helper: {e}"))?;

        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let stdin = child.stdin.take();

        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                if value.get("event").and_then(|e| e.as_str()) == Some("error") {
                    let message = value.get("message").and_then(|m| m.as_str()).unwrap_or("capture failed");
                    on_error(message.to_string());
                }
            }
        });
        std::thread::spawn(move || read_frames(stdout, chunks));

        Ok(Capture { child, stdin })
    }

    /// Asks the helper to stop and waits for it to exit.
    pub fn stop(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if Instant::now() > deadline => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }
}

/// Keeps each stream aligned to the shared clock: ScreenCaptureKit may deliver
/// nothing while an app is silent, so gaps are filled with zeros.
struct Timeline {
    origin: Option<f64>,
    written: [u64; 2],
}

impl Timeline {
    fn align(&mut self, source: Source, pts: f64, samples: Vec<f32>) -> Vec<f32> {
        let origin = *self.origin.get_or_insert(pts);
        let index = source as usize;
        let expected = self.written[index] as f64 / SAMPLE_RATE as f64;
        let gap = (pts - origin) - expected;
        let mut out = samples;
        // Ignore jitter; cap the fill so a bogus timestamp cannot allocate hours.
        if gap > 0.05 && gap < 4.0 * 3600.0 {
            let fill = (gap * SAMPLE_RATE as f64) as usize;
            let mut padded = vec![0.0; fill];
            padded.append(&mut out);
            out = padded;
        }
        self.written[index] += out.len() as u64;
        out
    }
}

fn read_frames(mut stdout: impl Read, chunks: Sender<Chunk>) {
    let mut timeline = Timeline { origin: None, written: [0; 2] };
    let mut header = [0u8; 13];
    loop {
        if stdout.read_exact(&mut header).is_err() {
            return;
        }
        let source = match header[0] {
            b'A' => Source::App,
            b'M' => Source::Mic,
            _ => return, // protocol error
        };
        let pts = f64::from_le_bytes(header[1..9].try_into().unwrap());
        let count = u32::from_le_bytes(header[9..13].try_into().unwrap()) as usize;
        if count > 16_000 * 60 {
            return;
        }
        let mut bytes = vec![0u8; count * 4];
        if stdout.read_exact(&mut bytes).is_err() {
            return;
        }
        let samples = bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let samples = timeline.align(source, pts, samples);
        if chunks.send(Chunk { source, samples }).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_stream_is_padded_onto_shared_clock() {
        let mut timeline = Timeline { origin: None, written: [0; 2] };
        assert_eq!(timeline.align(Source::App, 100.0, vec![0.5; 1600]).len(), 1600);
        // The mic starts one second after the app stream did.
        assert_eq!(timeline.align(Source::Mic, 101.0, vec![0.5; 1600]).len(), 16_000 + 1600);
        // Contiguous audio is passed through untouched.
        assert_eq!(timeline.align(Source::App, 100.1, vec![0.5; 1600]).len(), 1600);
        // Two seconds of app silence were skipped by the helper.
        assert_eq!(timeline.align(Source::App, 102.2, vec![0.5; 1600]).len(), 32_000 + 1600);
    }
}
