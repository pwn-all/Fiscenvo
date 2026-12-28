//! Background work: the plugin's grant (its own token, the company key sealed to it, the secret wrapped
//! under `PLUGIN_KEY`), events from `webhooks::emit`, schedules and inbound webhooks, all queued in
//! `plugin_jobs` by identifier and run by `run_due` (the worker and `automation/run`).

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::{Install, Manifest, manifest, runtime};
use crate::auth::Auth;
use crate::company::{CompanyCtx, Role, token_aad};
use crate::crypto::{self, Secret32};
use crate::error::{AppError, AppResult};
use crate::integrations::{Scope, insert_token_tx, open_token};
use crate::{AppState, audit};

pub const HOOK_BODY_MAX: usize = 256 * 1024;
/// Attempts of an event or webhook job before it is given up.
const ATTEMPTS: i32 = 3;

pub(crate) fn plugin_key(st: &AppState) -> AppResult<&Secret32> {
    st.cfg
        .plugins
        .key
        .as_ref()
        .ok_or_else(|| AppError::conflict("background_unavailable", "PLUGIN_KEY is not set on this server"))
}
fn wrap_key(key: &Secret32, token: Uuid) -> Secret32 {
    crypto::hkdf32(key.as_slice(), token.as_bytes(), b"fiscenvo plugin token")
}
fn wrap_aad(token: Uuid) -> Vec<u8> {
    format!("plugin-grant:{token}").into_bytes()
}
fn key_fp(key: &Secret32) -> Secret32 {
    crypto::hkdf32(key.as_slice(), b"", b"fiscenvo plugin key fingerprint")
}
pub(crate) fn hook_secret(key: &Secret32, salt: &[u8]) -> String {
    crypto::b64u(crypto::hkdf32(key.as_slice(), salt, b"fiscenvo plugin hook").as_slice())
}
fn payload_key(key: &Secret32, job: Uuid) -> Secret32 {
    crypto::hkdf32(key.as_slice(), job.as_bytes(), b"fiscenvo plugin job")
}

// ---------------------------------------------------------------------------
// The background grant
// ---------------------------------------------------------------------------

/// Deletes the install's grant (its token and sealed key). True when there was one: the caller rotates
/// the company key.
pub async fn drop_grant(tx: &mut sqlx::PgConnection, install: Uuid) -> AppResult<bool> {
    let n: i64 = sqlx::query_scalar(
        "WITH d AS (DELETE FROM api_tokens WHERE kind = 'plugin' AND id IN \
           (SELECT token_id FROM plugin_grants WHERE install_id = $1) RETURNING 1) SELECT count(*) FROM d",
    )
    .bind(install)
    .fetch_one(&mut *tx)
    .await?;
    Ok(n > 0)
}

/// Brings the grant, schedules and webhook addresses in line with the granted permissions. Creates the
/// grant when a background permission is granted, deletes it (and rotates the company key) when none is
/// left. Returns whether the key was rotated.
pub async fn sync_background(
    tx: &mut sqlx::PgConnection,
    st: &AppState,
    ctx: &CompanyCtx,
    install: Uuid,
    m: &Manifest,
    granted: &[String],
) -> AppResult<bool> {
    let wants = granted.iter().any(|g| manifest::BACKGROUND.contains(&g.as_str()));
    let has: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM plugin_grants WHERE install_id = $1)")
        .bind(install)
        .fetch_one(&mut *tx)
        .await?;
    let mut rotated = false;
    if wants && !has {
        let key = plugin_key(st)?;
        let name = format!("Plugin: {}", m.name.chars().take(60).collect::<String>());
        let (token, secret) = insert_token_tx(
            &mut *tx,
            &ctx.auth,
            ctx.id,
            std::slice::from_ref(ctx),
            &name,
            Scope::Full,
            None,
            None,
            true,
            "plugin",
        )
        .await?;
        sqlx::query(
            "INSERT INTO plugin_grants (install_id, company_id, token_id, wrapped_secret, key_fp) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(install)
        .bind(ctx.id)
        .bind(token)
        .bind(crypto::encrypt(&wrap_key(key, token), &wrap_aad(token), secret.as_slice()))
        .bind(key_fp(key).as_slice())
        .execute(&mut *tx)
        .await?;
    } else if !wants && has && drop_grant(&mut *tx, install).await? {
        crate::team::rotate(&mut *tx, ctx).await?;
        rotated = true;
    }
    // Schedules: one upcoming run each while jobs.background is granted.
    let scheduled: Vec<String> = if granted.iter().any(|g| g == "jobs.background") {
        m.schedules.iter().map(|s| s.id.clone()).collect()
    } else {
        Vec::new()
    };
    sqlx::query("DELETE FROM plugin_jobs WHERE install_id = $1 AND kind = 'schedule' AND state = 'pending' AND NOT name = ANY($2)")
        .bind(install)
        .bind(&scheduled)
        .execute(&mut *tx)
        .await?;
    for s in m.schedules.iter().filter(|s| scheduled.contains(&s.id)) {
        schedule(&mut *tx, install, ctx.id, &s.id, s.every_minutes).await?;
    }
    // Webhook addresses: one per declared webhook while webhooks.receive is granted.
    let hooks: Vec<String> =
        if granted.iter().any(|g| g == "webhooks.receive") { m.webhooks.clone() } else { Vec::new() };
    sqlx::query("DELETE FROM plugin_hooks WHERE install_id = $1 AND NOT name = ANY($2)")
        .bind(install)
        .bind(&hooks)
        .execute(&mut *tx)
        .await?;
    if let (Some(key), false) = (&st.cfg.plugins.key, hooks.is_empty()) {
        for name in &hooks {
            let salt = crypto::random_bytes::<16>();
            sqlx::query(
                "INSERT INTO plugin_hooks (install_id, name, salt, secret_hash) VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (install_id, name) DO NOTHING",
            )
            .bind(install)
            .bind(name)
            .bind(salt.as_slice())
            .bind(crypto::sha256(hook_secret(key, &salt).as_bytes()).as_slice())
            .execute(&mut *tx)
            .await?;
        }
    }
    Ok(rotated)
}

async fn schedule(db: &mut sqlx::PgConnection, install: Uuid, company: Uuid, id: &str, every: u32) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO plugin_jobs (id, install_id, company_id, kind, name, run_at) \
         VALUES ($1, $2, $3, 'schedule', $4, now() + make_interval(mins => $5)) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(install)
    .bind(company)
    .bind(id)
    .bind(every as i32)
    .execute(db)
    .await?;
    Ok(())
}

/// The company context of a plugin's background work. Re-checked on every use: the grant exists under
/// the current `PLUGIN_KEY` and the member who granted it still is one. Unlike API tokens it does not
/// need AI switched on: granting background work is its own consent. The role is capped at accountant.
pub async fn plugin_ctx(st: &AppState, install: Uuid) -> AppResult<CompanyCtx> {
    let row =
        sqlx::query("SELECT token_id, wrapped_secret, key_fp, company_id FROM plugin_grants WHERE install_id = $1")
            .bind(install)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(|| AppError::conflict("no_background_grant", "Background work is off for this plugin"))?;
    grant_ctx(st, &row).await
}

/// A company-wide grant made like a plugin's, for one purpose only: Stripe's public pay page (docs/API.md "Online
/// payments", made when an owner or admin saves Stripe), applying the e-invoicing provider's status webhooks
/// (docs/E-INVOICING.md "Status webhooks", an owner's choice) or a VAT group member's books read for the
/// representative's group return (docs/TAX-FILING.md "VAT groups", the member owner's choice). Only the code of that
/// purpose opens it.
#[derive(Clone, Copy)]
pub enum Grant {
    Stripe,
    Einvoice,
    VatGroup,
}

impl Grant {
    fn table(self) -> &'static str {
        match self {
            Self::Stripe => "stripe_grants",
            Self::Einvoice => "einvoice_grants",
            Self::VatGroup => "vat_group_grants",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Stripe => "Stripe pay page",
            Self::Einvoice => "E-invoice status webhooks",
            Self::VatGroup => "VAT group return",
        }
    }
}

/// The company context of a company-wide grant; `404` without one.
pub async fn company_ctx(st: &AppState, grant: Grant, company: Uuid) -> AppResult<CompanyCtx> {
    let sql =
        format!("SELECT token_id, wrapped_secret, key_fp, company_id FROM {} WHERE company_id = $1", grant.table());
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(company)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    grant_ctx(st, &row).await
}

/// Makes or deletes the company's `grant` (`wants`). Making one needs PLUGIN_KEY (`409 background_unavailable`).
/// Returns whether the company key was rotated (a grant deleted, its sealed copy of the key with it).
pub async fn sync_company_grant(
    tx: &mut sqlx::PgConnection,
    st: &AppState,
    ctx: &CompanyCtx,
    grant: Grant,
    wants: bool,
) -> AppResult<bool> {
    let sql = format!("SELECT token_id FROM {} WHERE company_id = $1", grant.table());
    let has: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(ctx.id).fetch_optional(&mut *tx).await?;
    match (wants, has) {
        (true, None) => {
            let key = plugin_key(st)?;
            let (token, secret) = insert_token_tx(
                &mut *tx,
                &ctx.auth,
                ctx.id,
                std::slice::from_ref(ctx),
                grant.name(),
                Scope::Full,
                None,
                None,
                true,
                "plugin",
            )
            .await?;
            let sql = format!(
                "INSERT INTO {} (company_id, token_id, wrapped_secret, key_fp) VALUES ($1, $2, $3, $4)",
                grant.table()
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(ctx.id)
                .bind(token)
                .bind(crypto::encrypt(&wrap_key(key, token), &wrap_aad(token), secret.as_slice()))
                .bind(key_fp(key).as_slice())
                .execute(&mut *tx)
                .await?;
            Ok(false)
        }
        (false, Some(token)) => {
            // The grant's row goes with its token (ON DELETE CASCADE).
            sqlx::query("DELETE FROM api_tokens WHERE id = $1").bind(token).execute(&mut *tx).await?;
            crate::team::rotate(&mut *tx, ctx).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Opens a grant row (`token_id`, `wrapped_secret`, `key_fp`, `company_id`) into a company context.
async fn grant_ctx(st: &AppState, row: &sqlx::postgres::PgRow) -> AppResult<CompanyCtx> {
    let key = plugin_key(st)?;
    if !crypto::ct_eq(&row.get::<Vec<u8>, _>("key_fp"), key_fp(key).as_slice()) {
        return Err(AppError::unauthorized("invalid_token"));
    }
    let (token, company): (Uuid, Uuid) = (row.get("token_id"), row.get("company_id"));
    let secret = crypto::decrypt_key(&wrap_key(key, token), &wrap_aad(token), &row.get::<Vec<u8>, _>("wrapped_secret"))
        .map_err(|_| AppError::unauthorized("invalid_token"))?;
    let session = open_token(st, token, secret.as_slice(), "plugin", "plugin").await?;
    let r = sqlx::query(
        "SELECT m.role, m.access::text AS access, c.key_version, c.ai_enabled, c.books_closed_until, c.filed_seq, k.sealed_dek \
         FROM memberships m JOIN companies c ON c.id = m.company_id \
         JOIN token_company_keys k ON k.company_id = c.id AND k.token_id = $3 WHERE m.company_id = $1 AND m.user_id = $2 \
         AND NOT m.auditor AND (m.valid_until IS NULL OR m.valid_until > now())",
    )
    .bind(company)
    .bind(session.user_id)
    .bind(token)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(|| AppError::unauthorized("invalid_token"))?;
    let version: i32 = r.get("key_version");
    let dek = crypto::open_sealed_key(
        &session.secret,
        &token_aad(company, token, version),
        &r.get::<Vec<u8>, _>("sealed_dek"),
    )?;
    let role = Role::parse(r.get("role")).ok_or_else(|| AppError::internal("unknown role"))?;
    if role < Role::Viewer {
        // The granting member became an employee or a cashier: neither sees the books.
        return Err(AppError::unauthorized("invalid_token"));
    }
    Ok(CompanyCtx {
        id: company,
        role: role.min(Role::Accountant),
        key_version: version,
        dek,
        auth: Auth(Arc::new(session)),
        ai_enabled: r.get("ai_enabled"),
        // The granting member's restrictions follow the plugin, as of each run.
        limits: crate::access::split(role, crate::access::limits(role, r.get("access"))?).0,
        // Capped at accountant, a plugin sees no payroll, whatever its granting member sees.
        payroll_totals: false,
        books_closed_until: r.get("books_closed_until"),
        filed_seq: r.get("filed_seq"),
        // An auditor's grant (they make none) or an ended membership opens nothing: the query above.
        auditor: false,
        behalf: None,
        turns: st.turns.clone(),
    })
}

/// At start-up: grants wrapped under another `PLUGIN_KEY` (or all, when none is set) are revoked, and
/// the company key rotates at the next owner or admin visit.
pub async fn revoke_stale(st: &AppState) -> AppResult<u64> {
    let fp = st.cfg.plugins.key.as_ref().map(|k| key_fp(k).to_vec());
    let mut tx = crate::db::begin(&st.db).await?;
    let gone: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT token_id, company_id FROM plugin_grants WHERE $1::bytea IS NULL OR key_fp IS DISTINCT FROM $1 \
         UNION SELECT token_id, company_id FROM stripe_grants WHERE $1::bytea IS NULL OR key_fp IS DISTINCT FROM $1 \
         UNION SELECT token_id, company_id FROM einvoice_grants WHERE $1::bytea IS NULL OR key_fp IS DISTINCT FROM $1 \
         UNION SELECT token_id, company_id FROM vat_group_grants WHERE $1::bytea IS NULL OR key_fp IS DISTINCT FROM $1 \
         UNION SELECT t.id, k.company_id FROM api_tokens t JOIN token_company_keys k ON k.token_id = t.id \
         WHERE t.kind = 'plugin' AND NOT EXISTS (SELECT 1 FROM plugin_grants g WHERE g.token_id = t.id) \
         AND NOT EXISTS (SELECT 1 FROM stripe_grants s WHERE s.token_id = t.id) \
         AND NOT EXISTS (SELECT 1 FROM einvoice_grants e WHERE e.token_id = t.id) \
         AND NOT EXISTS (SELECT 1 FROM vat_group_grants v WHERE v.token_id = t.id)",
    )
    .bind(&fp)
    .fetch_all(&mut *tx)
    .await?;
    let (tokens, companies): (Vec<Uuid>, Vec<Uuid>) = gone.into_iter().unzip();
    // Webhook secrets come from the key too: a new grant makes new addresses, and the old ones stop working.
    sqlx::query(
        "DELETE FROM plugin_hooks WHERE install_id IN (SELECT install_id FROM plugin_grants WHERE token_id = ANY($1))",
    )
    .bind(&tokens)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM api_tokens WHERE id = ANY($1)").bind(&tokens).execute(&mut *tx).await?;
    sqlx::query("UPDATE companies SET rotate_requested = true WHERE id = ANY($1)")
        .bind(&companies)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(tokens.len() as u64)
}

pub async fn on_start(st: AppState) {
    match revoke_stale(&st).await {
        Ok(0) => {}
        Ok(n) => tracing::warn!("revoked {n} plugin background grant(s) from another PLUGIN_KEY"),
        Err(e) => tracing::warn!("plugin grant check failed: {e:?}"),
    }
}

// ---------------------------------------------------------------------------
// Events and webhooks in
// ---------------------------------------------------------------------------

/// The read permission an event needs: plugins only hear about records they may read.
fn event_permission(kind: &str) -> &'static str {
    match kind.split('.').next().unwrap_or_default() {
        "invoice" | "credit_note" | "quote" => "sales.read",
        "payment" => "payments.read",
        "expense" | "purchase_order" => "purchases.read",
        "customer" => "customers.read",
        "filing" => "tax.read",
        "bank" => "bank.read",
        _ => "crm.read",
    }
}

/// Queues `kind` for the company's plugins that listen to it.
pub(crate) async fn enqueue_event(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    company: Uuid,
    kind: &str,
    data: &Value,
) -> AppResult<()> {
    if st.cfg.plugins.key.is_none() || st.cfg.plugins.policy == super::Policy::Off {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO plugin_jobs (id, install_id, company_id, kind, name, data) \
         SELECT gen_random_uuid(), i.id, i.company_id, 'event', $2, $3::jsonb FROM plugin_installs i \
         WHERE i.company_id = $1 AND i.enabled AND $2 = ANY(i.events) AND 'events.receive' = ANY(i.granted) \
           AND $4 = ANY(i.granted) AND EXISTS (SELECT 1 FROM plugin_grants g WHERE g.install_id = i.id)",
    )
    .bind(company)
    .bind(kind)
    .bind(data.to_string())
    .bind(event_permission(kind))
    .execute(tx)
    .await?;
    Ok(())
}

/// The admin-visible addresses of an install's webhooks.
pub async fn hook_urls(st: &AppState, i: &Install) -> AppResult<Vec<Value>> {
    let rows: Vec<(String, Vec<u8>)> =
        sqlx::query_as("SELECT name, salt FROM plugin_hooks WHERE install_id = $1 ORDER BY name")
            .bind(i.id)
            .fetch_all(&st.db)
            .await?;
    Ok(rows
        .iter()
        .map(|(name, salt)| {
            let url =
                st.cfg.plugins.key.as_ref().map(|k| {
                    format!("{}/api/plugin-hooks/{}/{name}/{}", st.cfg.public_url, i.id, hook_secret(k, salt))
                });
            json!({ "name": name, "url": url })
        })
        .collect())
}

/// The latest failure of an install's background work, for its page: what ran, the error's code and when. Jobs are kept
/// for a week.
pub async fn last_failure(st: &AppState, install: Uuid) -> AppResult<Option<Value>> {
    let row = sqlx::query(
        "SELECT kind, name, state, last_error, COALESCE(error_at, created_at) AS at FROM plugin_jobs \
         WHERE install_id = $1 AND last_error IS NOT NULL ORDER BY COALESCE(error_at, created_at) DESC, id DESC LIMIT 1",
    )
    .bind(install)
    .fetch_optional(&st.db)
    .await?;
    Ok(row.map(|r| {
        // Kept by an earlier version as the server's own words.
        let code =
            |e: String| if e.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') { e } else { "internal".into() };
        json!({ "kind": r.get::<String, _>("kind"), "name": r.get::<String, _>("name"),
                "error": code(r.get("last_error")), "given_up": r.get::<String, _>("state") == "failed",
                "at": crate::rfc3339(r.get("at")) })
    }))
}

/// The bell's notices for owners and admins: an event or webhook job of a plugin that is on was given up. One per plugin
/// and job (`key`), so it rings once.
pub async fn notices(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Value>> {
    if ctx.role < Role::Admin {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for i in super::load_all(st, ctx.id).await?.iter().filter(|i| i.enabled) {
        let failed: Option<(Uuid, time::OffsetDateTime)> = sqlx::query_as(
            "SELECT id, COALESCE(error_at, created_at) FROM plugin_jobs WHERE install_id = $1 AND state = 'failed' \
             AND last_error IS NOT NULL \
             ORDER BY COALESCE(error_at, created_at) DESC, id DESC LIMIT 1",
        )
        .bind(i.id)
        .fetch_optional(&st.db)
        .await?;
        if let Some((job, at)) = failed {
            out.push(json!({
                "code": "plugin_failed", "key": format!("plugin_failed:{job}"), "tone": "warn",
                "date": at.to_offset(crate::crm::UAE).date().to_string(), "title": i.manifest.name,
                "href": format!("/c/{}/settings/plugins/{}", ctx.id, i.id),
            }));
        }
    }
    Ok(out)
}

/// `POST /api/plugin-hooks/:install/:name/:secret`: queued for the plugin's `on_webhook` (which checks
/// the sender's own signature). Unknown, revoked or switched-off addresses get 404.
pub async fn receive(
    State(st): State<AppState>,
    Path((install, name, secret)): Path<(Uuid, String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<StatusCode> {
    let Some(key) = st.cfg.plugins.key.clone().filter(|_| st.cfg.plugins.policy != super::Policy::Off) else {
        return Err(AppError::not_found());
    };
    let row = sqlx::query(
        "SELECT h.secret_hash, i.company_id, i.enabled, i.granted, i.publisher_key, i.package_hash, \
                EXISTS (SELECT 1 FROM plugin_grants g WHERE g.install_id = i.id) AS background \
         FROM plugin_hooks h JOIN plugin_installs i ON i.id = h.install_id WHERE h.install_id = $1 AND h.name = $2",
    )
    .bind(install)
    .bind(&name)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    if !crypto::ct_eq(&crypto::sha256(secret.as_bytes()), &row.get::<Vec<u8>, _>("secret_hash")) {
        return Err(AppError::not_found());
    }
    // Counted only once the secret matches: a caller without it cannot use up the real sender's allowance.
    st.guard.hit(&format!("plugin-hook:{install}"), 120, 60).await?;
    let granted: Vec<String> = row.get("granted");
    let revoked =
        st.cfg.plugins.revoked(&row.get::<Vec<u8>, _>("publisher_key"), &row.get::<String, _>("package_hash"));
    if !row.get::<bool, _>("enabled")
        || !row.get::<bool, _>("background")
        || !granted.iter().any(|g| g == "webhooks.receive")
        || revoked
    {
        return Err(AppError::not_found());
    }
    let heads: Map<String, Value> = headers
        .iter()
        .filter(|(k, _)| *k != axum::http::header::COOKIE)
        .take(50)
        .filter_map(|(k, v)| Some((k.to_string(), json!(v.to_str().ok()?))))
        .collect();
    let payload = json!({ "headers": heads, "body": String::from_utf8_lossy(&body) }).to_string();
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO plugin_jobs (id, install_id, company_id, kind, name, payload) VALUES ($1, $2, $3, 'webhook', $4, $5)")
        .bind(id)
        .bind(install)
        .bind(row.get::<Uuid, _>("company_id"))
        .bind(&name)
        .bind(crypto::encrypt(&payload_key(&key, id), format!("plugin-job:{id}").as_bytes(), payload.as_bytes()))
        .execute(&st.db)
        .await?;
    Ok(StatusCode::ACCEPTED)
}

// ---------------------------------------------------------------------------
// Running jobs
// ---------------------------------------------------------------------------

/// Lock in the same order as a permissions or package change. Use the current manifest in case
/// the schedule was removed or its interval changed while the previous job ran.
async fn ensure_schedules(st: &AppState, install: Uuid, completed: Option<(Uuid, i32, Option<&str>)>) -> AppResult<()> {
    let mut tx = crate::db::begin(&st.db).await?;
    let current: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT company_id, package_hash FROM plugin_installs \
         WHERE id = $1 AND 'jobs.background' = ANY(granted) FOR UPDATE",
    )
    .bind(install)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((id, attempts, error)) = completed {
        let changed = sqlx::query(
            "UPDATE plugin_jobs SET state = 'done', lease_until = NULL, last_error = $2, \
                    error_at = CASE WHEN $2::text IS NOT NULL THEN now() END \
             WHERE id = $1 AND state = 'running' AND attempts = $3",
        )
        .bind(id)
        .bind(error)
        .bind(attempts)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() == 0 {
            return Ok(());
        }
    }
    // Read the package after taking the lock. A concurrent upgrade can have just installed it.
    if let Some((company, hash)) = current
        && let Some(bytes) = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT manifest FROM plugin_packages WHERE hash = $1 \
             AND EXISTS (SELECT 1 FROM plugin_grants WHERE install_id = $2)",
        )
        .bind(hash)
        .bind(install)
        .fetch_optional(&mut *tx)
        .await?
    {
        let m: Manifest =
            serde_json::from_slice(&bytes).map_err(|e| AppError::internal(format!("stored plugin manifest: {e}")))?;
        // The partial unique index keeps the existing due time of every other schedule.
        for s in &m.schedules {
            schedule(&mut tx, install, company, &s.id, s.every_minutes).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Recover gaps left by older workers, including on installations with no unfinished job left.
async fn repair_schedules(st: &AppState, company: Option<Uuid>) -> AppResult<()> {
    let installs: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM plugin_installs WHERE ($1::uuid IS NULL OR company_id = $1) \
         AND 'jobs.background' = ANY(granted)",
    )
    .bind(company)
    .fetch_all(&st.db)
    .await?;
    for install in installs {
        ensure_schedules(st, install, None).await?;
    }
    Ok(())
}

/// Runs due jobs (of one company, or all; at most 20 claimed a round); returns how many ran, not those
/// deferred behind a busy install. A paused company's wait until it is resumed. Safe on every instance at once.
pub async fn run_due(st: &AppState, company: Option<Uuid>) -> AppResult<usize> {
    if st.cfg.plugins.key.is_none() {
        return Ok(0);
    }
    if company.is_some() {
        repair_schedules(st, company).await?;
    }
    let mut ran = 0;
    for _ in 0..20 {
        if st.stopping() {
            break;
        }
        let Some(r) = sqlx::query(
            "UPDATE plugin_jobs j SET state = 'running', lease_until = now() + interval '2 minutes', attempts = j.attempts + 1 \
             WHERE j.id = (SELECT id FROM plugin_jobs WHERE ($1::uuid IS NULL OR company_id = $1) \
                           AND company_id NOT IN (SELECT id FROM companies WHERE automation_paused) \
                           AND ((state = 'pending' AND run_at <= now()) OR (state = 'running' AND lease_until < now())) \
                           ORDER BY run_at LIMIT 1 FOR UPDATE SKIP LOCKED) \
             RETURNING j.id, j.install_id, j.company_id, j.kind, j.name, j.data::text AS data, j.payload, j.attempts",
        )
        .bind(company)
        .fetch_optional(&st.db)
        .await?
        else {
            break;
        };
        if run_one(st, &r).await? {
            ran += 1;
        }
    }
    Ok(ran)
}

/// Runs a claimed job; `false` when it was deferred because another run of its install is going on.
async fn run_one(st: &AppState, r: &sqlx::postgres::PgRow) -> AppResult<bool> {
    let (id, install, company): (Uuid, Uuid, Uuid) = (r.get("id"), r.get("install_id"), r.get("company_id"));
    let (kind, name, attempts): (String, String, i32) = (r.get("kind"), r.get("name"), r.get("attempts"));
    let i = match super::load(st, company, install).await {
        Ok(i) => i,
        Err(AppError::Api { code: "not_found", .. }) => return Ok(true), // jobs cascade on uninstall
        Err(e) => return Err(e), // the next worker can reclaim it when the lease expires
    };
    let (export, perm) = match kind.as_str() {
        "event" => ("on_event", "events.receive"),
        "schedule" => ("on_schedule", "jobs.background"),
        _ => ("on_webhook", "webhooks.receive"),
    };
    let input = match kind.as_str() {
        "event" => {
            json!({ "event": name, "data": r.get::<Option<String>, _>("data").and_then(|d| serde_json::from_str::<Value>(&d).ok()) })
        }
        "schedule" => json!({ "schedule": name }),
        _ => {
            let key = plugin_key(st)?;
            let payload: Option<Vec<u8>> = r.get("payload");
            let plain = payload
                .and_then(|p| crypto::decrypt(&payload_key(key, id), format!("plugin-job:{id}").as_bytes(), &p).ok());
            let mut v: Value = plain.and_then(|p| serde_json::from_slice(&p).ok()).unwrap_or_default();
            v["webhook"] = json!(name);
            v
        }
    };
    let Some(lease) = super::run_lock(st, install).await? else {
        // Another run of the plugin is going on: this one waits its turn, without using up an attempt.
        sqlx::query(
            "UPDATE plugin_jobs SET state = 'pending', lease_until = NULL, attempts = attempts - 1, \
                    run_at = now() + interval '30 seconds' WHERE id = $1 AND state = 'running' AND attempts = $2",
        )
        .bind(id)
        .bind(attempts)
        .execute(&st.db)
        .await?;
        return Ok(false);
    };
    let ctx = if !i.runnable(st) || !i.has(perm) {
        Err("not_permitted")
    } else {
        plugin_ctx(st, install).await.map_err(|_| "no_background_grant")
    };
    let outcome: Result<(), String> = match ctx {
        Err(e) => {
            lease.release().await;
            Err(e.into())
        }
        Ok(ctx) => match runtime::call(st, &ctx, &i, export, &input, runtime::Trigger::Background, Some(lease)).await {
            Ok(_) => Ok(()),
            Err(AppError::Api { code, .. }) => Err(code.to_string()),
            Err(AppError::Validation(_)) => Err("validation_failed".into()),
            // The company's admins read the code on the plugin's page: what went wrong here is for the server's log.
            Err(e) => {
                tracing::warn!("plugin job {id}: {e:?}");
                Err("internal".into())
            }
        },
    };
    let details = json!({ "install_id": install, "plugin": i.plugin_id, "job": kind, "name": name,
                          "outcome": outcome.as_ref().err().map_or("ok", String::as_str) });
    audit(&st.db, Some(company), None, "plugin.job", details, "").await;
    if kind == "schedule" {
        ensure_schedules(st, install, Some((id, attempts, outcome.as_ref().err().map(String::as_str)))).await?;
        return Ok(true);
    }
    finish(st, id, attempts, outcome).await.map(|_| true)
}

async fn finish(st: &AppState, id: Uuid, attempts: i32, outcome: Result<(), String>) -> AppResult<()> {
    let retry = matches!(&outcome, Err(e) if attempts < ATTEMPTS && e != "not_permitted" && e != "uninstalled");
    let state = match (&outcome, retry) {
        (Ok(()), _) => "done",
        (Err(_), true) => "pending",
        (Err(_), false) => "failed",
    };
    // A handled webhook's body is deleted with its result.
    sqlx::query(
        "UPDATE plugin_jobs SET state = $2, last_error = $3, lease_until = NULL, \
                error_at = CASE WHEN $3::text IS NOT NULL THEN now() END, \
                payload = CASE WHEN $2 = 'pending' THEN payload ELSE NULL END, \
                run_at = now() + make_interval(mins => $4) WHERE id = $1 AND state = 'running' AND attempts = $5",
    )
    .bind(id)
    .bind(state)
    .bind(outcome.err())
    .bind(attempts * attempts * 5)
    .bind(attempts)
    .execute(&st.db)
    .await?;
    Ok(())
}

/// Deletes finished jobs after seven days, a failed one that long after its failure.
pub async fn prune(db: &sqlx::PgPool) -> AppResult<u64> {
    let old = "DELETE FROM plugin_jobs WHERE state IN ('done', 'failed') \
               AND COALESCE(error_at, created_at) < now() - interval '7 days'";
    Ok(sqlx::query(old).execute(db).await?.rows_affected())
}

/// Runs due plugin jobs every few seconds and prunes finished ones daily. Runs on every instance.
pub async fn worker(st: AppState) {
    let mut life = st.work();
    let mut round: u64 = 0;
    loop {
        if let Some(Err(e)) = crate::round(run_due(&st, None)).await {
            tracing::warn!("plugin jobs failed: {e:?}");
        }
        if round % 17_280 == 0 {
            if st.cfg.plugins.key.is_some()
                && let Err(e) = repair_schedules(&st, None).await
            {
                tracing::warn!("plugin schedules: {e:?}");
            }
            let _ = prune(&st.db).await;
        }
        round += 1;
        if crate::rest(&mut life, Duration::from_secs(5)).await {
            return;
        }
    }
}
