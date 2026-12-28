//! Supplier profiles (docs/SUPPLIERS.md): the payee details supplier payments need (IBAN, BIC) and the anchor
//! of a supplier portal link. Orders and purchases keep their own copy of the supplier, as before; a profile is
//! found for an order by TRN, else by name (`same`); members of a VAT group share a TRN, so of several profiles with it
//! the one of the document's name is meant. A bill is linked to its profile once (`ExpenseData::
//! supplier_id`, `link_to`): payments, remittance advice and the portal follow that link only, so no profile edit
//! moves a bill to other bank details. A profile also holds what the FTA expects of the supplier file and of the checks
//! before input tax is deducted (address and offices, licence, representative; `verification.rs`), and every change of
//! it is kept with the previous version (`revisions`).

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::{Address, CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::Rotated;
use crate::supplier_payments::BillRow;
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
    /// Tracking dimension values its bills take when they name none (B115).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
    pub trn: Option<String>,
    pub email: Option<String>,
    pub country: String,
    /// `business` or `individual`: asked where transfers to companies count (docs/COMPLIANCE.md "AML") and no TRN, licence
    /// or legal form tells (`says_company`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Where supplier payments go (ISO 13616, MOD 97 checked).
    pub iban: Option<String>,
    /// The supplier bank's BIC, when the bank file needs it.
    pub bic: Option<String>,
    /// Custom fields of suppliers (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
    /// When its bills are due; `None`: on their date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_terms: Option<crate::customers::PaymentTerms>,
    /// Where it is established, in the UAE with its emirate (FTA Requirements Document Appendix 1 "Location"; the
    /// place of business FTA Decision 13/2026 Art. 3(2) checks). Its country is the profile's `country`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
    /// Its offices the company deals with (Appendix 1 "Location of supplier offices transacting with company").
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub offices: Vec<Office>,
    /// Its trade licence (Decision 13/2026 Art. 3(1)(b), 4(3)(b)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub licence: Option<Licence>,
    /// The person authorised to represent it (Art. 3(1)(b)(2)); its changes count as key-staff changes (Art. 3(3)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub representative: Option<Representative>,
    /// Purchases from it expected over the next 12 months, AED excluding VAT: a judgement only the company can make
    /// (Art. 3(4), 6(2) "expected to exceed"; `verification::Tier`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_annual_aed: Option<Decimal>,
    /// The day it issues its tax invoices as e-invoices (Decree-Law Art. 65(5)): purchases from it dated from then that
    /// came in no other way are listed by the VAT return check `expense_without_einvoice`. `None`: the first of its
    /// e-invoices converted here tells, else 1 July 2027 (docs/TAX-FILING.md "Evidence of input tax").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub einvoicing_since: Option<String>,
    /// The written declarations the company gave this supplier for the domestic reverse charge (Decree-Law Art.
    /// 78(1)(j): records of such supplies "including any declarations provided"); metal scrap one per purchase.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rc_declarations_given: Vec<crate::customers::RcDeclaration>,
    /// It performs core income-generating activities a Qualifying Free Zone Person outsourced (Cabinet Decision
    /// 100/2023 Art. 8(2)-(3); CT return fields 12.1.25-12.1.32).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outsourcing: Option<Outsourcing>,
}

/// A profile as an edit sends it: with `updated_at` of the version the edit started from, the save is refused
/// (`409 supplier_changed`) if someone changed the profile since; without it, the last write wins.
#[derive(Deserialize)]
struct SupplierIn {
    #[serde(flatten)]
    data: SupplierData,
    #[serde(default)]
    updated_at: Option<String>,
    /// The user confirmed that another profile with this TRN is another company: members of a VAT group share one.
    #[serde(default)]
    allow_duplicate: bool,
}

/// An outsourcing provider's details the Free Zone schedule asks for; its spend comes from the period's purchases.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Outsourcing {
    /// Its Corporate Tax registration number (not the VAT one).
    pub ct_trn: Option<String>,
    /// Full-time employees it provides, on average over the Tax Period ((N1 + N2) / 2).
    pub fte: Option<Decimal>,
    /// The company supervises the outsourced activities adequately (12.1.32).
    pub supervised: bool,
}

/// An office of a supplier, and the copy a purchase keeps of the address it was dealt with
/// (`ExpenseData::supplier_office`, an empty label for the registered address).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Office {
    pub label: String,
    pub address: Address,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Licence {
    pub number: String,
    /// Who issued it (an economic department, a free zone authority).
    pub authority: Option<String>,
    /// The activities it is licensed for.
    pub activities: Option<String>,
    pub expiry: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Representative {
    pub name: String,
    /// `ID_TYPES`.
    pub id_type: String,
    pub id_number: String,
    pub id_expiry: Option<String>,
}

/// A representative's proof of identity (Decision 13/2026 Art. 3(1)): an Emirates ID or a passport.
pub const ID_TYPES: [&str; 2] = ["emirates_id", "passport"];
const MAX_OFFICES: usize = 20;

/// Legal forms as a company's name carries them ("L.L.C", "FZ-LLC", "ذ.م.م"), as `bank::norm` writes a word.
const LEGAL_FORMS: [&str; 21] = [
    "LLC", "FZLLC", "FZE", "FZCO", "DMCC", "LTD", "LIMITED", "PJSC", "PRJSC", "PSC", "LLP", "PLC", "WLL", "INC",
    "CORP", "GMBH", "PVT", "SPC", "ذمم", "شمع", "شمخ",
];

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
        _ => v::fold(a_name) == v::fold(b_name),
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
        self.einvoicing_since = self.einvoicing_since.take().map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
        self.country =
            if self.country.trim().is_empty() { "AE".into() } else { self.country.trim().to_ascii_uppercase() };
        if let Some(a) = &mut self.address {
            a.country.clone_from(&self.country);
            a.normalize();
        }
        for o in &mut self.offices {
            o.label = o.label.trim().to_string();
            o.address.normalize();
        }
        if let Some(r) = &mut self.representative {
            r.id_number = v::compact_upper(&r.id_number);
        }
        if let Some(o) = &mut self.outsourcing {
            compact(&mut o.ct_trn);
        }
    }

    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        e.text("name", &self.name, 1, 200);
        e.opt("trn", &self.trn, v::is_trn, "invalid_trn");
        e.opt("email", &self.email, v::is_email, "invalid_email");
        if !v::is_country(&self.country) {
            e.add("country", "invalid");
        }
        e.opt("kind", &self.kind, |k| ["business", "individual"].contains(&k), "invalid");
        e.opt("iban", &self.iban, v::is_iban, "invalid_iban");
        e.opt("bic", &self.bic, is_bic, "invalid");
        if let Some(t) = &self.payment_terms {
            t.validate(&mut e, "payment_terms");
        }
        if let Some(a) = &self.address {
            a.validate(&mut e, "address."); // in the UAE: its emirate
        }
        if let Some(o) = &self.outsourcing {
            e.opt("outsourcing.ct_trn", &o.ct_trn, v::is_trn, "invalid_trn");
            if let Some(n) = o.fte {
                e.decimal("outsourcing.fte", n, Decimal::ZERO, Decimal::from(100_000), 1);
            }
        }
        if self.offices.len() > MAX_OFFICES {
            e.add("offices", "too_long");
        }
        for (i, o) in self.offices.iter().enumerate().take(MAX_OFFICES) {
            e.text(&format!("offices.{i}.label"), &o.label, 1, 100);
            if self.offices[..i].iter().any(|x| v::fold(&x.label) == v::fold(&o.label)) {
                e.add(format!("offices.{i}.label"), "taken"); // purchases name the office they were dealt with
            }
            o.address.validate(&mut e, &format!("offices.{i}.address."));
        }
        let date = |s: &str| v::parse_date(s).is_some();
        if let Some(l) = &self.licence {
            e.text("licence.number", &l.number, 1, 50);
            e.opt_text("licence.authority", &l.authority, 100);
            e.opt_text("licence.activities", &l.activities, 1000);
            e.opt("licence.expiry", &l.expiry, date, "invalid_date");
        }
        if let Some(r) = &self.representative {
            e.text("representative.name", &r.name, 1, 200);
            if !ID_TYPES.contains(&r.id_type.as_str()) {
                e.add("representative.id_type", "invalid");
            }
            e.text("representative.id_number", &r.id_number, 1, 50);
            e.opt("representative.id_expiry", &r.id_expiry, date, "invalid_date");
        }
        if let Some(x) = self.expected_annual_aed {
            e.decimal("expected_annual_aed", x, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
        }
        e.opt("einvoicing_since", &self.einvoicing_since, |d| v::parse_date(d).is_some(), "invalid_date");
        crate::customers::RcDeclaration::validate(&self.rc_declarations_given, &mut e, "rc_declarations_given.", true);
        e.finish()
    }

    /// A TRN, a trade licence or a legal form in its name.
    fn says_company(&self) -> bool {
        let form = |word: &str| LEGAL_FORMS.contains(&crate::bank::norm(word).as_str());
        self.trn.is_some() || self.licence.is_some() || self.name.split_whitespace().any(form)
    }

    /// The seller is a person: what is transferred to one does not count for a dealer. Without a word on it a supplier is
    /// taken for a company.
    pub fn individual(&self) -> bool {
        self.kind.as_deref() == Some("individual") && !self.says_company()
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
    profiles_in(&st.db, ctx).await
}

pub async fn profiles_in<'e>(db: impl sqlx::PgExecutor<'e>, ctx: &CompanyCtx) -> AppResult<Vec<Profile>> {
    let rows = sqlx::query(
        "SELECT id, data, created_at, updated_at FROM suppliers WHERE company_id = $1 ORDER BY created_at, id",
    )
    .bind(ctx.id)
    .fetch_all(db)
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

/// The profile of the supplier on a document (TRN, else name); of several members of a VAT group, the one of that name
/// or none.
pub fn find<'a>(all: &'a [Profile], trn: Option<&str>, name: &str) -> Option<&'a Profile> {
    let fit: Vec<&Profile> = all.iter().filter(|p| p.data.is(trn, name)).collect();
    match members(&fit, trn) {
        true => named(&fit, name),
        false => fit.first().copied(),
    }
}

/// Several profiles, all of the document's registration: members of one VAT group.
fn members(fit: &[&Profile], trn: Option<&str>) -> bool {
    fit.len() > 1 && trn.is_some() && fit.iter().all(|p| p.data.trn.as_deref() == trn)
}

fn named<'a>(fit: &[&'a Profile], name: &str) -> Option<&'a Profile> {
    let mut named = fit.iter().copied().filter(|p| v::fold(&p.data.name) == v::fold(name));
    named.next().filter(|_| named.next().is_none())
}

impl SupplierData {
    /// Another company of the same VAT group: its TRN, under another name.
    fn sister(&self, other: &Self) -> bool {
        self.trn.is_some() && self.trn == other.trn && v::fold(&self.name) != v::fold(&other.name)
    }
}

/// The profiles an order's supplier can be (`is`); just the one with its TRN and name where there is one: members of a
/// VAT group share a TRN, other companies a name.
pub fn order_profiles<'a>(all: &'a [Profile], s: &purchasing::Supplier) -> Vec<&'a Profile> {
    let fit: Vec<&Profile> = all.iter().filter(|p| p.data.is(s.trn.as_deref(), &s.name)).collect();
    let own: Vec<&Profile> = fit.iter().copied().filter(|p| s.trn.is_some() && p.data.trn == s.trn).collect();
    named(&own, &s.name).map_or(fit, |p| vec![p])
}

/// The one profile an order belongs to: the one it is linked to, else its only possible one. `None` when several fit
/// (somebody chooses: `purchasing::pick_supplier`): an order shows its prices to one supplier. One whose profile was
/// deleted goes to a profile with its TRN and name only, never to a namesake or another member of its VAT group.
pub fn of_order<'a>(all: &'a [Profile], o: &purchasing::PoInput) -> Option<&'a Profile> {
    let linked = o.supplier_id.and_then(|id| all.iter().find(|p| p.id == id));
    linked.or_else(|| match order_profiles(all, &o.supplier)[..] {
        [one] if o.supplier_id.is_none() => Some(one),
        [one] if one.data.trn.is_some() && one.data.trn == o.supplier.trn => named(&[one], &o.supplier.name),
        _ => None,
    })
}

/// A bill's due date by its supplier's payment terms (the profile it is linked to, else the one that fits it); with
/// none, its date (due on receipt).
pub async fn due_date(st: &AppState, ctx: &CompanyCtx, d: &crate::expenses::ExpenseData) -> AppResult<String> {
    let all = load_all(st, ctx).await?;
    let profile = match d.supplier_id {
        Some(id) => all.iter().find(|p| p.id == id),
        None => payee(&all, d.supplier_trn.as_deref(), &d.supplier_name),
    };
    let terms = profile.and_then(|p| p.data.payment_terms);
    Ok(match (terms, v::parse_date(&d.date)) {
        (Some(t), Some(date)) => t.due(date).to_string(),
        _ => d.date.clone(),
    })
}

/// The profile a bill is linked to when nobody chose one: the one that fits it (`is`), of members of a VAT group the one
/// of its name, none when several do (one by TRN and another by name, or several of its name and a bill without a TRN):
/// an admin chooses then.
pub fn payee<'a>(all: &'a [Profile], trn: Option<&str>, name: &str) -> Option<&'a Profile> {
    let fit: Vec<&Profile> = all.iter().filter(|p| p.data.is(trn, name)).collect();
    match fit.as_slice() {
        [one] => Some(*one),
        several if members(several, trn) => named(several, name),
        _ => None,
    }
}

/// Whether a received document of `trn` and `name` is of the supplier of a record (an order, an expected bill, an advance)
/// linked to profile `link`: by the profiles both belong to, as members of a VAT group share a TRN; by TRN or name where
/// there are none. `Some(false)`: perhaps, as several profiles fit: a person says so. `None`: it is not.
pub fn received_from(
    all: &[Profile],
    (trn, name): (Option<&str>, &str),
    link: Option<Uuid>,
    (of_trn, of_name): (Option<&str>, &str),
) -> Option<bool> {
    let fit = |trn, name| all.iter().filter(|p| p.data.is(trn, name)).map(|p| p.id).collect::<Vec<_>>();
    let known = |id: &Uuid| all.iter().any(|p| p.id == *id);
    let sender = fit(trn, name);
    let record = match link {
        Some(id) => Some(id).filter(known),
        None => payee(all, of_trn, of_name).map(|p| p.id),
    };
    match (payee(all, trn, name), record) {
        (Some(p), Some(id)) => (p.id == id).then_some(true),
        (None, Some(id)) if !sender.is_empty() => sender.contains(&id).then_some(false),
        _ => {
            let unsure = sender.len() > 1 || fit(of_trn, of_name).len() > 1 || link.is_some_and(|id| !known(&id));
            same(trn, name, of_trn, of_name).then_some(!unsure)
        }
    }
}

/// Links a bill saved with a new supplier to its profile: the one chosen (`supplier_id`, which must be that
/// supplier's: `422 supplier_id: invalid`), else `payee`.
pub fn link_to(all: &[Profile], d: &mut crate::expenses::ExpenseData) -> AppResult<()> {
    let (trn, name) = (d.supplier_trn.as_deref(), d.supplier_name.as_str());
    d.supplier_id = match d.supplier_id {
        Some(id) => Some(
            all.iter()
                .find(|p| p.id == id && p.data.is(trn, name))
                .ok_or_else(|| AppError::field("supplier_id", "invalid"))?
                .id,
        ),
        None => payee(all, trn, name).map(|p| p.id),
    };
    Ok(())
}

/// `link_to` and `place` inside the transaction that inserts the bill.
pub async fn link_new(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    d: &mut crate::expenses::ExpenseData,
) -> AppResult<()> {
    let all = profiles_in(&mut *conn, ctx).await?;
    link_to(&all, d)?;
    place(&all, d)?;
    hold(conn, ctx, std::slice::from_mut(d)).await
}

/// Copies onto a purchase linked to a profile the address it was dealt with (FTA RD Appendix 1): the office
/// it names (`supplier_office.label`, `422 supplier_office: invalid` for one the profile does not have), else the
/// profile's own address. Called when the purchase is saved with a supplier or names another office, never on a
/// profile edit: two offices stay apart on past purchases whatever the profile says later.
pub fn place(all: &[Profile], d: &mut crate::expenses::ExpenseData) -> AppResult<()> {
    let label = d.supplier_office.take().map(|o| o.label).unwrap_or_default();
    let Some(p) = d.supplier_id.and_then(|id| all.iter().find(|p| p.id == id)) else { return Ok(()) };
    d.supplier_office = if label.trim().is_empty() {
        p.data.address.clone().map(|address| Office { label: String::new(), address })
    } else {
        let office = p.data.offices.iter().find(|o| v::fold(&o.label) == v::fold(&label));
        Some(office.cloned().ok_or_else(|| AppError::field("supplier_office", "invalid"))?)
    };
    Ok(())
}

/// Keeps the profiles bills are being saved with until their transaction commits (`FOR SHARE`, in id order so
/// two saves never deadlock): a delete (`remove`) waits for them and then finds the bills; a profile deleted
/// first leaves its bills unlinked.
pub async fn hold(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    bills: &mut [crate::expenses::ExpenseData],
) -> AppResult<()> {
    let mut ids: Vec<Uuid> = bills.iter().filter_map(|d| d.supplier_id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    ids.sort();
    ids.dedup();
    let held: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM suppliers WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR SHARE")
            .bind(ctx.id)
            .bind(&ids)
            .fetch_all(conn)
            .await?;
    for d in bills {
        d.supplier_id = d.supplier_id.filter(|id| held.contains(id));
    }
    Ok(())
}

/// The company's supplier lease: profile saves, deletes and bill links happen one at a time.
async fn lock(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<crate::Lease>> {
    crate::try_lock(&st.db, &format!("suppliers:{}", ctx.id)).await
}

async fn locked(st: &AppState, ctx: &CompanyCtx) -> AppResult<crate::Lease> {
    lock(st, ctx).await?.ok_or_else(|| AppError::conflict("conflict", "Another supplier is being saved; retry"))
}

/// Bills (`rows`, read before the profiles) without a profile yet, from before links or from before their
/// supplier had one, paid ones too (their history), are linked now, once and audited: one in a sent or paid payment
/// batch to the profile the batch paid it to (none if that profile is gone), else to `payee`; a bill changed since it was read waits for the next time. Under
/// the lease: `held` by a profile save, else taken here if free (if not, they stay unlinked and unpayable until
/// then); a viewer's reads link nothing. Returns whether any was linked.
pub async fn link_bills(st: &AppState, ctx: &CompanyCtx, rows: &[BillRow], held: bool) -> AppResult<bool> {
    if ctx.role < Role::Accountant {
        return Ok(false);
    }
    let unlinked: Vec<&BillRow> = rows.iter().filter(|b| b.e.data.supplier_id.is_none()).collect();
    let fits = |all: &[Profile]| {
        // Once per supplier spelling: the history holds many bills of each.
        let mut found = std::collections::HashMap::new();
        unlinked
            .iter()
            .filter_map(|b| {
                let (trn, name) = (b.e.data.supplier_trn.as_deref(), b.e.data.supplier_name.as_str());
                let fit = match b.batch.as_ref().and_then(|x| x.payee) {
                    // The batch paid that profile: gone, the bill waits for an admin rather than take a namesake.
                    Some(paid) => all.iter().any(|p| p.id == paid).then_some(paid),
                    None => *found.entry((trn, name)).or_insert_with(|| payee(all, trn, name).map(|p| p.id)),
                };
                fit.map(|p| (*b, p))
            })
            .collect::<Vec<_>>()
    };
    if unlinked.is_empty() || (!held && fits(&load_all(st, ctx).await?).is_empty()) {
        return Ok(false);
    }
    let lease = match held {
        true => None,
        false => match lock(st, ctx).await? {
            Some(l) => Some(l),
            None => return Ok(false),
        },
    };
    let done = async {
        let mut linked = false;
        for (b, supplier) in fits(&load_all(st, ctx).await?) {
            let details = json!({ "expense_id": b.e.id, "supplier_id": supplier });
            let trail = ("expense.supplier_linked", details);
            linked |= crate::expenses::set_supplier(st, ctx, b.e.id, Some(supplier), b.e.updated_at, trail).await?;
        }
        Ok(linked)
    }
    .await;
    if let Some(l) = lease {
        l.release().await;
    }
    done
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/suppliers", get(list).post(create))
        .route("/api/companies/{cid}/suppliers/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/expenses/{id}/supplier", put(relink))
}

/// Profiles with their verification state, then the suppliers of orders and purchases that have none yet (`id: null`).
async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let profiles = load_all(&st, &ctx).await?;
    let portals = crate::supplier_portal::live_suppliers(&st, &ctx).await?;
    let mut checked = crate::verification::states(&st, &ctx, &profiles).await?;
    let mut out: Vec<Value> = profiles
        .iter()
        .map(|p| {
            let mut o = p.to_json();
            o["portal"] = json!(portals.contains(&p.id));
            o["verification"] = checked.remove(&p.id).unwrap_or_default();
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
    let all = load_all(&st, &ctx).await?;
    let orders: Vec<Value> = purchasing::load_all(&st, &ctx)
        .await?
        .iter()
        .filter(|o| {
            let i = &o.doc.input;
            // One that fits several suppliers shows with each of them here (not in a portal) until somebody chooses.
            of_order(&all, i).map_or_else(|| d.is(i.supplier.trn.as_deref(), &i.supplier.name), |p| p.id == id)
        })
        .map(|o| o.summary())
        .collect();
    let bills: Vec<Value> = crate::supplier_payments::linked_bills(&st, &ctx)
        .await?
        .iter()
        .filter(|b| b.e.data.supplier_id == Some(id))
        .map(|b| b.to_json())
        .collect();
    let ask_kind = !d.says_company() && crate::aml::counts_wires(&st, &ctx).await?;
    Ok(Json(json!({ "supplier": p.to_json(), "orders": orders, "bills": bills, "ask_kind": ask_kind })))
}

/// Creates the profile, or returns the one this supplier already has (same TRN, else name) unchanged; `allow_duplicate`:
/// also beside another company with its TRN.
async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(SupplierIn { mut data, allow_duplicate, .. }): Input<SupplierIn>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    data.normalize();
    data.validate()?;
    crate::dimensions::check_default(&st, &ctx, &data.dims, None, "dims").await?;
    crate::custom_fields::check(&st, &ctx, "supplier", None, &mut data.custom_fields).await?;
    // One profile per supplier: two creations at once would both pass the lookup below.
    let lease = locked(&st, &ctx).await?;
    let done = async {
        let all = load_all(&st, &ctx).await?;
        let mut fit = all.iter().filter(|p| p.data.is(data.trn.as_deref(), &data.name));
        if let Some(p) = fit.find(|p| !(allow_duplicate && data.sister(&p.data))) {
            return Ok((StatusCode::OK, Json(p.to_json())).into_response());
        }
        // Bills under its name would be paid to it instead: like other bank details on the profile there is.
        if all.iter().any(|p| data.sister(&p.data) && p.data.has_bank()) {
            ctx.require(Role::Admin)?;
        }
        // Bills from before links keep the profile they have now (the new one could make theirs ambiguous).
        link_bills(&st, &ctx, &crate::supplier_payments::bills(&st, &ctx).await?, true).await?;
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
        crate::sanctions::screen_supplier(&mut tx, &ctx, id, &data.name).await?;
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
/// TRN or name on a profile with bank details: the bills saved from then on find it by them. Bills linked to it
/// stay linked (`link_bills` first links those from before links).
async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(SupplierIn { mut data, updated_at, allow_duplicate }): Input<SupplierIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let version = v::version(&updated_at)?;
    data.normalize();
    data.validate()?;
    crate::dimensions::check_default(&st, &ctx, &data.dims, Some(&load(&st, &ctx, id).await?.data.dims), "dims")
        .await?;
    let lease = locked(&st, &ctx).await?;
    let done = async {
        let old = load(&st, &ctx, id).await?;
        // Every save of a profile holds the lease: the version read here is the one replaced.
        if version.is_some_and(|seen| seen != old.updated_at) {
            return Err(AppError::conflict("supplier_changed", "This supplier was changed meanwhile; reload it"));
        }
        let replaced = |a: &Option<String>, b: &Option<String>| a.is_some() && a != b;
        let bank_changed = old.data.iban != data.iban || old.data.bic != data.bic;
        let renamed = old.data.trn != data.trn || v::fold(&old.data.name) != v::fold(&data.name);
        if replaced(&old.data.iban, &data.iban)
            || replaced(&old.data.bic, &data.bic)
            || (old.data.has_bank() && renamed)
        {
            ctx.require(Role::Admin)?;
        }
        let sisters = allow_duplicate || data.trn == old.data.trn;
        let taken = |p: &Profile| {
            p.id != id && p.data.is(data.trn.as_deref(), &data.name) && !(sisters && data.sister(&p.data))
        };
        let all = load_all(&st, &ctx).await?;
        if renamed && all.iter().any(|p| p.id != id && data.sister(&p.data) && p.data.has_bank()) {
            ctx.require(Role::Admin)?;
        }
        if all.iter().any(taken) {
            return Err(AppError::field("name", "taken"));
        }
        link_bills(&st, &ctx, &crate::supplier_payments::bills(&st, &ctx).await?, true).await?;
        let fields = crate::custom_fields::check(&st, &ctx, "supplier", Some(id), &mut data.custom_fields).await?;
        let mut tx = ctx.begin(&st.db).await?;
        // The previous version, bank details included, sealed (B044): the audit log keeps identifiers only.
        crate::revisions::track(&mut tx, &ctx, "suppliers", id, &data).await?;
        let (created_at, updated_at): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
            "UPDATE suppliers SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2 \
             RETURNING created_at, updated_at",
        )
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "suppliers", id, &data))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
        crate::sanctions::screen_supplier(&mut tx, &ctx, id, &data.name).await?;
        // Whether its transfers count may have changed.
        let who = |s: &SupplierData| (s.individual(), s.country != "AE");
        if who(&old.data) != who(&data) {
            crate::expenses::recount(&st, &mut tx, &ctx, id).await?;
        }
        tx.commit().await?;
        ctx.audit(&st.db, "supplier.updated", json!({ "supplier_id": id, "bank_details_changed": bank_changed })).await;
        if bank_changed {
            // Emails the owners and admins (`alerts::ALERTS`): where supplier payments go has changed.
            ctx.audit(&st.db, "supplier.bank_details_changed", json!({ "supplier_id": id })).await;
        }
        Ok((fields, Profile { id, data, created_at, updated_at }))
    }
    .await;
    lease.release().await;
    let (fields, p) = done?;
    crate::rules::emit(&st, ctx.id, "supplier", id, "updated", &fields, &[]).await;
    Ok(Json(p.to_json()))
}

/// Deletes the profile and its portal link. Orders, bills and payment batches keep their own copies. A profile
/// with bank details needs an admin: deleting and adding it again would replace them (`update`). One with open
/// bills linked to it stays (`409 supplier_bills`): they are paid to it.
async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let lease = locked(&st, &ctx).await?;
    let done = async {
        if load(&st, &ctx, id).await?.data.has_bank() {
            ctx.require(Role::Admin)?;
        }
        link_bills(&st, &ctx, &crate::supplier_payments::bills(&st, &ctx).await?, true).await?;
        // Its answers and the invoices it sent through its portal are kept before the link goes with the profile.
        crate::supplier_portal::apply_answers(&st, &ctx).await?;
        crate::supplier_portal::open_uploads(&st, &ctx).await?;
        // Locked before the bills are read: a bill being saved with this profile (`hold`) commits first.
        let mut tx = ctx.begin(&st.db).await?;
        sqlx::query("SELECT id FROM suppliers WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(AppError::not_found)?;
        let rows = crate::supplier_payments::bills(&st, &ctx).await?;
        if rows.iter().any(|b| b.state != "paid" && b.e.data.supplier_id == Some(id)) {
            return Err(AppError::conflict(
                "supplier_bills",
                "Open bills are paid to this supplier profile: pay them, or have an admin link them to another first",
            ));
        }
        sqlx::query("DELETE FROM suppliers WHERE id = $1 AND company_id = $2")
            .bind(id)
            .bind(ctx.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        ctx.audit(&st.db, "supplier.deleted", json!({ "supplier_id": id })).await;
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    lease.release().await;
    done
}

#[derive(Deserialize)]
struct RelinkIn {
    supplier_id: Uuid,
}

/// An admin links a bill to another supplier profile: the one way a linked bill's payee changes. Audited with
/// both profiles; a batch that already holds the bill is made again (`batch_changed`).
async fn relink(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RelinkIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let lease = locked(&st, &ctx).await?;
    let done = async {
        let e = crate::expenses::load_one(&st, &ctx, id).await?;
        if e.data.reversal.is_some() {
            return Err(crate::ledger::already_reversed("purchase"));
        }
        if e.data.has_application() && e.data.supplier_id != Some(req.supplier_id) {
            return Err(AppError::field("supplier_id", "has_payments"));
        }
        // Only a profile of the bill's supplier (`link_to`): another would pay this bill to someone else.
        let mut chosen = crate::expenses::ExpenseData { supplier_id: Some(req.supplier_id), ..e.data.clone() };
        link_to(&load_all(&st, &ctx).await?, &mut chosen)?;
        let details = json!({ "expense_id": id, "from": e.data.supplier_id, "to": req.supplier_id });
        let trail = ("expense.supplier_changed", details);
        if !crate::expenses::set_supplier(&st, &ctx, id, Some(req.supplier_id), e.updated_at, trail).await? {
            return Err(AppError::conflict("expense_changed", "This purchase was changed meanwhile; reload it"));
        }
        Ok(())
    }
    .await;
    lease.release().await;
    done?;
    Ok(Json(crate::expenses::to_json_for(&st, &ctx, &crate::expenses::load_one(&st, &ctx, id).await?).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_supplier_is_an_individual_only_when_nothing_says_company() {
        let person =
            |name: &str| SupplierData { name: name.into(), kind: Some("individual".into()), ..Default::default() };
        assert!(person("Huda Saleh").individual());
        assert!(!SupplierData { kind: None, ..person("Huda Saleh") }.individual(), "not said");
        assert!(!SupplierData { trn: Some("100123456700003".into()), ..person("Huda Saleh") }.individual());
        assert!(!SupplierData { licence: Some(Licence::default()), ..person("Huda Saleh") }.individual());
        for name in ["Deira Bullion L.L.C.", "Karama Gold FZ-LLC", "Mumbai Refiners Ltd", "ديرة للسبائك ذ.م.م"]
        {
            assert!(!person(name).individual(), "{name}");
        }
    }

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
        // The cases web/src/lib/suppliers.ts `fold` mirrors (selfcheck.test.ts).
        for name in ["CAFE\u{301} SUPPLIES", "Caf\u{e9}\u{a0}Supplies\u{200b}", "\u{feff}Caf\u{e9}\u{2003}Supplies "] {
            assert!(same(None, "caf\u{e9} supplies", None, name), "{name}");
        }
        // Members of a VAT group share a TRN: of two profiles with it, the one of the document's name; one alone fits it
        // however the name is spelled.
        let profile = |id: u128, name: &str| Profile {
            id: Uuid::from_u128(id),
            data: SupplierData { name: name.into(), trn: Some("100123456700003".into()), ..Default::default() },
            created_at: OffsetDateTime::now_utc(),
            updated_at: OffsetDateTime::now_utc(),
        };
        let trn = Some("100123456700003");
        let all = [profile(1, "Oasis"), profile(2, "Palm")];
        for (name, id) in [("oasis", Some(1)), ("Palm", Some(2)), ("Dana", None)] {
            let id = id.map(Uuid::from_u128);
            assert_eq!(payee(&all, trn, name).map(|p| p.id), id, "{name}");
            assert_eq!(find(&all, trn, name).map(|p| p.id), id, "{name}");
        }
        assert_eq!(payee(&all[..1], trn, "Oasis Trading").map(|p| p.id), Some(Uuid::from_u128(1)));
        let order = |name: &str, linked: Option<u128>| purchasing::PoInput {
            supplier: purchasing::Supplier { name: name.into(), trn: trn.map(String::from), ..Default::default() },
            supplier_id: linked.map(Uuid::from_u128),
            ..Default::default()
        };
        let shown = |all: &[Profile], o: &purchasing::PoInput| of_order(all, o).map(|p| p.id.as_u128());
        assert_eq!(shown(&all, &order("PALM", None)), Some(2));
        assert_eq!(shown(&all, &order("Dana", None)), None, "either of them");
        assert_eq!(shown(&all, &order("Dana", Some(1))), Some(1), "somebody chose");
        assert_eq!(shown(&all[..1], &order("Oasis LLC", None)), Some(1), "one alone fits it however it is spelled");
        assert_eq!(shown(&all[..1], &order("Palm", Some(2))), None, "its profile is gone: not another member's");
        // An invoice of Palm is no match of what Oasis was ordered or paid; one of either's registration under another
        // name is somebody's to say; with no profile, or one alone, the registration says it.
        let from = |all: &[Profile], name: &str, link: Option<u128>, of: &str| {
            received_from(all, (trn, name), link.map(Uuid::from_u128), (trn, of))
        };
        assert_eq!(from(&all, "Palm", Some(1), "Oasis"), None);
        assert_eq!(from(&all, "Palm", None, "Oasis"), None, "a record from before links");
        assert_eq!(from(&all, "PALM", Some(2), "Palm LLC"), Some(true));
        assert_eq!(from(&all, "Dana", Some(1), "Oasis"), Some(false));
        assert_eq!(from(&all, "Palm", None, "Dana"), Some(false));
        assert_eq!(from(&all[1..], "Palm", Some(1), "Oasis"), Some(false), "its profile is gone");
        assert_eq!(from(&all[1..], "Dana", None, "Oasis"), Some(true), "one alone");
        assert_eq!(from(&[], "Dana", None, "Oasis"), Some(true));
        assert_eq!(received_from(&all, (Some("100765432100003"), "Palm"), None, (trn, "Palm")), None);
        assert_eq!(v::fold("\u{ff21}\u{ff23}\u{ff2d}\u{ad}  Ltd"), "acm ltd");
    }
}
