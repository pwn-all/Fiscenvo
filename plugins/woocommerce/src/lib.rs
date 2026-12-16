//! WooCommerce: paid orders of one store become draft invoices in Fiscenvo (docs/plugins/woocommerce.md).
//!
//! - every 30 minutes, and on the Sync button, it asks the store's REST API (`/wp-json/wc/v3/orders`) for
//!   orders modified since the last one it handled (processing, completed or refunded) and books each once
//!   (`fiscenvo-sales`: draft invoice, optional issue, a draft credit note per refund);
//! - an optional webhook (topic *Order updated*), verified with `X-WC-Webhook-Signature`, starts the same
//!   sync at once (the body itself is not used);
//! - a dashboard widget shows the drafts made and how the last run went.
//!
//! Auth: a WooCommerce REST API key with Read access (consumer key and secret), sent with HTTP Basic auth
//! over HTTPS. The store is on the merchant's own domain: the site named at install (`net:*`) is the only
//! host the plugin can call.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, Response, extism_pdk, plugin_fn};
use fiscenvo_sales::{
    Action, Book, Config, FollowUp, Host, Live, MAX_WRITES, Order, Sale, Tally, aed, dubai_date, dubai_midnight, fils,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};

/// Orders per request (WooCommerce allows 100; 50 keeps an answer well under the host's 2 MiB).
const PER_PAGE: u32 = 50;
/// Requests per run (the host allows 20 per call).
const PAGES: u32 = 15;
/// Only what the booking reads: no names, emails, phones or addresses besides the delivery country.
const FIELDS: &str = "id,number,status,currency,date_created_gmt,date_modified_gmt,date_paid_gmt,total,\
                      shipping.country,shipping.state,line_items,shipping_lines,fee_lines,tax_lines,refunds";
const USER_AGENT: &str = "Fiscenvo-WooCommerce-plugin/1.0";

/// `https://shop.example.com` (or a WordPress in a folder, `https://example.com/shop`) from what a person
/// may paste. Plain http, ports, user names and queries are refused.
fn store_url(raw: &str) -> Option<String> {
    let s = raw.trim().trim_end_matches('/');
    let rest = s.strip_prefix("https://").unwrap_or(s);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let label = |l: &str| !l.is_empty() && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let host_ok = host.contains('.') && host.split('.').all(label);
    let path_ok = path.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b));
    (host_ok && path_ok)
        .then(|| if path.is_empty() { format!("https://{host}") } else { format!("https://{host}/{path}") })
}

/// One second before a GMT time as WooCommerce writes it (`2026-12-06T00:00:00` → `2026-12-05T23:59:59`).
/// `modified_after` is exclusive, and a bulk action in the admin gives many orders the same second.
fn second_before(ts: &str) -> Option<String> {
    let (date, time) = ts.get(..19)?.split_once('T')?;
    let hms: Vec<u32> = time.split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [h, m, s] = hms[..] else { return None };
    match h * 3600 + m * 60 + s {
        0 => Some(format!("{}T23:59:59", dubai_midnight(date)?.get(..10)?)), // Dubai's midnight is 20:00 the day before
        n => Some(format!("{date}T{:02}:{:02}:{:02}", (n - 1) / 3600, (n - 1) / 60 % 60, (n - 1) % 60)),
    }
}

/// Paid orders (refunded ones too, for their refunds) modified after `after` (GMT), oldest change first.
fn orders_url(base: &str, after: &str, page: u32) -> String {
    format!(
        "{base}/wp-json/wc/v3/orders?status=processing,completed,refunded&modified_after={after}&dates_are_gmt=true\
         &orderby=modified&order=asc&per_page={PER_PAGE}&page={page}&dp=2&_fields={FIELDS}"
    )
}

/// Whether the answer says there is a page after `page`: `X-WP-TotalPages`, else a `Link` with `rel="next"`.
fn more_pages(r: &Response, page: u32) -> bool {
    match r.headers.get("x-wp-totalpages").and_then(|n| n.trim().parse::<u32>().ok()) {
        Some(total) => page < total,
        None => r.headers.get("link").is_some_and(|l| l.contains("rel=\"next\"")),
    }
}

/// A GMT time of WooCommerce (`2026-12-05T21:30:00`, no zone) as UTC (`…Z`).
fn utc(v: &Value) -> Option<String> {
    v.as_str().and_then(|s| s.get(..19)).map(|s| format!("{s}Z"))
}

/// An id WooCommerce sends as a number (or a string).
fn id_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// WordPress keeps product names HTML-escaped (`Shirt &ndash; Black`, `Salt &amp; pepper`).
fn plain(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.find(';').filter(|e| *e <= 10);
        let decoded = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "ndash" => Some('–'),
            "mdash" => Some('—'),
            n => n
                .strip_prefix("#x")
                .or_else(|| n.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| n.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        });
        match (decoded, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Fils paid for a line: WooCommerce keeps `total` (after discounts) without tax and `total_tax` apart,
/// whether the store's prices include tax or not.
fn line_paid(l: &Value) -> Option<(i64, i64)> {
    let tax = fils(&l["total_tax"])?;
    Some((fils(&l["total"])? + tax, tax))
}

/// A WooCommerce order (`GET /wc/v3/orders`) as Fiscenvo books it.
fn parse(o: &Value) -> Result<Order, String> {
    let id = id_of(&o["id"]).ok_or("WooCommerce sent an order without an id")?;
    let label = format!("WooCommerce order #{}", o["number"].as_str().unwrap_or(&id));
    let created = utc(&o["date_created_gmt"]).ok_or(format!("{label} has no valid date"))?;
    // Date of supply: the earliest of delivery, payment and the invoice (Federal Decree-Law 8/2017 Art. 25); an
    // online order is paid first, so the day it was paid in Dubai.
    let date = dubai_date(&utc(&o["date_paid_gmt"]).unwrap_or_else(|| created.clone()))
        .ok_or(format!("{label} has no valid date"))?;
    let mut review = None;
    let currency = o["currency"].as_str().unwrap_or_default();
    if currency != "AED" {
        review = Some(format!("it is in {currency}, not AED"));
    }
    for t in o["tax_lines"].as_array().into_iter().flatten() {
        let amount = fils(&t["tax_total"]).unwrap_or_default() + fils(&t["shipping_tax_total"]).unwrap_or_default();
        match t["rate_percent"].as_f64() {
            _ if amount == 0 => {}
            Some(r) if (r - 5.0).abs() < 1e-6 => {}
            Some(r) => review = Some(format!("it has a VAT rate of {r}% (only 5% is booked automatically)")),
            None => review = Some("WooCommerce did not say its VAT rate".into()),
        }
    }
    // shortcut: an order line does not say whether its product is virtual; an order with a shipping line is
    // taken as goods, one without as services (downloads, bookings). Upgrade to a product lookup if stores
    // mix both in one order often.
    let goods = o["shipping_lines"].as_array().is_some_and(|s| !s.is_empty());
    let mut lines = Vec::new();
    for li in o["line_items"].as_array().into_iter().flatten() {
        let (paid, tax) = line_paid(li).ok_or(format!("{label} has a line without a price"))?;
        let name = plain(li["name"].as_str().unwrap_or("Item"));
        lines.push(Sale {
            description: li["sku"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map_or(name.clone(), |s| format!("{name} (SKU {s})")),
            quantity: li["quantity"].as_u64().unwrap_or(1).max(1) as u32,
            paid,
            goods,
            taxed: tax != 0,
            ..Default::default()
        });
    }
    let extras = [("shipping_lines", "method_title", "Delivery"), ("fee_lines", "name", "Fee")];
    for (list, name, kind) in extras {
        for l in o[list].as_array().into_iter().flatten() {
            let (paid, tax) = line_paid(l).ok_or(format!("{label} has a {kind} line without a price"))?;
            if paid != 0 {
                let title = plain(l[name].as_str().unwrap_or(kind));
                lines.push(Sale {
                    description: format!("{kind}: {title}"),
                    quantity: 1,
                    paid,
                    taxed: tax != 0,
                    ..Default::default()
                });
            }
        }
    }
    if lines.iter().any(|l| l.paid < 0) {
        review = Some("it has a negative fee or line (a discount entered as a fee)".into());
    }
    let paid = fils(&o["total"]).ok_or(format!("{label} has no total"))?;
    let action = match o["status"].as_str().unwrap_or_default() {
        "processing" | "completed" => review.map_or(Action::Book, Action::Review),
        // Refunded in full before it was booked: there is nothing left to invoice.
        "refunded" => Action::Skip,
        _ => Action::Wait,
    };
    let follow_ups = o["refunds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            // WooCommerce lists refunds with a negative total ("-52.50").
            let amount = fils(&r["total"]).map(i64::abs).filter(|a| *a != 0)?;
            let rid = id_of(&r["id"])?;
            Some(FollowUp {
                key: format!("r{rid}"),
                what: format!("{label}, refund #{rid} of AED {}", aed(amount)),
                amount: Some(amount),
            })
        })
        .collect();
    let export = o["shipping"]["country"].as_str().is_some_and(|c| !c.is_empty() && c != "AE");
    let delivery_emirate = o["shipping"]["state"].as_str().filter(|_| !export).and_then(fiscenvo_sales::emirate);
    Ok(Order { id, label, created, date, action, export, delivery_emirate, lines, paid, follow_ups })
}

/// The orders of one answer, or why there are none.
fn orders_of(r: &Response) -> Result<Vec<Value>, String> {
    match r.status {
        200 => {}
        401 | 403 => {
            return Err(format!(
                "WooCommerce refused the API key ({}): check the consumer key and secret, and that the key has \
                 Read access",
                r.status
            ));
        }
        404 => {
            return Err("No WooCommerce REST API at this address (404): check the store URL and that WordPress \
                        permalinks are not Plain"
                .into());
        }
        429 | 503 => return Err(format!("The store is busy ({}): the next run continues", r.status)),
        301 | 302 | 307 | 308 => {
            return Err(format!(
                "The store redirects ({}): set the store URL to the address it redirects to",
                r.status
            ));
        }
        // Never the body: it may echo what was sent.
        s => return Err(format!("WooCommerce answered {s}")),
    }
    let v = r.json().map_err(|_| "The store did not answer with WooCommerce orders (is it the store's address?)")?;
    v.as_array().cloned().ok_or_else(|| "The store did not answer with a list of orders".into())
}

/// Pages through the orders modified since the book's cursor and books each. Every request starts at the
/// last order handled (keyset paging: an order changed meanwhile only moves later); the next page of the
/// same request is asked only when a whole page shared that one second.
fn pull(
    host: &mut impl Host,
    get: &mut impl FnMut(&str) -> Result<Response, String>,
    base: &str,
    cfg: &Config,
    customer: &str,
    book: &mut Book,
    t: &mut Tally,
) -> Result<(), String> {
    let mut page = 1;
    for _ in 0..PAGES {
        let since = match book.cursor.as_str() {
            Some(c) => c.to_string(),
            None => dubai_midnight(&cfg.start).unwrap_or_default(),
        };
        let after = second_before(&since).ok_or("The plugin's resume point is unreadable")?;
        let r = get(&orders_url(base, &after, page))?;
        for o in orders_of(&r)? {
            book.post(host, cfg, customer, &parse(&o)?, t)?;
            let changed = o["date_modified_gmt"].as_str().and_then(|s| s.get(..19)).unwrap_or_default();
            if !changed.is_empty() && book.cursor.as_str().is_none_or(|c| changed > c) {
                book.cursor = json!(changed);
            }
            if t.writes >= MAX_WRITES {
                return Ok(());
            }
        }
        if !more_pages(&r, page) {
            break;
        }
        page = if book.cursor.as_str().is_some_and(|c| c.get(..19) == since.get(..19)) { page + 1 } else { 1 };
    }
    Ok(())
}

/// `X-WC-Webhook-Signature`: base64 of HMAC-SHA256 over the raw body with the webhook's secret, compared in
/// constant time.
fn verify(secret: &str, body: &str, signature: &str) -> bool {
    let Ok(sig) = B64.decode(signature.trim()) else {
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
    fiscenvo::secret(key).ok().flatten().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn run(book: &mut Book, t: &mut Tally) -> Result<(), String> {
    let cfg = Config::load()?;
    let base = text("store_url")
        .and_then(|s| store_url(&s))
        .ok_or("Set the store URL (https://your-store.example) in this plugin's settings")?;
    let (Some(key), Some(pass)) = (secret("consumer_key"), secret("consumer_secret")) else {
        return Err("Set the REST API consumer key and consumer secret in this plugin's settings".into());
    };
    let customer = fiscenvo_sales::customer_id(&mut Live, &cfg.customer)?;
    book.resume_reviews(&mut Live, &customer, t)?;
    let auth = format!("Basic {}", B64.encode(format!("{key}:{pass}")));
    let headers = [("authorization", auth.as_str()), ("accept", "application/json"), ("user-agent", USER_AGENT)];
    let mut get = |url: &str| {
        fiscenvo::http("GET", url, &headers, None).map_err(|e| match e.code.as_str() {
            "permission_denied" => "This plugin may not call this store: set the store URL to the site allowed when \
                                    it was installed (its permissions on the plugin's page)"
                .to_string(),
            _ => format!("WooCommerce: {e}"),
        })
    };
    pull(&mut Live, &mut get, &base, &cfg, &customer, book, t)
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
    let signature = input["headers"]["x-wc-webhook-signature"].as_str().unwrap_or_default();
    // WooCommerce's unsigned ping when the webhook is saved: nothing to do.
    if signature.is_empty() && body.starts_with("webhook_id=") {
        return Ok(());
    }
    if !verify(&secret("webhook_secret").unwrap_or_default(), body, signature) {
        fiscenvo::log("warn", "rejected a webhook call with a missing or wrong WooCommerce signature");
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
    use std::collections::BTreeMap;

    use super::*;

    const PAGE_1: &str = include_str!("../fixtures/orders-1.json");
    const PAGE_2: &str = include_str!("../fixtures/orders-2.json");

    #[test]
    fn store_url_is_an_https_site() {
        assert_eq!(store_url(" https://Shop.Example.com/ ").as_deref(), Some("https://shop.example.com"));
        assert_eq!(store_url("shop.example.com").as_deref(), Some("https://shop.example.com"));
        assert_eq!(store_url("https://example.com/shop/").as_deref(), Some("https://example.com/shop"));
        for bad in [
            "http://shop.example.com",
            "shop",
            "https://shop.example.com:8443",
            "https://user@shop.example.com",
            "https://shop.example.com/?x=1",
            "https://shop..com",
            "",
        ] {
            assert_eq!(store_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_request_pages_by_modification_time() {
        let url = orders_url("https://shop.example.com", "2026-11-30T19:59:59", 2);
        let (path, query) = url.split_once('?').unwrap();
        assert_eq!(path, "https://shop.example.com/wp-json/wc/v3/orders");
        for part in [
            "status=processing,completed,refunded",
            "modified_after=2026-11-30T19:59:59",
            "dates_are_gmt=true",
            "orderby=modified",
            "order=asc",
            "per_page=50",
            "page=2",
            "dp=2",
        ] {
            assert!(query.split('&').any(|p| p == part), "{part} in {query}");
        }
        assert!(
            query.contains("_fields=id,number,status,currency,")
                && query.contains("shipping.country,shipping.state,line_items")
        );
        assert!(!query.contains("billing"), "no buyer details are read");
        assert_eq!(second_before("2026-12-06T08:00:00").as_deref(), Some("2026-12-06T07:59:59"));
        assert_eq!(second_before("2026-12-06T10:00:00Z").as_deref(), Some("2026-12-06T09:59:59"));
        assert_eq!(second_before("2027-01-01T00:00:00").as_deref(), Some("2026-12-31T23:59:59"));
        assert_eq!(second_before("2028-03-01T00:00:00").as_deref(), Some("2028-02-29T23:59:59"));
        assert_eq!(second_before("garbage"), None);
    }

    fn orders(page: &str) -> Vec<Value> {
        serde_json::from_str(page).unwrap()
    }

    fn cfg() -> Config {
        Config {
            customer: "WooCommerce customers".into(),
            start: "2026-12-01".into(),
            hs_code: Some("691200".into()),
            vat_registered: true,
            issue: false,
        }
    }

    #[test]
    fn parses_an_order_with_a_coupon_delivery_a_fee_and_refunds() {
        let mut order = orders(PAGE_1).remove(0);
        order["shipping"]["state"] = json!("Ras Al Khaimah");
        let o = parse(&order).unwrap();
        assert_eq!(o.delivery_emirate, Some("RAK"));
        assert_eq!((o.id.as_str(), o.label.as_str()), ("1001", "WooCommerce order #1001"));
        assert_eq!(o.created, "2026-12-05T21:30:00Z");
        // Paid at 21:31 GMT: the next day in Dubai.
        assert_eq!(o.date, "2026-12-06");
        assert_eq!((o.action.clone(), o.paid, o.export), (Action::Book, 24150, false));
        let shirt = &o.lines[0];
        assert_eq!(shirt.description, "Ship Your Idea – Color: Black (SKU TS-M)");
        assert_eq!((shirt.paid, shirt.quantity, shirt.goods, shirt.taxed), (18900, 2, true, true));
        assert_eq!(o.lines[1].description, "Mug");
        assert_eq!(
            (o.lines[2].description.as_str(), o.lines[2].paid, o.lines[2].goods),
            ("Delivery: Flat rate", 2100, false)
        );
        assert_eq!((o.lines[3].description.as_str(), o.lines[3].paid), ("Fee: Gift wrap", 1050));
        assert_eq!(o.lines.len(), 4, "free pickup is left out");
        assert_eq!(o.follow_ups.len(), 1, "a zero refund is left out");
        assert_eq!(o.follow_ups[0].key, "r1101");
        assert_eq!(o.follow_ups[0].what, "WooCommerce order #1001, refund #1101 of AED 52.50");
        assert_eq!(o.follow_ups[0].amount, Some(5250));

        // The draft totals what was paid: nets 180 + 20 + 20 + 10, VAT 11.50 on them.
        let lines = fiscenvo_sales::draft_lines(&o, &cfg()).unwrap();
        let price = |i: usize| lines[i]["unit_price"].as_str().unwrap().to_string();
        assert_eq!([price(0), price(1), price(2), price(3)], ["90.0000", "20.0000", "20.0000", "10.0000"]);
        assert_eq!((lines[0]["item_type"].as_str(), lines[0]["hs_code"].as_str()), (Some("G"), Some("691200")));
        assert_eq!((lines[2]["item_type"].as_str(), lines[2]["tax_category"].as_str()), (Some("S"), Some("S")));

        // Without a shipping line it is a service (an e-book), with no HS code needed.
        let ebook = parse(&orders(PAGE_1)[2]).unwrap();
        assert_eq!(ebook.lines[0].description, "E-book: VAT in the UAE & you (SKU EB-1)");
        assert!(!ebook.lines[0].goods);
        let lines = fiscenvo_sales::draft_lines(&ebook, &Config { hs_code: None, ..cfg() }).unwrap();
        assert_eq!((lines[0]["item_type"].as_str(), lines[0]["unit_price"].as_str()), (Some("S"), Some("47.6200")));
    }

    #[test]
    fn statuses_currencies_and_reviews() {
        let with = |f: &dyn Fn(&mut Value)| {
            let mut o = orders(PAGE_1)[0].clone();
            f(&mut o);
            parse(&o).unwrap().action
        };
        assert_eq!(with(&|o| o["status"] = json!("completed")), Action::Book);
        assert_eq!(with(&|o| o["status"] = json!("refunded")), Action::Skip);
        assert_eq!(with(&|o| o["status"] = json!("on-hold")), Action::Wait);
        assert!(
            matches!(with(&|o| o["tax_lines"][0]["rate_percent"] = json!(10)), Action::Review(w) if w.contains("10%"))
        );
        assert!(
            matches!(with(&|o| o["tax_lines"][0]["rate_percent"] = Value::Null), Action::Review(w) if w.contains("VAT rate"))
        );
        assert!(
            matches!(with(&|o| o["fee_lines"][0]["total"] = json!("-20.00")), Action::Review(w) if w.contains("negative"))
        );
        // A rate on a tax line that charged nothing does not matter.
        assert_eq!(
            with(&|o| o["tax_lines"]
                .as_array_mut()
                .unwrap()
                .push(json!({ "tax_total": "0.00", "shipping_tax_total": "0.00", "rate_percent": 0 }))),
            Action::Book
        );
        // Another currency (a multi-currency extension): a task, not a stopped run.
        let usd = parse(&orders(PAGE_1)[1]).unwrap();
        assert!(matches!(&usd.action, Action::Review(w) if w.contains("USD")), "{:?}", usd.action);
        assert!(usd.export);
        let mut bad = orders(PAGE_1)[0].clone();
        bad["line_items"][0]["total"] = json!("1.005");
        assert!(parse(&bad).unwrap_err().contains("without a price"));
        // Never paid: the creation date.
        let mut unpaid = orders(PAGE_1)[0].clone();
        unpaid["date_paid_gmt"] = Value::Null;
        assert_eq!(parse(&unpaid).unwrap().date, "2026-12-06");
    }

    #[test]
    fn html_entities_in_names() {
        assert_eq!(plain("Salt &amp; pepper &#8211; 2&nbsp;kg &#x2F; &lt;b&gt;"), "Salt & pepper – 2 kg / <b>");
        assert_eq!(plain("AT&T & co; &bogus; &"), "AT&T & co; &bogus; &");
    }

    // -- A run over recorded answers, with a fake Fiscenvo ----------------------------------------------

    /// Fiscenvo as the booking sees it: invoices total as the host computes them (round(5% × Σ net)).
    #[derive(Default)]
    struct Fake {
        stored: Value,
        writes: Vec<(String, Value)>,
    }

    impl Host for Fake {
        fn read(&mut self, _op: &str, _input: Value) -> fiscenvo::Result<Value> {
            Ok(json!({ "customers": [{ "id": "c-1", "name": "WooCommerce customers" }] }))
        }
        fn write(&mut self, op: &str, input: Value) -> fiscenvo::Result<Value> {
            self.writes.push((op.to_string(), input.clone()));
            let mut nets = 0i64;
            let mut standard = 0i64;
            for l in input["lines"].as_array().into_iter().flatten() {
                let ten_thousandths =
                    |v: &Value| (v.as_str().unwrap().parse::<f64>().unwrap() * 10_000.0).round() as i64;
                let net = (l["quantity"].as_str().unwrap().parse::<i64>().unwrap() * ten_thousandths(&l["unit_price"])
                    + 50)
                    / 100;
                nets += net;
                if l["tax_category"] == "S" {
                    standard += net;
                }
            }
            let total = nets + (standard * 5 + 50) / 100;
            Ok(json!({ "created": { "id": format!("inv-{}", self.writes.len()), "total": aed(total) } }))
        }
        fn load(&mut self) -> fiscenvo::Result<Value> {
            Ok(self.stored.clone())
        }
        fn save(&mut self, book: &Book) -> fiscenvo::Result<()> {
            self.stored = json!(book);
            Ok(())
        }
    }

    fn answer(body: &str, headers: &[(&str, &str)]) -> Response {
        let headers: BTreeMap<String, String> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Response { status: 200, headers, body: body.to_string() }
    }

    fn modified_after(url: &str) -> String {
        let q = url.split_once('?').unwrap().1;
        let p = |k: &str| q.split('&').find_map(|p| p.strip_prefix(k)).unwrap().to_string();
        format!("{} page {}", p("modified_after="), p("page="))
    }

    /// One run: `answers` in order; returns the requests (`modified_after` and page).
    fn run_over(host: &mut Fake, book: &mut Book, answers: Vec<Response>) -> (Result<(), String>, Vec<String>, Tally) {
        let mut answers = answers.into_iter();
        let mut asked = Vec::new();
        let mut get = |url: &str| {
            asked.push(modified_after(url));
            answers.next().ok_or_else(|| "no more answers".to_string())
        };
        let mut t = Tally::default();
        let out = pull(host, &mut get, "https://shop.example.com", &cfg(), "c-1", book, &mut t);
        (out, asked, t)
    }

    #[test]
    fn a_run_books_each_paid_order_once_and_credits_its_refunds() {
        let mut host = Fake::default();
        let mut book = Book::default();
        let link = r#"<https://shop.example.com/wp-json/wc/v3/orders?page=2>; rel="next""#;
        let answers = vec![
            answer(PAGE_1, &[("x-wp-total", "4"), ("x-wp-totalpages", "2"), ("link", link)]),
            answer(PAGE_2, &[("x-wp-totalpages", "1")]),
        ];
        let (out, asked, t) = run_over(&mut host, &mut book, answers);
        out.unwrap();
        // From the start date's midnight in Dubai, then again from the last order handled (keyset).
        assert_eq!(asked, ["2026-11-30T19:59:59 page 1", "2026-12-06T10:00:04 page 1"]);
        let ops: Vec<&str> = host.writes.iter().map(|(op, _)| op.as_str()).collect();
        assert_eq!(ops, ["create_invoice_draft", "create_credit_note_draft", "create_task", "create_invoice_draft"]);
        assert_eq!((t.booked, t.credits, t.tasks), (2, 1, 1));
        let draft = &host.writes[0].1;
        assert_eq!((draft["issue_date"].as_str(), draft["customer_id"].as_str()), (Some("2026-12-06"), Some("c-1")));
        assert_eq!(draft["notes"], "WooCommerce order #1001 (id 1001).");
        let credit = &host.writes[1].1;
        assert_eq!((credit["invoice"].as_str(), credit["reason_code"].as_str()), (Some("inv-1"), Some("DL8.61.1.C")));
        assert_eq!(credit["lines"][0]["unit_price"], "50.00", "AED 52.50 less 5/105 VAT");
        assert_eq!(credit["lines"][0]["item_type"], "B");
        assert!(host.writes[2].1["title"].as_str().unwrap().contains("#1002"), "the USD order is a task");
        assert_eq!(book.cursor, "2026-12-07T10:00:00");
        assert!(book.orders.contains_key("1004"), "refunded before it was booked: remembered, not booked");

        // The same answers again: nothing is written twice.
        let before = host.writes.len();
        let again = vec![answer(PAGE_1, &[("x-wp-totalpages", "1")])];
        let (out, asked, _) = run_over(&mut host, &mut book, again);
        out.unwrap();
        assert_eq!(asked, ["2026-12-07T09:59:59 page 1"]);
        assert_eq!(host.writes.len(), before);
    }

    #[test]
    fn a_page_of_one_second_moves_to_the_next_page() {
        let mut host = Fake::default();
        let mut book = Book { cursor: json!("2026-12-06T10:00:05"), ..Default::default() };
        // Only the e-book order, at the cursor's very second: the next page of the same request follows.
        let same = format!("[{}]", serde_json::to_string(&orders(PAGE_2)[0]).unwrap());
        let answers = vec![
            answer(&same, &[("x-wp-totalpages", "3")]),
            answer(PAGE_2, &[("link", r#"<https://shop.example.com/x>; rel="prev""#)]),
        ];
        let (out, asked, _) = run_over(&mut host, &mut book, answers);
        out.unwrap();
        assert_eq!(asked, ["2026-12-06T10:00:04 page 1", "2026-12-06T10:00:04 page 2"]);
        assert_eq!(book.cursor, "2026-12-07T10:00:00");
    }

    #[test]
    fn refused_answers_stop_the_run_with_a_reason() {
        for (status, says) in [(401, "API key"), (404, "permalinks"), (503, "busy"), (301, "redirects"), (500, "500")] {
            let mut host = Fake::default();
            let mut book = Book::default();
            let r = Response { status, headers: BTreeMap::new(), body: "{\"secret\":\"ck_echo\"}".into() };
            let (out, _, _) = run_over(&mut host, &mut book, vec![r]);
            let e = out.unwrap_err();
            assert!(e.contains(says) && !e.contains("ck_echo"), "{status}: {e}");
        }
        let mut book = Book::default();
        let (out, _, _) = run_over(&mut Fake::default(), &mut book, vec![answer("<html>maintenance</html>", &[])]);
        assert!(out.unwrap_err().contains("did not answer with WooCommerce orders"));
    }

    #[test]
    fn webhook_signature() {
        // base64(HMAC-SHA256("hush", body)), computed independently with openssl.
        let body = r#"{"id":1001,"status":"processing"}"#;
        let sig = "hy+d8DEyRCkbfxKld5oueq2EC21IcWL6qA1LR4/iJm8=";
        assert!(verify("hush", body, sig));
        assert!(!verify("hush", &body.replace("1001", "1002"), sig));
        assert!(!verify("other", body, sig));
        assert!(!verify("", body, sig));
        assert!(!verify("hush", body, "not base64!"));
        assert!(!verify("hush", body, ""));
    }
}
