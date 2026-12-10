//! Fiscenvo server library: HTTP API, encryption, PINT AE e-invoices.

pub mod agent;
pub mod ai;
pub mod asp;
pub mod auth;
pub mod bank;
pub mod budgets;
pub mod calc;
pub mod company;
pub mod config;
pub mod consolidation;
pub mod corporate_tax;
pub mod crypto;
pub mod customers;
pub mod documents;
pub mod error;
pub mod expenses;
pub mod filings;
pub mod inbound;
pub mod integrations;
pub mod invoices;
pub mod io;
pub mod items;
pub mod ledger;
pub mod mail;
pub mod passkeys;
pub mod payments;
pub mod payroll;
pub mod pdf;
pub mod pint_ae;
pub mod projects;
pub mod purchasing;
pub mod registry;
pub mod sales;
pub mod team;
pub mod trash;
pub mod validate;
pub mod voice;
pub mod web;

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::routing::{any, get};
use axum::{Json, Router, middleware};
use serde_json::json;
use sqlx::PgPool;
use time::OffsetDateTime;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::config::Config;
use crate::error::AppError;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub cfg: Arc<Config>,
    /// Client for fixed, trusted hosts (GLEIF).
    pub http: reqwest::Client,
    /// Client for admin-configured ASP endpoints (public addresses only).
    pub asp_http: reqwest::Client,
    pub guard: Arc<auth::Guard>,
    pub mailer: Option<Arc<mail::Mailer>>,
}

impl AppState {
    pub fn new(db: PgPool, cfg: Config) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("Fiscenvo/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("HTTP client");
        Self {
            db,
            mailer: mail::Mailer::from_config(cfg.smtp_url.as_deref(), &cfg.mail_from).map(Arc::new),
            asp_http: asp::client(cfg.allow_insecure_asp),
            cfg: Arc::new(cfg),
            http,
            guard: Arc::new(auth::Guard::new()),
        }
    }
}

pub fn rfc3339(t: OffsetDateTime) -> String {
    t.format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
}

/// Appends to the audit log. Failures are logged, never surfaced: auditing must not block work.
pub async fn audit(
    db: &PgPool,
    company: Option<Uuid>,
    user: Option<Uuid>,
    action: &str,
    details: serde_json::Value,
    ip: &str,
) {
    let res = sqlx::query(
        "INSERT INTO audit_log (company_id, user_id, action, details, ip) VALUES ($1, $2, $3, $4::jsonb, $5)",
    )
    .bind(company)
    .bind(user)
    .bind(action)
    .bind(details.to_string())
    .bind(ip)
    .execute(db)
    .await;
    if let Err(e) = res {
        tracing::warn!("audit log write failed for {action}: {e}");
    }
}

async fn health(axum::extract::State(st): axum::extract::State<AppState>) -> Json<serde_json::Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION"), "email": st.mailer.is_some() }))
}

pub fn app(state: AppState) -> Router {
    let (auth_public, auth_private) = auth::routes();
    let private = Router::new()
        .merge(auth_private)
        .merge(company::routes())
        .merge(team::routes())
        .merge(customers::routes())
        .merge(invoices::routes())
        .merge(expenses::routes())
        .merge(filings::routes())
        .merge(documents::routes())
        .merge(trash::routes())
        .merge(io::routes())
        .merge(payments::routes())
        .merge(agent::routes())
        .merge(registry::private_routes())
        .route_layer(middleware::from_fn_with_state(state.clone(), auth::require_session));
    let headers = Arc::new(web::Headers::new(&state.cfg.web_dir, state.cfg.cookie_secure));
    Router::new()
        .merge(auth_public)
        .merge(team::public_routes())
        .merge(registry::public_routes())
        .route("/api/health", get(health))
        .merge(private)
        .route("/api/{*rest}", any(|| async { AppError::not_found() }))
        .fallback_service(web::static_files(&state.cfg.web_dir))
        .layer(DefaultBodyLimit::max(auth::BODY_LIMIT))
        .layer(middleware::from_fn_with_state(headers, web::security_headers))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Hourly: deletes expired sessions, stale invitations and reset tokens, and sends deadline reminders.
pub async fn housekeeping(st: AppState) {
    loop {
        let _ = sqlx::query("DELETE FROM sessions WHERE expires_at < now()").execute(&st.db).await;
        let _ =
            sqlx::query("DELETE FROM invitations WHERE expires_at < now() - interval '30 days'").execute(&st.db).await;
        let _ = sqlx::query("DELETE FROM password_resets WHERE expires_at < now()").execute(&st.db).await;
        let _ = sqlx::query("DELETE FROM email_verifications WHERE expires_at < now()").execute(&st.db).await;
        let _ = sqlx::query("DELETE FROM webauthn_challenges WHERE expires_at < now()").execute(&st.db).await;
        let _ =
            sqlx::query("DELETE FROM oauth_codes WHERE expires_at < now() - interval '1 day'").execute(&st.db).await;
        let _ = sqlx::query("DELETE FROM oauth_refresh_tokens WHERE expires_at < now()").execute(&st.db).await;
        match agent::purge(&st.db).await {
            Ok(0) => {}
            Ok(n) => tracing::info!("deleted {n} chat(s) older than 90 days"),
            Err(e) => tracing::warn!("chat purge failed: {e:?}"),
        }
        match trash::purge(&st.db).await {
            Ok(0) => {}
            Ok(n) => tracing::info!("purged {n} item(s) older than 30 days from the trash"),
            Err(e) => tracing::warn!("trash purge failed: {e:?}"),
        }
        match filings::send_reminders(&st).await {
            Ok(0) => {}
            Ok(n) => tracing::info!("sent {n} tax deadline reminder(s)"),
            Err(e) => tracing::warn!("reminders failed: {e:?}"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    }
}
