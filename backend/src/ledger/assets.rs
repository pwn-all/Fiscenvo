use super::*;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Class {
    pub name: String,
    pub intangible: bool,
    pub cost_account: String,
    pub accumulated_account: String,
    pub expense_account: String,
    pub impairment_account: String,
    pub useful_life_months: u32,
    pub method: String,
    pub rate: Option<Decimal>,
    pub total_units: Option<Decimal>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    pub date: String,
    pub amount: Decimal,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Terms {
    pub class_id: Option<Uuid>,
    pub class: Option<Class>,
    pub method: String,
    pub rate: Option<Decimal>,
    pub total_units: Option<Decimal>,
    pub production: Vec<Change>,
    pub in_use_from: Option<String>,
    pub tag: Option<String>,
    pub location: Option<String>,
    pub custodian: Option<String>,
    pub impairments: Vec<Change>,
    pub partial_disposals: Vec<Change>,
}

pub(super) async fn class(st: &AppState, ctx: &CompanyCtx, id: Option<Uuid>) -> AppResult<Option<Class>> {
    let Some(id) = id else { return Ok(None) };
    let data: Vec<u8> = sqlx::query_scalar("SELECT data FROM asset_classes WHERE company_id=$1 AND id=$2")
        .bind(ctx.id)
        .bind(id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(|| AppError::field("class_id", "invalid"))?;
    Ok(Some(open_doc(&ctx.dek, "asset_classes", id, &data)?))
}

pub(super) async fn classes(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    let rows: Vec<(Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT id,data FROM asset_classes WHERE company_id=$1 ORDER BY id")
            .bind(ctx.id)
            .fetch_all(&st.db)
            .await?;
    let mut list = Vec::new();
    for (id, data) in rows {
        let mut row = json!(open_doc::<Class>(&ctx.dek, "asset_classes", id, &data)?);
        row["id"] = json!(id);
        list.push(row);
    }
    Ok(Json(list))
}

fn check_method(e: &mut Errors, method: &str, rate: Option<Decimal>, units: Option<Decimal>) {
    match method {
        "" | "straight_line" => {}
        "declining_balance" => e.decimal("rate", rate.unwrap_or_default(), Decimal::new(1, 4), Decimal::ONE_HUNDRED, 4),
        "units_of_production" => {
            e.decimal("total_units", units.unwrap_or_default(), Decimal::new(1, 4), Decimal::from(1_000_000_000), 4)
        }
        _ => e.add("method", "invalid"),
    }
}

pub(super) async fn add_class(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(mut c): Input<Class>,
) -> AppResult<Response> {
    ctx.require(Role::Admin)?;
    let chart = Chart::load(&st, &ctx).await?;
    let mut e = Errors::default();
    e.text("name", &c.name, 1, 100);
    if !(1..=600).contains(&c.useful_life_months) {
        e.add("useful_life_months", "out_of_range");
    }
    check_method(&mut e, &c.method, c.rate, c.total_units);
    if c.impairment_account.is_empty() {
        c.impairment_account = acct::OTHER_EXPENSES.into();
    }
    for (field, code, kind, default) in [
        ("cost_account", &c.cost_account, AccountType::Asset, acct::FIXED_ASSETS),
        ("accumulated_account", &c.accumulated_account, AccountType::Asset, acct::ACCUMULATED_DEPRECIATION),
        ("expense_account", &c.expense_account, AccountType::Expense, acct::DEPRECIATION),
        ("impairment_account", &c.impairment_account, AccountType::Expense, acct::OTHER_EXPENSES),
    ] {
        if !chart.0.get(code).is_some_and(|a| a.kind == kind && (a.custom || code == default)) {
            e.add(field, "invalid");
        }
    }
    if c.cost_account == c.accumulated_account {
        e.add("accumulated_account", "invalid");
    }
    e.finish()?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO asset_classes (id,company_id,data) VALUES ($1,$2,$3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "asset_classes", id, &c))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "ledger.class_created", json!({"class_id":id})).await;
    Ok((StatusCode::CREATED, Json(json!({"id":id}))).into_response())
}

impl AssetData {
    /// `old`: the asset an edit changes or replaces.
    pub(super) async fn prepare(&mut self, st: &AppState, ctx: &CompanyCtx, old: Option<&AssetData>) -> AppResult<()> {
        self.terms.class = class(st, ctx, self.terms.class_id).await?;
        if self.useful_life_months == 0
            && let Some(c) = &self.terms.class
        {
            self.useful_life_months = c.useful_life_months;
        }
        crate::dimensions::check_default(st, ctx, &self.dims, old.map(|o| &o.dims), "dims").await
    }
}

impl Terms {
    pub(crate) fn accounts(&self) -> (&str, &str, &str, &str) {
        match &self.class {
            Some(c) => (&c.cost_account, &c.accumulated_account, &c.expense_account, &c.impairment_account),
            None => (acct::FIXED_ASSETS, acct::ACCUMULATED_DEPRECIATION, acct::DEPRECIATION, acct::OTHER_EXPENSES),
        }
    }
    fn method(&self) -> (&str, Option<Decimal>, Option<Decimal>) {
        if self.method.is_empty()
            && let Some(c) = &self.class
        {
            return (&c.method, c.rate, c.total_units);
        }
        (&self.method, self.rate, self.total_units)
    }
}

#[derive(Default)]
pub(super) struct Schedule {
    pub monthly: Vec<(Date, Decimal)>,
    pub adjustments: Vec<Posting>,
    pub invalid: Option<&'static str>,
}

impl Asset {
    pub(super) fn check_terms(&self) -> AppResult<()> {
        let t = &self.terms;
        let mut e = Errors::default();
        for (field, value) in [("tag", &t.tag), ("location", &t.location), ("custodian", &t.custodian)] {
            e.opt_text(field, value, 120);
        }
        let start = opt_date("in_use_from", &t.in_use_from)?.unwrap_or(self.acquired);
        if start < self.acquired {
            e.add("in_use_from", "out_of_range");
        }
        let (method, rate, units) = t.method();
        check_method(&mut e, method, rate, units);
        for (field, list) in [
            ("production", &t.production),
            ("impairments", &t.impairments),
            ("partial_disposals", &t.partial_disposals),
        ] {
            if list.len() > 600 {
                return Err(AppError::field(field, "too_many"));
            }
            let mut last = None;
            for x in list {
                let d = v::parse_date(&x.date).ok_or_else(|| AppError::field(field, "invalid_date"))?;
                if d < self.acquired
                    || self.disposed.is_some_and(|end| d > end)
                    || last.is_some_and(|l| l >= d)
                    || self.returned_sale().is_some_and(|(sale, back)| d >= sale && d <= back)
                    || (field == "production" && (method != "units_of_production" || d != month_end(d) || d < start))
                {
                    e.add(field, "out_of_range");
                }
                last = Some(d);
                let max = Decimal::from(1_000_000_000_000i64);
                e.decimal(
                    field,
                    x.amount,
                    if field == "impairments" { -max } else { Decimal::ZERO },
                    max,
                    if field == "production" { 4 } else { 2 },
                );
                if x.amount.is_zero() {
                    e.add(field, "out_of_range");
                }
            }
        }
        e.finish()?;
        if let Some(field) = self.schedule().invalid {
            return Err(AppError::field(field, "out_of_range"));
        }
        Ok(())
    }

    // IAS 16.55–62, IAS 36.117: carry the unimpaired balance alongside the revised depreciation base.
    pub(super) fn schedule(&self) -> Schedule {
        let t = &self.terms;
        let (cost, acc, _, imp) = t.accounts();
        let (method, rate, units) = t.method();
        let mut units = units.unwrap_or_default();
        let mut s = Schedule::default();
        let mut dates = BTreeMap::<Date, [Decimal; 5]>::new();
        let mut day = opt_day(&t.in_use_from).unwrap_or(self.acquired);
        let mut months = 0;
        for (d, x) in &self.ahead {
            // After it left the register, what its bill still adds to the cost account is a cost.
            if self.disposed.is_some_and(|end| *d > end) {
                let lines = vec![signed(imp, *x), signed(cost, -*x)];
                s.adjustments.push(entry(
                    *d,
                    "impairment",
                    self.id,
                    &self.name,
                    "Price of an asset disposed of",
                    lines,
                ));
            } else {
                dates.entry(*d).or_default()[4] += *x;
            }
        }
        while months < self.useful_life_months {
            let end = month_end(day);
            if self.disposed.is_some_and(|d| end > d) {
                break;
            }
            day = end + Duration::days(1);
            if self.returned_sale().is_some_and(|(sold, back)| sold < end && end <= back) {
                continue;
            }
            dates.entry(end).or_default()[0] = Decimal::ONE;
            months += 1;
        }
        for (index, list) in [(1, &t.production), (2, &t.impairments), (3, &t.partial_disposals)] {
            for x in list {
                if let Some(d) = v::parse_date(&x.date) {
                    if index == 1 && !dates.contains_key(&d) {
                        s.invalid = Some("production");
                    }
                    dates.entry(d).or_default()[index] = x.amount;
                }
            }
        }
        let (mut gross, mut residual, mut nbv, mut ceiling) = (self.cost, self.residual, self.cost, self.cost);
        let mut remaining = self.useful_life_months;
        let mut elapsed = [0; 2];
        let mut base = [nbv, ceiling];
        let mut term = [remaining; 2];
        for (d, [monthly, used, loss, part, added]) in dates {
            if !added.is_zero() {
                // The rest of its life carries it, as it does an impairment (IAS 16.51). What it cannot carry, its life over or
                // less left than comes off, is depreciation of the day.
                let depreciated = self.useful_life_months > 0 && remaining == 0;
                let now = if depreciated { added } else { (nbv + added).min(Decimal::ZERO) };
                if !now.is_zero() {
                    s.monthly.push((d, now));
                }
                (nbv, ceiling, gross) = (nbv + added - now, ceiling + added - now, gross + added);
                (base, term, elapsed) = ([nbv, ceiling], [remaining; 2], [0; 2]);
            }
            if !monthly.is_zero() && remaining > 0 {
                if used > units {
                    s.invalid = Some("production");
                }
                let mut charge = |balance: Decimal, i: usize| {
                    if method == "declining_balance" && elapsed[i] == 12 {
                        base[i] = balance;
                        elapsed[i] = 0;
                    }
                    elapsed[i] += 1;
                    let (opening, elapsed, term) = (base[i], elapsed[i], term[i]);
                    let left = (balance - residual).max(Decimal::ZERO);
                    if method == "units_of_production" {
                        if units <= Decimal::ZERO {
                            return Decimal::ZERO;
                        }
                        return round2(left * used.min(units) / units);
                    }
                    if remaining == 1 {
                        return left;
                    }
                    let cumulative = |amount: Decimal, n: u32| {
                        round2(amount * Decimal::from(elapsed) / Decimal::from(n))
                            - round2(amount * Decimal::from(elapsed - 1) / Decimal::from(n))
                    };
                    if method == "declining_balance" {
                        cumulative(opening * rate.unwrap_or_default() / Decimal::ONE_HUNDRED, 12).min(left)
                    } else if self.capital_vat > Decimal::ZERO || !method.is_empty() {
                        cumulative((opening - residual).max(Decimal::ZERO), term).min(left)
                    } else {
                        round2((opening - residual).max(Decimal::ZERO) / Decimal::from(term)).min(left)
                    }
                };
                let amount = charge(nbv, 0);
                ceiling -= charge(ceiling, 1);
                nbv -= amount;
                units -= used;
                remaining -= 1;
                if self.cost > self.residual {
                    s.monthly.push((d, amount));
                }
            }
            if !loss.is_zero() {
                if loss > nbv || nbv - loss > ceiling {
                    s.invalid = Some("impairments");
                }
                nbv -= loss;
                s.adjustments.push(entry(
                    d,
                    "impairment",
                    self.id,
                    &self.name,
                    "Impairment / reversal",
                    vec![signed(imp, loss), signed(acc, -loss)],
                ));
            }
            if !part.is_zero() {
                if part >= gross || part <= Decimal::ZERO {
                    s.invalid = Some("partial_disposals");
                    continue;
                }
                let removed = round2(nbv * part / gross);
                s.adjustments.push(entry(
                    d,
                    "partial_disposal",
                    self.id,
                    &self.name,
                    "Partial retirement",
                    vec![
                        PostLine::credit(cost, part),
                        PostLine::debit(acc, part - removed),
                        PostLine::debit(acct::OTHER_EXPENSES, removed),
                    ],
                ));
                ceiling -= round2(ceiling * part / gross);
                residual -= round2(residual * part / gross);
                nbv -= removed;
                gross -= part;
            }
            if !loss.is_zero() || !part.is_zero() {
                base[0] = nbv;
                term[0] = remaining;
                elapsed[0] = 0;
            }
            if !part.is_zero() {
                base[1] = ceiling;
                term[1] = remaining;
                elapsed[1] = 0;
            }
        }
        s
    }
}

#[derive(Default, Serialize)]
struct Roll {
    name: String,
    opening: Decimal,
    additions: Decimal,
    disposals: Decimal,
    depreciation: Decimal,
    impairment: Decimal,
    closing: Decimal,
}

pub(super) async fn roll_forward(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Query(mut q): Query<ReportQuery>,
) -> AppResult<Response> {
    q.basis = Some(Basis::Accrual);
    let r = report_ctx(&st, &ctx, &q).await?;
    let assets = register(&r.sources);
    let mut rows: BTreeMap<Option<Uuid>, Roll> = BTreeMap::new();
    for a in assets.iter().filter(|a| a.acquired <= r.to) {
        let row = rows.entry(a.terms.class_id).or_default();
        row.name = a.terms.class.as_ref().map_or_else(|| "Default".into(), |c| c.name.clone());
        let (cost, acc, ..) = a.terms.accounts();
        for p in r.postings.iter().filter(|p| p.source_id == Some(a.id) && p.date <= r.to) {
            let change: Decimal =
                p.lines.iter().filter(|l| l.account == cost || l.account == acc).map(|l| l.debit - l.credit).sum();
            if p.date < r.from {
                row.opening += change;
            } else {
                match p.source {
                    "depreciation" => row.depreciation -= change,
                    "impairment" => row.impairment -= change,
                    "disposal" | "partial_disposal" => row.disposals -= change,
                    _ => row.additions += change,
                }
            }
            row.closing += change;
        }
    }
    if let Some(fmt) = q.format.filter(|f| f != "json") {
        let header = ["Class", "Opening", "Additions", "Disposals", "Depreciation", "Impairment", "Closing"]
            .map(String::from)
            .to_vec();
        let data = rows
            .values()
            .map(|r| {
                vec![
                    r.name.clone(),
                    r.opening.to_string(),
                    r.additions.to_string(),
                    r.disposals.to_string(),
                    r.depreciation.to_string(),
                    r.impairment.to_string(),
                    r.closing.to_string(),
                ]
            })
            .collect();
        return crate::io::table(
            &fmt,
            "fixed-assets",
            "Fixed asset roll-forward",
            vec![format!("{} to {}", r.from, r.to)],
            header,
            data,
        )
        .await;
    }
    Ok(Json(json!({"from":r.from.to_string(),"to":r.to.to_string(),"rows":rows.into_iter().map(|(id,r)|{let mut v=json!(r);v["class_id"]=json!(id);v}).collect::<Vec<_>>()})).into_response())
}
