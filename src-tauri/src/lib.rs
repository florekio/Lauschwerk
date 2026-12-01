pub mod capture;
pub mod diarize;
pub mod meeting;
pub mod models;
pub mod pipeline;
pub mod segmenter;
pub mod wav;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use transcribe_cpp::Model;

use capture::{AppInfo, Capture, Permissions, Target};
use meeting::{Meeting, MeetingSummary};
use pipeline::{Event, Sink};

struct Active {
    capture: Capture,
    /// Ends once all audio is transcribed and the meeting is finished.
    worker: JoinHandle<Result<Meeting, String>>,
    meeting: Arc<Mutex<Meeting>>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct AppState {
    asr: Mutex<Option<Model>>,
    active: Mutex<Option<Active>>,
}

fn data_dir(app: &AppHandle, name: &str) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?.join(name);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn meetings_dir(app: &AppHandle) -> Result<PathBuf, String> {
    data_dir(app, "meetings")
}

fn models_dir(app: &AppHandle) -> Result<PathBuf, String> {
    data_dir(app, "models")
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    permissions: Permissions,
    asr_ready: bool,
    diarizer_ready: bool,
    active_meeting: Option<String>,
}

#[tauri::command(async)]
fn get_status(app: AppHandle, state: State<AppState>) -> Result<Status, String> {
    let models = models_dir(&app)?;
    Ok(Status {
        permissions: capture::permissions(false)?,
        asr_ready: models::locate(&models::ASR, &models).is_some(),
        diarizer_ready: models::locate(&models::DIARIZER, &models).is_some(),
        active_meeting: state.active.lock().unwrap().as_ref().map(|a| a.meeting.lock().unwrap().id.clone()),
    })
}

#[tauri::command(async)]
fn request_permissions() -> Result<Permissions, String> {
    capture::permissions(true)
}

#[tauri::command(async)]
fn open_privacy_settings() -> Result<(), String> {
    std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        .status()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn list_apps() -> Result<Vec<AppInfo>, String> {
    capture::list_apps()
}

#[derive(Clone, Serialize)]
struct ModelProgress {
    key: String,
    done: u64,
    total: u64,
}

#[tauri::command(async)]
fn download_model(app: AppHandle, key: String) -> Result<(), String> {
    let spec = models::spec(&key).ok_or("unknown model")?;
    let dir = models_dir(&app)?;
    if models::locate(spec, &dir).is_some() {
        return Ok(());
    }
    let emitter = app.clone();
    models::download(spec, &dir, move |done, total| {
        let _ = emitter.emit("lauschwerk-model-progress", ModelProgress { key: key.clone(), done, total });
    })?;
    Ok(())
}

fn load_model(app: &AppHandle, state: &State<AppState>) -> Result<Model, String> {
    let model_path = models::locate(&models::ASR, &models_dir(app)?)
        .ok_or("the speech recognition model is not downloaded yet")?;
    let mut cached = state.asr.lock().unwrap();
    match cached.as_ref() {
        Some(model) => Ok(model.clone()),
        None => {
            let model = Model::load(&model_path).map_err(|e| format!("cannot load the speech model: {e}"))?;
            Ok(cached.insert(model).clone())
        }
    }
}

const BUSY: &str = "another recording or file is still being transcribed";

/// Starts the pipeline for `record` on the audio that `start_capture` delivers and
/// registers it as the active meeting. A worker thread waits for the audio to end,
/// then finishes the meeting (see `finish`).
fn launch(
    app: &AppHandle,
    state: &State<AppState>,
    record: Meeting,
    start_capture: impl FnOnce(mpsc::Sender<capture::Chunk>, Box<dyn Fn(String) + Send>) -> Result<Capture, String>,
) -> Result<Meeting, String> {
    let model = load_model(app, state)?;
    let root = meetings_dir(app)?;
    let models = models_dir(app)?;

    // Held until the meeting is registered, so the worker cannot finish first.
    let mut active = state.active.lock().unwrap();
    if active.is_some() {
        return Err(BUSY.into());
    }
    meeting::save(&root, &record)?;
    let dir = meeting::dir(&root, &record.id)?;

    let emitter = app.clone();
    let sink: Sink = Arc::new(move |event: Event| {
        let _ = emitter.emit("lauschwerk-event", event);
    });

    let (chunk_tx, chunk_rx) = mpsc::channel();
    let (utterance_tx, utterance_rx) = mpsc::channel();
    let error_sink = sink.clone();
    let capture = match start_capture(chunk_tx, Box::new(move |message| error_sink(Event::Error { message }))) {
        Ok(capture) => capture,
        Err(e) => {
            let _ = meeting::delete(&root, &record.id);
            return Err(e);
        }
    };

    let shared = Arc::new(Mutex::new(record.clone()));
    let cancel = Arc::new(AtomicBool::new(false));
    let recorder = {
        let sink = sink.clone();
        std::thread::spawn(move || pipeline::record(chunk_rx, &dir, utterance_tx, sink))
    };
    let transcriber = {
        let (shared, root, cancel) = (shared.clone(), root.clone(), cancel.clone());
        std::thread::spawn(move || pipeline::transcribe(model, utterance_rx, shared, &root, sink, &cancel))
    };
    let worker = {
        let (app, shared, cancel) = (app.clone(), shared.clone(), cancel.clone());
        let imported = record.imported;
        std::thread::spawn(move || {
            let recorded_ms = recorder.join().unwrap_or(0);
            let _ = transcriber.join();
            // A cancelled file is left as it is; telling speakers apart can take a while.
            let models = (!cancel.load(Ordering::Relaxed)).then_some(models.as_path());
            let result = finish(&app, &root, models, &shared, recorded_ms);
            if imported {
                // Nobody presses Stop for a file: it is done when its audio runs out.
                let state = app.state::<AppState>();
                let mut active = state.active.lock().unwrap();
                if active.as_ref().is_some_and(|a| Arc::ptr_eq(&a.meeting, &shared)) {
                    if let Some(done) = active.take() {
                        done.capture.stop();
                    }
                }
            }
            let _ = app.emit("lauschwerk-phase", "done");
            result
        })
    };

    *active = Some(Active { capture, worker, meeting: shared, cancel });
    Ok(record)
}

/// Closes a meeting once all its audio is transcribed: stores the final length
/// and, given the models folder, tells the remote speakers apart.
fn finish(
    app: &AppHandle,
    root: &std::path::Path,
    models: Option<&std::path::Path>,
    shared: &Mutex<Meeting>,
    recorded_ms: u64,
) -> Result<Meeting, String> {
    let mut record = shared.lock().unwrap().clone();
    record.duration_ms = if record.imported { recorded_ms } else { record.duration_ms.max(recorded_ms) };
    record.recording = false;
    meeting::save(root, &record)?;

    let has_remote_speech = record.segments.iter().any(|s| s.source == capture::Source::App);
    let diarizer = models.filter(|_| has_remote_speech).and_then(|dir| models::locate(&models::DIARIZER, dir));
    if let Some(model) = diarizer {
        let _ = app.emit("lauschwerk-phase", "diarizing");
        let result = wav::read(&meeting::dir(root, &record.id)?.join("app.wav"))
            .map_err(|e| e.to_string())
            .and_then(|pcm| diarize::run(&model, &pcm));
        match result {
            Ok(turns) => {
                diarize::assign(&mut record, &turns);
                meeting::save(root, &record)?;
            }
            Err(message) => {
                let _ = app.emit("lauschwerk-event", Event::Error { message });
            }
        }
    }
    *shared.lock().unwrap() = record.clone();
    Ok(record)
}

fn now() -> Result<std::time::Duration, String> {
    SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())
}

#[tauri::command(async)]
fn start_meeting(
    app: AppHandle,
    state: State<AppState>,
    target: Target,
    title: Option<String>,
) -> Result<Meeting, String> {
    if state.active.lock().unwrap().is_some() {
        return Err(BUSY.into());
    }
    if !capture::permissions(false)?.screen_recording {
        return Err("Screen & System Audio Recording permission is missing".into());
    }
    let now = now()?;
    let title = title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| target.label());
    let record = Meeting::new(format!("m-{}", now.as_millis()), title, now.as_secs(), target.label());
    launch(&app, &state, record, |chunks, on_error| Capture::start(&target, chunks, on_error))
}

/// Transcribes a sound or video file. Returns as soon as it has started; the
/// transcript arrives through the same events as a live recording, and the
/// "done" phase is emitted when it is complete.
#[tauri::command(async)]
fn import_audio(app: AppHandle, state: State<AppState>, path: String) -> Result<Meeting, String> {
    if state.active.lock().unwrap().is_some() {
        return Err(BUSY.into());
    }
    let file = PathBuf::from(&path);
    let seconds = capture::probe(&file)?;
    let name = |part: Option<&std::ffi::OsStr>| part.map(|p| p.to_string_lossy().into_owned());
    let title = name(file.file_stem()).unwrap_or_else(|| "Imported file".into());
    let target = name(file.file_name()).unwrap_or_else(|| "File".into());

    let now = now()?;
    let mut record = Meeting::new(format!("m-{}", now.as_millis()), title, now.as_secs(), target);
    record.imported = true;
    // Known up front, so the UI can show how far transcription has come.
    record.duration_ms = (seconds * 1000.0) as u64;
    launch(&app, &state, record, |chunks, on_error| Capture::decode(&file, chunks, on_error))
}

/// Ends the live recording, or cancels the file being transcribed.
#[tauri::command(async)]
fn stop_meeting(app: AppHandle, state: State<AppState>) -> Result<Meeting, String> {
    let active = state.active.lock().unwrap().take().ok_or("no meeting is being recorded")?;
    let imported = active.meeting.lock().unwrap().imported;
    // A live recording still transcribes what was said; a cancelled file does not.
    active.cancel.store(imported, Ordering::Relaxed);
    let _ = app.emit("lauschwerk-phase", "transcribing");
    active.capture.stop();
    active.worker.join().map_err(|_| "the transcription stopped unexpectedly".to_string())?
}

#[tauri::command(async)]
fn list_meetings(app: AppHandle, query: Option<String>) -> Result<Vec<MeetingSummary>, String> {
    Ok(meeting::list(&meetings_dir(&app)?, query.as_deref().unwrap_or("")))
}

#[tauri::command(async)]
fn get_meeting(app: AppHandle, state: State<AppState>, id: String) -> Result<Meeting, String> {
    if let Some(active) = state.active.lock().unwrap().as_ref() {
        let live = active.meeting.lock().unwrap();
        if live.id == id {
            return Ok(live.clone());
        }
    }
    let mut record = meeting::load(&meetings_dir(&app)?, &id)?;
    // A meeting still marked as recording that is not the active one was cut off by a crash.
    record.recording = false;
    Ok(record)
}

fn active_id(state: &State<AppState>) -> Option<String> {
    state.active.lock().unwrap().as_ref().map(|a| a.meeting.lock().unwrap().id.clone())
}

#[tauri::command(async)]
fn rename_speaker(app: AppHandle, state: State<AppState>, id: String, speaker: String, name: String) -> Result<Meeting, String> {
    if active_id(&state).as_deref() == Some(&id) {
        return Err("stop the recording before renaming speakers".into());
    }
    let root = meetings_dir(&app)?;
    let mut record = meeting::load(&root, &id)?;
    let name = name.trim();
    if name.is_empty() || !record.speakers.contains_key(&speaker) {
        return Err("invalid speaker".into());
    }
    record.speakers.insert(speaker, name.to_string());
    meeting::save(&root, &record)?;
    Ok(record)
}

#[tauri::command(async)]
fn rename_meeting(app: AppHandle, state: State<AppState>, id: String, title: String) -> Result<Meeting, String> {
    if active_id(&state).as_deref() == Some(&id) {
        return Err("stop the recording before renaming the meeting".into());
    }
    let root = meetings_dir(&app)?;
    let mut record = meeting::load(&root, &id)?;
    let title = title.trim();
    if title.is_empty() {
        return Err("the title cannot be empty".into());
    }
    record.title = title.to_string();
    meeting::save(&root, &record)?;
    Ok(record)
}

#[tauri::command(async)]
fn delete_meeting(app: AppHandle, state: State<AppState>, id: String) -> Result<(), String> {
    if active_id(&state).as_deref() == Some(&id) {
        return Err("stop the recording before deleting it".into());
    }
    meeting::delete(&meetings_dir(&app)?, &id)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .setup(|app| {
            // The app was first called Hark; carry its meetings and models over once.
            if let Ok(current) = app.path().app_data_dir() {
                let previous = current.with_file_name("app.hark.desktop");
                if previous.is_dir() && !current.exists() {
                    let _ = std::fs::rename(previous, current);
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            request_permissions,
            open_privacy_settings,
            list_apps,
            download_model,
            start_meeting,
            import_audio,
            stop_meeting,
            list_meetings,
            get_meeting,
            rename_speaker,
            rename_meeting,
            delete_meeting,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
