use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn main() {
    configure_vosk_runtime();
    tauri_build::build()
}

fn configure_vosk_runtime() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("missing manifest dir"));
    let vendor_dir = env::var("WINVOICE_VOSK_LIB_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest_dir.join("vendor").join("vosk").join("win64"));

    println!("cargo:rerun-if-env-changed=WINVOICE_VOSK_LIB_DIR");
    println!("cargo:rerun-if-changed={}", vendor_dir.display());

    if !vendor_dir.exists() {
        return;
    }

    println!("cargo:rustc-link-search=native={}", vendor_dir.display());
    println!("cargo:rustc-link-lib=dylib=libvosk");

    if let Some(target_dir) = target_profile_dir() {
        copy_runtime_dependency(&vendor_dir, &target_dir, "libvosk.dll");
        copy_runtime_dependency(&vendor_dir, &target_dir, "libgcc_s_seh-1.dll");
        copy_runtime_dependency(&vendor_dir, &target_dir, "libstdc++-6.dll");
        copy_runtime_dependency(&vendor_dir, &target_dir, "libwinpthread-1.dll");
    }
}

fn target_profile_dir() -> Option<PathBuf> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").ok()?);
    out_dir.ancestors().nth(3).map(Path::to_path_buf)
}

fn copy_runtime_dependency(source_dir: &Path, target_dir: &Path, file_name: &str) {
    let source = source_dir.join(file_name);
    let target = target_dir.join(file_name);

    if source.exists() {
        let _ = fs::copy(source, target);
    }
}
