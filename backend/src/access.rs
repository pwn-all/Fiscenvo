//! Access per function (FTA checklist 2.12; docs/SECURITY-MODEL.md "Access per area").
//!
//! Every company route, agent/MCP tool and plugin operation belongs to one functional area, and may also
//! show records of other areas. An owner or admin can lower one member's access to an area below what
//! their role reaches: to view only, or to none. The one grant above a role is payroll totals in the books
//! for an accountant or a viewer (`split`); nothing else is granted, so access cannot give anyone power
//! over members, security or owners. Owners are never restricted, and only an owner restricts an admin.
//! The role's own checks (`ctx.require`) still apply on top of this.
//!
//! Enforcement is in one place for HTTP (`route_scope`, checked by the `CompanyCtx` extractor before any
//! handler runs) and one for tools (`tool_allowed`). Reads need view, every other method needs full.
//! Restrictions are read from the membership on each request, so a change applies to the next one.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::company::{CompanyCtx, Role};
use crate::error::{AppError, AppResult};
use crate::registry::{Access, Tool};
use crate::validate::{Errors, Input};

/// The app's functional areas, in navigation order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Area {
    Sales,
    Purchases,
    Inventory,
    Pos,
    Crm,
    Projects,
    /// The company's document store (files.rs); folders can narrow it further.
    Files,
    Bank,
    Accounting,
    Tax,
    /// AML cases for a DPMS or a real-estate broker (docs/COMPLIANCE.md "AML"). Off until the company opts in.
    Aml,
    /// HR: employee profiles, documents, recruitment (docs/PEOPLE.md); the pay is `Payroll`.
    People,
    Payroll,
    /// Time and attendance: schedules, everyone's clocking, leave and timesheets (docs/ATTENDANCE.md). Each
    /// member's own clock is outside the areas (`attendance/me`).
    Attendance,
    Reports,
    Settings,
    Team,
}

impl Area {
    pub const ALL: [Area; 17] = [
        Area::Sales,
        Area::Purchases,
        Area::Inventory,
        Area::Pos,
        Area::Crm,
        Area::Projects,
        Area::Files,
        Area::Bank,
        Area::Accounting,
        Area::Tax,
        Area::Aml,
        Area::People,
        Area::Payroll,
        Area::Attendance,
        Area::Reports,
        Area::Settings,
        Area::Team,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    None,
    /// Payroll only, granted to an accountant or a viewer: the payroll postings in their books, no payroll pages.
    Totals,
    View,
    Full,
}

/// Areas lowered for one member below their role (`memberships.access`); an area not listed keeps the role's.
pub type Limits = BTreeMap<Area, Level>;

/// What a role itself reaches in an area: the most a member keeps (an owner or admin restricts from here).
pub fn role_level(role: Role, area: Area) -> Level {
    match (role, area) {
        (Role::Owner | Role::Admin, _) => Level::Full,
        (Role::Cashier, Area::Pos) => Level::Full,
        // Personal data of employees and applicants, like pay, is for owners and admins only; everyone's
        // attendance holds sick leave and lateness.
        (Role::Cashier | Role::Employee, _) | (_, Area::Payroll | Area::People | Area::Attendance) => Level::None,
        (Role::Viewer, _) | (Role::Accountant, Area::Team) => Level::View,
        (Role::Accountant, _) => Level::Full,
    }
}

/// A member's stored access (restrictions, and the payroll grant: `split`). Only viewers, accountants and
/// admins can have any: an owner has everything, a cashier or an employee has one function only.
pub fn limits(role: Role, stored: &str) -> AppResult<Limits> {
    if !(Role::Viewer..=Role::Admin).contains(&role) {
        return Ok(Limits::new());
    }
    // An unreadable value refuses the request rather than opening every area.
    serde_json::from_str(stored).map_err(|_| AppError::internal("invalid member access"))
}

/// A member's restrictions, and whether payroll postings (monthly totals, never per employee) are in their
/// books: an owner's or an admin's always (they approve returns, whose figures must be complete, even with
/// payroll pages closed), an accountant's or a viewer's only when an owner or admin granted them
/// (`payroll: totals`, the one level stored above a role).
pub fn split(role: Role, mut limits: Limits) -> (Limits, bool) {
    let totals = match role {
        Role::Owner | Role::Admin => true,
        Role::Accountant | Role::Viewer => limits.remove(&Area::Payroll) == Some(Level::Totals),
        Role::Cashier | Role::Employee => false,
    };
    (limits, totals)
}

/// What the member reaches in every area: the role's own access, lowered by the restrictions.
pub fn effective(role: Role, limits: &Limits) -> BTreeMap<Area, Level> {
    Area::ALL.iter().map(|a| (*a, role_level(role, *a).min(level(limits, *a)))).collect()
}

fn level(limits: &Limits, area: Area) -> Level {
    limits.get(&area).copied().unwrap_or(Level::Full)
}

pub fn restricted() -> AppError {
    AppError::new(StatusCode::FORBIDDEN, "area_restricted", "Your access to this part of the company is restricted")
}

/// What a route or tool needs beyond the role: nothing (`Shell`), or its area (full to change, view to read)
/// plus a view of the other areas whose records it shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scope {
    Shell,
    In(Area, &'static [Area]),
    /// A member's own records of this area: a view is enough to write them (their own time).
    Own(Area),
}

impl Scope {
    pub fn allows(self, limits: &Limits, write: bool) -> bool {
        match self {
            Scope::Shell => true,
            Scope::Own(area) => level(limits, area) >= Level::View,
            Scope::In(area, also) => {
                level(limits, area) >= if write { Level::Full } else { Level::View }
                    && also.iter().all(|a| level(limits, *a) >= Level::View)
            }
        }
    }

    /// The same, and the member's role reaches every area involved at all (`role_level`): an accountant sees
    /// no payroll, People or attendance whatever their restrictions say. What a role may change is the
    /// caller's own check (`min_role`, `ctx.require`): a viewer logs their own time.
    pub fn allows_member(self, role: Role, limits: &Limits, write: bool) -> bool {
        let reached = match self {
            Scope::Shell => true,
            Scope::Own(area) => role_level(role, area) >= Level::View,
            Scope::In(area, also) => std::iter::once(&area).chain(also).all(|a| role_level(role, *a) >= Level::View),
        };
        reached && self.allows(limits, write)
    }
}

/// Whether a member with these restrictions may make this request. A route this table does not know is
/// refused to a restricted member (a test checks that every company route in the source is listed).
pub fn route_allowed(limits: &Limits, method: &Method, path: &str) -> bool {
    let tail = path.strip_prefix("/api/companies/").and_then(|r| r.split_once('/')).map_or("", |(_, t)| t);
    let write = !reads_only(method, path);
    limits.is_empty() || route_scope(write, tail).is_some_and(|s| s.allows(limits, write))
}

/// Whether a company request only reads: a GET or HEAD, or a POST that reads (`read_post`).
pub fn reads_only(method: &Method, path: &str) -> bool {
    let tail = path.strip_prefix("/api/companies/").and_then(|r| r.split_once('/')).map_or("", |(_, t)| t);
    matches!(*method, Method::GET | Method::HEAD) || read_post(tail)
}

/// POSTs that only read: a view of the route's areas is enough. The prefix `custom-reports` is not one of
/// them (saving a report is a write), nor the justification's AI draft (it calls the AI provider). Checking a return
/// file stores nothing.
fn read_post(tail: &str) -> bool {
    matches!(
        tail,
        "custom-reports/preview" | "justification" | "justification/pdf" | "justification/zip" | "filings/check-file"
    )
}

/// An auditor's access (B161): a view at most of every area, whatever is stored for them.
pub fn read_only(limits: &mut Limits) {
    for a in Area::ALL {
        let l = level(limits, a).min(Level::View);
        limits.insert(a, l);
    }
}

/// The scope of a company route; `tail` is the path after `/api/companies/{cid}/`.
pub fn route_scope(write: bool, tail: &str) -> Option<Scope> {
    use Area::*;
    let seg: Vec<&str> = tail.split('/').collect();
    let one = |a: Area| Some(Scope::In(a, &[]));
    match seg.as_slice() {
        // The app shell: the company's name and logo, the AI settings the assistant reads, the members'
        // names for pickers (managing them is the team area), the chat (its tools are checked one by one),
        // voice, and automation (which skips restricted members).
        [""] | ["logo"] | ["members"] | ["ai", ..] if !write => Some(Scope::Shell),
        ["chats" | "voice" | "automation", ..] => Some(Scope::Shell),
        // Public exchange rates, which forms of every area pre-fill (docs/FX-RATES.md); choosing the provider
        // is the settings area.
        ["fx"] => Some(Scope::Shell),
        // A member's own clock, leave and timesheet (attendance.rs finds their employee record; others' never).
        ["attendance", "me", ..] => Some(Scope::Shell),
        // Mixed records, filtered by area in their handlers (crm.rs `notifications`, rules.rs notices, trash.rs).
        ["notifications", ..] | ["trash", ..] => Some(Scope::Shell),
        // Custom fields: the forms of every area read the definitions; defining them is the settings area,
        // values set on one record need that record's area (docs/CUSTOMIZATION.md).
        ["custom-fields"] if !write => Some(Scope::Shell),
        ["custom-fields", "values", object, ..] => {
            crate::custom_fields::object_of(object).map_or(one(Settings), |o| Some(Scope::In(o.area, o.also)))
        }
        // Tracking dimensions (B115): every area's forms read them; defining them is the settings area.
        ["dimensions"] if !write => Some(Scope::Shell),
        ["dimensions", ..] => one(Settings),
        // Automation rules: each rule is checked against its saver's access when saved and when it runs.
        ["custom-fields", ..] | ["automation-rules", ..] => one(Settings),
        // A plugin's buttons and widgets on any page run with this member's access (`tool_allowed` and the
        // runtime's own reads); installing and configuring plugins is the settings area.
        ["plugins", "actions" | "widgets" | "providers"] if !write => Some(Scope::Shell),
        ["plugins", _, "actions", _] => Some(Scope::Shell),
        // An unknown kind needs every area (the handler answers 404 to it anyway).
        ["history", kind, ..] => Some(kind_area(kind).map_or(Scope::In(Settings, &Area::ALL), |a| Scope::In(a, &[]))),
        [
            "" | "logo" | "einvoicing" | "ai" | "smtp" | "tokens" | "webhooks" | "hooks" | "plugins" | "messengers",
            ..,
        ] => one(Settings),
        ["payment-settings" | "setup" | "fx-settings", ..] => one(Settings),
        // A VAT group member's grant for the representative's return (`vat_group::put_grant`): the owner's setting.
        ["vat-group", "grant"] => one(Settings),
        // Whole-company copies: every area must be visible.
        ["export" | "import" | "migrate" | "archive" | "backup" | "opening-items", ..] => {
            Some(Scope::In(Settings, &Area::ALL))
        }
        ["custom-reports" | "report-packs", ..] => Some(Scope::In(Reports, &Area::ALL)),
        ["dashboard"] => Some(Scope::In(Reports, &[Sales, Purchases])),
        ["faf", ..] => Some(Scope::In(Tax, &[Sales, Purchases, Accounting])),
        // The integrity check walks the audit log and the posting chain; it shows identifiers, never records (B159).
        ["members" | "invitations" | "audit" | "rotate-key" | "recovery-key" | "integrity", ..] => one(Team),
        ["customers", _, "timeline"] => Some(Scope::In(Crm, &[Sales])),
        // A customer's virtual account is opened at the company's bank and its statement shows the bank's lines.
        ["customers", _, "virtual-account", ..] => Some(Scope::In(Sales, &[Bank])),
        ["items", _, "movements", ..] => Some(Scope::In(Inventory, &[Sales])),
        // A project shows its invoices, expenses and the profit figures made of them; billing it can add
        // its expenses to the invoice.
        ["projects", _, "invoice"] => Some(Scope::In(Sales, &[Projects, Purchases])),
        ["projects", ..] => Some(Scope::In(Projects, &[Sales, Purchases])),
        ["claims", _, "payroll"] => Some(Scope::In(Payroll, &[Purchases])),
        // A file becomes an expense through the document inbox (files.rs also needs purchases in full); folders
        // and links narrow the files area further in their handlers.
        ["files", _, "expense"] => Some(Scope::In(Files, &[Purchases])),
        ["files", ..] => one(Files),
        // `einvoices/submit` hands several invoices over at once (a self-billed one also needs purchases: invoices.rs).
        [
            "invoices" | "einvoices" | "quotes" | "recurring" | "customers" | "items" | "shares" | "sales"
            | "marketplaces" | "statements" | "price-lists",
            ..,
        ] => one(Sales),
        // Stripe's balance becomes lines of its clearing account and its fees purchases (docs/BANK.md).
        ["payments", "balance-sync"] => Some(Scope::In(Bank, &[Sales, Purchases])),
        ["payments", ..] => one(Sales),
        // Delivering an order makes a delivery note (stock leaves): as the delivery note routes.
        ["sales-orders", _, "deliver"] => Some(Scope::In(Sales, &[Inventory])),
        ["sales-orders", ..] => one(Sales),
        // A delivery note moves stock at a location: it shows the inventory area's locations.
        ["delivery-notes", ..] => Some(Scope::In(Sales, &[Inventory])),
        // Approval requests of every kind: the queue lists only the kinds whose area the member sees, each decision
        // is a route of its record's area (`invoices/…/approve`, `ledger/journals/…/approve`); the rules are a setting.
        ["approvals", "settings"] => one(Settings),
        ["approvals"] => Some(Scope::Shell),
        ["expenses" | "expense-approvals" | "documents" | "inbound" | "inbox" | "purchase-orders" | "claims", ..] => {
            one(Purchases)
        }
        // Supplier profiles and portals; payment batches pay bills from a bank account (docs/SUPPLIERS.md).
        ["suppliers", ..] => one(Purchases),
        // Recurring bills (B090); recurring journals are `ledger/recurring-journals`.
        ["recurring-bills", ..] => one(Purchases),
        ["payment-batches", ..] => Some(Scope::In(Purchases, &[Bank])),
        // Direct debits collect invoices through a bank connection (docs/DIRECT-DEBITS.md).
        ["direct-debits", ..] => Some(Scope::In(Sales, &[Bank])),
        // Landed costs list purchases and move their cost into stock (docs/ITEMS.md "Landed costs").
        ["stock", "landed-costs", ..] => Some(Scope::In(Inventory, &[Purchases])),
        ["stock", ..] => one(Inventory),
        ["pos", ..] => one(Pos),
        // AI calls and outreach tell the customer their open invoices and send payment links for them: the sales area's
        // records, as on the customer's timeline (creating a link also needs full sales access: calls.rs, outreach.rs).
        ["outreach" | "calls", ..] => Some(Scope::In(Crm, &[Sales])),
        ["crm" | "contracts" | "do-not-call", ..] => one(Crm),
        // Own time: a view of projects is enough to write it. Another member's time still needs accountant
        // (`projects::check_owner`). Creating a project stays a full write of projects.
        ["time-entries" | "timer" | "timesheet", ..] => Some(Scope::Own(Projects)),
        // A reconciliation statement lists the ledger entries on the account's code, of whatever document (B078).
        ["bank", "accounts", _, "reconciliation" | "reconciliations"] | ["bank", "reconciliations", ..] => {
            Some(Scope::In(Bank, &[Accounting]))
        }
        ["bank" | "bank-feeds", ..] => one(Bank),
        // The cheque register (docs/BANK.md "Cheques"): received cheques settle invoices, issued ones bills, each
        // checked in its handlers against the area of its documents.
        ["cheques", ..] => one(Bank),
        ["justification", ..] => Some(Scope::In(Bank, &[Sales, Crm])),
        // Ageing lists the customers' and suppliers' documents one by one (docs/STATEMENTS.md).
        ["ledger", "reports", "aged-receivables"] => Some(Scope::In(Accounting, &[Sales])),
        ["ledger", "reports", "aged-payables"] => Some(Scope::In(Accounting, &[Purchases])),
        ["ledger" | "budgets", ..] => one(Accounting),
        // Retention held on progress invoices (B151, retention.rs): the sales documents one by one.
        ["reports", "retention"] => one(Sales),
        // Subscriptions' recurring revenue (B154, subscriptions.rs), from the recurring invoices.
        ["reports", "mrr"] => one(Sales),
        // Purchases and how they were paid (cash_purchases.rs).
        ["reports", "cash-purchases"] => Some(Scope::In(Tax, &[Purchases])),
        // The VAT registers list invoices and purchases one by one (docs/TAX-FILING.md "Registers").
        ["reports", "vat-registers", ..] => Some(Scope::In(Tax, &[Sales, Purchases])),
        // The FTA account's payments may name a bank line (it checks the line in the bank's own records).
        ["tax-account", ..] => Some(Scope::In(Tax, &[Bank])),
        // A refund application's support lists the period's purchases one by one (tax_account.rs).
        ["filings", "vat", _, "refund-documents"] => Some(Scope::In(Tax, &[Purchases])),
        // A Designated Zone distributor's evidence lists its sales and imports one by one (docs/CORPORATE-TAX.md).
        ["filings", "ct", _, "qfzp-evidence"] => Some(Scope::In(Tax, &[Sales, Purchases])),
        ["filings" | "tax-settings" | "ct-profile" | "excise" | "filing-provider" | "reports" | "disclosures", ..] => {
            one(Tax)
        }
        // The period-close checklist counts records of every area to close the books (docs/LEDGER.md).
        ["close", ..] => Some(Scope::In(Accounting, &[Sales, Purchases, Bank])),
        // What the running configuration shows of the FTA's requirements (docs/fta/checklist.md).
        ["certification"] => one(Settings),
        // Paying through the bank and the ministry's answers use the company's bank connection (docs/PAYROLL.md).
        ["payroll", "bank", ..] | ["payroll", "runs", _, "bank", ..] => Some(Scope::In(Payroll, &[Bank])),
        // A run's attendance suggestions show the hours it pays for: payroll's.
        ["payroll" | "employees", ..] => one(Payroll),
        ["attendance", ..] => one(Attendance),
        // Self-service: the employee record linked to the member's own login, nobody else's (people.rs).
        ["people", "me", ..] => Some(Scope::Shell),
        // Certificates print the wage, Emiratisation counts nationals by theirs: payroll's, about people of People.
        ["people", _, "certificates", ..] | ["people", "emiratisation"] => Some(Scope::In(Payroll, &[People])),
        ["people" | "recruitment", ..] => one(People),
        // Beneficial-owner and shareholder registers (Cabinet Decision 109/2023). The handler also requires admin.
        ["registers", ..] => one(Settings),
        // The queue lists every area the member reaches; one item needs that record's area.
        ["review"] | ["review", "count"] => Some(Scope::Shell),
        ["review", kind, ..] => Some(kind_area(kind).map_or(Scope::In(Settings, &Area::ALL), |a| Scope::In(a, &[]))),
        ["aml", ..] => one(Aml),
        ["screening" | "uaepass", ..] => one(Settings),
        _ => None,
    }
}

/// The area of a record kind in the trash (`customer`) or in the amendment history (`customers`).
pub fn kind_area(kind: &str) -> Option<Area> {
    Some(match kind {
        "customer" | "customers" | "invoice" | "invoices" | "items" | "recurring" | "sales_orders" => Area::Sales,
        "expense" | "expenses" | "document" | "suppliers" | "supplier_checks" | "purchase_orders"
        | "recurring_bills" => Area::Purchases,
        "purchasing_settings" | "payment_batch_settings" => Area::Purchases,
        "deal" | "note" | "task" | "contract" => Area::Crm,
        "file" | "folder" => Area::Files,
        "journal" | "journals" => Area::Accounting,
        "bank_transactions" | "bank_transaction" | "bank_rules" | "bank_facilities" => Area::Bank,
        "fixed_assets" | "ledger_settings" | "recurring_journals" => Area::Accounting,
        "ct_profiles" | "tax_settings" | "supplier_check_settings" => Area::Tax,
        "employees" | "payroll_run" | "payroll_runs" => Area::Payroll,
        "companies" => Area::Settings,
        _ => return None,
    })
}

/// The scope of an agent/MCP tool: listed by name where a module's tools span areas, else its module's area.
pub fn tool_scope(name: &str) -> Option<Scope> {
    use Area::*;
    let one = |a: Area| Some(Scope::In(a, &[]));
    match name {
        // trash.rs checks the area of each record.
        "list_trash" | "restore_from_trash" => Some(Scope::Shell),
        // Public exchange rates (as `GET fx`).
        "get_exchange_rate" => Some(Scope::Shell),
        // Definitions are read by every area; setting values checks the record's area (custom_fields.rs).
        "get_custom_fields" | "set_custom_fields" => Some(Scope::Shell),
        "list_dimensions" => Some(Scope::Shell),
        "get_dashboard" => Some(Scope::In(Reports, &[Sales, Purchases])),
        "list_customer_timeline" => Some(Scope::In(Crm, &[Sales])),
        "prepare_payment_justification" => Some(Scope::In(Bank, &[Sales, Crm])),
        // Own time, same as the routes: a view of projects is enough.
        "log_time" | "start_timer" | "stop_timer" => Some(Scope::Own(Projects)),
        "invoice_project" => Some(Scope::In(Sales, &[Projects, Purchases])),
        "list_projects" | "get_project" | "create_project" => Some(Scope::In(Projects, &[Sales, Purchases])),
        "list_expenses" | "create_expense" | "update_expense" | "delete_expense" => one(Purchases),
        "list_bills_to_pay" => one(Purchases),
        "list_payment_batches" | "create_payment_batch" => Some(Scope::In(Purchases, &[Bank])),
        // The cheque register; each cheque also needs the area of its documents (cheques.rs).
        "list_cheques" | "record_cheque" => one(Bank),
        "get_vat_return" | "get_tax_deadlines" | "request_tax_review" | "approve_tax_return" => one(Tax),
        "get_stock" | "record_stock_receipt" | "adjust_stock" => one(Inventory),
        // Delivery notes show stock locations (as their routes).
        "deliver_sales_order" | "list_deliveries_to_invoice" => Some(Scope::In(Sales, &[Inventory])),
        _ => {
            let modules: &[(&[Tool], Area)] = &[
                (crate::agent::TOOLS, Sales),
                (crate::items::TOOLS, Sales),
                (crate::sales::TOOLS, Sales),
                (crate::orders::TOOLS, Sales),
                (crate::inbound::TOOLS, Purchases),
                (crate::purchasing::TOOLS, Purchases),
                (crate::claims::TOOLS, Purchases),
                (crate::inventory::TOOLS, Inventory),
                (crate::crm::TOOLS, Crm),
                (crate::contracts::TOOLS, Crm),
                (crate::projects::TOOLS, Projects),
                (crate::files::TOOLS, Files),
                (crate::bank::TOOLS, Bank),
                (crate::ledger::TOOLS, Accounting),
                (crate::budgets::TOOLS, Accounting),
                (crate::payroll::TOOLS, Payroll),
                (crate::attendance::TOOLS, Attendance),
                (crate::people::TOOLS, People),
            ];
            modules.iter().find(|(set, _)| set.iter().any(|t| t.name == name)).and_then(|(_, a)| one(*a))
        }
    }
}

/// Whether this member may use a tool: their role, and their access to the tool's areas (view to read, full
/// for anything else) as their role reaches them and their restrictions leave them. The in-app agent, MCP and
/// plugins all ask this, so a tool never shows an area's records to a member the area's pages are closed to.
pub fn tool_allowed(ctx: &CompanyCtx, tool: &Tool) -> bool {
    ctx.role >= tool.min_role
        && tool_scope(tool.name).is_some_and(|s| s.allows_member(ctx.role, &ctx.limits, tool.access != Access::Read))
}

// ---------------------------------------------------------------------------
// Editing a member's access (owners and admins, browser sessions only: `members` is session-only)
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/companies/{cid}/members/{uid}/access", get(read).put(update))
}

/// A member's restrictions after a role change: those still below the new role stay (as `update` stores them), the
/// payroll totals grant only below admin. An owner, a cashier or an employee keeps none.
pub fn revalidate(role: Role, old: Limits) -> Limits {
    if !(Role::Viewer..=Role::Admin).contains(&role) {
        return Limits::new();
    }
    old.into_iter()
        .filter(|(a, l)| match (a, l) {
            (Area::Payroll, Level::Totals) => role < Role::Admin,
            (_, Level::Totals) => false,
            _ => *l < role_level(role, *a),
        })
        .collect()
}

/// Owners restrict admins and everyone below; admins restrict accountants and viewers. Nobody restricts an
/// owner or themselves, and cashiers and employees have one function only.
fn editable(actor: Role, target: Role) -> bool {
    (Role::Viewer..=Role::Admin).contains(&target) && crate::team::can_manage(actor, target)
}

fn out(actor: Role, uid: Uuid, role: Role, limits: &Limits) -> Value {
    let defaults: BTreeMap<Area, Level> = Area::ALL.iter().map(|a| (*a, role_level(role, *a))).collect();
    json!({ "user_id": uid, "role": role, "editable": editable(actor, role), "defaults": defaults, "access": limits })
}

async fn member(tx: &mut sqlx::PgConnection, company: Uuid, uid: Uuid) -> AppResult<(Role, Limits)> {
    let (role, stored): (String, String) =
        sqlx::query_as("SELECT role, access::text FROM memberships WHERE company_id = $1 AND user_id = $2 FOR UPDATE")
            .bind(company)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(AppError::not_found)?;
    let role = Role::parse(&role).ok_or_else(|| AppError::internal("unknown role"))?;
    Ok((role, limits(role, &stored)?))
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, uid)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut tx = crate::db::begin(&st.db).await?;
    let (role, limits) = member(&mut tx, ctx.id, uid).await?;
    Ok(Json(out(ctx.role, uid, role, &limits)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AccessIn {
    /// Area → `none` or `view` (or `totals` for an accountant's or a viewer's payroll); `full` and `default`
    /// (the role's own access) and absent areas store nothing.
    access: BTreeMap<String, String>,
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, uid)): Path<(Uuid, Uuid)>,
    Input(req): Input<AccessIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut tx = crate::db::begin(&st.db).await?;
    let (role, _) = member(&mut tx, ctx.id, uid).await?;
    if !editable(ctx.role, role) {
        return Err(AppError::forbidden());
    }
    let mut e = Errors::default();
    let mut limits = Limits::new();
    for (key, value) in &req.access {
        let area: Option<Area> = serde_json::from_value(json!(key)).ok();
        let lowered = match value.as_str() {
            "none" => Some(Level::None),
            "view" => Some(Level::View),
            "totals" => Some(Level::Totals),
            "full" | "default" => None,
            _ => {
                e.add(format!("access.{key}"), "invalid");
                continue;
            }
        };
        match (area, lowered) {
            (None, _) => e.add(format!("access.{key}"), "invalid"),
            // The one grant: admins already see payroll, and other areas have no totals level.
            (Some(Area::Payroll), Some(Level::Totals)) if role < Role::Admin => {
                limits.insert(Area::Payroll, Level::Totals);
            }
            (Some(_), Some(Level::Totals)) => e.add(format!("access.{key}"), "invalid"),
            // Only what is below the role is a restriction; nothing else is granted above it.
            (Some(a), Some(l)) if l < role_level(role, a) => {
                limits.insert(a, l);
            }
            _ => {}
        }
    }
    e.finish()?;
    sqlx::query("UPDATE memberships SET access = $3::jsonb WHERE company_id = $1 AND user_id = $2")
        .bind(ctx.id)
        .bind(uid)
        .bind(json!(limits).to_string())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "member.access_changed", json!({ "user_id": uid, "role": role, "access": limits })).await;
    Ok(Json(out(ctx.role, uid, role, &limits)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits_of(pairs: &[(Area, Level)]) -> Limits {
        pairs.iter().copied().collect()
    }

    #[test]
    fn a_role_change_keeps_the_restrictions_that_still_lower_the_role() {
        let old = limits_of(&[(Area::Payroll, Level::Totals), (Area::Bank, Level::View), (Area::Sales, Level::None)]);
        // An accountant made admin: still no sales and only a view of the bank; admins see payroll anyway.
        let admin = revalidate(Role::Admin, old.clone());
        assert_eq!(admin, limits_of(&[(Area::Bank, Level::View), (Area::Sales, Level::None)]));
        // Made a viewer: the bank view is the role's own level, so it is no longer a restriction.
        let viewer = revalidate(Role::Viewer, old.clone());
        assert_eq!(viewer, limits_of(&[(Area::Payroll, Level::Totals), (Area::Sales, Level::None)]));
        assert!(revalidate(Role::Owner, old.clone()).is_empty(), "an owner has everything");
        assert!(revalidate(Role::Cashier, old).is_empty());
    }

    #[test]
    fn reads_need_view_writes_need_full_and_shown_areas_a_view() {
        let l = limits_of(&[(Area::Bank, Level::View), (Area::Payroll, Level::None)]);
        let path = |t: &str| format!("/api/companies/0190a1b2-0000-7000-8000-000000000001/{t}");
        assert!(route_allowed(&l, &Method::GET, &path("bank/accounts")));
        assert!(!route_allowed(&l, &Method::POST, &path("bank/accounts")));
        assert!(!route_allowed(&l, &Method::GET, &path("payroll/runs")));
        assert!(!route_allowed(&l, &Method::GET, &path("employees")));
        assert!(route_allowed(&l, &Method::POST, &path("invoices")));
        assert!(route_allowed(&l, &Method::GET, &path("")), "the app shell stays open");
        // A whole-company export shows payroll too; the justification shows the bank (view is enough there).
        assert!(!route_allowed(&l, &Method::POST, &path("export")));
        assert!(route_allowed(&l, &Method::POST, &path("justification")), "a view of the bank is enough to read it");
        let view_projects = limits_of(&[(Area::Projects, Level::View)]);
        assert!(route_allowed(&view_projects, &Method::POST, &path("time-entries")), "own time needs a view");
        assert!(!route_allowed(&view_projects, &Method::POST, &path("projects")), "creating a project is a write");
        assert!(route_allowed(&l, &Method::GET, &path("dashboard")));
        assert!(!route_allowed(&l, &Method::GET, &path("no-such-route")), "unknown routes are closed");
        assert!(route_allowed(&Limits::new(), &Method::GET, &path("no-such-route")), "…unless unrestricted");
        assert!(route_allowed(&l, &Method::GET, &path("history/invoices/x")));
        let no_sales = limits_of(&[(Area::Sales, Level::None)]);
        assert!(!route_allowed(&no_sales, &Method::GET, &path("history/invoices/x")));
        assert!(!route_allowed(&no_sales, &Method::GET, &path("dashboard")));
        assert!(!route_allowed(&no_sales, &Method::GET, &path("customers/x/timeline")));
        assert!(!route_allowed(&no_sales, &Method::GET, &path("projects/x")), "a project shows its invoices");
        assert!(route_allowed(&no_sales, &Method::GET, &path("timesheet")), "time tracking shows none");
        assert_eq!(tool_scope("get_project"), Some(Scope::In(Area::Projects, &[Area::Sales, Area::Purchases])));
        let no_team = limits_of(&[(Area::Team, Level::None), (Area::Settings, Level::None)]);
        assert!(route_allowed(&no_team, &Method::GET, &path("members")), "names for pickers");
        assert!(!route_allowed(&no_team, &Method::GET, &path("members/x/access")));
        assert!(!route_allowed(&no_team, &Method::GET, &path("audit")));
        assert!(route_allowed(&no_team, &Method::POST, &path("plugins/x/actions/send")), "tools decide");
        assert!(!route_allowed(&no_team, &Method::PUT, &path("plugins/x/settings")));
        assert!(route_allowed(&no_team, &Method::GET, &path("fx")), "public exchange rates, for every area's forms");
        assert!(!route_allowed(&no_team, &Method::GET, &path("fx-settings")), "the provider is a setting");
        assert!(!route_allowed(&no_team, &Method::POST, &path("fx-settings/test")));
        let no_time = limits_of(&[(Area::Attendance, Level::None)]);
        assert!(route_allowed(&no_time, &Method::POST, &path("attendance/me/punch")), "one's own clock");
        assert!(!route_allowed(&no_time, &Method::GET, &path("attendance/team")));
        assert!(!route_allowed(&no_time, &Method::GET, &path("attendance/report")));
        assert!(route_allowed(&no_time, &Method::POST, &path("payroll/runs/x/attendance")), "payroll's");
        // HR and pay are separate areas; an employee's own record is not HR's area.
        let hr_only = limits_of(&[(Area::Payroll, Level::None)]);
        assert!(
            route_allowed(&hr_only, &Method::PUT, &path("people/x"))
                && !route_allowed(&hr_only, &Method::GET, &path("employees"))
        );
        let no_people = limits_of(&[(Area::People, Level::None)]);
        assert!(!route_allowed(&no_people, &Method::GET, &path("people")));
        assert!(!route_allowed(&no_people, &Method::GET, &path("recruitment/applicants")));
        assert!(route_allowed(&no_people, &Method::GET, &path("people/me")), "self-service");
        assert!(route_allowed(&no_people, &Method::GET, &path("payroll/runs")));
        assert_eq!(tool_scope("list_expiring_documents"), Some(Scope::In(Area::People, &[])));
        let view_files = limits_of(&[(Area::Files, Level::View), (Area::Purchases, Level::View)]);
        assert!(route_allowed(&view_files, &Method::GET, &path("files/x/content")));
        assert!(!route_allowed(&view_files, &Method::POST, &path("files")), "uploading needs full");
        assert!(!route_allowed(&limits_of(&[(Area::Purchases, Level::None)]), &Method::POST, &path("files/x/expense")));
        assert!(route_allowed(&limits_of(&[(Area::Files, Level::None)]), &Method::GET, &path("notifications")));
        // Landed costs show purchases and move their cost into stock.
        let no_purchases = limits_of(&[(Area::Purchases, Level::None)]);
        assert!(!route_allowed(&no_purchases, &Method::GET, &path("stock/landed-costs/expenses")));
        assert!(!route_allowed(&no_purchases, &Method::POST, &path("stock/landed-costs")));
        assert!(route_allowed(&no_purchases, &Method::POST, &path("stock/assemblies")));
        // A refund application's support lists purchases one by one; the return itself does not.
        assert!(!route_allowed(&no_purchases, &Method::GET, &path("filings/vat/2026-07-01/refund-documents")));
        assert!(route_allowed(&no_purchases, &Method::GET, &path("filings/vat/2026-07-01")));
    }

    #[test]
    fn role_ceilings() {
        assert_eq!(role_level(Role::Accountant, Area::Payroll), Level::None);
        assert_eq!(role_level(Role::Accountant, Area::People), Level::None);
        assert_eq!(role_level(Role::Admin, Area::People), Level::Full);
        assert_eq!(role_level(Role::Accountant, Area::Team), Level::View);
        assert_eq!(role_level(Role::Accountant, Area::Bank), Level::Full);
        assert_eq!(role_level(Role::Viewer, Area::Sales), Level::View);
        assert_eq!(role_level(Role::Admin, Area::Payroll), Level::Full);
        assert_eq!(role_level(Role::Accountant, Area::Attendance), Level::None);
        assert_eq!(role_level(Role::Admin, Area::Attendance), Level::Full);
        let e = effective(Role::Accountant, &limits_of(&[(Area::Bank, Level::View)]));
        assert_eq!((e[&Area::Bank], e[&Area::Payroll], e[&Area::Sales]), (Level::View, Level::None, Level::Full));
        assert!(limits(Role::Owner, r#"{"sales":"none"}"#).unwrap().is_empty(), "owners are never restricted");
        assert!(limits(Role::Accountant, "not json").is_err(), "unreadable access fails closed");
        assert!(!editable(Role::Admin, Role::Admin) && !editable(Role::Admin, Role::Owner));
        assert!(editable(Role::Owner, Role::Admin) && editable(Role::Admin, Role::Accountant));
        assert!(!editable(Role::Owner, Role::Owner) && !editable(Role::Owner, Role::Cashier));
    }

    #[test]
    fn payroll_totals_are_a_grant_not_a_restriction() {
        let grant = limits_of(&[(Area::Payroll, Level::Totals)]);
        assert_eq!(split(Role::Accountant, grant.clone()), (Limits::new(), true));
        assert_eq!(split(Role::Viewer, grant.clone()), (Limits::new(), true));
        assert_eq!(split(Role::Accountant, Limits::new()), (Limits::new(), false), "never by default");
        assert!(!split(Role::Cashier, grant).1 && !split(Role::Employee, Limits::new()).1);
        assert!(split(Role::Owner, Limits::new()).1 && split(Role::Admin, Limits::new()).1);
        let closed = limits_of(&[(Area::Payroll, Level::None)]);
        assert_eq!(split(Role::Admin, closed.clone()), (closed, true), "an admin approves complete returns");
    }

    #[test]
    fn every_tool_and_record_kind_has_an_area() {
        for t in crate::registry::tools() {
            assert!(tool_scope(t.name).is_some(), "tool {} has no area in access::tool_scope", t.name);
        }
        for k in crate::revisions::KINDS {
            assert!(kind_area(k).is_some(), "history kind {k} has no area");
        }
        // Recurring bills and journals keep their history in the area of what they make, not the invoices' (Sales).
        assert_eq!(
            (kind_area("recurring_bills"), kind_area("recurring_journals")),
            (Some(Area::Purchases), Some(Area::Accounting))
        );
        for k in ["customer", "invoice", "expense", "document", "deal", "note", "task", "contract", "file", "folder"] {
            assert!(kind_area(k).is_some(), "trash kind {k} has no area");
        }
    }

    /// Each tool is usable by its own minimum role (its areas within that role's reach), and a role whose
    /// pages an area is closed to never gets the tool: the assistant shows no record the member's pages hide.
    #[test]
    fn tools_respect_role_ceilings_and_every_area_they_show() {
        for t in crate::registry::tools() {
            let scope = tool_scope(t.name).unwrap();
            assert!(
                scope.allows_member(t.min_role, &Limits::new(), t.access != Access::Read),
                "tool {} is out of reach of its minimum role {:?}",
                t.name,
                t.min_role
            );
        }
        let tool = |n: &str| crate::registry::find(n).unwrap();
        let can = |role: Role, limits: &Limits, n: &str| {
            let t = tool(n);
            role >= t.min_role && tool_scope(n).unwrap().allows_member(role, limits, t.access != Access::Read)
        };
        let none = Limits::new();
        // People, attendance and payroll tools: owners and admins only, each closed with its own area.
        for n in ["list_people", "list_expiring_documents", "list_applicants", "get_timesheets", "list_employees"] {
            assert!(!can(Role::Accountant, &none, n) && can(Role::Admin, &none, n), "{n}");
        }
        let no_people = limits_of(&[(Area::People, Level::None)]);
        assert!(!can(Role::Admin, &no_people, "list_applicants") && can(Role::Admin, &no_people, "list_employees"));
        let no_time = limits_of(&[(Area::Attendance, Level::None)]);
        assert!(!can(Role::Admin, &no_time, "get_timesheets") && can(Role::Admin, &no_time, "list_people"));
        // Delivery notes need a view of inventory; payment batches of the bank; files their area.
        let no_stock = limits_of(&[(Area::Inventory, Level::None)]);
        assert!(!can(Role::Accountant, &no_stock, "list_deliveries_to_invoice"));
        assert!(!can(Role::Accountant, &no_stock, "deliver_sales_order"));
        assert!(can(Role::Accountant, &no_stock, "list_sales_orders"));
        assert_eq!(route_scope(true, "sales-orders/x/deliver"), Some(Scope::In(Area::Sales, &[Area::Inventory])));
        assert_eq!(route_scope(true, "sales-orders/x/invoice"), Some(Scope::In(Area::Sales, &[])));
        // A bank reconciliation statement shows ledger entries: the accounting area too (B078).
        for tail in
            ["bank/accounts/x/reconciliation", "bank/accounts/x/reconciliations", "bank/reconciliations/x/reopen"]
        {
            assert_eq!(route_scope(false, tail), Some(Scope::In(Area::Bank, &[Area::Accounting])), "{tail}");
        }
        assert_eq!(route_scope(true, "bank/accounts/x/entries"), Some(Scope::In(Area::Bank, &[])));
        let no_bank = limits_of(&[(Area::Bank, Level::None)]);
        assert!(
            !can(Role::Accountant, &no_bank, "list_payment_batches")
                && can(Role::Accountant, &no_bank, "list_bills_to_pay")
        );
        let no_files = limits_of(&[(Area::Files, Level::None)]);
        assert!(!can(Role::Accountant, &no_files, "find_documents") && can(Role::Accountant, &none, "find_documents"));
        // Custom field values: the record's own areas, checked when set (custom_fields::allowed).
        assert_eq!(
            route_scope(true, "custom-fields/values/delivery_note/x"),
            Some(Scope::In(Area::Sales, &[Area::Inventory]))
        );
        assert_eq!(route_scope(true, "custom-fields/values/person/x"), Some(Scope::In(Area::People, &[])));
        assert_eq!(
            route_scope(true, "custom-fields/values/payment_batch/x"),
            Some(Scope::In(Area::Purchases, &[Area::Bank]))
        );
    }

    /// Every company route in the source maps to an area (or the shell): a route added without one fails here.
    #[test]
    fn every_company_route_has_an_area() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src];
        let mut routes = Vec::new();
        while let Some(p) = files.pop() {
            if p.is_dir() {
                files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if p.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            // Literal routes and the `let p = "…"` prefixes of the `format!("{p}/…")` ones.
            let needle = "\"/api/companies/{cid}";
            for (i, _) in text.match_indices(needle) {
                let tail = text[i + needle.len()..].split('"').next().unwrap();
                routes.push((p.display().to_string(), tail.trim_start_matches('/').to_string()));
            }
            for (prefix, var) in [("{p}/", "p"), ("{base}/", "base")] {
                let decl = format!("let {var} = \"/api/companies/{{cid}}");
                let Some(start) = text.find(&decl) else { continue };
                let base = text[start + decl.len()..].split('"').next().unwrap().trim_start_matches('/');
                for piece in text.split("format!(\"").skip(1) {
                    if let Some(rest) = piece.strip_prefix(prefix) {
                        let rest = rest.split('"').next().unwrap().replace("{{", "{").replace("}}", "}");
                        let tail = if base.is_empty() { rest } else { format!("{base}/{rest}") };
                        routes.push((p.display().to_string(), tail));
                    }
                }
            }
        }
        assert!(routes.len() > 250, "found only {} routes", routes.len());
        for (file, tail) in routes {
            for write in [false, true] {
                assert!(route_scope(write, &tail).is_some(), "{file}: /api/companies/{{cid}}/{tail} has no area");
            }
        }
    }
}
