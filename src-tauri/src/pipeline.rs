//! The live pipeline: captured audio -> recordings on disk + utterances -> text.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use transcribe_cpp::{Model, RunOptions};

use crate::capture::{Chunk, Source};
use crate::meeting::{self, Meeting, Segment, SPEAKER_ME, SPEAKER_OTHERS};
use crate::segmenter::{Segmenter, Utterance};
use crate::wav::WavWriter;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Segment { segment: Segment },
    Level { source: Source, level: f32 },
    Error { message: String },
}

pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// Writes both streams to disk and cuts them into utterances. Returns the length
/// of the recording in milliseconds when the capture channel closes.
pub fn record(chunks: Receiver<Chunk>, dir: &Path, utterances: Sender<(Source, Utterance)>, sink: Sink) -> u64 {
    let mut writers = [Source::App, Source::Mic].map(|source| {
        let name = if source == Source::App { "app.wav" } else { "mic.wav" };
        WavWriter::create(&dir.join(name))
            .map_err(|e| sink(Event::Error { message: format!("cannot write recording: {e}") }))
            .ok()
    });
    let mut segmenters = [Segmenter::new(), Segmenter::new()];
    let mut last_level = [Instant::now(); 2];
    let mut peak = [0f32; 2];
    let mut samples = [0u64; 2];

    for chunk in chunks {
        let index = chunk.source as usize;
        samples[index] += chunk.samples.len() as u64;
        if let Some(writer) = writers[index].as_mut() {
            if writer.write(&chunk.samples).is_err() {
                writers[index] = None;
                sink(Event::Error { message: "recording to disk failed; transcription continues".into() });
            }
        }
        peak[index] = chunk.samples.iter().fold(peak[index], |max, s| max.max(s.abs()));
        if last_level[index].elapsed() >= Duration::from_millis(100) {
            sink(Event::Level { source: chunk.source, level: peak[index] });
            last_level[index] = Instant::now();
            peak[index] = 0.0;
        }
        for utterance in segmenters[index].feed(&chunk.samples) {
            let _ = utterances.send((chunk.source, utterance));
        }
    }

    for (source, segmenter) in [Source::App, Source::Mic].into_iter().zip(segmenters.iter_mut()) {
        if let Some(utterance) = segmenter.flush() {
            let _ = utterances.send((source, utterance));
        }
    }
    for writer in writers.into_iter().flatten() {
        let _ = writer.finalize();
    }
    samples[0].max(samples[1]) * 1000 / crate::segmenter::SAMPLE_RATE as u64
}

/// Transcribes utterances as they arrive and appends them to the meeting.
/// Returns when the utterance channel closes, or early once `cancel` is set
/// (leaving the queued audio untranscribed).
pub fn transcribe(
    model: Model,
    utterances: Receiver<(Source, Utterance)>,
    meeting: Arc<Mutex<Meeting>>,
    root: &Path,
    sink: Sink,
    cancel: &AtomicBool,
) {
    let mut session = match model.session() {
        Ok(session) => session,
        Err(e) => {
            sink(Event::Error { message: format!("cannot start transcription: {e}") });
            return;
        }
    };
    let options = RunOptions::default();
    let mut next_id = 1;

    for (source, utterance) in utterances {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let text = match session.run(&utterance.samples, &options) {
            Ok(transcript) => transcript.text.trim().to_string(),
            Err(e) => {
                sink(Event::Error { message: format!("transcription failed: {e}") });
                continue;
            }
        };
        if !text.chars().any(char::is_alphanumeric) {
            continue;
        }
        let segment = Segment {
            id: next_id,
            source,
            start_ms: utterance.start_ms(),
            end_ms: utterance.end_ms(),
            text,
            speaker: if source == Source::Mic { SPEAKER_ME } else { SPEAKER_OTHERS }.to_string(),
        };
        next_id += 1;

        let snapshot = {
            let mut meeting = meeting.lock().unwrap();
            meeting.duration_ms = meeting.duration_ms.max(segment.end_ms);
            meeting.segments.push(segment.clone());
            meeting.segments.sort_by_key(|s| s.start_ms);
            meeting.clone()
        };
        // Saved after every segment so a crash loses at most one utterance.
        let _ = meeting::save(root, &snapshot);
        sink(Event::Segment { segment });
    }
}
