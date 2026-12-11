//! Plugin packaging (docs/PLUGINS.md "Writing a plugin"):
//!
//! ```sh
//! fiscenvo-plugin keygen > publisher.key        # the secret key; the public key goes to stderr
//! fiscenvo-plugin pack manifest.json plugin.wasm publisher.key > plugin.fpk
//! fiscenvo-plugin verify plugin.fpk
//! ```
//!
//! `pack` writes the signing key's public half into the manifest's `publisher.key`, checks the manifest
//! like the server does and signs SHA-256(manifest bytes) ‖ SHA-256(wasm) with Ed25519.

use std::process::ExitCode;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use fiscenvo::plugins::manifest::{self, PackageIn};

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{path}: {e}"))
}

fn secret(path: &str) -> Result<[u8; 32], String> {
    let text = String::from_utf8(read(path)?).map_err(|_| format!("{path}: not a key file"))?;
    B64.decode(text.trim())
        .ok()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| format!("{path}: not a key from `keygen`"))
}

fn run(args: &[String]) -> Result<(), String> {
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["keygen"] => {
            let key = fiscenvo::crypto::random_bytes::<32>();
            println!("{}", B64.encode(key));
            eprintln!("public key: {}", manifest::public_key(&key));
            Ok(())
        }
        ["pack", manifest_path, wasm_path, key_path] => {
            let key = secret(key_path)?;
            let mut m: serde_json::Value =
                serde_json::from_slice(&read(manifest_path)?).map_err(|e| format!("{manifest_path}: {e}"))?;
            m["publisher"]["key"] = manifest::public_key(&key).into();
            let bytes = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
            let pkg = manifest::sign(&bytes, &read(wasm_path)?, &key);
            manifest::open(&pkg).map_err(|e| format!("the package would be refused: {e:?}"))?;
            println!("{}", serde_json::to_string(&pkg).map_err(|e| e.to_string())?);
            Ok(())
        }
        ["verify", path] => {
            let pkg: PackageIn = serde_json::from_slice(&read(path)?).map_err(|e| format!("{path}: {e}"))?;
            let p = manifest::open(&pkg).map_err(|e| format!("refused: {e:?}"))?;
            let m = &p.manifest;
            println!("signature OK: {} {} by {} ({})", m.id, m.version, m.publisher.name, m.publisher.key);
            println!("package hash: {}", p.hash);
            println!("permissions: {}", m.requested().join(", "));
            Ok(())
        }
        _ => Err(
            "usage: fiscenvo-plugin keygen | pack <manifest.json> <plugin.wasm> <publisher.key> | verify <plugin.fpk>"
                .into(),
        ),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
