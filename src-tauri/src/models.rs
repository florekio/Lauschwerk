//! Locates and downloads the speech models (GGUF files from Hugging Face).

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub struct ModelSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub repo: &'static str,
    pub file: &'static str,
    pub bytes: u64,
}

/// Multilingual speech-to-text (25 European languages, including German and English).
pub const ASR: ModelSpec = ModelSpec {
    key: "asr",
    label: "Speech recognition (Parakeet Ultra)",
    repo: "handy-computer/parakeet-ultra-gguf",
    file: "parakeet-ultra-Q8_0.gguf",
    bytes: 740_363_168,
};

/// Speaker diarization for up to four speakers.
pub const DIARIZER: ModelSpec = ModelSpec {
    key: "diarizer",
    label: "Speaker detection (Sortformer)",
    repo: "handy-computer/diar_streaming_sortformer_4spk-v2.1-gguf",
    file: "diar_streaming_sortformer_4spk-v2.1-Q8_0.gguf",
    bytes: 139_310_336,
};

pub fn spec(key: &str) -> Option<&'static ModelSpec> {
    [&ASR, &DIARIZER].into_iter().find(|spec| spec.key == key)
}

/// Looks in Lauschwerk's own models folder, then in the Hugging Face cache (where
/// Handy and other tools keep the same files).
pub fn locate(spec: &ModelSpec, models_dir: &Path) -> Option<PathBuf> {
    let own = models_dir.join(spec.file);
    if own.is_file() {
        return Some(own);
    }
    let cache = std::env::var_os("HF_HOME")
        .map(|home| PathBuf::from(home).join("hub"))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache/huggingface/hub")))?;
    let snapshots = cache
        .join(format!("models--{}", spec.repo.replace('/', "--")))
        .join("snapshots");
    fs::read_dir(snapshots)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(spec.file))
        .find(|path| path.is_file())
}

pub fn download(
    spec: &ModelSpec,
    models_dir: &Path,
    progress: impl Fn(u64, u64),
) -> Result<PathBuf, String> {
    fs::create_dir_all(models_dir).map_err(|e| e.to_string())?;
    let target = models_dir.join(spec.file);
    let partial = models_dir.join(format!("{}.part", spec.file));
    let url = format!("https://huggingface.co/{}/resolve/main/{}", spec.repo, spec.file);

    let response = ureq::get(&url).call().map_err(|e| format!("download failed: {e}"))?;
    let total = response
        .header("Content-Length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(spec.bytes);
    let mut reader = response.into_reader();
    let mut file = fs::File::create(&partial).map_err(|e| e.to_string())?;
    let mut buffer = vec![0u8; 1 << 16];
    let mut done = 0u64;
    let mut reported = 0u64;
    loop {
        let read = reader.read(&mut buffer).map_err(|e| format!("download failed: {e}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read]).map_err(|e| e.to_string())?;
        done += read as u64;
        if done - reported >= 1 << 20 {
            reported = done;
            progress(done, total);
        }
    }
    file.sync_all().map_err(|e| e.to_string())?;
    if done != total {
        let _ = fs::remove_file(&partial);
        return Err(format!("download was cut off ({done} of {total} bytes)"));
    }
    fs::rename(&partial, &target).map_err(|e| e.to_string())?;
    progress(total, total);
    Ok(target)
}
