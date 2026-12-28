//! Price lists (B153, docs/ITEMS.md "Price lists"): named lists of a percent markup or markdown of the catalogue price
//! and per-item prices with quantity breaks, in one currency, valid between dates. A customer or a POS register is
//! assigned a list; `price_for` gives the price an item sells at to them for a quantity on a day, which the editors of
//! quotes, orders, invoices and recurring templates and the point of sale use. Issued documents keep their prices.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::items::Item;
use crate::registry::Rotated;
use crate::validate::{self as v, Errors, Input};
use crate::{AppState, rfc3339};

pub const ROTATED: &[Rotated] = &[Rotated {
    column: "price_lists.data",
    aad: "price_lists",
    select: "SELECT id, data FROM price_lists WHERE company_id = $1",
    update: "UPDATE price_lists SET data = $2 WHERE id = $1",
}];

/// A price list as people edit it (sealed in `price_lists.data`).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PriceListData {
    pub name: String,
    /// The currency of its prices; it prices documents in this currency only.
    pub currency: String,
    /// A markup (positive) or markdown (negative) of the catalogue price in percent, for items priced in its currency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<Decimal>,
    /// Prices of single items: the one with the largest `min_quantity` not above the quantity sold wins over `percent`.
    pub items: Vec<PriceBreak>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_to: Option<String>,
    pub archived: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PriceBreak {
    pub item_id: Uuid,
    pub min_quantity: Decimal,
    /// Per unit, excluding VAT, in the list's currency.
    pub price: Decimal,
}

#[derive(Serialize, Clone, Debug)]
pub struct PriceList {
    pub id: Uuid,
    #[serde(flatten)]
    pub data: PriceListData,
    pub created_at: String,
    pub updated_at: String,
}

impl PriceListData {
    fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        self.currency = self.currency.trim().to_ascii_uppercase();
        if self.currency.is_empty() {
            self.currency = "AED".into();
        }
        for d in [&mut self.valid_from, &mut self.valid_to] {
            *d = d.take().map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
        }
        self.items.sort_by_key(|a| (a.item_id, a.min_quantity));
    }

    fn validate(&self, items: &[Item]) -> AppResult<()> {
        let mut e = Errors::default();
        e.text("name", &self.name, 1, 100);
        if !v::is_currency(&self.currency) {
            e.add("currency", "invalid");
        }
        if let Some(p) = self.percent {
            e.decimal("percent", p, Decimal::from(-100), Decimal::from(1000), 2);
        }
        let (from, to) = (self.valid_from.as_deref().map(v::parse_date), self.valid_to.as_deref().map(v::parse_date));
        if from == Some(None) {
            e.add("valid_from", "invalid_date");
        }
        if to == Some(None) {
            e.add("valid_to", "invalid_date");
        }
        if let (Some(Some(f)), Some(Some(t))) = (from, to) {
            if t < f {
                e.add("valid_to", "out_of_range");
            }
        }
        if self.items.len() > 2000 {
            e.add("items", "too_long");
        }
        let max = Decimal::from(1_000_000_000);
        for (i, b) in self.items.iter().enumerate() {
            if !items.iter().any(|x| x.id == b.item_id) {
                e.add(format!("items.{i}.item_id"), "invalid");
            }
            e.decimal(&format!("items.{i}.min_quantity"), b.min_quantity, Decimal::ZERO, max, 4);
            e.decimal(&format!("items.{i}.price"), b.price, Decimal::ZERO, max, 4);
            if i > 0 && self.items[i - 1].item_id == b.item_id && self.items[i - 1].min_quantity == b.min_quantity {
                e.add(format!("items.{i}.min_quantity"), "duplicate");
            }
        }
        e.finish()
    }

    /// In force on `day`: not archived, within its dates.
    pub fn valid_on(&self, day: Date) -> bool {
        let date = |d: &Option<String>| d.as_deref().and_then(v::parse_date);
        !self.archived
            && date(&self.valid_from).is_none_or(|f| f <= day)
            && date(&self.valid_to).is_none_or(|t| day <= t)
    }

    /// `item`'s prices on this list, each from the quantity it starts at, as a till without the network needs them
    /// (`price`, the largest quantity reached): the percent's from none, then its own.
    pub fn steps(&self, item: &Item) -> Vec<PriceBreak> {
        let base = self.percent_price(item).map(|price| PriceBreak { item_id: item.id, price, ..Default::default() });
        base.into_iter().chain(self.items.iter().filter(|b| b.item_id == item.id).cloned()).collect()
    }

    fn percent_price(&self, item: &Item) -> Option<Decimal> {
        let p = self.percent.filter(|_| item.data.currency == self.currency)?;
        let price = item.data.price * (Decimal::ONE_HUNDRED + p) / Decimal::ONE_HUNDRED;
        Some(price.round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero).normalize())
    }

    /// What `item` sells at on this list for `quantity` on `day`, in the list's currency: its own price for the largest
    /// quantity break reached, else the catalogue price with the list's percent (an item priced in the list's currency
    /// only); `None` when the list does not price it then.
    pub fn price(&self, item: &Item, quantity: Decimal, day: Date) -> Option<Decimal> {
        if !self.valid_on(day) {
            return None;
        }
        let own = self.items.iter().filter(|b| b.item_id == item.id && b.min_quantity <= quantity.abs());
        if let Some(b) = own.max_by_key(|b| b.min_quantity) {
            return Some(b.price);
        }
        self.percent_price(item)
    }
}

fn decode(ctx: &CompanyCtx, r: &sqlx::postgres::PgRow) -> AppResult<PriceList> {
    let id: Uuid = r.get("id");
    Ok(PriceList {
        id,
        data: open_doc(&ctx.dek, "price_lists", id, r.get::<Vec<u8>, _>("data").as_slice())?,
        created_at: rfc3339(r.get::<OffsetDateTime, _>("created_at")),
        updated_at: rfc3339(r.get::<OffsetDateTime, _>("updated_at")),
    })
}

pub async fn load_all(st: &AppState, ctx: &CompanyCtx) -> AppResult<Vec<PriceList>> {
    let rows = sqlx::query("SELECT id, data, created_at, updated_at FROM price_lists WHERE company_id = $1")
        .bind(ctx.id)
        .fetch_all(&st.db)
        .await?;
    let mut out = rows.iter().map(|r| decode(ctx, r)).collect::<AppResult<Vec<_>>>()?;
    out.sort_by_key(|l| l.data.name.to_lowercase());
    Ok(out)
}

/// `422 <field>: invalid` unless `id` is one of the company's price lists.
pub async fn check_list(st: &AppState, ctx: &CompanyCtx, id: Option<Uuid>, field: &str) -> AppResult<()> {
    let Some(id) = id else { return Ok(()) };
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM price_lists WHERE id = $1 AND company_id = $2)")
            .bind(id)
            .bind(ctx.id)
            .fetch_one(&st.db)
            .await?;
    if exists { Ok(()) } else { Err(AppError::field(field, "invalid")) }
}

/// The price an item sells at from list `list` (a customer's, else a register's) for `quantity` on `day`, with the
/// currency it is in and the list that priced it; the catalogue's price and currency when no list prices it.
pub fn price_for<'a>(
    lists: &'a [PriceList],
    list: Option<Uuid>,
    item: &Item,
    quantity: Decimal,
    day: Date,
) -> (Decimal, String, Option<&'a PriceList>) {
    let found = list.and_then(|id| lists.iter().find(|l| l.id == id));
    match found.and_then(|l| Some((l.data.price(item, quantity, day)?, l))) {
        Some((price, l)) => (price, l.data.currency.clone(), Some(l)),
        None => (item.data.price, item.data.currency.clone(), None),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/price-lists", get(list).post(create))
        .route("/api/companies/{cid}/price-lists/{id}", get(read).put(update).delete(remove))
        .route("/api/companies/{cid}/items/{id}/price", get(item_price))
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<PriceList>>> {
    Ok(Json(load_all(&st, &ctx).await?))
}

async fn one(st: &AppState, ctx: &CompanyCtx, id: Uuid) -> AppResult<PriceList> {
    let r = sqlx::query("SELECT id, data, created_at, updated_at FROM price_lists WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    decode(ctx, &r)
}

async fn read(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<PriceList>> {
    Ok(Json(one(&st, &ctx, id).await?))
}

async fn checked(st: &AppState, ctx: &CompanyCtx, mut d: PriceListData) -> AppResult<PriceListData> {
    ctx.require(Role::Accountant)?;
    d.normalize();
    d.validate(&crate::items::load_items(st, ctx).await?)?;
    Ok(d)
}

async fn create(State(st): State<AppState>, ctx: CompanyCtx, Input(d): Input<PriceListData>) -> AppResult<Response> {
    let d = checked(&st, &ctx, d).await?;
    let id = Uuid::now_v7();
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO price_lists (id, company_id, data) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "price_lists", id, &d))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "price_list.created", json!({ "price_list_id": id })).await;
    Ok((StatusCode::CREATED, Json(one(&st, &ctx, id).await?)).into_response())
}

async fn update(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Input(d): Input<PriceListData>,
) -> AppResult<Json<PriceList>> {
    let d = checked(&st, &ctx, d).await?;
    let mut tx = ctx.begin(&st.db).await?;
    let done = sqlx::query("UPDATE price_lists SET data = $3, updated_at = now() WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "price_lists", id, &d))
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    tx.commit().await?;
    ctx.audit(&st.db, "price_list.updated", json!({ "price_list_id": id })).await;
    Ok(Json(one(&st, &ctx, id).await?))
}

/// Deletes a list no customer or register uses (`409 in_use`; archive it instead). A customer in the trash still uses it:
/// restored, it would come back without its prices.
async fn remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let mut used = crate::pos::uses_price_list(&st, &ctx, id).await?;
    let customers: Vec<(Uuid, Vec<u8>)> =
        sqlx::query_as("SELECT id, data FROM customers WHERE company_id = $1").bind(ctx.id).fetch_all(&st.db).await?;
    for (c, sealed) in customers {
        let data: crate::customers::CustomerData = open_doc(&ctx.dek, "customers", c, &sealed)?;
        used |= data.price_list_id == Some(id);
    }
    if used {
        return Err(AppError::conflict(
            "in_use",
            "Customers (also in the trash) or registers use this price list: archive it instead",
        ));
    }
    let done = sqlx::query("DELETE FROM price_lists WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "price_list.deleted", json!({ "price_list_id": id })).await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PriceQuery {
    customer: Option<Uuid>,
    quantity: Option<Decimal>,
    date: Option<String>,
}

/// `GET /items/:id/price?customer&quantity&date`: what the item sells at to that customer (its price list), for that
/// quantity on that day (default 1, today): `{ price, currency, list: { id, name } | null }`.
async fn item_price(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<PriceQuery>,
) -> AppResult<Json<Value>> {
    let item = crate::items::load_item(&st, &ctx, id).await?;
    let day = match q.date.as_deref() {
        Some(d) => v::parse_date(d).ok_or_else(|| AppError::field("date", "invalid_date"))?,
        None => crate::invoices::today(),
    };
    let list = match q.customer {
        Some(c) => {
            crate::customers::load(&st.db, &ctx, c)
                .await
                .map_err(|_| AppError::field("customer", "invalid"))?
                .data
                .price_list_id
        }
        None => None,
    };
    let lists = load_all(&st, &ctx).await?;
    let (price, currency, by) = price_for(&lists, list, &item, q.quantity.unwrap_or(Decimal::ONE), day);
    Ok(Json(
        json!({ "price": price, "currency": currency, "list": by.map(|l| json!({ "id": l.id, "name": l.data.name })) }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn item(price: &str) -> Item {
        let data = crate::items::ItemData { price: d(price), currency: "AED".into(), ..Default::default() };
        Item { id: Uuid::from_u128(7), data, created_at: String::new(), updated_at: String::new() }
    }

    #[test]
    fn a_trade_list_takes_its_percent_and_its_breaks_win() {
        let day = Date::from_calendar_date(2027, time::Month::March, 1).unwrap();
        let mut trade = PriceListData {
            name: "Trade".into(),
            currency: "AED".into(),
            percent: Some(d("-10")),
            ..Default::default()
        };
        assert_eq!(trade.price(&item("100"), d("1"), day), Some(d("90")), "Wholesale -10%: 90 for a 100 item");
        trade.items = vec![
            PriceBreak { item_id: Uuid::from_u128(7), min_quantity: d("10"), price: d("88") },
            PriceBreak { item_id: Uuid::from_u128(7), min_quantity: d("50"), price: d("85") },
        ];
        // The boundary: 9.9999 units take the percent, 10 the first break, 49.9999 still it, 50 the next.
        let at = |q: &str| trade.price(&item("100"), d(q), day);
        assert_eq!(
            (at("9.9999"), at("10"), at("49.9999"), at("50")),
            (Some(d("90")), Some(d("88")), Some(d("88")), Some(d("85")))
        );
        // A markup rounds to the 4 decimals of a unit price; another currency's item is not marked up.
        let markup = PriceListData { percent: Some(d("12.5")), currency: "AED".into(), ..Default::default() };
        assert_eq!(markup.price(&item("33.333"), d("1"), day), Some(d("37.4996")));
        let usd = PriceListData { percent: Some(d("-10")), currency: "USD".into(), ..Default::default() };
        assert_eq!(usd.price(&item("100"), d("1"), day), None);
        // What a till without the network is given: the percent's price from no quantity on, then each break.
        let steps =
            |l: &PriceListData| l.steps(&item("100")).iter().map(|b| (b.min_quantity, b.price)).collect::<Vec<_>>();
        assert_eq!(steps(&trade), [(d("0"), d("90")), (d("10"), d("88")), (d("50"), d("85"))]);
        assert_eq!(steps(&PriceListData { percent: None, ..trade.clone() }), [(d("10"), d("88")), (d("50"), d("85"))]);
        // Valid from 1 March to 31 March: the day before and the day after fall back to the catalogue.
        trade.valid_from = Some("2027-03-01".into());
        trade.valid_to = Some("2027-03-31".into());
        let on = |y: i32, m: time::Month, dd: u8| {
            trade.price(&item("100"), d("1"), Date::from_calendar_date(y, m, dd).unwrap())
        };
        assert_eq!(on(2027, time::Month::February, 28), None);
        assert_eq!(on(2027, time::Month::March, 31), Some(d("90")));
        assert_eq!(on(2027, time::Month::April, 1), None);
    }
}
