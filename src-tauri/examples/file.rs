//! Transcribes a sound or video file the way "Transcribe a file…" does, without the UI.
//!
//!   cargo run --release --example file -- <path>

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use lauschwerk_lib::capture::{self, Capture};
use lauschwerk_lib::meeting::Meeting;
use lauschwerk_lib::pipeline::{self, Event, Sink};
use lauschwerk_lib::{diarize, models, wav};
use transcribe_cpp::Model;

fn main() -> Result<(), String> {
    let file = PathBuf::from(std::env::args().nth(1).ok_or("usage: file <path>")?);
    println!("{:.1} s of audio", capture::probe(&file)?);

    let models_dir = Path::new("/nonexistent");
    let asr = models::locate(&models::ASR, models_dir).ok_or("speech model not found in the Hugging Face cache")?;
    let model = Model::load(&asr).map_err(|e| e.to_string())?;

    let root = std::env::temp_dir().join("lauschwerk-file");
    let record = Meeting::new("file".into(), "File test".into(), 0, "file".into());
    let dir = root.join(&record.id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let sink: Sink = Arc::new(|event: Event| match event {
        Event::Segment { segment } => println!("[{:>6} ms] {}", segment.start_ms, segment.text),
        Event::Error { message } => println!("error: {message}"),
        Event::Level { .. } => {}
    });

    let (chunk_tx, chunk_rx) = mpsc::channel();
    let (utterance_tx, utterance_rx) = mpsc::channel();
    let error_sink = sink.clone();
    let started = std::time::Instant::now();
    let capture = Capture::decode(&file, chunk_tx, move |message| error_sink(Event::Error { message }))?;
    let recorder = {
        let (sink, dir) = (sink.clone(), dir.clone());
        std::thread::spawn(move || pipeline::record(chunk_rx, &dir, utterance_tx, sink))
    };
    let shared = Arc::new(Mutex::new(record));
    pipeline::transcribe(model, utterance_rx, shared.clone(), &root, sink, &AtomicBool::new(false));
    let recorded_ms = recorder.join().unwrap();
    capture.stop();
    println!("decoded {recorded_ms} ms, transcribed in {:.1} s", started.elapsed().as_secs_f64());

    let mut record = shared.lock().unwrap().clone();
    if let Some(model) = models::locate(&models::DIARIZER, models_dir).or_else(|| std::env::var_os("LAUSCHWERK_DIARIZER").map(PathBuf::from)) {
        let pcm = wav::read(&dir.join("app.wav")).map_err(|e| e.to_string())?;
        diarize::assign(&mut record, &diarize::run(&model, &pcm)?);
        let speakers: std::collections::BTreeSet<_> = record.segments.iter().map(|s| s.speaker.as_str()).collect();
        println!("speakers: {speakers:?}");
    }
    Ok(())
}
