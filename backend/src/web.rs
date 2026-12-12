//! Static PWA hosting and HTTP security headers.

use std::path::Path;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use base64::Engine;
use tower_http::services::{ServeDir, ServeFile};

/// Content-Security-Policy that allows the SPA's inline bootstrap script by hash and nothing else.
pub fn content_security_policy(web_dir: &Path) -> String {
    let index = std::fs::read_to_string(web_dir.join("index.html")).unwrap_or_default();
    let mut hashes = String::new();
    let mut rest = index.as_str();
    while let Some(start) = rest.find("<script") {
        let after = &rest[start..];
        let (Some(open_end), Some(close)) = (after.find('>'), after.find("</script>")) else { break };
        let attrs = &after[..open_end];
        let body = &after[open_end + 1..close];
        if !attrs.contains(" src=") && !body.trim().is_empty() {
            let digest = crate::crypto::sha256(body.as_bytes());
            hashes += &format!(" 'sha256-{}'", base64::engine::general_purpose::STANDARD.encode(digest));
        }
        rest = &after[close + 9..];
    }
    format!(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'{hashes}; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
         font-src 'self'; connect-src 'self'; media-src 'self' blob:; manifest-src 'self'; worker-src 'self'; frame-src 'self' blob:; \
         object-src 'none'; \
         base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    )
}

pub struct Headers {
    web_dir: std::path::PathBuf,
    /// (index.html modification time, CSP). Recomputed when the PWA is rebuilt, so a new bootstrap
    /// script hash never leaves a blank page behind a stale policy.
    csp: std::sync::RwLock<(Option<std::time::SystemTime>, HeaderValue)>,
    pub hsts: bool,
}

impl Headers {
    pub fn new(web_dir: &Path, hsts: bool) -> Self {
        let csp = std::sync::RwLock::new((Self::mtime(web_dir), Self::build(web_dir)));
        Self { web_dir: web_dir.to_path_buf(), csp, hsts }
    }

    fn mtime(web_dir: &Path) -> Option<std::time::SystemTime> {
        std::fs::metadata(web_dir.join("index.html")).and_then(|m| m.modified()).ok()
    }

    fn build(web_dir: &Path) -> HeaderValue {
        HeaderValue::from_str(&content_security_policy(web_dir)).expect("CSP is ASCII")
    }

    fn csp(&self) -> HeaderValue {
        let now = Self::mtime(&self.web_dir);
        if let Ok(cached) = self.csp.read() {
            if cached.0 == now {
                return cached.1.clone();
            }
        }
        let fresh = Self::build(&self.web_dir);
        if let Ok(mut w) = self.csp.write() {
            *w = (now, fresh.clone());
        }
        fresh
    }
}

pub async fn security_headers(State(cfg): State<std::sync::Arc<Headers>>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(header::CONTENT_SECURITY_POLICY, cfg.csp());
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(
        "permissions-policy",
        // The assistant's voice input records, and the point of sale scans barcodes and prints to USB or serial
        // receipt printers, from this origin only.
        HeaderValue::from_static(
            "camera=(self), microphone=(self), geolocation=(), payment=(), usb=(self), serial=(self)",
        ),
    );
    h.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    // Customer and supplier pages (share links, portals, file links) are private even though no login guards them.
    if path.starts_with("/s/") || path.starts_with("/p/") || path.starts_with("/sp/") || path.starts_with("/f/") {
        h.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    }
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    if cfg.hsts {
        h.insert(header::STRICT_TRANSPORT_SECURITY, HeaderValue::from_static("max-age=63072000; includeSubDomains"));
    }
    if !h.contains_key(header::CACHE_CONTROL) {
        let cache = if path.starts_with("/_app/immutable/") {
            "public, max-age=31536000, immutable"
        } else if path.starts_with("/api/") {
            "no-store"
        } else {
            "no-cache" // index.html, service worker and manifest must always revalidate
        };
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    }
    res
}

/// Serves the built SvelteKit app; unknown paths fall back to index.html for client-side routing.
pub fn static_files(web_dir: &Path) -> tower_http::compression::Compression<ServeDir<ServeFile>> {
    // Static assets only: API responses are never compressed (no BREACH-style length oracles on secrets).
    tower_http::compression::Compression::new(
        ServeDir::new(web_dir).fallback(ServeFile::new(web_dir.join("index.html"))),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn csp_hashes_inline_scripts_only() {
        let dir = std::env::temp_dir().join(format!("einv-csp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), "<script src=\"/a.js\"></script><script>boot()</script>").unwrap();
        let csp = super::content_security_policy(&dir);
        assert_eq!(csp.matches("'sha256-").count(), 1);
        assert!(csp.contains("frame-ancestors 'none'"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
