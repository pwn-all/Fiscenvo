//! What a full backup holds, table by table, and what it leaves out and why. `coverage_problems` compares
//! this with the database schema; a test fails while a table or a company column is not accounted for.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use super::archive::Excluded;
use crate::error::AppResult;
use crate::registry;

/// Tables whose row id is the idempotency key the bank knows an instruction by: a restore gives the row a new id and
/// keeps the old one as the key (`data.key`), so the bank is asked about, and sent, the same instruction.
pub const KEYED: &[&str] = &["virtual_accounts", "payroll_bank_files"];

/// Company tables in the backup and the module their rows are counted under. The import order follows the
/// foreign keys (`import_order`), not this list.
pub const EXPORTED: &[(&str, &str)] = &[
    ("customers", "customers"),
    ("invoices", "sales"),
    ("einvoice_archive", "sales"),
    ("quotes", "sales"),
    ("sales_orders", "sales"),
    ("delivery_notes", "sales"),
    ("recurring", "sales"),
    ("recurring_runs", "sales"),
    ("sales_emails", "sales"),
    ("sales_settings", "sales"),
    ("price_lists", "sales"),
    ("forecast_items", "ledger"),
    ("forecast_settings", "ledger"),
    ("dd_settings", "sales"),
    ("dd_mandates", "sales"),
    ("dd_collections", "sales"),
    ("expenses", "purchases"),
    ("expense_files", "purchases"),
    ("purchase_orders", "purchases"),
    ("purchasing_settings", "purchases"),
    ("approval_requests", "purchases"),
    ("suppliers", "purchases"),
    ("supplier_checks", "purchases"),
    ("supplier_check_settings", "purchases"),
    ("payment_batches", "purchases"),
    ("payment_batch_items", "purchases"),
    ("payment_batch_settings", "purchases"),
    ("inbound_invoices", "purchases"),
    ("documents", "documents"),
    ("archived_documents", "documents"),
    ("file_folders", "files"),
    ("files", "files"),
    ("file_versions", "files"),
    ("journals", "ledger"),
    ("close_periods", "ledger"),
    ("ledger_settings", "ledger"),
    ("asset_classes", "ledger"),
    ("leases", "ledger"),
    ("fixed_assets", "ledger"),
    ("budgets", "ledger"),
    ("fx_revaluations", "ledger"),
    ("filings", "tax"),
    ("vat_group_periods", "tax"),
    // The Tax Groups it is or was in, with their returns marked filed: a restore keeps them as its own copies (its id in
    // them the new company's, under a new group id), so its own returns keep its group periods.
    ("tax_group_records", "tax"),
    ("disclosures", "tax"),
    ("tax_account_entries", "tax"),
    ("reminder_log", "tax"),
    ("company_holidays", "tax"),
    ("ct_profiles", "tax"),
    ("bank_accounts", "bank"),
    ("bank_imports", "bank"),
    ("bank_transactions", "bank"),
    ("bank_rules", "bank"),
    ("bank_reconciliations", "bank"),
    ("bank_facilities", "bank"),
    ("cheque_books", "bank"),
    ("cheques", "bank"),
    ("iban_checks", "bank"),
    ("virtual_accounts", "bank"),
    ("items", "items"),
    ("stock_locations", "items"),
    ("stock_movements", "items"),
    ("stock_transfers", "items"),
    ("stock_counts", "items"),
    ("stock_assemblies", "items"),
    ("stock_landed_costs", "items"),
    ("inventory_settings", "items"),
    ("employees", "payroll"),
    ("payroll_runs", "payroll"),
    // A restored run keeps the files already with its bank, so it is never sent to the bank a second time.
    ("payroll_bank_files", "payroll"),
    ("employee_loans", "payroll"),
    ("employee_certificates", "people"),
    ("attendance_settings", "attendance"),
    ("attendance_shifts", "attendance"),
    ("leave_requests", "attendance"),
    ("attendance_timesheets", "attendance"),
    ("employee_documents", "people"),
    ("people_settings", "people"),
    ("job_positions", "people"),
    ("applicants", "people"),
    ("expense_claims", "claims"),
    ("expense_claim_receipts", "claims"),
    ("crm_deals", "crm"),
    ("crm_notes", "crm"),
    ("crm_tasks", "crm"),
    ("crm_settings", "crm"),
    ("contracts", "crm"),
    ("outreach_campaigns", "crm"),
    ("outreach_targets", "crm"),
    ("outreach_messages", "crm"),
    ("outreach_contacts", "crm"),
    ("calls", "crm"),
    ("do_not_call", "crm"),
    ("projects", "projects"),
    ("time_entries", "projects"),
    ("project_time_billings", "projects"),
    ("project_expense_billings", "projects"),
    ("pos_sessions", "pos"),
    ("pos_sales", "pos"),
    ("pos_settings", "pos"),
    ("excise_settings", "excise"),
    ("excise_stamps", "excise"),
    ("marketplace_settings", "marketplaces"),
    ("marketplace_settlements", "marketplaces"),
    ("custom_reports", "reports"),
    ("report_packs", "reports"),
    ("report_pack_deliveries", "reports"),
    ("custom_fields", "customization"),
    ("automation_rules", "customization"),
    // What a rule already did for a record: resumed, it does not do it a second time (`rules::automate`).
    ("automation_runs", "customization"),
    ("plugin_installs", "plugins"),
    ("migration_records", "history"),
    ("revisions", "history"),
    ("registers", "registers"),
    ("register_settings", "registers"),
    ("review_items", "review"),
    ("aml_settings", "aml"),
    ("aml_events", "aml"),
    ("aml_cases", "aml"),
    ("screening_settings", "screening"),
    ("screening_hits", "screening"),
];

/// Company tables left out: `(table, group, reason)`. Groups: `secrets` (enter them again), `members`
/// (invite them again), `links` (share again), `logs`, `transient`.
pub const EXCLUDED: &[(&str, &str, &str)] = &[
    ("api_tokens", "secrets", "API tokens and AI connector access: create new ones"),
    ("token_company_keys", "secrets", "The company key sealed to API tokens"),
    ("agent_grants", "secrets", "Access granted to AI agents"),
    ("stripe_grants", "secrets", "Payment provider access for payment notifications"),
    ("plugin_grants", "secrets", "Plugins' access for background work: grant it again"),
    ("einvoice_grants", "secrets", "Access for applying the e-invoicing provider's status webhooks: grant it again"),
    (
        "vat_group_grants",
        "secrets",
        "A VAT group member's access for the representative's group return: grant it again",
    ),
    ("messenger_bots", "secrets", "Messenger bot tokens"),
    ("messenger_links", "secrets", "Members' messenger links"),
    ("webhook_endpoints", "secrets", "Webhook endpoints and their signing secrets"),
    ("inboxes", "secrets", "The inbound e-invoice address and its secret key: create a new address"),
    ("bank_feeds", "secrets", "Bank feed connections: connect the banks again"),
    ("memberships", "members", "Members and the company key sealed to them: invite them again"),
    ("invitations", "members", "Pending invitations (they carry the company key)"),
    ("chats", "members", "Assistant chats belong to the member who wrote them"),
    ("shares", "links", "Public links to documents: share them again"),
    ("portals", "links", "Customer portal links: send them again"),
    ("portal_answers", "links", "Answers given on customer portal links (applied answers are in the quotes)"),
    ("supplier_portals", "links", "Supplier portal links: send them again"),
    (
        "supplier_portal_answers",
        "links",
        "Suppliers' answers on portal links (applied answers are in the purchase orders)",
    ),
    (
        "supplier_uploads",
        "links",
        "Invoices suppliers sent through portal links (opened ones are in the purchases inbox)",
    ),
    ("careers", "links", "The careers page link and its key: publish the page again"),
    (
        "file_links",
        "links",
        "Share, signature and upload links of files: create them again (signed copies and received files are in the files)",
    ),
    ("uaepass_settings", "secrets", "UAE PASS client credentials: enter them again"),
    ("audit_log", "logs", "The audit log stays on the server that wrote it; an imported log could not be trusted"),
    (
        "posting_chain",
        "logs",
        "The chain of posted documents stays on the server that wrote it, as the audit log; the manifest carries its head",
    ),
    ("webhook_events", "transient", "Webhook events waiting for delivery"),
    ("payroll_reminders", "transient", "Payroll due reminders already emailed: the current ones are sent again"),
    ("plugin_jobs", "transient", "Plugins' queued work"),
    ("einvoice_webhook_events", "transient", "Status webhooks of the e-invoicing provider already taken"),
    ("pos_loyalty", "transient", "Loyalty points counted from the POS documents: counted again from them"),
    ("data_migrations", "transient", "Moves from other apps in progress, with their sign-in tokens"),
    ("crm_imports", "transient", "CRM imports in progress, with their sign-in tokens"),
    ("outreach_mailbox_state", "transient", "The read position in the company mailbox"),
    ("bills_mailbox_state", "transient", "The read position in the mailbox for bills"),
    ("bills_mailbox_seen", "transient", "Which messages of the mailbox for bills were taken already"),
    ("backup_jobs", "transient", "Backups being made or restored"),
    ("automation_events", "transient", "Changes waiting for automation rules"),
    ("automation_notices", "members", "Bell notices from automation rules belong to the members they reached"),
];

/// Tables that are not one company's data (accounts, sessions, server state) or belong to an excluded
/// table: `(table, reason)`.
pub const NOT_COMPANY_DATA: &[(&str, &str)] = &[
    ("_sqlx_migrations", "schema version"),
    ("users", "accounts"),
    ("sessions", "sign-in sessions"),
    ("dbsc_challenges", "sign-in sessions: device binding challenges"),
    ("passkeys", "accounts"),
    ("password_history", "accounts"),
    ("password_resets", "accounts"),
    ("email_codes", "accounts"),
    ("email_verifications", "accounts"),
    ("webauthn_challenges", "accounts"),
    ("rate_limits", "server state"),
    ("seen_signatures", "server state"),
    ("idempotency_keys", "server state: answers of the last 24 hours, readable only with the key the client sent"),
    ("job_leases", "server state"),
    ("server_keys", "server state: the key that seals exported VAT return files"),
    ("oauth_clients", "OAuth clients of the server"),
    ("oauth_codes", "OAuth grants (secrets)"),
    ("oauth_refresh_tokens", "OAuth grants (secrets)"),
    (
        "consolidation_groups",
        "a member's own groups across companies (a Tax Group is kept by its companies, tax_group_records)",
    ),
    ("messenger_updates", "messenger delivery queue"),
    ("plugin_packages", "shared by the server; an install is restored when this server has its package"),
    ("plugin_hooks", "plugins' inbound webhook secrets"),
    ("portal_files", "files of customer portal links (excluded)"),
    ("file_link_items", "files of share, signature and upload links (excluded)"),
    ("webhook_deliveries", "webhook delivery log (excluded)"),
    ("backup_chunks", "backup parts in transit"),
    ("fx_rates", "public exchange rates, fetched again when needed"),
    ("public_holidays", "public data: the official holidays of the Federal Government, kept by the operator"),
    ("sanctions_lists", "public sanctions lists, loaded again by an admin"),
    ("sanctions_entries", "rows of a public sanctions list"),
];

/// Columns of the `companies` row a restore brings back. The rest are listed in `SKIPPED_COLUMNS`.
pub const COMPANY_COLUMNS: &[&str] = &[
    "data",
    "logo_enc",
    "payroll_enc",
    "vat_recovery_enc",
    // What its VAT group's approved returns gave this company's own purchases (`vat_group::Share`): its later returns
    // take back or recover again from it, registered in a group again or not.
    "vat_group_shares_enc",
    "setup",
    "invoice_seq",
    "credit_note_seq",
    "quote_seq",
    "sales_order_seq",
    "delivery_note_seq",
    "po_seq",
    "claim_seq",
    "pos_seq",
    "pos_session_seq",
    "stock_transfer_seq",
    "stock_transfer_leg_seq",
    "stock_count_seq",
    "stock_assembly_seq",
    "stock_landed_seq",
    "self_billing_seq",
    "self_billing_credit_seq",
    "excise_half_up_from",
    "excise_paid_from",
    "ledger_rules_from",
    "ledger_rules2_from",
    "bills_open_from",
    "payment_batch_seq",
    "vat_period_months",
    "vat_first_period_start",
    "vat_first_period_end",
    "vat_final_period_end",
    "vat_changes",
    "excise_evidence_from",
    "excise_movements_from",
    "ct_year_end_month",
    "ct_first_period_start",
    "ct_first_period_end",
    "ct_uae_formation",
    "ct_transitions",
    "reminders",
    "ai_autonomy",
    "books_closed_until",
    "adjusting_entries_only",
    "tourist_refund_scheme",
    "einvoicing_enc",
    "rc_declarations",
    "defer_unverified_vat",
    "defer_unverified_vat_since",
    "receipt_voucher_seq",
    "payment_voucher_seq",
];

const CONSENT: &str = "A person's consent to switch AI, messengers or agents on: switch them on again";
const KEYS: &str = "The new company keeps its own identity, keys and recovery key";
const VAT_GROUP: &str =
    "The VAT group registration names its member companies: register the new company in its group again";

/// Columns left out (written as `null`): `(table.column, group, reason)`.
pub const SKIPPED_COLUMNS: &[(&str, &str, &str)] = &[
    ("companies.asp_enc", "secrets", "E-invoicing (ASP) credentials: Settings → E-invoicing"),
    ("companies.filing_enc", "secrets", "Tax filing provider credentials: Settings → Tax"),
    ("companies.ai_enc", "secrets", "AI provider keys: Settings → AI assistant"),
    ("companies.payments_enc", "secrets", "Payment provider keys: Settings → Payments"),
    ("companies.smtp_enc", "secrets", "The company mail server: Settings → Email"),
    ("companies.imap_enc", "secrets", "The company mailbox sign-in (outreach replies)"),
    ("companies.bills_imap_enc", "secrets", "The mailbox for bills and its sign-in: Settings → Email server"),
    ("companies.calls_enc", "secrets", "The phone calling account"),
    ("companies.migrate_enc", "secrets", "Own sign-in apps for moves from other apps: Settings → Services"),
    ("companies.bridge_enc", "secrets", "The bank bridge connection: Settings → Services"),
    ("companies.fx_enc", "secrets", "The exchange-rate provider and its API key: Settings → Services"),
    ("plugin_installs.secrets_enc", "secrets", "Plugins' secret settings: enter them again"),
    ("calls.account_sealed", "secrets", "The calling account copied into a call"),
    ("calls.voicemail", "transient", "Voicemail text sealed to a finished call's own key"),
    ("companies.ai_enabled", "consent", CONSENT),
    ("companies.ai_enabled_by", "consent", CONSENT),
    ("companies.ai_enabled_at", "consent", CONSENT),
    ("companies.ai_consent_version", "consent", CONSENT),
    ("companies.messenger_enabled", "consent", CONSENT),
    ("companies.messenger_enabled_by", "consent", CONSENT),
    ("companies.messenger_enabled_at", "consent", CONSENT),
    ("companies.messenger_consent_version", "consent", CONSENT),
    ("companies.agent_enabled", "consent", CONSENT),
    ("companies.agent_enabled_by", "consent", CONSENT),
    ("companies.agent_enabled_at", "consent", CONSENT),
    ("companies.agent_consent_version", "consent", CONSENT),
    ("companies.id", "keys", KEYS),
    ("companies.created_at", "keys", KEYS),
    ("companies.key_version", "keys", KEYS),
    ("companies.recovery_public_key", "keys", KEYS),
    ("companies.recovery_wrapped_dek", "keys", KEYS),
    ("companies.rotate_requested", "keys", KEYS),
    (
        "companies.automation_paused",
        "transient",
        "Automatic work starts paused in a restored company, until an owner or admin says it is the live one",
    ),
    ("screening_settings.list_id", "transient", "The public sanctions list the server holds: load it again"),
    (
        "screening_settings.screened_to",
        "transient",
        "How far a screening of everybody got: it starts again with the list",
    ),
    ("companies.filed_seq", "transient", "A counter of filings that keeps writes out of a period being filed"),
    ("companies.vat_group_enc", "keys", VAT_GROUP),
    ("companies.vat_group_from", "keys", VAT_GROUP),
    ("companies.vat_group_until", "keys", VAT_GROUP),
    (
        "companies.einvoice_inbound_cursor",
        "transient",
        "Where the provider's feed of received e-invoices was read to: read again from its start",
    ),
    (
        "companies.einvoice_inbound_problem",
        "transient",
        "What the last fetch of received e-invoices could not bring in: the next fetch says it again",
    ),
];

/// The company's rows of `table` (`$1` = company id).
pub fn scope(table: &str) -> &'static str {
    match table {
        "companies" => "id = $1",
        "recurring_runs" => "recurring_id IN (SELECT id FROM recurring WHERE company_id = $1)",
        // Deliveries still sealed to the inbox key are opened when a member next opens the inbox.
        "inbound_invoices" => "company_id = $1 AND sealed IS NULL",
        // Applications still sealed to the careers key are opened when an owner or admin next lists them.
        "applicants" => "company_id = $1 AND sealed IS NULL",
        _ => "company_id = $1",
    }
}

pub fn module(table: &str) -> &'static str {
    EXPORTED.iter().find(|(t, _)| *t == table).map_or("company", |(_, m)| m)
}

/// Encrypted file columns are written as separate entries (`files/…`), the others inline.
pub fn is_file(column: &str) -> bool {
    column.ends_with("file_enc") || column.ends_with("attachment_enc") || column == "logo_enc"
}

pub fn skipped(table: &str) -> impl Iterator<Item = &'static str> {
    SKIPPED_COLUMNS.iter().filter_map(move |(c, ..)| c.strip_prefix(table)?.strip_prefix('.'))
}

/// The column whose value completes a `Rotated` AAD: `SELECT id, …` or `SELECT company_id AS id, …`.
fn key_column(select: &'static str) -> &'static str {
    let first = select.trim_start_matches("SELECT ").split(',').next().unwrap_or("id").trim();
    first.strip_suffix(" AS id").unwrap_or(first)
}

/// Columns of `table` encrypted with the company key.
pub fn encrypted(table: &str) -> Vec<&'static str> {
    let mut cols: Vec<&'static str> =
        registry::rotated().filter_map(|r| r.column.strip_prefix(table)?.strip_prefix('.')).collect();
    match table {
        "companies" => cols.extend(["data", "logo_enc"]),
        "filings" => cols.push("data"),
        _ => {}
    }
    cols.retain(|c| !skipped(table).any(|s| s == *c) && (table != "companies" || COMPANY_COLUMNS.contains(c)));
    cols
}

/// The AAD of an encrypted value of `row` (row ids already those of `company`), as `seal_doc` writes it.
pub fn aad(table: &str, column: &str, row: &Map<String, Value>, company: Uuid) -> Option<String> {
    let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    match (table, column) {
        ("companies", "data") => return Some(format!("companies:{company}")),
        ("companies", "logo_enc") => return Some(format!("companies-logo:{company}")),
        ("filings", "data") => {
            let start = crate::validate::parse_date(&text("period_start"))?;
            return Some(crate::filings::aad_for(company, &text("kind"), start));
        }
        _ => {}
    }
    let name = format!("{table}.{column}");
    let r = registry::rotated().find(|r| r.column == name)?;
    let key = if table == "companies" { company.to_string() } else { text(key_column(r.select)) };
    Some(format!("{}:{key}", r.aad))
}

/// What the manifest lists as left out.
pub fn excluded() -> Vec<Excluded> {
    let item = |what: &str, group: &str, reason: &str| Excluded {
        what: what.into(),
        group: group.into(),
        reason: reason.into(),
    };
    EXCLUDED
        .iter()
        .map(|(t, g, r)| item(t, g, r))
        .chain(SKIPPED_COLUMNS.iter().map(|(c, g, r)| item(c, g, r)))
        .collect()
}

/// Columns of every table in the database, in order.
pub async fn columns(db: &PgPool) -> AppResult<BTreeMap<String, Vec<String>>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.table_name::text, c.column_name::text FROM information_schema.columns c \
         JOIN information_schema.tables t USING (table_schema, table_name) \
         WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE' ORDER BY c.table_name, c.ordinal_position",
    )
    .fetch_all(db)
    .await?;
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (t, c) in rows {
        out.entry(t).or_default().push(c);
    }
    Ok(out)
}

/// Foreign keys as `(table, columns, referenced table)`.
pub async fn foreign_keys(db: &PgPool) -> AppResult<Vec<(String, Vec<String>, String)>> {
    Ok(sqlx::query_as(
        "SELECT conrelid::regclass::text, \
                ARRAY(SELECT attname::text FROM pg_attribute WHERE attrelid = conrelid AND attnum = ANY(conkey)), \
                confrelid::regclass::text \
         FROM pg_constraint WHERE contype = 'f' AND connamespace = 'public'::regnamespace",
    )
    .fetch_all(db)
    .await?)
}

/// `EXPORTED` ordered so that every table comes after the tables its foreign keys point to.
pub fn import_order(fks: &[(String, Vec<String>, String)]) -> Vec<&'static str> {
    let names: BTreeSet<&str> = EXPORTED.iter().map(|(t, _)| *t).collect();
    let mut left: Vec<&'static str> = EXPORTED.iter().map(|(t, _)| *t).collect();
    let mut order = Vec::new();
    while !left.is_empty() {
        let ready = |t: &&str| {
            fks.iter().all(|(from, _, to)| {
                from != t || to == t || !names.contains(to.as_str()) || order.contains(&to.as_str())
            })
        };
        let next = left.iter().position(ready).expect("no foreign key cycle among exported tables");
        order.push(left.remove(next));
    }
    order
}

/// Rows a new company gets before anyone records anything (settings saved on first use, the main stock
/// location, deadline reminders sent, profile history): a restore replaces them, history excepted.
pub fn is_default(table: &str) -> bool {
    table.ends_with("_settings")
        || ["ct_profiles", "stock_locations", "reminder_log", "revisions", "company_holidays"].contains(&table)
}

/// `SELECT true` when the company (`$1`) has nothing but default rows.
pub fn emptiness_sql() -> String {
    let checks: Vec<String> = EXPORTED
        .iter()
        .filter(|(t, _)| !is_default(t))
        .map(|(t, _)| format!("NOT EXISTS (SELECT 1 FROM {t} WHERE {})", scope(t)))
        .collect();
    // First use generates one unmodified main location. A second location or
    // edits to that main location are company records, even with no stock yet.
    format!(
        "SELECT NOT EXISTS (SELECT 1 FROM stock_locations WHERE company_id = $1 \
         AND (NOT main OR updated_at <> created_at)) AND {}",
        checks.join(" AND ")
    )
}

pub async fn is_empty(db: &PgPool, company: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(emptiness_sql())).bind(company).fetch_one(db).await?)
}

/// Tables and company columns the lists above do not account for, and encrypted columns of exported
/// tables whose key the export cannot find. Empty when the backup covers the schema.
pub async fn coverage_problems(db: &PgPool) -> AppResult<Vec<String>> {
    let cols = columns(db).await?;
    let mut problems = Vec::new();
    let listed: Vec<&str> = EXPORTED
        .iter()
        .map(|(t, _)| *t)
        .chain(EXCLUDED.iter().map(|(t, ..)| *t))
        .chain(NOT_COMPANY_DATA.iter().map(|(t, _)| *t))
        .chain(["companies"])
        .collect();
    for table in cols.keys() {
        match listed.iter().filter(|t| **t == table).count() {
            0 => problems.push(format!("{table}: neither exported nor excluded with a reason (backup/tables.rs)")),
            1 => {}
            _ => problems.push(format!("{table}: listed twice")),
        }
    }
    for t in &listed {
        if !cols.contains_key(*t) {
            problems.push(format!("{t}: listed but not in the database"));
        }
    }
    for (t, _) in NOT_COMPANY_DATA {
        if cols.get(*t).is_some_and(|c| c.iter().any(|c| c == "company_id")) {
            problems.push(format!("{t}: has company_id, so it is company data"));
        }
    }
    for (t, _) in EXPORTED {
        let has = |c: &str| cols.get(*t).is_some_and(|cs| cs.iter().any(|x| x == c));
        if !has("company_id") && scope(t) == "company_id = $1" {
            problems.push(format!("{t}: exported without company_id and without a scope"));
        }
        for c in skipped(t) {
            if !has(c) {
                problems.push(format!("{t}.{c}: skipped but not in the database"));
            }
        }
        for c in encrypted(t) {
            let key_ok = match registry::rotated().find(|r| r.column == format!("{t}.{c}")) {
                Some(r) => has(key_column(r.select)),
                None => *t == "filings",
            };
            if !has(c) || !key_ok {
                problems.push(format!("{t}.{c}: encrypted, but its key column is unknown"));
            }
        }
    }
    let company: BTreeSet<&str> = COMPANY_COLUMNS.iter().copied().chain(skipped("companies")).collect();
    for c in cols.get("companies").into_iter().flatten() {
        if !company.contains(c.as_str()) {
            problems.push(format!("companies.{c}: neither restored nor skipped with a reason (backup/tables.rs)"));
        }
    }
    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_files() {
        assert_eq!(key_column("SELECT id, data FROM customers WHERE company_id = $1"), "id");
        assert_eq!(key_column("SELECT company_id AS id, data FROM crm_settings WHERE company_id = $1"), "company_id");
        assert!(is_file("file_enc") && is_file("attachment_enc") && is_file("logo_enc") && !is_file("data"));
        // `vat_group_enc` is left out of backups (`VAT_GROUP`), like the secrets.
        // What the group's returns gave its own purchases is kept (`vat_group_shares_enc`).
        assert_eq!(
            encrypted("companies"),
            ["payroll_enc", "vat_group_shares_enc", "vat_recovery_enc", "einvoicing_enc", "data", "logo_enc"]
        );
        assert!(encrypted("plugin_installs").iter().all(|c| *c != "secrets_enc"));
        let row: Map<String, Value> =
            serde_json::from_str(r#"{"invoice_id":"x","kind":"vat","period_start":"2026-01-01"}"#).unwrap();
        assert_eq!(aad("pos_sales", "data", &row, Uuid::nil()).unwrap(), "pos_sales:x");
        assert_eq!(
            aad("filings", "data", &row, Uuid::nil()).unwrap(),
            format!("filings:{}:vat:2026-01-01", Uuid::nil())
        );
        let fks = vec![("bank_transactions".to_string(), vec!["account_id".to_string()], "bank_accounts".to_string())];
        let order = import_order(&fks);
        assert!(
            order.iter().position(|t| *t == "bank_accounts") < order.iter().position(|t| *t == "bank_transactions")
        );
        assert_eq!(order.len(), EXPORTED.len());
    }
}
