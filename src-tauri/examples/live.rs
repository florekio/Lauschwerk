//! Records and transcribes live for a few seconds without the UI, to test the
//! capture path end to end.
//!
//!   cargo run --release --example live -- <pid | system> <seconds>

use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lauschwerk_lib::capture::{Capture, Target};
use lauschwerk_lib::meeting::Meeting;
use lauschwerk_lib::pipeline::{self, Event, Sink};
use lauschwerk_lib::models;
use transcribe_cpp::Model;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: live <pid | system> <seconds>";
    let target = match args.first().ok_or(usage)?.as_str() {
        "system" => Target::System,
        pid => Target::App { pid: pid.parse().map_err(|_| usage)?, name: "app".into() },
    };
    let seconds: u64 = args.get(1).ok_or(usage)?.parse().map_err(|_| usage)?;

    let asr = models::locate(&models::ASR, std::path::Path::new("/nonexistent")).ok_or("speech model not found")?;
    let model = Model::load(&asr).map_err(|e| e.to_string())?;

    let root = std::env::temp_dir().join("lauschwerk-live");
    let record = Meeting::new("live".into(), "Live test".into(), 0, target.label());
    let dir = root.join(&record.id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let sink: Sink = Arc::new(|event: Event| match event {
        Event::Segment { segment } => println!("[{:>6} ms] {:?}: {}", segment.start_ms, segment.source, segment.text),
        Event::Error { message } => println!("error: {message}"),
        Event::Level { .. } => {}
    });

    let (chunk_tx, chunk_rx) = mpsc::channel();
    let (utterance_tx, utterance_rx) = mpsc::channel();
    let error_sink = sink.clone();
    let capture = Capture::start(&target, chunk_tx, move |message| error_sink(Event::Error { message }))?;
    let recorder = {
        let sink = sink.clone();
        std::thread::spawn(move || pipeline::record(chunk_rx, &dir, utterance_tx, sink))
    };
    let shared = Arc::new(Mutex::new(record));
    let transcriber = {
        let shared = shared.clone();
        std::thread::spawn(move || pipeline::transcribe(model, utterance_rx, shared, &root, sink, &AtomicBool::new(false)))
    };

    std::thread::sleep(Duration::from_secs(seconds));
    capture.stop();
    recorder.join().unwrap();
    transcriber.join().unwrap();
    println!("{} segments", shared.lock().unwrap().segments.len());
    Ok(())
}
