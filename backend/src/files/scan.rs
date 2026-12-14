//! Optional malware scan of files that arrive from outside (B164; docs/SECURITY-MODEL.md "Files from outside"): CVs from
//! the careers form, invoices from supplier portals, files sent through request links, employees' own documents and
//! attachments of the mailbox for bills. The operator points `CLAMD_URL` at a ClamAV daemon; a file it finds malware in
//! is refused and nothing of it is stored. `recruit::pdf_active` still refuses PDFs with scripts or attachments.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::AppState;
use crate::error::{AppError, AppResult};

/// How long the scanner may take with one file: clamd reads it as it comes and answers at the end.
const TIMEOUT: Duration = Duration::from_secs(30);
/// clamd's INSTREAM chunks; its default `StreamMaxLength` (25 MB) is above every upload limit here.
const CHUNK: usize = 64 * 1024;

/// Whether `bytes` may be stored: `Ok(None)` when clean (or no scanner is set up), `Ok(Some(name))` with what the scanner
/// found. A scanner that does not answer refuses the file (`503 scanner_unavailable`), unless `CLAMD_FAIL_OPEN` takes
/// it unscanned.
pub async fn malware(st: &AppState, bytes: &[u8]) -> AppResult<Option<String>> {
    let Some(url) = st.cfg.clamd.as_deref() else { return Ok(None) };
    let reply = tokio::time::timeout(TIMEOUT, instream(url, bytes)).await;
    match reply.map(|r| r.map(|text| verdict(&text))) {
        Ok(Ok(Some(found))) => {
            if let Some(name) = &found {
                // The signature's name only: nothing of the file or who sent it.
                tracing::warn!(target: "security", signature = %name, "upload refused: malware");
            }
            Ok(found)
        }
        failed => {
            let why = match failed {
                Ok(Ok(_)) => "an error answer".to_string(),
                Ok(Err(e)) => e.to_string(),
                Err(_) => "no answer in time".to_string(),
            };
            if st.cfg.clamd_fail_open {
                tracing::warn!(target: "security", "malware scanner unavailable ({why}): file taken unscanned");
                return Ok(None);
            }
            tracing::warn!(target: "security", "malware scanner unavailable ({why}): file refused");
            Err(AppError::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "scanner_unavailable",
                "Files cannot be checked for malware right now; try again later",
            ))
        }
    }
}

/// `malware`, refusing a hit as field error `field: malware`.
pub async fn ensure_clean(st: &AppState, bytes: &[u8], field: &str) -> AppResult<()> {
    match malware(st, bytes).await? {
        None => Ok(()),
        Some(_) => Err(AppError::field(field, "malware")),
    }
}

async fn instream(url: &str, bytes: &[u8]) -> std::io::Result<String> {
    if let Some(path) = url.strip_prefix("unix:") {
        #[cfg(unix)]
        return talk(tokio::net::UnixStream::connect(path).await?, bytes).await;
        #[cfg(not(unix))]
        return Err(std::io::Error::other(format!("{path}: a Unix socket needs Unix")));
    }
    talk(tokio::net::TcpStream::connect(url.strip_prefix("tcp://").unwrap_or(url)).await?, bytes).await
}

/// clamd's INSTREAM: the file in length-prefixed chunks, a zero length, then one reply line.
async fn talk(mut s: impl AsyncRead + AsyncWrite + Unpin, bytes: &[u8]) -> std::io::Result<String> {
    s.write_all(b"zINSTREAM\0").await?;
    for chunk in bytes.chunks(CHUNK) {
        s.write_all(&(chunk.len() as u32).to_be_bytes()).await?;
        s.write_all(chunk).await?;
    }
    s.write_all(&[0; 4]).await?;
    // The reply ends with a NUL (the `z` form of the command), or the daemon closes the connection.
    let (mut reply, mut buf) = (Vec::new(), [0u8; 256]);
    while !reply.contains(&0) && reply.len() < 4096 {
        let n = s.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        reply.extend_from_slice(&buf[..n]);
    }
    let end = reply.iter().position(|b| *b == 0).unwrap_or(reply.len());
    Ok(String::from_utf8_lossy(&reply[..end]).trim_end().to_string())
}

/// `stream: OK` → clean, `stream: <name> FOUND` → found; anything else (`… ERROR`, a size limit) is no answer.
fn verdict(reply: &str) -> Option<Option<String>> {
    let body = reply.strip_prefix("stream:").unwrap_or(reply).trim();
    if body == "OK" {
        return Some(None);
    }
    body.strip_suffix(" FOUND").map(|name| Some(name.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies() {
        assert_eq!(verdict("stream: OK"), Some(None));
        assert_eq!(verdict("stream: Eicar-Test-Signature FOUND"), Some(Some("Eicar-Test-Signature".into())));
        assert_eq!(verdict("INSTREAM size limit exceeded. ERROR"), None);
        assert_eq!(verdict(""), None);
    }
}
