use std::path::Path;
use std::process::Command;

/// Builds the Swift capture helper and places it where Tauri expects a sidecar:
/// `binaries/lauschwerk-capture-<target triple>`.
fn build_helper() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let helper = manifest.join("../helper");
    println!("cargo:rerun-if-changed={}", helper.join("Package.swift").display());
    println!("cargo:rerun-if-changed={}", helper.join("Sources").display());

    let status = Command::new("swift")
        .args(["build", "-c", "release"])
        .current_dir(&helper)
        .status()
        .expect("could not run `swift build` for the capture helper (is Xcode installed?)");
    assert!(status.success(), "building the capture helper failed");

    let target = std::env::var("TARGET").unwrap();
    let binaries = manifest.join("binaries");
    std::fs::create_dir_all(&binaries).unwrap();
    std::fs::copy(
        helper.join(".build/release/lauschwerk-capture"),
        binaries.join(format!("lauschwerk-capture-{target}")),
    )
    .expect("could not copy the capture helper");
}

fn main() {
    build_helper();
    tauri_build::build()
}
