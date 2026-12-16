//! VAT tax groups (Decree-Law Art. 14, Executive Regulation Arts. 10-12, FTA guide VATG001): the registration is
//! recorded on a consolidation group and sealed into every member, which needs it to issue, lock and file without
//! the user's consolidation key. The representative files one return for all; supplies between members are
//! disregarded (docs/TAX-FILING.md "VAT groups").
use crate::{
    AppState,
    auth::Auth,
    company::{CompanyCtx, CompanyProfile, Role, open_doc, seal_doc},
    consolidation,
    error::{AppError, AppResult},
    filings, recovery,
    validate::{self as v, Input},
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::Date;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Member {
    pub company: Uuid,
    /// First and last day in the group, inclusive: the first day and the last day of one of its VAT periods.
    pub joined: String,
    pub left: Option<String>,
    /// The TRN on the member's profile when it was registered: sales to it are internal too.
    #[serde(default)]
    pub trn: Option<String>,
    /// The FTA set the first or last day within a VAT period (Executive Regulation Art. 11(2)(b)): the group's return
    /// takes the member's documents of its days only, the member's own return the rest of that period.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fta_set: bool,
}
impl Member {
    /// In the group on `on` or later: not left before it.
    pub fn current(&self, on: Date) -> bool {
        self.left.as_deref().and_then(v::parse_date).is_none_or(|d| on <= d)
    }
    pub fn covers(&self, on: Date) -> bool {
        v::parse_date(&self.joined).is_some_and(|d| d <= on)
            && self.left.as_deref().and_then(v::parse_date).is_none_or(|d| on <= d)
    }
    /// The days of `p` in the group (`None`: none).
    pub fn part(&self, p: &filings::Period) -> Option<filings::Period> {
        let joined = v::parse_date(&self.joined)?;
        let left = self.left.as_deref().and_then(v::parse_date).unwrap_or(p.end);
        let (start, end) = (p.start.max(joined), p.end.min(left));
        (start <= end).then_some(filings::Period { start, end, due: p.due })
    }
    /// The days of `p` outside the group, for the member's own return: `p` without the days `part` takes, `None` when
    /// it takes them all. Joining and leaving within one period would leave two pieces: `409`.
    pub fn outside(&self, p: &filings::Period) -> AppResult<Option<filings::Period>> {
        let Some(inside) = self.part(p) else { return Ok(Some(*p)) };
        match (inside.start > p.start, inside.end < p.end) {
            (false, false) => Ok(None),
            (true, false) => Ok(Some(filings::Period { end: inside.start.previous_day().expect("a day"), ..*p })),
            (false, true) => Ok(Some(filings::Period { start: inside.end.next_day().expect("a day"), ..*p })),
            (true, true) => Err(AppError::conflict(
                "vat_group_membership_changed",
                "This company joined and left the VAT group within one VAT period: its return is not modelled",
            )),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Group {
    pub representative: Uuid,
    pub trn: String,
    pub members: Vec<Member>,
    #[serde(default)]
    pub group_id: Uuid,
}
impl Group {
    pub fn member(&self, id: Uuid) -> Option<&Member> {
        self.members.iter().find(|m| m.company == id)
    }
    /// A document of member `id` dated `on` with a counterparty of TRN `trn` is between members.
    pub fn internal(&self, id: Uuid, trn: Option<&str>, on: Date) -> bool {
        self.member(id).is_some_and(|m| m.covers(on))
            && trn.is_some_and(|t| {
                t == self.trn
                    || self.members.iter().any(|m| m.company != id && m.covers(on) && m.trn.as_deref() == Some(t))
            })
    }
    /// A sales document of member `id` between members: marked so on issue, or dated in the membership with another
    /// member's TRN (issued before the registration was recorded); a note as the invoice it corrects. One issued with
    /// the registration recorded (the group's TRN on it) is what its mark says: a note took its invoice's, so a note in
    /// the group of a supply made before it stays taxable, even for an invoice issued in the group for a supply before.
    pub fn internal_sale(&self, id: Uuid, s: &crate::invoices::Stored) -> bool {
        if s.doc.intra_group || s.doc.seller.as_ref().and_then(|p| p.trn.as_deref()) == Some(self.trn.as_str()) {
            return s.doc.intra_group;
        }
        decided_on(&s.doc.input)
            .is_some_and(|d| self.internal(id, s.doc.customer.as_ref().and_then(|c| c.data.trn.as_deref()), d))
    }
    /// A purchase of member `id` from another member: a supply made in the membership, by the supplier's date (its
    /// invoice received after joining is still for a supply made before). A note follows the supply it corrects: one
    /// charging VAT is for a supply made outside the group, as a supplier's note of a supply between members carries
    /// none (`internal_sale`; Decree-Law Art. 14(4)).
    pub fn internal_purchase(&self, id: Uuid, e: &crate::expenses::ExpenseData) -> bool {
        let taxed_note = (e.credit_note || e.debit_note) && !e.totals().vat_aed.is_zero();
        !taxed_note && v::parse_date(&e.date).is_some_and(|d| self.internal(id, e.supplier_trn.as_deref(), d))
    }
    /// The tax years joining and leaving end (Executive Regulation Art. 55(4)(b)-(c)).
    pub fn boundaries(&self, id: Uuid) -> Vec<recovery::YearEnd> {
        let Some(m) = self.member(id) else { return vec![] };
        let mut cuts = vec![];
        if let Some(d) = v::parse_date(&m.joined).and_then(Date::previous_day) {
            cuts.push(recovery::YearEnd { date: d.to_string(), reason: "tax_group_joined".into() })
        }
        if let Some(date) = &m.left {
            cuts.push(recovery::YearEnd { date: date.clone(), reason: "tax_group_left".into() })
        }
        cuts
    }
}
/// The day that decides whether a sale is between members: a note's is the day of the invoice it corrects (a note follows
/// the supply it corrects), another document's its date of supply.
fn decided_on(input: &crate::invoices::InvoiceInput) -> Option<Date> {
    let reference = if input.credit() { &input.credit_note } else { &input.debit_note };
    let corrected = reference.as_ref().and_then(|r| r.original_issue_date.as_deref()).and_then(v::parse_date);
    corrected.or_else(|| v::parse_date(input.supply_date.as_deref().unwrap_or(&input.issue_date)))
}

/// Whether a sale company `id` issues, or books as a customer raised it, to a buyer of TRN `trn` is between members of
/// its VAT group (Decree-Law Art. 14(4)), the one rule both use: a note as the VAT return reads the invoice it corrects
/// (`original`: `internal_sale`, so one dated in the membership before the registration was recorded is too), else on
/// `decided_on`'s day. Without a registration (a profile holding the group's TRN, the other members kept outside these
/// books: `CompanyProfile::vat_group`, or a restored member) a buyer with the profile's TRN is another member, and a
/// note follows its invoice's mark, which is what the return reads then.
pub(crate) fn internal_new(
    g: Option<&Group>,
    us: &CompanyProfile,
    id: Uuid,
    input: &crate::invoices::InvoiceInput,
    original: Option<&crate::invoices::Stored>,
    trn: Option<&str>,
) -> bool {
    match (g, original) {
        (Some(g), Some(o)) => g.internal_sale(id, o),
        (None, Some(o)) => o.doc.intra_group,
        (Some(g), None) => decided_on(input).is_some_and(|d| g.internal(id, trn, d)),
        (None, None) => us.vat_group && trn.is_some() && trn == us.trn.as_deref(),
    }
}

/// A company's days in its VAT group: its membership in the registration and the group periods filed for it
/// (`vat_group_periods`), which a restored company keeps without the registration; with `true` for the representative,
/// whose own returns are the group's. A member's other days are its own: its own returns report them, the group is the
/// taxable person receiving its purchases only on these (supplier checks, `verification::Assessor`).
pub(crate) async fn days(st: &AppState, ctx: &CompanyCtx) -> AppResult<(Vec<(Date, Date)>, bool)> {
    let mut days: Vec<(Date, Date)> =
        sqlx::query_as("SELECT period_start, period_end FROM vat_group_periods WHERE company_id = $1")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?;
    let g = load(st, ctx).await?;
    if let Some(m) = g.as_ref().and_then(|g| g.member(ctx.id))
        && let Some(joined) = v::parse_date(&m.joined)
    {
        days.push((joined, m.left.as_deref().and_then(v::parse_date).unwrap_or(Date::MAX)));
    }
    Ok((days, g.is_some_and(|g| g.representative == ctx.id)))
}

/// The dates of VAT period `p` an FTA Audit File of company `id` covers (`participants_whole`): a member's own days of
/// a period it joined or left within (`Member::outside`); the representative's period split on each day a member
/// joined or left within it, one file each.
pub(crate) fn faf_ranges(g: Option<&Group>, id: Uuid, p: &filings::Period) -> AppResult<Vec<(Date, Date)>> {
    let whole = vec![(p.start, p.end)];
    let Some(g) = g else { return Ok(whole) };
    if id != g.representative {
        return Ok(match g.member(id) {
            Some(m) => m.outside(p)?.map_or(whole, |d| vec![(d.start, d.end)]),
            None => whole,
        });
    }
    // The first day of each part after the first.
    let mut cuts = std::collections::BTreeSet::new();
    for m in &g.members {
        cuts.extend(v::parse_date(&m.joined).filter(|d| p.start < *d && *d <= p.end));
        let left = m.left.as_deref().and_then(v::parse_date).filter(|d| p.start <= *d && *d < p.end);
        cuts.extend(left.and_then(Date::next_day));
    }
    let mut out = Vec::new();
    let mut from = p.start;
    for cut in cuts {
        out.push((from, cut.previous_day().expect("a day")));
        from = cut;
    }
    out.push((from, p.end));
    Ok(out)
}

/// What a member keeps of one of its VAT group's approved returns (`filings::group_inputs`): what each of its purchases
/// of the period recovered and its part of the yearly adjustments the return reports. The member's own books, purchase
/// screens and later returns (after it leaves too) follow the group's figures for that period through it
/// (`filings::residual_bills`), without the other members' keys.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Share {
    pub start: Date,
    pub end: Date,
    pub recovered: std::collections::BTreeMap<Uuid, (rust_decimal::Decimal, rust_decimal::Decimal)>,
    pub adjustments: Vec<recovery::GroupAdjustment>,
    /// The input tax of its purchases the return deferred until verified and released, by purchase (`filings::deferrals`
    /// reads them once the return is filed, as the representative's filed return records them).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub deferred: std::collections::BTreeMap<Uuid, rust_decimal::Decimal>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub released: std::collections::BTreeMap<Uuid, Date>,
    /// Kept by a member that left before the period: the yearly adjustments of its purchases from its days in the group
    /// only; its own capital assets scheme entries and wash-up of the period stay its own (`filings::residual_bills`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub left: bool,
    /// The other members' purchases in the group of its days and the 12 months before them (`verification::GroupSupply`):
    /// its own checks of its days in the group count them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supplies: Vec<crate::verification::GroupSupply>,
}

/// Seals each member's share of the group's return of period `p` being approved into that member
/// (`companies.vat_group_shares_enc`), replacing an earlier approval's of the same period, in the approval's transaction
/// (`tx`, every member's row taken with the representative's): a refused approval keeps none. A member that left before
/// the period with nothing of it to keep keeps none, and loses what an earlier approval gave it (that return reopened
/// before it left).
pub(crate) async fn keep_shares(
    tx: &mut sqlx::PgConnection,
    members: &[CompanyCtx],
    p: &filings::Period,
    shares: &[(Uuid, Share)],
) -> AppResult<()> {
    for (company, share) in shares {
        let Some(c) = members.iter().find(|m| m.id == *company) else { continue };
        let (version, enc): (i32, Option<Vec<u8>>) =
            sqlx::query_as("SELECT key_version, vat_group_shares_enc FROM companies WHERE id = $1")
                .bind(c.id)
                .fetch_one(&mut *tx)
                .await?;
        if version != c.key_version {
            return Err(AppError::conflict("key_rotated", "A member's key was rotated, please retry"));
        }
        let mut all: Vec<Share> =
            enc.map(|b| open_doc(&c.dek, "vat_group_shares", c.id, &b)).transpose()?.unwrap_or_default();
        let before = all.len();
        all.retain(|x| x.end < p.start || p.end < x.start);
        if !(share.left && share.adjustments.is_empty()) {
            all.push(share.clone());
        } else if all.len() == before {
            continue;
        }
        sqlx::query("UPDATE companies SET vat_group_shares_enc = $2 WHERE id = $1")
            .bind(c.id)
            .bind(seal_doc(&c.dek, "vat_group_shares", c.id, &all))
            .execute(&mut *tx)
            .await?;
    }
    Ok(())
}

/// The shares of its VAT group's returns the company keeps (`keep_shares`) whose return is still approved (submitted or
/// filed), of days it is still recorded in the group for: reopening one leaves its share without effect, with no member
/// key needed. Without the registration (a
/// restored company) every share kept: its backup holds only those in effect when it was made (`shares_in`).
pub(crate) async fn shares(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Share>> {
    shares_in(&mut *st.db.acquire().await?, ctx).await
}

/// `shares` read on `conn` (a backup's snapshot).
pub(crate) async fn shares_in(conn: &mut sqlx::PgConnection, ctx: &CompanyCtx) -> AppResult<Vec<Share>> {
    let (enc, group): (Option<Vec<u8>>, Option<Vec<u8>>) =
        sqlx::query_as("SELECT vat_group_shares_enc, vat_group_enc FROM companies WHERE id = $1")
            .bind(ctx.id)
            .fetch_one(&mut *conn)
            .await?;
    let Some(all) = enc.map(|b| open_doc::<Vec<Share>>(&ctx.dek, "vat_group_shares", ctx.id, &b)).transpose()? else {
        return Ok(vec![]);
    };
    let Some(g) = group.map(|b| open_doc::<Group>(&ctx.dek, "vat_group", ctx.id, &b)).transpose()? else {
        return Ok(all);
    };
    let approved: Vec<(Date, Date)> = sqlx::query_as(
        "SELECT period_start, period_end FROM filings WHERE company_id = $1 AND kind = 'vat' \
         AND status IN ('approved', 'submitted', 'filed')",
    )
    .bind(g.representative)
    .fetch_all(&mut *conn)
    .await?;
    // A share of days in the group (not one kept by a member that left before them) is stale once the member is
    // recorded as having left before those days (the return reopened, approved again since or not).
    let mine = |x: &Share| x.left || g.member(ctx.id).is_some_and(|m| m.covers(x.start));
    Ok(all.into_iter().filter(|x| mine(x) && approved.iter().any(|(a, b)| *a <= x.start && x.end <= *b)).collect())
}

pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Option<Group>> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT vat_group_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|b| open_doc(&ctx.dek, "vat_group", ctx.id, &b)).transpose()
}
async fn owner(st: &AppState, auth: &Auth, id: Uuid) -> AppResult<CompanyCtx> {
    consolidation::session_only(auth)?;
    let c = CompanyCtx::load(st, auth.clone(), id).await.map_err(|_| AppError::forbidden())?;
    c.require(Role::Owner)?;
    Ok(c)
}
pub async fn get(State(st): State<AppState>, auth: Auth, Path(id): Path<Uuid>) -> AppResult<Json<Option<Group>>> {
    consolidation::session_only(&auth)?;
    let g = consolidation::load_group(&st, &auth, id).await?;
    let mut matched = None;
    for cid in g.companies {
        let ctx = owner(&st, &auth, cid).await?;
        if let Some(group) = load(&st, &ctx).await?.filter(|g| g.group_id == id) {
            matched = Some(group)
        }
    }
    Ok(Json(matched))
}
/// Records the FTA's registration of the group, or a member's leaving date. Field errors name the member:
/// `members.<company>.joined` and so on.
pub async fn put(
    State(st): State<AppState>,
    auth: Auth,
    Path(id): Path<Uuid>,
    Input(mut group): Input<Group>,
) -> AppResult<Json<Group>> {
    consolidation::session_only(&auth)?;
    let g = consolidation::load_group(&st, &auth, id).await?;
    group.group_id = id;
    if !v::is_trn(&group.trn) {
        return Err(AppError::field("trn", "invalid_trn"));
    }
    // The consolidation group holds exactly the VAT group's members, each once.
    if group.members.len() < 2
        || group.members.len() != g.companies.len()
        || g.companies.iter().any(|cid| group.member(*cid).is_none())
    {
        return Err(AppError::field("members", "vat_group_members"));
    }
    group.members.sort_by_key(|m| m.company);
    let rep = group.member(group.representative).ok_or_else(|| AppError::field("representative", "invalid"))?.clone();
    let mut contexts = vec![];
    let mut tins = std::collections::HashSet::new();
    for m in &mut group.members {
        let key = format!("members.{}", m.company);
        let c = owner(&st, &auth, m.company).await?;
        let cal = filings::settings(&st.db, c.id)
            .await?
            .ok_or_else(|| AppError::field(format!("{key}.calendar"), "no_calendar"))?;
        let joined =
            v::parse_date(&m.joined).ok_or_else(|| AppError::field(format!("{key}.joined"), "invalid_date"))?;
        // A day the FTA set (Art. 11(2)(b)) may fall within a period, for a member other than the representative, whose
        // days are the group's.
        if m.fta_set && m.company == group.representative {
            return Err(AppError::field(format!("{key}.fta_set"), "invalid"));
        }
        let boundary = |d: Date, start: bool| {
            let p = filings::vat_period(&cal, d);
            m.fta_set || if start { p.start == d } else { p.end == d }
        };
        if !(cal.registered(joined) && boundary(joined, true) && rep.covers(joined)) {
            return Err(AppError::field(format!("{key}.joined"), "not_period_start"));
        }
        let left = match m.left.as_deref() {
            None => None,
            Some(s) => {
                let d = v::parse_date(s).ok_or_else(|| AppError::field(format!("{key}.left"), "invalid_date"))?;
                if d < joined || !boundary(d, false) || !rep.covers(d) {
                    return Err(AppError::field(format!("{key}.left"), "not_period_end"));
                }
                // Its own return would be two pieces of one period (`Member::outside`).
                let p = filings::vat_period(&cal, d);
                if p.start < joined && d < p.end {
                    return Err(AppError::field(format!("{key}.left"), "same_period"));
                }
                Some(d)
            }
        };
        // A group ends with its representative.
        if left.is_none() && rep.left.is_some() {
            return Err(AppError::field(format!("{key}.left"), "required"));
        }
        let data: Vec<u8> =
            sqlx::query_scalar("SELECT data FROM companies WHERE id = $1").bind(c.id).fetch_one(&st.db).await?;
        let profile: CompanyProfile = open_doc(&c.dek, "companies", c.id, &data)?;
        // Each member keeps its own TIN, never the first 10 digits of the group's TRN (MoF E-invoicing Guidelines §2,
        // §13.2): its e-invoices to outsiders carry the group TRN and its own endpoint.
        if !profile.vat_registered
            || profile.tin.as_ref().is_none_or(|t| group.trn.starts_with(t.as_str()) || !tins.insert(t.clone()))
        {
            return Err(AppError::field(format!("{key}.tin"), "vat_group_tin"));
        }
        m.trn = profile.trn.clone();
        let old = load(&st, &c).await?;
        let prior = old.as_ref().and_then(|o| o.member(c.id));
        if old
            .as_ref()
            .is_some_and(|o| o.group_id != id || o.trn != group.trn || o.representative != group.representative)
            || prior.is_some_and(|o| o.joined != m.joined || (o.left.is_some() && o.left != m.left))
        {
            return Err(AppError::conflict(
                "vat_group_history",
                "Keep the registered group and its membership history",
            ));
        }
        // Filed periods and closed books keep the returns they were filed in.
        if let Some(lock) = filings::locked_until(&st.db, c.id).await? {
            if prior.is_none() && joined <= lock {
                return Err(AppError::field(format!("{key}.joined"), "period_locked"));
            }
            if left.is_some_and(|d| d < lock) && prior.is_none_or(|p| p.left != m.left) {
                return Err(AppError::field(format!("{key}.left"), "period_locked"));
            }
        }
        contexts.push((c, prior.is_none(), data, cal, profile, joined));
    }
    // The group's returns are the representative's: a company new to the group joins after the last one filed. Read
    // after every member's version: a return filed since changes the representative's, and the update below is refused.
    let rep_lock = filings::locked_until(&st.db, group.representative).await?;
    if let Some((c, ..)) = contexts.iter().find(|(_, new, .., joined)| *new && rep_lock.is_some_and(|l| *joined <= l)) {
        return Err(AppError::field(format!("members.{}.joined", c.id), "period_locked"));
    }
    let rep_cal = contexts.iter().find(|x| x.0.id == group.representative).map(|x| x.3.clone()).expect("a member");
    let mut tx = st.db.begin().await?;
    for (c, _, original, cal, before, joined) in &contexts {
        let m = group.member(c.id).expect("a member");
        let key = format!("members.{}", c.id);
        // One return for all: the same period length and ends as the representative's from the day it joins.
        if !rep_cal.registered(*joined)
            || cal.vat_months != rep_cal.vat_months
            || (!m.fta_set && filings::vat_period(&rep_cal, *joined).start != *joined)
            || filings::vat_period(&rep_cal, *joined).end != filings::vat_period(cal, *joined).end
        {
            return Err(AppError::field(format!("{key}.calendar"), "period_mismatch"));
        }
        // And it leaves at the end of one of the group's periods (Executive Regulation Art. 11(2)(a)), even one whose own
        // last period ends mid-quarter; unless the FTA set the day (Art. 11(2)(b): `Member::part`).
        if !m.fta_set
            && m.left.as_deref().and_then(v::parse_date).is_some_and(|d| filings::vat_period(&rep_cal, d).end != d)
        {
            return Err(AppError::field(format!("{key}.left"), "not_period_end"));
        }
        // Deregistering (a final VAT period) ends the membership by then.
        if [cal.vat_final, rep_cal.vat_final]
            .into_iter()
            .flatten()
            .any(|last| m.left.as_deref().is_none_or(|left| left > last.to_string().as_str()))
        {
            return Err(AppError::field(format!("{key}.left"), "deregistered"));
        }
        let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM companies WHERE id = $1 FOR UPDATE")
            .bind(c.id)
            .fetch_one(&mut *tx)
            .await?;
        if &data != original {
            return Err(AppError::conflict("company_changed", "Reload the group"));
        }
        let mut profile = before.clone();
        profile.vat_group = true;
        if !before.vat_group {
            // Joining a VAT group is registered data to report (MoF E-invoicing Guidelines §13.5).
            crate::mandate::on_profile_saved(&mut tx, c, before, &profile).await?;
            crate::revisions::track(&mut tx, c, "companies", c.id, &profile).await?;
        }
        // In plaintext beside the VAT calendar: the periods the representative files, so no reminder goes out for them.
        let (from, until) = if c.id == group.representative {
            (None, None)
        } else {
            (Some(*joined), m.left.as_deref().and_then(v::parse_date))
        };
        let result = sqlx::query(
            "UPDATE companies SET vat_group_enc = $2, data = $3, vat_group_from = $4, vat_group_until = $5, \
             filed_seq = filed_seq + 1 WHERE id = $1 AND key_version = $6 AND filed_seq = $7 \
             AND books_closed_until IS NOT DISTINCT FROM $8",
        )
        .bind(c.id)
        .bind(seal_doc(&c.dek, "vat_group", c.id, &group))
        .bind(seal_doc(&c.dek, "companies", c.id, &profile))
        .bind(from)
        .bind(until)
        .bind(c.key_version)
        .bind(c.filed_seq)
        .bind(c.books_closed_until)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(AppError::conflict("company_changed", "Reload the group"));
        }
        c.audit_tx(&mut tx, "vat_group.updated", json!({ "group_id": id })).await?;
    }
    tx.commit().await?;
    Ok(Json(group))
}

/// The members whose books a VAT return of `[start, end]` of `ctx` pools, a member in the group for part of the dates
/// with its days only (`Member::part`): `None` outside a group, and for a member's own return of the days it was not
/// in it. The group's return is opened only from its representative; each other member is read with the key of the
/// person preparing it, an owner of that member in a browser session, else with the grant that member's owner made for
/// the group return (`put_grant`), and only while that member's own sealed registration is this group's.
pub async fn participants(
    st: &AppState,
    ctx: &CompanyCtx,
    start: Date,
    end: Date,
) -> AppResult<Option<(Group, Vec<CompanyCtx>)>> {
    let Some(g) = load(st, ctx).await? else { return Ok(None) };
    let Some(me) = g.member(ctx.id) else { return Ok(None) };
    let overlaps = |m: &Member| m.joined <= end.to_string() && m.left.as_ref().is_none_or(|s| *s >= start.to_string());
    if !overlaps(me) {
        return Ok(None);
    }
    // In the group for part of a period only (a day the FTA set): its own return takes the rest (`Member::outside`).
    if ctx.id != g.representative && !(me.covers(start) && me.covers(end)) {
        return Ok(None);
    }
    if ctx.id != g.representative {
        return Err(AppError::conflict("vat_representative", "The VAT group's representative files this period"));
    }
    let mut members = vec![];
    for m in g.members.iter().filter(|m| overlaps(m)) {
        members.push(member_ctx(st, ctx, &g, m.company).await?);
    }
    Ok(Some((g, members)))
}

/// Member `company` of group `g` for the group's return at its representative `ctx`: read with the key of the person
/// preparing it when they are an owner of that member in a browser session, the representative itself as `ctx`, else
/// with the grant that member's owner made (`put_grant`); only while the member's own sealed registration is `g`.
pub(crate) async fn member_ctx(st: &AppState, ctx: &CompanyCtx, g: &Group, company: Uuid) -> AppResult<CompanyCtx> {
    let c = match owner(st, &ctx.auth, company).await {
        Ok(c) => c,
        // The representative's own books: whoever may prepare its return reads them already.
        Err(_) if company == ctx.id => ctx.clone(),
        Err(_) => crate::plugins::jobs::company_ctx(st, crate::plugins::jobs::Grant::VatGroup, company).await.map_err(
            |_| {
                AppError::new(
                    StatusCode::FORBIDDEN,
                    "vat_group_owner",
                    "The VAT group's return needs an owner of every member signed in, or each member owner's grant",
                )
            },
        )?,
    };
    if load(st, &c).await?.as_ref() != Some(g) {
        return Err(AppError::conflict("vat_group_changed", "Review VAT group membership"));
    }
    Ok(c)
}

/// Settings → Tax, "VAT group return": whether this member's owner granted the representative's return access
/// (`put_grant`) and whether it can be granted here.
async fn grant_out(st: &AppState, ctx: &CompanyCtx) -> AppResult<serde_json::Value> {
    let on: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM vat_group_grants WHERE company_id = $1)")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    let group = load(st, ctx).await?;
    let member = group.as_ref().is_some_and(|g| g.representative != ctx.id && g.member(ctx.id).is_some());
    Ok(json!({ "available": st.cfg.plugins.key.is_some(), "on": on, "member": member,
               "representative": group.filter(|_| member).map(|g| g.representative) }))
}

pub async fn get_grant(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(grant_out(&st, &ctx).await?))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct GrantIn {
    on: bool,
}

/// Grants (or revokes) the representative's VAT group return this member's company key: whoever prepares the group's
/// return or FAF at the representative then reads this member's books without an owner of it signed in. The owner's
/// own decision in a session of their own: never an admin, never an API token. Revoking deletes the sealed copy and
/// rotates the key.
pub async fn put_grant(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<GrantIn>,
) -> AppResult<Json<serde_json::Value>> {
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    ctx.require(Role::Owner)?;
    if req.on && !load(&st, &ctx).await?.is_some_and(|g| g.representative != ctx.id && g.member(ctx.id).is_some()) {
        return Err(AppError::conflict("not_vat_group_member", "Only a member of a registered VAT group grants this"));
    }
    let had: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM vat_group_grants WHERE company_id = $1)")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    let mut tx = ctx.begin(&st.db).await?;
    let rotated =
        crate::plugins::jobs::sync_company_grant(&mut tx, &st, &ctx, crate::plugins::jobs::Grant::VatGroup, req.on)
            .await?;
    tx.commit().await?;
    let ctx = if rotated { CompanyCtx::load(&st, ctx.auth.clone(), ctx.id).await? } else { ctx };
    match (had, req.on) {
        (false, true) => ctx.audit(&st.db, "vat_group.access_granted", json!({})).await,
        (true, false) => ctx.audit(&st.db, "vat_group.access_revoked", json!({})).await,
        _ => {}
    }
    Ok(Json(grant_out(&st, &ctx).await?))
}

/// `participants` for dates no member joined or left within, as the FTA Audit File needs: its general ledger is every
/// member's whole books of the dates.
pub async fn participants_whole(
    st: &AppState,
    ctx: &CompanyCtx,
    start: Date,
    end: Date,
) -> AppResult<Option<(Group, Vec<CompanyCtx>)>> {
    let changed = || {
        AppError::conflict(
            "vat_group_membership_changed",
            "A member joined or left the VAT group within these dates: split them on that day",
        )
    };
    let partly =
        |m: &Member| m.part(&filings::Period { start, end, due: end }).is_some() && !(m.covers(start) && m.covers(end));
    if let Some(g) = load(st, ctx).await?
        && g.member(ctx.id).is_some_and(|me| partly(me) || (ctx.id == g.representative && g.members.iter().any(partly)))
    {
        return Err(changed());
    }
    participants(st, ctx, start, end).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn a_day_the_fta_set_splits_the_period() {
        let q3 =
            filings::Period { start: date!(2026 - 07 - 01), end: date!(2026 - 09 - 30), due: date!(2026 - 10 - 28) };
        let m = |joined: &str, left: Option<&str>| Member {
            company: Uuid::nil(),
            joined: joined.into(),
            left: left.map(str::to_string),
            trn: None,
            fta_set: true,
        };
        let days = |p: Option<filings::Period>| p.map(|p| (p.start, p.end));
        // Left on 15 August: the group's to the 15th, its own from the 16th.
        let leaving = m("2026-04-01", Some("2026-08-15"));
        assert_eq!(days(leaving.part(&q3)), Some((date!(2026 - 07 - 01), date!(2026 - 08 - 15))));
        assert_eq!(days(leaving.outside(&q3).unwrap()), Some((date!(2026 - 08 - 16), date!(2026 - 09 - 30))));
        // Joined on 16 August: its own to the 15th.
        let joining = m("2026-08-16", None);
        assert_eq!(days(joining.outside(&q3).unwrap()), Some((date!(2026 - 07 - 01), date!(2026 - 08 - 15))));
        // The whole period in the group: no own return; none of it: all its own.
        assert_eq!(days(m("2026-07-01", Some("2026-09-30")).outside(&q3).unwrap()), None);
        assert_eq!(days(m("2026-10-01", None).outside(&q3).unwrap()), Some((q3.start, q3.end)));
        assert_eq!(m("2026-10-01", None).part(&q3), None);
        // Joined and left within the period: two pieces, refused.
        assert!(m("2026-07-10", Some("2026-08-15")).outside(&q3).is_err());
        // The audit files of the period: the representative's split where a member joined or left within it, the
        // member's own days.
        let (rep, east) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let g = Group {
            representative: rep,
            trn: "100444444400003".into(),
            group_id: Uuid::nil(),
            members: vec![
                Member { company: rep, ..m("2026-04-01", None) },
                Member { company: east, ..m("2026-04-01", Some("2026-08-15")) },
            ],
        };
        let days = |a: Date, b: Date| (a, b);
        assert_eq!(
            faf_ranges(Some(&g), rep, &q3).unwrap(),
            [days(q3.start, date!(2026 - 08 - 15)), days(date!(2026 - 08 - 16), q3.end)]
        );
        assert_eq!(faf_ranges(Some(&g), east, &q3).unwrap(), [days(date!(2026 - 08 - 16), q3.end)]);
        assert_eq!(faf_ranges(None, east, &q3).unwrap(), [days(q3.start, q3.end)]);
    }

    /// Every way a sale is found to be between members (`internal_new`, issued or booked from the buyer's document),
    /// with or without a registration, of an invoice or a note, and as the return reads it afterwards.
    #[test]
    fn one_rule_finds_a_sale_between_members() {
        use crate::invoices::{CreditNoteRef, InvoiceInput, Stored};
        let (us, sister) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let (group, own, other) = ("100444444400003", "100765432200003", "100123456700003");
        let member = |company, joined: &str, left: Option<&str>, trn: Option<&str>| Member {
            company,
            joined: joined.into(),
            left: left.map(str::to_string),
            trn: trn.map(str::to_string),
            fta_set: false,
        };
        let g = Group {
            representative: us,
            trn: group.into(),
            group_id: Uuid::nil(),
            members: vec![
                member(us, "2026-04-01", Some("2027-03-31"), None),
                member(sister, "2026-04-01", None, Some(own)),
            ],
        };
        let invoice = |on: &str| InvoiceInput { issue_date: on.into(), ..Default::default() };
        let note = |on: &str, of: &str| InvoiceInput {
            kind: "credit_note".into(),
            issue_date: on.into(),
            credit_note: Some(CreditNoteRef { original_issue_date: Some(of.into()), ..Default::default() }),
            ..Default::default()
        };
        // An invoice already in the books: its seller's TRN on it, its buyer's, its mark.
        let stored = |input: InvoiceInput, seller: &str, buyer: Option<&str>, intra_group: bool| Stored {
            id: Uuid::nil(),
            kind: input.kind.clone(),
            status: "issued".into(),
            number: None,
            doc: crate::invoices::InvoiceDoc {
                input,
                seller: Some(Box::new(CompanyProfile { trn: Some(seller.into()), ..Default::default() })),
                customer: Some(crate::customers::Customer {
                    id: Uuid::nil(),
                    data: crate::customers::CustomerData { trn: buyer.map(str::to_string), ..Default::default() },
                    created_at: String::new(),
                    updated_at: String::new(),
                }),
                intra_group,
                ..Default::default()
            },
            imported: None,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let profile = CompanyProfile { trn: Some("100765432100003".into()), ..Default::default() };
        let standalone = CompanyProfile { trn: Some(group.into()), vat_group: true, ..Default::default() };
        let before = stored(invoice("2027-01-15"), "100765432100003", Some(own), false); // the registration not recorded
        let in_group = stored(invoice("2027-01-15"), group, Some(other), false);
        let marked = stored(invoice("2027-01-15"), group, Some(group), true);
        let early = stored(invoice("2026-03-10"), "100765432100003", Some(own), false); // before joining
        // What the case is, the registration, the company's profile, the document, the invoice it corrects, the buyer's TRN.
        type Case<'a> =
            (&'a str, Option<&'a Group>, &'a CompanyProfile, InvoiceInput, Option<&'a Stored>, Option<&'a str>, bool);
        #[rustfmt::skip]
        let cases: [Case; 17] = [
            ("the group's TRN", Some(&g), &profile, invoice("2027-01-15"), None, Some(group), true),
            ("a member's own TRN", Some(&g), &profile, invoice("2027-01-15"), None, Some(own), true),
            ("an outsider", Some(&g), &profile, invoice("2027-01-15"), None, Some(other), false),
            ("no TRN", Some(&g), &profile, invoice("2027-01-15"), None, None, false),
            ("before joining", Some(&g), &profile, invoice("2026-03-31"), None, Some(group), false),
            ("after leaving", Some(&g), &profile, invoice("2027-04-01"), None, Some(group), false),
            ("a note of a supply before joining", Some(&g), &profile, note("2026-05-01", "2026-03-10"), None, Some(own), false),
            ("a note after leaving of a supply in it", Some(&g), &profile, note("2027-05-01", "2027-01-15"), None, Some(own), true),
            ("a note of an invoice marked", Some(&g), &profile, note("2027-02-01", "2027-01-15"), Some(&marked), Some(group), true),
            ("a note of an invoice to an outsider", Some(&g), &profile, note("2027-02-01", "2027-01-15"), Some(&in_group), Some(other), false),
            ("a note of an invoice before the registration was recorded", Some(&g), &profile, note("2027-02-01", "2027-01-15"), Some(&before), Some(own), true),
            ("a note in the group of a supply before it", Some(&g), &profile, note("2026-05-01", "2026-03-10"), Some(&early), Some(own), false),
            ("no registration: a note of an invoice marked", None, &profile, note("2027-02-01", "2027-01-15"), Some(&marked), Some(group), true),
            ("no registration: a note of an invoice not marked", None, &standalone, note("2027-02-01", "2027-01-15"), Some(&before), Some(group), false),
            ("a profile holding the group's TRN: a buyer with it", None, &standalone, invoice("2027-01-15"), None, Some(group), true),
            ("a profile holding the group's TRN: an outsider", None, &standalone, invoice("2027-01-15"), None, Some(other), false),
            ("a profile that is no member: its own TRN", None, &profile, invoice("2027-01-15"), None, profile.trn.as_deref(), false),
        ];
        for (case, g, p, input, original, trn, want) in cases {
            assert_eq!(internal_new(g, p, us, &input, original, trn), want, "{case}");
        }
        // As the return reads them afterwards: a sale marked so, and one booked before the registration was recorded.
        assert!(g.internal_sale(us, &marked) && g.internal_sale(us, &before) && !g.internal_sale(us, &in_group));
    }
}
