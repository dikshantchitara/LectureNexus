//! Adds the icons and the facts that Windows shows under Properties > Details, and links the MinGW C++ runtime statically, so the exe runs on PCs without
//! MinGW.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The same as in Cargo.toml.
const AUTHOR: &str = env!("CARGO_PKG_AUTHORS");

/// What Windows shows about the exe.
fn facts() -> String {
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let facts = [
        ("CompanyName", AUTHOR.to_owned()),
        ("FileDescription", "LectureNexus".to_owned()),
        ("FileVersion", version.clone()),
        ("InternalName", "LectureNexus".to_owned()),
        ("LegalCopyright", format!("Copyright \u{a9} 2026 {AUTHOR}. MIT licence.")),
        ("OriginalFilename", "LectureNexus.exe".to_owned()),
        ("ProductName", "LectureNexus".to_owned()),
        ("ProductVersion", version.clone()),
        ("Comments", std::env::var("CARGO_PKG_REPOSITORY").unwrap()),
    ];
    let lines: String = facts.iter().map(|(name, text)| format!("VALUE \"{name}\", \"{text}\"\n")).collect();
    let numbers = version.replace('.', ",") + ",0";
    // 1033 is English, and 1200 is Unicode.
    format!(
        "1 VERSIONINFO\nFILEVERSION {numbers}\nPRODUCTVERSION {numbers}\nFILEOS 0x40004\nFILETYPE 1\nBEGIN\n\
         BLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"040904B0\"\nBEGIN\n{lines}END\nEND\n\
         BLOCK \"VarFileInfo\"\nBEGIN\nVALUE \"Translation\", 1033, 1200\nEND\nEND\n"
    )
}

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

    if std::env::var_os("CARGO_FEATURE_VULKAN").is_some() {
        println!("cargo:rerun-if-changed=src/guard.cpp");
        let guard = out.join("guard.o");
        let made = Command::new("g++").args(["-O2", "-c", "src/guard.cpp", "-o"]).arg(&guard).status();
        assert!(made.is_ok_and(|s| s.success()), "g++ failed");
        let made = Command::new("ar").arg("crs").arg(out.join("libguard.a")).arg(&guard).status();
        assert!(made.is_ok_and(|s| s.success()), "ar failed");
        // As a library, it comes before the ones that it needs.
        println!("cargo:rustc-link-lib=static:+whole-archive=guard");
        for name in ["whisper_init_from_file_with_params_no_state", "whisper_init_state", "whisper_full_with_state"] {
            println!("cargo:rustc-link-arg=-Wl,--wrap={name}");
        }
    }

    let (list, resources) = (out.join("app.rc"), out.join("app.o"));
    let icons = std::fs::read_to_string("src/icons/icons.rc").unwrap();
    std::fs::write(&list, icons + "\n" + &facts()).unwrap();
    let made = Command::new("windres").arg("--codepage=65001").arg(&list).arg(&resources).status();
    assert!(made.is_ok_and(|s| s.success()), "windres failed");
    println!("cargo:rustc-link-arg-bins={}", resources.display());
}
