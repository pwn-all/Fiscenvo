//! Which build of Fiscenvo this is. The accredited product is the vendor's official signed release and
//! its hosted service (docs/RELEASES.md). The release workflow sets the `FISCENVO_*` variables at compile
//! time; any other build calls itself a community build.

use std::io::Read;
use std::sync::OnceLock;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Full git commit id; empty for a plain `cargo build`.
pub const COMMIT: &str = match option_env!("FISCENVO_COMMIT") {
    Some(c) => c,
    None => "",
};
/// Build time, UTC, RFC 3339; empty for a plain `cargo build`.
pub const BUILT: &str = match option_env!("FISCENVO_BUILD_DATE") {
    Some(d) => d,
    None => "",
};

/// Set only by the release workflow. A label, not a proof (anyone can set the variable): the proof is
/// `binary_sha256` matching the release's signed SHA256SUMS.
pub fn official() -> bool {
    option_env!("FISCENVO_OFFICIAL_BUILD") == Some("1")
}

/// `Fiscenvo 0.1.0 (official build 1a2b3c4d5e6f)`: the FAF ProductVersion, the PDF creator, the start-up
/// log line. No commas, which the FAF forbids inside a field.
pub fn product() -> String {
    let kind = if official() { "official build" } else { "community build" };
    let short = COMMIT.get(..12).unwrap_or(COMMIT);
    format!("Fiscenvo {VERSION} ({})", format!("{kind} {short}").trim_end())
}

/// SHA-256 of the running server program, read once, to compare with the release's SHA256SUMS. Blocks
/// while it reads the file: call it from a blocking task.
pub fn binary_sha256() -> Option<&'static str> {
    static SUM: OnceLock<Option<String>> = OnceLock::new();
    SUM.get_or_init(|| {
        let mut file = std::fs::File::open(std::env::current_exe().ok()?).ok()?;
        let (mut hash, mut buf) = (Sha256::new(), vec![0u8; 1 << 16]);
        loop {
            match file.read(&mut buf).ok()? {
                0 => break,
                n => hash.update(&buf[..n]),
            }
        }
        Some(crate::crypto::hex(&hash.finalize()))
    })
    .as_deref()
}

/// The `build` object of `GET /api/health`.
pub async fn info() -> Value {
    let sha = tokio::task::spawn_blocking(binary_sha256).await.ok().flatten();
    json!({
        "version": VERSION,
        "commit": COMMIT,
        "built": BUILT,
        "official": official(),
        "product": product(),
        "binary_sha256": sha,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_build_is_a_community_build() {
        // Tests are never built by the release workflow.
        assert!(!official());
        let p = product();
        assert!(p.starts_with(&format!("Fiscenvo {VERSION} (community build")) && p.ends_with(')'), "{p}");
        assert!(!p.contains(',') && p.len() <= 100, "fits the FAF ProductVersion field: {p}");
        let sum = binary_sha256().expect("the test program can read itself");
        assert!(sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(binary_sha256(), Some(sum), "read once");
    }
}
