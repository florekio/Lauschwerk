pub mod capture;
pub mod diarize;
pub mod meeting;
pub mod models;
pub mod pipeline;
pub mod segmenter;
pub mod wav;

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use transcribe_cpp::Model;

use capture::{AppInfo, Capture, Permissions, Target};
use meeting::{Meeting, MeetingSummary};
use pipeline::{Event, Sink};

struct Active {
    capture: Capture,
    recorder: JoinHandle<()>,
    transcriber: JoinHandle<()>,
    meeting: Arc<Mutex<Meeting>>,
    started: Instant,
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

#[tauri::command(async)]
fn start_meeting(
    app: AppHandle,
    state: State<AppState>,
    target: Target,
    title: Option<String>,
) -> Result<Meeting, String> {
    if state.active.lock().unwrap().is_some() {
        return Err("a meeting is already being recorded".into());
    }
    if !capture::permissions(false)?.screen_recording {
        return Err("Screen & System Audio Recording permission is missing".into());
    }
    let model_path = models::locate(&models::ASR, &models_dir(&app)?)
        .ok_or("the speech recognition model is not downloaded yet")?;
    let model = {
        let mut cached = state.asr.lock().unwrap();
        match cached.as_ref() {
            Some(model) => model.clone(),
            None => {
                let model = Model::load(&model_path).map_err(|e| format!("cannot load the speech model: {e}"))?;
                cached.insert(model).clone()
            }
        }
    };

    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?;
    let root = meetings_dir(&app)?;
    let title = title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| target.label());
    let record = Meeting::new(format!("m-{}", now.as_millis()), title, now.as_secs(), target.label());
    meeting::save(&root, &record)?;
    let dir = meeting::dir(&root, &record.id)?;

    let emitter = app.clone();
    let sink: Sink = Arc::new(move |event: Event| {
        let _ = emitter.emit("lauschwerk-event", event);
    });

    let (chunk_tx, chunk_rx) = mpsc::channel();
    let (utterance_tx, utterance_rx) = mpsc::channel();
    let error_sink = sink.clone();
    let capture = Capture::start(&target, chunk_tx, move |message| error_sink(Event::Error { message }))?;

    let shared = Arc::new(Mutex::new(record.clone()));
    let recorder = {
        let sink = sink.clone();
        std::thread::spawn(move || pipeline::record(chunk_rx, &dir, utterance_tx, sink))
    };
    let transcriber = {
        let shared = shared.clone();
        std::thread::spawn(move || pipeline::transcribe(model, utterance_rx, shared, &root, sink))
    };

    let mut active = state.active.lock().unwrap();
    if active.is_some() {
        // Lost a race with another start; the threads end once capture stops.
        capture.stop();
        return Err("a meeting is already being recorded".into());
    }
    *active = Some(Active { capture, recorder, transcriber, meeting: shared, started: Instant::now() });
    Ok(record)
}

#[tauri::command(async)]
fn stop_meeting(app: AppHandle, state: State<AppState>) -> Result<Meeting, String> {
    let active = state.active.lock().unwrap().take().ok_or("no meeting is being recorded")?;
    let root = meetings_dir(&app)?;
    let phase = |name: &str| {
        let _ = app.emit("lauschwerk-phase", name);
    };

    phase("transcribing");
    let elapsed = active.started.elapsed().as_millis() as u64;
    active.capture.stop();
    let _ = active.recorder.join();
    let _ = active.transcriber.join();

    let mut record = active.meeting.lock().unwrap().clone();
    record.duration_ms = record.duration_ms.max(elapsed);
    record.recording = false;
    meeting::save(&root, &record)?;

    let has_remote_speech = record.segments.iter().any(|s| s.source == capture::Source::App);
    if let (true, Some(model)) = (has_remote_speech, models::locate(&models::DIARIZER, &models_dir(&app)?)) {
        phase("diarizing");
        let result = wav::read(&meeting::dir(&root, &record.id)?.join("app.wav"))
            .map_err(|e| e.to_string())
            .and_then(|pcm| diarize::run(&model, &pcm));
        match result {
            Ok(turns) => {
                diarize::assign(&mut record, &turns);
                meeting::save(&root, &record)?;
            }
            Err(message) => {
                let _ = app.emit("lauschwerk-event", Event::Error { message });
            }
        }
    }
    phase("done");
    Ok(record)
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
