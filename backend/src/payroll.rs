//! Payroll: employees, monthly runs, WPS salary information files (SIF) and end-of-service gratuity.
//! Salaries are sensitive, so every route and tool requires Admin or Owner. Records are encrypted
//! with the company key like all business data.
//!
//! Formats and rules (see docs/PAYROLL.md for sources and what could not be verified):
//! - SIF: comma-separated EDR lines (one per employee) and one SCR control line last; file name
//!   `<employer id><YYMMDDHHMMSS>.SIF` matching the SCR date and time.
//! - Gratuity (Federal Decree-Law No. 33 of 2021, Art. 51): last basic wage; 21 days per year for the
//!   first five years and 30 days per further year; part-years pro rata; nothing before one year;
//!   unpaid absence excluded; capped at two years' wage; a day's wage is the monthly basic / 30.
use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, Month, OffsetDateTime};
use uuid::Uuid;

use crate::agent::ChatAction;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::ledger::{Basis, PostLine, Posting, acct};
use crate::registry::{Access, Rotated, Tool, ToolOutput, ToolResult};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

pub(crate) mod bank;
mod draft;
mod import;
mod loans;
mod pay;
pub(crate) mod payslip;
pub(crate) mod pension;
pub(crate) mod provisions;
mod reopen;
mod settlement;
pub(crate) mod wps;

pub(crate) use settlement::certificate_fields;
pub(crate) use wps::notices;
pub use wps::send_reminders;

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct EmployeeData {
    pub name: String,
    pub emirates_id: Option<String>,
    /// MOHRE person (labour card) number used as the employee ID in WPS files.
    pub person_id: String,
    pub nationality: String,
    pub designation: Option<String>,
    /// For attendance reports by department.
    pub department: Option<String>,
    /// Tracking dimension values of their pay and its costs (B115): a run keeps the ones of the day it was made.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
    pub joining_date: String,
    pub end_date: Option<String>,
    /// Pre-snapshot runs used the live employee. Preserve their original inputs on the first edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) legacy_service: Option<ServiceDates>,
    /// CBUAE routing code (9 digits) of the bank or exchange house that pays the employee.
    pub routing_code: String,
    /// IBAN, or the salary card number for employees paid through an exchange house.
    pub iban: String,
    pub basic: Decimal,
    pub housing: Decimal,
    pub transport: Decimal,
    pub other_allowances: Decimal,
    /// The first day this pay applies on (none: since they joined), and the pays before it (`pay.rs`), which the server
    /// keeps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pay_from: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pay_before: Vec<pay::Pay>,
    /// Someone the company does not pay through payroll, said so explicitly (a partner, a contractor): never in a
    /// pay run, and no pay is asked of them (docs/PAYROLL.md "Pay terms").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub off_payroll: bool,
    pub notes: Option<String>,
    /// Pension insurance of a UAE or GCC national (docs/PAYROLL.md "Pensions").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pension: Option<pension::Pension>,
    /// A part-time worker's contracted hours a week (docs/PAYROLL.md "Part-time and temporary work"); none: full time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours_per_week: Option<Decimal>,
    /// A savings scheme that replaces gratuity from a date (docs/PAYROLL.md "End-of-service savings schemes").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eos: Option<provisions::Eos>,
    /// A contractual air ticket, accrued monthly (docs/PAYROLL.md "Leave salary and air tickets").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub air_ticket: Option<provisions::AirTicket>,
    /// Custom fields (docs/CUSTOMIZATION.md).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub custom_fields: crate::custom_fields::Values,
}

fn digits(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// Where WPS pays a salary: an account at the UAE bank its routing code names (an AE IBAN), or an exchange house's
/// salary card (14 to 16 digits, not an IBAN). A foreign IBAN is no WPS account.
fn wps_account(s: &str) -> bool {
    (s.starts_with("AE") && v::is_iban(s)) || digits(s, 14, 16)
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub(crate) struct ServiceDates {
    joining: Date,
    end: Option<Date>,
    insured_from: Option<Date>,
    /// The contract also promises a UAE national the gratuity (`pension::Pension.gratuity`). Runs approved without this
    /// record provided none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    gratuity: bool,
    /// A register reports the aggregate cost, but gratuity still stops at enrolment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    savings: Option<(Date, Option<Decimal>)>,
    /// Gratuity is worked out on the wage as it is paid (`gratuity`). Lines approved without this mark took a part-time
    /// worker's share off it once more and capped it at two years of the basic wage: their months stay as booked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    on_wage: bool,
    /// The pension and the savings scheme are these alone: one entered by mistake and taken off again holds nothing back
    /// (`provisions::Held::accrue`). Lines approved without this mark keep the cover of the runs before them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    whole_cover: bool,
}

impl ServiceDates {
    fn before_pension(self, until: Date) -> Date {
        self.insured_from.map_or(until, |from| until.min(from.max(self.joining).previous_day().expect("valid date")))
    }
}

impl EmployeeData {
    fn service(&self) -> Option<ServiceDates> {
        Some(ServiceDates {
            joining: v::parse_date(&self.joining_date)?,
            end: self.end_date.as_deref().and_then(v::parse_date),
            insured_from: self.pension.as_ref().filter(|p| !p.gratuity).and_then(|p| v::parse_date(&p.registered_on)),
            gratuity: self.pension.as_ref().is_some_and(|p| p.gratuity),
            savings: self.eos.as_ref().map(|s| (s.from(), s.basic)),
            on_wage: true,
            whole_cover: true,
        })
    }

    pub(crate) fn preserve_service(&mut self) {
        self.legacy_service = self.legacy_service.or_else(|| self.service());
    }

    pub(crate) fn normalize(&mut self) {
        self.emirates_id = self.emirates_id.take().map(|x| v::compact_upper(&x)).filter(|x| !x.is_empty());
        self.person_id = v::compact_upper(&self.person_id);
        self.routing_code = v::compact_upper(&self.routing_code);
        self.iban = v::compact_upper(&self.iban);
        self.nationality = self.nationality.to_ascii_uppercase();
        self.pay_from = self.pay_from.take().filter(|d| !d.trim().is_empty());
        // DEWS values the frozen gratuity on the last basic wage: a wage at enrolment would wrongly replace it.
        if let Some(s) = self.eos.as_mut().filter(|s| s.scheme == "dews") {
            s.basic = None;
        }
    }

    /// A UAE national has a pension instead of gratuity (Decree-Law 33/2021 Art. 51(1)), unless the contract promises
    /// both (`pension::Pension.gratuity`).
    pub(crate) fn pension_only(&self) -> bool {
        self.nationality == "AE" && !self.pension.as_ref().is_some_and(|p| p.gratuity)
    }

    /// Contractual fixed monthly pay: basic plus fixed allowances.
    pub fn fixed(&self) -> Decimal {
        self.basic + self.housing + self.transport + self.other_allowances
    }

    /// The person as People (HR) keeps them, without the pay (docs/PEOPLE.md): the labour card number may
    /// come later, once the work permit is issued.
    pub(crate) fn check_person(&self, e: &mut Errors) {
        e.text("name", &self.name, 1, 200);
        e.opt("emirates_id", &self.emirates_id, v::is_emirates_id, "invalid");
        if !self.person_id.is_empty() && !digits(&self.person_id, 1, 14) {
            e.add("person_id", "invalid");
        }
        if !v::is_country(&self.nationality) {
            e.add("nationality", "invalid");
        }
        e.opt_text("designation", &self.designation, 120);
        e.opt_text("department", &self.department, 120);
        let joining = v::parse_date(&self.joining_date);
        if joining.is_none() {
            e.add("joining_date", if self.joining_date.is_empty() { "required" } else { "invalid_date" });
        }
        if let Some(end) = &self.end_date {
            match (v::parse_date(end), joining) {
                (None, _) => e.add("end_date", "invalid_date"),
                (Some(end), Some(join)) if end < join => e.add("end_date", "before_joining"),
                _ => {}
            }
        }
    }

    /// Everything a pay run and the WPS file need. An employee People added without pay fails it, and so does
    /// someone not on payroll (`check` is what Payroll stores).
    pub(crate) fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        self.check_person(&mut e);
        if self.person_id.is_empty() {
            e.add("person_id", "required");
        }
        self.check_pay(&mut e, "", true);
        if self.off_payroll {
            e.add("off_payroll", "not_on_payroll");
        }
        self.check_terms(&mut e);
        e.finish()
    }

    /// What Payroll stores: everything a run needs, or, for someone not on payroll, the person with any pay given
    /// within its limits.
    pub(crate) fn check(&self) -> AppResult<()> {
        if !self.off_payroll {
            return self.validate();
        }
        let mut e = Errors::default();
        self.check_person(&mut e);
        self.check_pay(&mut e, "", false);
        self.check_terms(&mut e);
        e.finish()
    }

    /// The pay: each amount at most AED 10 million with two decimals (checked before anything adds them up), and
    /// the WPS account. `complete`: what a run needs, a basic salary and the account; otherwise the account may
    /// follow and is checked when given. `p` prefixes the field names (`pay.` on People's form).
    pub(crate) fn check_pay(&self, e: &mut Errors, p: &str, complete: bool) {
        if self.routing_code.is_empty() {
            if complete {
                e.add(format!("{p}routing_code"), "required");
            }
        } else if !digits(&self.routing_code, 9, 9) {
            e.add(format!("{p}routing_code"), "invalid");
        }
        if self.iban.is_empty() {
            if complete {
                e.add(format!("{p}iban"), "required");
            }
        } else if !wps_account(&self.iban) {
            e.add(format!("{p}iban"), "invalid_iban");
        }
        let max = Decimal::from(10_000_000);
        if complete && self.basic.is_zero() {
            e.add(format!("{p}basic"), "required");
        } else {
            e.decimal(
                &format!("{p}basic"),
                self.basic,
                if complete { Decimal::new(1, 2) } else { Decimal::ZERO },
                max,
                2,
            );
        }
        e.decimal(&format!("{p}housing"), self.housing, Decimal::ZERO, max, 2);
        e.decimal(&format!("{p}transport"), self.transport, Decimal::ZERO, max, 2);
        e.decimal(&format!("{p}other_allowances"), self.other_allowances, Decimal::ZERO, max, 2);
        if let Some(h) = self.hours_per_week {
            e.decimal(&format!("{p}hours_per_week"), h, Decimal::ONE, Decimal::from(168), 2);
        }
    }

    fn check_terms(&self, e: &mut Errors) {
        e.opt_text("notes", &self.notes, 2000);
        e.opt("pay_from", &self.pay_from, |d| v::parse_date(d).is_some(), "invalid_date");
        if let Some(p) = &self.pension {
            p.check(e);
        }
        if let Some(s) = &self.eos {
            s.check(v::parse_date(&self.joining_date), e);
        }
        if let Some(t) = &self.air_ticket {
            t.check(e);
        }
    }

    /// The field that says `other` is the same person, employed at the same time: the labour card number or the
    /// Emirates ID. Someone hired again after leaving is a new employment, not a second record.
    fn same_person(&self, other: &Self) -> Option<&'static str> {
        let end = other.end_date.as_deref().and_then(v::parse_date).unwrap_or(Date::MAX);
        self.active_in(v::parse_date(&other.joining_date)?, end)?;
        self.one_person(other)
    }

    /// The same, whenever each was employed.
    fn one_person(&self, other: &Self) -> Option<&'static str> {
        let card = self.person_id.trim_start_matches('0');
        if !card.is_empty() && card == other.person_id.trim_start_matches('0') {
            return Some("person_id");
        }
        (self.emirates_id.is_some() && self.emirates_id == other.emirates_id).then_some("emirates_id")
    }

    pub(crate) fn active_in(&self, start: Date, end: Date) -> Option<(Date, Date)> {
        let join = v::parse_date(&self.joining_date)?;
        let leave = self.end_date.as_deref().and_then(v::parse_date);
        let (from, to) = (join.max(start), leave.map_or(end, |l| l.min(end)));
        (from <= to).then_some((from, to))
    }
}

/// Employer WPS details.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct PayrollSettings {
    /// MOHRE establishment ID (the "Employer Unique ID" of the SCR record), up to 13 digits.
    pub employer_id: String,
    /// CBUAE routing code of the bank the salaries are paid from.
    pub routing_code: String,
    /// Optional reference printed in the SCR record (some banks require one).
    pub reference: Option<String>,
    /// Write an `EVP` record (the variable pay by kind) after each `EDR` with variable pay: some banks' WPS file
    /// guides ask for it, none of the CBUAE's (docs/PAYROLL.md "WPS salary information file"). Off by default.
    pub evp: bool,
    /// Ledger account the salaries are paid from (default 1010 Bank).
    pub payment_account: Option<String>,
    /// Saved column mappings for importing registers from other payroll systems.
    pub import_presets: Vec<import::Preset>,
    /// What the AED 6,000 minimum for UAE nationals is compared with: `basic` (default) or `gross` (basic and fixed
    /// allowances): MOHRE's announcement does not say (docs/PAYROLL.md "Minimum wage for UAE nationals").
    pub minimum_wage_basis: Option<String>,
    /// The hours a week of a full-time contract, which a part-time worker's hours are a share of (default 48, the
    /// Labour Law's maximum: Decree-Law 33/2021 Art. 17(1)).
    pub full_time_hours: Option<Decimal>,
    /// What a day of unused leave is worth in the leave-salary provision: `basic` (default; the basic wage owed for it
    /// at the end of the service, Art. 29(9)) or `gross` (basic and fixed allowances).
    pub leave_salary_basis: Option<String>,
    /// Paying through the bank and the ministry's answers (`bank.rs`), saved on their own route.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bank: Option<bank::Settings>,
}

impl PayrollSettings {
    fn validate(&self) -> AppResult<()> {
        let mut e = Errors::default();
        if !digits(&self.employer_id, 1, 13) {
            e.add("employer_id", if self.employer_id.is_empty() { "required" } else { "invalid" });
        }
        if !digits(&self.routing_code, 9, 9) {
            e.add("routing_code", if self.routing_code.is_empty() { "required" } else { "invalid" });
        }
        e.opt_text("reference", &self.reference, 35);
        if let Some(r) = &self.reference {
            if r.chars().any(|c| c == ',' || c.is_control()) {
                e.add("reference", "invalid");
            }
        }
        e.opt("payment_account", &self.payment_account, |a| digits(a, 4, 6), "invalid");
        e.opt("minimum_wage_basis", &self.minimum_wage_basis, |b| ["basic", "gross"].contains(&b), "invalid");
        e.opt("leave_salary_basis", &self.leave_salary_basis, |b| ["basic", "gross"].contains(&b), "invalid");
        if let Some(h) = self.full_time_hours {
            e.decimal("full_time_hours", h, Decimal::ONE, Decimal::from(168), 2);
        }
        e.finish()
    }

    fn full_time(&self) -> Decimal {
        self.full_time_hours.unwrap_or(Decimal::from(48))
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct RunLine {
    pub employee_id: Uuid,
    pub name: String,
    pub nationality: String,
    pub person_id: String,
    pub routing_code: String,
    pub iban: String,
    pub basic: Decimal,
    /// Contractual fixed monthly pay (basic and fixed allowances).
    pub fixed: Decimal,
    /// The housing, transport and other allowances in `fixed`, which a pension's contribution salary can leave out.
    /// Lines from before have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowances: Option<[Decimal; 3]>,
    /// The pays of a line whose pay changed within its days, each from its first day; `basic`, `fixed` and `allowances`
    /// are then the last one's (`pay`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pay_parts: Vec<pay::Pay>,
    /// Overtime, bonus, commission, `arrears`.
    pub variable: Decimal,
    /// Of `variable`, wages of earlier months that no run paid (`left_unpaid`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub arrears: Vec<Arrears>,
    pub deductions: Decimal,
    /// Unpaid leave days in the period.
    pub leave_days: u32,
    /// Those of them an approved settlement dated and left to this run (`Settlement::unpaid_on`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub settled_on: Vec<String>,
    /// Pay period inside the salary month (shorter for joiners and leavers).
    pub start: String,
    pub end: String,
    /// Imported runs: the fixed pay as the payroll system paid it (already pro rata and net of unpaid
    /// leave), used instead of the computed share.
    pub paid_fixed: Option<Decimal>,
    /// Employer costs on top of pay (e.g. pension contributions), booked as salary cost and accrued.
    pub employer_costs: Decimal,
    /// What approved attendance timesheets added to this line (docs/ATTENDANCE.md "Payroll").
    pub attendance: Option<Applied>,
    /// Typed deductions (docs/PAYROLL.md "Deductions"). `deductions` is their total with the pension share and
    /// attendance's half-pay days; lines from before typed deductions have none, only the total.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deduction_items: Vec<Deduction>,
    /// The loan instalments due when the draft was made, and those taken out by hand: one changed or taken out differs from
    /// them (`draft::typed_deductions`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub offered: Vec<Deduction>,
    /// The month's pension contributions (docs/PAYROLL.md "Pensions").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pension: Option<pension::Contribution>,
    /// Of the employee's pension share, what this pay could not take (Decree-Law 33/2021 Art. 25(2)): the company pays
    /// it for them (1460). Below 0: what this pay gives back of the shares paid so before.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub pension_carried: Decimal,
    /// A part-time worker's hours as a share of a full-time week; none: full time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours_ratio: Option<Decimal>,
    /// A temporary contract of less than a year: no end-of-service gratuity (Executive Regulation Art. 30(2)).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub temporary: bool,
    /// The month's contribution to the savings scheme that replaces gratuity (docs/PAYROLL.md "End-of-service savings
    /// schemes").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheme: Option<provisions::Contribution>,
    /// Unused annual leave paid in cash during the service (Executive Regulation Art. 19(1)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leave_encashment: Option<provisions::Encashment>,
    /// A contractual air ticket paid with the run.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub air_ticket: Decimal,
    /// Gratuity service dates at approval, kept with the salary and working hours.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) service: Option<ServiceDates>,
    /// The leave-salary and air-ticket provisions measured when the run was approved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provision: Option<provisions::Provision>,
    /// Of the provisions the books held from before payroll ran here, what this line's approval counted as its own
    /// (`take_over`): on 2300, 2330 and 2340 already, so it is not booked again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taken_over: Option<provisions::Amounts>,
    /// The employee's tracking dimension values when the line was made (B115): its costs are reported in them.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dims: crate::dimensions::Dims,
}

/// The wage of `month` (`month_key`), paid with a later run or the final settlement: its days and, as the month's own run
/// would have, what the pension fund and the savings scheme are owed for them.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Arrears {
    pub month: String,
    pub start: String,
    pub end: String,
    pub amount: Decimal,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pension: Option<pension::Contribution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheme: Option<provisions::Contribution>,
}

/// Cut to fils: a limit is never rounded up.
fn cut(d: Decimal) -> Decimal {
    d.round_dp_with_strategy(2, rust_decimal::RoundingStrategy::ToZero)
}

fn percent(of: Decimal, pct: i64) -> Decimal {
    cut(of * Decimal::from(pct) / Decimal::ONE_HUNDRED)
}

/// Deduction kinds (Federal Decree-Law No. 33 of 2021, Art. 25(1)): `loan` and `advance` recover an entry of the
/// loan register (`loans.rs`), `absence` is pay not earned, the others come off pay earned within Art. 25's limits.
pub const DEDUCTION_KINDS: &[&str] =
    &["loan", "advance", "absence", "penalty", "overpayment", "damage", "iloe_fine", "other"];

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Deduction {
    pub kind: String,
    pub amount: Decimal,
    /// The loan or advance a `loan` or `advance` instalment recovers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loan_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Deduction {
    /// An unemployment insurance fine without its reference: the note names the MoHRE instruction that collects it
    /// through the WPS or the end-of-service pay (Cabinet Resolution No. 97 of 2022; Ministerial Resolution No. 604 of
    /// 2022, Art. 9(4): docs/PAYROLL.md "Unemployment insurance (ILOE)").
    pub fn unreferenced(&self) -> bool {
        self.kind == "iloe_fine" && self.note.as_deref().is_none_or(|n| n.trim().is_empty())
    }
}

/// Amounts approved timesheets added to a run line, kept so they can be taken back out exactly.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Applied {
    pub timesheets: Vec<Uuid>,
    pub months: Vec<String>,
    /// Overtime, night, rest-day and public-holiday work (added to `variable`).
    pub overtime: Decimal,
    /// Half-pay sick and maternity days (added to `deductions`).
    pub deductions: Decimal,
    /// Unpaid leave and unpaid absence days (added to `leave_days`).
    pub unpaid_days: u32,
    /// Of `unpaid_days`, the sick days past the paid ones: no pay, yet contribution time for a pension (`set_pension`).
    #[serde(skip_serializing_if = "is_zero")]
    pub insured_days: u32,
    /// Timesheets of earlier months are priced at those months' pay, and their unpaid days are in `overpaid` instead of
    /// `unpaid_days`. Lines from before that have this unset.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub by_month: bool,
    /// Pay of earlier months' unpaid and half-pay days, already paid then and taken back (added to `deductions`).
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub overpaid: Decimal,
    /// Those unpaid days: no gratuity service, though not unpaid days of this line's month.
    #[serde(skip_serializing_if = "is_zero")]
    pub overpaid_days: u32,
    /// The dates of `unpaid_days` and `overpaid_days`: whether they are gratuity service depends on when a pension or a
    /// savings scheme took over (`unpaid_in`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unpaid_on: Vec<String>,
    /// What Art. 25's limits left out of `overpaid` (`RunLine::allocate`): shown, to be deducted in later runs.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub unrecovered: Decimal,
    /// The hours behind the amounts, in minutes.
    pub overtime_minutes: u32,
    pub half_pay_days: u32,
    /// Leave days this line counts at another pay than their timesheet was approved with, as sickness or maternity leave
    /// recorded since for earlier days moved them on (`recount`): the day and its pay.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recounted: Vec<(String, crate::attendance::calc::Pay)>,
    /// Pay of such days that earlier months took off and owe after all (added to `variable`).
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub owed: Decimal,
}

impl Applied {
    /// The figures the timesheets give, whatever part of the overpaid wages the line's pay could give back.
    fn figures(&self) -> Applied {
        Applied { overpaid: self.overpaid + self.unrecovered, unrecovered: Decimal::ZERO, ..self.clone() }
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The line of an employee in the approved regular run of `month`.
fn paid_line(runs: &[Run], employee: Uuid, month: Date) -> Option<&RunLine> {
    let mut lines = runs
        .iter()
        .filter(|r| r.status != "draft" && r.kind == "regular" && r.month == month)
        .flat_map(|r| &r.data.lines);
    lines.find(|l| l.employee_id == employee)
}

/// What a line's approved timesheets suggest (Decree-Law 33/2021: overtime Art. 19, holidays Art. 28, sick
/// pay Art. 31, maternity Art. 30). Half-pay days take half a day's wage off, a day being the fixed monthly
/// wage / 30 (the "wage" of those articles includes allowances, unlike the basic wage of overtime).
/// Each month counts at its own pay, the approved run's (the line's where none is here): overtime follows the wage of
/// the hours worked, and an earlier month's unpaid days are pay that month gave too much, unless its run left them
/// unpaid already.
fn suggest(
    line: &RunLine,
    sheets: &[&crate::attendance::Sheet],
    rates: &crate::attendance::calc::Rates,
    runs: &[Run],
) -> Applied {
    let mut a = Applied { by_month: true, ..Default::default() };
    let month = month_bounds(line.period().0).0;
    for s in sheets {
        let t = &s.data.totals;
        let paid = paid_line(runs, line.employee_id, s.month);
        let pay = paid.unwrap_or(line).pay();
        let (basic, fixed) = (pay.basic, pay.fixed());
        a.timesheets.push(s.id);
        a.months.push(month_key(s.month));
        a.overtime += crate::attendance::calc::overtime_pay(t, rates, basic, fixed, s.data.overtime_exempt);
        a.overtime_minutes += t.overtime + t.night + t.rest_day + t.holiday;
        a.half_pay_days += t.half_pay_days;
        a.recounted.extend(s.data.recounted.iter().cloned());
        let half = round2(fixed * Decimal::from(t.half_pay_days) / Decimal::from(60));
        let days = t.unpaid_leave_days + t.absent_days;
        let dates = s.data.days.iter().filter(|d| settlement::unpaid(d)).map(|d| d.date.clone());
        if s.month == month {
            a.deductions += half;
            a.unpaid_days += days;
            let sick =
                |d: &&crate::attendance::calc::DayLine| settlement::unpaid(d) && d.leave.as_deref() == Some("sick");
            a.insured_days += s.data.days.iter().filter(sick).count() as u32;
            a.unpaid_on.extend(dates);
            continue;
        }
        // Days typed on that month's run, not brought by a timesheet.
        let typed = paid.map_or(0, |l| l.leave_days.saturating_sub(l.attendance.as_ref().map_or(0, |x| x.unpaid_days)));
        let days = days.saturating_sub(typed);
        let month_days = Decimal::from(month_bounds(s.month).1.day());
        a.overpaid += half + round2(fixed * Decimal::from(days) / month_days);
        a.overpaid_days += days;
        a.unpaid_on.extend(dates.skip(typed as usize));
    }
    a
}

/// Adds the difference on days of `taken`, the timesheets `others` took, whose pay is another now than those runs
/// counted: 15 sick days of a service year are paid in full, 30 half and the rest not, from its first day (Decree-Law
/// 33/2021 Art. 31(3)), so sickness recorded later for earlier days moves the later ones on. At the pay of the month the
/// day is of, like the other days of months already paid.
// shortcut: an unpaid day paid after all stays out of the gratuity's service; count it again once leave of a paid month
// is cancelled in practice.
fn recount<'a>(
    a: &mut Applied,
    line: &RunLine,
    taken: &[crate::attendance::Sheet],
    others: impl Iterator<Item = &'a Run> + Clone,
    runs: &[Run],
) {
    use crate::attendance::calc::Pay;
    // What the last run to look at the day counted, a draft being the last of all; else its timesheet.
    let counted = |day: &str| {
        let lines = others.clone().flat_map(|r| r.data.lines.iter().map(move |l| (r, l)));
        let mine = lines.filter(|(_, l)| l.employee_id == line.employee_id);
        let told = mine.filter_map(|(r, l)| {
            let pay = l.attendance.as_ref()?.recounted.iter().find(|(d, _)| d == day)?.1;
            Some(((r.status == "draft", r.approved()), pay))
        });
        told.max_by_key(|(when, _)| *when).map(|(_, pay)| pay)
    };
    for s in taken.iter().filter(|s| s.employee_id == line.employee_id) {
        let (mut half, mut unpaid) = (0, 0);
        for (day, now) in &s.data.recounted {
            let was = counted(day).or_else(|| s.data.days.iter().find(|d| d.date == *day)?.leave_pay);
            if was == Some(*now) {
                continue;
            }
            let more = |pay: Pay| i32::from(*now == pay) - i32::from(was == Some(pay));
            (half, unpaid) = (half + more(Pay::Half), unpaid + more(Pay::Unpaid));
            a.recounted.push((day.clone(), *now));
            if *now == Pay::Unpaid {
                a.unpaid_on.push(day.clone());
            }
        }
        let fixed = paid_line(runs, line.employee_id, s.month).unwrap_or(line).pay().fixed();
        let month_days = Decimal::from(month_bounds(s.month).1.day());
        let back = round2(fixed * Decimal::from(half) / Decimal::from(60) + fixed * Decimal::from(unpaid) / month_days);
        a.overpaid += back.max(Decimal::ZERO);
        a.owed -= back.min(Decimal::ZERO);
        a.half_pay_days += half.max(0).unsigned_abs();
        a.overpaid_days += unpaid.max(0).unsigned_abs();
    }
}

impl RunLine {
    fn period(&self) -> (Date, Date) {
        let start = v::parse_date(&self.start).expect("validated run line");
        let end = v::parse_date(&self.end).expect("validated run line");
        (start, end)
    }

    /// Service cutoff and basic wage at enrolment, including externally paid contributions
    /// (Cabinet Resolution 96/2023 Art. 5(3)). Read only the terms sealed with this line.
    fn savings(&self) -> Option<(Date, Option<Decimal>)> {
        if let Some(s) = &self.scheme {
            return Some((v::parse_date(&s.from).expect("validated scheme"), s.basic));
        }
        self.service?.savings.filter(|(from, _)| *from <= self.period().1)
    }

    pub fn days(&self) -> u32 {
        let (s, e) = self.period();
        ((e - s).whole_days() + 1) as u32
    }

    /// Fixed pay for the days worked: pro rata to the calendar days of the month, minus unpaid leave.
    pub fn fixed_paid(&self) -> Decimal {
        if let Some(paid) = self.paid_fixed {
            return paid;
        }
        let (s, e) = self.period();
        let month_days = Decimal::from(month_bounds(s).1.day());
        let paid_days = Decimal::from(self.days().saturating_sub(self.leave_days));
        round2(self.fixed_over(s, e) * paid_days / (month_days * Decimal::from(self.days())))
    }

    pub fn gross(&self) -> Decimal {
        self.fixed_paid() + self.variable + self.extras()
    }

    /// Encashed leave and an air ticket paid with the run: out of their provisions, not salary cost.
    pub fn extras(&self) -> Decimal {
        self.leave_encashment.as_ref().map_or(Decimal::ZERO, |x| x.amount) + self.air_ticket
    }

    pub fn net(&self) -> Decimal {
        self.gross() - self.deductions
    }

    fn typed(&self, kinds: &[&str]) -> Decimal {
        self.deduction_items.iter().filter(|d| kinds.contains(&d.kind.as_str())).map(|d| d.amount).sum()
    }

    /// The pension contributions of its own days and of the earlier months it pays, each with its first and last day.
    fn contributions(&self) -> impl Iterator<Item = (&str, &str, &pension::Contribution)> {
        let own = self.pension.iter().map(|c| (self.start.as_str(), self.end.as_str(), c));
        own.chain(self.arrears.iter().filter_map(|a| Some((a.start.as_str(), a.end.as_str(), a.pension.as_ref()?))))
    }

    /// Its savings-scheme contributions, likewise.
    fn savings_owed(&self) -> impl Iterator<Item = (&str, &str, &provisions::Contribution)> {
        let own = self.scheme.iter().map(|c| (self.start.as_str(), self.end.as_str(), c));
        own.chain(self.arrears.iter().filter_map(|a| Some((a.start.as_str(), a.end.as_str(), a.scheme.as_ref()?))))
    }

    /// The wages of earlier months in its variable pay.
    fn arrears_paid(&self) -> Decimal {
        self.arrears.iter().map(|a| a.amount).sum()
    }

    /// The employee's pension share, owed to the fund (2310).
    pub fn pension_share(&self) -> Decimal {
        self.contributions().map(|c| c.2.employee).sum()
    }

    /// What pay is reduced by for the pension: the share, less what is carried forward, or with what is given back.
    pub fn pension_employee(&self) -> Decimal {
        self.pension_share() - self.pension_carried
    }

    /// Spreads what Art. 25 lets this pay give among the deductions worked out here: the pension share as far as half
    /// the wage goes (the fund is owed it in full either way), then, beside the deductions entered, the overpaid wages
    /// timesheets take back and last the shares the company paid for the employee before (`owed`). What does not fit is
    /// carried (`pension_carried`) or shown (`Applied.unrecovered`). `benefits`: see `room`.
    fn allocate(&mut self, owed: Decimal, benefits: Decimal) {
        let within = |x: Decimal, room: Decimal| x.min(room).max(Decimal::ZERO);
        let half = percent(self.wage_due() - benefits, 50) + benefits;
        let (share, overpaid) = (self.pension_share(), self.attendance.as_ref().map(|a| a.figures().overpaid));
        // A contribution the settlement takes back is below 0 and comes back whole.
        self.pension_carried = share - share.min(half.max(Decimal::ZERO));
        self.set_overpaid(Decimal::ZERO);
        self.set_overpaid(within(overpaid.unwrap_or_default(), self.room("overpayment", benefits)));
        self.pension_carried -= within(owed, self.room("pension", benefits));
        self.recompute();
    }

    fn set_overpaid(&mut self, now: Decimal) {
        if let Some(a) = &mut self.attendance {
            (a.overpaid, a.unrecovered) = (now, a.overpaid + a.unrecovered - now);
        }
        self.recompute();
    }

    /// What Federal Decree-Law No. 33 of 2021, Art. 25, still lets a deduction of `kind` take beside those on the line
    /// (below 0: they are above it): together at most half the wage (25(2)), overpaid wages 20% (25(1)(b)), penalties
    /// 5% (25(1)(f)), damage five days' wage a month (25(1)(h)). Pay not earned is no deduction from the wage. The
    /// limits are the wage's: the end-of-service `benefits` in a final settlement's pay are free for what is owed
    /// (Art. 51(7)), so they carry what the limits leave out. A pension share given back is no wage either: it was withheld
    /// from the wages overpaid.
    fn room(&self, kind: &str, benefits: Decimal) -> Decimal {
        let wage = self.wage_due() - benefits;
        let given_back = (-self.pension_employee()).max(Decimal::ZERO);
        let limits = [
            ("overpayment", self.typed(&["overpayment"]) + self.overpaid(), percent(wage, 20) + given_back),
            ("penalty", self.typed(&["penalty"]), percent(wage, 5)),
            ("damage", self.typed(&["damage"]), cut(self.pay().fixed() * Decimal::from(5) / Decimal::from(30))),
        ];
        let all = percent(wage, 50) + benefits - (self.deductions - self.not_earned());
        let own = limits.iter().find(|l| l.0 == kind);
        let others: Decimal =
            limits.iter().filter(|l| l.0 != kind).map(|(_, taken, most)| (taken - most).max(Decimal::ZERO)).sum();
        own.map_or(all, |(_, taken, most)| all.min(most - taken + benefits - others))
    }

    /// Pay of earlier months' unpaid days that approved timesheets take back.
    fn overpaid(&self) -> Decimal {
        self.attendance.as_ref().map_or(Decimal::ZERO, |a| a.overpaid)
    }

    /// A line from before typed deductions has their total only: kept as one `other` deduction.
    fn itemise(&mut self) {
        let total = self.deductions;
        self.recompute();
        if total > self.deductions {
            let rest = Deduction { kind: "other".into(), amount: total - self.deductions, ..Default::default() };
            self.deduction_items.push(rest);
        }
    }

    /// Takes the figures of approved timesheets back out.
    fn take_attendance(&mut self) {
        if let Some(old) = self.attendance.take() {
            self.variable = (self.variable - old.overtime - old.owed).max(Decimal::ZERO);
            self.deductions = (self.deductions - old.deductions - old.overpaid).max(Decimal::ZERO);
            self.leave_days = self.leave_days.saturating_sub(old.unpaid_days);
        }
    }

    fn add_attendance(&mut self, a: Applied) {
        self.variable += a.overtime + a.owed;
        self.deductions += a.deductions + a.overpaid;
        self.leave_days += a.unpaid_days;
        self.attendance = Some(a);
    }

    /// Loan and advance instalments recovered (credited to 1460).
    pub fn recovered(&self) -> Decimal {
        self.typed(&["loan", "advance"])
    }

    /// Pay not earned, taken off as a deduction: absence and attendance's half-pay sick days.
    fn not_earned(&self) -> Decimal {
        self.typed(&["absence"]) + self.attendance.as_ref().map_or(Decimal::ZERO, |a| a.deductions)
    }

    /// The wage due for the period: the base of Art. 25's limits and of the WPS 85% test.
    pub fn wage_due(&self) -> Decimal {
        self.gross() - self.not_earned()
    }

    /// `deductions` from its parts, after a typed deduction, the pension or attendance changed.
    fn recompute(&mut self) {
        let typed: Decimal = self.deduction_items.iter().map(|d| d.amount).sum();
        let attendance = self.attendance.as_ref().map_or(Decimal::ZERO, |a| a.deductions + a.overpaid);
        self.deductions = round2(typed + self.pension_employee() + attendance);
    }

    fn within_art25(&self, benefits: Decimal) -> bool {
        ["", "overpayment", "penalty", "damage"].iter().all(|k| self.room(k, benefits) >= Decimal::ZERO)
    }

    /// Ministerial Resolution No. 340 of 2026, Art. 2(2): a worker transferred less than 85% of the wage due counts as
    /// unpaid; lawful deductions explain a gap down to 85%, no further.
    pub fn under_85(&self, transferred: Decimal) -> bool {
        transferred < self.wage_due() * Decimal::from(85) / Decimal::ONE_HUNDRED
    }

    /// The SIF's variable pay (`sif_amounts().1`) by the `EVP` record's columns: housing, conveyance, medical, annual
    /// passage, overtime, all other allowances, leave encashment. Fixed allowances are fixed pay, so the first three
    /// stay 0. Deductions come off the variable part as in `sif_amounts`: off other pay first, then overtime, the
    /// ticket and encashed leave.
    pub fn evp_amounts(&self) -> [Decimal; 7] {
        let overtime = round2(self.attendance.as_ref().map_or(Decimal::ZERO, |a| a.overtime));
        let overtime = overtime.min(round2(self.variable)).max(Decimal::ZERO);
        let encashed = round2(self.leave_encashment.as_ref().map_or(Decimal::ZERO, |x| x.amount));
        // Below 0 the deductions are a pension share given back: other pay.
        let given_back = (-self.deductions).max(Decimal::ZERO);
        let mut parts = [round2(self.variable) - overtime + given_back, overtime, round2(self.air_ticket), encashed];
        let mut left = self.deductions.max(Decimal::ZERO);
        for p in parts.iter_mut() {
            let off = left.min(*p);
            (*p, left) = (*p - off, left - off);
        }
        let z = Decimal::ZERO;
        [z, z, z, parts[2], parts[1], parts[0], parts[3]]
    }

    /// The SIF has no deduction field: deductions come off the variable part (encashed leave and a ticket included)
    /// first, then the fixed.
    pub fn sif_amounts(&self) -> (Decimal, Decimal) {
        let variable = self.variable + self.extras();
        (
            self.fixed_paid() - (self.deductions - variable).max(Decimal::ZERO),
            (variable - self.deductions).max(Decimal::ZERO),
        )
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct RunData {
    pub lines: Vec<RunLine>,
    /// Existing approvals measured the regular provision before every settlement of the month.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub provisions_by_date: bool,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    pub paid_on: Option<String>,
    pub paid_by: Option<String>,
    /// Ledger account the run was paid from, kept so a later change of the payroll account moves no old payment.
    pub paid_from: Option<String>,
    /// "imported" when the run came from an external payroll system's register.
    pub source: Option<String>,
    /// Unemployment insurance fines withheld are owed to the Ministry (2500). Runs approved without this mark took them off
    /// the salary cost.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub fines_owed: bool,
    /// A final settlement run: the leaver's end-of-service entitlements (`settlement.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settlement: Option<settlement::Settlement>,
    /// Approved below the minimum wage for UAE nationals, with the approver's reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum_wage_override: Option<Override>,
    /// What was left of the provisions the books held from before payroll ran here once this approval took over what its
    /// employees have earned (`take_over`): nobody's, named and never released by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_over: Option<provisions::Amounts>,
    /// The bank line matched as the run's payment (`settle_bank`) and the payment it replaced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bank: Option<BankPayment>,
    /// Salaries the bank returned, and their payment again (`payroll_return` matches).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub returns: Vec<Returned>,
    /// When its WPS file was first downloaded: it may be paid with that file, so it is never sent through the bank as
    /// well (`bank::submit`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sif_at: Option<String>,
    /// Whether a settlement's approval set the employee's end date (it was open); unset on settlements approved without
    /// that record, and on every other run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<bool>,
    /// The approvals taken back (`reopen`), the oldest first, with what each had given out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub taken_back: Vec<reopen::TakenBack>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Override {
    pub by: String,
    pub at: String,
    pub reason: String,
    pub employees: Vec<Uuid>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct BankPayment {
    pub line: Uuid,
    /// The payment date and account before the match moved them; `None`: the match marked the run paid.
    pub before: Option<(String, String)>,
    /// Older matches implicitly reimbursed claims. Undo must still reverse that effect.
    pub salary_only: bool,
}

/// A bank line of a salary returned (`amount` > 0: back in 2200, owed again) or paid again (< 0).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Returned {
    pub line: Uuid,
    pub employee_id: Uuid,
    pub date: String,
    pub account: String,
    pub amount: Decimal,
}

#[derive(Clone)]
struct Run {
    id: Uuid,
    month: Date,
    status: String,
    /// `regular` (one a month) or `settlement` (a leaver's final settlement, off-cycle).
    kind: String,
    data: RunData,
    /// The version this copy was read at: a save over a newer one is a conflict.
    updated_at: OffsetDateTime,
}

const RUN_COLUMNS: &str = "id, month, status, kind, data, updated_at";

impl Run {
    fn check_revision(&self, revision: &str) -> AppResult<()> {
        if revision != rfc3339(self.updated_at) {
            return Err(AppError::conflict("run_changed", "Reload and review the changed payroll run"));
        }
        Ok(())
    }

    fn to_json(&self) -> Value {
        let (gross, deductions, net) = totals(&self.data.lines);
        let sum = |f: fn(&pension::Contribution) -> Decimal| {
            round2(self.data.lines.iter().flat_map(|l| l.contributions().map(|c| f(c.2))).sum())
        };
        json!({
            "id": self.id, "month": month_key(self.month), "status": self.status, "kind": self.kind,
            "updated_at": rfc3339(self.updated_at),
            "lines": self.data.lines.iter().map(|l| {
                let mut o = serde_json::to_value(l).expect("serialises");
                o.as_object_mut().expect("line").remove("service");
                o["days"] = json!(l.days());
                o["fixed_paid"] = json!(l.fixed_paid());
                o["gross"] = json!(l.gross());
                o["net"] = json!(l.net());
                o
            }).collect::<Vec<_>>(),
            "totals": { "employees": self.data.lines.len(), "gross": gross, "deductions": deductions, "net": net,
                        "pension_employee": sum(|p| p.employee), "pension_employer": sum(|p| p.employer),
                        "pension_government": sum(|p| p.government) },
            "approved_by": self.data.approved_by, "approved_at": self.data.approved_at,
            "paid_on": self.data.paid_on, "paid_by": self.data.paid_by, "paid_from": self.data.paid_from, "source": self.data.source,
            "employer_costs": round2(self.data.lines.iter().map(|l| l.employer_costs).sum()),
            "due_on": self.due_on().to_string(), "late_days": self.late_days(), "under_85": self.under_85(),
            "wps_ratio": self.wps_ratio(Decimal::ZERO),
            "settlement": self.data.settlement, "minimum_wage_override": self.data.minimum_wage_override,
            "bank_line": self.data.bank.as_ref().map(|b| b.line), "returns": self.data.returns,
            "sif_at": self.data.sif_at, "taken_back": self.data.taken_back,
            "taken_over": self.taken_over(), "left_over": self.data.left_over,
        })
    }

    /// When it was approved.
    fn approved(&self) -> Option<OffsetDateTime> {
        let at = self.data.approved_at.as_deref()?;
        OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).ok()
    }

    /// What messages to owners and admins call it.
    fn label(&self) -> String {
        let month = month_key(self.month);
        match self.data.settlement.as_ref().and(self.data.lines.first()) {
            Some(l) => format!("The final settlement of {} ({month})", l.name),
            None => format!("The pay run of {month}"),
        }
    }

    /// What its approval took over of the provisions made before payroll ran here.
    fn taken_over(&self) -> Option<provisions::Amounts> {
        let lines = self.data.lines.iter().filter_map(|l| l.taken_over);
        lines.fold(provisions::Amounts::default(), |a, b| a + b).some()
    }

    fn summary(&self) -> Value {
        let (gross, deductions, net) = totals(&self.data.lines);
        json!({ "id": self.id, "month": month_key(self.month), "status": self.status, "kind": self.kind,
                "employees": self.data.lines.len(), "gross": gross, "deductions": deductions, "net": net,
                "paid_on": self.data.paid_on, "source": self.data.source, "due_on": self.due_on().to_string(), "late_days": self.late_days(),
                "name": self.data.settlement.as_ref().and_then(|_| self.data.lines.first()).map(|l| &l.name) })
    }

    /// When the pay is due: a month's wages on the 1st of the next month (Ministerial Resolution No. 340 of 2026),
    /// a final settlement within 14 days of the contract's end, 10 for a death (Decree-Law 33/2021 Arts. 53, 15).
    fn due_on(&self) -> Date {
        match &self.data.settlement {
            Some(s) => s.due_on(),
            None => month_bounds(self.month).1.next_day().expect("valid date"),
        }
    }

    /// The day the run's pay is booked: the month end, or a settlement's last day.
    fn booked_on(&self) -> Date {
        match &self.data.settlement {
            Some(s) => s.last_day(),
            None => month_bounds(self.month).1,
        }
    }

    /// What the bank returned of an employee's pay and nobody paid again yet.
    fn returned(&self, employee: Uuid) -> Decimal {
        self.data.returns.iter().filter(|x| x.employee_id == employee).map(|x| x.amount).sum()
    }

    /// The day `employee` had what the run pays them: its payment, or their returned salary paid again; `None` while it
    /// is owed.
    fn paid_to(&self, employee: Uuid) -> Option<Date> {
        if self.status != "paid" || !self.returned(employee).is_zero() {
            return None;
        }
        let again = self.data.returns.iter().filter(|x| x.employee_id == employee && x.amount < Decimal::ZERO);
        let days = self.data.paid_on.iter().chain(again.map(|x| &x.date));
        days.filter_map(|d| v::parse_date(d)).max()
    }

    /// What the run still owes its employees: all of it until it is paid, then the salaries the bank returned.
    fn outstanding(&self) -> Decimal {
        match self.status == "paid" {
            true => round2(self.data.returns.iter().map(|x| x.amount).sum()),
            false => totals(&self.data.lines).2,
        }
    }

    /// Paid, with no returned salary left to pay again.
    fn all_paid(&self) -> bool {
        self.status == "paid" && self.outstanding().is_zero()
    }

    /// Days the last payment came after the due date, a returned salary paid again included (0 when on time or not paid
    /// yet).
    fn late_days(&self) -> i64 {
        let again = self.data.returns.iter().filter(|x| x.amount < Decimal::ZERO && self.all_paid()).map(|x| &x.date);
        let last = self.data.paid_on.iter().chain(again).filter_map(|d| v::parse_date(d)).max();
        last.map_or(0, |p| (p - self.due_on()).whole_days().max(0))
    }

    /// What a line transfers: its net pay, less what came back from the bank.
    fn transferred(&self, l: &RunLine) -> Decimal {
        l.net() - self.returned(l.employee_id)
    }

    /// Employees transferred less than 85% of the wage due.
    fn under_85(&self) -> Vec<Uuid> {
        let lines = self.data.lines.iter().filter(|_| self.kind == "regular");
        lines.filter(|l| l.under_85(self.transferred(l))).map(|l| l.employee_id).collect()
    }

    /// The establishment's own test (Ministerial Resolution No. 340 of 2026, Art. 2(1)): what a regular run transfers (is
    /// to transfer, until it is paid), as a percentage of the wages due, cut to two decimals; at least 85 is compliant.
    /// `left_out`: the wages of the month it does not hold (`left_unpaid`).
    fn wps_ratio(&self, left_out: Decimal) -> Option<Decimal> {
        let due = self.data.lines.iter().map(RunLine::wage_due).sum::<Decimal>() + left_out;
        let paid: Decimal = self.data.lines.iter().map(|l| self.transferred(l)).sum();
        (self.kind == "regular" && due > Decimal::ZERO).then(|| cut(paid * Decimal::ONE_HUNDRED / due))
    }

    /// The lines as the salary file and the funds' schedules state them: a settlement's with the days its salary pays,
    /// not the whole last month, whose other days are the regular run's.
    fn salary_lines(&self) -> Vec<RunLine> {
        let mut lines = self.data.lines.clone();
        if let Some(s) = &self.data.settlement {
            for l in &mut lines {
                l.leave_days = 0;
                if let Some((from, to)) = s.salary_period() {
                    (l.start, l.end, l.leave_days) = (from.to_string(), to.to_string(), s.unpaid_between(from, to));
                }
            }
        }
        lines
    }
}

fn totals(lines: &[RunLine]) -> (Decimal, Decimal, Decimal) {
    let gross: Decimal = lines.iter().map(RunLine::gross).sum();
    let deductions: Decimal = lines.iter().map(|l| l.deductions).sum();
    (round2(gross), round2(deductions), round2(gross - deductions))
}

// ---------------------------------------------------------------------------
// Dates and gratuity
// ---------------------------------------------------------------------------

/// First and last day of the month containing `d`.
pub fn month_bounds(d: Date) -> (Date, Date) {
    let first = d.replace_day(1).expect("day 1 exists");
    let next = if first.month() == Month::December {
        Date::from_calendar_date(first.year() + 1, Month::January, 1)
    } else {
        Date::from_calendar_date(first.year(), first.month().next(), 1)
    }
    .expect("valid date");
    (first, next.previous_day().expect("valid date"))
}

fn month_key(d: Date) -> String {
    format!("{:04}-{:02}", d.year(), u8::from(d.month()))
}

fn parse_month(s: &str) -> Option<Date> {
    v::parse_date(&format!("{s}-01"))
}

fn uae_now() -> OffsetDateTime {
    OffsetDateTime::now_utc().to_offset(time::macros::offset!(+4))
}

/// Days from `joining` to `as_of`, both counted, less the unpaid days.
fn service_days(joining: Date, as_of: Date, unpaid_days: u32) -> i64 {
    ((as_of - joining).whole_days() + 1 - i64::from(unpaid_days)).max(0)
}

/// 21 days' `basic` for each of the first five years and 30 for each further one, up to two years of `wage`, unrounded.
fn accrued(basic: Decimal, wage: Decimal, days: i64) -> Decimal {
    let years = Decimal::from(days) / Decimal::from(365);
    let five = Decimal::from(5);
    let day_wage = basic / Decimal::from(30);
    let amount =
        day_wage * (Decimal::from(21) * years.min(five) + Decimal::from(30) * (years - five).max(Decimal::ZERO));
    amount.min(wage * Decimal::from(24))
}

/// End-of-service gratuity earned between `joining` and `as_of` (inclusive), minus unpaid leave days, pro rata from the
/// first day; whether it is due is `gratuity_due`'s. `basic` and `wage` are what the employee is paid a month. A part-time
/// worker's are their hours' share of the full-time ones, so what they give is the share of the full-time gratuity the
/// Executive Regulation (Cabinet Resolution No. 1 of 2022) Art. 30(1) asks for. The cap is two years of the wage with
/// its allowances (Decree-Law 33/2021 Arts. 1, 51(6); DIFC Employment Law Art. 66(2)).
/// Returns (years of service, amount).
pub fn gratuity(basic: Decimal, wage: Decimal, joining: Date, as_of: Date, unpaid_days: u32) -> (Decimal, Decimal) {
    let days = service_days(joining, as_of, unpaid_days);
    (round2(Decimal::from(days) / Decimal::from(365)), round2(accrued(basic, wage.max(basic), days)))
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct Employee {
    pub(crate) id: Uuid,
    pub(crate) data: EmployeeData,
}

impl Employee {
    /// Named by a tool: its id, or part of its name.
    fn named(&self, who: &str) -> bool {
        let who = who.to_lowercase();
        self.id.to_string() == who || self.data.name.to_lowercase().contains(&who)
    }

    /// The record as Payroll edits it, whose pay can be a change still to come (`coming_pay`): `fixed_monthly` and the
    /// insurance category are today's. `next_pay_from`: the first day of a change saved without one. `updated_at`: the
    /// version an edit sends back (`unchanged`).
    fn to_json(&self, runs: &[Run], updated_at: OffsetDateTime) -> Value {
        let today = crate::invoices::today();
        let now = self.data.on(today);
        let mut o = serde_json::to_value(&self.data).expect("serialises");
        o.as_object_mut().expect("employee").remove("legacy_service");
        o["id"] = json!(self.id);
        o["updated_at"] = json!(rfc3339(updated_at));
        o["fixed_monthly"] = json!(now.fixed());
        o["coming_pay"] = json!(
            self.data.coming(today).map(|from| json!({ "from": from.to_string(), "fixed_monthly": self.data.fixed() }))
        );
        o["next_pay_from"] = json!(pay::prepared(runs, self.id, &self.data.joining_date).to_string());
        o["payroll_ready"] = json!(self.data.validate().is_ok());
        o["off_payroll"] = json!(self.data.off_payroll);
        let (category, premium) = iloe_category(now.basic);
        o["iloe"] = json!({ "category": category, "monthly_premium": premium });
        o
    }
}

/// The unemployment insurance (ILOE) category of a basic wage and its monthly premium: A up to AED 16,000 (AED 5),
/// B above (AED 10) (Cabinet Resolution No. 97 of 2022). The premium is the employee's to pay.
pub fn iloe_category(basic: Decimal) -> (&'static str, Decimal) {
    if basic <= Decimal::from(16_000) { ("A", Decimal::from(5)) } else { ("B", Decimal::from(10)) }
}

pub(crate) async fn load_employees(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Employee>> {
    load_employees_in(&st.db, ctx).await
}

/// The employees, in a transaction that keeps every other writer of an employee's identity waiting
/// (`ensure_one_person`). Taken before any employee row is locked.
pub(crate) async fn lock_people(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Vec<Employee>> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("employee_identity:{}", ctx.id))
        .execute(&mut *conn)
        .await?;
    load_employees_in(conn, ctx).await
}

/// Refuses an employee whose labour card number or Emirates ID another current employee has (`taken`): the same person
/// entered twice is paid twice. An edit of two records that are already double passes, so that one can be ended.
pub(crate) fn ensure_one_person(all: &[Employee], id: Option<Uuid>, data: &EmployeeData) -> AppResult<()> {
    let before = all.iter().find(|e| Some(e.id) == id);
    for other in all.iter().filter(|e| Some(e.id) != id) {
        let Some(field) = data.same_person(&other.data) else { continue };
        if before.is_none_or(|b| b.data.same_person(&other.data).is_none()) {
            return Err(AppError::field(field, "taken"));
        }
    }
    Ok(())
}

/// Whether two lines pay one person (labour card number or Emirates ID) for the same days.
fn pays_twice(lines: &[RunLine], employees: &[Employee]) -> bool {
    let mut days: Vec<(bool, &str, Date, Date)> = Vec::new();
    for l in lines {
        let (from, to) = l.period();
        let eid = employees.iter().find(|e| e.id == l.employee_id).and_then(|e| e.data.emirates_id.as_deref());
        for (card, id) in [(true, l.person_id.trim_start_matches('0')), (false, eid.unwrap_or_default())] {
            if !id.is_empty() {
                days.push((card, id, from, to));
            }
        }
    }
    days.sort_unstable();
    days.windows(2).any(|w| (w[0].0, w[0].1) == (w[1].0, w[1].1) && w[1].2 <= w[0].3)
}

async fn load_employees_in(db: impl sqlx::PgExecutor<'_>, ctx: &CompanyCtx) -> AppResult<Vec<Employee>> {
    Ok(load_versions(db, ctx, None).await?.into_iter().map(|(e, _)| e).collect())
}

/// The employees (`id`: one of them), each with when it was last changed.
async fn load_versions(
    db: impl sqlx::PgExecutor<'_>,
    ctx: &CompanyCtx,
    id: Option<Uuid>,
) -> AppResult<Vec<(Employee, OffsetDateTime)>> {
    let rows = sqlx::query(
        "SELECT id, data, updated_at FROM employees WHERE company_id = $1 AND ($2::uuid IS NULL OR id = $2) \
         ORDER BY created_at",
    )
    .bind(ctx.id)
    .bind(id)
    .fetch_all(db)
    .await?;
    let mut all = rows
        .iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            let data = open_doc(&ctx.dek, "employees", id, r.get::<Vec<u8>, _>("data").as_slice())?;
            Ok((Employee { id, data }, r.get("updated_at")))
        })
        .collect::<AppResult<Vec<_>>>()?;
    all.sort_by_key(|(e, _)| e.data.name.to_lowercase());
    Ok(all)
}

/// Refuses an edit made from another version of the employee than the one stored (`read`: its `updated_at`; none sent: the
/// last write wins). Payroll and People edit the same record. Locks its row, after `lock_people`.
pub(crate) async fn unchanged(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    read: &Option<String>,
) -> AppResult<()> {
    let Some(read) = v::version(read)? else { return Ok(()) };
    let now: OffsetDateTime =
        sqlx::query_scalar("SELECT updated_at FROM employees WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(conn)
            .await?
            .ok_or_else(AppError::not_found)?;
    if now != read {
        return Err(employee_changed());
    }
    Ok(())
}

pub(crate) fn employee_changed() -> AppError {
    AppError::conflict("employee_changed", "This employee was changed meanwhile; reload it")
}

pub(crate) async fn load_employee(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Employee> {
    let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM employees WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    Ok(Employee { id, data: open_doc(&ctx.dek, "employees", id, &data)? })
}

fn decode_run(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<Run> {
    let id: Uuid = r.get("id");
    Ok(Run {
        id,
        month: r.get("month"),
        status: r.get("status"),
        kind: r.get("kind"),
        data: open_doc(&ctx.dek, "payroll_runs", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        updated_at: r.get("updated_at"),
    })
}

async fn load_runs(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Run>> {
    load_runs_in(&st.db, ctx).await
}

async fn load_runs_in<'e>(db: impl sqlx::PgExecutor<'e>, ctx: &CompanyCtx) -> AppResult<Vec<Run>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE company_id = $1 ORDER BY month DESC, kind, created_at"
    )))
    .bind(ctx.id)
    .fetch_all(db)
    .await?;
    rows.iter().map(|r| decode_run(ctx, r)).collect()
}

/// What each employee's pay and employer costs came to in the approved and paid runs of the months in `[from, to]`,
/// `(employee, month, amount)` (Corporate Tax: a Qualifying Free Zone Person's salaries per emirate). Empty for a
/// member who does not see payroll totals, as the books leave payroll out for them.
pub(crate) async fn cost_by_employee(
    st: &AppState,
    ctx: &CompanyCtx,
    from: Date,
    to: Date,
) -> AppResult<Vec<(Uuid, Date, Decimal)>> {
    if !ctx.payroll_totals {
        return Ok(Vec::new());
    }
    let runs = load_runs(st, ctx).await?;
    Ok(runs
        .iter()
        .filter(|r| r.status != "draft" && r.month >= from && r.month <= to)
        .flat_map(|r| {
            r.data.lines.iter().map(move |l| (l.employee_id, r.month, l.gross() - l.extras() + l.employer_costs))
        })
        .collect())
}

/// What annual leave balances need from payroll (`attendance`).
pub(crate) struct LeaveFacts {
    pub full_time: Decimal,
    /// Days approved and paid runs encashed, per employee, with the day they are booked on.
    pub encashed: std::collections::HashMap<Uuid, Vec<(Date, Decimal)>>,
    /// Unpaid days of the runs' lines per employee: the month, all of them, and those the line's timesheets brought.
    pub unpaid: std::collections::HashMap<Uuid, Vec<(Date, u32, u32)>>,
}

/// `approving`: a run about to be approved, whose unpaid days count already (it takes off what it encashes itself).
pub(crate) async fn leave_facts(st: &AppState, ctx: &CompanyCtx, approving: Option<Uuid>) -> AppResult<LeaveFacts> {
    let full_time = load_settings(st, ctx).await?.full_time();
    let mut facts = LeaveFacts { full_time, encashed: Default::default(), unpaid: Default::default() };
    for r in load_runs(st, ctx).await? {
        let approved = r.status != "draft";
        if !approved && approving != Some(r.id) {
            continue;
        }
        if let Some(s) = r.data.settlement.as_ref().filter(|_| approved) {
            facts.encashed.entry(s.employee_id).or_default().push((r.booked_on(), s.leave_days));
        }
        for l in &r.data.lines {
            if let Some(x) = l.leave_encashment.as_ref().filter(|_| approved) {
                facts.encashed.entry(l.employee_id).or_default().push((r.booked_on(), x.days));
            }
            if l.leave_days > 0 {
                let brought = l.attendance.as_ref().map_or(0, |a| a.unpaid_days);
                facts.unpaid.entry(l.employee_id).or_default().push((r.month, l.leave_days, brought));
            }
        }
    }
    Ok(facts)
}

/// Every run line with its month (first day) and the run's status, for custom reports. Admins only.
pub(crate) async fn report_lines(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Date, String, RunLine)>> {
    ctx.require(Role::Admin)?;
    Ok(load_runs(st, ctx)
        .await?
        .into_iter()
        .flat_map(|r| r.data.lines.into_iter().map(move |l| (r.month, r.status.clone(), l)))
        .collect())
}

/// The month of run `id` (`2026-11`), which names it in a refusal elsewhere.
pub(crate) async fn run_month(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<String> {
    Ok(month_key(load_run(st, ctx, id).await?.month))
}

async fn load_run(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<Run> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE id = $1 AND company_id = $2"
    )))
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    decode_run(ctx, &r)
}

/// Saves a run that was `from` when loaded. A run replaced or changed meanwhile (an import replacing a
/// draft, a second approval, an edit saved while it was being approved) is a conflict, never a silent success.
async fn save_run(st: &AppState, ctx: &CompanyCtx, run: &Run, from: &str) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    save_run_in(&mut tx, ctx, run, from).await?;
    tx.commit().await?;
    Ok(())
}

async fn save_run_in(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    run: &Run,
    from: &str,
) -> AppResult<OffsetDateTime> {
    sqlx::query_scalar(
        "UPDATE payroll_runs SET status = $3, data = $4, updated_at = greatest(now(), updated_at + interval '1 microsecond') \
         WHERE id = $1 AND company_id = $2 AND status = $5 AND updated_at = $6 RETURNING updated_at",
    )
    .bind(run.id)
    .bind(ctx.id)
    .bind(&run.status)
    .bind(seal_doc(&ctx.dek, "payroll_runs", run.id, &run.data))
    .bind(from)
    .bind(run.updated_at)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::conflict("run_changed", "Reload and review the changed payroll run"))
}

/// A claim changes a draft's reviewed reimbursements. Lock both runs in payroll order so
/// transfers in opposite directions cannot deadlock and invalidate both previews atomically.
pub(crate) async fn change_reimbursement(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    from: Option<Uuid>,
    to: Option<(Uuid, Uuid)>,
) -> AppResult<()> {
    let mut ids: Vec<_> = from.into_iter().chain(to.map(|(run, _)| run)).collect();
    ids.sort_unstable();
    ids.dedup();
    for id in ids {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE payroll_runs SET updated_at = greatest(now(), updated_at + interval '1 microsecond') \
             WHERE id = $1 AND company_id = $2 RETURNING {RUN_COLUMNS}"
        )))
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| AppError::field("run_id", "not_found"))?;
        let run = decode_run(ctx, &row)?;
        if run.status != "draft" {
            return Err(AppError::conflict("not_draft", "Only a draft payroll run can take or give back a claim"));
        }
        if let Some((target, employee)) = to
            && id == target
            && !run.data.lines.iter().any(|l| l.employee_id == employee)
        {
            return Err(AppError::field("employee_id", "not_in_run"));
        }
    }
    Ok(())
}

/// The run with the expense claims it reimburses (paid with it, outside the WPS file).
async fn run_json(st: &AppState, ctx: &CompanyCtx, run: &Run) -> AppResult<Value> {
    let mut j = run.to_json();
    let claims = crate::claims::for_run(st, ctx, run.id).await?;
    let total: Decimal = claims.iter().filter_map(|c| c["amount"].as_str()?.parse::<Decimal>().ok()).sum();
    j["reimbursements"] = json!(claims);
    j["totals"]["reimbursements"] = json!(round2(total));
    // Before the WPS file: lines whose IBAN the bank did not confirm as the employee's (docs/PAYROLL.md).
    let lines: Vec<(Uuid, &str)> = run.data.lines.iter().map(|l| (l.employee_id, l.iban.as_str())).collect();
    j["iban_warnings"] = json!(crate::verification::iban_warnings(st, ctx, "employee", &lines).await?);
    j["bank_file"] = bank::for_run(st, ctx, run).await?;
    if run.kind == "regular" && run.status != "draft" {
        let (runs, employees) = (load_runs(st, ctx).await?, load_employees(st, ctx).await?);
        let row = |(e, l): (&Employee, RunLine)| json!({ "employee_id": e.id, "name": e.data.name, "amount": l.fixed_paid() });
        j["left_unpaid"] = left_unpaid(run, &runs, &employees, &Default::default()).into_iter().map(row).collect();
    }
    if run.status == "approved" {
        let employees = load_employees(st, ctx).await?;
        if j["bank_file"].is_null() || j["bank_file"]["status"] == "rejected" {
            let stale = stale_details(run, &employees).into_iter();
            j["details_changed"] = json!(stale.map(|(_, e)| e.id).collect::<Vec<_>>());
        }
        // What stands in the way of taking the approval back, and the first day the bank may pay it.
        let runs = load_runs(st, ctx).await?;
        let later = reopen::counted_on_by(run, &runs, &pension::rehired(&employees));
        j["later_run"] = json!(later.map(Run::summary));
        j["payable_from"] = json!(loans::payable_from(st, ctx, run).await?.map(|d| d.to_string()));
    }
    if run.status == "draft" && run.kind == "regular" {
        let (mut runs, employees) = (load_runs(st, ctx).await?, load_employees(st, ctx).await?);
        j["left_out"] = left_out_json(&employees, &runs, run.month);
        let outdated = Box::pin(draft::outdated(st, ctx, run, &runs, &employees)).await?.into_iter();
        let row = |(e, why): (&Employee, &str)| json!({ "employee_id": e.id, "name": e.data.name, "why": why });
        let mut outdated: Vec<Value> = outdated.map(row).collect();
        // What approval would refuse on its lines, seen while there is time to correct it.
        let mut e = Errors::default();
        if !imported(run) {
            let suggested = attendance_suggestions(st, ctx, run, &runs).await?;
            let applied = |id: Uuid| run.data.lines.iter().find(|l| l.employee_id == id)?.attendance.as_ref();
            let row = |(id, a): (Uuid, Applied)| {
                let changed = applied(id).is_none_or(|x| x.figures() != a.figures());
                json!({ "employee_id": id, "suggested": a, "changed": changed })
            };
            j["attendance"] = json!(suggested.into_iter().map(row).collect::<Vec<_>>());
            for i in stale_attendance(st, ctx, run, &runs).await? {
                e.add(format!("lines.{i}.attendance"), "attendance_changed");
            }
        }
        let loans = loans::load(st, ctx, None).await?;
        loans::check(&loans, &runs, run, &mut e);
        for (i, _) in line_problems(run, &runs, &employees, &load_settings(st, ctx).await?, &mut e) {
            e.add(format!("lines.{i}"), "below_emirati_minimum_wage");
        }
        if !imported(run) {
            let row = |(e, a): (&Employee, Arrears)| json!({ "employee_id": e.id, "name": e.data.name, "month": a.month, "amount": a.amount });
            let on = |id: Uuid, a: &Arrears| {
                let line = run.data.lines.iter().find(|l| l.employee_id == id);
                line.is_some_and(|l| l.arrears.iter().all(|x| x.month != a.month))
            };
            let owed = arrears(run.month, &runs, &employees, &Default::default()).into_iter();
            let owed = owed.filter(|(e, a)| on(e.id, a));
            j["arrears"] = owed.map(row).collect();
            runs.retain(|r| r.id != run.id);
            outdated.extend(draft::instalments(run, &runs, &loans).into_iter().map(
                |(l, why, due)| json!({ "employee_id": l.employee_id, "name": l.name, "why": why, "amount": due }),
            ));
        }
        j["outdated"] = json!(outdated);
        j["problems"] = json!(e.0.into_iter().collect::<BTreeMap<_, _>>());
    }
    Ok(j)
}

/// A settlement would pay `days` an approved run counted already.
fn paid_by_run(run: &Run, (from, to): (Date, Date)) -> AppError {
    let message = format!(
        "The approved pay run of {} already counted {from} to {to}, paid or unpaid: a settlement never pays them again",
        month_key(run.month)
    );
    AppError::conflict("salary_paid_by_run", message)
}

/// Adds what the law or another run refuses on the lines of a regular run, and returns those of UAE nationals below the
/// minimum wage, which an approver can accept with a reason: `(line, employee)`.
fn line_problems(
    run: &Run,
    runs: &[Run],
    employees: &[Employee],
    settings: &PayrollSettings,
    e: &mut Errors,
) -> Vec<(usize, Uuid)> {
    let basis = settings.minimum_wage_basis.as_deref().unwrap_or("basic");
    let mut below = Vec::new();
    for (i, l) in run.data.lines.iter().enumerate() {
        if l.leave_encashment.is_some() && settled(runs, l.employee_id).is_some() {
            e.add(format!("lines.{i}.leave_encashment_days"), "exceeds_leave_balance");
        }
        // Unpaid days typed here that a later month's run took back already, by the timesheet that dates them.
        let typed = l.leave_days.saturating_sub(l.attendance.as_ref().map_or(0, |a| a.unpaid_days));
        if typed > 0 && taken_back_later(runs, l.employee_id, run.month) {
            e.add(format!("lines.{i}.leave_days"), "taken_by_later_run");
        }
        // Another run gave the shares back since this draft was saved.
        if -l.pension_carried > pension_owed(runs, l.employee_id, run.booked_on()) {
            e.add(format!("lines.{i}.deductions"), "exceeds_balance");
        }
        if !l.within_art25(Decimal::ZERO) {
            e.add(format!("lines.{i}.deductions"), "exceeds_legal_limit");
        }
        let employee = employees.iter().find(|x| x.id == l.employee_id);
        if !imported(run) && employee.is_some_and(|x| needs_dates(l, &x.data)) {
            e.add(format!("lines.{i}.leave_days"), "unpaid_days_need_dates");
        }
        let joining = employee.and_then(|x| v::parse_date(&x.data.joining_date));
        if below_emirati_minimum(l, joining, run.month, basis) {
            below.push((i, l.employee_id));
        }
    }
    below
}

/// Whether an approved run of a later month took back unpaid days of `month`.
fn taken_back_later(runs: &[Run], employee: Uuid, month: Date) -> bool {
    let later = runs.iter().filter(|r| r.status != "draft" && r.month > month).flat_map(|r| &r.data.lines);
    let days = later.filter(|l| l.employee_id == employee).filter_map(|l| l.attendance.as_ref());
    days.flat_map(|a| &a.unpaid_on).filter_map(|d| v::parse_date(d)).any(|d| month_bounds(d).0 == month)
}

/// An imported run pays what the external payroll system paid (`paid_fixed`, net of its unpaid leave): attendance
/// is not added to it, or unpaid days would reach the WPS file and the gratuity without reducing the pay.
fn imported(run: &Run) -> bool {
    run.data.source.as_deref() == Some("imported")
}

/// The sealed register covers each employee's month, even if a local timesheet is approved later.
fn imported_months(runs: &[Run]) -> HashSet<(Uuid, Date)> {
    runs.iter().filter(|r| imported(r)).flat_map(|r| r.data.lines.iter().map(|l| (l.employee_id, r.month))).collect()
}

fn check_attendance(lines: &[RunLine], covered: &HashSet<(Uuid, Date)>) -> AppResult<()> {
    for l in lines {
        if let Some(a) = &l.attendance
            && a.months.iter().filter_map(|m| parse_month(m)).any(|m| covered.contains(&(l.employee_id, m)))
        {
            return Err(AppError::conflict(
                "attendance_in_run",
                "A register and another pay run cover the same attendance. Remove the duplicate timesheet first.",
            ));
        }
    }
    Ok(())
}

/// The approved timesheets none of `runs` took and no register covers, their leave days at the pay of now, and those an
/// approved run took (`recount`). A draft paid nothing yet: it counts its own again before it is approved
/// (`stale_attendance`).
fn unclaimed<'a>(
    sheets: Vec<crate::attendance::Sheet>,
    runs: impl Iterator<Item = &'a Run> + Clone,
) -> (Vec<crate::attendance::Sheet>, Vec<crate::attendance::Sheet>) {
    let lines = runs.clone().flat_map(|r| r.data.lines.iter().map(move |l| (r, l)));
    let covered: HashSet<(Uuid, Date)> =
        lines.clone().filter(|(r, _)| imported(r)).map(|(r, l)| (l.employee_id, r.month)).collect();
    // Whether the run that took it is approved.
    let taken: HashMap<Uuid, bool> = lines
        .filter_map(|(r, l)| Some((r.status != "draft", l.attendance.as_ref()?)))
        .flat_map(|(approved, a)| a.timesheets.iter().map(move |id| (*id, approved)))
        .collect();
    let sheets = sheets.into_iter().filter(|s| !covered.contains(&(s.employee_id, s.month)));
    let (mut theirs, free): (Vec<_>, Vec<_>) = sheets.partition(|s| taken.contains_key(&s.id));
    theirs.retain(|s| taken[&s.id]);
    (free.into_iter().map(crate::attendance::Sheet::current).collect(), theirs)
}

/// Per employee of a draft run, what their approved timesheets up to the run's month suggest, leaving out the
/// timesheets another of `runs` took. Nothing is added until an admin applies it.
async fn attendance_suggestions(
    st: &AppState,
    ctx: &CompanyCtx,
    run: &Run,
    runs: &[Run],
) -> AppResult<Vec<(Uuid, Applied)>> {
    let (sheets, rates) = crate::attendance::approved_until(st, ctx, run.month).await?;
    if sheets.is_empty() {
        return Ok(Vec::new());
    }
    let others = runs.iter().filter(|r| r.id != run.id);
    let (sheets, theirs) = unclaimed(sheets, others.clone());
    Ok(run
        .data
        .lines
        .iter()
        .filter_map(|l| {
            let mine: Vec<_> = sheets.iter().filter(|s| s.employee_id == l.employee_id).collect();
            let mut suggested = suggest(l, &mine, &rates, runs);
            recount(&mut suggested, l, &theirs, others.clone(), runs);
            if mine.is_empty() && suggested.recounted.is_empty() {
                return None;
            }
            let mut with = l.clone();
            with.take_attendance();
            with.add_attendance(suggested);
            with.allocate(Decimal::ZERO, Decimal::ZERO);
            Some((l.employee_id, with.attendance?))
        })
        .collect())
}

/// The lines whose timesheets would count otherwise now than when they were added: the run of an earlier month was
/// approved at another pay since, or the overtime rates changed. Approval pays only figures that were reviewed.
async fn stale_attendance(st: &AppState, ctx: &CompanyCtx, run: &Run, runs: &[Run]) -> AppResult<Vec<usize>> {
    if run.data.lines.iter().all(|l| l.attendance.is_none()) {
        return Ok(Vec::new());
    }
    let (sheets, rates) = crate::attendance::approved_until(st, ctx, run.month).await?;
    let others = runs.iter().filter(|r| r.id != run.id);
    let (sheets, theirs) = unclaimed(sheets, others.clone());
    let stale = |l: &RunLine| {
        l.attendance.as_ref().is_some_and(|a| {
            let mine: Vec<_> = sheets.iter().filter(|s| a.timesheets.contains(&s.id)).collect();
            let mut now = suggest(l, &mine, &rates, runs);
            // What other leave recorded since changes is another suggestion, unless the line counted some already.
            if !a.recounted.is_empty() {
                recount(&mut now, l, &theirs, others.clone(), runs);
            }
            now.figures() != a.figures()
        })
    };
    Ok(run.data.lines.iter().enumerate().filter(|(_, l)| stale(l)).map(|(i, _)| i).collect())
}

/// Whether a payroll run took this approved timesheet's figures (it is then not reopened).
/// Locks every run until the caller's transaction ends, so `post_attendance` waits for a reopening (and the
/// reverse): ordered as it locks them.
pub(crate) async fn uses_timesheet(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, sheet: Uuid) -> AppResult<bool> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE company_id = $1 ORDER BY id FOR SHARE"
    )))
    .bind(ctx.id)
    .fetch_all(conn)
    .await?;
    for r in &rows {
        let run = decode_run(ctx, r)?;
        if run.data.lines.iter().filter_map(|l| l.attendance.as_ref()).any(|a| a.timesheets.contains(&sheet)) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<PayrollSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT payroll_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|e| open_doc(&ctx.dek, "companies-payroll", ctx.id, &e)).transpose().map(Option::unwrap_or_default)
}

/// Changes the settings under the company row's lock: the WPS details and the import presets are saved on
/// separate routes, and neither may overwrite a change the other made meanwhile.
async fn update_settings(
    st: &AppState,
    ctx: &CompanyCtx,
    change: impl FnOnce(&mut PayrollSettings),
) -> AppResult<PayrollSettings> {
    let mut tx = ctx.begin(&st.db).await?;
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT payroll_enc FROM companies WHERE id = $1 FOR NO KEY UPDATE")
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
    let mut s: PayrollSettings =
        enc.map(|e| open_doc(&ctx.dek, "companies-payroll", ctx.id, &e)).transpose()?.unwrap_or_default();
    change(&mut s);
    sqlx::query("UPDATE companies SET payroll_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "companies-payroll", ctx.id, &s))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(s)
}

/// The unpaid days of a line that its timesheets, or a settlement, dated up to `by`: of its own month, or of earlier ones.
fn dated(l: &RunLine, own: bool, by: Date) -> u32 {
    let month = month_bounds(l.period().0).0;
    let dates = l.attendance.iter().flat_map(|a| &a.unpaid_on).chain(&l.settled_on).filter_map(|d| v::parse_date(d));
    dates.filter(|d| (*d >= month) == own && *d <= by).count() as u32
}

/// Unpaid days of a line's own month up to `until`, by their dates. Of those without one (typed on the run, or some of the
/// timesheets' excused) as many count as cannot all have fallen after it: days taken off a service need their basis.
fn own_unpaid(l: &RunLine, until: Date) -> u32 {
    let (start, end) = l.period();
    if until >= end {
        return l.leave_days;
    }
    if until < start {
        return 0;
    }
    let (before, all) = (dated(l, true, until), dated(l, true, Date::MAX));
    let after = all - before;
    let kept = l.leave_days.min(all);
    let free_after = ((end - until).whole_days() as u32).saturating_sub(after);
    kept.saturating_sub(after) + (l.leave_days - kept).saturating_sub(free_after)
}

/// Days of a line up to `until` that are not gratuity service (Decree-Law 33/2021 Art. 51(4)): the unpaid ones of its
/// month and those of earlier months its timesheets dated. `until` is the last working day, or the day before a pension or a
/// savings scheme covers the employee (`gratuity_terms`).
fn unpaid_in(l: &RunLine, until: Date) -> u32 {
    own_unpaid(l, until) + dated(l, false, until)
}

/// The same as a line's own terms had it when it was approved, for the provision (`provisions::Held::accrue`): where a
/// pension or a savings scheme covered the employee, only days dated before the cover count.
fn not_service(l: &RunLine) -> u32 {
    match before_cover(l) {
        Some(by) => dated(l, true, by).min(l.leave_days) + dated(l, false, by),
        None if covered(l) => 0,
        None => unpaid_in(l, Date::MAX),
    }
}

/// The day before a pension or a savings scheme took over from the gratuity, on a line's own terms.
fn before_cover(l: &RunLine) -> Option<Date> {
    let end = l.period().1;
    let covers = [l.savings().map(|(from, _)| from), l.service.and_then(|s| s.insured_from)];
    let first = covers.into_iter().flatten().filter(|from| *from <= end).min()?;
    Some(first.previous_day().expect("valid date"))
}

/// Whether unpaid days typed without dates on a line can have fallen on either side of the day a pension or a savings scheme
/// took over from the gratuity: those before it are no service, those after it change nothing.
fn needs_dates(l: &RunLine, e: &EmployeeData) -> bool {
    let (start, end) = l.period();
    let covers = e.service().into_iter().flat_map(|s| [s.insured_from, s.savings.map(|(from, _)| from)]).flatten();
    covers.min().is_some_and(|from| start < from && from <= end)
        && !e.pension_only()
        && !l.temporary
        && l.leave_days > dated(l, true, Date::MAX)
}

/// Pension shares the company paid for an employee whose pay could not carry them that pay booked on `on` can give
/// back: what is owed then, and no more than what every later run leaves owed (runs can be approved out of order).
fn pension_owed(runs: &[Run], employee: Uuid, on: Date) -> Decimal {
    let mut moves: Vec<(Date, Decimal)> = runs
        .iter()
        .filter(|r| r.status != "draft")
        .flat_map(|r| r.data.lines.iter().map(move |l| (r.booked_on(), l)))
        .filter(|(_, l)| l.employee_id == employee && !l.pension_carried.is_zero())
        .map(|(day, l)| (day, l.pension_carried))
        .collect();
    moves.sort_by_key(|&(day, carried)| (day, -carried));
    let (before, later): (Vec<_>, Vec<_>) = moves.into_iter().partition(|(day, _)| *day <= on);
    let mut owed: Decimal = before.iter().map(|m| m.1).sum();
    let mut least = owed;
    for (_, carried) in later {
        owed += carried;
        least = least.min(owed);
    }
    least.max(Decimal::ZERO)
}

/// The last day of gratuity service up to `until` with a savings scheme too: the day before the scheme started
/// (`provisions::Eos`); and the basic wage that gratuity is valued on (the last one until the scheme starts).
pub(crate) fn gratuity_terms(d: &EmployeeData, until: Date) -> (Date, Decimal) {
    let end = service_end(d, until);
    match d.eos.as_ref().filter(|s| s.from() <= until) {
        Some(s) => (end.min(s.from().previous_day().expect("valid date")), s.basic.unwrap_or(d.basic)),
        None => (end, d.basic),
    }
}

/// The last day of gratuity service up to `until`: the day before a pension insures the employee instead
/// (`pension::Pension.gratuity`), from the later of the joining day and the day first insured.
pub(crate) fn service_end(d: &EmployeeData, until: Date) -> Date {
    d.service().map_or(until, |dates| dates.before_pension(until))
}

/// The gratuity due to an employee whose service ends on `until`: (years it counts, amount, unpaid days left out of them).
/// `waiting`: unpaid days no run counted yet. The one year of service it asks for is the whole time with the employer,
/// also where a savings scheme or a pension took over within it (Decree-Law 33/2021 Art. 51(2)-(3); DIFC Employment Law
/// Art. 66(1): "before or after" the scheme starts); the amount counts the days before that (Cabinet Resolution 96/2023
/// Art. 5(3)). UAE nationals have a pension instead (Art. 51(1)).
fn gratuity_due(e: &Employee, joining: Date, until: Date, runs: &[Run], waiting: &[Date]) -> (Decimal, Decimal, u32) {
    let data = e.data.on(until);
    let (end, basic) = gratuity_terms(&data, until);
    let unpaid = |by: Date| -> u32 {
        let approved = runs.iter().filter(|r| r.status != "draft").flat_map(|r| &r.data.lines);
        approved.filter(|l| l.employee_id == e.id).map(|l| unpaid_in(l, by)).sum::<u32>()
            + waiting.iter().filter(|d| **d <= by).count() as u32
    };
    let left_out = unpaid(end);
    let (years, amount) = gratuity(basic, data.fixed(), joining, end, left_out);
    let due = !e.data.pension_only() && service_days(joining, until, unpaid(until)) >= 365;
    (years, if due { amount } else { round2(Decimal::ZERO) }, left_out)
}

/// The days a regular run and a settlement cannot both have; `None`: they stand beside each other. A salary after the final
/// month is never due. In the final month the settlement only pays its last salary_days, leaving earlier days for the
/// regular run (Labour Law Arts. 26, 53): never a day the run counted, paid or unpaid. The unpaid and half-pay days the
/// settlement dated are left out of the run (`salary_period`, `settled_half_pay`).
fn overlaps_salary(regular: &Run, settlement: &RunData) -> Option<(Date, Date)> {
    let s = settlement.settlement.as_ref()?;
    let l = regular.data.lines.iter().find(|l| regular.kind == "regular" && l.employee_id == s.employee_id)?;
    let ((from, to), (first, last)) = (l.period(), (month_bounds(s.last_day()).0, s.last_day()));
    if regular.month > last {
        return Some((from, to));
    }
    // A register's line can hold no salary at all.
    let counted = !l.fixed_paid().is_zero() || l.leave_days > 0;
    let both = s.salary_period().map(|(a, b)| (a.max(from), b.min(to))).filter(|(a, b)| counted && a <= b);
    let paid = l.days().saturating_sub(l.leave_days);
    let missed = match regular.month < first {
        true => l.leave_days < s.unpaid_between(from, to),
        false => {
            !l.fixed_paid().is_zero()
                && paid + s.salary_days + s.unpaid_between(first, last) > settlement.lines[0].days() + s.overpaid_days
        }
    };
    let half_pay = settled_half_pay(s, l).is_some_and(|d| l.typed(&["absence"]) < d.amount);
    both.or((missed || half_pay).then_some((from, to)))
}

/// Half of each half-pay day an approved settlement left to the run of its month (`Settlement.half_pay_on`).
fn settled_half_pay(s: &settlement::Settlement, l: &RunLine) -> Option<Deduction> {
    let (from, to) = l.period();
    let days = settlement::between(&s.half_pay_on, from, to);
    (days > 0).then(|| Deduction {
        kind: "absence".into(),
        amount: round2(l.pay().fixed() * Decimal::from(days) / Decimal::from(60)),
        loan_id: None,
        note: Some(settlement::HALF_PAY_NOTE.into()),
    })
}

/// The days of a month a regular run pays an employee, and the unpaid ones among them that their approved settlement
/// dated; `None` when it leaves nothing to pay, or an approved run paid the month as arrears. A last month all unpaid is
/// the settlement's, with its contributions.
fn salary_period(e: &Employee, runs: &[Run], start: Date, end: Date) -> Option<(Date, Date, u32)> {
    let (from, mut to) = e.data.active_in(start, end)?;
    let month = month_key(start);
    let mut lines = runs.iter().filter(|r| r.status != "draft").flat_map(|r| &r.data.lines);
    if lines.any(|l| l.employee_id == e.id && l.arrears.iter().any(|a| a.month == month)) {
        return None;
    }
    let (mut unpaid, mut earlier) = (0, false);
    if let Some(s) = settled(runs, e.id).and_then(|r| r.data.settlement.as_ref()) {
        to = to.min(s.salary_period().map_or(s.last_day(), |(paid, _)| paid.previous_day().expect("valid date")));
        (unpaid, earlier) = (s.unpaid_between(from, to), end < s.last_day());
    }
    (from <= to && (earlier || i64::from(unpaid) <= (to - from).whole_days())).then_some((from, to, unpaid))
}

/// Who worked in the month of the approved regular run `run` and was registered only after its approval, each with the line
/// it would have had: no run pays it, unless an approved later one does as `RunLine::arrears`. A register pays whom the
/// other payroll system paid, and somebody who joined in a month no run was made here for was paid another way until then.
fn left_unpaid<'a>(
    run: &Run,
    runs: &[Run],
    employees: &'a [Employee],
    terms: &provisions::Terms,
) -> Vec<(&'a Employee, RunLine)> {
    let Some(approved) = run.approved().filter(|_| run.kind == "regular" && run.status != "draft" && !imported(run))
    else {
        return Vec::new();
    };
    let (start, end) = month_bounds(run.month);
    // The id tells when the record was made (UUID version 7).
    let late = |e: &Employee| {
        let made = e.id.get_timestamp().and_then(|t| {
            let (seconds, nanos) = t.to_unix();
            OffsetDateTime::from_unix_timestamp_nanos(i128::from(seconds) * 1_000_000_000 + i128::from(nanos)).ok()
        });
        made.is_some_and(|at| at > approved)
    };
    let ran = |month: Date| {
        let mut made = runs.iter().filter(|r| r.kind == "regular" && r.status != "draft" && !imported(r));
        made.any(|r| r.month == month)
    };
    let joined_here = |e: &Employee| v::parse_date(&e.data.joining_date).is_some_and(|d| ran(month_bounds(d).0));
    let line = |e: &Employee| {
        let (from, to, unpaid) = salary_period(e, runs, start, end)?;
        Some(RunLine { leave_days: unpaid, ..new_line(e, from, to, terms) })
    };
    (employees.iter())
        .filter(|e| !e.data.off_payroll && late(e) && joined_here(e) && e.data.validate().is_ok())
        .filter(|e| run.data.lines.iter().all(|l| l.employee_id != e.id))
        .filter_map(|e| Some((e, line(e).filter(|l| l.fixed_paid() > Decimal::ZERO)?)))
        .collect()
}

/// The wages of the year's earlier months a run of `month` can pay `employees` as arrears (`left_unpaid`).
fn arrears<'a>(
    month: Date,
    runs: &[Run],
    employees: &'a [Employee],
    terms: &provisions::Terms,
) -> Vec<(&'a Employee, Arrears)> {
    let earlier = runs.iter().filter(|r| r.month < month && (month - r.month).whole_days() <= 366);
    let mut out: Vec<_> = earlier
        .flat_map(|r| {
            let of = month_key(r.month);
            // The contribution salary kept for a year is that year's own.
            let (full_time, temporary) = (terms.full_time, terms.temporary.clone());
            let own = provisions::Terms { full_time, temporary, ..Default::default() };
            let terms = if r.month.year() == month.year() { terms } else { &own };
            left_unpaid(r, runs, employees, terms).into_iter().map(move |(e, l)| {
                let (month, amount) = (of.clone(), l.fixed_paid());
                let RunLine { start, end, pension, scheme, .. } = l;
                (e, Arrears { month, start, end, amount, pension, scheme })
            })
        })
        .collect();
    out.sort_by(|a, b| a.1.month.cmp(&b.1.month));
    out
}

/// A line of an employee a pension insures instead of gratuity.
fn covered(l: &RunLine) -> bool {
    l.pension.as_ref().is_some_and(|p| !p.gratuity)
        || l.service.and_then(|s| s.insured_from).is_some_and(|from| from <= l.period().1)
}

/// The approved or paid final settlement of an employee: their gratuity is paid, the provision released.
fn settled(runs: &[Run], employee: Uuid) -> Option<&Run> {
    runs.iter().find(|r| r.status != "draft" && r.data.settlement.as_ref().is_some_and(|s| s.employee_id == employee))
}

/// An approved final settlement ended the service on its last day and paid it out: new dates that put service after it
/// would leave somebody at work whom no run pays and no second settlement settles. An edit that keeps the dates passes.
fn ensure_not_settled(runs: &[Run], id: Uuid, before: &EmployeeData, after: &EmployeeData) -> AppResult<()> {
    if (&before.joining_date, &before.end_date) == (&after.joining_date, &after.end_date) {
        return Ok(());
    }
    let end = after.end_date.as_deref().and_then(v::parse_date).unwrap_or(Date::MAX);
    match settled(runs, id).map(Run::booked_on).filter(|last| end > *last) {
        Some(last) => Err(AppError::conflict(
            "employee_settled",
            format!(
                "The final settlement paid this service out to {last}. If the person stays or comes back, keep these \
                 dates and add them as a new employee from their first day after it"
            ),
        )),
        None => Ok(()),
    }
}

/// `ensure_not_settled` for People, whose profile holds the same dates. In the transaction that holds the employee's row.
pub(crate) async fn check_service_dates(
    conn: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    before: &EmployeeData,
    after: &EmployeeData,
) -> AppResult<()> {
    ensure_not_settled(&load_runs_in(conn, ctx).await?, id, before, after)
}

/// Who a run of the month from `start` to `end` leaves out, in part or whole, because an approved final settlement ended
/// their service before the end date they have now: `(id, name, last day settled)`.
fn left_out_settled<'a>(employees: &'a [Employee], runs: &[Run], start: Date, end: Date) -> Vec<(Uuid, &'a str, Date)> {
    let staff = employees.iter().filter(|e| !e.data.off_payroll);
    let after = |e: &'a Employee| {
        let (_, to) = e.data.active_in(start, end)?;
        let last = settled(runs, e.id)?.booked_on();
        (last < to).then_some((e.id, e.data.name.as_str(), last))
    };
    staff.filter_map(after).collect()
}

fn left_out_json(employees: &[Employee], runs: &[Run], month: Date) -> Value {
    let (start, end) = month_bounds(month);
    let all = left_out_settled(employees, runs, start, end).into_iter();
    json!(
        all.map(|(id, name, last)| json!({ "employee_id": id, "name": name, "last_day": last.to_string() }))
            .collect::<Vec<_>>()
    )
}

// ---------------------------------------------------------------------------
// Operations shared by routes and tools
// ---------------------------------------------------------------------------

async fn create_run(st: &AppState, ctx: &CompanyCtx, month: &str) -> AppResult<Run> {
    ctx.require(Role::Admin)?;
    let first = parse_month(month).ok_or_else(|| AppError::field("month", "invalid"))?;
    let (start, end) = month_bounds(first);
    // Approval books the month at its end: a run for a filed or closed month could never be approved.
    crate::filings::ensure_books_open(&st.db, ctx.id, [end]).await?;
    let lines = draft::lines(st, ctx, &load_runs(st, ctx).await?, start).await?.0;
    let (id, data) = (Uuid::now_v7(), RunData { lines, ..Default::default() });
    let mut tx = ctx.begin(&st.db).await?;
    keep_employees(&mut tx, ctx, &data.lines.iter().map(|l| l.employee_id).collect::<Vec<_>>()).await?;
    let updated_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO payroll_runs (id, company_id, month, status, data) VALUES ($1, $2, $3, 'draft', $4) \
         ON CONFLICT (company_id, month) WHERE kind = 'regular' DO NOTHING RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(start)
    .bind(seal_doc(&ctx.dek, "payroll_runs", id, &data))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::conflict("run_exists", "A payroll run for this month already exists"))?;
    tx.commit().await?;
    let run = Run { id, month: start, status: "draft".into(), kind: "regular".into(), data, updated_at };
    ctx.audit(&st.db, "payroll.run_created", json!({ "run_id": run.id, "month": month_key(start) })).await;
    Ok(run)
}

/// A run line for an employee's days `from`..`to` of a month, with the month's pension or savings-scheme
/// contributions and the terms its gratuity follows.
fn new_line(e: &Employee, from: Date, to: Date, terms: &provisions::Terms) -> RunLine {
    let parts = e.data.pays_in(from, to);
    let pay = parts.last().cloned().expect("a pay");
    let mut l = RunLine {
        employee_id: e.id,
        name: e.data.name.clone(),
        nationality: e.data.nationality.clone(),
        person_id: e.data.person_id.clone(),
        routing_code: e.data.routing_code.clone(),
        iban: e.data.iban.clone(),
        basic: pay.basic,
        fixed: pay.fixed(),
        allowances: Some([pay.housing, pay.transport, pay.other_allowances]),
        pay_parts: if parts.len() > 1 { parts } else { Vec::new() },
        start: from.to_string(),
        end: to.to_string(),
        hours_ratio: terms.ratio(&e.data),
        temporary: terms.temporary.contains(&e.id),
        dims: e.data.dims.clone(),
        ..Default::default()
    };
    set_pension(&mut l, e, terms);
    l
}

/// The pension contributions of the line's days from the day the employee is insured, from their insurance as it
/// is now; none for a month all on unpaid leave, which is no contribution time (Decree-Law 33/2021 Arts. 30(2), 33). Sick days
/// are, also unpaid ones (Decree-Law 57/2023 Art. 6(1)). The savings-scheme contribution is owed whatever the leave (DIFC
/// Employment Law Art. 66(8)(a)). Both of the pay on the line, whatever the employee is paid since.
fn set_pension(l: &mut RunLine, e: &Employee, terms: &provisions::Terms) {
    let (start, end) = l.period();
    // Lines from before the allowances were kept on them follow the employee.
    let data = if l.allowances.is_some() { e.data.paid_as(l) } else { e.data.on(end) };
    let typed = data.pension.as_ref().is_some_and(|p| p.salary.is_some());
    let counted = l.pension.take().filter(|c| typed && c.typed);
    let sick = l.attendance.as_ref().is_some_and(|a| a.insured_days > 0);
    l.pension = terms
        .pension(e)
        .filter(|_| sick || l.leave_days < l.days())
        .and_then(|p| p.counting(counted.as_ref()).for_salary(&data, start, end, month_bounds(end).1))
        .map(|c| pension::Contribution { typed, ..c });
    l.scheme = provisions::contribution(&data, start, end);
}

/// The lines of a regular run of `month` for people hired again within it: their records owe its contribution once, in the
/// order they were hired, each what its pay owes and no more than the approved `runs` and the records before leave.
fn once(lines: &mut [RunLine], runs: &[Run], month: Date, terms: &provisions::Terms) {
    for e in &terms.rehired {
        let Some(records) = terms.records(e, month).filter(|r| r[0].id == e.id) else { continue };
        let mut left = pension::Left::new(&records, runs, month);
        for r in records {
            let Some(l) = lines.iter_mut().find(|l| l.employee_id == r.id) else { continue };
            set_pension(l, r, terms);
            l.pension = left.take(r, l.pension.take());
            l.allocate(pension_owed(runs, r.id, month_bounds(month).1), Decimal::ZERO);
        }
    }
}

/// Keeps other approvals, and approvals taken back, waiting until the transaction ends.
async fn lock_approvals(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, run: &Run) -> AppResult<()> {
    // Use attendance's run lock order, then serialize across months with the same employee locks
    // as leave changes. Read service dates and approved runs only once those approvals have committed.
    sqlx::query("SELECT id FROM payroll_runs WHERE company_id = $1 AND month = $2 ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .bind(run.month)
        .execute(&mut *conn)
        .await?;
    let staff: Vec<_> = run.data.lines.iter().map(|l| l.employee_id).collect();
    sqlx::query("SELECT id FROM employees WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
        .bind(ctx.id)
        .bind(&staff)
        .execute(&mut *conn)
        .await?;
    // One approval at a time: two could each take over the same provisions of the opening entry (`take_over`).
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("payroll_approval:{}", ctx.id))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Approves a draft: the deductions within the Labour Law's limits, loan instalments consented and within the loan,
/// UAE nationals paid the minimum wage unless the approver overrides it with a reason (audited). A final
/// settlement ends the employment on its last day.
async fn approve_run(
    st: &AppState,
    ctx: &CompanyCtx,
    id: Uuid,
    revision: Option<&str>,
    wage_override: Option<String>,
) -> AppResult<Run> {
    ctx.require(Role::Admin)?;
    let mut run = load_run(st, ctx, id).await?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be approved"));
    }
    run.check_revision(revision.ok_or_else(|| AppError::field("updated_at", "required"))?)?;
    crate::filings::ensure_books_open(&st.db, ctx.id, [run.booked_on()]).await?;
    let mut tx = ctx.begin(&st.db).await?;
    lock_approvals(&mut tx, ctx, &run).await?;
    let runs = load_runs(st, ctx).await?;
    let employees = load_employees(st, ctx).await?;
    if imported(&run) {
        let covered = imported_months(std::slice::from_ref(&run));
        for other in &runs {
            check_attendance(&other.data.lines, &covered)?;
        }
    } else {
        check_attendance(&run.data.lines, &imported_months(&runs))?;
    }
    for other in runs.iter().filter(|r| r.status != "draft" && r.id != run.id) {
        if let Some(days) = overlaps_salary(other, &run.data) {
            return Err(paid_by_run(other, days));
        }
        if overlaps_salary(&run, &other.data).is_some() {
            return Err(AppError::conflict(
                "salary_paid_by_settlement",
                "Recreate the run to exclude settled salary days",
            ));
        }
    }
    let outdated = Box::pin(draft::outdated(st, ctx, &run, &runs, &employees)).await?;
    let outdated: Vec<&str> = outdated.iter().filter(|x| x.1 != "pay").map(|x| x.0.data.name.as_str()).collect();
    if !outdated.is_empty() {
        return Err(AppError::conflict(
            "draft_outdated",
            format!(
                "Who is employed this month, insured or in a savings scheme, or owed an earlier month, changed since this run was drafted: {}. \
                 Make the draft again; what was entered for the others stays",
                outdated.join(", ")
            ),
        ));
    }
    for line in &run.data.lines {
        let (from, to) = line.period();
        let employee = employees.iter().find(|e| e.id == line.employee_id);
        if employee.and_then(|e| e.data.active_in(from, to)) != Some((from, to))
            || settled(&runs, line.employee_id).is_some_and(|r| to > r.booked_on())
        {
            return Err(AppError::conflict(
                "employment_changed",
                "Check the employee's service dates and recreate the run",
            ));
        }
    }
    if let Some(s) = &run.data.settlement {
        let employee = employees.iter().find(|e| e.id == s.employee_id).ok_or_else(AppError::not_found)?;
        settlement::check_leave(st, ctx, s, employee, &runs).await?;
        let mut terms = provisions::Terms::load(st, ctx).await?;
        terms.bases = pension::bases(st, ctx, std::slice::from_ref(employee), &runs, run.month).await?;
        let line = &run.data.lines[0];
        let sick = line.attendance.as_ref().map_or(0, |a| a.insured_days);
        if line.pension != s.pension(employee, &terms, &runs, sick) {
            return Err(AppError::conflict(
                "pension_changed",
                "Check pension contributions and recreate the settlement",
            ));
        }
        settlement::check_unchanged(st, ctx, s, &run.data.lines[0], employee, &runs).await?;
    }
    if run.kind == "regular" && pays_twice(&run.data.lines, &employees) {
        return Err(AppError::conflict(
            "same_person",
            "Two employees on this pay run have the same labour card number or Emirates ID",
        ));
    }
    if run.kind == "regular" && !stale_attendance(st, ctx, &run, &runs).await?.is_empty() {
        return Err(AppError::conflict(
            "attendance_changed",
            "The figures of timesheets in this run changed since they were added: update them and review the pay",
        ));
    }
    let mut e = Errors::default();
    loans::check(&loans::load(st, ctx, None).await?, &runs, &run, &mut e);
    let mut below = Vec::new();
    if run.kind == "regular" {
        let settings = load_settings(st, ctx).await?;
        below = line_problems(&run, &runs, &employees, &settings, &mut e);
        measure_provisions(st, ctx, &mut run, &employees, &settings, &mut e).await?;
    }
    match (below.is_empty(), wage_override) {
        (true, _) => {}
        (false, Some(reason)) => {
            e.text("minimum_wage_override", &reason, 3, 500);
            let employees = below.iter().map(|(_, id)| *id).collect();
            let at = rfc3339(OffsetDateTime::now_utc());
            run.data.minimum_wage_override = Some(Override { by: ctx.auth.name.clone(), at, reason, employees });
        }
        (false, None) => below.iter().for_each(|(i, _)| e.add(format!("lines.{i}"), "below_emirati_minimum_wage")),
    }
    e.finish()?;
    run.data.provisions_by_date = true;
    run.data.fines_owed = true;
    // The role accounts the run books to need a code of their own (`ledger::role_code`).
    let custom = crate::ledger::settings(st, ctx).await?.accounts;
    // Every entry of the books is read here: that can take longer than a transaction may otherwise rest.
    crate::db::may_rest(&mut tx, "10min").await?;
    let outside = Box::pin(provisions_outside(st, ctx, &Roles::of(&custom))).await?;
    provisions::take_over(&mut run, &runs, &employees, &outside);
    let any = |f: &dyn Fn(&RunLine) -> bool| run.data.lines.iter().any(f);
    let pension = any(&|l| l.contributions().next().is_some());
    let recovered = any(&|l| !l.recovered().is_zero() || !l.pension_carried.is_zero());
    let scheme = any(&|l| l.savings_owed().next().is_some());
    // A settlement pays the leave and ticket provisions of an employee an earlier approval measured.
    let measured = |f: fn(&provisions::Provision) -> bool| {
        run.data.settlement.as_ref().is_some_and(|s| {
            let lines = runs.iter().filter(|r| r.status != "draft").flat_map(|r| &r.data.lines);
            lines.filter(|l| l.employee_id == s.employee_id).any(|l| l.provision.as_ref().is_some_and(f))
        })
    };
    let took = |f: fn(&provisions::Amounts) -> Decimal| any(&|l| l.taken_over.is_some_and(|t| !f(&t).is_zero()));
    let leave = any(&|l| l.leave_encashment.is_some() || l.provision.as_ref().is_some_and(|p| p.leave.is_some()))
        || took(|t| t.leave)
        || measured(|p| p.leave.is_some());
    let ticket = any(&|l| !l.air_ticket.is_zero() || l.provision.as_ref().is_some_and(|p| !p.ticket.is_zero()))
        || took(|t| t.ticket)
        || measured(|p| !p.ticket.is_zero());
    for (books, code) in [
        (pension, acct::PENSION_PAYABLE),
        (pension, acct::PENSION_EMPLOYER),
        (recovered, acct::EMPLOYEE_ADVANCES),
        (scheme, acct::SCHEME_PAYABLE),
        (leave, acct::LEAVE_PROVISION),
        (leave, acct::LEAVE_SALARY),
        (ticket, acct::TICKET_PROVISION),
        (ticket, acct::AIR_TICKETS),
    ] {
        if books {
            crate::ledger::role_code_for(&custom, code)?;
        }
    }
    run.status = "approved".into();
    run.data.approved_by = Some(ctx.auth.name.clone());
    run.data.approved_at = Some(rfc3339(OffsetDateTime::now_utc()));
    // `end_employment` below sets the last day of an open employment: taking the approval back opens it again.
    let open =
        |s: &settlement::Settlement| employees.iter().any(|e| e.id == s.employee_id && e.data.end_date.is_none());
    run.data.ended = run.data.settlement.as_ref().map(open);
    if let Some(s) = &mut run.data.settlement {
        let employee = employees.iter().find(|e| e.id == s.employee_id).ok_or_else(AppError::not_found)?;
        s.particulars = Some(settlement::Particulars::of(st, ctx, &run.data.lines[0], employee).await?);
    }
    // Two approvals recovering the same loan: the second waits here, then sees the first's instalments.
    let lent: Vec<Uuid> = run.data.lines.iter().flat_map(|l| &l.deduction_items).filter_map(|d| d.loan_id).collect();
    if !lent.is_empty() {
        sqlx::query("SELECT id FROM employee_loans WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE")
            .bind(ctx.id)
            .bind(&lent)
            .execute(&mut *tx)
            .await?;
        let mut e = Errors::default();
        loans::check(&loans::load(st, ctx, None).await?, &load_runs(st, ctx).await?, &run, &mut e);
        e.finish()?;
    }
    run.updated_at = save_run_in(&mut tx, ctx, &run, "draft").await?;
    if let Some(s) = &run.data.settlement {
        settlement::end_employment(&mut tx, ctx, s).await?;
    }
    let details = json!({ "run_id": id, "month": month_key(run.month), "kind": run.kind });
    ctx.audit_tx(&mut tx, "payroll.run_approved", details).await?;
    if let Some(o) = &run.data.minimum_wage_override {
        let details = json!({ "run_id": id, "employees": o.employees });
        ctx.audit_tx(&mut tx, "payroll.minimum_wage_override", details).await?;
    }
    tx.commit().await?;
    Ok(run)
}

/// The entries on 2300, 2330 and 2340 that payroll did not make (`provisions::take_over`), credits above 0.
async fn provisions_outside(st: &AppState, ctx: &CompanyCtx, roles: &Roles) -> AppResult<Vec<provisions::Outside>> {
    let books = crate::ledger::postings(st, ctx, Basis::Accrual).await?;
    let on = |p: &Posting, code: &str| -> Decimal {
        p.lines.iter().filter(|l| l.account == code).map(|l| l.credit - l.debit).sum()
    };
    let amounts = |p: &Posting| provisions::Amounts {
        gratuity: on(p, acct::GRATUITY_PROVISION),
        leave: on(p, &roles.leave),
        ticket: on(p, &roles.ticket),
    };
    let others = books.iter().filter(|p| p.source != "payroll");
    Ok(others.filter_map(|p| Some((p.date, p.opening_by_name(), amounts(p).some()?))).collect())
}

/// Measures a regular run's leave-salary and air-ticket provisions at its month end, kept on each line so the books
/// never move afterwards: the unused annual leave Attendance counts (none when the company keeps no leave there), less
/// what this run encashes, at a day's basic or full wage (`leave_salary_basis`), also the days earned in the first six
/// months, before they can be taken (IAS 19.13(a), 19.15); the month's share of a contractual
/// ticket. Encashing more than is left is refused here too: leave approved since the line was edited lowers it.
async fn measure_provisions(
    st: &AppState,
    ctx: &CompanyCtx,
    run: &mut Run,
    employees: &[Employee],
    settings: &PayrollSettings,
    e: &mut Errors,
) -> AppResult<()> {
    let month_end = month_bounds(run.month).1;
    let balances = crate::attendance::annual_balances(st, ctx, employees, month_end, Some(run.id)).await?;
    let gross = settings.leave_salary_basis.as_deref() == Some("gross");
    let terms = provisions::Terms::load(st, ctx).await?;
    for (i, l) in run.data.lines.iter_mut().enumerate() {
        let encashed = l.leave_encashment.as_ref().map_or(Decimal::ZERO, |x| x.days);
        let left = balances.as_ref().map(|b| b.get(&l.employee_id).copied().unwrap_or_default());
        if encashed > Decimal::ZERO && left.is_some_and(|b| encashed > b.available) {
            e.add(format!("lines.{i}.leave_encashment_days"), "exceeds_leave_balance");
        }
        // Leave approved for later months is still unused at this month end.
        let days = left.map(|b| round2((b.unused - encashed).max(Decimal::ZERO)));
        let employee = employees.iter().find(|x| x.id == l.employee_id).ok_or_else(AppError::not_found)?;
        let leave = days.map(|d| {
            let basic = if gross { l.fixed } else { l.basic };
            terms.leave_value(employee, basic, l.fixed, terms.leave_days(employee, d))
        });
        l.service = employee.data.service();
        let ticket = employee
            .data
            .air_ticket
            .as_ref()
            .map_or(Decimal::ZERO, |t| t.accrual(l.days(), u32::from(month_end.day())));
        let waiting = left.is_some_and(|b| b.waiting);
        l.provision = (leave.is_some() || !ticket.is_zero()).then_some(provisions::Provision {
            leave_days: days,
            leave,
            ticket,
            waiting,
        });
    }
    Ok(())
}

/// What a salary certificate prints: a current employee's job and contractual monthly pay (People alone keeps none).
pub(crate) async fn salary_fields(
    st: &AppState,
    ctx: &CompanyCtx,
    employee: Uuid,
) -> AppResult<(Vec<(String, String)>, EmployeeData)> {
    use crate::pdf::bi;
    let e = load_employee(st, ctx, employee).await?;
    if e.data.end_date.as_deref().and_then(v::parse_date).is_some_and(|d| d < crate::invoices::today()) {
        return Err(AppError::conflict("employee_left", "This employee has left: issue an experience certificate"));
    }
    if v::parse_date(&e.data.joining_date).is_some_and(|d| d > crate::invoices::today()) {
        return Err(AppError::conflict(
            "not_joined_yet",
            "This employee has not joined yet: the certificate says that they work here, so issue it from the joining date",
        ));
    }
    if e.data.validate().is_err() {
        return Err(AppError::conflict(
            "payroll_details_missing",
            format!("Add the pay and bank details of {} in Payroll → Employees first", e.data.name),
        ));
    }
    let aed = settlement::aed;
    // The pay of today: a change still to come is not theirs yet.
    let d = e.data.on(crate::invoices::today());
    let mut rows = vec![
        (bi("Name", "الاسم"), d.name.clone()),
        (bi("Job title", "المسمى الوظيفي"), d.designation.clone().unwrap_or_default()),
        (bi("Joining date", "تاريخ الالتحاق بالعمل"), d.joining_date.clone()),
        (bi("Basic salary", "الراتب الأساسي"), aed(d.basic)),
    ];
    for (label, amount) in [
        (bi("Housing allowance", "بدل السكن"), d.housing),
        (bi("Transport allowance", "بدل النقل"), d.transport),
        (bi("Other allowances", "البدلات الأخرى"), d.other_allowances),
    ] {
        if !amount.is_zero() {
            rows.push((label, aed(amount)));
        }
    }
    rows.push((bi("Total monthly salary", "إجمالي الراتب الشهري"), aed(d.fixed())));
    Ok((rows, d))
}

/// The UAE nationals among the employees and whether each counts for Emiratisation at `as_of` (docs/PEOPLE.md
/// "Emiratisation"): (insured with the GPSSA or the ADPF by then, paid at least the minimum wage for nationals by
/// their last approved run, or by their pay when no run paid them yet, as `minimum_wage_basis` compares it).
pub(crate) async fn emiratis(
    st: &AppState,
    ctx: &CompanyCtx,
    as_of: Date,
) -> AppResult<std::collections::HashMap<Uuid, (bool, bool)>> {
    let runs = load_runs(st, ctx).await?;
    let basis = load_settings(st, ctx).await?.minimum_wage_basis.unwrap_or_else(|| "basic".into());
    let month = as_of.replace_day(1).expect("day 1");
    Ok(load_employees(st, ctx)
        .await?
        .into_iter()
        .filter(|e| e.data.nationality == "AE")
        .map(|e| {
            let insured = e.data.pension.as_ref().is_some_and(|p| {
                ["gpssa", "adpf"].contains(&p.scheme.as_str())
                    && v::parse_date(&p.registered_on).is_some_and(|d| d <= as_of)
            });
            // Runs come newest first.
            let paid = runs
                .iter()
                .filter(|r| r.status != "draft" && r.kind == "regular" && r.month <= month)
                .flat_map(|r| &r.data.lines)
                .find(|l| l.employee_id == e.id)
                .cloned();
            let now = e.data.on(as_of);
            let line = paid.unwrap_or_else(|| RunLine {
                basic: now.basic,
                fixed: now.fixed(),
                nationality: e.data.nationality.clone(),
                ..Default::default()
            });
            let joining = v::parse_date(&e.data.joining_date);
            (e.id, (insured, !below_emirati_minimum(&line, joining, month, &basis)))
        })
        .collect())
}

/// MOHRE's minimum monthly wage for UAE nationals in the private sector, AED 6,000 from 1 January 2026: for work
/// permits issued from then (joiners here), and for everyone from 1 July 2026 (earlier contracts had until 30 June).
fn below_emirati_minimum(l: &RunLine, joining: Option<Date>, month: Date, basis: &str) -> bool {
    use time::macros::date;
    let applies =
        month >= date!(2026 - 07 - 01) || (month >= date!(2026 - 01 - 01) && joining >= Some(date!(2026 - 01 - 01)));
    let pay = l.pay();
    let wage = if basis == "gross" { pay.fixed() } else { pay.basic };
    l.nationality == "AE" && applies && wage < Decimal::from(6_000)
}

async fn find_run_by_month(st: &AppState, ctx: &CompanyCtx, month: &str) -> AppResult<Run> {
    let first = parse_month(month).ok_or_else(|| AppError::field("month", "invalid"))?;
    load_runs(st, ctx)
        .await?
        .into_iter()
        .find(|r| r.month == first && r.kind == "regular")
        .ok_or_else(AppError::not_found)
}

/// Gratuity, the savings schemes and the leave-salary and air-ticket provisions per employee at `as_of`, of everyone or of
/// those `who` names (an id, or part of the name); the totals are the listed ones'.
async fn gratuity_report(st: &AppState, ctx: &CompanyCtx, as_of: Date, who: Option<&str>) -> AppResult<Value> {
    let runs = load_runs(st, ctx).await?;
    let terms = provisions::Terms::load(st, ctx).await?;
    let employees = load_employees(st, ctx).await?;
    let held = held_at(&runs, &employees, as_of);
    let list: Vec<Value> = employees
        .into_iter()
        .filter(|e| who.is_none_or(|w| e.named(w)))
        .filter_map(|e| {
            let joining = v::parse_date(&e.data.joining_date)?;
            let until = e.data.end_date.as_deref().and_then(v::parse_date).map_or(as_of, |l| l.min(as_of));
            // The entitlement ends where a pension or a savings scheme covers the employee; the provision as the books
            // count it.
            let (years, entitlement, unpaid) = gratuity_due(&e, joining, until, &runs, &[]);
            // UAE nationals are covered by the pension scheme instead of gratuity (Art. 51(1)); a settled leaver
            // was paid it; a temporary contract under a year earns none (Executive Regulation Art. 30(2)); someone not
            // on payroll (a partner, a contractor) is no worker the company pays (Art. 51 is a worker's).
            let national = e.data.pension_only();
            let settled = settled(&runs, e.id).filter(|r| r.booked_on() <= as_of).map(|r| r.id);
            let temporary = terms.temporary.contains(&e.id);
            let zero = round2(Decimal::ZERO);
            let none = national || settled.is_some() || temporary || e.data.off_payroll;
            let provision = round2(held.gratuity(e.id));
            let contributions: Decimal = runs
                .iter()
                .filter(|r| r.status != "draft" && r.booked_on() <= as_of)
                .flat_map(|r| &r.data.lines)
                .filter(|l| l.employee_id == e.id)
                .flat_map(|l| l.savings_owed().map(|c| c.2.amount))
                .sum();
            let of = |m: &std::collections::HashMap<Uuid, Decimal>| round2(m.get(&e.id).copied().unwrap_or_default());
            // Listed only for what the books hold from before they left payroll.
            let held_any = !(provision.is_zero()
                && contributions.is_zero()
                && of(&held.leave).is_zero()
                && of(&held.ticket).is_zero());
            if e.data.off_payroll && !held_any {
                return None;
            }
            Some(json!({
                "employee_id": e.id, "name": e.data.name, "joining_date": e.data.joining_date, "end_date": e.data.end_date,
                "basic": e.data.on(until).basic, "years": years, "unpaid_leave_days": unpaid, "national": national,
                "pension": e.data.pension.as_ref().map(|p| &p.scheme), "settlement_id": settled,
                "entitlement": if none { zero } else { entitlement }, "provision": provision,
                "hours_ratio": terms.ratio(&e.data), "temporary": temporary,
                "scheme": e.data.eos.as_ref().map(|s| &s.scheme), "scheme_contributions": round2(contributions),
                "leave_days": held.days.get(&e.id), "leave_provision": of(&held.leave), "ticket_provision": of(&held.ticket),
            }))
        })
        .collect();
    let sum = |k: &str| round2(list.iter().filter_map(|x| x[k].as_str()?.parse::<Decimal>().ok()).sum::<Decimal>());
    Ok(json!({
        "as_of": as_of.to_string(), "employees": list, "total_entitlement": sum("entitlement"), "total_provision": sum("provision"),
        "total_scheme_contributions": sum("scheme_contributions"), "total_leave_provision": sum("leave_provision"),
        "total_ticket_provision": sum("ticket_provision"),
    }))
}

/// Use the actual posting day. Preserve the previous order only for pairs already approved together
/// under the old rule. If just one approval is new, it must never move the other one's earlier balance.
fn provision_order(runs: &[Run]) -> Vec<&Run> {
    let mut booked: Vec<_> = runs.iter().filter(|r| r.status != "draft").collect();
    let legacy: HashSet<_> =
        booked.iter().filter(|r| r.kind == "regular" && !r.data.provisions_by_date).map(|r| r.month).collect();
    booked.sort_by_key(|r| {
        let day = if !r.data.provisions_by_date && legacy.contains(&r.month) {
            month_bounds(r.month).1
        } else {
            r.booked_on()
        };
        (day, r.kind == "settlement")
    });
    booked
}

/// The provisions per employee after the runs booked up to `until`, as `run_postings`
/// books them.
fn held_at(runs: &[Run], employees: &[Employee], until: Date) -> provisions::Held {
    let employees: std::collections::HashMap<_, _> = employees.iter().map(|e| (e.id, e)).collect();
    let mut held = provisions::Held::default();
    for r in provision_order(runs).into_iter().filter(|r| r.booked_on() <= until) {
        match &r.data.settlement {
            Some(s) => {
                held.settle(s);
            }
            None => {
                for l in &r.data.lines {
                    held.pay(l);
                    if !held.settled(&l.employee_id) {
                        held.measure(l);
                        held.accrue(l, employees.get(&l.employee_id).copied(), r.booked_on());
                    }
                }
            }
        }
    }
    held
}

// ---------------------------------------------------------------------------
// WPS salary information file
// ---------------------------------------------------------------------------

fn money(d: Decimal) -> String {
    format!("{:.2}", round2(d))
}

/// Builds the SIF text and its file name. `created` is the file creation time (UAE time).
pub fn sif(settings: &PayrollSettings, month: Date, lines: &[RunLine], created: OffsetDateTime) -> (String, String) {
    let employer = format!("{:0>13}", settings.employer_id);
    let mut out = String::new();
    let mut total = Decimal::ZERO;
    for l in lines {
        let (fixed, variable) = l.sif_amounts();
        total += round2(fixed) + round2(variable);
        out += &format!(
            "EDR,{:0>14},{},{},{},{},{},{},{},{}\r\n",
            l.person_id,
            l.routing_code,
            l.iban,
            l.start,
            l.end,
            l.days(),
            money(fixed),
            money(variable),
            l.leave_days
        );
        // Right after its EDR, and counted neither in the SCR's records nor in its total (the EDR has the amount).
        if settings.evp && round2(variable) > Decimal::ZERO {
            let parts: Vec<String> = l.evp_amounts().into_iter().map(money).collect();
            out += &format!("EVP,{:0>14},{},{}\r\n", l.person_id, l.routing_code, parts.join(","));
        }
    }
    let date = created.date();
    out += &format!(
        "SCR,{employer},{},{date},{:02}{:02},{:02}{:04},{},{},AED,{}\r\n",
        settings.routing_code,
        created.hour(),
        created.minute(),
        u8::from(month.month()),
        month.year(),
        lines.len(),
        money(total),
        settings.reference.as_deref().unwrap_or("NONE")
    );
    let name = format!(
        "{employer}{:02}{:02}{:02}{:02}{:02}{:02}.SIF",
        date.year() % 100,
        u8::from(date.month()),
        date.day(),
        created.hour(),
        created.minute(),
        created.second()
    );
    (out, name)
}

// ---------------------------------------------------------------------------
// Ledger
// ---------------------------------------------------------------------------

/// The company's payroll is left out of this member's books (`postings`): it has runs or employee loans in them, and
/// nobody granted the member payroll totals (`access::split`). Reports made from those books must say so.
pub(crate) async fn hidden(st: &AppState, ctx: &CompanyCtx) -> AppResult<bool> {
    Ok(!ctx.payroll_totals
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM payroll_runs WHERE company_id = $1 AND status <> 'draft') \
             OR EXISTS (SELECT 1 FROM employee_loans WHERE company_id = $1)",
        )
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?)
}

/// What a file made from this member's books adds under its title when payroll is left out of them.
pub(crate) async fn left_out(st: &AppState, ctx: &CompanyCtx) -> AppResult<&'static str> {
    Ok(if hidden(st, ctx).await? { " · Payroll is left out / لا تشمل الرواتب" } else { "" })
}

/// Payroll postings, each with the only basis it belongs to (`None`: both).
pub async fn postings(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Option<Basis>, Posting)>> {
    if !ctx.payroll_totals {
        // Owners, admins and members granted payroll totals only (`access::split`).
        return Ok(Vec::new());
    }
    let runs = load_runs(st, ctx).await?;
    let settings = load_settings(st, ctx).await?;
    let pay_account = settings.payment_account.unwrap_or_else(|| acct::BANK.into());
    let employees = load_employees(st, ctx).await?;
    let roles = Roles::of(&crate::ledger::settings(st, ctx).await?.accounts);
    let mut out = run_postings(&runs, &employees, &pay_account, &roles);
    out.extend(loans::postings(&loans::load(st, ctx, None).await?, &roles).into_iter().map(|p| (None, p)));
    Ok(out)
}

/// The company's codes of the role accounts payroll books to (`ledger::role_code`).
pub(crate) struct Roles {
    advances: String,
    pension: String,
    employer_pension: String,
    scheme: String,
    leave: String,
    leave_cost: String,
    ticket: String,
    ticket_cost: String,
}

impl Roles {
    fn of(custom: &[crate::ledger::CustomAccount]) -> Self {
        let role = |c: &str| crate::ledger::role_code(custom, c).unwrap_or_else(|| c.into());
        Roles {
            advances: role(acct::EMPLOYEE_ADVANCES),
            pension: role(acct::PENSION_PAYABLE),
            employer_pension: role(acct::PENSION_EMPLOYER),
            scheme: role(acct::SCHEME_PAYABLE),
            leave: role(acct::LEAVE_PROVISION),
            leave_cost: role(acct::LEAVE_SALARY),
            ticket: role(acct::TICKET_PROVISION),
            ticket_cost: role(acct::AIR_TICKETS),
        }
    }
}

/// The cash-basis entry of pension shares employees gave back from their pay (`ledger::pension_claims`).
pub(crate) const SHARE_GIVEN_BACK: &str = "Pension shares given back";

/// A debit of `amount`, or a credit when it is negative.
fn signed(account: &str, amount: Decimal) -> PostLine {
    if amount < Decimal::ZERO { PostLine::credit(account, -amount) } else { PostLine::debit(account, amount) }
}

/// Accrual: pay and the gratuity, leave-salary and air-ticket provisions are costs at the month end (a settlement's on
/// its last day), payment clears 2200; encashed leave and tickets are paid out of their provisions. Cash: pay is a
/// cost on the payment date, pension and savings-scheme contributions when 2310 or 2320 is paid (`ledger::derive`),
/// and there is no provision. A settlement releases only amounts booked by its last day.
fn run_postings(
    runs: &[Run],
    employees: &[Employee],
    pay_account: &str,
    roles: &Roles,
) -> Vec<(Option<Basis>, Posting)> {
    use std::collections::{HashMap, HashSet};
    let accrual = Some(Basis::Accrual);
    let employees: HashMap<Uuid, &Employee> = employees.iter().map(|e| (e.id, e)).collect();
    let mut out = Vec::new();
    let mut held = provisions::Held::default();
    // A run whose employees are in different tracking dimensions (B115) posts one part per dimension group: each part's
    // income and expense lines in its dimensions, and the parts' entries are put together again below.
    let parts: Vec<(Run, crate::dimensions::Dims)> =
        provision_order(runs).into_iter().flat_map(by_dimensions).collect();
    let mut marks: Vec<(usize, &crate::dimensions::Dims)> = Vec::new();
    for (r, dims) in &parts {
        marks.push((out.len(), dims));
        let (gross, deductions, net) = totals(&r.data.lines);
        let date = r.booked_on();
        let reference = match r.data.settlement {
            Some(_) => format!("Final settlement {}", month_key(r.month)),
            None => format!("Payroll {}", month_key(r.month)),
        };
        let posting = |date: Date, memo: &str, lines: Vec<PostLine>| Posting {
            date,
            source: "payroll",
            source_id: Some(r.id),
            reference: reference.clone(),
            memo: memo.into(),
            lines: lines.into_iter().filter(|l| !(l.debit.is_zero() && l.credit.is_zero())).collect(),
        };
        let sum = |f: &dyn Fn(&RunLine) -> Decimal| round2(r.data.lines.iter().map(f).sum());
        let (pension, recovered) = (sum(&RunLine::pension_employee), sum(&RunLine::recovered));
        // Shares the company pays for employees whose pay cannot carry them, a claim on them, and those given back.
        let ahead = sum(&|l| l.pension_carried.max(Decimal::ZERO));
        let back = sum(&|l| (-l.pension_carried).max(Decimal::ZERO));
        // A fine the Ministry collects through the pay is owed to it: the wage it comes off costs the same.
        let fines = if r.data.fines_owed { sum(&|l| l.typed(&["iloe_fine"])) } else { Decimal::ZERO };
        // Absence, penalties and other deductions reduce the salary cost; the pension share is owed to the fund,
        // loan instalments repay the loan.
        let other = deductions - pension - recovered - fines;
        // Provided for before payroll ran here and on the accounts already: no cost of this run.
        let taken = r.data.lines.iter().filter_map(|l| l.taken_over).fold(Default::default(), |a, b| a + b);
        let provisions::Amounts { gratuity: gratuity_taken, leave: leave_taken, ticket: ticket_taken } = taken;
        let mut lines = Vec::new();
        let (memo, costs) = match &r.data.settlement {
            None => {
                // Encashed leave and tickets: out of their provisions where an approval measured them, else costs.
                let paid = r.data.lines.iter().map(|l| held.pay(l)).fold([Decimal::ZERO; 4], |mut a, p| {
                    a.iter_mut().zip(p).for_each(|(a, p)| *a += p);
                    a
                });
                let extras = sum(&RunLine::extras);
                lines.extend([
                    PostLine::debit(acct::SALARIES, gross - extras),
                    PostLine::debit(&roles.leave, paid[0]),
                    PostLine::debit(&roles.leave_cost, paid[1]),
                    PostLine::debit(&roles.ticket, paid[2]),
                    PostLine::debit(&roles.ticket_cost, paid[3]),
                ]);
                let costs = vec![
                    signed(acct::SALARIES, net + recovered + fines - extras),
                    PostLine::debit(&roles.leave_cost, paid[0] + paid[1]),
                    PostLine::debit(&roles.ticket_cost, paid[2] + paid[3]),
                ];
                ("Salaries", costs)
            }
            Some(s) => {
                // The leaver's provisions are used and released: the difference with what is owed is a cost (or a
                // release) of the settlement (`settlement.rs`). Leave pay and the ticket come out of provisions an
                // approval measured, else they are costs as before provisions.
                let gratuity_held = held.gratuity(s.employee_id);
                let (leave, ticket) = held.settle(s);
                let wages = s.notice_pay + s.salary + s.overtime + sum(&RunLine::arrears_paid);
                let pay = wages + if leave.is_none() { s.leave_pay } else { Decimal::ZERO };
                let ticket_cost = if ticket.is_some() { roles.ticket_cost.as_str() } else { acct::TRAVEL };
                lines.extend([
                    PostLine::debit(acct::GRATUITY_PROVISION, gratuity_held + gratuity_taken),
                    signed(acct::GRATUITY, s.gratuity - gratuity_held - gratuity_taken),
                    PostLine::debit(acct::SALARIES, pay),
                ]);
                match leave {
                    Some(h) => lines.extend([
                        signed(&roles.leave, h + leave_taken),
                        signed(&roles.leave_cost, s.leave_pay - h - leave_taken),
                    ]),
                    None => lines.extend([
                        PostLine::debit(&roles.leave, leave_taken),
                        PostLine::credit(acct::SALARIES, leave_taken),
                    ]),
                }
                let h = ticket.unwrap_or_default() + ticket_taken;
                lines.extend([signed(&roles.ticket, h), signed(ticket_cost, s.ticket - h)]);
                let costs = vec![
                    PostLine::debit(acct::GRATUITY, s.gratuity),
                    PostLine::debit(acct::SALARIES, pay),
                    PostLine::debit(&roles.leave_cost, if leave.is_some() { s.leave_pay } else { Decimal::ZERO }),
                    PostLine::debit(ticket_cost, s.ticket),
                    // On the cash basis the employee share becomes a cost when the fund is paid.
                    signed(acct::SALARIES, -(other + pension)),
                ];
                ("Final settlement", costs)
            }
        };
        lines.extend([
            PostLine::credit(acct::SALARIES_PAYABLE, net),
            PostLine::credit(acct::SALARIES, other),
            signed(&roles.pension, -(pension + ahead - back)),
            PostLine::debit(&roles.advances, ahead),
            PostLine::credit(&roles.advances, recovered + back),
            PostLine::credit(acct::ACCRUED_EXPENSES, fines),
        ]);
        out.push((accrual, posting(date, memo, lines)));
        let employer = sum(&|l| l.contributions().map(|c| c.2.employer).sum());
        if !employer.is_zero() {
            out.push((
                accrual,
                posting(
                    date,
                    "Employer pension contributions",
                    vec![signed(&roles.employer_pension, employer), signed(&roles.pension, -employer)],
                ),
            ));
        }
        // Savings-scheme contributions replace the gratuity provision (DIFC Employment Law Art. 66; Cabinet Resolution
        // No. 96 of 2023): a cost of the month, owed to the scheme until paid.
        let scheme = sum(&|l| l.savings_owed().map(|c| c.2.amount).sum());
        if !scheme.is_zero() {
            out.push((
                accrual,
                posting(
                    date,
                    "End-of-service savings scheme contributions",
                    vec![signed(acct::GRATUITY, scheme), signed(&roles.scheme, -scheme)],
                ),
            ));
        }
        let employer = sum(&|l| l.employer_costs);
        if !employer.is_zero() {
            // shortcut: employer costs are paid outside payroll, so both bases book them at the month end;
            // date them by their payment on the cash basis once payroll records that payment.
            out.push((
                None,
                posting(
                    date,
                    "Employer contributions",
                    vec![PostLine::debit(acct::SALARIES, employer), PostLine::credit(acct::ACCRUED_EXPENSES, employer)],
                ),
            ));
        }
        if let Some(paid) = r.data.paid_on.as_deref().and_then(v::parse_date) {
            let pay_account = r.data.paid_from.as_deref().unwrap_or(pay_account);
            let paid_lines = vec![PostLine::debit(acct::SALARIES_PAYABLE, net), PostLine::credit(pay_account, net)];
            out.push((accrual, posting(paid, "Salaries paid", paid_lines)));
            let mut cash = costs;
            cash.extend([
                PostLine::credit(pay_account, net),
                PostLine::credit(&roles.advances, recovered),
                PostLine::credit(acct::ACCRUED_EXPENSES, fines),
            ]);
            out.push((Some(Basis::Cash), posting(paid, "Salaries paid", cash)));
            if !back.is_zero() {
                let given = vec![PostLine::debit(acct::SALARIES, back), PostLine::credit(&roles.advances, back)];
                out.push((Some(Basis::Cash), posting(paid, SHARE_GIVEN_BACK, given)));
            }
        }
        // A salary the bank returned is owed again (2200), until it is paid again; on the cash basis it was not paid.
        for x in &r.data.returns {
            let Some(day) = v::parse_date(&x.date) else { continue };
            for (basis, owed) in [(Basis::Accrual, acct::SALARIES_PAYABLE), (Basis::Cash, acct::SALARIES)] {
                let (debit, credit) =
                    if x.amount > Decimal::ZERO { (x.account.as_str(), owed) } else { (owed, x.account.as_str()) };
                let a = x.amount.abs();
                let memo =
                    if x.amount > Decimal::ZERO { "Salary returned by the bank" } else { "Returned salary paid again" };
                out.push((
                    Some(basis),
                    posting(day, memo, vec![PostLine::debit(debit, a), PostLine::credit(credit, a)]),
                ));
            }
        }
        if r.data.settlement.is_some() {
            continue;
        }
        let month_end = month_bounds(r.month).1;
        let mut provision = Decimal::ZERO;
        for l in &r.data.lines {
            if held.settled(&l.employee_id) {
                continue;
            }
            provision += held.accrue(l, employees.get(&l.employee_id).copied(), month_end);
        }
        // Gratuity counts on the last basic wage (Decree-Law 33/2021 Art. 51): after a pay cut the lower accrual
        // releases the excess, so 2300 always equals the accrued gratuity.
        let provision = round2(provision - gratuity_taken);
        let (debit, credit) = if provision > Decimal::ZERO {
            (acct::GRATUITY, acct::GRATUITY_PROVISION)
        } else {
            (acct::GRATUITY_PROVISION, acct::GRATUITY)
        };
        if !provision.is_zero() {
            out.push((
                accrual,
                posting(
                    month_end,
                    "End-of-service gratuity provision",
                    vec![PostLine::debit(debit, provision.abs()), PostLine::credit(credit, provision.abs())],
                ),
            ));
        }
        // Leave salary re-measured to the unused leave the approval counted, the ticket's monthly share added
        // (`provisions::Held::measure`).
        let (mut leave, mut ticket) = (Decimal::ZERO, Decimal::ZERO);
        for l in &r.data.lines {
            if held.settled(&l.employee_id) {
                continue;
            }
            let (a, b) = held.measure(l);
            (leave, ticket) = (leave + a, ticket + b);
        }
        let leave = leave - leave_taken;
        for (memo, amount, cost, provision) in [
            ("Leave salary provision", leave, &roles.leave_cost, &roles.leave),
            ("Air ticket provision", ticket, &roles.ticket_cost, &roles.ticket),
        ] {
            if !amount.is_zero() {
                out.push((accrual, posting(month_end, memo, vec![signed(cost, amount), signed(provision, -amount)])));
            }
        }
    }
    for (k, (start, dims)) in marks.iter().enumerate().filter(|(_, (_, d))| !d.is_empty()) {
        let end = marks.get(k + 1).map_or(out.len(), |m| m.0);
        for l in out[*start..end].iter_mut().flat_map(|(_, p)| &mut p.lines) {
            use crate::ledger::AccountType::{Expense, Income};
            if matches!(crate::ledger::kind_by_code(&l.account), Income | Expense) {
                l.dims.clone_from(dims);
            }
        }
    }
    let split: HashSet<Uuid> = parts.windows(2).filter(|w| w[0].0.id == w[1].0.id).map(|w| w[0].0.id).collect();
    merge_parts(out, &split)
}

/// A run as parts with one set of tracking dimension values each (B115): itself when all its lines share theirs, else
/// one part per set (in line order) with its lines and their salaries returned by the bank.
fn by_dimensions(r: &Run) -> Vec<(Run, crate::dimensions::Dims)> {
    let mut sets: Vec<&crate::dimensions::Dims> = Vec::new();
    for l in &r.data.lines {
        if !sets.contains(&&l.dims) {
            sets.push(&l.dims);
        }
    }
    let several = sets.len() > 1;
    let part = |dims: &crate::dimensions::Dims| {
        let mine = |id: &Uuid| r.data.lines.iter().any(|l| l.employee_id == *id && l.dims == *dims);
        let lines = r.data.lines.iter().filter(|l| l.dims == *dims).cloned().collect();
        let returns = r.data.returns.iter().filter(|x| !several || mine(&x.employee_id)).cloned().collect();
        let data = RunData { lines, returns, ..r.data.clone() };
        let run = Run {
            id: r.id,
            month: r.month,
            status: r.status.clone(),
            kind: r.kind.clone(),
            data,
            updated_at: r.updated_at,
        };
        (run, dims.clone())
    };
    if sets.len() < 2 {
        return vec![part(sets.first().copied().unwrap_or(&crate::dimensions::Dims::new()))];
    }
    sets.into_iter().map(part).collect()
}

/// The entries of a run posted in parts (`by_dimensions`) put together: one entry per day, memo and basis, each
/// account and dimension set on one debit line and one credit line, as one part posts them (a deduction stays its own
/// line beside the salary it reduces).
fn merge_parts(
    out: Vec<(Option<Basis>, Posting)>,
    split: &std::collections::HashSet<Uuid>,
) -> Vec<(Option<Basis>, Posting)> {
    if split.is_empty() {
        return out;
    }
    let mut merged: Vec<(Option<Basis>, Posting)> = Vec::with_capacity(out.len());
    for (basis, p) in out {
        let same = |(b, q): &&mut (Option<Basis>, Posting)| {
            *b == basis && q.source_id == p.source_id && q.date == p.date && q.memo == p.memo
        };
        let into = p.source_id.filter(|id| split.contains(id)).and_then(|_| merged.iter_mut().find(same));
        let Some((_, q)) = into else {
            merged.push((basis, p));
            continue;
        };
        for l in p.lines {
            let debit = !l.debit.is_zero();
            match q.lines.iter_mut().find(|x| x.account == l.account && x.dims == l.dims && !x.debit.is_zero() == debit)
            {
                Some(x) => (x.debit, x.credit) = (x.debit + l.debit, x.credit + l.credit),
                None => q.lines.push(l),
            }
        }
    }
    merged
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/payroll/settings", get(get_settings).put(put_settings))
        .route("/api/companies/{cid}/employees", get(list_employees).post(create_employee))
        .route("/api/companies/{cid}/employees/{id}", get(read_employee).put(update_employee).delete(delete_employee))
        .route("/api/companies/{cid}/payroll/runs", get(list_runs).post(post_run))
        .route("/api/companies/{cid}/payroll/runs/{id}", get(read_run).put(update_run).delete(delete_run))
        .route("/api/companies/{cid}/payroll/runs/{id}/approve", post(post_approve))
        .route("/api/companies/{cid}/payroll/runs/{id}/redraft", post(draft::redraft))
        .route("/api/companies/{cid}/payroll/runs/{id}/reopen", post(reopen::post_reopen))
        .route("/api/companies/{cid}/payroll/runs/{id}/paid", post(post_paid).delete(reopen::delete_paid))
        .route("/api/companies/{cid}/payroll/runs/{id}/sif", get(get_sif))
        .route("/api/companies/{cid}/payroll/runs/{id}/bank-details", post(post_bank_details))
        .route("/api/companies/{cid}/payroll/runs/{id}/attendance", post(post_attendance))
        .route("/api/companies/{cid}/payroll/gratuity", get(get_gratuity))
        .route("/api/companies/{cid}/payroll/runs/{id}/pension", get(get_pension))
        .route("/api/companies/{cid}/payroll/runs/{id}/scheme-contributions", get(get_scheme))
        .route("/api/companies/{cid}/payroll/import", post(import::import_register))
        .route("/api/companies/{cid}/payroll/import-presets", axum::routing::put(import::put_presets))
        .merge(loans::routes())
        .merge(bank::routes())
        .merge(settlement::routes())
        .merge(wps::routes())
        .merge(payslip::routes())
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<PayrollSettings>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_settings(&st, &ctx).await?))
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut s): Input<PayrollSettings>,
) -> AppResult<Json<PayrollSettings>> {
    ctx.require(Role::Admin)?;
    s.employer_id = v::compact_upper(&s.employer_id);
    s.routing_code = v::compact_upper(&s.routing_code);
    s.validate()?;
    // The presets and the bank are saved on their own routes.
    let s = update_settings(&st, &ctx, |old| {
        *old = PayrollSettings { import_presets: std::mem::take(&mut old.import_presets), bank: old.bank.take(), ..s }
    })
    .await?;
    ctx.audit(&st.db, "payroll.settings_updated", json!({})).await;
    Ok(Json(s))
}

async fn list_employees(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    let runs = load_runs(&st, &ctx).await?;
    Ok(Json(load_versions(&st.db, &ctx, None).await?.iter().map(|(e, at)| e.to_json(&runs, *at)).collect()))
}

async fn read_employee(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let runs = load_runs(&st, &ctx).await?;
    let (e, at) = load_versions(&st.db, &ctx, Some(id)).await?.pop().ok_or_else(AppError::not_found)?;
    Ok(Json(e.to_json(&runs, at)))
}

async fn create_employee(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut data): Input<EmployeeData>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    (data.legacy_service, data.pay_from, data.pay_before) = (None, None, Vec::new());
    data.normalize();
    data.check()?;
    crate::dimensions::check_default(&st, &ctx, &data.dims, None, "dims").await?;
    crate::custom_fields::check(&st, &ctx, "employee", None, &mut data.custom_fields).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    ensure_one_person(&lock_people(&mut tx, &ctx).await?, None, &data)?;
    let at =
        sqlx::query_scalar("INSERT INTO employees (id, company_id, data) VALUES ($1, $2, $3) RETURNING updated_at")
            .bind(id)
            .bind(ctx.id)
            .bind(seal_doc(&ctx.dek, "employees", id, &data))
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "payroll.employee_created", json!({ "employee_id": id })).await;
    crate::people::emit(&st, &ctx, id, "created", &[]).await;
    Ok((StatusCode::CREATED, Json(Employee { id, data }.to_json(&[], at))).into_response())
}

/// An employee as an edit sends it, with `updated_at` of the version it started from (`unchanged`).
#[derive(Deserialize)]
struct EmployeeIn {
    #[serde(flatten)]
    data: EmployeeData,
    updated_at: Option<String>,
}

async fn update_employee(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(EmployeeIn { mut data, updated_at }): Input<EmployeeIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    data.normalize();
    data.check()?;
    crate::dimensions::check_default(
        &st,
        &ctx,
        &data.dims,
        Some(&load_employee(&st, &ctx, id).await?.data.dims),
        "dims",
    )
    .await?;
    let changed = crate::custom_fields::check(&st, &ctx, "employee", Some(id), &mut data.custom_fields).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let everyone = lock_people(&mut tx, &ctx).await?;
    unchanged(&mut tx, &ctx, id, &updated_at).await?;
    ensure_one_person(&everyone, Some(id), &data)?;
    let mut previous = lock_employee(&mut tx, &ctx, id).await?;
    previous.preserve_service();
    data.legacy_service = previous.legacy_service;
    let runs = load_runs_in(&mut *tx, &ctx).await?;
    ensure_not_settled(&runs, id, &previous, &data)?;
    data.date_pay(&previous, pay::prepared(&runs, id, &data.joining_date));
    crate::revisions::track(&mut tx, &ctx, "employees", id, &data).await?; // pay and bank details, sealed (B046)
    let at = sqlx::query_scalar(
        "UPDATE employees SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2 RETURNING updated_at",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(seal_doc(&ctx.dek, "employees", id, &data))
    .fetch_one(&mut *tx)
    .await?;
    crate::people::sync_leaver(&mut tx, id, data.end_date.is_some()).await?;
    tx.commit().await?;
    ctx.audit(&st.db, "payroll.employee_updated", json!({ "employee_id": id })).await;
    crate::people::emit(&st, &ctx, id, "updated", &changed).await;
    Ok(Json(Employee { id, data }.to_json(&runs, at)))
}

async fn delete_employee(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    remove_employee(&st, &ctx, id).await?;
    ctx.audit(&st.db, "payroll.employee_deleted", json!({ "employee_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Sealed run lines have no foreign key. Protect the employees until the new records are visible to deletion.
async fn keep_employees(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, ids: &[Uuid]) -> AppResult<()> {
    let found =
        sqlx::query("SELECT id FROM employees WHERE company_id = $1 AND id = ANY($2) ORDER BY id FOR KEY SHARE")
            .bind(ctx.id)
            .bind(ids)
            .fetch_all(conn)
            .await?;
    if found.len() != ids.len() {
        return Err(AppError::field("employee_id", "not_found"));
    }
    Ok(())
}

async fn lock_employee(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx, id: Uuid) -> AppResult<EmployeeData> {
    let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM employees WHERE id = $1 AND company_id = $2 FOR UPDATE")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(AppError::not_found)?;
    open_doc(&ctx.dek, "employees", id, &data)
}

/// Deletes an employee (with their HR documents), unless they have payroll history: those are kept for the
/// records, with an end date. Payroll and People (HR) both delete through here.
pub(crate) async fn remove_employee(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<()> {
    let mut tx = ctx.begin(&st.db).await?;
    lock_employee(&mut tx, ctx, id).await?;
    if load_runs_in(&mut *tx, ctx).await?.iter().any(|r| r.data.lines.iter().any(|l| l.employee_id == id)) {
        return Err(AppError::conflict(
            "employee_has_payroll",
            "Employees with payroll history cannot be deleted; set an end date",
        ));
    }
    // A loan's payout is in the books.
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM employee_loans WHERE employee_id = $1 AND company_id = $2)",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_one(&mut *tx)
    .await?
    {
        return Err(AppError::conflict(
            "employee_has_loans",
            "Employees with loans or advances cannot be deleted; set an end date",
        ));
    }
    // Attendance records are employment records too (docs/ATTENDANCE.md); an approved month may hold only absences.
    let timed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM attendance_shifts WHERE employee_id = $1) \
             OR EXISTS (SELECT 1 FROM leave_requests WHERE employee_id = $1) \
             OR EXISTS (SELECT 1 FROM attendance_timesheets WHERE employee_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if timed {
        return Err(AppError::conflict(
            "employee_has_attendance",
            "Employees with attendance or leave records cannot be deleted; set an end date",
        ));
    }
    // Their IBAN checks go too: never paid, there is nothing for them to evidence (UAE PDPL Art. 5(7)).
    sqlx::query(
        "WITH gone AS (DELETE FROM employees WHERE id = $1 AND company_id = $2 RETURNING id) \
         DELETE FROM iban_checks WHERE company_id = $2 AND subject = 'employee' AND subject_id IN (SELECT id FROM gone)",
    )
    .bind(id)
    .bind(ctx.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn list_runs(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Admin)?;
    Ok(Json(load_runs(&st, &ctx).await?.iter().map(Run::summary).collect()))
}

#[derive(Deserialize)]
struct MonthIn {
    month: String,
}

async fn post_run(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<MonthIn>) -> AppResult<Response> {
    let run = create_run(&st, &ctx, &req.month).await?;
    Ok((StatusCode::CREATED, Json(run_json(&st, &ctx, &run).await?)).into_response())
}

async fn read_run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    Ok(Json(run_json(&st, &ctx, &load_run(&st, &ctx, id).await?).await?))
}

#[derive(Deserialize)]
struct LineIn {
    employee_id: Uuid,
    #[serde(default)]
    variable: Decimal,
    /// The earlier months whose wages `variable` holds, of those the draft offers (`arrears`); left out, as they are.
    arrears: Option<Vec<String>>,
    /// Without `deduction_items`: the line's deductions as one `other` deduction (the pension share and attendance's
    /// half-pay days come on top).
    #[serde(default)]
    deductions: Decimal,
    #[serde(default)]
    leave_days: u32,
    /// Every typed deduction of the line (loan instalments included: leaving one out skips it this month).
    deduction_items: Option<Vec<Deduction>>,
    /// Unused annual leave days paid in cash this month, by agreement (Executive Regulation Art. 19(1)).
    #[serde(default)]
    leave_encashment_days: Decimal,
    /// A contractual air ticket paid with the run.
    #[serde(default)]
    air_ticket: Decimal,
}

#[derive(Deserialize)]
struct RunIn {
    updated_at: Option<String>,
    lines: Vec<LineIn>,
    /// Answers the run as these lines would make it, and saves nothing.
    #[serde(default)]
    preview: bool,
}

async fn update_run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RunIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut run = load_run(&st, &ctx, id).await?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be changed"));
    }
    if let Some(revision) = &req.updated_at {
        run.check_revision(revision)?;
    }
    if run.kind != "regular" {
        return Err(AppError::conflict(
            "settlement_run",
            "Delete the draft settlement and create it again to change it",
        ));
    }
    let (employees, loans) = (load_employees(&st, &ctx).await?, loans::load(&st, &ctx, None).await?);
    let runs = load_runs(&st, &ctx).await?;
    let mut terms = provisions::Terms::load(&st, &ctx).await?;
    terms.bases = pension::bases(&st, &ctx, &employees, &runs, run.month).await?;
    let register = imported(&run);
    let (booked_on, month) = (run.booked_on(), run.month);
    // Encashing more leave than is left is refused where Attendance keeps the balance.
    let encashing = req.lines.iter().any(|l| !l.leave_encashment_days.is_zero());
    let balances = match encashing {
        true => crate::attendance::annual_balances(&st, &ctx, &employees, month_bounds(run.month).1, None).await?,
        false => None,
    };
    let mut e = Errors::default();
    let max = Decimal::from(10_000_000);
    for (i, line) in run.data.lines.iter_mut().enumerate() {
        let Some(input) = req.lines.iter().find(|l| l.employee_id == line.employee_id) else { continue };
        let f = |k: &str| format!("lines.{i}.{k}");
        let before = e.0.len();
        e.decimal(&f("variable"), input.variable, Decimal::ZERO, max, 2);
        e.decimal(&f("deductions"), input.deductions, Decimal::ZERO, max, 2);
        e.decimal(&f("air_ticket"), input.air_ticket, Decimal::ZERO, Decimal::from(1_000_000), 2);
        let days = input.leave_encashment_days;
        e.decimal(&f("leave_encashment_days"), days, Decimal::ZERO, Decimal::from(365), 2);
        if balances.as_ref().is_some_and(|b| days > b.get(&line.employee_id).map_or(Decimal::ZERO, |x| x.available)) {
            e.add(f("leave_encashment_days"), "exceeds_leave_balance");
        }
        line.air_ticket = input.air_ticket;
        line.variable = input.variable;
        if let Some(months) = &input.arrears {
            // An imported register pays what the other payroll system says.
            let mine = employees.iter().find(|x| x.id == line.employee_id && !register);
            let mine = mine.map_or(&[][..], std::slice::from_ref);
            line.arrears = arrears(month, &runs, mine, &terms).into_iter().map(|x| x.1).collect();
            line.arrears.retain(|a| months.contains(&a.month));
            if line.arrears.len() != months.len() {
                e.add(f("arrears"), "invalid");
            }
        }
        // Typed below them, the arrears are not in it: their month still waits.
        if line.variable < line.arrears_paid() {
            line.arrears.clear();
        }
        let items = match &input.deduction_items {
            Some(items) => items.clone(),
            None if input.deductions > Decimal::ZERO => {
                vec![Deduction { kind: "other".into(), amount: input.deductions, loan_id: None, note: None }]
            }
            None => Vec::new(),
        };
        // An instalment taken off that the line was not made with counts as offered: made again, it stays off.
        for d in std::mem::replace(&mut line.deduction_items, items) {
            let has = |items: &[Deduction]| items.iter().any(|x| x.loan_id == d.loan_id);
            if d.loan_id.is_some() && !has(&line.deduction_items) && !has(&line.offered) {
                line.offered.push(d);
            }
        }
        if line.deduction_items.len() > 20 {
            e.add(f("deduction_items"), "too_long");
        }
        for (k, d) in line.deduction_items.iter().enumerate() {
            let g = |x: &str| format!("lines.{i}.deduction_items.{k}.{x}");
            if !DEDUCTION_KINDS.contains(&d.kind.as_str()) {
                e.add(g("kind"), "invalid");
            }
            e.decimal(&g("amount"), d.amount, Decimal::new(1, 2), max, 2);
            e.opt_text(&g("note"), &d.note, 200);
            if d.unreferenced() {
                e.add(g("note"), "required");
            }
            let lends = ["loan", "advance"].contains(&d.kind.as_str());
            match d.loan_id.map(|id| loans.iter().find(|l| l.id == id && l.employee_id == line.employee_id)) {
                None if lends => e.add(g("loan_id"), "required"),
                Some(_) if !lends => e.add(g("loan_id"), "invalid"),
                Some(None) => e.add(g("loan_id"), "not_found"),
                // Art. 25(1)(a): a loan is recovered with the worker's written consent only.
                Some(Some(l)) if l.data.consent_file.is_none() => e.add(g("loan_id"), "consent_required"),
                Some(Some(l)) if !l.data.recoverable(booked_on, false) => e.add(g("loan_id"), "not_due"),
                _ => {}
            }
        }
        if input.leave_days > line.days() {
            e.add(f("leave_days"), "out_of_range");
        } else {
            line.leave_days = input.leave_days;
        }
        // The contributions and the terms the gratuity follows are the employee's as they are now.
        if let Some(emp) = employees.iter().find(|x| x.id == line.employee_id) {
            // A register's aggregate deductions and employer costs already include its contributions.
            if register {
                (line.pension, line.scheme) = (None, None);
            } else {
                set_pension(line, emp, &terms);
            }
            (line.hours_ratio, line.temporary) = (terms.ratio(&emp.data), terms.temporary.contains(&emp.id));
        }
        // Pay is worked out only from amounts within their limits: one beyond them would overflow.
        if e.0.len() > before {
            continue;
        }
        line.leave_encashment =
            (!days.is_zero()).then(|| provisions::Encashment { days, amount: settlement::days_of(line.fixed, days) });
        line.recompute();
        if !register {
            line.allocate(pension_owed(&runs, line.employee_id, booked_on), Decimal::ZERO);
        }
        if line.net() < Decimal::ZERO {
            e.add(f("deductions"), "exceeds_pay");
        }
    }
    e.finish()?;
    if !register {
        once(&mut run.data.lines, &runs, run.month, &terms);
    }
    if req.preview {
        return Ok(Json(run_json(&st, &ctx, &run).await?));
    }
    let mut tx = ctx.begin(&st.db).await?;
    crate::revisions::track(&mut tx, &ctx, "payroll_runs", id, &run.data).await?;
    run.updated_at = save_run_in(&mut tx, &ctx, &run, "draft").await?;
    ctx.audit_tx(&mut tx, "payroll.run_updated", json!({ "run_id": id })).await?;
    tx.commit().await?;
    Ok(Json(run_json(&st, &ctx, &run).await?))
}

async fn delete_run(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(shown): Query<v::Shown>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let run = load_run(&st, &ctx, id).await?;
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be deleted"));
    }
    if let Some(revision) = &shown.updated_at {
        run.check_revision(revision)?;
    }
    // Changed, approved or paid since it was read: it stays.
    let mut tx = ctx.begin(&st.db).await?;
    let deleted = sqlx::query(
        "DELETE FROM payroll_runs WHERE id = $1 AND company_id = $2 AND status = 'draft' AND updated_at = $3",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(run.updated_at)
    .execute(&mut *tx)
    .await?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::conflict("run_changed", "This payroll run was changed or replaced meanwhile; reload it"));
    }
    ctx.audit_tx(&mut tx, "payroll.run_deleted", json!({ "run_id": id })).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
struct ApproveIn {
    updated_at: Option<String>,
    /// Approve UAE nationals paid below the minimum wage anyway, for this reason (audited).
    minimum_wage_override: Option<String>,
}

/// Approves the reviewed revision of a draft run. The answer's `warnings` lists the workers the WPS 85% rule counts as
/// unpaid (`under_85`), and the run itself when it transfers less than 85% of the wages due (`run_under_85`).
async fn post_approve(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    body: axum::body::Bytes,
) -> AppResult<Json<Value>> {
    let req: ApproveIn = match body.iter().all(u8::is_ascii_whitespace) {
        true => ApproveIn::default(),
        false => serde_json::from_slice(&body).map_err(|_| AppError::bad_request("Invalid JSON"))?,
    };
    let reason = req.minimum_wage_override.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    let run = approve_run(&st, &ctx, id, req.updated_at.as_deref(), reason).await?;
    let mut out = run_json(&st, &ctx, &run).await?;
    let below = run.wps_ratio(Decimal::ZERO).is_some_and(|r| r < Decimal::from(85));
    let workers = run.under_85().into_iter().map(|e| json!({ "code": "under_85", "employee_id": e }));
    out["warnings"] = json!(workers.chain(below.then(|| json!({ "code": "run_under_85" }))).collect::<Vec<_>>());
    Ok(Json(out))
}

#[derive(Deserialize)]
struct ApplyIn {
    updated_at: Option<String>,
    employee_ids: Vec<Uuid>,
    #[serde(default)]
    remove: bool,
}

/// Adds approved timesheets' suggestions to draft run lines (or takes them back out): the amounts added
/// before are reversed first, so applying twice never counts twice.
async fn post_attendance(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<ApplyIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut tx = ctx.begin(&st.db).await?;
    // Every run locked while the timesheets are claimed: two runs never take one, and none is reopened
    // meanwhile (`uses_timesheet` locks them too, in the same order).
    let mut runs = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {RUN_COLUMNS} FROM payroll_runs WHERE company_id = $1 ORDER BY id FOR UPDATE"
    )))
    .bind(ctx.id)
    .fetch_all(&mut *tx)
    .await?
    .iter()
    .map(|r| decode_run(&ctx, r))
    .collect::<AppResult<Vec<Run>>>()?;
    let at = runs.iter().position(|r| r.id == id).ok_or_else(AppError::not_found)?;
    let employees = load_employees(&st, &ctx).await?;
    let mut terms = provisions::Terms::load(&st, &ctx).await?;
    // With this draft among the runs: in the year's base month its own pay is the base.
    terms.bases = pension::bases(&st, &ctx, &employees, &runs, runs[at].month).await?;
    let mut run = runs.swap_remove(at);
    if run.status != "draft" {
        return Err(AppError::conflict("not_draft", "Only a draft run can be changed"));
    }
    if let Some(revision) = &req.updated_at {
        run.check_revision(revision)?;
    }
    if run.kind != "regular" {
        return Err(AppError::conflict("settlement_run", "A final settlement takes no attendance"));
    }
    if imported(&run) {
        return Err(AppError::conflict(
            "imported_run",
            "An imported run keeps the pay of the payroll system it came from; add attendance there",
        ));
    }
    let suggested = attendance_suggestions(&st, &ctx, &run, &runs).await?;
    let mut e = Errors::default();
    let mut changed = 0;
    let booked_on = run.booked_on();
    for (i, line) in run.data.lines.iter_mut().enumerate().filter(|(_, l)| req.employee_ids.contains(&l.employee_id)) {
        line.itemise();
        line.take_attendance();
        if !req.remove {
            if let Some((_, a)) = suggested.iter().find(|(emp, _)| *emp == line.employee_id) {
                line.add_attendance(a.clone());
            }
        }
        // The unpaid days decide whether the month is contribution time, and the pay how much of the share it carries.
        if let Some(emp) = employees.iter().find(|x| x.id == line.employee_id) {
            set_pension(line, emp, &terms);
        }
        line.allocate(pension_owed(&runs, line.employee_id, booked_on), Decimal::ZERO);
        if line.leave_days > line.days() {
            e.add(format!("lines.{i}.leave_days"), "out_of_range");
        }
        if line.net() < Decimal::ZERO {
            e.add(format!("lines.{i}.deductions"), "exceeds_pay");
        }
        changed += 1;
    }
    e.finish()?;
    once(&mut run.data.lines, &runs, run.month, &terms);
    run.updated_at = save_run_in(&mut tx, &ctx, &run, "draft").await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "payroll.attendance_applied",
        json!({ "run_id": id, "employees": changed, "remove": req.remove }),
    )
    .await;
    Ok(Json(run_json(&st, &ctx, &run).await?))
}

#[derive(Deserialize)]
struct PaidIn {
    date: String,
}

async fn post_paid(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<PaidIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let date = v::parse_date(&req.date).ok_or_else(|| AppError::field("date", "invalid_date"))?;
    // Never while its salary file is being sent to the bank or asked about (`bank::lease`).
    let lease = bank::lease(&st, id).await?;
    let res = paid_held(&st, &ctx, id, date).await;
    lease.release().await; // on errors too
    res
}

async fn paid_held(st: &AppState, ctx: &CompanyCtx, id: Uuid, date: Date) -> AppResult<Json<Value>> {
    let mut run = load_run(st, ctx, id).await?;
    if run.status != "approved" {
        return Err(AppError::conflict("not_approved", "Approve the run before marking it paid"));
    }
    crate::filings::ensure_books_open(&st.db, ctx.id, [date]).await?; // the payment posts on its date
    loans::check_payment(st, ctx, &run, date).await?;
    run.status = "paid".into();
    run.data.paid_on = Some(date.to_string());
    run.data.paid_by = Some(ctx.auth.name.clone());
    let account = load_settings(st, ctx).await?.payment_account.unwrap_or_else(|| acct::BANK.into());
    run.data.paid_from = Some(account.clone());
    // The expense claims paid with the run are reimbursed in the same transaction.
    let mut tx = ctx.begin(&st.db).await?;
    run.updated_at = save_run_in(&mut tx, ctx, &run, "approved").await?;
    let claims = crate::claims::settle_run(&mut tx, ctx, id, date, &account).await?;
    ctx.audit_tx(&mut tx, "payroll.run_paid", json!({ "run_id": id, "date": date.to_string(), "claims": claims }))
        .await?;
    tx.commit().await?;
    Ok(Json(run_json(st, ctx, &run).await?))
}

/// The run's WPS file, under the run's lease (`bank::lease`): never once the bank has, or may have, a file of the
/// run (it could be paid twice); the first download is recorded on the run before the file leaves, so the run is then
/// never sent through the bank as well, and only once its copy is archived: a download that failed records nothing.
async fn get_sif(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let lease = bank::lease(&st, id).await?;
    let res = async {
        let mut run = load_run(&st, &ctx, id).await?;
        if run.status == "draft" {
            return Err(AppError::conflict("not_approved", "Approve the run before creating the salary file"));
        }
        let settings = load_settings(&st, &ctx).await?;
        if settings.validate().is_err() {
            return Err(AppError::conflict(
                "payroll_settings_missing",
                "Add the employer WPS details in payroll settings",
            ));
        }
        if bank::with_bank(&st, &ctx, id).await? {
            return Err(AppError::conflict(
                "bank_file_sent",
                "This run's salaries were sent through the bank: no WPS file for it (it could be paid twice)",
            ));
        }
        let (content, name) = sif(&settings, run.month, &run.salary_lines(), uae_now());
        // The exact file the member takes to the bank, kept (Tax archive → Bank files). An archived copy whose record
        // below fails is one more copy that never left; a record without one would bar the bank for nothing.
        crate::files::archive_bank_file(&st, &ctx, &name, content.as_bytes(), "text/plain", ("payroll_run", id))
            .await?;
        if run.data.sif_at.is_none() {
            run.data.sif_at = Some(rfc3339(OffsetDateTime::now_utc()));
            let status = run.status.clone();
            save_run(&st, &ctx, &run, &status).await?;
        }
        Ok((content, name))
    }
    .await;
    lease.release().await; // on errors too
    let (content, name) = res?;
    ctx.audit(&st.db, "payroll.sif_created", json!({ "run_id": id })).await; // the name holds the employer id
    // JSON, because the file name carries the creation time and must match the SCR record.
    Ok(Json(json!({ "name": name, "content": content })).into_response())
}

/// The lines of an approved run that pay to other details than their employees have now: `(line, employee)`.
fn stale_details<'a>(run: &Run, employees: &'a [Employee]) -> Vec<(usize, &'a Employee)> {
    let lines = run.data.lines.iter().enumerate();
    let stale = |(i, l): (usize, &RunLine)| {
        let e = employees.iter().find(|e| e.id == l.employee_id)?;
        let same = (&e.data.routing_code, &e.data.iban, &e.data.person_id) == (&l.routing_code, &l.iban, &l.person_id);
        (!same).then_some((i, e))
    };
    lines.filter_map(stale).collect()
}

#[derive(Deserialize)]
struct RenewIn {
    updated_at: String,
}

/// Takes the employees' bank details and labour card numbers of today into an approved run nothing of which is paid or
/// with the bank: a wrong IBAN found after approval. What is paid, the entries and the approval stay. Under the run's
/// lease, as its salary file is made and sent; a file downloaded before stays in the archive beside the next one.
async fn post_bank_details(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(req): Input<RenewIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let lease = bank::lease(&st, id).await?;
    let res = renew_details(&st, &ctx, id, &req.updated_at).await;
    lease.release().await; // on errors too
    Ok(Json(run_json(&st, &ctx, &res?).await?))
}

async fn renew_details(st: &AppState, ctx: &CompanyCtx, id: Uuid, revision: &str) -> AppResult<Run> {
    let mut run = load_run(st, ctx, id).await?;
    if run.status != "approved" {
        return Err(AppError::conflict(
            "not_approved",
            "Only an approved run that is not paid yet can take new bank details",
        ));
    }
    run.check_revision(revision)?;
    if bank::with_bank(st, ctx, id).await? {
        return Err(AppError::conflict(
            "details_with_bank",
            "This run's salaries were sent through the bank: their bank details cannot change",
        ));
    }
    let mut tx = ctx.begin(&st.db).await?;
    let staff: Vec<Uuid> = run.data.lines.iter().map(|l| l.employee_id).collect();
    keep_employees(&mut tx, ctx, &staff).await?;
    let employees = load_employees(st, ctx).await?;
    let stale = stale_details(&run, &employees);
    if stale.is_empty() {
        return Ok(run);
    }
    let mut e = Errors::default();
    for (i, x) in &stale {
        let d = &x.data;
        for (field, ok) in [
            ("person_id", digits(&d.person_id, 1, 14)),
            ("routing_code", digits(&d.routing_code, 9, 9)),
            ("iban", wps_account(&d.iban)),
        ] {
            if !ok {
                e.add(format!("lines.{i}.{field}"), "invalid");
            }
        }
    }
    e.finish()?;
    for (i, x) in &stale {
        let l = &mut run.data.lines[*i];
        l.routing_code.clone_from(&x.data.routing_code);
        l.iban.clone_from(&x.data.iban);
        l.person_id.clone_from(&x.data.person_id);
    }
    crate::revisions::track(&mut tx, ctx, "payroll_runs", id, &run.data).await?;
    run.updated_at = save_run_in(&mut tx, ctx, &run, "approved").await?;
    let changed: Vec<Uuid> = stale.iter().map(|(_, x)| x.id).collect();
    ctx.audit_tx(&mut tx, "payroll.bank_details_renewed", json!({ "run_id": id, "employees": changed })).await?;
    tx.commit().await?;
    Ok(run)
}

/// Whether the run's WPS file was downloaded: recorded on the run; for one downloaded before that record existed, the
/// audit log's `payroll.sif_created`; a run restored from a backup without the record counts as downloaded.
async fn sif_downloaded(st: &AppState, ctx: &CompanyCtx, run: &Run) -> AppResult<bool> {
    // Taking the approval back needed the word that the bank did not get an earlier file.
    if run.data.sif_at.is_some() || !run.data.taken_back.is_empty() {
        return Ok(run.data.sif_at.is_some());
    }
    let created: OffsetDateTime =
        sqlx::query_scalar("SELECT created_at FROM payroll_runs WHERE id = $1 AND company_id = $2")
            .bind(run.id)
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    crate::backup::logged_or_restored(st, ctx, "payroll.sif_created", "run_id", run.id, created).await
}

/// The run's pension contributions per employee, by scheme, for the funds' monthly schedules. `payable` (the
/// employee's and the employer's shares, what the employer pays the fund) adds up to what the run credits to 2310;
/// the government's share is the fund's to collect.
async fn get_pension(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let run = load_run(&st, &ctx, id).await?;
    let employees = load_employees(&st, &ctx).await?;
    let paid = run.salary_lines();
    let mut lines: Vec<(&RunLine, &str, &str, &pension::Contribution)> =
        paid.iter().flat_map(|l| l.contributions().map(move |(start, end, c)| (l, start, end, c))).collect();
    lines.sort_by(|a, b| (&a.3.scheme, &a.0.name, a.1).cmp(&(&b.3.scheme, &b.0.name, b.1)));
    let number = |l: &RunLine| {
        employees.iter().find(|e| e.id == l.employee_id).and_then(|e| e.data.pension.as_ref()?.number.clone())
    };
    let header = [
        "scheme",
        "employee",
        "pension_number",
        "emirates_id_or_labour_card",
        "period_start",
        "period_end",
        "contribution_salary",
        "employee_share",
        "employer_share",
        "government_share",
        "payable",
    ];
    let rows = lines.iter().map(|(l, start, end, c)| {
        vec![
            json!(c.scheme),
            json!(l.name),
            json!(number(l)),
            json!(l.person_id),
            json!(start),
            json!(end),
            json!(c.salary),
            json!(c.employee),
            json!(c.employer),
            json!(c.government),
            json!(round2(c.employee + c.employer)),
        ]
    });
    ctx.audit(&st.db, "payroll.pension_exported", json!({ "run_id": id })).await;
    let name = format!("pension-contributions-{}.csv", month_key(run.month));
    Ok(crate::io::download("text/csv; charset=utf-8", name, crate::io::csv(&header, rows)))
}

/// The run's savings-scheme contributions per employee (DEWS or the alternative end-of-service scheme), for the
/// scheme's monthly schedule: they add up to what the run credits to 2320.
async fn get_scheme(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let run = load_run(&st, &ctx, id).await?;
    let header =
        ["scheme", "employee", "labour_card", "period_start", "period_end", "rate_percent", "basic", "contribution"];
    let lines = run.salary_lines();
    let owed = lines.iter().flat_map(|l| l.savings_owed().map(move |(start, end, c)| (l, start, end, c)));
    let rows = owed.map(|(l, start, end, c)| {
        vec![
            json!(c.scheme),
            json!(l.name),
            json!(l.person_id),
            json!(start),
            json!(end),
            json!(c.rate),
            json!(c.salary),
            json!(c.amount),
        ]
    });
    let csv = crate::io::csv(&header, rows);
    ctx.audit(&st.db, "payroll.scheme_exported", json!({ "run_id": id })).await;
    let name = format!("eos-scheme-contributions-{}.csv", month_key(run.month));
    Ok(crate::io::download("text/csv; charset=utf-8", name, csv))
}

/// A bank line paid the run (`Some((date, account))`) or that match was undone (`None`), from the bank module's
/// `payroll_run` match: an approved run becomes paid on the line's date from its account.
/// A match moves only the salary payment. Claims outside the SIF have separate bank debits.
/// The undo puts back what the match changed. Both dates must be open. In the transaction that saves the line; a match
/// holds the run's lease (`bank::lease`): never paid while its salary file is being sent to the bank or asked about.
pub(crate) async fn settle_bank(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    line: Uuid,
    paid: Option<(Date, &str)>,
) -> AppResult<()> {
    let mut run = load_run(st, ctx, id).await?;
    let from = run.status.clone();
    let mut undo_legacy_claims = false;
    let mut dates: Vec<Date> = run.data.paid_on.as_deref().and_then(v::parse_date).into_iter().collect();
    match paid {
        Some((date, account)) => {
            // Named by this very line, which did not know it (a match cut off in between): this one completes it.
            let named = run.data.bank.take_if(|b| b.line == line);
            if !["approved", "paid"].contains(&from.as_str()) || run.data.bank.is_some() {
                return Err(AppError::field("links", "run_not_payable"));
            }
            loans::check_payment(st, ctx, &run, date).await?;
            let before = run.data.paid_on.clone().zip(run.data.paid_from.clone());
            run.data.bank = named.or(Some(BankPayment { line, before, salary_only: true }));
            run.status = "paid".into();
            run.data.paid_on = Some(date.to_string());
            run.data.paid_from = Some(account.to_string());
            run.data.paid_by.get_or_insert_with(|| ctx.auth.name.clone());
            dates.push(date);
        }
        None => {
            let Some(b) = run.data.bank.take().filter(|b| b.line == line) else { return Ok(()) };
            undo_legacy_claims = !b.salary_only;
            match b.before {
                Some((on, account)) => {
                    dates.extend(v::parse_date(&on));
                    (run.data.paid_on, run.data.paid_from) = (Some(on), Some(account));
                }
                // Returned salaries are of a paid run (`record_return`): they go first.
                None if !run.data.returns.is_empty() => {
                    return Err(AppError::conflict(
                        "salary_returned",
                        "Undo the returned salaries of this run on their bank lines first",
                    ));
                }
                None => {
                    run.status = "approved".into();
                    (run.data.paid_on, run.data.paid_from, run.data.paid_by) = (None, None, None);
                }
            }
        }
    }
    if run.data.paid_on.as_ref().is_some_and(|on| run.data.returns.iter().any(|x| &x.date < on)) {
        return Err(AppError::conflict("salary_returned", "The salary cannot be paid after its return"));
    }
    crate::filings::ensure_books_open(&st.db, ctx.id, dates).await?;
    save_run_in(&mut *tx, ctx, &run, &from).await?;
    if undo_legacy_claims {
        crate::claims::unsettle_run(&mut *tx, ctx, id).await?;
        if let (Some(on), Some(account)) = (run.data.paid_on.as_deref().and_then(v::parse_date), &run.data.paid_from) {
            crate::claims::settle_run(&mut *tx, ctx, id, on, account).await?;
        }
    }
    let undone = paid.is_none();
    ctx.audit_tx(tx, "payroll.run_paid", json!({ "run_id": id, "via": "bank", "undone": undone })).await
}

/// The bank lines payroll runs name: `(line, run, employee)`, the run's own payment (`None`) or a returned salary.
/// `bank` compares them with what the lines know.
pub(crate) async fn named_lines(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Uuid, Option<Uuid>)>> {
    let runs = load_runs(st, ctx).await?;
    // Returns before the payment they are of: that is the order they are undone in.
    let returns = runs.iter().flat_map(|r| r.data.returns.iter().rev().map(|x| (x.line, r.id, Some(x.employee_id))));
    let paid = runs.iter().filter_map(|r| Some((r.data.bank.as_ref()?.line, r.id, None)));
    Ok(returns.chain(paid).collect())
}

/// The run's lease for a bank line's match (`bank::lease`).
pub(crate) async fn hold(st: &AppState, run: Uuid) -> AppResult<crate::Lease> {
    bank::lease(st, run).await
}

/// Replay the employee's signed movements by bank date, in match order within a day.
/// Each repayment makes that amount returnable again. A later credit cannot fund an earlier debit.
fn valid_returns(data: &RunData, employee: Uuid, net: Decimal, candidate: Option<(Date, Decimal)>) -> bool {
    let Some(paid) = data.paid_on.as_deref().and_then(v::parse_date) else { return false };
    let mut moves = Vec::new();
    for x in data.returns.iter().filter(|x| x.employee_id == employee) {
        let Some(date) = v::parse_date(&x.date) else { return false };
        moves.push((date, x.amount));
    }
    moves.extend(candidate);
    moves.sort_by_key(|&(date, _)| date);
    let mut outstanding = Decimal::ZERO;
    moves.into_iter().all(|(date, amount)| {
        outstanding += amount;
        date >= paid && outstanding >= Decimal::ZERO && outstanding <= net
    })
}

/// A bank line returned an employee's salary of a paid run (`amount` > 0, it is owed again) or paid it again
/// (< 0), from the bank module's `payroll_return` match; `None` undoes it. What is paid again never exceeds what
/// came back, nor what came back the employee's net pay. In the transaction that saves the line.
pub(crate) async fn record_return(
    st: &AppState,
    tx: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    id: Uuid,
    employee: Uuid,
    line: Uuid,
    entry: Option<(Date, &str, Decimal)>,
) -> AppResult<String> {
    let mut run = load_run(st, ctx, id).await?;
    if run.status != "paid" {
        return Err(AppError::field("links", "run_not_paid"));
    }
    let l = run
        .data
        .lines
        .iter()
        .find(|l| l.employee_id == employee)
        .ok_or_else(|| AppError::field("links", "not_in_run"))?;
    // No name: bank lines show to members without payroll.
    let label = format!("Payroll {} · returned salary", month_key(run.month));
    let net = l.net();
    match entry {
        Some((date, account, amount)) => {
            // Recorded by this very line, which did not know it (a match cut off in between): this one replaces it.
            run.data.returns.retain(|x| x.line != line);
            if amount.is_zero() || !valid_returns(&run.data, employee, net, Some((date, amount))) {
                return Err(AppError::field("links", "allocations_must_equal_amount"));
            }
            crate::filings::ensure_books_open(&st.db, ctx.id, [date]).await?;
            run.data.returns.push(Returned {
                line,
                employee_id: employee,
                date: date.to_string(),
                account: account.into(),
                amount,
            });
        }
        None => {
            let Some(at) = run.data.returns.iter().position(|x| x.line == line) else { return Ok(label) };
            let x = run.data.returns.remove(at);
            if x.employee_id != employee || !valid_returns(&run.data, employee, net, None) {
                return Err(AppError::conflict("return_paid_again", "Undo the later salary movements first"));
            }
            if let Some(d) = v::parse_date(&x.date) {
                crate::filings::ensure_books_open(&st.db, ctx.id, [d]).await?;
            }
        }
    }
    save_run_in(&mut *tx, ctx, &run, "paid").await?;
    let details = json!({ "run_id": id, "employee_id": employee, "undone": entry.is_none() });
    ctx.audit_tx(tx, "payroll.salary_returned", details).await?;
    Ok(label)
}

/// What payroll will pay, for the cash-flow forecast (B152): approved runs not paid yet, each with the day its pay is
/// due and its net, and the latest regular run's month and net as the estimate of a month to come. Nothing without a
/// view of payroll totals.
pub(crate) async fn forecast(
    st: &AppState,
    ctx: &CompanyCtx,
) -> AppResult<(Vec<(Date, Decimal, String)>, Option<(Date, Decimal)>)> {
    if !ctx.payroll_totals {
        return Ok((Vec::new(), None));
    }
    let runs = load_runs(st, ctx).await?;
    let open = runs
        .iter()
        .filter(|r| r.status == "approved")
        .map(|r| (r.due_on(), totals(&r.data.lines).2, format!("Payroll {}", month_key(r.month))))
        .collect();
    let last = runs.iter().filter(|r| r.kind == "regular" && r.status != "draft").max_by_key(|r| r.month);
    Ok((open, last.map(|r| (r.month, totals(&r.data.lines).2))))
}

/// Approved and paid runs a money-out bank line could be the payment of: the run's net in AED.
pub(crate) async fn payable_runs(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, String, Date, Decimal)>> {
    if !ctx.payroll_totals {
        return Ok(Vec::new());
    }
    Ok(load_runs(st, ctx)
        .await?
        .into_iter()
        .filter(|r| r.status != "draft" && r.data.bank.is_none())
        .map(|r| {
            let label = match r.kind.as_str() {
                "settlement" => format!("Final settlement {}", month_key(r.month)),
                _ => format!("Payroll {}", month_key(r.month)),
            };
            let date = r.data.paid_on.as_deref().and_then(v::parse_date).unwrap_or_else(|| r.due_on());
            (r.id, label, date, totals(&r.data.lines).2)
        })
        .collect())
}

/// Employees of paid runs whose remaining pay could be coming back (`aed` > 0), or whose
/// returned salary could be paid again (`aed` < 0, exactly what is open): (run, employee, label, the run's payment
/// date).
pub(crate) async fn returnable(
    st: &AppState,
    ctx: &CompanyCtx,
    aed: Decimal,
    date: Date,
) -> AppResult<Vec<(Uuid, Uuid, String, String)>> {
    let mut out = Vec::new();
    for r in load_runs(st, ctx).await?.iter().filter(|r| r.status == "paid") {
        for l in &r.data.lines {
            let mine = r.data.returns.iter().filter(|x| x.employee_id == l.employee_id);
            let open: Decimal = mine.map(|x| x.amount).sum();
            let exact = (aed > Decimal::ZERO && open + aed == l.net()) || (aed < Decimal::ZERO && open == -aed);
            if exact && valid_returns(&r.data, l.employee_id, l.net(), Some((date, aed))) {
                let paid = r.data.paid_on.clone().unwrap_or_default();
                out.push((r.id, l.employee_id, format!("{} · {}", month_key(r.month), l.name), paid));
            }
        }
    }
    Ok(out)
}

/// The run's label and net pay, for a `payroll_run` match.
pub(crate) async fn run_net(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<(String, Decimal)> {
    let run = load_run(st, ctx, id).await.map_err(|_| AppError::field("links", "invalid"))?;
    let what = if run.kind == "settlement" { "Final settlement" } else { "Payroll" };
    Ok((format!("{what} {}", month_key(run.month)), totals(&run.data.lines).2))
}

#[derive(Deserialize)]
struct AsOf {
    as_of: Option<String>,
}

async fn get_gratuity(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<AsOf>) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let as_of = match q.as_of.as_deref() {
        Some(d) => v::parse_date(d).ok_or_else(|| AppError::field("as_of", "invalid_date"))?,
        None => uae_now().date(),
    };
    Ok(Json(gratuity_report(&st, &ctx, as_of, None).await?))
}

// ---------------------------------------------------------------------------
// Agent and MCP tools
// ---------------------------------------------------------------------------

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

const MONTH: &str = "Salary month as YYYY-MM";

pub const TOOLS: &[Tool] = &[
    Tool {
        name: "list_employees",
        description: "List employees with designation, nationality, joining and end dates and fixed monthly pay. Admins only.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || obj(json!({ "include_leavers": { "type": "boolean" } }), &[]),
    },
    Tool {
        name: "get_payroll_summary",
        description: "Payroll runs with gross, deductions, net and status; with a month, that run's per-employee lines and, of a draft, what is not as on it now (outdated: tell the user before approving) and what approval refuses (problems).",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || obj(json!({ "month": { "type": "string", "description": MONTH } }), &[]),
    },
    Tool {
        name: "create_payroll_run",
        description: "Create a draft payroll run for a month with every employee employed in it (fixed pay pro rata).",
        access: Access::Write,
        min_role: Role::Admin,
        schema: || obj(json!({ "month": { "type": "string", "description": MONTH } }), &["month"]),
    },
    Tool {
        name: "approve_payroll_run",
        description: "Approve the draft payroll run of a month, which books salaries and allows the WPS salary file.",
        access: Access::Critical,
        min_role: Role::Admin,
        schema: || {
            obj(
                json!({
                    "month": { "type": "string", "description": MONTH },
                    "updated_at": { "type": "string", "description": "Revision from the reviewed draft in get_payroll_summary or create_payroll_run" }
                }),
                &["month", "updated_at"],
            )
        },
    },
    Tool {
        name: "get_final_settlement",
        description: "An employee's end-of-service final settlement: gratuity, leave not taken, notice pay, ticket, overtime of approved timesheets, loans deducted, what the pay could not cover, net, due date (14 days after the last day, Labour Law Art. 53; 10 days for a death, Art. 15) and status.",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || obj(json!({ "employee": { "type": "string", "description": "Name or id" } }), &["employee"]),
    },
    Tool {
        name: "create_final_settlement",
        description: "Create the draft final settlement of a leaver for their last working day: gratuity (Art. 51), leave not taken on the basic wage from the attendance balance, notice pay, repatriation ticket, salary days no pay run pays, approved timesheets no pay run took, outstanding loans deducted as far as the law and the pay allow. Approve and pay it like a pay run.",
        access: Access::Critical,
        min_role: Role::Admin,
        schema: || {
            obj(
                json!({ "employee": { "type": "string", "description": "Name or id" },
                        "last_day": { "type": "string", "description": "YYYY-MM-DD" },
                        "reason": { "type": "string", "enum": settlement::REASONS },
                        "known_on": { "type": "string", "description": "Reason death: the day the employer learned of it, YYYY-MM-DD; default the last day" },
                        "notice_days": { "type": "integer", "description": "Notice not served, paid in lieu (0-90)" },
                        "notice_by_worker": { "type": "boolean", "description": "The worker owes the notice: deducted" },
                        "leave_days": { "type": "string", "description": "Unused annual leave days; default: the attendance balance" },
                        "salary_days": { "type": "integer", "description": "Days worked in the last month that no pay run pays; default 0" },
                        "without_timesheets": { "type": "boolean", "description": "Leave out the approved timesheets no pay run took (time off given instead); default: they are included" },
                        "ticket": { "type": "string", "description": "Repatriation ticket in AED" } }),
                &["employee", "last_day", "reason"],
            )
        },
    },
    Tool {
        name: "get_gratuity_estimate",
        description: "End-of-service gratuity per employee under UAE Labour Law Art. 51 (entitlement and accounting provision).",
        access: Access::Read,
        min_role: Role::Admin,
        schema: || {
            obj(
                json!({ "employee": { "type": "string", "description": "Name or id; omit for everyone" },
                        "as_of": { "type": "string", "description": "YYYY-MM-DD, default today" } }),
                &[],
            )
        },
    },
];

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "employees.data",
        aad: "employees",
        select: "SELECT id, data FROM employees WHERE company_id = $1",
        update: "UPDATE employees SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "payroll_runs.data",
        aad: "payroll_runs",
        select: "SELECT id, data FROM payroll_runs WHERE company_id = $1",
        update: "UPDATE payroll_runs SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "employee_loans.data",
        aad: "employee_loans",
        select: "SELECT id, data FROM employee_loans WHERE company_id = $1",
        update: "UPDATE employee_loans SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "companies.payroll_enc",
        aad: "companies-payroll",
        select: "SELECT id, payroll_enc AS data FROM companies WHERE id = $1 AND payroll_enc IS NOT NULL",
        update: "UPDATE companies SET payroll_enc = $2 WHERE id = $1",
    },
];

pub async fn call(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> ToolResult {
    let tool = TOOLS.iter().find(|t| t.name == name)?;
    if let Err(e) = ctx.require(tool.min_role) {
        return Some(Err(e));
    }
    Some(run_tool(st, ctx, name, input).await)
}

/// The settlement a tool call asks for. What it sends must be readable: nothing falls back to a default unsaid.
fn settlement_request(input: &Value, employee: Uuid) -> AppResult<settlement::SettlementIn> {
    use rust_decimal::prelude::ToPrimitive;
    let text = |k: &str| input[k].as_str().map(str::trim).unwrap_or_default().to_string();
    let number = |k: &str| crate::agent::tool_decimal(input, k, k);
    let days = |k: &str| {
        let n = number(k)?.unwrap_or_default();
        n.to_u32().filter(|_| n.fract().is_zero()).ok_or_else(|| AppError::field(k, "out_of_range"))
    };
    let flag = |k: &str| match &input[k] {
        Value::Null => Ok(false),
        Value::Bool(b) => Ok(*b),
        Value::String(x) if x == "true" || x == "false" => Ok(x == "true"),
        _ => Err(AppError::field(k, "invalid")),
    };
    Ok(settlement::SettlementIn {
        employee_id: Some(employee),
        last_day: text("last_day"),
        reason: text("reason"),
        known_on: Some(text("known_on")),
        notice_days: days("notice_days")?,
        notice_by_worker: flag("notice_by_worker")?,
        leave_days: number("leave_days")?,
        ticket: number("ticket")?.unwrap_or_default(),
        salary_days: days("salary_days")?,
        without_timesheets: flag("without_timesheets")?,
        ..Default::default()
    })
}

/// The employee a tool names, by id or part of the name, when it is only one.
fn one_employee<'a>(employees: &'a [Employee], who: &str) -> AppResult<&'a Employee> {
    let who = who.trim();
    let mut found = employees.iter().filter(|e| e.named(who));
    match (found.next(), found.next()) {
        (Some(e), None) => Ok(e),
        _ => Err(AppError::field("employee", if who.is_empty() { "required" } else { "ambiguous_or_unknown" })),
    }
}

/// The card of `approve_payroll_run`.
pub(crate) async fn describe_approval(st: &AppState, ctx: &CompanyCtx, input: &Value) -> AppResult<String> {
    let run = find_run_by_month(st, ctx, input["month"].as_str().unwrap_or_default()).await?;
    let net = totals(&run.data.lines).2;
    let shown = Box::pin(run_json(st, ctx, &run)).await?;
    let (month, staff) = (month_key(run.month), run.data.lines.len());
    Ok(format!("Approve payroll run: {month}, {staff} employees, net AED {net}{}", differences(&shown["outdated"])))
}

/// What the page warns of on a draft: whose employment, pay or loan instalments are not as on it (`run_json`).
fn differences(outdated: &Value) -> String {
    let rows = outdated.as_array().map_or(&[][..], Vec::as_slice);
    if rows.is_empty() {
        return String::new();
    }
    let say = |x: &Value| {
        let (name, due) = (x["name"].as_str().unwrap_or_default(), x["amount"].as_str().unwrap_or_default());
        let what = match x["why"].as_str().unwrap_or_default() {
            "added" => "employed this month and not on this run".into(),
            "left" => "the days employed this month are others than on this run".into(),
            "coverage" => "another pension or savings scheme contribution".into(),
            "arrears" => "the wage of an earlier month on this run is not owed any more, or another".into(),
            "pay" => "another pay".into(),
            "loan" => format!("an instalment of AED {due} is due and not on this run"),
            _ => format!("the instalment due is AED {due}, this run has another amount"),
        };
        format!("{name}: {what}")
    };
    // The card has room for this many of the longest names.
    let named: Vec<String> = rows.iter().take(10).map(say).collect();
    let more = if rows.len() > 10 { format!("; and {} more", rows.len() - 10) } else { String::new() };
    format!(
        ". Not as on this run: {}{more}. Make the draft again on the Payroll page to take what changed; an instalment \
         changed or taken out by hand stays",
        named.join("; ")
    )
}

/// The card of a settlement the assistant prepared; the employee it names is written into the input.
pub(crate) async fn describe_settlement(st: &AppState, ctx: &CompanyCtx, input: &mut Value) -> AppResult<String> {
    let employees = load_employees(st, ctx).await?;
    let e = one_employee(&employees, input["employee"].as_str().unwrap_or_default())?;
    input["employee"] = json!(e.id);
    let r = settlement_request(input, e.id)?;
    let mut out = format!("Final settlement: {}, last day {}, {}", e.data.name, r.last_day, r.reason.replace('_', " "));
    if r.notice_days > 0 {
        let by = if r.notice_by_worker { "deducted" } else { "paid" };
        out += &format!(", {} days' notice {by}", r.notice_days);
    }
    out +=
        &r.leave_days.map_or(", leave days from the attendance balance".into(), |days| format!(", {days} leave days"));
    if !r.ticket.is_zero() {
        out += &format!(", ticket AED {}", r.ticket);
    }
    out += &format!(", {} salary days", r.salary_days);
    Ok(out + if r.without_timesheets { ", approved timesheets left out" } else { ", approved timesheets included" })
}

async fn run_tool(st: &AppState, ctx: &CompanyCtx, name: &str, input: &Value) -> AppResult<ToolOutput> {
    let s = |k: &str| input[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let link = Some(format!("/c/{}/payroll", ctx.id));
    let card = |summary: String| Some(ChatAction { tool: name.into(), ok: true, summary, link: link.clone() });
    match name {
        "list_employees" => {
            let today = uae_now().date();
            let all = input["include_leavers"] == true;
            let list: Vec<Value> = load_employees(st, ctx)
                .await?
                .iter()
                .filter(|e| all || e.data.end_date.as_deref().and_then(v::parse_date).is_none_or(|d| d >= today))
                .map(|e| json!({ "id": e.id, "name": e.data.name, "designation": e.data.designation, "nationality": e.data.nationality,
                                 "joining_date": e.data.joining_date, "end_date": e.data.end_date, "fixed_monthly": e.data.on(today).fixed(),
                                 "pay_changes": e.data.coming(today).map(|from| json!({ "from": from.to_string(), "fixed_monthly": e.data.fixed() })) }))
                .collect();
            Ok((json!({ "employees": list }), None))
        }
        "get_payroll_summary" => match s("month") {
            Some(m) => {
                let run = find_run_by_month(st, ctx, &m).await?;
                Ok((Box::pin(run_json(st, ctx, &run)).await?, None))
            }
            None => {
                Ok((json!({ "runs": load_runs(st, ctx).await?.iter().map(Run::summary).collect::<Vec<_>>() }), None))
            }
        },
        "create_payroll_run" => {
            let run = create_run(st, ctx, &s("month").unwrap_or_default()).await?;
            let (_, _, net) = totals(&run.data.lines);
            let mut summary =
                format!("Draft payroll {} for {} employees: net AED {net}", month_key(run.month), run.data.lines.len());
            let left_out = left_out_json(&load_employees(st, ctx).await?, &load_runs(st, ctx).await?, run.month);
            for x in left_out.as_array().into_iter().flatten() {
                summary += &format!(
                    ". Left out: {}, whose final settlement ended the service on {}",
                    x["name"].as_str().unwrap_or_default(),
                    x["last_day"].as_str().unwrap_or_default()
                );
            }
            let mut out = run.to_json();
            out["left_out"] = left_out;
            Ok((out, card(summary)))
        }
        "approve_payroll_run" => {
            let run = find_run_by_month(st, ctx, &s("month").unwrap_or_default()).await?;
            let run = approve_run(st, ctx, run.id, s("updated_at").as_deref(), None).await?;
            let mut summary = format!("Payroll {} approved", month_key(run.month));
            let total = |a: Option<provisions::Amounts>| a.map(|a| a.gratuity + a.leave + a.ticket).unwrap_or_default();
            if let Some(taken) = run.taken_over() {
                summary += &format!(
                    "; AED {} of provisions made before payroll ran here taken over, not booked again",
                    total(Some(taken))
                );
            }
            if run.data.left_over.is_some() {
                summary += &format!("; AED {} of them left that no employee has earned", total(run.data.left_over));
            }
            Ok((run.to_json(), card(summary)))
        }
        "get_final_settlement" | "create_final_settlement" => {
            let employees = load_employees(st, ctx).await?;
            let e = one_employee(&employees, &s("employee").unwrap_or_default())?;
            if name == "get_final_settlement" {
                let runs = load_runs(st, ctx).await?;
                let run = runs.iter().find(|r| r.data.settlement.as_ref().is_some_and(|x| x.employee_id == e.id));
                return Ok((run.map_or_else(|| json!({ "settlement": null }), Run::to_json), None));
            }
            let req = settlement_request(input, e.id)?;
            let run = settlement::create(st, ctx, req).await?;
            let net = totals(&run.data.lines).2;
            let mut summary = format!("Draft final settlement of {}: net AED {net}", e.data.name);
            for d in run.data.settlement.iter().flat_map(|s| &s.without_consent) {
                summary += &format!(". Not deducted, no signed consent: {} of AED {}", d.kind, d.amount);
            }
            Ok((run.to_json(), card(summary)))
        }
        "get_gratuity_estimate" => {
            let as_of = s("as_of").and_then(|d| v::parse_date(&d)).unwrap_or_else(|| uae_now().date());
            Ok((gratuity_report(st, ctx, as_of, s("employee").as_deref()).await?, None))
        }
        _ => Ok((json!({ "error": "unknown tool" }), None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;
    use time::macros::{date, datetime};

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn roles() -> Roles {
        Roles::of(&[])
    }

    fn terms() -> provisions::Terms {
        provisions::Terms::default()
    }

    /// Two parts of a run (two branches) merged: each part's salary and its deduction stay two lines, as on the
    /// payslips; the amount owed to staff is one line.
    #[test]
    fn parts_merge_without_netting_deductions() {
        let (run, day) = (Uuid::now_v7(), date!(2026 - 11 - 30));
        use crate::dimensions::Dims;
        let (a, b): (Dims, Dims) = ([(Uuid::now_v7(), d("100"))].into(), [(Uuid::now_v7(), d("100"))].into());
        let part = |dims: &Dims, gross: &str, other: &str, net: &str| {
            let lines = vec![
                PostLine::debit(acct::SALARIES, d(gross)).with_dims(dims),
                PostLine::credit(acct::SALARIES, d(other)).with_dims(dims),
                PostLine::credit(acct::SALARIES_PAYABLE, d(net)),
            ];
            let memo = "Salaries".to_string();
            (
                None,
                Posting { date: day, source: "payroll", source_id: Some(run), reference: String::new(), memo, lines },
            )
        };
        let merged = merge_parts(vec![part(&a, "1000", "100", "900"), part(&b, "2000", "200", "1800")], &[run].into());
        let lines: Vec<(&str, Decimal, Decimal)> =
            merged[0].1.lines.iter().map(|l| (l.account.as_str(), l.debit, l.credit)).collect();
        let z = Decimal::ZERO;
        assert_eq!(merged.len(), 1);
        assert_eq!(
            lines,
            [
                (acct::SALARIES, d("1000"), z),
                (acct::SALARIES, z, d("100")),
                (acct::SALARIES_PAYABLE, z, d("2700")),
                (acct::SALARIES, d("2000"), z),
                (acct::SALARIES, z, d("200")),
            ]
        );
    }

    fn item(kind: &str, amount: &str) -> Deduction {
        Deduction { kind: kind.into(), amount: d(amount), loan_id: None, note: None }
    }

    /// Debit minus credit per account over postings of one basis.
    fn balances(posts: &[(Option<Basis>, Posting)], basis: Basis) -> std::collections::BTreeMap<String, Decimal> {
        let mut out = std::collections::BTreeMap::new();
        for (_, p) in posts.iter().filter(|(b, _)| b.is_none_or(|b| b == basis)) {
            assert!(p.is_balanced(), "{p:?}");
            for l in &p.lines {
                *out.entry(l.account.clone()).or_insert(Decimal::ZERO) += l.debit - l.credit;
            }
        }
        out
    }

    fn line(fixed: &str, variable: &str, deductions: &str, leave: u32, start: &str, end: &str) -> RunLine {
        RunLine {
            employee_id: Uuid::nil(),
            name: "x".into(),
            person_id: "12345678".into(),
            routing_code: "803320101".into(),
            iban: "AE070331234567890123456".into(),
            fixed: d(fixed),
            basic: d(fixed),
            variable: d(variable),
            deductions: d(deductions),
            leave_days: leave,
            start: start.into(),
            end: end.into(),
            ..Default::default()
        }
    }

    /// Records doubled before the check existed: the run is refused while both are paid for the same days, and either one
    /// can still be edited (to end it), but no new double is made.
    #[test]
    fn one_person_is_paid_once() {
        let new = |id: u128, card: &str, eid: Option<&str>, joined: &str, end: Option<&str>| Employee {
            id: Uuid::from_u128(id),
            data: EmployeeData {
                person_id: card.into(),
                emirates_id: eid.map(Into::into),
                joining_date: joined.into(),
                end_date: end.map(Into::into),
                ..Default::default()
            },
        };
        let line = |id: u128, card: &str, start: &str, end: &str| RunLine {
            employee_id: Uuid::from_u128(id),
            person_id: card.into(),
            ..line("13500", "0", "0", 0, start, end)
        };
        let staff = [
            new(1, "10000011", Some("784199012345671"), "2024-01-01", None),
            new(2, "0010000011", None, "2025-01-01", None),
            new(3, "10000012", Some("784199012345671"), "2025-01-01", None),
        ];
        let month = |id, card| line(id, card, "2026-12-01", "2026-12-31");
        assert!(pays_twice(&[month(1, "10000011"), month(2, "0010000011")], &staff), "one labour card number");
        assert!(pays_twice(&[month(1, "10000011"), month(3, "10000012")], &staff), "one Emirates ID");
        assert!(!pays_twice(&[month(2, "0010000011"), month(3, "10000012")], &staff));
        // Left and hired again within the month: two employments, each day paid once.
        let again = [line(1, "10000011", "2026-12-01", "2026-12-10"), line(2, "10000011", "2026-12-11", "2026-12-31")];
        assert!(!pays_twice(&again, &staff));

        let field = |r: AppResult<()>| match r {
            Err(AppError::Validation(f)) => Some((f[0].0.clone(), f[0].1)),
            _ => None,
        };
        let taken = |f: &str| Some((f.to_string(), "taken"));
        let check = |id: Option<u128>, e: &Employee| field(ensure_one_person(&staff, id.map(Uuid::from_u128), &e.data));
        assert_eq!(check(None, &new(9, "10000011", None, "2026-01-01", None)), taken("person_id"));
        assert_eq!(check(None, &new(9, "10000019", Some("784199012345671"), "2026-01-01", None)), taken("emirates_id"));
        assert_eq!(check(None, &new(9, "10000019", None, "2026-01-01", None)), None);
        assert_eq!(
            check(None, &new(9, "10000011", None, "2020-01-01", Some("2023-12-31"))),
            None,
            "an earlier employment"
        );
        assert_eq!(check(Some(2), &new(2, "0010000011", None, "2025-01-01", Some("2026-11-30"))), None, "ended");
        assert_eq!(check(Some(2), &new(2, "0010000011", None, "2025-01-01", None)), None, "already double");
        let more = new(2, "0010000011", Some("784199012345671"), "2025-01-01", None);
        assert_eq!(check(Some(2), &more), taken("emirates_id"), "a double with a third record");
    }

    #[test]
    fn gratuity_follows_article_51() {
        let basic = d("10000");
        let earned = |from, to, unpaid| gratuity(basic, basic, from, to, unpaid);
        // 181 days accrue from the first one: 7,000 × 181 / 365.
        assert_eq!(earned(date!(2026 - 01 - 01), date!(2026 - 06 - 30), 0).1, d("3471.23"));
        // 3 years: 3 × 21 days × 10,000 / 30 = 21,000.
        assert_eq!(earned(date!(2023 - 01 - 01), date!(2025 - 12 - 30), 0), (d("3.00"), d("21000.00"))); // 1,095 days
        // 7 years: 5 × 21 + 2 × 30 = 165 days → 55,000.
        assert_eq!(earned(date!(2019 - 01 - 01), date!(2025 - 12 - 29), 0).1, d("55000.00")); // 2,555 days
        // Unpaid leave is not service: 21,000 × 1,065 / 1,095.
        assert_eq!(earned(date!(2023 - 01 - 01), date!(2025 - 12 - 30), 30).1, d("20424.66"));
        // Capped at two years' wage: 24 × 10,000, and with 5,000 of allowances 24 × 15,000 (Arts. 1, 51(6)). 13,149 days
        // on 10,000 are (105 + 30 × 11,324 / 365) × 10,000 / 30, below the second cap.
        let since = |year: i32, wage: &str| {
            let joined = Date::from_calendar_date(year, Month::January, 1).unwrap();
            gratuity(basic, d(wage), joined, date!(2025 - 12 - 31), 0).1
        };
        assert_eq!((since(1990, "10000"), since(1990, "15000")), (d("240000.00"), d("345246.58")));
        assert_eq!(since(1985, "15000"), d("360000.00"));
    }

    /// The year of service the gratuity asks for is the whole time with the employer; the amount counts the days before
    /// a savings scheme or a pension: 7,000 × days / 365 on a basic wage of 10,000.
    #[test]
    fn the_year_of_service_counts_the_time_in_a_scheme() {
        let of = |joined: &str, nationality: &str, eos: Option<(&str, &str)>, insured: Option<&str>| Employee {
            id: Uuid::now_v7(),
            data: EmployeeData {
                joining_date: joined.into(),
                nationality: nationality.into(),
                basic: d("10000"),
                eos: eos.map(|(scheme, from)| provisions::Eos {
                    scheme: scheme.into(),
                    from: from.into(),
                    basic: (scheme == "savings").then(|| d("10000")),
                }),
                pension: insured.map(|on| pension::Pension {
                    scheme: "gcc".into(),
                    registered_on: on.into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        };
        let last = date!(2026 - 11 - 30);
        let due = |e: &Employee, runs: &[Run], waiting: &[Date]| {
            let joining = v::parse_date(&e.data.joining_date).unwrap();
            gratuity_due(e, joining, last, runs, waiting)
        };
        let dews = of("2019-06-01", "IN", Some(("dews", "2020-02-01")), None);
        assert_eq!(due(&dews, &[], &[]), (d("0.67"), d("4698.63"), 0), "245 days before DEWS");
        let savings = of("2025-02-01", "IN", Some(("savings", "2026-01-01")), None);
        assert_eq!(due(&savings, &[], &[]).1, d("6405.48"), "334 days");
        let saudi = of("2024-06-01", "SA", None, Some("2025-03-01"));
        assert_eq!(due(&saudi, &[], &[]).1, d("5235.62"), "273 days");
        // 364 days in all, scheme included: nothing; 365, of them 212 before it: 7,000 × 212 / 365.
        let short = of("2025-12-02", "IN", Some(("savings", "2026-07-01")), None);
        assert_eq!(due(&short, &[], &[]).1, d("0.00"));
        let year = of("2025-12-01", "IN", Some(("savings", "2026-07-01")), None);
        assert_eq!(due(&year, &[], &[]).1, d("4065.75"));
        // An unpaid day in the scheme leaves 364 days, typed on a run or waiting in a timesheet.
        let october = run_of(year.id, date!(2026 - 10 - 01), "10000", |l| {
            l.leave_days = 1;
            l.scheme = provisions::contribution(&year.data, date!(2026 - 10 - 01), date!(2026 - 10 - 31));
        });
        assert_eq!(due(&year, &[october], &[]), (d("0.58"), d("0.00"), 0));
        assert_eq!(due(&year, &[], &[date!(2026 - 10 - 05)]).1, d("0.00"));
        // UAE nationals have a pension instead.
        assert_eq!(due(&of("2020-01-01", "AE", None, None), &[], &[]).1, d("0.00"));
    }

    /// 1,095 days on half the pay for half the hours, 4,000 of 8,000: half of 16,800 (Executive Regulation Art. 30(1)).
    /// The assistant's card names what the page warns of, of ten people and how many more.
    #[test]
    fn the_card_names_what_is_not_as_on_the_run() {
        assert_eq!(differences(&Value::Null), "");
        assert_eq!(differences(&json!([])), "");
        let loan = json!({ "name": "Asha", "why": "loan_amount", "amount": "500" });
        let text = differences(&json!([loan, { "name": "Badr", "why": "pay" }]));
        let said =
            "Not as on this run: Asha: the instalment due is AED 500, this run has another amount; Badr: another pay.";
        assert!(text.contains(said), "{text}");
        assert!(differences(&json!(vec![loan; 12])).contains("; and 2 more."));
    }

    /// The cap with 5,000 of allowances is 24 × 15,000. A run approved without the mark of `ServiceDates::on_wage` keeps
    /// what it booked, and the next one posts the difference.
    #[test]
    fn a_provision_changes_from_the_first_run_approved_on_the_wage() {
        let id = Uuid::now_v7();
        let held = |joined: &str, basic: &str, on_wage: &[bool], f: &dyn Fn(&mut RunLine)| {
            let data = EmployeeData { joining_date: joined.into(), nationality: "IN".into(), ..Default::default() };
            let runs: Vec<Run> = on_wage
                .iter()
                .zip([date!(2026 - 11 - 01), date!(2026 - 12 - 01)])
                .map(|(on_wage, month)| {
                    run_of(id, month, basic, |l| {
                        f(l);
                        l.service = data.service().map(|s| ServiceDates { on_wage: *on_wage, ..s });
                    })
                })
                .collect();
            let employee = Employee { id, data: data.clone() };
            [date!(2026 - 11 - 30), date!(2026 - 12 - 31)]
                .map(|day| held_at(&runs, std::slice::from_ref(&employee), day).gratuity(id))
        };
        let half = |l: &mut RunLine| l.hours_ratio = Some(d("0.5"));
        assert_eq!(held("2023-12-02", "4000", &[true], &half)[0], d("8400.00"));
        // 31 December: 1,126 days, 8,400 × 1,126 / 1,095.
        assert_eq!(held("2023-12-02", "4000", &[false, true], &half), [d("4200.00"), d("8637.81")]);
        let allowances = |l: &mut RunLine| l.fixed = d("15000");
        assert_eq!(held("1985-01-01", "10000", &[false, true], &allowances), [d("240000.00"), d("360000.00")]);
    }

    #[test]
    fn pay_is_pro_rata_and_deductions_come_off_variable_first() {
        let full = line("6000", "500", "0", 0, "2026-11-01", "2026-11-30");
        assert_eq!((full.days(), full.fixed_paid(), full.net()), (30, d("6000.00"), d("6500.00")));
        let joiner = line("6000", "0", "0", 0, "2026-11-16", "2026-11-30");
        assert_eq!(joiner.fixed_paid(), d("3000.00"));
        let leave = line("6200", "0", "0", 2, "2026-10-01", "2026-10-31");
        assert_eq!(leave.fixed_paid(), d("5800.00"));
        let ded = line("6000", "100", "300", 0, "2026-11-01", "2026-11-30");
        assert_eq!(ded.sif_amounts(), (d("5800.00"), d("0")));
        assert_eq!(ded.net(), d("5800.00"));
    }

    #[test]
    fn sif_matches_the_wps_layout() {
        let settings = PayrollSettings {
            employer_id: "330894".into(),
            routing_code: "203526101".into(),
            reference: Some("NOV".into()),
            payment_account: None,
            import_presets: Vec::new(),
            ..Default::default()
        };
        let lines = [
            line("6250", "0", "0", 0, "2026-11-01", "2026-11-30"),
            RunLine { person_id: "10000000000001".into(), ..line("8000", "500", "0", 1, "2026-11-01", "2026-11-30") },
        ];
        let (text, name) = sif(&settings, date!(2026 - 11 - 01), &lines, datetime!(2026-11-26 09:30:05 +4));
        assert_eq!(
            text,
            "EDR,00000012345678,803320101,AE070331234567890123456,2026-11-01,2026-11-30,30,6250.00,0.00,0\r\n\
             EDR,10000000000001,803320101,AE070331234567890123456,2026-11-01,2026-11-30,30,7733.33,500.00,1\r\n\
             SCR,0000000330894,203526101,2026-11-26,0930,112026,2,14483.33,AED,NOV\r\n"
        );
        assert_eq!(name, "0000000330894261126093005.SIF");
    }

    /// EVP records (one bank's WPS guide): only with the setting, only after an EDR with variable pay, out of the
    /// SCR's count and total, and adding up to the EDR's variable pay after deductions.
    #[test]
    fn sif_writes_evp_records_when_the_bank_wants_them() {
        let mut settings =
            PayrollSettings { employer_id: "330894".into(), routing_code: "203526101".into(), ..Default::default() };
        let overtime = Applied { overtime: d("300"), ..Default::default() };
        let busy = RunLine {
            person_id: "10000000000001".into(),
            attendance: Some(overtime),
            air_ticket: d("1200"),
            leave_encashment: Some(provisions::Encashment { days: d("5"), amount: d("1000") }),
            ..line("8000", "500", "250", 0, "2026-11-01", "2026-11-30")
        };
        let lines = [line("6250", "0", "0", 0, "2026-11-01", "2026-11-30"), busy.clone()];
        let at = datetime!(2026-11-26 09:30:05 +4);
        let without = sif(&settings, date!(2026 - 11 - 01), &lines, at).0;
        assert!(!without.contains("EVP"), "off by default: {without}");
        settings.evp = true;
        let (text, _) = sif(&settings, date!(2026 - 11 - 01), &lines, at);
        // 500 variable (300 of it overtime), 1,200 ticket, 1,000 encashed leave, less 250: other 200 → 0 and 50 off
        // overtime.
        assert_eq!(
            text,
            "EDR,00000012345678,803320101,AE070331234567890123456,2026-11-01,2026-11-30,30,6250.00,0.00,0\r\n\
             EDR,10000000000001,803320101,AE070331234567890123456,2026-11-01,2026-11-30,30,8000.00,2450.00,0\r\n\
             EVP,10000000000001,803320101,0.00,0.00,0.00,1200.00,250.00,0.00,1000.00\r\n\
             SCR,0000000330894,203526101,2026-11-26,0930,112026,2,16700.00,AED,NONE\r\n"
        );
        let evp: Decimal = busy.evp_amounts().iter().sum();
        assert_eq!(evp, busy.sif_amounts().1);
        // Deductions above the variable pay leave none: no EVP record.
        let heavy = RunLine { deductions: d("3000"), ..busy };
        assert_eq!(heavy.evp_amounts().iter().sum::<Decimal>(), Decimal::ZERO);
        assert!(!sif(&settings, date!(2026 - 11 - 01), &[heavy], at).0.contains("EVP"));
    }

    #[test]
    fn postings_balance_and_provision_gratuity() {
        let id = Uuid::now_v7();
        let employee = Employee {
            id,
            data: EmployeeData {
                joining_date: "2024-01-01".into(),
                basic: d("6000"),
                nationality: "IN".into(),
                ..Default::default()
            },
        };
        let mk = |month: Date, status: &str, paid: Option<&str>| Run {
            id: Uuid::now_v7(),
            month,
            status: status.into(),
            kind: "regular".into(),
            data: RunData {
                lines: vec![RunLine {
                    employee_id: id,
                    nationality: "IN".into(),
                    ..line("6000", "200", "50", 0, &month.to_string(), &month_bounds(month).1.to_string())
                }],
                paid_on: paid.map(str::to_string),
                ..Default::default()
            },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let runs = [
            mk(date!(2026 - 10 - 01), "paid", Some("2026-10-28")),
            mk(date!(2026 - 11 - 01), "approved", None),
            mk(date!(2026 - 12 - 01), "draft", None),
        ];
        let tagged = run_postings(&runs, &[employee], "1010", &roles());
        let on = |basis: Basis| -> Vec<&Posting> {
            tagged.iter().filter(|(b, _)| b.is_none_or(|b| b == basis)).map(|(_, p)| p).collect()
        };
        let posts = on(Basis::Accrual);
        assert!(posts.iter().all(|p| p.is_balanced()));
        assert_eq!(posts.iter().filter(|p| p.memo == "Salaries").count(), 2, "drafts are not booked");
        assert_eq!(posts.iter().filter(|p| p.memo == "Salaries paid").count(), 1);
        // Cash basis: only the October payment, as salary cost on the day it was paid.
        let cash = on(Basis::Cash);
        assert_eq!(cash.len(), 1);
        assert_eq!(
            (cash[0].date, &cash[0].lines[0]),
            (date!(2026 - 10 - 28), &PostLine::debit(acct::SALARIES, d("6150")))
        );
        let provisions: Vec<Decimal> =
            posts.iter().filter(|p| p.memo.starts_with("End-of-service")).map(|p| p.lines[0].debit).collect();
        // October catches up from the joining date; November adds about one month (21 days / 12).
        assert_eq!(provisions.len(), 2);
        assert!(provisions[0] > d("10000") && (provisions[1] - d("350")).abs() < d("10"), "{provisions:?}");
    }

    #[test]
    fn a_pay_cut_releases_the_gratuity_provision() {
        let id = Uuid::now_v7();
        let data = EmployeeData { joining_date: "2024-01-01".into(), nationality: "IN".into(), ..Default::default() };
        let employee = Employee { id, data };
        let mk = |month: Date, basic: &str| Run {
            id: Uuid::now_v7(),
            month,
            status: "approved".into(),
            kind: "regular".into(),
            data: RunData {
                lines: vec![RunLine {
                    employee_id: id,
                    nationality: "IN".into(),
                    ..line(basic, "0", "0", 0, &month.to_string(), &month_bounds(month).1.to_string())
                }],
                ..Default::default()
            },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let runs =
            [mk(date!(2026 - 10 - 01), "10000"), mk(date!(2026 - 11 - 01), "4000"), mk(date!(2026 - 12 - 01), "4000")];
        let posts = run_postings(&runs, &[employee], "1010", &roles());
        // Debit minus credit of 2300 Gratuity provision after each month.
        let mut provision = Decimal::ZERO;
        let mut balances = Vec::new();
        for (_, p) in posts.iter().filter(|(_, p)| p.memo.starts_with("End-of-service")) {
            assert!(p.is_balanced());
            provision += p
                .lines
                .iter()
                .filter(|l| l.account == acct::GRATUITY_PROVISION)
                .map(|l| l.credit - l.debit)
                .sum::<Decimal>();
            balances.push(provision);
        }
        // The provision always equals the accrual on the last basic wage, also after the cut.
        let accrued = |basic: &str, until: Date| gratuity(d(basic), d(basic), date!(2024 - 01 - 01), until, 0).1;
        assert_eq!(
            balances,
            [
                accrued("10000", date!(2026 - 10 - 31)),
                accrued("4000", date!(2026 - 11 - 30)),
                accrued("4000", date!(2026 - 12 - 31))
            ]
        );
        assert!(balances[1] < balances[0], "the cut is released: {balances:?}");
    }

    #[test]
    fn a_pension_counts_from_the_run_that_records_it() {
        let id = Uuid::now_v7();
        let pension = |since: &str| pension::Pension {
            scheme: "gcc".into(),
            registered_on: since.into(),
            country: Some("SA".into()),
            employee_rate: Some(d("9")),
            employer_rate: Some(d("12")),
            ..Default::default()
        };
        let mut data = EmployeeData {
            joining_date: "2022-01-01".into(),
            nationality: "SA".into(),
            basic: d("10000"),
            pension: Some(pension("2026-11-16")),
            ..Default::default()
        };
        // Contributions start the day the employee is insured: half of November, none before.
        let nov =
            new_line(&Employee { id, data: data.clone() }, date!(2026 - 11 - 01), date!(2026 - 11 - 30), &terms());
        assert_eq!(nov.pension.map(|p| p.employee), Some(d("450.00")));
        assert!(
            new_line(&Employee { id, data: data.clone() }, date!(2026 - 10 - 01), date!(2026 - 10 - 31), &terms())
                .pension
                .is_none()
        );

        // October and November were booked before the employer recorded the pension (insured from 2024): their
        // provision stays; December's run, the first with the pension, ends the service there and releases it.
        data.pension = Some(pension("2024-01-01"));
        let employee = Employee { id, data };
        let mk = |month: Date, insured: bool| {
            let mut l = RunLine {
                employee_id: id,
                nationality: "SA".into(),
                ..line("10000", "0", "0", 0, &month.to_string(), &month_bounds(month).1.to_string())
            };
            if insured {
                set_pension(&mut l, &employee, &terms());
            }
            Run {
                id: Uuid::now_v7(),
                month,
                status: "approved".into(),
                kind: "regular".into(),
                data: RunData { lines: vec![l], ..Default::default() },
                updated_at: OffsetDateTime::UNIX_EPOCH,
            }
        };
        let runs =
            [mk(date!(2026 - 10 - 01), false), mk(date!(2026 - 11 - 01), false), mk(date!(2026 - 12 - 01), true)];
        let provision = |runs: &[Run], month: &str| -> Decimal {
            run_postings(runs, std::slice::from_ref(&employee), "1010", &roles())
                .iter()
                .filter(|(_, p)| p.memo.starts_with("End-of-service") && p.date.to_string().starts_with(month))
                .flat_map(|(_, p)| &p.lines)
                .filter(|l| l.account == acct::GRATUITY_PROVISION)
                .map(|l| l.credit - l.debit)
                .sum()
        };
        let accrued = |until: Date| gratuity(d("10000"), d("10000"), date!(2022 - 01 - 01), until, 0).1;
        assert_eq!(provision(&runs, "2026-10"), accrued(date!(2026 - 10 - 31)), "October as it was booked");
        assert_eq!(provision(&runs, "2026-11"), accrued(date!(2026 - 11 - 30)) - accrued(date!(2026 - 10 - 31)));
        assert_eq!(provision(&runs, "2026-12"), accrued(date!(2023 - 12 - 31)) - accrued(date!(2026 - 11 - 30)));
        let reported = |day| held_at(&runs, std::slice::from_ref(&employee), day).gratuity(id);
        assert_eq!(reported(date!(2026 - 11 - 30)), accrued(date!(2026 - 11 - 30)));
        assert_eq!(reported(date!(2026 - 12 - 31)), accrued(date!(2023 - 12 - 31)));
    }

    /// A UAE national whose contract promises the gratuity beside the pension accrues it: 365 days on 10,000 are 7,000.
    /// Runs approved without that record provided none, and stay so.
    #[test]
    fn a_national_promised_gratuity_accrues_it() {
        let id = Uuid::now_v7();
        let data = EmployeeData {
            joining_date: "2025-12-01".into(),
            nationality: "AE".into(),
            pension: Some(pension::Pension {
                scheme: "gpssa".into(),
                registered_on: "2025-12-01".into(),
                gratuity: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let employee = Employee { id, data };
        let provision = |recorded: bool| {
            let run = run_of(id, date!(2026 - 11 - 01), "10000", |l| {
                l.nationality = "AE".into();
                l.pension = Some(pension::Contribution { gratuity: true, ..Default::default() });
                l.service = employee.data.service().map(|s| ServiceDates { gratuity: recorded, ..s });
            });
            let b = balances(&run_postings(&[run], std::slice::from_ref(&employee), "1010", &roles()), Basis::Accrual);
            b.get(acct::GRATUITY_PROVISION).copied().unwrap_or_default()
        };
        assert_eq!((provision(true), provision(false)), (d("-7000.00"), Decimal::ZERO));
        assert!(!employee.data.pension_only());
    }

    #[test]
    fn gratuity_service_ends_where_a_pension_starts() {
        let mut e = EmployeeData { joining_date: "2022-01-01".into(), ..Default::default() };
        let until = date!(2026 - 11 - 30);
        assert_eq!(service_end(&e, until), until, "no pension");
        // A GCC national insured from 2024: two years of gratuity service, none after.
        e.pension =
            Some(pension::Pension { scheme: "gcc".into(), registered_on: "2024-01-01".into(), ..Default::default() });
        assert_eq!(service_end(&e, until), date!(2023 - 12 - 31));
        // Insured before joining (with another employer): no gratuity service at all.
        e.pension.as_mut().unwrap().registered_on = "2015-06-01".into();
        assert_eq!(service_end(&e, until), date!(2021 - 12 - 31));
        assert_eq!(gratuity(d("6000"), d("6000"), date!(2022 - 01 - 01), service_end(&e, until), 0).1, d("0.00"));
        // The employer chose to keep the gratuity as well.
        e.pension.as_mut().unwrap().gratuity = true;
        assert_eq!(service_end(&e, until), until);
    }

    #[test]
    fn deductions_stay_within_article_25() {
        let mut l = line("10000", "0", "0", 0, "2026-11-01", "2026-11-30");
        let with = |l: &mut RunLine, items: Vec<Deduction>| {
            l.deduction_items = items;
            l.recompute();
            l.within_art25(Decimal::ZERO)
        };
        // Half the wage in all: 50.00% passes, 50.01% does not (Art. 25(2)).
        assert!(with(&mut l, vec![item("loan", "3000"), item("other", "2000")]));
        assert!(!with(&mut l, vec![item("loan", "3000"), item("other", "2001")]));
        // Overpaid wages 20% (25(1)(b)), penalties 5% (25(1)(f)), damage five days' wage (25(1)(h)).
        assert!(with(&mut l, vec![item("overpayment", "2000")]) && !with(&mut l, vec![item("overpayment", "2000.01")]));
        assert!(with(&mut l, vec![item("penalty", "500")]) && !with(&mut l, vec![item("penalty", "500.01")]));
        assert!(with(&mut l, vec![item("damage", "1666.66")]) && !with(&mut l, vec![item("damage", "1666.67")]));
        // Pay not earned is no deduction: absence lowers the wage the limits are of.
        assert!(with(&mut l, vec![item("absence", "4000"), item("other", "3000")]));
        assert!(!with(&mut l, vec![item("absence", "4000"), item("other", "3000.01")]));
        // Pay of earlier months taken back through a timesheet is overpaid wages too.
        l.attendance = Some(Applied { overpaid: d("1500"), ..Default::default() });
        assert!(with(&mut l, vec![item("overpayment", "500")]) && !with(&mut l, vec![item("overpayment", "500.01")]));
        l.attendance = None;
        // The pension share counts (Art. 25(1)(c)).
        l.pension = Some(pension::Contribution { employee: d("1100"), ..Default::default() });
        assert!(!with(&mut l, vec![item("other", "3900.01")]));
        assert_eq!(l.deductions, d("5000.01"));
    }

    #[test]
    fn the_85_percent_rule_counts_every_deduction() {
        let mut l = line("10000", "0", "0", 0, "2026-11-01", "2026-11-30");
        l.deduction_items = vec![item("other", "2000")];
        l.recompute();
        assert!(l.under_85(l.net()), "8,000 of 10,000 transferred");
        l.deduction_items = vec![item("other", "1500")];
        l.recompute();
        assert!(!l.under_85(l.net()), "exactly 85%");
        // Lawful deductions explain a gap only down to 85%: the pension share and a loan's instalment leave 7,900.
        l.deduction_items = vec![item("loan", "1000")];
        l.pension = Some(pension::Contribution { employee: d("1100"), ..Default::default() });
        l.recompute();
        assert!(l.under_85(l.net()));
        // The run: 7,900 and 10,000 of 20,000 due are 89.5%; alone, the first is 79%.
        let run = |lines: Vec<RunLine>| Run {
            id: Uuid::now_v7(),
            month: date!(2026 - 11 - 01),
            status: "draft".into(),
            kind: "regular".into(),
            data: RunData { lines, ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let full = line("10000", "0", "0", 0, "2026-11-01", "2026-11-30");
        assert_eq!(run(vec![l.clone(), full]).wps_ratio(Decimal::ZERO), Some(d("89.5")));
        assert_eq!(run(vec![l]).wps_ratio(Decimal::ZERO), Some(d("79")));
        assert_eq!(run(Vec::new()).wps_ratio(Decimal::ZERO), None);
    }

    #[test]
    fn minimum_wage_for_uae_nationals() {
        let mut l = line("8000", "0", "0", 0, "2026-07-01", "2026-07-31");
        (l.nationality, l.basic) = ("AE".into(), d("5999.99"));
        let old = Some(date!(2024 - 05 - 01));
        // Earlier contracts until 30 June 2026; everyone from July; permits from 1 January 2026 at once.
        assert!(!below_emirati_minimum(&l, old, date!(2026 - 06 - 01), "basic"));
        assert!(below_emirati_minimum(&l, old, date!(2026 - 07 - 01), "basic"));
        assert!(below_emirati_minimum(&l, Some(date!(2026 - 01 - 01)), date!(2026 - 01 - 01), "basic"));
        assert!(!below_emirati_minimum(&l, Some(date!(2026 - 01 - 01)), date!(2025 - 12 - 01), "basic"));
        // The basis: basic, or basic with the fixed allowances.
        assert!(!below_emirati_minimum(&l, old, date!(2026 - 07 - 01), "gross"));
        l.basic = d("6000");
        assert!(!below_emirati_minimum(&l, old, date!(2026 - 07 - 01), "basic"));
        l.nationality = "IN".into();
        l.basic = d("1000");
        assert!(!below_emirati_minimum(&l, old, date!(2026 - 07 - 01), "basic"));
    }

    #[test]
    fn pension_and_loans_post_to_their_accounts() {
        let id = Uuid::now_v7();
        let employee = Employee {
            id,
            data: EmployeeData { joining_date: "2024-01-01".into(), nationality: "AE".into(), ..Default::default() },
        };
        let mut l = RunLine {
            employee_id: id,
            nationality: "AE".into(),
            ..line("10000", "0", "0", 0, "2026-11-01", "2026-11-30")
        };
        l.pension = Some(pension::Contribution {
            employee: d("1100"),
            employer: d("1250"),
            government: d("250"),
            ..Default::default()
        });
        l.deduction_items = vec![Deduction { loan_id: Some(Uuid::now_v7()), ..item("advance", "1000") }];
        l.recompute();
        let run = Run {
            id: Uuid::now_v7(),
            month: date!(2026 - 11 - 01),
            status: "paid".into(),
            kind: "regular".into(),
            data: RunData { lines: vec![l], paid_on: Some("2026-12-01".into()), ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let posts = run_postings(&[run], &[employee], "1010", &roles());
        let salaries = &posts.iter().find(|(_, p)| p.memo == "Salaries").unwrap().1;
        assert_eq!(
            salaries.lines,
            [
                PostLine::debit(acct::SALARIES, d("10000")),
                PostLine::credit(acct::SALARIES_PAYABLE, d("7900")),
                PostLine::credit(acct::PENSION_PAYABLE, d("1100")),
                PostLine::credit(acct::EMPLOYEE_ADVANCES, d("1000")),
            ]
        );
        let accrual = balances(&posts, Basis::Accrual);
        // 6300 is the full gross; 2310 holds both shares until paid to the fund; the advance is repaid.
        assert_eq!(
            (accrual["6300"], accrual["6305"], accrual["2310"], accrual["1460"], accrual["2200"]),
            (d("10000"), d("1250"), d("-2350"), d("-1000"), d("0"))
        );
        assert!(!accrual.contains_key(acct::GRATUITY_PROVISION), "a national has a pension, no gratuity");
        // Cash basis: the net paid and the instalment withheld are the month's cost; the pension when paid.
        let cash = balances(&posts, Basis::Cash);
        assert_eq!((cash["6300"], cash["1460"], cash.get("2310")), (d("8900"), d("-1000"), None));
    }

    #[test]
    fn a_settlement_releases_the_leavers_provision() {
        let id = Uuid::now_v7();
        let data = EmployeeData {
            joining_date: "2021-01-01".into(),
            nationality: "IN".into(),
            end_date: Some("2026-12-31".into()),
            ..Default::default()
        };
        let employee = Employee { id, data };
        let month = |m: Date| RunLine {
            employee_id: id,
            nationality: "IN".into(),
            ..line("10000", "0", "0", 0, &m.to_string(), &month_bounds(m).1.to_string())
        };
        let dec = date!(2026 - 12 - 01);
        let regular = Run {
            id: Uuid::now_v7(),
            month: dec,
            status: "paid".into(),
            kind: "regular".into(),
            data: RunData { lines: vec![month(dec)], paid_on: Some("2026-12-28".into()), ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let gratuity = gratuity(d("10000"), d("10000"), date!(2021 - 01 - 01), date!(2026 - 12 - 31), 0).1;
        let s = settlement::Settlement {
            employee_id: id,
            last_day: "2026-12-31".into(),
            gratuity,
            leave_pay: d("4000"),
            notice_pay: d("15000"),
            ..Default::default()
        };
        let mut l = RunLine { variable: gratuity + d("19000"), paid_fixed: Some(d("0")), ..month(dec) };
        l.deduction_items = vec![Deduction { loan_id: Some(Uuid::now_v7()), ..item("advance", "3000") }];
        l.recompute();
        let settled = Run {
            id: Uuid::now_v7(),
            month: dec,
            status: "approved".into(),
            kind: "settlement".into(),
            data: RunData { lines: vec![l], settlement: Some(s), ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let posts = run_postings(&[regular, settled], &[employee], "1010", &roles());
        let b = balances(&posts, Basis::Accrual);
        assert_eq!(b.get(acct::GRATUITY_PROVISION).copied().unwrap_or_default(), Decimal::ZERO, "{b:?}");
        // The whole gratuity is the year's cost: what was provided plus the true-up; net owed = all less the advance.
        assert_eq!((b["6310"], b["2200"]), (gratuity, -(gratuity + d("16000"))));
    }

    /// A month's run of one employee (basic = fixed pay), approved, with `f` applied to its line.
    fn run_of(id: Uuid, month: Date, basic: &str, f: impl FnOnce(&mut RunLine)) -> Run {
        let mut l = RunLine {
            employee_id: id,
            nationality: "IN".into(),
            ..line(basic, "0", "0", 0, &month.to_string(), &month_bounds(month).1.to_string())
        };
        f(&mut l);
        l.recompute();
        Run {
            id: Uuid::now_v7(),
            month,
            status: "approved".into(),
            kind: "regular".into(),
            data: RunData { lines: vec![l], ..Default::default() },
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn measured(leave_days: &str, leave: &str, ticket: &str) -> Option<provisions::Provision> {
        Some(provisions::Provision {
            leave_days: Some(d(leave_days)),
            leave: Some(d(leave)),
            ticket: d(ticket),
            waiting: false,
        })
    }

    /// B137: leave salary and air tickets, measured when runs are approved, paid out of their provisions.
    #[test]
    fn leave_salary_and_air_ticket_provisions() {
        let id = Uuid::now_v7();
        let data = EmployeeData { joining_date: "2024-01-01".into(), nationality: "IN".into(), ..Default::default() };
        let employee = Employee { id, data };
        let month = |m: u8| Date::from_calendar_date(2026, Month::try_from(m).unwrap(), 1).unwrap();
        // Basic 6,000 with 10 unused days at the end of January: 2330 = 2,000; a ticket of 2,400 every 12 months
        // accrues 200 a month.
        let mut runs = vec![run_of(id, month(1), "6000", |l| l.provision = measured("10", "2000", "200"))];
        let books = |runs: &[Run]| {
            balances(&run_postings(runs, std::slice::from_ref(&employee), "1010", &roles()), Basis::Accrual)
        };
        let b = books(&runs);
        assert_eq!((b["2330"], b["6330"], b["2340"], b["6340"]), (d("-2000"), d("2000"), d("-200"), d("200")));
        // February: 5 days taken, 2.5 accrued: re-measured to 7.5 days.
        runs.push(run_of(id, month(2), "6000", |l| l.provision = measured("7.5", "1500", "200")));
        assert_eq!(books(&runs)["2330"], d("-1500"));
        // March: 4 days encashed at 4 × 6,000 / 30 = 800, paid out of 2330, which falls to the 6 days left.
        runs.push(run_of(id, month(3), "6000", |l| {
            l.leave_encashment = Some(provisions::Encashment { days: d("4"), amount: d("800.00") });
            l.provision = measured("6", "1200", "200");
        }));
        let b = books(&runs);
        assert_eq!((b["2330"], b["6330"], b["6300"]), (d("-1200"), d("2000") - d("500") + d("500"), d("18000")));
        assert_eq!(b["2200"], d("-18800"), "the encashment is paid with the salary");
        // The ticket, paid in the twelfth month of accrual, clears 2340.
        for m in 4..=11 {
            runs.push(run_of(id, month(m), "6000", |l| l.provision = measured("6", "1200", "200")));
        }
        runs.push(run_of(id, month(12), "6000", |l| {
            l.air_ticket = d("2400");
            l.provision = measured("6", "1200", "200");
        }));
        let b = books(&runs);
        assert_eq!((b["2340"], b["6340"]), (d("0"), d("2400")));
        // Cash basis: no provision; what was paid is the cost, when paid.
        let cash = balances(&run_postings(&runs, std::slice::from_ref(&employee), "1010", &roles()), Basis::Cash);
        assert!(!cash.contains_key("2330") && !cash.contains_key("2340") && !cash.contains_key("6330"), "{cash:?}");
        let paid: Vec<Run> = runs
            .iter()
            .map(|r| Run {
                id: r.id,
                month: r.month,
                status: "paid".into(),
                kind: r.kind.clone(),
                data: RunData { paid_on: Some(month_bounds(r.month).1.to_string()), ..r.data.clone() },
                updated_at: r.updated_at,
            })
            .collect();
        let cash = balances(&run_postings(&paid, std::slice::from_ref(&employee), "1010", &roles()), Basis::Cash);
        assert_eq!((cash["6330"], cash["6340"], cash.get("2330")), (d("800"), d("2400"), None));
        // The final settlement on 31 December: 6 days' leave on the basic wage (1,200) and the ticket home (1,500) come
        // out of 2330 (1,200) and 2340 (0): the difference is the settlement's cost.
        let s = settlement::Settlement {
            employee_id: id,
            last_day: "2026-12-31".into(),
            leave_days: d("6"),
            leave_pay: d("1200"),
            ticket: d("1500"),
            ..Default::default()
        };
        let mut settled = run_of(id, month(12), "6000", |l| {
            l.paid_fixed = Some(d("0"));
            l.variable = d("2700");
        });
        (settled.kind, settled.data.settlement) = ("settlement".into(), Some(s));
        runs.push(settled);
        let b = books(&runs);
        assert_eq!((b.get("2330").copied().unwrap_or_default(), b["2340"]), (d("0"), d("0")));
        assert_eq!((b["6340"], b.get("6400")), (d("2400") + d("1500"), None), "the ticket's cost beyond its provision");
    }

    /// Approves `run` after `runs` as `approve_run` does, with what other entries put on 2300, 2330 and 2340.
    fn approve(runs: &mut Vec<Run>, mut run: Run, employee: &Employee, outside: &[provisions::Outside]) {
        run.data.provisions_by_date = true;
        for l in run.data.lines.iter_mut().filter(|_| run.kind == "regular") {
            l.service = employee.data.service();
        }
        provisions::take_over(&mut run, runs, std::slice::from_ref(employee), outside);
        runs.push(run);
    }

    /// The balances of 2300, 2330 and 2340 with those entries, credits above 0, and what 6310, 6330, 6340 and 6300 cost.
    fn provided(runs: &[Run], employee: &Employee, outside: &[provisions::Outside]) -> ([Decimal; 3], [Decimal; 4]) {
        let posts = run_postings(runs, std::slice::from_ref(employee), "1010", &roles());
        let b = balances(&posts, Basis::Accrual);
        let of = |code: &str| b.get(code).copied().unwrap_or_default();
        let sum = |f: fn(&provisions::Amounts) -> Decimal| outside.iter().map(|x| f(&x.2)).sum::<Decimal>();
        (
            [sum(|a| a.gratuity) - of("2300"), sum(|a| a.leave) - of("2330"), sum(|a| a.ticket) - of("2340")],
            [of("6310"), of("6330"), of("6340"), of("6300")],
        )
    }

    fn joined_2021(ticket: Option<provisions::AirTicket>) -> Employee {
        let (joining_date, nationality) = ("2021-12-01".into(), "IN".into());
        let data =
            EmployeeData { joining_date, nationality, basic: d("10000"), air_ticket: ticket, ..Default::default() };
        Employee { id: Uuid::now_v7(), data }
    }

    fn settlement_of(e: &Employee, last_day: &str, gratuity: &str, leave: &str, ticket: &str) -> Run {
        let s = settlement::Settlement {
            employee_id: e.id,
            last_day: last_day.into(),
            gratuity: d(gratuity),
            leave_pay: d(leave),
            ticket: d(ticket),
            ..Default::default()
        };
        let mut r = run_of(e.id, month_bounds(s.last_day()).0, "10000", |l| {
            (l.paid_fixed, l.variable) = (Some(d("0")), d(gratuity) + d(leave) + d(ticket));
        });
        (r.kind, r.data.settlement) = ("settlement".into(), Some(s));
        r
    }

    fn gratuity_brought(amount: &str) -> provisions::Amounts {
        provisions::Amounts { gratuity: d(amount), ..Default::default() }
    }

    /// Joined 1 December 2021 on a basic of 10,000: 1,826 days on 30 November 2026 have earned 10,000 / 30 × (21 × 5 +
    /// 30 / 365) = 35,027.40. The opening entry of 31 October holds 34,438.36 of it: November costs 589.04, and the
    /// settlement of 10 December (1,836 days, 35,301.37) the other 273.97 and leaves nothing on the account.
    #[test]
    fn an_opening_provision_is_not_booked_again() {
        let e = joined_2021(None);
        let opening = [(date!(2026 - 10 - 31), false, gratuity_brought("34438.36"))];
        let mut runs = Vec::new();
        approve(&mut runs, run_of(e.id, date!(2026 - 11 - 01), "10000", |_| {}), &e, &opening);
        assert_eq!(runs[0].taken_over(), Some(gratuity_brought("34438.36")));
        assert_eq!(runs[0].data.left_over, None);
        let (held, costs) = provided(&runs, &e, &opening);
        assert_eq!((held[0], costs[0]), (d("35027.40"), d("589.04")));
        assert_eq!(held_at(&runs, std::slice::from_ref(&e), date!(2026 - 11 - 30)).gratuity(e.id), d("35027.40"));
        approve(&mut runs, settlement_of(&e, "2026-12-10", "35301.37", "0", "0"), &e, &opening);
        let (held, costs) = provided(&runs, &e, &opening);
        assert_eq!((held[0], costs[0]), (d("0"), d("863.01")));
        // The settlement first, before any month's run: it takes the entry over as well.
        let mut runs = Vec::new();
        approve(&mut runs, settlement_of(&e, "2026-12-10", "35301.37", "0", "0"), &e, &opening);
        let (held, costs) = provided(&runs, &e, &opening);
        assert_eq!((held[0], costs[0]), (d("0"), d("863.01")));
    }

    /// November was approved before anything was taken over, so the 34,438.36 are in the books twice. December puts it
    /// right (1,857 days, 35,876.71), January (1,888 days, 36,726.03) finds nothing more to take over.
    #[test]
    fn a_provision_booked_twice_is_put_right_once() {
        let e = joined_2021(None);
        let opening = (date!(2026 - 10 - 31), false, gratuity_brought("34438.36"));
        let month = |m: Date| run_of(e.id, m, "10000", |l| l.service = e.data.service());
        let (nov, dec, jan) = (date!(2026 - 11 - 01), date!(2026 - 12 - 01), date!(2027 - 01 - 01));
        let after = |outside: &[provisions::Outside]| {
            let mut runs = vec![month(nov)];
            approve(&mut runs, month(dec), &e, outside);
            let december = (provided(&runs, &e, outside), runs[1].taken_over());
            approve(&mut runs, month(jan), &e, outside);
            assert_eq!(runs[2].taken_over(), None, "once");
            (december, provided(&runs, &e, outside))
        };
        assert_eq!(provided(&[month(nov)], &e, &[opening]).0[0], d("69465.76"));
        let ((december, taken), january) = after(&[opening]);
        assert_eq!(taken, Some(gratuity_brought("34438.36")));
        assert_eq!((december.0[0], december.1[0]), (d("35876.71"), d("1438.35")));
        assert_eq!((january.0[0], january.1[0]), (d("36726.03"), d("2287.67")));
        // Someone took the double off again by a journal of 5 December: nothing is left to take over.
        let ((december, taken), _) = after(&[opening, (date!(2026 - 12 - 05), false, gratuity_brought("-34438.36"))]);
        assert_eq!((december.0[0], taken), (d("35876.71"), None));
        // A later journal that adds to the provision stays beside it.
        let ((december, _), _) = after(&[opening, (date!(2026 - 12 - 05), false, gratuity_brought("500"))]);
        assert_eq!(december.0[0], d("36376.71"));
        // Opening balances entered or moved here after the first run bring their provision too; another journal of that
        // day does not.
        for (opening, held) in [(true, "35876.71"), (false, "70315.07")] {
            let ((december, _), _) = after(&[(date!(2026 - 11 - 30), opening, gratuity_brought("34438.36"))]);
            assert_eq!(december.0[0], d(held));
        }
    }

    /// 40,000 brought in for 35,027.40 earned: 4,972.60 is nobody's. It stays on the account, named, and December costs
    /// its own 849.31.
    #[test]
    fn a_provision_nobody_earned_is_named_and_kept() {
        let e = joined_2021(None);
        let opening = [(date!(2026 - 11 - 01), false, gratuity_brought("40000"))];
        let mut runs = Vec::new();
        for m in [date!(2026 - 11 - 01), date!(2026 - 12 - 01)] {
            approve(&mut runs, run_of(e.id, m, "10000", |_| {}), &e, &opening);
        }
        assert_eq!(runs[0].taken_over(), Some(gratuity_brought("35027.40")));
        assert_eq!(runs[0].data.left_over, Some(gratuity_brought("4972.60")));
        assert_eq!((runs[1].taken_over(), runs[1].data.left_over), (None, None));
        let (held, costs) = provided(&runs, &e, &opening);
        assert_eq!((held[0], costs[0]), (d("40849.31"), d("849.31")));
    }

    /// 5,000 brought in while the only employee is an insured national, who earns no gratuity: November names all of it.
    /// Ravi joins on 1 December and costs his own 10,000 / 30 × 21 × 31 / 365 = 594.52; the 5,000 stay beside it.
    #[test]
    fn a_provision_no_one_could_take_stays_nobodys() {
        let mut national = joined_2021(None);
        national.data.nationality = "AE".into();
        let mut ravi = joined_2021(None);
        ravi.data.joining_date = "2026-12-01".into();
        let opening = [(date!(2026 - 10 - 31), true, gratuity_brought("5000"))];
        let mut runs = Vec::new();
        let november = run_of(national.id, date!(2026 - 11 - 01), "10000", |l| l.nationality = "AE".into());
        approve(&mut runs, november, &national, &opening);
        assert_eq!((runs[0].taken_over(), runs[0].data.left_over), (None, Some(gratuity_brought("5000"))));
        approve(&mut runs, run_of(ravi.id, date!(2026 - 12 - 01), "10000", |_| {}), &ravi, &opening);
        assert_eq!((runs[1].taken_over(), runs[1].data.left_over), (None, None));
        let (held, costs) = provided(&runs, &ravi, &opening);
        assert_eq!((held[0], costs[0]), (d("5594.52"), d("594.52")));
    }

    /// Leave of 3,333.33 with 3,000 brought in costs 333.33. A ticket of 2,400 a year has earned eleven months, 2,200, on
    /// 31 October: November adds 200, and the ticket paid at the end takes the 2,400 off the account.
    #[test]
    fn opening_leave_and_ticket_provisions_are_taken_over() {
        let e = joined_2021(Some(provisions::AirTicket { amount: d("2400"), every_months: 12 }));
        let brought = |leave: &str, ticket: &str| {
            let amounts = provisions::Amounts { leave: d(leave), ticket: d(ticket), ..Default::default() };
            [(date!(2026 - 10 - 31), false, amounts)]
        };
        let opening = brought("3000", "2200");
        let november =
            || run_of(e.id, date!(2026 - 11 - 01), "10000", |l| l.provision = measured("10", "3333.33", "200"));
        let mut runs = Vec::new();
        approve(&mut runs, november(), &e, &opening);
        let (held, costs) = provided(&runs, &e, &opening);
        assert_eq!((held[1], held[2]), (d("3333.33"), d("2400")));
        assert_eq!((costs[1], costs[2]), (d("333.33"), d("200")));
        let shown = held_at(&runs, std::slice::from_ref(&e), date!(2026 - 11 - 30));
        assert_eq!((shown.leave[&e.id], shown.ticket[&e.id]), (d("3333.33"), d("2400")));
        approve(&mut runs, settlement_of(&e, "2026-12-10", "35301.37", "4000", "2400"), &e, &opening);
        let (held, costs) = provided(&runs, &e, &opening);
        assert_eq!((held[1], held[2], costs[1], costs[2]), (d("0"), d("0"), d("1000"), d("200")));
        // No leave kept in Time: the month's run measures none, the settlement pays the 4,000 out of the 3,000.
        let opening = brought("3000", "0");
        let mut runs = Vec::new();
        approve(&mut runs, run_of(e.id, date!(2026 - 11 - 01), "10000", |_| {}), &e, &opening);
        assert_eq!((runs[0].taken_over(), runs[0].data.left_over), (None, None));
        approve(&mut runs, settlement_of(&e, "2026-12-10", "0", "4000", "0"), &e, &opening);
        let (held, costs) = provided(&runs, &e, &opening);
        assert_eq!((held[1], costs[3]), (d("0"), d("10000") + d("1000")));
    }

    /// Runs approved before provisions (or by a company keeping no leave) book encashed leave and tickets as costs.
    #[test]
    fn unmeasured_extras_are_costs() {
        let id = Uuid::now_v7();
        let employee = Employee { id, data: EmployeeData { joining_date: "2024-01-01".into(), ..Default::default() } };
        let run = run_of(id, date!(2026 - 11 - 01), "6000", |l| {
            l.leave_encashment = Some(provisions::Encashment { days: d("2"), amount: d("400.00") });
            l.air_ticket = d("1000");
        });
        assert_eq!(
            (run.data.lines[0].gross(), run.data.lines[0].sif_amounts()),
            (d("7400"), (d("6000.00"), d("1400")))
        );
        let b = balances(&run_postings(&[run], &[employee], "1010", &roles()), Basis::Accrual);
        assert_eq!((b["6330"], b["6340"], b["6300"], b.get("2330")), (d("400"), d("1000"), d("6000"), None));
    }

    /// B138: part-time and temporary work, and the savings schemes that replace gratuity.
    #[test]
    fn part_time_temporary_and_savings_schemes() {
        // A temporary contract of 10 months: no gratuity, and no provision either (Art. 30(2)).
        let id = Uuid::now_v7();
        let employee = Employee { id, data: EmployeeData { joining_date: "2026-01-01".into(), ..Default::default() } };
        let temp = run_of(id, date!(2026 - 10 - 01), "8000", |l| l.temporary = true);
        let b = balances(&run_postings(&[temp], std::slice::from_ref(&employee), "1010", &roles()), Basis::Accrual);
        assert_eq!(b.get(acct::GRATUITY_PROVISION), None);

        // DIFC: joined 1 January 2018; DEWS from 1 February 2020. The gratuity for the service to 31 January 2020
        // is frozen and valued on the last basic wage; the contributions (5.83%, 8.33% from the sixth year) go to 2320.
        let data = EmployeeData {
            joining_date: "2018-01-01".into(),
            nationality: "IN".into(),
            basic: d("15000"),
            eos: Some(provisions::Eos { scheme: "dews".into(), from: "2020-02-01".into(), basic: None }),
            ..Default::default()
        };
        let e = Employee { id, data };
        let scheme = |m: Date, basic: &str| {
            let (start, end) = month_bounds(m);
            provisions::contribution(&EmployeeData { basic: d(basic), ..e.data.clone() }, start, end)
        };
        let runs = [
            run_of(id, date!(2022 - 12 - 01), "12000", |l| l.scheme = scheme(date!(2022 - 12 - 01), "12000")),
            run_of(id, date!(2026 - 11 - 01), "15000", |l| l.scheme = scheme(date!(2026 - 11 - 01), "15000")),
        ];
        assert_eq!(
            runs.iter().map(|r| r.data.lines[0].scheme.as_ref().unwrap().rate).collect::<Vec<_>>(),
            [d("5.83"), d("8.33")]
        );
        let b = balances(&run_postings(&runs, std::slice::from_ref(&e), "1010", &roles()), Basis::Accrual);
        let frozen = gratuity(d("15000"), d("15000"), date!(2018 - 01 - 01), date!(2020 - 01 - 31), 0).1;
        assert_eq!(b["2300"], -frozen, "frozen at the scheme's start, on the last basic wage");
        assert_eq!(b["2320"], -(d("699.60") + d("1249.50")));
        assert_eq!(b["6310"], frozen + d("699.60") + d("1249.50"));
        // Cabinet Resolution 96/2023: enrolled on 1 January 2025 with a basic wage of 8,000 then; 12,000 now. The
        // earlier gratuity stays valued on the 8,000 (Art. 5(3)).
        let data = EmployeeData {
            joining_date: "2020-01-01".into(),
            nationality: "IN".into(),
            basic: d("12000"),
            eos: Some(provisions::Eos { scheme: "savings".into(), from: "2025-01-01".into(), basic: Some(d("8000")) }),
            ..Default::default()
        };
        let e = Employee { id, data };
        let runs = [
            run_of(id, date!(2024 - 12 - 01), "8000", |_| {}),
            run_of(id, date!(2025 - 01 - 01), "12000", |l| {
                l.scheme = provisions::contribution(&e.data, date!(2025 - 01 - 01), date!(2025 - 01 - 31))
            }),
        ];
        let b = balances(&run_postings(&runs, std::slice::from_ref(&e), "1010", &roles()), Basis::Accrual);
        let at_enrolment = gratuity(d("8000"), d("8000"), date!(2020 - 01 - 01), date!(2024 - 12 - 31), 0).1;
        assert_eq!((b["2300"], b["2320"]), (-at_enrolment, d("-999.60")), "8.33% of 12,000: the sixth year of service");
        assert_eq!(gratuity_terms(&e.data, date!(2026 - 12 - 31)), (date!(2024 - 12 - 31), d("8000")));
        assert_eq!(gratuity_terms(&e.data, date!(2025 - 01 - 01)), (date!(2024 - 12 - 31), d("8000")));
        // The day before enrolment the gratuity still runs, on the last basic wage.
        assert_eq!(gratuity_terms(&e.data, date!(2024 - 12 - 31)), (date!(2024 - 12 - 31), d("12000")));
        // DEWS keeps no wage at enrolment (a form switched from the savings scheme may still send one).
        let mut dews = EmployeeData {
            eos: Some(provisions::Eos { scheme: "dews".into(), from: "2020-02-01".into(), basic: Some(d("9000")) }),
            ..Default::default()
        };
        dews.normalize();
        assert_eq!(dews.eos.map(|s| s.basic), Some(None));
    }

    /// November 2026 with these unpaid days, dated by its timesheet.
    fn unpaid_november(l: &mut RunLine, days: std::ops::RangeInclusive<u8>) {
        let unpaid_on: Vec<String> = days.map(|day| format!("2026-11-{day:02}")).collect();
        let n = unpaid_on.len() as u32;
        l.leave_days += n;
        l.attendance = Some(Applied { unpaid_days: n, unpaid_on, by_month: true, ..Default::default() });
    }

    /// Days with a date count up to the day asked for. Of the others as many as cannot all have fallen after it: 25 typed in
    /// November leave 15 before the 21st, 5 none.
    #[test]
    fn unpaid_days_count_up_to_a_day_by_their_dates() {
        let november = |typed: u32, dated: Option<std::ops::RangeInclusive<u8>>| {
            let mut l = line("9000", "0", "0", typed, "2026-11-01", "2026-11-30");
            if let Some(days) = dated {
                unpaid_november(&mut l, days);
            }
            l
        };
        let l = november(0, Some(19..=22));
        let by = |l: &RunLine, day: Date| unpaid_in(l, day);
        let (before, within, end) = (date!(2026 - 10 - 31), date!(2026 - 11 - 20), date!(2026 - 11 - 30));
        assert_eq!((by(&l, before), by(&l, within), by(&l, end)), (0, 2, 4));
        assert_eq!((by(&november(5, None), within), by(&november(25, None), within)), (0, 15));
        // Eight more typed beside the four dated: eight days are free after the 20th.
        assert_eq!((by(&november(8, Some(19..=22)), within), by(&november(9, Some(19..=22)), within)), (2, 3));
        // Two of the four excused, nobody knows which.
        let lowered = RunLine { leave_days: 2, ..l };
        assert_eq!((by(&lowered, within), by(&lowered, end)), (0, 2));
    }

    /// Enrolled in a savings scheme from 1 November by mistake: that run freezes the gratuity of 304 days, 6,300 × 304 / 365.
    /// December's, approved without it, counts the whole year again, less an unpaid day of November. A run approved without
    /// the mark of `ServiceDates::whole_cover` keeps the gratuity frozen, as it was booked.
    #[test]
    fn an_enrolment_taken_back_lets_the_gratuity_run_on() {
        let id = Uuid::now_v7();
        let data = EmployeeData {
            joining_date: "2026-01-01".into(),
            nationality: "IN".into(),
            basic: d("9000"),
            ..Default::default()
        };
        let (november, december) = (date!(2026 - 11 - 01), date!(2026 - 12 - 01));
        let eos = provisions::Eos { scheme: "savings".into(), from: "2026-11-01".into(), basic: Some(d("9000")) };
        let enrolled = EmployeeData { eos: Some(eos), ..data.clone() };
        let held = |unpaid: u32, whole_cover: bool| {
            let runs = [
                run_of(id, november, "9000", |l| {
                    l.leave_days = unpaid;
                    l.scheme = provisions::contribution(&enrolled, november, month_bounds(november).1);
                    l.service = enrolled.service();
                }),
                run_of(id, december, "9000", |l| {
                    l.service = data.service().map(|s| ServiceDates { whole_cover, ..s });
                }),
            ];
            let employee = Employee { id, data: data.clone() };
            [november, december]
                .map(|m| held_at(&runs, std::slice::from_ref(&employee), month_bounds(m).1).gratuity(id))
        };
        assert_eq!(held(0, true), [d("5247.12"), d("6300.00")]);
        assert_eq!(held(1, true), [d("5247.12"), d("6282.74")]);
        assert_eq!(held(0, false), [d("5247.12"), d("5247.12")]);
    }

    /// Joined on 1 January 2025 on 9,000, the first ten days of November 2026 unpaid. In a savings scheme from 1 November the
    /// gratuity stops at 669 days, 6,300 × 669 / 365. December's run, approved with the enrolment moved to 1 December, counts
    /// November and its unpaid days: 689 days. Moved the other way, those ten days are no longer taken off.
    #[test]
    fn an_enrolment_moved_takes_its_unpaid_days_along() {
        let id = Uuid::now_v7();
        let data = |from: &str| EmployeeData {
            joining_date: "2025-01-01".into(),
            nationality: "IN".into(),
            basic: d("9000"),
            eos: Some(provisions::Eos { scheme: "savings".into(), from: from.into(), basic: Some(d("9000")) }),
            ..Default::default()
        };
        let months = [date!(2026 - 11 - 01), date!(2026 - 12 - 01)];
        let held = |from: [&str; 2]| {
            let run = |k: usize| {
                run_of(id, months[k], "9000", |l| {
                    let e = data(from[k]);
                    if k == 0 {
                        unpaid_november(l, 1..=10);
                    }
                    l.scheme = provisions::contribution(&e, months[k], month_bounds(months[k]).1);
                    l.service = e.service();
                })
            };
            let runs = [run(0), run(1)];
            let employee = Employee { id, data: data(from[1]) };
            months.map(|m| held_at(&runs, std::slice::from_ref(&employee), month_bounds(m).1).gratuity(id))
        };
        assert_eq!(held(["2026-11-01", "2026-12-01"]), [d("11547.12"), d("11892.33")]);
        assert_eq!(held(["2026-12-01", "2026-11-01"]), [d("11892.33"), d("11547.12")]);
    }

    /// A fine of 400 withheld from 10,000 is owed to the Ministry on both bases, and the salary costs 10,000; its payment
    /// clears 2500. A run approved without the mark keeps the cost it was booked with.
    #[test]
    fn a_fine_withheld_is_owed_to_the_ministry() {
        let id = Uuid::now_v7();
        let employee = Employee { id, data: EmployeeData { joining_date: "2026-11-01".into(), ..Default::default() } };
        let books = |fines_owed: bool, basis: Basis| {
            let mut run = run_of(id, date!(2026 - 11 - 01), "10000", |l| {
                l.deduction_items = vec![item("iloe_fine", "400"), item("absence", "100")];
            });
            run.status = "paid".into();
            (run.data.fines_owed, run.data.paid_on) = (fines_owed, Some("2026-12-01".into()));
            let b = balances(&run_postings(&[run], std::slice::from_ref(&employee), "1010", &roles()), basis);
            let of = |code: &str| b.get(code).copied().unwrap_or_default();
            (of("6300"), of("2500"), of("1010"))
        };
        for basis in [Basis::Accrual, Basis::Cash] {
            assert_eq!(books(true, basis), (d("9900"), d("-400"), d("-9500")));
            assert_eq!(books(false, basis), (d("9500"), d("0"), d("-9500")));
        }
    }

    /// 500 of a pension share given back with 4,000 of leave pay: 4,500 is paid, all of it variable pay in the salary file, and
    /// the fund is owed 1,750 less.
    #[test]
    fn a_pension_share_given_back_is_paid() {
        let given = pension::Contribution { employee: d("-500"), employer: d("-1250"), ..Default::default() };
        let mut l = line("0", "4000", "0", 0, "2026-11-01", "2026-11-20");
        l.pension = Some(given.clone());
        l.allocate(Decimal::ZERO, d("4000"));
        assert_eq!((l.pension_carried, l.deductions, l.net()), (d("0"), d("-500"), d("4500")));
        assert_eq!((l.sif_amounts(), l.evp_amounts().iter().sum::<Decimal>()), ((d("0"), d("4500")), d("4500")));
        // Without benefits or wages the 500 repays wages overpaid, not a penalty, whose limit is of the wage alone.
        let mut none = RunLine { variable: d("0"), ..l.clone() };
        assert_eq!((none.room("overpayment", d("0")), none.room("penalty", d("0"))), (d("500"), d("0")));
        none.deduction_items = vec![item("overpayment", "500")];
        none.recompute();
        assert_eq!((none.net(), none.within_art25(d("0"))), (d("0"), true));
        let id = Uuid::now_v7();
        let employee = Employee { id, data: EmployeeData { joining_date: "2026-11-01".into(), ..Default::default() } };
        let run = run_of(id, date!(2026 - 11 - 01), "10000", |l| l.pension = Some(given));
        let b = balances(&run_postings(&[run], &[employee], "1010", &roles()), Basis::Accrual);
        assert_eq!((b["2310"], b["6305"], b["2200"], b["6300"]), (d("1750"), d("-1250"), d("-10500"), d("10000")));
    }

    /// B139: the ILOE category by basic wage, and a fine that needs its reference and reduces only net pay.
    #[test]
    fn unemployment_insurance() {
        assert_eq!(iloe_category(d("16000")), ("A", d("5")));
        assert_eq!(iloe_category(d("16000.01")), ("B", d("10")));
        assert_eq!(iloe_category(d("16001")).0, "B");
        assert!(item("iloe_fine", "400").unreferenced());
        assert!(!Deduction { note: Some("MoHRE 12/2026".into()), ..item("iloe_fine", "400") }.unreferenced());
        assert!(!item("other", "5").unreferenced());
        // AED 5 off net pay; the gratuity provision and the pension contribution salary stay.
        let id = Uuid::now_v7();
        let employee = Employee { id, data: EmployeeData { joining_date: "2024-01-01".into(), ..Default::default() } };
        let contribution = pension::Contribution { salary: d("10000"), employee: d("1100"), ..Default::default() };
        let mk = |items: Vec<Deduction>| {
            run_of(id, date!(2026 - 11 - 01), "10000", |l| {
                l.pension = Some(contribution.clone());
                l.deduction_items = items;
            })
        };
        let (plain, fined) =
            (mk(Vec::new()), mk(vec![Deduction { note: Some("MoHRE".into()), ..item("iloe_fine", "5") }]));
        assert_eq!(plain.data.lines[0].net() - fined.data.lines[0].net(), d("5"));
        assert_eq!(plain.data.lines[0].pension, fined.data.lines[0].pension);
        let provision = |r: Run| {
            balances(&run_postings(&[r], std::slice::from_ref(&employee), "1010", &roles()), Basis::Accrual)["2300"]
        };
        assert_eq!(provision(plain), provision(fined));
    }

    /// October's 15 sick days, the first of the service year, were paid in full: 9,000. Fifteen of September recorded since
    /// make them the 16th to 30th, at half pay (Decree-Law 33/2021 Art. 31(3)): 9,000 × 15 / 60 = 2,250 is taken back by the
    /// next run, once. September's leave cancelled after that, the same 2,250 is owed.
    #[test]
    fn leave_recorded_late_moves_paid_days_on() {
        use crate::attendance::{Approved, Sheet, calc};
        let id = Uuid::now_v7();
        let sheet = |now: calc::Pay| {
            let day = |n: u8| calc::DayLine {
                date: format!("2026-10-{n:02}"),
                leave: Some("sick".into()),
                leave_pay: Some(calc::Pay::Full),
                ..Default::default()
            };
            let days: Vec<_> = (1..=15).map(day).collect();
            let recounted = days.iter().map(|d| (d.date.clone(), now)).collect();
            let data = Approved { totals: calc::totals(&days, 480), days, recounted, ..Default::default() };
            Sheet { id: Uuid::from_u128(77), employee_id: id, month: date!(2026 - 10 - 01), data }
        };
        let october = run_of(id, date!(2026 - 10 - 01), "9000", |l| {
            l.attendance =
                Some(Applied { timesheets: vec![Uuid::from_u128(77)], by_month: true, ..Default::default() });
        });
        let mut runs = vec![october];
        let rates = calc::Rates::default();
        let proposed = |runs: &[Run], month: Date, now: calc::Pay| {
            let l = run_of(id, month, "9000", |_| ()).data.lines.remove(0);
            let mut a = suggest(&l, &[], &rates, runs);
            recount(&mut a, &l, &[sheet(now)], runs.iter(), runs);
            a
        };
        assert_eq!(
            proposed(&runs, date!(2026 - 11 - 01), calc::Pay::Full),
            Applied { by_month: true, ..Default::default() }
        );
        let a = proposed(&runs, date!(2026 - 11 - 01), calc::Pay::Half);
        assert_eq!((a.overpaid, a.owed, a.half_pay_days, a.recounted.len()), (d("2250"), d("0"), 15, 15));
        // Art. 25(1)(b) lets a month give back 20% of the wage, 1,800; the other 450 is shown.
        let mut november = run_of(id, date!(2026 - 11 - 01), "9000", |_| ());
        november.data.approved_at = Some("2026-12-01T08:00:00Z".into());
        november.data.lines[0].add_attendance(a);
        november.data.lines[0].allocate(Decimal::ZERO, Decimal::ZERO);
        let l = &november.data.lines[0];
        assert_eq!((l.net(), l.attendance.as_ref().unwrap().unrecovered), (d("7200"), d("450")));
        runs.push(november);
        let a = proposed(&runs, date!(2026 - 12 - 01), calc::Pay::Half);
        assert_eq!((a.overpaid, a.recounted.len()), (d("0"), 0), "taken back once");
        let a = proposed(&runs, date!(2026 - 12 - 01), calc::Pay::Full);
        assert_eq!((a.overpaid, a.owed, a.recounted.len()), (d("0"), d("2250"), 15));
        let mut december = run_of(id, date!(2026 - 12 - 01), "9000", |_| ());
        december.data.lines[0].add_attendance(a);
        assert_eq!(december.data.lines[0].gross(), d("11250"));
        december.data.lines[0].take_attendance();
        assert_eq!(december.data.lines[0].gross(), d("9000"), "taken out exactly");

        // A timesheet no run took yet is suggested at the pay of now: 15 half-pay days, not 15 paid ones.
        let mine = sheet(calc::Pay::Half).current();
        assert_eq!((mine.data.totals.paid_leave_days, mine.data.totals.half_pay_days), (0, 15));
        assert_eq!((mine.data.recounted.len(), sheet(calc::Pay::Full).current().data.recounted.len()), (15, 0));
        let l = run_of(id, date!(2026 - 10 - 01), "9000", |_| ()).data.lines.remove(0);
        let a = suggest(&l, &[&mine], &rates, &[]);
        assert_eq!((a.deductions, a.recounted.len()), (d("2250"), 15));
    }

    /// A day typed on September's draft that October, approved first, took back by its timesheet: refused, whatever the
    /// order of approval (9,000 + 8,700, not 8,700 twice). October's own typed days are its own.
    #[test]
    fn a_day_taken_back_by_a_later_run_is_not_taken_again() {
        let id = Uuid::now_v7();
        let mut september = run_of(id, date!(2026 - 09 - 01), "9000", |l| l.leave_days = 1);
        september.status = "draft".into();
        let october = run_of(id, date!(2026 - 10 - 01), "9000", |l| {
            l.leave_days = 1;
            l.attendance = Some(Applied {
                overpaid: d("300"),
                overpaid_days: 1,
                unpaid_on: vec!["2026-09-10".into()],
                by_month: true,
                ..Default::default()
            });
        });
        let runs = [september, october];
        let refused = |r: &Run| {
            let mut e = Errors::default();
            line_problems(r, &runs, &[], &PayrollSettings::default(), &mut e);
            e.0
        };
        assert_eq!(refused(&runs[0]), [("lines.0.leave_days".to_string(), "taken_by_later_run")]);
        assert!(refused(&runs[1]).is_empty());
        let mut worked = runs[0].clone();
        worked.data.lines[0].leave_days = 0;
        assert!(refused(&worked).is_empty());
    }
}
