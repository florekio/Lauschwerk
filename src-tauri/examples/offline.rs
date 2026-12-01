//! Runs the pipeline on WAV files instead of live capture, to test voice
//! detection, transcription and speaker detection without any permissions.
//!
//!   cargo run --release --example offline -- <app.wav> [mic.wav]
//!
//! Input must be 16 kHz mono 16-bit PCM. Prints the resulting meeting as JSON.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use lauschwerk_lib::capture::{Chunk, Source};
use lauschwerk_lib::meeting::Meeting;
use lauschwerk_lib::pipeline::{self, Event, Sink};
use lauschwerk_lib::{diarize, models, wav};
use transcribe_cpp::Model;

fn main() -> Result<(), String> {
    let args: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let app_wav = args.first().ok_or("usage: offline <app.wav> [mic.wav]")?;
    let models_dir = Path::new("/nonexistent");
    let asr = models::locate(&models::ASR, models_dir).ok_or("speech model not found in the Hugging Face cache")?;

    let root = std::env::temp_dir().join("lauschwerk-offline");
    let record = Meeting::new("offline".into(), "Offline test".into(), 0, "file".into());
    let dir = root.join(&record.id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let sink: Sink = Arc::new(|event: Event| match event {
        Event::Segment { segment } => eprintln!("[{:>6} ms] {:?}: {}", segment.start_ms, segment.source, segment.text),
        Event::Error { message } => eprintln!("error: {message}"),
        Event::Level { .. } => {}
    });

    let (chunk_tx, chunk_rx) = mpsc::channel();
    let (utterance_tx, utterance_rx) = mpsc::channel();
    let streams: Vec<(Source, Vec<f32>)> = [(Source::App, Some(app_wav)), (Source::Mic, args.get(1))]
        .into_iter()
        .filter_map(|(source, path)| Some((source, wav::read(path?).ok()?)))
        .collect();
    // Interleave the files in 100 ms chunks, the way live capture delivers them.
    let longest = streams.iter().map(|(_, pcm)| pcm.len()).max().unwrap_or(0);
    for start in (0..longest).step_by(1600) {
        for (source, pcm) in &streams {
            if start < pcm.len() {
                let samples = pcm[start..(start + 1600).min(pcm.len())].to_vec();
                chunk_tx.send(Chunk { source: *source, samples }).unwrap();
            }
        }
    }
    drop(chunk_tx);

    let model = Model::load(&asr).map_err(|e| e.to_string())?;
    let shared = Arc::new(Mutex::new(record));
    let recorder = {
        let sink = sink.clone();
        std::thread::spawn(move || pipeline::record(chunk_rx, &dir, utterance_tx, sink))
    };
    let started = std::time::Instant::now();
    pipeline::transcribe(model, utterance_rx, shared.clone(), &root, sink, &AtomicBool::new(false));
    recorder.join().unwrap();
    eprintln!("transcribed {:.1} s of audio in {:.1} s", longest as f64 / 16000.0, started.elapsed().as_secs_f64());

    let mut record = shared.lock().unwrap().clone();
    match models::locate(&models::DIARIZER, models_dir).or_else(|| std::env::var_os("LAUSCHWERK_DIARIZER").map(PathBuf::from)) {
        Some(model) => {
            let started = std::time::Instant::now();
            let turns = diarize::run(&model, &streams[0].1)?;
            eprintln!("speaker detection took {:.1} s, {} turns", started.elapsed().as_secs_f64(), turns.len());
            diarize::assign(&mut record, &turns);
        }
        None => eprintln!("speaker model not found; set LAUSCHWERK_DIARIZER to a .gguf to test it"),
    }
    println!("{}", serde_json::to_string_pretty(&record).unwrap());
    Ok(())
}
