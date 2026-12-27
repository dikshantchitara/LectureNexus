//! Adds the icons, and links the MinGW C++ runtime statically, so the exe runs on PCs without
//! MinGW.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icons");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        return;
    }
    // whisper-rs-sys asks for "stdc++" and the linker prefers the DLL version when a folder
    // has both. This folder has only the static ones, and it is searched first.
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    for lib in ["libstdc++.a", "libwinpthread.a"] {
        let found = Command::new("g++")
            .arg(format!("-print-file-name={lib}"))
            .output()
            .expect("g++ must be on PATH");
        let path = String::from_utf8(found.stdout).unwrap();
        std::fs::copy(Path::new(path.trim()), out.join(lib))
            .unwrap_or_else(|e| panic!("Cannot copy {lib} from {path}: {e}"));
    }
    println!("cargo:rustc-link-search=native={}", out.display());

    let resources = out.join("icons.o");
    let made = Command::new("windres").arg("src/icons/icons.rc").arg(&resources).status();
    assert!(made.is_ok_and(|s| s.success()), "windres failed");
    println!("cargo:rustc-link-arg-bins={}", resources.display());
}
