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
use crate::validate::{self as v, Errors, Input, InputOr};
use crate::{AppState, rfc3339};

/// Fields a user edits. `id` and timestamps are added on output.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CustomerData {
    pub kind: String,
    pub name: String,
    /// Tracking dimension values its invoice lines take when they name none (B115).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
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
    /// Recorded opt-in for this exact number and language. Never use an invoice's frozen contact.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whatsapp_consent: Option<Box<WhatsappConsent>>,
    pub address: Address,
    pub notes: Option<String>,
    /// Date of the written agreement with this contact, as our supplier, that we raise the tax invoices for its
    /// supplies to us and it does not (Executive Regulation Art. 59(9)(b)): self-billed invoices need it.
    pub self_billing_agreed: Option<String>,
    /// The agreement's last day when it has one ("a period of approval effective until a given date", FTA
    /// Requirements Document §3.1); none: open-ended (Art. 59(9) asks only for a written agreement).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_billing_until: Option<String>,
    /// The agreement covers tax invoices only: the supplier issues its own tax credit notes (Art. 60(4) is agreed apart).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub self_billing_invoices_only: bool,
    /// The other way round: this customer raises our tax invoices (and credit notes) for what we sell it, under a
    /// self-billing agreement (Art. 59(9), 60(4); MD 243/2025 Art. 9): received as e-invoices and booked as our sales
    /// (docs/E-INVOICING.md "Self-billed by your customers").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_billed_by: Option<Agreement>,
    /// Custom fields (docs/CUSTOMIZATION.md), checked by `custom_fields::check` where people enter them.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
    /// When this customer pays; `None`: the company's payment terms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_terms: Option<PaymentTerms>,
    /// A member of the same VAT Tax Group as the company: its invoices until 31 December 2028 are excluded from
    /// e-invoicing (`mandate::EXCLUSIONS`, MD 243/2025 Art. 4(1)(f) as replaced by MD 269/2026).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub same_vat_group: bool,
    /// Its written declarations for the domestic reverse charge: registered, and buying the goods to resell or to use
    /// in production (Decree-Law Art. 48(4); Cabinet Decisions 127/2024 and 153/2025 Art. 2(3)). Metal scrap needs
    /// one for each supply (FTA VATP047): it is recorded on the invoice (`InvoiceInput::rc_declared_on`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rc_declarations: Vec<RcDeclaration>,
    /// When its TRN was last checked with the FTA's "TRN verification" tool (VATP047), and the result as a file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trn_verified_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trn_verification_file_id: Option<Uuid>,
    /// The name of the VAT designated zone it is established in (Cabinet Decision 59/2017 as amended), as the FTA's
    /// list names it; `None`: the mainland or abroad (docs/TAX-FILING.md "Designated zones").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub designated_zone: Option<String>,
    /// What it may owe in AED, open sales orders included when the company counts them (docs/STATEMENTS.md "Credit
    /// control"); `None`: no limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_limit: Option<rust_decimal::Decimal>,
    /// On credit hold: no new invoice or confirmed order without an owner's or admin's reason (set by hand or by a
    /// payment-reminder level that escalates).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub credit_hold: bool,
    /// Payment reminders stopped for it (a dispute, a promise to pay).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dunning_pause: Option<DunningPause>,
    /// Customer due diligence for a DPMS or a broker (docs/COMPLIANCE.md "AML"). Absent on every customer saved before it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cdd: Option<Cdd>,
    /// A Free Zone Person, and the Beneficial Recipient of what it buys (uses it, with no obligation to supply it on):
    /// a Qualifying Free Zone Person's revenue from it is Qualifying Income (Cabinet Decision 100/2023 Art. 3(1)(a),
    /// (2)-(3)); docs/CORPORATE-TAX.md "Qualifying Free Zone Persons".
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub free_zone_person: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub beneficial_recipient: bool,
    /// What shows it buys to resell, process or alter the goods (MD 229/2025 Art. 2(3)(l)(1)): the evidence a
    /// distributor's agreed-upon procedures sample (FTA Decision 6/2026), e.g. a trade licence and a resale declaration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reseller_evidence: Option<String>,
    /// The price list it buys at (B153, `pricing.rs`): its prices in quotes, orders, invoices and at the till.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_list_id: Option<Uuid>,
}

/// Identification kept on the customer for a cash or wire movement at the AML threshold.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Cdd {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nationality: Option<String>,
    /// ISO date. Screening uses it when the list names a date of birth.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dob: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trade_licence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub representative: Option<String>,
}

/// Payment reminders stopped for a customer or an invoice (docs/SALES.md "Payment reminders"): until the day given
/// (included), or until lifted.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct DunningPause {
    pub until: Option<String>,
    pub reason: Option<String>,
}

impl DunningPause {
    pub fn active(&self, today: time::Date) -> bool {
        self.until.as_deref().and_then(v::parse_date).is_none_or(|u| today <= u)
    }

    pub fn validate(&self, e: &mut Errors, p: &str) {
        e.opt(&format!("{p}until"), &self.until, |d| v::parse_date(d).is_some(), "invalid_date");
        e.opt_text(&format!("{p}reason"), &self.reason, 500);
    }
}

/// A buyer's written declaration for the domestic reverse charge (`CustomerData::rc_declarations`), or one the
/// company gave a supplier (`suppliers::SupplierData::rc_declarations_given`): the goods it covers (`invoices::RC_GOODS`),
/// when it was received or given, until when it holds, and the signed copy in Files.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RcDeclaration {
    pub goods_types: Vec<String>,
    pub received_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<Uuid>,
}

impl RcDeclaration {
    /// Field errors under `p`; `scrap`: metal scrap may be named (a declaration given for one purchase).
    pub fn validate(list: &[RcDeclaration], e: &mut Errors, p: &str, scrap: bool) {
        if list.len() > 50 {
            e.add(p.trim_end_matches('.'), "too_long");
        }
        for (i, d) in list.iter().enumerate() {
            let f = |name: &str| format!("{p}{i}.{name}");
            if d.goods_types.is_empty() {
                e.add(f("goods_types"), "required");
            }
            for g in &d.goods_types {
                if !crate::invoices::RC_GOODS.contains(&g.as_str()) {
                    e.add(f("goods_types"), "invalid");
                } else if g == crate::invoices::RC_SCRAP && !scrap {
                    e.add(f("goods_types"), "per_supply");
                }
            }
            let from = v::parse_date(&d.received_on);
            if from.is_none() {
                e.add(f("received_on"), if d.received_on.is_empty() { "required" } else { "invalid_date" });
            }
            match d.valid_until.as_deref().map(v::parse_date) {
                Some(None) => e.add(f("valid_until"), "invalid_date"),
                Some(Some(u)) if from.is_some_and(|f| u < f) => e.add(f("valid_until"), "out_of_range"),
                _ => {}
            }
        }
    }

    /// It covers `goods` supplied on `date`: received before it (Art. 2(3): "prior to the date of supply")
    /// and still holding.
    pub fn covers(&self, goods: &str, date: time::Date) -> bool {
        self.goods_types.iter().any(|g| g == goods)
            && v::parse_date(&self.received_on).is_some_and(|r| r < date)
            && self.valid_until.as_deref().and_then(v::parse_date).is_none_or(|u| date <= u)
    }
}

/// A self-billing agreement: from when, until when (none: open-ended) and whether it covers credit notes.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Agreement {
    pub agreed_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub invoices_only: bool,
}

impl Agreement {
    /// It covers a document dated `date` (`credit`: a credit note): within its days, and of a kind it covers.
    pub fn covers(&self, date: &str, credit: bool) -> bool {
        self.agreed_on.as_str() <= date
            && self.valid_until.as_deref().is_none_or(|u| date <= u)
            && !(credit && self.invoices_only)
    }

    fn validate(&self, e: &mut Errors, p: &str) {
        let from = v::parse_date(&self.agreed_on);
        if from.is_none() {
            e.add(format!("{p}agreed_on"), if self.agreed_on.is_empty() { "required" } else { "invalid_date" });
        }
        match self.valid_until.as_deref().map(v::parse_date) {
            Some(None) => e.add(format!("{p}valid_until"), "invalid_date"),
            Some(Some(u)) if from.is_some_and(|f| u < f) => e.add(format!("{p}valid_until"), "out_of_range"),
            _ => {}
        }
    }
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WhatsappConsent {
    pub phone: String,
    pub date: String,
    pub language: String,
}

impl CustomerData {
    pub fn legal_name(&self) -> &str {
        self.legal_name.as_deref().unwrap_or(&self.name)
    }

    // Reporting addresses are transaction-specific, never participant identifiers.
    pub(crate) fn discard_predefined(&mut self) {
        // Only its address tells an individual without a TRN or TIN from a consumer (`pint_ae::consumer`): cleared, its
        // e-invoices would silently become simplified tax invoices.
        if self.kind == "individual" && self.trn.is_none() && self.tin.is_none() {
            return;
        }
        if crate::pint_ae::legacy_not_onboarded(self) {
            self.einvoicing_status = Some("not_onboarded".into());
            self.einvoicing_from = None;
        }
        if self.peppol_endpoint.as_deref().is_some_and(crate::pint_ae::predefined) {
            self.peppol_endpoint = None;
        }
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
        self.discard_predefined();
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
        self.designated_zone = self.designated_zone.take().map(|z| z.trim().to_string()).filter(|z| !z.is_empty());
        for d in &mut self.rc_declarations {
            d.goods_types.sort();
            d.goods_types.dedup();
        }
        if self.self_billing_agreed.is_none() {
            (self.self_billing_until, self.self_billing_invoices_only) = (None, false);
        }
        if !self.free_zone_person {
            self.beneficial_recipient = false;
        }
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
        e.opt_text("reseller_evidence", &self.reseller_evidence, 300);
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
        if let Some(c) = &self.whatsapp_consent
            && (Some(&c.phone) != self.phone.as_ref()
                || !v::is_phone(&c.phone)
                || !matches!(c.language.as_str(), "en" | "ar")
                || v::parse_date(&c.date).is_none_or(|d| d > crate::invoices::today()))
        {
            e.add("whatsapp_consent", "invalid");
        }
        e.opt_text("notes", &self.notes, 2000);
        e.opt("self_billing_agreed", &self.self_billing_agreed, |d| v::parse_date(d).is_some(), "invalid_date");
        let agreed = self.self_billing_agreed.as_deref().and_then(v::parse_date);
        match self.self_billing_until.as_deref().map(v::parse_date) {
            Some(None) => e.add("self_billing_until", "invalid_date"),
            Some(Some(u)) if agreed.is_some_and(|a| u < a) => e.add("self_billing_until", "out_of_range"),
            _ => {}
        }
        if let Some(a) = &self.self_billed_by {
            a.validate(&mut e, "self_billed_by.");
        }
        // Self-billing is between VAT registrants only (Art. 59(9)(a): the recipient is a Registrant, the supplier a
        // "Registrant Supplier").
        if (self.self_billing_agreed.is_some() || self.self_billed_by.is_some()) && self.trn.is_none() {
            e.add("trn", "required");
        }
        self.address.validate(&mut e, "address.");
        if let Some(t) = &self.payment_terms {
            t.validate(&mut e, "payment_terms");
        }
        RcDeclaration::validate(&self.rc_declarations, &mut e, "rc_declarations.", false);
        e.opt("trn_verified_on", &self.trn_verified_on, |d| v::parse_date(d).is_some(), "invalid_date");
        // Both are about its VAT registration.
        if (self.trn_verified_on.is_some() || !self.rc_declarations.is_empty()) && self.trn.is_none() {
            e.add("trn", "required");
        }
        e.opt_text("designated_zone", &self.designated_zone, 100);
        if self.credit_limit.is_some_and(|l| {
            l.is_sign_negative() || l.normalize().scale() > 2 || l > rust_decimal::Decimal::from(1_000_000_000_000u64)
        }) {
            e.add("credit_limit", "out_of_range");
        }
        if let Some(p) = &self.dunning_pause {
            p.validate(&mut e, "dunning_pause.");
        }
        if let Some(c) = &self.cdd {
            for (field, value, max) in [
                ("cdd.id_number", &c.id_number, 50),
                ("cdd.nationality", &c.nationality, 100),
                ("cdd.address", &c.address, 500),
                ("cdd.purpose", &c.purpose, 1000),
                ("cdd.trade_licence", &c.trade_licence, 100),
                ("cdd.representative", &c.representative, 200),
            ] {
                e.opt_text(field, value, max);
            }
            e.opt("cdd.expiry", &c.expiry, |d| v::parse_date(d).is_some(), "invalid_date");
            e.opt("cdd.dob", &c.dob, |d| v::parse_date(d).is_some(), "invalid_date");
        }
        e.finish()
    }
}

/// The dashboard's notice of self-billing agreements (either way) ending within 30 days (`filings::overview_data`):
/// how many, from the first end. Renewed or recorded as ended, it goes; its key changes with the date.
pub async fn notices(st: &AppState, ctx: &CompanyCtx, today: time::Date) -> AppResult<Vec<serde_json::Value>> {
    let soon = today + time::Duration::days(30);
    let ends: Vec<time::Date> = load_all(&st.db, ctx)
        .await?
        .iter()
        .flat_map(|c| {
            [c.data.self_billing_until.clone(), c.data.self_billed_by.as_ref().and_then(|a| a.valid_until.clone())]
        })
        .filter_map(|u| u.as_deref().and_then(v::parse_date))
        .filter(|u| today <= *u && *u <= soon)
        .collect();
    let Some(first) = ends.iter().min() else { return Ok(Vec::new()) };
    Ok(vec![json!({ "code": "self_billing_ending", "date": first.to_string(), "n": ends.len(),
                    "key": format!("self_billing_ending:{first}:{}", ends.len()), "href": format!("/c/{}/customers", ctx.id) })])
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
pub async fn load_all(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx) -> AppResult<Vec<Customer>> {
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

/// The customer a document names: `422 customer_id: in_trash` when it was deleted (restore it or choose another), else
/// `invalid`.
pub async fn of_document(db: &PgPool, ctx: &CompanyCtx, id: Uuid) -> AppResult<Customer> {
    match load(db, ctx, id).await {
        Err(AppError::Api { code: "not_found", .. }) => {
            let deleted: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM customers WHERE id = $1 AND company_id = $2)")
                    .bind(id)
                    .bind(ctx.id)
                    .fetch_one(db)
                    .await?;
            Err(AppError::field("customer_id", if deleted { "in_trash" } else { "invalid" }))
        }
        other => other,
    }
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
    Input(body): Input<CustomerIn>,
) -> AppResult<(StatusCode, Json<Customer>)> {
    let mut data = body.data;
    crate::custom_fields::check(&st, &ctx, "customer", None, &mut data.custom_fields).await?;
    Ok((StatusCode::CREATED, Json(insert(&st, &ctx, data, body.allow_duplicate).await?)))
}

/// The customers, read in a transaction that keeps every other writer of a customer's TRN waiting.
pub(crate) async fn lock_all(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Vec<Customer>> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("customer_identity:{}", ctx.id))
        .execute(&mut *conn)
        .await?;
    load_all(conn, ctx).await
}

/// `409 duplicate` when another customer has this TRN: its invoices, balance and credit limit would be split. Branches
/// of one registration may each be a customer, so the user can confirm it (`allow_duplicate`); members of a VAT group
/// share its TRN and have a TIN each.
pub(crate) async fn refuse_same_trn(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    data: &CustomerData,
) -> AppResult<()> {
    if data.trn.is_none() {
        return Ok(());
    }
    let members = |c: &CustomerData| c.tin.is_some() && data.tin.is_some() && c.tin != data.tin;
    let same = |c: &Customer| c.id != id && c.data.trn == data.trn && !members(&c.data);
    match lock_all(conn, ctx).await?.into_iter().find(same) {
        Some(c) => Err(AppError::conflict("duplicate", format!("The customer {} already has this TRN", c.data.name))),
        None => Ok(()),
    }
}

/// What a new customer names, typed or from a file, must exist; the credit limit and hold are an owner's or admin's to set.
pub(crate) async fn check_new(st: &AppState, ctx: &CompanyCtx, data: &mut CustomerData) -> AppResult<()> {
    if ctx.role < Role::Admin {
        (data.credit_limit, data.credit_hold) = (None, false);
    }
    crate::pricing::check_list(st, ctx, data.price_list_id, "price_list_id").await?;
    crate::dimensions::check_default(st, ctx, &data.dims, None, "dims").await
}

/// Validates and stores a customer (used by the API, the AI agent and plugins). `allow_duplicate`: past another
/// customer with the same TRN.
pub async fn insert(
    st: &AppState,
    ctx: &CompanyCtx,
    mut data: CustomerData,
    allow_duplicate: bool,
) -> AppResult<Customer> {
    ctx.require(Role::Accountant)?;
    data.normalize();
    data.validate()?;
    check_new(st, ctx, &mut data).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    if !allow_duplicate {
        refuse_same_trn(&mut tx, ctx, id, &data).await?;
    }
    let now: OffsetDateTime =
        sqlx::query_scalar("INSERT INTO customers (id, company_id, data) VALUES ($1, $2, $3) RETURNING created_at")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "customers", id, &data))
            .fetch_one(&mut *tx)
            .await?;
    crate::sanctions::screen_customers(&mut tx, ctx, &[(id, &data)]).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "customer.created", json!({ "customer_id": id })).await;
    crate::webhooks::emit(st, ctx.id, "customer.created", json!({ "object": "customer", "id": id })).await;
    Ok(Customer { id, data, created_at: rfc3339(now), updated_at: rfc3339(now) })
}

/// The customer, with `overpaid`: invoices paid beyond their total and not refunded (a credit on them), and `credit`:
/// its limit, hold and what it owes (`statements::credit_json`); `open_documents`: how many drafts, open quotes and
/// orders and running recurring invoices name it, which could not go on without it.
async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<serde_json::Value>> {
    let customer = load(&st.db, &ctx, id).await?;
    let mut out = serde_json::json!(customer);
    let all = crate::invoices::load_all(&st, &ctx).await?;
    let overpaid: Vec<serde_json::Value> = all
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
    let drafts = all.iter().filter(|s| s.status == "draft" && s.doc.input.customer_id == Some(id)).count();
    out["open_documents"] =
        json!(drafts + crate::sales::open_with(&st, &ctx, id).await? + crate::orders::open_with(&st, &ctx, id).await?);
    out["credit"] = crate::statements::credit_json(&st, &ctx, &customer, &all).await?;
    Ok(Json(out))
}

/// Puts a customer on credit hold (a payment-reminder level that escalates) or takes it off.
pub async fn set_credit_hold(st: &AppState, ctx: &CompanyCtx, id: Uuid, on: bool) -> AppResult<()> {
    let mut c = load(&st.db, ctx, id).await?;
    if c.data.credit_hold == on {
        return Ok(());
    }
    c.data.credit_hold = on;
    store(st, ctx, id, c.data, v::version(&Some(c.updated_at))?, false).await?;
    ctx.audit(&st.db, "customer.credit_hold", json!({ "customer_id": id, "on": on })).await;
    Ok(())
}

/// A customer as an edit sends it: with `updated_at` of the version the edit started from, the save is
/// refused (`409 customer_changed`) if someone changed the customer since; without it, the last write wins.
#[derive(Deserialize)]
pub struct CustomerIn {
    #[serde(flatten)]
    pub data: CustomerData,
    #[serde(default)]
    pub updated_at: Option<String>,
    /// The user confirmed that another customer with this TRN is meant (a branch of the same registration).
    #[serde(default)]
    pub allow_duplicate: bool,
}

pub async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(body): Input<CustomerIn>,
) -> AppResult<Json<Customer>> {
    ctx.require(Role::Accountant)?;
    let mut data = body.data;
    // The credit limit and hold are an owner's or admin's (going past them needs one too): others' edits keep them.
    let current = load(&st.db, &ctx, id).await?;
    let stored = current.data;
    if ctx.role < Role::Admin {
        (data.credit_limit, data.credit_hold) = (stored.credit_limit, stored.credit_hold);
    }
    data.normalize();
    // Registration evidence belongs to the verified TRN (Cabinet Decision 153/2025 Art. 2(3)).
    if stored.trn.is_some() && stored.trn != data.trn {
        data.trn_verified_on = None;
        data.trn_verification_file_id = None;
        data.rc_declarations.clear();
        // Keep a separately supplied TIN, but replace one carried over from the previous registration.
        if data.tin.as_deref() == stored.trn.as_deref().and_then(|t| t.get(..10)) {
            data.tin = data.trn.as_deref().and_then(|t| t.get(..10)).map(str::to_string);
        }
    }
    data.validate()?;
    let list = v::new_refs(data.price_list_id, stored.price_list_id).pop();
    crate::pricing::check_list(&st, &ctx, list, "price_list_id").await?;
    crate::dimensions::check_default(&st, &ctx, &data.dims, Some(&stored.dims), "dims").await?;
    let changed = crate::custom_fields::check(&st, &ctx, "customer", Some(id), &mut data.custom_fields).await?;
    let version = v::version(&body.updated_at.or(Some(current.updated_at)))?;
    let new_trn = !body.allow_duplicate && data.trn != stored.trn;
    let saved = store(&st, &ctx, id, data, version, new_trn).await?;
    ctx.audit(&st.db, "customer.updated", json!({ "customer_id": id })).await;
    crate::rules::emit(&st, ctx.id, "customer", id, "updated", &changed, &[]).await;
    Ok(Json(saved))
}

/// Writes a customer, only over the version `version` (`409 customer_changed` otherwise), or over any without one.
/// `new_trn`: refused when another customer has its TRN ([`refuse_same_trn`]).
async fn store(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    data: CustomerData,
    version: Option<OffsetDateTime>,
    new_trn: bool,
) -> AppResult<Customer> {
    let mut tx = ctx.begin(&st.db).await?;
    if new_trn {
        refuse_same_trn(&mut tx, ctx, id, &data).await?;
    }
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
        Some(_) => customer_changed(),
        None => AppError::not_found(),
    })?;
    crate::sanctions::screen_customers(&mut tx, ctx, &[(id, &data)]).await?;
    tx.commit().await?;
    Ok(Customer { id, data, created_at: rfc3339(r.get("created_at")), updated_at: rfc3339(r.get("updated_at")) })
}

fn customer_changed() -> AppError {
    AppError::conflict("customer_changed", "This customer was changed meanwhile; reload it")
}

#[derive(Default, Deserialize)]
struct CheckIn {
    updated_at: Option<String>,
}

/// Asks the company's e-invoicing provider whether the customer is on Peppol (its participant id, else its TIN) and
/// records the answer as its e-invoicing status: `on_peppol`, else `not_onboarded` (or `not_subject` as it was).
/// Returns the customer and `registered`.
async fn peppol_check(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    InputOr(req): InputOr<CheckIn>,
) -> AppResult<Json<serde_json::Value>> {
    ctx.require(Role::Accountant)?;
    let c = load(&st.db, &ctx, id).await?;
    let version = v::version(&Some(c.updated_at))?;
    if let Some(seen) = v::version(&req.updated_at)?
        && version != Some(seen)
    {
        return Err(customer_changed());
    }
    let mut data = c.data;
    data.discard_predefined();
    let own = data.peppol_endpoint.as_deref().filter(|e| !crate::pint_ae::predefined(e));
    let participant = match (own.map(crate::pint_ae::participant), &data.tin) {
        (Some((scheme, v)), _) => format!("{scheme}:{v}"),
        (None, Some(tin)) => format!("{}:{tin}", crate::pint_ae::EAS_UAE_TIN),
        (None, None) => return Err(AppError::field("tin", "required")),
    };
    let registered = crate::asp::lookup(&st, &crate::company::load_asp(&st, &ctx).await?, &participant).await?;
    data.einvoicing_status = Some(match (registered, data.einvoicing_status.as_deref()) {
        (true, _) => "on_peppol".into(),
        (false, Some("not_subject")) => "not_subject".into(),
        (false, _) => "not_onboarded".into(),
    });
    if !registered
        && data.einvoicing_from.as_deref().and_then(v::parse_date).is_some_and(|d| d <= crate::invoices::today())
    {
        data.einvoicing_from = None;
    }
    data.normalize();
    // Over the version read: an edit saved while the provider answered is not overwritten (409).
    let saved = store(&st, &ctx, id, data, version, false).await?;
    ctx.audit(&st.db, "customer.peppol_checked", json!({ "customer_id": id, "registered": registered })).await;
    let mut out = json!(saved);
    out["registered"] = json!(registered);
    Ok(Json(out))
}

async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    remove_shown(&st, &ctx, id, None).await
}

/// Moves a customer to the trash; `shown`: the version a person confirmed, `409` if it is another one by now.
pub(crate) async fn remove_shown(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    shown: Option<String>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    // Issued invoices keep their own customer snapshot, so deleting a customer never alters them; one with a live
    // virtual account is not deleted (`trash::move_in`).
    crate::trash::move_shown(st, ctx, "customer", id, shown).await?;
    Ok(StatusCode::NO_CONTENT)
}
