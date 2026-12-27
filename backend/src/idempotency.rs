//! One write, one effect: a request repeated with the same `Idempotency-Key` gets the first answer and does nothing
//! again (docs/API.md "Repeating a request safely"; what is kept, docs/SECURITY-MODEL.md).

use std::convert::Infallible;
use std::future::Future;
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

/// An extension of a 2xx response whose work was refused (a tool's error over MCP): the key is free again.
#[derive(Clone)]
pub struct Refused;

/// What is kept of an answer: status, headers, body (base64url).
type Kept = (u16, Vec<(String, String)>, String);

/// Runs `work` unless `user` already sent this request under this key: then the first answer again.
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
                    "This was already done. Its answer is not kept: reload to see the result",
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

    let res = tokio::select! {
        res = work => res,
        never = beat(db, id.as_slice()) => match never {},
    };
    if !res.status().is_success() || res.extensions().get::<Refused>().is_some() {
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
        let headers = parts
            .headers
            .iter()
            .map(|(name, value)| (name.to_string(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
            .collect();
        let kept: Kept = (parts.status.as_u16(), headers, crypto::b64u(&bytes));
        let plain = zeroize::Zeroizing::new(serde_json::to_vec(&kept).expect("strings serialise"));
        (Body::from(bytes), Some(crypto::encrypt(&secret, id.as_slice(), &plain)))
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
