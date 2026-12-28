//! Corporate Tax of a Tax Group: a Parent and its Subsidiaries owned 95% or more file one return
//! (CT Law Art. 40-42; Ministerial Decision 301/2024 for Tax Periods from 1 January 2025, before
//! that MD 125/2023; FTA guide CTGTGR1). Rules: docs/CORPORATE-TAX.md, "Tax Groups".
//!
//! A Tax Group is defined on one of the user's consolidation groups (docs/CONSOLIDATION.md). Its
//! companies then keep the group, each sealed with its own company key (`tax_group_records`, in its
//! backups): the Parent the whole group with the returns marked filed and their disclosures, tax
//! records kept 7 years (Art. 56); every other member its own part ([`kept_by`]), what tells its own
//! returns its group periods ([`memberships`]). Defining it and computing its tax need the Owner role
//! in every member: the computation reads each member's books with this user's own membership key.
//!
//! The group's taxable income adds up the members' figures and removes the income and costs of
//! their intercompany documents (the consolidation eliminations, Art. 42(1)); the AED 375,000 band
//! applies once (CD 116/2022 Art. 2(1)); losses are pooled at group level, and members'
//! pre-grouping losses go first, each only against its own income (Art. 42(3); MD 301/2024 Art. 7).
//! A group return marked filed keeps what it carried forward (losses, pre-grouping balances, revenue, interest), and
//! later periods replay from it, so no loss is dropped however old (B133).
//!
//! Losses moved between two companies of the user's group that are not a Tax Group (Art. 38) are written into both
//! companies' returns here ([`put_loss_transfer`]): each return then computes its own side.
use std::collections::{BTreeMap, HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, routing::put};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::Date;
use uuid::Uuid;

use crate::auth::Auth;
use crate::calc::round2;
use crate::company::{CompanyCtx, Role};
use crate::consolidation::{self, Side, load_group, session_only};
use crate::corporate_tax::{self, AddBacks, BasisFigures, ForeignSource, InterestBlock, LossBlock, PriorPeriod};
use crate::error::{AppError, AppResult};
use crate::filings::{self, Period, ct_period};
use crate::ledger::{self, Basis, Books, Posting};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, io};

pub const OWNERSHIP_MIN: i64 = 95;

pub const ROTATED: &[crate::registry::Rotated] = &[crate::registry::Rotated {
    column: "tax_group_records.data",
    aad: "tax_group_records",
    select: "SELECT id, data FROM tax_group_records WHERE company_id = $1",
    update: "UPDATE tax_group_records SET data = $2 WHERE id = $1",
}];

/// Appends `(on, until)` to `tg.stays[company]` or extends an existing stay starting on `on`.
fn push_stay(tg: &mut TaxGroup, company: Uuid, on: Date, until: Date) {
    let s = on.to_string();
    let e = until.to_string();
    let list = tg.stays.entry(company).or_default();
    if let Some((_, existing_end)) = list.iter_mut().find(|(start, _)| *start == s) {
        if v::parse_date(existing_end).is_none_or(|d| until > d) {
            *existing_end = e;
        }
    } else {
        list.push((s, e));
    }
}

/// Records a completed stay `(on, until)` in `tg.stays` when at least one filed return names `company` from `on`.
fn record_stay(tg: &mut TaxGroup, company: Uuid, on: Date) -> Option<Date> {
    let until = tg
        .filed
        .iter()
        .filter(|f| named_in(f, company))
        .filter_map(|f| v::parse_date(&f.start).zip(v::parse_date(&f.end)))
        .filter(|(s, _)| *s >= on)
        .map(|(_, e)| e)
        .max()?;
    push_stay(tg, company, on, until);
    Some(until)
}

/// Converts any `left` entry with a filed return into `stays` and preserves legacy declarations/ownership still held in
/// `pre_grouping_losses` / `ownership` for former members before those maps are cleared or replaced.
fn preserve_left_stays(
    tg: &mut TaxGroup,
    old_pre: &BTreeMap<Uuid, Decimal>,
    old_own: &BTreeMap<Uuid, Decimal>,
    old_companies: &[Uuid],
) {
    let left: Vec<(Uuid, String)> = tg.left.iter().map(|(c, on)| (*c, on.clone())).collect();
    for (c, on_str) in left {
        if let Some(on) = v::parse_date(&on_str)
            && record_stay(tg, c, on).is_some()
            && !old_companies.contains(&c)
        {
            if let Some(&declared) = old_pre.get(&c) {
                tg.stay_pre_grouping.entry(c).or_default().entry(on_str.clone()).or_insert(declared);
            }
            if let Some(&pct) = old_own.get(&c) {
                tg.stay_ownership.entry(c).or_default().entry(on_str).or_insert(pct);
            }
        }
    }
    for (&c, list) in &tg.stays {
        if old_companies.contains(&c) {
            continue;
        }
        if let Some((start, _)) = list.last()
            && (list.len() == 1 || tg.left.get(&c) == Some(start))
        {
            if let Some(&declared) = old_pre.get(&c) {
                tg.stay_pre_grouping.entry(c).or_default().entry(start.clone()).or_insert(declared);
            }
            if let Some(&pct) = old_own.get(&c) {
                tg.stay_ownership.entry(c).or_default().entry(start.clone()).or_insert(pct);
            }
        }
    }
}

/// Keeps recorded stays, declarations, ownership history and `left` starts within `effective_from..=effective_to`.
fn trim_history(tg: &mut TaxGroup) {
    let from = v::parse_date(&tg.effective_from);
    let to = tg.effective_to.as_deref().and_then(v::parse_date);
    tg.left.retain(|_, on| {
        let Some(mut d) = v::parse_date(on) else { return false };
        if let Some(f) = from {
            d = d.max(f);
        }
        if to.is_some_and(|t| d > t) {
            return false;
        }
        *on = d.to_string();
        true
    });
    tg.ceased_members.retain(|_, on| {
        let Some(t) = to.filter(|t| filings::today() > *t) else { return false };
        let Some(mut d) = v::parse_date(on) else { return false };
        if let Some(f) = from {
            d = d.max(f);
        }
        if d > t {
            return false;
        }
        *on = d.to_string();
        true
    });
    for (cid, list) in &mut tg.stays {
        let mut next = Vec::with_capacity(list.len());
        let pre = tg.stay_pre_grouping.get_mut(cid);
        let own = tg.stay_ownership.get_mut(cid);
        let ord = tg.stay_orders.get_mut(cid);
        let (mut next_pre, mut next_own, mut next_ord) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        for (s_orig, e) in list.drain(..) {
            let Some((mut s, mut e)) = v::parse_date(&s_orig).zip(v::parse_date(&e)) else { continue };
            if let Some(f) = from {
                s = s.max(f);
            }
            if let Some(t) = to {
                e = e.min(t);
            }
            if s <= e {
                let s_new = s.to_string();
                let pair = (s_new.clone(), e.to_string());
                if !next.contains(&pair) {
                    next.push(pair);
                }
                if let Some(val) = pre.as_ref().and_then(|m| m.get(&s_orig).copied()) {
                    next_pre.insert(s_new.clone(), val);
                }
                if let Some(val) = own.as_ref().and_then(|m| m.get(&s_orig).copied()) {
                    next_own.insert(s_new.clone(), val);
                }
                if let Some(val) = ord.as_ref().and_then(|m| m.get(&s_orig).cloned()) {
                    next_ord.insert(s_new, val);
                }
            }
        }
        if let Some(cs) = tg.ceased_members.get(cid)
            && let Some(val) = pre.as_ref().and_then(|m| m.get(cs).copied())
        {
            next_pre.insert(cs.clone(), val);
        }
        *list = next;
        if let Some(m) = pre {
            *m = next_pre;
        }
        if let Some(m) = own {
            *m = next_own;
        }
        if let Some(m) = ord {
            *m = next_ord;
        }
    }
    tg.stays.retain(|_, list| !list.is_empty());
    tg.stay_pre_grouping.retain(|cid, m| {
        if tg.stays.contains_key(cid) {
            return !m.is_empty();
        }
        if let Some(cs) = tg.ceased_members.get(cid) {
            m.retain(|k, _| k == cs);
            return !m.is_empty();
        }
        false
    });
    tg.stay_ownership.retain(|cid, m| tg.stays.contains_key(cid) && !m.is_empty());
    tg.stay_orders.retain(|cid, m| tg.stays.contains_key(cid) && !m.is_empty());
    tg.exit_snapshots.retain(|s, _| tg.filed.iter().any(|f| f.start == *s));
}

/// Seeds initial allocation order from filed return lines (oldest first) merged with `current` so a member that
/// departed before `member_order` was recorded keeps its historical priority (MD 301/2024 Art. 7(3)).
fn seed_member_order(tg: &TaxGroup, current: &[Uuid]) -> Vec<Uuid> {
    let mut order = Vec::new();
    for f in &tg.filed {
        for l in named(f.latest().2, current.iter().copied()) {
            if !l.company.is_nil() && !order.contains(&l.company) {
                order.push(l.company);
            }
        }
    }
    for &c in current {
        if !order.contains(&c) {
            order.push(c);
        }
    }
    order
}

/// Keeps the first day in the group of each company of `before` that `after` no longer has: its own returns of the
/// group's years stay the group's, whichever of them were marked filed. Where that stay had a return marked filed with
/// the company, the completed stay `(since, until)`, its declared pre-grouping losses, ownership percentage and active
/// member order are also kept in `stays` / `stay_pre_grouping` / `stay_ownership` / `stay_orders`, and the historical
/// allocation order is preserved in `member_order`. Where a member is removed after `effective_to` has already passed,
/// its cessation membership is kept separately in `ceased_members` for [`Membership::ceased_pre_grouping`] without
/// extending `stays`. `outside`: the first day outside the group of those it was asked for ([`first_days_outside`]): the
/// stay runs up to it, its periods not marked filed yet included.
pub(crate) fn keep_left(tg: &mut TaxGroup, before: &[Uuid], after: &[Uuid], outside: &BTreeMap<Uuid, Date>) {
    if tg.member_order.is_empty() {
        tg.member_order = seed_member_order(tg, before);
    } else if tg.stays.is_empty()
        && tg.left.is_empty()
        && tg.filed.is_empty()
        && before.iter().all(|c| after.contains(c))
    {
        tg.member_order = after.to_vec();
    } else {
        for &c in before.iter().chain(after) {
            if !tg.member_order.contains(&c) {
                tg.member_order.push(c);
            }
        }
    }
    let (old_pre, old_own) = (tg.pre_grouping_losses.clone(), tg.ownership.clone());
    preserve_left_stays(tg, &old_pre, &old_own, before);
    let ended = tg.effective_to.as_deref().and_then(v::parse_date);
    for c in before.iter().filter(|c| !after.contains(c)) {
        if let Some(on) = tg.since(*c) {
            let mut recorded = record_stay(tg, *c, on).is_some();
            let day = outside.get(c);
            if let Some(until) = day.and_then(|d| d.previous_day()).filter(|until| *until >= on) {
                push_stay(tg, *c, on, until);
                recorded = true;
            }
            let ceased =
                ended.is_some_and(|to| filings::today() > to && on <= to && day.is_none_or(|first| *first > to));
            if recorded || ceased {
                let declared = tg.pre_grouping_losses.get(c).copied().unwrap_or_default();
                tg.stay_pre_grouping.entry(*c).or_default().insert(on.to_string(), declared);
            }
            if recorded {
                if let Some(&pct) = tg.ownership.get(c) {
                    tg.stay_ownership.entry(*c).or_default().insert(on.to_string(), pct);
                }
                tg.stay_orders.entry(*c).or_default().insert(on.to_string(), before.to_vec());
            }
            if ceased {
                tg.ceased_members.insert(*c, on.to_string());
            }
            tg.left.insert(*c, on.to_string());
        }
    }
    tg.left.retain(|c, _| !after.contains(c));
    tg.ceased_members.retain(|c, _| !after.contains(c));
}

/// The first day outside the Tax Group of each company of `g` that is not in `after`, as `asked`: the start of a Tax
/// Period, not before its first day in the group or the end of its last return marked filed with it, nor past the end of
/// the current period. Asked for while a period with the company has ended and is not marked filed: the group's return of
/// that period still takes the company in, unless the user says it had left. Otherwise it may be left out: the stay then
/// ends with the last return marked filed with it ([`keep_left`]).
pub(crate) async fn first_days_outside(
    st: &AppState,
    g: &consolidation::GroupData,
    after: &[Uuid],
    asked: &BTreeMap<Uuid, String>,
) -> AppResult<BTreeMap<Uuid, Date>> {
    let mut out = BTreeMap::new();
    let Some(tg) = &g.tax_group else { return Ok(out) };
    let Some(settings) = filings::settings(&st.db, tg.parent).await? else { return Ok(out) };
    let all = periods(&settings, tg)?;
    let last = all.last().and_then(|p| p.end.next_day());
    let mut e = Errors::default();
    for &c in g.companies.iter().filter(|c| !after.contains(c)) {
        let Some(from) = tg.free_from(c, &g.companies) else { continue };
        let field = format!("left_on.{c}");
        match asked.get(&c).map(|d| v::parse_date(d)) {
            None if all.iter().any(|p| p.start >= from && p.end < filings::today()) => e.add(field, "required"),
            None => {}
            Some(None) => e.add(field, "invalid_date"),
            Some(Some(d)) if d < from || last.is_some_and(|last| d > last) => e.add(field, "out_of_range"),
            Some(Some(d)) if d == from || last == Some(d) || all.iter().any(|p| p.start == d) => {
                out.insert(c, d);
            }
            Some(Some(_)) => e.add(field, "not_period_start"),
        }
    }
    e.finish()?;
    Ok(out)
}

/// The first day outside proposed for each Subsidiary of `g`, one [`first_days_outside`] takes: the day after the last
/// Tax Period that has ended, filed or not, or the earliest day it could be.
pub(crate) async fn days_proposed(st: &AppState, g: &consolidation::GroupData) -> AppResult<BTreeMap<Uuid, String>> {
    let Some(tg) = &g.tax_group else { return Ok(BTreeMap::new()) };
    let Some(settings) = filings::settings(&st.db, tg.parent).await? else { return Ok(BTreeMap::new()) };
    let all = periods(&settings, tg)?;
    let ended = all.iter().rfind(|p| p.end < filings::today()).and_then(|p| p.end.next_day());
    let day = |c: &Uuid| Some((*c, ended.max(tg.free_from(*c, &g.companies))?.to_string()));
    Ok(g.companies.iter().filter(|c| **c != tg.parent).filter_map(day).collect())
}

/// The companies the group returns marked filed name among their members, as filed or in a disclosure.
pub(crate) fn filed_with(tg: &TaxGroup) -> impl Iterator<Item = Uuid> + '_ {
    tg.filed
        .iter()
        .flat_map(|f| f.lines.iter().chain(f.disclosures.iter().flat_map(|d| &d.lines)))
        .map(|l| l.company)
        .filter(|c| !c.is_nil())
}

/// A group return marked filed names `company` among its members, as filed or in a disclosure.
fn named_in(f: &GroupFiling, company: Uuid) -> bool {
    f.lines.iter().chain(f.disclosures.iter().flat_map(|d| &d.lines)).any(|l| l.company == company)
}

/// `company`, joining the group on `on`, was in it before: taken out (`left`), had an earlier completed stay (`stays`),
/// or named by a return filed for a period before that day.
fn admitted_again(tg: &TaxGroup, company: Uuid, on: &str) -> bool {
    let before = |end: &str| v::parse_date(end).zip(v::parse_date(on)).is_some_and(|(end, on)| end < on);
    tg.left.contains_key(&company)
        || tg.stays.get(&company).is_some_and(|s| s.iter().any(|(_, end)| before(end)))
        || tg.filed.iter().filter(|f| before(&f.end)).any(|f| named_in(f, company))
}

/// What `company` keeps of group `g` (`tax_group_records`): the Parent, which files the group's returns (Art. 40(5)), the
/// whole group; any other company only its own part, all its own returns read ([`Membership`]): the group's dates, whether
/// it is still in it, its own entries, and of each return filed with it its own line and pre-grouping balance, without
/// the group's figures or the other members' (they are not its records, and its admins read its backups).
pub(crate) fn kept_by(g: &consolidation::GroupData, company: Uuid) -> consolidation::GroupData {
    let mut g = g.clone();
    let Some(tg) = g.tax_group.as_mut().filter(|tg| tg.parent != company) else { return g };
    name_lines(tg, &g.companies);
    if (tg.exit_snapshots.is_empty() && tg.needs_pure_walk())
        || (tg.has_full_results()
            && tg.exit_snapshots.values().any(|s| s.version < EXIT_SNAPSHOT_VERSION)
            && !tg.has_unfiled_gap_in_walk())
    {
        tg.backfill_exit_snapshots_pure(&g.companies);
    } else if tg.has_full_results() && tg.exit_snapshots.values().any(|s| s.version < EXIT_SNAPSHOT_VERSION) {
        tg.reconstruct_recoverable_segments(&g.companies);
    }
    g.companies.retain(|c| *c == company);
    tg.ownership.retain(|c, _| *c == company);
    tg.joined_on.retain(|c, _| *c == company);
    tg.left.retain(|c, _| *c == company);
    tg.ceased_members.retain(|c, _| *c == company);
    tg.stays.retain(|c, _| *c == company);
    tg.stay_pre_grouping.retain(|c, _| *c == company);
    tg.stay_ownership.retain(|c, _| *c == company);
    tg.stay_orders.clear();
    tg.member_order.clear();
    tg.pre_grouping_losses.retain(|c, _| *c == company);
    (tg.realisation, tg.realisation_history, tg.relief_kept) = Default::default();
    tg.filed.retain(|f| named_in(f, company));
    for f in &mut tg.filed {
        let lost = f.result.lost_all();
        for l in &mut f.lines {
            l.pre_grouping_continuity.get_or_insert(!lost);
        }
        (f.result, f.schedule, f.held_back, f.election_accounts, f.stated) = Default::default();
        f.prior_disclosures.clear();
        f.prior_filings = None;
        f.balances.retain(|c, _| *c == company);
        f.lines.retain(|l| l.company == company);
        for d in &mut f.disclosures {
            let dlost = d.result.lost_all();
            for l in &mut d.lines {
                l.pre_grouping_continuity.get_or_insert(!dlost);
            }
            d.result = Default::default();
            (d.tax_assessment, d.held_back) = Default::default();
            d.prior_disclosures.clear();
            d.prior_filings = None;
            d.balances.retain(|c, _| *c == company);
            d.lines.retain(|l| l.company == company);
            d.rows.retain(|r| r.company == company);
            // One correcting nothing of its own: why, when and how it was made are the others' (its line stays).
            if d.rows.is_empty() {
                (d.reason, d.aware_on, d.audit_notified, d.submitted_on, d.reference) = Default::default();
            }
        }
    }
    // Project only this Subsidiary's own effective exit balances and revisit warnings, never group totals or ceilings.
    tg.exit_snapshots.retain(|start, snap| {
        if !tg.filed.iter().any(|f| f.start == *start) {
            return false;
        }
        snap.pre_grouping.retain(|c, _| *c == company);
        snap.member_losses_changed.retain(|c, _| *c == company);
        snap.group_losses.clear();
        snap.group_interest.clear();
        snap.group_rd = Default::default();
        snap.group_losses_changed.clear();
        snap.group_interest_changed.clear();
        snap.replay = None;
        !snap.pre_grouping.is_empty() || !snap.member_losses_changed.is_empty()
    });
    g
}

/// A Tax Group as one of its members, or a company taken out of it, keeps it (`kept_by`).
pub(crate) struct Membership {
    company: Uuid,
    companies: Vec<Uuid>,
    tg: TaxGroup,
}

impl Membership {
    /// The group returns filed with the company in them, oldest first.
    fn filed(&self) -> impl Iterator<Item = &GroupFiling> {
        self.tg
            .filed
            .iter()
            .filter(|f| named(f.latest().2, self.companies.iter().copied()).iter().any(|l| l.company == self.company))
    }

    /// Any group return marked filed with the company overlaps `start..=end`.
    fn overlaps_filed(&self, start: Date, end: Date) -> bool {
        self.filed().any(|f| {
            v::parse_date(&f.start).zip(v::parse_date(&f.end)).is_some_and(|(fs, fe)| fs <= end && start <= fe)
        })
    }

    /// Frozen group filing intervals `(start, end)` that included this company.
    pub(crate) fn filed_intervals(&self) -> Vec<(Date, Date)> {
        self.filed().filter_map(|f| v::parse_date(&f.start).zip(v::parse_date(&f.end))).collect()
    }

    /// The company's Tax Period `start`..`end` is in one of its stays in the group, or overlaps a return marked filed
    /// with it ([`covering`]).
    fn in_stay(&self, start: Date, end: Date) -> bool {
        self.tg.stay_of(self.company, &self.companies, start, end).is_some() || self.overlaps_filed(start, end)
    }

    /// The group return for the period starting `start` is marked filed with the company in it.
    pub(crate) fn filed_for(&self, start: Date) -> bool {
        self.filed().any(|f| v::parse_date(&f.start) == Some(start))
    }

    /// The revenue of the group return filed for the period starting `start`, as it stands: the group's for the Parent,
    /// whose period it is (Art. 40(4)), its own line's for a Subsidiary. `None`: no such return.
    pub(crate) fn revenue_in(&self, start: Date) -> Option<Decimal> {
        let f = self.filed().find(|f| v::parse_date(&f.start) == Some(start))?;
        let (r, _, lines) = f.latest();
        if self.company == self.tg.parent {
            return Some(r.revenue);
        }
        named(lines, self.companies.iter().copied()).iter().find(|l| l.company == self.company).map(|l| l.revenue)
    }

    /// The documents of later periods the group return filed for the period starting `start` holds of the company
    /// (`transfer_pricing::Schedule::across`); `None`: no such return.
    pub(crate) fn tp_across(&self, start: Date) -> Option<Vec<Uuid>> {
        let f = self.filed().find(|f| v::parse_date(&f.start) == Some(start))?;
        Some(f.lines.iter().find(|l| l.company == self.company).map(|l| l.tp_across.clone()).unwrap_or_default())
    }

    /// The group return filed for the period starting `start` taxed the whole difference between its members' documents
    /// and their market value (`transfer_pricing::Schedule::applied`): nothing of it is left for later periods.
    pub(crate) fn taxed_at_once(&self, start: Date) -> bool {
        self.filed().any(|f| v::parse_date(&f.start) == Some(start) && !f.tp_by_document && !f.latest().0.sbr_applied)
    }

    /// Whether any return of this group filed with the company for a period ending before `before` has a voluntary
    /// disclosure.
    pub(crate) fn has_disclosure_before(&self, before: Date) -> bool {
        self.filed().any(|f| !f.disclosures.is_empty() && v::parse_date(&f.end).is_some_and(|e| e < before))
    }

    /// The first day of the company's stay in the group that ends on `until`, derived from the same disjoint stays as
    /// [`TaxGroup::stay_of`].
    fn stay_start(&self, until: Date) -> Option<Date> {
        self.tg
            .stays_of(self.company, &self.companies)
            .into_iter()
            .filter_map(|(s, u)| (u == Some(until) && s <= until).then_some(s))
            .max()
    }

    /// Resolves the actual stay end date to pass to [`carry_out_checked`] when a standalone period `start..=end` is
    /// classified as covered by this group: returns `end` if `end` matches a stay end, otherwise the latest completed
    /// stay end overlapping `start..=end` (such as a legacy transition period extending past an ended group).
    pub(crate) fn stay_end_for(&self, start: Date, end: Date) -> Date {
        if self.stay_start(end).is_some() {
            return end;
        }
        self.tg
            .stays_of(self.company, &self.companies)
            .into_iter()
            .filter_map(|(s, u)| {
                let u = u?;
                (s <= end && start <= u && u <= end).then_some(u)
            })
            .max()
            .unwrap_or(end)
    }

    /// The last return of the company's stay `since..=until` marked filed.
    fn last_filed(&self, since: Date, until: Date) -> Option<&GroupFiling> {
        self.filed()
            .filter(|f| {
                v::parse_date(&f.start).is_some_and(|s| s >= since) && v::parse_date(&f.end).is_some_and(|e| e <= until)
            })
            .last()
    }

    /// The last day of the company's group periods when it ended before `start` and its last return is not marked filed:
    /// what the company took out of the group ([`Membership::carry_out`]) is then from an earlier one, or as declared.
    pub(crate) fn unfiled_before(&self, start: Date) -> Option<String> {
        let (since, until) = self
            .tg
            .stays_of(self.company, &self.companies)
            .into_iter()
            .filter_map(|(s, u)| Some((s, u?)))
            .filter(|(s, u)| *s <= *u && *u < start)
            .max_by_key(|(_, u)| *u)?;
        let filed_to = self.last_filed(since, until).and_then(|f| v::parse_date(&f.end));
        (filed_to != Some(until)).then(|| until.to_string())
    }

    /// What the company takes out of the group after its stay ending on `until` (Art. 42(6)-(7)), together with any
    /// later filed group periods whose losses or interest no longer match what reached them after an earlier disclosure.
    #[allow(clippy::type_complexity)]
    pub(crate) fn carry_out_checked(
        &self,
        until: Date,
    ) -> (Vec<LossBlock>, Vec<InterestBlock>, corporate_tax::RdCarry, Vec<String>, Vec<String>) {
        self.carry_out_from(until, &[]).0
    }

    /// [`Self::carry_out_checked`] with its own pre-grouping losses by the Tax Periods they arose in: those of `brought`,
    /// what it had on joining, less the oldest, which the group used (Art. 37(4), 38(1)(d)). Where they are not the ones
    /// declared, their periods are not known: they are dated before the stay, and that day is returned.
    #[allow(clippy::type_complexity)]
    pub(crate) fn carry_out_from(
        &self,
        until: Date,
        brought: &[LossBlock],
    ) -> ((Vec<LossBlock>, Vec<InterestBlock>, corporate_tax::RdCarry, Vec<String>, Vec<String>), Option<Date>) {
        let Some(since) = self.stay_start(until) else { return Default::default() };
        let (mut losses_changed, mut interest_changed) = (Vec::new(), Vec::new());
        let own = match self.tg.effective_pre_grouping_checked(self.company, &self.companies, since, until) {
            Some((amount, ch)) => {
                losses_changed.extend(ch);
                Some(amount)
            }
            None => self.tg.stay_declared(self.company, &self.companies, since),
        };
        let (mut losses, mut interest, mut rd) = Default::default();
        if self.company == self.tg.parent
            && let Some((l, int, r, lc, ic)) = self.tg.effective_group_carry_checked(&self.companies, since, until)
        {
            (losses, interest, rd) = (l, int, r);
            for p in lc {
                if !losses_changed.contains(&p) {
                    losses_changed.push(p);
                }
            }
            interest_changed.extend(ic);
        }
        let mut undated = None;
        if let (Some(amount), Some(origin_end)) = (own, since.previous_day())
            && amount > Decimal::ZERO
        {
            let mut known = brought.to_vec();
            let had = round2(known.iter().map(|b| b.amount).sum());
            let declared = self.tg.stay_declared(self.company, &self.companies, since).map(round2);
            if declared == Some(had) && amount <= had {
                deduct_pool_fifo(&mut known, had - amount);
                losses.extend(known);
            } else {
                // They arose before it joined.
                losses.push(LossBlock { origin_end, amount });
                undated = Some(origin_end);
            }
            losses.sort_by_key(|b| b.origin_end);
        }
        ((losses, interest, rd, losses_changed, interest_changed), undated)
    }

    /// What the company takes out of the group after its stay ending on `until`, from the stay's filed returns as
    /// disclosures left them (none filed: as declared): its own unused pre-grouping losses, dated before that stay
    /// began ([`Self::carry_out_from`]; Art. 42(6), 42(7)(b), CTGTGR1 §10.2.3); the Parent, when the group ends, also
    /// the group's losses, disallowed interest and R&D credits (Art. 42(7)(a)). The group's own stay with it when a
    /// Subsidiary leaves (Art. 42(6)).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn carry_out(&self, until: Date) -> (Vec<LossBlock>, Vec<InterestBlock>, corporate_tax::RdCarry) {
        let (losses, interest, rd, _, _) = self.carry_out_checked(until);
        (losses, interest, rd)
    }

    /// The last day of a Tax Group that ended immediately before `start` (`effective_to + 1 == start`) while a
    /// Subsidiary in it at cessation had unused pre-grouping Tax Losses: the app leaves those with each Subsidiary
    /// (while CTGTGR1 §10.2.3 specifies that the Tax Group's losses and the Parent's pre-grouping losses remain with a
    /// continuing Parent, CT Law Art. 42(7)(a) and CTGTGR1 §10.7 can also be read to leave all Tax Losses with a
    /// continuing Parent; under Art. 42(7)(b), where the Parent ceases to be a Taxable Person without replacement
    /// under Art. 40(12), Subsidiaries keep their unused pre-grouping losses and the group's losses are forfeited).
    /// Membership at cessation comes from the final filed return ending on `effective_to`, falling back when that final
    /// period is unfiled to current members and recorded stays running through `effective_to` (excluding Subsidiaries
    /// that left earlier under Art. 42(6)).
    pub(crate) fn ceased_pre_grouping(&self, start: Date) -> Option<String> {
        let until = self.tg.effective_to.as_deref().and_then(v::parse_date)?;
        if until.next_day() != Some(start) {
            return None;
        }
        let final_filing = self.tg.filed.iter().find(|f| v::parse_date(&f.end) == Some(until));
        let subs: Vec<Uuid> = match final_filing {
            Some(f) => named(f.latest().2, self.companies.iter().copied())
                .into_iter()
                .map(|l| l.company)
                .filter(|c| *c != self.tg.parent && !c.is_nil())
                .collect(),
            None => {
                let mut out: Vec<Uuid> = self
                    .companies
                    .iter()
                    .copied()
                    .filter(|c| *c != self.tg.parent && self.tg.since(*c).is_some_and(|s| s <= until))
                    .collect();
                for (&c, on_str) in &self.tg.ceased_members {
                    if c != self.tg.parent && !out.contains(&c) && v::parse_date(on_str).is_some_and(|s| s <= until) {
                        out.push(c);
                    }
                }
                out
            }
        };
        let sub_left = |c: Uuid| -> bool {
            let view = Membership { company: c, companies: self.companies.clone(), tg: self.tg.clone() };
            let Some(since) = view
                .stay_start(until)
                .or_else(|| self.tg.ceased_members.get(&c).and_then(|s| v::parse_date(s)).filter(|s| *s <= until))
                .or_else(|| self.tg.since(c).filter(|s| *s <= until))
            else {
                return false;
            };
            let own = match self.tg.effective_pre_grouping(c, &self.companies, since, until) {
                Some(amount) => Some(amount),
                None => self.tg.stay_declared(c, &self.companies, since),
            };
            own.is_some_and(|a| a > Decimal::ZERO)
        };
        let affected = if self.company == self.tg.parent {
            subs.into_iter().any(sub_left)
        } else {
            subs.contains(&self.company) && sub_left(self.company)
        };
        affected.then(|| until.to_string())
    }
}

/// The Tax Group whose return covers the company's Tax Period `start`..`end`, none when the company's own return does: the
/// single rule for which return a company's period is in. A Tax Group is one Taxable Person whose Parent files its
/// returns (Art. 40(4)-(5)), so a period of one of the company's stays in a group is the group's: a group return marked
/// filed with the company in it (an earlier stay of one admitted again too), or its stay now: from its first day in the
/// group (a later joiner's joining day) to the group's end, or once taken out, from the first day of its last stay to
/// the day before the one the user gave ([`first_days_outside`]), else its last return filed with the group. The periods
/// before its first stay, between two stays and after its last one are its own. A group recorded later (retroactively)
/// covers its periods from then on, whatever the company's own returns of them say.
pub(crate) fn covering(groups: &[Membership], start: Date, end: Date) -> Option<&Membership> {
    groups.iter().find(|g| g.in_stay(start, end))
}

/// The Tax Groups the company is or was a member of, as it keeps them, optionally excluding `exclude_group`.
pub(crate) async fn memberships_on<'e, E: sqlx::PgExecutor<'e>>(
    conn: E,
    ctx: &CompanyCtx,
    exclude_group: Option<Uuid>,
) -> AppResult<Vec<Membership>> {
    let rows: Vec<(Uuid, Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT id, group_id, data FROM tax_group_records WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_all(conn)
            .await?;
    let mut out = Vec::new();
    for (id, group_id, data) in rows {
        if exclude_group == Some(group_id) {
            continue;
        }
        let g: consolidation::GroupData = crate::company::open_doc(&ctx.dek, "tax_group_records", id, &data)?;
        if let Some(tg) = g.tax_group {
            out.push(Membership { company: ctx.id, companies: g.companies, tg });
        }
    }
    Ok(out)
}

/// The Tax Groups the company is or was a member of, as it keeps them.
pub(crate) async fn memberships(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Membership>> {
    memberships_on(&st.db, ctx, None).await
}

/// The day after the last year a group return names the company for, of those marked filed before the posting rules of
/// `ledger::Rules::credited`: returns filed under them carry `GroupFiling::tp_by_document`.
pub(crate) async fn filed_before_credited(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Date>> {
    let mut last = None;
    for m in memberships(st, ctx).await? {
        let of_company = |f: &&GroupFiling| {
            named(f.latest().2, m.companies.iter().copied()).iter().any(|l| l.company == ctx.id) && !f.tp_by_document
        };
        last = last.max(m.tg.filed.iter().filter(of_company).filter_map(|f| v::parse_date(&f.end)).max());
    }
    Ok(last.and_then(Date::next_day))
}

/// Whether two inclusive date intervals overlap (`None` end means open-ended).
fn stays_overlap((s1, e1): (Date, Option<Date>), (s2, e2): (Date, Option<Date>)) -> bool {
    e1.is_none_or(|e1| s2 <= e1) && e2.is_none_or(|e2| s1 <= e2)
}

/// Every date interval during which `company` belongs to (or has a filed return in) `tg`.
fn member_intervals(tg: &TaxGroup, company: Uuid, companies: &[Uuid]) -> Vec<(Date, Option<Date>)> {
    let mut intervals = tg.stays_of(company, companies);
    for f in
        tg.filed.iter().filter(|f| named(f.latest().2, companies.iter().copied()).iter().any(|l| l.company == company))
    {
        if let (Some(s), Some(e)) = (v::parse_date(&f.start), v::parse_date(&f.end))
            && !intervals.iter().any(|(os, oe)| *os <= s && oe.is_none_or(|u| e <= u))
        {
            intervals.push((s, Some(e)));
        }
    }
    intervals
}

/// Rejects enrolling or updating `ctx.id` in Tax Group `group_id` when its dates overlap any other Tax Group
/// the company belongs to (or has filed returns in).
pub(crate) async fn check_no_overlap_on<'e, E: sqlx::PgExecutor<'e>>(
    conn: E,
    ctx: &CompanyCtx,
    group_id: Uuid,
    tg: &TaxGroup,
    companies: &[Uuid],
) -> AppResult<()> {
    let proposed = member_intervals(tg, ctx.id, companies);
    if proposed.is_empty() {
        return Ok(());
    }
    for other in memberships_on(conn, ctx, Some(group_id)).await? {
        let existing = member_intervals(&other.tg, ctx.id, &other.companies);
        if proposed.iter().any(|p| existing.iter().any(|x| stays_overlap(*p, *x))) {
            return Err(AppError::conflict(
                "tax_group_overlap",
                "A company cannot belong to two Tax Groups for overlapping periods",
            ));
        }
    }
    Ok(())
}

/// Rejects enrolling or updating a Tax Group when any member overlaps another Tax Group for any date.
pub(crate) async fn check_no_overlap(
    st: &AppState,
    auth: &Auth,
    group_id: Uuid,
    g: &consolidation::GroupData,
) -> AppResult<()> {
    let Some(tg) = g.tax_group.as_ref() else { return Ok(()) };
    for &c in &g.companies {
        let ctx = CompanyCtx::load(st, auth.clone(), c).await?;
        check_no_overlap_on(&st.db, &ctx, group_id, tg, &g.companies).await?;
    }
    Ok(())
}

/// The Tax Group of a consolidation group: its members are the group's companies.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct TaxGroup {
    /// The Parent, which represents the group and files its return (Art. 40(4)-(5)).
    pub parent: Uuid,
    /// First day of the group's first Tax Period, a Tax Period start of the Parent (Art. 41(1)).
    pub effective_from: String,
    /// Last day of its last Tax Period, when the group ended or a member left.
    pub effective_to: Option<String>,
    /// Subsidiary → the lowest of the share capital, voting rights and profit / net asset
    /// entitlement the Parent holds directly or indirectly, in percent, as declared (Art. 40(1)(b)-(d)).
    pub ownership: BTreeMap<Uuid, Decimal>,
    /// First day of a later subsidiary's FTA-approved membership (Arts. 40(9), 41).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub joined_on: BTreeMap<Uuid, String>,
    /// A company taken out of the group → its first day in it, kept as it left ([`keep_left`]; set by the app only).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub left: BTreeMap<Uuid, String>,
    /// Subsidiaries removed after `effective_to` passed while the final period was unfiled: member → stay start date
    /// ([`keep_left`]; set by the app only). Consulted only by [`Membership::ceased_pre_grouping`].
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub ceased_members: BTreeMap<Uuid, String>,
    /// Completed stays of companies taken out of the group: member → `[(start, end), …]` ([`keep_left`]; set by the
    /// app only).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stays: BTreeMap<Uuid, Vec<(String, String)>>,
    /// Pre-grouping Tax Losses declared for a completed stay: member → `{ stay_start → amount }` ([`keep_left`]; set by
    /// the app only).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stay_pre_grouping: BTreeMap<Uuid, BTreeMap<String, Decimal>>,
    /// Declared ownership percentage for a completed stay: member → `{ stay_start → percent }` ([`keep_left`]; set by
    /// the app only).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stay_ownership: BTreeMap<Uuid, BTreeMap<String, Decimal>>,
    /// Member allocation order active when a completed stay ended: member → `{ stay_start → [members...] }`
    /// ([`keep_left`]; set by the app only; cleared in Subsidiary copies).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stay_orders: BTreeMap<Uuid, BTreeMap<String, Vec<Uuid>>>,
    /// Historical member order used to preserve pre-grouping loss allocation priority across departures (MD 301/2024
    /// Art. 7(3); set by the app only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub member_order: Vec<Uuid>,
    /// Pre-computed effective exit state per filed period (`period_start → ExitSnapshot`), maintained in the Parent's
    /// complete record and projected per Subsidiary in [`kept_by`] (CT Law Arts. 37, 42; MD 301/2024 Art. 7).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub exit_snapshots: BTreeMap<String, ExitSnapshot>,
    /// Member → its unused Tax Losses from before it joined, as declared (Art. 42(3)).
    pub pre_grouping_losses: BTreeMap<Uuid, Decimal>,
    /// Companies that left the group and stay in one Qualifying Group with it (75%, Art. 26(2)), as the user confirmed:
    /// the gains on assets moved with them stay out of its income (MD 301/2024 Art. 11(1)). Sent without it, the answers
    /// stay as they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relief_kept: Option<Vec<Uuid>>,
    /// The Tax Group's own Art. 20(3) election, distinct from every member's prior decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realisation: Option<corporate_tax::Realisation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub realisation_history: Vec<corporate_tax::Realisation>,
    /// The group returns marked filed, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub filed: Vec<GroupFiling>,
}

impl TaxGroup {
    fn joined(&self, id: Uuid) -> Option<Date> {
        self.joined_on.get(&id).and_then(|d| v::parse_date(d))
    }

    fn active(&self, id: Uuid, start: Date) -> bool {
        self.joined(id).is_none_or(|d| d <= start)
    }

    /// The member's first day in the group: its start, or a later subsidiary's joining day.
    fn since(&self, id: Uuid) -> Option<Date> {
        v::parse_date(&self.effective_from).max(self.joined(id))
    }

    /// The earliest first day outside the group `id`, one of `companies`, can have: the day after its last return marked
    /// filed with it, else its first day in it.
    fn free_from(&self, id: Uuid, companies: &[Uuid]) -> Option<Date> {
        let since = self.since(id)?;
        let with_it = |f: &&GroupFiling| {
            named(f.latest().2, companies.iter().copied()).iter().any(|l| l.company == id)
                && v::parse_date(&f.start) >= Some(since)
        };
        let filed_to = self.filed.iter().filter(with_it).filter_map(|f| v::parse_date(&f.end)).max();
        filed_to.and_then(Date::next_day).or(Some(since))
    }

    /// The group's `effective_from` and optional `effective_to` dates.
    fn bounds(&self) -> Option<(Date, Option<Date>)> {
        let from = v::parse_date(&self.effective_from)?;
        let to = self.effective_to.as_deref().and_then(v::parse_date);
        Some((from, to))
    }

    /// Completed stays kept for `id` in `stays`, clamped to `effective_from..=effective_to`.
    fn recorded_stays(&self, id: Uuid) -> Vec<(Date, Date)> {
        let Some((from, to)) = self.bounds() else { return Vec::new() };
        self.stays
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(|(s, e)| {
                let s = v::parse_date(s)?.max(from);
                let e = v::parse_date(e)?;
                let e = to.map_or(e, |t| e.min(t));
                (s <= e).then_some((s, e))
            })
            .collect()
    }

    /// All disjoint stays of `id` in the group, bounded by `effective_from..=effective_to`.
    /// Each entry is `(since, until)` where `until == None` only for an open-ended current stay.
    fn stays_of(&self, id: Uuid, companies: &[Uuid]) -> Vec<(Date, Option<Date>)> {
        let Some((from, to)) = self.bounds() else { return Vec::new() };
        let mut out: Vec<(Date, Option<Date>)> = Vec::new();
        if companies.contains(&id)
            && let Some(since) = self.since(id).map(|d| d.max(from))
            && to.is_none_or(|u| since <= u)
        {
            out.push((since, to));
        }
        for (s, e) in self.recorded_stays(id) {
            if !out.iter().any(|(os, oe)| *os == s && *oe == Some(e)) {
                out.push((s, Some(e)));
            }
        }
        let filed_with_id =
            |f: &&GroupFiling| named(f.latest().2, companies.iter().copied()).iter().any(|l| l.company == id);
        if !companies.contains(&id)
            && let Some(until) = self
                .filed
                .iter()
                .filter(filed_with_id)
                .filter_map(|f| v::parse_date(&f.end))
                .max()
                .map(|u| to.map_or(u, |t| u.min(t)))
        {
            let extra_since = match self.left.get(&id) {
                Some(on) => v::parse_date(on).map(|d| d.max(from)),
                None if id == self.parent || self.ownership.contains_key(&id) => {
                    self.since(id).map(|d| d.max(from)).filter(|since| {
                        out.iter().all(|(_, oe)| oe.is_some_and(|e| e < *since))
                            && self.filed.iter().filter(filed_with_id).any(|f| v::parse_date(&f.start) >= Some(*since))
                    })
                }
                None => None,
            };
            if let Some(since) = extra_since
                && since <= until
                && !out.iter().any(|(os, oe)| *os <= since && oe.is_none_or(|u| until <= u))
            {
                out.push((since, Some(until)));
            }
        }
        // Cover any filed returns not already in a stay above as maximal contiguous runs (never bridging an unfiled
        // standalone gap between disjoint stays).
        let mut filed_periods: Vec<(Date, Date)> = self
            .filed
            .iter()
            .filter(filed_with_id)
            .filter_map(|f| Some((v::parse_date(&f.start)?.max(from), v::parse_date(&f.end)?)))
            .map(|(s, e)| (s, to.map_or(e, |t| e.min(t))))
            .filter(|(s, e)| s <= e)
            .collect();
        filed_periods.sort();
        let mut i = 0;
        while i < filed_periods.len() {
            let (s, mut e) = filed_periods[i];
            while i + 1 < filed_periods.len() && e.next_day() == Some(filed_periods[i + 1].0) {
                i += 1;
                e = filed_periods[i].1;
            }
            if !out.iter().any(|(os, oe)| *os <= s && oe.is_none_or(|u| e <= u)) {
                out.push((s, Some(e)));
            }
            i += 1;
        }
        out
    }

    /// The first day of `id`'s stay in the group covering Tax Period `start..=end`, none if `id` was not a member in
    /// that period.
    fn stay_of(&self, id: Uuid, companies: &[Uuid], start: Date, end: Date) -> Option<Date> {
        let (from, to) = self.bounds()?;
        if start < from || to.is_some_and(|t| end > t) {
            return None;
        }
        self.stays_of(id, companies)
            .into_iter()
            .find(|(s, e)| *s <= start && e.is_none_or(|u| end <= u))
            .map(|(s, _)| s)
    }

    /// Opening pre-grouping Tax Losses declared for `id`'s stay starting on `stay_start`: from `pre_grouping_losses`
    /// for a current member's current stay, from `stay_pre_grouping` for a completed stay, or for a legacy record while
    /// `id` is still out of `companies` from `pre_grouping_losses` if still present.
    fn stay_declared(&self, id: Uuid, companies: &[Uuid], stay_start: Date) -> Option<Decimal> {
        let from = v::parse_date(&self.effective_from);
        let current_start =
            companies.contains(&id).then(|| self.since(id)).flatten().map(|d| from.map_or(d, |f| d.max(f)));
        if current_start == Some(stay_start) {
            return Some(self.pre_grouping_losses.get(&id).copied().unwrap_or_default());
        }
        if let Some(amount) = self.stay_pre_grouping.get(&id).and_then(|m| m.get(&stay_start.to_string())).copied() {
            return Some(amount);
        }
        if !companies.contains(&id) {
            let left_matches = self.left.get(&id).and_then(|d| v::parse_date(d)).map(|d| from.map_or(d, |f| d.max(f)))
                == Some(stay_start);
            let single_stay_matches = !self.left.contains_key(&id)
                && self.recorded_stays(id).len() == 1
                && self.recorded_stays(id)[0].0 == stay_start;
            let restored_latest_matches = !self.left.contains_key(&id)
                && (id == self.parent || self.ownership.contains_key(&id))
                && self.since(id).map(|d| from.map_or(d, |f| d.max(f))) == Some(stay_start)
                && self.recorded_stays(id).iter().all(|(_, e)| *e < stay_start);
            if left_matches || single_stay_matches || restored_latest_matches {
                return self.pre_grouping_losses.get(&id).copied();
            }
        }
        None
    }

    /// Declared ownership percentage for `id`'s stay starting on `stay_start`.
    fn stay_ownership(&self, id: Uuid, companies: &[Uuid], stay_start: Date) -> Option<Decimal> {
        let from = v::parse_date(&self.effective_from);
        let current_start =
            companies.contains(&id).then(|| self.since(id)).flatten().map(|d| from.map_or(d, |f| d.max(f)));
        if current_start == Some(stay_start) {
            return self.ownership.get(&id).copied();
        }
        self.stay_ownership.get(&id).and_then(|m| m.get(&stay_start.to_string())).copied()
    }

    /// Filed returns naming `company` within `since..=until`, oldest first.
    fn stay_filings(&self, company: Uuid, companies: &[Uuid], since: Date, until: Date) -> Vec<&GroupFiling> {
        self.filed
            .iter()
            .filter(|f| {
                named(f.latest().2, companies.iter().copied()).iter().any(|l| l.company == company)
                    && v::parse_date(&f.start).is_some_and(|s| s >= since)
                    && v::parse_date(&f.end).is_some_and(|e| e <= until)
            })
            .collect()
    }

    /// Whether this record holds the Parent's full filed return results (as opposed to a Subsidiary copy whose `result`
    /// was cleared by [`kept_by`]).
    fn has_full_results(&self) -> bool {
        self.filed.iter().any(|f| f.latest().0.taxable_person)
    }

    /// Whether a pure chronological walk across `self.filed` is needed (due to a disclosure or stale provenance).
    fn needs_pure_walk(&self) -> bool {
        let filings: Vec<&GroupFiling> = self.filed.iter().collect();
        pure_walk_start(&filings, &filings, self.has_full_results()).is_some()
    }

    /// Whether `self.exit_snapshots` should be refreshed before saving membership/definition changes (whenever
    /// checkpoints exist so edits to accessible unfiled gaps are persisted before access is lost, or when missing
    /// snapshots need backfilling).
    pub(crate) fn needs_snapshot_refresh(&self) -> bool {
        !self.exit_snapshots.is_empty() || self.needs_pure_walk()
    }

    /// Selects the filing slice and starting index for a pure chronological exit walk covering `since..=until`.
    /// On the Parent's full record, walks `all_until` whenever any earlier disclosure or stale provenance exists in
    /// `all_until`, so pre-stay divergence and pre-stay unfiled gaps are handled consistently.
    fn pure_walk_slice(
        &self,
        since: Date,
        until: Date,
    ) -> Option<(Vec<&GroupFiling>, Vec<&GroupFiling>, Option<usize>)> {
        let all_until: Vec<&GroupFiling> =
            self.filed.iter().filter(|f| v::parse_date(&f.end).is_some_and(|e| e <= until)).collect();
        let stay_filings: Vec<&GroupFiling> =
            all_until.iter().copied().filter(|f| v::parse_date(&f.start).is_some_and(|s| s >= since)).collect();
        if stay_filings.is_empty() {
            return None;
        }
        let full = self.has_full_results();
        if full && let Some(s_idx) = pure_walk_start(&all_until, &all_until, true) {
            return Some((all_until.clone(), all_until, Some(s_idx)));
        }
        let s_idx = pure_walk_start(&stay_filings, &all_until, full);
        Some((stay_filings, all_until, s_idx))
    }

    /// Returns sorted, deduplicated indices in `filings[s_idx..]` that begin immediately after an unfiled gap
    /// (including adjacent gaps, missing predecessor keys in `prior_filings`, or a leading unfiled period whose
    /// book-derived snapshot diverges from `filings[s_idx]`).
    fn gap_after_indices(&self, filings: &[&GroupFiling], all_filed: &[&GroupFiling], s_idx: usize) -> Vec<usize> {
        if s_idx >= filings.len() {
            return Vec::new();
        }
        let mut gaps: Vec<usize> = Vec::new();
        for i in (s_idx + 1)..filings.len() {
            if v::parse_date(&filings[i - 1].end).and_then(Date::next_day) != v::parse_date(&filings[i].start) {
                gaps.push(i);
            }
        }
        for (offset, f) in filings[s_idx..].iter().enumerate() {
            let i = s_idx + offset;
            if let Some(inc_filings) = f.incorporated_filings() {
                let earlier = earlier_filings_of(all_filed, f);
                for k in inc_filings.keys() {
                    if !earlier.iter().any(|e| &e.start == k) {
                        let after_k = (s_idx..=i).find(|&j| filings[j].start.as_str() > k.as_str()).unwrap_or(i);
                        gaps.push(after_k);
                    }
                }
            }
        }
        let first = filings[s_idx];
        let leading_unfiled = v::parse_date(&first.start) > v::parse_date(&self.effective_from)
            && earlier_filings_of(all_filed, first).is_empty();
        if leading_unfiled
            && let Some(snap) = self.exit_snapshots.get(&first.start)
            && snapshot_differs_from_filing(snap, first)
        {
            gaps.push(s_idx);
        }
        gaps.sort_unstable();
        gaps.dedup();
        gaps
    }

    /// Returns the index in `filings` of the first filed period strictly after the last unfiled gap affecting
    /// `filings[s_idx..]` (including adjacent gaps, missing predecessor keys in `prior_filings`, or a leading unfiled
    /// period whose book-derived snapshot diverges from `filings[s_idx]`), or `None` if no unfiled gap exists.
    fn last_gap_after_idx(&self, filings: &[&GroupFiling], all_filed: &[&GroupFiling], s_idx: usize) -> Option<usize> {
        self.gap_after_indices(filings, all_filed, s_idx).into_iter().max()
    }

    /// Whether there is an unfiled gap inside the pure walk range of `self.filed`.
    fn has_unfiled_gap_in_walk(&self) -> bool {
        let filings: Vec<&GroupFiling> = self.filed.iter().collect();
        let Some(s_idx) = pure_walk_start(&filings, &filings, self.has_full_results()) else { return false };
        self.last_gap_after_idx(&filings, &filings, s_idx).is_some()
    }

    /// Whether there is an unfiled gap inside the pure walk range covering `since..=until`.
    #[cfg_attr(not(test), allow(dead_code))]
    fn has_unfiled_gap_in_stay(&self, since: Date, until: Date) -> bool {
        let Some((filings, all_until, Some(s_idx))) = self.pure_walk_slice(since, until) else { return false };
        self.last_gap_after_idx(&filings, &all_until, s_idx).is_some()
    }

    fn all_transition_ids(&self, companies: &[Uuid]) -> Vec<Uuid> {
        let mut ids = companies.to_vec();
        for c in self
            .member_order
            .iter()
            .copied()
            .chain(filed_with(self))
            .chain(self.stays.keys().copied())
            .chain(self.left.keys().copied())
        {
            if !ids.contains(&c) {
                ids.push(c);
            }
        }
        ids
    }

    fn apply_pure_stay_transitions(
        &self,
        walk: &mut ExitWalk,
        companies: &[Uuid],
        transition_ids: &[Uuid],
        f: &GroupFiling,
        prev_stays: &mut BTreeMap<Uuid, Option<Date>>,
    ) {
        if let Some((fs, fe)) = v::parse_date(&f.start).zip(v::parse_date(&f.end)) {
            let mut cur_stays = BTreeMap::new();
            for &id in transition_ids {
                let stay_start = self.stay_of(id, companies, fs, fe);
                cur_stays.insert(id, stay_start);
                let Some(stay_start) = stay_start else {
                    walk.pre_bal.remove(&id);
                    walk.member_changed.remove(&id);
                    continue;
                };
                if stay_start == fs || prev_stays.get(&id).copied().flatten() != Some(stay_start) {
                    walk.member_changed.remove(&id);
                    match self.stay_declared(id, companies, stay_start) {
                        Some(declared) => {
                            walk.pre_bal.insert(id, declared);
                        }
                        None => {
                            walk.pre_bal.remove(&id);
                        }
                    }
                }
            }
            *prev_stays = cur_stays;
        }
    }

    /// Pure chronological exit walk across filed returns within `since..=until`, used as a fallback when
    /// `exit_snapshots` has not been populated by the Parent's full computation.
    fn walk_exit_pure(&self, companies: &[Uuid], since: Date, until: Date) -> Option<ExitWalk> {
        let (filings, all_until, s_idx) = self.pure_walk_slice(since, until)?;
        let full = self.has_full_results();
        let mut walk = ExitWalk::default();
        let Some(s_idx) = s_idx else {
            walk.seed_from_filing(filings.last().expect("non-empty"), companies);
            return Some(walk);
        };
        let transition_ids = self.all_transition_ids(companies);
        walk.seed_from_filing(filings[s_idx], companies);
        let mut prev = filings[s_idx];
        let mut prev_stays: BTreeMap<Uuid, Option<Date>> = v::parse_date(&prev.start)
            .zip(v::parse_date(&prev.end))
            .map(|(ps, pe)| transition_ids.iter().map(|&id| (id, self.stay_of(id, companies, ps, pe))).collect())
            .unwrap_or_default();
        let mut has_unresolved = false;
        for f in &filings[s_idx + 1..] {
            self.apply_pure_stay_transitions(&mut walk, companies, &transition_ids, f, &mut prev_stays);
            let earlier_all = earlier_filings_of(&all_until, f);
            let prev_end = v::parse_date(&prev.end);
            let gap = prev_end.and_then(Date::next_day) != v::parse_date(&f.start);
            let verified_provenance = earlier_all.is_empty() || f.incorporated_filings().is_some();
            if !gap && incorporates_all_with(f, &earlier_all, full) && verified_provenance && !has_unresolved {
                walk.seed_from_filing(f, companies);
            } else {
                let skip_rd = if gap { walk_exit_gap(self, &mut walk, prev, f, companies) } else { false };
                walk.step_filed(f, companies, skip_rd);
            }
            has_unresolved = walk_diverged(&walk, f, companies);
            prev = f;
        }
        Some(walk)
    }

    /// Walks contiguous filed periods `filings[base_idx + 1..]` forward from a persisted snapshot `base_snap` at
    /// `filings[base_idx]` using the corrected shared 75% ceiling, flagging `filings[base_idx]` when `base_snap`
    /// predates [`EXIT_SNAPSHOT_VERSION`].
    fn walk_from_snapshot(
        &self,
        companies: &[Uuid],
        filings: &[&GroupFiling],
        base_idx: usize,
        base_snap: &ExitSnapshot,
    ) -> (ExitWalk, BTreeMap<String, ExitSnapshot>) {
        let base_f = filings[base_idx];
        let mut walk = ExitWalk {
            pre_bal: base_snap.pre_grouping.clone(),
            pool: base_snap.group_losses.clone(),
            interest: base_snap.group_interest.clone(),
            rd: base_snap.group_rd.clone(),
            member_changed: base_snap.member_losses_changed.clone(),
            group_losses_changed: base_snap.group_losses_changed.clone(),
            group_interest_changed: base_snap.group_interest_changed.clone(),
        };
        if base_snap.version < EXIT_SNAPSHOT_VERSION {
            push_unique(&mut walk.group_losses_changed, &base_f.start);
            for line in named(base_f.latest().2, companies.iter().copied()) {
                if !line.company.is_nil() {
                    push_unique(walk.member_changed.entry(line.company).or_default(), &base_f.start);
                }
            }
            for &id in base_snap.pre_grouping.keys() {
                push_unique(walk.member_changed.entry(id).or_default(), &base_f.start);
            }
        }
        let transition_ids = self.all_transition_ids(companies);
        let mut prev_stays: BTreeMap<Uuid, Option<Date>> = v::parse_date(&base_f.start)
            .zip(v::parse_date(&base_f.end))
            .map(|(ps, pe)| transition_ids.iter().map(|&id| (id, self.stay_of(id, companies, ps, pe))).collect())
            .unwrap_or_default();
        let mut updated = BTreeMap::new();
        for f in &filings[base_idx + 1..] {
            self.apply_pure_stay_transitions(&mut walk, companies, &transition_ids, f, &mut prev_stays);
            walk.step_filed(f, companies, false);
            let lines = named(f.latest().2, companies.iter().copied());
            if base_snap.version < EXIT_SNAPSHOT_VERSION {
                push_unique(&mut walk.group_losses_changed, &base_f.start);
                for line in &lines {
                    if !line.company.is_nil() {
                        push_unique(walk.member_changed.entry(line.company).or_default(), &base_f.start);
                    }
                }
            }
            let mut snap = walk.snapshot(&lines);
            snap.version = base_snap.version.min(EXIT_SNAPSHOT_VERSION);
            updated.insert(f.start.clone(), snap);
        }
        (walk, updated)
    }

    /// Walks a contiguous gap-free prefix `filings[s_idx..seg_end]` purely from `filings[s_idx]`, producing
    /// current-version snapshots while preserving any existing `replay` checkpoint on each period.
    fn walk_pure_prefix(
        &self,
        companies: &[Uuid],
        filings: &[&GroupFiling],
        s_idx: usize,
        seg_end: usize,
    ) -> BTreeMap<String, ExitSnapshot> {
        let full = self.has_full_results();
        let transition_ids = self.all_transition_ids(companies);
        let mut walk = ExitWalk::default();
        let mut snapshots = BTreeMap::new();
        walk.seed_from_filing(filings[s_idx], companies);
        let first_lines = named(filings[s_idx].latest().2, companies.iter().copied());
        snapshots.insert(filings[s_idx].start.clone(), walk.snapshot(&first_lines));
        let first = filings[s_idx];
        let mut prev_stays: BTreeMap<Uuid, Option<Date>> = v::parse_date(&first.start)
            .zip(v::parse_date(&first.end))
            .map(|(ps, pe)| transition_ids.iter().map(|&id| (id, self.stay_of(id, companies, ps, pe))).collect())
            .unwrap_or_default();
        let mut has_unresolved = false;
        for (offset, f) in filings[(s_idx + 1)..seg_end].iter().enumerate() {
            let idx = s_idx + 1 + offset;
            self.apply_pure_stay_transitions(&mut walk, companies, &transition_ids, f, &mut prev_stays);
            let verified_provenance = idx == 0 || f.incorporated_filings().is_some();
            if incorporates_all_with(f, &filings[..idx], full) && verified_provenance && !has_unresolved {
                walk.seed_from_filing(f, companies);
            } else {
                walk.step_filed(f, companies, false);
            }
            has_unresolved = walk_diverged(&walk, f, companies);
            let lines = named(f.latest().2, companies.iter().copied());
            snapshots.insert(f.start.clone(), walk.snapshot(&lines));
        }
        snapshots
    }

    /// Reconstructs every recoverable contiguous gap-free segment in `self.filed[s_idx..]` that still holds a
    /// `version < EXIT_SNAPSHOT_VERSION` snapshot — both any initial gap-free prefix before the first gap and every
    /// subsequent contiguous segment after a gap — preserving existing ordinary-replay checkpoints.
    fn reconstruct_recoverable_segments(&mut self, companies: &[Uuid]) {
        let filings: Vec<&GroupFiling> = self.filed.iter().collect();
        let Some(s_idx) = pure_walk_start(&filings, &filings, self.has_full_results()) else { return };
        let gaps = self.gap_after_indices(&filings, &filings, s_idx);
        let needs_repair = |slice: &[&GroupFiling]| {
            slice.iter().any(|f| self.exit_snapshots.get(&f.start).is_none_or(|s| s.version < EXIT_SNAPSHOT_VERSION))
        };
        let mut updates: BTreeMap<String, ExitSnapshot> = BTreeMap::new();
        let prefix_end = gaps.first().copied().unwrap_or(filings.len());
        if prefix_end > s_idx && needs_repair(&filings[s_idx..prefix_end]) {
            updates.extend(self.walk_pure_prefix(companies, &filings, s_idx, prefix_end));
        }
        for (g_idx, &seg_start) in gaps.iter().enumerate() {
            let seg_end = gaps.get(g_idx + 1).copied().unwrap_or(filings.len());
            if seg_start + 1 < seg_end
                && needs_repair(&filings[(seg_start + 1)..seg_end])
                && let Some(base_snap) = self.exit_snapshots.get(&filings[seg_start].start)
            {
                let (_, updated) = self.walk_from_snapshot(companies, &filings[..seg_end], seg_start, base_snap);
                updates.extend(updated);
            }
        }
        for (k, mut snap) in updates {
            snap.replay = self.exit_snapshots.get(&k).and_then(|old| old.replay.clone());
            self.exit_snapshots.insert(k, snap);
        }
    }

    /// Backfills `exit_snapshots` purely from the stored filed returns when a full book-based refresh cannot run.
    fn backfill_exit_snapshots_pure(&mut self, companies: &[Uuid]) {
        let filings: Vec<&GroupFiling> = self.filed.iter().collect();
        let full = self.has_full_results();
        let Some(s_idx) = pure_walk_start(&filings, &filings, full) else {
            return;
        };
        let transition_ids = self.all_transition_ids(companies);
        let mut walk = ExitWalk::default();
        let mut snapshots = BTreeMap::new();
        walk.seed_from_filing(filings[s_idx], companies);
        let first_lines = named(filings[s_idx].latest().2, companies.iter().copied());
        snapshots.insert(filings[s_idx].start.clone(), walk.snapshot(&first_lines));
        let mut prev = filings[s_idx];
        let mut prev_stays: BTreeMap<Uuid, Option<Date>> = v::parse_date(&prev.start)
            .zip(v::parse_date(&prev.end))
            .map(|(ps, pe)| transition_ids.iter().map(|&id| (id, self.stay_of(id, companies, ps, pe))).collect())
            .unwrap_or_default();
        let mut has_unresolved = false;
        for (offset, f) in filings[s_idx + 1..].iter().enumerate() {
            let idx = s_idx + 1 + offset;
            self.apply_pure_stay_transitions(&mut walk, companies, &transition_ids, f, &mut prev_stays);
            let prev_end = v::parse_date(&prev.end);
            let gap = prev_end.and_then(Date::next_day) != v::parse_date(&f.start);
            let verified_provenance = idx == 0 || f.incorporated_filings().is_some();
            if !gap && incorporates_all_with(f, &filings[..idx], full) && verified_provenance && !has_unresolved {
                walk.seed_from_filing(f, companies);
            } else {
                let skip_rd = if gap { walk_exit_gap(self, &mut walk, prev, f, companies) } else { false };
                walk.step_filed(f, companies, skip_rd);
            }
            has_unresolved = walk_diverged(&walk, f, companies);
            let lines = named(f.latest().2, companies.iter().copied());
            snapshots.insert(f.start.clone(), walk.snapshot(&lines));
            prev = f;
        }
        self.exit_snapshots = snapshots;
    }

    /// Effective unused pre-grouping Tax Losses of `company` at the end of its stay `since..=until`, propagating any
    /// voluntary disclosure on an earlier filed return of that stay through subsequent filed returns' usage, required
    /// absorption, continuity answers and intervening unfiled periods (CT Law Arts. 37, 42; MD 301/2024 Arts. 7-8).
    /// Also returns later filed periods whose losses no longer match what reached them.
    fn effective_pre_grouping_checked(
        &self,
        company: Uuid,
        companies: &[Uuid],
        since: Date,
        until: Date,
    ) -> Option<(Decimal, Vec<String>)> {
        let filings = self.stay_filings(company, companies, since, until);
        let last = *filings.last()?;
        if let Some(snap) = self.exit_snapshots.get(&last.start) {
            if snap.version >= EXIT_SNAPSHOT_VERSION
                && let Some(&bal) = snap.pre_grouping.get(&company)
            {
                let changed = snap.member_losses_changed.get(&company).cloned().unwrap_or_default();
                return Some((bal, changed));
            }
            if !self.has_full_results()
                && let Some(&bal) = snap.pre_grouping.get(&company)
            {
                let mut changed = snap.member_losses_changed.get(&company).cloned().unwrap_or_default();
                push_unique(&mut changed, &last.start);
                return Some((bal, changed));
            }
            if self.has_full_results()
                && let Some((walk_filings, all_until, Some(s_idx))) = self.pure_walk_slice(since, until)
                && let Some(target_idx) = walk_filings.iter().position(|f| f.start == last.start)
                && s_idx <= target_idx
                && let Some(gap_after_idx) = self.last_gap_after_idx(&walk_filings[..=target_idx], &all_until, s_idx)
            {
                if gap_after_idx < target_idx
                    && let Some(base_snap) = self.exit_snapshots.get(&walk_filings[gap_after_idx].start)
                {
                    let (walk, _) =
                        self.walk_from_snapshot(companies, &walk_filings[..=target_idx], gap_after_idx, base_snap);
                    let bal = walk
                        .pre_bal
                        .get(&company)
                        .copied()
                        .unwrap_or_else(|| last.latest().1.get(&company).copied().unwrap_or_default());
                    let changed = walk.member_changed.get(&company).cloned().unwrap_or_default();
                    return Some((bal, changed));
                }
                if let Some(&bal) = snap.pre_grouping.get(&company) {
                    let mut changed = snap.member_losses_changed.get(&company).cloned().unwrap_or_default();
                    push_unique(&mut changed, &last.start);
                    return Some((bal, changed));
                }
            }
        }
        let walk = self.walk_exit_pure(companies, since, until)?;
        let bal = walk
            .pre_bal
            .get(&company)
            .copied()
            .unwrap_or_else(|| last.latest().1.get(&company).copied().unwrap_or_default());
        let changed = walk.member_changed.get(&company).cloned().unwrap_or_default();
        Some((bal, changed))
    }

    fn effective_pre_grouping(&self, company: Uuid, companies: &[Uuid], since: Date, until: Date) -> Option<Decimal> {
        self.effective_pre_grouping_checked(company, companies, since, until).map(|(bal, _)| bal)
    }

    /// Effective group-level Tax Losses, disallowed interest and R&D credits at the end of `since..=until` (for the
    /// Parent on cessation, Art. 42(7)(a)), propagating any voluntary disclosure through subsequent filed returns and
    /// accounting for intervening unfiled periods and shared 75% required loss absorption.
    #[allow(clippy::type_complexity)]
    fn effective_group_carry_checked(
        &self,
        companies: &[Uuid],
        since: Date,
        until: Date,
    ) -> Option<(Vec<LossBlock>, Vec<InterestBlock>, corporate_tax::RdCarry, Vec<String>, Vec<String>)> {
        let filings = self.stay_filings(self.parent, companies, since, until);
        let last = *filings.last()?;
        if let Some(snap) = self.exit_snapshots.get(&last.start) {
            if snap.version >= EXIT_SNAPSHOT_VERSION {
                return Some((
                    snap.group_losses.clone(),
                    snap.group_interest.clone(),
                    snap.group_rd.clone(),
                    snap.group_losses_changed.clone(),
                    snap.group_interest_changed.clone(),
                ));
            }
            if !self.has_full_results() {
                let mut lc = snap.group_losses_changed.clone();
                push_unique(&mut lc, &last.start);
                return Some((
                    snap.group_losses.clone(),
                    snap.group_interest.clone(),
                    snap.group_rd.clone(),
                    lc,
                    snap.group_interest_changed.clone(),
                ));
            }
            if let Some((walk_filings, all_until, Some(s_idx))) = self.pure_walk_slice(since, until)
                && let Some(target_idx) = walk_filings.iter().position(|f| f.start == last.start)
                && s_idx <= target_idx
                && let Some(gap_after_idx) = self.last_gap_after_idx(&walk_filings[..=target_idx], &all_until, s_idx)
            {
                if gap_after_idx < target_idx
                    && let Some(base_snap) = self.exit_snapshots.get(&walk_filings[gap_after_idx].start)
                {
                    let (walk, _) =
                        self.walk_from_snapshot(companies, &walk_filings[..=target_idx], gap_after_idx, base_snap);
                    return Some((
                        walk.pool,
                        walk.interest,
                        walk.rd,
                        walk.group_losses_changed,
                        walk.group_interest_changed,
                    ));
                }
                let mut lc = snap.group_losses_changed.clone();
                push_unique(&mut lc, &last.start);
                return Some((
                    snap.group_losses.clone(),
                    snap.group_interest.clone(),
                    snap.group_rd.clone(),
                    lc,
                    snap.group_interest_changed.clone(),
                ));
            }
        }
        let walk = self.walk_exit_pure(companies, since, until)?;
        Some((walk.pool, walk.interest, walk.rd, walk.group_losses_changed, walk.group_interest_changed))
    }

    /// Companies not currently in `companies` whose recorded stay covers at least one period in `periods`, in
    /// preserved historical order (never UUID-sorted).
    fn historical_members(&self, companies: &[Uuid], periods: &[Period]) -> Vec<Uuid> {
        let mut candidates = Vec::new();
        for c in self
            .member_order
            .iter()
            .copied()
            .chain(filed_with(self))
            .chain(self.stays.keys().copied())
            .chain(self.left.keys().copied())
        {
            if !companies.contains(&c) && !candidates.contains(&c) {
                candidates.push(c);
            }
        }
        candidates
            .into_iter()
            .filter(|c| periods.iter().any(|p| self.stay_of(*c, companies, p.start, p.end).is_some()))
            .collect()
    }

    /// Orders `ids` participating in period `start..=end`: uses current `companies` order when every participant is in
    /// its current stay, and otherwise ranks candidate historical orders by matching stay coverage first (exact filed
    /// return, then highest stay-identity coverage across `stay_orders` → closest filed return → `member_order` →
    /// `companies`) so a partial `stay_orders` entry never demotes omitted participants and an earlier-stay filing
    /// never overrides a later-stay allocation order (MD 301/2024 Art. 7(3)).
    fn ordered_member_ids(&self, companies: &[Uuid], ids: &[Uuid], start: Date, end: Date) -> Vec<Uuid> {
        let from = v::parse_date(&self.effective_from);
        let target_stays: HashMap<Uuid, Option<Date>> =
            ids.iter().map(|&id| (id, self.stay_of(id, companies, start, end))).collect();
        let all_current_stay = ids.iter().all(|id| {
            companies.contains(id)
                && target_stays.get(id).copied().flatten() == self.since(*id).map(|d| from.map_or(d, |f| d.max(f)))
        });
        let mut ref_order: Vec<Uuid> = Vec::new();
        if all_current_stay {
            ref_order.extend_from_slice(companies);
        } else {
            if let Some(exact) = self.filed.iter().find(|f| v::parse_date(&f.start) == Some(start)) {
                for l in named(exact.latest().2, companies.iter().copied()) {
                    if !l.company.is_nil() && !ref_order.contains(&l.company) {
                        ref_order.push(l.company);
                    }
                }
            }
            let stay_at = |id: Uuid, d: Date| -> Option<Date> {
                self.stays_of(id, companies)
                    .into_iter()
                    .find(|(s, e)| *s <= d && e.is_none_or(|u| d <= u))
                    .map(|(s, _)| s)
            };
            let earliest_stays: HashMap<Uuid, Option<Date>> =
                ids.iter().map(|&id| (id, self.stays_of(id, companies).into_iter().map(|(s, _)| s).min())).collect();
            let mut candidates: Vec<(usize, u8, usize, i64, Vec<Uuid>)> = Vec::new();
            for id in ids {
                if let Some((s, e)) = self.recorded_stays(*id).into_iter().find(|(s, e)| *s <= start && end <= *e)
                    && let Some(order) = self.stay_orders.get(id).and_then(|m| m.get(&s.to_string()))
                {
                    let uuid_overlap = ids.iter().filter(|x| order.contains(x)).count();
                    let stay_overlap = ids
                        .iter()
                        .filter(|x| {
                            order.contains(x)
                                && target_stays.get(x).copied().flatten().is_some_and(|ts| stay_at(**x, e) == Some(ts))
                        })
                        .count();
                    candidates.push((stay_overlap, 3, uuid_overlap, -(e.to_julian_day() as i64), order.clone()));
                }
            }
            for f in &self.filed {
                let ls: Vec<Uuid> = named(f.latest().2, companies.iter().copied())
                    .into_iter()
                    .map(|l| l.company)
                    .filter(|c| !c.is_nil())
                    .collect();
                let f_bounds = v::parse_date(&f.start).zip(v::parse_date(&f.end));
                let uuid_overlap = ids.iter().filter(|id| ls.contains(id)).count();
                let stay_overlap = match f_bounds {
                    Some((fs, fe)) => ids
                        .iter()
                        .filter(|id| {
                            ls.contains(id)
                                && target_stays
                                    .get(id)
                                    .copied()
                                    .flatten()
                                    .is_some_and(|ts| self.stay_of(**id, companies, fs, fe) == Some(ts))
                        })
                        .count(),
                    None => 0,
                };
                let dist = v::parse_date(&f.start)
                    .map_or(i64::MAX, |fs| (fs.to_julian_day() as i64 - start.to_julian_day() as i64).abs());
                candidates.push((stay_overlap, 2, uuid_overlap, -dist, ls));
            }
            if !self.member_order.is_empty() {
                let uuid_overlap = ids.iter().filter(|id| self.member_order.contains(id)).count();
                let stay_overlap = ids
                    .iter()
                    .filter(|id| {
                        self.member_order.contains(id)
                            && target_stays.get(id).copied().flatten().is_some()
                            && earliest_stays.get(id) == target_stays.get(id)
                    })
                    .count();
                candidates.push((stay_overlap, 1, uuid_overlap, 0, self.member_order.clone()));
            }
            let comp_uuid_overlap = ids.iter().filter(|id| companies.contains(id)).count();
            let comp_stay_overlap = ids
                .iter()
                .filter(|id| {
                    companies.contains(id)
                        && target_stays
                            .get(id)
                            .copied()
                            .flatten()
                            .is_some_and(|ts| self.since(**id).map(|d| from.map_or(d, |f| d.max(f))) == Some(ts))
                })
                .count();
            candidates.push((comp_stay_overlap, 0, comp_uuid_overlap, 0, companies.to_vec()));
            candidates.sort_by_key(|a| std::cmp::Reverse((a.0, a.1, a.2, a.3)));
            for (_, _, _, _, ord) in candidates {
                for c in ord {
                    if !ref_order.contains(&c) {
                        ref_order.push(c);
                    }
                }
            }
        }
        let mut out = ids.to_vec();
        out.sort_by_key(|id| ref_order.iter().position(|c| c == id).unwrap_or(usize::MAX));
        out
    }
}

/// Current schema version for [`ExitSnapshot`]. Older unversioned (`0`) snapshots may predate the shared 75% ceiling
/// cap or ordinary-replay checkpoint fields and are refreshed whenever books or full Parent filings permit.
pub const EXIT_SNAPSHOT_VERSION: u8 = 2;

/// Current validation version for [`ReplayCheckpoint`]. Older checkpoints (`version < 2`) may predate per-member
/// mandatory ceiling validation or cumulative SBR blocker tracking and are migrated on restore or refreshed when books
/// are accessible.
pub const REPLAY_CHECKPOINT_VERSION: u8 = 2;

/// Pre-computed ordinary-replay state after a filed group period (preserving recorded loss consumption and cumulative
/// SBR revenue history across intervening unfiled periods), stored on the Parent's record only (cleared in [`kept_by`])
/// so later periods compute identically even when a former Subsidiary from an earlier unfiled gap is unavailable.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct ReplayCheckpoint {
    #[serde(default)]
    pub version: u8,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub balances: BTreeMap<Uuid, Decimal>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pool: Vec<LossBlock>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub interest: Vec<InterestBlock>,
    #[serde(skip_serializing_if = "corporate_tax::RdCarry::is_empty")]
    pub rd: corporate_tax::RdCarry,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prior: Vec<PriorPeriod>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sbr_prior_above_limit: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
}

/// Pre-computed effective exit state after a filed group period, computed in the Parent's complete record and projected
/// per Subsidiary in [`kept_by`] so Subsidiary backups never receive group totals or other members' figures.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct ExitSnapshot {
    #[serde(default)]
    pub version: u8,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub pre_grouping: BTreeMap<Uuid, Decimal>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub member_losses_changed: BTreeMap<Uuid, Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_losses: Vec<LossBlock>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_interest: Vec<InterestBlock>,
    #[serde(skip_serializing_if = "corporate_tax::RdCarry::is_empty")]
    pub group_rd: corporate_tax::RdCarry,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_losses_changed: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub group_interest_changed: Vec<String>,
    /// Ordinary-replay checkpoint after this filed period (Parent-only; cleared in [`kept_by`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<ReplayCheckpoint>,
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

fn snapshot_differs_from_filing(snap: &ExitSnapshot, f: &GroupFiling) -> bool {
    let (r, bal, _) = f.latest();
    snap.group_losses != r.losses_after
        || snap.group_interest != r.interest_after
        || snap.group_rd != r.rd_after
        || !snap.group_losses_changed.is_empty()
        || !snap.group_interest_changed.is_empty()
        || snap.member_losses_changed.values().any(|v| !v.is_empty())
        || snap.pre_grouping.iter().any(|(c, v)| bal.get(c).copied().unwrap_or_default() != *v)
        || bal.iter().any(|(c, v)| snap.pre_grouping.get(c).copied().unwrap_or_default() != *v)
}

fn uncovered_period_error() -> AppError {
    AppError::conflict(
        "tax_group_incomplete",
        "A skipped historical Tax Period cannot be reconstructed under the current tax calendar; restore the original tax calendar to recompute it",
    )
}

/// Returns the latest filed index in `all[start_idx..limit]` that acts as the boundary immediately after an unfiled
/// predecessor omitted by `periods()` (a chronological discontinuity at `i >= gap_from` where
/// `all[i - 1].end.next_day() != Some(all[i].start)`, a missing `prior_filings` key absent from `all[..i]` mapped to
/// the earliest filed period strictly after that missing key so later accessible gaps remain recomputable, or a leading
/// filed return after `effective_from` whose persisted snapshot already diverges from the filing).
fn last_uncovered_predecessor_idx(
    all: &[Period],
    tg: &TaxGroup,
    start_idx: usize,
    limit: usize,
    gap_from: usize,
) -> Option<usize> {
    let mut last: Option<usize> = None;
    let mut bump = |idx: usize| {
        last = Some(last.map_or(idx, |cur| cur.max(idx)));
    };
    let effective_from = v::parse_date(&tg.effective_from);
    for (i, p) in all.iter().enumerate().take(limit).skip(start_idx) {
        let Some(f) = filed_at(tg, p) else { continue };
        if i >= gap_from && i > 0 && all[i - 1].end.next_day() != Some(p.start) {
            bump(i);
        }
        if let Some(inc_filings) = f.incorporated_filings() {
            for k in inc_filings.keys() {
                if !all[..i].iter().any(|q| q.start.to_string() == *k) {
                    let after_k = (0..=i)
                        .find(|&j| all[j].start.to_string().as_str() > k.as_str() && filed_at(tg, &all[j]).is_some())
                        .unwrap_or(i);
                    bump(after_k);
                }
            }
        }
        if i == 0
            && v::parse_date(&f.start) > effective_from
            && tg.exit_snapshots.get(&f.start).is_some_and(|snap| snapshot_differs_from_filing(snap, f))
        {
            bump(0);
        }
    }
    last
}

fn prior_disclosure_counts(tg: &TaxGroup, before: Date) -> BTreeMap<String, usize> {
    tg.filed
        .iter()
        .filter(|f| v::parse_date(&f.end).is_some_and(|e| e < before) && !f.disclosures.is_empty())
        .map(|f| (f.start.clone(), f.disclosures.len()))
        .collect()
}

fn filing_fingerprint(f: &GroupFiling) -> String {
    let bytes = serde_json::to_vec(&(
        &f.start,
        &f.end,
        &f.filed_on,
        f.result.taxable_person,
        f.result.revenue,
        &f.result.losses_after,
        &f.result.interest_after,
        &f.result.rd_after,
        &f.balances,
    ))
    .unwrap_or_default();
    crate::crypto::b64u(&crate::crypto::sha256(&bytes)[..16])
}

fn prior_filing_fingerprints(tg: &TaxGroup, before: Date) -> BTreeMap<String, String> {
    tg.filed
        .iter()
        .filter(|f| v::parse_date(&f.end).is_some_and(|e| e < before))
        .map(|f| (f.start.clone(), filing_fingerprint(f)))
        .collect()
}

fn filing_latest_date(f: &GroupFiling) -> &str {
    f.disclosures.last().map(|d| d.submitted_on.as_str()).filter(|s| !s.is_empty()).unwrap_or(f.filed_on.as_str())
}

fn earlier_filings_of<'a>(all_filed: &[&'a GroupFiling], f: &GroupFiling) -> Vec<&'a GroupFiling> {
    all_filed
        .iter()
        .copied()
        .filter(|e| v::parse_date(&e.end).zip(v::parse_date(&f.start)).is_some_and(|(ee, fs)| ee < fs))
        .collect()
}

/// Invalidates downstream legacy filings (`prior_filings: None`) starting after `changed_start` when an earlier period
/// is filed or unfiled, preserving clean fingerprints for untouched periods strictly before `changed_start`. Returns
/// `true` if at least one legacy filing was stamped.
fn invalidate_legacy_prior(tg: &mut TaxGroup, changed_start: Date) -> bool {
    let changed_str = changed_start.to_string();
    let prior_clean: BTreeMap<String, String> = tg
        .filed
        .iter()
        .filter(|f| v::parse_date(&f.start).is_some_and(|s| s < changed_start))
        .map(|f| (f.start.clone(), filing_fingerprint(f)))
        .collect();
    let mut stamped = false;
    for f in &mut tg.filed {
        if v::parse_date(&f.start).is_some_and(|s| s > changed_start) && f.incorporated_filings().is_none() {
            let mut stale = prior_clean.clone();
            stale.insert(changed_str.clone(), String::new());
            if let Some(d) = f.disclosures.last_mut() {
                d.prior_filings = Some(stale);
            } else {
                f.prior_filings = Some(stale);
            }
            stamped = true;
        }
    }
    stamped
}

fn incorporates_all(f: &GroupFiling, earlier_filed: &[&GroupFiling]) -> bool {
    incorporates_all_with(f, earlier_filed, true)
}

fn incorporates_all_with(f: &GroupFiling, earlier_filed: &[&GroupFiling], check_legacy_dates: bool) -> bool {
    let inc = f.incorporated_disclosures();
    if !earlier_filed.iter().all(|e| e.disclosures.len() == inc.get(&e.start).copied().unwrap_or(0)) {
        return false;
    }
    match f.incorporated_filings() {
        Some(inc_filings) => {
            if inc_filings.len() != earlier_filed.len() {
                return false;
            }
            earlier_filed
                .iter()
                .all(|e| inc_filings.get(&e.start).map(String::as_str) == Some(filing_fingerprint(e).as_str()))
        }
        None if !check_legacy_dates => true,
        None => {
            // Legacy Parent filings have no fingerprint map. Reject if any earlier filing was created with
            // fingerprints after this legacy return, or was dated later than it.
            let f_date = filing_latest_date(f);
            earlier_filed.iter().all(|e| {
                let e_date = filing_latest_date(e);
                e.incorporated_filings().is_none() && (e_date.is_empty() || f_date.is_empty() || e_date <= f_date)
            })
        }
    }
}

/// Earliest index in `all_filed` where `f` disagrees with `earlier_all` on disclosures or filing fingerprints.
fn pure_earliest_disagreement(
    all_filed: &[&GroupFiling],
    f: &GroupFiling,
    earlier_all: &[&GroupFiling],
    check_legacy_dates: bool,
) -> Option<usize> {
    let pos_of = |start: &str| all_filed.iter().position(|x| x.start == start);
    let mut need: Option<usize> = None;
    let mut bump = |idx: usize| {
        need = Some(need.map_or(idx, |cur| cur.min(idx)));
    };
    let inc_disc = f.incorporated_disclosures();
    for e in earlier_all {
        if e.disclosures.len() != inc_disc.get(&e.start).copied().unwrap_or(0)
            && let Some(idx) = pos_of(&e.start)
        {
            bump(idx);
        }
    }
    match f.incorporated_filings() {
        Some(inc_filings) => {
            for e in earlier_all {
                if inc_filings.get(&e.start).map(String::as_str) != Some(filing_fingerprint(e).as_str())
                    && let Some(idx) = pos_of(&e.start)
                {
                    bump(idx);
                }
            }
            for k in inc_filings.keys() {
                if !earlier_all.iter().any(|e| &e.start == k) {
                    let before_k = all_filed
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, e)| e.start.as_str() < k.as_str())
                        .map_or(0, |(idx, _)| idx);
                    bump(before_k);
                }
            }
        }
        None if !check_legacy_dates => {}
        None => {
            let f_date = filing_latest_date(f);
            for e in earlier_all {
                let e_date = filing_latest_date(e);
                if (e.incorporated_filings().is_some() || (!e_date.is_empty() && !f_date.is_empty() && e_date > f_date))
                    && let Some(idx) = pos_of(&e.start)
                {
                    bump(idx);
                }
            }
        }
    }
    need
}

fn pure_walk_start(filings: &[&GroupFiling], all_filed: &[&GroupFiling], check_legacy_dates: bool) -> Option<usize> {
    let mut start = filings.iter().position(|f| !f.disclosures.is_empty());
    for f in filings {
        let earlier_all = earlier_filings_of(all_filed, f);
        if !incorporates_all_with(f, &earlier_all, check_legacy_dates) {
            let need = pure_earliest_disagreement(all_filed, f, &earlier_all, check_legacy_dates)
                .and_then(|all_idx| {
                    let target_start = &all_filed[all_idx].start;
                    filings.iter().position(|x| &x.start == target_start)
                })
                .unwrap_or(0);
            start = Some(start.map_or(need, |s| s.min(need)));
        }
    }
    start
}

/// Earliest period index in `all` where `f` disagrees with `seen` on disclosures or filing fingerprints.
fn earliest_disagreement(all: &[Period], f: &GroupFiling, seen: &[(usize, &GroupFiling)]) -> usize {
    let mut need: Option<usize> = None;
    let mut bump = |idx: usize| {
        need = Some(need.map_or(idx, |cur| cur.min(idx)));
    };
    let inc_disc = f.incorporated_disclosures();
    for &(ej, e) in seen {
        if e.disclosures.len() != inc_disc.get(&e.start).copied().unwrap_or(0) {
            bump(ej);
        }
    }
    match f.incorporated_filings() {
        Some(inc_filings) => {
            for &(ej, e) in seen {
                if inc_filings.get(&e.start).map(String::as_str) != Some(filing_fingerprint(e).as_str()) {
                    bump(ej);
                }
            }
            for k in inc_filings.keys() {
                if !seen.iter().any(|(_, e)| &e.start == k) {
                    let k_idx = all.iter().position(|q| q.start.to_string() == *k).unwrap_or(0);
                    let before_k = seen.iter().rev().find(|&&(ej, _)| ej < k_idx).map_or(0, |&(ej, _)| ej);
                    bump(before_k);
                }
            }
        }
        None => {
            let f_date = filing_latest_date(f);
            for &(ej, e) in seen {
                let e_date = filing_latest_date(e);
                if e.incorporated_filings().is_some() || (!e_date.is_empty() && !f_date.is_empty() && e_date > f_date) {
                    bump(ej);
                }
            }
        }
    }
    need.unwrap_or(0)
}

/// Earliest index in `all[..limit]` where a filed return has a disclosure or stale prior-filing provenance.
fn earliest_invalid_idx(all: &[Period], tg: &TaxGroup, limit: usize) -> Option<usize> {
    let mut seen: Vec<(usize, &GroupFiling)> = Vec::new();
    let mut start_idx: Option<usize> = None;
    for (i, p) in all.iter().enumerate().take(limit) {
        if let Some(f) = filed_at(tg, p) {
            if !f.disclosures.is_empty() {
                start_idx = Some(start_idx.map_or(i, |s| s.min(i)));
            }
            let earlier: Vec<&GroupFiling> = seen.iter().map(|(_, e)| *e).collect();
            if !incorporates_all(f, &earlier) {
                let need = earliest_disagreement(all, f, &seen);
                start_idx = Some(start_idx.map_or(need, |s| s.min(need)));
            }
            seen.push((i, f));
        }
    }
    start_idx
}

fn walk_diverged(walk: &ExitWalk, f: &GroupFiling, companies: &[Uuid]) -> bool {
    let mut raw = ExitWalk::default();
    raw.seed_from_filing(f, companies);
    !walk.is_clean()
        || walk.pre_bal != raw.pre_bal
        || walk.pool != raw.pool
        || walk.interest != raw.interest
        || walk.rd != raw.rd
}

/// Reconciles an unfiled gap between `prev` and `f` in the pure fallback walk. Returns `true` when `walk.rd` was
/// imported directly from `f`'s closing R&D balance so `step_filed` must skip applying `rd_through` a second time.
fn walk_exit_gap(tg: &TaxGroup, walk: &mut ExitWalk, prev: &GroupFiling, f: &GroupFiling, companies: &[Uuid]) -> bool {
    let prev_end = v::parse_date(&prev.end);
    let f_bounds = v::parse_date(&f.start).zip(v::parse_date(&f.end));
    let prev_count = f.incorporated_disclosures().get(&prev.start).copied().unwrap_or(0);
    let (prev_base_r, prev_base_bal, _) = prev.at(prev_count);
    let (f_latest_r, _, f_latest_lines) = f.latest();
    let latest_lines = named(f_latest_lines, companies.iter().copied());
    for line in &latest_lines {
        let f_opened = line.pre_grouping_available;
        let stay_start = f_bounds.and_then(|(fs, fe)| tg.stay_of(line.company, companies, fs, fe));
        let joined_after_prev = prev_end.zip(stay_start).is_some_and(|(pe, ss)| ss > pe);
        let prev_orig = if joined_after_prev {
            stay_start.and_then(|ss| tg.stay_declared(line.company, companies, ss)).unwrap_or(f_opened)
        } else {
            prev_base_bal.get(&line.company).copied().unwrap_or_default()
        };
        let bal = walk.pre_bal.entry(line.company).or_insert(prev_orig);
        if *bal == prev_orig {
            *bal = f_opened;
        } else {
            let consumed_in_gap = (prev_orig - f_opened).max(Decimal::ZERO);
            *bal = round2((*bal - consumed_in_gap).max(Decimal::ZERO));
            push_unique(walk.member_changed.entry(line.company).or_default(), &f.start);
            push_unique(&mut walk.group_losses_changed, &f.start);
        }
    }
    let mut skip_rd = false;
    if let Some(end) = v::parse_date(&f.end) {
        let prev_orig_pool = &prev_base_r.losses_after;
        let f_opened_pool = corporate_tax::brought_in(f_latest_r, end);
        if walk.pool == *prev_orig_pool {
            walk.pool = f_opened_pool;
        } else {
            let orig_sum: Decimal = prev_orig_pool.iter().map(|b| b.amount).sum();
            let kept_sum: Decimal =
                f_opened_pool.iter().filter(|b| prev_end.is_some_and(|pe| b.origin_end <= pe)).map(|b| b.amount).sum();
            deduct_pool_fifo(&mut walk.pool, (orig_sum - kept_sum).max(Decimal::ZERO));
            walk.pool.extend(f_opened_pool.into_iter().filter(|b| prev_end.is_some_and(|pe| b.origin_end > pe)));
            push_unique(&mut walk.group_losses_changed, &f.start);
        }
        if walk.interest == prev_base_r.interest_after {
            if let Some(inp) = &f_latest_r.interest_inputs {
                walk.interest = inp.brought_in.clone();
            }
        } else {
            push_unique(&mut walk.group_interest_changed, &f.start);
        }
        if walk.rd == prev_base_r.rd_after {
            walk.rd = f_latest_r.rd_after.clone();
            skip_rd = true;
        }
    }
    skip_rd
}

#[derive(Default)]
struct ExitWalk {
    pre_bal: BTreeMap<Uuid, Decimal>,
    pool: Vec<LossBlock>,
    interest: Vec<InterestBlock>,
    rd: corporate_tax::RdCarry,
    member_changed: BTreeMap<Uuid, Vec<String>>,
    group_losses_changed: Vec<String>,
    group_interest_changed: Vec<String>,
}

impl ExitWalk {
    fn is_clean(&self) -> bool {
        self.group_losses_changed.is_empty()
            && self.group_interest_changed.is_empty()
            && self.member_changed.values().all(Vec::is_empty)
    }

    fn seed_from_filing(&mut self, f: &GroupFiling, companies: &[Uuid]) {
        let (r, bal, lines) = f.latest();
        self.pre_bal.clear();
        for l in named(lines, companies.iter().copied()) {
            if !l.company.is_nil() {
                self.pre_bal.insert(l.company, bal.get(&l.company).copied().unwrap_or_default());
            }
        }
        self.pre_bal.extend(bal.iter().map(|(&id, &x)| (id, x)));
        self.pool = r.losses_after.clone();
        self.interest = r.interest_after.clone();
        self.rd = r.rd_after.clone();
        self.member_changed.clear();
        self.group_losses_changed.clear();
        self.group_interest_changed.clear();
    }

    fn step_filed(&mut self, f: &GroupFiling, companies: &[Uuid], skip_rd: bool) {
        let (r, _, latest_lines) = f.latest();
        let lines = named(latest_lines, companies.iter().copied());
        let mut group_room = if r.taxable_person && !r.sbr_applied && r.income_before_losses > Decimal::ZERO {
            Some(round2(r.income_before_losses * Decimal::new(75, 2)))
        } else if r.taxable_person {
            Some(Decimal::ZERO)
        } else {
            None
        };
        let mut eff_pre_used = Decimal::ZERO;
        let legacy_lost = r.lost_all();
        for line in &lines {
            let bal = self.pre_bal.get(&line.company).copied().unwrap_or(line.pre_grouping_available);
            if line.pre_grouping_continuity.unwrap_or(!legacy_lost) {
                let cap = match group_room {
                    Some(room) => round2(line.loss_ceiling().min(room)),
                    None => line
                        .pre_grouping_cap
                        .map_or_else(|| line.loss_ceiling(), |c| round2(c.max(Decimal::ZERO).min(line.loss_ceiling()))),
                };
                let required = if r.sbr_applied { Decimal::ZERO } else { round2(bal.min(cap)) };
                let fits = if r.sbr_applied {
                    line.pre_grouping_used.is_zero()
                } else {
                    line.pre_grouping_used <= bal && line.pre_grouping_used <= cap && line.pre_grouping_used >= required
                };
                if !fits {
                    push_unique(self.member_changed.entry(line.company).or_default(), &f.start);
                    push_unique(&mut self.group_losses_changed, &f.start);
                }
                let consumed = if r.sbr_applied { Decimal::ZERO } else { required };
                eff_pre_used += consumed;
                if let Some(room) = &mut group_room {
                    *room = (*room - consumed).max(Decimal::ZERO);
                }
                self.pre_bal.insert(line.company, round2((bal - consumed).max(Decimal::ZERO)));
            } else {
                self.pre_bal.insert(line.company, Decimal::ZERO);
            }
        }
        if let Some(end) = v::parse_date(&f.end) {
            let (next_pool, loss_fits) = corporate_tax::losses_through_exit(r, &self.pool, end, eff_pre_used);
            if !loss_fits {
                push_unique(&mut self.group_losses_changed, &f.start);
            }
            let (next_int, int_fits) = corporate_tax::interest_through(r, &self.interest, end);
            if !int_fits {
                push_unique(&mut self.group_interest_changed, &f.start);
            }
            if !skip_rd {
                self.rd = corporate_tax::rd_through(r, &self.rd, end);
            }
            self.pool = next_pool;
            self.interest = next_int;
        }
    }

    fn snapshot(&self, lines: &[MemberOut]) -> ExitSnapshot {
        let mut pre_grouping = BTreeMap::new();
        let mut member_losses_changed = BTreeMap::new();
        for l in lines {
            if !l.company.is_nil() {
                pre_grouping.insert(l.company, self.pre_bal.get(&l.company).copied().unwrap_or_default());
                if let Some(ch) = self.member_changed.get(&l.company)
                    && !ch.is_empty()
                {
                    member_losses_changed.insert(l.company, ch.clone());
                }
            }
        }
        ExitSnapshot {
            version: EXIT_SNAPSHOT_VERSION,
            pre_grouping,
            member_losses_changed,
            group_losses: self.pool.clone(),
            group_interest: self.interest.clone(),
            group_rd: self.rd.clone(),
            group_losses_changed: self.group_losses_changed.clone(),
            group_interest_changed: self.group_interest_changed.clone(),
            replay: None,
        }
    }
}

/// A group return marked filed: its result as computed then, what it carried forward and each member's line.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GroupFiling {
    pub start: String,
    pub end: String,
    pub filed_on: String,
    pub reference: Option<String>,
    /// Losses, interest and revenue carried forward are in it (`losses_after`, `interest_after`, `revenue`).
    pub result: corporate_tax::Result,
    /// Member → pre-grouping losses still unused after the period.
    pub balances: BTreeMap<Uuid, Decimal>,
    pub lines: Vec<MemberOut>,
    /// The aggregated accounting schedule as filed (B117; `group_schedule`); none on groups filed before it existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Value>,
    /// Earlier filed periods' disclosure counts already incorporated when this return was marked filed.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub prior_disclosures: BTreeMap<String, usize>,
    /// Earlier filed periods' fingerprints already incorporated when this return was marked filed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_filings: Option<BTreeMap<String, String>>,
    /// The transfer pricing adjustments follow the documents' costs and income (`transfer_pricing::Gaps`); absent on
    /// returns that held the whole difference at once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tp_by_document: bool,
    /// What transfers between its members had left out of the group's income by its last day: a member that leaves may be
    /// out of reach by then ([`Transfer`]). None on returns filed before it was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_back: Option<Vec<Transfer>>,
    /// The accounts the realisation basis named in it: they may change later without a new election, and the years after it
    /// read what it left out (`filings::impairments_into`). None on returns filed before they were kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub election_accounts: Option<Vec<String>>,
    /// What its file shows besides its figures. None on returns filed before it was kept: the file shows them as they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stated: Option<Stated>,
    /// Its voluntary disclosures as submitted, oldest first; later periods replay from the last one (`latest`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disclosures: Vec<GroupDisclosure>,
}

/// What a group return's file shows besides its figures: the audit answers of the Parent's own return of the period
/// (`ct_schedule::table`), and the members' names and ownership.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Stated {
    pub audit: Value,
    pub names: BTreeMap<Uuid, String>,
    pub ownership: BTreeMap<Uuid, Decimal>,
}

impl GroupFiling {
    /// What transfers between its members still leave out (`held_back`), as the last disclosure that said it left them.
    fn left_held(&self) -> Option<&Vec<Transfer>> {
        self.disclosures.iter().rev().find_map(|d| d.held_back.as_ref()).or(self.held_back.as_ref())
    }

    /// Where the return stands now: its last disclosure's result, pre-grouping balances and lines, else as filed.
    fn latest(&self) -> (&corporate_tax::Result, &BTreeMap<Uuid, Decimal>, &[MemberOut]) {
        match self.disclosures.last() {
            Some(d) => (&d.result, &d.balances, &d.lines),
            None => (&self.result, &self.balances, &self.lines),
        }
    }

    /// The return's state after `count` disclosures (`0` = as originally filed).
    fn at(&self, count: usize) -> (&corporate_tax::Result, &BTreeMap<Uuid, Decimal>, &[MemberOut]) {
        match count.checked_sub(1).and_then(|i| self.disclosures.get(i)) {
            Some(d) => (&d.result, &d.balances, &d.lines),
            None => (&self.result, &self.balances, &self.lines),
        }
    }

    /// Earlier filed periods' disclosure counts already incorporated into [`GroupFiling::latest`].
    fn incorporated_disclosures(&self) -> &BTreeMap<String, usize> {
        match self.disclosures.last() {
            Some(d) => &d.prior_disclosures,
            None => &self.prior_disclosures,
        }
    }

    /// Earlier filed periods' fingerprints already incorporated into [`GroupFiling::latest`].
    fn incorporated_filings(&self) -> Option<&BTreeMap<String, String>> {
        match self.disclosures.last() {
            Some(d) => d.prior_filings.as_ref(),
            None => self.prior_filings.as_ref(),
        }
    }
}

/// A transfer between two members (goods in stock, a fixed asset) and what its elimination still leaves out of the
/// group's income (`consolidation::Held`): taken in when one of the two leaves within two years of it (Art. 42(9)-(10)).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Transfer {
    pub seller: Uuid,
    pub buyer: Uuid,
    /// Their names then: a company that left may be out of the user's reach.
    pub seller_name: String,
    pub buyer_name: String,
    /// "goods" or "asset".
    pub kind: String,
    /// The seller's invoice.
    pub number: String,
    pub date: String,
    pub amount: Decimal,
    /// Why it stays out although one of them left: "two_years" (then the books take the group's values, MD 301/2024
    /// Art. 13) or, for an asset, "relief" (`TaxGroup::relief_kept`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_out: Option<String>,
}

impl Transfer {
    /// The transfer once the companies `gone` left the group on `day`; none when neither was in it.
    fn left(mut self, gone: &[Uuid], day: Date, relieved: &[Uuid]) -> Option<Self> {
        let mut who = [self.seller, self.buyer].into_iter().filter(|c| gone.contains(c)).peekable();
        who.peek()?;
        let within = v::parse_date(&self.date)
            .and_then(|d| crate::sales::add_months(d, 24))
            .is_some_and(|two_years| day < two_years);
        let reason = if !within {
            Some("two_years")
        } else if self.kind == "asset" && who.all(|c| relieved.contains(&c)) {
            Some("relief")
        } else {
            None
        };
        self.kept_out = reason.map(Into::into);
        Some(self)
    }
}

/// What a group disclosure changes a member's taxable income before losses by.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GroupRow {
    pub company: Uuid,
    pub amount: Decimal,
    /// What it changes the member's revenue by, which Small Business Relief is tested on.
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub revenue: Decimal,
    pub note: String,
}

/// A voluntary disclosure of a filed group return as submitted on EmaraTax (Tax Procedures Law Art. 10; the rules of a
/// company's, `disclosures`): the members' corrections, and the group's result, members' lines and pre-grouping balances
/// worked out again from them (`group_corrected`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct GroupDisclosure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax_assessment: Option<crate::disclosures::TaxAssessment>,
    pub rows: Vec<GroupRow>,
    pub reason: String,
    pub aware_on: String,
    /// Made after the FTA notified a tax audit (Cabinet Decision 40/2017 Table 1 item 12).
    pub audit_notified: bool,
    pub submitted_on: String,
    pub reference: String,
    pub result: corporate_tax::Result,
    pub balances: BTreeMap<Uuid, Decimal>,
    pub lines: Vec<MemberOut>,
    /// Earlier filed periods' disclosure counts already incorporated when this disclosure was calculated.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub prior_disclosures: BTreeMap<String, usize>,
    /// Earlier filed periods' fingerprints already incorporated when this disclosure was calculated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_filings: Option<BTreeMap<String, String>>,
    /// Its rows hold the transfers due since the group ended (`Transfer`): they are on its lines. None on disclosures
    /// recorded before it was asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfers: Option<bool>,
    /// `GroupFiling::held_back` from the books, where the return as disclosed is what they give. None otherwise: the user
    /// checks whether the disclosure already holds a margin that comes back later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_back: Option<Vec<Transfer>>,
}

/// What the app knows of a member for the Art. 40(1) conditions.
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    pub resident: bool,
    pub juridical: bool,
    pub qfzp: bool,
    pub exempt: bool,
    /// Financial year end month from the tax settings, `None` when they are missing.
    pub year_end_month: Option<i32>,
}

/// Conditions the app can check, as (member index, code). Same accounting standards (Art. 40(1)(h))
/// and treaty residence elsewhere (MD 301/2024 Art. 3) are for the user to confirm.
pub fn conditions(facts: &[Facts], parent: usize, ownership: &[Option<Decimal>]) -> Vec<(usize, &'static str)> {
    let year_end = facts.get(parent).and_then(|f| f.year_end_month);
    let mut out = Vec::new();
    for (i, f) in facts.iter().enumerate() {
        let mut fail = |code| out.push((i, code));
        if !f.resident {
            fail("not_resident");
        }
        if !f.juridical {
            fail("not_juridical");
        }
        if f.qfzp {
            fail("qualifying_free_zone_person");
        }
        if f.exempt {
            fail("exempt_person");
        }
        match f.year_end_month {
            None => fail("tax_settings_missing"),
            Some(m) if Some(m) != year_end => fail("financial_year_differs"),
            _ => {}
        }
        if i != parent && !ownership.get(i).copied().flatten().is_some_and(|o| o >= Decimal::from(OWNERSHIP_MIN)) {
            fail("ownership_below_95");
        }
    }
    out
}

/// A member opened with the user's own key; only owners of every member work with a Tax Group.
struct Member {
    id: Uuid,
    name: String,
    trn: Option<String>,
    identity: consolidation::Identity,
    ctx: CompanyCtx,
    profile: corporate_tax::Profile,
    settings: Option<filings::Settings>,
}

impl Member {
    fn facts(&self) -> Facts {
        Facts {
            resident: self.profile.resident,
            juridical: self.profile.entity == corporate_tax::Entity::Juridical,
            qfzp: self.profile.qualifying_free_zone,
            exempt: self.profile.exempt,
            year_end_month: self.settings.as_ref().map(|s| s.ct_year_end_month),
        }
    }
}

async fn member(st: &AppState, auth: &Auth, id: Uuid) -> AppResult<Member> {
    let ctx = CompanyCtx::load(st, auth.clone(), id).await?;
    ctx.require(Role::Owner)?;
    let company = ctx.profile(&st.db).await?;
    Ok(Member {
        id,
        name: company.display_name().to_string(),
        trn: company.trn.clone(),
        identity: consolidation::Identity::of(&company),
        profile: corporate_tax::load_profile(st, &ctx).await?,
        settings: filings::settings(&st.db, id).await?,
        ctx,
    })
}

async fn members(st: &AppState, auth: &Auth, companies: &[Uuid]) -> AppResult<Vec<Member>> {
    let mut out = Vec::with_capacity(companies.len());
    for id in companies {
        out.push(member(st, auth, *id).await.map_err(|_| {
            AppError::new(StatusCode::FORBIDDEN, "company_access", "A Tax Group needs the Owner role in every company")
        })?);
    }
    Ok(out)
}

fn ownership_of(companies: &[Uuid], tg: &TaxGroup) -> Vec<Option<Decimal>> {
    companies.iter().map(|c| tg.ownership.get(c).copied()).collect()
}

/// Checks a Tax Group against the companies of its consolidation group (field errors `tax_group.*`
/// and `companies.<i>`), and drops entries for companies that are not members.
pub async fn validate(st: &AppState, auth: &Auth, companies: &[Uuid], tg: &mut TaxGroup, e: &mut Errors) {
    let Some(parent) = companies.iter().position(|c| *c == tg.parent) else {
        e.add("tax_group.parent", "invalid");
        return;
    };
    tg.joined_on.retain(|id, _| companies.contains(id));
    tg.ownership.retain(|id, _| companies.contains(id) && *id != tg.parent);
    // 0 too: a company admitted again declares it (`put_tax_group`).
    tg.pre_grouping_losses.retain(|id, _| companies.contains(id));
    if tg.relief_kept.as_ref().is_some_and(|x| x.len() > 200) {
        e.add("tax_group.relief_kept", "too_many");
    }
    let max = Decimal::from(1_000_000_000_000i64);
    for (id, o) in &tg.ownership {
        e.decimal(&format!("tax_group.ownership.{id}"), *o, Decimal::ZERO, Decimal::ONE_HUNDRED, 2);
    }
    for (id, l) in &tg.pre_grouping_losses {
        e.decimal(&format!("tax_group.pre_grouping_losses.{id}"), *l, Decimal::ZERO, max, 2);
    }
    let mut loaded = Vec::new();
    for (i, id) in companies.iter().enumerate() {
        match member(st, auth, *id).await {
            Ok(m) => loaded.push(m),
            Err(_) => e.add(format!("companies.{i}"), "owner_required"),
        }
    }
    if loaded.len() < companies.len() {
        return;
    }
    let facts: Vec<Facts> = loaded.iter().map(Member::facts).collect();
    for (i, code) in conditions(&facts, parent, &ownership_of(companies, tg)) {
        let field = if code == "ownership_below_95" {
            format!("tax_group.ownership.{}", companies[i])
        } else {
            format!("companies.{i}")
        };
        e.add(field, code);
    }
    let Some(s) = loaded[parent].settings.clone() else { return };
    let from = v::parse_date(&tg.effective_from);
    if !from.is_some_and(|d| s.ct_started(d) && ct_period(&s, d).start == d) {
        e.add("tax_group.effective_from", "not_period_start");
    }
    corporate_tax::validate_election(&mut tg.realisation, loaded.iter().any(|m| m.profile.bank_or_insurer), e);
    if let Some(day) = tg.realisation.as_ref().and_then(|r| v::parse_date(&r.from))
        && (Some(day) < from
            || ct_period(&s, day).start != day
            || tg.effective_to.as_deref().and_then(v::parse_date).is_some_and(|end| day > end))
    {
        e.add("realisation.from", "not_period_start");
    }
    let last = tg.effective_to.as_deref().and_then(v::parse_date);
    for (id, on) in &tg.joined_on {
        let start = v::parse_date(on);
        if *id == tg.parent
            || !start.is_some_and(|d| Some(d) >= from && last.is_none_or(|end| d <= end) && ct_period(&s, d).start == d)
        {
            e.add(format!("tax_group.joined_on.{id}"), "not_period_start");
        }
    }
    if let Some(to) = &tg.effective_to {
        match v::parse_date(to) {
            Some(d) if from.is_none_or(|f| d > f) && ct_period(&s, d).end == d => {}
            _ => e.add("tax_group.effective_to", "not_period_end"),
        }
    }
}

// ---------------------------------------------------------------------------
// Computation
// ---------------------------------------------------------------------------

/// One member's figures for a period: on its own (accrual basis, its return's adjustments) and the
/// intercompany income and costs the group removes.
pub struct MemberIn {
    pub company: Uuid,
    pub joined_on: Option<Date>,
    pub figures: BasisFigures,
    pub eliminated_income: Decimal,
    pub eliminated_costs: Decimal,
    /// Add-backs from the tags of those intercompany costs, unrounded ([`AddBacks::unrounded`]): they go
    /// with the costs.
    pub eliminated_add_backs: Decimal,
    pub foreign_tax: Vec<ForeignSource>,
    /// `MemberOut::basis_change`.
    pub basis_change: Decimal,
    /// Pre-grouping losses still unused at the start of the period.
    pub pre_grouping: Decimal,
    pub pre_grouping_continuity: bool,
    pub mne_member: bool,
    /// A Bank or Insurance Provider: its interest stays out of the group's net interest (MD 126/2023 Art. 12(5)).
    pub interest_excluded: bool,
    /// Its R&D Tax Credit claim, on its own pre-approved projects: the group's claim adds them up (MD 24/2026 Art. 2(3)).
    pub rd: Option<corporate_tax::RdClaim>,
    /// `MemberOut::tp_across`.
    pub tp_across: Vec<Uuid>,
    /// `MemberOut::transfers`, `MemberOut::transfers_unknown`.
    pub transfers: Vec<Transfer>,
    pub transfers_unknown: bool,
}

fn joined_income(lines: &[MemberOut]) -> Vec<(Date, Decimal)> {
    let mut by_start = BTreeMap::new();
    for line in lines {
        if let Some(on) = line.joined_on.as_deref().and_then(v::parse_date) {
            *by_start.entry(on).or_insert(Decimal::ZERO) += line.attributable_income.unwrap_or(line.contribution);
        }
    }
    by_start.into_iter().collect()
}

/// One member's line of the group computation.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct MemberOut {
    /// The member; lines filed before it was recorded are by position (`named`).
    #[serde(skip_serializing_if = "Uuid::is_nil")]
    pub company: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joined_on: Option<String>,
    pub revenue: Decimal,
    pub accounting_income: Decimal,
    /// Add-backs the group keeps (those of intercompany costs go with the costs).
    pub add_backs: Decimal,
    pub exempt_income: Decimal,
    pub other_deductions: Decimal,
    /// In its first period in the group: what its own returns on the cash basis had not taxed yet, as the group is on the
    /// accrual basis (CT Law Art. 20(6); `filings::joins_from_cash`).
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub basis_change: Decimal,
    /// The member's standalone income before the group's interest limitation.
    pub standalone_income: Decimal,
    /// Current external net interest before group relief (CTGTGR1 §9.2.3).
    #[serde(skip_serializing_if = "Decimal::is_zero")]
    pub net_interest: Decimal,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub interest_excluded: bool,
    /// Frozen loss ceiling. Older returns used standalone income.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attributable_income: Option<Decimal>,
    pub eliminated_income: Decimal,
    pub eliminated_costs: Decimal,
    /// What it adds to the group's taxable income before losses.
    pub contribution: Decimal,
    /// Older group filings used the parent answer for all members.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_grouping_continuity: Option<bool>,
    /// Legacy statutory absorption cap read from pre-snapshot Subsidiary copies; never serialized into new records.
    #[serde(default, skip_serializing)]
    pub pre_grouping_cap: Option<Decimal>,
    pub pre_grouping_available: Decimal,
    pub pre_grouping_used: Decimal,
    /// The documents of its transfer pricing schedule billed in a later period (`transfer_pricing::Schedule::across`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tp_across: Vec<Uuid>,
    /// Transfers with a company that left the group with this period, or with the group's end: on the line of the one that
    /// transferred, the Parent's when it is the one that left. Those not kept out are in `contribution`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transfers: Vec<Transfer>,
    /// The Parent's: a company left, and neither its books nor the group's last return with it say what transfers with it
    /// left out.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub transfers_unknown: bool,
    /// Holdings whose impairment or exchange difference the user is asked about (`BasisFigures::unclear`).
    #[serde(skip)]
    pub unclear: Vec<Uuid>,
}

/// What the transfers bring into the group's income.
fn taken_in(transfers: &[Transfer]) -> Decimal {
    transfers.iter().filter(|t| t.kept_out.is_none()).map(|t| t.amount).sum()
}

fn deduct_pool_fifo(pool: &mut Vec<LossBlock>, mut amount: Decimal) {
    pool.sort_by_key(|b| b.origin_end);
    for b in pool.iter_mut() {
        if amount <= Decimal::ZERO {
            break;
        }
        let take = b.amount.min(amount);
        b.amount -= take;
        amount -= take;
    }
    pool.retain(|b| b.amount > Decimal::ZERO);
}

impl MemberOut {
    fn loss_ceiling(&self) -> Decimal {
        self.attributable_income.unwrap_or(self.standalone_income).max(Decimal::ZERO)
    }

    fn usable(&self) -> Decimal {
        if self.pre_grouping_continuity == Some(false) {
            Decimal::ZERO
        } else {
            self.pre_grouping_available.min(self.loss_ceiling())
        }
    }
}

/// CT Law Arts. 39 and 42(5), CTGTGR1 §8.4.4. A member can fail without
/// the group failing, and vice versa. A disclosure keeps the original answers.
fn member_losses(r: &mut corporate_tax::Result, lines: &mut [MemberOut]) {
    let lost: Decimal =
        lines.iter().filter(|l| l.pre_grouping_continuity == Some(false)).map(|l| l.pre_grouping_available).sum();
    r.losses_forfeited = round2(r.losses_forfeited - r.pre_grouping_forfeited + lost);
    r.pre_grouping_forfeited = round2(lost);
    r.warnings.retain(|w| w != "losses_forfeited_continuity");
    if r.losses_forfeited > Decimal::ZERO {
        r.warnings.push("losses_forfeited_continuity".into());
    }
    let mut left = r.pre_grouping_used;
    for line in lines.iter_mut() {
        line.pre_grouping_used = round2(line.usable().min(left));
        left -= line.pre_grouping_used;
    }
}

/// CTGTGR1 §9.2.3.1, examples 31–32. Allocate the deductible amount (including
/// carry) over positive current NIE only. When the rule causes no limitation,
/// each member deducts its own NIE, and what the group deducts of the interest it
/// brought forward is shared by the same ratio, so that the members' incomes add
/// up to the group's. With no NIE in the period the carry follows their income.
/// Cumulative rounding preserves the last fils.
pub(crate) fn attribute_interest(
    lines: &mut [MemberOut],
    cap: Option<&corporate_tax::InterestCap>,
) -> (Decimal, Vec<(Date, Decimal)>) {
    let own = |l: &MemberOut| l.net_interest.max(Decimal::ZERO);
    let interest = lines.iter().any(|l| l.net_interest > Decimal::ZERO);
    let income = |l: &MemberOut| if l.interest_excluded { Decimal::ZERO } else { l.contribution.max(Decimal::ZERO) };
    let weight = |l: &MemberOut| if interest { own(l) } else { income(l) };
    let total: Decimal = lines.iter().map(weight).sum();
    let limited = cap.is_some_and(|c| interest && c.deductible < c.net);
    let shared = cap.map_or(Decimal::ZERO, |c| if limited { c.deductible } else { c.brought_forward_used });
    let mut running = Decimal::ZERO;
    let mut apportioned = Decimal::ZERO;
    for line in lines.iter_mut() {
        running += weight(line);
        let through = if total.is_zero() { Decimal::ZERO } else { round2(shared * running / total) };
        let share = through - std::mem::replace(&mut apportioned, through);
        let adjustment = if limited { own(line) - share } else { -share };
        // CTGTGR1 §§9.2.1–2. The same intercompany income, expenses and
        // related adjustments disappear from attribution as from group profit.
        line.attributable_income = Some(round2(line.contribution + adjustment));
    }
    // Art. 42(4), CTGTGR1 example 35: both limits use post-elimination, post-interest income.
    (lines.iter().map(MemberOut::usable).sum(), joined_income(lines))
}

/// Keep each participant's actual expenditure. All parties report the whole
/// arrangement's staffing, so subsequent participants add only their other workers.
fn group_research(members: &[MemberIn]) -> AppResult<Option<corporate_tax::RdClaim>> {
    let claims = members.iter().filter_map(|m| m.rd.as_ref());
    let multiple =
        claims.clone().filter(|c| c.projects.iter().any(|p| p.cost_contribution > Decimal::ZERO)).count() > 1;
    let mut shared = BTreeMap::new();
    let mut combined = None;
    let inconsistent = || {
        AppError::conflict(
            "rd_arrangement_staff",
            "Use the same arrangement reference and total R&D staffing in each participating member's claim.",
        )
    };
    for claim in claims {
        let all = combined.get_or_insert_with(corporate_tax::RdClaim::default);
        all.staff += claim.staff;
        for (id, count) in claim.shared_staff(multiple).map_err(|_| inconsistent())? {
            if let Some(previous) = shared.insert(id, count) {
                if previous != count {
                    return Err(inconsistent());
                }
                all.staff -= count;
            }
        }
        all.projects.extend(claim.projects.iter().cloned());
        all.accepted_late |= claim.accepted_late;
    }
    Ok(combined)
}

/// The group's Corporate Tax for one period from its members' figures. `losses` is the group pool;
/// `prior` the group's earlier periods (for the relief test). The relief itself is not applied here:
/// the result says when it is available. The members' R&D Tax Credits are used against the group's tax and carried with
/// the group (`rd`; MD 24/2026 Art. 13(1)).
#[allow(clippy::too_many_arguments)]
pub fn compute(
    start: Date,
    end: Date,
    first_period: bool,
    members: &[MemberIn],
    losses: Vec<LossBlock>,
    prior: Vec<PriorPeriod>,
    loss_continuity: bool,
    interest: Vec<InterestBlock>,
    rd: corporate_tax::RdCarry,
) -> AppResult<(corporate_tax::Result, Vec<MemberOut>)> {
    let mut lines: Vec<MemberOut> = members
        .iter()
        .map(|m| {
            let f = &m.figures;
            let (exempt, deductions) = (round2(f.exempt_income), round2(f.other_deductions.max(Decimal::ZERO)));
            // Participations, the realisation basis and downward transfer pricing go with the member's income.
            let others = round2(f.participation) + round2(f.unrealised) + round2(f.tp_downward.max(Decimal::ZERO));
            let standalone =
                round2(f.accounting_income) + f.add_backs.total() + m.basis_change - exempt - deductions - others;
            // Rounded once on what the group keeps: two rounded totals can differ by a cent from it.
            let kept = round2(f.add_backs.unrounded() - m.eliminated_add_backs);
            MemberOut {
                company: m.company,
                joined_on: m.joined_on.map(|day| day.to_string()),
                revenue: round2(f.revenue),
                accounting_income: round2(f.accounting_income),
                add_backs: kept,
                exempt_income: exempt,
                other_deductions: deductions,
                basis_change: m.basis_change,
                standalone_income: standalone,
                net_interest: if m.interest_excluded { Decimal::ZERO } else { round2(f.net_interest) },
                interest_excluded: m.interest_excluded,
                attributable_income: None,
                eliminated_income: round2(m.eliminated_income),
                eliminated_costs: round2(m.eliminated_costs),
                contribution: standalone - f.add_backs.total() + kept - round2(m.eliminated_income)
                    + round2(m.eliminated_costs)
                    + taken_in(&m.transfers),
                pre_grouping_continuity: Some(m.pre_grouping_continuity),
                pre_grouping_cap: None,
                pre_grouping_available: round2(m.pre_grouping),
                pre_grouping_used: round2(Decimal::ZERO),
                tp_across: m.tp_across.clone(),
                transfers: m.transfers.clone(),
                transfers_unknown: m.transfers_unknown,
                unclear: f.unclear.clone(),
            }
        })
        .collect();
    let sum = |g: fn(&MemberOut) -> Decimal| lines.iter().map(g).sum::<Decimal>();
    let figures = BasisFigures {
        // Revenue for the thresholds is the members' aggregate, intercompany sales included
        // (CTGTGR1 §8.4.1 speaks of the group's aggregated Revenue; this reading is the cautious one).
        revenue: sum(|l| l.revenue),
        accounting_income: sum(|l| l.accounting_income - l.eliminated_income + l.eliminated_costs),
        add_backs: AddBacks { other: sum(|l| l.add_backs), ..Default::default() },
        exempt_income: sum(|l| l.exempt_income),
        other_deductions: sum(|l| l.other_deductions),
        // The member figures here already exclude interest on eliminated transactions.
        interest_expense: members
            .iter()
            .filter(|m| !m.interest_excluded)
            .map(|m| m.figures.interest_expense - m.figures.add_backs.interest_specific)
            .sum(),
        interest_income: members.iter().filter(|m| !m.interest_excluded).map(|m| m.figures.interest_income).sum(),
        net_interest: members.iter().filter(|m| !m.interest_excluded).map(|m| m.figures.net_interest).sum(),
        // A bank's or insurer's depreciation stays out of the group's EBITDA too (MD 126/2023 Art. 12(5)).
        depreciation: members.iter().filter(|m| !m.interest_excluded).map(|m| m.figures.depreciation).sum(),
        participation: members.iter().map(|m| round2(m.figures.participation)).sum(),
        unrealised: members.iter().map(|m| round2(m.figures.unrealised)).sum(),
        tp_downward: members.iter().map(|m| round2(m.figures.tp_downward.max(Decimal::ZERO))).sum(),
        tp_revenue: members.iter().map(|m| m.figures.tp_revenue).sum(),
        unrealised_exempt: Decimal::ZERO,
        unclear: Vec::new(),
        group_transfers: members.iter().map(|m| taken_in(&m.transfers)).sum(),
    };
    // MD 126/2023 Art. 12(5). Exclude the entire post-elimination income of banks
    // and insurers for the interest test alone. Their profit still bears CT.
    let excluded_income = lines.iter().filter(|l| l.interest_excluded).map(|l| l.contribution).sum();
    let from_cash = sum(|l| l.basis_change);
    let input = corporate_tax::Input {
        start,
        end,
        entity: corporate_tax::Entity::Juridical,
        first_period,
        resident: true,
        qualifying_free_zone: false,
        mne_member: members.iter().any(|m| m.mne_member),
        turnover: None,
        basis: corporate_tax::Basis::Accrual,
        cash_basis_approved: false,
        basis_change: (!from_cash.is_zero()).then_some(corporate_tax::BasisChange {
            from: corporate_tax::Basis::Cash,
            adjustment: from_cash,
            approval_required: false,
        }),
        accrual: figures,
        cash: None,
        sbr_elected: false,
        prior_periods: prior,
        losses,
        loss_continuity,
        foreign_tax: members.iter().flat_map(|m| m.foreign_tax.clone()).collect(),
        interest_carried: interest,
        losses_received: Decimal::ZERO,
        losses_transferred: Vec::new(),
        interest_excluded: false,
        pre_grouping: Decimal::ZERO,
        joined_income: Vec::new(),
        exempt_from: None,
        exemption_pending: false,
        rd: group_research(members)?,
        rd_carried: rd,
        continuity_cut: None,
        // The Parent's answer decides continuity, listed or not: a Subsidiary's pre-grouping losses are tested on its
        // own ownership (Art. 42(5)). Filing late is checked when the group return is marked filed.
        listed: false,
        rd_late: false,
        undated: Vec::new(),
    };
    let mut r = corporate_tax::compute_with_attribution(&input, None, excluded_income, |cap| {
        attribute_interest(&mut lines, cap)
    });
    member_losses(&mut r, &mut lines);
    Ok((r, lines))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/groups/{id}/tax-group", put(put_tax_group).delete(delete_tax_group))
        .route("/api/groups/{id}/tax-group/pre-grouping", get(pre_grouping))
        .route("/api/groups/{id}/corporate-tax", get(report))
        .route("/api/groups/{id}/corporate-tax/filed", axum::routing::post(file_period).delete(unfile_period))
        .route("/api/groups/{id}/corporate-tax/disclosures", axum::routing::post(disclose))
        .route("/api/groups/{id}/loss-transfers", get(list_loss_transfers).put(put_loss_transfer))
}

#[derive(Deserialize)]
struct TaxGroupIn {
    #[serde(flatten)]
    tg: TaxGroup,
    /// The `revision` of the group the form was read at; left out: whatever is stored now.
    #[serde(default)]
    revision: Option<String>,
}

#[derive(Deserialize)]
struct PreGroupingQuery {
    company: Uuid,
    /// Its joining day; left out: today.
    joined_on: Option<String>,
}

/// What to declare as `company`'s pre-grouping losses when it joins on `joined_on` (Art. 42(3)): whether it was in the
/// group before (then a figure is required, `put_tax_group`), and the latest figure the app has of its unused Tax
/// Losses before that day, with where it comes from: its own Corporate Tax return marked filed (`own_return`, what it
/// carried forward as the submitted disclosures left it), never one from before a stay in the group, or the group's
/// return of its earlier stay (`group_return`, what that stay left it, Art. 42(6)), whichever ended later; none when
/// that stay's return is not marked filed. The user confirms or corrects it.
async fn pre_grouping(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Query(q): Query<PreGroupingQuery>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, gid).await?;
    let m = member(&st, &auth, q.company).await?;
    let on = match q.joined_on.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => v::parse_date(d).ok_or_else(|| AppError::field("joined_on", "invalid_date"))?,
        None => filings::today(),
    };
    let tg = g.tax_group.clone().unwrap_or_default();
    let all_memberships = memberships(&st, &m.ctx).await?;
    let mut views: Vec<Membership> = all_memberships;
    if g.tax_group.is_some() {
        views.push(Membership { company: q.company, companies: g.companies.clone(), tg: tg.clone() });
    }
    // Every stay start across all of the company's Tax Groups: an earlier return (own or group) from before a later
    // stay was superseded when that stay used or carried those losses (Art. 42(6)).
    struct PreGroupingCandidate {
        start: Date,
        end: Date,
        amount: Decimal,
        source: &'static str,
        full: bool,
        changed: Vec<String>,
    }
    let mut stays: Vec<Date> = Vec::new();
    let mut group: Option<PreGroupingCandidate> = None;
    for mg in &views {
        let from_bound = v::parse_date(&mg.tg.effective_from);
        if let Some(d) = mg.tg.left.get(&q.company).and_then(|d| v::parse_date(d)) {
            stays.push(from_bound.map_or(d, |f| d.max(f)));
        }
        for (s, _) in mg.tg.stays_of(q.company, &mg.companies) {
            stays.push(s);
        }
        if let Some(f) = mg.tg.filed.iter().rfind(|f| {
            v::parse_date(&f.end).is_some_and(|end| end < on)
                && (f.latest().1.contains_key(&q.company)
                    || named(f.latest().2, mg.companies.iter().copied()).iter().any(|l| l.company == q.company))
        }) && let (Some(start), Some(end)) = (v::parse_date(&f.start), v::parse_date(&f.end))
        {
            let since = mg.tg.stay_of(q.company, &mg.companies, start, end).unwrap_or(start);
            let ended_parent =
                q.company == mg.tg.parent && mg.tg.effective_to.as_deref().and_then(v::parse_date) == Some(end);
            let full = mg.tg.has_full_results();
            let resolved = if ended_parent {
                let (losses, _, _, lc, _) = mg.carry_out_checked(end);
                Some((round2(losses.iter().map(|b| b.amount).sum()), lc))
            } else {
                mg.tg.effective_pre_grouping_checked(q.company, &mg.companies, since, end)
            };
            if let Some((amount, changed)) = resolved
                && group.as_ref().is_none_or(|g_prev| end > g_prev.end || (end == g_prev.end && full && !g_prev.full))
            {
                group = Some(PreGroupingCandidate { start, end, amount, source: "group_return", full, changed });
            }
        }
    }
    let group = group.filter(|c| !stays.iter().any(|d| *d > c.end && *d < on));
    let own = filings::ct_losses_left(&st, &m.ctx, on)
        .await?
        .filter(|(p, _)| !stays.iter().any(|d| *d > p.end && *d < on) && covering(&views, p.start, p.end).is_none())
        .map(|(p, amount)| PreGroupingCandidate {
            start: p.start,
            end: p.end,
            amount,
            source: "own_return",
            full: true,
            changed: Vec::new(),
        });
    let latest = own.into_iter().chain(group).max_by_key(|x| x.end);
    let ceased = views.iter().find_map(|mg| mg.ceased_pre_grouping(on));
    let mut body = json!({
        "admitted_again": admitted_again(&tg, q.company, &on.to_string()),
        "amount": latest.as_ref().map(|x| round2(x.amount)),
        "source": latest.as_ref().map(|x| x.source),
        "period_start": latest.as_ref().map(|x| x.start.to_string()),
        "period_end": latest.as_ref().map(|x| x.end.to_string()),
    });
    if let Some(ch) = latest.as_ref().map(|x| &x.changed).filter(|ch| !ch.is_empty()) {
        body["losses_changed"] = json!(ch);
    }
    if let Some(ceased) = ceased {
        body["ceased_pre_grouping"] = json!(ceased);
    }
    Ok(Json(body))
}

async fn put_tax_group(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<Uuid>,
    Input(TaxGroupIn { mut tg, revision }): Input<TaxGroupIn>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, id).await?;
    let read = consolidation::version(&g);
    consolidation::unchanged(&auth, &revision, &read, None)?;
    // Keep dates when an older client edits the definition. Adding a subsidiary
    // requires an explicit date and its ownership in this same request.
    if let Some(old) = &g.tax_group {
        for (id, on) in &old.joined_on {
            tg.joined_on.entry(*id).or_insert_with(|| on.clone());
        }
    }
    for id in tg.ownership.keys() {
        if !g.companies.contains(id) && !tg.joined_on.contains_key(id) {
            return Err(AppError::field(format!("tax_group.joined_on.{id}"), "required"));
        }
    }
    // A company admitted again starts its new stay from its own unused Tax Losses on its new joining day (Art. 42(3)),
    // not from what its earlier stay left (`replay`): the figure is declared, 0 when it has none, never assumed. Asked
    // when the joining day is set or moved; a member already back keeps what it was saved with (none is 0).
    if let Some(old) = &g.tax_group {
        for (id, on) in &tg.joined_on {
            let set = old.joined_on.get(id) != Some(on);
            if set && admitted_again(old, *id, on) && !tg.pre_grouping_losses.contains_key(id) {
                return Err(AppError::field(format!("tax_group.pre_grouping_losses.{id}"), "required"));
            }
        }
    }
    let mut companies = g.companies.clone();
    companies.extend(tg.joined_on.keys().filter(|id| !g.companies.contains(id)).copied());
    if companies != g.companies {
        let mut errors = Errors::default();
        consolidation::validate_companies(&st, &auth, &companies, &mut errors).await;
        errors.finish()?;
    }
    // The companies this user owns: `validate` reports the others as `owner_required`.
    let mut loaded = Vec::new();
    for c in &companies {
        loaded.extend(member(&st, &auth, *c).await.ok());
    }
    if let Some(on) = v::parse_date(&tg.effective_from)
        && let Some(parent) = loaded.iter().find(|m| m.id == tg.parent)
    {
        let parent_profile = parent.ctx.profile(&st.db).await?;
        for m in &loaded {
            if m.id == tg.parent || tg.ownership.contains_key(&m.id) {
                continue;
            }
            if let Some(pct) =
                crate::registers::held_by_company(&st, &m.ctx, &parent_profile.legal_name, &parent_profile.legal_id, on)
                    .await?
            {
                tg.ownership.insert(m.id, pct);
            }
        }
    }
    let mut e = Errors::default();
    validate(&st, &auth, &companies, &mut tg, &mut e).await;
    e.finish()?;
    // Construct the proposed definition (with preserved filing, stay and election history) BEFORE refreshing
    // `exit_snapshots`, so checkpoints reflect the declarations, members and dates that will actually be committed.
    let mut proposed = g.clone();
    apply_tax_group_update(&mut proposed, tg.clone(), companies.clone())?;
    check_no_overlap(&st, &auth, id, &proposed).await?;
    let refreshed_snapshots = match &proposed.tax_group {
        Some(ptg) if ptg.needs_snapshot_refresh() => {
            Some(try_backfill_exit_snapshots(&st, &auth, &proposed, ptg).await?)
        }
        _ => None,
    };
    let concerned = loaded.iter().map(|m| &m.ctx).collect();
    let trail = Some((concerned, "tax_group.updated", json!({ "group_id": id })));
    let (g, ()) = consolidation::update_locked(&st, &auth, id, &read, trail, |g| {
        apply_tax_group_update(g, tg, companies)?;
        if let (Some(ptg), Some(snaps)) = (g.tax_group.as_mut(), &refreshed_snapshots) {
            ptg.exit_snapshots = snaps.clone();
            ptg.exit_snapshots.retain(|s, _| ptg.filed.iter().any(|f| f.start == *s));
        }
        Ok(())
    })
    .await?;
    Ok(Json(consolidation::group_json(id, &g)))
}

/// Applies a validated Tax Group definition update `tg` / `companies` onto `g`, preserving filing, stay, allocation
/// order, snapshot, and election history while checking filed-period constraints.
fn apply_tax_group_update(g: &mut consolidation::GroupData, mut tg: TaxGroup, companies: Vec<Uuid>) -> AppResult<()> {
    let (from, to) = (v::parse_date(&tg.effective_from), tg.effective_to.as_deref().and_then(v::parse_date));
    if let Some(old) = &g.tax_group
        && let Some(end) = old.filed.iter().filter_map(|f| v::parse_date(&f.end)).max()
    {
        for id in tg.joined_on.keys() {
            let changed = old.joined(*id) != tg.joined(*id);
            if changed && (tg.active(*id, end) || (g.companies.contains(id) && old.active(*id, end))) {
                return Err(AppError::conflict(
                    "tax_group_filed",
                    "This change would alter membership in a filed Tax Period",
                ));
            }
        }
    }
    let old = g.tax_group.take().unwrap_or_default();
    tg.filed = old.filed;
    // Kept by the app as companies are taken out; one admitted again starts from its new joining day, keeping
    // earlier completed stays (including any held only in `left` from older records), bounded by the group's dates.
    tg.left = old.left;
    tg.ceased_members = if tg.effective_to == old.effective_to { old.ceased_members } else { BTreeMap::new() };
    tg.stays = old.stays;
    tg.stay_pre_grouping = old.stay_pre_grouping;
    tg.stay_ownership = old.stay_ownership;
    tg.stay_orders = old.stay_orders;
    tg.exit_snapshots = old.exit_snapshots;
    tg.member_order = old.member_order;
    tg.relief_kept = tg.relief_kept.take().or(old.relief_kept);
    if tg.member_order.is_empty() {
        tg.member_order = seed_member_order(&tg, &g.companies);
    }
    for &c in &companies {
        if !tg.member_order.contains(&c) {
            tg.member_order.push(c);
        }
    }
    preserve_left_stays(&mut tg, &old.pre_grouping_losses, &old.ownership, &g.companies);
    tg.left.retain(|c, _| !companies.contains(c));
    tg.ceased_members.retain(|c, _| !companies.contains(c));
    trim_history(&mut tg);
    let closed = tg.filed.iter().filter_map(|f| v::parse_date(&f.end)).max();
    let prior = tg.realisation.as_ref().is_some_and(|r| r.from > tg.effective_from);
    corporate_tax::record_election(
        old.realisation.as_ref(),
        &old.realisation_history,
        &mut tg.realisation,
        &mut tg.realisation_history,
        prior,
        closed,
    )?;
    g.companies = companies;
    let outside = |f: &GroupFiling| {
        v::parse_date(&f.start) < from || to.is_some_and(|to| v::parse_date(&f.end).is_some_and(|end| end > to))
    };
    if tg.filed.iter().any(outside) {
        return Err(AppError::conflict(
            "tax_group_filed",
            "The Tax Group has returns marked filed outside these dates: take the marks back first (a return with a voluntary disclosure stays filed)",
        ));
    }
    g.tax_group = Some(tg);
    Ok(())
}

async fn delete_tax_group(State(st): State<AppState>, auth: Auth, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, id).await?;
    let all = members(&st, &auth, &g.companies).await?;
    let concerned = all.iter().map(|m| &m.ctx).collect();
    let trail = Some((concerned, "tax_group.removed", json!({ "group_id": id })));
    consolidation::update_locked(&st, &auth, id, &consolidation::version(&g), trail, |g| {
        filed_kept(g)?;
        g.tax_group = None;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `409 tax_group_filed` while the group has returns marked filed: they are what the FTA holds and what later periods
/// replay from, taken back one by one (`unfile_period`; a disclosed one stays).
pub(crate) fn filed_kept(g: &consolidation::GroupData) -> AppResult<()> {
    if g.tax_group.as_ref().is_some_and(|tg| !tg.filed.is_empty()) {
        return Err(AppError::conflict(
            "tax_group_filed",
            "The Tax Group has returns marked filed: take the marks back first (a return with a voluntary disclosure stays filed)",
        ));
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportQuery {
    /// First day of the Tax Period; default the latest one that has started.
    start: Option<String>,
    /// "csv", "xlsx" or "pdf" for a download; JSON otherwise.
    format: Option<String>,
    /// Taking a filed mark back: the group's `revision` the screen showed; left out: whatever is stored now.
    revision: Option<String>,
}

/// The Tax Periods of the group up to today, oldest first (at most 50).
fn periods(s: &filings::Settings, tg: &TaxGroup) -> AppResult<Vec<Period>> {
    let from = v::parse_date(&tg.effective_from).ok_or_else(|| AppError::field("effective_from", "invalid_date"))?;
    let until = tg.effective_to.as_deref().and_then(v::parse_date).unwrap_or(Date::MAX);
    let now = filings::today();
    let mut out = Vec::new();
    // Group filings have their own frozen dates. A legacy calendar change
    // must not offer an overlapping year or hide the previously filed one.
    let mut cursor = from;
    while cursor <= now && cursor <= until && out.len() < 50 {
        let mut p = ct_period(s, cursor);
        let aligned = p.start == cursor && s.ct_started(cursor);
        // A gap before a saved return can no longer be reconstructed if the
        // old calendar was overwritten. Still show that return on its own dates.
        if let Some((start, end)) = tg
            .filed
            .iter()
            .filter_map(|f| Some((v::parse_date(&f.start)?, v::parse_date(&f.end)?)))
            .filter(|(a, b)| *a >= cursor && *a <= until && *a <= now && *a <= *b && (!aligned || *a <= p.end))
            .min()
        {
            p = filings::ct_interval(s, start, end);
        } else if !aligned {
            break;
        }
        out.push(p);
        let Some(next) = p.end.next_day() else { break };
        cursor = next;
    }
    Ok(out)
}

struct Computed {
    result: corporate_tax::Result,
    lines: Vec<MemberOut>,
    mismatches: Vec<consolidation::Mismatch>,
    /// What the period carried forward: pre-grouping balances per member.
    balances: BTreeMap<Uuid, Decimal>,
    filed: Option<GroupFiling>,
    /// Filed returns before it whose losses no longer add up with what now reaches them (`Carry::changed`).
    changed: Vec<String>,
}

/// The group, its members (owners of every one) and its Tax Periods, for the group's own routes.
struct Loaded {
    g: consolidation::GroupData,
    tg: TaxGroup,
    ms: Vec<Member>,
    parent: usize,
    settings: filings::Settings,
    all: Vec<Period>,
}

async fn load_all(st: &AppState, auth: &Auth, gid: Uuid) -> AppResult<Loaded> {
    let g = load_group(st, auth, gid).await?;
    let tg = g.tax_group.clone().ok_or_else(AppError::not_found)?;
    let ms = members(st, auth, &g.companies).await?;
    let parent = ms.iter().position(|m| m.id == tg.parent).ok_or_else(AppError::not_found)?;
    let settings = ms[parent].settings.clone().ok_or_else(|| {
        AppError::conflict("tax_settings_missing", "Set up the tax calendar of the parent company first")
    })?;
    let all = periods(&settings, &tg)?;
    if all.is_empty() {
        return Err(AppError::conflict("not_started", "The Tax Group's first Tax Period has not started yet"));
    }
    Ok(Loaded { g, tg, ms, parent, settings, all })
}

fn filed_at<'a>(tg: &'a TaxGroup, p: &Period) -> Option<&'a GroupFiling> {
    tg.filed.iter().find(|f| v::parse_date(&f.start) == Some(p.start))
}

/// A filed return's lines, each naming its member: the members it was filed with, whatever the group's members and
/// their order now. Lines filed before they named one are those of `ids` (the members) at their place.
fn named(lines: &[MemberOut], ids: impl IntoIterator<Item = Uuid>) -> Vec<MemberOut> {
    let mut lines = lines.to_vec();
    for (l, id) in lines.iter_mut().zip(ids).filter(|(l, _)| l.company.is_nil()) {
        l.company = id;
    }
    lines
}

/// Names the lines of returns filed before lines named their member by their place among `companies`, the order they
/// were filed in, before that order changes (`consolidation::update`).
pub(crate) fn name_lines(tg: &mut TaxGroup, companies: &[Uuid]) {
    for f in &mut tg.filed {
        f.lines = named(&f.lines, companies.iter().copied());
        for d in &mut f.disclosures {
            d.lines = named(&d.lines, companies.iter().copied());
        }
    }
}

fn historical_member_unavailable() -> AppError {
    AppError::conflict(
        "historical_member_unavailable",
        "A former member of this Tax Period cannot be opened: the Owner role in every member of that period is required to compute it",
    )
}

async fn load_historical_split(st: &AppState, auth: &Auth, ids: &[Uuid]) -> (Vec<Member>, Vec<Uuid>) {
    let mut loaded = Vec::with_capacity(ids.len());
    let mut unavailable = Vec::new();
    for &id in ids {
        match member(st, auth, id).await {
            Ok(m) => loaded.push(m),
            Err(_) => unavailable.push(id),
        }
    }
    (loaded, unavailable)
}

async fn load_historical(st: &AppState, auth: &Auth, ids: &[Uuid]) -> AppResult<Vec<Member>> {
    let (loaded, unavailable) = load_historical_split(st, auth, ids).await;
    if !unavailable.is_empty() {
        return Err(historical_member_unavailable());
    }
    Ok(loaded)
}

/// The group's computation of period `idx`: a filed period as it was filed; otherwise replayed (`replay`).
async fn compute_period(st: &AppState, auth: &Auth, l: &Loaded, idx: usize) -> AppResult<Computed> {
    if let Some(f) = filed_at(&l.tg, &l.all[idx]) {
        let balances = f.balances.clone();
        let (result, lines, filed) = (f.result.clone(), named(&f.lines, l.ms.iter().map(|m| m.id)), Some(f.clone()));
        return Ok(Computed { result, lines, mismatches: vec![], balances, filed, changed: vec![] });
    }
    replay(st, auth, l, &l.tg, idx, Some(l.all[idx].start)).await?.1.ok_or_else(AppError::not_found)
}

/// Whether a computed CT result already recorded an earlier Tax Period exceeding the Small Business Relief revenue limit.
fn has_sbr_prior_blocker(r: &corporate_tax::Result) -> bool {
    r.sbr_blockers.iter().any(|b| b == "earlier_period_above_limit")
}

/// Whether any earlier Tax Period within the Small Business Relief window (`corporate_tax::sbr_window().0..before`)
/// exceeded `SMALL_BUSINESS_LIMIT`, either in `prior` or via a carried seed blocker `sbr_prior_above_limit`.
fn sbr_prior_exceeded(prior: &[PriorPeriod], sbr_prior_above_limit: bool, before: Date) -> bool {
    let from = corporate_tax::sbr_window().0;
    let limit = Decimal::from(corporate_tax::SMALL_BUSINESS_LIMIT);
    (sbr_prior_above_limit && before > from)
        || prior.iter().any(|p| p.start >= from && p.end < before && p.revenue > limit)
}

/// Migrates a pre-version-2 [`ReplayCheckpoint`] across an inaccessible gap: recovers any earlier SBR blocker from
/// filings at or before `start_idx`, and re-validates mandatory per-member 75% ceiling allocation for every stepped
/// filed period in `first_stepped..=r_f` using its persisted closing balances (or conservatively flagging multi-member
/// shared-ceiling filings when intermediate balances are unavailable).
fn migrate_legacy_replay_checkpoint(
    all: &[Period],
    tg: &TaxGroup,
    companies: &[Uuid],
    start_idx: usize,
    r_f: usize,
    rc: &mut ReplayCheckpoint,
) {
    if rc.version >= REPLAY_CHECKPOINT_VERSION {
        return;
    }
    if all[..=start_idx].iter().filter_map(|p| filed_at(tg, p)).any(|f| has_sbr_prior_blocker(f.latest().0)) {
        rc.sbr_prior_above_limit = true;
    }
    let first_stepped = if filed_at(tg, &all[start_idx]).is_some() { start_idx + 1 } else { start_idx };
    for (j, p) in all.iter().enumerate().take(r_f + 1).skip(first_stepped) {
        let Some(f) = filed_at(tg, p) else { continue };
        if rc.changed.iter().any(|s| s == &f.start) {
            continue;
        }
        let (r, _, lines) = f.latest();
        if !r.taxable_person || r.sbr_applied || r.income_before_losses <= Decimal::ZERO {
            continue;
        }
        let lines = named(lines, companies.iter().copied());
        let legacy_lost = r.lost_all();
        let closing_bal = if j == r_f {
            Some(&rc.balances)
        } else {
            tg.exit_snapshots.get(&f.start).and_then(|s| s.replay.as_ref()).map(|x| &x.balances)
        };
        if let Some(closing_bal) = closing_bal {
            let mut group_room = round2(r.income_before_losses * Decimal::new(75, 2));
            let mut fits = true;
            for line in &lines {
                if line.pre_grouping_continuity.unwrap_or(!legacy_lost) {
                    let opening = closing_bal.get(&line.company).copied().unwrap_or_default() + line.pre_grouping_used;
                    let cap = round2(line.loss_ceiling().min(group_room));
                    let required = round2(opening.min(cap));
                    fits &= line.pre_grouping_used <= opening
                        && line.pre_grouping_used <= cap
                        && line.pre_grouping_used >= required;
                    group_room = (group_room - required).max(Decimal::ZERO);
                }
            }
            if !fits {
                push_unique(&mut rc.changed, &f.start);
            }
        } else {
            let mut saw_unused_room = false;
            for line in &lines {
                if line.pre_grouping_continuity.unwrap_or(!legacy_lost) {
                    let ceil = line.loss_ceiling();
                    if saw_unused_room && line.pre_grouping_used > Decimal::ZERO {
                        push_unique(&mut rc.changed, &f.start);
                        break;
                    }
                    if ceil > line.pre_grouping_used {
                        saw_unused_room = true;
                    }
                }
            }
        }
    }
    rc.version = REPLAY_CHECKPOINT_VERSION;
}

/// What the group's periods before one carry into it.
struct Carry {
    pool: Vec<LossBlock>,
    interest: Vec<InterestBlock>,
    rd: corporate_tax::RdCarry,
    /// The pre-grouping losses of each company that was a member: one that left keeps its own in the returns it was
    /// filed with.
    balances: BTreeMap<Uuid, Decimal>,
    prior: Vec<PriorPeriod>,
    /// Cumulative Small Business Relief blocker carried forward from a seed filing whose earlier unfiled period
    /// exceeded `SMALL_BUSINESS_LIMIT`.
    sbr_prior_above_limit: bool,
    /// A disclosure of an earlier filed return reaches it.
    corrected: bool,
    /// Filed returns that used more losses or pre-grouping losses than now reach them, or less than the 75% they now
    /// had to: each needs a disclosure of its own (as `ct_filed_return_losses_changed` for a company).
    changed: Vec<String>,
}

impl Carry {
    fn seed_from_filing(&mut self, f: &GroupFiling, companies: &[Uuid]) {
        let (r, b, lines) = f.latest();
        self.balances.clear();
        for line in named(lines, companies.iter().copied()) {
            if !line.company.is_nil() {
                self.balances.insert(line.company, b.get(&line.company).copied().unwrap_or_default());
            }
        }
        self.balances.extend(b.iter().map(|(&id, &x)| (id, x)));
        self.pool = r.losses_after.clone();
        self.interest = r.interest_after.clone();
        self.rd = r.rd_after.clone();
        self.sbr_prior_above_limit |= has_sbr_prior_blocker(r);
        self.changed.clear();
    }

    fn checkpoint(&self) -> ReplayCheckpoint {
        ReplayCheckpoint {
            version: REPLAY_CHECKPOINT_VERSION,
            balances: self.balances.clone(),
            pool: self.pool.clone(),
            interest: self.interest.clone(),
            rd: self.rd.clone(),
            prior: self.prior.clone(),
            sbr_prior_above_limit: self.sbr_prior_above_limit,
            changed: self.changed.clone(),
        }
    }

    fn restore_checkpoint(&mut self, rc: &ReplayCheckpoint) {
        self.balances = rc.balances.clone();
        self.pool = rc.pool.clone();
        self.interest = rc.interest.clone();
        self.rd = rc.rd.clone();
        self.prior = rc.prior.clone();
        self.sbr_prior_above_limit = rc.sbr_prior_above_limit;
        self.changed = rc.changed.clone();
    }
}

/// Steps ordinary replay carry state through a filed group return `f`, keeping `f`'s recorded loss consumption and
/// flagging `f.start` in `c.changed` when its recorded relief no longer fits what reaches it.
fn step_replay_filed(
    c: &mut Carry,
    f: &GroupFiling,
    p: Period,
    companies: &[Uuid],
    transition_ids: &[Uuid],
    tg: &TaxGroup,
) {
    let (r, _, lines) = f.latest();
    let lines = named(lines, companies.iter().copied());
    let (pool, mut fits) = corporate_tax::losses_through(r, &c.pool, p.end);
    let legacy_lost = r.lost_all();
    let mut group_room = if r.taxable_person && !r.sbr_applied && r.income_before_losses > Decimal::ZERO {
        round2(r.income_before_losses * Decimal::new(75, 2))
    } else {
        Decimal::ZERO
    };
    for line in &lines {
        let b = c.balances.entry(line.company).or_insert(line.pre_grouping_available);
        if line.pre_grouping_continuity.unwrap_or(!legacy_lost) {
            if r.sbr_applied {
                fits &= line.pre_grouping_used.is_zero();
            } else {
                let cap = round2(line.loss_ceiling().min(group_room));
                let required = round2((*b).min(cap));
                fits &=
                    line.pre_grouping_used <= *b && line.pre_grouping_used <= cap && line.pre_grouping_used >= required;
                group_room = (group_room - required).max(Decimal::ZERO);
            }
            *b = (*b - line.pre_grouping_used).max(Decimal::ZERO);
        } else {
            *b = Decimal::ZERO;
        }
    }
    for &id in transition_ids {
        if tg.stay_of(id, companies, p.start, p.end).is_some() && !lines.iter().any(|ln| ln.company == id) {
            c.balances.remove(&id);
        }
    }
    let (interest, interest_fits) = corporate_tax::interest_through(r, &c.interest, p.end);
    if !fits || !interest_fits {
        push_unique(&mut c.changed, &p.start.to_string());
    }
    (c.pool, c.rd, c.interest) = (pool, corporate_tax::rd_through(r, &c.rd, p.end), interest);
    if r.taxable_person {
        c.prior.push(PriorPeriod { start: p.start, end: p.end, revenue: r.revenue });
    }
}

struct OpenEnv<'a> {
    all_ms: Vec<&'a Member>,
    parent: usize,
    companies: &'a [Uuid],
    settings: &'a filings::Settings,
    tg: &'a TaxGroup,
    elim_end: Date,
    rd_projects: Vec<Vec<Uuid>>,
    books: Vec<Books>,
    postings: Vec<Vec<Posting>>,
    ids: Vec<consolidation::Identity>,
    cached_elim: Option<(Vec<Option<Date>>, consolidation::Eliminations)>,
    origins: HashMap<(Uuid, Date), Date>,
    /// `left_out` by the period's first day.
    cached_left: HashMap<Date, (Vec<Transfer>, bool)>,
}

impl TaxGroup {
    /// The realisation basis in force in `p`, with the accounts its return was filed with (`GroupFiling::election_accounts`).
    fn election_in(&self, p: &Period) -> Option<corporate_tax::Realisation> {
        let mut all = self.realisation_history.iter().chain(self.realisation.as_ref()).rev();
        let mut election = all.find(|r| v::parse_date(&r.from).is_some_and(|from| from <= p.start))?.clone();
        if let Some(accounts) = filed_at(self, p).and_then(|f| f.election_accounts.as_ref()) {
            election.accounts.clone_from(accounts);
        }
        Some(election)
    }
}

/// The transfers `held` between the members `ms`, by company.
fn transfers(ms: &[&Member], held: Vec<consolidation::Held>) -> Vec<Transfer> {
    held.into_iter()
        .map(|x| Transfer {
            seller: ms[x.seller].id,
            buyer: ms[x.buyer].id,
            seller_name: ms[x.seller].name.clone(),
            buyer_name: ms[x.buyer].name.clone(),
            kind: x.kind.into(),
            number: x.number,
            date: x.date.to_string(),
            amount: round2(x.amount),
            kept_out: None,
        })
        .collect()
}

/// The filed periods right before those of `open` whose returns do not say what their members' transfers left out
/// (`GroupFiling::held_back`): the books of a member that left with one say it.
fn before_open(all: &[Period], tg: &TaxGroup, open: &[Period]) -> Vec<Period> {
    let unsaid = |p: &Period| filed_at(tg, p).is_some_and(|f| f.left_held().is_none());
    all.windows(2).filter(|w| open.contains(&w[1]) && unsaid(&w[0])).map(|w| w[0]).collect()
}

/// `loaded` with the members of `before_open` within the user's reach, and those that left whose holdings can count with
/// another member's in the periods before (`filings::impairments_into`).
async fn with_leavers(
    st: &AppState,
    auth: &Auth,
    l: &Loaded,
    tg: &TaxGroup,
    all: &[Period],
    open: &[Period],
    mut loaded: Vec<Member>,
) -> Vec<Member> {
    let mut periods = before_open(all, tg, open);
    let linked = |m: &Member| m.profile.participations.iter().any(|x| x.issuer_ref.is_some());
    if let Some(last) = open.last()
        && l.ms.iter().chain(&loaded).any(linked)
    {
        periods.extend(all.iter().filter(|p| p.start < last.start));
    }
    let mut ids = tg.historical_members(&l.g.companies, &periods);
    ids.retain(|id| !loaded.iter().any(|m| m.id == *id));
    loaded.extend(load_historical_split(st, auth, &ids).await.0);
    loaded
}

impl<'a> OpenEnv<'a> {
    async fn load(
        st: &AppState,
        all_ms: Vec<&'a Member>,
        parent: usize,
        companies: &'a [Uuid],
        settings: &'a filings::Settings,
        tg: &'a TaxGroup,
        elim_end: Date,
    ) -> AppResult<Self> {
        let mut rd_projects = Vec::with_capacity(all_ms.len());
        let mut books = Vec::with_capacity(all_ms.len());
        for m in &all_ms {
            rd_projects.push(crate::projects::rd_project_ids(st, &m.ctx).await?);
            books.push(Books::load(st, &m.ctx).await?);
        }
        let postings: Vec<Vec<Posting>> = books.iter().map(|b| b.group_postings(Basis::Accrual)).collect();
        let ids = all_ms.iter().map(|m| m.identity.clone()).collect();
        Ok(Self {
            all_ms,
            parent,
            companies,
            settings,
            tg,
            elim_end,
            rd_projects,
            books,
            postings,
            ids,
            cached_elim: None,
            origins: HashMap::new(),
            cached_left: HashMap::new(),
        })
    }

    /// The accounts the realisation basis names now do not leave out what the return of `p` did, filed before it kept them.
    fn accounts_changed(&self, p: &Period) -> bool {
        let Some(f) = filed_at(self.tg, p).filter(|f| f.election_accounts.is_none()) else { return false };
        let election = self.tg.election_in(p);
        let members = self.members_of(p);
        let now = self.all_ms.iter().zip(&self.books).zip(&self.postings).filter(|((m, _), _)| members.contains(&m.id));
        let left_out = now.map(|((_, books), postings)| {
            let pl = books.pl(postings, p.start, p.end, Basis::Accrual);
            round2(corporate_tax::unrealised(books, &pl, election.as_ref(), p.start))
        });
        left_out.sum::<Decimal>() != f.result.unrealised_excluded
    }

    /// The members of the group in `p`, those that left since included.
    fn members_of(&self, p: &Period) -> Vec<Uuid> {
        let mut ids = self.companies.to_vec();
        ids.extend(self.tg.historical_members(self.companies, &[*p]));
        ids.retain(|c| self.tg.stay_of(*c, self.companies, p.start, p.end).is_some());
        ids
    }

    /// What the transfers between the members of `p` still leave out of the group's income on its last day: as its filed
    /// return kept it, else from the books. None when one of those members is out of reach.
    async fn held_back(&self, st: &AppState, p: &Period) -> AppResult<Option<Vec<Transfer>>> {
        match filed_at(self.tg, p).and_then(GroupFiling::left_held) {
            Some(kept) => Ok(Some(kept.clone())),
            None => self.held_by_books(st, p).await,
        }
    }

    /// `held_back` from the members' books.
    async fn held_by_books(&self, st: &AppState, p: &Period) -> AppResult<Option<Vec<Transfer>>> {
        let ids = self.members_of(p);
        let at: Vec<usize> = ids.iter().filter_map(|id| self.all_ms.iter().position(|m| m.id == *id)).collect();
        if at.len() < ids.len() {
            return Ok(None);
        }
        let books: Vec<_> = at.iter().map(|&k| (&self.all_ms[k].ctx, &self.books[k])).collect();
        let known: Vec<_> = at.iter().map(|&k| self.ids[k].clone()).collect();
        let since: Vec<Option<Date>> =
            ids.iter().map(|id| self.tg.stay_of(*id, self.companies, p.start, p.end)).collect();
        let out = consolidation::eliminations(st, &books, &known, Basis::Accrual, &since, p.end).await?;
        let ms: Vec<&Member> = at.iter().map(|&k| self.all_ms[k]).collect();
        Ok(Some(transfers(&ms, out.held)))
    }

    /// Art. 42(9)-(10): the transfers with the companies that left the group on the first day of `p`, and in its last
    /// period (`effective_to`) all of them, as it then ends for every member (CTGTGR1 §8.3); whether what one that left
    /// had is not known.
    async fn left_out(&mut self, st: &AppState, p: &Period) -> AppResult<(Vec<Transfer>, bool)> {
        if let Some(done) = self.cached_left.get(&p.start) {
            return Ok(done.clone());
        }
        let relieved = self.tg.relief_kept.clone().unwrap_or_default();
        let (mut out, mut unknown) = (Vec::new(), false);
        let here = self.members_of(p);
        let day = p.start.previous_day().filter(|_| v::parse_date(&self.tg.effective_from) < Some(p.start));
        if let Some(day) = day {
            // The period before, on the dates it was filed on.
            let filed = self.tg.filed.iter().find(|f| v::parse_date(&f.end) == Some(day));
            let before = match filed.and_then(|f| v::parse_date(&f.start)) {
                Some(start) => filings::ct_interval(self.settings, start, day),
                None => ct_period(self.settings, day),
            };
            let gone: Vec<Uuid> = self.members_of(&before).into_iter().filter(|c| !here.contains(c)).collect();
            if !gone.is_empty() {
                match self.held_back(st, &before).await? {
                    Some(all) => out.extend(all.into_iter().filter_map(|t| t.left(&gone, p.start, &relieved))),
                    None => unknown = true,
                }
            }
        }
        if self.tg.effective_to.as_deref().and_then(v::parse_date) == Some(p.end) {
            let gone: Vec<Uuid> = here.into_iter().filter(|c| *c != self.tg.parent).collect();
            let day = p.end.next_day().unwrap_or(p.end);
            // From the books, whose income it completes: a filed return's `held_back` lacks what a disclosure took in.
            let all = self.held_by_books(st, p).await?.unwrap_or_default();
            out.extend(all.into_iter().filter_map(|t| t.left(&gone, day, &relieved)));
        }
        self.cached_left.insert(p.start, (out.clone(), unknown));
        Ok((out, unknown))
    }

    #[allow(clippy::too_many_arguments)]
    async fn compute_open(
        &mut self,
        st: &AppState,
        p: Period,
        late: bool,
        want_mismatches: bool,
        pool: &[LossBlock],
        prior: &[PriorPeriod],
        sbr_prior_above_limit: bool,
        interest: &[InterestBlock],
        rd: &corporate_tax::RdCarry,
        balances: &BTreeMap<Uuid, Decimal>,
    ) -> AppResult<(corporate_tax::Result, Vec<MemberOut>, Vec<consolidation::Mismatch>)> {
        let stays_now: Vec<Option<Date>> =
            self.all_ms.iter().map(|m| self.tg.stay_of(m.id, self.companies, p.start, p.end)).collect();
        // Every active member of an open period must have a known opening balance provenance (from its stay declaration
        // or a preceding computation/filing that included it).
        for (m, stay_start) in self.all_ms.iter().zip(&stays_now) {
            if stay_start.is_some() && !balances.contains_key(&m.id) {
                return Err(AppError::conflict(
                    "tax_group_incomplete",
                    "An earlier filed period omitted a member of this stay, so its opening pre-grouping loss balance cannot be determined",
                ));
            }
        }
        // Build eliminations strictly from the companies participating in `p`, never passing `None` for a non-member
        // (`None` in `consolidation::eliminations` means "no lower date bound" for consolidated group statements).
        let active_idx: Vec<usize> = (0..self.all_ms.len()).filter(|&k| stays_now[k].is_some()).collect();
        let left_out = self.left_out(st, &p).await?;
        if self.cached_elim.as_ref().is_none_or(|(s, _)| s != &stays_now) {
            let active_books: Vec<_> = active_idx.iter().map(|&k| (&self.all_ms[k].ctx, &self.books[k])).collect();
            let active_ids: Vec<_> = active_idx.iter().map(|&k| self.ids[k].clone()).collect();
            let active_since: Vec<Option<Date>> = active_idx.iter().map(|&k| stays_now[k]).collect();
            let raw = consolidation::eliminations(
                st,
                &active_books,
                &active_ids,
                Basis::Accrual,
                &active_since,
                self.elim_end,
            )
            .await?;
            let mut links = vec![HashMap::new(); self.all_ms.len()];
            let mut adjustments = vec![Vec::new(); self.all_ms.len()];
            let mut capital = vec![HashMap::new(); self.all_ms.len()];
            for (ai, &orig_i) in active_idx.iter().enumerate() {
                links[orig_i] =
                    raw.links[ai].iter().map(|(&doc_id, &(aj, is_sale))| (doc_id, (active_idx[aj], is_sale))).collect();
                adjustments[orig_i] = raw.adjustments[ai].clone();
                capital[orig_i] = raw.capital[ai].clone();
            }
            let all = consolidation::Eliminations { links, adjustments, capital, ..Default::default() };
            self.cached_elim = Some((stays_now.clone(), all));
        }
        let group = &self.cached_elim.as_ref().expect("populated").1;
        let active = |i: usize| stays_now[i].is_some();
        let ic = &group.links;
        let sides: Vec<Side> = self.postings.iter().enumerate().map(|(i, p)| group.side(i, p)).collect();
        if self.tg.election_in(&p).is_some_and(|r| r.option == "fair_value")
            && self.all_ms.iter().enumerate().any(|(i, x)| active(i) && x.profile.bank_or_insurer)
        {
            return Err(AppError::conflict(
                "bank_capital_only",
                "A Tax Group with a bank or insurer must change or withdraw a fair value election with FTA approval.",
            ));
        }
        let active_ids: Vec<Uuid> = active_idx.iter().map(|&k| self.all_ms[k].id).collect();
        let ordered_ids = self.tg.ordered_member_ids(self.companies, &active_ids, p.start, p.end);
        let ordered_indices: Vec<usize> =
            ordered_ids.iter().filter_map(|id| self.all_ms.iter().position(|m| m.id == *id)).collect();
        let (left, unknown) = left_out;
        let mut inputs = Vec::with_capacity(ordered_indices.len());
        let kind = |code: &str| self.books[self.parent].account(code).kind;
        let elim = consolidation::eliminated_pl(&sides, kind, p.start, p.end);
        let group_from = v::parse_date(&self.tg.effective_from);
        let mut continuity = true;
        for i in ordered_indices {
            let m = self.all_ms[i];
            let Some(stay_start) = stays_now[i] else {
                continue;
            };
            let (mut adj, choices) = filings::ct_choices(st, &m.ctx, p.start).await?;
            if m.profile.connected_limit_exempt() {
                adj.remove("connected_excess"); // Art. 36(6)
            }
            // The member's transfer pricing values on its dealings outside the group (Art. 34-36), those with another
            // member before both were in it among them.
            let sales = self.books[i].invoices().iter().map(|s| (s.id, ledger::sale_from(s)));
            let purchases = self.books[i].expenses().iter().map(|e| (e.id, ledger::purchase_from(e)));
            let before: HashSet<Uuid> = sales
                .chain(purchases)
                .filter_map(|(id, from)| {
                    let both = Some(stay_start).max(stays_now[ic[i].get(&id)?.0]);
                    (Some(from?.0) < both).then_some(id)
                })
                .collect();
            let within = |id| ic[i].contains_key(&id) && !before.contains(&id);
            let (mut gaps, tp_across) = filings::group_tp(st, &m.ctx, &m.profile, p.start, within).await?;
            // The group eliminates what a document between members books, whatever its day, but keeps the depreciation and
            // the disposal of an asset bought before (`consolidation::Side::link`): MD 134/2023 Art. 3(1) limits those.
            gaps.internal = ic[i].keys().copied().collect();
            for e in self.books[i].expenses().iter().filter(|e| e.data.capitalize && before.contains(&e.id)) {
                gaps.internal.remove(&e.id);
            }
            gaps.cost.retain(|id, _| !gaps.internal.contains(id));
            gaps.income.retain(|id, _| !gaps.internal.contains(id));
            if i == self.parent {
                continuity = choices.loss_continuity.unwrap_or(true);
            }
            // CTGTGR1 §8.4.5. Even the decision not to elect binds every joining member.
            let in_group = |q: &Period| {
                let mut profile = m.profile.clone();
                profile.realisation = self.tg.election_in(q);
                profile.realisation_history.clear();
                let others = self.all_ms.iter().filter(|other| {
                    other.id != m.id && self.tg.stay_of(other.id, self.companies, q.start, q.end).is_some()
                });
                let holdings = others.flat_map(|other| &other.profile.participations);
                (profile, holdings.filter(|x| x.issuer_ref.is_some()).cloned().collect::<Vec<_>>())
            };
            let (deducted, asked) = filings::impairments_into(
                st,
                &m.ctx,
                &self.books[i],
                &m.profile,
                in_group,
                |q| self.accounts_changed(q),
                stay_start,
                p.start,
            )
            .await?;
            let (profile, other_holdings) = in_group(&p);
            let other_holdings: Vec<_> = other_holdings.iter().collect();
            let (mut input, _) = corporate_tax::period_input(
                &self.books[i],
                &profile,
                &other_holdings,
                p.start,
                p.end,
                false,
                &choices,
                &adj,
                gaps,
                &deducted,
                false,
                vec![],
                vec![],
                vec![],
            );
            input.accrual.unclear.extend(asked);
            // The group and each member use external interest only. Netting the
            // two sides is insufficient when allocating a cap or excluding a bank.
            let internal: Vec<_> = self.postings[i]
                .iter()
                .filter(|x| (p.start..=p.end).contains(&x.date) && sides[i].link(x).is_some())
                .cloned()
                .collect();
            let codes = self.books[i].depreciation_codes();
            // What Taxable Income deducts of the depreciation in these entries (`corporate_tax::deducted_depreciation`).
            let deducted = |postings: &[Posting]| {
                let lines = postings.iter().filter(|x| (p.start..=p.end).contains(&x.date)).flat_map(|x| &x.lines);
                let booked = lines.filter(|l| codes.contains(&l.account)).map(|l| l.debit - l.credit).sum();
                let tax = self.books[i].tax_summary(postings, p.start, p.end, |_| true);
                corporate_tax::deducted_depreciation(booked, &tax)
            };
            if !internal.is_empty() {
                let pl = self.books[i].pl(&internal, p.start, p.end, Basis::Accrual);
                let (expense, income) = corporate_tax::interest(&self.books[i], &pl, &m.profile.interest_accounts);
                input.accrual.interest_expense -= expense;
                input.accrual.interest_income -= income;
                input.accrual.net_interest -= expense - income;
                input.accrual.depreciation -= deducted(&internal);
            }
            // The buyer depreciates the transfer price. EBITDA and tax tags follow
            // the same change to group cost as profit, including in later years.
            input.accrual.depreciation += deducted(&group.adjustments[i]);
            let tagged = |postings: &[Posting]| {
                corporate_tax::add_backs(
                    &self.books[i].tax_summary(postings, p.start, p.end, |_| true),
                    &BTreeMap::new(),
                )
                .unrounded()
            };
            if let Some(claim) = &mut input.rd {
                claim.projects.retain(|x| self.rd_projects[i].contains(&x.project_id));
            }
            let pre_grouping = balances.get(&m.id).copied().unwrap_or_default();
            // Test ownership continuity even when the opening balance is 0 if the member brought pre-grouping losses
            // into this stay (a later disclosure of an earlier period could restore them; Art. 39, 42(5)).
            let had_pre_grouping = pre_grouping > Decimal::ZERO
                || self.tg.stay_declared(m.id, self.companies, stay_start).is_some_and(|d| d > Decimal::ZERO)
                || self.tg.stay_filings(m.id, self.companies, stay_start, p.end).iter().any(|f| {
                    f.latest().1.get(&m.id).is_some_and(|b| *b > Decimal::ZERO)
                        || named(f.latest().2, self.companies.iter().copied())
                            .iter()
                            .any(|ln| ln.company == m.id && ln.pre_grouping_available > Decimal::ZERO)
                });
            let pre_grouping_continuity = if m.profile.listed {
                true
            } else if let Some(kept) = choices.loss_continuity {
                kept
            } else if had_pre_grouping && let Some(s) = &m.settings {
                let since = match self.origins.get(&(m.id, stay_start)) {
                    Some(&date) => date,
                    None => {
                        let date = filings::pre_grouping_since(st, &m.ctx, s, &m.profile, stay_start).await?;
                        self.origins.insert((m.id, stay_start), date);
                        date
                    }
                };
                crate::registers::continuity_keeps(st, &m.ctx, &[since], p.end).await?[0].unwrap_or(true)
            } else {
                true
            };
            let basis_change = if stay_start == p.start {
                filings::joins_from_cash(st, &m.ctx, &self.books[i], &m.profile, stay_start).await?
            } else {
                Decimal::ZERO
            };
            // On the line of the one that transferred, the Parent's for one no longer here (CTGTGR1 §6.3.2, example 13).
            let parent = i == self.parent;
            let mine = |t: &&Transfer| t.seller == m.id || (parent && !active_ids.contains(&t.seller));
            let transfers = left.iter().filter(mine).cloned().collect();
            inputs.push(MemberIn {
                company: m.id,
                joined_on: Some(stay_start).filter(|&d| group_from.is_some_and(|f| d > f)),
                figures: input.accrual,
                eliminated_income: elim[i].0
                    - group.pl_adjustment(i, p.start, p.end, crate::ledger::AccountType::Income),
                eliminated_costs: elim[i].1
                    + group.pl_adjustment(i, p.start, p.end, crate::ledger::AccountType::Expense),
                eliminated_add_backs: tagged(&internal) - tagged(&group.adjustments[i]),
                foreign_tax: input.foreign_tax,
                basis_change,
                pre_grouping,
                pre_grouping_continuity,
                mne_member: input.mne_member,
                interest_excluded: m.profile.bank_or_insurer,
                rd: input.rd,
                tp_across,
                transfers,
                transfers_unknown: parent && unknown,
            });
        }
        if late && !inputs.iter().any(|m| m.rd.as_ref().is_some_and(|c| c.accepted_late)) {
            inputs.iter_mut().for_each(|m| m.rd = None);
        }
        let first = self.settings.ct_irregular(p.start);
        let mut prior_periods = prior.to_vec();
        let sbr_from = corporate_tax::sbr_window().0;
        let sbr_limit = Decimal::from(corporate_tax::SMALL_BUSINESS_LIMIT);
        if sbr_prior_above_limit
            && p.start > sbr_from
            && !prior_periods.iter().any(|q| q.start >= sbr_from && q.end < p.start && q.revenue > sbr_limit)
        {
            prior_periods.push(PriorPeriod {
                start: sbr_from,
                end: p.start.previous_day().unwrap_or(sbr_from),
                revenue: sbr_limit + Decimal::ONE,
            });
        }
        let (r, lines) = compute(
            p.start,
            p.end,
            first,
            &inputs,
            pool.to_vec(),
            prior_periods,
            continuity,
            interest.to_vec(),
            rd.clone(),
        )?;
        let mismatches = if want_mismatches {
            let (_, mut mismatches) = consolidation::matrix(
                &sides,
                |i, c| {
                    let a = self.books[i].account(c);
                    (a.kind, a.role)
                },
                Some(p.start),
                p.end,
            );
            let pos: HashMap<usize, usize> = self
                .all_ms
                .iter()
                .enumerate()
                .filter_map(|(i, m)| lines.iter().position(|l| l.company == m.id).map(|k| (i, k)))
                .collect();
            for mm in &mut mismatches {
                if let (Some(&s), Some(&b)) = (pos.get(&mm.seller), pos.get(&mm.buyer)) {
                    (mm.seller, mm.buyer) = (s, b);
                }
            }
            mismatches
        } else {
            Vec::new()
        };
        Ok((r, lines, mismatches))
    }
}

/// Refreshes or backfills `exit_snapshots` on Parent saves: recomputes all accessible unfiled gaps (reusing
/// persisted checkpoints only across earlier gaps whose former Subsidiary is already unavailable), repairs any
/// recoverable contiguous `version < EXIT_SNAPSHOT_VERSION` segments, and propagates substantive historical
/// computation failures (such as `bank_capital_only` or `tax_group_incomplete`) instead of silently freezing stale
/// checkpoints.
pub(crate) async fn try_backfill_exit_snapshots(
    st: &AppState,
    auth: &Auth,
    g: &consolidation::GroupData,
    tg: &TaxGroup,
) -> AppResult<BTreeMap<String, ExitSnapshot>> {
    if !tg.needs_snapshot_refresh() {
        return Ok(tg.exit_snapshots.clone());
    }
    let mut copy = tg.clone();
    match members(st, auth, &g.companies).await {
        Ok(ms) => {
            if let Some(parent) = ms.iter().position(|m| m.id == copy.parent)
                && let Some(settings) = ms[parent].settings.clone()
                && let Ok(all) = periods(&settings, &copy)
                && !all.is_empty()
            {
                let l = Loaded { g: g.clone(), tg: copy.clone(), ms, parent, settings, all };
                match refresh_exit_snapshots(st, auth, &l, &mut copy, Some(Date::MAX)).await {
                    Ok(()) => {
                        if copy.has_full_results()
                            && copy.exit_snapshots.values().any(|s| s.version < EXIT_SNAPSHOT_VERSION)
                        {
                            copy.reconstruct_recoverable_segments(&g.companies);
                        }
                        return Ok(copy.exit_snapshots);
                    }
                    Err(AppError::Api { code: "historical_member_unavailable", .. }) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        Err(AppError::Api { code: "company_access", .. }) => {}
        Err(err) => return Err(err),
    }
    if !tg.exit_snapshots.is_empty() && tg.has_unfiled_gap_in_walk() {
        copy.reconstruct_recoverable_segments(&g.companies);
        return Ok(copy.exit_snapshots);
    }
    copy.backfill_exit_snapshots_pure(&g.companies);
    Ok(copy.exit_snapshots)
}

enum RefreshErr {
    /// Every unavailable historical gap encountered lay strictly before `preserve_before` (an unaffected prefix), with
    /// no persisted checkpoint to resume from.
    UnavailableBeforeCutoff,
    Other(AppError),
}

impl From<AppError> for RefreshErr {
    fn from(err: AppError) -> Self {
        Self::Other(err)
    }
}

/// Invalidates downstream legacy filings (`prior_filings: None`) starting after `changed_start` and refreshes
/// `exit_snapshots`, falling back to leaving those legacy filings unstamped ONLY when the unavailable historical gap
/// lies strictly before `changed_start` (an unaffected prefix). When the inaccessible gap is at or after
/// `changed_start`, downstream invalidation is preserved and `409 historical_member_unavailable` is propagated.
async fn refresh_after_filing_change(
    st: &AppState,
    auth: &Auth,
    l: &Loaded,
    tg: &mut TaxGroup,
    changed_start: Date,
) -> AppResult<bool> {
    let mut stamped_tg = tg.clone();
    let stamped = invalidate_legacy_prior(&mut stamped_tg, changed_start);
    match refresh_exit_snapshots_inner(st, auth, l, &mut stamped_tg, Some(changed_start)).await {
        Ok(()) => {
            *tg = stamped_tg;
            Ok(stamped)
        }
        Err(RefreshErr::UnavailableBeforeCutoff) if stamped => {
            refresh_exit_snapshots(st, auth, l, tg, Some(changed_start)).await?;
            Ok(false)
        }
        Err(RefreshErr::UnavailableBeforeCutoff) => Err(historical_member_unavailable()),
        Err(RefreshErr::Other(err)) => Err(err),
    }
}

async fn refresh_exit_snapshots(
    st: &AppState,
    auth: &Auth,
    l: &Loaded,
    tg: &mut TaxGroup,
    preserve_before: Option<Date>,
) -> AppResult<()> {
    refresh_exit_snapshots_inner(st, auth, l, tg, preserve_before).await.map_err(|e| match e {
        RefreshErr::UnavailableBeforeCutoff => historical_member_unavailable(),
        RefreshErr::Other(err) => err,
    })
}

/// Computes and stores chronological exit snapshots (and Parent-only ordinary-replay checkpoints) on `tg` whenever any
/// filed return has a voluntary disclosure or stale prior-filing provenance: recomputes every accessible unfiled period
/// from the members' books and applies one shared 75% ceiling per filed period (CT Law Arts. 37, 42; MD 301/2024
/// Art. 7). When a former Subsidiary in an earlier unfiled gap strictly before `preserve_before` is unavailable (or a
/// legacy calendar overlap skipped an unfiled predecessor strictly before `preserve_before`), falls back to the
/// earliest persisted snapshot covering that blocked gap so unrelated later changes never fail on sold Subsidiaries or
/// overwrite book-derived snapshots while still recomputing any later accessible gaps.
async fn refresh_exit_snapshots_inner(
    st: &AppState,
    auth: &Auth,
    l: &Loaded,
    tg: &mut TaxGroup,
    preserve_before: Option<Date>,
) -> Result<(), RefreshErr> {
    let all = periods(&l.settings, tg)?;
    let Some(start_idx) = earliest_invalid_idx(&all, tg, all.len()) else {
        tg.exit_snapshots.clear();
        return Ok(());
    };
    let Some(last_filed_idx) = all.iter().rposition(|p| filed_at(tg, p).is_some()) else {
        tg.exit_snapshots.clear();
        return Ok(());
    };
    let needed_open_full: Vec<Period> =
        all[start_idx..=last_filed_idx].iter().copied().filter(|p| filed_at(tg, p).is_none()).collect();
    let hist_ids_full = tg.historical_members(&l.g.companies, &needed_open_full);
    let (loaded_hist, unavailable) = if hist_ids_full.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        load_historical_split(st, auth, &hist_ids_full).await
    };
    let uncovered_idx = last_uncovered_predecessor_idx(&all, tg, start_idx, last_filed_idx + 1, start_idx + 1);

    // Only reuse a persisted snapshot prefix strictly before `preserve_before` when an earlier unfiled gap cannot be
    // opened due to an unavailable former Subsidiary or a legacy calendar overlap skipping an unfiled predecessor;
    // otherwise recompute every accessible gap and upgrade older snapshot versions cleanly.
    let mut resume_idx: Option<usize> = None;
    if !unavailable.is_empty() || uncovered_idx.is_some() {
        let Some(cutoff) = preserve_before else {
            return Err(RefreshErr::Other(if uncovered_idx.is_some() {
                uncovered_period_error()
            } else {
                historical_member_unavailable()
            }));
        };
        let last_blocked_idx = if !unavailable.is_empty() {
            let idx = (start_idx..=last_filed_idx)
                .filter(|&i| {
                    filed_at(tg, &all[i]).is_none()
                        && unavailable
                            .iter()
                            .any(|&id| tg.stay_of(id, &l.g.companies, all[i].start, all[i].end).is_some())
                })
                .max();
            let Some(idx) = idx else {
                return Err(RefreshErr::Other(historical_member_unavailable()));
            };
            if all[idx].start >= cutoff {
                return Err(RefreshErr::Other(historical_member_unavailable()));
            }
            Some(idx)
        } else {
            None
        };
        if let Some(u_idx) = uncovered_idx
            && all[u_idx].start >= cutoff
        {
            return Err(RefreshErr::Other(uncovered_period_error()));
        }
        // Allow skipping leading clean periods that predate the first existing snapshot (older upgraded records),
        // while requiring contiguous snapshots from the first existing snapshot through the chosen resume point.
        let mut seen_any_snap = false;
        let mut contiguous = true;
        for (i, p) in all.iter().enumerate().take(last_filed_idx + 1).skip(start_idx) {
            if p.start >= cutoff {
                break;
            }
            if let Some(f) = filed_at(tg, p) {
                if tg.exit_snapshots.contains_key(&f.start) {
                    seen_any_snap = true;
                    if contiguous && last_blocked_idx.is_none_or(|b| i > b) && uncovered_idx.is_none_or(|u| i >= u) {
                        resume_idx = Some(i);
                        break;
                    }
                } else if seen_any_snap {
                    contiguous = false;
                }
            }
        }
        if resume_idx.is_none() {
            if uncovered_idx.is_some() {
                return Err(RefreshErr::Other(uncovered_period_error()));
            }
            return Err(RefreshErr::UnavailableBeforeCutoff);
        }
    }

    let walk_start = resume_idx.map_or(start_idx, |r| r + 1);
    let mut walk = ExitWalk::default();
    let mut walk_active = false;
    let mut snapshots = BTreeMap::new();
    let mut walk_prior: Vec<PriorPeriod> = Vec::new();
    let mut walk_sbr_prior_above_limit = false;
    let mut replay_carry = Carry {
        pool: Vec::new(),
        interest: Vec::new(),
        rd: corporate_tax::RdCarry::default(),
        balances: BTreeMap::new(),
        prior: Vec::new(),
        sbr_prior_above_limit: false,
        corrected: true,
        changed: Vec::new(),
    };
    let mut replay_active = false;
    let mut base_version = EXIT_SNAPSHOT_VERSION;
    let mut seen: Vec<&GroupFiling> = Vec::new();
    let mut has_unresolved = false;
    let mut had_open_since_prev_filed = false;
    for (i, p) in all.iter().enumerate().take(walk_start) {
        if let Some(f) = filed_at(tg, p) {
            let r = f.latest().0;
            if has_sbr_prior_blocker(r) {
                walk_sbr_prior_above_limit = true;
                replay_carry.sbr_prior_above_limit = true;
            }
            if r.taxable_person {
                let pp = PriorPeriod { start: p.start, end: p.end, revenue: r.revenue };
                walk_prior.push(pp.clone());
                replay_carry.prior.push(pp);
            }
            if i >= start_idx
                && let Some(snap) = tg.exit_snapshots.get(&f.start)
            {
                let mut snap = snap.clone();
                if let Some(rc) = snap.replay.as_mut()
                    && rc.version < REPLAY_CHECKPOINT_VERSION
                {
                    migrate_legacy_replay_checkpoint(&all, tg, &l.g.companies, start_idx, i, rc);
                }
                snapshots.insert(f.start.clone(), snap);
            }
            seen.push(f);
        }
    }
    if walk_start > last_filed_idx {
        tg.exit_snapshots = snapshots;
        if tg.has_full_results() && tg.exit_snapshots.values().any(|s| s.version < EXIT_SNAPSHOT_VERSION) {
            tg.reconstruct_recoverable_segments(&l.g.companies);
        }
        return Ok(());
    }
    if let Some(r_idx) = resume_idx {
        let f_res = filed_at(tg, &all[r_idx]).expect("resume_idx is filed");
        let snap = snapshots.get(&f_res.start).expect("resume_idx has snapshot");
        let Some(rc) = &snap.replay else {
            return Err(RefreshErr::Other(if uncovered_idx.is_some() {
                uncovered_period_error()
            } else {
                historical_member_unavailable()
            }));
        };
        walk.pre_bal = snap.pre_grouping.clone();
        walk.pool = snap.group_losses.clone();
        walk.interest = snap.group_interest.clone();
        walk.rd = snap.group_rd.clone();
        walk.member_changed = snap.member_losses_changed.clone();
        walk.group_losses_changed = snap.group_losses_changed.clone();
        walk.group_interest_changed = snap.group_interest_changed.clone();
        walk_active = true;
        has_unresolved = walk_diverged(&walk, f_res, &l.g.companies);
        base_version = snap.version.min(EXIT_SNAPSHOT_VERSION);
        replay_carry.restore_checkpoint(rc);
        walk_prior = rc.prior.clone();
        walk_sbr_prior_above_limit = rc.sbr_prior_above_limit;
        replay_active = true;
    }
    let needed_open: Vec<Period> =
        all[walk_start..=last_filed_idx].iter().copied().filter(|p| filed_at(tg, p).is_none()).collect();
    let mut transition_ids = l.g.companies.clone();
    for id in tg.historical_members(&l.g.companies, &all[walk_start..=last_filed_idx]) {
        if !transition_ids.contains(&id) {
            transition_ids.push(id);
        }
    }
    let needed_hist_ids = tg.historical_members(&l.g.companies, &needed_open);
    let extra: Vec<Member> = loaded_hist.into_iter().filter(|m| needed_hist_ids.contains(&m.id)).collect();
    let extra = with_leavers(st, auth, l, tg, &all, &needed_open, extra).await;
    let mut open_env = if needed_open.is_empty() {
        None
    } else {
        let all_ms: Vec<&Member> = l.ms.iter().chain(&extra).collect();
        Some(OpenEnv::load(st, all_ms, l.parent, &l.g.companies, &l.settings, tg, all[last_filed_idx].end).await?)
    };
    for (i, p) in all.iter().enumerate().take(last_filed_idx + 1).skip(walk_start) {
        let is_open = filed_at(tg, p).is_none() && needed_open.contains(p);
        for &id in &transition_ids {
            let Some(stay_start) = tg.stay_of(id, &l.g.companies, p.start, p.end) else {
                walk.pre_bal.remove(&id);
                walk.member_changed.remove(&id);
                replay_carry.balances.remove(&id);
                continue;
            };
            let prev_stay = i.checked_sub(1).and_then(|j| tg.stay_of(id, &l.g.companies, all[j].start, all[j].end));
            if stay_start == p.start || prev_stay != Some(stay_start) {
                walk.member_changed.remove(&id);
                match tg.stay_declared(id, &l.g.companies, stay_start) {
                    Some(declared) => {
                        walk.pre_bal.insert(id, declared);
                        replay_carry.balances.insert(id, declared);
                    }
                    None if is_open => {
                        return Err(RefreshErr::Other(AppError::conflict(
                            "tax_group_incomplete",
                            "An earlier stay's pre-grouping losses were not recorded for a former or re-admitted member, so this historical period cannot be computed or marked filed",
                        )));
                    }
                    None => {
                        walk.pre_bal.remove(&id);
                        replay_carry.balances.remove(&id);
                    }
                }
            }
        }
        if let Some(f) = filed_at(tg, p) {
            let verified_provenance = seen.is_empty() || f.incorporated_filings().is_some();
            let clean = !walk_active
                || (incorporates_all(f, &seen) && verified_provenance && !has_unresolved && !had_open_since_prev_filed);
            if clean {
                walk.seed_from_filing(f, &l.g.companies);
                walk_sbr_prior_above_limit |= has_sbr_prior_blocker(f.latest().0);
                walk_active = true;
            } else {
                walk.step_filed(f, &l.g.companies, false);
            }
            has_unresolved = walk_diverged(&walk, f, &l.g.companies);
            if !replay_active {
                replay_carry.seed_from_filing(f, &l.g.companies);
                if f.latest().0.taxable_person {
                    replay_carry.prior.push(PriorPeriod { start: p.start, end: p.end, revenue: f.latest().0.revenue });
                }
                replay_active = true;
            } else {
                step_replay_filed(&mut replay_carry, f, *p, &l.g.companies, &transition_ids, tg);
            }
            let lines = named(f.latest().2, l.g.companies.iter().copied());
            let mut snap = walk.snapshot(&lines);
            snap.version = base_version;
            snap.replay = Some(replay_carry.checkpoint());
            snapshots.insert(f.start.clone(), snap);
            if f.latest().0.taxable_person {
                walk_prior.push(PriorPeriod { start: p.start, end: p.end, revenue: f.latest().0.revenue });
            }
            had_open_since_prev_filed = false;
            seen.push(f);
        } else if is_open && let Some(env) = &mut open_env {
            let late = filings::today() > p.due;
            let same_as_walk = replay_carry.balances == walk.pre_bal
                && replay_carry.pool == walk.pool
                && replay_carry.interest == walk.interest
                && replay_carry.rd == walk.rd
                && replay_carry.prior == walk_prior
                && replay_carry.sbr_prior_above_limit == walk_sbr_prior_above_limit;
            let (r, lines, _) = env
                .compute_open(
                    st,
                    *p,
                    late,
                    false,
                    &walk.pool,
                    &walk_prior,
                    walk_sbr_prior_above_limit,
                    &walk.interest,
                    &walk.rd,
                    &walk.pre_bal,
                )
                .await?;
            walk.rd = r.rd_after.clone();
            if r.taxable_person {
                (walk.pool, walk.interest) = (r.losses_after.clone(), r.interest_after.clone());
                for ln in &lines {
                    let b = walk.pre_bal.entry(ln.company).or_default();
                    *b = if ln.pre_grouping_continuity == Some(false) {
                        Decimal::ZERO
                    } else {
                        (*b - ln.pre_grouping_used).max(Decimal::ZERO)
                    };
                }
                walk_prior.push(PriorPeriod { start: p.start, end: p.end, revenue: r.revenue });
            }
            let (rr, rlines) = if same_as_walk {
                (r, lines)
            } else {
                let (rr, rlines, _) = env
                    .compute_open(
                        st,
                        *p,
                        late,
                        false,
                        &replay_carry.pool,
                        &replay_carry.prior,
                        replay_carry.sbr_prior_above_limit,
                        &replay_carry.interest,
                        &replay_carry.rd,
                        &replay_carry.balances,
                    )
                    .await?;
                (rr, rlines)
            };
            replay_carry.rd = rr.rd_after.clone();
            if rr.taxable_person {
                (replay_carry.pool, replay_carry.interest) = (rr.losses_after.clone(), rr.interest_after.clone());
                for ln in &rlines {
                    let b = replay_carry.balances.entry(ln.company).or_default();
                    *b = if ln.pre_grouping_continuity == Some(false) {
                        Decimal::ZERO
                    } else {
                        (*b - ln.pre_grouping_used).max(Decimal::ZERO)
                    };
                }
                replay_carry.prior.push(PriorPeriod { start: p.start, end: p.end, revenue: rr.revenue });
            }
            replay_active = true;
            walk_active = true;
            had_open_since_prev_filed = true;
        }
    }
    tg.exit_snapshots = snapshots;
    if resume_idx.is_some()
        && tg.has_full_results()
        && tg.exit_snapshots.values().any(|s| s.version < EXIT_SNAPSHOT_VERSION)
    {
        tg.reconstruct_recoverable_segments(&l.g.companies);
    }
    Ok(())
}

/// Replays the group's periods up to `idx`: from the latest filed return before it (what it carried forward, as its last
/// disclosure left it), or from the earliest filed return whose disclosure or stale prior-filing provenance affects later
/// returns, so that change passes through the returns after it; else from the group's first period, so no loss is
/// dropped however old. A filed return keeps what it used (`corporate_tax::losses_through`, `rd_through`); the others
/// are computed from the books. Returns what reaches `idx` and, when it is not filed, its computation. `tg` is the
/// group's (or one with a disclosure not recorded yet). An earlier period not marked filed by its due date claims R&D
/// Tax Credit late: none unless the FTA accepted it (CD 215/2025 Art. 9(3)), as `file_period` refuses it.
async fn replay(
    st: &AppState,
    auth: &Auth,
    l: &Loaded,
    tg: &TaxGroup,
    idx: usize,
    snapshot_before: Option<Date>,
) -> AppResult<(Carry, Option<Computed>)> {
    let all = &l.all;
    let filed = |p: &Period| filed_at(tg, p);
    let earlier: Vec<usize> = (0..idx).filter(|i| filed(&all[*i]).is_some()).collect();
    let invalid_start = earliest_invalid_idx(all, tg, idx);
    let mut c = Carry {
        pool: Vec::new(),
        interest: Vec::new(),
        rd: corporate_tax::RdCarry::default(),
        balances: BTreeMap::new(),
        prior: Vec::new(),
        sbr_prior_above_limit: false,
        corrected: invalid_start.is_some(),
        changed: Vec::new(),
    };
    let mut from = 0;
    let seed_idx = match invalid_start {
        Some(s) => {
            if filed(&all[s]).is_some() {
                Some(s)
            } else {
                earlier.iter().copied().rev().find(|&i| i < s)
            }
        }
        None => earlier.last().copied(),
    };
    if let Some(s) = seed_idx {
        for &i in earlier.iter().filter(|i| **i <= s) {
            let (r, _, _) = filed(&all[i]).expect("filed").latest();
            if has_sbr_prior_blocker(r) {
                c.sbr_prior_above_limit = true;
            }
            if r.taxable_person {
                c.prior.push(PriorPeriod { start: all[i].start, end: all[i].end, revenue: r.revenue });
            }
        }
        c.seed_from_filing(filed(&all[s]).expect("filed"), &l.g.companies);
        from = s + 1;
    }
    if filed(&all[idx]).is_some() && last_uncovered_predecessor_idx(all, tg, idx, idx + 1, from) == Some(idx) {
        return Err(uncovered_period_error());
    }
    if let Some(u_idx) = last_uncovered_predecessor_idx(all, tg, 0, idx, from) {
        let Some(cutoff) = snapshot_before.filter(|&cutoff| all[u_idx].start < cutoff) else {
            return Err(uncovered_period_error());
        };
        let _ = cutoff;
        let Some(rc) = tg.exit_snapshots.get(&all[u_idx].start.to_string()).and_then(|snap| snap.replay.as_ref())
        else {
            return Err(uncovered_period_error());
        };
        let mut rc = rc.clone();
        migrate_legacy_replay_checkpoint(all, tg, &l.g.companies, invalid_start.unwrap_or(0), u_idx, &mut rc);
        c.restore_checkpoint(&rc);
        c.corrected = true;
        from = u_idx + 1;
    }
    let until = if filed(&all[idx]).is_some() { idx } else { idx + 1 };
    let mut open_periods: Vec<Period> = all[from..until].iter().copied().filter(|p| filed(p).is_none()).collect();
    let extra = if open_periods.is_empty() {
        Vec::new()
    } else {
        let (loaded_hist, unavailable) =
            load_historical_split(st, auth, &tg.historical_members(&l.g.companies, &open_periods)).await;
        if unavailable.is_empty() {
            loaded_hist
        } else {
            // When a former Subsidiary from an earlier unfiled gap is no longer accessible, resume from the earliest
            // persisted checkpoint after that blocked gap so later accessible gaps are still recomputed and ordinary
            // replay preserves recorded consumption and cumulative SBR revenue history.
            let last_blocked_idx = (from..until)
                .filter(|&i| {
                    filed(&all[i]).is_none()
                        && unavailable
                            .iter()
                            .any(|&id| tg.stay_of(id, &l.g.companies, all[i].start, all[i].end).is_some())
                })
                .max();
            let resume_f = if let Some(cutoff) = snapshot_before
                && let Some(blocked) = last_blocked_idx
            {
                earlier.iter().copied().find(|&f_i| {
                    f_i > blocked
                        && f_i >= from
                        && all[f_i].start < cutoff
                        && tg.exit_snapshots.contains_key(&all[f_i].start.to_string())
                })
            } else {
                None
            };
            let Some(r_f) = resume_f else {
                return Err(historical_member_unavailable());
            };
            let snap = tg.exit_snapshots.get(&all[r_f].start.to_string()).expect("checked");
            let Some(rc) = &snap.replay else {
                return Err(historical_member_unavailable());
            };
            let mut rc = rc.clone();
            migrate_legacy_replay_checkpoint(all, tg, &l.g.companies, invalid_start.unwrap_or(0), r_f, &mut rc);
            c.restore_checkpoint(&rc);
            from = r_f + 1;
            open_periods = all[from..until].iter().copied().filter(|p| filed(p).is_none()).collect();
            let needed_ids = tg.historical_members(&l.g.companies, &open_periods);
            loaded_hist.into_iter().filter(|m| needed_ids.contains(&m.id)).collect()
        }
    };
    let extra = with_leavers(st, auth, l, tg, all, &open_periods, extra).await;
    // Stay transitions run over current + historical member IDs even when `open_periods` is empty (all filed) so a
    // disclosure of a former member's second stay resets from its second stay's declaration rather than reusing an
    // earlier stay's balance.
    let mut transition_ids = l.g.companies.clone();
    for id in tg.historical_members(&l.g.companies, &all[from..=idx]) {
        if !transition_ids.contains(&id) {
            transition_ids.push(id);
        }
    }
    let mut open_env = if open_periods.is_empty() {
        None
    } else {
        let all_ms: Vec<&Member> = l.ms.iter().chain(&extra).collect();
        Some(OpenEnv::load(st, all_ms, l.parent, &l.g.companies, &l.settings, tg, all[idx].end).await?)
    };
    let mut shown = None;
    for (i, p) in all.iter().enumerate().take(idx + 1).skip(from) {
        let is_open = i < until && filed(p).is_none();
        // A member starting a stay at `p` (whether first stay or re-admission) begins from the pre-grouping losses
        // declared for that stay (Art. 42(3)), never from another stay's balance (Art. 42(6)).
        for &id in &transition_ids {
            let Some(stay_start) = tg.stay_of(id, &l.g.companies, p.start, p.end) else {
                c.balances.remove(&id);
                continue;
            };
            let prev_stay = i.checked_sub(1).and_then(|j| tg.stay_of(id, &l.g.companies, all[j].start, all[j].end));
            if stay_start == p.start || prev_stay != Some(stay_start) {
                match tg.stay_declared(id, &l.g.companies, stay_start) {
                    Some(declared) => {
                        c.balances.insert(id, declared);
                    }
                    None if is_open => {
                        return Err(AppError::conflict(
                            "tax_group_incomplete",
                            "An earlier stay's pre-grouping losses were not recorded for a former or re-admitted member, so this historical period cannot be computed or marked filed",
                        ));
                    }
                    None => {
                        c.balances.remove(&id);
                    }
                }
            }
        }
        if i == until {
            break;
        }
        if let Some(f) = filed(p) {
            // A filed return keeps what it used; what an earlier disclosure changed since passes through it.
            step_replay_filed(&mut c, f, *p, &l.g.companies, &transition_ids, tg);
            continue;
        }
        let late = p.start != all[idx].start && filings::today() > p.due;
        let (r, lines, mismatches) = open_env
            .as_mut()
            .expect("open_env populated")
            .compute_open(
                st,
                *p,
                late,
                p.start == all[idx].start,
                &c.pool,
                &c.prior,
                c.sbr_prior_above_limit,
                &c.interest,
                &c.rd,
                &c.balances,
            )
            .await?;
        c.rd = r.rd_after.clone();
        if r.taxable_person {
            (c.pool, c.interest) = (r.losses_after.clone(), r.interest_after.clone());
            for l in &lines {
                let b = c.balances.entry(l.company).or_default();
                *b = if l.pre_grouping_continuity == Some(false) { Decimal::ZERO } else { *b - l.pre_grouping_used };
            }
            c.prior.push(PriorPeriod { start: p.start, end: p.end, revenue: r.revenue });
        }
        if p.start == all[idx].start {
            let (balances, changed) = (c.balances.clone(), c.changed.clone());
            shown = Some(Computed { result: r, lines, mismatches, balances, filed: None, changed });
        }
    }
    Ok((c, shown))
}

fn period_index(all: &[Period], start: Option<&str>) -> AppResult<usize> {
    match start {
        Some(day) => all.iter().position(|p| Some(p.start) == v::parse_date(day)),
        None => all.len().checked_sub(1),
    }
    .ok_or_else(|| AppError::field("start", "invalid"))
}

async fn report(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Query(q): Query<ReportQuery>,
) -> AppResult<Response> {
    session_only(&auth)?;
    let l = load_all(&st, &auth, gid).await?;
    let idx = period_index(&l.all, q.start.as_deref())?;
    let (ms, tg, g) = (&l.ms, &l.tg, &l.g);
    let p = l.all[idx];
    let c = compute_period(&st, &auth, &l, idx).await?;
    let extra = if c.filed.is_none() {
        load_historical(&st, &auth, &tg.historical_members(&g.companies, &[p])).await?
    } else {
        within_reach(&st, &auth, &l, &p).await
    };
    let all_ms: Vec<&Member> = ms.iter().chain(&extra).collect();
    let period_ms: Vec<&Member> =
        all_ms.iter().copied().filter(|m| tg.stay_of(m.id, &g.companies, p.start, p.end).is_some()).collect();
    let period_parent = period_ms.iter().position(|m| m.id == tg.parent).unwrap_or(0);
    let facts: Vec<Facts> = period_ms.iter().map(|m| m.facts()).collect();
    let period_own: Vec<Option<Decimal>> = period_ms
        .iter()
        .map(|m| tg.stay_of(m.id, &g.companies, p.start, p.end).and_then(|s| tg.stay_ownership(m.id, &g.companies, s)))
        .collect();
    let failed: Vec<Value> = conditions(&facts, period_parent, &period_own)
        .into_iter()
        .filter(|(i, code)| {
            *code != "ownership_below_95" || g.companies.contains(&period_ms[*i].id) || period_own[*i].is_some()
        })
        .map(|(i, code)| json!({ "company": period_ms[i].id, "code": code }))
        .collect();
    for m in all_ms.iter().filter(|m| {
        tg.stay_of(m.id, &g.companies, p.start, p.end).is_some() || c.lines.iter().any(|l| l.company == m.id)
    }) {
        m.ctx
            .audit(&st.db, "tax_group.computed", json!({ "group_id": gid, "period_start": p.start.to_string() }))
            .await;
    }
    let stated = match c.filed.as_ref().and_then(|f| f.stated.clone()) {
        Some(s) => s,
        None => stated(&st, &l, &all_ms, &p).await?,
    };
    // A filed return shows its schedule as filed.
    let schedule = match c.filed.as_ref().and_then(|f| f.schedule.clone()) {
        Some(s) => s,
        None => group_schedule(&st, &auth, &l, &p).await?.0,
    };
    let summary = crate::ct_schedule::summary(&c.result, &AddBacks::default());
    if let Some(format) = q.format.as_deref() {
        let lines = json!({ "accounting_schedule": schedule, "tax_summary": summary, "inputs": stated.audit });
        let (header, rows) = table(&stated, tg.parent, &c, &lines);
        let notes = vec![
            format!("Tax Period {} to {}", p.start, p.end),
            "A member's contribution is the sum of the columns from Accounting income to Transfers taken in.".into(),
            "CT Law Art. 40-42, Ministerial Decision 301/2024. Prepared for review by your tax adviser.".into(),
        ];
        let title = format!("Tax Group Corporate Tax - {}", g.name);
        return io::table(format, &format!("tax-group-{}-{}", p.start, p.end), &title, notes, header, rows).await;
    }
    let no_trn: Vec<Uuid> = all_ms
        .iter()
        .filter(|m| {
            tg.stay_of(m.id, &g.companies, p.start, p.end).is_some() && m.trn.as_deref().is_none_or(str::is_empty)
        })
        .map(|m| m.id)
        .collect();
    // Audited aggregated statements: every Tax Group from 2025 (MD 84/2025 Art. 2(2); FTA Decision 7/2025 Art. 2(2)),
    // before that above AED 50m of revenue (MD 82/2023); the answer is the Parent's return's.
    let audit_required = crate::ct_schedule::group_audit_required(p.start, c.result.revenue);
    // The version shown with the figures marking it filed keeps (`file_period`).
    let revision = consolidation::revision(&auth, &consolidation::version(g), &kept(&c, &schedule, &stated));
    let h = filings::holidays(&st.db, ms[l.parent].id).await?;
    // A member's loan settled here that trued up interest of earlier Tax Periods: those returns deducted it (Art. 30).
    let mut trued_up = Vec::new();
    for m in all_ms.iter().filter(|m| tg.stay_of(m.id, &g.companies, p.start, p.end).is_some()) {
        let Some(s) = &m.settings else { continue };
        for t in crate::facilities::trued_up(&st, &m.ctx, s, (p.start, p.end), None).await? {
            if !t.periods.is_empty() {
                let mut v = json!(t);
                v["company"] = json!(m.id);
                trued_up.push(v);
            }
        }
    }
    // A filed return against its members' books as they are now.
    let (mut transfers_due, mut books_changed, mut due_unknown) = (Vec::new(), Vec::new(), false);
    let mut books_anew = None;
    if let Some(f) = &c.filed {
        // Books that cannot be worked out leave the return shown as filed, as those of a member out of reach do.
        let (now, held) = from_books(&st, &l, &all_ms, &p, f).await.unwrap_or_else(|e| {
            tracing::warn!("tax group {gid} period {} not worked out again: {e:?}", p.start);
            (None, f.left_held().cloned())
        });
        due_unknown = held.is_none() && takes_transfers(tg, &p, f);
        transfers_due = due_now(tg, &g.companies, &p, f, held.unwrap_or_default());
        if let Some((r, lines)) = now {
            let (rows, unclear) = changed_since(f, &g.companies, &lines, !transfers_due.is_empty());
            books_changed = rows;
            books_anew = (unclear || !disclosable(ms, f, (&r, &lines), p)).then(|| {
                json!({ "taxable_income": r.taxable_income, "payable": r.payable,
                        "losses": round2(r.losses_after.iter().map(|b| b.amount).sum()),
                        "interest": round2(r.interest_after.iter().map(|b| b.amount).sum()) })
            });
        }
    }
    // Margins that come back here while a disclosure of the return before may hold them already (`left_held`).
    let transfers_disclosed = taken_in(&c.lines.iter().flat_map(|l| l.transfers.clone()).collect::<Vec<_>>())
        > Decimal::ZERO
        && tg.filed.iter().any(|f| {
            v::parse_date(&f.end).and_then(Date::next_day) == Some(p.start)
                && f.disclosures.last().is_some_and(|d| d.held_back.is_none())
        });
    // Members' holdings whose interest, together, fell below the minimum within a year (Art. 23(10)).
    let mut clawbacks = Vec::new();
    for m in &period_ms {
        let others = period_ms.iter().filter(|x| x.id != m.id).flat_map(|x| &x.profile.participations);
        let others: Vec<_> = others.filter(|x| x.issuer_ref.is_some()).collect();
        for id in crate::participations::clawbacks(&m.profile.participations, &others) {
            let holding = m.profile.participations.iter().find(|x| x.id == id).map(|x| &x.name);
            clawbacks.push(json!({ "company": m.id, "holding": holding }));
        }
    }
    // Impairments or exchange differences that the accounts of the realisation basis may hold too (Art. 20(3)).
    let mut unclear = Vec::new();
    for l in &c.lines {
        let register = period_ms.iter().filter(|m| m.id == l.company).flat_map(|m| &m.profile.participations);
        for x in register.filter(|x| l.unclear.contains(&x.id)) {
            unclear.push(json!({ "company": l.company, "holding": x.name }));
        }
    }
    let mut disclosures = Vec::new();
    if let Some(f) = &c.filed {
        for (i, d) in f.disclosures.iter().enumerate() {
            let before = if i == 0 { &f.result } else { &f.disclosures[i - 1].result };
            let mut v = disclosure_json(&p, before, d, &h, return_left(&l, &d.aware_on));
            v["rd_overused"] = rd_overused(&st, &auth, &l, idx, &f.disclosures[..=i]).await?;
            disclosures.push(v);
        }
    }
    Ok(Json(json!({
        "group": consolidation::group_json(gid, g),
        "period": { "start": p.start.to_string(), "end": p.end.to_string(), "due": p.due.to_string() },
        "periods": l.all.iter().map(|p| json!({ "start": p.start.to_string(), "end": p.end.to_string(),
            "filed": tg.filed.iter().any(|f| v::parse_date(&f.start) == Some(p.start)) })).collect::<Vec<_>>(),
        "members": c.lines.iter().map(|l| {
            let mut v = json!(l);
            v["company"] = json!(l.company);
            v["name"] = json!(all_ms.iter().find(|m| m.id == l.company).map(|m| &m.name));
            v["parent"] = json!(l.company == tg.parent);
            if due_unknown && l.company == tg.parent {
                v["transfers_unknown"] = json!(true);
            }
            v["ownership"] = json!(stated.ownership.get(&l.company));
            v
        }).collect::<Vec<_>>(),
        "result": c.result,
        "filed": c.filed.as_ref().map(|f| json!({ "filed_on": f.filed_on, "reference": f.reference })),
        "conditions": failed,
        "mismatches": c.mismatches,
        "no_trn": no_trn,
        "schedule": schedule,
        "tax_summary": summary,
        "audit": { "required": audit_required, "audited": stated.audit["audited"] },
        "disclosures": disclosures,
        "losses_changed": c.changed,
        "pre_grouping_changed": pre_grouping_changed(&st, &l, &all_ms, &p).await?,
        "pre_grouping_filed": pre_grouping_filed(&l, &p),
        "interest_trued_up": trued_up,
        "transfers_due": transfers_due,
        "books_changed": books_changed,
        "books_anew": books_anew,
        "transfers_disclosed": transfers_disclosed,
        "participation_clawbacks": clawbacks,
        "participation_unrealised": unclear,
        "revision": revision,
    }))
    .into_response())
}

/// The members of `p` besides the group's companies whose books the user can open, with those `with_leavers` adds.
async fn within_reach(st: &AppState, auth: &Auth, l: &Loaded, p: &Period) -> Vec<Member> {
    let (loaded, _) = load_historical_split(st, auth, &l.tg.historical_members(&l.g.companies, &[*p])).await;
    with_leavers(st, auth, l, &l.tg, &l.all, &[*p], loaded).await
}

/// What the file of the return of `p` states now, from the members `all_ms` within the user's reach ([`Stated`]).
async fn stated(st: &AppState, l: &Loaded, all_ms: &[&Member], p: &Period) -> AppResult<Stated> {
    let answers = filings::ct_choices(st, &l.ms[l.parent].ctx, p.start).await?.1;
    let ids = l.tg.historical_members(&l.g.companies, &[*p]);
    let owned = |id: Uuid| {
        let since = l.tg.stay_of(id, &l.g.companies, p.start, p.end)?;
        Some((id, l.tg.stay_ownership(id, &l.g.companies, since)?))
    };
    Ok(Stated {
        audit: json!({ "audited": answers.audited, "audit_opinion": answers.audit_opinion, "auditor": answers.auditor }),
        names: all_ms.iter().map(|m| (m.id, m.name.clone())).collect(),
        ownership: l.g.companies.iter().copied().chain(ids).filter_map(owned).collect(),
    })
}

/// The filed period `p` (`f`) worked out from the members' books again, with the losses, interest and credits the return
/// brought in: the result and the lines, and what their transfers still leave out on its last day. With a member of the
/// period out of the user's reach none of the first, and of the second what the return kept (`OpenEnv::held_back`).
#[allow(clippy::type_complexity)]
async fn from_books(
    st: &AppState,
    l: &Loaded,
    all_ms: &[&Member],
    p: &Period,
    f: &GroupFiling,
) -> AppResult<(Option<(corporate_tax::Result, Vec<MemberOut>)>, Option<Vec<Transfer>>)> {
    let ms = all_ms.to_vec();
    let mut env = OpenEnv::load(st, ms, l.parent, &l.g.companies, &l.settings, &l.tg, p.end).await?;
    let here = env.members_of(p);
    if !here.iter().all(|c| all_ms.iter().any(|m| m.id == *c)) {
        return Ok((None, env.held_back(st, p).await?));
    }
    let held = env.held_by_books(st, p).await?;
    let (r, _, lines) = f.latest();
    let lines = named(lines, l.g.companies.iter().copied());
    let brought = |c: &Uuid| lines.iter().find(|x| x.company == *c).map_or(Decimal::ZERO, |x| x.pre_grouping_available);
    let balances = here.iter().map(|c| (*c, brought(c))).collect();
    let (pool, interest) = (corporate_tax::brought_in(r, p.end), corporate_tax::interest_brought_in(r, p.end));
    let (now, lines, _) =
        env.compute_open(st, *p, false, false, &pool, &[], false, &interest, &r.rd_brought_in, &balances).await?;
    Ok((Some((now, lines)), held))
}

/// The group ended with the filed period `p` (`f`), and neither the return nor a disclosure took in what its transfers
/// left out: it is due in that return, the last (CTGTGR1 §8.3).
fn takes_transfers(tg: &TaxGroup, p: &Period, f: &GroupFiling) -> bool {
    tg.effective_to.as_deref().and_then(v::parse_date) == Some(p.end)
        && f.latest().2.iter().all(|l| l.transfers.is_empty())
}

/// The transfers of `held` due in the filed return `f` of `p` ([`takes_transfers`]), those kept out by the relief marked.
fn due_now(tg: &TaxGroup, companies: &[Uuid], p: &Period, f: &GroupFiling, held: Vec<Transfer>) -> Vec<Transfer> {
    if !takes_transfers(tg, p, f) {
        return Vec::new();
    }
    let lines = named(&f.lines, companies.iter().copied());
    let gone: Vec<Uuid> = lines.iter().map(|l| l.company).filter(|c| *c != tg.parent).collect();
    let (day, relieved) = (p.end.next_day().unwrap_or(p.end), tg.relief_kept.clone().unwrap_or_default());
    let left = held.into_iter().filter_map(|t| t.left(&gone, day, &relieved));
    left.filter(|t| t.kept_out.as_deref() != Some("two_years")).collect()
}

/// Members whose contribution from the books now (`now`) is not the one in the filed return `f` as it stands, with the
/// difference and the revenue's: `{ company, amount, revenue? }`, the rows of a disclosure; the revenue alone where it
/// passes the limit of Small Business Relief, the member's or the group's. `due`: what their transfers bring in is listed
/// on its own. Less than a dirham is nothing: the return is in whole dirhams. Whether a member's difference cannot be
/// told, as a disclosure recorded before it said so may hold the transfers.
fn changed_since(f: &GroupFiling, companies: &[Uuid], now: &[MemberOut], due: bool) -> (Vec<Value>, bool) {
    let latest = named(f.latest().2, companies.iter().copied());
    let unsaid = due && f.disclosures.iter().any(|d| d.transfers.is_none());
    let above = |revenue: Decimal| revenue > Decimal::from(corporate_tax::SMALL_BUSINESS_LIMIT);
    let total = |lines: &[MemberOut]| above(lines.iter().map(|l| l.revenue).sum());
    let passes = total(now) != total(&latest);
    let (mut out, mut unclear) = (Vec::new(), false);
    for line in now {
        let filed = latest.iter().find(|x| x.company == line.company).cloned().unwrap_or_default();
        let whole = line.contribution - filed.contribution;
        let transfers = if due { taken_in(&line.transfers) } else { Decimal::ZERO };
        let mut amount = whole - transfers;
        if unsaid && !transfers.is_zero() {
            // The disclosures hold them to the dirham, or not at all; anything else has two readings.
            unclear |= whole.abs() >= Decimal::ONE && amount.abs() >= Decimal::ONE;
            amount = Decimal::ZERO;
        }
        let revenue = line.revenue - filed.revenue;
        let limit = !revenue.is_zero() && (passes || above(line.revenue) != above(filed.revenue));
        if amount.abs() < Decimal::ONE && !limit {
            continue;
        }
        let mut row = json!({ "company": line.company, "amount": amount });
        if !revenue.is_zero() {
            row["revenue"] = json!(revenue);
        }
        out.push(row);
    }
    (out, unclear)
}

/// Whether a disclosure of the members' differences gives what the books give now (`now`) for the filed return `f` of
/// `p`. It does not where more than their income changed: interest the limitation applies to, losses, credits.
fn disclosable(ms: &[Member], f: &GroupFiling, now: (&corporate_tax::Result, &[MemberOut]), p: Period) -> bool {
    let filed = named(f.latest().2, ms.iter().map(|m| m.id));
    let was = |c: Uuid| filed.iter().find(|x| x.company == c).map_or(Decimal::ZERO, |x| x.contribution);
    let change =
        |l: &MemberOut| GroupRow { company: l.company, amount: l.contribution - was(l.company), ..Default::default() };
    let rows: Vec<GroupRow> = now.1.iter().map(change).collect();
    let (r, ..) = group_corrected(ms, f.latest(), &rows, p, None, &BTreeMap::new());
    let near = |a: Decimal, b: Decimal| (a - b).abs() < Decimal::ONE;
    let interest = |r: &corporate_tax::Result| r.interest_after.iter().map(|b| b.amount).sum::<Decimal>();
    let losses = |r: &corporate_tax::Result| r.losses_after.iter().map(|b| b.amount).sum::<Decimal>();
    let rd = |r: &corporate_tax::Result| r.rd_after.credits.iter().map(|b| b.amount).sum::<Decimal>();
    let moved = rows.iter().any(|x| x.amount.abs() >= Decimal::ONE);
    near(r.income_before_losses, now.0.income_before_losses)
        && near(interest(&r), interest(now.0))
        // Losses and credits that alone changed are not what the members' books changed.
        && (!moved || (near(r.payable, now.0.payable) && near(losses(&r), losses(now.0)) && near(rd(&r), rd(now.0))))
}

/// What marking a period filed keeps of its computation `c`, aggregated `schedule` and file (`stated`): what its
/// `revision` names.
fn kept(c: &Computed, schedule: &Value, stated: &Stated) -> Value {
    json!([c.result, c.lines, c.balances, schedule, stated])
}

/// The group's aggregated accounting schedule (B117; FTA Decision 7/2025 Art. 3): the members' statements line by line,
/// their pre-tax profits (Art. 3(4)(f)), with the income, costs and balances of their documents with each other taken
/// out as the consolidation eliminates them (Art. 3(4)(a)); investments and the equity they mirror stay (Art. 3(3)(d)).
/// With what those transfers still leave out of the group's income ([`Transfer`]).
async fn group_schedule(st: &AppState, auth: &Auth, l: &Loaded, p: &Period) -> AppResult<(Value, Vec<Transfer>)> {
    let extra = load_historical(st, auth, &l.tg.historical_members(&l.g.companies, &[*p])).await?;
    let active_ms: Vec<(&Member, Date)> =
        l.ms.iter()
            .chain(&extra)
            .filter_map(|m| l.tg.stay_of(m.id, &l.g.companies, p.start, p.end).map(|s| (m, s)))
            .collect();
    let ms: Vec<&Member> = active_ms.iter().map(|(m, _)| *m).collect();
    let since: Vec<Option<Date>> = active_ms.iter().map(|(_, s)| Some(*s)).collect();
    let mut books = Vec::with_capacity(ms.len());
    for m in &ms {
        books.push(Books::load(st, &m.ctx).await?);
    }
    let ids: Vec<_> = ms.iter().map(|m| m.identity.clone()).collect();
    let (mut pnl, mut position) = (BTreeMap::new(), BTreeMap::new());
    let mut employees = Decimal::ZERO;
    let members: Vec<_> = ms.iter().map(|m| &m.ctx).zip(&books).collect();
    let group = consolidation::eliminations(st, &members, &ids, Basis::Accrual, &since, p.end).await?;
    for (i, (m, b)) in ms.iter().zip(&books).enumerate() {
        let mut postings = b.group_postings(Basis::Accrual);
        postings.extend_from_slice(&group.adjustments[i]);
        let side = group.side(i, &postings);
        let skip = |x: &Posting, l: &crate::ledger::PostLine| {
            let account = b.account(&l.account);
            let kind = account.kind;
            l.account == consolidation::DIFFERENCES
                || side.link(x).is_some_and(|(j, _)| {
                    // Keep historical earnings, from before both were members. An outstanding intra-group balance is
                    // still eliminated.
                    let prior_profit = since[i].max(since[j]).is_some_and(|d| x.date < d)
                        && matches!(kind, crate::ledger::AccountType::Income | crate::ledger::AccountType::Expense);
                    !prior_profit && consolidation::eliminated(&l.account, kind, account.role)
                })
        };
        let interest = |a: &crate::ledger::Account| corporate_tax::is_interest(a, &m.profile.interest_accounts);
        for (k, v) in b.emaratax_pnl(&postings, (p.start, p.end), interest, skip) {
            *pnl.entry(k).or_insert(Decimal::ZERO) += v;
        }
        for (k, v) in b.by_subtype(&postings, p.end, skip) {
            *position.entry(k).or_insert(Decimal::ZERO) += v;
        }
        employees += crate::ct_schedule::employees(st, &m.ctx, p.start, p.end).await?;
    }
    Ok((crate::ct_schedule::assemble(&pnl, Some(&position), employees), transfers(&ms, group.held)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileIn {
    start: String,
    filed_on: String,
    reference: Option<String>,
    /// The report's `revision`: the figures it showed are those marked filed; left out: as they work out now.
    revision: Option<String>,
}

/// Marks a group return filed: its computation, what it carries forward and the members' lines are kept, and later
/// periods replay from it.
async fn file_period(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Input(req): Input<FileIn>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let l = load_all(&st, &auth, gid).await?;
    let idx = period_index(&l.all, Some(&req.start))?;
    let p = l.all[idx];
    let mut e = Errors::default();
    match v::parse_date(&req.filed_on) {
        Some(d) if d > p.end && d <= filings::today() => {}
        Some(_) => e.add("filed_on", "out_of_range"), // after the period, not in the future
        None => e.add("filed_on", "invalid_date"),
    }
    e.opt_text("reference", &req.reference, 60);
    e.finish()?;
    if l.tg.filed.iter().any(|f| v::parse_date(&f.start) == Some(p.start)) {
        return Err(AppError::conflict("already_filed", "This group return is already marked filed"));
    }
    let c = compute_period(&st, &auth, &l, idx).await?;
    let extra = load_historical(&st, &auth, &l.tg.historical_members(&l.g.companies, &[p])).await?;
    let period_ms: Vec<&Member> =
        l.ms.iter().chain(&extra).filter(|m| l.tg.stay_of(m.id, &l.g.companies, p.start, p.end).is_some()).collect();
    // An R&D claim filed after the due date is not considered unless the FTA accepted it (CD 215/2025 Art. 9(3)).
    let filed_on = v::parse_date(&req.filed_on).expect("validated");
    if let Some(schedule) = c.result.rd.as_ref().filter(|s| s.credit > Decimal::ZERO) {
        let mut accepted = false;
        for m in &period_ms {
            let answers = filings::ct_choices(&st, &m.ctx, p.start).await?.1;
            if let Some(claim) = answers.rd {
                accepted |= claim.accepted_late;
                if answers.audited != Some(true)
                    && claim
                        .projects
                        .iter()
                        .any(|p| schedule.lines.iter().any(|l| l.meets_minimum && l.spend.project_id == p.project_id))
                {
                    return Err(AppError::conflict(
                        "ct_rd_audit_required",
                        "Confirm audited financial statements for each member claiming R&D credit.",
                    ));
                }
            }
        }
        if filed_on > p.due && !accepted {
            return Err(AppError::conflict(
                "rd_claim_late",
                "The group return claims an R&D tax credit but was filed after its due date: remove the claim, or confirm in a member's return that the FTA accepted the late claim",
            ));
        }
    }
    let (schedule, held_back) = group_schedule(&st, &auth, &l, &p).await?;
    let read = consolidation::version(&l.g);
    let all_ms: Vec<&Member> = l.ms.iter().chain(&extra).collect();
    let stated = stated(&st, &l, &all_ms, &p).await?;
    consolidation::unchanged(&auth, &req.revision, &read, Some(&kept(&c, &schedule, &stated)))?;
    let schedule = Some(schedule);
    let filing = GroupFiling {
        start: p.start.to_string(),
        end: p.end.to_string(),
        filed_on: req.filed_on,
        reference: req.reference,
        result: c.result,
        balances: c
            .lines
            .iter()
            .map(|m| (m.company, c.balances.get(&m.company).copied().unwrap_or_default()))
            .collect(),
        lines: c.lines,
        schedule,
        prior_disclosures: prior_disclosure_counts(&l.tg, p.start),
        prior_filings: Some(prior_filing_fingerprints(&l.tg, p.start)),
        tp_by_document: true,
        held_back: Some(held_back),
        election_accounts: Some(l.tg.election_in(&p).map(|r| r.accounts).unwrap_or_default()),
        stated: Some(stated),
        disclosures: Vec::new(),
    };
    let mut tg_after = l.tg.clone();
    tg_after.filed.push(filing.clone());
    tg_after.filed.sort_by(|a, b| a.start.cmp(&b.start));
    let stamped = refresh_after_filing_change(&st, &auth, &l, &mut tg_after, p.start).await?;
    let exit_snapshots = tg_after.exit_snapshots;
    // Written only over the group it was worked out from (`update_locked`): of two requests marking the same return
    // filed, or one changing the group's dates meanwhile, the second gets 409.
    let concerned = period_ms.iter().map(|m| &m.ctx).collect();
    let trail = Some((concerned, "tax_group.filed", json!({ "group_id": gid, "period_start": p.start.to_string() })));
    let (g, ()) = consolidation::update_locked(&st, &auth, gid, &read, trail, |g| {
        let tg = g.tax_group.as_ref().ok_or_else(AppError::not_found)?;
        if tg.filed.iter().any(|f| v::parse_date(&f.start) == Some(p.start)) {
            return Err(AppError::conflict("already_filed", "This group return is already marked filed"));
        }
        let tg = g.tax_group.as_mut().ok_or_else(AppError::not_found)?;
        tg.filed.push(filing);
        tg.filed.sort_by(|a, b| a.start.cmp(&b.start));
        if stamped {
            invalidate_legacy_prior(tg, p.start);
        }
        tg.exit_snapshots = exit_snapshots;
        Ok(())
    })
    .await?;
    Ok(Json(consolidation::group_json(gid, &g)))
}

/// Members whose losses carried into their stay's first period a submitted disclosure of their own earlier return
/// changed (`filings::ct_carried_in`), with the pre-grouping losses declared for them (Art. 42(3)): the declaration is
/// the user's, so the report says so rather than changing it.
async fn pre_grouping_changed(st: &AppState, l: &Loaded, all_ms: &[&Member], p: &Period) -> AppResult<Vec<Value>> {
    let mut out = Vec::new();
    for m in all_ms {
        let Some(first) = l.tg.stay_of(m.id, &l.g.companies, p.start, p.end) else { continue };
        let Some(declared) = l.tg.stay_declared(m.id, &l.g.companies, first) else { continue };
        if m.settings.is_none() {
            continue;
        }
        let Some(crate::disclosures::Carried { losses: pool, .. }) = filings::ct_carried_in(st, &m.ctx, first).await?
        else {
            continue;
        };
        let (now, declared) = (round2(pool.iter().map(|b| b.amount).sum()), round2(declared));
        if now != declared {
            out.push(json!({ "company": m.id, "declared": declared, "corrected": now }));
        }
    }
    Ok(out)
}

/// The pre-grouping losses declared now for the members (`lines`) whose stay in the group began with the return `f`
/// (Art. 42(3)): corrected since it was filed, they reach it through a disclosure.
fn declared_now(l: &Loaded, f: &GroupFiling, lines: &[MemberOut]) -> BTreeMap<Uuid, Decimal> {
    let Some((start, end)) = v::parse_date(&f.start).zip(v::parse_date(&f.end)) else { return BTreeMap::new() };
    let begins = |c: &Uuid| l.tg.stay_of(*c, &l.g.companies, start, end) == Some(start);
    let declared = |c: Uuid| Some((c, round2(l.tg.stay_declared(c, &l.g.companies, start)?)));
    lines.iter().map(|x| x.company).filter(begins).filter_map(declared).collect()
}

/// Members whose pre-grouping losses declared for the stay that holds `p` are not those its first return, filed, brought
/// in as it stands: `{ company, period_start, filed, declared }`. That return needs a disclosure (`disclose`).
fn pre_grouping_filed(l: &Loaded, p: &Period) -> Vec<Value> {
    let mut out = Vec::new();
    for f in &l.tg.filed {
        let lines = named(f.latest().2, l.g.companies.iter().copied());
        let declared = declared_now(l, f, &lines);
        for line in &lines {
            let here = l.tg.stay_of(line.company, &l.g.companies, p.start, p.end).map(|d| d.to_string());
            let filed = round2(line.pre_grouping_available);
            if here.as_ref() == Some(&f.start)
                && let Some(now) = declared.get(&line.company).filter(|now| **now != filed)
            {
                out.push(json!({ "company": line.company, "period_start": f.start, "filed": filed, "declared": now }));
            }
        }
    }
    out
}

/// A group return's figures as a Corporate Tax disclosure shows them (`disclosures::shown`).
fn figures_of(r: &corporate_tax::Result) -> Value {
    let mut out = json!({ "taxable_income": r.taxable_income, "tax_due": r.tax, "payable": r.payable, "ct_result": r });
    crate::disclosures::shown(&mut out, r);
    out
}

/// The group return ending `end`, standing at `base` (its last disclosure's, or as filed), corrected by `rows`: each
/// member's taxable income before losses and revenue change by its rows, its pre-grouping losses reach at most that
/// income (MD 301/2024 Art. 7(1)), and the group's loss relief is worked out again (`disclosures::ct_corrected`) from
/// what an earlier disclosure left it (`carry`, when one reaches it), the members' pre-grouping losses first (Art.
/// 7(2)): those `declared` now for a member whose stay began with the period (`declared_now`). Returns the result, the
/// members' lines and their pre-grouping balances after it.
fn group_corrected(
    ms: &[Member],
    base: (&corporate_tax::Result, &BTreeMap<Uuid, Decimal>, &[MemberOut]),
    rows: &[GroupRow],
    p: Period,
    carry: Option<&Carry>,
    declared: &BTreeMap<Uuid, Decimal>,
) -> (corporate_tax::Result, Vec<MemberOut>, BTreeMap<Uuid, Decimal>) {
    let (filed, _, lines) = base;
    let mut lines = named(lines, ms.iter().map(|m| m.id));
    for line in &mut lines {
        line.pre_grouping_continuity.get_or_insert(!filed.lost_all());
        for r in rows.iter().filter(|r| r.company == line.company) {
            line.standalone_income += r.amount;
            line.contribution += r.amount;
            line.revenue += r.revenue;
        }
        if let Some(b) = declared.get(&line.company).or(carry.and_then(|c| c.balances.get(&line.company))) {
            line.pre_grouping_available = round2(*b);
        }
    }
    let delta: Decimal = rows.iter().map(|r| r.amount).sum();
    let carried = carry.map(|c| crate::disclosures::Carried {
        losses: c.pool.clone(),
        rd: c.rd.clone(),
        interest: c.interest.clone(),
        prior_high: Some(sbr_prior_exceeded(&c.prior, c.sbr_prior_above_limit, p.start)),
    });
    let after = crate::disclosures::ct_corrected(
        &figures_of(filed),
        (delta, &[], rows.iter().map(|r| r.revenue).sum()),
        p.end,
        carried,
        Some(&mut lines),
    );
    let mut r: corporate_tax::Result =
        serde_json::from_value(after["ct_result"].clone()).unwrap_or_else(|_| filed.clone());
    // Split the forfeitures on legacy disclosures, which recorded only a total.
    if r.continuity_failed && r.pre_grouping_forfeited.is_zero() {
        r.losses_forfeited = r.losses_available;
    }
    member_losses(&mut r, &mut lines);
    let balances = lines
        .iter()
        .map(|line| {
            let balance = if line.pre_grouping_continuity == Some(false) {
                Decimal::ZERO
            } else {
                line.pre_grouping_available - line.pre_grouping_used
            };
            (line.company, round2(balance))
        })
        .collect();
    (r, lines, balances)
}

/// Later group returns marked filed that used R&D credit the return of period `idx`, with its disclosures `upto` (the
/// last one this disclosure), no longer leaves them, each with the credit it used beyond what is left: each needs its own
/// disclosure (CD 215/2025 Art. 6; `disclosures::rd_overused` for a company's). Their figures are their last
/// disclosure's, else as filed; what reaches each passes through the periods between as the group replays them
/// (`replay`: one not marked filed is computed from the books).
async fn rd_overused(st: &AppState, auth: &Auth, l: &Loaded, idx: usize, upto: &[GroupDisclosure]) -> AppResult<Value> {
    let mut tg = l.tg.clone();
    if let Some(f) = tg.filed.iter_mut().find(|f| v::parse_date(&f.start) == Some(l.all[idx].start)) {
        f.disclosures = upto.to_vec();
    }
    let mut out = Vec::new();
    for (j, p) in l.all.iter().enumerate().skip(idx + 1) {
        let Some(f) = filed_at(&tg, p) else { continue };
        let (carry, _) = replay(st, auth, l, &tg, j, Some(l.all[idx].start)).await?;
        let short = corporate_tax::rd_shortfall(f.latest().0, &carry.rd, p.end);
        if short > Decimal::ZERO {
            out.push(json!({ "period_start": p.start.to_string(), "amount": short }));
        }
    }
    Ok(json!(out))
}

/// A group return is left to correct an error found on `aware` in (Executive Regulation of the Tax Procedures Law, Art.
/// 10(1)(b)(1)) unless the group ended and its last return is marked filed, or was due, by then: the error is then
/// disclosed whatever its amount (Art. 10(1)(b)(2); `disclosures::no_return_left` for a company's VAT).
fn return_left(l: &Loaded, aware: &str) -> bool {
    let Some(last) = l.tg.effective_to.as_deref().and_then(v::parse_date).map(|d| ct_period(&l.settings, d)) else {
        return true;
    };
    filed_at(&l.tg, &last).is_none() && v::parse_date(aware).is_none_or(|a| a <= last.due)
}

/// A group disclosure as the API shows it, after `before` (the return as filed or its previous disclosure's result): the
/// figures before and after, the difference and how the law routes it, the deadline and the penalty (the rules of a
/// company's, `disclosures`); `return_left`: a group return is left to correct the error in (`return_left`).
fn disclosure_json(
    p: &Period,
    before: &corporate_tax::Result,
    d: &GroupDisclosure,
    h: &filings::Holidays,
    return_left: bool,
) -> Value {
    let difference = round2(d.result.payable - before.payable);
    let submitted = v::parse_date(&d.submitted_on);
    let on = submitted.unwrap_or_else(filings::today);
    let penalty = crate::disclosures::penalty("ct", difference, p.due, on, d.audit_notified, None);
    let aware = v::parse_date(&d.aware_on).unwrap_or(on);
    let deadline = crate::disclosures::deadline(h, aware, crate::tax_account::expiry(p.end), on);
    let route =
        if deadline.is_some() { crate::disclosures::route("ct", difference, &[], return_left) } else { "time_barred" };
    json!({
        "period_start": p.start.to_string(), "period_end": p.end.to_string(), "return_due": p.due.to_string(),
        "rows": d.rows, "transfers": d.transfers, "reason": d.reason, "aware_on": d.aware_on,
        "audit_notified": d.audit_notified,
        "submitted_on": submitted.map(|x| x.to_string()), "reference": (!d.reference.is_empty()).then_some(&d.reference),
        "deadline": deadline,
        "payment_due": submitted.map(|x| filings::business_days_after(h, x, 20).to_string()),
        "before": figures_of(before), "after": figures_of(&d.result), "lines": d.lines,
        "assessment_required": crate::disclosures::assessment_required(on, difference),
        "tax_assessment": d.tax_assessment,
        "difference": difference, "route": route,
        "penalty": { "months": penalty.months, "rate": penalty.rate, "rule": penalty.rule, "audit": d.audit_notified,
                     "amount": penalty.amount },
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DisclosureIn {
    tax_assessment: Option<crate::disclosures::TaxAssessment>,
    start: String,
    rows: Vec<GroupRow>,
    reason: String,
    aware_on: String,
    audit_notified: bool,
    submitted_on: String,
    reference: String,
    /// The rows hold the transfers due in this return (the report's `transfers_due`).
    transfers: bool,
    /// The preview's: recorded only while the disclosure works out as it was previewed.
    revision: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DisclosureQuery {
    preview: bool,
}

/// A voluntary disclosure of a group return marked filed (Tax Procedures Law Art. 10): `?preview=true` works it out
/// (`group_corrected`), its penalty for the submission day entered when it is one a submission may have (else today);
/// without, it is recorded as submitted on EmaraTax with its reference, final from then on, and later
/// periods replay from it. Like the group return, it books nothing.
async fn disclose(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Query(q): Query<DisclosureQuery>,
    Input(req): Input<DisclosureIn>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let l = load_all(&st, &auth, gid).await?;
    let idx = period_index(&l.all, Some(&req.start))?;
    let p = l.all[idx];
    let Some(f) = filed_at(&l.tg, &p) else {
        return Err(AppError::conflict(
            "not_filed",
            "Only a group return marked filed is corrected by a voluntary disclosure",
        ));
    };
    let today = filings::today();
    let mut e = Errors::default();
    let aware = v::parse_date(&req.aware_on);
    match aware {
        None => e.add("aware_on", "invalid_date"),
        Some(d) if d > today => e.add("aware_on", "out_of_range"),
        _ => {}
    }
    if req.rows.is_empty() {
        e.add("rows", "required");
    }
    if req.rows.len() > 50 {
        e.add("rows", "too_long");
    }
    let max = Decimal::from(1_000_000_000_000i64);
    // Only the members the return was filed with: a company that joined later has no line in it.
    let filed_with = named(f.latest().2, l.ms.iter().map(|m| m.id));
    for (i, r) in req.rows.iter().enumerate() {
        if !filed_with.iter().any(|x| x.company == r.company) {
            e.add(format!("rows.{i}.company"), "invalid");
        }
        e.decimal(&format!("rows.{i}.amount"), r.amount, -max, max, 2);
        e.decimal(&format!("rows.{i}.revenue"), r.revenue, -max, max, 2);
        let line = filed_with.iter().find(|x| x.company == r.company);
        let change: Decimal = req.rows.iter().filter(|x| x.company == r.company).map(|x| x.revenue).sum();
        if r.revenue < Decimal::ZERO && line.is_some_and(|x| x.revenue + change < Decimal::ZERO) {
            e.add(format!("rows.{i}.revenue"), "out_of_range");
        }
        e.text(&format!("rows.{i}.note"), r.note.trim(), 0, 300);
    }
    e.text("reason", req.reason.trim(), 1, 2000);
    e.opt_text("revision", &req.revision, 64);
    let on = v::parse_date(&req.submitted_on);
    if !q.preview {
        e.text("reference", req.reference.trim(), 1, 60);
        match on {
            None => e.add("submitted_on", "invalid_date"),
            Some(x) if x > today || aware.is_some_and(|a| x < a) => e.add("submitted_on", "out_of_range"),
            _ => {}
        }
    }
    e.finish()?;
    if let Some(submitted) = on.filter(|_| !q.preview) {
        crate::disclosures::check_limit(submitted, crate::tax_account::expiry(p.end))?;
    }
    // Each disclosure starts from the one submitted before it: dated earlier, it would come first.
    let last = f.disclosures.last().and_then(|d| v::parse_date(&d.submitted_on));
    if let (false, Some(x), Some(on)) = (q.preview, last, on)
        && on < x
    {
        return Err(AppError::conflict(
            "disclosure_order",
            format!("A disclosure of this return was submitted on {x}: date this one on or after it"),
        ));
    }
    // Replay earlier periods whenever any preceding filing has a disclosure or stale provenance (including transitive
    // provenance on an intermediate filing) or `f` itself has not incorporated all earlier filings; otherwise the filed
    // snapshot of `idx` already holds its exact opening pools and balances.
    let earlier_filed: Vec<&GroupFiling> = (0..idx).filter_map(|i| filed_at(&l.tg, &l.all[i])).collect();
    let stale_prior = !incorporates_all(f, &earlier_filed);
    let invalid_chain = earliest_invalid_idx(&l.all, &l.tg, idx).is_some();
    let carry = if stale_prior || invalid_chain {
        let (c, _) = replay(&st, &auth, &l, &l.tg, idx, Some(l.all[idx].start)).await?;
        (c.corrected || stale_prior).then_some(c)
    } else {
        None
    };
    let previewed = req.revision.clone();
    let rows: Vec<GroupRow> = req
        .rows
        .into_iter()
        .map(|r| GroupRow { amount: round2(r.amount), revenue: round2(r.revenue), note: r.note.trim().into(), ..r })
        .collect();
    let before = f.latest();
    let (result, mut lines, balances) =
        group_corrected(&l.ms, before, &rows, p, carry.as_ref(), &declared_now(&l, f, &filed_with));
    // The return as disclosed beside the books.
    let extra = within_reach(&st, &auth, &l, &p).await;
    let all_ms: Vec<&Member> = l.ms.iter().chain(&extra).collect();
    let (now, held) = from_books(&st, &l, &all_ms, &p, f).await.unwrap_or_else(|e| {
        tracing::warn!("tax group {gid} period {} not worked out again: {e:?}", p.start);
        (None, None)
    });
    let mut held_back = None;
    if req.transfers {
        // On the line of the one that transferred, as a return worked out with them has them.
        let due = due_now(&l.tg, &l.g.companies, &p, f, held.unwrap_or_default());
        if due.is_empty() {
            return Err(AppError::field("transfers", "invalid"));
        }
        held_back = Some(due.iter().filter(|t| t.kept_out.is_some()).cloned().collect());
        for t in due {
            let of = |c: Uuid| lines.iter().position(|x| x.company == c);
            if let Some(i) = of(t.seller).or_else(|| of(l.tg.parent)) {
                lines[i].transfers.push(t);
            }
        }
    }
    let sum = |lines: &[MemberOut]| lines.iter().map(|x| x.contribution).sum::<Decimal>();
    if held_back.is_none() && now.is_some_and(|(_, now)| (sum(&now) - sum(&lines)).abs() < Decimal::ONE) {
        let env = OpenEnv::load(&st, all_ms, l.parent, &l.g.companies, &l.settings, &l.tg, p.end).await?;
        held_back = env.held_by_books(&st, &p).await?;
    }
    let mut d = GroupDisclosure {
        tax_assessment: None,
        rows,
        reason: req.reason.trim().into(),
        aware_on: req.aware_on,
        audit_notified: req.audit_notified,
        submitted_on: match (q.preview, on) {
            (false, _) => req.submitted_on,
            (true, Some(x)) if x <= today && aware.is_none_or(|a| x >= a) => x.to_string(),
            (true, _) => String::new(),
        },
        reference: if q.preview { String::new() } else { req.reference.trim().into() },
        result,
        balances,
        lines,
        prior_disclosures: prior_disclosure_counts(&l.tg, p.start),
        prior_filings: Some(prior_filing_fingerprints(&l.tg, p.start)),
        transfers: Some(req.transfers),
        held_back,
    };
    let h = filings::holidays(&st.db, l.ms[l.parent].id).await?;
    let mut view = disclosure_json(&p, before.0, &d, &h, return_left(&l, &d.aware_on));
    let upto: Vec<GroupDisclosure> = f.disclosures.iter().cloned().chain([d.clone()]).collect();
    view["rd_overused"] = rd_overused(&st, &auth, &l, idx, &upto).await?;
    // What the user saw: the whole preview but the reference (typed when recording), with its lines and balances, from
    // the group as stored.
    let mut shown = json!([view, &d.balances]);
    shown[0].as_object_mut().expect("an object").remove("reference");
    let read = consolidation::version(&l.g);
    view["revision"] = json!(consolidation::revision(&auth, &read, &shown));
    if q.preview {
        return Ok(Json(view));
    }
    consolidation::unchanged(&auth, &previewed, &read, Some(&shown))?;
    d.tax_assessment = crate::disclosures::check_assessment(
        on.expect("validated"),
        round2(d.result.payable - before.0.payable),
        d.result.payable,
        req.tax_assessment,
    )?;
    view["tax_assessment"] = json!(d.tax_assessment);
    // Taxes paid by credits, losses, disallowed interest, pre-grouping losses or R&D credits carried into later periods
    // change without a difference.
    let changed = d.result.tax != before.0.tax
        || d.result.loss_created != before.0.loss_created
        || d.result.losses_after != before.0.losses_after
        || d.result.interest_after != before.0.interest_after
        || d.result.rd_after != before.0.rd_after
        || d.result.sbr_eligible != before.0.sbr_eligible
        || d.result.sbr_blockers != before.0.sbr_blockers
        || d.rows.iter().any(|r| !r.revenue.is_zero())
        || d.balances != *before.1;
    if d.result.payable == before.0.payable && !changed {
        return Err(AppError::conflict("no_difference", "This disclosure changes nothing the FTA needs to know"));
    }
    let mut tg_after = l.tg.clone();
    if let Some(f_after) = tg_after.filed.iter_mut().find(|f| v::parse_date(&f.start) == Some(p.start)) {
        f_after.disclosures.push(d.clone());
    }
    refresh_exit_snapshots(&st, &auth, &l, &mut tg_after, Some(p.start)).await?;
    let exit_snapshots = tg_after.exit_snapshots;
    // Recorded only over the group it was worked out from (`update_locked`).
    let concerned = l.ms.iter().map(|m| &m.ctx).collect();
    let details = json!({ "group_id": gid, "period_start": p.start.to_string() });
    let trail = Some((concerned, "tax_group.disclosed", details));
    consolidation::update_locked(&st, &auth, gid, &read, trail, |g| {
        let tg = g.tax_group.as_mut().ok_or_else(AppError::not_found)?;
        let f =
            tg.filed.iter_mut().find(|f| v::parse_date(&f.start) == Some(p.start)).ok_or_else(AppError::not_found)?;
        f.disclosures.push(d);
        tg.exit_snapshots = exit_snapshots;
        Ok(())
    })
    .await?;
    Ok(Json(view))
}

/// Takes a filed mark back: the period and those after it are computed from the books again.
async fn unfile_period(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Query(q): Query<ReportQuery>,
) -> AppResult<StatusCode> {
    session_only(&auth)?;
    let l = load_all(&st, &auth, gid).await?;
    let day = q.start.as_deref().and_then(v::parse_date).ok_or_else(|| AppError::field("start", "invalid"))?;
    let read = consolidation::version(&l.g);
    consolidation::unchanged(&auth, &q.revision, &read, None)?;
    if l.tg.filed.iter().any(|f| v::parse_date(&f.start) == Some(day) && !f.disclosures.is_empty()) {
        return Err(AppError::conflict("disclosed", "A group return with a voluntary disclosure stays filed"));
    }
    // A company taken out since stays in the period (`stays`): worked out again, it needs that company's books.
    let reopened: Vec<Period> = l.all.iter().copied().filter(|p| p.start == day).collect();
    load_historical(&st, &auth, &l.tg.historical_members(&l.g.companies, &reopened)).await?;
    let mut tg_after = l.tg.clone();
    let before = tg_after.filed.len();
    tg_after.filed.retain(|f| v::parse_date(&f.start) != Some(day));
    if tg_after.filed.len() == before {
        return Err(AppError::not_found());
    }
    refresh_after_filing_change(&st, &auth, &l, &mut tg_after, day).await?;
    let concerned = l.ms.iter().map(|m| &m.ctx).collect();
    let trail = Some((concerned, "tax_group.unfiled", json!({ "group_id": gid, "period_start": day.to_string() })));
    consolidation::update_locked(&st, &auth, gid, &read, trail, |g| {
        let tg = g.tax_group.as_mut().ok_or_else(AppError::not_found)?;
        if tg.filed.iter().any(|f| v::parse_date(&f.start) == Some(day) && !f.disclosures.is_empty()) {
            return Err(AppError::conflict("disclosed", "A group return with a voluntary disclosure stays filed"));
        }
        *tg = tg_after;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Transfers of Tax Losses between companies of the group (Art. 38)
// ---------------------------------------------------------------------------

/// The least common ownership Art. 38(1)(c) asks for, in percent.
pub const TRANSFER_OWNERSHIP_MIN: i64 = 75;

#[derive(Deserialize, Default)]
#[serde(default)]
struct TransferIn {
    from: Uuid,
    to: Uuid,
    /// First day of the receiving company's Tax Period.
    period_start: String,
    /// 0 takes the transfer back.
    amount: Decimal,
    /// The common ownership declared (Art. 38(1)(c)).
    ownership: Decimal,
    owner: String,
    held_since: String,
    /// Confirmed: that ownership from the start of the period the loss arose in to the end of this one, and the same
    /// accounting standards (Art. 38(1)(d), (h)).
    confirmed: bool,
}

/// Why two companies cannot move losses between them, as field errors (Art. 38(1)(a), (b), (e)-(g)).
fn transfer_conditions(from: &Member, to: &Member, e: &mut Errors) {
    for (field, m) in [("from", from), ("to", to)] {
        let f = m.facts();
        for (bad, code) in [
            (!f.resident, "not_resident"),
            (!f.juridical, "not_juridical"),
            (f.qfzp, "qualifying_free_zone_person"),
            (f.exempt, "exempt_person"),
            (f.year_end_month.is_none(), "tax_settings_missing"),
        ] {
            if bad {
                e.add(field, code);
            }
        }
    }
    if from.facts().year_end_month != to.facts().year_end_month {
        e.add("to", "financial_year_differs");
    }
}

/// Moves a Tax Loss from one company of the group to another for a Tax Period (Art. 38): the amount is written into
/// both companies' returns, which must be open; each return then applies its side (`corporate_tax::compute`). Needs
/// the Owner role in both.
async fn put_loss_transfer(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Input(req): Input<TransferIn>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, gid).await?;
    let mut e = Errors::default();
    for (field, id) in [("from", req.from), ("to", req.to)] {
        if !g.companies.contains(&id) {
            e.add(field, "invalid");
        }
    }
    if req.from == req.to {
        e.add("to", "invalid");
    }
    e.finish()?;
    let (from, to) = (member(&st, &auth, req.from).await, member(&st, &auth, req.to).await);
    let (Ok(from), Ok(to)) = (from, to) else {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "company_access",
            "A transfer needs the Owner role in both companies",
        ));
    };
    let mut e = Errors::default();
    e.decimal("amount", req.amount, Decimal::ZERO, Decimal::from(1_000_000_000_000i64), 2);
    if !req.amount.is_zero() {
        e.decimal("ownership", req.ownership, Decimal::from(TRANSFER_OWNERSHIP_MIN), Decimal::ONE_HUNDRED, 2);
        e.text("owner", req.owner.trim(), 1, 150);
        if v::parse_date(&req.held_since).is_none() {
            e.add("held_since", "invalid_date");
        }
        if !req.confirmed {
            e.add("confirmed", "required");
        }
        transfer_conditions(&from, &to, &mut e);
    }
    let day = v::parse_date(&req.period_start);
    let periods = match (day, &from.settings, &to.settings) {
        (Some(d), Some(a), Some(b)) => {
            let pb = ct_period(b, d);
            // The transferor may have been incorporated during the recipient’s year.
            let pa = ct_period(a, pb.end);
            // The financial years end on the same day (Art. 38(1)(g)): the two periods end together.
            if !a.ct_started(pa.start) || !b.ct_started(pb.start) || pb.start != d || pa.end != pb.end {
                e.add("period_start", "not_period_start");
            }
            Some((pa, pb))
        }
        _ => {
            e.add("period_start", "invalid_date");
            None
        }
    };
    e.finish()?;
    let (pa, pb) = periods.expect("checked");
    // A company whose Tax Period is covered by any Tax Group files as part of that group (Art. 40(4)-(5), Art. 42),
    // not through a standalone Art. 38 loss transfer. Taking back an obsolete transfer (amount 0) remains permitted.
    if !req.amount.is_zero() {
        let covered_in_group = |company: Uuid, start: Date, end: Date| {
            g.tax_group.as_ref().is_some_and(|tg| {
                Membership { company, companies: g.companies.clone(), tg: tg.clone() }.in_stay(start, end)
            })
        };
        let from_grouped = covered_in_group(req.from, pa.start, pa.end)
            || covering(&memberships(&st, &from.ctx).await?, pa.start, pa.end).is_some();
        let to_grouped = covered_in_group(req.to, pb.start, pb.end)
            || covering(&memberships(&st, &to.ctx).await?, pb.start, pb.end).is_some();
        if from_grouped || to_grouped {
            return Err(AppError::conflict(
                "tax_group_members",
                "A company whose period is covered by a Tax Group cannot transfer or receive Tax Losses",
            ));
        }
    }
    let side = |direction: &str, other: &Member| corporate_tax::LossTransfer {
        direction: direction.into(),
        company: other.id,
        name: other.name.clone(),
        trn: other.trn.clone(),
        amount: round2(req.amount),
        ownership: round2(req.ownership),
        owner: Some(req.owner.trim().to_owned()),
        held_since: Some(req.held_since.clone()),
    };
    filings::set_loss_transfer(&st, (&from.ctx, pa), (&to.ctx, pb), side("out", &to), side("in", &from), gid).await?;
    transfers_json(&st, &auth, &g.companies, &req.period_start).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TransfersQuery {
    /// Left out: the current Tax Period, which the answer names.
    start: String,
}

async fn list_loss_transfers(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Query(q): Query<TransfersQuery>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, gid).await?;
    let mut start = q.start;
    if start.is_empty() {
        // The Tax Period that holds today, of the first company with a calendar.
        for id in &g.companies {
            if let Some(s) = filings::settings(&st.db, *id).await? {
                start = ct_period(&s, filings::today()).start.to_string();
                break;
            }
        }
    }
    transfers_json(&st, &auth, &g.companies, &start).await
}

/// The transfers out of the returns of the members this user owns for the Tax Period holding `start`, each once. A
/// transfer needs the Owner role in its two companies only: requiring it in every member answered a transfer just
/// written with 403.
async fn transfers_json(st: &AppState, auth: &Auth, companies: &[Uuid], start: &str) -> AppResult<Json<Value>> {
    let day = v::parse_date(start).ok_or_else(|| AppError::field("start", "invalid_date"))?;
    let mut out = Vec::new();
    for id in companies {
        let Ok(m) = member(st, auth, *id).await else { continue };
        let Some(s) = &m.settings else { continue };
        let (_, choices) = filings::ct_choices(st, &m.ctx, ct_period(s, day).end).await?;
        for t in choices.loss_transfers.iter().filter(|t| t.direction == "out") {
            out.push(json!({ "from": m.id, "to": t.company, "amount": t.amount, "ownership": t.ownership, "owner":t.owner, "held_since":t.held_since }));
        }
    }
    Ok(Json(json!({ "period_start": start, "transfers": out })))
}

/// The computation as table rows: one line per member, whose signed amounts add up to its contribution, their total, then
/// the group's result, and the return's accounting schedule and lines 1-26 (`figures`, as `ct_schedule::table` reads
/// them).
fn table(stated: &Stated, parent: Uuid, c: &Computed, figures: &Value) -> (Vec<String>, Vec<Vec<String>>) {
    let header = [
        "Member",
        "Ownership %",
        "Accounting income",
        "Add-backs",
        "Exempt income and deductions",
        "Intercompany income removed",
        "Intercompany costs removed",
        "Participations, realisation basis and other adjustments",
        "Transfers taken in",
        "Contribution",
        "Pre-grouping losses used",
        "Attributable income",
        "Group (AED)",
        "EmaraTax (AED)",
    ]
    .map(String::from)
    .to_vec();
    let amounts = |l: &MemberOut| {
        let known = [
            l.accounting_income,
            l.add_backs,
            -(l.exempt_income + l.other_deductions),
            -l.eliminated_income,
            l.eliminated_costs,
        ];
        let transfers = taken_in(&l.transfers);
        // The rest of the contribution has no amount of its own on returns filed before.
        let others = l.contribution - transfers - known.iter().sum::<Decimal>();
        let own = l.attributable_income.unwrap_or(l.standalone_income);
        let last = [others, transfers, l.contribution, l.pre_grouping_used, own];
        known.into_iter().chain(last).collect::<Vec<_>>()
    };
    let row = |label: String, own: String, amounts: &[Decimal]| {
        let mut row = vec![label, own];
        row.extend(amounts.iter().map(|a| round2(*a).to_string()));
        row.resize(header.len(), String::new());
        row
    };
    let mut total = vec![Decimal::ZERO; 10];
    let mut rows = Vec::new();
    for l in &c.lines {
        let name = stated.names.get(&l.company).cloned().unwrap_or_else(|| l.company.to_string());
        let name = if l.company == parent { format!("{name} (Parent)") } else { name };
        let own = stated.ownership.get(&l.company);
        let amounts = amounts(l);
        total.iter_mut().zip(&amounts).for_each(|(t, a)| *t += a);
        rows.push(row(name, own.map(|o| o.to_string()).unwrap_or_default(), &amounts));
    }
    rows.push(row("Members together".into(), String::new(), &total));
    for t in c.lines.iter().flat_map(|l| &l.transfers) {
        let mut text = format!("Transfer of {} from {} to {}", t.kind, t.seller_name, t.buyer_name);
        text += &format!(", invoice {}, {}: {} ", t.number, t.date, t.amount);
        text += match t.kept_out.as_deref() {
            None => "taken in (included above)",
            Some("relief") => "not taken in, Qualifying Group relief (Art. 26)",
            Some(_) => "not taken in, after two years (Art. 42(9))",
        };
        rows.push(row(text, String::new(), &[]));
    }
    let r = &c.result;
    let together = total[7];
    let mut group = |label: String, amount: String, aed: String| {
        let mut line = row(label, String::new(), &[]);
        (line[12], line[13]) = (amount, aed);
        rows.push(line);
    };
    group(String::new(), String::new(), String::new());
    for (label, value) in [
        ("Contributions of the members", together),
        ("Interest limitation of the group", r.income_before_losses - together),
        ("Taxable income before losses", r.income_before_losses),
        ("Tax losses used (pre-grouping included)", r.losses_used),
        ("Taxable income", r.taxable_income),
        ("0% band (once for the group)", r.zero_rate_band),
        ("Corporate Tax", r.tax),
        ("Foreign tax credit", r.foreign_tax_credit),
        ("R&D tax credit", r.rd_tax_credit),
        ("Corporate Tax payable", r.payable),
        ("Losses carried forward", r.losses_after.iter().map(|l| l.amount).sum()),
    ]
    .into_iter()
    .filter(|(label, value)| {
        !["R&D tax credit", "Interest limitation of the group"].contains(label) || !value.is_zero()
    }) {
        group(label.into(), round2(value).to_string(), String::new());
    }
    group(String::new(), String::new(), String::new());
    // As the company's own files name them (`filings::export`). An answer in words stays in the text column.
    for l in crate::ct_schedule::table(figures).1 {
        let label =
            if l[1].is_empty() { format!("{}: {}", l[0], l[2]) } else { format!("{} {}: {}", l[0], l[1], l[2]) };
        if l[0] != "Audit" {
            group(label, l[3].clone(), l[4].clone());
        } else if !l[3].is_empty() {
            group(format!("{label}: {}", l[3]), String::new(), String::new());
        }
    }
    (header, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn member(profit: &str, revenue: &str, sold_inside: &str, bought_inside: &str, pre: &str) -> MemberIn {
        MemberIn {
            company: Uuid::nil(),
            figures: BasisFigures { revenue: d(revenue), accounting_income: d(profit), ..Default::default() },
            eliminated_income: d(sold_inside),
            eliminated_costs: d(bought_inside),
            eliminated_add_backs: Decimal::ZERO,
            foreign_tax: vec![],
            basis_change: Decimal::ZERO,
            pre_grouping: d(pre),
            pre_grouping_continuity: true,
            joined_on: None,
            mne_member: false,
            interest_excluded: false,
            rd: None,
            tp_across: vec![],
            transfers: vec![],
            transfers_unknown: false,
        }
    }

    /// 1,000,000 filed, 400,000 of transfers due and disclosed, then 300,000 of other income: what the disclosure says it
    /// holds decides, not the smaller figure. One recorded before it said so leaves the difference unclear, unless it is the
    /// transfers to the dirham.
    #[test]
    fn a_disclosure_that_holds_the_transfers_leaves_the_whole_difference() {
        let company = Uuid::from_u128(1);
        let line = |contribution: &str, transfers: &[&str]| MemberOut {
            company,
            contribution: d(contribution),
            transfers: transfers.iter().map(|a| Transfer { amount: d(a), ..Default::default() }).collect(),
            ..Default::default()
        };
        let tg = TaxGroup { effective_to: Some("2025-12-31".into()), ..Default::default() };
        let p = Period { start: date!(2025 - 01 - 01), end: date!(2025 - 12 - 31), due: date!(2026 - 09 - 30) };
        let changed = |said: Option<bool>, disclosed: MemberOut, now: &str| {
            let vd = GroupDisclosure { lines: vec![disclosed], transfers: said, ..Default::default() };
            let f = GroupFiling { lines: vec![line("1000000", &[])], disclosures: vec![vd], ..Default::default() };
            changed_since(&f, &[company], &[line(now, &["400000"])], takes_transfers(&tg, &p, &f))
        };
        let row = |amount: &str| vec![json!({ "company": company, "amount": d(amount) })];
        assert_eq!(changed(Some(true), line("1400000", &["400000"]), "1700000"), (row("300000"), false));
        assert_eq!(changed(Some(false), line("1100000", &[]), "1700000"), (row("200000"), false));
        assert_eq!(changed(None, line("1400000", &[]), "1700000"), (vec![], true));
        assert_eq!(changed(None, line("1400000", &[]), "1400000"), (vec![], false));
        assert_eq!(changed(None, line("1100000", &[]), "1500000"), (vec![], false));
    }

    /// Two companies leave on 1 January 2027: a transfer between others does not concern them, the gain on an asset stays out
    /// only when every one of its parties that left is still in one Qualifying Group with the group, that on goods never.
    #[test]
    fn a_transfer_follows_the_companies_that_leave() {
        let [p, s, x, t] = [(); 4].map(|()| Uuid::now_v7());
        let moved = |seller: Uuid, buyer: Uuid, kind: &str, date: &str| Transfer {
            seller,
            buyer,
            kind: kind.into(),
            date: date.into(),
            amount: d("100"),
            ..Default::default()
        };
        let left = |t: Transfer| t.left(&[s, x], date!(2027 - 01 - 01), &[s]).map(|t| t.kept_out);
        assert_eq!(left(moved(p, t, "asset", "2026-05-01")), None);
        assert_eq!(left(moved(p, s, "asset", "2026-05-01")), Some(Some("relief".into())));
        assert_eq!(left(moved(s, x, "asset", "2026-05-01")), Some(None));
        assert_eq!(left(moved(s, t, "goods", "2026-05-01")), Some(None));
        assert_eq!(left(moved(s, t, "goods", "2025-01-01")), Some(Some("two_years".into())));
        assert_eq!(left(moved(s, t, "goods", "2025-01-02")), Some(None));
    }

    /// Lines filed before they named their member are named by their place in the order they were filed in, once: the
    /// group's companies listed in another order later leave them with theirs.
    #[test]
    fn lines_filed_before_they_named_their_member_are_named_by_place() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let line = |company| MemberOut { company, ..Default::default() };
        let disclosure = GroupDisclosure { lines: vec![line(Uuid::nil()), line(b)], ..Default::default() };
        let filing = GroupFiling {
            lines: vec![line(Uuid::nil()), line(Uuid::nil())],
            disclosures: vec![disclosure],
            ..Default::default()
        };
        let mut tg = TaxGroup { filed: vec![filing], ..Default::default() };
        let companies = |lines: &[MemberOut]| lines.iter().map(|l| l.company).collect::<Vec<_>>();
        name_lines(&mut tg, &[a, b]);
        assert_eq!(
            (companies(&tg.filed[0].lines), companies(&tg.filed[0].disclosures[0].lines)),
            (vec![a, b], vec![a, b])
        );
        name_lines(&mut tg, &[b, a]);
        assert_eq!(companies(&tg.filed[0].lines), [a, b]);
    }

    /// Interest between members nets out; a bank member's interest stays out (MD 126/2023 Art. 12(5)); above AED 12m
    /// the warning fires.
    #[test]
    fn group_net_interest() {
        let with = |expense: &str, income: &str, bank: bool| {
            let mut m = member("1000000", "5000000", "0", "0", "0");
            (m.figures.interest_expense, m.figures.interest_income) = (d(expense), d(income));
            m.figures.net_interest = d(expense) - d(income);
            m.interest_excluded = bank;
            m
        };
        let (start, end) = (date!(2026 - 01 - 01), date!(2026 - 12 - 31));
        let run = |ms: &[MemberIn]| {
            compute(start, end, false, ms, vec![], vec![], true, vec![], Default::default()).unwrap().0
        };
        let r = run(&[with("12000000", "0", false), with("0", "0", false)]);
        assert!(!r.warnings.contains(&"interest_limitation_applies".to_string()), "exactly AED 12m");
        let r = run(&[with("12000000.01", "0", false), with("500000", "500000", false)]);
        assert!(r.warnings.contains(&"interest_limitation_applies".to_string()));
        let r = run(&[with("12000000.01", "0", true), with("0", "0", false)]);
        assert!(!r.warnings.contains(&"interest_limitation_applies".to_string()), "a bank's interest is left out");
    }

    /// CTGTGR1 example 32. Net interest recipients do not dilute the
    /// allocation to the members with positive net interest expenditure.
    #[test]
    fn only_positive_net_interest_shares_the_deduction() {
        let mut lines: Vec<MemberOut> =
            [("30000000", "100000000"), ("20000000", "100000000"), ("100000000", "-100000000")]
                .into_iter()
                .map(|(income, net)| MemberOut {
                    standalone_income: d(income),
                    contribution: d(income),
                    net_interest: d(net),
                    pre_grouping_available: d("100000000"),
                    ..Default::default()
                })
                .collect();
        let mut cap =
            corporate_tax::InterestCap { net: d("100000000"), deductible: d("90000000"), ..Default::default() };
        attribute_interest(&mut lines, Some(&cap));
        assert_eq!(lines[1].loss_ceiling(), d("75000000"));
        assert_eq!(lines[2].loss_ceiling(), d("100000000"));
        cap.deductible = cap.net;
        attribute_interest(&mut lines, Some(&cap));
        assert_eq!(lines[1].loss_ceiling(), d("20000000"));
    }

    /// CTGTGR1 §9.2.3.1: no limitation this year, and AED 4m brought forward is deducted beside the AED 8m of the year.
    /// Company S (6m of the 8m) takes 3m of it and company T 1m: 20m - 3m = 17m and 10m - 1m = 9m, together the group's
    /// 30m - 4m. A company with net interest income takes none, and with no net expenditure at all the income decides.
    #[test]
    fn interest_brought_forward_is_attributed_when_nothing_is_limited() {
        let run = |members: [(&str, &str); 3]| {
            let mut lines: Vec<MemberOut> = members
                .into_iter()
                .map(|(income, net)| MemberOut { contribution: d(income), net_interest: d(net), ..Default::default() })
                .collect();
            let cap = corporate_tax::InterestCap {
                net: d("12000000"),
                deductible: d("12000000"),
                brought_forward_used: d("4000000"),
                ..Default::default()
            };
            attribute_interest(&mut lines, Some(&cap));
            lines.iter().map(|l| l.attributable_income.unwrap()).collect::<Vec<_>>()
        };
        assert_eq!(
            run([("20000000", "6000000"), ("10000000", "2000000"), ("5000000", "-1000000")]),
            [d("17000000"), d("9000000"), d("5000000")]
        );
        assert_eq!(
            run([("20000000", "0"), ("10000000", "0"), ("10000000", "0")]),
            [d("18000000"), d("9000000"), d("9000000")]
        );
    }

    fn facts() -> Facts {
        Facts { resident: true, juridical: true, qfzp: false, exempt: false, year_end_month: Some(12) }
    }

    #[test]
    fn conditions_the_app_can_check() {
        let own = |o: &str| Some(d(o));
        let ok = conditions(&[facts(), facts()], 0, &[None, own("95")]);
        assert!(ok.is_empty(), "95% exactly is enough");
        let mut fz = facts();
        fz.qfzp = true;
        let mut march = facts();
        march.year_end_month = Some(3);
        let mut abroad = facts();
        (abroad.resident, abroad.exempt) = (false, true);
        let got = conditions(&[facts(), fz, march, abroad], 0, &[None, own("94.99"), own("100"), own("100")]);
        assert_eq!(
            got,
            [
                (1, "qualifying_free_zone_person"),
                (1, "ownership_below_95"),
                (2, "financial_year_differs"),
                (3, "not_resident"),
                (3, "exempt_person")
            ]
        );
    }

    /// A group of 2025 that ended: the Subsidiary takes out its 300 of pre-grouping losses left (dated before it joined),
    /// the Parent the group's pool (Art. 42(6), 42(7)(a)); taken out of the group, the Subsidiary keeps its filed years.
    #[test]
    fn what_a_member_takes_out_of_the_group() {
        let (p, s) = (Uuid::now_v7(), Uuid::now_v7());
        let line = |company| MemberOut { company, ..Default::default() };
        let pool = vec![LossBlock { origin_end: date!(2025 - 12 - 31), amount: d("1000") }];
        let tg = TaxGroup {
            parent: p,
            effective_from: "2025-01-01".into(),
            effective_to: Some("2025-12-31".into()),
            pre_grouping_losses: BTreeMap::from([(s, d("500"))]),
            filed: vec![GroupFiling {
                start: "2025-01-01".into(),
                end: "2025-12-31".into(),
                result: corporate_tax::Result { losses_after: pool.clone(), ..Default::default() },
                balances: BTreeMap::from([(s, d("300"))]),
                lines: vec![line(p), line(s)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let as_kept = |company, companies: Vec<Uuid>| Membership { company, companies, tg: tg.clone() };
        let (y25, y26) =
            ((date!(2025 - 01 - 01), date!(2025 - 12 - 31)), (date!(2026 - 01 - 01), date!(2026 - 12 - 31)));
        let covered = |m: &Membership, (start, end)| covering(std::slice::from_ref(m), start, end).is_some();
        let sub = as_kept(s, vec![p, s]);
        assert!(covered(&sub, y25) && !covered(&sub, y26));
        let (losses, interest, rd) = sub.carry_out(y25.1);
        assert_eq!(losses, [LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("300") }]);
        assert!(interest.is_empty() && rd.is_empty());
        assert_eq!(as_kept(p, vec![p, s]).carry_out(y25.1).0, pool);
        assert_eq!(sub.unfiled_before(y26.0), None);
        // Taken out of a group that goes on: its years are those filed with it.
        let mut on = as_kept(s, vec![p]);
        on.tg.effective_to = None;
        assert!(covered(&on, y25) && !covered(&on, y26));
        assert_eq!(on.carry_out(y25.1).0[0].amount, d("300"));
        // Nothing filed: as declared, and the members are told.
        let mut unfiled = as_kept(s, vec![p, s]);
        unfiled.tg.filed.clear();
        assert_eq!(unfiled.carry_out(y25.1).0[0].amount, d("500"));
        assert_eq!(unfiled.unfiled_before(y26.0).as_deref(), Some("2025-12-31"));
        // Admitted again from 2027 and still in: after its first stay it took out the 300 that stay left, dated before
        // that stay began, not anything of its stay now.
        let mut again = as_kept(s, vec![p, s]);
        (again.tg.effective_to, again.tg.joined_on) = (None, BTreeMap::from([(s, "2027-01-01".into())]));
        again.tg.pre_grouping_losses = BTreeMap::from([(s, d("900"))]);
        assert!(covered(&again, y25) && !covered(&again, y26));
        assert_eq!(again.carry_out(y25.1).0, [LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("300") }]);
        // The group ends with 2027, the return of that stay not marked filed: it takes out what it declared for that
        // stay, not what its first stay left, which it took out after 2025 (neither lost nor used twice).
        again.tg.effective_to = Some("2027-12-31".into());
        let y27 = date!(2027 - 12 - 31);
        assert_eq!(again.carry_out(y27).0, [LossBlock { origin_end: date!(2026 - 12 - 31), amount: d("900") }]);
        again.tg.pre_grouping_losses = BTreeMap::from([(s, d("0"))]);
        assert!(again.carry_out(y27).0.is_empty());
        assert_eq!(again.unfiled_before(date!(2028 - 01 - 01)).as_deref(), Some("2027-12-31"));
        // Cessation warning (Art. 42(7)(a) vs CTGTGR1 §10.2.3): fires right after cessation only when a Subsidiary
        // still in the group has unused pre-grouping losses.
        assert_eq!(again.ceased_pre_grouping(date!(2028 - 01 - 01)), None);
        again.tg.pre_grouping_losses = BTreeMap::from([(s, d("900"))]);
        assert_eq!(again.ceased_pre_grouping(date!(2028 - 01 - 01)).as_deref(), Some("2027-12-31"));
        assert_eq!(again.ceased_pre_grouping(date!(2029 - 01 - 01)), None);
        let parent_view = Membership { company: p, companies: vec![p, s], tg: again.tg.clone() };
        assert_eq!(parent_view.ceased_pre_grouping(date!(2028 - 01 - 01)).as_deref(), Some("2027-12-31"));

        // A disclosure on 2024 propagates through filed 2025 for carry_out and ceased_pre_grouping (both directions,
        // and Parent group losses too).
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            result: corporate_tax::Result {
                losses_after: vec![LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("200") }],
                ..Default::default()
            },
            balances: BTreeMap::from([(s, d("100"))]),
            lines: vec![line(p), line(s)],
            disclosures: vec![GroupDisclosure {
                result: corporate_tax::Result {
                    losses_after: vec![LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("500") }],
                    ..Default::default()
                },
                balances: BTreeMap::from([(s, d("0"))]),
                lines: vec![line(p), line(s)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let f25 = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            result: corporate_tax::Result {
                losses_after: vec![LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("200") }],
                ..Default::default()
            },
            balances: BTreeMap::from([(s, d("100"))]),
            lines: vec![line(p), line(s)],
            ..Default::default()
        };
        let mut prop_tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            effective_to: Some("2025-12-31".into()),
            pre_grouping_losses: BTreeMap::from([(s, d("100"))]),
            filed: vec![f24, f25],
            ..Default::default()
        };
        let sub_prop = Membership { company: s, companies: vec![p, s], tg: prop_tg.clone() };
        assert!(sub_prop.carry_out(y25.1).0.is_empty());
        assert_eq!(sub_prop.ceased_pre_grouping(y26.0), None);
        let par_prop = Membership { company: p, companies: vec![p, s], tg: prop_tg.clone() };
        assert_eq!(par_prop.carry_out(y25.1).0, [LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("500") }]);
        // Reversed: disclosure restores 100 while stored 2025 filing has 0.
        prop_tg.filed[0].disclosures[0].balances.insert(s, d("100"));
        prop_tg.filed[1].balances.insert(s, d("0"));
        let sub_restored = Membership { company: s, companies: vec![p, s], tg: prop_tg.clone() };
        assert_eq!(
            sub_restored.carry_out(y25.1).0,
            [LossBlock { origin_end: date!(2023 - 12 - 31), amount: d("100") }]
        );
        assert_eq!(sub_restored.ceased_pre_grouping(y26.0).as_deref(), Some("2025-12-31"));
        // If 2025 failed continuity for S, restored losses from 2024 are forfeited in 2025.
        prop_tg.filed[1].lines[1].pre_grouping_continuity = Some(false);
        let sub_lost = Membership { company: s, companies: vec![p, s], tg: prop_tg.clone() };
        assert!(sub_lost.carry_out(y25.1).0.is_empty());
        assert_eq!(sub_lost.ceased_pre_grouping(y26.0), None);
        // Removing S from the consolidation group after cessation still warns S and P when S was in the final filing.
        prop_tg.filed[1].lines[1].pre_grouping_continuity = Some(true);
        let sub_removed = Membership { company: s, companies: vec![], tg: prop_tg.clone() };
        let par_removed = Membership { company: p, companies: vec![p], tg: prop_tg };
        assert_eq!(sub_removed.ceased_pre_grouping(y26.0).as_deref(), Some("2025-12-31"));
        assert_eq!(par_removed.ceased_pre_grouping(y26.0).as_deref(), Some("2025-12-31"));
    }

    /// The periods the group's return covers for each kind of member (Art. 40(4)-(5)): its stay now, or once it is out
    /// its last one, and every group return marked filed with it; not its years before, after or between two stays.
    #[test]
    fn a_members_stays_are_the_groups_periods() {
        let (p, s, x) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let year = |y: i32| {
            let start = Date::from_calendar_date(y, time::Month::January, 1).unwrap();
            (start, Date::from_calendar_date(y, time::Month::December, 31).unwrap())
        };
        let filed = |y: i32, with: &[Uuid]| GroupFiling {
            start: year(y).0.to_string(),
            end: year(y).1.to_string(),
            lines: with.iter().map(|&company| MemberOut { company, ..Default::default() }).collect(),
            ..Default::default()
        };
        let years = |m: &Membership| {
            (2023..=2028)
                .filter(|y| covering(std::slice::from_ref(m), year(*y).0, year(*y).1).is_some())
                .collect::<Vec<_>>()
        };
        let tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            ownership: BTreeMap::from([(s, d("100")), (x, d("100"))]),
            joined_on: BTreeMap::from([(x, "2026-01-01".into())]),
            ..Default::default()
        };
        let at = |company, companies: &[Uuid], tg: &TaxGroup| Membership {
            company,
            companies: companies.to_vec(),
            tg: tg.clone(),
        };
        // The Parent and a founding Subsidiary from its first day, a later one from joining.
        assert_eq!(years(&at(p, &[p, s, x], &tg)), [2024, 2025, 2026, 2027, 2028]);
        assert_eq!(years(&at(x, &[p, s, x], &tg)), [2026, 2027, 2028]);
        // The group ended with 2026: the years after are their own.
        let ended = TaxGroup { effective_to: Some("2026-12-31".into()), ..tg.clone() };
        assert_eq!(years(&at(s, &[p, s, x], &ended)), [2024, 2025, 2026]);
        // In 2024 (marked filed with it), on its own in 2025, admitted again from 2026.
        let again = TaxGroup {
            joined_on: BTreeMap::from([(s, "2026-01-01".into())]),
            left: BTreeMap::from([(s, "2024-01-01".into())]),
            filed: vec![filed(2024, &[p, s]), filed(2025, &[p])],
            ..tg.clone()
        };
        assert_eq!(years(&at(s, &[p, s], &again)), [2024, 2026, 2027, 2028]);
        // Taken out again after 2026 was marked filed with it: 2025 between its stays is still its own.
        let out = TaxGroup {
            left: BTreeMap::from([(s, "2026-01-01".into())]),
            filed: vec![filed(2024, &[p, s]), filed(2025, &[p]), filed(2026, &[p, s])],
            joined_on: BTreeMap::new(),
            ..tg.clone()
        };
        let gone = at(s, &[p], &out);
        assert_eq!(years(&gone), [2024, 2026]);
        // Each stay hands on what it leaves: after 2024 from before 2024, after 2026 from before 2026.
        let mut kept = out.clone();
        kept.filed[0].balances = BTreeMap::from([(s, d("100"))]);
        kept.filed[2].balances = BTreeMap::from([(s, d("40"))]);
        let gone = at(s, &[p], &kept);
        let after = |y: i32| {
            gone.carry_out(year(y).1).0.into_iter().map(|b| (b.origin_end.year(), b.amount)).collect::<Vec<_>>()
        };
        assert_eq!((after(2024), after(2026)), (vec![(2023, d("100"))], vec![(2025, d("40"))]));
        // Of a group the company was in, the right one: another group's years are not this one's.
        let other = TaxGroup { parent: x, effective_from: "2027-01-01".into(), ..Default::default() };
        let both =
            [at(s, &[p], &kept), at(s, &[x, s], &TaxGroup { ownership: BTreeMap::from([(s, d("100"))]), ..other })];
        let named = |y: i32| covering(&both, year(y).0, year(y).1).map(|g| g.tg.parent);
        assert_eq!((2024..=2027).map(named).collect::<Vec<_>>(), [Some(p), None, Some(p), Some(x)]);
        // Taken out again before its later stay was marked filed: that stay is its own, and unfiled_before stays none.
        let early = TaxGroup { filed: vec![filed(2024, &[p, s]), filed(2025, &[p])], ..out.clone() };
        let early_m = at(s, &[p], &early);
        assert_eq!(years(&early_m), [2024]);
        assert_eq!(early_m.unfiled_before(date!(2026 - 01 - 01)), None);
        // In from 2024, which is not marked filed, and 2025, marked filed with it; taken out for 2026 and admitted again
        // from 2027: 2024 stays the group's, and after 2025 it takes out what 2025 left, dated before 2024.
        let mut back = TaxGroup { filed: vec![filed(2025, &[p, s])], ..tg.clone() };
        back.filed[0].balances = BTreeMap::from([(s, d("100"))]);
        keep_left(&mut back, &[p, s, x], &[p, x], &BTreeMap::new());
        assert_eq!(years(&at(s, &[p, x], &back)), [2024, 2025]);
        back.joined_on.insert(s, "2027-01-01".into());
        keep_left(&mut back, &[p, x], &[p, s, x], &BTreeMap::new());
        let back = at(s, &[p, s, x], &back);
        assert_eq!(years(&back), [2024, 2025, 2027, 2028]);
        assert_eq!(back.carry_out(year(2025).1).0, [LossBlock { origin_end: date!(2023 - 12 - 31), amount: d("100") }]);
        // Moving effective_from forward clamps recorded stays and `left` to the group's dates.
        let mut trimmed = TaxGroup {
            effective_from: "2025-01-01".into(),
            left: BTreeMap::from([(s, "2024-01-01".into())]),
            stays: BTreeMap::from([(s, vec![("2024-01-01".into(), "2025-12-31".into())])]),
            filed: vec![filed(2025, &[p, s])],
            ..tg.clone()
        };
        trimmed.filed[0].balances = BTreeMap::from([(s, d("100"))]);
        let m_out = at(s, &[p, x], &trimmed);
        assert_eq!(years(&m_out), [2025]);
        assert_eq!(
            m_out.carry_out(year(2025).1).0,
            [LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("100") }]
        );
        // Legacy `left`-only record re-admitted via `preserve_left_stays` keeps its earlier stay.
        let mut legacy = TaxGroup {
            left: BTreeMap::from([(s, "2024-01-01".into())]),
            filed: vec![filed(2025, &[p, s])],
            ..tg.clone()
        };
        let (old_pre, old_own) = (legacy.pre_grouping_losses.clone(), legacy.ownership.clone());
        preserve_left_stays(&mut legacy, &old_pre, &old_own, &[p, x]);
        legacy.left.retain(|c, _| ![p, s, x].contains(c));
        legacy.joined_on.insert(s, "2027-01-01".into());
        assert_eq!(years(&at(s, &[p, s, x], &legacy)), [2024, 2025, 2027, 2028]);
        // Never in it: nothing.
        assert!(years(&at(Uuid::now_v7(), &[p, s], &tg)).is_empty());
    }

    /// Restoring a re-admitted Subsidiary's closed copy (removed from `companies`, empty `left`, retained `joined_on`,
    /// `ownership` and earlier completed stay) preserves an unfiled year at the start of its latest stay (docs/BACKUP.md).
    #[test]
    fn restored_readmitted_member_keeps_unfiled_year_of_latest_stay() {
        let (p, s) = (Uuid::now_v7(), Uuid::now_v7());
        let year = |y: i32| {
            (
                Date::from_calendar_date(y, time::Month::January, 1).unwrap(),
                Date::from_calendar_date(y, time::Month::December, 31).unwrap(),
            )
        };
        let filed = |y: i32, bal: &str| GroupFiling {
            start: year(y).0.to_string(),
            end: year(y).1.to_string(),
            balances: BTreeMap::from([(s, d(bal))]),
            lines: vec![MemberOut { company: s, ..Default::default() }],
            ..Default::default()
        };
        // S completed 2024 stay, standalone 2025, rejoined 2026 (unfiled), 2027 filed; backup restore removed S from `companies`.
        let tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            ownership: BTreeMap::from([(s, d("100"))]),
            joined_on: BTreeMap::from([(s, "2026-01-01".into())]),
            stays: BTreeMap::from([(s, vec![("2024-01-01".into(), "2024-12-31".into())])]),
            filed: vec![filed(2024, "200"), filed(2027, "400")],
            ..Default::default()
        };
        let restored = Membership { company: s, companies: vec![], tg };
        let covered: Vec<i32> = (2024..=2028)
            .filter(|y| covering(std::slice::from_ref(&restored), year(*y).0, year(*y).1).is_some())
            .collect();
        assert_eq!(covered, [2024, 2026, 2027], "2026 must remain covered by the restored latest stay");
        assert_eq!(
            restored.carry_out(year(2027).1).0,
            [LossBlock { origin_end: date!(2025 - 12 - 31), amount: d("400") }],
            "latest stay loss origin must date before 2026-01-01"
        );
    }

    /// Worked example: the Parent earns 600k of which 100k from selling to the Subsidiary, which
    /// books that 100k as a cost and earns 300k. The group is taxed on 800k with one 375k band.
    #[test]
    fn one_band_and_intercompany_removed() {
        let (s, e) = (date!(2026 - 01 - 01), date!(2026 - 12 - 31));
        let ms = [member("600000", "5000000", "100000", "0", "0"), member("300000", "2000000", "0", "100000", "0")];
        let (r, lines) = compute(s, e, false, &ms, vec![], vec![], true, vec![], Default::default()).unwrap();
        assert_eq!(r.income_before_losses, d("900000.00"), "profit is unchanged when both sides booked it");
        assert_eq!((r.taxable_income, r.tax), (d("900000.00"), d("47250.00")));
        assert_eq!((lines[0].contribution, lines[1].contribution), (d("500000.00"), d("400000.00")));
        // Standalone returns would pay 20,250 + 0: in a group the band counts once.
        assert_eq!(r.zero_rate_band, d("375000.00"));

        // The Subsidiary has not booked the bill yet: the sale is still removed from the group.
        let ms = [member("600000", "5000000", "100000", "0", "0"), member("400000", "2000000", "0", "0", "0")];
        assert_eq!(
            compute(s, e, false, &ms, vec![], vec![], true, vec![], Default::default()).unwrap().0.income_before_losses,
            d("900000.00")
        );

        // The Subsidiary tagged the bill as entertainment: its 50k add-back goes with the cost.
        let mut sub = member("300000", "2000000", "0", "100000", "0");
        sub.figures.add_backs.client_entertainment = d("100000");
        sub.eliminated_add_backs = d("50000");
        let ms = [member("600000", "5000000", "100000", "0", "0"), sub];
        let (r, lines) = compute(s, e, false, &ms, vec![], vec![], true, vec![], Default::default()).unwrap();
        assert_eq!(r.income_before_losses, d("900000.00"));
        assert_eq!((lines[1].add_backs, lines[1].standalone_income), (d("0.00"), d("350000.00")));

        // 100.01 of intercompany and 100.01 of outside entertainment: half of the 100.01 kept is 50.01,
        // not 100.01 - 50.01.
        let mut sub = member("300000", "2000000", "0", "100.01", "0");
        sub.figures.add_backs.client_entertainment = d("200.02");
        sub.eliminated_add_backs = AddBacks { client_entertainment: d("100.01"), ..Default::default() }.unrounded();
        let ms = [member("600000", "5000000", "100.01", "0", "0"), sub];
        let (r, lines) = compute(s, e, false, &ms, vec![], vec![], true, vec![], Default::default()).unwrap();
        assert_eq!((lines[1].add_backs, lines[1].standalone_income), (d("50.01"), d("300100.01")));
        assert_eq!(lines[1].contribution, d("300150.02"));
        assert_eq!(r.income_before_losses, d("900050.01"));
    }

    #[test]
    fn group_dividend_reversal() {
        let mut sub = member("400000", "450000", "0", "0", "0");
        sub.figures.exempt_income = d("-50000");
        let ms = [member("600000", "600000", "0", "0", "0"), sub];
        let (r, lines) = compute(
            date!(2026 - 01 - 01),
            date!(2026 - 12 - 31),
            false,
            &ms,
            vec![],
            vec![],
            true,
            vec![],
            Default::default(),
        )
        .unwrap();
        assert_eq!(lines[1].attributable_income, Some(d("450000")));
        assert_eq!((r.exempt_income, r.taxable_income, r.tax), (d("-50000"), d("1050000"), d("60750")));
    }

    /// MD 301/2024 Art. 7 and the FTA's example 36 (CTGTGR1 §10.2.1): pre-grouping losses reach only
    /// the member's own income and the shared 75% cap; group losses take what is left.
    #[test]
    fn pre_grouping_losses_first_and_capped() {
        let (s, e) = (date!(2026 - 01 - 01), date!(2026 - 12 - 31));
        // Group income 0.8m: the Subsidiary earns 1.2m, the Parent loses 0.4m; 1m pre-grouping loss.
        let ms = [member("-400000", "1", "0", "0", "0"), member("1200000", "1", "0", "0", "1000000")];
        let pool = vec![LossBlock { origin_end: date!(2025 - 12 - 31), amount: d("500000") }];
        let (r, lines) = compute(s, e, false, &ms, pool.clone(), vec![], true, vec![], Default::default()).unwrap();
        assert_eq!((r.pre_grouping_used, r.losses_used), (d("600000.00"), d("600000.00")), "75% of 0.8m");
        assert_eq!(lines[1].pre_grouping_used, d("600000.00"));
        assert_eq!(r.losses_after, pool, "group losses wait: the cap is used up");
        assert_eq!(r.taxable_income, d("200000.00"));

        // A member's pre-grouping losses never exceed its own income.
        let ms = [member("1000000", "1", "0", "0", "0"), member("100000", "1", "0", "0", "1000000")];
        let (r, lines) = compute(s, e, false, &ms, pool.clone(), vec![], true, vec![], Default::default()).unwrap();
        assert_eq!(lines[1].pre_grouping_used, d("100000.00"));
        assert_eq!(r.losses_used, d("600000.00"), "then 500k of the group pool");
        assert_eq!(r.taxable_income, d("500000.00"));

        // Both the group and the subsidiary fail their own test (CTL Art. 39, 42(5)).
        let mut ms = ms;
        ms[1].pre_grouping_continuity = false;
        let (r, lines) = compute(s, e, false, &ms, pool, vec![], false, vec![], Default::default()).unwrap();
        assert_eq!((r.losses_forfeited, lines[1].pre_grouping_used), (d("1500000.00"), d("0.00")));
        assert!(r.warnings.iter().any(|w| w == "losses_forfeited_continuity"));
        let (r, _) = compute(s, e, false, &ms, vec![], vec![], false, vec![], Default::default()).unwrap();
        assert_eq!(r.losses_forfeited, d("1000000.00"), "also when the group has no pool");
        assert!(r.warnings.iter().any(|w| w == "losses_forfeited_continuity"));
    }

    /// The members' R&D spend and staff are added up for the thresholds (MD 24/2026 Art. 2(3)) and the credit is used
    /// against the group's tax (Art. 13(1)): one R&D Staff each earns nothing alone, two together earn 15%.
    #[test]
    fn rd_claims_added_up_for_the_group() {
        let (s, e) = (date!(2026 - 01 - 01), date!(2026 - 12 - 31));
        let claim = |spend: &str| corporate_tax::RdClaim {
            staff: d("1"),
            projects: vec![corporate_tax::RdSpend {
                project_id: Uuid::now_v7(),
                consumables: d(spend),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (mut a, mut b) = (member("3000000", "6000000", "0", "0", "0"), member("0", "1000000", "0", "0", "0"));
        (a.rd, b.rd) = (Some(claim("600000")), Some(claim("700000")));
        let (r, _) = compute(s, e, false, &[a, b], vec![], vec![], true, vec![], Default::default()).unwrap();
        // 1,300,000 with 2 staff: 15% throughout (6 are needed for 35%).
        assert_eq!((r.tax, r.rd_tax_credit, r.payable), (d("236250.00"), d("195000.00"), d("41250.00")));
        // The group's return summary carries it on line 25: line 24 less 25 is 26.
        let lines = crate::ct_schedule::summary(&r, &Default::default());
        assert_eq!((lines[24].amount, lines[23].amount - lines[24].amount), (d("195000.00"), lines[25].amount));
    }

    /// Fallback exit walk without persisted snapshots must not apply `rd_through` a second time after importing an
    /// unchanged R&D closing balance across an unfiled gap (CD 215/2025 Art. 6; MD 24/2026 Art. 2).
    #[test]
    fn legacy_gap_fallback_does_not_double_count_rd_credit() {
        let (p, s) = (Uuid::now_v7(), Uuid::now_v7());
        let rd_end = date!(2026 - 12 - 31);
        let rd_carry = corporate_tax::RdCarry {
            credits: vec![corporate_tax::RdBlock { origin_end: rd_end, amount: d("100000") }],
            last_claim: Some(corporate_tax::RdLastClaim { end: rd_end, qfzp: false }),
            used: Decimal::ZERO,
        };
        let mut r24 = corporate_tax::Result { taxable_person: true, ..Default::default() };
        r24.losses_after = vec![LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("50000") }];
        let mut r24_disc = r24.clone();
        r24_disc.losses_after = vec![LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("80000") }];
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            result: r24,
            lines: vec![MemberOut { company: p, ..Default::default() }, MemberOut { company: s, ..Default::default() }],
            disclosures: vec![GroupDisclosure {
                result: r24_disc,
                lines: vec![
                    MemberOut { company: p, ..Default::default() },
                    MemberOut { company: s, ..Default::default() },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut r26 = corporate_tax::Result { taxable_person: true, ..Default::default() };
        r26.rd = Some(corporate_tax::RdSchedule { credit: d("100000"), ..Default::default() });
        r26.rd_after = rd_carry.clone();
        let f26 = GroupFiling {
            start: "2026-01-01".into(),
            end: "2026-12-31".into(),
            result: r26,
            lines: vec![MemberOut { company: p, ..Default::default() }, MemberOut { company: s, ..Default::default() }],
            ..Default::default()
        };
        let tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            effective_to: Some("2026-12-31".into()),
            ownership: BTreeMap::from([(s, d("100"))]),
            filed: vec![f24, f26],
            ..Default::default()
        };
        let parent_view = Membership { company: p, companies: vec![p, s], tg };
        let (_, _, rd) = parent_view.carry_out(rd_end);
        let total: Decimal = rd.credits.iter().map(|b| b.amount).sum();
        assert_eq!(total, d("100000"), "R&D credit must be carried once across an unfiled gap: {rd:?}");
        assert_eq!(rd.credits.len(), 1, "expected a single 100,000 credit block: {rd:?}");
    }

    /// A legacy Subsidiary record serialized before `exit_snapshots` existed (carrying `pre_grouping_cap` with cleared
    /// `result`) must keep its carried losses on exit, and re-projecting via `kept_by` must never serialize
    /// `pre_grouping_cap` (CT Law Art. 42(6); docs/CONSOLIDATION.md).
    #[test]
    fn legacy_subsidiary_record_retains_pre_grouping_cap_without_serializing_it() {
        let (p, s) = (Uuid::now_v7(), Uuid::now_v7());
        let empty_result = serde_json::to_value(corporate_tax::Result::default()).unwrap();
        let legacy_json = serde_json::json!({
            "name": "Falcon Legacy",
            "companies": [s],
            "year_end_month": 12,
            "tax_group": {
                "parent": p,
                "effective_from": "2024-01-01",
                "effective_to": "2025-12-31",
                "ownership": { s.to_string(): "100" },
                "pre_grouping_losses": { s.to_string(): "100000" },
                "filed": [
                    {
                        "start": "2024-01-01",
                        "end": "2024-12-31",
                        "filed_on": "2025-06-30",
                        "result": empty_result,
                        "balances": { s.to_string(): "0" },
                        "lines": [{
                            "company": s,
                            "standalone_income": "100000",
                            "attributable_income": "100000",
                            "pre_grouping_continuity": true,
                            "pre_grouping_cap": "100000",
                            "pre_grouping_available": "100000",
                            "pre_grouping_used": "100000"
                        }],
                        "disclosures": [{
                            "rows": [{ "company": s, "amount": "-100000", "note": "Reversed" }],
                            "reason": "Reversed invoice",
                            "aware_on": "2026-09-01",
                            "submitted_on": "2026-09-02",
                            "reference": "VD-L24",
                            "result": empty_result,
                            "balances": { s.to_string(): "100000" },
                            "lines": [{
                                "company": s,
                                "standalone_income": "0",
                                "attributable_income": "0",
                                "pre_grouping_continuity": true,
                                "pre_grouping_cap": "0",
                                "pre_grouping_available": "100000",
                                "pre_grouping_used": "0"
                            }]
                        }]
                    },
                    {
                        "start": "2025-01-01",
                        "end": "2025-12-31",
                        "filed_on": "2026-06-30",
                        "result": empty_result,
                        "balances": { s.to_string(): "0" },
                        "lines": [{
                            "company": s,
                            "standalone_income": "100000",
                            "attributable_income": "100000",
                            "pre_grouping_continuity": true,
                            "pre_grouping_cap": "0",
                            "pre_grouping_available": "0",
                            "pre_grouping_used": "0"
                        }]
                    }
                ]
            }
        });
        let g: consolidation::GroupData = serde_json::from_value(legacy_json).expect("deserialize legacy Subsidiary");
        let tg = g.tax_group.clone().unwrap();
        assert!(tg.exit_snapshots.is_empty(), "legacy record has no exit_snapshots");
        let view = Membership { company: s, companies: g.companies.clone(), tg };
        assert_eq!(
            view.carry_out(date!(2025 - 12 - 31)).0,
            [LossBlock { origin_end: date!(2023 - 12 - 31), amount: d("100000") }],
            "legacy Subsidiary record must retain 100,000 when 2025 pre_grouping_cap was 0"
        );
        let projected = kept_by(&g, s);
        let raw = serde_json::to_string(&projected).expect("serialize kept_by");
        assert!(!raw.contains("pre_grouping_cap"), "re-serialized copy must never write pre_grouping_cap: {raw}");
        let roundtrip: consolidation::GroupData = serde_json::from_str(&raw).expect("roundtrip");
        let rt_view = Membership { company: s, companies: roundtrip.companies, tg: roundtrip.tax_group.unwrap() };
        assert_eq!(
            rt_view.carry_out(date!(2025 - 12 - 31)).0,
            [LossBlock { origin_end: date!(2023 - 12 - 31), amount: d("100000") }],
            "round-tripped Subsidiary copy must still carry out 100,000 without pre_grouping_cap"
        );
    }

    /// `walk_exit_pure` must verify `prior_filings` against all earlier group filings (not just the stay-filtered
    /// slice) and apply stay-transition resets when walking across a re-admitted member's stays (CT Law Art. 42(6)).
    #[test]
    fn walk_exit_pure_handles_later_joiner_and_readmitted_member_stay_transitions() {
        let (p, u, s) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mk_result = |income: &str, pre_used: &str| corporate_tax::Result {
            taxable_person: true,
            income_before_losses: d(income),
            pre_grouping_used: d(pre_used),
            ..Default::default()
        };
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            filed_on: "2025-06-30".into(),
            result: mk_result("0", "0"),
            balances: BTreeMap::from([(p, d("0")), (u, d("0"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(u, "0", "0", "0")],
            prior_filings: Some(BTreeMap::new()),
            ..Default::default()
        };
        let fp24 = filing_fingerprint(&f24);
        let f25 = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            filed_on: "2026-06-30".into(),
            result: mk_result("0", "0"),
            balances: BTreeMap::from([(p, d("0")), (u, d("0")), (s, d("100000"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(u, "0", "0", "0"), mk_line(s, "0", "100000", "0")],
            prior_filings: Some(BTreeMap::from([("2024-01-01".into(), fp24.clone())])),
            ..Default::default()
        };
        let fp25 = filing_fingerprint(&f25);
        let f26 = GroupFiling {
            start: "2026-01-01".into(),
            end: "2026-12-31".into(),
            filed_on: "2027-06-30".into(),
            result: mk_result("0", "0"),
            balances: BTreeMap::from([(p, d("0")), (s, d("100000"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(s, "0", "100000", "0")],
            prior_filings: Some(BTreeMap::from([
                ("2024-01-01".into(), fp24.clone()),
                ("2025-01-01".into(), fp25.clone()),
            ])),
            ..Default::default()
        };
        let fp26 = filing_fingerprint(&f26);
        // 2027: U re-admitted with 80k; P 20k, U 80k, S 100k (group 200k, 75%=150k) -> U uses 80k, S uses 70k, leaves 30k.
        let f27 = GroupFiling {
            start: "2027-01-01".into(),
            end: "2027-12-31".into(),
            filed_on: "2028-06-30".into(),
            result: mk_result("200000", "150000"),
            balances: BTreeMap::from([(p, d("0")), (u, d("0")), (s, d("30000"))]),
            lines: vec![
                mk_line(p, "20000", "0", "0"),
                mk_line(u, "80000", "80000", "80000"),
                mk_line(s, "100000", "100000", "70000"),
            ],
            prior_filings: Some(BTreeMap::from([
                ("2024-01-01".into(), fp24),
                ("2025-01-01".into(), fp25),
                ("2026-01-01".into(), fp26),
            ])),
            ..Default::default()
        };
        let companies = vec![p, u, s];
        let tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            effective_to: Some("2027-12-31".into()),
            ownership: BTreeMap::from([(u, d("100")), (s, d("100"))]),
            joined_on: BTreeMap::from([(s, "2025-01-01".into()), (u, "2027-01-01".into())]),
            stays: BTreeMap::from([(u, vec![("2024-01-01".into(), "2025-12-31".into())])]),
            stay_pre_grouping: BTreeMap::from([(u, BTreeMap::from([("2024-01-01".into(), d("0"))]))]),
            pre_grouping_losses: BTreeMap::from([(s, d("100000")), (u, d("80000"))]),
            filed: vec![f24, f25, f26, f27],
            ..Default::default()
        };
        // Clean record (no disclosures): S joined in 2025 and must carry out 30,000.
        assert_eq!(
            tg.effective_pre_grouping(s, &companies, date!(2025 - 01 - 01), date!(2027 - 12 - 31)),
            Some(d("30000")),
            "clean stay starting after group inception must not falsely fail incorporates_all"
        );
        // Also when 2025 has a disclosure forcing walk_exit_pure to walk 2025 -> 2026 -> 2027:
        // U must reset to its 2027 stay's 80,000 declaration so S still keeps 30,000.
        let mut tg_disc = tg.clone();
        let d25 = GroupDisclosure {
            result: tg_disc.filed[1].result.clone(),
            balances: tg_disc.filed[1].balances.clone(),
            lines: tg_disc.filed[1].lines.clone(),
            prior_filings: tg_disc.filed[1].prior_filings.clone(),
            ..Default::default()
        };
        tg_disc.filed[1].disclosures.push(d25);
        assert_eq!(
            tg_disc.effective_pre_grouping(s, &companies, date!(2025 - 01 - 01), date!(2027 - 12 - 31)),
            Some(d("30000")),
            "walk_exit_pure must reset re-admitted U's balance at 2027-01-01"
        );
    }

    /// Legacy unversioned `ExitSnapshot` entries created before the shared-ceiling cap fix must be recomputed on read
    /// on the Parent's full record when no unfiled gap blocks pure calculation, and upgraded on `kept_by` projection.
    #[test]
    fn legacy_unversioned_exit_snapshot_is_recomputed_on_read_and_upgraded_on_backfill() {
        let (p, s, t) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        // 2024 disclosed: S's 100k restored. 2025: S 100k, T 100k (75% = 150k) -> S absorbs 100k, T capped at 50k -> T leaves 50k.
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            filed_on: "2025-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (s, d("0")), (t, d("100000"))]),
            lines: vec![
                mk_line(p, "100000", "0", "0"),
                mk_line(s, "100000", "100000", "100000"),
                mk_line(t, "0", "100000", "0"),
            ],
            disclosures: vec![GroupDisclosure {
                result: corporate_tax::Result {
                    taxable_person: true,
                    income_before_losses: d("100000"),
                    pre_grouping_used: d("0"),
                    ..Default::default()
                },
                balances: BTreeMap::from([(p, d("0")), (s, d("100000")), (t, d("100000"))]),
                lines: vec![
                    mk_line(p, "100000", "0", "0"),
                    mk_line(s, "0", "100000", "0"),
                    mk_line(t, "0", "100000", "0"),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let f25 = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            filed_on: "2026-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (s, d("0")), (t, d("0"))]),
            lines: vec![
                mk_line(p, "0", "0", "0"),
                mk_line(s, "100000", "0", "0"),
                mk_line(t, "100000", "100000", "100000"),
            ],
            ..Default::default()
        };
        // Legacy unversioned snapshot (no version field -> deserializes as version 0) with T wrongly stored as 0.
        let legacy_snap: ExitSnapshot = serde_json::from_value(serde_json::json!({
            "pre_grouping": { p.to_string(): "0", s.to_string(): "0", t.to_string(): "0" }
        }))
        .unwrap();
        let companies = vec![p, s, t];
        let tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            effective_to: Some("2025-12-31".into()),
            ownership: BTreeMap::from([(s, d("100")), (t, d("100"))]),
            pre_grouping_losses: BTreeMap::from([(s, d("100000")), (t, d("100000"))]),
            filed: vec![f24, f25],
            exit_snapshots: BTreeMap::from([("2025-01-01".into(), legacy_snap)]),
            ..Default::default()
        };
        assert_eq!(
            tg.effective_pre_grouping(t, &companies, date!(2024 - 01 - 01), date!(2025 - 12 - 31)),
            Some(d("50000")),
            "Parent read must recompute over legacy unversioned snapshot and return 50,000 for T"
        );
        let g = consolidation::GroupData {
            name: "Legacy Snap".into(),
            companies: companies.clone(),
            year_end_month: 12,
            tax_group: Some(tg),
        };
        let sub_proj = kept_by(&g, t);
        let sub_view = Membership { company: t, companies: sub_proj.companies, tg: sub_proj.tax_group.unwrap() };
        assert_eq!(
            sub_view.carry_out(date!(2025 - 12 - 31)).0,
            [LossBlock { origin_end: date!(2023 - 12 - 31), amount: d("50000") }],
            "kept_by projection must upgrade legacy snapshot to 50,000 for T"
        );
    }

    /// Pure backfill across an unfiled gap must reconcile a member whose stay started inside that gap against its
    /// stay declaration rather than against the previous filing's absent (0) balance.
    #[test]
    fn pure_backfill_reconciles_member_joining_in_unfiled_gap_against_declaration() {
        let (p, s) = (Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        // A (2024) filed without S and disclosed; S joins in unfiled B (2025) with 100k, B consumes all 100k;
        // C (2026) filed with S opening at 0 and earning 0.
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            filed_on: "2025-06-30".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0"))]),
            lines: vec![mk_line(p, "0", "0", "0")],
            disclosures: vec![GroupDisclosure {
                result: corporate_tax::Result { taxable_person: true, ..Default::default() },
                balances: BTreeMap::from([(p, d("0"))]),
                lines: vec![mk_line(p, "10000", "0", "0")],
                ..Default::default()
            }],
            ..Default::default()
        };
        let f26 = GroupFiling {
            start: "2026-01-01".into(),
            end: "2026-12-31".into(),
            filed_on: "2027-06-30".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0")), (s, d("0"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(s, "0", "0", "0")],
            ..Default::default()
        };
        let mut tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            ownership: BTreeMap::from([(s, d("100"))]),
            joined_on: BTreeMap::from([(s, "2025-01-01".into())]),
            pre_grouping_losses: BTreeMap::from([(s, d("100000"))]),
            filed: vec![f24, f26],
            ..Default::default()
        };
        tg.backfill_exit_snapshots_pure(&[p, s]);
        let snap = tg.exit_snapshots.get("2026-01-01").expect("2026 snapshot");
        assert_eq!(
            snap.pre_grouping.get(&s).copied(),
            Some(d("0")),
            "S joining in unfiled 2025 and opening 2026 at 0 must not resurrect 100,000: {snap:?}"
        );
        assert!(
            snap.member_losses_changed.get(&s).is_none_or(Vec::is_empty),
            "S must not be falsely flagged as changed: {snap:?}"
        );
    }

    /// `ordered_member_ids` must score candidate coverage by matching stay identities rather than bare UUIDs so a
    /// closer filing from an earlier stay never overrides a later-stay filing or partial stay order.
    #[test]
    fn ordered_member_ids_prefers_same_stay_filing_over_closer_earlier_stay_filing() {
        let (p, s, t, u) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mk_filing = |start: &str, end: &str, order: &[Uuid]| GroupFiling {
            start: start.into(),
            end: end.into(),
            lines: order.iter().map(|&company| MemberOut { company, ..Default::default() }).collect(),
            ..Default::default()
        };
        // Jun–Dec 2023 filed as [P, S, T, U]; S left and rejoined Jan 2024 as [P, T, U, S];
        // 2024 open; 2025 filed as [P, T, U, S]; S departed without stay_orders, T departed recording [P, T, U].
        let tg = TaxGroup {
            parent: p,
            effective_from: "2023-06-01".into(),
            ownership: BTreeMap::from([(u, d("100"))]),
            stays: BTreeMap::from([
                (s, vec![("2023-06-01".into(), "2023-12-31".into()), ("2024-01-01".into(), "2025-12-31".into())]),
                (t, vec![("2023-06-01".into(), "2025-12-31".into())]),
            ]),
            stay_orders: BTreeMap::from([(t, BTreeMap::from([("2023-06-01".into(), vec![p, t, u])]))]),
            member_order: vec![p, s, t, u],
            filed: vec![
                mk_filing("2023-06-01", "2023-12-31", &[p, s, t, u]),
                mk_filing("2025-01-01", "2025-12-31", &[p, t, u, s]),
            ],
            ..Default::default()
        };
        let ordered = tg.ordered_member_ids(&[p, u], &[p, s, t, u], date!(2024 - 01 - 01), date!(2024 - 12 - 31));
        assert_eq!(ordered, vec![p, t, u, s], "2025 same-stay filing must beat closer 2023 earlier-stay filing");

        // Even without the 2025 filing, T's stay_orders [P, T, U] (tier 3, 3 matching stays) must beat 2023 (tier 2, 3 matching stays).
        let mut tg_no_25 = tg.clone();
        tg_no_25.filed.pop();
        let ordered_no_25 =
            tg_no_25.ordered_member_ids(&[p, u], &[p, s, t, u], date!(2024 - 01 - 01), date!(2024 - 12 - 31));
        assert_eq!(ordered_no_25, vec![p, t, u, s], "same-stay stay_orders must keep T ahead of re-admitted S");
    }

    #[test]
    fn effective_pre_grouping_preserves_version0_snapshot_across_pre_stay_unfiled_gap() {
        let (p, u, s) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        let f23 = GroupFiling {
            start: "2023-01-01".into(),
            end: "2023-12-31".into(),
            filed_on: "2024-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (u, d("0"))]),
            lines: vec![mk_line(p, "100000", "0", "0"), mk_line(u, "100000", "100000", "100000")],
            disclosures: vec![GroupDisclosure {
                result: corporate_tax::Result {
                    taxable_person: true,
                    income_before_losses: d("100000"),
                    pre_grouping_used: d("0"),
                    ..Default::default()
                },
                balances: BTreeMap::from([(p, d("0")), (u, d("100000"))]),
                lines: vec![mk_line(p, "100000", "0", "0"), mk_line(u, "0", "100000", "0")],
                ..Default::default()
            }],
            ..Default::default()
        };
        let f25 = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            filed_on: "2026-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (u, d("0")), (s, d("0"))]),
            lines: vec![
                mk_line(p, "0", "0", "0"),
                mk_line(u, "100000", "0", "0"),
                mk_line(s, "100000", "100000", "100000"),
            ],
            ..Default::default()
        };
        let snap25 = ExitSnapshot {
            version: 0,
            pre_grouping: BTreeMap::from([(p, d("0")), (u, d("0")), (s, d("0"))]),
            ..Default::default()
        };
        let tg = TaxGroup {
            parent: p,
            effective_from: "2023-01-01".into(),
            effective_to: Some("2025-12-31".into()),
            ownership: BTreeMap::from([(u, d("100")), (s, d("100"))]),
            joined_on: BTreeMap::from([(s, "2025-01-01".into())]),
            pre_grouping_losses: BTreeMap::from([(u, d("100000")), (s, d("100000"))]),
            filed: vec![f23, f25],
            exit_snapshots: BTreeMap::from([("2025-01-01".into(), snap25)]),
            ..Default::default()
        };
        let (bal, _) = tg
            .effective_pre_grouping_checked(s, &[p, u, s], date!(2025 - 01 - 01), date!(2025 - 12 - 31))
            .expect("effective pre-grouping");
        assert_eq!(bal, d("0"), "book-derived version-0 snapshot across pre-stay gap must keep S at 0, not 50,000");
    }

    #[test]
    fn walk_exit_pure_propagates_pre_stay_divergence_even_when_stay_filing_incorporates_disclosure() {
        let (p, u, s) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        let f23 = GroupFiling {
            start: "2023-01-01".into(),
            end: "2023-12-31".into(),
            filed_on: "2024-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (u, d("0"))]),
            lines: vec![mk_line(p, "100000", "0", "0"), mk_line(u, "100000", "100000", "100000")],
            prior_filings: Some(BTreeMap::new()),
            disclosures: vec![GroupDisclosure {
                submitted_on: "2025-07-01".into(),
                result: corporate_tax::Result {
                    taxable_person: true,
                    income_before_losses: d("100000"),
                    pre_grouping_used: d("0"),
                    ..Default::default()
                },
                balances: BTreeMap::from([(p, d("0")), (u, d("100000"))]),
                lines: vec![mk_line(p, "100000", "0", "0"), mk_line(u, "0", "100000", "0")],
                prior_filings: Some(BTreeMap::new()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let fp23 = filing_fingerprint(&f23);
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            filed_on: "2025-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("0"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (u, d("0"))]),
            lines: vec![mk_line(p, "100000", "0", "0"), mk_line(u, "100000", "0", "0")],
            prior_filings: Some(BTreeMap::from([("2023-01-01".into(), fp23.clone())])),
            ..Default::default()
        };
        let fp24 = filing_fingerprint(&f24);
        // 2025 filed after d2023: ordinary replay kept f24's 0 usage, so f25 used 100k for U and 50k for S.
        let f25 = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            filed_on: "2026-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                losses_used: d("150000"),
                pre_grouping_used: d("150000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (u, d("0")), (s, d("50000"))]),
            lines: vec![
                mk_line(p, "0", "0", "0"),
                mk_line(u, "100000", "100000", "100000"),
                mk_line(s, "100000", "100000", "50000"),
            ],
            prior_disclosures: BTreeMap::from([("2023-01-01".into(), 1)]),
            prior_filings: Some(BTreeMap::from([("2023-01-01".into(), fp23), ("2024-01-01".into(), fp24)])),
            ..Default::default()
        };
        let tg = TaxGroup {
            parent: p,
            effective_from: "2023-01-01".into(),
            effective_to: Some("2025-12-31".into()),
            ownership: BTreeMap::from([(u, d("100")), (s, d("100"))]),
            joined_on: BTreeMap::from([(s, "2025-01-01".into())]),
            pre_grouping_losses: BTreeMap::from([(u, d("100000")), (s, d("100000"))]),
            filed: vec![f23, f24, f25],
            ..Default::default()
        };
        let (bal, _) = tg
            .effective_pre_grouping_checked(s, &[p, u, s], date!(2025 - 01 - 01), date!(2025 - 12 - 31))
            .expect("effective pre-grouping");
        assert_eq!(bal, d("0"), "mandatory absorption of U in 2024 must free room for S in 2025 leaving 0");
    }

    #[test]
    fn leading_unfiled_predecessor_preserves_book_derived_version0_snapshot() {
        let p = Uuid::now_v7();
        let f25 = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            filed_on: "2026-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                losses_after: vec![LossBlock { origin_end: date!(2024 - 12 - 31), amount: d("100000") }],
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0"))]),
            lines: vec![MemberOut { company: p, ..Default::default() }],
            prior_filings: Some(BTreeMap::from([("2024-01-01".into(), "unfiled-a-fp".into())])),
            ..Default::default()
        };
        let snap25 = ExitSnapshot {
            version: 0,
            pre_grouping: BTreeMap::from([(p, d("0"))]),
            group_losses: vec![],
            ..Default::default()
        };
        let tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            effective_to: Some("2025-12-31".into()),
            filed: vec![f25],
            exit_snapshots: BTreeMap::from([("2025-01-01".into(), snap25)]),
            ..Default::default()
        };
        assert!(tg.has_unfiled_gap_in_walk(), "missing predecessor key 2024-01-01 must count as unfiled gap");
        assert!(
            tg.has_unfiled_gap_in_stay(date!(2024 - 01 - 01), date!(2025 - 12 - 31)),
            "stay gap check must detect missing leading predecessor"
        );
        let (pool, _, _, _, _) =
            tg.effective_group_carry_checked(&[p], date!(2024 - 01 - 01), date!(2025 - 12 - 31)).expect("group carry");
        assert!(pool.is_empty(), "book-derived 0 pool snapshot must not be replaced by stale B's 100k: {pool:?}");
    }

    #[test]
    fn kept_by_subsidiary_copy_preserves_losses_with_reversed_filed_on_dates() {
        let (p, s) = (Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            filed_on: "2026-07-01".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0")), (s, d("100000"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(s, "0", "100000", "0")],
            prior_filings: Some(BTreeMap::new()),
            ..Default::default()
        };
        let fp24 = filing_fingerprint(&f24);
        let f25 = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            filed_on: "2026-06-01".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("100000"),
                pre_grouping_used: d("75000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (s, d("25000"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(s, "100000", "100000", "75000")],
            prior_filings: Some(BTreeMap::from([("2024-01-01".into(), fp24)])),
            ..Default::default()
        };
        let tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            effective_to: Some("2025-12-31".into()),
            ownership: BTreeMap::from([(s, d("100"))]),
            pre_grouping_losses: BTreeMap::from([(s, d("100000"))]),
            filed: vec![f24, f25],
            ..Default::default()
        };
        let g = consolidation::GroupData {
            name: "Reversed Dates".into(),
            companies: vec![p, s],
            year_end_month: 12,
            tax_group: Some(tg),
        };
        let sub_proj = kept_by(&g, s);
        let sub_view = Membership { company: s, companies: sub_proj.companies, tg: sub_proj.tax_group.unwrap() };
        assert_eq!(
            sub_view.carry_out(date!(2025 - 12 - 31)).0,
            [LossBlock { origin_end: date!(2023 - 12 - 31), amount: d("25000") }],
            "reversed filed_on dates on a clean Subsidiary copy must preserve 25,000 losses"
        );
    }

    #[test]
    fn legacy_version0_snapshot_across_gap_reconstructs_subsequent_periods_and_flags_unresolved_base() {
        let (p, x, t) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        // A (2023, disclosed restoring X 100k) -> open B (2024) -> filed C (2025, 0 income, snap v0 X=100k, T=100k)
        // -> filed D (2026, X 100k, T 100k, 75%=150k; snap v0 wrongly stored T=0 with empty member_losses_changed).
        let f23 = GroupFiling {
            start: "2023-01-01".into(),
            end: "2023-12-31".into(),
            filed_on: "2024-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (x, d("0")), (t, d("100000"))]),
            lines: vec![
                mk_line(p, "100000", "0", "0"),
                mk_line(x, "100000", "100000", "100000"),
                mk_line(t, "0", "100000", "0"),
            ],
            disclosures: vec![GroupDisclosure {
                result: corporate_tax::Result {
                    taxable_person: true,
                    income_before_losses: d("100000"),
                    pre_grouping_used: d("0"),
                    ..Default::default()
                },
                balances: BTreeMap::from([(p, d("0")), (x, d("100000")), (t, d("100000"))]),
                lines: vec![
                    mk_line(p, "100000", "0", "0"),
                    mk_line(x, "0", "100000", "0"),
                    mk_line(t, "0", "100000", "0"),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let f25 = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            filed_on: "2026-06-30".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0")), (x, d("0")), (t, d("100000"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(x, "0", "0", "0"), mk_line(t, "0", "100000", "0")],
            ..Default::default()
        };
        let f26 = GroupFiling {
            start: "2026-01-01".into(),
            end: "2026-12-31".into(),
            filed_on: "2027-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (x, d("0")), (t, d("0"))]),
            lines: vec![
                mk_line(p, "0", "0", "0"),
                mk_line(x, "100000", "0", "0"),
                mk_line(t, "100000", "100000", "100000"),
            ],
            ..Default::default()
        };
        let snap25 = ExitSnapshot {
            version: 0,
            pre_grouping: BTreeMap::from([(p, d("0")), (x, d("100000")), (t, d("100000"))]),
            ..Default::default()
        };
        let snap26_defective = ExitSnapshot {
            version: 0,
            pre_grouping: BTreeMap::from([(p, d("0")), (x, d("0")), (t, d("0"))]),
            ..Default::default()
        };
        // Part A: contiguous filed D after gap-boundary snapshot C must reconstruct D with corrected 75% ceiling -> T = 50,000.
        let tg_with_d = TaxGroup {
            parent: p,
            effective_from: "2023-01-01".into(),
            effective_to: Some("2026-12-31".into()),
            ownership: BTreeMap::from([(x, d("100")), (t, d("100"))]),
            pre_grouping_losses: BTreeMap::from([(x, d("100000")), (t, d("100000"))]),
            filed: vec![f23.clone(), f25.clone(), f26],
            exit_snapshots: BTreeMap::from([
                ("2025-01-01".into(), snap25.clone()),
                ("2026-01-01".into(), snap26_defective.clone()),
            ]),
            ..Default::default()
        };
        let (bal_d, ch_d) = tg_with_d
            .effective_pre_grouping_checked(t, &[p, x, t], date!(2023 - 01 - 01), date!(2026 - 12 - 31))
            .expect("T carry after D");
        assert_eq!(bal_d, d("50000"), "reconstructing D after gap snapshot C must give T 50,000");
        assert!(ch_d.contains(&"2025-01-01".to_string()), "unverified v0 base C must be flagged in changed: {ch_d:?}");

        // Part B: when defective v0 snapshot is immediately after the inaccessible gap (or on stripped Subsidiary copy),
        // it must surface the unresolved period in `changed` instead of silently certifying empty `changed`.
        let tg_at_c = TaxGroup {
            parent: p,
            effective_from: "2023-01-01".into(),
            effective_to: Some("2025-12-31".into()),
            ownership: BTreeMap::from([(x, d("100")), (t, d("100"))]),
            pre_grouping_losses: BTreeMap::from([(x, d("100000")), (t, d("100000"))]),
            filed: vec![f23, f25],
            exit_snapshots: BTreeMap::from([("2025-01-01".into(), snap26_defective)]),
            ..Default::default()
        };
        let (_, ch_parent) = tg_at_c
            .effective_pre_grouping_checked(t, &[p, x, t], date!(2023 - 01 - 01), date!(2025 - 12 - 31))
            .expect("Parent T carry at C");
        assert!(
            ch_parent.contains(&"2025-01-01".to_string()),
            "Parent relying on v0 snapshot across gap must flag 2025-01-01: {ch_parent:?}"
        );
        let g_at_c = consolidation::GroupData {
            name: "Legacy V0 Sub".into(),
            companies: vec![p, x, t],
            year_end_month: 12,
            tax_group: Some(tg_at_c),
        };
        let sub_proj = kept_by(&g_at_c, t);
        let sub_view = Membership { company: t, companies: sub_proj.companies, tg: sub_proj.tax_group.unwrap() };
        let (_, _, _, ch_sub, _) = sub_view.carry_out_checked(date!(2025 - 12 - 31));
        assert!(
            ch_sub.contains(&"2025-01-01".to_string()),
            "stripped Subsidiary relying on v0 snapshot must flag 2025-01-01: {ch_sub:?}"
        );
    }

    #[test]
    fn step_replay_filed_flags_per_member_mandatory_reallocation_when_aggregate_unchanged() {
        let (p, x, t) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        // B: P -50k, X +100k (used 0), T +150k (used 150k); group income 200k, 75% = 150k.
        let f_b = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                losses_used: d("150000"),
                pre_grouping_used: d("150000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (x, d("0")), (t, d("0"))]),
            lines: vec![
                mk_line(p, "-50000", "0", "0"),
                mk_line(x, "100000", "0", "0"),
                mk_line(t, "150000", "150000", "150000"),
            ],
            ..Default::default()
        };
        let tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            ownership: BTreeMap::from([(x, d("100")), (t, d("100"))]),
            ..Default::default()
        };
        let mut c = Carry {
            pool: Vec::new(),
            interest: Vec::new(),
            rd: corporate_tax::RdCarry::default(),
            balances: BTreeMap::from([(p, d("0")), (x, d("100000")), (t, d("150000"))]),
            prior: Vec::new(),
            sbr_prior_above_limit: false,
            corrected: true,
            changed: Vec::new(),
        };
        let period = Period { start: date!(2025 - 01 - 01), end: date!(2025 - 12 - 31), due: date!(2026 - 09 - 30) };
        step_replay_filed(&mut c, &f_b, period, &[p, x, t], &[p, x, t], &tg);
        assert!(
            c.changed.contains(&"2025-01-01".to_string()),
            "X restored 100k ahead of T must flag B in losses_changed even though aggregate usage is 150k: {:?}",
            c.changed
        );
        assert_eq!(
            c.balances.get(&x).copied(),
            Some(d("100000")),
            "ordinary replay must keep B's recorded usage for X"
        );
        assert_eq!(c.balances.get(&t).copied(), Some(d("0")), "ordinary replay must keep B's recorded usage for T");
    }

    #[test]
    fn walk_exit_gap_uses_latest_disclosure_opening_lines_matching_provenance() {
        let (p, s) = (Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        // A (2024) disclosed; S joins in open B (2025) with 100k declared; C (2026) originally filed with S opening at
        // 100k, then disclosed after B's books consumed all 100k so C's disclosure records S opening at 0.
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            filed_on: "2025-06-30".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0"))]),
            lines: vec![mk_line(p, "0", "0", "0")],
            disclosures: vec![GroupDisclosure {
                result: corporate_tax::Result { taxable_person: true, ..Default::default() },
                balances: BTreeMap::from([(p, d("0"))]),
                lines: vec![mk_line(p, "10000", "0", "0")],
                ..Default::default()
            }],
            ..Default::default()
        };
        let f26 = GroupFiling {
            start: "2026-01-01".into(),
            end: "2026-12-31".into(),
            filed_on: "2027-06-30".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0")), (s, d("100000"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(s, "0", "100000", "0")],
            disclosures: vec![GroupDisclosure {
                result: corporate_tax::Result { taxable_person: true, ..Default::default() },
                balances: BTreeMap::from([(p, d("0")), (s, d("0"))]),
                lines: vec![mk_line(p, "0", "0", "0"), mk_line(s, "0", "0", "0")],
                prior_disclosures: BTreeMap::from([("2024-01-01".into(), 1)]),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut tg = TaxGroup {
            parent: p,
            effective_from: "2024-01-01".into(),
            ownership: BTreeMap::from([(s, d("100"))]),
            joined_on: BTreeMap::from([(s, "2025-01-01".into())]),
            pre_grouping_losses: BTreeMap::from([(s, d("100000"))]),
            filed: vec![f24, f26],
            ..Default::default()
        };
        tg.backfill_exit_snapshots_pure(&[p, s]);
        let snap = tg.exit_snapshots.get("2026-01-01").expect("2026 snapshot");
        assert_eq!(
            snap.pre_grouping.get(&s).copied(),
            Some(d("0")),
            "disclosed opening balance 0 for S must survive pure gap backfill: {snap:?}"
        );
    }

    #[test]
    fn kept_by_repairs_earlier_contiguous_prefix_and_middle_segment_before_later_gap() {
        let (p, s, x, t) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let mk_line = |company: Uuid, inc: &str, avail: &str, used: &str| MemberOut {
            company,
            standalone_income: d(inc),
            attributable_income: Some(d(inc)),
            pre_grouping_continuity: Some(true),
            pre_grouping_available: d(avail),
            pre_grouping_used: d(used),
            ..Default::default()
        };
        // Part A: Initial gap-free prefix A(2023) -> B(2024, v0 T=0) before later gap C(2025 open) -> D(2026 v0).
        let f23 = GroupFiling {
            start: "2023-01-01".into(),
            end: "2023-12-31".into(),
            filed_on: "2024-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0")), (t, d("100000"))]),
            lines: vec![
                mk_line(p, "100000", "0", "0"),
                mk_line(s, "0", "0", "0"),
                mk_line(x, "100000", "100000", "100000"),
                mk_line(t, "0", "100000", "0"),
            ],
            disclosures: vec![GroupDisclosure {
                result: corporate_tax::Result {
                    taxable_person: true,
                    income_before_losses: d("100000"),
                    pre_grouping_used: d("0"),
                    ..Default::default()
                },
                balances: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("100000")), (t, d("100000"))]),
                lines: vec![
                    mk_line(p, "100000", "0", "0"),
                    mk_line(s, "0", "0", "0"),
                    mk_line(x, "0", "100000", "0"),
                    mk_line(t, "0", "100000", "0"),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let f24 = GroupFiling {
            start: "2024-01-01".into(),
            end: "2024-12-31".into(),
            filed_on: "2025-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0")), (t, d("0"))]),
            lines: vec![
                mk_line(p, "0", "0", "0"),
                mk_line(s, "0", "0", "0"),
                mk_line(x, "100000", "0", "0"),
                mk_line(t, "100000", "100000", "100000"),
            ],
            ..Default::default()
        };
        let f26 = GroupFiling {
            start: "2026-01-01".into(),
            end: "2026-12-31".into(),
            filed_on: "2027-06-30".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(s, "0", "0", "0"), mk_line(x, "0", "0", "0")],
            ..Default::default()
        };
        let snap23 = ExitSnapshot {
            version: 0,
            pre_grouping: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("100000")), (t, d("100000"))]),
            ..Default::default()
        };
        let snap24_defective = ExitSnapshot {
            version: 0,
            pre_grouping: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0")), (t, d("0"))]),
            ..Default::default()
        };
        let snap26_defective = ExitSnapshot {
            version: 0,
            pre_grouping: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0"))]),
            ..Default::default()
        };
        let tg = TaxGroup {
            parent: p,
            effective_from: "2023-01-01".into(),
            ownership: BTreeMap::from([(s, d("100")), (x, d("100"))]),
            stays: BTreeMap::from([(t, vec![("2023-01-01".into(), "2024-12-31".into())])]),
            stay_pre_grouping: BTreeMap::from([(t, BTreeMap::from([("2023-01-01".into(), d("100000"))]))]),
            pre_grouping_losses: BTreeMap::from([(x, d("100000"))]),
            member_order: vec![p, s, x, t],
            filed: vec![f23.clone(), f24, f26],
            exit_snapshots: BTreeMap::from([
                ("2023-01-01".into(), snap23.clone()),
                ("2024-01-01".into(), snap24_defective),
                ("2026-01-01".into(), snap26_defective),
            ]),
            ..Default::default()
        };
        let g = consolidation::GroupData {
            name: "Early Prefix".into(),
            companies: vec![p, s, x],
            year_end_month: 12,
            tax_group: Some(tg),
        };
        let sub_proj = kept_by(&g, t);
        let sub_view = Membership { company: t, companies: sub_proj.companies, tg: sub_proj.tax_group.unwrap() };
        let (losses, _, _, _, _) = sub_view.carry_out_checked(date!(2024 - 12 - 31));
        assert_eq!(
            losses,
            [LossBlock { origin_end: date!(2022 - 12 - 31), amount: d("50000") }],
            "kept_by must repair T's 2024 snapshot in initial gap-free prefix to 50,000 despite later 2025 gap"
        );

        // Part B: Intermediate contiguous segment C(2025, v0) -> D(2026, v0 T=0) between gap1(2024) and gap2(2027) -> F(2028, v0).
        let f25_mid = GroupFiling {
            start: "2025-01-01".into(),
            end: "2025-12-31".into(),
            filed_on: "2026-06-30".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0")), (t, d("100000"))]),
            lines: vec![
                mk_line(p, "0", "0", "0"),
                mk_line(s, "0", "0", "0"),
                mk_line(x, "0", "0", "0"),
                mk_line(t, "0", "100000", "0"),
            ],
            ..Default::default()
        };
        let f26_mid = GroupFiling {
            start: "2026-01-01".into(),
            end: "2026-12-31".into(),
            filed_on: "2027-06-30".into(),
            result: corporate_tax::Result {
                taxable_person: true,
                income_before_losses: d("200000"),
                pre_grouping_used: d("100000"),
                ..Default::default()
            },
            balances: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0")), (t, d("0"))]),
            lines: vec![
                mk_line(p, "0", "0", "0"),
                mk_line(s, "0", "0", "0"),
                mk_line(x, "100000", "0", "0"),
                mk_line(t, "100000", "100000", "100000"),
            ],
            ..Default::default()
        };
        let f28_mid = GroupFiling {
            start: "2028-01-01".into(),
            end: "2028-12-31".into(),
            filed_on: "2029-06-30".into(),
            result: corporate_tax::Result { taxable_person: true, ..Default::default() },
            balances: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0"))]),
            lines: vec![mk_line(p, "0", "0", "0"), mk_line(s, "0", "0", "0"), mk_line(x, "0", "0", "0")],
            ..Default::default()
        };
        let tg_mid = TaxGroup {
            parent: p,
            effective_from: "2023-01-01".into(),
            ownership: BTreeMap::from([(s, d("100")), (x, d("100"))]),
            stays: BTreeMap::from([(t, vec![("2023-01-01".into(), "2026-12-31".into())])]),
            stay_pre_grouping: BTreeMap::from([(t, BTreeMap::from([("2023-01-01".into(), d("100000"))]))]),
            pre_grouping_losses: BTreeMap::from([(x, d("100000"))]),
            member_order: vec![p, s, x, t],
            filed: vec![f23, f25_mid, f26_mid, f28_mid],
            exit_snapshots: BTreeMap::from([
                ("2023-01-01".into(), snap23),
                (
                    "2025-01-01".into(),
                    ExitSnapshot {
                        version: 0,
                        pre_grouping: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("100000")), (t, d("100000"))]),
                        ..Default::default()
                    },
                ),
                (
                    "2026-01-01".into(),
                    ExitSnapshot {
                        version: 0,
                        pre_grouping: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0")), (t, d("0"))]),
                        ..Default::default()
                    },
                ),
                (
                    "2028-01-01".into(),
                    ExitSnapshot {
                        version: 0,
                        pre_grouping: BTreeMap::from([(p, d("0")), (s, d("0")), (x, d("0"))]),
                        ..Default::default()
                    },
                ),
            ]),
            ..Default::default()
        };
        let g_mid = consolidation::GroupData {
            name: "Middle Segment".into(),
            companies: vec![p, s, x],
            year_end_month: 12,
            tax_group: Some(tg_mid),
        };
        let mid_proj = kept_by(&g_mid, t);
        let mid_view = Membership { company: t, companies: mid_proj.companies, tg: mid_proj.tax_group.unwrap() };
        let (mid_losses, _, _, mid_ch, _) = mid_view.carry_out_checked(date!(2026 - 12 - 31));
        assert_eq!(
            mid_losses,
            [LossBlock { origin_end: date!(2022 - 12 - 31), amount: d("50000") }],
            "kept_by must repair intermediate C-D segment between two gaps to 50,000"
        );
        assert!(mid_ch.contains(&"2025-01-01".to_string()), "unverified v0 base C must stay flagged: {mid_ch:?}");
    }

    #[test]
    fn tax_group_stay_overlap_handles_open_ended_and_adjacent_ranges() {
        let y24 = (date!(2024 - 01 - 01), Some(date!(2024 - 12 - 31)));
        let y25 = (date!(2025 - 01 - 01), Some(date!(2025 - 12 - 31)));
        let y25_open = (date!(2025 - 01 - 01), None);
        let y26_open = (date!(2026 - 01 - 01), None);
        assert!(!stays_overlap(y24, y25), "adjacent closed stays do not overlap");
        assert!(!stays_overlap(y25, y26_open), "closed stay followed immediately by open stay does not overlap");
        assert!(!stays_overlap(y26_open, y25), "open stay starting after closed stay does not overlap");
        assert!(stays_overlap(y25_open, y26_open), "two open-ended stays always overlap");
        assert!(stays_overlap(y25, y25_open), "closed stay overlaps open stay starting on same date");
        assert!(
            stays_overlap((date!(2025 - 01 - 01), Some(date!(2025 - 12 - 31))), (date!(2025 - 12 - 31), None)),
            "single shared boundary day overlaps"
        );
    }
}
