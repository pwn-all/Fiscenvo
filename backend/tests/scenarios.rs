//! Business scenarios end to end: companies used through the API the way UAE businesses use them, many modules
//! at once, with the accounting invariants checked after every phase (`scenarios/support.rs`).
//! `DATABASE_URL_TEST=postgres://… cargo test --test scenarios` (skipped when unset).

mod common;
#[path = "scenarios/support.rs"]
mod support;

#[path = "scenarios/agency.rs"]
mod agency;
#[path = "scenarios/backup.rs"]
mod backup;
#[path = "scenarios/bad_debts.rs"]
mod bad_debts;
#[path = "scenarios/branches.rs"]
mod branches;
#[path = "scenarios/concurrency.rs"]
mod concurrency;
#[path = "scenarios/contracting.rs"]
mod contracting;
#[path = "scenarios/einvoicing.rs"]
mod einvoicing;
#[path = "scenarios/hr.rs"]
mod hr;
#[path = "scenarios/online_payments.rs"]
mod online_payments;
#[path = "scenarios/payables.rs"]
mod payables;
#[path = "scenarios/purchasing.rs"]
mod purchasing;
#[path = "scenarios/retail.rs"]
mod retail;
#[path = "scenarios/roles.rs"]
mod roles;
#[path = "scenarios/services.rs"]
mod services;
#[path = "scenarios/trading.rs"]
mod trading;
#[path = "scenarios/treasury.rs"]
mod treasury;
