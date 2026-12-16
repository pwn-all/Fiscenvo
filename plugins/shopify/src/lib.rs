//! Shopify: paid orders of one shop become draft invoices in Fiscenvo (docs/plugins/shopify.md).
//!
//! - every 30 minutes, and on the Sync button, it asks the Admin GraphQL API for orders updated since
//!   the last one it handled (paid, partially refunded or refunded) and books each once
//!   (`fiscenvo-sales`: draft invoice, optional issue, a draft credit note per refund);
//! - an optional `orders/paid` webhook, verified with `X-Shopify-Hmac-Sha256`, starts the same sync at
//!   once (the body itself is not used);
//! - a dashboard widget shows the drafts made and how the last run went.
//!
//! Auth: a Dev Dashboard app installed on the shop (client credentials grant, a token per run), or the
//! Admin API access token of an app created in the Shopify admin before 2026.

use base64::Engine;
use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use fiscenvo_sales::{
    Action, Book, Config, FollowUp, Host, Live, MAX_WRITES, Order, Sale, Tally, aed, dubai_date, dubai_midnight, fils,
    hs_code,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};

const API_VERSION: &str = "2026-10";
/// Orders per request and lines per order: the query's cost stays under Shopify's 1,000 points.
const PAGE: u32 = 3;
const LINES: u32 = 20;
/// Requests per run (the host allows 20 per call; one is the token).
const PAGES: u32 = 15;

const QUERY: &str = r#"query Orders($q: String!, $after: String) {
  orders(first: PAGE, after: $after, query: $q, sortKey: UPDATED_AT) {
    pageInfo { hasNextPage endCursor }
    nodes {
      legacyResourceId name createdAt updatedAt processedAt cancelledAt test currencyCode taxesIncluded
      displayFinancialStatus
      totalPriceSet { shopMoney { amount } }
      totalTipReceivedSet { shopMoney { amount } }
      shippingAddress { countryCodeV2 provinceCode province }
      lineItems(first: LINES) {
        pageInfo { hasNextPage }
        nodes {
          name sku quantity requiresShipping isGiftCard
          originalTotalSet { shopMoney { amount } }
          discountAllocations { allocatedAmountSet { shopMoney { amount } } }
          taxLines { rate priceSet { shopMoney { amount } } }
          variant { inventoryItem { harmonizedSystemCode } }
        }
      }
      shippingLines(first: 5) {
        nodes { title discountedPriceSet { shopMoney { amount } } taxLines { rate priceSet { shopMoney { amount } } } }
      }
      refunds { legacyResourceId createdAt totalRefundedSet { shopMoney { amount } } }
    }
  }
}"#;

/// `your-store.myshopify.com` from what a person may paste (`https://Your-Store.myshopify.com/`).
fn shop_host(raw: &str) -> Option<String> {
    let h = raw.trim().to_ascii_lowercase();
    let h = h.trim_start_matches("https://").trim_end_matches('/');
    let handle = h.strip_suffix(".myshopify.com")?;
    let ok = !handle.is_empty() && handle.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then(|| h.to_string())
}

/// Orders changed since `since` that were paid at some point (refunded ones too, for their refunds).
fn search(since: &str) -> String {
    format!(
        "updated_at:>='{since}' AND (financial_status:paid OR financial_status:partially_refunded OR financial_status:refunded)"
    )
}

/// The GraphQL request body for one page.
fn request(q: &str, after: Option<&str>) -> String {
    let query = QUERY.replace("PAGE", &PAGE.to_string()).replace("LINES", &LINES.to_string());
    json!({ "query": query, "variables": { "q": q, "after": after } }).to_string()
}

fn money(set: &Value) -> Option<i64> {
    fils(&set["shopMoney"]["amount"])
}

/// An id Shopify sends as a string or a number.
fn id_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// VAT charged on a line (fils) and a rate that is not the UAE's 5%, if any.
fn vat(tax_lines: &Value) -> (i64, Option<f64>) {
    let mut sum = 0;
    let mut other = None;
    for t in tax_lines.as_array().into_iter().flatten() {
        let amount = money(&t["priceSet"]).unwrap_or_default();
        if amount == 0 {
            continue;
        }
        let rate = t["rate"].as_f64().unwrap_or_default();
        if (rate - 0.05).abs() > 1e-6 {
            other = Some(rate);
        }
        sum += amount;
    }
    (sum, other)
}

/// A Shopify order (a node of the query above) as Fiscenvo books it. Amounts are in the shop's
/// currency (`shopMoney`), which must be AED: the invoice is in AED.
fn parse(n: &Value) -> Result<Order, String> {
    let id = id_of(&n["legacyResourceId"]).ok_or("Shopify sent an order without an id")?;
    let label = format!("Shopify order {}", n["name"].as_str().unwrap_or(&id));
    let currency = n["currencyCode"].as_str().unwrap_or_default();
    if currency != "AED" {
        return Err(format!("The shop's currency is {currency}: only shops in AED are supported"));
    }
    let created = n["createdAt"].as_str().unwrap_or_default().to_string();
    let date = dubai_date(n["processedAt"].as_str().unwrap_or(&created)).ok_or(format!("{label} has no valid date"))?;
    let included = n["taxesIncluded"].as_bool().unwrap_or(false);
    let mut review = None;
    let mut lines = Vec::new();
    let mut bad_rate = |rate: Option<f64>| {
        if let Some(r) = rate {
            review = Some(format!("it has a VAT rate of {}% (only 5% is booked automatically)", r * 100.0));
        }
    };
    for li in n["lineItems"]["nodes"].as_array().into_iter().flatten() {
        let (tax, rate) = vat(&li["taxLines"]);
        bad_rate(rate);
        let discounts: i64 = li["discountAllocations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| money(&d["allocatedAmountSet"]))
            .sum();
        let original = money(&li["originalTotalSet"]).ok_or(format!("{label} has a line without a price"))?;
        let name = li["name"].as_str().unwrap_or("Item");
        let voucher = li["isGiftCard"] == true;
        lines.push(Sale {
            description: li["sku"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map_or(name.to_string(), |s| format!("{name} (SKU {s})")),
            quantity: li["quantity"].as_u64().unwrap_or(1) as u32,
            paid: original - discounts + if included { 0 } else { tax },
            goods: li["requiresShipping"] == true && !voucher,
            hs_code: li["variant"]["inventoryItem"]["harmonizedSystemCode"].as_str().and_then(hs_code),
            taxed: tax > 0,
            voucher,
        });
    }
    for sl in n["shippingLines"]["nodes"].as_array().into_iter().flatten() {
        let (tax, rate) = vat(&sl["taxLines"]);
        bad_rate(rate);
        let paid = money(&sl["discountedPriceSet"]).unwrap_or_default() + if included { 0 } else { tax };
        if paid != 0 {
            let title = sl["title"].as_str().unwrap_or("Shipping");
            lines.push(Sale {
                description: format!("Delivery: {title}"),
                quantity: 1,
                paid,
                taxed: tax > 0,
                ..Default::default()
            });
        }
    }
    if n["lineItems"]["pageInfo"]["hasNextPage"] == true {
        review = Some(format!("it has more than {LINES} lines"));
    }
    if lines.iter().any(|l| l.paid < 0) {
        review = Some("a discount is larger than the price of its line".into());
    }
    // Tips are not a sale of the shop's goods: not on the invoice.
    let paid = money(&n["totalPriceSet"]).unwrap_or_default() - money(&n["totalTipReceivedSet"]).unwrap_or_default();
    let action = match n["displayFinancialStatus"].as_str().unwrap_or_default() {
        _ if n["test"] == true || !n["cancelledAt"].is_null() => Action::Skip,
        // Refunded in full before it was booked: there is nothing left to invoice.
        "REFUNDED" => Action::Skip,
        "PAID" | "PARTIALLY_REFUNDED" => review.map_or(Action::Book, Action::Review),
        _ => Action::Wait,
    };
    let follow_ups = n["refunds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let amount = money(&r["totalRefundedSet"]).filter(|a| *a != 0)?;
            let on = r["createdAt"].as_str().and_then(dubai_date).unwrap_or_default();
            Some(FollowUp {
                key: format!("r{}", id_of(&r["legacyResourceId"])?),
                what: format!("{label}, refund of AED {} on {on}", aed(amount)),
                amount: Some(amount),
            })
        })
        .collect();
    let export = n["shippingAddress"]["countryCodeV2"].as_str().is_some_and(|c| c != "AE");
    let delivery_emirate = ["provinceCode", "province"]
        .into_iter()
        .find_map(|field| n["shippingAddress"][field].as_str().filter(|_| !export).and_then(fiscenvo_sales::emirate));
    Ok(Order { id, label, created, date, action, export, delivery_emirate, lines, paid, follow_ups })
}

/// `X-Shopify-Hmac-Sha256`: base64 of HMAC-SHA256 over the raw body with the app's client secret,
/// compared in constant time.
fn verify(secret: &str, body: &str, signature: &str) -> bool {
    let Ok(sig) = base64::engine::general_purpose::STANDARD.decode(signature.trim()) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body.as_bytes());
    !secret.is_empty() && mac.verify_slice(&sig).is_ok()
}

// ---------------------------------------------------------------------------
// Host calls
// ---------------------------------------------------------------------------

fn text(key: &str) -> Option<String> {
    fiscenvo::setting(key).ok().and_then(|v| v.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty())
}

fn secret(key: &str) -> Option<String> {
    fiscenvo::secret(key).ok().flatten().filter(|s| !s.is_empty())
}

/// A POST to the shop. The host refuses any shop but the one named when the plugin was installed.
fn post(shop: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Result<fiscenvo::Response, String> {
    fiscenvo::http("POST", &format!("https://{shop}{path}"), headers, Some(body)).map_err(|e| match e.code.as_str() {
        "permission_denied" => format!(
            "This plugin may not call {shop}: set the shop domain to the shop allowed when it was installed \
             (its permissions on the plugin's page)"
        ),
        _ => format!("Shopify: {e}"),
    })
}

/// The legacy Admin API token, or a 24-hour one from the client credentials grant (not stored).
fn token(shop: &str) -> Result<String, String> {
    if let Some(t) = secret("access_token") {
        return Ok(t);
    }
    let (Some(id), Some(key)) = (text("client_id"), secret("client_secret")) else {
        return Err(
            "Set the app's client ID and client secret (or an Admin API access token) in this plugin's settings".into(),
        );
    };
    let body = json!({ "client_id": id, "client_secret": key, "grant_type": "client_credentials" }).to_string();
    let r = post(
        shop,
        "/admin/oauth/access_token",
        &[("content-type", "application/json"), ("accept", "application/json")],
        &body,
    )?;
    let v = r.json().unwrap_or_default();
    match v["access_token"].as_str() {
        Some(t) if r.status == 200 => Ok(t.to_string()),
        // Never the body: it may echo what was sent.
        _ => Err(format!(
            "Shopify refused the client credentials ({}): check the client ID, secret and that the app is installed on {shop}",
            r.status
        )),
    }
}

fn graphql(shop: &str, token: &str, body: &str) -> Result<Value, String> {
    let headers =
        [("content-type", "application/json"), ("accept", "application/json"), ("x-shopify-access-token", token)];
    let r = post(shop, &format!("/admin/api/{API_VERSION}/graphql.json"), &headers, body)?;
    let v = match r.status {
        200 => r.json().map_err(|e| format!("Shopify: {e}"))?,
        429 => return Err("Shopify is busy (rate limit): the next run continues".into()),
        401 | 403 => {
            return Err(format!("Shopify refused the token ({}): check the app's read_orders scope", r.status));
        }
        s => return Err(format!("Shopify answered {s}")),
    };
    let errors = v["errors"].as_array().cloned().unwrap_or_default();
    if errors.iter().any(|e| e["extensions"]["code"] == "THROTTLED") {
        return Err("Shopify is busy (query cost limit): the next run continues".into());
    }
    if v["data"]["orders"].is_null() {
        let first = errors.first().and_then(|e| e["message"].as_str()).unwrap_or("no orders in the answer");
        return Err(format!("Shopify: {first}"));
    }
    // Other errors (a field the app may not read, such as HS codes without read_products) leave it null.
    Ok(v)
}

fn run(book: &mut Book, t: &mut Tally) -> Result<(), String> {
    let cfg = Config::load()?;
    let shop = text("shop")
        .and_then(|s| shop_host(&s))
        .ok_or("Set the shop domain (your-store.myshopify.com) in this plugin's settings")?;
    let customer = fiscenvo_sales::customer_id(&mut Live, &cfg.customer)?;
    book.resume_reviews(&mut Live, &customer, t)?;
    let token = token(&shop)?;
    pull(
        &mut Live,
        &mut |q: &str, after: Option<&str>| graphql(&shop, &token, &request(q, after)),
        &cfg,
        &customer,
        book,
        t,
    )
}

/// Books the orders updated since the book's cursor, `PAGES` pages a run. The cursor is the last update
/// handled, or, while a search is unfinished, its start and Shopify's page cursor: that orders equal update
/// times too, so a bulk change of more orders than a run reads cannot stall the sync.
fn pull(
    host: &mut impl Host,
    fetch: &mut impl FnMut(&str, Option<&str>) -> Result<Value, String>,
    cfg: &Config,
    customer: &str,
    book: &mut Book,
    t: &mut Tally,
) -> Result<(), String> {
    let (since, mut after) = match &book.cursor {
        Value::String(c) => (c.clone(), None),
        Value::Object(c) => {
            (c["since"].as_str().unwrap_or_default().to_string(), c["after"].as_str().map(str::to_string))
        }
        _ => (dubai_midnight(&cfg.start).unwrap_or_default(), None),
    };
    let q = search(&since);
    let mut last = since.clone();
    for _ in 0..PAGES {
        let v = fetch(&q, after.as_deref())?;
        let page = &v["data"]["orders"];
        for node in page["nodes"].as_array().into_iter().flatten() {
            book.post(host, cfg, customer, &parse(node)?, t)?;
            last = node["updatedAt"].as_str().unwrap_or(&last).to_string();
            if t.writes >= MAX_WRITES {
                // This page again next time: the orders already handled are skipped.
                book.cursor = json!({ "since": since, "after": after });
                return Ok(());
            }
        }
        if page["pageInfo"]["hasNextPage"] != true {
            // Sorted by update time: the next search starts at the last order handled.
            book.cursor = json!(last);
            return Ok(());
        }
        after = page["pageInfo"]["endCursor"].as_str().map(str::to_string);
        book.cursor = json!({ "since": since, "after": after });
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
pub fn on_webhook(Json(input): Json<Value>) -> FnResult<()> {
    let body = input["body"].as_str().unwrap_or_default();
    let signature = input["headers"]["x-shopify-hmac-sha256"].as_str().unwrap_or_default();
    if !verify(&secret("client_secret").unwrap_or_default(), body, signature) {
        fiscenvo::log("warn", "rejected a webhook call with a missing or wrong Shopify signature");
        return Ok(());
    }
    // A failed sync (the store unavailable) fails the job, so Fiscenvo runs it again later.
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
    fn shop_domain_is_a_myshopify_host() {
        assert_eq!(shop_host(" https://My-Store.myshopify.com/ ").as_deref(), Some("my-store.myshopify.com"));
        assert_eq!(shop_host("my-store.com"), None);
        assert_eq!(shop_host(".myshopify.com"), None);
        assert_eq!(shop_host("a.b.myshopify.com"), None);
        assert_eq!(shop_host("evil.com/x.myshopify.com"), None);
    }

    #[test]
    fn request_asks_for_paid_orders_since_the_cursor() {
        let body: Value = serde_json::from_str(&request(&search("2026-11-30T20:00:00Z"), Some("abc"))).unwrap();
        assert_eq!(
            body["variables"]["q"],
            "updated_at:>='2026-11-30T20:00:00Z' AND (financial_status:paid OR financial_status:partially_refunded OR financial_status:refunded)"
        );
        assert_eq!(body["variables"]["after"], "abc");
        let q = body["query"].as_str().unwrap();
        assert!(q.contains("orders(first: 3, after: $after, query: $q, sortKey: UPDATED_AT)"));
        assert!(q.contains("lineItems(first: 20)"));
        // A plain list, not a connection: `first` would truncate it and later refunds would never be credited.
        assert!(q.contains("refunds { legacyResourceId"));
        let first: Value = serde_json::from_str(&request("x", None)).unwrap();
        assert!(first["variables"]["after"].is_null());
    }

    fn m(amount: &str) -> Value {
        json!({ "shopMoney": { "amount": amount } })
    }

    fn tax(rate: f64, amount: &str) -> Value {
        json!([{ "rate": rate, "priceSet": m(amount) }])
    }

    /// An order as the Admin API answers the query above (field names per the 2026-10 reference).
    fn node() -> Value {
        json!({
            "legacyResourceId": "5123456789012", "name": "#1001",
            "createdAt": "2026-12-05T21:30:00Z", "updatedAt": "2026-12-06T08:00:00Z", "processedAt": "2026-12-05T21:30:00Z",
            "cancelledAt": null, "test": false, "currencyCode": "AED", "taxesIncluded": true,
            "displayFinancialStatus": "PARTIALLY_REFUNDED",
            "totalPriceSet": m("225.00"), "totalTipReceivedSet": m("5.00"),
            "shippingAddress": { "countryCodeV2": "AE", "provinceCode":"SH" },
            "lineItems": { "pageInfo": { "hasNextPage": false }, "nodes": [
                { "name": "T-shirt - M", "sku": "TS-M", "quantity": 2, "requiresShipping": true, "isGiftCard": false,
                  "originalTotalSet": m("210.00"), "discountAllocations": [{ "allocatedAmountSet": m("21.00") }],
                  "taxLines": tax(0.05, "9.00"), "variant": { "inventoryItem": { "harmonizedSystemCode": "6109.10" } } },
                { "name": "Gift card", "sku": "", "quantity": 1, "requiresShipping": false, "isGiftCard": true,
                  "originalTotalSet": m("10.00"), "discountAllocations": [], "taxLines": [], "variant": null }
            ]},
            "shippingLines": { "nodes": [
                { "title": "Standard", "discountedPriceSet": m("21.00"), "taxLines": tax(0.05, "1.00") },
                { "title": "Free pickup", "discountedPriceSet": m("0.00"), "taxLines": [] }
            ]},
            "refunds": [
                { "legacyResourceId": 9876, "createdAt": "2026-12-07T10:00:00Z", "totalRefundedSet": m("52.50") },
                { "legacyResourceId": "9877", "createdAt": "2026-12-07T11:00:00Z", "totalRefundedSet": m("0.00") }
            ]
        })
    }

    #[test]
    fn parses_an_order_with_discounts_delivery_and_refunds() {
        let o = parse(&node()).unwrap();
        assert_eq!((o.id.as_str(), o.label.as_str()), ("5123456789012", "Shopify order #1001"));
        // 21:30 UTC is the next day in Dubai.
        assert_eq!(o.date, "2026-12-06");
        assert_eq!(o.action, Action::Book);
        assert!(QUERY.contains("provinceCode"));
        assert_eq!(o.delivery_emirate, Some("SHJ"));
        assert_eq!(o.paid, 22000);
        assert!(!o.export);
        let shirt = &o.lines[0];
        assert_eq!((shirt.paid, shirt.quantity, shirt.goods, shirt.taxed), (18900, 2, true, true));
        assert_eq!(shirt.hs_code.as_deref(), Some("610910"));
        assert_eq!(shirt.description, "T-shirt - M (SKU TS-M)");
        let card = &o.lines[1];
        assert!(card.voucher && !card.goods && card.hs_code.is_none());
        assert_eq!(o.lines[2].description, "Delivery: Standard");
        assert_eq!(o.lines.len(), 3, "free delivery is left out");
        assert_eq!(o.follow_ups.len(), 1);
        assert_eq!(o.follow_ups[0].key, "r9876");
        assert_eq!(o.follow_ups[0].what, "Shopify order #1001, refund of AED 52.50 on 2026-12-07");
        assert_eq!(o.follow_ups[0].amount, Some(5250));

        // The draft totals what was paid: nets 180 + 20, VAT 10 on them, and 10 out of scope.
        let cfg = Config {
            customer: "x".into(),
            start: "2026-12-01".into(),
            hs_code: None,
            vat_registered: true,
            issue: false,
        };
        let lines = fiscenvo_sales::draft_lines(&o, &cfg).unwrap();
        assert_eq!(lines[0]["unit_price"], "90.0000");
        assert_eq!(lines[0]["hs_code"], "610910");
        assert_eq!((lines[1]["tax_category"].as_str(), lines[1]["unit_price"].as_str()), (Some("O"), Some("10.0000")));
        assert_eq!(lines[2]["unit_price"], "20.0000");
    }

    #[test]
    fn prices_without_tax_add_the_tax_lines() {
        let mut n = node();
        n["taxesIncluded"] = json!(false);
        n["lineItems"]["nodes"][0]["taxLines"] = tax(0.05, "9.45");
        let o = parse(&n).unwrap();
        assert_eq!(o.lines[0].paid, 21000 - 2100 + 945);
        assert_eq!(o.lines[2].paid, 2100 + 100);
    }

    #[test]
    fn statuses_and_reviews() {
        let with = |f: &dyn Fn(&mut Value)| {
            let mut n = node();
            f(&mut n);
            parse(&n).unwrap().action
        };
        assert_eq!(with(&|n| n["test"] = json!(true)), Action::Skip);
        assert_eq!(with(&|n| n["cancelledAt"] = json!("2026-12-06T00:00:00Z")), Action::Skip);
        assert_eq!(with(&|n| n["displayFinancialStatus"] = json!("REFUNDED")), Action::Skip);
        assert_eq!(with(&|n| n["displayFinancialStatus"] = json!("PENDING")), Action::Wait);
        assert!(
            matches!(with(&|n| n["lineItems"]["nodes"][0]["taxLines"] = tax(0.1, "9.00")), Action::Review(w) if w.contains("10%"))
        );
        assert!(
            matches!(with(&|n| n["lineItems"]["pageInfo"]["hasNextPage"] = json!(true)), Action::Review(w) if w.contains("20 lines"))
        );
        let mut abroad = node();
        abroad["shippingAddress"]["countryCodeV2"] = json!("SA");
        assert!(parse(&abroad).unwrap().export);
        let mut usd = node();
        usd["currencyCode"] = json!("USD");
        assert!(parse(&usd).unwrap_err().contains("USD"));
    }

    /// Fiscenvo as the booking sees it: each draft totals what the buyer paid.
    #[derive(Default)]
    struct Fake {
        stored: Value,
        drafts: Vec<String>,
    }

    impl Host for Fake {
        fn read(&mut self, _op: &str, _input: Value) -> fiscenvo::Result<Value> {
            unreachable!("the customer is known")
        }
        fn write(&mut self, op: &str, input: Value) -> fiscenvo::Result<Value> {
            assert_eq!(op, "create_invoice_draft");
            self.drafts.push(input["external_id"].as_str().unwrap().to_string());
            Ok(json!({ "created": { "id": format!("d-{}", self.drafts.len()), "total": "220.00" } }))
        }
        fn load(&mut self) -> fiscenvo::Result<Value> {
            Ok(self.stored.clone())
        }
        fn save(&mut self, book: &Book) -> fiscenvo::Result<()> {
            self.stored = json!(book);
            Ok(())
        }
    }

    #[test]
    fn a_bulk_change_of_more_orders_than_a_run_reads_does_not_stall() {
        // Every order updated in the same second, one more than a run reads.
        let n = (PAGE * PAGES) as usize + 1;
        let orders: Vec<Value> = (0..n)
            .map(|i| {
                let mut o = node();
                o["legacyResourceId"] = json!(i.to_string());
                o["refunds"] = json!([]);
                o
            })
            .collect();
        let mut fetch = |_: &str, after: Option<&str>| {
            let from = after.map_or(0, |a| a.parse::<usize>().unwrap());
            let to = (from + PAGE as usize).min(n);
            let page = json!({ "nodes": orders[from..to], "pageInfo": { "hasNextPage": to < n, "endCursor": to.to_string() } });
            Ok(json!({ "data": { "orders": page } }))
        };
        let cfg = Config {
            customer: "x".into(),
            start: "2026-12-01".into(),
            hs_code: None,
            vat_registered: true,
            issue: false,
        };
        let (mut host, mut book) = (Fake::default(), Book::default());
        for _ in 0..2 {
            pull(&mut host, &mut fetch, &cfg, "c-1", &mut book, &mut Tally::default()).unwrap();
        }
        assert_eq!(host.drafts.len(), n, "each order booked once");
        assert_eq!(host.drafts.last().unwrap(), &(n - 1).to_string());
        assert_eq!(book.cursor, "2026-12-06T08:00:00Z", "the search finished: the next one starts at the last update");
    }

    #[test]
    fn webhook_signature() {
        // HMAC-SHA256("hush", body), base64, computed independently with openssl.
        let body = r#"{"id":820982911946154508,"email":"jon@example.com"}"#;
        let sig = "D0UMXmhjwBRi4y66TmhJrDlhQABD7zI2fm3p6/QLMo8=";
        assert!(verify("hush", body, sig));
        assert!(!verify("hush", &body.replace("jon", "eve"), sig));
        assert!(!verify("other", body, sig));
        assert!(!verify("", body, sig));
        assert!(!verify("hush", body, "not base64!"));
        assert!(!verify("hush", body, ""));
    }
}
