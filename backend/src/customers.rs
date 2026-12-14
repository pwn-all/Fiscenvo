//! Customers (buyers). Stored as encrypted documents; only ids and timestamps are plaintext.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::{Address, CompanyCtx, Role, open_doc, seal_doc, validate_legal_id};
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

/// Fields a user edits. `id` and timestamps are added on output.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CustomerData {
    pub kind: String,
    pub name: String,
    pub legal_name: Option<String>,
    pub legal_name_ar: Option<String>,
    pub trn: Option<String>,
    pub tin: Option<String>,
    pub legal_id_type: Option<String>,
    pub legal_id: Option<String>,
    pub legal_id_authority: Option<String>,
    pub passport_country: Option<String>,
    pub peppol_endpoint: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Address,
    pub notes: Option<String>,
    /// Date of the written agreement with this contact, as our supplier, that we raise the tax invoices for its
    /// supplies to us and it does not (Executive Regulation Art. 59(9)(b)): self-billed invoices need it.
    pub self_billing_agreed: Option<String>,
    /// Custom fields (docs/CUSTOMIZATION.md), checked by `custom_fields::check` where people enter them.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
    /// When this customer pays; `None`: the company's payment terms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_terms: Option<PaymentTerms>,
}

/// Payment terms agreed with a customer or a supplier (docs/SUPPLIERS.md "Payment terms"): due `days` after the
/// document's date, or after the end of its month.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PaymentTerms {
    pub days: u16,
    pub end_of_month: bool,
}

impl PaymentTerms {
    pub fn due(&self, from: time::Date) -> time::Date {
        let base = if self.end_of_month {
            time::Date::from_calendar_date(from.year(), from.month(), from.month().length(from.year()))
                .expect("last day of month")
        } else {
            from
        };
        base + time::Duration::days(self.days.into())
    }

    pub fn validate(&self, e: &mut Errors, field: &str) {
        if self.days > 365 {
            e.add(format!("{field}.days"), "out_of_range");
        }
    }
}

impl CustomerData {
    pub fn legal_name(&self) -> &str {
        self.legal_name.as_deref().unwrap_or(&self.name)
    }

    pub fn normalize(&mut self) {
        if self.kind.is_empty() {
            self.kind = "business".into();
        }
        for id in [&mut self.trn, &mut self.tin, &mut self.peppol_endpoint] {
            *id = id.take().map(|x| v::compact_upper(&x)).filter(|x| !x.is_empty());
        }
        if self.tin.is_none() {
            self.tin = self.trn.as_deref().and_then(|t| t.get(..10)).map(str::to_string);
        }
        self.legal_id_type = self.legal_id_type.take().map(|t| t.to_ascii_uppercase());
        self.passport_country = self.passport_country.take().map(|c| c.to_ascii_uppercase());
        self.email = self.email.take().map(|e| e.to_lowercase());
        self.phone = self.phone.take().map(|p| p.replace([' ', '-', '(', ')'], ""));
        self.address.normalize();
    }

    pub fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if !["business", "government", "individual"].contains(&self.kind.as_str()) {
            e.add("kind", "invalid");
        }
        e.text("name", &self.name, 1, 200);
        if self.kind != "individual" && self.legal_name.is_none() {
            e.add("legal_name", "required");
        }
        e.opt_text("legal_name", &self.legal_name, 200);
        e.opt_text("legal_name_ar", &self.legal_name_ar, 200);
        e.opt("trn", &self.trn, v::is_trn, "invalid_trn");
        e.opt("tin", &self.tin, v::is_tin, "invalid_tin");
        if let Some(t) = &self.legal_id_type {
            validate_legal_id(&mut e, "", t, &self.legal_id_authority, &self.passport_country);
            if self.legal_id.is_none() {
                e.add("legal_id", "required");
            }
        }
        e.opt_text("legal_id", &self.legal_id, 50);
        // Peppol endpoint override: a TIN or one of the MoF predefined endpoints (9900000097/98/99).
        e.opt(
            "peppol_endpoint",
            &self.peppol_endpoint,
            |s| s.len() == 10 && s.bytes().all(|b| b.is_ascii_digit()),
            "invalid",
        );
        e.opt("email", &self.email, v::is_email, "invalid_email");
        e.opt("phone", &self.phone, v::is_phone, "invalid_phone");
        e.opt_text("notes", &self.notes, 2000);
        e.opt("self_billing_agreed", &self.self_billing_agreed, |d| v::parse_date(d).is_some(), "invalid_date");
        // Self-billing is for VAT-registered suppliers only (Art. 59(9): a "Registrant Supplier").
        if self.self_billing_agreed.is_some() && self.trn.is_none() {
            e.add("trn", "required");
        }
        self.address.validate(&mut e, "address.");
        if let Some(t) = &self.payment_terms {
            t.validate(&mut e, "payment_terms");
        }
        e.finish()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Customer {
    pub id: Uuid,
    #[serde(flatten)]
    pub data: CustomerData,
    pub created_at: String,
    pub updated_at: String,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/customers", get(list).post(create))
        .route("/api/companies/{cid}/customers/{id}", get(read).put(update).delete(remove))
}

fn from_row(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Customer> {
    let id: Uuid = r.get("id");
    Ok(Customer {
        id,
        data: open_doc(&ctx.dek, "customers", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: rfc3339(r.get("created_at")),
        updated_at: rfc3339(r.get("updated_at")),
    })
}

/// All live (not trashed) customers of the company.
pub async fn load_all(db: &PgPool, ctx: &CompanyCtx) -> AppResult<Vec<Customer>> {
    let rows = sqlx::query(
        "SELECT id, data, created_at, updated_at FROM customers WHERE company_id = $1 AND deleted_at IS NULL",
    )
    .bind(ctx.id)
    .fetch_all(db)
    .await?;
    rows.iter().map(|r| from_row(ctx, r)).collect()
}

pub async fn load(db: &PgPool, ctx: &CompanyCtx, id: Uuid) -> AppResult<Customer> {
    let r = sqlx::query("SELECT id, data, created_at, updated_at FROM customers WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(db)
        .await?
        .ok_or_else(AppError::not_found)?;
    from_row(ctx, &r)
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Customer>>> {
    let rows = sqlx::query(
        "SELECT id, data, created_at, updated_at FROM customers WHERE company_id = $1 AND deleted_at IS NULL",
    )
    .bind(ctx.id)
    .fetch_all(&st.db)
    .await?;
    // Names are encrypted, so sorting happens after decryption.
    let mut out = rows.iter().map(|r| from_row(&ctx, r)).collect::<AppResult<Vec<_>>>()?;
    out.sort_by_key(|c| c.data.name.to_lowercase());
    Ok(Json(out))
}

async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut data): Input<CustomerData>,
) -> AppResult<(StatusCode, Json<Customer>)> {
    crate::custom_fields::check(&st, &ctx, "customer", None, &mut data.custom_fields).await?;
    Ok((StatusCode::CREATED, Json(insert(&st, &ctx, data).await?)))
}

/// Validates and stores a customer (used by the API and the AI agent).
pub async fn insert(st: &AppState, ctx: &CompanyCtx, mut data: CustomerData) -> AppResult<Customer> {
    ctx.require(Role::Accountant)?;
    data.normalize();
    data.validate()?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    let now: OffsetDateTime =
        sqlx::query_scalar("INSERT INTO customers (id, company_id, data) VALUES ($1, $2, $3) RETURNING created_at")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "customers", id, &data))
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "customer.created", json!({ "customer_id": id })).await;
    crate::webhooks::emit(st, ctx.id, "customer.created", json!({ "object": "customer", "id": id })).await;
    Ok(Customer { id, data, created_at: rfc3339(now), updated_at: rfc3339(now) })
}

/// The customer, with `overpaid`: invoices paid beyond their total and not refunded (a credit on them).
async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<serde_json::Value>> {
    let mut out = serde_json::json!(load(&st.db, &ctx, id).await?);
    let overpaid: Vec<serde_json::Value> = crate::invoices::load_all(&st, &ctx)
        .await?
        .iter()
        .filter(|s| s.doc.input.customer_id == Some(id))
        .filter_map(|s| {
            let amount = crate::payments::overpaid(s);
            (amount > rust_decimal::Decimal::ZERO).then(|| {
                serde_json::json!({ "invoice_id": s.id, "number": s.number, "currency": s.doc.input.currency, "amount": amount })
            })
        })
        .collect();
    out["overpaid"] = serde_json::json!(overpaid);
    Ok(Json(out))
}

/// A customer as an edit sends it: with `updated_at` of the version the edit started from, the save is
/// refused (`409 customer_changed`) if someone changed the customer since; without it, the last write wins.
#[derive(Deserialize)]
pub struct CustomerIn {
    #[serde(flatten)]
    pub data: CustomerData,
    #[serde(default)]
    pub updated_at: Option<String>,
}

pub async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(body): Input<CustomerIn>,
) -> AppResult<Json<Customer>> {
    ctx.require(Role::Accountant)?;
    let mut data = body.data;
    data.normalize();
    data.validate()?;
    let changed = crate::custom_fields::check(&st, &ctx, "customer", Some(id), &mut data.custom_fields).await?;
    let version = v::version(&body.updated_at)?;
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, &ctx, "customers", id, &data).await?;
    let r = sqlx::query(
        "UPDATE customers SET data = $3, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND deleted_at IS NULL AND ($4::timestamptz IS NULL OR updated_at = $4) \
         RETURNING created_at, updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "customers", id, &data))
    .bind(version)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| match version {
        Some(_) => AppError::conflict("customer_changed", "This customer was changed meanwhile; reload it"),
        None => AppError::not_found(),
    })?;
    tx.commit().await?;
    ctx.audit(&st.db, "customer.updated", json!({ "customer_id": id })).await;
    crate::rules::emit(&st, ctx.id, "customer", id, "updated", &changed, &[]).await;
    Ok(Json(Customer { id, data, created_at: rfc3339(r.get("created_at")), updated_at: rfc3339(r.get("updated_at")) }))
}

pub async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    // Issued invoices keep their own customer snapshot, so deleting a customer never alters them.
    crate::trash::move_to_trash(&st, &ctx, "customer", id).await?;
    Ok(StatusCode::NO_CONTENT)
}
