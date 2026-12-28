//! Most integration tests in one program: one link instead of one per file. Each file under `tests/` is a
//! module here (it keeps its own `mod common;`, as when it was a program of its own), except the suites
//! that are their own `[[test]]` in Cargo.toml (`autotests = false`). Run one file with
//! `DATABASE_URL_TEST=postgres://… cargo test --test it <file>::`.
// Each file keeps its own copy of `common` (and its statics), as when it was a program of its own.
#![allow(clippy::duplicate_mod)]

#[path = "../access.rs"]
mod access;
#[path = "../agent_concurrency.rs"]
mod agent_concurrency;
#[path = "../ai_key.rs"]
mod ai_key;
#[path = "../ai_scope.rs"]
mod ai_scope;
#[path = "../amendments.rs"]
mod amendments;
#[path = "../api_flow.rs"]
mod api_flow;
#[path = "../asp_adapters.rs"]
mod asp_adapters;
#[path = "../attendance.rs"]
mod attendance;
#[path = "../b2c.rs"]
mod b2c;
#[path = "../bank.rs"]
mod bank;
#[path = "../bank_feeds.rs"]
mod bank_feeds;
#[path = "../bank_payments.rs"]
mod bank_payments;
#[path = "../calls.rs"]
mod calls;
#[path = "../cheques.rs"]
mod cheques;
#[path = "../claims.rs"]
mod claims;
#[path = "../contracts.rs"]
mod contracts;
#[path = "../corporate_tax.rs"]
mod corporate_tax;
#[path = "../crm.rs"]
mod crm;
#[path = "../crm_import.rs"]
mod crm_import;
#[path = "../crm_notify.rs"]
mod crm_notify;
#[path = "../ct_groups.rs"]
mod ct_groups;
#[path = "../customization.rs"]
mod customization;
#[path = "../dbsc.rs"]
mod dbsc;
#[path = "../dimensions.rs"]
mod dimensions;
#[path = "../direct_debits.rs"]
mod direct_debits;
#[path = "../excise.rs"]
mod excise;
#[path = "../facilities.rs"]
mod facilities;
#[path = "../faf.rs"]
mod faf;
#[path = "../files.rs"]
mod files;
#[path = "../fta_evidence.rs"]
mod fta_evidence;
#[path = "../fta_faf.rs"]
mod fta_faf;
#[path = "../fta_gaps.rs"]
mod fta_gaps;
#[path = "../fta_pack.rs"]
mod fta_pack;
#[path = "../full_backup.rs"]
mod full_backup;
#[path = "../fx.rs"]
mod fx;
#[path = "../gemini.rs"]
mod gemini;
#[path = "../inbound.rs"]
mod inbound;
#[path = "../integration.rs"]
mod integration;
#[path = "../integrations.rs"]
mod integrations;
#[path = "../integrity.rs"]
mod integrity;
#[path = "../inventory.rs"]
mod inventory;
#[path = "../items.rs"]
mod items;
#[path = "../justification.rs"]
mod justification;
#[path = "../key_races.rs"]
mod key_races;
#[path = "../ledger.rs"]
mod ledger;
#[path = "../local.rs"]
mod local;
#[path = "../mandate.rs"]
mod mandate;
#[path = "../marketplaces.rs"]
mod marketplaces;
#[path = "../messengers.rs"]
mod messengers;
#[path = "../mfa.rs"]
mod mfa;
#[path = "../migrate.rs"]
mod migrate;
#[path = "../openai_agent.rs"]
mod openai_agent;
#[path = "../orders.rs"]
mod orders;
#[path = "../output_vat.rs"]
mod output_vat;
#[path = "../outreach.rs"]
mod outreach;
#[path = "../overflow.rs"]
mod overflow;
#[path = "../passkeys.rs"]
mod passkeys;
#[path = "../payroll.rs"]
mod payroll;
#[path = "../payroll_import.rs"]
mod payroll_import;
#[path = "../people.rs"]
mod people;
#[path = "../phase2.rs"]
mod phase2;
#[path = "../phase3.rs"]
mod phase3;
#[path = "../phase4.rs"]
mod phase4;
#[path = "../pintae_scenarios.rs"]
mod pintae_scenarios;
#[path = "../plugins.rs"]
mod plugins;
#[path = "../portal.rs"]
mod portal;
#[path = "../pos.rs"]
mod pos;
#[path = "../practice.rs"]
mod practice;
#[path = "../program.rs"]
mod program;
#[path = "../projects.rs"]
mod projects;
#[path = "../purchasing.rs"]
mod purchasing;
#[path = "../record_versions.rs"]
mod record_versions;
#[path = "../reporting.rs"]
mod reporting;
#[path = "../reports.rs"]
mod reports;
#[path = "../residency.rs"]
mod residency;
#[path = "../rest_hooks.rs"]
mod rest_hooks;
#[path = "../sales.rs"]
mod sales;
#[path = "../setup.rs"]
mod setup;
#[path = "../shared_state.rs"]
mod shared_state;
#[path = "../smtp.rs"]
mod smtp;
#[path = "../stock_depth.rs"]
mod stock_depth;
#[path = "../suppliers.rs"]
mod suppliers;
#[path = "../vat_recovery.rs"]
mod vat_recovery;
#[path = "../virtual_accounts.rs"]
mod virtual_accounts;
#[path = "../voice.rs"]
mod voice;
#[path = "../wave4.rs"]
mod wave4;
#[path = "../webhooks.rs"]
mod webhooks;

/// With `autotests = false`, a new file under `tests/` would silently never run: each one must be a module
/// above or its own `[[test]]` target.
#[test]
fn every_test_file_runs() {
    let main = include_str!("main.rs");
    let cargo = include_str!("../../Cargo.toml");
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");
    for entry in std::fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".rs") {
            let here = main.contains(&format!("#[path = \"../{name}\"]"));
            let own = cargo.contains(&format!("path = \"tests/{name}\""));
            assert!(here ^ own, "tests/{name}: add it to tests/it/main.rs (or as its own [[test]]), exactly once");
        }
    }
}
