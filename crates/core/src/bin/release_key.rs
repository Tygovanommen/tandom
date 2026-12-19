//! Signs Tandom releases, so the updater installs only files that came from whoever holds the key
//! (see `tandom_core::update::RELEASE_KEY`).
//!
//! - `release_key new <key file>`: makes a new key pair, writes the private key (PKCS#8) to
//!   `<key file>` (readable by you only) and prints the public key to put in `RELEASE_KEY`.
//! - `release_key sign <key file> <file>`: writes `<file>.sig`, the signature the updater checks.
//!
//! The key file may also be given as `TANDOM_SIGNING_KEY` (its contents in base64), for CI.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["new", key] => new_key(Path::new(key)),
        ["sign", key, file] => sign(Some(Path::new(key)), Path::new(file)),
        ["sign", file] => sign(None, Path::new(file)),
        _ => Err("Usage: release_key new <key file> | release_key sign [<key file>] <file>".to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn new_key(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Err(format!("{} exists already; not overwriting a key.", path.display()));
    }
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| "Could not make a key.")?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| "Could not read the new key.")?;
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    }
    write_private(path, pkcs8.as_ref())?;
    println!("Private key: {} (keep a backup; without it no update can be published)", path.display());
    println!("Public key for RELEASE_KEY: {}", STANDARD.encode(pair.public_key().as_ref()));
    Ok(())
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    file.write_all(bytes).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

fn sign(key: Option<&Path>, file: &Path) -> Result<(), String> {
    let pkcs8 = match (key, std::env::var("TANDOM_SIGNING_KEY").ok().filter(|k| !k.trim().is_empty())) {
        (Some(path), _) => std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?,
        (None, Some(text)) => STANDARD.decode(text.trim()).map_err(|e| format!("TANDOM_SIGNING_KEY is not base64: {e}"))?,
        (None, None) => return Err("No key: give a key file or set TANDOM_SIGNING_KEY.".to_string()),
    };
    let pair = Ed25519KeyPair::from_pkcs8(&pkcs8).map_err(|_| "That is not an Ed25519 key made by `release_key new`.")?;
    let public = STANDARD.encode(pair.public_key().as_ref());
    if public != tandom_core::update::RELEASE_KEY {
        return Err(format!("This key ({public}) is not the one the app trusts (update::RELEASE_KEY)."));
    }
    let data = std::fs::read(file).map_err(|e| format!("Could not read {}: {e}", file.display()))?;
    let signature = STANDARD.encode(pair.sign(&data).as_ref());
    let mut out = PathBuf::from(file.as_os_str());
    out.as_mut_os_string().push(".sig");
    std::fs::write(&out, format!("{signature}\n")).map_err(|e| format!("Could not write {}: {e}", out.display()))?;
    println!("{}", out.display());
    Ok(())
}
