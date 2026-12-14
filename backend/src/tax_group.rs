//! Corporate Tax of a Tax Group: a Parent and its Subsidiaries owned 95% or more file one return
//! (CT Law Art. 40-42; Ministerial Decision 301/2024 for Tax Periods from 1 January 2025, before
//! that MD 125/2023; FTA guide CTGTGR1). Rules: docs/CORPORATE-TAX.md, "Tax Groups".
//!
//! A Tax Group is defined on one of the user's consolidation groups (docs/CONSOLIDATION.md) and
//! sealed with it. Defining it and computing its tax need the Owner role in every member: the
//! computation reads each member's books with this user's own membership key.
//!
//! The group's taxable income adds up the members' figures and removes the income and costs of
//! their intercompany documents (the consolidation eliminations, Art. 42(1)); the AED 375,000 band
//! applies once (CD 116/2022 Art. 2(1)); losses are pooled at group level, and members'
//! pre-grouping losses go first, each only against its own income (Art. 42(3); MD 301/2024 Art. 7).
use std::collections::{BTreeMap, HashMap};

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
use crate::corporate_tax::{self, AddBacks, BasisFigures, LossBlock, PriorPeriod};
use crate::error::{AppError, AppResult};
use crate::filings::{self, Period, ct_period};
use crate::ledger::{Basis, Books, Posting};
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, io};

pub const OWNERSHIP_MIN: i64 = 95;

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
    /// Member → its unused Tax Losses from before it joined, as declared (Art. 42(3)).
    pub pre_grouping_losses: BTreeMap<Uuid, Decimal>,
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
    tg.ownership.retain(|id, _| companies.contains(id) && *id != tg.parent);
    tg.pre_grouping_losses.retain(|id, l| companies.contains(id) && !l.is_zero());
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
    if !from.is_some_and(|d| ct_period(&s, d).start == d) {
        e.add("tax_group.effective_from", "not_period_start");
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
    pub figures: BasisFigures,
    pub eliminated_income: Decimal,
    pub eliminated_costs: Decimal,
    /// Add-backs from the tags of those intercompany costs, unrounded ([`AddBacks::unrounded`]): they go
    /// with the costs.
    pub eliminated_add_backs: Decimal,
    pub foreign_tax_credit: Decimal,
    /// Pre-grouping losses still unused at the start of the period.
    pub pre_grouping: Decimal,
    pub mne_member: bool,
    /// A Bank or Insurance Provider: its interest stays out of the group's net interest (MD 126/2023 Art. 12(5)).
    pub interest_excluded: bool,
}

/// One member's line of the group computation.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct MemberOut {
    pub revenue: Decimal,
    pub accounting_income: Decimal,
    /// Add-backs the group keeps (those of intercompany costs go with the costs).
    pub add_backs: Decimal,
    pub exempt_income: Decimal,
    pub other_deductions: Decimal,
    /// Taxable income before losses on its own; also the income its pre-grouping losses may use.
    pub standalone_income: Decimal,
    pub eliminated_income: Decimal,
    pub eliminated_costs: Decimal,
    /// What it adds to the group's taxable income before losses.
    pub contribution: Decimal,
    pub pre_grouping_available: Decimal,
    pub pre_grouping_used: Decimal,
}

/// The group's Corporate Tax for one period from its members' figures. `losses` is the group pool;
/// `prior` the group's earlier periods (for the relief test). The relief itself is not applied here:
/// the result says when it is available.
pub fn compute(
    start: Date,
    end: Date,
    first_period: bool,
    members: &[MemberIn],
    losses: Vec<LossBlock>,
    prior: Vec<PriorPeriod>,
    loss_continuity: bool,
) -> (corporate_tax::Result, Vec<MemberOut>) {
    let mut lines: Vec<MemberOut> = members
        .iter()
        .map(|m| {
            let f = &m.figures;
            let (exempt, deductions) =
                (round2(f.exempt_income.max(Decimal::ZERO)), round2(f.other_deductions.max(Decimal::ZERO)));
            let standalone = round2(f.accounting_income) + f.add_backs.total() - exempt - deductions;
            // Rounded once on what the group keeps: two rounded totals can differ by a cent from it.
            let kept = round2(f.add_backs.unrounded() - m.eliminated_add_backs);
            MemberOut {
                revenue: round2(f.revenue),
                accounting_income: round2(f.accounting_income),
                add_backs: kept,
                exempt_income: exempt,
                other_deductions: deductions,
                standalone_income: standalone,
                eliminated_income: round2(m.eliminated_income),
                eliminated_costs: round2(m.eliminated_costs),
                contribution: standalone - f.add_backs.total() + kept - round2(m.eliminated_income)
                    + round2(m.eliminated_costs),
                pre_grouping_available: round2(m.pre_grouping),
                pre_grouping_used: round2(Decimal::ZERO),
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
        // Interest between members nets out: one's expense is the other's income.
        interest_expense: members.iter().filter(|m| !m.interest_excluded).map(|m| m.figures.interest_expense).sum(),
        interest_income: members.iter().filter(|m| !m.interest_excluded).map(|m| m.figures.interest_income).sum(),
        net_interest: members.iter().filter(|m| !m.interest_excluded).map(|m| m.figures.net_interest).sum(),
    };
    // Each member's pre-grouping losses reach at most its own income (MD 301/2024 Art. 7(1)(a)).
    let usable: Vec<Decimal> =
        lines.iter().map(|l| l.pre_grouping_available.min(l.standalone_income.max(Decimal::ZERO))).collect();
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
        accrual: figures,
        cash: None,
        sbr_elected: false,
        prior_periods: prior,
        losses,
        loss_continuity,
        foreign_tax_credit: members.iter().map(|m| m.foreign_tax_credit).sum(),
        interest_excluded: false,
        pre_grouping: usable.iter().sum(),
        exempt_from: None,
        exemption_pending: false,
    };
    let mut r = corporate_tax::compute(&input);
    if !loss_continuity {
        // Pre-grouping losses meet the same test (Art. 42(5)): when it fails they are gone for good.
        let lost = lines.iter().map(|l| l.pre_grouping_available).sum::<Decimal>();
        if lost > Decimal::ZERO && r.losses_forfeited.is_zero() {
            r.warnings.push("losses_forfeited_continuity".into());
        }
        r.losses_forfeited += lost;
    }
    // The 75% cap (Art. 37(2)) is shared: members use it in their order.
    let mut left = r.pre_grouping_used;
    for (l, u) in lines.iter_mut().zip(usable) {
        l.pre_grouping_used = u.min(left);
        left -= l.pre_grouping_used;
    }
    (r, lines)
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/groups/{id}/tax-group", put(put_tax_group).delete(delete_tax_group))
        .route("/api/groups/{id}/corporate-tax", get(report))
}

async fn put_tax_group(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<Uuid>,
    Input(mut tg): Input<TaxGroup>,
) -> AppResult<Json<Value>> {
    session_only(&auth)?;
    let mut g = load_group(&st, &auth, id).await?;
    // Without the Owner role in every member nothing is prefilled: `validate` names those members (`owner_required`).
    let loaded = if g.companies.iter().any(|id| *id != tg.parent && !tg.ownership.contains_key(id)) {
        members(&st, &auth, &g.companies).await.unwrap_or_default()
    } else {
        Vec::new()
    };
    if let Some(parent) = loaded.iter().find(|m| m.id == tg.parent) {
        let pname = parent.ctx.profile(&st.db).await?.legal_name;
        for m in &loaded {
            if m.id == tg.parent || tg.ownership.contains_key(&m.id) {
                continue;
            }
            if let Some(pct) = crate::registers::held_by_name(&st, &m.ctx, &pname).await? {
                tg.ownership.insert(m.id, pct);
            }
        }
    }
    let mut e = Errors::default();
    validate(&st, &auth, &g.companies, &mut tg, &mut e).await;
    e.finish()?;
    g.tax_group = Some(tg);
    consolidation::store(&st, &auth, id, &g).await?;
    for m in members(&st, &auth, &g.companies).await? {
        m.ctx.audit(&st.db, "tax_group.updated", json!({ "group_id": id })).await;
    }
    Ok(Json(consolidation::group_json(id, &g)))
}

async fn delete_tax_group(State(st): State<AppState>, auth: Auth, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    session_only(&auth)?;
    let mut g = load_group(&st, &auth, id).await?;
    let all = members(&st, &auth, &g.companies).await?;
    g.tax_group = None;
    consolidation::store(&st, &auth, id, &g).await?;
    for m in all {
        m.ctx.audit(&st.db, "tax_group.removed", json!({ "group_id": id })).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReportQuery {
    /// First day of the Tax Period; default the latest one that has started.
    start: Option<String>,
    /// "csv", "xlsx" or "pdf" for a download; JSON otherwise.
    format: Option<String>,
}

/// The Tax Periods of the group up to today, oldest first (at most 50).
fn periods(s: &filings::Settings, tg: &TaxGroup) -> AppResult<Vec<Period>> {
    let from = v::parse_date(&tg.effective_from).ok_or_else(|| AppError::field("effective_from", "invalid_date"))?;
    let until = tg.effective_to.as_deref().and_then(v::parse_date).unwrap_or(Date::MAX);
    let now = filings::today();
    let mut out = Vec::new();
    let mut p = ct_period(s, from);
    while p.start <= now && p.start <= until && out.len() < 50 {
        out.push(p);
        let Some(next) = p.end.next_day() else { break };
        p = ct_period(s, next);
    }
    Ok(out)
}

struct Computed {
    result: corporate_tax::Result,
    lines: Vec<MemberOut>,
    mismatches: Vec<consolidation::Mismatch>,
}

async fn report(
    State(st): State<AppState>,
    auth: Auth,
    Path(gid): Path<Uuid>,
    Query(q): Query<ReportQuery>,
) -> AppResult<Response> {
    session_only(&auth)?;
    let g = load_group(&st, &auth, gid).await?;
    let tg = g.tax_group.clone().ok_or_else(AppError::not_found)?;
    let ms = members(&st, &auth, &g.companies).await?;
    let parent = ms.iter().position(|m| m.id == tg.parent).ok_or_else(AppError::not_found)?;
    let s = ms[parent].settings.clone().ok_or_else(|| {
        AppError::conflict("tax_settings_missing", "Set up the tax calendar of the parent company first")
    })?;
    let all = periods(&s, &tg)?;
    if all.is_empty() {
        return Err(AppError::conflict("not_started", "The Tax Group's first Tax Period has not started yet"));
    }
    let idx = match q.start.as_deref() {
        Some(day) => all.iter().position(|p| Some(p.start) == v::parse_date(day)),
        None => all.len().checked_sub(1),
    }
    .ok_or_else(|| AppError::field("start", "invalid"))?;
    let facts: Vec<Facts> = ms.iter().map(Member::facts).collect();
    let failed: Vec<Value> = conditions(&facts, parent, &ownership_of(&g.companies, &tg))
        .into_iter()
        .map(|(i, code)| json!({ "company": ms[i].id, "code": code }))
        .collect();

    // Postings and intercompany documents once; each period is then computed from them.
    let mut books = Vec::with_capacity(ms.len());
    for m in &ms {
        books.push(Books::load(&st, &m.ctx).await?);
    }
    let postings: Vec<Vec<Posting>> = books.iter().map(|b| b.postings(Basis::Accrual)).collect();
    let trns: Vec<Option<String>> = ms.iter().map(|m| m.trn.clone()).collect();
    let ic: Vec<HashMap<Uuid, (usize, bool)>> =
        books.iter().enumerate().map(|(i, b)| consolidation::intercompany(b, i, &trns)).collect();
    let sides: Vec<Side> = postings.iter().zip(&ic).map(|(p, ic)| Side { postings: p, intercompany: ic }).collect();
    let kind = |code: &str| books[0].account(code).kind;

    // Replay up to 8 earlier periods for the loss pool, the pre-grouping balances and the revenue
    // history. shortcut: a group older than 8 periods loses its oldest losses here; enter them as
    // pre-grouping losses or upgrade to stored group returns when such groups appear.
    let mut pool: Vec<LossBlock> = Vec::new();
    let mut balances: Vec<Decimal> =
        ms.iter().map(|m| tg.pre_grouping_losses.get(&m.id).copied().unwrap_or_default()).collect();
    let mut prior: Vec<PriorPeriod> = Vec::new();
    let mut shown = None;
    for p in &all[idx.saturating_sub(8)..=idx] {
        let mut inputs = Vec::with_capacity(ms.len());
        let elim = consolidation::eliminated_pl(&sides, kind, p.start, p.end);
        let mut continuity = true;
        for (i, m) in ms.iter().enumerate() {
            let (adj, choices) = filings::ct_choices(&st, &m.ctx, p.start).await?;
            if i == parent {
                continuity = choices.loss_continuity.unwrap_or(true);
            }
            let (input, _) = corporate_tax::period_input(
                &books[i],
                &m.profile,
                p.start,
                p.end,
                false,
                &choices,
                &adj,
                false,
                vec![],
                vec![],
            );
            inputs.push(MemberIn {
                figures: input.accrual,
                eliminated_income: elim[i].0,
                eliminated_costs: elim[i].1,
                eliminated_add_backs: corporate_tax::add_backs(
                    &books[i].tax_summary(&postings[i], p.start, p.end, |id| ic[i].contains_key(id)),
                    &BTreeMap::new(),
                )
                .unrounded(),
                foreign_tax_credit: input.foreign_tax_credit,
                pre_grouping: balances[i],
                mne_member: m.profile.mne_member,
                interest_excluded: m.profile.bank_or_insurer,
            });
        }
        let first = s.ct_first.is_some_and(|(a, _)| a == p.start);
        let (r, lines) = compute(p.start, p.end, first, &inputs, pool.clone(), prior.clone(), continuity);
        if r.taxable_person {
            pool = r.losses_after.clone();
            for (b, l) in balances.iter_mut().zip(&lines) {
                *b = if continuity { *b - l.pre_grouping_used } else { Decimal::ZERO };
            }
            prior.push(PriorPeriod { start: p.start, end: p.end, revenue: r.revenue });
        }
        if p.start == all[idx].start {
            let (_, mismatches) = consolidation::matrix(&sides, kind, Some(p.start), p.end);
            shown = Some(Computed { result: r, lines, mismatches });
        }
    }
    let c = shown.ok_or_else(AppError::not_found)?;
    let p = all[idx];
    for m in &ms {
        m.ctx
            .audit(&st.db, "tax_group.computed", json!({ "group_id": gid, "period_start": p.start.to_string() }))
            .await;
    }
    let names: Vec<(Uuid, String)> = ms.iter().map(|m| (m.id, m.name.clone())).collect();
    if let Some(format) = q.format.as_deref() {
        let (header, rows) = table(&names, parent, &tg, &c);
        let notes = vec![
            format!("Tax Period {} to {}", p.start, p.end),
            "CT Law Art. 40-42, Ministerial Decision 301/2024. Prepared for review by your tax adviser.".into(),
        ];
        let title = format!("Tax Group Corporate Tax - {}", g.name);
        return io::table(format, &format!("tax-group-{}-{}", p.start, p.end), &title, notes, header, rows).await;
    }
    let no_trn: Vec<Uuid> = ms.iter().filter(|m| m.trn.as_deref().is_none_or(str::is_empty)).map(|m| m.id).collect();
    Ok(Json(json!({
        "group": consolidation::group_json(gid, &g),
        "period": { "start": p.start.to_string(), "end": p.end.to_string(), "due": p.due.to_string() },
        "periods": all.iter().map(|p| json!({ "start": p.start.to_string(), "end": p.end.to_string() })).collect::<Vec<_>>(),
        "members": c.lines.iter().zip(&ms).map(|(l, m)| {
            let mut v = json!(l);
            v["company"] = json!(m.id);
            v["name"] = json!(m.name);
            v["parent"] = json!(m.id == tg.parent);
            v["ownership"] = json!(tg.ownership.get(&m.id));
            v
        }).collect::<Vec<_>>(),
        "result": c.result,
        "conditions": failed,
        "mismatches": c.mismatches,
        "no_trn": no_trn,
    }))
    .into_response())
}

/// The computation as table rows: one line per member, then the group's result.
fn table(names: &[(Uuid, String)], parent: usize, tg: &TaxGroup, c: &Computed) -> (Vec<String>, Vec<Vec<String>>) {
    let header = [
        "Member",
        "Ownership %",
        "Accounting income",
        "Add-backs",
        "Exempt income and deductions",
        "Intercompany income removed",
        "Intercompany costs removed",
        "Contribution",
        "Pre-grouping losses used",
    ]
    .map(String::from)
    .to_vec();
    let mut rows: Vec<Vec<String>> = c
        .lines
        .iter()
        .zip(names)
        .enumerate()
        .map(|(i, (l, (id, name)))| {
            vec![
                if i == parent { format!("{name} (Parent)") } else { name.clone() },
                tg.ownership.get(id).map(Decimal::to_string).unwrap_or_default(),
                l.accounting_income.to_string(),
                l.add_backs.to_string(),
                (l.exempt_income + l.other_deductions).to_string(),
                l.eliminated_income.to_string(),
                l.eliminated_costs.to_string(),
                l.contribution.to_string(),
                l.pre_grouping_used.to_string(),
            ]
        })
        .collect();
    let r = &c.result;
    rows.push(vec![]);
    for (label, value) in [
        ("Taxable income before losses", r.income_before_losses),
        ("Tax losses used (pre-grouping included)", r.losses_used),
        ("Taxable income", r.taxable_income),
        ("0% band (once for the group)", r.zero_rate_band),
        ("Corporate Tax", r.tax),
        ("Foreign tax credit", r.foreign_tax_credit),
        ("Corporate Tax payable", r.payable),
        ("Losses carried forward", r.losses_after.iter().map(|l| l.amount).sum()),
    ] {
        let mut row = vec![String::new(); 8];
        row[0] = label.to_string();
        row.push(value.to_string());
        rows.push(row);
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
            figures: BasisFigures { revenue: d(revenue), accounting_income: d(profit), ..Default::default() },
            eliminated_income: d(sold_inside),
            eliminated_costs: d(bought_inside),
            eliminated_add_backs: Decimal::ZERO,
            foreign_tax_credit: Decimal::ZERO,
            pre_grouping: d(pre),
            mne_member: false,
            interest_excluded: false,
        }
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
        let run = |ms: &[MemberIn]| compute(start, end, false, ms, vec![], vec![], true).0;
        let r = run(&[with("12000000", "0", false), with("0", "0", false)]);
        assert!(!r.warnings.contains(&"interest_limitation_applies".to_string()), "exactly AED 12m");
        let r = run(&[with("12000000.01", "0", false), with("500000", "500000", false)]);
        assert!(r.warnings.contains(&"interest_limitation_applies".to_string()));
        let r = run(&[with("12000000.01", "0", true), with("0", "0", false)]);
        assert!(!r.warnings.contains(&"interest_limitation_applies".to_string()), "a bank's interest is left out");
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

    /// Worked example: the Parent earns 600k of which 100k from selling to the Subsidiary, which
    /// books that 100k as a cost and earns 300k. The group is taxed on 800k with one 375k band.
    #[test]
    fn one_band_and_intercompany_removed() {
        let (s, e) = (date!(2026 - 01 - 01), date!(2026 - 12 - 31));
        let ms = [member("600000", "5000000", "100000", "0", "0"), member("300000", "2000000", "0", "100000", "0")];
        let (r, lines) = compute(s, e, false, &ms, vec![], vec![], true);
        assert_eq!(r.income_before_losses, d("900000.00"), "profit is unchanged when both sides booked it");
        assert_eq!((r.taxable_income, r.tax), (d("900000.00"), d("47250.00")));
        assert_eq!((lines[0].contribution, lines[1].contribution), (d("500000.00"), d("400000.00")));
        // Standalone returns would pay 20,250 + 0: in a group the band counts once.
        assert_eq!(r.zero_rate_band, d("375000.00"));

        // The Subsidiary has not booked the bill yet: the sale is still removed from the group.
        let ms = [member("600000", "5000000", "100000", "0", "0"), member("400000", "2000000", "0", "0", "0")];
        assert_eq!(compute(s, e, false, &ms, vec![], vec![], true).0.income_before_losses, d("900000.00"));

        // The Subsidiary tagged the bill as entertainment: its 50k add-back goes with the cost.
        let mut sub = member("300000", "2000000", "0", "100000", "0");
        sub.figures.add_backs.client_entertainment = d("100000");
        sub.eliminated_add_backs = d("50000");
        let ms = [member("600000", "5000000", "100000", "0", "0"), sub];
        let (r, lines) = compute(s, e, false, &ms, vec![], vec![], true);
        assert_eq!(r.income_before_losses, d("900000.00"));
        assert_eq!((lines[1].add_backs, lines[1].standalone_income), (d("0.00"), d("350000.00")));

        // 100.01 of intercompany and 100.01 of outside entertainment: half of the 100.01 kept is 50.01,
        // not 100.01 - 50.01.
        let mut sub = member("300000", "2000000", "0", "100.01", "0");
        sub.figures.add_backs.client_entertainment = d("200.02");
        sub.eliminated_add_backs = AddBacks { client_entertainment: d("100.01"), ..Default::default() }.unrounded();
        let ms = [member("600000", "5000000", "100.01", "0", "0"), sub];
        let (r, lines) = compute(s, e, false, &ms, vec![], vec![], true);
        assert_eq!((lines[1].add_backs, lines[1].standalone_income), (d("50.01"), d("300100.01")));
        assert_eq!(lines[1].contribution, d("300150.02"));
        assert_eq!(r.income_before_losses, d("900050.01"));
    }

    /// MD 301/2024 Art. 7 and the FTA's example 36 (CTGTGR1 §10.2.1): pre-grouping losses reach only
    /// the member's own income and the shared 75% cap; group losses take what is left.
    #[test]
    fn pre_grouping_losses_first_and_capped() {
        let (s, e) = (date!(2026 - 01 - 01), date!(2026 - 12 - 31));
        // Group income 0.8m: the Subsidiary earns 1.2m, the Parent loses 0.4m; 1m pre-grouping loss.
        let ms = [member("-400000", "1", "0", "0", "0"), member("1200000", "1", "0", "0", "1000000")];
        let pool = vec![LossBlock { origin_end: date!(2025 - 12 - 31), amount: d("500000") }];
        let (r, lines) = compute(s, e, false, &ms, pool.clone(), vec![], true);
        assert_eq!((r.pre_grouping_used, r.losses_used), (d("600000.00"), d("600000.00")), "75% of 0.8m");
        assert_eq!(lines[1].pre_grouping_used, d("600000.00"));
        assert_eq!(r.losses_after, pool, "group losses wait: the cap is used up");
        assert_eq!(r.taxable_income, d("200000.00"));

        // A member's pre-grouping losses never exceed its own income.
        let ms = [member("1000000", "1", "0", "0", "0"), member("100000", "1", "0", "0", "1000000")];
        let (r, lines) = compute(s, e, false, &ms, pool.clone(), vec![], true);
        assert_eq!(lines[1].pre_grouping_used, d("100000.00"));
        assert_eq!(r.losses_used, d("600000.00"), "then 500k of the group pool");
        assert_eq!(r.taxable_income, d("500000.00"));

        // Continuity fails: the pre-grouping losses are forfeited with the pool (CTL Art. 39, 42(5)).
        let (r, lines) = compute(s, e, false, &ms, pool, vec![], false);
        assert_eq!((r.losses_forfeited, lines[1].pre_grouping_used), (d("1500000.00"), d("0.00")));
        assert!(r.warnings.iter().any(|w| w == "losses_forfeited_continuity"));
        let ms = [member("1000000", "1", "0", "0", "0"), member("100000", "1", "0", "0", "1000000")];
        let (r, _) = compute(s, e, false, &ms, vec![], vec![], false);
        assert_eq!(r.losses_forfeited, d("1000000.00"), "also when the group has no pool");
        assert!(r.warnings.iter().any(|w| w == "losses_forfeited_continuity"));
    }
}
