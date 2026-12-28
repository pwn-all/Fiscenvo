//! A company's own SMTP server, set by owners and admins in Settings → Email. When configured, mail
//! sent on behalf of the company goes through it (see `mail.rs` for which mail that is).
//!
//! - Stored sealed with the company key (`companies.smtp_enc`, rotated with it). The password is
//!   write-only: never returned, logged, audited or exported. API tokens cannot reach these routes.
//! - TLS is mandatory: STARTTLS required or implicit TLS, certificate verification, TLS 1.2 or later.
//! - The host must resolve to public addresses (unless `ALLOW_PRIVATE_SMTP`). It is checked when
//!   saved and again before every connection, which dials the checked address, so DNS rebinding
//!   cannot redirect it.
//! - Failures come back as categories, never as the server's own text.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
use lettre::Message;
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::{Credentials, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{AsyncSmtpConnection, Tls, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::AppState;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::mail::Mailer;
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};

const AAD: &str = "companies-smtp";
const PORTS: &[u16] = &[25, 465, 587, 2525];

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct SmtpSettings {
    pub host: String,
    pub port: u16,
    /// `starttls` (required, usually port 587) or `tls` (implicit, usually port 465).
    pub security: String,
    pub username: Option<String>,
    /// Write-only. On update, empty or absent keeps the stored one.
    pub password: Option<String>,
    pub from_name: Option<String>,
    pub from_email: String,
    pub reply_to: Option<String>,
}

impl fmt::Debug for SmtpSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpSettings")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("from_email", &self.from_email)
            .finish_non_exhaustive()
    }
}

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "companies.smtp_enc",
    aad: AAD,
    select: "SELECT id, smtp_enc AS data FROM companies WHERE id = $1 AND smtp_enc IS NOT NULL",
    update: "UPDATE companies SET smtp_enc = $2 WHERE id = $1",
}];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/smtp", get(get_settings).put(put_settings).delete(remove))
        .route("/api/companies/{cid}/smtp/test", post(test))
}

pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<SmtpSettings>> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT smtp_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, AAD, ctx.id, &d)).transpose()
}

/// Whether this company can send email at all: its own server or the instance's.
pub async fn enabled(st: &AppState, cid: Uuid) -> AppResult<bool> {
    if st.mailer.is_some() {
        return Ok(true);
    }
    Ok(sqlx::query_scalar("SELECT smtp_enc IS NOT NULL FROM companies WHERE id = $1")
        .bind(cid)
        .fetch_one(&st.db)
        .await?)
}

/// The mailer for mail sent on behalf of this company: its own server when configured, else the
/// instance server (`None` when there is neither).
pub async fn mailer(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Arc<Mailer>>> {
    Ok(match load(st, ctx).await? {
        Some(s) => Some(Arc::new(company_mailer(st, &s)?)),
        None => st.mailer.clone(),
    })
}

fn company_mailer(st: &AppState, s: &SmtpSettings) -> AppResult<Mailer> {
    let email = s.from_email.parse().map_err(|_| AppError::internal("stored SMTP sender is invalid"))?;
    let reply_to = s.reply_to.as_deref().and_then(|r| r.parse().ok());
    let server = Server {
        cfg: st.cfg.clone(),
        host: s.host.clone(),
        port: s.port,
        implicit_tls: s.security == "tls",
        username: s.username.clone(),
        password: s.password.clone(),
    };
    Ok(Mailer::company(server, Mailbox::new(s.from_name.clone(), email), reply_to))
}

/// The one place a company SMTP host is vetted before any connection: resolves it and returns the
/// address to dial. Non-public addresses are refused unless `ALLOW_PRIVATE_SMTP` is set.
pub async fn check_smtp_host(cfg: &Config, host: &str, port: u16) -> Result<SocketAddr, &'static str> {
    if !cfg.outbound_allowed(host) {
        return Err("residency_blocked");
    }
    let addrs = tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| "unresolved")?
        .map_err(|_| "unresolved")?
        .collect::<Vec<_>>();
    if addrs.is_empty() {
        return Err("unresolved");
    }
    addrs.into_iter().find(|a| cfg.allow_private_smtp || crate::asp::is_public(a.ip())).ok_or("private_address")
}

/// A configured company server. Each message opens a fresh connection to the freshly checked address.
pub struct Server {
    cfg: Arc<Config>,
    host: String,
    port: u16,
    implicit_tls: bool,
    username: Option<String>,
    password: Option<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

impl Server {
    pub async fn send(&self, message: Message) -> Result<(), &'static str> {
        let addr = check_smtp_host(&self.cfg, &self.host, self.port)
            .await
            .map_err(|e| if e == "residency_blocked" { e } else { "connect_failed" })?;
        let tls = if self.cfg.allow_insecure_smtp && addr.ip().is_loopback() {
            Tls::None // development and tests only
        } else {
            // Verifies the certificate against the configured host name while dialling the checked IP.
            let params = TlsParameters::new(self.host.clone()).map_err(|_| "tls_failed")?;
            if self.implicit_tls { Tls::Wrapper(params) } else { Tls::Required(params) }
        };
        let login = self.username.clone().zip(self.password.clone()).map(|(u, p)| Credentials::new(u, p));
        deliver((addr.ip(), addr.port()), &ClientId::default(), &tls, login.as_ref(), &message).await
    }
}

/// The server asks to repeat the letter later (a 4xx: greylisting, a full queue).
pub(crate) const LATER: &str = "try_later";
/// The letter's text went out and the server never answered: it may have arrived.
pub(crate) const UNANSWERED: &str = "unanswered";

/// How long one letter may take: connecting, the handshake and the whole dialogue.
const LETTER_TIME: Duration = Duration::from_secs(60);

/// One letter over a connection of its own, of the instance's server or a company's. The dialogue is led here and not by
/// lettre's transport, which does not say whether a broken one had already handed the text over.
pub(crate) async fn deliver(
    server: impl tokio::net::ToSocketAddrs,
    hello: &ClientId,
    tls: &Tls,
    login: Option<&Credentials>,
    message: &Message,
) -> Result<(), &'static str> {
    let mut handed_over = false;
    match tokio::time::timeout(LETTER_TIME, talk(server, hello, tls, login, message, &mut handed_over)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) if !handed_over || e.status().is_some() => Err(category(&e)),
        Err(_) if !handed_over => Err("connect_failed"),
        _ => Err(UNANSWERED),
    }
}

async fn talk(
    server: impl tokio::net::ToSocketAddrs,
    hello: &ClientId,
    tls: &Tls,
    login: Option<&Credentials>,
    message: &Message,
    handed_over: &mut bool,
) -> Result<(), lettre::transport::smtp::Error> {
    let implicit = if let Tls::Wrapper(p) = tls { Some(p.clone()) } else { None };
    let mut c =
        AsyncSmtpConnection::connect_tokio1(server, Some(Duration::from_secs(20)), hello, implicit, None).await?;
    match tls {
        Tls::Required(p) => c.starttls(p.clone(), hello).await?,
        Tls::Opportunistic(p) if c.can_starttls() => c.starttls(p.clone(), hello).await?,
        _ => {}
    }
    if let Some(login) = login {
        c.auth(DEFAULT_MECHANISMS, login).await?;
    }
    let (envelope, text) = (message.envelope(), message.formatted());
    let ascii = envelope.from().into_iter().chain(envelope.to()).all(|a| AsRef::<str>::as_ref(a).is_ascii());
    let mut options = Vec::new();
    // Both only ever with a server that offers them; without, it refuses the address or the text itself.
    if !ascii && c.server_info().supports_feature(Extension::SmtpUtfEight) {
        options.push(MailParameter::SmtpUtfEight);
    }
    if !text.is_ascii() && c.server_info().supports_feature(Extension::EightBitMime) {
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    c.command(Mail::new(envelope.from().cloned(), options)).await?;
    for to in envelope.to() {
        c.command(Rcpt::new(to.clone(), Vec::new())).await?;
    }
    c.command(Data).await?;
    *handed_over = true;
    c.message(&text).await?;
    // The letter is taken, whatever time is left: nobody waits for the goodbye.
    tokio::spawn(async move { tokio::time::timeout(Duration::from_secs(5), c.quit()).await.is_ok() });
    Ok(())
}

/// A failure by kind, without the server's text.
fn category(e: &lettre::transport::smtp::Error) -> &'static str {
    // Not 454, which says that the server cannot check the password (or offer TLS) right now (RFC 4954, RFC 3207).
    let auth_code = e.status().is_some_and(|c| ["530", "534", "535", "538"].contains(&c.to_string().as_str()));
    // lettre reports a server without STARTTLS as a client error.
    if e.is_tls() || (e.is_client() && e.to_string().contains("STARTTLS")) {
        "tls_failed"
    } else if auth_code || e.is_client() {
        "auth_failed"
    } else if e.is_transient() {
        LATER
    } else if e.is_permanent() {
        "rejected"
    } else {
        // Not reached, hung up on, or answered with something that is no mail server's reply.
        "connect_failed"
    }
}

pub(crate) fn is_host(h: &str) -> bool {
    h.parse::<std::net::IpAddr>().is_ok()
        || (h.len() <= 253
            && h.split('.').all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
}

fn out(s: Option<&SmtpSettings>) -> Value {
    match s {
        None => json!({ "configured": false }),
        Some(s) => json!({
            "configured": true,
            "host": s.host,
            "port": s.port,
            "security": s.security,
            "username": s.username,
            "has_password": s.password.is_some(),
            "from_name": s.from_name,
            "from_email": s.from_email,
            "reply_to": s.reply_to,
        }),
    }
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(out(load(&st, &ctx).await?.as_ref())))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SmtpSettings>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let current = load(&st, &ctx).await?;
    let host = req.host.trim().trim_end_matches('.').to_ascii_lowercase();
    let filled = |o: &Option<String>| o.as_deref().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let username = filled(&req.username);
    let password = match (&username, req.password.as_deref().filter(|p| !p.is_empty())) {
        (None, _) => None,
        (Some(_), Some(p)) => Some(p.to_string()),
        // Kept only for the same server and login: never send it to a server it was not entered for.
        (Some(u), None) => current
            .as_ref()
            .filter(|c| c.host == host && c.username.as_deref() == Some(u.as_str()))
            .and_then(|c| c.password.clone()),
    };
    let (from_name, reply_to) = (filled(&req.from_name), filled(&req.reply_to));
    let mut e = Errors::default();
    if !is_host(&host) {
        e.add("host", "invalid");
    }
    if !(PORTS.contains(&req.port) || (st.cfg.allow_insecure_smtp && req.port > 0)) {
        e.add("port", "invalid");
    }
    if !["starttls", "tls"].contains(&req.security.as_str()) {
        e.add("security", "invalid");
    }
    if !v::is_email(req.from_email.trim()) {
        e.add("from_email", "invalid_email");
    }
    e.opt("reply_to", &reply_to, v::is_email, "invalid_email");
    e.opt_text("from_name", &from_name, 100);
    if from_name.as_deref().is_some_and(|n| n.chars().any(char::is_control)) {
        e.add("from_name", "invalid");
    }
    e.opt_text("username", &username, 256);
    e.opt_text("password", &req.password, 1024);
    if username.is_some() && password.is_none() {
        e.add("password", "required");
    }
    e.finish()?;
    check_smtp_host(&st.cfg, &host, req.port).await.map_err(|code| AppError::field("host", code))?;

    let s = SmtpSettings {
        host,
        port: req.port,
        security: req.security.clone(),
        username,
        password,
        from_name,
        from_email: req.from_email.trim().to_string(),
        reply_to,
    };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET smtp_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, AAD, ctx.id, &s))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "smtp.settings_updated",
        json!({ "security": s.security, "port": s.port, "authenticated": s.username.is_some() }),
    )
    .await;
    Ok(Json(out(Some(&s))))
}

async fn remove(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    sqlx::query("UPDATE companies SET smtp_enc = NULL WHERE id = $1").bind(ctx.id).execute(&st.db).await?;
    ctx.audit(&st.db, "smtp.settings_removed", json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends a test message to the requesting member through the company server.
async fn test(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    st.guard.hit(&format!("smtp-test:{}", ctx.id), 5, 600).await?;
    let s = load(&st, &ctx)
        .await?
        .ok_or_else(|| AppError::conflict("smtp_not_configured", "No SMTP server is configured for this company"))?;
    let body = format!(
        "This test message was sent through the SMTP server configured for {name} in Fiscenvo.\n\n\
         أُرسلت رسالة الاختبار هذه عبر خادم SMTP المُعدّ لـ {name} في Fiscenvo.{footer}",
        name = ctx.profile(&st.db).await?.display_name(),
        footer = crate::mail::FOOTER,
    );
    let sent = company_mailer(&st, &s)?.send(&ctx.auth.email, "Fiscenvo SMTP test / اختبار SMTP", body).await;
    let error = sent.as_ref().err().map(|c| error_code(c));
    ctx.audit(&st.db, "smtp.test_sent", json!({ "ok": sent.is_ok(), "error": error })).await;
    match error {
        None => Ok(Json(json!({ "ok": true, "to": ctx.auth.email }))),
        Some(code) => {
            Err(AppError::new(StatusCode::BAD_GATEWAY, code, "The SMTP server did not accept the test message"))
        }
    }
}

fn error_code(category: &str) -> &'static str {
    match category {
        "tls_failed" => "smtp_tls_failed",
        "auth_failed" => "smtp_auth_failed",
        "rejected" | LATER => "smtp_rejected",
        _ => "smtp_connect_failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names() {
        for ok in ["smtp.example.ae", "mail-1.example.com", "localhost", "192.0.2.10", "2001:db8::1"] {
            assert!(is_host(ok), "{ok}");
        }
        for bad in ["", "-mail.example.ae", "mail..example.ae", "mail example.ae", "smtp.example.ae:587", "a/b"] {
            assert!(!is_host(bad), "{bad}");
        }
    }

    /// A server that takes the connection and says nothing costs one letter's time, not the request or the worker.
    #[tokio::test(start_paused = true)]
    async fn a_silent_server_is_given_up() {
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let from: Mailbox = "a@fiscenvo.test".parse().unwrap();
        let letter =
            Message::builder().from(from.clone()).to(from).subject("Alert").body(String::from("text")).unwrap();
        let started = tokio::time::Instant::now();
        let sent = deliver(silent.local_addr().unwrap(), &ClientId::default(), &Tls::None, None, &letter).await;
        assert_eq!(sent, Err("connect_failed"));
        assert!(started.elapsed() <= LETTER_TIME + Duration::from_secs(1));
    }

    #[test]
    fn debug_hides_the_password() {
        let s = SmtpSettings { password: Some("hunter2-secret".into()), ..Default::default() };
        assert!(!format!("{s:?}").contains("hunter2"));
    }
}
