//! Extension points shared by the feature modules, so each module plugs in through its own file:
//! - tools for the in-app agent and the MCP server (`Tool`, `call`);
//! - key-rotation coverage for encrypted columns (`Rotated`);
//! - ledger postings derived from module data (`module_postings`);
//! - automation that needs the company key (`automate`), run when a member opens the app or an API
//!   token calls it, because the server never holds a company key on its own;
//! - HTTP routes (`private_routes` behind the session middleware, `public_routes` without).
use axum::extract::State;
use axum::http::StatusCode;
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};

use crate::agent::ChatAction;
use crate::company::{CompanyCtx, Role};
use crate::error::AppResult;
use crate::ledger::{Basis, Posting};
use crate::validate::Errors;
use crate::{
    AppState, agent, attendance, bank, bankfeeds, budgets, claims, consolidation, contracts, corporate_tax, crm,
    excise, faf, inbound, integrations, inventory, items, ledger, migrate, packs, passkeys, payroll, projects,
    purchasing, reports, sales, smtp, voice,
};

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// What a tool can change. `Critical` actions (issue, send, delete, file, pay) need an explicit human
/// confirmation in the in-app chat and the `full` scope on API tokens.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Access {
    Read,
    Write,
    Critical,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::Write => "write",
            Access::Critical => "critical",
        }
    }
}

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub access: Access,
    /// Lowest company role allowed to use it (the member's own permissions always apply).
    pub min_role: Role,
    /// JSON Schema of the input object.
    pub schema: fn() -> Value,
}

/// JSON for the model plus, for changes, an action card for the user.
pub type ToolOutput = (Value, Option<ChatAction>);
/// `None`: the name is not one of this module's tools.
pub type ToolResult = Option<AppResult<ToolOutput>>;

const TOOLSETS: &[&[Tool]] = &[
    agent::TOOLS,
    ledger::TOOLS,
    items::TOOLS,
    inventory::TOOLS,
    sales::TOOLS,
    crate::orders::TOOLS,
    bank::TOOLS,
    payroll::TOOLS,
    attendance::TOOLS,
    inbound::TOOLS,
    budgets::TOOLS,
    projects::TOOLS,
    purchasing::TOOLS,
    crate::supplier_payments::TOOLS,
    claims::TOOLS,
    crm::TOOLS,
    contracts::TOOLS,
    crate::files::TOOLS,
    crate::fx::TOOLS,
    crate::people::TOOLS,
    crate::custom_fields::TOOLS,
    crate::cheques::TOOLS,
    crate::dimensions::TOOLS,
];

pub fn tools() -> impl Iterator<Item = &'static Tool> {
    TOOLSETS.iter().flat_map(|set| set.iter())
}

/// Tools this member may use, at most up to `max` access.
pub fn tools_for(ctx: &CompanyCtx, max: Access) -> Vec<&'static Tool> {
    tools().filter(|t| crate::access::tool_allowed(ctx, t) && t.access <= max).collect()
}

/// What one call can change: the tool's access, raised when the input itself has an external effect
/// that nobody confirms later (a recurring schedule that issues or emails invoices on its own).
pub fn effective_access(tool: &Tool, input: &Value) -> Access {
    let on = |k: &str| input[k].as_bool() == Some(true) || input[k].as_str() == Some("true");
    if tool.name == "create_recurring_invoice" && (on("auto_issue") || on("auto_send")) {
        return Access::Critical;
    }
    // Resuming may restart a schedule that issues or sends on its own.
    if tool.name == "pause_recurring" && (input["paused"] == false || input["paused"] == "false") {
        return Access::Critical;
    }
    // Closing a loan with the principal it leaves booked against interest is the user's call on the bank's figure.
    if tool.name == "reconcile_bank_transaction"
        && input["links"].as_array().is_some_and(|links| links.iter().any(|l| !l["book_gap"].is_null()))
    {
        return Access::Critical;
    }
    tool.access
}

pub fn find(name: &str) -> Option<&'static Tool> {
    tools().find(|t| t.name == name)
}

/// What a model sent a tool that writes, read by the tool's schema before anything is saved: a field the tool does not
/// take or a value it cannot read is an error the model can act on, so no tool answers "done" for something it left
/// out. Flags and whole numbers sent as text are read as what they are.
pub(crate) fn read_input(tool: &Tool, input: &mut Value) -> AppResult<()> {
    let mut e = Errors::default();
    if tool.access != Access::Read {
        read_value(&(tool.schema)(), input, "", &mut e);
    }
    e.finish()
}

fn read_value(schema: &Value, value: &mut Value, path: &str, e: &mut Errors) {
    let field = path.trim_end_matches('.');
    let text = value.as_str().map(str::trim).map(str::to_string);
    let read = match schema["type"].as_str() {
        _ if value.is_null() || text.as_deref() == Some("") => true,
        Some("object") => match (value.as_object_mut(), schema["properties"].as_object()) {
            (Some(map), Some(known)) => {
                for (key, v) in map.iter_mut() {
                    let at = format!("{path}{key}.");
                    match known.get(key) {
                        Some(s) => read_value(s, v, &at, e),
                        None if v.is_null() || schema["additionalProperties"] == true => {}
                        None => e.add(format!("{path}{key}"), "unknown_field"),
                    }
                }
                true
            }
            (map, _) => map.is_some(),
        },
        Some("array") => {
            if let Some(t) = text.filter(|_| schema["items"]["type"] == "string") {
                *value = t.split([',', ';', '\n']).map(str::trim).filter(|x| !x.is_empty()).collect();
            }
            let list = value.as_array_mut();
            let read = list.is_some();
            for (i, v) in list.into_iter().flatten().enumerate() {
                read_value(&schema["items"], v, &format!("{path}{i}."), e);
            }
            read
        }
        Some("boolean") => {
            if let Some(flag) = text.and_then(|t| t.to_ascii_lowercase().parse::<bool>().ok()) {
                *value = json!(flag);
            }
            value.is_boolean()
        }
        Some("integer") => {
            if let Some(n) = text.and_then(|t| t.parse::<u64>().ok()) {
                *value = json!(n);
            }
            value.is_u64() // counts and days: a negative one would be read as left out
        }
        Some("number") => value.is_number() || text.is_some_and(|t| t.parse::<rust_decimal::Decimal>().is_ok()),
        Some("string") => match schema["enum"].as_array() {
            Some(list) => {
                let typed = value.to_string();
                list.iter().any(|x| x.as_str() == text.as_deref() || x.as_str() == Some(typed.as_str()))
            }
            None => value.is_string() || value.is_number(),
        },
        _ => true,
    };
    if !read {
        e.add(field, "invalid");
    }
}

/// Runs a tool by name. Permission checks (role, area, access) are the caller's job: see `tools_for`.
/// Each module's future is boxed: inline, debug builds keep a stack slot for every one of them, and every
/// tool call (a messenger's included) would need that much stack.
pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> AppResult<ToolOutput> {
    call_with_creation(st, ctx, name, input, None).await
}

/// Only the plugin host supplies a creation digest. Tool input cannot choose another install's identity.
pub(crate) async fn call_with_creation(
    st: &AppState,
    ctx: &CompanyCtx,
    name: &str,
    input: &Value,
    creation: Option<&str>,
) -> AppResult<ToolOutput> {
    if let Some(r) = Box::pin(agent::call(st, ctx, name, input, creation)).await {
        return r;
    }
    if let Some(r) = Box::pin(ledger::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(items::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(inventory::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(sales::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(crate::orders::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(bank::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(payroll::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(attendance::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(crate::people::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(inbound::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(projects::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(purchasing::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(crate::supplier_payments::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(claims::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(budgets::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(crm::call(st, ctx, name, input, creation)).await {
        return r;
    }
    if let Some(r) = Box::pin(contracts::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(crate::files::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(crate::fx::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(crate::custom_fields::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = Box::pin(crate::cheques::call(st, ctx, name, input)).await {
        return r;
    }
    if let Some(r) = crate::dimensions::call(st, ctx, name, input).await {
        return r;
    }
    Ok((json!({ "error": "unknown tool" }), None))
}

// ---------------------------------------------------------------------------
// Key rotation
// ---------------------------------------------------------------------------

/// One encrypted column re-encrypted on key rotation. `select` returns `id` and `data` (alias the
/// column) for `$1` = company id; `update` takes `$1` = id, `$2` = new ciphertext. The AAD is
/// `"{aad}:{id}"`, as written by `seal_doc` / `seal_blob`.
pub struct Rotated {
    /// `table.column`, checked against the schema by a test.
    pub column: &'static str,
    pub aad: &'static str,
    pub select: &'static str,
    pub update: &'static str,
}

const CORE_ROTATED: &[Rotated] = &[
    Rotated {
        column: "customers.data",
        aad: "customers",
        select: "SELECT id, data FROM customers WHERE company_id = $1",
        update: "UPDATE customers SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "invoices.data",
        aad: "invoices",
        select: "SELECT id, data FROM invoices WHERE company_id = $1",
        update: "UPDATE invoices SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "expenses.data",
        aad: "expenses",
        select: "SELECT id, data FROM expenses WHERE company_id = $1",
        update: "UPDATE expenses SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "expenses.attachment_enc",
        aad: "expenses-file",
        select: "SELECT id, attachment_enc AS data FROM expenses WHERE company_id = $1 AND attachment_enc IS NOT NULL",
        update: "UPDATE expenses SET attachment_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "expense_files.file_enc",
        aad: "expense-files",
        select: "SELECT id, file_enc AS data FROM expense_files WHERE company_id = $1 AND file_enc IS NOT NULL",
        update: "UPDATE expense_files SET file_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "chats.data",
        aad: "chats",
        select: "SELECT id, data FROM chats WHERE company_id = $1",
        update: "UPDATE chats SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "documents.data",
        aad: "documents",
        select: "SELECT id, data FROM documents WHERE company_id = $1",
        update: "UPDATE documents SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "documents.file_enc",
        aad: "documents-file",
        select: "SELECT id, file_enc AS data FROM documents WHERE company_id = $1",
        update: "UPDATE documents SET file_enc = $2 WHERE id = $1",
    },
];

const ROTATED_SETS: &[&[Rotated]] = &[
    CORE_ROTATED,
    ledger::ROTATED,
    items::ROTATED,
    inventory::ROTATED,
    crate::assembly::ROTATED,
    excise::ROTATED,
    sales::ROTATED,
    crate::orders::ROTATED,
    crate::pricing::ROTATED,
    crate::forecast::ROTATED,
    bank::ROTATED,
    bankfeeds::ROTATED,
    payroll::ROTATED,
    payroll::bank::ROTATED,
    attendance::ROTATED,
    crate::people::ROTATED,
    crate::recruit::ROTATED,
    inbound::ROTATED,
    integrations::ROTATED,
    corporate_tax::ROTATED,
    crate::tax_group::ROTATED,
    crate::recovery::ROTATED,
    projects::ROTATED,
    purchasing::ROTATED,
    claims::ROTATED,
    budgets::ROTATED,
    reports::ROTATED,
    packs::ROTATED,
    smtp::ROTATED,
    migrate::ROTATED,
    crm::ROTATED,
    crate::crm_import::ROTATED,
    contracts::ROTATED,
    crate::calls::ROTATED,
    crate::outreach::ROTATED,
    crate::plugins::ROTATED,
    crate::revisions::ROTATED,
    crate::portal::ROTATED,
    crate::suppliers::ROTATED,
    crate::verification::ROTATED,
    crate::disclosures::ROTATED,
    crate::tax_account::ROTATED,
    crate::closing::ROTATED,
    crate::supplier_portal::ROTATED,
    crate::supplier_payments::ROTATED,
    crate::pos::ROTATED,
    crate::marketplaces::ROTATED,
    crate::fx::ROTATED,
    crate::facilities::ROTATED,
    crate::files::ROTATED,
    crate::custom_fields::ROTATED,
    crate::rules::ROTATED,
    crate::einvoices::ROTATED,
    crate::mandate::ROTATED,
    crate::cheques::ROTATED,
    crate::approvals::ROTATED,
    crate::bills_mailbox::ROTATED,
    crate::registers::ROTATED,
    crate::review::ROTATED,
    crate::aml::ROTATED,
    crate::sanctions::ROTATED,
    crate::uaepass::ROTATED,
    crate::direct_debits::ROTATED,
    crate::virtual_accounts::ROTATED,
];

pub fn rotated() -> impl Iterator<Item = &'static Rotated> {
    ROTATED_SETS.iter().flat_map(|set| set.iter())
}

/// Columns re-encrypted by dedicated code in `team::rotate` (company row, filings keyed by period).
pub const ROTATED_ELSEWHERE: &[&str] = &[
    "companies.ai_enc",
    "companies.asp_enc",
    "companies.data",
    "companies.filing_enc",
    "companies.logo_enc",
    "companies.payments_enc",
    "filings.data",
];

/// Every encrypted column key rotation covers, sorted (the schema guard test compares against it).
pub fn rotated_columns() -> Vec<String> {
    let mut all: Vec<String> =
        rotated().map(|r| r.column.to_string()).chain(ROTATED_ELSEWHERE.iter().map(|c| c.to_string())).collect();
    all.sort();
    all
}

// ---------------------------------------------------------------------------
// Ledger and automation
// ---------------------------------------------------------------------------

/// Postings contributed by modules other than the ledger core (stock, bank lines, payroll, POS cash over/short).
/// Postings derived from module data, each with the only basis it belongs to (`None`: both).
pub async fn module_postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Option<Basis>, Posting)>> {
    let mut all = items::postings(st, ctx).await?;
    all.extend(bank::postings(st, ctx).await?.into_iter().map(|p| (None, p)));
    all.extend(crate::facilities::postings(st, ctx).await?);
    all.extend(excise::postings(st, ctx).await?.into_iter().map(|p| (None, p)));
    all.extend(payroll::postings(st, ctx).await?);
    all.extend(claims::postings(st, ctx).await?);
    all.extend(crate::pos::postings(st, ctx).await?.into_iter().map(|p| (None, p)));
    // Voluntary disclosures: the tax difference and the penalty, on the day each was submitted (docs/TAX-FILING.md).
    all.extend(crate::disclosures::postings(st, ctx).await?.into_iter().map(|p| (None, p)));
    Ok(all)
}

/// Whether the company was restored from a backup and nobody said yet that it is the live one (`automation_resume`;
/// docs/BACKUP.md "Automatic work"): it may be a copy of a company still in use, so it issues, sends and asks its
/// providers nothing on its own. Whatever runs without a member asking for it checks this.
pub async fn paused(db: &sqlx::PgPool, company: uuid::Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT automation_paused FROM companies WHERE id = $1").bind(company).fetch_one(db).await?)
}

/// Due work that needs the company key: recurring invoices, reminders, bank rules, plugin jobs,
/// customer portals, automation rules, management packs.
pub async fn automate(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    excise::index_declarations(&mut *st.db.acquire().await?, ctx).await?;
    crate::sanctions::catch_up(st, ctx, std::time::Duration::from_secs(5)).await?;
    crate::tax_account::seal_existing(st, ctx).await?;
    contracts::renew(st, ctx).await?;
    if paused(&st.db, ctx.id).await? {
        crate::direct_debits::index_forms(st, ctx).await?;
        return Ok(json!({ "skipped": "restored" }));
    }
    // First: nobody is reminded of an invoice a match or a credit note cut off in the middle left open.
    let credit_notes = crate::invoices::settle_interrupted(st, ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let projects = projects::release_credited(&mut tx, ctx, None).await?;
    tx.commit().await?;
    let orders = purchasing::free_orders(st, ctx).await?;
    let repaired = json!({ "bank": bank::repair(st, ctx).await?, "credit_notes": credit_notes, "projects": projects,
                           "purchase_orders": orders });
    Ok(json!({
        "repaired": repaired,
        // Payments recorded while the exchange rates did not answer get theirs before anything reads the books.
        "fx_filled": crate::fx::fill_missing(st, ctx).await?,
        "sales": sales::automate(st, ctx).await?,
        // E-invoices queued while the provider did not answer, and those it has not finished with (after "sales",
        // whose recurring invoices are handed over as they are issued).
        "einvoices": crate::einvoices::automate(st, ctx).await?,
        // E-invoices the provider received for the company, when Settings → E-invoicing asks for them.
        "einvoices_in": crate::inbound::automate(st, ctx).await?,
        // Bills emailed to the company's mailbox for bills: into the document inbox and the incoming e-invoices.
        "bills_mailbox": crate::bills_mailbox::automate(st, ctx).await?,
        // Direct debits the bank paid are recorded on their invoices before the feed brings their lines (statuses
        // only: nothing is sent from here).
        "direct_debits": crate::direct_debits::automate(st, ctx).await?,
        // Settlement imports cut off in the middle, before the bank's lines meet their payouts.
        "marketplaces": crate::marketplaces::automate(st, ctx).await?,
        // Feeds first, so rules and matching below also see the lines that just arrived.
        "bank_feeds": bankfeeds::automate(st, ctx).await?,
        // The bank's statuses of supplier payments sent through it (statuses only: nothing is sent from here).
        "bank_payments": crate::supplier_payments::automate(st, ctx).await?,
        // Payroll files the bank has not finished with: asked about, never sent (docs/PAYROLL.md "Through the bank").
        "payroll_bank": payroll::bank::automate(st, ctx).await?,
        // Stripe's balance transactions: the statement of its clearing account (docs/BANK.md "Payment providers").
        "stripe_balance": crate::payments::sync_balance(st, ctx, false).await.unwrap_or_else(|e| {
            tracing::warn!("stripe balance not read: {e:?}");
            json!({ "error": "stripe" })
        }),
        "bank": bank::automate(st, ctx).await?,
        // Due plugin jobs run with each plugin's own background grant, not this member's key.
        "plugins": crate::plugins::jobs::run_due(st, Some(ctx.id)).await?,
        // Uploads and signatures that arrived through file links, and reminders of requested documents.
        "files": crate::files::automate(st, ctx).await?,
        // Customer portals show the books as the steps above left them (payments synced, invoices issued).
        "portal": crate::portal::automate(st, ctx).await?,
        // Suppliers' answers and invoices, then their pages as the steps above left the books.
        "supplier_portal": crate::supplier_portal::automate(st, ctx).await?,
        "supplier_check_reminders": crate::verification::remind(st, ctx).await?,
        // Automation rules act on the records as the steps above left them (invoices issued, payments synced).
        "rules": crate::rules::automate(st, ctx).await?,
        // VAT registration thresholds and the Exempt Person application: one email each (docs/TAX-FILING.md).
        "tax": crate::filings::automate(st, ctx).await?,
        // The e-invoicing provider and go-live dates of the company's phase: 90, 30 and 7 days before (docs/E-INVOICING.md).
        "einvoicing_reminders": crate::mandate::automate(st, ctx).await?,
        // A filed return or closed books whose files the tax archive lacks (docs/FILES.md "Tax archive").
        "tax_archive": crate::return_file::automate(st, ctx).await?,
        // Last: a pack reports on the books as the steps above left them.
        "packs": packs::automate(st, ctx).await?,
    }))
}

async fn automation_run(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    if ctx.role < Role::Accountant {
        return Ok(Json(json!({ "skipped": "role" })));
    }
    // It issues, emails and matches across areas: a member with restricted access never triggers it. Payroll,
    // attendance and HR are not among them, so an admin with only those closed still does (`access::split`).
    use crate::access::Area;
    if ctx.limits.keys().any(|a| !matches!(a, Area::Payroll | Area::Attendance | Area::People)) {
        return Ok(Json(json!({ "skipped": "access" })));
    }
    // Messenger links of a replaced MESSENGER_KEY were revoked at start-up; the key rotates here, once.
    if crate::messengers::rotate_if_requested(&st, &ctx).await? {
        return Ok(Json(json!({ "rotated": true }))); // this request's key is old now: automation runs next time
    }
    Ok(Json(automate(&st, &ctx).await?))
}

/// This restored company is the live one: its automatic work starts again.
async fn automation_resume(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    // `automation/…` is open to every member (`access::route_scope`), so the area is checked here.
    ctx.need(crate::access::Area::Settings, true)?;
    let resumed = sqlx::query("UPDATE companies SET automation_paused = false WHERE id = $1 AND automation_paused")
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if resumed.rows_affected() > 0 {
        ctx.audit(&st.db, "automation.resumed", json!({})).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn private_routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/automation/run", post(automation_run))
        .route("/api/companies/{cid}/automation/resume", post(automation_resume))
        .merge(ledger::routes())
        .merge(items::routes())
        .merge(inventory::routes())
        .merge(sales::routes())
        .merge(crate::orders::routes())
        .merge(crate::retention::routes())
        .merge(crate::pricing::routes())
        .merge(crate::forecast::routes())
        .merge(crate::subscriptions::routes())
        .merge(bank::routes())
        .merge(crate::facilities::routes())
        .merge(bankfeeds::routes())
        .merge(crate::direct_debits::routes())
        .merge(crate::virtual_accounts::routes())
        .merge(payroll::routes())
        .merge(attendance::routes())
        .merge(crate::people::routes())
        .merge(crate::recruit::routes())
        .merge(faf::routes())
        .merge(excise::routes())
        .merge(inbound::routes())
        .merge(passkeys::routes())
        .merge(integrations::routes())
        .merge(voice::routes())
        .merge(corporate_tax::routes())
        .merge(projects::routes())
        .merge(purchasing::routes())
        .merge(claims::routes())
        .merge(budgets::routes())
        .merge(crate::dimensions::routes())
        .merge(reports::routes())
        .merge(packs::routes())
        .merge(consolidation::routes())
        .merge(crate::tax_group::routes())
        .merge(crate::messengers::routes())
        .merge(crate::outreach::routes())
        .merge(smtp::routes())
        .merge(crate::webhooks::routes())
        .merge(crate::practice::routes())
        .merge(crate::registers::routes())
        .merge(crate::review::routes())
        .merge(crate::aml::routes())
        .merge(crate::sanctions::routes())
        .merge(crate::uaepass::routes())
        .merge(migrate::routes())
        .merge(crm::routes())
        .merge(crate::crm_import::routes())
        .merge(contracts::routes())
        .merge(crate::calls::routes())
        .merge(crate::plugins::routes())
        .merge(crate::revisions::routes())
        .merge(crate::portal::routes())
        .merge(crate::suppliers::routes())
        .merge(crate::verification::routes())
        .merge(crate::supplier_portal::routes())
        .merge(crate::supplier_payments::routes())
        .merge(crate::pos::routes())
        .merge(crate::marketplaces::routes())
        .merge(crate::fx::routes())
        .merge(crate::files::routes())
        .merge(crate::custom_fields::routes())
        .merge(crate::rules::routes())
        .merge(crate::einvoices::routes())
        .merge(crate::mandate::routes())
        .merge(crate::statements::routes())
        .merge(crate::opening::routes())
        .merge(crate::cheques::routes())
        .merge(crate::vouchers::routes())
        .merge(crate::approvals::routes())
        .merge(sales::schedule_routes())
        .merge(crate::bills_mailbox::routes())
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .merge(sales::public_routes())
        .merge(crate::portal::public_routes())
        .merge(crate::supplier_portal::public_routes())
        .merge(inbound::public_routes())
        .merge(passkeys::public_routes())
        .merge(integrations::public_routes())
        .merge(crate::messengers::public_routes())
        .merge(crate::calls::public_routes())
        .merge(crate::plugins::public_routes())
        .merge(crate::payments::public_routes())
        .merge(crate::einvoices::public_routes())
        .merge(crate::recruit::public_routes())
        .merge(crate::files::links::public_routes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_that_act_alone_are_critical() {
        let tool = find("create_recurring_invoice").unwrap();
        assert_eq!(tool.access, Access::Write);
        assert_eq!(effective_access(tool, &json!({ "name": "Retainer" })), Access::Write);
        assert_eq!(effective_access(tool, &json!({ "auto_issue": true })), Access::Critical);
        assert_eq!(effective_access(tool, &json!({ "auto_send": "true" })), Access::Critical);
    }

    /// The card is what a person confirms: a tool that can be critical, always or by its input, has one of its own.
    #[test]
    fn every_critical_tool_has_a_confirmation_card() {
        let raised = json!({ "auto_issue": true, "auto_send": true, "paused": false, "links": [{ "book_gap": "1" }] });
        let critical: Vec<&str> =
            tools().filter(|t| effective_access(t, &raised) == Access::Critical).map(|t| t.name).collect();
        assert!(critical.len() > 14 && critical.contains(&"pause_recurring"), "{critical:?}");
        for name in critical {
            assert!(agent::Card::of(name).is_some(), "{name}: add its card to agent::Card");
        }
    }

    /// A field a tool does not take, or a value it cannot read, is refused by name; flags, whole numbers and lists sent
    /// as text are read.
    #[test]
    fn what_a_tool_does_not_take_is_refused() {
        let read = |name: &str, mut input: Value| read_input(find(name).unwrap(), &mut input).map(|()| input);
        let refused = |name: &str, input: Value| match read(name, input) {
            Err(crate::error::AppError::Validation(f)) => f,
            other => panic!("{other:?}"),
        };
        let bad = |path: &str, code: &'static str| vec![(path.to_string(), code)];
        let draft = |changes: Value| json!({ "invoice": "x", "changes": changes });
        assert_eq!(
            refused("update_invoice_draft", draft(json!({ "due": "2027-01-30" }))),
            bad("changes.due", "unknown_field")
        );
        assert_eq!(
            refused("update_expense", json!({ "expense_id": "x", "changes": { "paid": true, "category": "rent" } })),
            bad("changes.paid", "unknown_field")
        );
        assert_eq!(
            refused("create_quote", json!({ "customer_id": "x", "lines": [{ "unit_price": "1", "price": "2" }] })),
            bad("lines.0.price", "unknown_field")
        );
        assert_eq!(refused("create_recurring_invoice", json!({ "auto_issue": "sure" })), bad("auto_issue", "invalid"));
        assert_eq!(refused("create_recurring_invoice", json!({ "max_runs": "six" })), bad("max_runs", "invalid"));
        assert_eq!(refused("create_invoice_draft", json!({ "kind": "self-billed" })), bad("kind", "invalid"));
        assert_eq!(
            read(
                "create_recurring_invoice",
                json!({ "auto_issue": "true", "max_runs": "6", "name": null, "extra": null })
            )
            .unwrap(),
            json!({ "auto_issue": true, "max_runs": 6, "name": null, "extra": null })
        );
        assert_eq!(
            read("send_quote_email", json!({ "quote": "QUO-1", "to": "a@x.ae; b@x.ae" })).unwrap()["to"],
            json!(["a@x.ae", "b@x.ae"])
        );
        assert_eq!(read("record_payment", json!({ "invoice": "I", "method": 30 })).unwrap()["method"], 30);
        // A draft's line comes back with everything `get_invoice` showed of it: the tool itself compares the rest.
        assert!(read("update_invoice_draft", draft(json!({ "lines": [{ "order_line": { "index": 1 } }] }))).is_ok());
    }

    #[test]
    fn a_loan_gap_booked_against_interest_is_critical() {
        let tool = find("reconcile_bank_transaction").unwrap();
        assert_eq!(tool.access, Access::Write);
        let link = |extra: Value| {
            let mut l = json!({ "kind": "facility", "id": "x", "part": "instalment", "payoff": true });
            l.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            json!({ "transaction_id": "t", "links": [{ "kind": "invoice", "id": "y" }, l] })
        };
        assert_eq!(effective_access(tool, &link(json!({}))), Access::Write);
        for gap in [json!("40000.00"), json!(40000), json!(false), json!("")] {
            assert_eq!(effective_access(tool, &link(json!({ "book_gap": gap }))), Access::Critical, "{gap}");
        }
    }
}
