//! One write, one effect: a request repeated with the same `Idempotency-Key` gets the first answer and does nothing
//! again (docs/API.md "Repeating a request safely"; what is kept, docs/SECURITY-MODEL.md).

use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::{Body, HttpBody};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use sqlx::{PgPool, Row};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::crypto;
use crate::error::{AppError, AppResult};

pub const HEADER: &str = "idempotency-key";
/// A larger answer, or one of unknown length (a stream), is not kept: the repeated request learns that it was done.
const MAX_ANSWER: u64 = 1024 * 1024;
/// How long a repeated request waits for the first one's answer.
const WAIT: Duration = Duration::from_secs(30);
/// The running request says this often that it lives; silent for `SILENT_SECS`, its server stopped.
const BEAT: Duration = Duration::from_secs(10);
const SILENT_SECS: f64 = 45.0;

/// An extension of a 2xx response whose work was refused (a tool's error over MCP): no success.
#[derive(Clone)]
pub struct Refused;

tokio::task_local! {
    /// Whether the request at work here has committed anything ([`wrote`]).
    static WROTE: Arc<AtomicBool>;
}

/// Something the request did is in the database for good (`db::Tx::commit`, `audit`): whatever it answers from here on,
/// its key is not free again.
pub(crate) fn wrote() {
    let _ = WROTE.try_with(|w| w.store(true, Ordering::Relaxed));
}

/// `work` that the request waits for in another task: what it commits is the request's.
pub(crate) fn within<F: Future>(work: F) -> impl Future<Output = F::Output> {
    WROTE.scope(WROTE.try_with(Arc::clone).unwrap_or_default(), work)
}

/// [`within`] for a blocking thread.
pub(crate) fn within_blocking<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let wrote = WROTE.try_with(Arc::clone).unwrap_or_default();
    move || WROTE.sync_scope(wrote, work)
}

/// Whether an answer that is no success says "try again" and not "no": the request itself was not judged.
fn passing(status: StatusCode, body: &[u8]) -> bool {
    let busy = || {
        let code = serde_json::from_slice::<serde_json::Value>(body).unwrap_or_default();
        code["error"] == "busy"
    };
    status.is_server_error() || matches!(status.as_u16(), 401 | 408 | 429) || (status == StatusCode::CONFLICT && busy())
}

/// What is kept of an answer: status, headers, body (base64url).
type Kept = (u16, Vec<(String, String)>, String);

/// Runs `work` unless `user` already sent this request under this key: then the first answer again. Work that ended
/// without a success frees the key when it committed nothing. When it did, a clear refusal is kept like a success, and
/// any other error leaves the key done, without an answer.
pub async fn once(
    db: &PgPool,
    user: Uuid,
    key: &HeaderValue,
    (method, path, body): (&Method, &str, &[u8]),
    work: impl Future<Output = Response>,
) -> AppResult<Response> {
    let key = key.to_str().ok().and_then(|k| k.trim().parse::<Uuid>().ok()).ok_or_else(|| {
        AppError::new(StatusCode::BAD_REQUEST, "bad_idempotency_key", "Idempotency-Key must be a random UUID")
    })?;
    let derive = |salt: &[u8], info: &[u8]| crypto::hkdf32(key.as_bytes(), salt, info);
    let id = derive(user.as_bytes(), b"einv/idempotency-id/v1");
    let secret = derive(user.as_bytes(), b"einv/idempotency-answer/v1");
    // Keyed like the id: a plain hash of a body with a password or an amount could be guessed.
    let digest = crypto::sha256(&[format!("{method}\n{path}\n").as_bytes(), body].concat());
    let request = derive(&digest, b"einv/idempotency-request/v1");

    let started = Instant::now();
    loop {
        let claimed = sqlx::query("INSERT INTO idempotency_keys (id, request) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(id.as_slice())
            .bind(request.as_slice())
            .execute(db)
            .await?;
        if claimed.rows_affected() == 1 {
            break;
        }
        let row = sqlx::query(
            "SELECT request, done, answer, beat_at < now() - make_interval(secs => $2) AS silent \
             FROM idempotency_keys WHERE id = $1",
        )
        .bind(id.as_slice())
        .bind(SILENT_SECS)
        .fetch_optional(db)
        .await?;
        let Some(row) = row else { continue }; // the first request was refused meanwhile: this one runs
        if !crypto::ct_eq(&row.get::<Vec<u8>, _>("request"), request.as_slice()) {
            return Err(AppError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "idempotency_key_reused",
                "This Idempotency-Key was sent with another request: use a new one",
            ));
        }
        if row.get("done") {
            let Some(answer) = row.get::<Option<Vec<u8>>, _>("answer") else {
                return Err(AppError::conflict(
                    "request_done",
                    "This was already done, or a part of it. Its answer is not kept: reload to see the result",
                ));
            };
            return reopen(&crypto::decrypt(&secret, id.as_slice(), &answer)?);
        }
        if row.get("silent") {
            return Err(AppError::conflict(
                "request_interrupted",
                "The server was interrupted while it worked on this: look whether it was saved before you do it again",
            ));
        }
        if started.elapsed() > WAIT {
            return Err(AppError::conflict(
                "request_running",
                "The server is still working on this request: send it again in a moment to get its answer",
            ));
        }
        sleep(Duration::from_millis(300)).await;
    }

    let wrote = Arc::<AtomicBool>::default();
    let res = tokio::select! {
        res = WROTE.scope(wrote.clone(), work) => res,
        never = beat(db, id.as_slice()) => match never {},
    };
    let refused = !res.status().is_success() || res.extensions().get::<Refused>().is_some();
    if refused && !wrote.load(Ordering::Relaxed) {
        let freed = sqlx::query("DELETE FROM idempotency_keys WHERE id = $1").bind(id.as_slice()).execute(db).await;
        if let Err(e) = freed {
            tracing::warn!("key of a refused write not freed: {e}");
        }
        return Ok(res);
    }
    let (parts, body) = res.into_parts();
    let (body, answer) = if body.size_hint().exact().is_some_and(|n| n <= MAX_ANSWER) {
        let bytes = axum::body::to_bytes(body, MAX_ANSWER as usize)
            .await
            .map_err(|e| AppError::internal(format!("answer not read: {e}")))?;
        let keep = parts.status.is_success() || !passing(parts.status, &bytes);
        let headers = parts
            .headers
            .iter()
            .map(|(name, value)| (name.to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
            .collect();
        let kept: Kept = (parts.status.as_u16(), headers, crypto::b64u(&bytes));
        let plain = zeroize::Zeroizing::new(serde_json::to_vec(&kept).expect("strings serialise"));
        (Body::from(bytes), keep.then(|| crypto::encrypt(&secret, id.as_slice(), &plain)))
    } else {
        (body, None)
    };
    // The work is done and its answer goes out whatever happens here; a claim left as it is reads as interrupted.
    if let Err(e) = sqlx::query("UPDATE idempotency_keys SET done = true, answer = $2 WHERE id = $1")
        .bind(id.as_slice())
        .bind(answer)
        .execute(db)
        .await
    {
        tracing::warn!("answer of a write not kept: {e}");
    }
    Ok(Response::from_parts(parts, body))
}

async fn beat(db: &PgPool, id: &[u8]) -> Infallible {
    loop {
        sleep(BEAT).await;
        let _ = sqlx::query("UPDATE idempotency_keys SET beat_at = now() WHERE id = $1").bind(id).execute(db).await;
    }
}

fn reopen(plain: &[u8]) -> AppResult<Response> {
    let bad = || AppError::internal("kept answer not readable");
    let (status, headers, body): Kept = serde_json::from_slice(plain).map_err(|_| bad())?;
    let mut res = Response::builder().status(status);
    for (name, value) in headers {
        res = res.header(name, HeaderValue::from_bytes(value.as_bytes()).map_err(|_| bad())?);
    }
    let body = crypto::b64u_decode(&body).ok_or_else(bad)?;
    res.body(Body::from(body)).map_err(|_| bad())
}

/// Keys and answers live 24 hours (hourly housekeeping).
pub async fn purge(db: &PgPool) {
    let _ =
        sqlx::query("DELETE FROM idempotency_keys WHERE created_at < now() - interval '24 hours'").execute(db).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_that_says_try_again_is_not_kept() {
        let says = |status: u16, code: &str| {
            passing(StatusCode::from_u16(status).unwrap(), format!("{{\"error\":\"{code}\"}}").as_bytes())
        };
        assert!(says(500, "internal") && says(503, "busy") && says(409, "busy") && says(429, "rate_limited"));
        assert!(!says(409, "confirmation_required") && !says(422, "validation_failed") && !says(424, "asp_error"));
        assert!(passing(StatusCode::BAD_GATEWAY, b"<html>") && !passing(StatusCode::CONFLICT, b""));
    }

    /// What another task or a blocking thread commits for a request counts as the request's; background work it only
    /// started does not.
    #[tokio::test]
    async fn work_in_another_task_marks_its_request() {
        let marked = async |work: fn() -> tokio::task::JoinHandle<()>| {
            let wrote = Arc::<AtomicBool>::default();
            WROTE.scope(wrote.clone(), async move { work().await.unwrap() }).await;
            wrote.load(Ordering::Relaxed)
        };
        assert!(marked(|| tokio::spawn(within(async { wrote() }))).await);
        assert!(marked(|| tokio::task::spawn_blocking(within_blocking(wrote))).await);
        assert!(!marked(|| tokio::spawn(async { wrote() })).await);
        wrote(); // outside a request: nothing to mark
    }
}
