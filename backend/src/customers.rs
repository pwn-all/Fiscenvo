//! Customers (buyers). Stored as encrypted documents; only ids and timestamps are plaintext.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing::get, routing::post};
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
    /// Its Peppol participant id, when not its TIN (IBT-049, `pint_ae::participant`): ten digits under the UAE scheme
    /// 0235, or `scheme:value` with another scheme of the Peppol EAS list (`0088:5790000435951`).
    pub peppol_endpoint: Option<String>,
    /// Whether it receives e-invoices over Peppol (docs/E-INVOICING.md "Buyers not on Peppol"): `on_peppol`,
    /// `not_onboarded` (not live yet: until `einvoicing_from` its e-invoices are reported to 9900000098 and it gets the
    /// PDF tax invoice too) or `not_subject` (outside the UAE framework: always 9900000098). None: on Peppol with its TIN.
    pub einvoicing_status: Option<String>,
    /// The day a buyer `not_onboarded` goes live (its phase of MD 244/2025 as amended, or its own date).
    pub einvoicing_from: Option<String>,
    /// A tax number of its own country (a VAT number abroad): the buyer identifier (IBT-046) of a buyer without a UAE
    /// TIN (MoF guidelines §18.2.2).
    pub foreign_tax_id: Option<String>,
    /// Delivery addresses the invoice editor offers for "Deliver to" (IBG-13).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ship_to: Vec<crate::invoices::Delivery>,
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
    /// A member of the same VAT Tax Group as the company: its invoices until 31 December 2028 are excluded from
    /// e-invoicing (`mandate::EXCLUSIONS`, MD 243/2025 Art. 4(1)(f) as replaced by MD 197/2026).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub same_vat_group: bool,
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
        for id in [&mut self.trn, &mut self.tin, &mut self.foreign_tax_id] {
            *id = id.take().map(|x| v::compact_upper(&x)).filter(|x| !x.is_empty());
        }
        // A participant id keeps its dashes (a German Leitweg-ID has them); the UAE scheme needs no prefix, nor does a
        // pasted Peppol identifier its identifier scheme.
        let pid = self.peppol_endpoint.take().map(|x| x.split_whitespace().collect::<String>().to_ascii_uppercase());
        self.peppol_endpoint = pid
            .map(|p| p.trim_start_matches("ISO6523-ACTORID-UPIS::").to_string())
            .map(|p| p.strip_prefix("0235:").map(str::to_string).unwrap_or(p))
            .filter(|p| !p.is_empty());
        if self.einvoicing_status.as_deref() != Some("not_onboarded") {
            self.einvoicing_from = None;
        }
        for d in &mut self.ship_to {
            d.date = None;
            d.normalize();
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
        e.opt("peppol_endpoint", &self.peppol_endpoint, crate::pint_ae::participant_ok, "invalid");
        if let Some(s) = &self.einvoicing_status {
            if !["on_peppol", "not_onboarded", "not_subject"].contains(&s.as_str()) {
                e.add("einvoicing_status", "invalid");
            }
        }
        e.opt("einvoicing_from", &self.einvoicing_from, |d| v::parse_date(d).is_some(), "invalid_date");
        e.opt_text("foreign_tax_id", &self.foreign_tax_id, 50);
        e.opt("foreign_tax_id", &self.foreign_tax_id, |t| t.bytes().all(|b| b.is_ascii_graphic()), "invalid");
        if self.ship_to.len() > 20 {
            e.add("ship_to", "too_long");
        }
        for (i, d) in self.ship_to.iter().enumerate() {
            d.validate(&mut e, &format!("ship_to.{i}."));
            if d.address.is_none() {
                e.add(format!("ship_to.{i}.address.street"), "required");
            }
        }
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
        .route("/api/companies/{cid}/customers/{id}/peppol-check", post(peppol_check))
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
    let saved = store(&st, &ctx, id, data, version).await?;
    ctx.audit(&st.db, "customer.updated", json!({ "customer_id": id })).await;
    crate::rules::emit(&st, ctx.id, "customer", id, "updated", &changed, &[]).await;
    Ok(Json(saved))
}

/// Writes a customer, only over the version `version` (`409 customer_changed` otherwise), or over any without one.
async fn store(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    data: CustomerData,
    version: Option<OffsetDateTime>,
) -> AppResult<Customer> {
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, ctx, "customers", id, &data).await?;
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
    Ok(Customer { id, data, created_at: rfc3339(r.get("created_at")), updated_at: rfc3339(r.get("updated_at")) })
}

/// Asks the company's e-invoicing provider whether the customer is on Peppol (its participant id, else its TIN) and
/// records the answer as its e-invoicing status: `on_peppol`, else `not_onboarded` (or `not_subject` as it was).
/// Returns the customer and `registered`.
async fn peppol_check(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<serde_json::Value>> {
    ctx.require(Role::Accountant)?;
    let c = load(&st.db, &ctx, id).await?;
    let participant = match (c.data.peppol_endpoint.as_deref().map(crate::pint_ae::participant), &c.data.tin) {
        // A predefined endpoint is nobody's participant id.
        (Some((crate::pint_ae::EAS_UAE_TIN, v)), _) if v.starts_with("99") => {
            return Err(AppError::field("peppol_endpoint", "invalid"));
        }
        (Some((scheme, v)), _) => format!("{scheme}:{v}"),
        (None, Some(tin)) => format!("{}:{tin}", crate::pint_ae::EAS_UAE_TIN),
        (None, None) => return Err(AppError::field("tin", "required")),
    };
    let registered = crate::asp::lookup(&st, &crate::company::load_asp(&st, &ctx).await?, &participant).await?;
    let mut data = c.data;
    data.einvoicing_status = Some(match (registered, data.einvoicing_status.as_deref()) {
        (true, _) => "on_peppol".into(),
        (false, Some("not_subject")) => "not_subject".into(),
        (false, _) => "not_onboarded".into(),
    });
    data.normalize();
    // Over the version read: an edit saved while the provider answered is not overwritten (409).
    let saved = store(&st, &ctx, id, data, v::version(&Some(c.updated_at))?).await?;
    ctx.audit(&st.db, "customer.peppol_checked", json!({ "customer_id": id, "registered": registered })).await;
    let mut out = json!(saved);
    out["registered"] = json!(registered);
    Ok(Json(out))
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
