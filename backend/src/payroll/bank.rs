//! Paying salaries through the bank, and the ministry's view of the employer (docs/PAYROLL.md "Through the
//! bank"), over a bank connection's capabilities (docs/BANK-CONNECTORS.md "Capabilities"):
//! - `payroll_files`: an approved run's WPS salary information file (SIF) is sent for the bank to pay, and its
//!   processing followed;
//! - `wps_status`: the employer's WPS status by month, as the Ministry of Human Resources and Emiratisation
//!   (MOHRE) reports it, shown in the WPS monitor;
//! - `wage_verification`: the workers MOHRE lists for the employer, compared with the company's employees.
//!
//! Money moves, so: owners and admins only (API tokens with the `full` scope), an approved run only, never from
//! automation or the assistant (no tool; automation only asks how a file is doing), a confirmation that names the
//! bank's test environment or a live bank and must still match when sent, one instruction per run at a time. An
//! instruction's id is the idempotency key the bridge derives the bank's reference from; after a lost answer the
//! bank is asked first, and the same instruction goes again only when the bank has nothing under that key (a restored
//! backup keeps it, and a new connection to the same bank account takes the file over). The run's WPS file and its
//! bank file exclude each other, and recording its payment waits for the bank calls (the run's lease). The audit log
//! holds ids only.
use std::collections::{BTreeMap, HashSet};

use axum::extract::{Path, State};
use axum::{Json, Router, routing::get, routing::post, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

use super::{Employee, Run, load_employees, load_run, load_settings, sif, uae_now, update_settings, wps_account};
use crate::access::Area;
use crate::bankfeeds::{self, Offer};
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

const AAD: &str = "payroll_bank_files";
const CAPABILITIES: [&str; 3] = ["payroll_files", "wps_status", "wage_verification"];
/// A file's value date may be this far ahead.
const AHEAD_DAYS: i64 = 30;
/// Automation asks about a file again after this long, for this long. A file the bank does not list is sent again
/// only this long after it was last sent: a bank may take a moment to list a file it received.
const FOLLOW_MINUTES: i64 = 15;
const FOLLOW_DAYS: i64 = 30;

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "payroll_bank_files.data",
    aad: AAD,
    select: "SELECT id, data FROM payroll_bank_files WHERE company_id = $1",
    update: "UPDATE payroll_bank_files SET data = $2 WHERE id = $1",
}];

/// Payroll settings → Through the bank.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// The bank connection (Bank → Bank feeds).
    pub connection: Option<Uuid>,
    /// The account at the bank salaries are paid from (its id there).
    pub account: Option<String>,
    /// The employer's WPS registration number with MOHRE.
    pub registration_number: Option<String>,
    /// The employer's Emirates ID as registered with MOHRE.
    pub emirates_id: Option<String>,
}

/// What a sent file keeps (sealed): enough to send exactly the same instruction again.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct FileData {
    /// The idempotency key the bank knows the file by, when it is not the row's id: a restored backup renews ids and
    /// keeps the old one here (`backup::apply_rows`).
    #[serde(skip_serializing_if = "String::is_empty")]
    key: String,
    /// The bank connection it went through; another of the same provider, kind of bank and account takes over when
    /// that one is gone (the bank connected again, a restored backup).
    connection: Uuid,
    provider: String,
    account: String,
    sandbox: bool,
    value_date: String,
    purpose: String,
    file_name: String,
    content: String,
    reference: Option<String>,
    /// Why the bank or the bridge refused it: a code, never free text.
    code: Option<String>,
    records: Vec<Record>,
    by: String,
    checked_at: Option<String>,
}

/// The bank's word on one EDR record (`row` 1 is the run's first line).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Record {
    row: u32,
    status: String,
    code: Option<String>,
}

struct BankFile {
    id: Uuid,
    status: String,
    created_at: OffsetDateTime,
    /// When it last left for the bank.
    sent_at: OffsetDateTime,
    data: FileData,
}

pub(super) fn busy() -> AppError {
    AppError::conflict("bank_file_busy", "This run is being sent to the bank or checked; try again in a moment")
}

/// The run's lease: sending its file, asking about it, downloading its WPS file and recording its payment take it, so
/// none of them acts on a run another is changing (it could be paid twice).
pub(super) async fn lease(st: &AppState, run: Uuid) -> AppResult<crate::Lease> {
    crate::try_lock(&st.db, &format!("payroll-bank:{run}")).await?.ok_or_else(busy)
}

impl BankFile {
    fn key(&self) -> String {
        if self.data.key.is_empty() { self.id.to_string() } else { self.data.key.clone() }
    }
}

fn not_configured() -> AppError {
    AppError::conflict("bank_not_configured", "Choose the bank connection in Payroll → WPS settings → Through the bank")
}

// ---------------------------------------------------------------------------
// Settings and what the connection offers
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
#[serde(default)]
struct SettingsIn {
    connection: Option<Uuid>,
    account: Option<String>,
    registration_number: Option<String>,
    emirates_id: Option<String>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SettingsIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let clean = |s: Option<String>| s.map(|s| v::compact_upper(&s)).filter(|s| !s.is_empty());
    let bank = match req.connection {
        None => None,
        Some(connection) => {
            let offers = bankfeeds::offers(&st, &ctx).await?;
            let mut e = Errors::default();
            let offer = offers.iter().find(|o| o.feed == connection);
            match offer {
                None => e.add("connection", "invalid"),
                Some(o) if !CAPABILITIES.iter().any(|c| o.offers(c)) => e.add("connection", "not_supported"),
                _ => {}
            }
            let account = req.account.map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
            if let (Some(a), Some(o)) = (&account, offer) {
                match o.accounts.iter().find(|x| x.0 == *a) {
                    None => e.add("account", "invalid"),
                    // The WPS file is in AED.
                    Some(x) if !x.2.eq_ignore_ascii_case("AED") => e.add("account", "other_currency"),
                    _ => {}
                }
            }
            let s = Settings {
                connection: Some(connection),
                account,
                registration_number: clean(req.registration_number),
                emirates_id: clean(req.emirates_id),
            };
            e.opt(
                "registration_number",
                &s.registration_number,
                |r| r.len() <= 32 && r.bytes().all(|b| b.is_ascii_alphanumeric()),
                "invalid",
            );
            e.opt("emirates_id", &s.emirates_id, v::is_emirates_id, "invalid");
            e.finish()?;
            Some(s)
        }
    };
    update_settings(&st, &ctx, |s| s.bank = bank).await?;
    ctx.audit(&st.db, "payroll.bank_settings_updated", json!({})).await;
    Ok(Json(overview(&st, &ctx).await?))
}

async fn get_overview(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(overview(&st, &ctx).await?))
}

/// The settings, the connections that offer any of this, what the chosen one offers (hidden otherwise), and
/// the ministry's last answers.
async fn overview(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let settings = load_settings(st, ctx).await?.bank.unwrap_or_default();
    let (offers, error) = match bankfeeds::offers(st, ctx).await {
        Ok(o) => (o, None),
        // The bridge did not answer: the stored answers still show.
        Err(AppError::Api { code, .. }) => (Vec::new(), Some(code)),
        Err(e) => return Err(e),
    };
    let features = |o: &Offer| CAPABILITIES.iter().filter(|c| o.offers(c)).copied().collect::<Vec<_>>();
    let connections: Vec<Value> = offers
        .iter()
        .filter(|o| !features(o).is_empty())
        .map(|o| {
            let accounts: Vec<Value> =
                o.accounts.iter().map(|(id, name, cur)| json!({ "id": id, "name": name, "currency": cur })).collect();
            json!({ "id": o.feed, "provider": o.provider, "name": o.provider_name, "sandbox": o.sandbox, "features": features(o),
                    "accounts": accounts })
        })
        .collect();
    let current = settings.connection.and_then(|c| offers.iter().find(|o| o.feed == c));
    let (wps, workers) = match settings.connection {
        Some(c) => (
            bankfeeds::answer(st, ctx, c, "wps_status").await?,
            bankfeeds::answer(st, ctx, c, "wage_verification").await?,
        ),
        None => (None, None),
    };
    let wage_check = match workers {
        Some(a) => {
            let employees = load_employees(st, ctx).await?;
            let list = a.value["employees"].as_array().cloned().unwrap_or_default();
            Some(json!({ "checked_at": a.at, "items": compare(&list, &employees, crate::invoices::today()) }))
        }
        None => None,
    };
    Ok(json!({
        "settings": settings, "connections": connections, "error": error,
        "features": current.map(features).unwrap_or_default(), "sandbox": current.map(|o| o.sandbox),
        "wps_status": wps.map(|a| json!({ "checked_at": a.at, "months": months(&a.value) })),
        "wage_check": wage_check,
    }))
}

/// The ministry's WPS status by month (`YYYY-MM` → `{ status, date }`) and when it was asked, for the WPS
/// monitor; none until it was checked.
pub(crate) async fn ministry_months(
    st: &AppState,
    ctx: &CompanyCtx,
) -> AppResult<Option<(String, BTreeMap<String, Value>)>> {
    let Some(c) = load_settings(st, ctx).await?.bank.and_then(|b| b.connection) else { return Ok(None) };
    let Some(a) = bankfeeds::answer(st, ctx, c, "wps_status").await? else { return Ok(None) };
    let by_month =
        months(&a.value).into_iter().map(|m| (m["month"].as_str().unwrap_or_default().to_string(), m)).collect();
    Ok(Some((a.at, by_month)))
}

/// The ministry's months as shown: `YYYY-MM`, a short lower-case status word and a date, whatever a bridge (the
/// operator's, or a company's own) sent.
fn months(answer: &Value) -> Vec<Value> {
    answer["months"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let month = m["month"].as_str().filter(|s| s.len() == 7 && v::parse_date(&format!("{s}-01")).is_some())?;
            let status = m["status"]
                .as_str()
                .filter(|s| (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))?;
            let date = m["date"].as_str().filter(|d| v::parse_date(d).is_some());
            Some(json!({ "month": month, "status": status, "date": date }))
        })
        .take(120)
        .collect()
}

// ---------------------------------------------------------------------------
// The ministry's answers
// ---------------------------------------------------------------------------

/// The configured connection and the employer as the ministry knows it.
async fn employer(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Uuid, Value)> {
    let s = load_settings(st, ctx).await?.bank.unwrap_or_default();
    match (s.connection, s.registration_number, s.emirates_id) {
        (Some(c), Some(r), Some(e)) => Ok((c, json!({ "registration_number": r, "emirates_id": e }))),
        _ => Err(not_configured()),
    }
}

async fn check(st: &AppState, ctx: &CompanyCtx, capability: &'static str) -> AppResult<Value> {
    ctx.require(Role::Admin)?;
    // Banks limit calls an hour, and a worker list may take several.
    st.guard.hit(&format!("payroll-mohre:{}", ctx.id), 20, 3600).await?;
    let (connection, body) = employer(st, ctx).await?;
    bankfeeds::capability(st, ctx, connection, capability, capability, body, true).await?;
    ctx.audit(&st.db, "payroll.ministry_checked", json!({ "check": capability, "connection_id": connection })).await;
    overview(st, ctx).await
}

async fn check_wps(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(check(&st, &ctx, "wps_status").await?))
}

async fn check_employees(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    Ok(Json(check(&st, &ctx, "wage_verification").await?))
}

/// The ministry's workers against the company's employees today: `missing` (listed by the ministry, not
/// employed here: unknown, or left), `extra` (employed here, not listed as active there) and `wage` (the wage
/// registered there differs from the fixed monthly pay here). Matched on the Emirates ID.
fn compare(workers: &[Value], employees: &[Employee], today: Date) -> Vec<Value> {
    let id_of = |s: &str| Some(s.chars().filter(char::is_ascii_digit).collect::<String>()).filter(|x| x.len() == 15);
    let eid_of = |w: &Value| w["emirates_id"].as_str().and_then(id_of);
    let staff: Vec<(Option<String>, &Employee)> =
        employees.iter().map(|e| (e.data.emirates_id.as_deref().and_then(id_of), e)).collect();
    let inactive: HashSet<String> = workers.iter().filter(|w| w["active"] == false).filter_map(eid_of).collect();
    let mut out = Vec::new();
    let mut listed = HashSet::new();
    for w in workers.iter().filter(|w| w["active"] != false) {
        let eid = eid_of(w);
        if eid.as_ref().is_some_and(|x| !listed.insert(x.clone())) {
            continue; // listed twice
        }
        // Someone hired again has a record of each service: the one of today, else the last one.
        let records = staff.iter().filter(|(id, _)| eid.is_some() && *id == eid).map(|(_, e)| *e);
        let person = records.max_by_key(|e| {
            (e.data.active_in(today, today).is_some(), v::parse_date(&e.data.joining_date).unwrap_or(Date::MIN))
        });
        let active = person.is_some_and(|e| e.data.active_in(today, today).is_some());
        match person {
            Some(e) if active => {
                let wage = w["wage"].as_str().and_then(|x| x.parse::<Decimal>().ok());
                let here = e.data.on(today).fixed();
                if let Some(wage) = wage.filter(|x| *x != here) {
                    out.push(json!({ "kind": "wage", "employee_id": e.id, "name": e.data.name,
                                     "ministry": crate::calc::round2(wage), "app": here }));
                }
            }
            _ => out.push(json!({
                "kind": "missing", "emirates_id": eid,
                "unified_number": w["unified_number"].as_str().filter(|n| n.len() <= 32 && n.bytes().all(|b| b.is_ascii_alphanumeric())),
                "employee_id": person.map(|e| e.id), "name": person.map(|e| &e.data.name),
                "end_date": person.and_then(|e| e.data.end_date.as_deref()),
            })),
        }
    }
    for (eid, e) in staff.iter().filter(|(_, e)| e.data.active_in(today, today).is_some()) {
        if eid.as_ref().is_some_and(|x| listed.contains(x)) {
            continue;
        }
        let reason = match (eid, eid.as_ref().is_some_and(|x| inactive.contains(x))) {
            (None, _) => "no_emirates_id",
            (_, true) => "inactive",
            _ => "not_listed",
        };
        out.push(json!({ "kind": "extra", "employee_id": e.id, "name": e.data.name, "reason": reason }));
    }
    out
}

// ---------------------------------------------------------------------------
// Payroll files
// ---------------------------------------------------------------------------

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<BankFile> {
    let id: Uuid = r.get("id");
    Ok(BankFile {
        id,
        status: r.get("status"),
        created_at: r.get("created_at"),
        sent_at: r.get("sent_at"),
        data: open_doc(&ctx.dek, AAD, id, r.get::<Vec<u8>, _>("data").as_slice())?,
    })
}

/// The run's latest file, and whether it is the live one (not rejected).
async fn latest(st: &AppState, ctx: &CompanyCtx, run: Uuid) -> AppResult<Option<BankFile>> {
    sqlx::query(
        "SELECT id, status, created_at, sent_at, data FROM payroll_bank_files WHERE company_id = $1 AND run_id = $2 \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(ctx.id)
    .bind(run)
    .fetch_optional(&st.db)
    .await?
    .map(|r| decode(ctx, &r))
    .transpose()
}

/// Writes the file back under the company key this request holds (`begin`: never across a key rotation, whose data
/// would be unreadable); refused, the file stays as stored, to ask the bank about again.
async fn save(st: &AppState, ctx: &CompanyCtx, f: &BankFile) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query(
        "UPDATE payroll_bank_files SET status = $3, data = $4, updated_at = now() WHERE id = $1 AND company_id = $2",
    )
    .bind(f.id)
    .bind(ctx.id)
    .bind(&f.status)
    .bind(seal_doc(&ctx.dek, AAD, f.id, &f.data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Audits what the bank's answer changed of a file: ids and the status words only.
async fn audit_status(st: &AppState, ctx: &CompanyCtx, run: Uuid, f: &BankFile, was: &str) {
    if f.status != was {
        let details = json!({ "run_id": run, "file_id": f.id, "status": f.status, "from": was });
        ctx.audit(&st.db, "payroll.bank_file_status", details).await;
    }
}

/// Whether the bank has, or may have, a file of the run (one not rejected).
pub(super) async fn with_bank(st: &AppState, ctx: &CompanyCtx, run: Uuid) -> AppResult<bool> {
    Ok(latest(st, ctx, run).await?.is_some_and(|f| f.status != "rejected"))
}

/// The connection a sent file goes on through: its own while it takes salary files, else one of the same provider and
/// kind of bank (sandbox or live) that lists its account. The file keeps its key, so the bank knows it as before.
async fn route(st: &AppState, ctx: &CompanyCtx, f: &mut BankFile) -> AppResult<Offer> {
    let d = &f.data;
    let fits = |o: &Offer| o.offers("payroll_files") && o.provider == d.provider && o.sandbox == d.sandbox;
    let offers = bankfeeds::offers(st, ctx).await?;
    let offer = match offers.iter().find(|o| o.feed == d.connection && fits(o)) {
        Some(o) => o,
        None => offers.iter().find(|o| fits(o) && o.accounts.iter().any(|a| a.0 == d.account)).ok_or_else(|| {
            AppError::conflict("not_supported", "No bank connection reaches this file's bank account now")
        })?,
    };
    f.data.connection = offer.feed;
    Ok(offer.clone())
}

/// A file as the run shows it: rows of the bank's records named by the run's lines (the SIF's order).
fn file_json(run: &Run, f: &BankFile) -> Value {
    let records: Vec<Value> = f
        .data
        .records
        .iter()
        .map(|r| {
            let line = (r.row as usize).checked_sub(1).and_then(|i| run.data.lines.get(i));
            json!({ "row": r.row, "status": r.status, "code": r.code,
                    "employee_id": line.map(|l| l.employee_id), "name": line.map(|l| &l.name) })
        })
        .collect();
    json!({
        "id": f.id, "status": f.status, "reference": f.data.reference, "code": f.data.code, "sandbox": f.data.sandbox,
        "provider": f.data.provider, "account": f.data.account, "value_date": f.data.value_date, "by": f.data.by,
        "sent_at": rfc3339(f.created_at), "checked_at": f.data.checked_at, "records": records,
    })
}

/// The run's latest file for the run's page; null before any.
pub(super) async fn for_run(st: &AppState, ctx: &CompanyCtx, run: &Run) -> AppResult<Value> {
    Ok(latest(st, ctx, run.id).await?.map_or(Value::Null, |f| file_json(run, &f)))
}

/// The bridge's answer on a file, kept within bounds (an operator's or a company's own bridge answers).
fn apply(f: &mut BankFile, v: &Value) {
    let short =
        |x: &Value| x.as_str().filter(|s| s.len() <= 64 && !s.chars().any(char::is_control)).map(str::to_string);
    if let Some(s) = v["status"].as_str().filter(|s| ["processing", "completed", "partial", "rejected"].contains(s)) {
        f.status = s.into();
    }
    f.data.reference = short(&v["reference"]).or(f.data.reference.take());
    f.data.code = short(&v["code"]);
    f.data.records = v["records"]
        .as_array()
        .into_iter()
        .flatten()
        .take(10_000)
        .filter_map(|r| {
            Some(Record {
                row: u32::try_from(r["row"].as_u64()?).ok()?,
                status: r["status"].as_str().filter(|s| ["completed", "rejected", "processing"].contains(s))?.into(),
                code: short(&r["code"]),
            })
        })
        .collect();
    f.data.checked_at = Some(rfc3339(OffsetDateTime::now_utc()));
}

#[derive(Deserialize)]
struct SubmitIn {
    /// The day the bank pays: today (UAE) by default, at most 30 days ahead.
    value_date: Option<String>,
    /// What the member confirmed: `sandbox` (the bank's test environment) or `live`.
    mode: String,
    /// The unanswered file the member confirmed sending again (required for it); unsaid, a new instruction.
    file_id: Option<Uuid>,
    /// The bank connection and its account (the account's id at that bank) the confirmation of a new instruction named:
    /// an account id is the bank's own, so two connections may both have `acc-aed`.
    connection: Option<Uuid>,
    account: Option<String>,
}

fn file_changed() -> AppError {
    AppError::conflict(
        "bank_file_changed",
        "The run's bank file or payroll account changed meanwhile: review and confirm again",
    )
}

async fn submit(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<SubmitIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    st.guard.hit(&format!("payroll-bank:{}", ctx.id), 30, 3600).await?;
    let lease = lease(&st, id).await?;
    let res = submit_locked(&st, &ctx, id, req).await;
    lease.release().await; // on errors too
    res.map(Json)
}

/// The connection's offer when it takes salary files, and the member confirmed the kind of bank it is now.
async fn confirmed(st: &AppState, ctx: &CompanyCtx, connection: Uuid, mode: &str) -> AppResult<Offer> {
    let offer = bankfeeds::offers(st, ctx)
        .await?
        .into_iter()
        .find(|o| o.feed == connection && o.offers("payroll_files"))
        .ok_or_else(|| AppError::conflict("not_supported", "This bank connection does not take payroll files"))?;
    if mode != if offer.sandbox { "sandbox" } else { "live" } {
        return Err(AppError::conflict("bank_mode_changed", "The bank connection changed; confirm again"));
    }
    Ok(offer)
}

async fn submit_locked(st: &AppState, ctx: &CompanyCtx, id: Uuid, req: SubmitIn) -> AppResult<Value> {
    let run = load_run(st, ctx, id).await?;
    let live = latest(st, ctx, id).await?.filter(|f| f.status != "rejected");
    if let Some(f) = &live
        && f.status != "unknown"
    {
        return Ok(file_json(&run, f)); // with the bank already: no second instruction for the run
    }
    // Paid meanwhile (by hand, say), a file not answered could still reach the bank and pay twice.
    if run.status != "approved" {
        return Err(AppError::conflict("not_approved", "Only an approved run that is not paid yet goes to the bank"));
    }
    // What was confirmed is what stands: a resend names the waiting file, a new file names none. A resend confirmed for
    // a file the bank has since refused (or another one) never becomes a new instruction of another day or account, and
    // a new file confirmed before another member's file went unanswered never sends that one (its day, its account).
    if req.file_id != live.as_ref().map(|f| f.id) {
        return Err(file_changed());
    }
    if let Some(mut f) = live {
        // Sent and not answered: the bank may have it all the same, so it is asked first. The same instruction (same
        // key, same kind of bank) goes again only when the bank has nothing under that key a while after it was sent.
        let offer = route(st, ctx, &mut f).await?;
        if req.mode != if offer.sandbox { "sandbox" } else { "live" } {
            return Err(AppError::conflict("bank_mode_changed", "The bank connection changed; confirm again"));
        }
        let key = json!({ "idempotency_key": f.key() });
        let v = bankfeeds::capability(st, ctx, offer.feed, "payroll_files", "payroll_files/status", key, false).await?;
        if v["status"] == "not_found" && OffsetDateTime::now_utc() - f.sent_at >= Duration::minutes(FOLLOW_MINUTES) {
            sqlx::query("UPDATE payroll_bank_files SET sent_at = now() WHERE id = $1 AND company_id = $2")
                .bind(f.id)
                .bind(ctx.id)
                .execute(&st.db)
                .await?;
            return send(st, ctx, &run, f, false).await;
        }
        let was = f.status.clone();
        apply(&mut f, &v);
        save(st, ctx, &f).await?;
        audit_status(st, ctx, run.id, &f, &was).await;
        if f.status == "unknown" {
            return Err(AppError::conflict(
                "bank_file_unconfirmed",
                "The bank does not list this file yet; ask again in a few minutes",
            ));
        }
        return Ok(file_json(&run, &f));
    }
    if super::sif_downloaded(st, ctx, &run).await? {
        return Err(AppError::conflict(
            "sif_downloaded",
            "This run's WPS file was downloaded, so it may be paid with that file: it is not sent through the bank as \
             well. Pay it with the file and mark the run paid",
        ));
    }
    let settings = load_settings(st, ctx).await?;
    if settings.validate().is_err() {
        return Err(AppError::conflict("payroll_settings_missing", "Add the employer WPS details in payroll settings"));
    }
    let bank = settings.bank.clone().unwrap_or_default();
    let (Some(connection), Some(account)) = (bank.connection, bank.account) else { return Err(not_configured()) };
    if req.connection.is_some_and(|c| c != connection) || req.account.as_ref().is_some_and(|a| *a != account) {
        return Err(file_changed());
    }
    // The member confirmed a test or a live bank: it must still be the one the file goes to.
    let offer = confirmed(st, ctx, connection, &req.mode).await?;
    if !offer.accounts.iter().any(|a| a.0 == account && a.2.eq_ignore_ascii_case("AED")) {
        return Err(not_configured());
    }
    let today = crate::invoices::today();
    let value_date = match req.value_date.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        None => today,
        Some(d) => v::parse_date(d).ok_or_else(|| AppError::field("value_date", "invalid_date"))?,
    };
    if value_date < today || value_date > today + Duration::days(AHEAD_DAYS) {
        return Err(AppError::field("value_date", "out_of_range"));
    }
    // The day the bank pays is the day the payment is booked: what the books would refuse then never leaves.
    let closed = crate::filings::closed_to_money(&st.db, ctx.id, false).await?;
    let lent = super::loans::payable_from(st, ctx, &run).await?;
    let from = crate::filings::first_open_day(&closed, lent.map_or(value_date, |d| d.max(value_date)));
    if from > value_date {
        return Err(AppError::conflict(
            "pays_too_early",
            format!(
                "The books take this payment from {from}: before it, a loan or advance it recovers was not paid out yet or \
                 the period is closed. Choose that day or a later one"
            ),
        ));
    }
    // What the bank checks too: an IBAN (or an exchange house's salary card) per line, nothing negative.
    let mut e = Errors::default();
    for (i, l) in run.data.lines.iter().enumerate() {
        if !wps_account(&l.iban) {
            e.add(format!("lines.{i}.iban"), "invalid_iban");
        }
        let (fixed, variable) = l.sif_amounts();
        if fixed < Decimal::ZERO || variable < Decimal::ZERO {
            e.add(format!("lines.{i}"), "negative");
        }
    }
    e.finish()?;
    if !run.data.lines.iter().any(|l| l.sif_amounts().0 + l.sif_amounts().1 > Decimal::ZERO) {
        return Err(AppError::conflict("nothing_to_pay", "This run pays nobody"));
    }
    let (content, file_name) = sif(&settings, run.month, &run.salary_lines(), uae_now());
    // The exact file the bank gets, kept (Tax archive → Bank files) before it is stored to send: nothing goes
    // without it.
    let archived = ("payroll_run", run.id);
    crate::files::archive_bank_file(st, ctx, &file_name, content.as_bytes(), "text/plain", archived).await?;
    let f = BankFile {
        id: Uuid::now_v7(),
        status: "unknown".into(),
        created_at: OffsetDateTime::now_utc(),
        sent_at: OffsetDateTime::now_utc(),
        data: FileData {
            connection,
            provider: offer.provider,
            account,
            sandbox: offer.sandbox,
            value_date: value_date.to_string(),
            purpose: if run.kind == "settlement" { "end_of_service" } else { "salary" }.into(),
            file_name,
            content,
            by: ctx.auth.name.clone(),
            ..Default::default()
        },
    };
    // Kept before it leaves: a lost answer leaves an instruction to ask about, never a forgotten payment.
    let mut tx = ctx.begin(&st.db).await?;
    let stored = sqlx::query(
        "INSERT INTO payroll_bank_files (id, company_id, run_id, status, created_by, created_at, sent_at, data) \
         VALUES ($1, $2, $3, 'unknown', $4, $5, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(f.id)
    .bind(ctx.id)
    .bind(run.id)
    .bind(ctx.auth.user_id)
    .bind(f.created_at)
    .bind(seal_doc(&ctx.dek, AAD, f.id, &f.data))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if stored.rows_affected() == 0 {
        return Err(busy()); // another one for this run was stored meanwhile
    }
    send(st, ctx, &run, f, true).await
}

/// Sends a stored file (again, under its own key). `fresh`: never sent before, so a failure before the request
/// left removes it, and a refusal means nothing was paid.
async fn send(st: &AppState, ctx: &CompanyCtx, run: &Run, mut f: BankFile, fresh: bool) -> AppResult<Value> {
    let d = &f.data;
    let body = json!({ "idempotency_key": f.key(), "account": d.account, "value_date": d.value_date, "purpose": d.purpose,
                       "file_name": d.file_name, "content": d.content });
    match bankfeeds::capability(st, ctx, d.connection, "payroll_files", "payroll_files", body, false).await {
        Ok(v) => apply(&mut f, &v),
        // Sent, and no answer: it stays `unknown` until the bank is asked.
        Err(AppError::Api { code: "bank_unavailable", .. }) => {
            f.data.checked_at = Some(rfc3339(OffsetDateTime::now_utc()));
        }
        // The bridge or the bank refused a first send: nothing was paid. A copy sent again stays as it was when refused:
        // the refusal may be the bank's answer to a duplicate of the first, which it may have paid.
        Err(AppError::Api { code, .. }) if fresh && code.starts_with("bank_") => {
            f.status = "rejected".into();
            f.data.code = Some(code.into());
            f.data.checked_at = Some(rfc3339(OffsetDateTime::now_utc()));
        }
        // A first one that never left: nothing to keep. A copy the bank refused stays as it was; its attempt is audited.
        Err(e) => {
            if fresh {
                sqlx::query("DELETE FROM payroll_bank_files WHERE id = $1 AND company_id = $2 AND status = 'unknown'")
                    .bind(f.id)
                    .bind(ctx.id)
                    .execute(&st.db)
                    .await?;
            } else if let AppError::Api { code, .. } = &e
                && code.starts_with("bank_")
            {
                let details = json!({ "run_id": run.id, "file_id": f.id, "status": f.status, "refused": code });
                ctx.audit(&st.db, "payroll.bank_file_sent", details).await;
            }
            return Err(e);
        }
    }
    save(st, ctx, &f).await?;
    ctx.audit(&st.db, "payroll.bank_file_sent", json!({ "run_id": run.id, "file_id": f.id, "status": f.status })).await;
    Ok(file_json(run, &f))
}

async fn status(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    st.guard.hit(&format!("payroll-bank:{}", ctx.id), 30, 3600).await?;
    let lease = lease(&st, id).await?;
    let res = async {
        let run = load_run(&st, &ctx, id).await?;
        let f = latest(&st, &ctx, id).await?.ok_or_else(AppError::not_found)?;
        follow(&st, &ctx, &run, f).await
    }
    .await;
    lease.release().await; // on errors too
    res.map(Json)
}

/// Asks the bank about a file not final yet (an answer that does not come leaves it as it was).
async fn follow(st: &AppState, ctx: &CompanyCtx, run: &Run, mut f: BankFile) -> AppResult<Value> {
    if !matches!(f.status.as_str(), "unknown" | "processing") {
        return Ok(file_json(run, &f));
    }
    let body = json!({ "idempotency_key": f.key() });
    let feed = route(st, ctx, &mut f).await?.feed;
    let answer = bankfeeds::capability(st, ctx, feed, "payroll_files", "payroll_files/status", body, false).await;
    let was = f.status.clone();
    let mut out = match answer {
        Ok(v) => {
            apply(&mut f, &v);
            Value::Null
        }
        // The bank does not know it (an answer lost before it arrived) or did not answer: as it was.
        Err(AppError::Api { code, .. }) if code.starts_with("bank_") => {
            f.data.checked_at = Some(rfc3339(OffsetDateTime::now_utc()));
            json!(code)
        }
        Err(e) => return Err(e),
    };
    save(st, ctx, &f).await?;
    audit_status(st, ctx, run.id, &f, &was).await;
    let mut j = file_json(run, &f);
    if !out.is_null() {
        j["error"] = out.take();
    }
    Ok(j)
}

/// When a member opens the company: files the bank has not finished with, asked about again every 15 minutes
/// for 30 days. Only for members who reach payroll and the bank; never sends anything.
pub(crate) async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    if ctx.role < Role::Admin || !ctx.reaches(Area::Payroll, false) || !ctx.reaches(Area::Bank, false) {
        return Ok(json!({}));
    }
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT run_id FROM payroll_bank_files WHERE company_id = $1 AND status IN ('unknown', 'processing') \
         AND updated_at < now() - make_interval(mins => $2) AND created_at > now() - make_interval(days => $3)",
    )
    .bind(ctx.id)
    .bind(FOLLOW_MINUTES as i32)
    .bind(FOLLOW_DAYS as i32)
    .fetch_all(&st.db)
    .await?;
    let mut checked = 0;
    for run in due {
        let Some(lease) = crate::try_lock(&st.db, &format!("payroll-bank:{run}")).await? else { continue };
        let res = async {
            let r = load_run(st, ctx, run).await?;
            let Some(f) = latest(st, ctx, run).await? else { return Ok(()) };
            follow(st, ctx, &r, f).await.map(|_| ())
        }
        .await;
        lease.release().await;
        // One bank not answering does not stop the others; the file keeps its state.
        if res.is_ok() {
            checked += 1;
        }
    }
    Ok(json!({ "checked": checked }))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/payroll/bank", get(get_overview))
        .route("/api/companies/{cid}/payroll/bank/settings", put(put_settings))
        .route("/api/companies/{cid}/payroll/bank/wps-status", post(check_wps))
        .route("/api/companies/{cid}/payroll/bank/employees", post(check_employees))
        .route("/api/companies/{cid}/payroll/runs/{id}/bank/submit", post(submit))
        .route("/api/companies/{cid}/payroll/runs/{id}/bank/status", post(status))
}

/// The fuzz target (`fuzz.rs`): any bridge answer applied to a file keeps our own words and bounded fields, and
/// compares as a worker list without panicking.
#[cfg(test)]
pub(crate) fn fuzz_answer(v: &Value) {
    let mut f = BankFile {
        id: Uuid::nil(),
        status: "unknown".into(),
        created_at: OffsetDateTime::UNIX_EPOCH,
        sent_at: OffsetDateTime::UNIX_EPOCH,
        data: FileData::default(),
    };
    apply(&mut f, v);
    assert!(["unknown", "processing", "completed", "partial", "rejected"].contains(&f.status.as_str()));
    assert!(f.data.reference.as_deref().is_none_or(|r| r.len() <= 64));
    assert!(f.data.code.as_deref().is_none_or(|c| c.len() <= 64));
    assert!(f.data.records.len() <= 10_000);
    assert!(f.data.records.iter().all(|r| ["completed", "rejected", "processing"].contains(&r.status.as_str())));
    let staff = [Employee {
        id: Uuid::nil(),
        data: super::EmployeeData {
            name: "A".into(),
            emirates_id: Some("784199012345671".into()),
            joining_date: "2024-01-01".into(),
            ..Default::default()
        },
    }];
    assert!(months(v).iter().all(|m| m["month"].as_str().is_some_and(|s| s.len() == 7)));
    let list = v["employees"].as_array().cloned().unwrap_or_default();
    let today = Date::from_calendar_date(2026, time::Month::December, 14).expect("a date");
    for i in compare(&list, &staff, today) {
        assert!(["missing", "extra", "wage"].contains(&i["kind"].as_str().unwrap_or_default()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payroll::EmployeeData;
    use time::macros::date;

    fn person(name: &str, eid: Option<&str>, basic: i64, end: Option<&str>) -> Employee {
        Employee {
            id: Uuid::new_v4(),
            data: EmployeeData {
                name: name.into(),
                emirates_id: eid.map(str::to_string),
                joining_date: "2024-01-01".into(),
                end_date: end.map(str::to_string),
                basic: Decimal::from(basic),
                housing: Decimal::from(1000),
                ..Default::default()
            },
        }
    }

    #[test]
    fn the_ministrys_list_against_the_employees() {
        let today = date!(2026 - 12 - 14);
        let staff = [
            person("Asha", Some("784-1990-1234567-1"), 7000, None),
            person("Bilal", Some("784199012345672"), 5000, None),
            person("Chen", None, 4000, None),
            person("Dana", Some("784199012345673"), 4000, Some("2026-10-31")),
            person("Eli", Some("784199012345674"), 4000, None),
        ];
        let workers = [
            // Asha: 8,000 registered, 7,000 + 1,000 here: the same.
            json!({ "emirates_id": "784199012345671", "active": true, "wage": "8000.00" }),
            // Bilal: 6,500 there, 6,000 here.
            json!({ "emirates_id": "784199012345672", "active": true, "wage": "6500.00" }),
            json!({ "emirates_id": "784199012345672", "active": true, "wage": "6500.00" }),
            // Dana left here, still listed there; someone unknown here.
            json!({ "emirates_id": "784199012345673", "active": true }),
            json!({ "emirates_id": "784199012345679", "unified_number": "61234567", "active": true }),
            // Eli is no longer active there.
            json!({ "emirates_id": "784199012345674", "active": false }),
        ];
        let items = compare(&workers, &staff, today);
        let kinds: Vec<(&str, Option<&str>)> =
            items.iter().map(|i| (i["kind"].as_str().unwrap(), i["name"].as_str())).collect();
        assert_eq!(
            kinds,
            [
                ("wage", Some("Bilal")),
                ("missing", Some("Dana")),
                ("missing", None),
                ("extra", Some("Chen")),
                ("extra", Some("Eli"))
            ]
        );
        assert_eq!((items[0]["ministry"].as_str(), items[0]["app"].as_str()), (Some("6500.00"), Some("6000")));
        assert_eq!(items[1]["end_date"], "2026-10-31");
        assert_eq!(items[2]["unified_number"], "61234567");
        assert_eq!(
            (items[3]["reason"].as_str(), items[4]["reason"].as_str()),
            (Some("no_emirates_id"), Some("inactive"))
        );
        assert!(compare(&[], &[], today).is_empty());
        // Fahd left in August and came back in October: the wage is compared with the record of today, though the older one
        // comes first; before he came back, the last one says when he left.
        let fahd = |basic, from: &str, end| {
            let mut e = person("Fahd", Some("784199012345675"), basic, end);
            e.data.joining_date = from.into();
            e
        };
        let staff = [fahd(5000, "2023-01-01", Some("2026-08-31")), fahd(7000, "2026-10-01", None)];
        let listed = [json!({ "emirates_id": "784199012345675", "active": true, "wage": "8500.00" })];
        let items = compare(&listed, &staff, today);
        assert_eq!((items.len(), &items[0]["kind"], &items[0]["app"]), (1, &json!("wage"), &json!("8000")));
        let items = compare(&listed, &staff, date!(2026 - 09 - 15));
        assert_eq!((items.len(), &items[0]["kind"]), (1, &json!("missing")));
    }

    #[test]
    fn answers_stay_within_bounds() {
        let mut f = BankFile {
            id: Uuid::nil(),
            status: "unknown".into(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            sent_at: OffsetDateTime::UNIX_EPOCH,
            data: FileData::default(),
        };
        apply(
            &mut f,
            &json!({ "status": "partial", "reference": "ABCDEFGH23456789", "records": [
            { "row": 2, "status": "rejected", "code": "INVALID_IBAN" }, { "row": -1, "status": "completed" },
            { "row": 3, "status": "<script>" }] }),
        );
        assert_eq!((f.status.as_str(), f.data.reference.as_deref()), ("partial", Some("ABCDEFGH23456789")));
        assert_eq!(f.data.records, [Record { row: 2, status: "rejected".into(), code: Some("INVALID_IBAN".into()) }]);
        let m = months(&json!({ "months": [{ "month": "2026-05", "status": "paid", "date": "2026-06-01" },
            { "month": "2026-13", "status": "paid" }, { "month": "2026-04", "status": "<b>x</b>" }, { "month": 202603 }] }));
        assert_eq!(m, [json!({ "month": "2026-05", "status": "paid", "date": "2026-06-01" })]);
        apply(&mut f, &json!({ "status": "paid_twice", "reference": "x".repeat(65) }));
        assert_eq!(
            (f.status.as_str(), f.data.reference.as_deref()),
            ("partial", Some("ABCDEFGH23456789")),
            "unknown words change nothing"
        );
    }
}
