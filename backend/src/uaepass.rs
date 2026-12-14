//! UAE PASS signatures (Decree-Law 46/2021 Art. 18(3): only a qualified signature equals a handwritten one).
//!
//! SOP1 is refused. SOP2 is an advanced signature. SOP3 is qualified. The company stores its own
//! OAuth client (write-only). The token request goes through `AppState::outbound`, so residency mode
//! blocks a host that is not on the allow-list, and plain http is only for this machine. Nothing here
//! submits a document to a host that the allow-list refuses.

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Json, Router, routing::get};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::AppState;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct Creds {
    base_url: String,
    client_id: String,
    client_secret: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CredsIn {
    base_url: String,
    client_id: String,
    client_secret: Option<String>,
}

fn check_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https" || (u.scheme() == "http" && crate::config::is_local(u.host_str().unwrap_or("")))
    })
}

async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Creds>> {
    let row: Option<Vec<u8>> = sqlx::query_scalar("SELECT data FROM uaepass_settings WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?;
    row.map(|d| open_doc(&ctx.dek, "uaepass_settings", ctx.id, &d)).transpose()
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<CredsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let base = req.base_url.trim().trim_end_matches('/').to_string();
    let client_id = req.client_id.trim().to_string();
    let mut e = Errors::default();
    if !check_url(&base) {
        e.add("base_url", "invalid");
    }
    if client_id.is_empty() || client_id.len() > 200 {
        e.add("client_id", "invalid");
    }
    let old = load(&st, &ctx).await?;
    let secret = req.client_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if secret.is_none() && old.as_ref().is_none_or(|c| c.client_secret.is_empty()) {
        e.add("client_secret", "required");
    }
    e.finish()?;
    let creds = Creds {
        base_url: base,
        client_id,
        client_secret: secret.or_else(|| old.map(|c| c.client_secret)).unwrap_or_default(),
    };
    sqlx::query(
        "INSERT INTO uaepass_settings (company_id, data) VALUES ($1, $2) \
         ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "uaepass_settings", ctx.id, &creds))
    .execute(&st.db)
    .await?;
    ctx.audit(&st.db, "uaepass.settings", json!({})).await;
    Ok(Json(json!({ "base_url": creds.base_url, "client_id": creds.client_id, "secret": true })))
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let c = load(&st, &ctx).await?;
    Ok(Json(match c {
        Some(c) => json!({ "base_url": c.base_url, "client_id": c.client_id, "secret": !c.client_secret.is_empty() }),
        None => json!({ "base_url": Value::Null, "client_id": Value::Null, "secret": false }),
    }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CompleteIn {
    link_id: Option<Uuid>,
    code: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TokenOut {
    user_type: String,
    signer_id: String,
    pdf_b64: String,
    valid: bool,
}

async fn complete(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<CompleteIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let link = req.link_id.ok_or_else(|| AppError::field("link_id", "required"))?;
    if req.code.trim().is_empty() {
        return Err(AppError::field("code", "required"));
    }
    let creds = load(&st, &ctx)
        .await?
        .ok_or_else(|| AppError::conflict("not_configured", "Set the UAE PASS credentials first"))?;
    let row = sqlx::query(
        "SELECT file_id, sign_method FROM file_links WHERE id = $1 AND company_id = $2 AND kind = 'signature'",
    )
    .bind(link)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    if row.get::<String, _>("sign_method") != "uaepass" {
        return Err(AppError::field("link_id", "not_uaepass"));
    }
    let file: Uuid = row.get::<Option<Uuid>, _>("file_id").ok_or_else(|| AppError::field("link_id", "no_file"))?;
    let url = format!("{}/token", creds.base_url);
    let http = st.outbound(reqwest::Method::POST, &url)?;
    let res = http
        .json(&json!({ "code": req.code, "client_id": creds.client_id, "client_secret": creds.client_secret }))
        .send()
        .await
        .map_err(|e| AppError::bad_request(e.to_string()))?;
    let body = crate::json_capped(res, 8_000_000).await;
    let tok: TokenOut = serde_json::from_value(body.clone()).unwrap_or_default();
    let sop = tok.user_type.to_ascii_uppercase();
    if sop == "SOP1" || sop.is_empty() {
        return Err(AppError::new(StatusCode::FORBIDDEN, "sop1_refused", "UAE PASS SOP1 cannot sign a document"));
    }
    if sop != "SOP2" && sop != "SOP3" {
        return Err(AppError::field("user_type", "invalid"));
    }
    if !tok.valid {
        return Err(AppError::conflict("verification_failed", "The signed PDF did not verify"));
    }
    let pdf = base64::engine::general_purpose::STANDARD
        .decode(tok.pdf_b64.as_bytes())
        .map_err(|_| AppError::conflict("verification_failed", "The signed PDF did not verify"))?;
    if pdf.is_empty() || !pdf.starts_with(b"%PDF") {
        return Err(AppError::conflict("verification_failed", "The signed PDF did not verify"));
    }
    let level = if sop == "SOP3" { "qualified" } else { "advanced" };
    let version = crate::files::add_signed_version(
        &st,
        &ctx,
        file,
        &pdf,
        json!({ "method": "uaepass", "sop": sop, "level": level, "signer_id": tok.signer_id }),
    )
    .await?;
    ctx.audit(
        &st.db,
        "uaepass.signed",
        // The signer's UAE PASS identity is personal data: it stays in the sealed signature of the version.
        json!({ "file_id": file, "link_id": link, "sop": sop, "version_id": version }),
    )
    .await;
    Ok(Json(json!({ "file_id": file, "version_id": version, "sop": sop, "level": level, "valid": true })))
}

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "uaepass_settings.data",
    aad: "uaepass_settings",
    select: "SELECT company_id AS id, data FROM uaepass_settings WHERE company_id = $1",
    update: "UPDATE uaepass_settings SET data = $2 WHERE company_id = $1",
}];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/uaepass/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/uaepass/complete", axum::routing::post(complete))
}

/// Whether this company has stored UAE PASS credentials (the onboarding step).
pub async fn configured(st: &AppState, company: Uuid) -> AppResult<bool> {
    let yes: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM uaepass_settings WHERE company_id = $1)")
        .bind(company)
        .fetch_one(&st.db)
        .await?;
    Ok(yes)
}
