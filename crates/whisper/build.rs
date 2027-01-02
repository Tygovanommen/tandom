//! Passes on which whisper.cpp the package `whisper-rs-sys` holds (its own version is another one), and adds what that needs on a Mac.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=DEP_WHISPER_WHISPER_CPP_VERSION");
    println!("cargo:rustc-env=WHISPER_CPP_VERSION={}", std::env::var("DEP_WHISPER_WHISPER_CPP_VERSION").unwrap_or_else(|_| "unknown".into()));
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // whisper.cpp asks which macOS it runs on, before it uses what older ones do not have. The function for that is in the
        // compiler's own library, which Rust leaves out.
        let clang = std::process::Command::new("clang").arg("--print-resource-dir").output().expect("clang, of the Xcode command line tools");
        println!("cargo:rustc-link-search={}/lib/darwin", String::from_utf8_lossy(&clang.stdout).trim());
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    }
}
