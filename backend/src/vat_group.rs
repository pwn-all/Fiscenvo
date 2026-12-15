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
}
impl Member {
    pub fn covers(&self, on: Date) -> bool {
        v::parse_date(&self.joined).is_some_and(|d| d <= on)
            && self.left.as_deref().and_then(v::parse_date).is_none_or(|d| on <= d)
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
        let reference = if s.doc.input.credit() { &s.doc.input.credit_note } else { &s.doc.input.debit_note };
        let corrected = reference.as_ref().and_then(|r| r.original_issue_date.as_deref()).and_then(v::parse_date);
        s.doc.intra_group
            || corrected
                .or_else(|| filings::tax_date(s))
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
}

/// Seals each member's share of the group's return being approved into that member (`companies.vat_group_shares_enc`),
/// replacing an earlier approval's of the same period.
pub(crate) async fn keep_shares(st: &AppState, members: &[CompanyCtx], shares: &[(Uuid, Share)]) -> AppResult<()> {
    for (company, share) in shares {
        let Some(c) = members.iter().find(|m| m.id == *company) else { continue };
        let mut tx = c.begin_exclusive(&st.db).await?;
        let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT vat_group_shares_enc FROM companies WHERE id = $1")
            .bind(c.id)
            .fetch_one(&mut *tx)
            .await?;
        let mut all: Vec<Share> =
            enc.map(|b| open_doc(&c.dek, "vat_group_shares", c.id, &b)).transpose()?.unwrap_or_default();
        all.retain(|x| x.start != share.start);
        all.push(share.clone());
        sqlx::query("UPDATE companies SET vat_group_shares_enc = $2 WHERE id = $1")
            .bind(c.id)
            .bind(seal_doc(&c.dek, "vat_group_shares", c.id, &all))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    Ok(())
}

/// The shares of its VAT group's approved returns the company keeps (`keep_shares`).
pub(crate) async fn shares(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<Share>> {
    let enc: Option<Vec<u8>> = sqlx::query_scalar("SELECT vat_group_shares_enc FROM companies WHERE id = $1")
        .bind(ctx.id)
        .fetch_one(&st.db)
        .await?;
    Ok(enc.map(|b| open_doc(&ctx.dek, "vat_group_shares", ctx.id, &b)).transpose()?.unwrap_or_default())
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
        if !(cal.registered(joined) && filings::vat_period(&cal, joined).start == joined && rep.covers(joined)) {
            return Err(AppError::field(format!("{key}.joined"), "not_period_start"));
        }
        let left = match m.left.as_deref() {
            None => None,
            Some(s) => {
                let d = v::parse_date(s).ok_or_else(|| AppError::field(format!("{key}.left"), "invalid_date"))?;
                if d < joined || filings::vat_period(&cal, d).end != d || !rep.covers(d) {
                    return Err(AppError::field(format!("{key}.left"), "not_period_end"));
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
        contexts.push((c, data, cal, profile, joined));
    }
    let rep_cal = contexts.iter().find(|x| x.0.id == group.representative).map(|x| x.2.clone()).expect("a member");
    let mut tx = st.db.begin().await?;
    for (c, original, cal, before, joined) in &contexts {
        let m = group.member(c.id).expect("a member");
        let key = format!("members.{}", c.id);
        // One return for all: the same period length and ends as the representative's from the day it joins.
        if !rep_cal.registered(*joined)
            || cal.vat_months != rep_cal.vat_months
            || filings::vat_period(&rep_cal, *joined).start != *joined
            || filings::vat_period(&rep_cal, *joined).end != filings::vat_period(cal, *joined).end
        {
            return Err(AppError::field(format!("{key}.calendar"), "period_mismatch"));
        }
        // And it leaves at the end of one of the group's periods (Executive Regulation Art. 11(2)(a)): the group's
        // return holds a member for whole periods (`participants`), even one whose own last period ends mid-quarter.
        if m.left.as_deref().and_then(v::parse_date).is_some_and(|d| filings::vat_period(&rep_cal, d).end != d) {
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

/// The members whose books a VAT return of `[start, end]` of `ctx` pools: `None` outside a group. The group's return
/// is opened only from its representative, by an owner of every member in a browser session (their keys).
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
    if ctx.id != g.representative {
        return Err(AppError::conflict("vat_representative", "The VAT group's representative files this period"));
    }
    let mut members = vec![];
    for m in g.members.iter().filter(|m| overlaps(m)) {
        if !m.covers(start) || !m.covers(end) {
            return Err(AppError::conflict(
                "vat_group_membership_changed",
                "A member joined or left the VAT group within these dates: split them on that day",
            ));
        }
        let c = owner(st, &ctx.auth, m.company).await.map_err(|_| {
            AppError::new(
                StatusCode::FORBIDDEN,
                "vat_group_owner",
                "The VAT group's return is prepared by an owner of every member, signed in",
            )
        })?;
        if load(st, &c).await?.as_ref() != Some(&g) {
            return Err(AppError::conflict("vat_group_changed", "Review VAT group membership"));
        }
        members.push(c);
    }
    Ok(Some((g, members)))
}
