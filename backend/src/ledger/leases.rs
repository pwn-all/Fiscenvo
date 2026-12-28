use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Terms {
    start: String,
    term_months: i32,
    payment: Decimal,
    annual_rate: Decimal,
    #[serde(default)]
    monthly: bool,
    #[serde(default)]
    incentive: Decimal,
    #[serde(default)]
    options: Option<String>,
    /// IAS 1.69. Preserve the split in terms already posted, including on remeasurement.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    principal_maturity: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Lease {
    name: String,
    #[serde(flatten)]
    terms: Terms,
    exemption: Option<String>,
    #[serde(default)]
    modifications: Vec<Terms>,
    /// Tracking dimension values of its depreciation, interest and expense (B115): a branch's rent, say.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    dims: Dims,
}

impl Terms {
    fn interval(&self) -> i32 {
        if self.monthly { 1 } else { 12 }
    }
    fn validate(&self) -> AppResult<Date> {
        let day = v::parse_date(&self.start).ok_or_else(|| AppError::field("start", "invalid_date"))?;
        if day.day() != 1 {
            return Err(AppError::field("start", "first_of_month"));
        }
        if !(1..=600).contains(&self.term_months) || self.term_months % self.interval() != 0 {
            return Err(AppError::field("term_months", "out_of_range"));
        }
        let mut e = Errors::default();
        e.decimal("payment", self.payment, Decimal::new(1, 2), Decimal::from(1_000_000_000), 2);
        e.decimal("annual_rate", self.annual_rate, Decimal::ZERO, Decimal::ONE_HUNDRED, 6);
        e.decimal("incentive", self.incentive, Decimal::ZERO, self.payment, 2);
        e.opt_text("options", &self.options, 500);
        e.finish()?;
        Ok(day)
    }
}

#[derive(Default, Serialize)]
struct Plan {
    initial_liability: Decimal,
    schedule: Vec<Value>,
    #[serde(skip)]
    entries: Vec<Posting>,
}

impl Lease {
    // IFRS 16.26, 36, 45: the revised PV changes the liability and the remaining carrying amount together.
    fn plan(&self, id: Uuid, custom: &[CustomAccount]) -> AppResult<Plan> {
        let mut plan = Plan::default();
        if self.exemption.is_some() {
            return Ok(plan);
        }
        let code = |c| role_code_for(custom, c);
        let (rou, acc, current, long, interest, dep) =
            (code("1520")?, code("1592")?, code("2630")?, code("2640")?, code("7160")?, code("7210")?);
        let mut post = |date, memo: &str, lines| plan.entries.push(entry(date, "lease", id, &self.name, memo, lines));
        let (mut asset, mut liability, mut short) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
        for (i, t) in std::iter::once(&self.terms).chain(&self.modifications).enumerate() {
            let start = t.validate()?;
            let interval = t.interval();
            let periods = t.term_months / interval;
            let rate = t.annual_rate / Decimal::from(if t.monthly { 1200 } else { 100 });
            let mut pv = Decimal::ZERO;
            let mut balances = vec![pv];
            for n in (0..periods).rev() {
                let due = if n == 0 { t.payment - t.incentive } else { t.payment };
                pv = (pv + due) / (Decimal::ONE + rate);
                balances.push(round2(pv));
            }
            balances.reverse();
            if i == 0 {
                plan.initial_liability = balances[0];
            }
            let delta = balances[0] - liability;
            if asset + delta < Decimal::ZERO {
                return Err(AppError::field("payment", "scope_reduction"));
            }
            asset += delta;
            let base = asset;
            liability = balances[0];
            // Future interest in a rent-free interval cannot create current principal.
            let current_part = |balance: Decimal, later: Decimal| {
                let part = balance - later;
                if t.principal_maturity { part.max(Decimal::ZERO) } else { part }
            };
            let next = current_part(liability, balances[periods.min(12 / interval) as usize]);
            post(
                start,
                "Right of use",
                vec![signed(&rou, delta), signed(&current, short - next), signed(&long, next - short - delta)],
            );
            short = next;
            for m in 1..=t.term_months {
                let date = month_end(expenses::add_months(start, m - 1));
                if self.modifications.get(i).and_then(|x| v::parse_date(&x.start)).is_some_and(|d| date >= d) {
                    break;
                }
                let n = ((m - 1) / interval) as usize;
                let due = if n == 0 { t.payment - t.incentive } else { t.payment };
                let payment = if m % interval == 0 { due } else { Decimal::ZERO };
                let charge = due + balances[n + 1] - balances[n];
                let share = |amount: Decimal, k: i32, count: i32| {
                    round2(amount * Decimal::from(k) / Decimal::from(count))
                        - round2(amount * Decimal::from(k - 1) / Decimal::from(count))
                };
                let finance = share(charge, (m - 1) % interval + 1, interval);
                let depreciation = share(base, m, t.term_months);
                asset -= depreciation;
                liability += finance - payment;
                let through = ((m + 12) / interval).min(periods) as usize;
                let next = current_part(liability, balances[through]);
                let transfer = next - short - finance + payment;
                short = next;
                post(
                    date,
                    "Lease expense and maturity",
                    vec![
                        PostLine::debit(&interest, finance),
                        PostLine::credit(&current, finance),
                        signed(&long, transfer),
                        signed(&current, -transfer),
                        PostLine::debit(&dep, depreciation),
                        PostLine::credit(&acc, depreciation),
                    ],
                );
                plan.schedule.push(
                    json!({"date":date.to_string(),"payment":payment,"interest":finance,"depreciation":depreciation,
                    "liability":liability,"current":short,"non_current":liability-short,"carrying_amount":asset}),
                );
            }
        }
        Ok(plan)
    }
}

async fn enabled(st: &AppState, ctx: &CompanyCtx) -> AppResult<LedgerSettings> {
    let s = settings(st, ctx).await?;
    if s.framework.as_deref() != Some("ifrs") {
        return Err(AppError::conflict("ifrs_required", "Select full IFRS in accounting settings"));
    }
    Ok(s)
}

pub(super) async fn check_bill(st: &AppState, ctx: &CompanyCtx, d: &expenses::ExpenseData, id: Uuid) -> AppResult<()> {
    let s = enabled(st, ctx).await?;
    let data = sqlx::query_scalar("SELECT data FROM leases WHERE company_id=$1 AND id=$2")
        .bind(ctx.id)
        .bind(id)
        .fetch_optional(&st.db)
        .await?;
    validate_bill(ctx, d, id, data)?;
    role_code_for(&s.accounts, "2630")?;
    Ok(())
}

/// Hold the lease against removal until the linked purchase is visible to the remover.
pub(crate) async fn hold_lease(
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    d: &expenses::ExpenseData,
) -> AppResult<()> {
    if let Some(id) = d.lease_id {
        let data = sqlx::query_scalar("SELECT data FROM leases WHERE company_id=$1 AND id=$2 FOR SHARE")
            .bind(ctx.id)
            .bind(id)
            .fetch_optional(db)
            .await?;
        validate_bill(ctx, d, id, data)?;
    }
    Ok(())
}

fn validate_bill(ctx: &CompanyCtx, d: &expenses::ExpenseData, id: Uuid, data: Option<Vec<u8>>) -> AppResult<()> {
    let data = data.ok_or_else(|| AppError::field("lease_id", "invalid"))?;
    let l: Lease = open_doc(&ctx.dek, "leases", id, &data)?;
    if l.exemption.is_some()
        || d.capitalize
        || d.service_start.is_some()
        || d.category != "rent"
        || !d.lines.is_empty()
        || d.tax_point() < v::parse_date(&l.terms.start)
    {
        return Err(AppError::field("lease_id", "invalid"));
    }
    Ok(())
}

pub(super) async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, Lease)>> {
    let rows: Vec<(Uuid, Vec<u8>)> = sqlx::query_as("SELECT id,data FROM leases WHERE company_id=$1 ORDER BY id")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    rows.into_iter().map(|(id, data)| Ok((id, open_doc(&ctx.dek, "leases", id, &data)?))).collect()
}

pub(super) async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let s = enabled(&st, &ctx).await?;
    let seen = v::versions(&st.db, "leases", ctx.id).await?;
    let mut list = Vec::new();
    for (id, l) in load(&st, &ctx).await? {
        let mut row = json!(l);
        row["id"] = json!(id);
        row["updated_at"] = json!(seen.get(&id));
        row["plan"] = json!(l.plan(id, &s.accounts)?);
        list.push(row);
    }
    Ok(Json(list))
}

pub(super) async fn create(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut l): Input<Lease>,
) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let mut e = Errors::default();
    e.text("name", &l.name, 1, 200);
    e.finish()?;
    crate::dimensions::check_default(&st, &ctx, &l.dims, None, "dims").await?;
    l.terms.principal_maturity = true;
    let start = l.terms.validate()?;
    match l.exemption.as_deref() {
        None | Some("low_value") => {}
        Some("short_term") if l.terms.term_months <= 12 => {}
        _ => return Err(AppError::field("exemption", "invalid")),
    }
    if !l.modifications.is_empty() {
        return Err(AppError::field("modifications", "invalid"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    lock_chart(&mut tx, &ctx).await?;
    let s = enabled(&st, &ctx).await?;
    let id = Uuid::now_v7();
    let plan = l.plan(id, &s.accounts)?;
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, plan.entries.iter().map(|p| p.date).chain([start])).await?;
    sqlx::query("INSERT INTO leases (id,company_id,data) VALUES ($1,$2,$3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "leases", id, &l))
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "ledger.lease_created", json!({"lease_id":id})).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(json!({"id":id,"plan":plan}))).into_response())
}

pub(super) async fn modify(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Edit(mut t, seen): Edit<Terms>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let start = t.validate()?;
    let s = enabled(&st, &ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    v::hold_seen(&mut tx, "leases", ctx.id, id, seen).await?;
    let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM leases WHERE company_id=$1 AND id=$2 FOR UPDATE")
        .bind(ctx.id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    let mut l: Lease = open_doc(&ctx.dek, "leases", id, &data)?;
    let prev = l.modifications.last().unwrap_or(&l.terms);
    let first = prev.validate()?;
    let elapsed = (start.year() - first.year()) * 12 + start.month() as i32 - first.month() as i32;
    if l.exemption.is_some()
        || elapsed <= 0
        || elapsed >= prev.term_months
        || elapsed % prev.interval() != 0
        || l.modifications.len() >= 60
    {
        return Err(AppError::field("start", "out_of_range"));
    }
    if crate::filings::locked_until(&st.db, ctx.id).await?.is_some_and(|d| d >= start) {
        return Err(AppError::conflict("period_locked", "Remeasure after the last closed period"));
    }
    t.principal_maturity = true;
    l.modifications.push(t);
    let plan = l.plan(id, &s.accounts)?;
    sqlx::query("UPDATE leases SET data=$3, updated_at=now() WHERE company_id=$1 AND id=$2")
        .bind(ctx.id)
        .bind(id)
        .bind(seal_doc(&ctx.dek, "leases", id, &l))
        .execute(&mut *tx)
        .await?;
    ctx.audit_tx(&mut tx, "ledger.lease_modified", json!({"lease_id":id})).await?;
    tx.commit().await?;
    Ok(Json(json!(plan)))
}

/// A lease entered by mistake leaves with its entries while none of them is in a closed period and no purchase is
/// linked to it.
pub(super) async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    if crate::filings::adjusting_only(&st.db, ctx.id).await? {
        return Err(crate::filings::adjusting_entries_only("lease"));
    }
    let s = settings(&st, &ctx).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM leases WHERE company_id=$1 AND id=$2 FOR UPDATE")
        .bind(ctx.id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    let l: Lease = open_doc(&ctx.dek, "leases", id, &data)?;
    let start = l.terms.validate()?;
    let dates = l.plan(id, &s.accounts)?.entries.into_iter().map(|p| p.date);
    crate::filings::ensure_unlocked_all(&st.db, ctx.id, dates.chain([start])).await?;
    if expenses::load_range_all(&st, &ctx, None, None).await?.iter().any(|e| e.data.lease_id == Some(id)) {
        return Err(AppError::conflict("lease_in_use", "Unlink the rent purchases from this lease first"));
    }
    sqlx::query("DELETE FROM leases WHERE company_id=$1 AND id=$2").bind(ctx.id).bind(id).execute(&mut *tx).await?;
    ctx.audit_tx(&mut tx, "ledger.lease_deleted", json!({"lease_id":id})).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn postings(st: &AppState, ctx: &CompanyCtx, custom: &[CustomAccount]) -> AppResult<Vec<Posting>> {
    let mut out = Vec::new();
    for (id, l) in load(st, ctx).await? {
        let mut entries = l.plan(id, custom)?.entries;
        for line in entries.iter_mut().flat_map(|p| &mut p.lines) {
            if matches!(kind_by_code(&line.account), AccountType::Income | AccountType::Expense) {
                line.dims.clone_from(&l.dims);
            }
        }
        out.extend(entries);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_maturities() {
        let saved = json!({"name":"Office","start":"2026-01-01","term_months":24,"payment":"12544","annual_rate":"12","incentive":"12544"});
        let mut lease: Lease = serde_json::from_value(saved).unwrap();
        assert!(json!(lease).get("principal_maturity").is_none());
        let current = |l: &Lease| {
            l.plan(Uuid::nil(), &[]).unwrap().schedule[0]["current"].as_str().unwrap().parse::<Decimal>().unwrap()
        };
        assert_eq!(current(&lease), Decimal::from(-1100));
        lease.terms.principal_maturity = true;
        assert_eq!(current(&lease), Decimal::ZERO);
    }
}
