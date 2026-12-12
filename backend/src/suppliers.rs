//! Supplier profiles (docs/SUPPLIERS.md): the payee details supplier payments need (IBAN, BIC) and the anchor
//! of a supplier portal link. Orders and purchases keep their own copy of the supplier, as before; a profile is
//! found for them by TRN, else by name (`same`).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, purchasing, rfc3339};

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "suppliers.data",
    aad: "suppliers",
    select: "SELECT id, data FROM suppliers WHERE company_id = $1",
    update: "UPDATE suppliers SET data = $2 WHERE id = $1",
}];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SupplierData {
    pub name: String,
    pub trn: Option<String>,
    pub email: Option<String>,
    pub country: String,
    /// Where supplier payments go (ISO 13616, MOD 97 checked).
    pub iban: Option<String>,
    /// The supplier bank's BIC, when the bank file needs it.
    pub bic: Option<String>,
    /// Custom fields of suppliers (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
}

/// BIC (ISO 9362): 4 letters (bank), 2 letters (country), 2 letters or digits (location), optionally 3 more
/// (branch).
pub fn is_bic(s: &str) -> bool {
    let b = s.as_bytes();
    (s.len() == 8 || s.len() == 11)
        && b[..6].iter().all(u8::is_ascii_uppercase)
        && b[6..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// One supplier: the same TRN when both have one, else the same name (`expenses::same_document`'s rule).
pub fn same(a_trn: Option<&str>, a_name: &str, b_trn: Option<&str>, b_name: &str) -> bool {
    match (a_trn, b_trn) {
        (Some(a), Some(b)) => a == b,
        _ => a_name.trim().to_lowercase() == b_name.trim().to_lowercase(),
    }
}

impl SupplierData {
    fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        let compact = |x: &mut Option<String>| *x = x.take().map(|t| v::compact_upper(&t)).filter(|t| !t.is_empty());
        compact(&mut self.trn);
        compact(&mut self.iban);
        compact(&mut self.bic);
        self.email = self.email.take().map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty());
        self.country =
            if self.country.trim().is_empty() { "AE".into() } else { self.country.trim().to_ascii_uppercase() };
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        e.text("name", &self.name, 1, 200);
        e.opt("trn", &self.trn, v::is_trn, "invalid_trn");
        e.opt("email", &self.email, v::is_email, "invalid_email");
        if !v::is_country(&self.country) {
            e.add("country", "invalid");
        }
        e.opt("iban", &self.iban, v::is_iban, "invalid_iban");
        e.opt("bic", &self.bic, is_bic, "invalid");
        e.finish()
    }

    fn has_bank(&self) -> bool {
        self.iban.is_some() || self.bic.is_some()
    }

    pub fn is(&self, trn: Option<&str>, name: &str) -> bool {
        same(self.trn.as_deref(), &self.name, trn, name)
    }
}

pub struct Profile {
    pub id: Uuid,
    pub data: SupplierData,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

impl Profile {
    fn to_json(&self) -> Value {
        let mut out = json!(self.data);
        out["id"] = json!(self.id);
        out["created_at"] = json!(rfc3339(self.created_at));
        out["updated_at"] = json!(rfc3339(self.updated_at));
        out
    }
}

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Profile> {
    let id: Uuid = r.get("id");
    Ok(Profile {
        id,
        data: open_doc(&ctx.dek, "suppliers", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Profile>> {
    // Oldest first: a document two profiles match keeps the one it had (`find`), a newer one cannot take it over.
    let rows = sqlx::query(
        "SELECT id, data, created_at, updated_at FROM suppliers WHERE company_id = $1 ORDER BY created_at, id",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    rows.iter().map(|r| decode(ctx, r)).collect()
}

pub async fn load(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Profile> {
    let r = sqlx::query("SELECT id, data, created_at, updated_at FROM suppliers WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

/// The profile of the supplier on a document (TRN, else name).
pub fn find<'a>(all: &'a [Profile], trn: Option<&str>, name: &str) -> Option<&'a Profile> {
    all.iter().find(|p| p.data.is(trn, name))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/suppliers", get(list).post(create))
        .route("/api/companies/{cid}/suppliers/{id}", get(read).put(update).delete(remove))
}

/// Profiles, then the suppliers of orders and purchases that have none yet (`id: null`).
async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let profiles = load_all(&st, &ctx).await?;
    let portals = crate::supplier_portal::live_suppliers(&st, &ctx).await?;
    let mut out: Vec<Value> = profiles
        .iter()
        .map(|p| {
            let mut o = p.to_json();
            o["portal"] = json!(portals.contains(&p.id));
            o
        })
        .collect();
    for s in purchasing::known_suppliers(&st, &ctx).await? {
        if find(&profiles, s.trn.as_deref(), &s.name).is_none() {
            out.push(json!({ "id": null, "name": s.name, "trn": s.trn, "email": s.email, "country": s.country,
                             "iban": null, "bic": null, "portal": false }));
        }
    }
    out.sort_by_key(|o| o["name"].as_str().unwrap_or_default().to_lowercase());
    Ok(Json(out))
}

/// A profile with the supplier's orders and bills (and their payment state).
async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let p = load(&st, &ctx, id).await?;
    let d = &p.data;
    let orders: Vec<Value> = purchasing::load_all(&st, &ctx)
        .await?
        .iter()
        .filter(|o| d.is(o.doc.input.supplier.trn.as_deref(), &o.doc.input.supplier.name))
        .map(|o| o.summary())
        .collect();
    let bills: Vec<Value> = crate::supplier_payments::bills(&st, &ctx)
        .await?
        .iter()
        .filter(|b| d.is(b.e.data.supplier_trn.as_deref(), &b.e.data.supplier_name))
        .map(|b| b.to_json())
        .collect();
    Ok(Json(json!({ "supplier": p.to_json(), "orders": orders, "bills": bills })))
}

/// Creates the profile, or returns the one this supplier already has (same TRN, else name) unchanged.
async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut data): Input<SupplierData>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    data.normalize();
    data.validate()?;
    crate::custom_fields::check(&st, &ctx, "supplier", None, &mut data.custom_fields).await?;
    // One profile per supplier: two creations at once would both pass the lookup below.
    let lease = crate::try_lock(&st.db, &format!("suppliers:{}", ctx.id))
        .await?
        .ok_or_else(|| AppError::conflict("conflict", "Another supplier is being saved; retry"))?;
    let done = async {
        if let Some(p) = find(&load_all(&st, &ctx).await?, data.trn.as_deref(), &data.name) {
            return Ok((StatusCode::OK, Json(p.to_json())).into_response());
        }
        let id = Uuid::now_v7();
        let mut tx = ctx.begin(&st.db).await?;
        let (created_at, updated_at): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
            "INSERT INTO suppliers (id, company_id, data) VALUES ($1, $2, $3) RETURNING created_at, updated_at",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "suppliers", id, &data))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        ctx.audit(&st.db, "supplier.created", json!({ "supplier_id": id, "bank_details": data.iban.is_some() })).await;
        crate::rules::emit(&st, ctx.id, "supplier", id, "created", &[], &[]).await;
        Ok((StatusCode::CREATED, Json(Profile { id, data, created_at, updated_at }.to_json())).into_response())
    }
    .await;
    lease.release().await;
    done
}

/// Saves the profile. Bank details are where supplier payments go: replacing an IBAN or BIC already on file
/// (a classic fraud: "our bank details changed") needs an admin, and every change is audited. So does another
/// TRN or name on a profile with bank details: documents it no longer matches would go to a new profile. No
/// TRN or name change may move an open bill to another profile (`409 supplier_bills`).
async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(mut data): Input<SupplierData>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    data.normalize();
    data.validate()?;
    let old = load(&st, &ctx, id).await?;
    let replaced = |a: &Option<String>, b: &Option<String>| a.is_some() && a != b;
    let bank_changed = old.data.iban != data.iban || old.data.bic != data.bic;
    let renamed = old.data.trn != data.trn || old.data.name.to_lowercase() != data.name.to_lowercase();
    if replaced(&old.data.iban, &data.iban) || replaced(&old.data.bic, &data.bic) || (old.data.has_bank() && renamed) {
        ctx.require(Role::Admin)?;
    }
    let all = load_all(&st, &ctx).await?;
    if find(&all, data.trn.as_deref(), &data.name).is_some_and(|p| p.id != id) {
        return Err(AppError::field("name", "taken"));
    }
    // Another TRN or name on a profile without bank details (an accountant's edit) makes it a new profile: it
    // comes after every profile already there, so it never takes another's documents (`find`). One with bank
    // details (an admin's edit) keeps its place, so it never loses its documents to a newer one.
    let newest = renamed && !old.data.has_bank();
    if renamed {
        ensure_bills_stay(&st, &ctx, &all, id, Some((&data, newest))).await?;
    }
    let fields = crate::custom_fields::check(&st, &ctx, "supplier", Some(id), &mut data.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let (created_at, updated_at): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "UPDATE suppliers SET data = $3, updated_at = now(), created_at = CASE WHEN $4 THEN now() ELSE created_at END \
         WHERE id = $1 AND company_id = $2 RETURNING created_at, updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "suppliers", id, &data))
    .bind(newest)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(AppError::not_found)?;
    tx.commit().await?;
    ctx.audit(&st.db, "supplier.updated", json!({ "supplier_id": id, "bank_details_changed": bank_changed })).await;
    crate::rules::emit(&st, ctx.id, "supplier", id, "updated", &fields, &[]).await;
    Ok(Json(Profile { id, data, created_at, updated_at }.to_json()))
}

/// Whoever edits or deletes profile `id` (`next`: its new details, and whether it moves after every other; `None`:
/// deleted): no open bill may change profile, so none is paid to other bank details than it had
/// (`409 supplier_bills`). A bill no profile matches any more cannot be paid at all.
async fn ensure_bills_stay(
    st: &AppState,
    ctx: &CompanyCtx,
    all: &[Profile],
    id: Uuid,
    next: Option<(&SupplierData, bool)>,
) -> AppResult<()> {
    let mut order: Vec<(Uuid, &SupplierData)> = Vec::new();
    for p in all {
        match next {
            _ if p.id != id => order.push((p.id, &p.data)),
            Some((d, false)) => order.push((id, d)),
            _ => {}
        }
    }
    if let Some((d, true)) = next {
        order.push((id, d));
    }
    let moved = crate::supplier_payments::bills(st, ctx).await?.iter().filter(|b| b.state != "paid").any(|b| {
        let (trn, name) = (b.e.data.supplier_trn.as_deref(), b.e.data.supplier_name.as_str());
        let before = find(all, trn, name).map(|p| p.id);
        let after = order.iter().find(|(_, d)| d.is(trn, name)).map(|(p, _)| *p);
        before.is_some() && after.is_some_and(|p| Some(p) != before)
    });
    if moved {
        return Err(AppError::conflict(
            "supplier_bills",
            "Open bills of this or another supplier profile would change profile: change their supplier first",
        ));
    }
    Ok(())
}

/// Deletes the profile and its portal link. Orders, bills and payment batches keep their own copies. A profile
/// with bank details needs an admin: deleting and adding it again would replace them (`update`). Neither may
/// hand an open bill to another profile (`ensure_bills_stay`).
async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    if load(&st, &ctx, id).await?.data.has_bank() {
        ctx.require(Role::Admin)?;
    }
    ensure_bills_stay(&st, &ctx, &load_all(&st, &ctx).await?, id, None).await?;
    // Its answers and the invoices it sent through its portal are kept before the link goes with the profile.
    crate::supplier_portal::apply_answers(&st, &ctx).await?;
    crate::supplier_portal::open_uploads(&st, &ctx).await?;
    let done = sqlx::query("DELETE FROM suppliers WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "supplier.deleted", json!({ "supplier_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bic_and_supplier_identity() {
        for ok in ["NBADAEAA", "NBADAEAAXXX", "EBILAEAD", "BOMLAEAD123"] {
            assert!(is_bic(ok), "{ok}");
        }
        for bad in ["NBADAEA", "nbadaeaa", "NBAD1EAA", "NBADAEAA12", "NBADAEAA-XX"] {
            assert!(!is_bic(bad), "{bad}");
        }
        assert!(same(Some("100123456700003"), "Gulf Paper", Some("100123456700003"), "GULF PAPER LLC"));
        assert!(!same(Some("100123456700003"), "Gulf Paper", Some("100765432100003"), "Gulf Paper"));
        assert!(same(None, " Gulf Paper ", Some("100123456700003"), "gulf paper"), "no TRN on one side: the name");
    }
}
