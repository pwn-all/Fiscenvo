//! Companies: profile, logo, e-invoicing settings and the per-request company key context.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::post};
use base64::Engine;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::asp;
use crate::auth::Auth;
use crate::crypto::{self, Secret32};
use crate::db::Tx;
use crate::error::{AppError, AppResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, audit};

// ---------------------------------------------------------------------------
// Key labels (AAD) and encrypted documents
// ---------------------------------------------------------------------------

pub fn member_aad(company: Uuid, user: Uuid, version: i32) -> Vec<u8> {
    format!("dek:{company}:{user}:{version}").into_bytes()
}

pub fn recovery_aad(company: Uuid, version: i32) -> Vec<u8> {
    format!("dek:{company}:recovery:{version}").into_bytes()
}

/// The company key sealed to an API token or OAuth grant (`token_company_keys`).
pub fn token_aad(company: Uuid, token: Uuid, version: i32) -> Vec<u8> {
    format!("dek:{company}:token:{token}:{version}").into_bytes()
}

/// The label of the sealed company key this session opens: the member's own, or the token's.
fn session_aad(auth: &Auth, company: Uuid, version: i32) -> Vec<u8> {
    match &auth.token {
        Some(t) => token_aad(company, t.id, version),
        None => member_aad(company, auth.user_id, version),
    }
}

/// Every encrypted record is bound to `table:id`, so ciphertexts cannot be swapped between rows.
pub fn seal_doc<T: Serialize>(dek: &[u8; 32], table: &str, id: Uuid, value: &T) -> Vec<u8> {
    let json = zeroize::Zeroizing::new(serde_json::to_vec(value).expect("documents serialise"));
    crypto::encrypt(dek, format!("{table}:{id}").as_bytes(), &json)
}

pub fn open_doc<T: DeserializeOwned>(dek: &[u8; 32], table: &str, id: Uuid, data: &[u8]) -> AppResult<T> {
    let plain = crypto::decrypt(dek, format!("{table}:{id}").as_bytes(), data)
        .map_err(|_| AppError::internal(format!("cannot decrypt {table}:{id} (wrong key or tampered data)")))?;
    serde_json::from_slice(&plain).map_err(|e| AppError::internal(format!("{table}:{id} has an invalid document: {e}")))
}

// ---------------------------------------------------------------------------
// Roles and the company context extractor
// ---------------------------------------------------------------------------

/// Ordered by privilege (declaration order): `Employee < Cashier < Viewer < Accountant < Admin < Owner`.
/// Below viewer a member sees no books: an employee only submits their own expense claims
/// (`employee_route`), a cashier only works the point of sale (`pos::cashier_route`, docs/POS.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Employee,
    Cashier,
    Viewer,
    Accountant,
    Admin,
    Owner,
}

impl Role {
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(json!(s)).ok()
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Employee => "employee",
            Role::Cashier => "cashier",
            Role::Viewer => "viewer",
            Role::Accountant => "accountant",
            Role::Admin => "admin",
            Role::Owner => "owner",
        }
    }
}

/// A member's view of one company, with the company key unwrapped for this request.
#[derive(Clone)]
pub struct CompanyCtx {
    pub id: Uuid,
    pub role: Role,
    pub key_version: i32,
    pub dek: Secret32,
    pub auth: Auth,
    /// An owner or admin switched AI on for this company (`ai::load` refuses otherwise).
    pub ai_enabled: bool,
    /// Areas an owner or admin lowered for this member (`access.rs`); empty for most members.
    pub limits: crate::access::Limits,
    /// Payroll postings are in this member's books (`access::split`).
    pub payroll_totals: bool,
    /// The "close the books" date when the request started: `begin` refuses once it has moved later, so no write
    /// that passed a period-lock check before the books were closed commits into them.
    pub books_closed_until: Option<time::Date>,
    /// How many VAT and Excise returns were marked filed when the request started (`companies.filed_seq`):
    /// `begin` refuses once it has grown, so no write that passed a period-lock check before a return was filed
    /// commits into its period.
    pub filed_seq: i64,
    /// An auditor (B161): an accountant who reads every area their role reaches and the audit log, and changes nothing.
    pub auditor: bool,
    /// The member whose schedule is making a document now, with their role, whoever has the company open (`maker`).
    pub(crate) behalf: Option<(Uuid, Role)>,
    pub(crate) turns: crate::db::Turns,
}

/// The company and key version a request works with, which `CompanyCtx` notes here (`auth::require_session`).
#[derive(Clone, Default)]
pub(crate) struct KeyInUse(Arc<OnceLock<(Uuid, i32)>>);

impl KeyInUse {
    /// Whether the company has another key by now.
    pub(crate) async fn replaced(&self, db: &PgPool) -> bool {
        let Some((company, version)) = self.0.get() else { return false };
        let now = sqlx::query_scalar::<_, i32>("SELECT key_version FROM companies WHERE id = $1").bind(company);
        now.fetch_optional(db).await.is_ok_and(|now| now.is_some_and(|now| now != *version))
    }
}

impl FromRequestParts<AppState> for CompanyCtx {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, Self::Rejection> {
        let auth = Auth::from_request_parts(parts, st).await?;
        let Path(params) =
            Path::<HashMap<String, String>>::from_request_parts(parts, st).await.map_err(|_| AppError::not_found())?;
        let id: Uuid = params.get("cid").and_then(|s| s.parse().ok()).ok_or_else(AppError::not_found)?;
        let ctx = Self::open(st, auth, id).await?;
        if let Some(key) = parts.extensions.get::<KeyInUse>() {
            let _ = key.0.set((ctx.id, ctx.key_version));
        }
        if ctx.auditor {
            // Read-only (B161): no write of any kind, and each read in the audit log.
            if !crate::access::reads_only(&parts.method, parts.uri.path()) {
                return Err(AppError::new(
                    StatusCode::FORBIDDEN,
                    "auditor_read_only",
                    "Auditors read; they change nothing",
                ));
            }
            // Each read, but not the app's own polling (badge counts, the bell, plugin widgets, the company's name),
            // which shows no records.
            let path = parts.uri.path();
            let tail = path.strip_prefix("/api/companies/").and_then(|r| r.split_once('/')).map_or("", |(_, t)| t);
            let polling = matches!(
                tail,
                "" | "logo" | "notifications" | "plugins/widgets" | "plugins/actions" | "plugins/providers"
            ) || tail.ends_with("/count");
            if !polling {
                ctx.audit(&st.db, "auditor.read", json!({ "path": path.chars().take(300).collect::<String>() })).await;
            }
        }
        // Below viewer every company route is closed except the role's own.
        let allowed = match ctx.role {
            Role::Employee => employee_route(&parts.method, parts.uri.path()),
            Role::Cashier => crate::pos::cashier_route(&parts.method, parts.uri.path()),
            _ => true,
        };
        if !allowed {
            return Err(AppError::forbidden());
        }
        if !crate::access::route_allowed(&ctx.limits, &parts.method, parts.uri.path()) {
            return Err(crate::access::restricted());
        }
        Ok(ctx)
    }
}

/// The only company routes an employee reaches: the company's name and logo, their own expense claims
/// (`claims.rs` shows each member only their own; reading receipts with cloud AI is not theirs), their own
/// time (`own_time`) and their HR profile (`people.rs` self-service: the record linked to their login, nobody else's).
/// Every other company route is refused here, whatever its handler checks, so a route added later is
/// closed to employees by default.
fn employee_route(method: &axum::http::Method, path: &str) -> bool {
    let tail = path.strip_prefix("/api/companies/").and_then(|r| r.split_once('/')).map_or("", |(_, t)| t);
    match tail {
        "" | "logo" => method == axum::http::Method::GET,
        "claims/extract" => false,
        t => {
            t == "claims"
                || t.starts_with("claims/")
                || own_time(method, t)
                || t == "people/me"
                || t.starts_with("people/me/")
        }
    }
}

/// Every member's own clock, leave and timesheet (attendance.rs answers only with the member's own employee
/// record), and the bell, which shows a member below viewer only their own clock-out reminder (crm.rs).
pub fn own_time(method: &axum::http::Method, tail: &str) -> bool {
    tail == "attendance/me"
        || tail.starts_with("attendance/me/")
        || (tail == "notifications" && method == axum::http::Method::GET)
}

impl CompanyCtx {
    /// `open` for everything but the routes of an employee's own claims and a cashier's till
    /// (consolidation, the practice view, MCP, messengers, plugins and assistants): neither reaches them.
    pub async fn load(st: &AppState, auth: Auth, id: Uuid) -> AppResult<Self> {
        let ctx = Self::open(st, auth, id).await?;
        if ctx.role < Role::Viewer {
            return Err(AppError::forbidden());
        }
        Ok(ctx)
    }

    /// Unwraps the company key for a member. An API token holds no member key: it opens only the
    /// companies whose key was sealed to it, and only while AI is on there (never below viewer).
    async fn open(st: &AppState, auth: Auth, id: Uuid) -> AppResult<Self> {
        let token = auth.token.as_ref().map(|t| t.id);
        let row = sqlx::query(
            "SELECT m.role, m.access::text AS access, c.key_version, c.ai_enabled, c.books_closed_until, c.filed_seq, \
                    m.auditor, m.valid_until IS NOT NULL AND m.valid_until <= now() AS expired, \
                    CASE WHEN $3::uuid IS NULL THEN m.wrapped_dek ELSE k.sealed_dek END AS wrapped \
             FROM memberships m JOIN companies c ON c.id = m.company_id \
             LEFT JOIN token_company_keys k ON k.company_id = c.id AND k.token_id = $3 \
             WHERE m.company_id = $1 AND m.user_id = $2",
        )
        .bind(id)
        .bind(auth.user_id)
        .bind(token)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?; // non-members cannot even learn that the company exists
        if row.get::<bool, _>("expired") {
            // Ended now rather than at the next housekeeping round (B161).
            crate::team::expire(&st.db, Some((id, auth.user_id))).await?;
            return Err(AppError::new(
                StatusCode::FORBIDDEN,
                "membership_expired",
                "Your access to this company has ended",
            ));
        }
        let (key_version, ai_enabled): (i32, bool) = (row.get("key_version"), row.get("ai_enabled"));
        let wrapped: Option<Vec<u8>> = row.get("wrapped");
        if token.is_some() && (wrapped.is_none() || !ai_enabled) {
            return Err(AppError::not_found()); // not shared with this token: it learns nothing more
        }
        let wrapped = wrapped.ok_or_else(|| {
            AppError::new(StatusCode::FORBIDDEN, "no_key_access", "Ask an owner or admin to restore your access")
        })?;
        let dek = crypto::open_sealed_key(&auth.secret, &session_aad(&auth, id, key_version), &wrapped)?;
        let role = Role::parse(row.get("role")).ok_or_else(|| AppError::internal("unknown role"))?;
        if role < Role::Viewer && token.is_some() {
            // Employees and cashiers get no API tokens, so no connector reaches them (nor a token granted
            // before the member was moved down to one of those roles).
            return Err(AppError::not_found());
        }
        let (mut limits, payroll_totals) = crate::access::split(role, crate::access::limits(role, row.get("access"))?);
        let auditor: bool = row.get("auditor");
        if auditor {
            // A view at most of every area, whatever is stored: no tool of the assistant, MCP or a plugin writes either.
            crate::access::read_only(&mut limits);
        }
        let (books_closed_until, filed_seq) = (row.get("books_closed_until"), row.get("filed_seq"));
        Ok(Self {
            id,
            role,
            key_version,
            dek,
            auth,
            ai_enabled,
            limits,
            payroll_totals,
            books_closed_until,
            filed_seq,
            auditor,
            behalf: None,
            turns: st.turns.clone(),
        })
    }

    /// Whose document this is and by which role the approval rules judge it: the session's member, but for what a
    /// schedule makes, which is its maker's. Rights and the audit trail stay the session's.
    pub(crate) fn maker(&self) -> (Uuid, Role) {
        self.behalf.unwrap_or((self.auth.user_id, self.role))
    }

    pub fn require(&self, min: Role) -> AppResult<()> {
        if self.role >= min { Ok(()) } else { Err(AppError::forbidden()) }
    }

    /// The audit trail, its export, the amendments and the integrity check: owners, admins and auditors (B161).
    pub fn require_audit_reader(&self) -> AppResult<()> {
        if self.auditor { Ok(()) } else { self.require(Role::Admin) }
    }

    /// This member's access allows reading `area` (`write`: changing it); the role's checks still apply.
    pub fn reaches(&self, area: crate::access::Area, write: bool) -> bool {
        crate::access::Scope::In(area, &[]).allows(&self.limits, write)
    }

    pub fn need(&self, area: crate::access::Area, write: bool) -> AppResult<()> {
        if self.reaches(area, write) { Ok(()) } else { Err(crate::access::restricted()) }
    }

    /// One committed version of the books, readable with the key unwrapped by this request. It takes no turn: ask the
    /// pool for nothing while it is open.
    pub(crate) async fn snapshot(&self, db: &PgPool) -> AppResult<Transaction<'static, Postgres>> {
        let mut tx = db.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *tx).await?;
        let version: i32 = sqlx::query_scalar("SELECT key_version FROM companies WHERE id = $1")
            .bind(self.id)
            .fetch_one(&mut *tx)
            .await?;
        if version != self.key_version {
            return Err(AppError::conflict("key_rotated", "The company key was rotated, please retry"));
        }
        Ok(tx)
    }

    /// Starts a write transaction pinned to the key version this request unwrapped.
    /// Key rotation and closing the books lock the same row `FOR UPDATE`, so writes never interleave with either.
    /// It waits for its turn first (`db::Turns`), so what runs inside it can take a second connection.
    pub async fn begin(&self, db: &PgPool) -> AppResult<Tx> {
        self.begin_locked(db, "FOR KEY SHARE").await
    }

    /// `begin` holding the company row `FOR UPDATE`, for closing the books, marking a VAT or Excise return filed and
    /// anything that may rotate the key (`team::rotate`): two requests upgrading `begin`'s shared lock would deadlock.
    /// Such work goes through the whole books, so it may take minutes between two statements.
    pub async fn begin_exclusive(&self, db: &PgPool) -> AppResult<Tx> {
        let mut tx = self.begin_locked(db, "FOR UPDATE").await?;
        crate::db::may_rest(&mut tx, "10min").await?;
        Ok(tx)
    }

    /// `begin_exclusive` holding `others`' company rows `FOR UPDATE` too (a VAT group's members when its return is
    /// filed), all taken in id order as every write locking several companies takes them (`vat_group::put`,
    /// account recovery): any other order deadlocks against them.
    pub async fn begin_exclusive_with(&self, db: &PgPool, others: &[Uuid]) -> AppResult<Tx> {
        let mut tx = self.turns.begin(db, Some(self.id)).await?;
        crate::db::may_rest(&mut tx, "10min").await?;
        let ids: Vec<Uuid> = others.iter().copied().chain([self.id]).collect();
        sqlx::query("SELECT id FROM companies WHERE id = ANY($1) ORDER BY id FOR UPDATE")
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?;
        self.check_locked(&mut tx, "FOR UPDATE").await?;
        Ok(tx)
    }

    async fn begin_locked(&self, db: &PgPool, lock: &'static str) -> AppResult<Tx> {
        let mut tx = self.turns.begin(db, Some(self.id)).await?;
        self.check_locked(&mut tx, lock).await?;
        Ok(tx)
    }

    /// Takes the company row with `lock` in `tx` and checks that the key, the filed periods and the closed books are
    /// still those this request read.
    async fn check_locked(&self, tx: &mut sqlx::PgConnection, lock: &'static str) -> AppResult<()> {
        let (version, filed, closed): (i32, i64, Option<time::Date>) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT key_version, filed_seq, books_closed_until FROM companies WHERE id = $1 {lock}"
        )))
        .bind(self.id)
        .fetch_one(&mut *tx)
        .await?;
        if version != self.key_version {
            return Err(AppError::conflict("key_rotated", "The company key was rotated, please retry"));
        }
        // The period-lock checks of this request ran before the books were closed or a return was filed
        // (`filings::ensure_unlocked_all`, `excise::ensure_open`); both take this row `FOR UPDATE`, so they wait for
        // every write that holds it and every write after them sees the new value here (FTA checklist 2.22).
        if closed > self.books_closed_until {
            return Err(AppError::conflict("conflict", "The books were closed meanwhile; reload and retry"));
        }
        if filed != self.filed_seq {
            return Err(AppError::conflict("period_locked", "A tax return was filed meanwhile; reload and retry"));
        }
        Ok(())
    }

    /// This context with the period-lock state as it is now: for writes a request makes after it filed a return or
    /// closed the books itself (archiving the period's files), which `begin` would otherwise refuse.
    pub async fn refreshed(&self, db: &PgPool) -> AppResult<Self> {
        let (filed, closed): (i64, Option<time::Date>) =
            sqlx::query_as("SELECT filed_seq, books_closed_until FROM companies WHERE id = $1")
                .bind(self.id)
                .fetch_one(db)
                .await?;
        Ok(Self { filed_seq: filed, books_closed_until: closed, ..self.clone() })
    }

    pub async fn audit(&self, db: &PgPool, action: &str, details: serde_json::Value) {
        // The entry waits for the company row while the key is rotated: with a turn, a few at a time.
        let _turn = self.turns.turn(Some(self.id)).await;
        audit(db, Some(self.id), Some(self.auth.user_id), action, self.via(details), &self.auth.ip).await;
    }

    /// [`audit`] in the action's own transaction (`crate::audit_tx`): for issuing, approving, posting, reversing
    /// and filing.
    pub async fn audit_tx(
        &self,
        tx: &mut sqlx::PgConnection,
        action: &str,
        details: serde_json::Value,
    ) -> AppResult<()> {
        crate::audit_tx(tx, Some(self.id), Some(self.auth.user_id), action, self.via(details), &self.auth.ip).await
    }

    /// Actions taken through an API token or AI connector name it in the audit trail.
    fn via(&self, mut details: serde_json::Value) -> serde_json::Value {
        if let (Some(t), Some(d)) = (&self.auth.token, details.as_object_mut()) {
            d.insert("via_token".into(), serde_json::Value::String(t.name.clone()));
        }
        details
    }

    pub async fn profile(&self, db: &PgPool) -> AppResult<CompanyProfile> {
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM companies WHERE id = $1").bind(self.id).fetch_one(db).await?;
        open_doc(&self.dek, "companies", self.id, &data)
    }
}

// ---------------------------------------------------------------------------
// Profile model and validation
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Address {
    pub street: String,
    pub building: Option<String>,
    pub additional: Option<String>,
    pub city: String,
    pub emirate: Option<String>,
    /// State or province outside the UAE (PINT AE requires a country subdivision for every address).
    pub region: Option<String>,
    pub po_box: Option<String>,
    pub postal_code: Option<String>,
    pub country: String,
}

impl Address {
    pub fn normalize(&mut self) {
        if self.country.is_empty() {
            self.country = "AE".into();
        }
        self.country = self.country.to_ascii_uppercase();
        self.emirate = self.emirate.take().map(|e| e.to_ascii_uppercase());
    }

    pub fn validate(&self, e: &mut Errors, p: &str) {
        e.text(&format!("{p}street"), &self.street, 1, 200);
        e.opt_text(&format!("{p}building"), &self.building, 100);
        e.opt_text(&format!("{p}additional"), &self.additional, 200);
        e.text(&format!("{p}city"), &self.city, 1, 100);
        e.opt_text(&format!("{p}po_box"), &self.po_box, 20);
        e.opt_text(&format!("{p}postal_code"), &self.postal_code, 20);
        if !v::is_country(&self.country) {
            e.add(format!("{p}country"), "invalid");
        }
        match (&self.emirate, self.country == "AE") {
            (None, true) => e.add(format!("{p}emirate"), "required"),
            (Some(em), true) if !v::EMIRATES.contains(&em.as_str()) => e.add(format!("{p}emirate"), "invalid"),
            _ => {}
        }
        if self.country != "AE" && self.region.is_none() {
            e.add(format!("{p}region"), "required");
        }
        e.opt_text(&format!("{p}region"), &self.region, 100);
    }

    /// PINT AE country subdivision: emirate code in the UAE, free-text region elsewhere.
    pub fn subdivision(&self) -> Option<&str> {
        if self.country == "AE" { self.emirate.as_deref() } else { self.region.as_deref() }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Bank {
    pub bank_name: Option<String>,
    pub account_name: Option<String>,
    pub iban: Option<String>,
    pub swift: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct CompanyProfile {
    pub legal_name: String,
    pub legal_name_ar: Option<String>,
    pub trade_name: Option<String>,
    pub legal_form: String,
    pub legal_id_type: String,
    pub legal_id: String,
    pub legal_id_authority: Option<String>,
    pub passport_country: Option<String>,
    pub licence_expiry: Option<String>,
    pub vat_registered: bool,
    /// First documented grounds for expecting mandatory VAT registration (ER Art. 7(5)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vat_expected_on: Option<String>,
    pub trn: Option<String>,
    pub tin: Option<String>,
    pub ct_trn: Option<String>,
    pub lei: Option<String>,
    pub duns: Option<String>,
    pub address: Address,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub website: Option<String>,
    pub invoice_prefix: String,
    pub credit_note_prefix: String,
    pub payment_terms_days: u32,
    pub bank: Option<Bank>,
    pub invoice_footer: Option<String>,
    pub brand_color: Option<String>,
    /// The tax agency (TAN) and tax agent (TAAN) that file for the company, when one does; they head the
    /// FTA Audit File (Requirements Document for Tax Accounting Software, Appendix 5, table 1).
    pub tax_agency_name: Option<String>,
    pub tan: Option<String>,
    pub tax_agent_name: Option<String>,
    pub taan: Option<String>,
    /// A member of a VAT Tax Group: `trn` is the group's, and the company's own TIN (its e-invoicing identifier) is the
    /// first 10 digits of its own Corporate Tax TRN (MoF Mandatory Fields v1.1 §2; Guidelines §13.2).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub vat_group: bool,
    /// The VAT designated zone its establishment is in (Decree-Law Art. 51; Cabinet Decision 59/2017 as amended), as
    /// the FTA's list names it; `None`: the mainland (docs/TAX-FILING.md "Designated zones").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub designated_zone: Option<String>,
    /// E-invoices give a line sold from several batches one line per batch, each with its batch number (BTAE-24, MoF
    /// e-invoicing guidelines §12.2(15)); otherwise only a line of a single batch carries one. Frozen with the seller.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub einvoice_batch_lines: bool,
    /// Print the total in words (English and Arabic) on invoices, credit and debit notes, quotes and orders (B086).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub amount_in_words: bool,
    /// Show AED amounts with the UAE Dirham sign (U+20C3) instead of "AED", in the app and on PDFs (B158). E-invoices
    /// keep the ISO code and receipt printers "AED".
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dirham_sign: bool,
}

impl Default for CompanyProfile {
    fn default() -> Self {
        Self {
            legal_name: String::new(),
            legal_name_ar: None,
            trade_name: None,
            legal_form: String::new(),
            legal_id_type: "TL".into(),
            legal_id: String::new(),
            legal_id_authority: None,
            passport_country: None,
            licence_expiry: None,
            vat_registered: false,
            vat_expected_on: None,
            trn: None,
            tin: None,
            ct_trn: None,
            lei: None,
            duns: None,
            address: Address::default(),
            phone: None,
            email: None,
            website: None,
            invoice_prefix: "INV-".into(),
            credit_note_prefix: "CN-".into(),
            payment_terms_days: 30,
            bank: None,
            invoice_footer: None,
            brand_color: None,
            tax_agency_name: None,
            tan: None,
            tax_agent_name: None,
            taan: None,
            vat_group: false,
            designated_zone: None,
            einvoice_batch_lines: false,
            amount_in_words: false,
            dirham_sign: false,
        }
    }
}

const LEGAL_FORMS: [&str; 10] = [
    "llc",
    "sole_establishment",
    "civil_company",
    "free_zone_company",
    "free_zone_establishment",
    "branch",
    "pjsc",
    "private_jsc",
    "partnership",
    "other",
];

/// Normalises an optional identifier: removes separators, upper-cases, drops empty values.
fn compact(s: &mut Option<String>) {
    *s = s.take().map(|x| v::compact_upper(&x)).filter(|x| !x.is_empty());
}

/// Shared rules for a party's legal registration (PINT AE BTAE-15/16, BTAE-11/12, BTAE-18/19).
pub fn validate_legal_id(
    e: &mut Errors,
    p: &str,
    id_type: &str,
    authority: &Option<String>,
    passport_country: &Option<String>,
) {
    if !v::LEGAL_ID_TYPES.contains(&id_type) {
        e.add(format!("{p}legal_id_type"), "invalid");
    }
    if id_type == "TL" && authority.is_none() {
        e.add(format!("{p}legal_id_authority"), "required");
    }
    e.opt_text(&format!("{p}legal_id_authority"), authority, 100);
    if id_type == "PAS" && !passport_country.as_deref().is_some_and(v::is_country) {
        e.add(format!("{p}passport_country"), "invalid");
    }
}

impl CompanyProfile {
    pub fn display_name(&self) -> &str {
        self.trade_name.as_deref().unwrap_or(&self.legal_name)
    }

    pub fn normalize(&mut self) {
        for id in [
            &mut self.trn,
            &mut self.tin,
            &mut self.ct_trn,
            &mut self.lei,
            &mut self.duns,
            &mut self.tan,
            &mut self.taan,
        ] {
            compact(id);
        }
        // The TIN is the first 10 digits of the Corporate Tax TRN; a VAT group member's VAT TRN is the group's.
        if self.tin.is_none() {
            let from = self.ct_trn.as_deref().or(self.trn.as_deref().filter(|_| !self.vat_group));
            self.tin = from.and_then(|t| t.get(..10)).map(str::to_string);
        }
        for name in [&mut self.tax_agency_name, &mut self.tax_agent_name, &mut self.designated_zone] {
            *name = name.take().map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        }
        self.legal_id_type = self.legal_id_type.to_ascii_uppercase();
        self.passport_country = self.passport_country.take().map(|c| c.to_ascii_uppercase());
        self.email = self.email.take().map(|e| e.to_lowercase());
        self.phone = self.phone.take().map(|p| p.replace([' ', '-', '(', ')'], ""));
        if let Some(bank) = &mut self.bank {
            compact(&mut bank.iban);
            compact(&mut bank.swift);
        }
        self.address.normalize();
    }

    pub fn validate(&self, e: &mut Errors, p: &str) {
        e.text(&format!("{p}legal_name"), &self.legal_name, 2, 200);
        e.opt_text(&format!("{p}legal_name_ar"), &self.legal_name_ar, 200);
        e.opt_text(&format!("{p}trade_name"), &self.trade_name, 200);
        if !LEGAL_FORMS.contains(&self.legal_form.as_str()) {
            e.add(format!("{p}legal_form"), if self.legal_form.is_empty() { "required" } else { "invalid" });
        }
        e.text(&format!("{p}legal_id"), &self.legal_id, 1, 50);
        validate_legal_id(e, p, &self.legal_id_type, &self.legal_id_authority, &self.passport_country);
        if let Some(d) = &self.licence_expiry {
            if v::parse_date(d).is_none() {
                e.add(format!("{p}licence_expiry"), "invalid_date");
            }
        }
        if let Some(date) = &self.vat_expected_on {
            match v::parse_date(date) {
                None => e.add(format!("{p}vat_expected_on"), "invalid_date"),
                Some(d) if d > crate::filings::today() => e.add(format!("{p}vat_expected_on"), "out_of_range"),
                _ => {}
            }
        }
        if self.vat_registered && self.trn.is_none() {
            e.add(format!("{p}trn"), "required");
        }
        e.opt(&format!("{p}trn"), &self.trn, v::is_trn, "invalid_trn");
        e.opt(&format!("{p}tin"), &self.tin, v::is_tin, "invalid_tin");
        // Its own, never the group's (`vat_group`).
        if self.vat_group && self.tin.is_none() {
            e.add(format!("{p}tin"), "required");
        }
        e.opt(
            &format!("{p}ct_trn"),
            &self.ct_trn,
            |s| s.len() == 15 && s.bytes().all(|b| b.is_ascii_digit()),
            "invalid",
        );
        e.opt(&format!("{p}lei"), &self.lei, v::is_lei, "invalid_lei");
        e.opt(&format!("{p}duns"), &self.duns, v::is_duns, "invalid_duns");
        self.address.validate(e, &format!("{p}address."));
        e.opt(&format!("{p}phone"), &self.phone, v::is_phone, "invalid_phone");
        e.opt(&format!("{p}email"), &self.email, v::is_email, "invalid_email");
        e.opt(&format!("{p}website"), &self.website, v::is_https_url, "invalid_url");
        let prefix_ok = |s: &str| {
            s.len() <= 10
                && s.chars().all(|c| c.is_ascii_alphanumeric() || "-/_".contains(c))
                && !crate::invoices::self_billing_series(s)
        };
        if !prefix_ok(&self.invoice_prefix) {
            e.add(format!("{p}invoice_prefix"), "invalid");
        }
        if !prefix_ok(&self.credit_note_prefix) {
            e.add(format!("{p}credit_note_prefix"), "invalid");
        }
        if self.payment_terms_days > 365 {
            e.add(format!("{p}payment_terms_days"), "out_of_range");
        }
        if let Some(bank) = &self.bank {
            e.opt_text(&format!("{p}bank.bank_name"), &bank.bank_name, 100);
            e.opt_text(&format!("{p}bank.account_name"), &bank.account_name, 100);
            e.opt(&format!("{p}bank.iban"), &bank.iban, v::is_iban, "invalid_iban");
            let swift_ok = |s: &str| (s.len() == 8 || s.len() == 11) && s.bytes().all(|b| b.is_ascii_alphanumeric());
            e.opt(&format!("{p}bank.swift"), &bank.swift, swift_ok, "invalid");
        }
        e.opt_text(&format!("{p}invoice_footer"), &self.invoice_footer, 1000);
        e.opt(&format!("{p}brand_color"), &self.brand_color, v::is_hex_color, "invalid");
        e.opt_text(&format!("{p}tax_agency_name"), &self.tax_agency_name, 100);
        e.opt_text(&format!("{p}tax_agent_name"), &self.tax_agent_name, 100);
        e.opt_text(&format!("{p}designated_zone"), &self.designated_zone, 100);
        // FTA approval numbers, String[20] in the FAF.
        let number = |s: &str| s.len() <= 20 && s.bytes().all(|b| b.is_ascii_alphanumeric());
        e.opt(&format!("{p}tan"), &self.tan, number, "invalid");
        e.opt(&format!("{p}taan"), &self.taan, number, "invalid");
        // A name goes with its approval number.
        if self.tax_agent_name.is_some() != self.taan.is_some() {
            e.add(format!("{p}{}", if self.taan.is_none() { "taan" } else { "tax_agent_name" }), "required");
        }
        if self.tax_agency_name.is_some() != self.tan.is_some() {
            e.add(format!("{p}{}", if self.tan.is_none() { "tan" } else { "tax_agency_name" }), "required");
        }
    }
}

#[derive(Serialize)]
pub struct CompanyOut {
    id: Uuid,
    role: Role,
    key_version: i32,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    profile: CompanyProfile,
    profile_version: String,
    /// What this member reaches in each area (`access.rs`), for the app's navigation.
    access: std::collections::BTreeMap<crate::access::Area, crate::access::Level>,
    /// This member clocks in as one of the company's employees (attendance.rs).
    #[serde(default)]
    clocks: bool,
    /// This member is an auditor (B161): the app shows the audit log and hides every write.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    auditor: bool,
    /// Payroll is left out of the books and reports this member sees (`payroll::hidden`): the app says so on them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    payroll_hidden: bool,
    /// Restored from a backup and not yet said to be the live company: nothing is sent or issued on its own
    /// (`registry::automate`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    automation_paused: bool,
}

// ---------------------------------------------------------------------------
// Logo handling
// ---------------------------------------------------------------------------

const LOGO_MAX: usize = 512 * 1024;

/// Sniffs the real image type from magic bytes; SVG and anything else is rejected.
pub(crate) fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub(crate) fn parse_logo(data_url: &str, e: &mut Errors) -> Option<Vec<u8>> {
    let b64 = data_url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .filter(|(mime, _)| ["image/png", "image/jpeg", "image/webp"].contains(mime))
        .map(|(_, data)| data);
    let bytes = b64.and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
    match bytes {
        Some(b) if b.len() > LOGO_MAX => e.add("logo", "image_too_large"),
        Some(b) if image_type(&b).is_some() => return Some(b),
        _ => e.add("logo", "invalid_image"),
    }
    None
}

// ---------------------------------------------------------------------------
// E-invoicing provider settings (stored encrypted; the API key is write-only)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct AspSettings {
    pub provider: String,
    pub endpoint_url: Option<String>,
    /// The secret: the bridge's bearer key, Flick's API key, A-Cube's password.
    pub api_key: Option<String>,
    /// Who the secret belongs to: A-Cube's login email, Flick's participant id (asp.rs).
    pub account: Option<String>,
    /// Hand every e-invoice to the provider as soon as it is issued (`einvoices::on_issue`).
    pub auto_submit: bool,
    /// Fetch the e-invoices the provider received for the company into Incoming e-invoices (`inbound::fetch`).
    pub fetch_inbound: bool,
}

impl Default for AspSettings {
    fn default() -> Self {
        Self {
            provider: "none".into(),
            endpoint_url: None,
            api_key: None,
            account: None,
            auto_submit: false,
            fetch_inbound: false,
        }
    }
}

impl std::fmt::Debug for AspSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AspSettings")
            .field("provider", &self.provider)
            .field("endpoint_url", &self.endpoint_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("account", &self.account)
            .field("auto_submit", &self.auto_submit)
            .field("fetch_inbound", &self.fetch_inbound)
            .finish()
    }
}

pub async fn load_asp(st: &AppState, ctx: &CompanyCtx) -> AppResult<AspSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT asp_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, "companies-asp", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
}

fn asp_out(s: &AspSettings) -> serde_json::Value {
    json!({ "provider": s.provider, "endpoint_url": s.endpoint_url, "account": s.account, "has_api_key": s.api_key.is_some(),
            "auto_submit": s.auto_submit, "fetch_inbound": s.fetch_inbound,
            "environment": (s.provider != "none").then(|| asp::environment(s)) })
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies", post(create))
        .route("/api/companies/{cid}", get(get_company).put(update))
        .route("/api/companies/{cid}/logo", get(get_logo).put(put_logo))
        .route("/api/companies/{cid}/einvoicing", get(get_asp).put(put_asp))
        .route("/api/companies/{cid}/einvoicing/test", post(test_asp))
        .route("/api/lookup/lei/{lei}", get(lookup_lei))
}

/// Companies visible in the switcher (for a token: only the ones shared with it). Names are
/// encrypted, so each one is decrypted with its key.
pub async fn list_for_user(st: &AppState, auth: &Auth) -> AppResult<Vec<serde_json::Value>> {
    let token = auth.token.as_ref().map(|t| t.id);
    let rows = sqlx::query(
        "SELECT c.id, c.key_version, c.data, c.logo_enc IS NOT NULL AS has_logo, c.ai_enabled, m.role, \
                CASE WHEN $2::uuid IS NULL THEN m.wrapped_dek ELSE k.sealed_dek END AS wrapped_dek \
         FROM memberships m JOIN companies c ON c.id = m.company_id \
         LEFT JOIN token_company_keys k ON k.company_id = c.id AND k.token_id = $2 \
         WHERE m.user_id = $1 AND ($2::uuid IS NULL OR (k.token_id IS NOT NULL AND c.ai_enabled \
                                                        AND m.role NOT IN ('employee', 'cashier'))) \
         ORDER BY c.created_at",
    )
    .bind(auth.user_id)
    .bind(token)
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let id: Uuid = r.get("id");
        let wrapped: Option<Vec<u8>> = r.get("wrapped_dek");
        let name = match &wrapped {
            Some(w) => {
                let dek = crypto::open_sealed_key(&auth.secret, &session_aad(auth, id, r.get("key_version")), w)?;
                open_doc::<CompanyProfile>(&dek, "companies", id, r.get::<Vec<u8>, _>("data").as_slice())?
                    .display_name()
                    .to_string()
            }
            None => String::new(),
        };
        out.push(json!({
            "id": id, "name": name, "role": r.get::<String, _>("role"),
            "has_logo": r.get::<bool, _>("has_logo"), "has_key": wrapped.is_some(),
            "ai_enabled": r.get::<bool, _>("ai_enabled"),
        }));
    }
    Ok(out)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateIn {
    profile: CompanyProfile,
    logo: Option<String>,
    /// "Corrections by adjusting entries only" from the start (docs/LEDGER.md): the web app's onboarding sends it on
    /// for a VAT-registered company unless the owner turns it off (B100).
    adjusting_entries_only: Option<bool>,
}

/// Creates a company and generates its keys: a random company key (DEK) sealed to the owner,
/// and a recovery key pair whose secret is shown once and never stored.
async fn create(State(st): State<AppState>, auth: Auth, Input(mut req): Input<CreateIn>) -> AppResult<Response> {
    st.guard.hit(&format!("company-create:{}", auth.user_id), 10, 3600).await?;
    crate::passkeys::require_verified_email(&st, auth.user_id).await?;
    req.profile.normalize();
    let mut e = Errors::default();
    req.profile.validate(&mut e, "profile.");
    let logo = req.logo.as_deref().and_then(|l| parse_logo(l, &mut e));
    e.finish()?;

    let id = Uuid::now_v7();
    let dek = crypto::random_key();
    let recovery_raw = crypto::random_key();
    let recovery_public = crypto::public_key(&crypto::recovery_secret(&recovery_raw));
    let data = seal_doc(&dek, "companies", id, &req.profile);
    let mut tx = crate::db::begin(&st.db).await?;
    let created_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO companies (id, recovery_public_key, recovery_wrapped_dek, data, logo_enc, adjusting_entries_only) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING created_at",
    )
    .bind(id)
    .bind(recovery_public.as_slice())
    .bind(crypto::seal(&recovery_public, &recovery_aad(id, 1), dek.as_ref())?)
    .bind(&data)
    .bind(logo.map(|l| crypto::encrypt(&dek, format!("companies-logo:{id}").as_bytes(), &l)))
    .bind(req.adjusting_entries_only.unwrap_or(false))
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO memberships (company_id, user_id, role, wrapped_dek) VALUES ($1, $2, 'owner', $3)")
        .bind(id)
        .bind(auth.user_id)
        .bind(crypto::seal(&auth.public_key, &member_aad(id, auth.user_id, 1), dek.as_ref())?)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit(&st.db, Some(id), Some(auth.user_id), "company.created", json!({}), &auth.ip).await;

    let access = crate::access::effective(Role::Owner, &Default::default());
    let company = CompanyOut {
        id,
        role: Role::Owner,
        key_version: 1,
        created_at,
        profile: req.profile,
        profile_version: profile_version(&data),
        access,
        clocks: false,
        auditor: false,
        payroll_hidden: false,
        automation_paused: false,
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({ "company": company, "recovery_key": crypto::format_recovery_key(&recovery_raw) })),
    )
        .into_response())
}

// The sealed profile changes on every save, restore or key rotation. Comparing
// the digest under the same row lock also protects a form left open in another tab.
fn profile_version(data: &[u8]) -> String {
    crypto::hex(&crypto::sha256(data))
}

async fn get_company(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<CompanyOut>> {
    let row = sqlx::query("SELECT data, created_at, automation_paused FROM companies WHERE id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    let data: &[u8] = row.get("data");
    let mut profile: CompanyProfile = open_doc(&ctx.dek, "companies", ctx.id, data)?;
    if ctx.role == Role::Employee {
        // Only the name an employee files claims with: no address, bank, licence or tax details.
        let CompanyProfile { legal_name, legal_name_ar, trade_name, .. } = profile;
        profile = CompanyProfile { legal_name, legal_name_ar, trade_name, ..Default::default() };
    }
    Ok(Json(CompanyOut {
        id: ctx.id,
        role: ctx.role,
        key_version: ctx.key_version,
        created_at: row.get("created_at"),
        profile,
        profile_version: profile_version(data),
        access: crate::access::effective(ctx.role, &ctx.limits),
        clocks: crate::attendance::linked(&st, &ctx).await?,
        auditor: ctx.auditor,
        payroll_hidden: crate::payroll::hidden(&st, &ctx).await?,
        automation_paused: row.get("automation_paused"),
    }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct UpdateIn {
    profile: CompanyProfile,
    profile_version: Option<String>,
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut req): Input<UpdateIn>,
) -> AppResult<Json<CompanyOut>> {
    ctx.require(Role::Admin)?;
    req.profile.normalize();
    let mut e = Errors::default();
    req.profile.validate(&mut e, "profile.");
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    let before: Vec<u8> = sqlx::query_scalar("SELECT data FROM companies WHERE id = $1 FOR NO KEY UPDATE")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    if req.profile_version.is_some_and(|expected| expected != profile_version(&before)) {
        return Err(AppError::conflict("profile_changed", "The company profile changed. Reload before saving."));
    }
    let before: CompanyProfile = open_doc(&ctx.dek, "companies", ctx.id, &before)?;
    if (before.vat_registered != req.profile.vat_registered
        || before.trn != req.profile.trn
        || before.tin != req.profile.tin
        || !req.profile.vat_group)
        && before.vat_group
        && crate::vat_group::load(&st, &ctx).await?.is_some()
    {
        return Err(AppError::field("profile.trn", "vat_group_history"));
    }
    // Data registered with the FTA changed: reported to it and to the provider (docs/E-INVOICING.md).
    crate::mandate::on_profile_saved(&mut tx, &ctx, &before, &req.profile).await?;
    crate::revisions::track(&mut tx, &ctx, "companies", ctx.id, &req.profile).await?;
    let data = seal_doc(&ctx.dek, "companies", ctx.id, &req.profile);
    let (created_at, automation_paused): (OffsetDateTime, bool) =
        sqlx::query_as("UPDATE companies SET data = $2 WHERE id = $1 RETURNING created_at, automation_paused")
            .bind(ctx.id)
            .bind(&data)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "company.updated", json!({})).await;
    let access = crate::access::effective(ctx.role, &ctx.limits);
    Ok(Json(CompanyOut {
        id: ctx.id,
        role: ctx.role,
        key_version: ctx.key_version,
        created_at,
        profile: req.profile,
        profile_version: profile_version(&data),
        access,
        clocks: crate::attendance::linked(&st, &ctx).await?,
        auditor: ctx.auditor,
        payroll_hidden: crate::payroll::hidden(&st, &ctx).await?,
        automation_paused,
    }))
}

async fn get_logo(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Response> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT logo_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    let enc = enc.ok_or_else(AppError::not_found)?;
    let bytes = crypto::decrypt(&ctx.dek, format!("companies-logo:{}", ctx.id).as_bytes(), &enc)?.to_vec();
    let mime = image_type(&bytes).ok_or_else(|| AppError::internal("stored logo has unknown type"))?;
    Ok(([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "private, no-store")], bytes).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LogoIn {
    logo: Option<String>,
}

async fn put_logo(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<LogoIn>) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let mut e = Errors::default();
    let logo = req.logo.as_deref().and_then(|l| parse_logo(l, &mut e));
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET logo_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(logo.map(|l| crypto::encrypt(&ctx.dek, format!("companies-logo:{}", ctx.id).as_bytes(), &l)))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "company.logo_updated", json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_asp(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(asp_out(&load_asp(&st, &ctx).await?)))
}

async fn put_asp(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<AspSettings>,
) -> AppResult<Json<serde_json::Value>> {
    ctx.require(Role::Admin)?;
    let mut current = load_asp(&st, &ctx).await?;
    let mut e = Errors::default();
    let p = req.provider.as_str();
    if !["none", "sandbox", "http", "acube", "flick"].contains(&p) {
        e.add("provider", "invalid");
    }
    let insecure = |u: &str| st.cfg.allow_insecure_asp && u.starts_with("http://");
    if ["http", "acube", "flick"].contains(&p) {
        match req.endpoint_url.as_deref() {
            None => e.add("endpoint_url", "required"),
            // A-Cube runs two fixed hosts (production, sandbox); anything else is a local test double.
            Some(u) if p == "acube" && !asp::ACUBE_HOSTS.contains(&u) && !insecure(u) => {
                e.add("endpoint_url", "invalid")
            }
            Some(u) if !(v::is_https_url(u) || insecure(u)) || !asp::plain_endpoint(u) => {
                e.add("endpoint_url", "invalid_url")
            }
            Some(u) if !st.cfg.url_allowed(u) || (p == "acube" && !st.cfg.url_allowed(asp::acube_login(u))) => {
                e.add("endpoint_url", "residency_blocked")
            }
            _ => {}
        }
    }
    // Whose the secret is: A-Cube signs in with an email, Flick acts for a participant (asp.rs).
    let account = req.account.as_deref().map(str::trim).filter(|a| !a.is_empty() && ["acube", "flick"].contains(&p));
    match (p, account) {
        ("acube" | "flick", None) => e.add("account", "required"),
        ("acube", Some(a)) if !v::is_email(a) => e.add("account", "invalid_email"),
        ("flick", Some(a)) if Uuid::parse_str(a).is_err() => e.add("account", "invalid"),
        _ => {}
    }
    e.opt_text("api_key", &req.api_key, 4096);
    // The write-only secret stays only with the provider, URL and account it was given for (like the SMTP
    // password with its host).
    let account = account.map(str::to_string);
    let same =
        req.provider == current.provider && req.endpoint_url == current.endpoint_url && account == current.account;
    let api_key = if req.api_key.is_some() || !same { req.api_key } else { current.api_key };
    if ["acube", "flick"].contains(&p) && api_key.is_none() {
        e.add("api_key", "required");
    }
    e.finish()?;
    current.api_key = api_key;
    current.account = account;
    // Sending on issue needs a provider to send to; fetching, one that receives (the sandbox receives nothing).
    current.auto_submit = req.auto_submit && p != "none";
    current.fetch_inbound = req.fetch_inbound && p != "none" && p != "sandbox";
    current.provider = req.provider;
    current.endpoint_url = req.endpoint_url;
    // Exclusive: this may rotate the key, and upgrading `begin`'s shared lock to `team::rotate`'s would deadlock.
    let mut tx = ctx.begin_exclusive(&st.db).await?;
    // Another provider, URL or account has a feed of its own: read from its start (stored documents are skipped).
    sqlx::query(
        "UPDATE companies SET asp_enc = $2, einvoice_inbound_cursor = CASE WHEN $3 THEN einvoice_inbound_cursor END, \
         einvoice_inbound_problem = CASE WHEN $3 AND $4 THEN einvoice_inbound_problem END WHERE id = $1",
    )
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "companies-asp", ctx.id, &current))
    .bind(same)
    .bind(current.fetch_inbound)
    .execute(&mut *tx)
    .await?;
    // The owner's grant for the provider's status webhooks serves this account only: another provider, URL or
    // account revokes it (and rotates the company key, the sealed copy gone).
    let revoked = !(same && ["flick", "acube"].contains(&current.provider.as_str()))
        && crate::plugins::jobs::sync_company_grant(&mut tx, &st, &ctx, crate::plugins::jobs::Grant::Einvoice, false)
            .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "einvoicing.settings_updated",
        json!({ "provider": current.provider, "auto_submit": current.auto_submit, "fetch_inbound": current.fetch_inbound }),
    )
    .await;
    if revoked {
        ctx.audit(&st.db, "einvoice.webhook_revoked", json!({ "reason": "provider_changed" })).await;
    }
    Ok(Json(asp_out(&current)))
}

/// Settings → E-invoicing "Test": the saved credentials, tried against the provider; nothing is sent.
async fn test_asp(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<serde_json::Value>> {
    ctx.require(Role::Admin)?;
    asp::check(&st, &load_asp(&st, &ctx).await?).await?;
    Ok(Json(json!({ "ok": true })))
}

/// Looks up an LEI in the public GLEIF register so the wizard can confirm the legal name.
async fn lookup_lei(
    State(st): State<AppState>,
    auth: Auth,
    Path(lei): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    st.guard.hit(&format!("lei:{}", auth.user_id), 30, 60).await?;
    let lei = v::compact_upper(&lei);
    if !v::is_lei(&lei) {
        return Err(AppError::field("lei", "invalid_lei"));
    }
    let res = st
        .outbound(reqwest::Method::GET, &format!("{}/api/v1/lei-records/{lei}", crate::config::GLEIF_API))?
        .header("Accept", "application/vnd.api+json")
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| {
            AppError::new(StatusCode::FAILED_DEPENDENCY, "lookup_failed", format!("GLEIF unreachable: {e}"))
        })?;
    if res.status() == reqwest::StatusCode::NOT_FOUND && !crate::web_page(&res) {
        return Err(AppError::not_found());
    }
    let body: serde_json::Value = res
        .error_for_status()
        .map_err(|e| AppError::new(StatusCode::FAILED_DEPENDENCY, "lookup_failed", e.to_string()))?
        .json()
        .await
        .map_err(|e| AppError::new(StatusCode::FAILED_DEPENDENCY, "lookup_failed", e.to_string()))?;
    let a = &body["data"]["attributes"];
    Ok(Json(json!({
        "lei": lei,
        "legal_name": a["entity"]["legalName"]["name"],
        "status": a["entity"]["status"],
        "country": a["entity"]["legalAddress"]["country"],
        "registration_status": a["registration"]["status"],
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_profile() -> CompanyProfile {
        CompanyProfile {
            legal_name: "Falcon Trading LLC".into(),
            legal_form: "llc".into(),
            legal_id: "1234567".into(),
            legal_id_authority: Some("Dubai DET".into()),
            vat_registered: true,
            trn: Some("100 1234 5670 0003".into()),
            lei: Some("5493001kjtiigc8y1r12".into()),
            address: Address {
                street: "Sheikh Zayed Rd".into(),
                city: "Dubai".into(),
                emirate: Some("dxb".into()),
                ..Default::default()
            },
            bank: Some(Bank { iban: Some("AE07 0331 2345 6789 0123 456".into()), ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn profile_normalises_and_validates() {
        let mut p = valid_profile();
        p.normalize();
        assert_eq!(p.trn.as_deref(), Some("100123456700003"));
        assert_eq!(p.tin.as_deref(), Some("1001234567"));
        assert_eq!(p.address.emirate.as_deref(), Some("DXB"));
        // A TRN with a non-ASCII character is refused by validation, not a panic in normalising.
        let mut q = valid_profile();
        (q.trn, q.tin) = (Some("123456789أ0".into()), None);
        q.normalize();
        assert_eq!(q.tin, None);
        let mut e = Errors::default();
        p.validate(&mut e, "profile.");
        assert!(e.0.is_empty(), "{:?}", e.0);
    }

    #[test]
    fn profile_reports_every_problem() {
        let mut p = valid_profile();
        p.trn = None;
        p.legal_id_authority = None;
        p.address.emirate = None;
        p.lei = Some("5493001KJTIIGC8Y1R13".into());
        p.normalize();
        let mut e = Errors::default();
        p.validate(&mut e, "profile.");
        let fields: Vec<_> = e.0.iter().map(|(f, c)| format!("{f}={c}")).collect();
        for want in [
            "profile.trn=required",
            "profile.legal_id_authority=required",
            "profile.address.emirate=required",
            "profile.lei=invalid_lei",
        ] {
            assert!(fields.contains(&want.to_string()), "missing {want} in {fields:?}");
        }
    }

    #[test]
    fn logo_sniffing() {
        let mut e = Errors::default();
        let png = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nrest");
        assert!(parse_logo(&format!("data:image/png;base64,{png}"), &mut e).is_some());
        let svg = base64::engine::general_purpose::STANDARD.encode(b"<svg onload=alert(1)>");
        assert!(parse_logo(&format!("data:image/png;base64,{svg}"), &mut e).is_none());
        assert!(parse_logo(&format!("data:image/svg+xml;base64,{svg}"), &mut e).is_none());
        assert_eq!(e.0.len(), 2);
    }
}
