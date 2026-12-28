//! Moving a company from another accounting app (docs/MIGRATION.md): Zoho Books, QuickBooks Online and
//! Xero through their APIs (OAuth 2.0), Tally through its XML export.
//!
//! Cut-over model: the books open at the chosen date with one journal holding the old app's trial
//! balance. Documents still open at that date come over as live documents marked `imported_cutover`
//! (the books and VAT returns skip them; only later payments post). Settled documents before the
//! cut-over go to a read-only archive. Nothing dated after the cut-over is brought over.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::TryStreamExt;
use reqwest::Method;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::customers::{Customer, CustomerData};
use crate::error::{AppError, AppResult};
use crate::expenses::ExpenseData;
use crate::invoices::{InvoiceDoc, InvoiceInput, Line, Payment};
use crate::items::ItemData;
use crate::ledger::{AccountType, CustomAccount, JournalData, JournalLine, acct};
use crate::registry::Rotated;
use crate::validate::{self as v, Input};
use crate::{AppState, crypto, customers, invoices, io, items, ledger, rfc3339};

pub const SOURCES: [&str; 4] = ["zoho", "qbo", "xero", "tally"];
const DOC_KINDS: [&str; 4] = ["invoice", "credit_note", "bill", "vendor_credit"];
/// Zoho data centres: (code, accounts server, API domain).
const ZOHO_DCS: [(&str, &str, &str); 8] = [
    ("com", "https://accounts.zoho.com", "https://www.zohoapis.com"),
    ("eu", "https://accounts.zoho.eu", "https://www.zohoapis.eu"),
    ("in", "https://accounts.zoho.in", "https://www.zohoapis.in"),
    ("com.au", "https://accounts.zoho.com.au", "https://www.zohoapis.com.au"),
    ("jp", "https://accounts.zoho.jp", "https://www.zohoapis.jp"),
    ("ca", "https://accounts.zohocloud.ca", "https://www.zohoapis.ca"),
    ("sa", "https://accounts.zoho.sa", "https://www.zohoapis.sa"),
    ("uk", "https://accounts.zoho.uk", "https://www.zohoapis.uk"),
];
const CLEARING: &str = "3999";
const APPS_AAD: &str = "companies-migrate";

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "data_migrations.data",
        aad: "data_migrations",
        select: "SELECT id, data FROM data_migrations WHERE company_id = $1",
        update: "UPDATE data_migrations SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "companies.migrate_enc",
        aad: APPS_AAD,
        select: "SELECT id, migrate_enc AS data FROM companies WHERE id = $1 AND migrate_enc IS NOT NULL",
        update: "UPDATE companies SET migrate_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "archived_documents.data",
        aad: "archived_documents",
        select: "SELECT id, data FROM archived_documents WHERE company_id = $1",
        update: "UPDATE archived_documents SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// The operator's OAuth apps (env), the default for companies that set none of their own in Settings
/// (`companies.migrate_enc`). A source without either is offered as "not configured".
#[derive(Clone, Default)]
pub struct MigrateConfig {
    pub zoho: Option<OAuthApp>,
    pub qbo: Option<OAuthApp>,
    pub xero: Option<OAuthApp>,
    /// Tests only: every provider URL starts here (`{base}/zoho-accounts`, `{base}/qbo-api`, …).
    pub test_base: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthApp {
    pub client_id: String,
    pub client_secret: String,
}

impl std::fmt::Debug for MigrateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the client secrets.
        f.debug_struct("MigrateConfig")
            .field("zoho", &self.zoho.is_some())
            .field("qbo", &self.qbo.is_some())
            .field("xero", &self.xero.is_some())
            .finish()
    }
}

impl MigrateConfig {
    pub fn from_env() -> Self {
        let var = |n: &str| std::env::var(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let app = |id: &str, secret: &str| match (var(id), var(secret)) {
            (Some(client_id), Some(client_secret)) => Some(OAuthApp { client_id, client_secret }),
            (None, None) => None,
            _ => panic!("{id} and {secret} must be set together"),
        };
        Self {
            zoho: app("ZOHO_CLIENT_ID", "ZOHO_CLIENT_SECRET"),
            qbo: app("QBO_CLIENT_ID", "QBO_CLIENT_SECRET"),
            xero: app("XERO_CLIENT_ID", "XERO_CLIENT_SECRET"),
            test_base: None,
        }
    }

    fn app(&self, source: &str) -> Option<&OAuthApp> {
        match source {
            "zoho" => self.zoho.as_ref(),
            "qbo" => self.qbo.as_ref(),
            "xero" => self.xero.as_ref(),
            _ => None,
        }
    }

    /// A provider URL, or the test server's stand-in for it.
    fn url(&self, name: &str, real: &str) -> String {
        match &self.test_base {
            Some(base) => format!("{base}/{name}"),
            None => real.to_string(),
        }
    }
}

/// A company's own OAuth apps, by source.
type Apps = BTreeMap<String, OAuthApp>;

async fn own_apps(st: &AppState, ctx: &CompanyCtx) -> AppResult<Apps> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT migrate_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    Ok(enc.map(|d| open_doc(&ctx.dek, APPS_AAD, ctx.id, &d)).transpose()?.unwrap_or_default())
}

/// The app a company signs in with: its own, else the operator's.
async fn app_for(st: &AppState, ctx: &CompanyCtx, source: &str) -> AppResult<Option<OAuthApp>> {
    Ok(own_apps(st, ctx).await?.remove(source).or_else(|| st.cfg.migrate.app(source).cloned()))
}

// ---------------------------------------------------------------------------
// The source data, normalised
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Bundle {
    pub organisation: String,
    pub accounts: Vec<SrcAccount>,
    /// Trial balance at the cut-over, per source account: debit positive.
    pub balances: Vec<(String, Decimal)>,
    pub contacts: Vec<SrcContact>,
    pub items: Vec<SrcItem>,
    pub documents: Vec<SrcDoc>,
    /// Problems found while reading the source (shown in the report).
    pub problems: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct SrcAccount {
    pub id: String,
    pub code: Option<String>,
    pub name: String,
    /// asset, liability, equity, income or expense.
    pub kind: String,
    /// The source's own account type, used for suggestions.
    pub hint: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct SrcContact {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
    pub trn: Option<String>,
    pub customer: bool,
    pub supplier: bool,
    pub street: String,
    pub city: String,
    pub country: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct SrcItem {
    pub id: String,
    pub name: String,
    pub sku: Option<String>,
    pub description: Option<String>,
    pub price: Decimal,
    pub service: bool,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct SrcDoc {
    pub id: String,
    /// invoice, credit_note, bill or vendor_credit.
    pub kind: String,
    pub number: String,
    pub date: String,
    pub due_date: Option<String>,
    pub contact: String,
    pub contact_name: String,
    pub currency: String,
    pub rate: Option<Decimal>,
    pub lines: Vec<SrcLine>,
    pub total: Decimal,
    pub tax: Decimal,
    /// Still due (or credit still unused) in the document currency.
    pub balance: Decimal,
    pub status: String,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct SrcLine {
    pub description: String,
    pub quantity: Decimal,
    /// Excluding tax.
    pub price: Decimal,
    /// Tax label as the source names it ("VAT 5%", "Exempt", …).
    pub tax: String,
    /// Tax rate in percent.
    pub rate: Decimal,
}

// ---------------------------------------------------------------------------
// A move in progress (sealed row)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct MoveData {
    cutover: String,
    zoho_dc: String,
    sandbox: bool,
    access_token: Option<String>,
    refresh_token: Option<String>,
    /// Zoho API domain, QuickBooks realm, Xero tenant.
    api_domain: Option<String>,
    realm_id: Option<String>,
    tenant_id: Option<String>,
    org_id: Option<String>,
    bundle: Option<Bundle>,
    error: Option<String>,
    result: Option<Value>,
}

struct Move {
    id: Uuid,
    source: String,
    status: String,
    state_hash: Option<Vec<u8>>,
    data: MoveData,
}

const AAD: &str = "data_migrations";
/// Lines per opening journal part (a journal holds at most 100: one is left for the clearing line).
const JOURNAL_PART: usize = 99;

async fn load_move(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Move> {
    let r = sqlx::query(
        "SELECT id, source, status, state_hash, data FROM data_migrations WHERE id = $1 AND company_id = $2 \
         AND expires_at > now()",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    Ok(Move {
        id,
        source: r.get("source"),
        status: r.get("status"),
        state_hash: r.get("state_hash"),
        data: open_doc(&ctx.dek, AAD, id, r.get::<Vec<u8>, _>("data").as_slice())?,
    })
}

async fn save_move(st: &AppState, ctx: &CompanyCtx, m: &Move) -> AppResult<()> {
    // Under the company-key check: a rotation meanwhile must not get a row sealed with the old key.
    let mut tx = ctx.begin(&st.db).await?;
    write_move(&mut tx, ctx, m).await?;
    tx.commit().await?;
    Ok(())
}

async fn write_move(tx: &mut sqlx::PgConnection, ctx: &CompanyCtx, m: &Move) -> AppResult<()> {
    sqlx::query("UPDATE data_migrations SET status = $3, state_hash = $4, data = $5, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(m.id)
        .bind(ctx.id)
        .bind(&m.status)
        .bind(&m.state_hash)
        .bind(seal_doc(&ctx.dek, AAD, m.id, &m.data))
        .execute(tx)
        .await?;
    Ok(())
}

/// Owners and admins, in the app: never an API token or a messenger link.
fn guard(ctx: &CompanyCtx) -> AppResult<()> {
    ctx.require(Role::Admin)?;
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    let base = "/api/companies/{cid}/migrate";
    Router::new()
        .route(base, get(overview).post(start))
        .route(&format!("{base}/apps"), get(apps))
        .route(&format!("{base}/apps/{{source}}"), axum::routing::put(put_app).delete(remove_app))
        .route(&format!("{base}/{{id}}"), get(status).delete(cancel))
        .route(&format!("{base}/{{id}}/callback"), post(callback))
        .route(&format!("{base}/{{id}}/tally"), post(tally_upload))
        .route(&format!("{base}/{{id}}/import"), post(import))
        .route("/api/companies/{cid}/archive", get(archive))
}

async fn overview(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    guard(&ctx)?;
    let current: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, source, status FROM data_migrations WHERE company_id = $1 AND expires_at > now() \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?;
    let archived: i64 = sqlx::query_scalar("SELECT count(*) FROM archived_documents WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    let (own, m) = (own_apps(&st, &ctx).await?, &st.cfg.migrate);
    let has = |s: &str| own.contains_key(s) || m.app(s).is_some();
    Ok(Json(json!({
        "sources": { "zoho": has("zoho"), "qbo": has("qbo"), "xero": has("xero"), "tally": true },
        "zoho_dcs": ZOHO_DCS.iter().map(|d| d.0).collect::<Vec<_>>(),
        "redirect_uri": redirect_uri(&st),
        "current": current.map(|(id, source, status)| json!({ "id": id, "source": source, "status": status })),
        "archived": archived,
    })))
}

fn redirect_uri(st: &AppState) -> String {
    format!("{}/migrate/callback", st.cfg.public_url)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StartIn {
    source: String,
    cutover: String,
    zoho_dc: Option<String>,
    sandbox: bool,
}

async fn start(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<StartIn>,
) -> AppResult<(StatusCode, Json<Value>)> {
    guard(&ctx)?;
    let mut e = v::Errors::default();
    let app = app_for(&st, &ctx, &req.source).await?;
    if !SOURCES.contains(&req.source.as_str()) {
        e.add("source", "invalid");
    } else if req.source != "tally" && app.is_none() {
        e.add("source", "not_configured");
    }
    match v::parse_date(&req.cutover) {
        None => e.add("cutover", if req.cutover.is_empty() { "required" } else { "invalid_date" }),
        Some(d) if d > invoices::today() => e.add("cutover", "in_future"),
        // Zoho's lists give today's balances and no settlement dates: no as-of view of an earlier day.
        Some(d) if req.source == "zoho" && d < invoices::today() => e.add("cutover", "must_be_today"),
        Some(_) => {}
    }
    let dc = req.zoho_dc.unwrap_or_else(|| "com".into());
    if req.source == "zoho" && !ZOHO_DCS.iter().any(|d| d.0 == dc) {
        e.add("zoho_dc", "invalid");
    }
    e.finish()?;
    st.guard.hit(&format!("migrate:{}", ctx.id), 20, 3600).await?;
    // One move at a time per company.
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("DELETE FROM data_migrations WHERE company_id = $1").bind(ctx.id).execute(&mut *tx).await?;
    let id = Uuid::now_v7();
    let state = crypto::b64u(&crypto::random_bytes::<32>());
    let oauth = req.source != "tally";
    let data =
        MoveData { cutover: req.cutover.clone(), zoho_dc: dc.clone(), sandbox: req.sandbox, ..Default::default() };
    sqlx::query(
        "INSERT INTO data_migrations (id, company_id, user_id, source, status, state_hash, data, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now() + interval '24 hours')",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .bind(&req.source)
    .bind(if oauth { "connecting" } else { "upload" })
    .bind(oauth.then(|| crypto::sha256(state.as_bytes()).to_vec()))
    .bind(seal_doc(&ctx.dek, AAD, id, &data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "migration.started", json!({ "source": req.source, "cutover": req.cutover })).await;
    let authorize_url = app.filter(|_| oauth).map(|app| authorize_url(&st, &app, &req.source, &dc, &state));
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "authorize_url": authorize_url }))))
}

fn authorize_url(st: &AppState, app: &OAuthApp, source: &str, dc: &str, state: &str) -> String {
    let m = &st.cfg.migrate;
    let enc = |s: &str| url_encode(s);
    let redirect = enc(&redirect_uri(st));
    match source {
        "zoho" => {
            let accounts = ZOHO_DCS.iter().find(|d| d.0 == dc).map_or(ZOHO_DCS[0].1, |d| d.1);
            let scope = "ZohoBooks.settings.READ,ZohoBooks.contacts.READ,ZohoBooks.invoices.READ,ZohoBooks.creditnotes.READ,\
                         ZohoBooks.bills.READ,ZohoBooks.debitnotes.READ,ZohoBooks.accountants.READ,ZohoBooks.reports.READ";
            format!(
                "{}/oauth/v2/auth?scope={}&client_id={}&response_type=code&access_type=offline&prompt=consent&redirect_uri={redirect}&state={}",
                m.url("zoho-accounts", accounts),
                enc(scope),
                enc(&app.client_id),
                enc(state)
            )
        }
        "qbo" => format!(
            "{}?client_id={}&response_type=code&scope=com.intuit.quickbooks.accounting&redirect_uri={redirect}&state={}",
            m.url("qbo-auth", "https://appcenter.intuit.com/connect/oauth2"),
            enc(&app.client_id),
            enc(state)
        ),
        _ => format!(
            "{}?response_type=code&client_id={}&redirect_uri={redirect}&scope={}&state={}",
            m.url("xero-auth", "https://login.xero.com/identity/connect/authorize"),
            enc(&app.client_id),
            enc(
                "offline_access accounting.settings.read accounting.contacts.read accounting.transactions.read accounting.reports.read"
            ),
            enc(state)
        ),
    }
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CallbackIn {
    state: String,
    code: String,
    error: Option<String>,
    /// QuickBooks sends the company id with the code.
    realm_id: Option<String>,
    /// Zoho sends the accounts server of the user's data centre.
    accounts_server: Option<String>,
}

/// The browser comes back from the provider: check the state, exchange the code, start reading.
async fn callback(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<CallbackIn>,
) -> AppResult<Json<Value>> {
    guard(&ctx)?;
    let mut m = load_move(&st, &ctx, id).await?;
    let fresh = sqlx::query_scalar::<_, bool>(
        "SELECT user_id = $3 AND updated_at > now() - interval '30 minutes' FROM data_migrations WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(ctx.auth.user_id)
    .fetch_one(&st.db)
    .await?;
    let expected = m.state_hash.clone().unwrap_or_default();
    if m.status != "connecting" || !fresh || !crypto::ct_eq(&expected, &crypto::sha256(req.state.as_bytes())) {
        return Err(AppError::conflict("invalid_state", "This sign-in link expired; start the move again"));
    }
    // Single use, claimed before the code exchange: a second callback with the same state (a reload, a
    // double submit) stops here instead of failing the move the first one is reading.
    let claimed = sqlx::query(
        "UPDATE data_migrations SET state_hash = NULL WHERE id = $1 AND company_id = $2 AND status = 'connecting' \
         AND state_hash = $3",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(&expected)
    .execute(&st.db)
    .await?;
    if claimed.rows_affected() == 0 {
        return Err(AppError::conflict("invalid_state", "This sign-in link expired; start the move again"));
    }
    m.state_hash = None;
    if req.error.is_some() || req.code.is_empty() {
        fail(&st, &ctx, &mut m, "access_denied".into()).await;
        save_move(&st, &ctx, &m).await?;
        return Err(AppError::conflict("access_denied", "Access was not granted in the other app"));
    }
    let app = app_for(&st, &ctx, &m.source).await?;
    if let Err(e) = exchange(&st, app.as_ref(), &mut m, &req).await {
        fail(&st, &ctx, &mut m, reason(&e)).await;
        save_move(&st, &ctx, &m).await?;
        return Err(e);
    }
    m.status = "fetching".into();
    save_move(&st, &ctx, &m).await?;
    // Reading can take a few minutes (pagination, rate limits): finish it in the background; the
    // wizard polls `status`. The key stays in this task's memory only while it runs.
    let (st2, ctx2) = (st.clone(), ctx.clone());
    tokio::spawn(async move {
        let mut m = m;
        let result = fetch(&st2, &m).await;
        match result {
            Ok(bundle) => {
                m.status = "ready".into();
                m.data.bundle = Some(bundle);
            }
            Err(e) => fail(&st2, &ctx2, &mut m, reason(&e)).await,
        }
        if let Err(e) = save_move(&st2, &ctx2, &m).await {
            // Typically the company key was rotated while reading: the fetched copy is dropped and the
            // move shows as failed (status only; its sealed data stays as the rotation left it).
            tracing::warn!("migration {} could not be saved: {e:?}", m.id);
            let _ = sqlx::query("UPDATE data_migrations SET status = 'failed', updated_at = now() WHERE id = $1")
                .bind(m.id)
                .execute(&st2.db)
                .await;
        }
    });
    Ok(Json(json!({ "id": id, "status": "fetching" })))
}

// ---------------------------------------------------------------------------
// Settings → Services → the company's own OAuth apps (owners and admins, in the app)
// ---------------------------------------------------------------------------

/// Never a client secret.
fn apps_json(st: &AppState, own: &Apps) -> Value {
    let app = |s: &str| {
        let mine = own.get(s);
        json!({ "own": mine.is_some(), "client_id": mine.map(|a| &a.client_id), "has_secret": mine.is_some(),
                "instance": st.cfg.migrate.app(s).is_some() })
    };
    json!({ "redirect_uri": redirect_uri(st), "apps": { "zoho": app("zoho"), "qbo": app("qbo"), "xero": app("xero") } })
}

async fn apps(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    guard(&ctx)?;
    Ok(Json(apps_json(&st, &own_apps(&st, &ctx).await?)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AppIn {
    client_id: String,
    /// Write-only. Empty keeps the stored one for the same client ID.
    client_secret: Option<String>,
}

async fn put_app(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, source)): Path<(Uuid, String)>,
    Input(req): Input<AppIn>,
) -> AppResult<Json<Value>> {
    guard(&ctx)?;
    if !["zoho", "qbo", "xero"].contains(&source.as_str()) {
        return Err(AppError::not_found());
    }
    let mut own = own_apps(&st, &ctx).await?;
    let client_id = req.client_id.trim().to_string();
    let secret = req.client_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let secret =
        secret.or_else(|| own.get(&source).filter(|a| a.client_id == client_id).map(|a| a.client_secret.clone()));
    let printable = |s: &str| s.bytes().all(|b| b.is_ascii_graphic());
    let mut e = v::Errors::default();
    if client_id.is_empty() || client_id.len() > 200 || !printable(&client_id) {
        e.add("client_id", if client_id.is_empty() { "required" } else { "invalid" });
    }
    match &secret {
        None => e.add("client_secret", "required"),
        Some(s) if s.len() > 500 || !printable(s) => e.add("client_secret", "invalid"),
        _ => {}
    }
    e.finish()?;
    own.insert(source.clone(), OAuthApp { client_id, client_secret: secret.unwrap_or_default() });
    save_apps(&st, &ctx, &own).await?;
    ctx.audit(&st.db, "migration.app_saved", json!({ "source": source })).await;
    Ok(Json(apps_json(&st, &own)))
}

async fn remove_app(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, source)): Path<(Uuid, String)>,
) -> AppResult<StatusCode> {
    guard(&ctx)?;
    let mut own = own_apps(&st, &ctx).await?;
    if own.remove(&source).is_none() {
        return Err(AppError::not_found());
    }
    save_apps(&st, &ctx, &own).await?;
    ctx.audit(&st.db, "migration.app_removed", json!({ "source": source })).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_apps(st: &AppState, ctx: &CompanyCtx, own: &Apps) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET migrate_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind((!own.is_empty()).then(|| seal_doc(&ctx.dek, APPS_AAD, ctx.id, own)))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// What the wizard shows when a move fails; internal errors stay in the server log.
fn reason(e: &AppError) -> String {
    match e {
        AppError::Api { message, .. } => message.clone(),
        AppError::Validation(fields) => fields.iter().map(|(f, c)| format!("{f}: {c}")).collect::<Vec<_>>().join(", "),
        AppError::Internal(detail) => {
            tracing::warn!("migration failed: {detail}");
            "internal error".into()
        }
    }
}

/// A move that cannot go on: forget the tokens now rather than at expiry, and audit it (no details).
async fn fail(st: &AppState, ctx: &CompanyCtx, m: &mut Move, error: String) {
    m.status = "failed".into();
    m.data.error = Some(error.chars().take(300).collect());
    m.data.access_token = None;
    m.data.refresh_token = None;
    ctx.audit(&st.db, "migration.failed", json!({ "source": m.source })).await;
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TallyIn {
    xml: String,
}

async fn tally_upload(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<TallyIn>,
) -> AppResult<Json<Value>> {
    guard(&ctx)?;
    let mut m = load_move(&st, &ctx, id).await?;
    if m.source != "tally" {
        return Err(AppError::not_found());
    }
    let cutover = v::parse_date(&m.data.cutover).ok_or_else(|| AppError::field("cutover", "invalid_date"))?;
    let bundle = tally::parse(&req.xml, cutover).ok_or_else(|| AppError::field("xml", "invalid"))?;
    m.status = "ready".into();
    m.data.bundle = Some(bundle);
    save_move(&st, &ctx, &m).await?;
    status_json(&st, &ctx, &m).await.map(Json)
}

async fn status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    guard(&ctx)?;
    let m = load_move(&st, &ctx, id).await?;
    status_json(&st, &ctx, &m).await.map(Json)
}

async fn status_json(st: &AppState, ctx: &CompanyCtx, m: &Move) -> AppResult<Value> {
    let mut out = json!({
        "id": m.id, "source": m.source, "status": m.status, "cutover": m.data.cutover,
        "error": m.data.error, "result": m.data.result,
        "connected": m.data.access_token.is_some(),
    });
    if m.status == "ready"
        && let Some(b) = &m.data.bundle
    {
        let p = plan(st, ctx, m, b, &Mapping::default()).await?;
        out["report"] = p.report;
    }
    Ok(out)
}

async fn cancel(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    guard(&ctx)?;
    sqlx::query("DELETE FROM data_migrations WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ImportIn {
    dry_run: bool,
    /// Source account id → our account code, or "new" for a new account with the source's name.
    accounts: HashMap<String, String>,
    /// Source tax label → VAT category (S, Z, E, O).
    taxes: HashMap<String, String>,
}

#[derive(Default)]
struct Mapping {
    accounts: HashMap<String, String>,
    taxes: HashMap<String, String>,
}

async fn import(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ImportIn>,
) -> AppResult<Json<Value>> {
    guard(&ctx)?;
    if req.dry_run {
        return import_held(&st, &ctx, id, req).await;
    }
    // One import per company at a time, so each plans against what the previous one wrote.
    crate::with_lease(&st.db, &format!("migrate:{}", ctx.id), import_held(&st, &ctx, id, req))
        .await?
        .ok_or_else(|| AppError::conflict("busy", "Another import is running for this company"))?
}

async fn import_held(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: ImportIn) -> AppResult<Json<Value>> {
    let mut m = load_move(st, ctx, id).await?;
    if m.status != "ready" {
        return Err(AppError::conflict("not_ready", "The data is not ready to import"));
    }
    let bundle = m.data.bundle.clone().ok_or_else(|| AppError::conflict("not_ready", "Nothing fetched yet"))?;
    let mapping = Mapping { accounts: req.accounts, taxes: req.taxes };
    let p = plan(st, ctx, &m, &bundle, &mapping).await?;
    if req.dry_run {
        return Ok(Json(json!({ "dry_run": true, "report": p.report })));
    }
    if !p.blocking.is_empty() {
        return Err(AppError::conflict("cannot_import", p.blocking.join("; ")));
    }
    let counts = p.report["counts"].clone();
    // Done: forget the tokens and the fetched copy; keep the counts until the row expires. Written in
    // the same transaction as the data, so a second request sees "done" and imports nothing twice.
    m.status = "done".into();
    m.data.access_token = None;
    m.data.refresh_token = None;
    m.data.bundle = None;
    m.data.result = Some(counts.clone());
    apply(st, ctx, &m, p).await?;
    Ok(Json(json!({ "dry_run": false, "result": counts })))
}

// ---------------------------------------------------------------------------
// OAuth
// ---------------------------------------------------------------------------

async fn exchange(st: &AppState, app: Option<&OAuthApp>, m: &mut Move, req: &CallbackIn) -> AppResult<()> {
    let cfg = &st.cfg.migrate;
    let app = app.ok_or_else(|| AppError::conflict("not_configured", "This source is not configured"))?;
    let redirect = redirect_uri(st);
    let form = [
        ("grant_type", "authorization_code"),
        ("code", req.code.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("client_id", app.client_id.as_str()),
        ("client_secret", app.client_secret.as_str()),
    ];
    let token_url = match m.source.as_str() {
        "zoho" => {
            // Zoho names the user's data centre; accept only its own servers.
            let chosen = ZOHO_DCS.iter().find(|d| d.0 == m.data.zoho_dc).unwrap_or(&ZOHO_DCS[0]);
            let server = req
                .accounts_server
                .as_deref()
                .and_then(|s| ZOHO_DCS.iter().find(|d| d.1 == s.trim_end_matches('/')))
                .unwrap_or(chosen);
            m.data.api_domain = Some(server.2.to_string());
            format!("{}/oauth/v2/token", cfg.url("zoho-accounts", server.1))
        }
        "qbo" => {
            m.data.realm_id = Some(
                req.realm_id
                    .clone()
                    .filter(|r| r.bytes().all(|b| b.is_ascii_digit()) && !r.is_empty())
                    .ok_or_else(|| AppError::field("realm_id", "required"))?,
            );
            cfg.url("qbo-token", "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer")
        }
        _ => cfg.url("xero-token", "https://identity.xero.com/connect/token"),
    };
    let res = st
        .outbound(Method::POST, &token_url)?
        .basic_auth(&app.client_id, Some(&app.client_secret))
        .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form.iter().map(|(k, v)| format!("{k}={}", url_encode(v))).collect::<Vec<_>>().join("&"))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| source_error("token exchange failed"))?;
    if !res.status().is_success() {
        return Err(source_error(&format!("token exchange returned {}", res.status())));
    }
    let v: Value = res.json().await.map_err(|_| source_error("invalid token response"))?;
    m.data.access_token = Some(v["access_token"].as_str().ok_or_else(|| source_error("no access token"))?.to_string());
    m.data.refresh_token = v["refresh_token"].as_str().map(str::to_string);
    if m.source == "zoho"
        && let Some(api) = v["api_domain"].as_str()
        && let Some(dc) = ZOHO_DCS.iter().find(|d| d.2 == api.trim_end_matches('/'))
    {
        m.data.api_domain = Some(dc.2.to_string());
    }
    if m.source == "xero" {
        let tenants =
            get_json(st, &cfg.url("xero-connections", "https://api.xero.com/connections"), &auth_headers(m)).await?;
        let tenant = tenants.as_array().and_then(|t| t.first()).ok_or_else(|| source_error("no Xero organisation"))?;
        m.data.tenant_id = tenant["tenantId"].as_str().map(str::to_string);
    }
    Ok(())
}

fn source_error(message: &str) -> AppError {
    AppError::new(StatusCode::BAD_GATEWAY, "source_error", message.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum NextPage {
    Last,
    Required,
    Probe,
}

fn next_page(more: Option<bool>, count: usize, page_size: usize) -> NextPage {
    match more {
        Some(true) => NextPage::Required,
        None if count >= page_size => NextPage::Probe,
        _ => NextPage::Last,
    }
}

/// Never return a partial list. A full final page may be the exact limit, so
/// allow one empty probe when the source has no explicit last-page marker.
async fn collect_pages<F>(limit: usize, mut fetch: impl FnMut(usize) -> F + Send) -> AppResult<Vec<Value>>
where
    F: Future<Output = AppResult<(Vec<Value>, NextPage)>> + Send,
{
    let mut out = Vec::new();
    let mut previous = NextPage::Probe;
    for page in 1..=limit + 1 {
        let (rows, more) = fetch(page).await?;
        if (page > limit && !rows.is_empty())
            || (page == limit && more == NextPage::Required)
            || (rows.is_empty() && (previous == NextPage::Required || more != NextPage::Last))
        {
            return Err(source_error("The source list is incomplete or exceeds the page limit. Nothing was imported."));
        }
        out.extend(rows);
        previous = more;
        if more == NextPage::Last {
            return Ok(out);
        }
    }
    Err(source_error("The source list has no last page. Nothing was imported."))
}

fn auth_headers(m: &Move) -> Vec<(&'static str, String)> {
    let token = m.data.access_token.clone().unwrap_or_default();
    let mut h = vec![("Accept", "application/json".to_string())];
    match m.source.as_str() {
        "zoho" => h.push(("Authorization", format!("Zoho-oauthtoken {token}"))),
        _ => h.push(("Authorization", format!("Bearer {token}"))),
    }
    if let Some(t) = &m.data.tenant_id {
        h.push(("Xero-tenant-id", t.clone()));
    }
    h
}

/// One GET with retries on rate limits (429, honouring Retry-After up to 30 s).
async fn get_json(st: &AppState, url: &str, headers: &[(&'static str, String)]) -> AppResult<Value> {
    for _ in 0..5 {
        let mut req = st.outbound(Method::GET, url)?.timeout(Duration::from_secs(60));
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        let res = req.send().await.map_err(|_| source_error("the other app did not answer"))?;
        if res.status() == StatusCode::TOO_MANY_REQUESTS {
            let wait = res.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).unwrap_or(5);
            tokio::time::sleep(Duration::from_secs(wait.min(30))).await;
            continue;
        }
        if !res.status().is_success() {
            return Err(source_error(&format!("the other app answered {}", res.status())));
        }
        return res.json().await.map_err(|_| source_error("the other app sent invalid JSON"));
    }
    Err(source_error("the other app kept rate-limiting the requests"))
}

fn dec(v: &Value) -> Decimal {
    match v {
        Value::Number(n) => n.to_string().parse().unwrap_or_default(),
        Value::String(s) => s.trim().replace(',', "").parse().unwrap_or_default(),
        _ => Decimal::ZERO,
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn opt_text(v: &Value) -> Option<String> {
    Some(text(v)).filter(|s| !s.is_empty())
}

/// Reads everything the move needs from the source.
async fn fetch(st: &AppState, m: &Move) -> AppResult<Bundle> {
    let cutover = v::parse_date(&m.data.cutover).ok_or_else(|| AppError::field("cutover", "invalid_date"))?;
    match m.source.as_str() {
        "zoho" => zoho(st, m, cutover).await,
        "qbo" => qbo(st, m, cutover).await,
        "xero" => xero(st, m, cutover).await,
        _ => Err(AppError::bad_request("Tally data is uploaded, not fetched")),
    }
}

// ---------------------------------------------------------------------------
// Zoho Books (API v3)
// ---------------------------------------------------------------------------

async fn zoho(st: &AppState, m: &Move, cutover: Date) -> AppResult<Bundle> {
    let cfg = &st.cfg.migrate;
    let api = format!("{}/books/v3", cfg.url("zoho-api", m.data.api_domain.as_deref().unwrap_or(ZOHO_DCS[0].2)));
    let h = auth_headers(m);
    let orgs = get_json(st, &format!("{api}/organizations"), &h).await?;
    let list = orgs["organizations"].as_array().cloned().unwrap_or_default();
    let org = list
        .iter()
        .find(|o| o["is_default_org"] == true)
        .or(list.first())
        .ok_or_else(|| source_error("no Zoho Books organisation"))?;
    let org_id = text(&org["organization_id"]);
    let mut b = Bundle { organisation: text(&org["name"]), ..Default::default() };
    let pages = async |path: &str, key: &str, extra: &str| -> AppResult<Vec<Value>> {
        collect_pages(200, async |page| {
            let v = get_json(st, &format!("{api}/{path}?organization_id={org_id}&page={page}&per_page=200{extra}"), &h)
                .await?;
            let rows = v[key].as_array().ok_or_else(|| source_error("Zoho returned an incomplete list"))?;
            let context = match &v["page_context"] {
                Value::Array(a) if a.len() == 1 => &a[0],
                Value::Array(a) if a.is_empty() => &Value::Null,
                o @ (Value::Object(_) | Value::Null) => o,
                _ => return Err(source_error("Zoho returned invalid pagination details")),
            };
            let more = match context.get("has_more_page") {
                Some(Value::Bool(more)) => Some(*more),
                None => None,
                _ => return Err(source_error("Zoho returned an invalid last-page marker")),
            };
            let size =
                context["per_page"].as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0).unwrap_or(200);
            Ok((rows.clone(), next_page(more, rows.len(), size)))
        })
        .await
    };
    for a in pages("chartofaccounts", "chartofaccounts", "").await? {
        let hint = text(&a["account_type"]);
        b.accounts.push(SrcAccount {
            id: text(&a["account_id"]),
            code: opt_text(&a["account_code"]),
            name: text(&a["account_name"]),
            kind: kind_from_hint(&hint),
            hint,
        });
    }
    match get_json(
        st,
        &format!("{api}/reports/trialbalance?organization_id={org_id}&to_date={cutover}&cash_based=false"),
        &h,
    )
    .await
    {
        Ok(tb) => b.balances = balances_in(&tb, "account_id", &["debit", "net_debit"], &["credit", "net_credit"]),
        Err(_) => b.problems.push("trial_balance_unavailable".into()),
    }
    for c in pages("contacts", "contacts", "").await? {
        let a = &c["billing_address"];
        let kind = text(&c["contact_type"]);
        b.contacts.push(SrcContact {
            id: text(&c["contact_id"]),
            name: opt_text(&c["company_name"]).unwrap_or_else(|| text(&c["contact_name"])),
            email: opt_text(&c["email"]),
            trn: opt_text(&c["tax_reg_no"]).or_else(|| opt_text(&c["trn"])),
            customer: kind == "customer",
            supplier: kind == "vendor",
            street: text(&a["address"]),
            city: text(&a["city"]),
            country: text(&a["country_code"]),
        });
    }
    for i in pages("items", "items", "").await? {
        b.items.push(SrcItem {
            id: text(&i["item_id"]),
            name: text(&i["name"]),
            sku: opt_text(&i["sku"]),
            description: opt_text(&i["description"]),
            price: dec(&i["rate"]),
            service: text(&i["product_type"]) != "goods",
        });
    }
    let until = format!("&date_end={cutover}");
    let lists = [
        ("invoices", "invoices", "invoice", "invoice_id", "invoice_number", "customer_id", "customer_name"),
        (
            "creditnotes",
            "creditnotes",
            "credit_note",
            "creditnote_id",
            "creditnote_number",
            "customer_id",
            "customer_name",
        ),
        ("bills", "bills", "bill", "bill_id", "bill_number", "vendor_id", "vendor_name"),
        (
            "vendorcredits",
            "vendor_credits",
            "vendor_credit",
            "vendor_credit_id",
            "vendor_credit_number",
            "vendor_id",
            "vendor_name",
        ),
    ];
    for (path, key, kind, id_key, number_key, contact_key, name_key) in lists {
        for d in pages(path, key, &until).await? {
            let status = text(&d["status"]).to_lowercase();
            let mut doc = SrcDoc {
                id: text(&d[id_key]),
                kind: kind.into(),
                number: text(&d[number_key]),
                date: text(&d["date"]),
                due_date: opt_text(&d["due_date"]),
                contact: text(&d[contact_key]),
                contact_name: text(&d[name_key]),
                currency: opt_text(&d["currency_code"]).unwrap_or_else(|| "AED".into()),
                rate: Some(dec(&d["exchange_rate"])).filter(|r| !r.is_zero()),
                total: dec(&d["total"]),
                tax: dec(&d["tax_total"]),
                balance: dec(&d["balance"]),
                status,
                ..Default::default()
            };
            if open_at(&m.source, &doc, cutover) {
                // Lines only for documents that come over live (the archive keeps the header).
                let detail = get_json(st, &format!("{api}/{path}/{}?organization_id={org_id}", doc.id), &h).await?;
                let one = detail
                    .as_object()
                    .and_then(|o| o.values().find(|x| x["line_items"].is_array()))
                    .cloned()
                    .unwrap_or_default();
                if doc.tax.is_zero() {
                    doc.tax = dec(&one["tax_total"]); // the list may leave it out
                }
                let stated = opt_text(&d["tax_total"]).or_else(|| opt_text(&one["tax_total"])).is_some();
                // A discount is an amount, or a share of what it is taken off ("10%").
                let off = |v: &Value, of: Decimal| match v.as_str().and_then(|s| s.trim().strip_suffix('%')) {
                    Some(p) => dec(&json!(p)).checked_mul(of).map_or(Decimal::ZERO, |x| x / Decimal::ONE_HUNDRED),
                    None => dec(v),
                };
                let mut lines = Vec::new();
                for l in one["line_items"].as_array().cloned().unwrap_or_default() {
                    let (rate, quantity) = (dec(&l["tax_percentage"]), dec(&l["quantity"]));
                    let full = quantity.checked_mul(dec(&l["rate"])).unwrap_or_default();
                    lines.push(SrcLine {
                        description: opt_text(&l["description"]).or_else(|| opt_text(&l["name"])).unwrap_or_default(),
                        quantity,
                        price: match &l["item_total"] {
                            Value::Null => full.saturating_sub(off(&l["discount"], full)),
                            net => dec(net),
                        },
                        tax: opt_text(&l["tax_name"]).unwrap_or_else(|| format!("{rate}%")),
                        rate,
                    });
                }
                let untaxed = || ("No VAT".to_string(), Decimal::ZERO);
                let whole = lines.iter().fold(Decimal::ZERO, |a, l| a.saturating_add(l.price));
                let discount = match text(&one["discount_type"]).as_str() {
                    "entity_level" => off(&one["discount"], whole),
                    _ => Decimal::ZERO, // in the lines
                };
                // After VAT, a discount lowers none of it.
                let before = one["is_discount_before_tax"] != false;
                let discounted = common_tax(&lines).filter(|_| before).unwrap_or_else(untaxed);
                let shipping = dec(&one["shipping_charge_tax_percentage"]);
                let shipped = opt_text(&one["shipping_charge_tax_name"]).unwrap_or_else(|| format!("{shipping}%"));
                for (name, price, (tax, rate)) in [
                    ("Discount", -discount, discounted),
                    ("Shipping", dec(&one["shipping_charge"]), (shipped, shipping)),
                    ("Adjustment", dec(&one["adjustment"]), untaxed()),
                ] {
                    if !price.is_zero() {
                        lines.push(SrcLine { description: name.into(), quantity: Decimal::ONE, price, tax, rate });
                    }
                }
                set_lines(&mut doc, lines, one["is_inclusive_tax"] == true, stated);
            }
            b.documents.push(doc);
        }
    }
    Ok(b)
}

/// The lines of `doc`, each given with its whole amount in `price`: before VAT, and at the price of one where that gives
/// the amount back (1,200 screws for 1,000 are one line of 1,000). The amounts of an `inclusive` document hold their VAT,
/// unless they add up to its net as they are: to its total less its VAT, or where the source does not state that (`stated`)
/// nearer to the total with the VAT of their rates than without.
fn set_lines(doc: &mut SrcDoc, lines: Vec<SrcLine>, inclusive: bool, stated: bool) {
    let hundred = Decimal::ONE_HUNDRED;
    let sum = lines.iter().fold(Decimal::ZERO, |a, l| a.saturating_add(l.price));
    let vat = |l: &SrcLine| l.price.checked_mul(l.rate).map_or(Decimal::ZERO, |x| x / hundred);
    let off = |sum: Decimal| sum.saturating_sub(doc.total).abs();
    let net = match stated {
        true => money(sum) == money(doc.total.saturating_sub(doc.tax)),
        false => off(lines.iter().fold(sum, |a, l| a.saturating_add(vat(l)))) <= off(sum),
    };
    let inclusive = inclusive && !net;
    let line = |mut l: SrcLine| {
        let net = l.price.checked_mul(hundred).and_then(|x| x.checked_div(hundred.saturating_add(l.rate)));
        let amount = net.filter(|_| inclusive).map_or(l.price, round2);
        let quantity = if l.quantity.is_zero() { Decimal::ONE } else { l.quantity };
        let one = amount.checked_div(quantity).unwrap_or_default().round_dp(4);
        let back = quantity.checked_mul(one).map(money) == Some(money(amount));
        (l.quantity, l.price) = if back { (quantity, one) } else { (Decimal::ONE, amount) };
        l
    };
    doc.lines = lines.into_iter().map(line).collect();
}

/// The label and rate of each of `amounts` in a document that states only its VAT: all bear 5%, or all but the one without
/// which 5% gives that VAT (a government fee, a rounding). When neither does, the document is not known by its lines.
fn by_vat(amounts: &[Decimal], vat: Decimal) -> Vec<(String, Decimal)> {
    let sum = amounts.iter().fold(Decimal::ZERO, |a, x| a.saturating_add(*x));
    let gives = |net: Decimal| round2(net.saturating_mul(Decimal::new(5, 2))) == vat;
    let mut free = amounts.iter().enumerate().filter(|(_, x)| gives(sum.saturating_sub(**x))).map(|(i, _)| i);
    let free = if gives(sum) { None } else { free.next().filter(|_| free.next().is_none()) };
    let taxed = |i: usize| !vat.is_zero() && Some(i) != free;
    let label = |i| if taxed(i) { ("VAT 5%".into(), Decimal::from(5)) } else { ("No VAT".into(), Decimal::ZERO) };
    (0..amounts.len()).map(label).collect()
}

/// The label and rate every one of `lines` has, which a discount on all of them takes; none when they differ.
fn common_tax(lines: &[SrcLine]) -> Option<(String, Decimal)> {
    let first = lines.first()?;
    lines.iter().all(|l| l.tax == first.tax && l.rate == first.rate).then(|| (first.tax.clone(), first.rate))
}

/// Rows of a trial balance report, wherever they sit in the JSON: objects with an account id and
/// debit/credit amounts.
fn balances_in(v: &Value, id_key: &str, debit: &[&str], credit: &[&str]) -> Vec<(String, Decimal)> {
    let mut out: BTreeMap<String, Decimal> = BTreeMap::new();
    fn walk(v: &Value, f: &mut dyn FnMut(&serde_json::Map<String, Value>)) {
        match v {
            Value::Object(o) => {
                f(o);
                o.values().for_each(|x| walk(x, f));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, f)),
            _ => {}
        }
    }
    walk(v, &mut |o| {
        let Some(id) = o.get(id_key).map(text).filter(|s| !s.is_empty()) else { return };
        let pick = |keys: &[&str]| keys.iter().find_map(|k| o.get(*k)).map(dec);
        let (Some(dr), Some(cr)) = (pick(debit), pick(credit)) else { return };
        *out.entry(id).or_default() += dr - cr;
    });
    out.into_iter().filter(|(_, x)| !x.is_zero()).collect()
}

/// The kind of a source's account: by its own class (Xero, QuickBooks) or type (Zoho), which `hint` starts with, and by the
/// words of the hint only where neither is known.
fn kind_from_hint(hint: &str) -> String {
    let h = hint.to_lowercase();
    match h.split(' ').next().unwrap_or_default() {
        "asset"
        | "other_asset"
        | "other_current_asset"
        | "non_current_asset"
        | "intangible_asset"
        | "right_to_use_asset"
        | "contract_asset"
        | "deferred_tax_asset"
        | "cash"
        | "bank"
        | "fixed_asset"
        | "stock"
        | "accounts_receivable"
        | "payment_clearing"
        | "prepaid_expense"
        | "input_tax" => return "asset".into(),
        "liability"
        | "other_liability"
        | "other_current_liability"
        | "long_term_liability"
        | "non_current_liability"
        | "contract_liability"
        | "refund_liability"
        | "deferred_tax_liability"
        | "credit_card"
        | "accounts_payable"
        | "output_tax"
        | "overseas_tax_payable" => return "liability".into(),
        "equity" => return "equity".into(),
        "revenue" | "income" | "other_income" => return "income".into(),
        "expense" | "other_expense" | "cost_of_goods_sold" => return "expense".into(),
        _ => {}
    }
    let has = |w: &[&str]| w.iter().any(|x| h.contains(x));
    if has(&["equity"]) {
        "equity"
    } else if has(&["liabil", "payable", "credit_card", "creditcard", "output", "currliab", "termliab"]) {
        "liability"
    } else if has(&["asset", "cash", "bank", "receivable", "stock", "input", "current", "fixed", "prepay"]) {
        "asset"
    } else if has(&["income", "revenue", "sales"]) {
        "income"
    } else {
        "expense"
    }
    .into()
}

/// What Xero settled on a document after the cut-over (payments, applied credit, allocations): its
/// amounts due are today's, so this is added back to get the balance as of the cut-over.
fn xero_settled_after(x: &Value, cutover: Date) -> Decimal {
    let mut sum = Decimal::ZERO;
    for (list, amount) in [
        ("Payments", "Amount"),
        ("CreditNotes", "AppliedAmount"),
        ("Prepayments", "AppliedAmount"),
        ("Overpayments", "AppliedAmount"),
        ("Allocations", "Amount"),
    ] {
        for p in x[list].as_array().into_iter().flatten() {
            if xero_date(&p["Date"]).or_else(|| xero_date(&p["DateString"])).is_some_and(|d| d > cutover) {
                sum += dec(&p[amount]);
            }
        }
    }
    sum
}

/// Xero dates: `/Date(1717200000000+0000)/` or an ISO date string.
fn xero_date(v: &Value) -> Option<Date> {
    let s = v.as_str()?;
    if let Some(rest) = s.strip_prefix("/Date(") {
        let ms: i64 = rest.split(['+', ')']).next()?.parse().ok()?;
        return OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).ok().map(|t| t.date());
    }
    v::parse_date(&s.chars().take(10).collect::<String>())
}

/// Open at the cut-over: posted by that day and still due.
fn open_at(source: &str, d: &SrcDoc, cutover: Date) -> bool {
    counted(source, d, cutover) && d.balance > Decimal::ZERO
}

fn counted(source: &str, d: &SrcDoc, cutover: Date) -> bool {
    let status = d.status.trim().to_ascii_lowercase();
    // SUBMITTED still awaits approval in Xero. Check at planning time too for
    // moves fetched before approval rules changed.
    let posted = match source {
        "xero" => matches!(status.as_str(), "authorised" | "paid"),
        _ => !matches!(status.as_str(), "void" | "voided" | "draft" | "deleted"),
    };
    posted && v::parse_date(&d.date).is_some_and(|x| x <= cutover)
}

// ---------------------------------------------------------------------------
// QuickBooks Online (API v3)
// ---------------------------------------------------------------------------

async fn qbo(st: &AppState, m: &Move, cutover: Date) -> AppResult<Bundle> {
    let cfg = &st.cfg.migrate;
    let host =
        if m.data.sandbox { "https://sandbox-quickbooks.api.intuit.com" } else { "https://quickbooks.api.intuit.com" };
    let realm = m.data.realm_id.clone().unwrap_or_default();
    let api = format!("{}/v3/company/{realm}", cfg.url("qbo-api", host));
    let h = auth_headers(m);
    let query = async |entity: &str, filter: &str| -> AppResult<Vec<Value>> {
        // Bounded like the other sources (200,000 rows of one kind).
        collect_pages(200, async |number| {
            let start = 1 + (number - 1) * 1000;
            let q = format!("SELECT * FROM {entity}{filter} STARTPOSITION {start} MAXRESULTS 1000");
            let v = get_json(st, &format!("{api}/query?query={}&minorversion=75", url_encode(&q)), &h).await?;
            let response =
                v["QueryResponse"].as_object().ok_or_else(|| source_error("QuickBooks returned an incomplete list"))?;
            let rows = match response.get(entity) {
                Some(Value::Array(rows)) => rows.clone(),
                None => Vec::new(), // An empty QueryResponse ends a query.
                _ => return Err(source_error("QuickBooks returned invalid query results")),
            };
            let more = next_page(None, rows.len(), 1000);
            Ok((rows, more))
        })
        .await
    };
    let info = get_json(st, &format!("{api}/companyinfo/{realm}?minorversion=75"), &h).await.unwrap_or_default();
    let mut b = Bundle { organisation: text(&info["CompanyInfo"]["CompanyName"]), ..Default::default() };
    for a in query("Account", "").await? {
        let hint = format!("{} {}", text(&a["Classification"]), text(&a["AccountType"]));
        b.accounts.push(SrcAccount {
            id: text(&a["Id"]),
            code: opt_text(&a["AcctNum"]),
            name: text(&a["Name"]),
            kind: kind_from_hint(&hint),
            hint,
        });
    }
    match get_json(st, &format!("{api}/reports/TrialBalance?end_date={cutover}&minorversion=75"), &h).await {
        Ok(tb) => {
            // Rows → ColData [{value: name, id}, {value: debit}, {value: credit}].
            let mut out = BTreeMap::new();
            fn rows(v: &Value, out: &mut BTreeMap<String, Decimal>) {
                if let Some(cols) = v["ColData"].as_array()
                    && let Some(id) = cols.first().and_then(|c| opt_text(&c["id"]))
                {
                    let dr = cols.get(1).map(|c| dec(&c["value"])).unwrap_or_default();
                    let cr = cols.get(2).map(|c| dec(&c["value"])).unwrap_or_default();
                    *out.entry(id).or_default() += dr - cr;
                }
                for r in v["Rows"]["Row"].as_array().into_iter().flatten() {
                    rows(r, out);
                }
            }
            rows(&tb, &mut out);
            b.balances = out.into_iter().filter(|(_, x): &(String, Decimal)| !x.is_zero()).collect();
        }
        Err(_) => b.problems.push("trial_balance_unavailable".into()),
    }
    for (entity, customer) in [("Customer", true), ("Vendor", false)] {
        for c in query(entity, "").await? {
            let a = &c["BillAddr"];
            b.contacts.push(SrcContact {
                id: format!("{}:{}", if customer { "c" } else { "v" }, text(&c["Id"])),
                name: opt_text(&c["CompanyName"]).unwrap_or_else(|| text(&c["DisplayName"])),
                email: opt_text(&c["PrimaryEmailAddr"]["Address"]),
                trn: opt_text(&c["PrimaryTaxIdentifier"]).or_else(|| opt_text(&c["TaxIdentifier"])),
                customer,
                supplier: !customer,
                street: text(&a["Line1"]),
                city: text(&a["City"]),
                country: text(&a["Country"]),
            });
        }
    }
    for i in query("Item", "").await? {
        b.items.push(SrcItem {
            id: text(&i["Id"]),
            name: text(&i["Name"]),
            sku: opt_text(&i["Sku"]),
            description: opt_text(&i["Description"]),
            price: dec(&i["UnitPrice"]),
            service: text(&i["Type"]) == "Service",
        });
    }
    // Balances are today's: add back what was settled after the cut-over (payments, applied credits).
    let mut after: HashMap<(String, String), Decimal> = HashMap::new();
    for entity in ["Payment", "BillPayment"] {
        for p in query(entity, &format!(" WHERE TxnDate > '{cutover}'")).await? {
            for l in p["Line"].as_array().into_iter().flatten() {
                for t in l["LinkedTxn"].as_array().into_iter().flatten() {
                    *after.entry((text(&t["TxnType"]), text(&t["TxnId"]))).or_default() += dec(&l["Amount"]);
                }
            }
        }
    }
    // The name and rate of each tax code; without them a document's VAT says which lines bear it (`by_vat`).
    let rates: HashMap<String, Decimal> =
        query("TaxRate", "").await.unwrap_or_default().iter().map(|r| (text(&r["Id"]), dec(&r["RateValue"]))).collect();
    let codes: HashMap<String, (String, Decimal)> = query("TaxCode", "")
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|c| {
            let parts = c["SalesTaxRateList"]["TaxRateDetail"].as_array()?;
            let rate = parts.iter().map(|p| rates.get(&text(&p["TaxRateRef"]["value"])).copied()).sum::<Option<_>>()?;
            Some((text(&c["Id"]), (text(&c["Name"]), rate)))
        })
        .collect();
    let until = format!(" WHERE TxnDate <= '{cutover}'");
    for (entity, kind, contact, prefix, balance_key) in [
        ("Invoice", "invoice", "CustomerRef", "c", "Balance"),
        ("CreditMemo", "credit_note", "CustomerRef", "c", "RemainingCredit"),
        ("Bill", "bill", "VendorRef", "v", "Balance"),
        ("VendorCredit", "vendor_credit", "VendorRef", "v", "Balance"),
    ] {
        for d in query(entity, &until).await? {
            let total = dec(&d["TotalAmt"]);
            let tax = dec(&d["TxnTaxDetail"]["TotalTax"]);
            let mut doc = SrcDoc {
                id: text(&d["Id"]),
                kind: kind.into(),
                number: opt_text(&d["DocNumber"]).unwrap_or_else(|| text(&d["Id"])),
                date: text(&d["TxnDate"]),
                due_date: opt_text(&d["DueDate"]),
                contact: format!("{prefix}:{}", text(&d[contact]["value"])),
                contact_name: text(&d[contact]["name"]),
                currency: opt_text(&d["CurrencyRef"]["value"]).unwrap_or_else(|| "AED".into()),
                rate: Some(dec(&d["ExchangeRate"])).filter(|r| !r.is_zero()),
                total,
                tax,
                balance: dec(&d[balance_key])
                    + after.get(&(entity.to_string(), text(&d["Id"]))).copied().unwrap_or_default(),
                status: if d["Balance"] == json!(0) { "paid".into() } else { "open".into() },
                ..Default::default()
            };
            let (mut lines, mut known, mut discounts) = (Vec::new(), true, Vec::new());
            for l in d["Line"].as_array().cloned().unwrap_or_default() {
                let detail = l.as_object().and_then(|o| {
                    o.iter().find(|(k, _)| k.ends_with("LineDetail") && k.as_str() != "SubTotalLineDetail")
                });
                let Some((kind, detail)) = detail else { continue };
                let code = text(&detail["TaxCodeRef"]["value"]);
                let discount = kind == "DiscountLineDetail";
                let amount = dec(&l["Amount"]);
                let named = match codes.get(&code) {
                    None if code == "NON" || amount.is_zero() => Some(("No VAT".into(), Decimal::ZERO)),
                    named => named.cloned(),
                };
                if discount && named.is_none() {
                    discounts.push(lines.len());
                } else {
                    known &= named.is_some();
                }
                let (tax, rate) = named.unwrap_or_default();
                let name = if discount { "Discount".into() } else { text(&detail["ItemRef"]["name"]) };
                lines.push(SrcLine {
                    description: opt_text(&l["Description"]).unwrap_or(name),
                    quantity: dec(&detail["Qty"]),
                    price: if discount { -amount } else { amount },
                    tax,
                    rate,
                });
            }
            // A discount without a code of its own is on all the lines.
            if known && !discounts.is_empty() {
                let sold: Vec<SrcLine> =
                    lines.iter().enumerate().filter(|(i, _)| !discounts.contains(i)).map(|(_, l)| l.clone()).collect();
                match common_tax(&sold) {
                    Some(of) => discounts.iter().for_each(|i| (lines[*i].tax, lines[*i].rate) = of.clone()),
                    None => known = false,
                }
            }
            if !known {
                let amounts: Vec<Decimal> = lines.iter().map(|l| l.price).collect();
                for (l, of) in lines.iter_mut().zip(by_vat(&amounts, tax)) {
                    (l.tax, l.rate) = of;
                }
            }
            let stated = opt_text(&d["TxnTaxDetail"]["TotalTax"]).is_some();
            set_lines(&mut doc, lines, text(&d["GlobalTaxCalculation"]) == "TaxInclusive", stated);
            b.documents.push(doc);
        }
    }
    Ok(b)
}

// ---------------------------------------------------------------------------
// Xero (Accounting API 2.0)
// ---------------------------------------------------------------------------

async fn xero(st: &AppState, m: &Move, cutover: Date) -> AppResult<Bundle> {
    let cfg = &st.cfg.migrate;
    let api = cfg.url("xero-api", "https://api.xero.com/api.xro/2.0");
    let h = auth_headers(m);
    let paged = async |path: &str, key: &str, filter: &str| -> AppResult<Vec<Value>> {
        collect_pages(500, async |page| {
            let v = get_json(st, &format!("{api}/{path}?page={page}{filter}"), &h).await?;
            let rows = v[key].as_array().ok_or_else(|| source_error("Xero returned an incomplete list"))?;
            let count = v["pagination"]["pageCount"].as_u64().or_else(|| v["Pagination"]["pageCount"].as_u64());
            let more = next_page(count.map(|last| (page as u64) < last), rows.len(), 100);
            Ok((rows.clone(), more))
        })
        .await
    };
    let org = get_json(st, &format!("{api}/Organisation"), &h).await.unwrap_or_default();
    let mut b = Bundle { organisation: text(&org["Organisations"][0]["Name"]), ..Default::default() };
    let accounts = get_json(st, &format!("{api}/Accounts"), &h).await?;
    for a in accounts["Accounts"].as_array().cloned().unwrap_or_default() {
        let hint = format!("{} {} {}", text(&a["Class"]), text(&a["Type"]), text(&a["SystemAccount"]));
        b.accounts.push(SrcAccount {
            id: text(&a["AccountID"]),
            code: opt_text(&a["Code"]),
            name: text(&a["Name"]),
            kind: kind_from_hint(&hint),
            hint,
        });
    }
    match get_json(st, &format!("{api}/Reports/TrialBalance?date={cutover}"), &h).await {
        Ok(tb) => {
            // Rows of cells: [name (Attributes: account id), Debit, Credit, YTD Debit, YTD Credit].
            let mut out = BTreeMap::new();
            fn rows(v: &Value, out: &mut BTreeMap<String, Decimal>) {
                if let Some(cells) = v["Cells"].as_array()
                    && let Some(id) = cells.first().and_then(|c| {
                        c["Attributes"].as_array()?.iter().find(|a| a["Id"] == "account").map(|a| text(&a["Value"]))
                    })
                {
                    let at = |i: usize| cells.get(i).map(|c| dec(&c["Value"])).unwrap_or_default();
                    let (dr, cr) = if cells.len() >= 5 { (at(3), at(4)) } else { (at(1), at(2)) };
                    *out.entry(id).or_default() += dr - cr;
                }
                for r in v["Rows"].as_array().into_iter().flatten() {
                    rows(r, out);
                }
            }
            for r in tb["Reports"].as_array().into_iter().flatten() {
                rows(r, &mut out);
            }
            b.balances = out.into_iter().filter(|(_, x): &(String, Decimal)| !x.is_zero()).collect();
        }
        Err(_) => b.problems.push("trial_balance_unavailable".into()),
    }
    for c in paged("Contacts", "Contacts", "").await? {
        let a = c["Addresses"]
            .as_array()
            .and_then(|l| l.iter().find(|x| !text(&x["AddressLine1"]).is_empty()))
            .cloned()
            .unwrap_or_default();
        b.contacts.push(SrcContact {
            id: text(&c["ContactID"]),
            name: text(&c["Name"]),
            email: opt_text(&c["EmailAddress"]),
            trn: opt_text(&c["TaxNumber"]),
            customer: c["IsCustomer"] == true,
            supplier: c["IsSupplier"] == true,
            street: text(&a["AddressLine1"]),
            city: text(&a["City"]),
            country: text(&a["Country"]),
        });
    }
    let items = get_json(st, &format!("{api}/Items"), &h).await?;
    for i in items["Items"].as_array().cloned().unwrap_or_default() {
        b.items.push(SrcItem {
            id: text(&i["ItemID"]),
            name: opt_text(&i["Name"]).unwrap_or_else(|| text(&i["Code"])),
            sku: opt_text(&i["Code"]),
            description: opt_text(&i["Description"]),
            price: dec(&i["SalesDetails"]["UnitPrice"]),
            service: i["IsTrackedAsInventory"] != true,
        });
    }
    let (y, mo, d) = (cutover.year(), u8::from(cutover.month()), cutover.day());
    let filter = format!("&where={}", url_encode(&format!("Date <= DateTime({y},{mo},{d})")));
    for (path, key, number_key, balance_key) in [
        ("Invoices", "Invoices", "InvoiceNumber", "AmountDue"),
        ("CreditNotes", "CreditNotes", "CreditNoteNumber", "RemainingCredit"),
    ] {
        for x in paged(path, key, &filter).await? {
            let kind = match text(&x["Type"]).as_str() {
                "ACCREC" => "invoice",
                "ACCPAY" => "bill",
                "ACCRECCREDIT" => "credit_note",
                _ => "vendor_credit",
            };
            let inclusive = text(&x["LineAmountTypes"]) == "Inclusive";
            let mut doc = SrcDoc {
                id: text(&x[if path == "Invoices" { "InvoiceID" } else { "CreditNoteID" }]),
                kind: kind.into(),
                number: opt_text(&x[number_key]).unwrap_or_else(|| opt_text(&x["Reference"]).unwrap_or_default()),
                date: text(&x["DateString"]).chars().take(10).collect(),
                due_date: xero_date(&x["DueDateString"]).or_else(|| xero_date(&x["DueDate"])).map(|d| d.to_string()),
                contact: text(&x["Contact"]["ContactID"]),
                contact_name: text(&x["Contact"]["Name"]),
                currency: opt_text(&x["CurrencyCode"]).unwrap_or_else(|| "AED".into()),
                rate: Some(dec(&x["CurrencyRate"]))
                    .filter(|r| !r.is_zero() && *r != Decimal::ONE)
                    .map(|r| (Decimal::ONE / r).round_dp(6)),
                total: dec(&x["Total"]),
                tax: dec(&x["TotalTax"]),
                balance: dec(&x[balance_key]) + xero_settled_after(&x, cutover),
                status: text(&x["Status"]),
                ..Default::default()
            };
            let mut lines = Vec::new();
            for l in x["LineItems"].as_array().cloned().unwrap_or_default() {
                let amount = dec(&l["LineAmount"]);
                let tax = dec(&l["TaxAmount"]);
                let net = if inclusive { amount - tax } else { amount };
                let rate = if net.is_zero() { Decimal::ZERO } else { (tax * Decimal::from(100) / net).round_dp(0) };
                lines.push(SrcLine {
                    description: text(&l["Description"]),
                    quantity: dec(&l["Quantity"]),
                    price: net,
                    tax: opt_text(&l["TaxType"]).unwrap_or_else(|| format!("{rate}%")),
                    rate,
                });
            }
            set_lines(&mut doc, lines, false, true);
            b.documents.push(doc);
        }
    }
    Ok(b)
}

// ---------------------------------------------------------------------------
// Tally (TallyPrime XML export)
// ---------------------------------------------------------------------------

pub mod tally {
    use super::*;

    /// Tally's primary groups: name → (kind, hint).
    fn primary(group: &str) -> Option<(&'static str, &'static str)> {
        Some(match group.to_lowercase().as_str() {
            "sundry debtors" => ("asset", "receivable"),
            "sundry creditors" => ("liability", "payable"),
            "bank accounts" | "bank od a/c" => ("asset", "bank"),
            "cash-in-hand" => ("asset", "cash"),
            "current assets" | "deposits (asset)" | "loans & advances (asset)" | "misc. expenses (asset)" => {
                ("asset", "current asset")
            }
            "stock-in-hand" => ("asset", "stock"),
            "fixed assets" | "investments" => ("asset", "fixed asset"),
            "duties & taxes" => ("liability", "vat tax"),
            "current liabilities"
            | "provisions"
            | "loans (liability)"
            | "secured loans"
            | "unsecured loans"
            | "suspense a/c" => ("liability", "current liability"),
            "capital account" => ("equity", "capital"),
            "reserves & surplus" => ("equity", "retained"),
            "sales accounts" => ("income", "sales"),
            "direct incomes" | "indirect incomes" => ("income", "other income"),
            "purchase accounts" | "direct expenses" => ("expense", "cost of sales"),
            "indirect expenses" => ("expense", "expense"),
            _ => return None,
        })
    }

    /// Tally writes control characters as numeric entities that XML 1.0 forbids.
    fn clean(xml: &str) -> String {
        let mut out = String::with_capacity(xml.len());
        let mut rest = xml;
        while let Some(i) = rest.find("&#") {
            out.push_str(&rest[..i]);
            let tail = &rest[i..];
            let end = tail.find(';').filter(|e| *e < 10);
            let code = end.and_then(|e| tail[2..e].parse::<u32>().ok());
            match (end, code) {
                (Some(e), Some(c)) if c < 32 && ![9, 10, 13].contains(&c) => rest = &tail[e + 1..],
                _ => {
                    out.push_str("&#");
                    rest = &tail[2..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    fn num(s: &str) -> Decimal {
        // "1500.00", "-1500.00", "100.00/Nos", "2 Nos"; beyond 10^13 (no real ledger) it reads as 0, so the sums
        // below cannot overflow.
        let s = v::latin_digits(s);
        let s: String = s.trim().chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-').collect();
        s.parse().ok().filter(|d: &Decimal| d.abs() <= Decimal::from(10_000_000_000_000_i64)).unwrap_or_default()
    }

    /// The due date a bill reference's credit period gives: a number of days (or weeks, months, years) from `day`, or a date
    /// of its own ("30 Days", "2 Months", "31-Jan-2026"). Only one a purchase takes: up to five years later.
    pub(super) fn credit_due(day: Date, period: &str) -> Option<Date> {
        due_on(day, period).filter(|due| (0..=366 * 5).contains(&(*due - day).whole_days()))
    }

    fn due_on(day: Date, period: &str) -> Option<Date> {
        let period = v::latin_digits(period).trim().to_lowercase();
        if let Some(date) = v::parse_date(&period) {
            return Some(date);
        }
        if let [d, m, y] = period.split(['-', ' ']).filter(|x| !x.is_empty()).collect::<Vec<_>>()[..]
            && let (Ok(d), Ok(y)) = (d.parse::<u8>(), y.parse::<i32>())
        {
            const MONTHS: [&str; 12] =
                ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
            let month = MONTHS.iter().position(|x| m.starts_with(x))? as u8 + 1;
            let year = if y < 100 { 2000 + y } else { y };
            return Date::from_calendar_date(year, time::Month::try_from(month).ok()?, d).ok();
        }
        let digits = period.bytes().take_while(u8::is_ascii_digit).count();
        // Below the last year a date can have, also in months.
        let n: i32 = period[..digits].parse().ok().filter(|n| *n <= 3650 && day.year() < 9000)?;
        match period[digits..].trim().chars().next() {
            None | Some('d') => day.checked_add(time::Duration::days(n.into())),
            Some('w') => day.checked_add(time::Duration::weeks(n.into())),
            Some('m') => Some(crate::expenses::add_months(day, n)),
            Some('y') => Some(crate::expenses::add_months(day, 12 * n.min(10))),
            _ => None,
        }
    }

    fn child<'a>(n: roxmltree::Node<'a, 'a>, tag: &str) -> String {
        n.children().find(|c| c.has_tag_name(tag)).and_then(|c| c.text()).unwrap_or_default().trim().to_string()
    }

    fn name_of(n: roxmltree::Node) -> String {
        n.attribute("NAME").map(str::to_string).filter(|s| !s.is_empty()).unwrap_or_else(|| child(n, "NAME"))
    }

    fn entries<'a>(v: roxmltree::Node<'a, 'a>, tags: &[&str]) -> Vec<roxmltree::Node<'a, 'a>> {
        v.children().filter(|c| tags.iter().any(|t| c.has_tag_name(*t))).collect()
    }

    /// The data a TallyPrime XML export holds; `None` when it is not one.
    pub fn parse(xml: &str, cutover: Date) -> Option<Bundle> {
        let xml = clean(xml);
        let doc = crate::validate::xml(&xml).ok()?;
        let mut b = Bundle { organisation: "Tally".into(), ..Default::default() };
        let all: Vec<roxmltree::Node> = doc.descendants().collect();
        // Groups: walk each group up to a primary one.
        let parents: HashMap<String, String> = all
            .iter()
            .filter(|n| n.has_tag_name("GROUP"))
            .map(|g| (name_of(*g).to_lowercase(), child(*g, "PARENT")))
            .collect();
        let resolve = |group: &str| -> Option<(&'static str, &'static str)> {
            let mut g = group.to_string();
            for _ in 0..20 {
                if let Some(p) = primary(&g) {
                    return Some(p);
                }
                g = parents.get(&g.to_lowercase())?.clone();
            }
            None
        };
        // Ledgers: parties become contacts (rolled into receivables/payables), the rest accounts.
        let mut ledger_kind: HashMap<String, (&str, &str)> = HashMap::new();
        // A party's default credit period, for the references without one of their own.
        let mut terms: HashMap<String, String> = HashMap::new();
        let mut balance: BTreeMap<String, Decimal> = BTreeMap::new();
        for l in all.iter().filter(|n| n.has_tag_name("LEDGER")) {
            let name = name_of(*l);
            let (kind, hint) = resolve(&child(*l, "PARENT")).unwrap_or(("expense", "expense"));
            ledger_kind.insert(name.clone(), (kind, hint));
            // Tally signs debits negative.
            *balance.entry(name.clone()).or_default() -= num(&child(*l, "OPENINGBALANCE"));
            if hint == "receivable" || hint == "payable" {
                terms.insert(name.clone(), child(*l, "BILLCREDITPERIOD"));
                let address = l
                    .descendants()
                    .filter(|n| n.has_tag_name("ADDRESS"))
                    .filter_map(|n| n.text())
                    .collect::<Vec<_>>()
                    .join(", ");
                let trn = ["VATTINNUMBER", "TRN", "PARTYGSTIN", "TAXREGISTRATIONNUMBER"]
                    .iter()
                    .map(|t| child(*l, t))
                    .find(|t| !t.is_empty());
                b.contacts.push(SrcContact {
                    id: name.clone(),
                    name: name.clone(),
                    email: Some(child(*l, "EMAIL")).filter(|s| !s.is_empty()),
                    trn,
                    customer: hint == "receivable",
                    supplier: hint == "payable",
                    street: address,
                    city: String::new(),
                    country: child(*l, "COUNTRYNAME"),
                });
            } else {
                b.accounts.push(SrcAccount {
                    id: name.clone(),
                    code: None,
                    name: name.clone(),
                    kind: kind.into(),
                    hint: hint.into(),
                });
            }
        }
        for (id, name, kind, hint) in [
            ("tally:debtors", "Sundry Debtors", "asset", "receivable"),
            ("tally:creditors", "Sundry Creditors", "liability", "payable"),
        ] {
            b.accounts.push(SrcAccount {
                id: id.into(),
                code: None,
                name: name.into(),
                kind: kind.into(),
                hint: hint.into(),
            });
        }
        for i in all.iter().filter(|n| n.has_tag_name("STOCKITEM")) {
            let name = name_of(*i);
            b.items.push(SrcItem {
                id: name.clone(),
                name,
                sku: None,
                description: None,
                price: num(&child(*i, "OPENINGRATE")),
                service: false,
            });
        }
        // Vouchers: balances to the cut-over, documents, and settlements against bill references as Tally signs them
        // (debits negative): a bounced receipt's entry takes back what the receipt settled.
        let mut settled: HashMap<(String, String), Decimal> = HashMap::new();
        let mut docs = Vec::new();
        for vch in all.iter().filter(|n| n.has_tag_name("VOUCHER")) {
            if ["ISCANCELLED", "ISOPTIONAL"].iter().any(|tag| child(*vch, tag).eq_ignore_ascii_case("yes")) {
                continue;
            }
            let raw_date = child(*vch, "DATE");
            let date = if raw_date.len() == 8 && raw_date.bytes().all(|b| b.is_ascii_digit()) {
                format!("{}-{}-{}", &raw_date[..4], &raw_date[4..6], &raw_date[6..])
            } else {
                raw_date
            };
            let Some(day) = v::parse_date(&date) else { continue };
            let vtype = vch
                .attribute("VCHTYPE")
                .map(str::to_string)
                .unwrap_or_else(|| child(*vch, "VOUCHERTYPENAME"))
                .to_lowercase();
            let lines = entries(*vch, &["ALLLEDGERENTRIES.LIST", "LEDGERENTRIES.LIST"]);
            if day <= cutover {
                for e in &lines {
                    *balance.entry(child(*e, "LEDGERNAME")).or_default() -= num(&child(*e, "AMOUNT"));
                }
            }
            let party = child(*vch, "PARTYLEDGERNAME");
            for e in &lines {
                for a in entries(*e, &["BILLALLOCATIONS.LIST"]) {
                    if child(a, "BILLTYPE").eq_ignore_ascii_case("agst ref") && day <= cutover {
                        *settled.entry((child(*e, "LEDGERNAME"), child(a, "NAME"))).or_default() +=
                            num(&child(a, "AMOUNT"));
                    }
                }
            }
            let kind = if vtype.contains("credit note") {
                "credit_note"
            } else if vtype.contains("debit note") {
                "vendor_credit"
            } else if vtype.contains("sales") {
                "invoice"
            } else if vtype.contains("purchase") {
                "bill"
            } else {
                continue;
            };
            let is_tax =
                |e: &roxmltree::Node| ledger_kind.get(&child(*e, "LEDGERNAME")).is_some_and(|k| k.1 == "vat tax");
            let party_entries = lines.iter().filter(|e| child(**e, "LEDGERNAME") == party);
            let signed: Decimal = party_entries.clone().map(|e| num(&child(*e, "AMOUNT"))).sum();
            let total = signed.abs();
            // What the party owes for, positive: the entries against its own. A discount or a rounding down is negative.
            let own = |n: roxmltree::Node| {
                let amount = num(&child(n, "AMOUNT"));
                if signed.is_sign_negative() { amount } else { -amount }
            };
            let tax: Decimal = lines.iter().filter(|e| is_tax(e)).map(|e| own(*e)).sum();
            let references: Vec<_> = party_entries
                .flat_map(|e| entries(*e, &["BILLALLOCATIONS.LIST"]))
                .filter(|a| child(*a, "BILLTYPE").eq_ignore_ascii_case("new ref"))
                .map(|a| {
                    let own = Some(child(a, "BILLCREDITPERIOD")).filter(|p| !p.is_empty());
                    let due = own.as_ref().or(terms.get(&party)).and_then(|p| credit_due(day, p));
                    (child(a, "NAME"), child(a, "AMOUNT"), due)
                })
                .collect();
            let due = terms.get(&party).and_then(|p| credit_due(day, p));
            let mut doc = SrcDoc {
                id: format!("{}:{}", vtype, child(*vch, "VOUCHERNUMBER")),
                kind: kind.into(),
                number: child(*vch, "VOUCHERNUMBER"),
                date,
                due_date: due.map(|due| due.to_string()),
                contact: party.clone(),
                contact_name: party.clone(),
                currency: "AED".into(),
                total,
                tax,
                status: "posted".into(),
                ..Default::default()
            };
            let line = |description: String, quantity: Decimal, price: Decimal| SrcLine {
                description,
                quantity,
                price,
                ..Default::default()
            };
            let mut sold: Vec<SrcLine> = entries(*vch, &["ALLINVENTORYENTRIES.LIST", "INVENTORYENTRIES.LIST"])
                .into_iter()
                .map(|s| line(child(s, "STOCKITEMNAME"), num(&child(s, "ACTUALQTY")).abs(), own(s)))
                .collect();
            let others = lines.iter().filter(|e| child(**e, "LEDGERNAME") != party && !is_tax(e));
            let mut others: Vec<SrcLine> =
                others.map(|e| line(child(*e, "LEDGERNAME"), Decimal::ONE, own(*e))).collect();
            others.retain(|l| !l.price.is_zero());
            // With goods, the voucher can name the account they are sold on as well: their amount once more.
            if !sold.is_empty() && sold.iter().chain(&others).map(|l| l.price).sum::<Decimal>() + tax != total {
                let goods = |l: &SrcLine| {
                    ledger_kind.get(&l.description).is_some_and(|k| ["sales", "cost of sales"].contains(&k.1))
                };
                others.retain(|l| !goods(l));
            }
            sold.extend(others);
            let amounts: Vec<Decimal> = sold.iter().map(|l| l.price).collect();
            for (l, of) in sold.iter_mut().zip(by_vat(&amounts, tax)) {
                (l.tax, l.rate) = of;
            }
            set_lines(&mut doc, sold, false, true);
            docs.push((doc, references, signed));
        }
        let billwise = docs.iter().any(|(_, r, _)| !r.is_empty());
        if !billwise && !docs.is_empty() {
            b.problems.push("tally_no_billwise".into());
        }
        for (mut doc, references, signed) in docs {
            // A voucher can split its amount across several payment commitments. An
            // excess on one reference cannot settle a different one. Consume each
            // settlement only once, even when a reference occurs on several lines.
            if v::parse_date(&doc.date).is_some_and(|date| date <= cutover) {
                let single = references.len() == 1;
                let mut open_until: Option<Date> = None;
                for (reference, raw, due) in references {
                    // Older exports can omit the amount for a single reference.
                    let own = if single && raw.is_empty() { signed } else { num(&raw) };
                    let amount = own.abs();
                    // A debit is settled by what was credited against it, net of what was debited again.
                    let sign = if own.is_sign_negative() { Decimal::ONE } else { Decimal::NEGATIVE_ONE };
                    let paid = settled.entry((doc.contact.clone(), reference)).or_default();
                    let used = amount.min((*paid * sign).max(Decimal::ZERO));
                    *paid -= used * sign;
                    doc.balance += amount - used;
                    // One due date for the document: the first of what is still open.
                    if amount > used {
                        open_until = [open_until, due].into_iter().flatten().min();
                    }
                }
                doc.due_date = open_until.map(|due| due.to_string()).or(doc.due_date);
                doc.balance = doc.balance.min(doc.total);
            }
            b.documents.push(doc);
        }
        // Parties roll into the receivables and payables control accounts.
        let mut out: BTreeMap<String, Decimal> = BTreeMap::new();
        for (name, amount) in balance {
            let id = match ledger_kind.get(&name).map(|k| k.1) {
                Some("receivable") => "tally:debtors".to_string(),
                Some("payable") => "tally:creditors".to_string(),
                Some(_) => name,
                None => continue,
            };
            *out.entry(id).or_default() += amount;
        }
        b.balances = out.into_iter().filter(|(_, x)| !x.is_zero()).collect();
        Some(b)
    }
}

// ---------------------------------------------------------------------------
// Plan (dry run) and apply
// ---------------------------------------------------------------------------

/// What the import writes, computed first so a dry run shows exactly the same thing.
struct Plan {
    report: Value,
    blocking: Vec<String>,
    new_accounts: Vec<CustomAccount>,
    journals: Vec<(Uuid, JournalData)>,
    customers: Vec<(Uuid, CustomerData)>,
    index: io::CustomerIndex,
    items: Vec<(Uuid, ItemData)>,
    invoices: Vec<(Uuid, String, String, InvoiceDoc)>,
    expenses: Vec<(Uuid, Date, ExpenseData)>,
    archive: Vec<(Uuid, String, Option<String>, Date, Value)>,
    records: Vec<(String, String, String)>,
    cutover: Date,
}

/// The account the source itself keeps what customers owe, or suppliers are owed, on: later receipts and payments of the
/// open documents clear ours. Known by its type or system name only, never by the name someone gave it.
fn control(a: &SrcAccount) -> Option<&'static str> {
    let hint = a.hint.to_lowercase();
    if hint.ends_with("receivable") || hint.ends_with("debtors") {
        Some(acct::RECEIVABLES)
    } else if hint.ends_with("payable") && !hint.contains("tax") || hint.ends_with("creditors") {
        Some(acct::PAYABLES)
    } else {
        None
    }
}

/// A suggested account for a source account: one of ours, or "new" to keep it as its own account.
fn suggest(a: &SrcAccount) -> &'static str {
    if let Some(control) = control(a) {
        return control;
    }
    let n = format!("{} {}", a.hint, a.name).to_lowercase();
    let has = |w: &[&str]| w.iter().any(|x| n.contains(x));
    let word = |w: &[&str]| n.split(|c: char| !c.is_alphanumeric()).any(|x| w.contains(&x));
    // VAT before the words it shares with other accounts, in both kinds: Tally keeps input and output VAT in one group.
    if word(&["vat", "gst", "tax", "taxes"]) && !has(&["corporate tax", "income tax", "excise", "withholding"]) {
        let input = has(&["input", "recoverable", "receivable", "refundable"]);
        match a.kind.as_str() {
            "asset" | "liability" if input => return acct::VAT_INPUT,
            "asset" if word(&["vat", "gst"]) => return acct::VAT_INPUT,
            "liability" => return acct::VAT_OUTPUT,
            _ => {}
        }
    }
    match a.kind.as_str() {
        "asset" => {
            if has(&["retention"]) {
                acct::RETENTION_RECEIVABLE
            } else if has(&["accounts receivable", "trade receivable", "trade debtor", "sundry debtor"]) {
                acct::RECEIVABLES
            } else if has(&["bank"]) {
                acct::BANK
            } else if has(&["cash", "petty"]) {
                acct::CASH
            } else if has(&["inventory", "stock"]) {
                acct::INVENTORY
            } else if has(&["prepaid", "prepayment"]) {
                acct::PREPAID
            } else if has(&["accumulated dep", "accum"]) {
                acct::ACCUMULATED_DEPRECIATION
            } else if has(&["fixed", "equipment", "furniture", "vehicle", "computer", "property"]) {
                acct::FIXED_ASSETS
            } else {
                "new"
            }
        }
        "liability" => {
            // Before the payables: what is owed for them is payroll's, whatever the old app called it.
            if has(&["gratuity", "end of service", "end-of-service"]) {
                acct::GRATUITY_PROVISION
            } else if has(&[" leave", "leave salary"]) {
                acct::LEAVE_PROVISION
            } else if has(&["air ticket", "airticket", "air fare", "airfare", "air passage"]) {
                acct::TICKET_PROVISION
            } else if has(&["retention"]) {
                acct::RETENTION_PAYABLE
            } else if has(&["accounts payable", "trade payable", "trade creditor", "sundry creditor"]) {
                acct::PAYABLES
            } else if has(&["corporate tax", "income tax"]) {
                acct::CORPORATE_TAX_PAYABLE
            } else if has(&["salar", "wage", "payroll"]) {
                acct::SALARIES_PAYABLE
            } else if has(&["deferred", "unearned", "advance"]) {
                acct::DEFERRED_REVENUE
            } else if has(&["accrued", "accrual"]) {
                acct::ACCRUED_EXPENSES
            } else {
                "new"
            }
        }
        "equity" => {
            if has(&["capital", "share"]) && !has(&["working"]) {
                acct::SHARE_CAPITAL
            } else if has(&["drawing", "dividend"]) {
                acct::OWNER_DRAWINGS
            } else {
                acct::RETAINED_EARNINGS
            }
        }
        "income" => {
            if has(&["other", "interest", "gain", "discount received"]) {
                acct::OTHER_INCOME
            } else {
                acct::SALES
            }
        }
        _ => {
            if has(&["cost of", "cogs", "purchase", "direct"]) {
                acct::COST_OF_SALES
            } else if has(&["rent"]) {
                acct::RENT
            } else if has(&["utilit", "electric", "water", "dewa"]) {
                acct::UTILITIES
            } else if has(&["gratuity"]) {
                acct::GRATUITY
            } else if has(&["salar", "wage", "payroll", "staff"]) {
                acct::SALARIES
            } else if has(&["travel", "flight", "hotel"]) {
                acct::TRAVEL
            } else if has(&["entertain", "meal"]) {
                acct::ENTERTAINMENT
            } else if has(&["vehicle", "fuel", "car "]) {
                acct::VEHICLES
            } else if has(&["professional", "legal", "audit", "consult", "accountan"]) {
                acct::PROFESSIONAL_FEES
            } else if has(&["software", "subscription", "saas"]) {
                acct::SOFTWARE
            } else if has(&["marketing", "advertis"]) {
                acct::MARKETING
            } else if has(&["office", "stationery", "supplies"]) {
                acct::OFFICE
            } else if has(&["bank charge", "bank fee", "merchant"]) {
                acct::BANK_CHARGES
            } else if has(&["depreciation"]) {
                acct::DEPRECIATION
            } else if has(&["exchange", "forex", "fx ", "currency", "revaluation"]) {
                acct::FX_DIFFERENCES
            } else if has(&["corporate tax", "income tax"]) {
                acct::CORPORATE_TAX
            } else {
                "new"
            }
        }
    }
}

fn account_type(kind: &str) -> AccountType {
    match kind {
        "asset" => AccountType::Asset,
        "liability" => AccountType::Liability,
        "equity" => AccountType::Equity,
        "income" => AccountType::Income,
        _ => AccountType::Expense,
    }
}

/// The next free code in the range of an account type.
fn next_code(kind: AccountType, used: &HashSet<String>) -> Option<String> {
    let ranges: &[(u32, u32)] = match kind {
        AccountType::Asset => &[(1600, 1999)],
        AccountType::Liability => &[(2700, 2999)],
        AccountType::Equity => &[(3300, 3998)],
        AccountType::Income => &[(4200, 4999)],
        AccountType::Expense => &[(7400, 7899), (8100, 9999)],
    };
    ranges.iter().flat_map(|(a, b)| *a..=*b).map(|c| c.to_string()).find(|c| !used.contains(c))
}

/// VAT category for a source tax label: the mapping, else by name and rate.
fn tax_category(label: &str, rate: Decimal, taxes: &HashMap<String, String>) -> String {
    if let Some(c) = taxes.get(label).filter(|c| ["S", "Z", "E", "O"].contains(&c.as_str())) {
        return c.clone();
    }
    let l = label.to_lowercase();
    if rate > Decimal::ZERO {
        "S"
    } else if l.contains("exempt") {
        "E"
    } else if l.contains("zero") || (l.contains("vat") && l.contains("0%")) {
        "Z"
    } else {
        "O"
    }
    .into()
}

async fn plan(st: &AppState, ctx: &CompanyCtx, m: &Move, b: &Bundle, mapping: &Mapping) -> AppResult<Plan> {
    let cutover = v::parse_date(&m.data.cutover).ok_or_else(|| AppError::field("cutover", "invalid_date"))?;
    let source = m.source.as_str();
    let mut problems: Vec<Value> = b.problems.iter().map(|p| json!({ "code": p })).collect();
    let mut blocking = Vec::new();
    let registered = crate::opening::registered(st, ctx).await?;
    let mut without_vat: Vec<String> = Vec::new();
    let done: HashMap<(String, String), String> = sqlx::query_as::<_, (String, String, String)>(
        "SELECT kind, source_id, target FROM migration_records WHERE company_id = $1 AND source = $2",
    )
    .bind(ctx.id)
    .bind(source)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .map(|(k, s, t)| ((k, s), t))
    .collect();
    let mut records = Vec::new();
    let mut already = 0usize;

    // Accounts: ours, or new ones named like the source's.
    let settings = ledger::settings(st, ctx).await?;
    let mut chart = ledger::full_chart(st, ctx, &settings).await?;
    let mut used: HashSet<String> = chart.iter().map(|a| a.code.clone()).collect();
    let mut new_accounts = Vec::new();
    let mut targets: HashMap<String, String> = HashMap::new();
    let mut account_rows = Vec::new();
    let tb: HashMap<&str, Decimal> = b.balances.iter().map(|(k, x)| (k.as_str(), *x)).collect();
    for a in &b.accounts {
        // A role account keeps its own code where an account of the company's holds the reserved one.
        let suggested = ledger::role_code(&settings.accounts, suggest(a)).unwrap_or_else(|| suggest(a).to_string());
        let chosen = mapping.accounts.get(&a.id).cloned().unwrap_or_else(|| suggested.clone());
        if control(a).is_some() && chosen != suggested && (chosen == "new" || used.contains(&chosen)) {
            // Later receipts and payments of the open documents clear these control accounts.
            problems.push(json!({ "code": "control_account", "account": a.name, "target": suggested }));
            blocking.push(format!("{} must map to {suggested}: settlements clear it there", a.name));
        }
        let code = if chosen == "new" {
            match done.get(&("account".into(), a.id.clone())) {
                Some(code) if used.contains(code) => code.clone(),
                _ => {
                    let kind = account_type(&a.kind);
                    match next_code(kind, &used) {
                        Some(code) => {
                            used.insert(code.clone());
                            let name: String = a.name.chars().take(100).collect();
                            new_accounts.push(CustomAccount {
                                code: code.clone(),
                                name: if name.is_empty() { a.id.clone() } else { name },
                                kind,
                            });
                            records.push(("account".into(), a.id.clone(), code.clone()));
                            code
                        }
                        None => {
                            blocking.push(format!("no free account code for {}", a.name));
                            continue;
                        }
                    }
                }
            }
        } else if used.contains(&chosen) {
            chosen.clone()
        } else {
            problems.push(json!({ "code": "unknown_account", "account": a.name }));
            suggested.to_string()
        };
        account_rows.push(json!({
            "id": a.id, "code": a.code, "name": a.name, "kind": a.kind,
            "balance": tb.get(a.id.as_str()).copied().unwrap_or_default(), "suggested": suggested, "target": chosen,
        }));
        targets.insert(a.id.clone(), code);
    }
    chart.extend(new_accounts.iter().map(|a| ledger::Account::new(a.code.clone(), a.name.clone(), a.kind, true, None)));

    // Opening journal: the trial balance at the cut-over, by our accounts.
    let mut journals = Vec::new();
    let mut by_code: BTreeMap<String, Decimal> = BTreeMap::new();
    for (id, amount) in &b.balances {
        match targets.get(id) {
            Some(code) => *by_code.entry(code.clone()).or_default() += amount,
            None => {
                problems.push(json!({ "code": "unmapped_balance", "account": id }));
                blocking.push(format!("a balance sits on an unknown account {id}"));
            }
        }
    }
    let (debits, credits) = by_code
        .values()
        .fold((Decimal::ZERO, Decimal::ZERO), |(d, c), x| if *x > Decimal::ZERO { (d + x, c) } else { (d, c - x) });
    let opening_key = ("opening".to_string(), cutover.to_string());
    let mut lines: Vec<JournalLine> = by_code
        .iter()
        .filter(|(_, x)| !x.is_zero())
        .map(|(code, x)| JournalLine {
            account: code.clone(),
            debit: (*x).max(Decimal::ZERO),
            credit: (-*x).max(Decimal::ZERO),
            ..Default::default()
        })
        .collect();
    let difference = debits - credits;
    let needs_clearing = !difference.is_zero() || lines.len() > JOURNAL_PART;
    if difference.abs() > Decimal::ONE {
        blocking.push(format!("the trial balance does not balance (difference {difference})"));
    } else if !difference.is_zero() {
        problems.push(json!({ "code": "rounding_difference", "amount": difference }));
    }
    if needs_clearing && !used.contains(CLEARING) {
        used.insert(CLEARING.into());
        let clearing =
            CustomAccount { code: CLEARING.into(), name: "Opening balance clearing".into(), kind: AccountType::Equity };
        chart.push(ledger::Account::new(CLEARING.into(), clearing.name.clone(), clearing.kind, true, None));
        new_accounts.push(clearing);
    }
    let open_documents = b.documents.iter().any(|d| open_at(source, d, cutover));
    let no_balances =
        b.problems.iter().any(|p| p == "trial_balance_unavailable") || (lines.is_empty() && open_documents);
    if no_balances && !done.contains_key(&opening_key) {
        // Open documents without their opening receivables and payables would be cleared by later
        // payments that the books never held.
        blocking.push(
            "the opening trial balance could not be read: retry, or pick a cut-over the source can report".into(),
        );
    }
    let new_journal = !lines.is_empty() && !done.contains_key(&opening_key);
    if let Some(reason) = crate::opening::cutover_conflict(&st.db, ctx, cutover, new_journal).await? {
        blocking.push(reason);
    } else if done.contains_key(&opening_key) {
        already += 1;
    } else if !lines.is_empty() {
        // A journal holds at most 100 lines: larger trial balances go in parts through a clearing
        // account that nets to zero across them (and absorbs a rounding difference up to AED 1).
        let validator = ledger::Chart(chart.iter().map(|a| (a.code.clone(), a.clone())).collect());
        let mut parts: Vec<Vec<JournalLine>> = Vec::new();
        while !lines.is_empty() {
            let take = lines.len().min(JOURNAL_PART);
            parts.push(lines.drain(..take).collect());
        }
        let n = parts.len();
        for (i, mut part) in parts.into_iter().enumerate() {
            let net: Decimal = part.iter().map(|l| l.debit - l.credit).sum();
            if !net.is_zero() {
                part.push(JournalLine {
                    account: CLEARING.into(),
                    debit: (-net).max(Decimal::ZERO),
                    credit: net.max(Decimal::ZERO),
                    ..Default::default()
                });
            }
            let j = JournalData {
                date: cutover.to_string(),
                reference: Some(format!("{} opening", source_name(source))),
                memo: if n > 1 {
                    format!("Opening balances from {} ({}/{n})", source_name(source), i + 1)
                } else {
                    format!("Opening balances from {}", source_name(source))
                },
                lines: part,
                reverses: None,
                auto_reversal: false,
            };
            if let Err(e) = j.validate(&validator) {
                blocking.push(format!("opening journal: {e:?}"));
            }
            journals.push((Uuid::now_v7(), j));
        }
        records.push(("opening".into(), cutover.to_string(), "journal".into()));
    }

    // Contacts: customers (suppliers live on their bills).
    let existing_customers = customers::load_all(&st.db, ctx).await?;
    let mut index = io::CustomerIndex::new(&existing_customers);
    let mut snapshots: HashMap<Uuid, CustomerData> =
        existing_customers.iter().map(|c| (c.id, c.data.clone())).collect();
    let mut customer_of: HashMap<String, Uuid> = HashMap::new();
    let mut new_customers = Vec::new();
    let used_contacts: HashSet<&str> = b
        .documents
        .iter()
        .filter(|d| ["invoice", "credit_note"].contains(&d.kind.as_str()) && open_at(source, d, cutover))
        .map(|d| d.contact.as_str())
        .collect();
    for c in b.contacts.iter().filter(|c| c.customer || used_contacts.contains(c.id.as_str())) {
        if let Some(id) = done.get(&("contact".into(), c.id.clone())).and_then(|t| t.parse().ok()) {
            customer_of.insert(c.id.clone(), id);
            already += 1;
            continue;
        }
        let mut d = CustomerData {
            kind: "business".into(),
            name: c.name.chars().take(200).collect(),
            legal_name: Some(c.name.chars().take(200).collect()),
            email: c.email.clone(),
            // A number that is no TRN is kept in the notes for a person to see.
            trn: v::trn_in(c.trn.as_deref().unwrap_or_default()).unwrap_or_default(),
            notes: v::trn_in(c.trn.as_deref().unwrap_or_default())
                .err()
                .map(|t| format!("TRN: {t}").chars().take(200).collect()),
            ..Default::default()
        };
        d.address.street = c.street.chars().take(200).collect();
        d.address.city = c.city.chars().take(100).collect();
        d.address.country = country_code(&c.country);
        d.normalize();
        if d.name.is_empty() {
            problems.push(json!({ "code": "contact_without_name", "id": c.id }));
            continue;
        }
        let id = match index.find(&d) {
            Err(_) => {
                blocking.push(format!(
                    "Several customers here fit {} by TRN or name: give the right one that name, then check the move again",
                    d.name
                ));
                continue;
            }
            Ok(Some(existing)) => {
                // Found by its TRN under another name: shown, so a person sees whose the documents become.
                if index.renamed(existing, &d.name) {
                    let customer = snapshots.get(&existing).map(|c| &c.name);
                    problems.push(json!({ "code": "customer_by_trn", "name": d.name, "customer": customer }));
                }
                existing
            }
            Ok(None) => {
                let id = Uuid::now_v7();
                index.add(&d, id);
                snapshots.insert(id, d.clone());
                new_customers.push((id, d));
                id
            }
        };
        customer_of.insert(c.id.clone(), id);
        records.push(("contact".into(), c.id.clone(), id.to_string()));
    }

    // Items.
    let existing_items: HashSet<String> =
        items::load_items(st, ctx).await?.into_iter().map(|i| i.data.name.to_lowercase()).collect();
    let mut new_items = Vec::new();
    for i in &b.items {
        if done.contains_key(&("item".into(), i.id.clone())) || existing_items.contains(&i.name.to_lowercase()) {
            already += 1;
            continue;
        }
        let mut d = ItemData {
            name: i.name.chars().take(200).collect(),
            description: i.description.clone().map(|s| s.chars().take(1000).collect()),
            sku: i.sku.clone().map(|s| s.chars().take(64).collect()),
            item_type: if i.service { "S".into() } else { "G".into() },
            unit_code: if i.service { "C62".into() } else { "H87".into() },
            price: i.price.max(Decimal::ZERO).round_dp(4),
            currency: "AED".into(),
            tax_category: "S".into(),
            ..Default::default()
        };
        d.normalize();
        if !d.errors().is_empty() {
            problems.push(json!({ "code": "item_invalid", "name": i.name }));
            continue;
        }
        let id = Uuid::now_v7();
        records.push(("item".into(), i.id.clone(), id.to_string()));
        new_items.push((id, d));
    }

    // Documents.
    let profile = ctx.profile(&st.db).await?;
    let mut numbers: HashSet<String> =
        invoices::load_all(st, ctx).await?.into_iter().filter_map(|s| s.number).collect();
    let (mut invoices_out, mut expenses_out, mut archive_out) = (Vec::new(), Vec::new(), Vec::new());
    let (mut after, mut skipped) = (0usize, 0usize);
    let mut open_counts: BTreeMap<&str, (usize, Decimal)> = BTreeMap::new();
    let (mut ar_docs, mut ap_docs) = (Decimal::ZERO, Decimal::ZERO);
    let now = rfc3339(OffsetDateTime::now_utc());
    let mut taxes_seen: BTreeMap<String, Decimal> = BTreeMap::new();
    // Documents that do not come over with the source's lines, or with its VAT: the number, and both VATs where they differ.
    let mut by_total: Vec<(String, Option<(Decimal, Decimal)>)> = Vec::new();
    // Bills whose due date is worked out from the company's payment terms.
    let mut by_terms: Vec<String> = Vec::new();
    let supplier_profiles = crate::suppliers::load_all(st, ctx).await?;
    for d in &b.documents {
        if !DOC_KINDS.contains(&d.kind.as_str()) {
            continue;
        }
        let Some(date) = v::parse_date(&d.date) else {
            problems.push(json!({ "code": "document_without_date", "number": d.number }));
            continue;
        };
        if date > cutover {
            after += 1;
            continue;
        }
        if !counted(source, d, cutover) {
            skipped += 1;
            continue;
        }
        let fx = if d.currency == "AED" { Decimal::ONE } else { d.rate.unwrap_or(Decimal::ONE) };
        // The checks compare the source with itself, so documents brought over on an earlier pass count too.
        if open_at(source, d, cutover) {
            let amount = (d.balance * fx).round_dp(2);
            match d.kind.as_str() {
                "invoice" => ar_docs += amount,
                "credit_note" => ar_docs -= amount,
                "bill" => ap_docs += amount,
                _ => ap_docs -= amount,
            }
        }
        let key = (
            if open_at(source, d, cutover) { d.kind.clone() } else { "archive".into() },
            format!("{}:{}", d.kind, d.id),
        );
        if done.contains_key(&key) {
            already += 1;
            continue;
        }
        for l in &d.lines {
            taxes_seen.entry(l.tax.clone()).or_insert(l.rate);
        }
        if !open_at(source, d, cutover) {
            let id = Uuid::now_v7();
            let data = json!({
                "source": source, "kind": d.kind, "number": d.number, "date": d.date, "due_date": d.due_date,
                "contact": d.contact_name, "currency": d.currency, "total": d.total, "tax": d.tax,
                "balance": d.balance, "status": d.status, "lines": d.lines,
            });
            archive_out.push((id, d.kind.clone(), Some(d.number.clone()).filter(|n| !n.is_empty()), date, data));
            records.push((key.0, key.1, id.to_string()));
            continue;
        }
        let entry = open_counts
            .entry(match d.kind.as_str() {
                "invoice" => "invoices",
                "credit_note" => "credit_notes",
                "bill" => "bills",
                _ => "vendor_credits",
            })
            .or_default();
        entry.0 += 1;
        entry.1 += d.balance * fx;
        let origin = format!("{} {}", source_name(source), d.number);
        // The VAT in a document kept by its total: the source's own, else what its lines come to, unless they give the total
        // without it (a reverse charge). Without either nobody knows, and it is entered on the document here
        // (`opening::invoice_vat`).
        let line_tax = |l: &SrcLine| Some(l.quantity.checked_mul(l.price)?.checked_mul(l.rate)? / Decimal::ONE_HUNDRED);
        let of_lines = || round2(d.lines.iter().filter_map(line_tax).fold(Decimal::ZERO, |a, x| a.saturating_add(x)));
        let stated = if d.tax.is_zero() { of_lines() } else { round2(d.tax) }.abs();
        let net_of = |l: &SrcLine| l.quantity.checked_mul(l.price);
        let net = d.lines.iter().filter_map(net_of).fold(Decimal::ZERO, |a, x| a.saturating_add(x)).abs();
        let held = !d.tax.is_zero() || net.saturating_sub(money(d.total)).abs() >= stated / Decimal::TWO;
        let tax = if registered && held { stated } else { Decimal::ZERO };
        let two_vats = |here: Decimal| (registered && here != stated).then_some((stated, here));
        if registered && d.lines.is_empty() && tax.is_zero() {
            without_vat.push(d.number.clone());
        }
        if d.kind == "invoice" || d.kind == "credit_note" {
            let Some(customer_id) = customer_of.get(&d.contact).copied() else {
                problems.push(json!({ "code": "document_without_customer", "number": d.number }));
                continue;
            };
            let lines: Vec<Line> = d
                .lines
                .iter()
                .map(|l| {
                    // A discount may use a negative quantity or a negative unit price.
                    // Keep the sign on quantity as other deductions do (EN 16931 BR-27).
                    let qty = if l.quantity.is_zero() { Decimal::ONE } else { l.quantity };
                    Line {
                        description: Some(l.description.trim())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Item")
                            .chars()
                            .take(1000)
                            .collect(),
                        item_type: "S".into(),
                        quantity: if l.price < Decimal::ZERO { -qty } else { qty },
                        unit_code: "C62".into(),
                        unit_price: l.price.abs().round_dp(4),
                        tax_category: tax_category(&l.tax, l.rate, &mapping.taxes),
                        ..Default::default()
                    }
                })
                .collect();
            let snapshot = Customer {
                id: customer_id,
                data: snapshots.get(&customer_id).cloned().unwrap_or_default(),
                created_at: now.clone(),
                updated_at: now.clone(),
            };
            let mut doc = InvoiceDoc {
                input: InvoiceInput {
                    kind: d.kind.clone(),
                    customer_id: Some(customer_id),
                    issue_date: date.to_string(),
                    due_date: d.due_date.clone().filter(|x| v::parse_date(x).is_some()),
                    currency: d.currency.to_uppercase(),
                    exchange_rate: (d.currency != "AED").then_some(fx),
                    transaction_flags: "00000000".into(),
                    payment_means: "30".into(),
                    notes: Some(format!("Brought over from {origin}")),
                    lines,
                    ..Default::default()
                },
                uuid: Some(Uuid::now_v7()),
                type_code: Some(if d.kind == "invoice" { "380".into() } else { "381".into() }),
                customer: Some(snapshot),
                seller: Some(Box::new(profile.clone())),
                ..Default::default()
            };
            // The source's total, VAT and balance are what the opening balances hold. Lines that do not give them (a rounding,
            // a VAT rounded line by line, a tax code mapped to another rate) give way to one amount with that VAT.
            let (total, balance) = (money(d.total), money(d.balance));
            if balance > total {
                blocking
                    .push(format!("The open balance of {origin} is above its total, or its total could not be read"));
                continue;
            }
            let t = doc.totals();
            let fits = t.tax_inclusive == total && (!registered || (t.tax_total - tax).abs() <= Decimal::new(5, 2));
            if doc.input.lines.is_empty() || !fits {
                // 5% of no net may give the source's VAT: the nearest does.
                let vat = tax.min(crate::opening::most_vat(total));
                let vats = two_vats(vat);
                if !doc.input.lines.is_empty() || vats.is_some() {
                    by_total.push((d.number.clone(), vats));
                }
                doc.input.lines =
                    crate::opening::lines(&format!("Total from {origin}"), total, vat).unwrap_or_default();
            }
            // Only the source total less its open balance evidences prior settlement.
            if total > balance {
                doc.payments.push(Payment {
                    id: Uuid::now_v7(),
                    date: cutover.to_string(),
                    amount: money(total - balance),
                    method: "30".into(),
                    reference: Some(format!("Settled before the move ({origin})")),
                    ..Default::default()
                });
            }
            let number = Some(d.number.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| d.id.clone());
            if numbers.contains(&number) {
                problems.push(json!({ "code": "number_taken", "number": number }));
            }
            let number = free_number(&numbers, number, source);
            numbers.insert(number.clone());
            let id = Uuid::now_v7();
            records.push((key.0, key.1, id.to_string()));
            invoices_out.push((id, d.kind.clone(), number, doc));
        } else {
            let supplier = b.contacts.iter().find(|c| c.id == d.contact);
            let mut e = ExpenseData {
                date: date.to_string(),
                due_date: d.due_date.clone().filter(|x| d.kind == "bill" && v::parse_date(x).is_some()),
                supplier_name: Some(d.contact_name.clone())
                    .filter(|s| !s.is_empty())
                    .or_else(|| supplier.map(|s| s.name.clone()))
                    .unwrap_or_else(|| "Supplier".into())
                    .chars()
                    .take(200)
                    .collect(),
                supplier_trn: v::trn_in(supplier.and_then(|s| s.trn.as_deref()).unwrap_or_default())
                    .unwrap_or_default(),
                supplier_country: supplier.map(|s| country_code(&s.country)).unwrap_or_else(|| "AE".into()),
                document_number: Some(d.number.clone()).filter(|n| !n.is_empty()),
                description: format!(
                    "Open {} brought over from {origin}",
                    if d.kind == "bill" { "bill" } else { "supplier credit" }
                ),
                category: "other".into(),
                currency: d.currency.to_uppercase(),
                exchange_rate: (d.currency != "AED").then_some(fx),
                net_amount: money(d.balance),
                vat_amount: Decimal::ZERO,
                treatment: "out_of_scope".into(),
                recoverable_percent: Decimal::from(100),
                credit_note: d.kind == "vendor_credit",
                notes: Some(format!("Total {} {}; still due at the cut-over {}", d.total, d.currency, d.balance)),
                ..Default::default()
            };
            // The share of its input tax in what is still due, at most 5% of the net.
            let share = tax.checked_mul(d.balance).and_then(|x| x.checked_div(d.total)).map(round2).unwrap_or_default();
            if !crate::opening::bill_vat(&mut e, money(d.balance), share) {
                let most = share.min(crate::opening::most_vat(money(d.balance)));
                crate::opening::bill_vat(&mut e, money(d.balance), most);
                by_total.push((d.number.clone(), Some((share, most))));
            }
            e.normalize();
            if crate::opening::due_by_terms(&mut e, date, &supplier_profiles, profile.payment_terms_days) {
                by_terms.push(d.number.clone());
            }
            if let Err(err) = e.validate() {
                problems.push(json!({ "code": "bill_invalid", "number": d.number, "detail": format!("{err:?}").chars().take(200).collect::<String>() }));
                continue;
            }
            let id = Uuid::now_v7();
            records.push((key.0, key.1, id.to_string()));
            expenses_out.push((id, date, e));
        }
    }

    if !without_vat.is_empty() {
        let first = &without_vat[..without_vat.len().min(20)];
        problems.push(json!({ "code": "document_without_vat", "count": without_vat.len(), "numbers": first }));
    }
    if !by_total.is_empty() {
        by_total.sort_by_key(|(_, vats)| vats.is_none());
        let first = by_total.iter().take(20).map(|(number, vats)| match vats {
            Some((stated, here)) => format!("{number} (VAT {stated} / {here})"),
            None => number.clone(),
        });
        let first: Vec<String> = first.collect();
        problems.push(json!({ "code": "document_by_total", "count": by_total.len(), "numbers": first }));
    }
    if !by_terms.is_empty() {
        let first = &by_terms[..by_terms.len().min(20)];
        problems.push(json!({ "code": "bill_due_by_terms", "count": by_terms.len(),
                              "days": profile.payment_terms_days, "numbers": first }));
    }
    // Receivables and payables in the trial balance should equal the open documents.
    let control = |code: &str| by_code.get(code).copied().unwrap_or_default();
    let no_negative_zero = |d: Decimal| if d.is_zero() { Decimal::ZERO } else { d };
    let (ar_tb, ap_tb) = (no_negative_zero(control(acct::RECEIVABLES)), no_negative_zero(-control(acct::PAYABLES)));
    for (code, tb_amount, docs) in [("receivables_mismatch", ar_tb, ar_docs), ("payables_mismatch", ap_tb, ap_docs)] {
        if (tb_amount - docs).abs() > Decimal::ONE && !b.balances.is_empty() {
            problems.push(json!({ "code": code, "trial_balance": tb_amount, "documents": docs }));
        }
    }
    let taxes: Vec<Value> = taxes_seen
        .iter()
        .map(|(label, rate)| json!({ "label": label, "rate": rate, "suggested": tax_category(label, *rate, &HashMap::new()), "target": tax_category(label, *rate, &mapping.taxes) }))
        .collect();
    let open = |k: &str| {
        open_counts.get(k).map_or(
            json!({ "count": 0, "amount": Decimal::ZERO }),
            |(n, a)| json!({ "count": n, "amount": a.round_dp(2) }),
        )
    };
    let report = json!({
        "organisation": b.organisation,
        "cutover": cutover.to_string(),
        "accounts": account_rows,
        "taxes": taxes,
        "chart": chart.iter().map(|a| json!({ "code": a.code, "name": a.name, "type": a.kind })).collect::<Vec<_>>(),
        "counts": {
            "accounts_new": new_accounts.len(),
            "journal_lines": journals.iter().map(|j| j.1.lines.len()).sum::<usize>(),
            "customers_new": new_customers.len(),
            "items_new": new_items.len(),
            "invoices": open("invoices"), "credit_notes": open("credit_notes"),
            "bills": open("bills"), "vendor_credits": open("vendor_credits"),
            "archived": archive_out.len(),
            "after_cutover": after,
            "skipped": skipped,
            "already_imported": already,
        },
        "checks": { "debits": debits, "credits": credits, "receivables": { "trial_balance": ar_tb, "documents": ar_docs }, "payables": { "trial_balance": ap_tb, "documents": ap_docs } },
        "problems": problems,
        "blocking": blocking,
    });
    let _ = profile;
    Ok(Plan {
        report,
        blocking,
        new_accounts,
        journals,
        customers: new_customers,
        index,
        items: new_items,
        invoices: invoices_out,
        expenses: expenses_out,
        archive: archive_out,
        records,
        cutover,
    })
}

/// An amount with two decimals, as the rest of the app stores money.
fn money(x: Decimal) -> Decimal {
    let mut x = x.round_dp(2);
    x.rescale(2);
    x
}

fn source_name(source: &str) -> &'static str {
    match source {
        "zoho" => "Zoho Books",
        "qbo" => "QuickBooks",
        "xero" => "Xero",
        _ => "Tally",
    }
}

/// ISO 3166 alpha-2 from what a source stores (code or English name); UAE when unknown.
fn country_code(s: &str) -> String {
    let t = s.trim();
    if t.len() == 2 && t.bytes().all(|b| b.is_ascii_alphabetic()) {
        return t.to_ascii_uppercase();
    }
    match t.to_lowercase().as_str() {
        "united arab emirates" | "uae" | "u.a.e." => "AE",
        "saudi arabia" | "ksa" => "SA",
        "oman" => "OM",
        "qatar" => "QA",
        "bahrain" => "BH",
        "kuwait" => "KW",
        "india" => "IN",
        "united kingdom" | "uk" => "GB",
        "united states" | "usa" | "us" => "US",
        _ => "AE",
    }
    .into()
}

/// `number`, or when it is taken `number-SOURCE`, then `-2`, `-3`…: never one a document already has.
fn free_number(numbers: &HashSet<String>, number: String, source: &str) -> String {
    if !numbers.contains(&number) {
        return number;
    }
    let base = format!("{number}-{}", source.to_uppercase());
    std::iter::once(base.clone())
        .chain((2..).map(|i| format!("{base}-{i}")))
        .find(|n| !numbers.contains(n))
        .expect("a free number")
}

/// Writes the whole move in one transaction: all of it lands, or none.
async fn apply(st: &AppState, ctx: &CompanyCtx, done: &Move, p: Plan) -> AppResult<()> {
    let source = done.source.as_str();
    let profile = ctx.profile(&st.db).await?;
    let mut tx = ctx.begin(&st.db).await?;
    // Concurrent imports of the same move queue here; only the first finds it still ready.
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM data_migrations WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(done.id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?;
    if status.as_deref() != Some("ready") {
        return Err(AppError::conflict("not_ready", "The data is not ready to import"));
    }
    // The opening journal posts on the cut-over date: not into a filed VAT period or closed books.
    // Nor do the days the input tax of a bill unpaid since then changes.
    let cutover = v::parse_date(&done.data.cutover).unwrap_or(Date::MAX);
    let days = p.journals.iter().filter_map(|(_, j)| v::parse_date(&j.date));
    let days = days.chain(p.expenses.iter().flat_map(|(_, _, d)| crate::expenses::vat_change_dates(d, cutover)));
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, days.collect::<Vec<_>>()).await?;
    if !p.new_accounts.is_empty() {
        // Codes are handed out one at a time (`ledger::lock_chart`): an account or bank account added since the plan
        // may hold one of the planned codes, and the settings read here keep every account added before.
        ledger::lock_chart(&mut tx, ctx).await?;
        let mut s = ledger::settings(st, ctx).await?;
        let chart = ledger::full_chart(st, ctx, &s).await?;
        if p.new_accounts.iter().any(|a| chart.iter().any(|x| x.code == a.code)) {
            return Err(AppError::conflict(
                "chart_changed",
                "An account took a code this import planned: run it again",
            ));
        }
        s.accounts.extend(p.new_accounts.iter().cloned());
        sqlx::query(
            "INSERT INTO ledger_settings (company_id, data) VALUES ($1, $2) \
             ON CONFLICT (company_id) DO UPDATE SET data = EXCLUDED.data, updated_at = now()",
        )
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "ledger_settings", ctx.id, &s))
        .execute(&mut *tx)
        .await?;
    }
    // A spreadsheet import may have committed between planning and this transaction.
    // Serialize the last check with it and with a second move even if the lease expired.
    sqlx::query("SELECT id FROM companies WHERE id = $1 FOR NO KEY UPDATE").bind(ctx.id).execute(&mut *tx).await?;
    if let Some(reason) = crate::opening::cutover_conflict(&mut *tx, ctx, p.cutover, !p.journals.is_empty()).await? {
        return Err(AppError::conflict("cannot_import", reason));
    }
    for (id, j) in &p.journals {
        crate::review::consider_in(&mut tx, ctx, "journal", *id, Some("import")).await?;
        sqlx::query("INSERT INTO journals (id, company_id, data) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "journals", *id, j))
            .execute(&mut *tx)
            .await?;
    }
    io::insert_customers(st, ctx, &p.customers, &p.index, &mut tx).await?;
    for (id, d) in &p.items {
        sqlx::query("INSERT INTO items (id, company_id, data) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "items", *id, d))
            .execute(&mut *tx)
            .await?;
    }
    for (id, kind, number, doc) in &p.invoices {
        crate::review::consider_in(&mut tx, ctx, "invoice", *id, Some("import")).await?;
        sqlx::query(
            "INSERT INTO invoices (id, company_id, kind, status, number, data, imported_cutover) VALUES ($1, $2, $3, 'issued', $4, $5, $6)",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(kind)
        .bind(number)
        .bind(seal_doc(&ctx.dek, "invoices", *id, doc))
        .bind(p.cutover)
        .execute(&mut *tx)
        .await?;
    }
    for (id, date, e) in &p.expenses {
        crate::review::consider_in(&mut tx, ctx, "expense", *id, Some("import")).await?;
        sqlx::query("INSERT INTO expenses (id, company_id, date, data, imported_cutover) VALUES ($1, $2, $3, $4, $5)")
            .bind(id)
            .bind(ctx.id)
            .bind(date)
            .bind(seal_doc(&ctx.dek, "expenses", *id, e))
            .bind(p.cutover)
            .execute(&mut *tx)
            .await?;
    }
    for (id, kind, number, date, data) in &p.archive {
        sqlx::query("INSERT INTO archived_documents (id, company_id, source, kind, number, date, data) VALUES ($1, $2, $3, $4, $5, $6, $7)")
            .bind(id)
            .bind(ctx.id)
            .bind(source)
            .bind(kind)
            .bind(number)
            .bind(date)
            .bind(seal_doc(&ctx.dek, "archived_documents", *id, data))
            .execute(&mut *tx)
            .await?;
    }
    for (kind, source_id, target) in &p.records {
        sqlx::query(
            "INSERT INTO migration_records (company_id, source, kind, source_id, target) VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT DO NOTHING",
        )
        .bind(ctx.id)
        .bind(source)
        .bind(kind)
        .bind(source_id)
        .bind(target)
        .execute(&mut *tx)
        .await?;
    }
    io::advance_sequences(&mut tx, ctx.id, &profile, p.invoices.iter().map(|x| x.2.as_str())).await?;
    write_move(&mut tx, ctx, done).await?;
    let details = json!({ "source": done.source, "counts": done.data.result });
    ctx.audit_tx(&mut tx, "migration.completed", details).await?;
    tx.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Archive
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct ArchiveQuery {
    q: Option<String>,
    from: Option<String>,
    to: Option<String>,
}

/// Documents from before the cut-over, for reference: read-only, outside the books.
async fn archive(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(q): Query<ArchiveQuery>,
) -> AppResult<Json<Vec<Value>>> {
    let from = q.from.as_deref().and_then(v::parse_date);
    let to = q.to.as_deref().and_then(v::parse_date);
    let needle = q.q.unwrap_or_default().trim().to_lowercase();
    // A search reads on until 200 match: the names are sealed, so only this loop can compare them.
    let mut rows = sqlx::query(
        "SELECT id, data FROM archived_documents WHERE company_id = $1 AND ($2::date IS NULL OR date >= $2) \
         AND ($3::date IS NULL OR date <= $3) ORDER BY date DESC LIMIT CASE WHEN $4 THEN 200 END",
    )
    .bind(ctx.id)
    .bind(from)
    .bind(to)
    .bind(needle.is_empty())
    .fetch(&st.db);
    let mut out = Vec::new();
    while let Some(r) = rows.try_next().await? {
        let id: Uuid = r.get("id");
        let mut d: Value = open_doc(&ctx.dek, "archived_documents", id, r.get::<Vec<u8>, _>("data").as_slice())?;
        let hay = format!("{} {}", text(&d["number"]), text(&d["contact"])).to_lowercase();
        if !needle.is_empty() && !hay.contains(&needle) {
            continue;
        }
        d["id"] = json!(id);
        out.push(d);
        if out.len() >= 200 {
            break;
        }
    }
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(kind: &str, name: &str) -> SrcAccount {
        SrcAccount { id: name.into(), code: None, name: name.into(), kind: kind.into(), hint: String::new() }
    }

    #[test]
    fn suggestions_follow_the_meaning() {
        assert_eq!(suggest(&account("asset", "Accounts Receivable")), acct::RECEIVABLES);
        assert_eq!(suggest(&account("asset", "Gulf Trust Bank current account (bank)")), acct::BANK);
        assert_eq!(suggest(&account("liability", "VAT Payable")), acct::VAT_OUTPUT);
        assert_eq!(suggest(&account("liability", "Accounts Payable")), acct::PAYABLES);
        assert_eq!(suggest(&account("expense", "Office Rent")), acct::RENT);
        assert_eq!(suggest(&account("income", "Interest income")), acct::OTHER_INCOME);
        assert_eq!(suggest(&account("asset", "Security deposit")), "new");
        for (kind, name, code) in [
            ("asset", "VAT Receivable", "1300"),
            ("asset", "Input VAT", "1300"),
            ("liability", "Input VAT 5%", "1300"),
            ("liability", "Corporate tax payable", "2600"),
            ("liability", "Private loan", "new"),
            ("liability", "Loan payable to director", "new"),
            ("asset", "Retention receivable", "1105"),
            ("asset", "Staff advances receivable", "new"),
            ("expense", "Bank Revaluations", "7300"),
        ] {
            assert_eq!(suggest(&account(kind, name)), code, "{name}");
        }
        // The three provisions payroll measures, whatever the old app called them.
        for (name, code) in [
            ("Employee gratuity payable", "2300"),
            ("End of service benefits", "2300"),
            ("Leave salary provision", "2330"),
            ("Accrued leave", "2330"),
            ("Air ticket payable", "2340"),
            ("Salaries payable", "2200"),
        ] {
            assert_eq!(suggest(&account("liability", name)), code, "{name}");
        }
    }

    #[test]
    fn the_control_accounts_are_the_sources_own() {
        let named = |hint: &str, name: &str| control(&SrcAccount { hint: hint.into(), ..account("asset", name) });
        for hint in ["accounts_receivable", "Asset Accounts Receivable", "ASSET CURRENT DEBTORS", "receivable"] {
            assert_eq!(named(hint, "Trade"), Some(acct::RECEIVABLES), "{hint}");
        }
        for hint in ["accounts_payable", "Liability Accounts Payable", "LIABILITY CURRLIAB CREDITORS", "payable"] {
            assert_eq!(named(hint, "Trade"), Some(acct::PAYABLES), "{hint}");
        }
        for hint in [
            "other_current_asset",
            "Asset Other Current Asset",
            "ASSET CURRENT ",
            "current asset",
            "overseas_tax_payable",
        ] {
            assert_eq!(named(hint, "Accounts Receivable"), None, "{hint}");
        }
    }

    #[test]
    fn kinds_follow_the_sources_own_types() {
        for (kind, hints) in [
            (
                "asset",
                &["bank", "cash", "payment_clearing", "accounts_receivable", "input_tax", "ASSET BANK ", "Asset Bank"]
                    [..],
            ),
            (
                "liability",
                &["credit_card", "accounts_payable", "output_tax", "LIABILITY CURRLIAB GST", "Liability Credit Card"],
            ),
            ("equity", &["equity", "EQUITY EQUITY RETAINEDEARNINGS", "Equity Equity"]),
            ("income", &["income", "other_income", "REVENUE OTHERINCOME ", "Revenue Other Income"]),
            // Xero's own accounts for exchange differences, on bank accounts too.
            (
                "expense",
                &[
                    "cost_of_goods_sold",
                    "EXPENSE EXPENSE BANKCURRENCYGAIN",
                    "EXPENSE CURRENCYGAIN ",
                    "Expense Cost of Goods Sold",
                ],
            ),
        ] {
            for hint in hints {
                assert_eq!(kind_from_hint(hint), kind, "{hint}");
            }
        }
        // A type nobody told us about goes by its words.
        assert_eq!(kind_from_hint("restricted_cash_account"), "asset");
    }

    /// Which lines bear the VAT a document states: 50 on 1,000 beside 500 of government fees, 61.73 on 1,234.56 beside a
    /// rounding of -0.29, 45 on 1,000 less a discount of 100. Of two lines of 500 it could be either.
    #[test]
    fn a_documents_vat_says_which_lines_bear_it() {
        let d = |x: &str| x.parse::<Decimal>().unwrap();
        let taxed = |amounts: &[&str], vat: &str| {
            let amounts: Vec<Decimal> = amounts.iter().map(|x| d(x)).collect();
            by_vat(&amounts, d(vat)).iter().map(|x| x.1 == Decimal::from(5)).collect::<Vec<_>>()
        };
        assert_eq!(taxed(&["1000", "500"], "50"), [true, false]);
        assert_eq!(taxed(&["1234.56", "-0.29"], "61.73"), [true, false]);
        assert_eq!(taxed(&["1000", "-100"], "45"), [true, true]);
        assert_eq!(taxed(&["500", "500"], "25"), [true, true], "either: the total speaks");
        assert_eq!(taxed(&["1000", "500"], "0"), [false, false]);
    }

    #[test]
    fn lines_keep_their_amounts_before_vat() {
        let d = |x: &str| x.parse::<Decimal>().unwrap();
        let line = |quantity: &str, price: &str| SrcLine {
            quantity: d(quantity),
            price: d(price),
            rate: d("5"),
            ..Default::default()
        };
        let set = |total: &str, tax: &str, inclusive: bool, l: SrcLine| {
            let mut doc = SrcDoc { total: d(total), tax: tax.parse().unwrap_or_default(), ..Default::default() };
            set_lines(&mut doc, vec![l], inclusive, !tax.is_empty());
            (doc.lines[0].quantity, doc.lines[0].price)
        };
        assert_eq!(set("1050", "50", false, line("4", "1000")), (d("4"), d("250")));
        assert_eq!(set("1050", "50", false, line("1200", "1000")), (d("1"), d("1000")), "0.8333 x 1,200 is 999.96");
        assert_eq!(set("1050", "50", true, line("4", "1050")), (d("4"), d("250")));
        assert_eq!(set("1050", "50", true, line("4", "1000")), (d("4"), d("250")), "stated before VAT already");
        assert_eq!(set("1050", "50", false, line("0", "1000")), (d("1"), d("1000")));
        // No VAT stated: at a price with VAT the total holds it. Stated as none, the price is all there is.
        assert_eq!(set("1050", "", true, line("4", "1050")), (d("4"), d("250")));
        assert_eq!(set("1050", "", true, line("4", "1000")), (d("4"), d("250")), "stated before VAT already");
        assert_eq!(set("1050", "0", true, line("4", "1050")), (d("4"), d("262.5")));
    }

    #[test]
    fn taken_numbers_get_a_free_suffix() {
        let mut numbers: HashSet<String> = ["INV-1".to_string(), "INV-1-ZOHO".to_string()].into_iter().collect();
        assert_eq!(free_number(&numbers, "INV-2".into(), "zoho"), "INV-2");
        let third = free_number(&numbers, "INV-1".into(), "zoho");
        assert_eq!(third, "INV-1-ZOHO-2");
        numbers.insert(third);
        assert_eq!(free_number(&numbers, "INV-1".into(), "zoho"), "INV-1-ZOHO-3");
    }

    #[test]
    fn free_codes_by_type() {
        let used: HashSet<String> = ["1600".to_string()].into_iter().collect();
        assert_eq!(next_code(AccountType::Asset, &used).as_deref(), Some("1601"));
        assert_eq!(next_code(AccountType::Expense, &HashSet::new()).as_deref(), Some("7400"));
    }

    #[test]
    fn tax_labels_to_categories() {
        let none = HashMap::new();
        assert_eq!(tax_category("VAT 5%", Decimal::from(5), &none), "S");
        assert_eq!(tax_category("Exempt", Decimal::ZERO, &none), "E");
        assert_eq!(tax_category("Zero rated", Decimal::ZERO, &none), "Z");
        assert_eq!(tax_category("", Decimal::ZERO, &none), "O");
        let mapped: HashMap<String, String> = [("Exempt".to_string(), "O".to_string())].into_iter().collect();
        assert_eq!(tax_category("Exempt", Decimal::ZERO, &mapped), "O");
    }

    #[test]
    fn trial_balance_rows_anywhere() {
        let v = json!({ "trialbalance": [{ "account_transactions": [
            { "account_id": "1", "debit": "100.50", "credit": 0 }, { "account_id": "2", "debit": 0, "credit": 100.5 }] }] });
        let b = balances_in(&v, "account_id", &["debit"], &["credit"]);
        assert_eq!(b, vec![("1".to_string(), Decimal::new(10050, 2)), ("2".to_string(), Decimal::new(-10050, 2))]);
    }

    #[test]
    fn url_encoding() {
        assert_eq!(url_encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
    }

    #[tokio::test]
    async fn a_full_page_at_the_limit_requires_proof_of_completion() {
        let fetch = async |page| {
            let rows = if page <= 2 { vec![json!(page)] } else { Vec::new() };
            let state = next_page(None, rows.len(), 1);
            Ok((rows, state))
        };
        assert_eq!(collect_pages(2, fetch).await.unwrap(), vec![json!(1), json!(2)]);
        assert!(collect_pages(1, fetch).await.is_err());
        assert!(collect_pages(1, async |_| Ok((vec![json!(1)], NextPage::Required))).await.is_err());
        assert!(
            collect_pages(2, async |page| Ok(if page == 1 {
                (vec![json!(1)], NextPage::Required)
            } else {
                (vec![], NextPage::Last)
            }))
            .await
            .is_err()
        );
    }

    #[test]
    fn optional_tally_vouchers_do_not_post() {
        let xml = r#"<ENVELOPE>
            <LEDGER NAME="Rent"><PARENT>Indirect Expenses</PARENT></LEDGER>
            <LEDGER NAME="Cash"><PARENT>Cash-in-Hand</PARENT></LEDGER>
            <VOUCHER VCHTYPE="Payment"><DATE>20260501</DATE><ISOPTIONAL>Yes</ISOPTIONAL>
                <LEDGERENTRIES.LIST><LEDGERNAME>Rent</LEDGERNAME><AMOUNT>-10000</AMOUNT></LEDGERENTRIES.LIST>
                <LEDGERENTRIES.LIST><LEDGERNAME>Cash</LEDGERNAME><AMOUNT>10000</AMOUNT></LEDGERENTRIES.LIST>
            </VOUCHER>
        </ENVELOPE>"#;
        let b = tally::parse(xml, v::parse_date("2026-06-30").unwrap()).unwrap();
        assert!(b.balances.is_empty(), "{:?}", b.balances);
    }

    #[test]
    fn tally_nets_each_bill_reference_on_its_own() {
        let xml = r#"<ENVELOPE>
            <VOUCHER VCHTYPE="Purchase"><DATE>20260501</DATE><VOUCHERNUMBER>P1</VOUCHERNUMBER><PARTYLEDGERNAME>Atlas</PARTYLEDGERNAME>
                <LEDGERENTRIES.LIST><LEDGERNAME>Atlas</LEDGERNAME><AMOUNT>1000</AMOUNT>
                    <BILLALLOCATIONS.LIST><BILLTYPE>New Ref</BILLTYPE><NAME>A</NAME><AMOUNT>400</AMOUNT></BILLALLOCATIONS.LIST>
                    <BILLALLOCATIONS.LIST><BILLTYPE>New Ref</BILLTYPE><NAME>B</NAME><AMOUNT>600</AMOUNT></BILLALLOCATIONS.LIST>
                </LEDGERENTRIES.LIST>
            </VOUCHER>
            <VOUCHER VCHTYPE="Payment"><DATE>20260601</DATE>
                <LEDGERENTRIES.LIST><LEDGERNAME>Atlas</LEDGERNAME><AMOUNT>-600</AMOUNT>
                    <BILLALLOCATIONS.LIST><BILLTYPE>Agst Ref</BILLTYPE><NAME>B</NAME><AMOUNT>-600</AMOUNT></BILLALLOCATIONS.LIST>
                </LEDGERENTRIES.LIST>
            </VOUCHER>
        </ENVELOPE>"#;
        for (day, expected) in [("2026-05-31", 1000), ("2026-06-01", 400)] {
            let b = tally::parse(xml, v::parse_date(day).unwrap()).unwrap();
            assert_eq!(b.documents[0].balance, Decimal::from(expected));
        }
        let cut = v::parse_date("2026-06-30").unwrap();
        for (paid, expected) in [(200, 800), (700, 400)] {
            let changed = xml.replace("-600", &format!("-{paid}"));
            let b = tally::parse(&changed, cut).unwrap();
            assert_eq!(b.documents[0].balance, Decimal::from(expected));
        }
        let split = xml.replace("<AMOUNT>1000", "<AMOUNT>400").replace(
            "<BILLALLOCATIONS.LIST><BILLTYPE>New Ref</BILLTYPE><NAME>B",
            "</LEDGERENTRIES.LIST><LEDGERENTRIES.LIST><LEDGERNAME>Atlas</LEDGERNAME><AMOUNT>600</AMOUNT>\
             <BILLALLOCATIONS.LIST><BILLTYPE>New Ref</BILLTYPE><NAME>B",
        );
        let b = tally::parse(&split, cut).unwrap();
        assert_eq!((b.documents[0].total, b.documents[0].balance), (1000.into(), 400.into()));
    }

    /// A sale of 1,000 whose receipt of 400 bounced is open for 1,000; received again in part (250), for 750. What a
    /// supplier gave back of a payment is owed to it again in the same way.
    #[test]
    fn tally_reversals_take_back_what_they_settled() {
        let voucher = |kind: &str, party: &str, bill: &str, amount: &str| {
            format!(
                "<VOUCHER VCHTYPE=\"{kind}\"><DATE>20260501</DATE><VOUCHERNUMBER>{kind}</VOUCHERNUMBER>\
                 <PARTYLEDGERNAME>{party}</PARTYLEDGERNAME><LEDGERENTRIES.LIST><LEDGERNAME>{party}</LEDGERNAME>\
                 <AMOUNT>{amount}</AMOUNT><BILLALLOCATIONS.LIST><BILLTYPE>{bill}</BILLTYPE><NAME>47</NAME>\
                 <AMOUNT>{amount}</AMOUNT></BILLALLOCATIONS.LIST></LEDGERENTRIES.LIST></VOUCHER>"
            )
        };
        let open = |vouchers: &[String]| {
            let xml = format!("<ENVELOPE>{}</ENVELOPE>", vouchers.concat());
            let b = tally::parse(&xml, v::parse_date("2026-06-30").unwrap()).unwrap();
            b.documents.iter().map(|d| (d.total, d.balance)).collect::<Vec<_>>()
        };
        let sale = voucher("Sales", "Oasis", "New Ref", "-1000");
        let receipt = voucher("Receipt", "Oasis", "Agst Ref", "400");
        let bounced = voucher("Journal", "Oasis", "Agst Ref", "-400");
        let again = voucher("Receipt", "Oasis", "Agst Ref", "250");
        let d = |x: i64| Decimal::from(x);
        assert_eq!(open(&[sale.clone(), receipt.clone()]), [(d(1000), d(600))]);
        assert_eq!(open(&[sale.clone(), receipt.clone(), bounced.clone()]), [(d(1000), d(1000))]);
        assert_eq!(open(&[sale, receipt, bounced, again]), [(d(1000), d(750))]);
        let bill = voucher("Purchase", "Atlas", "New Ref", "500");
        let paid = voucher("Payment", "Atlas", "Agst Ref", "-500");
        let returned = voucher("Receipt", "Atlas", "Agst Ref", "500");
        assert_eq!(open(&[bill.clone(), paid.clone()]), [(d(500), d(0))]);
        assert_eq!(open(&[bill, paid, returned]), [(d(500), d(500))]);
    }

    #[test]
    fn a_tally_reference_falls_due_by_its_credit_period() {
        let day = |s: &str| v::parse_date(s).unwrap();
        let from = day("2026-01-31");
        for (period, due) in [
            ("30 Days", Some("2026-03-02")),
            ("0", Some("2026-01-31")),
            ("2 Weeks", Some("2026-02-14")),
            ("1 Month", Some("2026-02-28")),
            ("1 Year", Some("2027-01-31")),
            ("15-Mar-2026", Some("2026-03-15")),
            ("15-Mar-26", Some("2026-03-15")),
            ("2026-03-15", Some("2026-03-15")),
            ("", None),
            ("on delivery", None),
            ("99999999999 Days", None),
            ("20 Years", None),
            ("30-Jan-2026", None),
        ] {
            assert_eq!(tally::credit_due(from, period), due.map(day), "{period}");
        }
        assert_eq!(tally::credit_due(Date::MAX, "12 Months"), None);
        // The reference's own terms, else the party's; of two, the first one still open.
        let xml = r#"<ENVELOPE>
            <LEDGER NAME="Atlas"><PARENT>Sundry Creditors</PARENT><BILLCREDITPERIOD>60 Days</BILLCREDITPERIOD></LEDGER>
            <VOUCHER VCHTYPE="Purchase"><DATE>20260101</DATE><VOUCHERNUMBER>P1</VOUCHERNUMBER><PARTYLEDGERNAME>Atlas</PARTYLEDGERNAME>
                <LEDGERENTRIES.LIST><LEDGERNAME>Atlas</LEDGERNAME><AMOUNT>1000</AMOUNT>
                    <BILLALLOCATIONS.LIST><BILLTYPE>New Ref</BILLTYPE><NAME>A</NAME><BILLCREDITPERIOD>30 Days</BILLCREDITPERIOD><AMOUNT>400</AMOUNT></BILLALLOCATIONS.LIST>
                    <BILLALLOCATIONS.LIST><BILLTYPE>New Ref</BILLTYPE><NAME>B</NAME><AMOUNT>600</AMOUNT></BILLALLOCATIONS.LIST>
                </LEDGERENTRIES.LIST>
            </VOUCHER>
            <VOUCHER VCHTYPE="Payment"><DATE>20260201</DATE>
                <LEDGERENTRIES.LIST><LEDGERNAME>Atlas</LEDGERNAME><AMOUNT>-400</AMOUNT>
                    <BILLALLOCATIONS.LIST><BILLTYPE>Agst Ref</BILLTYPE><NAME>A</NAME><AMOUNT>-400</AMOUNT></BILLALLOCATIONS.LIST>
                </LEDGERENTRIES.LIST>
            </VOUCHER>
        </ENVELOPE>"#;
        for (cut, due) in [("2026-01-31", "2026-01-31"), ("2026-02-28", "2026-03-02")] {
            let b = tally::parse(xml, day(cut)).unwrap();
            assert_eq!(b.documents[0].due_date.as_deref(), Some(due), "{cut}");
        }
    }

    #[test]
    fn a_tally_date_with_a_multibyte_character_is_skipped() {
        let xml = "<ENVELOPE><TALLYMESSAGE><VOUCHER VCHTYPE=\"Sales\"><DATE>123é567</DATE></VOUCHER>\
                   </TALLYMESSAGE></ENVELOPE>";
        let cutover = Date::from_calendar_date(2026, time::Month::January, 1).unwrap();
        let _ = tally::parse(xml, cutover); // eight bytes, not eight digits: no panic
    }
}
