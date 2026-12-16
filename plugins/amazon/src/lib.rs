//! Amazon.ae: shipped orders of a seller on the UAE marketplace become draft invoices in Fiscenvo
//! (docs/plugins/amazon.md).
//!
//! Every hour, and on the Sync button, it asks the Selling Partner API (Orders v2026-01-01,
//! `searchOrders`, EU endpoint) for orders updated since the last run that are shipped or cancelled,
//! and books each once (`fiscenvo-sales`). The seller's own private app authorises it: a Login with
//! Amazon refresh token, client id and client secret, exchanged for an access token on every run (none
//! is stored). A rate-limited answer (429) ends the run; the next one continues where it stopped.

use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use fiscenvo_sales::{
    Action, Book, Config, FollowUp, Live, MAX_WRITES, Order, Sale, Tally, dubai_date, dubai_midnight, fils,
};
use serde_json::{Value, json};

/// Amazon.ae.
const MARKETPLACE: &str = "A2VIGQ35RCS4UG";
const LWA: &str = "https://api.amazon.com/auth/o2/token";
const ORDERS: &str = "https://sellingpartnerapi-eu.amazon.com/orders/2026-01-01/orders";
/// `searchOrders` allows a burst of 20 requests, then one every three minutes: a few pages an hour.
const PAGES: u32 = 5;
const USER_AGENT: &str = "Fiscenvo-Amazon-plugin/1.0 (Language=Rust)";

/// Percent-encoding of a query or form value (RFC 3986 unreserved characters kept).
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&")
}

/// Shipped and cancelled Amazon.ae orders updated at or after `after`; `page` continues a search.
fn search_url(after: &str, page: Option<&str>) -> String {
    let mut url = format!(
        "{ORDERS}?lastUpdatedAfter={}&marketplaceIds={MARKETPLACE}&fulfillmentStatuses=SHIPPED,CANCELLED\
         &includedData=PROCEEDS,FULFILLMENT&maxResultsPerPage=100",
        enc(after)
    );
    if let Some(p) = page {
        url.push_str(&format!("&paginationToken={}", enc(p)));
    }
    url
}

/// The first error of an SP-API error list (`{ errors: [{ code, message }] }`).
fn error_of(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let e = &v["errors"][0];
    let text: String = format!("{} {}", e["code"].as_str().unwrap_or(""), e["message"].as_str().unwrap_or(""))
        .chars()
        .take(300)
        .collect();
    text.trim().to_string()
}

/// An order as `searchOrders` returns it with `includedData=PROCEEDS,FULFILLMENT`. An item's
/// `proceedsTotal` is what the buyer paid for it: VAT, delivery, gift wrap and discounts included (when
/// Amazon shows tax separately the ITEM part is without it and TAX is added; otherwise ITEM includes it).
fn parse(v: &Value) -> Result<Order, String> {
    let id = v["orderId"].as_str().filter(|s| !s.is_empty()).ok_or("Amazon sent an order without an id")?.to_string();
    let label = format!("Amazon.ae order {id}");
    let created = v["createdTime"].as_str().unwrap_or_default().to_string();
    let date = dubai_date(&created).ok_or(format!("{label} has no valid date"))?;
    let mut review = None;
    let mut lines = Vec::new();
    for item in v["orderItems"].as_array().into_iter().flatten() {
        let proceeds = &item["proceeds"];
        let total = &proceeds["proceedsTotal"];
        let quantity = item["quantityOrdered"].as_u64().unwrap_or_default() as u32;
        let Some(paid) = fils(&total["amount"]) else {
            review = Some("Amazon sent no amount for one of its items".to_string());
            continue;
        };
        if quantity == 0 && paid == 0 {
            continue; // an item that was not sold
        }
        match total["currencyCode"].as_str() {
            Some("AED") if paid >= 0 => {}
            Some("AED") => review = Some("an item has a negative amount".into()),
            other => review = Some(format!("an item is in {}, not AED", other.unwrap_or("no currency"))),
        }
        let taxed = proceeds["breakdowns"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|b| b["type"] == "TAX" && fils(&b["subtotal"]["amount"]).unwrap_or_default() > 0);
        let title = item["product"]["title"].as_str().unwrap_or("Item");
        let description = match item["product"]["sellerSku"].as_str() {
            Some(sku) if !sku.is_empty() => format!("{title} (SKU {sku})"),
            _ => title.to_string(),
        };
        // shortcut: no HS codes from Amazon, every item takes the default; upgrade to a SKU → HS map
        // if sellers mix goods with different codes.
        lines.push(Sale { description, quantity, paid, goods: true, taxed, ..Default::default() });
    }
    let paid = lines.iter().map(|l| l.paid).sum();
    let (action, follow_ups) = match v["fulfillment"]["fulfillmentStatus"].as_str().unwrap_or_default() {
        "SHIPPED" => (review.map_or(Action::Book, Action::Review), Vec::new()),
        "CANCELLED" => {
            let what = format!("{label} was cancelled after it was booked");
            (Action::Skip, vec![FollowUp { key: "cancelled".into(), what, amount: None }])
        }
        _ => (Action::Wait, Vec::new()),
    };
    // shortcut: Amazon.ae delivers in the UAE, so no export is assumed; telling exports apart needs the
    // RECIPIENT data, behind a restricted (PII) role.
    Ok(Order { id, label, created, date, action, export: false, delivery_emirate: None, lines, paid, follow_ups })
}

/// Where the next search starts and the page in progress.
fn cursor(after: &str, page: Option<&str>, next: &str) -> Value {
    json!({ "after": after, "page": page, "next": next })
}

// ---------------------------------------------------------------------------
// Host calls
// ---------------------------------------------------------------------------

fn secret(key: &str) -> Option<String> {
    fiscenvo::secret(key).ok().flatten().filter(|s| !s.is_empty())
}

/// A Login with Amazon access token (an hour) from the refresh token.
fn token() -> Result<String, String> {
    let (Some(id), Some(key), Some(refresh)) = (secret("client_id"), secret("client_secret"), secret("refresh_token"))
    else {
        return Err("Set the LWA client ID, client secret and refresh token in this plugin's settings".into());
    };
    let body = form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", &refresh),
        ("client_id", &id),
        ("client_secret", &key),
    ]);
    let headers = [("content-type", "application/x-www-form-urlencoded;charset=UTF-8"), ("accept", "application/json")];
    let r = fiscenvo::http("POST", LWA, &headers, Some(&body)).map_err(|e| format!("Login with Amazon: {e}"))?;
    let v = r.json().unwrap_or_default();
    match v["access_token"].as_str() {
        Some(t) if r.status == 200 => Ok(t.to_string()),
        // Only the error code: the description could echo what was sent.
        _ => Err(format!(
            "Login with Amazon refused the credentials ({} {})",
            r.status,
            v["error"].as_str().unwrap_or("")
        )),
    }
}

fn run(book: &mut Book, t: &mut Tally) -> Result<(), String> {
    let cfg = Config::load()?;
    let customer = fiscenvo_sales::customer_id(&mut Live, &cfg.customer)?;
    book.resume_reviews(&mut Live, &customer, t)?;
    let token = token()?;
    let c = book.cursor.clone();
    let mut after = c["after"].as_str().map(str::to_string).or_else(|| dubai_midnight(&cfg.start)).unwrap_or_default();
    let mut page = c["page"].as_str().map(str::to_string);
    // The newest update time seen: where the next search starts once every page is done.
    let mut next = c["next"].as_str().unwrap_or_default().to_string();
    let headers = [("x-amz-access-token", token.as_str()), ("accept", "application/json"), ("user-agent", USER_AGENT)];
    for _ in 0..PAGES {
        let r = fiscenvo::http("GET", &search_url(&after, page.as_deref()), &headers, None)
            .map_err(|e| format!("Amazon: {e}"))?;
        match r.status {
            200 => {}
            429 => return Err("Amazon's rate limit was reached: the next run continues".into()),
            // A page token lasts 24 hours: start the same search again (booked orders are skipped).
            400 if page.is_some() => {
                page = None;
                book.cursor = cursor(&after, None, &next);
                continue;
            }
            401 | 403 => {
                return Err(format!(
                    "Amazon refused access ({}): check the app's Orders role and the refresh token",
                    r.status
                ));
            }
            s => return Err(format!("Amazon answered {s}: {}", error_of(&r.body))),
        }
        let v = r.json().map_err(|e| format!("Amazon: {e}"))?;
        // Saved with each order: a stopped run reads this page again.
        book.cursor = cursor(&after, page.as_deref(), &next);
        for o in v["orders"].as_array().into_iter().flatten() {
            book.post(&mut Live, &cfg, &customer, &parse(o)?, t)?;
            next = next.max(o["lastUpdatedTime"].as_str().unwrap_or_default().to_string());
            if t.writes >= MAX_WRITES {
                return Ok(());
            }
        }
        next = next.max(v["lastUpdatedBefore"].as_str().unwrap_or_default().to_string());
        match v["pagination"]["nextToken"].as_str() {
            Some(token) => page = Some(token.to_string()),
            None => {
                if !next.is_empty() {
                    after = next.clone();
                }
                book.cursor = cursor(&after, None, &next);
                return Ok(());
            }
        }
        book.cursor = cursor(&after, page.as_deref(), &next);
    }
    Ok(())
}

fn sync() -> Result<String, String> {
    fiscenvo_sales::sync(run)
}

#[plugin_fn]
pub fn action(Json(_input): Json<Value>) -> FnResult<Json<Value>> {
    Ok(Json(json!({ "message": sync().unwrap_or_else(|status| status) })))
}

#[plugin_fn]
pub fn on_schedule(Json(_input): Json<Value>) -> FnResult<()> {
    sync().map_err(extism_pdk::Error::msg)?;
    Ok(())
}

#[plugin_fn]
pub fn widget(Json(_input): Json<Value>) -> FnResult<Json<Value>> {
    let book = Book::load(&mut Live).unwrap_or_default();
    Ok(Json(json!({ "value": book.booked, "caption": book.status })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_encoded() {
        assert_eq!(enc("Atzr|IwEB+x/y=="), "Atzr%7CIwEB%2Bx%2Fy%3D%3D");
        assert_eq!(
            form(&[("grant_type", "refresh_token"), ("refresh_token", "Atzr|a b")]),
            "grant_type=refresh_token&refresh_token=Atzr%7Ca%20b"
        );
        assert_eq!(
            search_url("2026-11-30T20:00:00Z", None),
            "https://sellingpartnerapi-eu.amazon.com/orders/2026-01-01/orders?lastUpdatedAfter=2026-11-30T20%3A00%3A00Z\
             &marketplaceIds=A2VIGQ35RCS4UG&fulfillmentStatuses=SHIPPED,CANCELLED&includedData=PROCEEDS,FULFILLMENT\
             &maxResultsPerPage=100"
        );
        assert!(search_url("x", Some("2YgY+W5=")).ends_with("&paginationToken=2YgY%2BW5%3D"));
        assert_eq!(
            error_of(r#"{"errors":[{"code":"InvalidInput","message":"Invalid paginationToken"}]}"#),
            "InvalidInput Invalid paginationToken"
        );
        assert_eq!(error_of("<html>"), "");
    }

    fn money(amount: &str) -> Value {
        json!({ "amount": amount, "currencyCode": "AED" })
    }

    /// An order shaped as the searchOrders example of the official model (orders_2026-01-01.json),
    /// in AED: one item with tax shown separately, one with tax inside the ITEM amount.
    fn order() -> Value {
        json!({
            "orderId": "407-1234567-1234567",
            "createdTime": "2026-12-05T10:30:00Z", "lastUpdatedTime": "2026-12-06T14:45:00Z",
            "salesChannel": { "channelName": "AMAZON", "marketplaceId": "A2VIGQ35RCS4UG", "marketplaceName": "Amazon.ae" },
            "fulfillment": { "fulfillmentStatus": "SHIPPED", "fulfilledBy": "AMAZON" },
            "orderItems": [
                { "orderItemId": "12345678901234", "quantityOrdered": 2,
                  "product": { "asin": "B08N5WRWNW", "title": "Echo Dot", "sellerSku": "ECHO-DOT-4" },
                  "proceeds": { "proceedsTotal": money("210.00"), "breakdowns": [
                      { "type": "ITEM", "subtotal": money("200.00") },
                      { "type": "TAX", "subtotal": money("10.00"), "detailedBreakdowns": [{ "subtype": "ITEM", "value": money("10.00") }] }
                  ]}},
                { "orderItemId": "12345678901235", "quantityOrdered": 1,
                  "product": { "asin": "B07XJ8C8F5", "title": "Fire TV Stick", "sellerSku": "" },
                  "proceeds": { "proceedsTotal": money("49.99"), "breakdowns": [{ "type": "ITEM", "subtotal": money("49.99") }] }},
                { "orderItemId": "12345678901236", "quantityOrdered": 0, "product": { "title": "Gone" },
                  "proceeds": { "proceedsTotal": money("0.00") }}
            ]
        })
    }

    #[test]
    fn parses_a_shipped_order() {
        let o = parse(&order()).unwrap();
        assert_eq!(
            (o.id.as_str(), o.label.as_str(), o.date.as_str()),
            ("407-1234567-1234567", "Amazon.ae order 407-1234567-1234567", "2026-12-05")
        );
        assert_eq!(o.action, Action::Book);
        assert_eq!(o.lines.len(), 2, "an item with nothing sold is left out");
        assert_eq!((o.lines[0].paid, o.lines[0].quantity, o.lines[0].taxed), (21000, 2, true));
        assert_eq!(o.lines[0].description, "Echo Dot (SKU ECHO-DOT-4)");
        assert_eq!(
            (o.lines[1].paid, o.lines[1].taxed, o.lines[1].description.as_str()),
            (4999, false, "Fire TV Stick")
        );
        assert!(o.lines.iter().all(|l| l.goods && l.hs_code.is_none()));
        assert_eq!(o.paid, 25999);

        // Both prices include VAT: the draft's nets and the host's 5% total what the buyer paid.
        let cfg = Config {
            customer: "x".into(),
            start: "2026-12-01".into(),
            hs_code: Some("85176200".into()),
            vat_registered: true,
            issue: false,
        };
        let lines = fiscenvo_sales::draft_lines(&o, &cfg).unwrap();
        assert_eq!(
            (lines[0]["unit_price"].as_str(), lines[1]["unit_price"].as_str()),
            (Some("100.0000"), Some("47.6100"))
        );
        assert_eq!(lines[0]["hs_code"], "85176200");
    }

    #[test]
    fn statuses_and_reviews() {
        let with = |f: &dyn Fn(&mut Value)| {
            let mut v = order();
            f(&mut v);
            parse(&v).unwrap()
        };
        let cancelled = with(&|v| v["fulfillment"]["fulfillmentStatus"] = json!("CANCELLED"));
        assert_eq!(cancelled.action, Action::Skip);
        assert_eq!((cancelled.follow_ups[0].key.as_str(), cancelled.follow_ups[0].amount), ("cancelled", None));
        assert_eq!(with(&|v| v["fulfillment"]["fulfillmentStatus"] = json!("UNSHIPPED")).action, Action::Wait);
        let missing = with(&|v| v["orderItems"][0]["proceeds"] = json!(null));
        assert!(matches!(missing.action, Action::Review(w) if w.contains("no amount")));
        let usd = with(&|v| v["orderItems"][1]["proceeds"]["proceedsTotal"]["currencyCode"] = json!("USD"));
        assert!(matches!(usd.action, Action::Review(w) if w.contains("USD")));
        assert!(parse(&json!({ "createdTime": "2026-12-05T10:30:00Z" })).is_err());
    }

    #[test]
    fn cursor_keeps_the_page_in_progress() {
        assert_eq!(cursor("a", Some("p"), "n"), json!({ "after": "a", "page": "p", "next": "n" }));
        assert!(cursor("a", None, "")["page"].is_null());
    }
}
