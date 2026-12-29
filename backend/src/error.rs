//! A single error type that maps to the JSON error shape documented in `docs/API.md`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

#[derive(Debug)]
pub enum AppError {
    Api { status: StatusCode, code: &'static str, message: String },
    Validation(Vec<(String, &'static str)>),
    Internal(String),
}

pub type AppResult<T> = Result<T, AppError>;

impl AppError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self::Api { status, code, message: message.into() }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }
    pub fn unauthorized(code: &'static str) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, code, "Authentication required")
    }
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "You do not have permission for this action")
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "Not found")
    }
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }
    pub fn field(field: impl Into<String>, code: &'static str) -> Self {
        Self::Validation(vec![(field.into(), code)])
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        // No connection was free, or the database takes none.
        if matches!(e, sqlx::Error::PoolTimedOut) {
            return crate::db::busy();
        }
        // `lock_timeout`: another request held the row all that time. A deadlock: the database let the other one go on.
        if e.as_database_error().and_then(|d| d.code()).is_some_and(|c| c == "55P03" || c == "40P01") {
            return Self::conflict("busy", "Someone else is changing the same records; try again in a moment");
        }
        Self::Internal(format!("database: {e}"))
    }
}

impl From<crate::crypto::CryptoError> for AppError {
    fn from(_: crate::crypto::CryptoError) -> Self {
        Self::Internal("decryption failed (wrong key or tampered data)".into())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            AppError::Api { status, code, message } => {
                (status, Json(json!({ "error": code, "message": message }))).into_response()
            }
            AppError::Validation(fields) => {
                let map: serde_json::Map<String, serde_json::Value> =
                    fields.into_iter().map(|(k, v)| (k, v.into())).collect();
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "error": "validation_failed", "message": "Some fields are invalid", "fields": map })),
                )
                    .into_response()
            }
            AppError::Internal(detail) => {
                // Details go to the log only; clients get a generic message.
                tracing::error!("internal error: {detail}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": "internal", "message": "Internal server error" })),
                )
                    .into_response()
            }
        }
    }
}
