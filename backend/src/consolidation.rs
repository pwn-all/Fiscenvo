//! Group consolidation: profit and loss, balance sheet and trial balance across several companies of
//! one user, in AED, with intercompany sales and balances eliminated (docs/CONSOLIDATION.md).
//!
//! A group is the user's own view, sealed with a key derived from the user's secret. Every report
//! opens each member company with that user's own membership key, so a group never reaches a
//! company the user cannot already read, and the server alone can read neither. A group with a Tax
//! Group is kept by its companies instead (`tax_group_records`, sealed with each company's key and in
//! its backups: the Parent's the whole group, the others' their own part), so what it filed outlives
//! any one user's key (CT Law Art. 56).
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::Date;
use uuid::Uuid;

use crate::auth::Auth;
use crate::company::{CompanyCtx, Role};
use crate::crypto::{self, Secret32};
use crate::error::{AppError, AppResult};
use crate::ledger::{self, AccountType, Basis, Books, Posting, acct};
use crate::tax_group::{self, TaxGroup};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, invoices};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct GroupData {
    pub name: String,
    pub companies: Vec<Uuid>,
    /// Month the group's financial year ends (1–12), for current-year earnings on the balance sheet.
    pub year_end_month: u8,
    /// The group files Corporate Tax as one Tax Group (docs/CORPORATE-TAX.md, "Tax Groups").
    pub tax_group: Option<TaxGroup>,
}

fn group_key(auth: &Auth) -> Secret32 {
    crypto::hkdf32(auth.secret.as_ref(), b"einvoicing", format!("consolidation-groups:{}", auth.user_id).as_bytes())
}

fn aad(id: Uuid) -> Vec<u8> {
    format!("consolidation_groups:{id}").into_bytes()
}

/// Groups belong to a browser session: an API token only ever reaches its own company.
pub(crate) fn session_only(auth: &Auth) -> AppResult<()> {
    if auth.token.is_some() { Err(AppError::forbidden()) } else { Ok(()) }
}

async fn load_groups(st: &AppState, auth: &Auth) -> AppResult<Vec<(Uuid, GroupData)>> {
    let key = group_key(auth);
    let rows = sqlx::query("SELECT id, sealed FROM consolidation_groups WHERE user_id = $1 ORDER BY created_at")
        .bind(auth.user_id)
        .fetch_all(&st.db)
        .await?;
    // A group sealed under a key the user no longer has (access recovered with a new key) is skipped.
    let mut out: Vec<(Uuid, GroupData)> = rows
        .iter()
        .filter_map(|r| {
            let id: Uuid = r.get("id");
            let plain = crypto::decrypt(&key, &aad(id), r.get::<Vec<u8>, _>("sealed").as_slice()).ok()?;
            Some((id, serde_json::from_slice(&plain).ok()?))
        })
        .collect();
    let owned = owned(st, auth).await?;
    let kept: Vec<(Uuid, Uuid, Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT group_id, id, company_id, data FROM tax_group_records WHERE company_id = ANY($1) ORDER BY group_id, company_id",
    )
    .bind(&owned)
    .fetch_all(&st.db)
    .await?;
    let mut groups: Vec<Uuid> = kept.iter().map(|k| k.0).collect();
    groups.dedup();
    for gid in &groups {
        let rows: Vec<_> = kept.iter().filter(|k| k.0 == *gid).map(|k| (k.1, k.2, k.3.clone())).collect();
        if let Some(g) = open_kept(st, auth, &rows, &owned).await? {
            match out.iter_mut().find(|x| x.0 == *gid) {
                Some(x) => x.1 = g,
                None => out.push((*gid, g)),
            }
        }
    }
    // A Tax Group defined before its members kept it moves to them now (the server holds neither key). One the user can no
    // longer write to every member stays where it is until then.
    for (id, g) in out.iter().filter(|(id, g)| g.tax_group.is_some() && !groups.contains(id)) {
        if let Err(e) = update_locked(st, auth, *id, &version(g), None, |_| Ok(())).await {
            tracing::warn!("tax group {id} not moved to its members: {e:?}");
        }
    }
    Ok(out)
}

/// The companies this user owns and holds the key of: a group its members keep is theirs to work with.
async fn owned(st: &AppState, auth: &Auth) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT company_id FROM memberships WHERE user_id = $1 AND role = 'owner' AND wrapped_dek IS NOT NULL",
    )
    .bind(auth.user_id)
    .fetch_all(&st.db)
    .await?)
}

const RECORDS: &str = "tax_group_records";

/// The group as its Parent keeps it (`tax_group::kept_by`), from `rows` (record id, company, sealed). None unless the
/// user owns every member and each keeps its record of the group (a copy restored from a backup has none of them).
/// Another company's record is only its own part of the group.
async fn open_kept(
    st: &AppState,
    auth: &Auth,
    rows: &[(Uuid, Uuid, Vec<u8>)],
    owned: &[Uuid],
) -> AppResult<Option<GroupData>> {
    for (id, company, data) in rows.iter().filter(|r| owned.contains(&r.1)) {
        let Ok(ctx) = CompanyCtx::load(st, auth.clone(), *company).await else { continue };
        let Ok(g) = crate::company::open_doc::<GroupData>(&ctx.dek, RECORDS, *id, data) else { continue };
        if g.companies.contains(company) && g.tax_group.as_ref().is_some_and(|tg| tg.parent == *company) {
            let whole = g.companies.iter().all(|c| owned.contains(c) && rows.iter().any(|r| r.1 == *c));
            return Ok(whole.then_some(g));
        }
    }
    Ok(None)
}

pub(crate) async fn load_group(st: &AppState, auth: &Auth, id: Uuid) -> AppResult<GroupData> {
    load_groups(st, auth).await?.into_iter().find(|g| g.0 == id).map(|g| g.1).ok_or_else(AppError::not_found)
}

pub(crate) fn group_json(id: Uuid, g: &GroupData) -> Value {
    json!({ "id": id, "name": g.name, "companies": g.companies, "year_end_month": g.year_end_month,
        "year_start": ledger::year_start(invoices::today(), g.year_end_month).to_string(),
            "tax_group": g.tax_group, "revision": version(g) })
}

/// The version of a stored group, as its members, Tax Group definition and returns marked filed stand: a change sent
/// with an older one (`revision`) is refused (`409 group_changed`), and so is one worked out from a group that changed
/// before it was written (`update_locked`).
pub(crate) fn version(g: &GroupData) -> String {
    crypto::hex(&crypto::sha256(&serde_json::to_vec(g).expect("group serialises"))[..12])
}

/// `409 group_changed` unless `sent`, the `revision` a screen showed (left out: not checked), names the group's `stored`
/// version and, given `shown`, those figures (`v::unchanged`).
pub(crate) fn unchanged(auth: &Auth, sent: &Option<String>, stored: &str, shown: Option<&Value>) -> AppResult<()> {
    v::unchanged(sent.as_deref(), (group_key(auth).as_slice(), stored, shown), "group_changed", GROUP_CHANGED)
}

/// The `revision` of a group's screen showing `shown`, worked out from the group stored at `stored` (`version`).
pub(crate) fn revision(auth: &Auth, stored: &str, shown: &Value) -> String {
    v::revision(group_key(auth).as_slice(), stored, shown)
}

const GROUP_CHANGED: &str = "The group changed meanwhile; reload it";

#[derive(Deserialize, Default)]
#[serde(default)]
struct GroupIn {
    name: String,
    companies: Vec<Uuid>,
    year_end_month: Option<u8>,
    /// The `revision` the form was read at; left out: whatever is stored now.
    revision: Option<String>,
    /// Company taken out of a Tax Group → its first day outside it (`tax_group::first_days_outside`).
    left_on: BTreeMap<Uuid, String>,
}

/// `tax_group` is the group's current Tax Group (set through its own endpoint): it must stay valid
/// for the new members.
async fn validate(st: &AppState, auth: &Auth, req: GroupIn, tax_group: Option<TaxGroup>) -> AppResult<GroupData> {
    let mut e = Errors::default();
    let name = req.name.trim().to_string();
    e.text("name", &name, 1, 100);
    let mut companies = req.companies;
    companies.dedup();
    validate_companies(st, auth, &companies, &mut e).await;
    let year_end_month = req.year_end_month.unwrap_or(12);
    if !(1..=12).contains(&year_end_month) {
        e.add("year_end_month", "out_of_range");
    }
    let mut tax_group = tax_group;
    if let Some(tg) = tax_group.as_mut() {
        tax_group::validate(st, auth, &companies, tg, &mut e).await;
    }
    e.finish()?;
    Ok(GroupData { name, companies, year_end_month, tax_group })
}

pub(crate) async fn validate_companies(st: &AppState, auth: &Auth, companies: &[Uuid], e: &mut Errors) {
    if !(2..=20).contains(&companies.len()) || companies.iter().enumerate().any(|(i, c)| companies[..i].contains(c)) {
        e.add("companies", "two_to_twenty");
        return;
    }
    for (i, id) in companies.iter().enumerate() {
        match CompanyCtx::load(st, auth.clone(), *id).await {
            Ok(ctx) if ctx.role >= Role::Accountant && ctx.reaches(crate::access::Area::Accounting, false) => {}
            _ => e.add(format!("companies.{i}"), "accountant_required"),
        }
    }
}

pub(crate) async fn store(st: &AppState, auth: &Auth, id: Uuid, g: &GroupData) -> AppResult<()> {
    let sealed = crypto::encrypt(&group_key(auth), &aad(id), &serde_json::to_vec(g).expect("group serialises"));
    sqlx::query(
        "INSERT INTO consolidation_groups (id, user_id, sealed) VALUES ($1, $2, $3) \
         ON CONFLICT (id) DO UPDATE SET sealed = EXCLUDED.sealed, updated_at = now() \
         WHERE consolidation_groups.user_id = EXCLUDED.user_id",
    )
    .bind(id)
    .bind(auth.user_id)
    .bind(sealed)
    .execute(&st.db)
    .await?;
    Ok(())
}

/// The stored group, its rows locked in `tx`, with the records its companies keep (record id, company): none while it
/// lives in the user's own copy.
async fn lock(
    tx: &mut sqlx::PgConnection,
    st: &AppState,
    auth: &Auth,
    id: Uuid,
) -> AppResult<(GroupData, Vec<(Uuid, Uuid)>)> {
    // Twice: a group moved to its members while this request waited for the user's copy is read from them.
    for _ in 0..2 {
        // The companies first, as a key rotation takes them before their records (`team::rotate`).
        let companies: Vec<Uuid> =
            sqlx::query_scalar("SELECT company_id FROM tax_group_records WHERE group_id = $1 ORDER BY company_id")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
        sqlx::query("SELECT id FROM companies WHERE id = ANY($1) ORDER BY id FOR KEY SHARE")
            .bind(&companies)
            .execute(&mut *tx)
            .await?;
        let rows: Vec<(Uuid, Uuid, Vec<u8>)> = sqlx::query_as(
            "SELECT id, company_id, data FROM tax_group_records WHERE group_id = $1 ORDER BY company_id FOR UPDATE",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        if !rows.is_empty() {
            let g = open_kept(st, auth, &rows, &owned(st, auth).await?).await?.ok_or_else(AppError::not_found)?;
            return Ok((g, rows.into_iter().map(|r| (r.0, r.1)).collect()));
        }
        let sealed: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT sealed FROM consolidation_groups WHERE id = $1 AND user_id = $2 FOR UPDATE")
                .bind(id)
                .bind(auth.user_id)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(sealed) = sealed {
            let plain = crypto::decrypt(&group_key(auth), &aad(id), &sealed).map_err(|_| AppError::not_found())?;
            return Ok((serde_json::from_slice(&plain).map_err(|_| AppError::not_found())?, Vec::new()));
        }
    }
    Err(AppError::not_found())
}

/// Writes the group where it lives (`lock`'s `kept` records). With a Tax Group: to the Parent whole and to every other
/// member and every company taken out of it that this user still owns its own part (`tax_group::kept_by`), each sealed
/// with its key, in place of the user's own copy. Without: to the user's own copy.
async fn save(
    tx: &mut sqlx::PgConnection,
    st: &AppState,
    auth: &Auth,
    id: Uuid,
    g: &GroupData,
    kept: &[(Uuid, Uuid)],
) -> AppResult<()> {
    if g.tax_group.is_none() {
        sqlx::query("DELETE FROM tax_group_records WHERE group_id = $1").bind(id).execute(&mut *tx).await?;
        let sealed = crypto::encrypt(&group_key(auth), &aad(id), &serde_json::to_vec(g).expect("group serialises"));
        sqlx::query(
            "INSERT INTO consolidation_groups (id, user_id, sealed) VALUES ($1, $2, $3) \
             ON CONFLICT (id) DO UPDATE SET sealed = EXCLUDED.sealed, updated_at = now() \
             WHERE consolidation_groups.user_id = EXCLUDED.user_id",
        )
        .bind(id)
        .bind(auth.user_id)
        .bind(sealed)
        .execute(&mut *tx)
        .await?;
        return Ok(());
    }
    let tg = g.tax_group.as_ref().expect("checked");
    // A company taken out of the group before its members kept it gets its record too.
    let filed: Vec<Uuid> =
        tax_group::filed_with(tg).chain(tg.stays.keys().copied()).chain(tg.ceased_members.keys().copied()).collect();
    let mut companies: Vec<Uuid> = g.companies.iter().chain(kept.iter().map(|k| &k.1)).chain(&filed).copied().collect();
    companies.sort();
    companies.dedup();
    // Each copy is sealed with the company key read when the request started: one rotated meanwhile is refused.
    let versions: Vec<(Uuid, i32)> =
        sqlx::query_as("SELECT id, key_version FROM companies WHERE id = ANY($1) ORDER BY id FOR KEY SHARE")
            .bind(&companies)
            .fetch_all(&mut *tx)
            .await?;
    // Serialize cross-group membership checks per company in sorted order so concurrent Tax Group updates
    // cannot enroll the same company in two Tax Groups for overlapping periods.
    for &c in &companies {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('tax_group_member:' || $1::text, 0))")
            .bind(c)
            .execute(&mut *tx)
            .await?;
    }
    for c in companies {
        if !g.companies.contains(&c) && !filed.contains(&c) {
            sqlx::query("DELETE FROM tax_group_records WHERE group_id = $1 AND company_id = $2")
                .bind(id)
                .bind(c)
                .execute(&mut *tx)
                .await?;
            continue;
        }
        let ctx = match CompanyCtx::load(st, auth.clone(), c).await {
            Ok(ctx) if ctx.role == Role::Owner => ctx,
            // shortcut: a former member whose owner this user no longer is keeps its copy as last written; one of its
            // owners opening the group brings it up to date.
            _ if !g.companies.contains(&c) => continue,
            _ => return Err(AppError::forbidden()),
        };
        if !versions.contains(&(c, ctx.key_version)) {
            return Err(AppError::conflict("key_rotated", "The company key was rotated, please retry"));
        }
        tax_group::check_no_overlap_on(&mut *tx, &ctx, id, tg, &g.companies).await?;
        let part = tax_group::kept_by(g, c);
        let written = match kept.iter().find(|k| k.1 == c) {
            Some(&(row, _)) => {
                sqlx::query("UPDATE tax_group_records SET data = $2, updated_at = now() WHERE id = $1")
                    .bind(row)
                    .bind(crate::company::seal_doc(&ctx.dek, RECORDS, row, &part))
                    .execute(&mut *tx)
                    .await?
            }
            None => {
                let row = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO tax_group_records (id, company_id, group_id, data) VALUES ($1, $2, $3, $4) \
                     ON CONFLICT DO NOTHING",
                )
                .bind(row)
                .bind(c)
                .bind(id)
                .bind(crate::company::seal_doc(&ctx.dek, RECORDS, row, &part))
                .execute(&mut *tx)
                .await?
            }
        };
        if written.rows_affected() != 1 {
            return Err(AppError::conflict("group_changed", GROUP_CHANGED));
        }
    }
    sqlx::query("DELETE FROM consolidation_groups WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(auth.user_id)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Changes the stored group under its row lock, only while it is the version `read` that the change was worked out from
/// (`version`): two requests never both act on the state the other replaces (a Tax Group return marked filed twice, a
/// filing dropped by a stale copy, a return marked filed while the group's dates change). `trail`: the audit entry of
/// each member it concerns, in the same transaction.
pub(crate) async fn update_locked<T>(
    st: &AppState,
    auth: &Auth,
    id: Uuid,
    read: &str,
    trail: Trail<'_>,
    change: impl FnOnce(&mut GroupData) -> AppResult<T>,
) -> AppResult<(GroupData, T)> {
    let mut tx = st.begin(Some(auth.user_id)).await?;
    let (mut g, kept) = lock(&mut tx, st, auth, id).await?;
    if version(&g) != read {
        return Err(AppError::conflict("group_changed", GROUP_CHANGED));
    }
    let out = change(&mut g)?;
    save(&mut tx, st, auth, id, &g, &kept).await?;
    if let Some((mut members, action, details)) = trail {
        members.sort_by_key(|c| c.id); // one order for every group's entries
        for c in members {
            c.audit_tx(&mut tx, action, details.clone()).await?;
        }
    }
    tx.commit().await?;
    Ok((g, out))
}

/// The members an entry is for, its action and details (`update_locked`).
pub(crate) type Trail<'a> = Option<(Vec<&'a CompanyCtx>, &'a str, Value)>;

async fn list(State(st): State<AppState>, auth: Auth) -> AppResult<Json<Vec<Value>>> {
    session_only(&auth)?;
    let mut out = Vec::new();
    for (id, g) in &load_groups(&st, &auth).await? {
        let mut v = group_json(*id, g);
        // The day proposed for a company taken out of the Tax Group; dates that give no Tax Period propose none.
        v["left_on"] = json!(tax_group::days_proposed(&st, g).await.unwrap_or_default());
        out.push(v);
    }
    Ok(Json(out))
}

async fn create(State(st): State<AppState>, auth: Auth, Input(req): Input<GroupIn>) -> AppResult<Response> {
    session_only(&auth)?;
    let g = validate(&st, &auth, req, None).await?;
    let id = Uuid::now_v7();
    store(&st, &auth, id, &g).await?;
    Ok((StatusCode::CREATED, Json(group_json(id, &g))).into_response())
}

async fn protect_members(st: &AppState, auth: &Auth, id: Uuid, companies: &[Uuid]) -> AppResult<()> {
    for &cid in companies {
        if let Ok(c) = CompanyCtx::load(st, auth.clone(), cid).await
            && crate::vat_group::load(st, &c).await?.is_some_and(|group| group.group_id == id)
        {
            return Err(AppError::conflict("vat_group_history", "Keep registered VAT members and their dates"));
        }
    }
    Ok(())
}

async fn update(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<Uuid>,
    Input(mut req): Input<GroupIn>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let old = load_group(&st, &auth, id).await?;
    let read = version(&old);
    unchanged(&auth, &req.revision, &read, None)?;
    let left_on = std::mem::take(&mut req.left_on);
    let g = validate(&st, &auth, req, old.tax_group.clone()).await?;
    // A registered VAT group keeps its members; a company that joins it later is added here first (`vat_group::put`).
    if old.companies.iter().any(|c| !g.companies.contains(c)) {
        protect_members(&st, &auth, id, &old.companies).await?;
    }
    let outside = tax_group::first_days_outside(&st, &old, &g.companies, &left_on).await?;
    if g.tax_group.is_some() {
        tax_group::check_no_overlap(&st, &auth, id, &g).await?;
    }
    let refreshed_snapshots = match &old.tax_group {
        Some(tg) if tg.needs_snapshot_refresh() => {
            Some(tax_group::try_backfill_exit_snapshots(&st, &auth, &old, tg).await?)
        }
        _ => None,
    };
    // Written only over the group as read: the validated definition must not overwrite an election or filing saved
    // meanwhile.
    let (g, ()) = update_locked(&st, &auth, id, &read, None, |cur| {
        let kept = cur.tax_group.take().map(|mut tg| {
            tax_group::name_lines(&mut tg, &cur.companies);
            tax_group::keep_left(&mut tg, &cur.companies, &g.companies, &outside);
            if let Some(snaps) = &refreshed_snapshots {
                tg.exit_snapshots = snaps.clone();
                tg.exit_snapshots.retain(|s, _| tg.filed.iter().any(|f| f.start == *s));
            }
            (
                tg.filed,
                tg.left,
                tg.ceased_members,
                tg.stays,
                tg.stay_pre_grouping,
                tg.stay_ownership,
                tg.stay_orders,
                tg.member_order,
                tg.exit_snapshots,
            )
        });
        *cur = g;
        if let (
            Some(tg),
            Some((
                filed,
                left,
                ceased_members,
                stays,
                stay_pre_grouping,
                stay_ownership,
                stay_orders,
                member_order,
                exit_snapshots,
            )),
        ) = (cur.tax_group.as_mut(), kept)
        {
            (
                tg.filed,
                tg.left,
                tg.ceased_members,
                tg.stays,
                tg.stay_pre_grouping,
                tg.stay_ownership,
                tg.stay_orders,
                tg.member_order,
                tg.exit_snapshots,
            ) = (
                filed,
                left,
                ceased_members,
                stays,
                stay_pre_grouping,
                stay_ownership,
                stay_orders,
                member_order,
                exit_snapshots,
            );
        }
        Ok(())
    })
    .await?;
    Ok(Json(group_json(id, &g)))
}

async fn delete(State(st): State<AppState>, auth: Auth, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    session_only(&auth)?;
    // Checked and deleted under the row lock a Tax Group return is marked filed under (`update_locked`): one marked
    // filed meanwhile keeps the group.
    let mut tx = st.begin(Some(auth.user_id)).await?;
    let (old, _) = lock(&mut tx, &st, &auth, id).await?;
    protect_members(&st, &auth, id, &old.companies).await?;
    tax_group::filed_kept(&old)?;
    sqlx::query("DELETE FROM tax_group_records WHERE group_id = $1").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM consolidation_groups WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(auth.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Elimination
// ---------------------------------------------------------------------------

/// Balance-sheet accounts that carry intercompany balances; cash, VAT, stock and fixed assets stay.
const INTERCOMPANY_BALANCES: &[&str] = &[
    acct::RECEIVABLES,
    acct::ACCRUED_INCOME,
    acct::PREPAID,
    acct::PAYABLES,
    acct::DEFERRED_REVENUE,
    acct::ACCRUED_EXPENSES,
];

/// Code of the line that keeps the eliminations balanced when the two sides were booked differently.
pub const DIFFERENCES: &str = "IC";

/// One member's postings and its intercompany documents: source id → (other member, is a sale).
pub struct Side<'a> {
    pub postings: &'a [Posting],
    pub intercompany: &'a HashMap<Uuid, (usize, bool)>,
    pub capital: &'a HashMap<Uuid, Decimal>,
}

impl Side<'_> {
    pub(crate) fn link(&self, p: &Posting) -> Option<(usize, bool)> {
        let id = p.source_id?;
        // The register shares the purchase id. Subsequent use and disposal are separate events.
        if matches!(p.source, "depreciation" | "impairment" | "partial_disposal" | "disposal") {
            return None;
        }
        self.intercompany.get(&id).copied()
    }
}

/// Debit-minus-credit per account and member, with the eliminations column.
#[derive(Default, Debug)]
pub struct Matrix {
    pub rows: BTreeMap<String, (Vec<Decimal>, Decimal)>,
}

/// Sales one member booked to another against the purchases that member booked from it.
#[derive(Serialize, Debug, PartialEq)]
pub struct Mismatch {
    pub seller: usize,
    pub buyer: usize,
    pub sales: Decimal,
    pub purchases: Decimal,
    pub difference: Decimal,
}

pub(crate) fn eliminated(code: &str, kind: AccountType, role: Option<&str>) -> bool {
    matches!(kind, AccountType::Income | AccountType::Expense)
        || INTERCOMPANY_BALANCES.contains(&code)
        // Cheques in hand settle the trade balance until the bank pays them (docs/BANK.md "Cheques").
        || matches!(
            role,
            Some(
                acct::RETENTION_RECEIVABLE | acct::RETENTION_PAYABLE | acct::PDC_RECEIVABLE | acct::PDC_PAYABLE
            )
        )
}

/// Sums postings dated in `[from, to]` into the matrix and eliminates intercompany documents: their
/// income, costs and receivable/payable balances, never the realised exchange differences of settling
/// them. Any imbalance (one side booked differently or not at all) goes to the `DIFFERENCES` line so the
/// group still balances.
pub fn matrix(
    sides: &[Side],
    account: impl Fn(usize, &str) -> (AccountType, Option<&'static str>),
    from: Option<Date>,
    to: Date,
) -> (Matrix, Vec<Mismatch>) {
    let n = sides.len();
    let mut m = Matrix::default();
    let mut pairs: BTreeMap<(usize, usize), (Decimal, Decimal)> = BTreeMap::new();
    for (i, side) in sides.iter().enumerate() {
        for p in side.postings.iter().filter(|p| p.date <= to && from.is_none_or(|f| p.date >= f)) {
            let ic = side.link(p);
            if let Some((seller, false)) = ic
                && p.source == "expense"
                && let Some(net) = p.source_id.and_then(|id| side.capital.get(&id))
            {
                pairs.entry((seller, i)).or_default().1 += net;
            }
            for l in &p.lines {
                let amount = l.debit - l.credit;
                let row = m.rows.entry(l.account.clone()).or_insert_with(|| (vec![Decimal::ZERO; n], Decimal::ZERO));
                row.0[i] += amount;
                let (k, role) = account(i, &l.account);
                // IAS 21.45: what the rate moved until a balance between members was settled is the group's own result.
                // The exchange difference of goods received is part of their cost (`Stock::bills`).
                let own = l.account == acct::FX_DIFFERENCES && p.source != "stock";
                if let Some((other, sale)) = ic.filter(|_| !own && eliminated(&l.account, k, role)) {
                    row.1 -= amount;
                    if p.source == "fx_revaluation" {
                        continue;
                    }
                    if sale && k == AccountType::Income {
                        pairs.entry((i, other)).or_default().0 -= amount;
                    } else if !sale && k == AccountType::Expense && p.source != "stock" {
                        // Compare the documents, excluding the stock receipt that clears a billed cost.
                        pairs.entry((other, i)).or_default().1 += amount;
                    }
                }
            }
        }
    }
    let imbalance: Decimal = m.rows.values().map(|r| r.1).sum();
    if !imbalance.is_zero() {
        m.rows.insert(DIFFERENCES.into(), (vec![Decimal::ZERO; n], -imbalance));
    }
    let mismatches = pairs
        .into_iter()
        .filter(|(_, (s, p))| s != p)
        .map(|((seller, buyer), (sales, purchases))| Mismatch {
            seller,
            buyer,
            sales,
            purchases,
            difference: sales - purchases,
        })
        .collect();
    (m, mismatches)
}

/// Per member: the income and the costs of its intercompany documents dated in `[from, to]`, both
/// positive, which a Tax Group removes from its taxable income (CT Law Art. 42(1)). The exchange differences on them
/// too: only one that reverses a loss deducted before joining stays (MD 301/2024 Art. 4; CTGTGR1 §8.2.3).
pub fn eliminated_pl(
    sides: &[Side],
    kind: impl Fn(&str) -> AccountType,
    from: Date,
    to: Date,
) -> Vec<(Decimal, Decimal)> {
    sides
        .iter()
        .map(|side| {
            let mut out = (Decimal::ZERO, Decimal::ZERO);
            for p in side.postings.iter().filter(|p| p.date >= from && p.date <= to) {
                if side.link(p).is_none() {
                    continue;
                }
                for l in &p.lines {
                    match kind(&l.account) {
                        AccountType::Income => out.0 += l.credit - l.debit,
                        AccountType::Expense => out.1 += l.debit - l.credit,
                        _ => {}
                    }
                }
            }
            out
        })
        .collect()
}

/// What the documents of the others know a member by. Members of a VAT group share its TRN, each with its own TIN.
#[derive(Clone)]
pub(crate) struct Identity {
    trn: Option<String>,
    tin: Option<String>,
    names: Vec<String>,
}

impl Identity {
    pub(crate) fn of(p: &crate::company::CompanyProfile) -> Self {
        let names = [Some(&p.legal_name), p.trade_name.as_ref()].into_iter().flatten().map(|n| v::fold(n)).collect();
        Self { trn: p.trn.clone(), tin: p.tin.clone(), names }
    }
}

/// The member a document of member `i` names by TRN: of several with it the one of its TIN, else of its name; `Err` with
/// the first of them when neither tells which.
fn counterpart(
    members: &[Identity],
    i: usize,
    trn: Option<&str>,
    tin: Option<&str>,
    name: &str,
) -> Result<Option<usize>, usize> {
    let Some(trn) = trn.map(str::trim).filter(|t| !t.is_empty()) else { return Ok(None) };
    let same: Vec<usize> = (0..members.len()).filter(|j| *j != i && members[*j].trn.as_deref() == Some(trn)).collect();
    let [first, _, ..] = same.as_slice() else { return Ok(same.first().copied()) };
    let only = |fits: &dyn Fn(&Identity) -> bool| {
        let mut found = same.iter().copied().filter(|j| fits(&members[*j]));
        found.next().filter(|_| found.next().is_none())
    };
    tin.and_then(|t| only(&|m| m.tin.as_deref() == Some(t)))
        .or_else(|| only(&|m| m.names.contains(&v::fold(name))))
        .map(Some)
        .ok_or(*first)
}

/// Intercompany documents of member `i`: sales to a customer, and costs from a supplier, whose TRN is another member's. A
/// document that does not say which of a VAT group's members it means is the group's all the same: it is set against
/// the first of them, and the reconciliation shows the pair that does not agree.
pub(crate) fn intercompany(books: &Books, i: usize, members: &[Identity]) -> HashMap<Uuid, (usize, bool)> {
    let member =
        |trn: Option<&str>, tin: Option<&str>, name: &str| counterpart(members, i, trn, tin, name).unwrap_or_else(Some);
    let sales = books.invoices().iter().filter_map(|s| {
        let c = &s.doc.customer.as_ref()?.data;
        Some((s.id, (member(c.trn.as_deref(), c.tin.as_deref(), c.legal_name())?, true)))
    });
    let costs = books
        .expenses()
        .iter()
        .filter_map(|e| Some((e.id, (member(e.data.supplier_trn.as_deref(), None, &e.data.supplier_name)?, false))));
    sales.chain(costs).collect()
}

/// A document in a foreign currency both members booked for the same amount, each at its own rate, and settled.
struct Exchange {
    seller: usize,
    buyer: usize,
    /// The first and the last day either side's books hold its income or cost, or its settlement.
    held: (Date, Date),
    settled: Date,
    /// What the buyer booked it at beyond the seller, in AED: a loss of the group when positive.
    amount: Decimal,
}

/// The documents of `links` settled on both sides by `to`. Their money moved at the rates of its days, so what the two
/// booking rates still leave between the sale and the cost is an exchange difference as well (IAS 21.45), nothing to
/// reconcile. Group statements only (`eliminated_pl`).
fn exchange(books: &[&Books], links: &[HashMap<Uuid, (usize, bool)>], to: Date) -> Vec<Exchange> {
    let mut out = Vec::new();
    for (j, buyer) in books.iter().enumerate() {
        for e in buyer
            .expenses()
            .iter()
            .filter(|e| e.booked() && e.imported.is_none() && !e.data.capitalize && e.data.currency != "AED")
        {
            let Some(&(i, false)) = links[j].get(&e.id) else { continue };
            let number = v::fold(e.data.document_number.as_deref().unwrap_or_default());
            let mut sales = books[i].invoices().iter().filter(|s| {
                links[i].get(&s.id) == Some(&(j, true))
                    && s.doc.input.credit() == e.data.credit_note
                    && s.number.as_deref().is_some_and(|n| v::fold(n) == number)
            });
            let Some(s) = sales.next().filter(|_| sales.next().is_none()) else { continue };
            let t = s.doc.totals();
            let (Some(booked), Some(bought)) = (ledger::sale_from(s), ledger::purchase_from(e)) else { continue };
            let payments = s.doc.payments.iter().map(|p| &p.date).chain(e.data.paid().iter().map(|p| &p.date));
            let days = payments.filter_map(|d| v::parse_date(d)).filter(|d| *d <= to);
            let days = days.chain(ledger::booked_on(s)).chain(e.data.tax_point()).chain(e.data.paid_date());
            let Some(settled) = days.max().filter(|d| *d <= to) else { continue };
            let open = !crate::statements::invoice_open(s, to).is_zero()
                || !crate::statements::purchase_open(e, to).is_zero()
                || !s.doc.retention_held(&t, to).is_zero()
                || !crate::expenses::retention_held(e).is_zero();
            // Another currency, amount or split of it into net and VAT, or a debt written off, is a difference to look at:
            // the rates explain only what is left of an equal net.
            if open
                || s.imported.is_some()
                || s.doc.deemed
                || s.doc.input.agent()
                || !s.doc.write_offs.is_empty()
                || s.doc.input.currency != e.data.currency
                || t.tax_inclusive != e.data.gross()
                || t.tax_inclusive - t.tax_total != e.data.net_amount
            {
                continue;
            }
            let sold = t.tax_inclusive_aed - t.tax_total_aed;
            let amount = e.data.totals().net_aed - if e.data.credit_note { -sold } else { sold };
            if amount.is_zero() {
                continue;
            }
            let served = [s.doc.input.period_end.as_deref(), e.data.service_end.as_deref()];
            let last = served.into_iter().flatten().filter_map(v::parse_date).fold(settled, Date::max);
            out.push(Exchange { seller: i, buyer: j, held: (booked.1.min(bought.1), last), settled, amount });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

struct Member {
    ctx: CompanyCtx,
    name: String,
    trn: Option<String>,
    identity: Identity,
    books: Books,
    postings: Vec<Posting>,
}

fn nz(d: Decimal) -> Decimal {
    if d.is_zero() { Decimal::ZERO } else { d }
}

#[derive(Serialize, Clone)]
struct Cells {
    amounts: Vec<Decimal>,
    elimination: Decimal,
    total: Decimal,
}

impl Cells {
    fn new(amounts: Vec<Decimal>, elimination: Decimal, sign: Decimal) -> Self {
        let amounts: Vec<Decimal> = amounts.into_iter().map(|a| nz(a * sign)).collect();
        let elimination = nz(elimination * sign);
        let total = nz(amounts.iter().sum::<Decimal>() + elimination);
        Self { amounts, elimination, total }
    }
    fn zero(n: usize) -> Self {
        Self { amounts: vec![Decimal::ZERO; n], elimination: Decimal::ZERO, total: Decimal::ZERO }
    }
    fn add(&self, o: &Cells, sign: Decimal) -> Self {
        let amounts = self.amounts.iter().zip(&o.amounts).map(|(a, b)| nz(a + sign * b)).collect();
        Self {
            amounts,
            elimination: nz(self.elimination + sign * o.elimination),
            total: nz(self.total + sign * o.total),
        }
    }
}

#[derive(Serialize)]
struct ReportLine {
    code: String,
    name: String,
    #[serde(flatten)]
    cells: Cells,
}

#[derive(Serialize)]
struct Section {
    key: &'static str,
    lines: Vec<ReportLine>,
    subtotal: Cells,
}

#[derive(Serialize)]
struct Total {
    key: &'static str,
    #[serde(flatten)]
    cells: Cells,
}

struct Statement {
    sections: Vec<Section>,
    totals: Vec<Total>,
}

fn account_name(members: &[Member], code: &str) -> String {
    if code == DIFFERENCES {
        return "Intercompany differences (to reconcile)".into();
    }
    members.iter().map(|m| m.books.account(code).name).find(|n| n != code).unwrap_or_else(|| code.into())
}

fn kind_in(members: &[Member], code: &str) -> AccountType {
    members[0].books.account(code).kind
}

/// Lines of the matrix whose account passes `keep`, signed so balances read naturally.
fn section(members: &[Member], m: &Matrix, key: &'static str, keep: impl Fn(&str) -> bool, sign: Decimal) -> Section {
    let n = members.len();
    let lines: Vec<ReportLine> = m
        .rows
        .iter()
        .filter(|(code, _)| keep(code))
        .map(|(code, (amounts, elim))| ReportLine {
            code: code.clone(),
            name: account_name(members, code),
            cells: Cells::new(amounts.clone(), *elim, sign),
        })
        .filter(|l| l.cells.amounts.iter().any(|a| !a.is_zero()) || !l.cells.elimination.is_zero())
        .collect();
    let subtotal = lines.iter().fold(Cells::zero(n), |acc, l| acc.add(&l.cells, Decimal::ONE));
    Section { key, lines, subtotal }
}

fn profit_and_loss(members: &[Member], m: &Matrix) -> Statement {
    let group = |code: &str| ledger::pl_group(&members[0].books.account(code));
    let neg = Decimal::NEGATIVE_ONE;
    let keys = ["revenue", "cost_of_sales", "operating_expenses", "other_income", "tax"];
    let sections: Vec<Section> = keys
        .into_iter()
        .map(|key| {
            let sign = if matches!(key, "revenue" | "other_income") { neg } else { Decimal::ONE };
            section(members, m, key, |code| group(code) == Some(key), sign)
        })
        .collect();
    let s = |k: &str| &sections.iter().find(|x| x.key == k).expect("section").subtotal;
    let gross = s("revenue").add(s("cost_of_sales"), neg);
    let pbt = gross.add(s("operating_expenses"), neg).add(s("other_income"), Decimal::ONE);
    let net = pbt.add(s("tax"), neg);
    let totals = vec![
        Total { key: "gross_profit", cells: gross },
        Total { key: "profit_before_tax", cells: pbt },
        Total { key: "net_profit", cells: net },
    ];
    Statement { sections, totals }
}

fn balance_sheet(members: &[Member], all: &Matrix, current: &Matrix) -> Statement {
    let of = |code: &str| kind_in(members, code);
    let neg = Decimal::NEGATIVE_ONE;
    let mut sections = vec![
        section(members, all, "assets", |c| of(c) == AccountType::Asset, Decimal::ONE),
        section(members, all, "liabilities", |c| of(c) == AccountType::Liability, neg),
        section(members, all, "equity", |c| of(c) == AccountType::Equity, neg),
    ];
    let earnings = |m: &Matrix| {
        section(members, m, "earnings", |c| matches!(of(c), AccountType::Income | AccountType::Expense), neg).subtotal
    };
    let (to_date, this_year) = (earnings(all), earnings(current));
    let prior = to_date.add(&this_year, neg);
    let equity = &mut sections[2];
    for (code, name, cells) in
        [("prior_years", "Earnings of earlier years", prior), ("current_year", "Earnings of this year", this_year)]
    {
        equity.subtotal = equity.subtotal.add(&cells, Decimal::ONE);
        equity.lines.push(ReportLine { code: code.into(), name: name.into(), cells });
    }
    let liabilities_equity = sections[1].subtotal.add(&sections[2].subtotal, Decimal::ONE);
    let totals = vec![
        Total { key: "total_assets", cells: sections[0].subtotal.clone() },
        Total { key: "liabilities_and_equity", cells: liabilities_equity },
    ];
    Statement { sections, totals }
}

fn trial_balance(members: &[Member], m: &Matrix) -> Statement {
    let s = section(members, m, "accounts", |_| true, Decimal::ONE);
    let total = s.subtotal.clone();
    Statement { sections: vec![s], totals: vec![Total { key: "balance", cells: total }] }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportQuery {
    /// "pl" (default), "bs" or "tb".
    kind: Option<String>,
    from: Option<String>,
    to: Option<String>,
    basis: Option<Basis>,
}

async fn load_members(
    st: &AppState,
    auth: &Auth,
    gid: Uuid,
    g: &GroupData,
    kind: &str,
    basis: Basis,
) -> AppResult<Vec<Member>> {
    let mut out = Vec::with_capacity(g.companies.len());
    for id in &g.companies {
        let ctx = CompanyCtx::load(st, auth.clone(), *id).await.map_err(|_| {
            AppError::new(
                StatusCode::FORBIDDEN,
                "company_access",
                "You no longer have access to a company of this group",
            )
        })?;
        ctx.require(Role::Accountant).and_then(|_| ctx.need(crate::access::Area::Accounting, false)).map_err(|_| {
            AppError::new(
                StatusCode::FORBIDDEN,
                "company_access",
                "Group reports need the Accountant role in every company",
            )
        })?;
        let profile = ctx.profile(&st.db).await?;
        let books = Books::load(st, &ctx).await?;
        let postings = books.group_postings(basis);
        ctx.audit(&st.db, "consolidation.report", json!({ "group_id": gid, "report": kind })).await;
        out.push(Member {
            ctx,
            name: profile.display_name().to_string(),
            trn: profile.trn.clone(),
            identity: Identity::of(&profile),
            books,
            postings,
        });
    }
    Ok(out)
}

#[derive(Deserialize)]
struct AsOf {
    as_of: String,
}

async fn reconcile(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<Uuid>,
    Query(q): Query<AsOf>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, id).await?;
    let on = v::parse_date(&q.as_of).ok_or_else(|| AppError::field("as_of", "invalid_date"))?;
    let mut drafts = HashMap::new();
    for cid in &g.companies {
        let ctx = CompanyCtx::load(&st, auth.clone(), *cid).await.map_err(|_| AppError::forbidden())?;
        ctx.require(Role::Accountant)?;
        ctx.need(crate::access::Area::Accounting, false)?;
        ctx.need(crate::access::Area::Sales, false)?;
        ctx.need(crate::access::Area::Purchases, false)?;
        drafts.extend(crate::inbound::mirrored(&st, &ctx).await?);
    }
    let members = load_members(&st, &auth, id, &g, "intercompany", Basis::Accrual).await?;
    let ids: Vec<_> = members.iter().map(|m| m.identity.clone()).collect();
    let mut pairs = BTreeMap::<(usize, usize), (Decimal, Decimal)>::new();
    let mut docs = BTreeMap::<(usize, usize, String, bool), Value>::new();
    for (i, m) in members.iter().enumerate() {
        let links = intercompany(&m.books, i, &ids);
        for p in m.postings.iter().filter(|p| p.date <= on) {
            let Some(&(j, sale)) = p.source_id.and_then(|id| links.get(&id)) else { continue };
            let pair = pairs.entry(if sale { (i, j) } else { (j, i) }).or_default();
            for l in &p.lines {
                if sale && l.account == acct::RECEIVABLES {
                    pair.0 += l.debit - l.credit
                }
                if !sale && l.account == acct::PAYABLES {
                    pair.1 += l.credit - l.debit
                }
            }
        }
        for s in m.books.invoices().iter().filter(|s| {
            s.issued() && ledger::booked_on(s).is_some_and(|d| d <= on) && s.imported.is_none_or(|cut| cut <= on)
        }) {
            if let Some(&(j, true)) = links.get(&s.id) {
                let row = docs
                    .entry((i, j, v::fold(s.number.as_deref().unwrap_or_default()), s.doc.input.credit()))
                    .or_default();
                row["sale"] = json!(s.id);
                row["number"] = json!(s.number);
                row["draft"] = json!(drafts.get(&s.id));
                row["sales_aed"] = json!(s.doc.totals().tax_inclusive_aed.abs());
                row["sent"] = json!(s.doc.einvoice.sent());
            }
        }
        for e in m
            .books
            .expenses()
            .iter()
            .filter(|e| e.data.tax_point().is_some_and(|d| d <= on) && e.imported.is_none_or(|cut| cut <= on))
        {
            if let Some(&(j, false)) = links.get(&e.id) {
                let n = e.data.document_number.clone().unwrap_or_else(|| e.id.to_string());
                let row = docs.entry((j, i, v::fold(&n), e.data.credit_note)).or_default();
                row["purchase"] = json!(e.id);
                row["number"] = json!(n);
                row["purchases_aed"] = json!(e.data.totals().total_aed.abs());
            }
        }
    }
    let balances: Vec<_> = pairs
        .into_iter()
        .map(|((i, j), (ar, ap))| json!({ "seller": i, "buyer": j, "receivable": ar, "payable": ap, "difference": ar - ap }))
        .collect();
    let documents: Vec<_> = docs
        .into_iter()
        .map(|((i, j, _, credit), mut row)| {
            row["seller"] = json!(i);
            row["buyer"] = json!(j);
            row["credit"] = json!(credit);
            row
        })
        .collect();
    Ok(Json(json!({ "balances": balances, "documents": documents })))
}

async fn mirror(
    State(st): State<AppState>,
    auth: Auth,
    Path((id, invoice)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, id).await?;
    let mut companies = vec![];
    for cid in g.companies {
        let c = CompanyCtx::load(&st, auth.clone(), cid).await.map_err(|_| AppError::forbidden())?;
        c.require(Role::Accountant)?;
        c.need(crate::access::Area::Accounting, false)?;
        companies.push((Identity::of(&c.profile(&st.db).await?), c));
    }
    let (ids, companies): (Vec<Identity>, Vec<CompanyCtx>) = companies.into_iter().unzip();
    for (i, seller) in companies.iter().enumerate() {
        let sale = match invoices::load(&st, seller, invoice).await {
            Err(AppError::Api { code: "not_found", .. }) => continue,
            other => other?,
        };
        seller.need(crate::access::Area::Sales, false)?;
        if !sale.issued() || sale.doc.einvoice.sent() || sale.doc.input.agent() {
            return Err(AppError::field("invoice", "invalid"));
        }
        let c = &sale.doc.customer.as_ref().ok_or_else(AppError::not_found)?.data;
        let buyer = counterpart(&ids, i, c.trn.as_deref(), c.tin.as_deref(), c.legal_name())
            .map_err(|_| AppError::field("buyer", "ambiguous"))?
            .map(|j| &companies[j])
            .ok_or_else(AppError::not_found)?;
        buyer.need(crate::access::Area::Purchases, true)?;
        let Some(lease) = crate::try_lock(&st.db, &format!("einvoices-in:{}", buyer.id)).await? else {
            return Err(AppError::conflict("inbox_busy", "The buyer's inbox is busy: try again in a moment"));
        };
        let result = crate::inbound::mirror(&st, buyer, seller.id, &sale).await;
        lease.release().await;
        let draft = result?;
        seller.audit(&st.db, "intercompany.mirrored", json!({ "invoice_id": invoice, "buyer": buyer.id })).await;
        return Ok(Json(draft));
    }
    Err(AppError::not_found())
}

/// The buyer writes off, for nothing, an asset the seller's register holds again at the value it left with. All the
/// buyer charged for it comes out of the group's profit: the loss, and its depreciation, which the seller's register
/// takes up where it stopped. Capitalised apportioned VAT stays, reversed by the credit note's own apportionment.
fn hand_back(a: &ledger::Asset, on: Date) -> Posting {
    let cost = a.cost - a.capital_vat;
    let used: Decimal = ledger::depreciation(a).iter().map(|x| x.1).sum();
    Posting {
        date: on,
        source: "disposal",
        source_id: Some(a.id),
        reference: String::new(),
        memo: String::new(),
        lines: vec![
            ledger::signed(DIFFERENCES, cost),
            ledger::signed(acct::OTHER_EXPENSES, used - cost),
            ledger::signed(a.terms.accounts().2, -used),
        ],
    }
}

/// Extra postings in the eliminations column only. Use the same dates and accounts for the group
/// statements and for the Tax Group's computation and accounting schedule (CT Law Art. 42(1)).
#[derive(Default)]
pub(crate) struct Eliminations {
    pub links: Vec<HashMap<Uuid, (usize, bool)>>,
    pub adjustments: Vec<Vec<Posting>>,
    pub capital: Vec<HashMap<Uuid, Decimal>>,
    /// The transfers whose profit is still left out of the group's on the last day.
    pub held: Vec<Held>,
}

/// What the elimination of one transfer between two members still leaves out of the group's profit (a loss negative):
/// the margin in stock not sold on, or in an asset beyond what its depreciation gave back.
/// shortcut: goods a buyer neither received into stock nor capitalised are not in it, record their receipt.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Held {
    pub seller: usize,
    pub buyer: usize,
    /// "goods" or "asset".
    pub kind: &'static str,
    /// The seller's invoice, or those of one receipt.
    pub number: String,
    /// The day the goods were received or the asset sold.
    pub date: Date,
    pub amount: Decimal,
}

/// A receipt of goods from another member: who sold them, the margin in the price they came in at and the invoices.
#[derive(Default)]
struct Internal {
    seller: usize,
    margin: Decimal,
    numbers: Vec<String>,
    /// What the bills charged above or below that price (`Paid::change`), and how much of it is margin.
    change: Decimal,
    later: Decimal,
}

/// What a member's receipts from the others make of its stock.
#[derive(Default)]
struct Received {
    /// By receipt.
    margins: HashMap<Uuid, Internal>,
    /// The landed costs by which a seller's credit note lowers the price of its goods: all of it is margin.
    credits: HashSet<Uuid>,
    /// The buyer's stock adjustments that sent goods back to their seller: the seller, the day its books took them back and
    /// the cost it holds them at again.
    sent_back: HashMap<Uuid, (usize, Date, Decimal)>,
}

/// What one costing pool of the buyer (`Applied::pool`) holds of the internal margins.
struct Pool {
    /// By receipt: the margin, and what write-downs took of it on the goods still there. Up to the last one it had.
    held: Vec<(Decimal, Decimal)>,
    /// The group's own loss on the goods.
    loss: Decimal,
}

impl Pool {
    fn new() -> Self {
        Self { held: vec![Default::default()], loss: Decimal::ZERO }
    }

    fn row(&mut self, receipt: usize) -> &mut (Decimal, Decimal) {
        if self.held.len() <= receipt {
            self.held.resize(receipt + 1, Default::default());
        }
        &mut self.held[receipt]
    }

    /// `units` of the `of` it has go: their part of each balance, also where the margins of several receipts add up to
    /// nothing.
    fn take(&mut self, units: Decimal, of: Decimal) -> Self {
        let share = |balance: Decimal| match units {
            _ if units <= Decimal::ZERO => Decimal::ZERO,
            _ if units >= of => balance,
            _ => crate::calc::round2(balance * units / of),
        };
        let gone = parts(self.held.iter().map(|x| x.0), share);
        let out = Self {
            held: self.held.iter().zip(gone).map(|(x, gone)| (gone, share(x.1))).collect(),
            loss: share(self.loss),
        };
        for (x, gone) in self.held.iter_mut().zip(&out.held) {
            *x = (x.0 - gone.0, x.1 - gone.1);
        }
        self.loss -= out.loss;
        out
    }

    fn add(&mut self, other: Self) {
        for (receipt, new) in other.held.into_iter().enumerate() {
            let x = self.row(receipt);
            *x = (x.0 + new.0, x.1 + new.1);
        }
        self.loss += other.loss;
    }

    fn margins(&self) -> Vec<Decimal> {
        self.held.iter().map(|x| x.0).collect()
    }
}

/// Per item and document, the units it sold and what they took of the margins.
type SoldOn = HashMap<(usize, Uuid), (Decimal, Pool)>;

/// `gone`, the margin of `units` that came in after `documents` sold them, goes with those sales: goods a customer returns
/// bring it back.
fn sold_before(sold: &mut SoldOn, item: usize, documents: &[(Uuid, Decimal)], mut gone: Pool, mut units: Decimal) {
    for (document, n) in documents {
        let part = gone.take(*n, units);
        units -= n;
        if let Some(sale) = sold.get_mut(&(item, *document)) {
            sale.1.add(part);
        }
    }
}

impl Eliminations {
    pub fn side<'a>(&'a self, i: usize, postings: &'a [Posting]) -> Side<'a> {
        Side { postings, intercompany: &self.links[i], capital: &self.capital[i] }
    }

    // IFRS 10.B86(c), MD 301/2024 Art. 6(2). The sale credits the invoice price, while a
    // separate disposal removes the carrying amount. Undo its P&L lines and carry that
    // amount into the buyer's register, following subsequent use on the buyer's terms.
    fn transfers(&mut self, members: &[(&CompanyCtx, &Books)], since: &[Option<Date>], to: Date) {
        let mut registers: Vec<_> = members.iter().map(|(_, b)| b.register()).collect();
        let mut sales = Vec::new();
        for (i, assets) in registers.iter().enumerate() {
            for (k, a) in assets.iter().enumerate() {
                let Some(sale) = &a.sale else { continue };
                let Some(&(j, true)) = self.links[i].get(&sale.invoice_id) else { continue };
                let Some(date) = v::parse_date(&sale.date) else { continue };
                // Never a member's own rules (`ledger::Rules`): its return is closed, not the group's, and the depreciation on the
                // group's cost needs the seller's disposal out, whatever the day of the sale.
                let start = since[i].max(since[j]);
                if date <= to && start.is_none_or(|d| d <= date) {
                    sales.push((date, i, k, j, sale.invoice_id, start));
                }
            }
        }
        sales.sort();
        let (mut handed_back, mut unmatched) = (Vec::new(), Vec::new());
        for (date, i, k, j, id, start) in sales {
            let seller = &registers[i][k];
            let Some(invoice) = members[i].1.invoices().iter().find(|s| s.id == id) else { continue };
            let Some(sale) = &seller.sale else { continue };
            let Some(mut disposal) = ledger::asset_postings(seller, Basis::Accrual)
                .into_iter()
                .find(|p| p.source == "disposal" && p.date == date)
            else {
                continue;
            };
            // Keep the asset id for the seller's tax tags too (a loss of an asset with private use).
            disposal
                .lines
                .retain(|l| matches!(ledger::kind_by_code(&l.account), AccountType::Income | AccountType::Expense));
            let carrying: Decimal = disposal.lines.iter().map(|l| l.debit - l.credit).sum();
            disposal.lines.push(ledger::signed(DIFFERENCES, -carrying));
            self.adjustments[i].push(ledger::flipped(disposal.clone()));
            let back = sale.returned.as_deref().and_then(v::parse_date);
            if let Some(back) = back {
                disposal.date = back;
                self.adjustments[i].push(disposal);
            }
            // Never guess between capital bills. The differences line keeps unmatched cost visible.
            let mut bills = members[j].1.expenses().iter().filter(|e| {
                e.data.capitalize
                    && !e.data.credit_note
                    && self.links[j].get(&e.id) == Some(&(i, false))
                    && e.data.totals().net_aed == sale.proceeds
                    && e.data.tax_point().is_some_and(|d| d <= to && start.is_none_or(|s| d >= s))
                    && e.data
                        .document_number
                        .as_deref()
                        .is_some_and(|n| invoice.number.as_deref().is_some_and(|number| v::fold(n) == v::fold(number)))
            });
            let bill = bills.next().filter(|e| bills.next().is_none() && !self.capital[j].contains_key(&e.id));
            let proceeds = sale.proceeds;
            let number = invoice.number.clone().unwrap_or_default();
            let returned = back.is_some_and(|d| d <= to);
            let held = |amount| Held { seller: i, buyer: j, kind: "asset", number: number.clone(), date, amount };
            let Some(e) = bill else {
                if back.is_some() {
                    unmatched.push((i, j, start));
                }
                if !returned && proceeds != carrying {
                    // The buyer's depreciation of the price stays in the group's costs: all of the margin is left out.
                    self.held.push(held(proceeds - carrying));
                }
                continue;
            };
            let Some(buyer) = registers[j].iter_mut().find(|a| a.id == e.id) else { continue };
            self.capital[j].insert(e.id, proceeds);
            if back.is_some() {
                handed_back.push((j, e.id));
            }
            let margin = proceeds - carrying;
            if margin.is_zero() {
                continue;
            }
            let mut left = margin;
            let cost = buyer.terms.accounts().0;
            self.adjustments[j].push(Posting {
                date: buyer.acquired,
                source: "fixed_asset",
                source_id: None,
                reference: String::new(),
                memo: String::new(),
                lines: vec![ledger::signed(cost, -margin), ledger::signed(DIFFERENCES, margin)],
            });
            let original = ledger::asset_postings(buyer, Basis::Accrual);
            buyer.cost -= margin;
            for p in original.into_iter().map(ledger::flipped).chain(ledger::asset_postings(buyer, Basis::Accrual)) {
                if p.date <= to {
                    let pl = |l: &&ledger::PostLine| {
                        matches!(ledger::kind_by_code(&l.account), AccountType::Income | AccountType::Expense)
                    };
                    left -= p.lines.iter().filter(pl).map(|l| l.credit - l.debit).sum::<Decimal>();
                    // Keep the asset id for the buyer’s tax tags. Side::link excludes register activity.
                    self.adjustments[j].push(p);
                }
            }
            if !returned && !left.is_zero() {
                self.held.push(held(left));
            }
        }
        // Without a match only the buyer's credit note, naming the bill for its whole net, shows what went back.
        for (i, j, start) in unmatched {
            let from_seller =
                || members[j].1.expenses().iter().filter(|e| self.links[j].get(&e.id) == Some(&(i, false)));
            for e in from_seller().filter(|e| {
                e.data.capitalize
                    && e.data.document_number.is_some()
                    && e.data.tax_point().is_some_and(|d| start.is_none_or(|s| d >= s))
            }) {
                let credited = from_seller().any(|c| {
                    c.data.credit_note
                        && c.data.original_document == e.data.document_number
                        && c.data.totals().net_aed == -e.data.totals().net_aed
                });
                if credited && !self.capital[j].contains_key(&e.id) && !handed_back.contains(&(j, e.id)) {
                    handed_back.push((j, e.id));
                }
            }
        }
        for (j, id) in handed_back {
            let written_off = |a: &&ledger::Asset| a.id == id && a.proceeds.is_zero();
            let Some(a) = registers[j].iter().find(written_off) else { continue };
            self.adjustments[j].extend(a.disposed.map(|on| hand_back(a, on)));
        }
    }

    /// An entry of `amount` (negative: the other way round) between two accounts of member `i`.
    fn shift(&mut self, i: usize, date: Date, debit: &'static str, credit: &'static str, amount: Decimal) {
        if amount.is_zero() {
            return;
        }
        self.adjustments[i].push(Posting {
            date,
            source: "stock",
            source_id: None,
            reference: String::new(),
            memo: String::new(),
            lines: vec![ledger::signed(debit, amount), ledger::signed(credit, -amount)],
        });
    }

    /// Follow the buyer's weighted average in each costing pool of each item (`histories`: the items it received from
    /// other members and what it made of them), across all internal receipts. At receipt the margin leaves inventory
    /// against the elimination difference; on consumption it is released against the expense that used up the goods
    /// (IAS 2.34). An assembly order takes it into what it makes, and goods a customer returns bring back theirs.
    fn stock_changes(&mut self, i: usize, histories: &[&[crate::items::Applied]], received_goods: &Received) {
        use crate::items::EventKind;
        let Received { margins, credits, sent_back } = received_goods;
        let received = |seller: usize, date: Date, numbers: &[String]| Held {
            seller,
            buyer: i,
            kind: "goods",
            number: numbers.join(", "),
            date,
            amount: Decimal::ZERO,
        };
        // Every item in its own order, and the components of an order before what it made.
        let mut events = Vec::new();
        for (item, history) in histories.iter().enumerate() {
            let mut last = (Date::MIN, 0);
            for a in *history {
                let step = match a.kind {
                    EventKind::Assembly => 1,
                    kind if (kind as u8) < EventKind::Assembly as u8 => 0,
                    _ => 2,
                };
                last = (a.date, if last.0 == a.date { step.max(last.1) } else { step });
                let order = if last.1 == 1 { (a.source_id, a.quantity > Decimal::ZERO) } else { Default::default() };
                events.push(((last, order), item, a));
            }
        }
        events.sort_by_key(|e| e.0);
        let Some(first) = events.first() else { return };
        // The first row is the buyer's own, for a value raised before any internal receipt.
        let mut receipts = vec![received(i, first.2.date, &[])];
        let mut rows = HashMap::new();
        // Per item its pools, and the units at each location and on each transfer.
        let own = || (BTreeMap::from([(Uuid::nil(), Pool::new())]), BTreeMap::<Uuid, Decimal>::new());
        let mut goods: Vec<_> = histories.iter().map(|_| own()).collect();
        // Per assembly order, what it took, the AED of that still to share out and how many items it makes.
        let mut sold = SoldOn::new();
        let mut used = HashMap::<Uuid, (Pool, Decimal, usize)>::new();
        for (_, _, a) in events.iter().filter(|e| e.2.kind == EventKind::Assembly && e.2.quantity > Decimal::ZERO) {
            used.entry(a.source_id).or_insert_with(|| (Pool::new(), Decimal::ZERO, 0)).2 += 1;
        }
        for (_, item, a) in events {
            let (pools, units) = &mut goods[item];
            let company = a.pool.is_nil();
            let mut left: Decimal = units.values().filter(|q| **q > Decimal::ZERO).sum();
            if !company
                && left > Decimal::ZERO
                && let Some(mut all) = pools.remove(&Uuid::nil())
            {
                // Costs are kept per location from here on: each takes the margin of its units.
                for (place, q) in units.iter().filter(|(_, q)| **q > Decimal::ZERO) {
                    pools.entry(*place).or_insert_with(Pool::new).add(all.take(*q, left));
                    left -= q;
                }
            }
            units.insert(a.location_id, a.location_on_hand);
            if a.kind == EventKind::Transfer {
                *units.entry(a.source_id).or_default() -= a.quantity;
            }
            let before = if company { a.on_hand } else { a.location_on_hand } - a.quantity;
            let short = (-before).clamp(Decimal::ZERO, a.quantity.abs());
            match a.kind {
                EventKind::Receipt => {
                    let Some(x) = margins.get(&a.source_id) else { continue };
                    self.shift(i, a.date, DIFFERENCES, acct::INVENTORY, x.margin);
                    rows.insert(a.source_id, receipts.len());
                    receipts.push(received(x.seller, a.date, &x.numbers));
                    let mut new = Pool::new();
                    new.row(receipts.len() - 1).0 = x.margin;
                    // Units sold before they arrived are gone: their margin with them, and what settles their cost is
                    // the buyer's cost of sales, not the purchase that is taken out.
                    let gone = new.take(short, a.quantity);
                    self.release(&receipts, &gone.margins(), a.date, acct::COST_OF_SALES);
                    sold_before(&mut sold, item, &a.back, gone, short);
                    self.shift(i, a.date, acct::COST_OF_SALES, DIFFERENCES, -a.variance);
                    pools.entry(a.pool).or_insert_with(Pool::new).add(new);
                }
                // What it makes carries the margins of what it took, shared by value when it takes goods apart.
                EventKind::Assembly => {
                    let Some((taken, value, makes)) = used.get_mut(&a.source_id) else { continue };
                    if a.quantity < Decimal::ZERO {
                        let Some(mut part) = pools.get_mut(&a.pool).map(|p| p.take(-a.quantity, before)) else {
                            continue;
                        };
                        // A write-down is never taken back on what was made of the goods.
                        part.loss = Decimal::ZERO;
                        part.held.iter_mut().for_each(|x| x.1 = Decimal::ZERO);
                        taken.add(part);
                        *value -= a.value;
                        continue;
                    }
                    *makes -= 1;
                    let mut new =
                        if *makes == 0 { std::mem::replace(taken, Pool::new()) } else { taken.take(a.value, *value) };
                    *value -= a.value;
                    let gone = new.take(short, a.quantity);
                    self.release(&receipts, &gone.margins(), a.date, acct::COST_OF_SALES);
                    sold_before(&mut sold, item, &a.back, gone, short);
                    pools.entry(a.pool).or_insert_with(Pool::new).add(new);
                }
                // From a customer: the margin its sale released is held again.
                EventKind::Return => {
                    let mut new = Pool::new();
                    for (document, n) in &a.back {
                        let Some((left, out)) = sold.get_mut(&(item, *document)) else { continue };
                        new.add(out.take(*n, *left));
                        *left -= n;
                    }
                    let back: Vec<_> = new.margins().iter().map(|x| -x).collect();
                    self.release(&receipts, &back, a.date, acct::COST_OF_SALES);
                    let gone = new.take(short, a.quantity).margins();
                    self.release(&receipts, &gone, a.date, acct::COST_OF_SALES);
                    pools.entry(a.pool).or_insert_with(Pool::new).add(new);
                }
                // Back to the member that sold them, whose books hold them at its cost again (`sent_back`): no loss.
                EventKind::Adjustment if sent_back.contains_key(&a.source_id) => {
                    let Some(pool) = pools.get_mut(&a.pool) else { continue };
                    let (seller, day, cost) = sent_back[&a.source_id];
                    let taken = pool.take(-a.quantity, before).margins();
                    // They left at the average of the goods they lay with. Their margin is what that is above the seller's
                    // cost; what else was taken stays with the goods still here, or went with those sold before.
                    let own = -a.value - cost;
                    let (gone, rest) = (own, taken.iter().sum::<Decimal>() - own);
                    let row = receipts.iter().rposition(|r| r.seller == seller).unwrap_or_default();
                    if before + a.quantity > Decimal::ZERO {
                        pool.row(row).0 += rest;
                    } else {
                        self.shift(seller, day.max(a.date), acct::INVENTORY, acct::COST_OF_SALES, rest);
                    }
                    if day > a.date {
                        // Written off before the seller had them back: a loss of the group until then.
                        self.release(&receipts, &taken, a.date, acct::STOCK_ADJUSTMENTS);
                        let undone: Vec<_> = taken.iter().map(|x| -x).collect();
                        self.release(&receipts, &undone, day, acct::STOCK_ADJUSTMENTS);
                    }
                    let on = day.max(a.date);
                    self.shift(i, on, DIFFERENCES, acct::STOCK_ADJUSTMENTS, -a.value);
                    self.shift(i, on, acct::INVENTORY, DIFFERENCES, gone);
                }
                EventKind::Transfer if !company => {
                    let sent = a.quantity < Decimal::ZERO;
                    let (from, to) = if sent { (a.pool, a.source_id) } else { (a.source_id, a.pool) };
                    let q = a.quantity.abs();
                    // What the pool the goods leave had before this leg.
                    let had = if sent { before } else { units[&a.source_id] + q };
                    let Some(mut moved) = pools.get_mut(&from).map(|p| p.take(q, had)) else { continue };
                    if !sent {
                        let gone = moved.take(short, q);
                        self.release(&receipts, &gone.margins(), a.date, acct::COST_OF_SALES);
                        sold_before(&mut sold, item, &a.back, gone, short);
                    }
                    pools.entry(to).or_insert_with(Pool::new).add(moved);
                }
                // The purchase is taken out whole, with what its price changed later of goods sold or written down. The
                // margin in that price joins the goods still held; written down, it is absorbed already.
                EventKind::Price | EventKind::Landed
                    if a.kind == EventKind::Price || credits.contains(&a.source_id) =>
                {
                    let Some((x, &row)) = a.receipt.and_then(|r| margins.get(&r).zip(rows.get(&r))) else { continue };
                    let margin = |amount: Decimal| match a.kind {
                        EventKind::Landed => amount,
                        _ => crate::calc::round2((amount * x.later).checked_div(x.change).unwrap_or_default()),
                    };
                    for &(pool, value, written_down) in &a.priced {
                        let on_hand = if company { a.on_hand } else { units.get(&pool).copied().unwrap_or_default() };
                        if on_hand <= Decimal::ZERO {
                            // Units sold short are owed at the price: the buyer's cost of sales.
                            self.shift(i, a.date, acct::COST_OF_SALES, DIFFERENCES, -value);
                            continue;
                        }
                        let Some(held) = pools.get_mut(&pool).map(|p| p.row(row)) else { continue };
                        *held = (held.0 + margin(value), (held.1 + margin(written_down)).max(Decimal::ZERO));
                        self.shift(i, a.date, DIFFERENCES, acct::INVENTORY, margin(value));
                    }
                }
                // Duty or another cost taken back comes off a write-down first: that much of it is reversed.
                EventKind::Value | EventKind::Excise | EventKind::Landed => {
                    let changes = match a.kind {
                        EventKind::Value => vec![(a.pool, a.value)],
                        _ => a.priced.iter().filter(|x| !x.2.is_zero()).map(|x| (x.0, -x.2)).collect(),
                    };
                    for (pool, value) in changes {
                        let Some(pool) = pools.get_mut(&pool) else { continue };
                        let down = value < Decimal::ZERO;
                        let total: Decimal = pool.held.iter().map(|x| x.0).sum();
                        // At net realisable value, first absorb the internal profit. On a reversal
                        // restore only the loss on the group's remaining units (IAS 2.9, 33–34).
                        let release = if down { total.min(-value) } else { pool.loss.min(value) - value };
                        pool.loss -= value + release;
                        if release.is_zero() {
                            continue;
                        }
                        // A reversal goes back to the receipts it was taken from, more than that to the latest.
                        let taken: Decimal = pool.held.iter().map(|x| x.1).sum();
                        let (amount, of) = match down {
                            true => (release, total),
                            false => (release.max(-taken).min(Decimal::ZERO), taken),
                        };
                        let weights = pool.held.iter().map(|x| if down { x.0 } else { x.1 });
                        let mut gone = match amount.is_zero() {
                            true => vec![Decimal::ZERO; pool.held.len()],
                            false => parts(weights, |x| crate::calc::round2(amount * x / of)),
                        };
                        for (x, part) in pool.held.iter_mut().zip(&gone) {
                            x.1 += part;
                        }
                        *gone.last_mut().expect("the buyer's own") += release - amount;
                        for (x, part) in pool.held.iter_mut().zip(&gone) {
                            x.0 -= part;
                        }
                        self.release(&receipts, &gone, a.date, acct::STOCK_ADJUSTMENTS);
                    }
                }
                EventKind::Sale | EventKind::Delivery | EventKind::Adjustment
                    if a.quantity < Decimal::ZERO && !self.links[i].contains_key(&a.source_id) =>
                {
                    let pool = pools.entry(a.pool).or_insert_with(Pool::new);
                    let out = pool.take(-a.quantity, before);
                    let used = a.kind == EventKind::Adjustment;
                    let against = if used { acct::STOCK_ADJUSTMENTS } else { acct::COST_OF_SALES };
                    self.release(&receipts, &out.margins(), a.date, against);
                    if !used {
                        let of = sold.entry((item, a.source_id)).or_insert_with(|| (Decimal::ZERO, Pool::new()));
                        of.0 -= a.quantity;
                        of.1.add(out);
                    }
                }
                _ => {}
            }
        }
        for pool in goods.iter().flat_map(|g| g.0.values()) {
            receipts.iter_mut().zip(&pool.held).for_each(|(r, x)| r.amount += x.0);
        }
        self.held.extend(receipts.into_iter().filter(|x| x.seller != i && !x.amount.is_zero()));
    }

    /// The realised margin (`gone`, of each receipt) belongs to the member that sold the goods inside the group
    /// (CTGTGR1 example 29).
    fn release(&mut self, receipts: &[Held], gone: &[Decimal], date: Date, against: &'static str) {
        let mut sellers = BTreeMap::<usize, Decimal>::new();
        for (x, part) in receipts.iter().zip(gone) {
            *sellers.entry(x.seller).or_default() += part;
        }
        for (seller, amount) in sellers {
            self.shift(seller, date, acct::INVENTORY, against, amount);
        }
    }

    fn apply(&self, m: &mut Matrix, from: Option<Date>, to: Date) {
        for p in self.adjustments.iter().flatten().filter(|p| p.date <= to && from.is_none_or(|f| p.date >= f)) {
            for l in &p.lines {
                m.rows
                    .entry(l.account.clone())
                    .or_insert_with(|| (vec![Decimal::ZERO; self.adjustments.len()], Decimal::ZERO))
                    .1 += l.debit - l.credit;
            }
        }
    }

    pub fn pl_adjustment(&self, i: usize, from: Date, to: Date, kind: AccountType) -> Decimal {
        self.adjustments[i]
            .iter()
            .filter(|p| (from..=to).contains(&p.date))
            .flat_map(|p| &p.lines)
            .filter(|l| ledger::kind_by_code(&l.account) == kind)
            .map(|l| l.credit - l.debit)
            .sum()
    }
}

/// What `through` gives of the running total of `weights`, row by row: the parts add up to it, to the fils.
fn parts(weights: impl Iterator<Item = Decimal>, through: impl Fn(Decimal) -> Decimal) -> Vec<Decimal> {
    let (mut seen, mut given) = (Decimal::ZERO, Decimal::ZERO);
    let part = |w| {
        seen += w;
        let upto = through(seen);
        upto - std::mem::replace(&mut given, upto)
    };
    weights.map(part).collect()
}

#[derive(Default, Clone, Copy)]
struct Sold {
    units: Decimal,
    cost: Decimal,
}

impl Sold {
    fn add(&mut self, units: Decimal, cost: Decimal) {
        self.units += units;
        self.cost += cost;
    }

    /// The last receipt takes the remaining fils.
    fn take(&mut self, units: Decimal) -> Option<Decimal> {
        if units <= Decimal::ZERO || units > self.units {
            return None;
        }
        let cost = if units == self.units { self.cost } else { crate::calc::round2(self.cost * units / self.units) };
        self.units -= units;
        self.cost -= cost;
        Some(cost)
    }
}

/// The units and AED of a receipt one bill paid for.
#[derive(Default, Clone, Copy)]
struct Paid {
    units: Decimal,
    net: Decimal,
    /// What the rate moved between the receipt and its bill, not in the stock (`ReceiptBill::exchange`).
    exchange: Decimal,
    /// What it changed of the goods' cost afterwards (`ReceiptBill::price`), and that without VAT.
    change: Decimal,
    later: Decimal,
    /// What advances added to their cost (`ReceiptBill::ahead`).
    ahead: Decimal,
}

#[derive(Default)]
struct Stock {
    products: HashMap<Uuid, crate::items::ItemData>,
    values: HashMap<Uuid, crate::items::Valuation>,
    // (Receipt, bill) → what the bill paid for of the receipt.
    bills: HashMap<(Uuid, Uuid), Paid>,
    // Invoice → seller's product → actual units and cost issued (including delivery notes).
    sold: HashMap<Uuid, HashMap<Uuid, Sold>>,
}

impl Stock {
    async fn load(
        st: &AppState,
        ctx: &CompanyCtx,
        books: &Books,
        ic: &mut HashMap<Uuid, (usize, bool)>,
        since: Option<Date>,
        to: Date,
    ) -> AppResult<Self> {
        use crate::items::{self, EventKind};
        if ic.is_empty() {
            return Ok(Self::default());
        }
        let items = items::load_items(st, ctx).await?;
        let values = items::valuations_at(st, ctx, &items, Some(to)).await?;
        let products = items.into_iter().map(|x| (x.id, x.data)).collect();
        let mut stock = Self { products, values, ..Self::default() };
        if ic.values().any(|(_, sale)| !*sale) {
            let bills: HashMap<Uuid, _> = books.expenses().iter().map(|e| (e.id, e)).collect();
            for m in items::load_movements(st, ctx).await? {
                for b in m.data.shares() {
                    let bill = bills.get(&b.expense_id);
                    let dated = bill.zip(v::parse_date(&m.data.date));
                    let exchange = dated.and_then(|(e, d)| b.exchange(e, d)).map_or(Decimal::ZERO, |x| x.1);
                    let change = dated.and_then(|(e, d)| b.price(e, d)).map_or(Decimal::ZERO, |x| x.1);
                    let ahead =
                        dated.map(|(e, d)| b.ahead(e, d)).into_iter().flatten().map(|x| x.1 + x.2).sum::<Decimal>();
                    let net = bill.map_or(b.amount, |e| b.net(&e.data));
                    let paid = stock.bills.entry((m.id, b.expense_id)).or_default();
                    paid.units += b.quantity;
                    paid.net += net;
                    paid.exchange += exchange;
                    paid.ahead += ahead;
                    if !change.is_zero() {
                        paid.change += change;
                        paid.later += net - b.amount - exchange;
                    }
                }
            }
        }
        if ic.values().any(|(_, sale)| *sale) {
            // Goods billed again on a copy cost what the invoice that sent them took out of stock.
            let mut copies = HashMap::<Uuid, Vec<Uuid>>::new();
            for (copy, sent) in invoices::dispatches(books.invoices()) {
                copies.entry(sent).or_default().push(copy);
            }
            let mut delivered = HashMap::<(Uuid, Uuid), Sold>::new();
            for (&id, val) in &stock.values {
                // A seller that sold the stock before the Tax Group formed already
                // recognised the profit. No margin is deferred in that case.
                for a in val.history.iter().filter(|a| since.is_none_or(|d| a.date >= d)) {
                    let (units, cost) = (-a.quantity, a.variance - a.value);
                    match a.kind {
                        EventKind::Sale => {
                            let billed = copies.get(&a.source_id).into_iter().flatten().chain([&a.source_id]);
                            for sale in billed.filter(|x| ic.contains_key(x)) {
                                stock.sold.entry(*sale).or_default().entry(id).or_default().add(units, cost);
                            }
                        }
                        EventKind::Delivery => delivered.entry((a.source_id, id)).or_default().add(units, cost),
                        _ => {}
                    }
                }
            }
            if !delivered.is_empty() {
                let whole = delivered.clone();
                for (sale, note, item, units) in crate::orders::billed_deliveries(st, ctx, books.invoices()).await? {
                    let cost = delivered.get_mut(&(note, item)).and_then(|d| d.take(units));
                    // Billed again after a credit note: they cost the same.
                    let again = || whole.get(&(note, item)).copied()?.take(units);
                    let Some(cost) = cost.or_else(again) else { continue };
                    if let Some(&link) = ic.get(&sale) {
                        ic.insert(note, link);
                        stock.sold.entry(sale).or_default().entry(item).or_default().add(units, cost);
                    }
                }
            }
        }
        Ok(stock)
    }

    /// Item ids are company-local. Match a common SKU, or a unique name and unit. A single
    /// product on the invoice needs no common catalogue. Never pool unlike goods by sale price.
    fn product(&self, sold: &HashMap<Uuid, Sold>, buyer: &crate::items::ItemData) -> Option<Uuid> {
        if sold.len() == 1 {
            return sold.keys().next().copied();
        }
        let unique = |test: &dyn Fn(&crate::items::ItemData) -> bool| {
            let mut ids = sold.keys().filter(|id| test(&self.products[id]));
            let id = *ids.next()?;
            ids.next().is_none().then_some(id)
        };
        if let Some(sku) = buyer.sku.as_deref().filter(|s| !s.is_empty())
            && let Some(id) = unique(&|p| p.sku.as_deref().is_some_and(|s| v::fold(s) == v::fold(sku)))
        {
            return Some(id);
        }
        unique(&|p| p.unit_code == buyer.unit_code && v::fold(&p.name) == v::fold(&buyer.name))
    }
}

/// A billed receipt and the entry clearing it are one internal purchase. Eliminate their
/// payable and cost lines on the dates actually posted, including when a bill arrives later.
/// Defer profit in the units still held by the buyer (IFRS 10.B86(c)). `since`: each member's first day in a Tax
/// Group, its start or a later subsidiary's joining day (MD 301/2024 Art. 6(2); CT Law Art. 40(9)); the group
/// statements pass `None`s.
pub(crate) async fn eliminations(
    st: &AppState,
    members: &[(&CompanyCtx, &Books)],
    ids: &[Identity],
    basis: Basis,
    since: &[Option<Date>],
    to: Date,
) -> AppResult<Eliminations> {
    use crate::items::EventKind;
    let mut out = Eliminations {
        links: members.iter().enumerate().map(|(i, (_, b))| intercompany(b, i, ids)).collect(),
        adjustments: vec![vec![]; members.len()],
        capital: vec![HashMap::new(); members.len()],
        held: Vec::new(),
    };
    if basis != Basis::Accrual {
        return Ok(out);
    }
    if out.links.iter().any(|m| m.values().any(|(_, sale)| *sale)) {
        out.transfers(members, since, to);
    }
    if !out.links.iter().any(|m| m.values().any(|(_, sale)| !*sale)) {
        return Ok(out);
    }
    let mut stock = Vec::with_capacity(members.len());
    for (((ctx, books), ic), since) in members.iter().zip(&mut out.links).zip(since) {
        stock.push(Stock::load(st, ctx, books, ic, *since, to).await?);
    }
    // Trading goods the buyer keeps as a fixed asset: neither a receipt nor the seller's register carries their margin, and
    // the depreciation of the price stays in the group's costs, so all of it is left out.
    for (i, (_, books)) in members.iter().enumerate() {
        for e in books.expenses().iter().filter(|e| e.data.capitalize && !e.data.credit_note) {
            let (Some(&(j, false)), Some(number)) = (out.links[i].get(&e.id), &e.data.document_number) else {
                continue;
            };
            let both = since[i].max(since[j]);
            let Some(date) = e.data.tax_point().filter(|d| *d <= to && both.is_none_or(|s| *d >= s)) else { continue };
            let credited = books.expenses().iter().any(|c| {
                c.data.credit_note
                    && c.data.original_document.as_ref() == Some(number)
                    && out.links[i].get(&c.id) == Some(&(j, false))
                    && c.data.tax_point().is_some_and(|d| d <= to)
            });
            let Some(s) = members[j].1.invoices().iter().find(|s| {
                s.issued()
                    && s.kind == "invoice"
                    && out.links[j].get(&s.id) == Some(&(i, true))
                    && s.number.as_ref() == Some(number)
                    && s.doc.input.lines.iter().all(|l| l.item_type == "G" && l.asset_id.is_none())
            }) else {
                continue;
            };
            let (Some(sold), t) = (stock[j].sold.get(&s.id), s.doc.totals()) else { continue };
            let net = e.data.totals().net_aed;
            let amount = net - sold.values().map(|x| x.cost).sum::<Decimal>();
            if !credited && net == t.tax_inclusive_aed - t.tax_total_aed && !amount.is_zero() {
                out.held.push(Held { seller: j, buyer: i, kind: "goods", number: number.clone(), date, amount });
            }
        }
    }
    let dispatched: Vec<HashMap<Uuid, Uuid>> = members.iter().map(|m| invoices::dispatches(m.1.invoices())).collect();
    for (i, buyer) in stock.iter().enumerate() {
        if buyer.bills.is_empty() {
            continue;
        }
        let mut received = Received::default();
        // The items with internal goods, and what the sellers' books took back of them: item, units, seller, day and cost.
        let (mut items, mut returned) = (BTreeSet::new(), Vec::new());
        // Per item and credit note, the one of the invoices it names that is followed: it counts once.
        let mut named = HashMap::new();
        for e in members[i].1.expenses().iter().filter(|e| !e.data.credit_note) {
            let Some(&(j, false)) = out.links[i].get(&e.id) else { continue };
            let Some(number) = e.data.document_number.as_deref() else { continue };
            let Some(s) = members[j].1.invoices().iter().find(|s| {
                s.issued()
                    && s.kind == "invoice"
                    && out.links[j].get(&s.id) == Some(&(i, true))
                    && s.number.as_deref() == Some(number)
            }) else {
                continue;
            };
            let Some(mut sold) = stock[j].sold.get(&s.id).cloned() else { continue };
            let net = e.data.totals().net_aed;
            // Goods received before both were members were bought from a third party. A receipt shared by several
            // bills traces this bill's units and amount only.
            let share = |a: &crate::items::Applied| {
                (a.kind == EventKind::Receipt && since[i].max(since[j]).is_none_or(|d| a.date >= d))
                    .then(|| buyer.bills.get(&(a.source_id, e.id)).copied())
                    .flatten()
            };
            let receipts: Decimal =
                buyer.values.values().flat_map(|v| &v.history).filter_map(share).map(|p| p.net).sum();
            if receipts > net
                || net <= Decimal::ZERO
                || net != s.doc.totals().tax_inclusive_aed - s.doc.totals().tax_total_aed
            {
                continue;
            }
            let mut ids: Vec<_> =
                buyer.values.keys().filter(|id| buyer.values[id].history.iter().any(|a| share(a).is_some())).collect();
            ids.sort();
            for id in ids {
                let Some(product) = stock[j].product(&sold, &buyer.products[id]) else { continue };
                let cost = sold.get_mut(&product).expect("matched product");
                items.insert(*id);
                for a in stock[j].values[&product].history.iter().filter(|a| a.kind == EventKind::Return) {
                    // On the invoice or on a copy of it, whose goods the first one sent.
                    let first = |id: Uuid| dispatched[j].get(&id).copied().unwrap_or(id);
                    let of_sale = |n: &invoices::Stored| {
                        n.id == a.source_id
                            && n.doc.input.credit_note.as_ref().is_some_and(|c| {
                                let others = c.references.iter().filter_map(|r| r.invoice_id);
                                c.original_invoice_id.into_iter().chain(others).any(|of| first(of) == first(s.id))
                            })
                    };
                    let linked = out.links[j].get(&a.source_id) == Some(&(i, true));
                    if linked
                        && members[j].1.invoices().iter().any(of_sale)
                        && *named.entry((*id, a.source_id)).or_insert(s.id) == s.id
                    {
                        returned.push((*id, a.quantity, (j, a.date, a.value)));
                    }
                }
                for a in buyer.values[id].history.iter() {
                    let Some(paid) = share(a) else { continue };
                    let Some(part) = cost.take(paid.units) else { continue };
                    out.links[i].insert(a.source_id, (j, false));
                    let x = received.margins.entry(a.source_id).or_default();
                    (x.seller, x.margin) = (j, x.margin + paid.net - paid.exchange - paid.later - part);
                    (x.change, x.later) = (x.change + paid.change + paid.ahead, x.later + paid.later + paid.ahead);
                    x.numbers.push(number.to_owned());
                }
            }
        }
        // Both books show the goods gone back: the buyer's write-off of as many units, the nearest within a month.
        for (id, units, back) in returned {
            let day = back.1;
            let apart = |a: &crate::items::Applied| (a.date - day).whole_days().abs();
            let sent = buyer.values[&id].history.iter().filter(|a| {
                a.kind == EventKind::Adjustment
                    && a.quantity == -units
                    && apart(a) <= 31
                    && !received.sent_back.contains_key(&a.source_id)
            });
            let sent = sent.min_by_key(|a| apart(a)).map(|a| (a.source_id, back));
            received.sent_back.extend(sent);
        }
        // A seller's credit note for a price, taken off the goods it sold.
        let notes = members[i].1.expenses().iter().filter(|e| e.data.credit_note);
        let notes = notes.filter(|e| out.links[i].get(&e.id).is_some_and(|l| !l.1)).map(|e| e.id).collect();
        for (landed, note) in crate::assembly::landed_credits(st, members[i].0, &notes).await? {
            let link = out.links[i][&note];
            let of_it = |a: &crate::items::Applied| {
                a.source_id == landed
                    && a.receipt.and_then(|r| received.margins.get(&r)).is_some_and(|x| x.seller == link.0)
            };
            if buyer.values.values().flat_map(|v| &v.history).any(of_it) {
                out.links[i].insert(landed, link);
                received.credits.insert(landed);
            }
        }
        // What is made of these goods carries their margin too.
        loop {
            let of = |id: &Uuid| buyer.values[id].history.iter().filter(|a| a.kind == EventKind::Assembly);
            let taken: HashSet<Uuid> =
                items.iter().flat_map(of).filter(|a| a.quantity < Decimal::ZERO).map(|a| a.source_id).collect();
            let made = |id: &&Uuid| of(id).any(|a| a.quantity > Decimal::ZERO && taken.contains(&a.source_id));
            let more: Vec<Uuid> = buyer.values.keys().filter(|id| !items.contains(*id)).filter(made).copied().collect();
            if more.is_empty() {
                break;
            }
            items.extend(more);
        }
        let histories: Vec<_> = items.iter().map(|id| buyer.values[id].history.as_slice()).collect();
        out.stock_changes(i, &histories, &received);
    }
    Ok(out)
}

async fn report(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Query(q): Query<ReportQuery>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, gid).await?;
    let kind = q.kind.unwrap_or_else(|| "pl".into());
    if !["pl", "bs", "tb"].contains(&kind.as_str()) {
        return Err(AppError::field("kind", "invalid"));
    }
    let parse = |field: &'static str, s: &Option<String>| {
        s.as_deref().map(|d| v::parse_date(d).ok_or_else(|| AppError::field(field, "invalid_date"))).transpose()
    };
    let to = parse("to", &q.to)?.unwrap_or_else(invoices::today);
    let year_start = ledger::year_start(to, g.year_end_month);
    let from = parse("from", &q.from)?.unwrap_or(year_start);
    if from > to {
        return Err(AppError::field("from", "out_of_range"));
    }
    let basis = q.basis.unwrap_or_default();
    let members = load_members(&st, &auth, gid, &g, &kind, basis).await?;
    let ids: Vec<_> = members.iter().map(|m| m.identity.clone()).collect();
    let books: Vec<_> = members.iter().map(|m| (&m.ctx, &m.books)).collect();
    let mut adjustments = eliminations(&st, &books, &ids, basis, &vec![None; books.len()], to).await?;
    let exchange = exchange(&books.iter().map(|b| b.1).collect::<Vec<_>>(), &adjustments.links, to);
    for x in &exchange {
        adjustments.adjustments[x.buyer].push(Posting {
            date: x.settled,
            source: "expense_payment",
            source_id: None,
            reference: String::new(),
            memo: String::new(),
            lines: vec![ledger::signed(acct::FX_DIFFERENCES, x.amount), ledger::signed(DIFFERENCES, -x.amount)],
        });
    }
    let sides: Vec<Side> = members.iter().enumerate().map(|(i, m)| adjustments.side(i, &m.postings)).collect();
    let account_kind = |i: usize, code: &str| {
        let a = members[i].books.account(code);
        (a.kind, a.role)
    };
    let consolidated = |from| {
        let (mut m, mut mm) = matrix(&sides, account_kind, from, to);
        adjustments.apply(&mut m, from, to);
        for x in exchange.iter().filter(|x| from.is_none_or(|f| f <= x.held.0) && x.held.1 <= to) {
            if let Some(pair) = mm.iter_mut().find(|p| (p.seller, p.buyer) == (x.seller, x.buyer)) {
                (pair.purchases, pair.difference) = (pair.purchases - x.amount, pair.difference + x.amount);
            }
        }
        mm.retain(|p| !p.difference.is_zero());
        (m, mm)
    };
    let (statement, mismatches) = match kind.as_str() {
        "pl" => {
            let (m, mm) = consolidated(Some(from));
            (profit_and_loss(&members, &m), mm)
        }
        "bs" => {
            let (all, mm) = consolidated(None);
            let (current, _) = consolidated(Some(year_start));
            (balance_sheet(&members, &all, &current), mm)
        }
        _ => {
            let (m, mm) = consolidated(None);
            (trial_balance(&members, &m), mm)
        }
    };
    let no_trn: Vec<Uuid> =
        members.iter().filter(|m| m.trn.as_deref().is_none_or(str::is_empty)).map(|m| m.ctx.id).collect();
    Ok(Json(json!({
        "group": group_json(gid, &g), "kind": kind, "basis": basis,
        "from": (kind == "pl").then(|| from.to_string()), "to": to.to_string(), "year_start": year_start.to_string(),
        "columns": members.iter().map(|m| json!({ "id": m.ctx.id, "name": m.name })).collect::<Vec<_>>(),
        "sections": statement.sections, "totals": statement.totals,
        "mismatches": mismatches, "no_trn": no_trn,
    })))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/groups", get(list).post(create))
        .route("/api/groups/{id}", axum::routing::put(update).delete(delete))
        .route("/api/groups/{id}/report", get(report))
        .route("/api/groups/{id}/intercompany", get(reconcile))
        .route("/api/groups/{id}/intercompany/{invoice_id}/mirror", axum::routing::post(mirror))
        .route("/api/groups/{id}/vat-group", get(crate::vat_group::get).put(crate::vat_group::put))
        .route(
            "/api/companies/{cid}/vat-group/grant",
            get(crate::vat_group::get_grant).put(crate::vat_group::put_grant),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two members of one VAT group: a document with the group's TRN is the one's whose TIN or name it has; one that says
    /// neither names no member for sure.
    #[test]
    fn members_with_one_trn_are_told_apart() {
        let member = |trn: &str, tin: &str, name: &str| Identity {
            trn: Some(trn.into()),
            tin: Some(tin.into()),
            names: vec![v::fold(name)],
        };
        let group = "100123456700003";
        let all = [
            member("100999999900003", "1009999999", "Falcon"),
            member(group, "1111111111", "Oasis"),
            member(group, "1222222222", "Palm"),
        ];
        let of = |i, tin, name| counterpart(&all, i, Some(group), tin, name);
        assert_eq!(of(0, Some("1222222222"), "Palm Trading"), Ok(Some(2)));
        assert_eq!(of(0, Some("1001234567"), "PALM"), Ok(Some(2)), "the TRN's own digits name nobody");
        assert_eq!(of(0, None, "Dana"), Err(1));
        assert_eq!(of(1, None, "Dana"), Ok(Some(2)), "only one other");
        assert_eq!(counterpart(&all, 1, Some("100999999900003"), None, "x"), Ok(Some(0)));
        assert_eq!(counterpart(&all, 1, None, None, "Palm"), Ok(None));
    }
    use crate::ledger::PostLine;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// What the stock events `(day, kind, quantity, value, on hand after)` leave of the margins of the receipts `margins`
    /// (`(event, seller, margin)`), received by the third member: each receipt's day and part, and what came out of them for
    /// each member.
    fn stock_margins(
        events: &[(Date, crate::items::EventKind, &str, &str, &str)],
        margins: &[(usize, usize, &str)],
    ) -> (Vec<(usize, Date, Decimal)>, Vec<Decimal>) {
        let history: Vec<_> = events
            .iter()
            .enumerate()
            .map(|(k, &(date, kind, quantity, value, on_hand))| crate::items::Applied {
                date,
                kind,
                quantity: d(quantity),
                unit_cost: Decimal::ZERO,
                value: d(value),
                on_hand: d(on_hand),
                average: Decimal::ZERO,
                location_id: Uuid::nil(),
                location_on_hand: d(on_hand),
                source_id: Uuid::from_u128(k as u128 + 1),
                reference: String::new(),
                lots: Vec::new(),
                expense_linked: false,
                produced: false,
                variance: Decimal::ZERO,
                written_down: Decimal::ZERO,
                pool: Uuid::nil(),
                priced: Vec::new(),
                receipt: None,
                back: Vec::new(),
                dims: Default::default(),
            })
            .collect();
        let internal = |&(k, seller, margin): &(usize, usize, &str)| {
            (Uuid::from_u128(k as u128 + 1), Internal { seller, margin: d(margin), ..Default::default() })
        };
        let out = eliminate(&history, margins.iter().map(internal).collect());
        let stock = |p: &Posting| -> Decimal {
            p.lines.iter().filter(|l| l.account == acct::INVENTORY).map(|l| l.debit - l.credit).sum()
        };
        let released = |list: &Vec<Posting>| -> Decimal {
            let differs = |p: &&Posting| p.lines.iter().any(|l| l.account == DIFFERENCES);
            list.iter().filter(|p| !differs(p)).map(stock).sum()
        };
        let released = out.adjustments.iter().map(released).collect();
        (out.held.iter().map(|x| (x.seller, x.date, x.amount)).collect(), released)
    }

    fn eliminate(history: &[crate::items::Applied], margins: HashMap<Uuid, Internal>) -> Eliminations {
        let mut out = Eliminations {
            links: vec![HashMap::new(); 3],
            adjustments: vec![Vec::new(); 3],
            capital: vec![HashMap::new(); 3],
            held: Vec::new(),
        };
        out.stock_changes(2, &[history], &Received { margins, ..Default::default() });
        out
    }

    /// A stock event of the day `day` of March 2026 at `place`.
    fn event(
        day: u8,
        kind: crate::items::EventKind,
        quantity: &str,
        cost: Option<&str>,
        place: u128,
    ) -> crate::items::Event {
        crate::items::Event {
            date: date!(2026 - 03 - 01).replace_day(day).unwrap(),
            transfer_order: None,
            kind,
            quantity: d(quantity),
            unit_cost: cost.map(d),
            written_to: None,
            location: Uuid::from_u128(place),
            source_id: Uuid::from_u128(100 + u128::from(day)),
            reference: String::new(),
            expense_linked: false,
            produced: false,
            lots: Vec::new(),
            receipt: None,
            dims: Default::default(),
        }
    }

    /// The margin of the receipt of `day`: in the price it came in at, and what a bill of `later` more added to it.
    fn margin_of(day: u128, margin: &str, later: &str) -> HashMap<Uuid, Internal> {
        let x = Internal { margin: d(margin), change: d(later), later: d(later), ..Default::default() };
        HashMap::from([(Uuid::from_u128(100 + day), x)])
    }

    /// What the eliminations change of stock, cost of sales and stock adjustments, and the margin still held.
    fn group_effect(out: &Eliminations) -> [Decimal; 4] {
        let of = |code: &str| {
            let lines = out.adjustments.iter().flatten().flat_map(|p| &p.lines).filter(|l| l.account == code);
            lines.map(|l| l.debit - l.credit).sum()
        };
        let held = out.held.iter().map(|x| x.amount).sum();
        [of(acct::INVENTORY), of(acct::COST_OF_SALES), of(acct::STOCK_ADJUSTMENTS), held]
    }

    /// Five units resold before their receipt from a member is recorded: seller's cost 400,000, price 500,000. Nothing is
    /// left in stock, and the group's cost of sales is 400,000, also where the sale was costed at 90,000 a unit
    /// (450,000 - 50,000). Three of them sold before, two are held with 40,000 of margin.
    #[test]
    fn goods_resold_before_their_receipt_hold_no_margin() {
        use crate::items::EventKind::{Receipt, Sale};
        let early = |sold: &str, average: &str| {
            let events = vec![event(1, Sale, sold, None, 1), event(2, Receipt, "5", Some("100000"), 1)];
            let history = crate::items::value(events, d(average)).history;
            group_effect(&eliminate(&history, margin_of(2, "100000", "0")))
        };
        assert_eq!(early("-5", "100000"), [d("0"), d("-100000"), d("0"), d("0")]);
        assert_eq!(early("-5", "90000"), [d("0"), d("-50000"), d("0"), d("0")]);
        assert_eq!(early("-3", "100000"), [d("-40000"), d("-60000"), d("0"), d("40000")]);
    }

    /// Costs kept per location: ten units from a member at A (500,000, margin 100,000), ten bought outside at B. A
    /// write-down of B by 80,000 and its sale leave A's margin alone. Four units sent from A to B take 40,000 along, and
    /// half of B's then sold release 20,000 of it.
    #[test]
    fn margins_stay_with_the_location_of_their_goods() {
        use crate::items::EventKind::{Receipt, Sale, Transfer, Value};
        let bought = [event(1, Receipt, "10", Some("50000"), 1), event(2, Receipt, "10", Some("50000"), 2)];
        let effect = |more: &[crate::items::Event], from: Date| {
            let events = [&bought[..], more].concat();
            let history = crate::items::value_with(events, Decimal::ZERO, Some(from)).history;
            group_effect(&eliminate(&history, margin_of(1, "100000", "0")))
        };
        let down = event(3, Value, "0", Some("-80000"), 2);
        let untouched = [d("-100000"), d("0"), d("0"), d("100000")];
        assert_eq!(effect(std::slice::from_ref(&down), date!(2026 - 03 - 01)), untouched);
        assert_eq!(effect(&[down.clone(), event(4, Sale, "-10", None, 2)], date!(2026 - 03 - 01)), untouched);
        // One average for both until the 3rd: B holds half of the margin.
        assert_eq!(effect(&[down], date!(2026 - 03 - 03)), [d("-50000"), d("0"), d("-50000"), d("50000")]);
        let sent = event(4, Transfer, "-4", None, 1);
        let arrived = crate::items::Event { location: Uuid::from_u128(2), quantity: d("4"), ..sent.clone() };
        let moved = effect(&[sent, arrived, event(5, Sale, "-7", None, 2)], date!(2026 - 03 - 01));
        assert_eq!(moved, [d("-80000"), d("-20000"), d("0"), d("80000")]);
    }

    /// Ten units from a member at 100 each, a margin of 200, are made into ten desks: four sold release 80 and hold 120. Taken
    /// apart into goods worth 600 and 400, the margin follows by value: the first sold on releases 120 and holds 80.
    #[test]
    fn margins_go_on_into_what_is_made_of_the_goods() {
        use crate::items::EventKind::{Assembly, Receipt, Sale};
        let value = |events: Vec<crate::items::Event>| crate::items::value(events, Decimal::ZERO).history;
        let used = value(vec![event(1, Receipt, "10", Some("100"), 1), event(2, Assembly, "-10", None, 1)]);
        let desks = value(vec![event(2, Assembly, "10", Some("100"), 1), event(3, Sale, "-4", None, 1)]);
        let run = |histories: &[&[crate::items::Applied]]| {
            let received = Received { margins: margin_of(1, "200", "0"), ..Default::default() };
            let mut out = eliminate(&[], HashMap::new());
            out.stock_changes(2, histories, &received);
            group_effect(&out)
        };
        // Whatever item comes first in the list.
        assert_eq!(run(&[&used, &desks]), ["-120", "-80", "0", "120"].map(d));
        assert_eq!(run(&[&desks, &used]), ["-120", "-80", "0", "120"].map(d));
        let first = value(vec![event(2, Assembly, "10", Some("60"), 1), event(3, Sale, "-10", None, 1)]);
        let second = value(vec![event(2, Assembly, "10", Some("40"), 1)]);
        assert_eq!(run(&[&first, &second, &used]), ["-80", "-120", "0", "80"].map(d));
    }

    /// All ten sold on release the 200; four that come back hold 80 again. Four sent back to the seller leave at the 80 they
    /// cost the group, which its books hold again: no loss, and 120 held on the other six. A seller's credit of 50 for the
    /// price is margin: 150 held, the group's cost as it was.
    #[test]
    fn goods_sent_back_and_credited_bring_their_margin_along() {
        use crate::items::EventKind::{Adjustment, Landed, Receipt, Return, Sale};
        let received = event(1, Receipt, "10", Some("100"), 1);
        let history = |more: Vec<crate::items::Event>| {
            crate::items::value([vec![received.clone()], more].concat(), Decimal::ZERO).history
        };
        let mut back = history(vec![event(2, Sale, "-10", None, 1), event(3, Return, "4", None, 1)]);
        back[2].back = vec![(back[1].source_id, d("4"))];
        assert_eq!(group_effect(&eliminate(&back, margin_of(1, "200", "0"))), ["-80", "-120", "0", "80"].map(d));

        let sent = history(vec![event(2, Adjustment, "-4", None, 1)]);
        let run = |history: &[crate::items::Applied], received: Received| {
            let mut out = eliminate(&[], HashMap::new());
            out.stock_changes(2, &[history], &received);
            group_effect(&out)
        };
        let margins = || margin_of(1, "200", "0");
        // The buyer's write-off of 400 is taken out.
        let back = |day: u8, cost: &str| (0, date!(2026 - 03 - 01).replace_day(day).unwrap(), d(cost));
        let ids = |to| HashMap::from([(sent[1].source_id, to)]);
        let gone = run(&sent, Received { margins: margins(), sent_back: ids(back(2, "320")), ..Default::default() });
        assert_eq!(gone, ["-120", "0", "-400", "120"].map(d));
        // The seller's books take them back on the 5th only: until then 320 of the group's cost is lost, on that day it is
        // there again, and each period keeps its own part.
        let mut out = eliminate(&[], HashMap::new());
        let received_later = Received { margins: margins(), sent_back: ids(back(5, "320")), ..Default::default() };
        out.stock_changes(2, &[&sent], &received_later);
        assert_eq!(group_effect(&out), gone);
        let on = |day: u8, code: &str| -> Decimal {
            let list = out.adjustments.iter().flatten().filter(|p| p.date.day() == day);
            list.flat_map(|p| &p.lines).filter(|l| l.account == code).map(|l| l.debit - l.credit).sum()
        };
        assert_eq!((on(2, acct::STOCK_ADJUSTMENTS), on(5, acct::STOCK_ADJUSTMENTS)), (d("-80"), d("-320")));
        assert_eq!((on(2, acct::INVENTORY), on(5, acct::INVENTORY)), (d("80"), d("0")));

        let credit = crate::items::Event {
            receipt: Some(crate::items::LandedReceipt { id: received.source_id, largest_remainder: true }),
            ..event(4, Landed, "0", Some("-50"), 1)
        };
        let credited = history(vec![credit]);
        let ids = HashSet::from([credited[1].source_id]);
        let held = run(&credited, Received { margins: margins(), credits: ids, ..Default::default() });
        assert_eq!(held, ["-150", "0", "0", "150"].map(d));
    }

    /// A unit from a member at 100 that cost it 80, and one from outside at 60, lie at 80 each. The member's own goes back:
    /// its books hold it at 80 again, the one left cost the group 60, and 60 is its cost of sales when sold.
    #[test]
    fn goods_sent_back_from_mixed_stock_leave_the_others_at_their_cost() {
        use crate::items::EventKind::{Adjustment, Receipt, Sale};
        let run = |kinds: &[crate::items::EventKind]| {
            let mut events = vec![event(1, Receipt, "1", Some("100"), 1), event(2, Receipt, "1", Some("60"), 1)];
            events.extend((3..).zip(kinds).map(|(n, kind)| event(n, *kind, "-1", None, 1)));
            let back = events.iter().filter(|e| e.kind == Adjustment);
            let sent_back = back.map(|e| (e.source_id, (0, e.date, d("80")))).collect();
            let valued = crate::items::value(events, Decimal::ZERO);
            let mut out = eliminate(&[], HashMap::new());
            let received = Received { margins: margin_of(1, "20", "0"), sent_back, ..Default::default() };
            out.stock_changes(2, &[&valued.history], &received);
            (valued.value, group_effect(&out))
        };
        assert_eq!(run(&[Adjustment]), (d("80"), ["-20", "0", "-80", "20"].map(d)));
        // Whichever goes first, the sale or the return.
        for both in [[Adjustment, Sale], [Sale, Adjustment]] {
            assert_eq!(run(&both), (d("0"), ["0", "-20", "-80", "0"].map(d)), "{both:?}");
        }
    }

    /// A unit that cost the group 80 is sold on before its receipt at 100 is recorded, and the customer brings it back: the
    /// 20 its sale earned are held again.
    #[test]
    fn goods_sold_before_their_receipt_come_back_with_their_margin() {
        use crate::items::EventKind::{Receipt, Return, Sale};
        let events =
            vec![event(1, Sale, "-1", None, 1), event(2, Receipt, "1", Some("100"), 1), event(3, Return, "1", None, 1)];
        let sale = (events[0].source_id, Decimal::ONE);
        let mut history = crate::items::value(events, d("100")).history;
        assert_eq!(history[1].back, [sale], "the receipt settles the sale");
        history[2].back = vec![sale];
        assert_eq!(group_effect(&eliminate(&history, margin_of(2, "20", "0"))), ["-20", "0", "0", "20"].map(d));
        assert_eq!(group_effect(&eliminate(&history[..2], margin_of(2, "20", "0"))), ["0", "-20", "0", "0"].map(d));
    }

    /// Goods bought inside the group for 110 that cost it 90, 50 of it duty, written down to 70: a loss of 20. The duty comes
    /// back: the buyer holds them at 60 without a loss, the group at 40 without one.
    #[test]
    fn duty_taken_back_brings_back_the_margin_a_write_down_absorbed() {
        use crate::items::EventKind::{Excise, Receipt, Value};
        let events = [
            event(1, Receipt, "1", Some("110"), 1),
            event(2, Value, "0", Some("-40"), 1),
            event(3, Excise, "0", Some("-50"), 1),
        ];
        let run = |n: usize| {
            let valued = crate::items::value(events[..n].to_vec(), Decimal::ZERO);
            let [stock, _, loss, held] = group_effect(&eliminate(&valued.history, margin_of(1, "20", "0")));
            // The buyer's own entries on 5100: the write-down and what came off it.
            let own: Decimal = valued.history[1..]
                .iter()
                .map(|a| a.written_down - if a.kind == Value { a.value } else { d("0") })
                .sum();
            (valued.value + stock, own + loss, held)
        };
        assert_eq!(run(2), (d("70"), d("20"), d("0")));
        assert_eq!(run(3), (d("40"), d("0"), d("20")));
    }

    /// Goods that cost the seller 80,000 come in at 100,000 and are billed at 120,000: they stay at 80,000 in the group,
    /// written down to 90,000 before the bill or not, and also once the write-down is taken back. Resold before the
    /// bill, their cost of sales is 80,000.
    #[test]
    fn a_dearer_bill_between_members_leaves_the_group_cost() {
        use crate::items::EventKind::{Price, Receipt, Sale, Value};
        let bill = crate::items::Event {
            source_id: Uuid::from_u128(101),
            receipt: Some(crate::items::LandedReceipt { id: Uuid::from_u128(101), largest_remainder: true }),
            ..event(5, Price, "0", Some("20000"), 1)
        };
        let group = |more: &[crate::items::Event]| {
            let events = [&[event(1, Receipt, "1", Some("100000"), 1), bill.clone()], more].concat();
            let valued = crate::items::value(events, Decimal::ZERO);
            let [stock, sales, adjusted, held] =
                group_effect(&eliminate(&valued.history, margin_of(1, "20000", "20000")));
            (valued.value + stock, sales, adjusted, held)
        };
        let down = event(3, Value, "0", Some("-10000"), 1);
        assert_eq!(group(&[]), (d("80000"), d("0"), d("0"), d("40000")));
        assert_eq!(group(std::slice::from_ref(&down)), (d("80000"), d("0"), d("-10000"), d("10000")));
        // The buyer takes back 30,000, its own 10,000 and the 20,000 of the bill: no gain of the group.
        let up = event(6, Value, "0", Some("30000"), 1);
        assert_eq!(group(&[down, up]), (d("80000"), d("0"), d("20000"), d("40000")));
        assert_eq!(group(&[event(2, Sale, "-1", None, 1)]), (d("0"), d("-20000"), d("0"), d("0")));
    }

    /// Two members sold the third the same goods for 500,000 each, at costs of 400,000 and 600,000: margins of 100,000 and
    /// -100,000. Half sold on, each has half of its own left; all sold on, nothing is.
    #[test]
    fn margins_that_cancel_go_out_with_the_goods() {
        use crate::items::EventKind::{Receipt, Sale};
        let day = |n: u8| date!(2025 - 03 - 01).replace_day(n).unwrap();
        let events = [
            (day(1), Receipt, "10", "500000", "10"),
            (day(2), Receipt, "10", "500000", "20"),
            (day(3), Sale, "-10", "-500000", "10"),
            (day(4), Sale, "-10", "-500000", "0"),
        ];
        let margins = [(0, 0, "100000"), (1, 1, "-100000")];
        let (left, out) = stock_margins(&events[..3], &margins);
        assert_eq!(left, [(0, day(1), d("50000")), (1, day(2), d("-50000"))]);
        assert_eq!(out, [d("50000"), d("-50000"), d("0")]);
        let (left, out) = stock_margins(&events, &margins);
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(out, [d("100000"), d("-100000"), d("0")]);
    }

    /// Two receipts with 40,000 of margin each, written down by 80,000 and back: each has its 40,000 again, on its own day.
    /// Half of the goods sold in between, 40,000 comes back, 20,000 to each.
    #[test]
    fn a_write_down_taken_back_returns_to_its_receipts() {
        use crate::items::EventKind::{Receipt, Sale, Value};
        let day = |n: u8| date!(2024 - 01 - 01).replace_day(n).unwrap();
        let margins = [(0, 0, "40000"), (1, 0, "40000")];
        let down = [
            (day(1), Receipt, "10", "200000", "10"),
            (day(2), Receipt, "10", "200000", "20"),
            (day(3), Value, "0", "-80000", "20"),
        ];
        assert!(stock_margins(&down, &margins).0.is_empty());
        let back = [&down[..], &[(day(4), Value, "0", "80000", "20")]].concat();
        let (left, out) = stock_margins(&back, &margins);
        assert_eq!(left, [(0, day(1), d("40000")), (0, day(2), d("40000"))]);
        assert_eq!(out[0], d("0"));
        let sold = [&down[..], &[(day(4), Sale, "-10", "-160000", "10"), (day(5), Value, "0", "40000", "10")]].concat();
        let (left, _) = stock_margins(&sold, &margins);
        assert_eq!(left, [(0, day(1), d("20000")), (0, day(2), d("20000"))]);
    }

    /// Margins of 40 and 30 of one seller and 9 of another, half of the goods sold on: 20, 4.50 and 15 are left.
    #[test]
    fn each_receipt_keeps_its_part_of_the_margin() {
        use crate::items::EventKind::{Receipt, Sale};
        let day = |n: u8| date!(2026 - 01 - 01).replace_day(n).unwrap();
        let events = [
            (day(1), Receipt, "10", "400", "10"),
            (day(2), Receipt, "10", "400", "20"),
            (day(3), Receipt, "20", "800", "40"),
            (day(4), Sale, "-20", "-800", "20"),
        ];
        let (left, _) = stock_margins(&events, &[(0, 0, "40"), (1, 1, "9"), (2, 0, "30")]);
        assert_eq!(left, [(0, day(1), d("20")), (1, day(2), d("4.50")), (0, day(3), d("15"))]);
    }

    fn post(date: Date, id: Uuid, lines: Vec<PostLine>) -> Posting {
        Posting { date, source: "invoice", source_id: Some(id), reference: String::new(), memo: String::new(), lines }
    }

    fn kind(code: &str) -> AccountType {
        match code.as_bytes()[0] {
            b'1' => AccountType::Asset,
            b'2' => AccountType::Liability,
            b'3' => AccountType::Equity,
            b'4' => AccountType::Income,
            _ => AccountType::Expense,
        }
    }

    #[test]
    fn group_retention() {
        let (sale, bill) = (Uuid::now_v7(), Uuid::now_v7());
        let day = date!(2026 - 03 - 15);
        let release = date!(2026 - 04 - 15);
        let mut a =
            vec![post(day, sale, vec![PostLine::debit("1106", d("5000")), PostLine::credit("1100", d("5000"))])];
        let mut b =
            vec![post(day, bill, vec![PostLine::credit("2010", d("5000")), PostLine::debit("2000", d("5000"))])];
        for entries in [&mut a, &mut b] {
            entries.push(ledger::flipped(Posting { date: release, ..entries[0].clone() }));
        }
        let sides = [
            Side { postings: &a, intercompany: &HashMap::from([(sale, (1, true))]), capital: &HashMap::new() },
            Side { postings: &b, intercompany: &HashMap::from([(bill, (0, false))]), capital: &HashMap::new() },
        ];
        for to in [day, release] {
            let (m, _) = matrix(
                &sides,
                |i, c| {
                    (
                        kind(c),
                        match (i, c) {
                            (0, "1106") => Some("1105"),
                            (1, "2010") => Some("2010"),
                            _ => None,
                        },
                    )
                },
                None,
                to,
            );
            for (balances, elim) in m.rows.values() {
                assert_eq!(balances.iter().sum::<Decimal>() + elim, Decimal::ZERO);
            }
        }
        assert!(!eliminated("1105", AccountType::Asset, None));
    }

    /// A sells B 10,000 and gets a post-dated cheque: neither the balance nor the cheque is the group's, before the bank
    /// pays it, after it does, and when it bounces instead.
    #[test]
    fn cheques_between_members_are_no_balance_of_the_group() {
        let (sale, bill) = (Uuid::now_v7(), Uuid::now_v7());
        let (sold, given, paid) = (date!(2026 - 12 - 01), date!(2026 - 12 - 20), date!(2027 - 01 - 10));
        let ten = d("10000");
        let entry = |on, id, debit: &str, credit: &str| {
            post(on, id, vec![PostLine::debit(debit, ten), PostLine::credit(credit, ten)])
        };
        for bounced in [false, true] {
            let a = [
                entry(sold, sale, "1100", "4000"),
                entry(given, sale, "1120", "1100"),
                if bounced { entry(paid, sale, "1100", "1120") } else { entry(paid, sale, "1010", "1120") },
            ];
            let b = [
                entry(sold, bill, "6700", "2000"),
                entry(given, bill, "2000", "2060"),
                if bounced { entry(paid, bill, "2060", "2000") } else { entry(paid, bill, "2060", "1010") },
            ];
            let sides = [
                Side { postings: &a, intercompany: &HashMap::from([(sale, (1, true))]), capital: &HashMap::new() },
                Side { postings: &b, intercompany: &HashMap::from([(bill, (0, false))]), capital: &HashMap::new() },
            ];
            let role = |_: usize, code: &str| {
                let role = match code {
                    "1120" => Some(acct::PDC_RECEIVABLE),
                    "2060" => Some(acct::PDC_PAYABLE),
                    _ => None,
                };
                (kind(code), role)
            };
            for to in [given, paid] {
                let (m, _) = matrix(&sides, role, None, to);
                for code in ["1100", "1120", "2000", "2060"] {
                    let total = m.rows[code].0.iter().sum::<Decimal>() + m.rows[code].1;
                    assert_eq!(total, Decimal::ZERO, "{code} at {to}, bounced: {bounced}");
                }
                assert!(!m.rows.contains_key(DIFFERENCES), "{to}, bounced: {bounced}");
            }
        }
    }

    #[test]
    fn intercompany_sale_and_balances_are_eliminated() {
        let (sale, bill, outside) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let day = date!(2026 - 03 - 15);
        // A sells 100 + 5 VAT to B (unpaid) and 50 to an outside customer; B books the bill.
        let a = vec![
            post(
                day,
                sale,
                vec![
                    PostLine::debit("1100", d("105")),
                    PostLine::credit("4000", d("100")),
                    PostLine::credit("2100", d("5")),
                ],
            ),
            post(day, outside, vec![PostLine::debit("1010", d("50")), PostLine::credit("4000", d("50"))]),
        ];
        let b = vec![post(
            day,
            bill,
            vec![
                PostLine::debit("6700", d("100")),
                PostLine::debit("1300", d("5")),
                PostLine::credit("2000", d("105")),
            ],
        )];
        let (ica, icb) = (HashMap::from([(sale, (1, true))]), HashMap::from([(bill, (0, false))]));
        let sides = [
            Side { postings: &a, intercompany: &ica, capital: &HashMap::new() },
            Side { postings: &b, intercompany: &icb, capital: &HashMap::new() },
        ];
        let (m, mismatches) = matrix(&sides, |_, c| (kind(c), None), None, day);
        let total = |code: &str| m.rows[code].0.iter().sum::<Decimal>() + m.rows[code].1;
        assert_eq!(total("4000"), d("-50"), "only the outside sale is group revenue");
        assert_eq!((total("6700"), total("1100"), total("2000")), (d("0"), d("0"), d("0")));
        assert_eq!((total("2100"), total("1300")), (d("-5"), d("5")), "VAT is owed to the FTA, not eliminated");
        assert!(!m.rows.contains_key(DIFFERENCES));
        assert!(mismatches.is_empty());

        // B has not booked the bill yet: A's side is still eliminated and the difference shows.
        let none = vec![];
        let sides = [
            Side { postings: &a, intercompany: &ica, capital: &HashMap::new() },
            Side { postings: &none, intercompany: &icb, capital: &HashMap::new() },
        ];
        let (m, mismatches) = matrix(&sides, |_, c| (kind(c), None), None, day);
        assert_eq!(m.rows[DIFFERENCES].1, d("5"), "the eliminations still balance");
        assert_eq!(
            mismatches,
            [Mismatch { seller: 0, buyer: 1, sales: d("100"), purchases: d("0"), difference: d("100") }]
        );
        let balance: Decimal = m.rows.values().map(|r| r.0.iter().sum::<Decimal>() + r.1).sum();
        assert!(balance.is_zero(), "the consolidated trial balance balances");

        // A sold USD 100 at 3.6725 and got it at 3.66: the 1.25 lost stays in the group's costs, and it is no purchase.
        let paid = |source, id, fx: &str| Posting {
            source,
            ..post(day, id, vec![PostLine::debit("7300", d(fx)), PostLine::credit("1100", d(fx))])
        };
        let (got, received) = (vec![paid("payment", sale, "1.25")], vec![paid("stock", bill, "2")]);
        let fx_sides = [
            Side { postings: &got, intercompany: &ica, capital: &HashMap::new() },
            Side { postings: &received, intercompany: &icb, capital: &HashMap::new() },
        ];
        let (m, mismatches) = matrix(&fx_sides, |_, c| (kind(c), None), None, day);
        assert_eq!(m.rows["7300"].0.iter().sum::<Decimal>() + m.rows["7300"].1, d("1.25"), "not the goods' 2.00");
        assert!(mismatches.is_empty(), "{mismatches:?}");
        let zero = Decimal::ZERO;
        assert_eq!(
            eliminated_pl(&fx_sides, kind, day, day),
            [(zero, d("1.25")), (zero, d("2"))],
            "a Tax Group's do go"
        );

        // A Tax Group removes A's intercompany sale and B's matching cost, not the outside sale.
        let sides = [
            Side { postings: &a, intercompany: &ica, capital: &HashMap::new() },
            Side { postings: &b, intercompany: &icb, capital: &HashMap::new() },
        ];
        assert_eq!(eliminated_pl(&sides, kind, day, day), [(d("100"), d("0")), (d("0"), d("100"))]);
    }
}
