//! Reading another CRM through its API (docs/CRM-IMPORT.md): HubSpot (private app token), Pipedrive (API
//! token), Freshsales (API key), Bitrix24 (inbound webhook), Kommo (long-lived token) and Salesforce (the
//! company's own connected app: OAuth 2.0 web server flow with PKCE). Every call goes through
//! `AppState::outbound` (https only, data residency), hosts a user types are held to the vendor's domains,
//! and rate-limited answers are retried after the wait the app asks for.

use std::time::Duration;

use axum::http::StatusCode;
use reqwest::Method;
use serde_json::{Value, json};

use super::{Account, Activity, Bundle, Contact, Deal, JobData, SrcStage, User};
use crate::AppState;
use crate::crypto;
use crate::error::{AppError, AppResult};

/// shortcut: at most this many pages per object (20 000–100 000 records); a larger CRM gets `truncated`
/// in the report. Raise it, or import the rest from export files, when a customer hits it.
const MAX_PAGES: usize = 200;
/// Salesforce REST API version (Summer '24, still served).
const SF_VERSION: &str = "v62.0";

/// A provider URL, or the test server's stand-in for it (`{test_base}/{name}`).
fn base(st: &AppState, name: &str, real: &str) -> String {
    match &st.cfg.migrate.test_base {
        Some(b) => format!("{b}/{name}"),
        None => real.to_string(),
    }
}

/// A host the user typed, kept only when it is one label (or more) under one of the vendor's domains:
/// `acme.myfreshworks.com`, `acme.kommo.com`. Anything else (an IP, another domain) is refused, so the
/// server never calls an address of the user's choosing.
pub(super) fn vendor_host(input: &str, suffixes: &[&str]) -> Option<String> {
    let h = input.trim().trim_start_matches("https://").trim_end_matches('/').to_ascii_lowercase();
    let sub = suffixes.iter().find_map(|s| h.strip_suffix(s))?;
    let ok = !sub.is_empty()
        && sub.len() <= 63
        && sub
            .split('.')
            .all(|l| !l.is_empty() && !l.starts_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    ok.then_some(h)
}

/// A Bitrix24 cloud inbound webhook (`https://acme.bitrix24.com/rest/1/abc123/`) as its base URL, without
/// the trailing slash. On-premise portals (their own domain) are refused: see vendor_host.
pub(super) fn bitrix_webhook(input: &str) -> Option<String> {
    let rest = input.trim().strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    let host = host.to_ascii_lowercase();
    // Bitrix24's own cloud domains only: a look-alike (bitrix24.com.example) could resolve anywhere.
    const CLOUD: [&str; 22] = [
        "com", "eu", "de", "es", "fr", "it", "pl", "uk", "in", "jp", "cn", "ru", "by", "kz", "ua", "com.br", "com.tr",
        "id", "vn", "mx", "co", "net",
    ];
    let (sub, tld) = host.split_once(".bitrix24.")?;
    vendor_host(sub, &[""]).filter(|_| CLOUD.contains(&tld) && !sub.contains('.'))?;
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    match parts.as_slice() {
        ["rest", user, code]
            if user.bytes().all(|b| b.is_ascii_digit())
                && !code.is_empty()
                && code.len() <= 64
                && code.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            Some(format!("https://{host}/rest/{user}/{code}"))
        }
        _ => None,
    }
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn source_error(message: &str) -> AppError {
    AppError::new(StatusCode::BAD_GATEWAY, "source_error", message.to_string())
}

fn refused() -> AppError {
    AppError::new(StatusCode::BAD_GATEWAY, "source_unauthorized", "the other app refused the token or key")
}

/// One request, retried on rate limits (429, and 503 from Bitrix24) after `Retry-After` (at most 30 s,
/// five times). 204 (Kommo's empty page) reads as null.
async fn call(
    st: &AppState,
    method: Method,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
) -> AppResult<Value> {
    for attempt in 0..6u32 {
        let mut req = st.outbound(method.clone(), url)?.timeout(Duration::from_secs(60));
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let res = req.send().await.map_err(|_| source_error("the other app did not answer"))?;
        let status = res.status();
        if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
            let asked = res.headers().get("retry-after").and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok());
            tokio::time::sleep(Duration::from_secs(asked.unwrap_or(1 << attempt.min(4)).clamp(1, 30))).await;
            continue;
        }
        if status == StatusCode::NO_CONTENT {
            return Ok(Value::Null);
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(if status == StatusCode::FORBIDDEN { forbidden() } else { refused() });
        }
        if !status.is_success() {
            return Err(source_error(&format!("the other app answered {status}")));
        }
        return res.json().await.map_err(|_| source_error("the other app sent invalid JSON"));
    }
    Err(source_error("the other app kept rate-limiting the requests"))
}

fn forbidden() -> AppError {
    AppError::new(StatusCode::BAD_GATEWAY, "source_forbidden", "the token may not read this")
}

async fn get(st: &AppState, url: &str, headers: &[(&str, String)]) -> AppResult<Value> {
    call(st, Method::GET, url, headers, None).await
}

fn s(v: &Value) -> String {
    match v {
        Value::String(x) => x.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// Reads everything an import needs from the other app.
pub(super) async fn fetch(st: &AppState, source: &str, data: &mut JobData) -> AppResult<Bundle> {
    let token = data.token.clone().unwrap_or_default();
    let host = data.host.clone().unwrap_or_default();
    let account = match source {
        "hubspot" => {
            let url = format!("{}/account-info/v3/details", base(st, "hubspot", "https://api.hubapi.com"));
            let details = get(st, &url, &[("Authorization", format!("Bearer {token}"))]).await?;
            s(&details["portalId"])
        }
        // Already checked by bitrix_webhook. Keep only the portal, never its secret path.
        "bitrix24" => {
            token.strip_prefix("https://").and_then(|u| u.split_once('/')).map(|(h, _)| h).unwrap_or_default().into()
        }
        "salesforce" => data.account.clone().unwrap_or_default(),
        _ => host.clone(),
    };
    if account.trim().is_empty() {
        return Err(source_error("The source did not identify its account"));
    }
    data.account = Some(account);
    match source {
        "hubspot" => hubspot(st, &token).await,
        "pipedrive" => pipedrive(st, &host, &token).await,
        "freshsales" => freshsales(st, &host, &token).await,
        "bitrix24" => bitrix24(st, &token).await,
        "kommo" => kommo(st, &host, &token).await,
        "salesforce" => salesforce(st, data).await,
        _ => Err(AppError::field("source", "invalid")),
    }
}

// ---------------------------------------------------------------------------
// Salesforce: the company's own connected app (OAuth 2.0 web server flow + PKCE), then SOQL queries
// ---------------------------------------------------------------------------

fn sf_login(st: &AppState, data: &JobData) -> String {
    base(st, "sf-login", &format!("https://{}", data.host.as_deref().unwrap_or("login.salesforce.com")))
}

pub(super) fn salesforce_authorize_url(st: &AppState, data: &JobData, state: &str) -> String {
    let challenge = crypto::b64u(&crypto::sha256(data.verifier.as_deref().unwrap_or_default().as_bytes()));
    format!(
        "{}/services/oauth2/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}\
         &code_challenge={challenge}&code_challenge_method=S256",
        sf_login(st, data),
        url_encode(data.client_id.as_deref().unwrap_or_default()),
        url_encode(&super::redirect_uri(st)),
        url_encode("api refresh_token"),
        url_encode(state),
    )
}

async fn sf_token(st: &AppState, data: &JobData, form: &[(&str, &str)]) -> AppResult<Value> {
    let url = format!("{}/services/oauth2/token", sf_login(st, data));
    let body = form.iter().map(|(k, v)| format!("{k}={}", url_encode(v))).collect::<Vec<_>>().join("&");
    let res = st
        .outbound(Method::POST, &url)?
        .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(reqwest::header::ACCEPT, "application/json")
        .body(body)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| source_error("Salesforce did not answer"))?;
    if !res.status().is_success() {
        return Err(source_error(&format!("Salesforce refused the sign-in ({})", res.status())));
    }
    res.json().await.map_err(|_| source_error("invalid token response"))
}

/// The org's API host from the token response: https on Salesforce's own domains only.
fn instance(st: &AppState, raw: &str) -> Option<String> {
    let raw = raw.trim().trim_end_matches('/');
    if let Some(b) = &st.cfg.migrate.test_base {
        return raw.starts_with(b.as_str()).then(|| raw.to_string());
    }
    let host = raw.strip_prefix("https://")?;
    vendor_host(host, &[".salesforce.com", ".salesforce.mil"]).filter(|h| h == host).map(|h| format!("https://{h}"))
}

pub(super) async fn salesforce_exchange(st: &AppState, data: &mut JobData, code: &str) -> AppResult<()> {
    let (id, secret, verifier) = (
        data.client_id.clone().unwrap_or_default(),
        data.client_secret.clone().unwrap_or_default(),
        data.verifier.clone().unwrap_or_default(),
    );
    let redirect = super::redirect_uri(st);
    let v = sf_token(
        st,
        data,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &id),
            ("client_secret", &secret),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ],
    )
    .await?;
    data.access_token = Some(s(&v["access_token"])).filter(|t| !t.is_empty());
    data.refresh_token = Some(s(&v["refresh_token"])).filter(|t| !t.is_empty());
    // The identity URL ends in /id/<organization>/<user>. A login host can serve many orgs.
    data.account =
        s(&v["id"]).split_once("/id/").and_then(|(_, path)| path.split_once('/')).map(|(org, _)| org.to_string());
    data.instance_url = instance(st, &s(&v["instance_url"]));
    data.verifier = None;
    if data.access_token.is_none() || data.instance_url.is_none() {
        return Err(source_error("Salesforce sent no usable token or instance"));
    }
    Ok(())
}

/// Every row of a SOQL query, following `nextRecordsUrl`; an expired access token is refreshed once.
async fn soql(st: &AppState, data: &mut JobData, q: &str) -> AppResult<Vec<Value>> {
    let inst = data.instance_url.clone().unwrap_or_default();
    let mut url = format!("{inst}/services/data/{SF_VERSION}/query?q={}", url_encode(q));
    let mut out = Vec::new();
    let mut refreshed = false;
    for _ in 0..MAX_PAGES {
        let h = [("Authorization", format!("Bearer {}", data.access_token.as_deref().unwrap_or_default()))];
        let page = match get(st, &url, &h).await {
            Err(AppError::Api { code: "source_unauthorized", .. }) if !refreshed && data.refresh_token.is_some() => {
                refreshed = true;
                let (id, secret, rt) = (
                    data.client_id.clone().unwrap_or_default(),
                    data.client_secret.clone().unwrap_or_default(),
                    data.refresh_token.clone().unwrap_or_default(),
                );
                let v = sf_token(
                    st,
                    data,
                    &[
                        ("grant_type", "refresh_token"),
                        ("client_id", &id),
                        ("client_secret", &secret),
                        ("refresh_token", &rt),
                    ],
                )
                .await?;
                data.access_token = Some(s(&v["access_token"])).filter(|t| !t.is_empty());
                continue;
            }
            other => other?,
        };
        out.extend(page["records"].as_array().cloned().unwrap_or_default());
        match page["nextRecordsUrl"].as_str() {
            // Only a path on the same instance: never a host the answer names.
            Some(next) if page["done"] != true && next.starts_with("/services/data/") => url = format!("{inst}{next}"),
            _ => return Ok(out),
        }
    }
    Ok(out)
}

async fn salesforce(st: &AppState, data: &mut JobData) -> AppResult<Bundle> {
    let mut b = Bundle::default();
    for u in soql(st, data, "SELECT Id, Name, Email FROM User").await? {
        b.users.push(User { id: s(&u["Id"]), email: s(&u["Email"]), name: s(&u["Name"]) });
    }
    for x in soql(st, data, "SELECT MasterLabel, IsClosed, IsWon FROM OpportunityStage").await? {
        let kind = match (x["IsWon"] == true, x["IsClosed"] == true) {
            (true, _) => "won",
            (false, true) => "lost",
            _ => "open",
        };
        b.stages.push(SrcStage { id: s(&x["MasterLabel"]), name: s(&x["MasterLabel"]), kind: kind.into() });
    }
    let accounts = "SELECT Id, Name, Phone, Website, BillingStreet, BillingCity, BillingState, BillingPostalCode, \
                    BillingCountry FROM Account WHERE IsDeleted = false";
    for a in soql(st, data, accounts).await? {
        b.accounts.push(Account {
            id: s(&a["Id"]),
            name: s(&a["Name"]),
            phone: s(&a["Phone"]),
            website: s(&a["Website"]),
            street: s(&a["BillingStreet"]),
            city: s(&a["BillingCity"]),
            region: s(&a["BillingState"]),
            postal_code: s(&a["BillingPostalCode"]),
            country: s(&a["BillingCountry"]),
            ..Default::default()
        });
    }
    let contacts = "SELECT Id, FirstName, LastName, Title, Email, Phone, AccountId, MailingStreet, MailingCity, \
                    MailingState, MailingPostalCode, MailingCountry FROM Contact WHERE IsDeleted = false";
    for c in soql(st, data, contacts).await? {
        b.contacts.push(Contact {
            id: s(&c["Id"]),
            first_name: s(&c["FirstName"]),
            last_name: s(&c["LastName"]),
            title: s(&c["Title"]),
            email: s(&c["Email"]),
            phone: s(&c["Phone"]),
            account: s(&c["AccountId"]),
            street: s(&c["MailingStreet"]),
            city: s(&c["MailingCity"]),
            region: s(&c["MailingState"]),
            postal_code: s(&c["MailingPostalCode"]),
            country: s(&c["MailingCountry"]),
            ..Default::default()
        });
    }
    // CurrencyIsoCode exists only in multi-currency orgs: without it the query fails, so ask twice.
    let opp = "Id, Name, AccountId, Amount, StageName, CloseDate, IsClosed, IsWon, OwnerId, Description, CreatedDate";
    let opps = match soql(st, data, &format!("SELECT {opp}, CurrencyIsoCode FROM Opportunity WHERE IsDeleted = false"))
        .await
    {
        Ok(rows) => rows,
        Err(AppError::Api { code: "source_error", .. }) => {
            soql(st, data, &format!("SELECT {opp} FROM Opportunity WHERE IsDeleted = false")).await?
        }
        Err(e) => return Err(e),
    };
    for o in opps {
        let status = match (o["IsWon"] == true, o["IsClosed"] == true) {
            (true, _) => "won",
            (false, true) => "lost",
            _ => "open",
        };
        b.deals.push(Deal {
            id: s(&o["Id"]),
            title: s(&o["Name"]),
            account: s(&o["AccountId"]),
            amount: s(&o["Amount"]),
            currency: s(&o["CurrencyIsoCode"]),
            stage: s(&o["StageName"]),
            status: status.into(),
            close_date: s(&o["CloseDate"]),
            owner: s(&o["OwnerId"]),
            description: s(&o["Description"]),
            created: s(&o["CreatedDate"]),
            ..Default::default()
        });
    }
    let tasks = "SELECT Id, Subject, Description, ActivityDate, IsClosed, TaskSubtype, WhoId, WhatId, OwnerId, \
                 CreatedDate FROM Task WHERE IsDeleted = false";
    for t in soql(st, data, tasks).await? {
        let done = t["IsClosed"] == true;
        let kind = s(&t["TaskSubtype"]).to_lowercase();
        let date = if done && kind != "task" { s(&t["CreatedDate"]) } else { s(&t["ActivityDate"]) };
        b.tasks.push(Activity {
            id: s(&t["Id"]),
            kind,
            subject: s(&t["Subject"]),
            body: s(&t["Description"]),
            date,
            done,
            contact: s(&t["WhoId"]),
            parent: s(&t["WhatId"]),
            owner: s(&t["OwnerId"]),
            ..Default::default()
        });
    }
    let events = "SELECT Id, Subject, Description, ActivityDateTime, ActivityDate, WhoId, WhatId, OwnerId FROM Event \
                  WHERE IsDeleted = false";
    for e in soql(st, data, events).await? {
        let date = Some(s(&e["ActivityDateTime"])).filter(|d| !d.is_empty()).unwrap_or_else(|| s(&e["ActivityDate"]));
        b.notes.push(Activity {
            id: s(&e["Id"]),
            kind: "meeting".into(),
            subject: s(&e["Subject"]),
            body: s(&e["Description"]),
            date,
            contact: s(&e["WhoId"]),
            parent: s(&e["WhatId"]),
            owner: s(&e["OwnerId"]),
            ..Default::default()
        });
    }
    for n in soql(st, data, "SELECT Id, Title, Body, ParentId, OwnerId, CreatedDate FROM Note WHERE IsDeleted = false")
        .await?
    {
        b.notes.push(Activity {
            id: s(&n["Id"]),
            kind: "note".into(),
            subject: s(&n["Title"]),
            body: s(&n["Body"]),
            date: s(&n["CreatedDate"]),
            parent: s(&n["ParentId"]),
            owner: s(&n["OwnerId"]),
            ..Default::default()
        });
    }
    Ok(b)
}

/// A Unix timestamp (seconds) as RFC 3339; empty when absent.
fn unix(v: &Value) -> String {
    v.as_i64()
        .filter(|t| *t > 0)
        .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t).ok())
        .map(crate::rfc3339)
        .unwrap_or_default()
}

/// The first id of a list of objects or ids (`[{ "id": 5 }]`, `[5]`), or the value itself.
fn first_id(v: &Value) -> String {
    match v {
        Value::Array(a) => a.first().map(|x| if x.is_object() { s(&x["id"]) } else { s(x) }).unwrap_or_default(),
        Value::Object(_) => s(&v["id"]),
        other => s(other),
    }
}

// ---------------------------------------------------------------------------
// HubSpot: private app token or service key (Bearer), CRM v3 objects
// ---------------------------------------------------------------------------

/// Every page of a HubSpot list: 100 per page, `paging.next.after`.
async fn hs_list(st: &AppState, url: &str, h: &[(&str, String)], b: &mut Bundle) -> AppResult<Vec<Value>> {
    let mut out = Vec::new();
    let mut after = String::new();
    for _ in 0..MAX_PAGES {
        let sep = if url.contains('?') { '&' } else { '?' };
        let cursor = if after.is_empty() { String::new() } else { format!("&after={}", url_encode(&after)) };
        let page = get(st, &format!("{url}{sep}limit=100{cursor}"), h).await?;
        out.extend(page["results"].as_array().cloned().unwrap_or_default());
        after = s(&page["paging"]["next"]["after"]);
        if after.is_empty() {
            return Ok(out);
        }
    }
    b.problems.push("truncated".into());
    Ok(out)
}

fn hs_assoc(o: &Value, kind: &str) -> String {
    first_id(&o["associations"][kind]["results"])
}

async fn hubspot(st: &AppState, token: &str) -> AppResult<Bundle> {
    let api = format!("{}/crm/v3", base(st, "hubspot", "https://api.hubapi.com"));
    let h = [("Authorization", format!("Bearer {token}"))];
    let mut b = Bundle::default();
    for archived in [false, true] {
        for o in hs_list(st, &format!("{api}/owners?archived={archived}"), &h, &mut b).await? {
            let name = format!("{} {}", s(&o["firstName"]), s(&o["lastName"])).trim().to_string();
            b.users.push(User { id: s(&o["id"]), email: s(&o["email"]), name });
        }
    }
    for p in get(st, &format!("{api}/pipelines/deals"), &h).await?["results"].as_array().into_iter().flatten() {
        for x in p["stages"].as_array().into_iter().flatten() {
            // Won is probability 1.0 and lost 0.0 on a closed stage (metadata values are strings).
            let closed = s(&x["metadata"]["isClosed"]) == "true";
            let kind = match (closed, s(&x["metadata"]["probability"]).parse::<f64>().unwrap_or(-1.0)) {
                (true, p) if p >= 1.0 => "won",
                (true, _) => "lost",
                _ => "open",
            };
            b.stages.push(SrcStage { id: s(&x["id"]), name: s(&x["label"]), kind: kind.into() });
        }
    }
    let list = |o: &str, props: &str, assoc: &str| {
        let assoc = if assoc.is_empty() { String::new() } else { format!("&associations={assoc}") };
        format!("{api}/objects/{o}?archived=false&properties={props}{assoc}")
    };
    for c in hs_list(st, &list("companies", "name,domain,phone,address,city,state,zip,country", ""), &h, &mut b).await?
    {
        let p = &c["properties"];
        b.accounts.push(Account {
            id: s(&c["id"]),
            name: s(&p["name"]),
            phone: s(&p["phone"]),
            website: s(&p["domain"]),
            street: s(&p["address"]),
            city: s(&p["city"]),
            region: s(&p["state"]),
            postal_code: s(&p["zip"]),
            country: s(&p["country"]),
            ..Default::default()
        });
    }
    let props = "firstname,lastname,email,phone,jobtitle,company,associatedcompanyid,address,city,state,zip,country";
    for c in hs_list(st, &list("contacts", props, ""), &h, &mut b).await? {
        let p = &c["properties"];
        b.contacts.push(Contact {
            id: s(&c["id"]),
            first_name: s(&p["firstname"]),
            last_name: s(&p["lastname"]),
            title: s(&p["jobtitle"]),
            email: s(&p["email"]),
            phone: s(&p["phone"]),
            account: s(&p["associatedcompanyid"]),
            account_name: s(&p["company"]),
            street: s(&p["address"]),
            city: s(&p["city"]),
            region: s(&p["state"]),
            postal_code: s(&p["zip"]),
            country: s(&p["country"]),
            ..Default::default()
        });
    }
    let props = "dealname,amount,dealstage,closedate,deal_currency_code,hubspot_owner_id,description,createdate";
    for d in hs_list(st, &list("deals", props, "companies,contacts"), &h, &mut b).await? {
        let p = &d["properties"];
        b.deals.push(Deal {
            id: s(&d["id"]),
            title: s(&p["dealname"]),
            account: hs_assoc(&d, "companies"),
            contact: hs_assoc(&d, "contacts"),
            amount: s(&p["amount"]),
            currency: s(&p["deal_currency_code"]),
            stage: s(&p["dealstage"]),
            close_date: s(&p["closedate"]),
            owner: s(&p["hubspot_owner_id"]),
            description: s(&p["description"]),
            created: s(&p["createdate"]),
            ..Default::default()
        });
    }
    // Engagements: (object, kind, subject, body); a missing scope skips that kind with a problem.
    let engagements = [
        ("notes", "note", "", "hs_note_body"),
        ("calls", "call", "hs_call_title", "hs_call_body"),
        ("meetings", "meeting", "hs_meeting_title", "hs_meeting_body"),
        ("emails", "email", "hs_email_subject", "hs_email_text"),
        ("tasks", "task", "hs_task_subject", "hs_task_body"),
    ];
    for (object, kind, subject, body) in engagements {
        let props = format!("{subject},{body},hs_timestamp,hubspot_owner_id,hs_task_status").replace(",,", ",");
        let url = list(object, props.trim_start_matches(','), "companies,contacts,deals");
        let rows = match hs_list(st, &url, &h, &mut b).await {
            Err(AppError::Api { code: "source_forbidden", .. }) => {
                b.problems.push(if kind == "task" { "tasks_unavailable" } else { "activities_unavailable" }.into());
                continue;
            }
            other => other?,
        };
        for e in rows {
            let p = &e["properties"];
            let a = Activity {
                id: s(&e["id"]),
                kind: kind.into(),
                subject: if subject.is_empty() { String::new() } else { s(&p[subject]) },
                body: s(&p[body]),
                // A task's hs_timestamp is its due date; for the others, when it happened.
                date: s(&p["hs_timestamp"]),
                done: kind != "task" || s(&p["hs_task_status"]) == "COMPLETED",
                account: hs_assoc(&e, "companies"),
                contact: hs_assoc(&e, "contacts"),
                deal: hs_assoc(&e, "deals"),
                owner: s(&p["hubspot_owner_id"]),
                ..Default::default()
            };
            if kind == "task" { b.tasks.push(a) } else { b.notes.push(a) }
        }
    }
    Ok(b)
}

// ---------------------------------------------------------------------------
// Pipedrive: API token (x-api-token) on the company domain; API v2 lists, v1 for users and notes
// ---------------------------------------------------------------------------

/// Every page of a Pipedrive v2 list: up to 500 per page, `additional_data.next_cursor`.
async fn pd_list(st: &AppState, url: &str, h: &[(&str, String)], b: &mut Bundle) -> AppResult<Vec<Value>> {
    let mut out = Vec::new();
    let mut cursor = String::new();
    for _ in 0..MAX_PAGES {
        let sep = if url.contains('?') { '&' } else { '?' };
        let next = if cursor.is_empty() { String::new() } else { format!("&cursor={}", url_encode(&cursor)) };
        let page = get(st, &format!("{url}{sep}limit=500{next}"), h).await?;
        out.extend(page["data"].as_array().cloned().unwrap_or_default());
        cursor = s(&page["additional_data"]["next_cursor"]);
        if cursor.is_empty() {
            return Ok(out);
        }
    }
    b.problems.push("truncated".into());
    Ok(out)
}

/// The primary (else first) value of Pipedrive's `emails` / `phones`.
fn pd_primary(v: &Value) -> String {
    let list = v.as_array().cloned().unwrap_or_default();
    list.iter().find(|x| x["primary"] == true).or(list.first()).map(|x| s(&x["value"])).unwrap_or_default()
}

async fn pipedrive(st: &AppState, host: &str, token: &str) -> AppResult<Bundle> {
    let root = base(st, "pipedrive", &format!("https://{host}"));
    let (v1, v2) = (format!("{root}/api/v1"), format!("{root}/api/v2"));
    let h = [("x-api-token", token.to_string())];
    let mut b = Bundle::default();
    for u in get(st, &format!("{v1}/users"), &h).await?["data"].as_array().into_iter().flatten() {
        b.users.push(User { id: s(&u["id"]), email: s(&u["email"]), name: s(&u["name"]) });
    }
    for x in pd_list(st, &format!("{v2}/stages"), &h, &mut b).await? {
        // Won and lost are a deal's status in Pipedrive, not a stage.
        b.stages.push(SrcStage { id: s(&x["id"]), name: s(&x["name"]), kind: "open".into() });
    }
    for o in pd_list(st, &format!("{v2}/organizations"), &h, &mut b).await? {
        let a = &o["address"];
        let street = [s(&a["route"]), s(&a["street_number"])].join(" ").trim().to_string();
        b.accounts.push(Account {
            id: s(&o["id"]),
            name: s(&o["name"]),
            street: if street.is_empty() { s(&a["value"]) } else { street },
            city: s(&a["locality"]),
            region: s(&a["admin_area_level_1"]),
            postal_code: s(&a["postal_code"]),
            country: s(&a["country"]),
            ..Default::default()
        });
    }
    for p in pd_list(st, &format!("{v2}/persons"), &h, &mut b).await? {
        b.contacts.push(Contact {
            id: s(&p["id"]),
            name: s(&p["name"]),
            first_name: s(&p["first_name"]),
            last_name: s(&p["last_name"]),
            email: pd_primary(&p["emails"]),
            phone: pd_primary(&p["phones"]),
            account: first_id(&p["org_id"]),
            ..Default::default()
        });
    }
    for d in pd_list(st, &format!("{v2}/deals"), &h, &mut b).await? {
        b.deals.push(Deal {
            id: s(&d["id"]),
            title: s(&d["title"]),
            account: first_id(&d["org_id"]),
            contact: first_id(&d["person_id"]),
            amount: s(&d["value"]),
            currency: s(&d["currency"]),
            stage: s(&d["stage_id"]),
            status: s(&d["status"]),
            close_date: Some(s(&d["expected_close_date"]))
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| s(&d["close_time"])),
            // Which of the two closed it: a deal lost once and won later has both.
            closed_date: Some(s(&d[if d["status"] == "lost" { "lost_time" } else { "won_time" }]))
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| s(&d["close_time"])),
            owner: s(&d["owner_id"]),
            created: s(&d["add_time"]),
            ..Default::default()
        });
    }
    for x in pd_list(st, &format!("{v2}/activities"), &h, &mut b).await? {
        b.tasks.push(Activity {
            id: format!("activity:{}", s(&x["id"])),
            kind: s(&x["type"]),
            subject: s(&x["subject"]),
            body: s(&x["note"]),
            // The due time, where it has one, is `HH:MM` in UTC.
            date: match (s(&x["due_date"]), s(&x["due_time"])) {
                (day, time) if !day.is_empty() && time.len() == 5 => format!("{day}T{time}:00Z"),
                (day, _) => day,
            },
            done: x["done"] == true,
            account: s(&x["org_id"]),
            contact: s(&x["person_id"]),
            deal: s(&x["deal_id"]),
            owner: s(&x["owner_id"]),
            ..Default::default()
        });
    }
    // Notes are a v1 list (start/limit paging).
    let mut start = 0u64;
    for page in 0..=MAX_PAGES {
        if page == MAX_PAGES {
            b.problems.push("truncated".into());
            break;
        }
        let v = get(st, &format!("{v1}/notes?start={start}&limit=500"), &h).await?;
        for n in v["data"].as_array().into_iter().flatten() {
            b.notes.push(Activity {
                id: format!("note:{}", s(&n["id"])),
                kind: "note".into(),
                body: s(&n["content"]),
                // `2026-01-31 21:00:00`, in UTC.
                date: match s(&n["add_time"]).replacen(' ', "T", 1) {
                    at if at.len() == 19 => at + "Z",
                    at => at,
                },
                account: s(&n["org_id"]),
                contact: s(&n["person_id"]),
                deal: s(&n["deal_id"]),
                owner: s(&n["user_id"]),
                ..Default::default()
            });
        }
        let more = &v["additional_data"]["pagination"];
        match more["next_start"].as_u64() {
            Some(next) if more["more_items_in_collection"] == true && next > start => start = next,
            _ => break,
        }
    }
    Ok(b)
}

// ---------------------------------------------------------------------------
// Freshsales (Freshworks CRM): API key, views for the lists, selectors for owners and stages
// ---------------------------------------------------------------------------

async fn fs_pages(st: &AppState, url: &str, key: &str, h: &[(&str, String)], b: &mut Bundle) -> AppResult<Vec<Value>> {
    let mut out = Vec::new();
    for page in 1..=MAX_PAGES {
        let sep = if url.contains('?') { '&' } else { '?' };
        let v = get(st, &format!("{url}{sep}page={page}&per_page=100"), h).await?;
        let rows = v[key].as_array().cloned().unwrap_or_default();
        let last = rows.is_empty() || v["meta"]["total_pages"].as_u64().is_some_and(|n| page as u64 >= n);
        out.extend(rows);
        if last {
            return Ok(out);
        }
    }
    b.problems.push("truncated".into());
    Ok(out)
}

/// The "All …" view of a list (its id differs between accounts), else the first view.
async fn fs_view(st: &AppState, api: &str, object: &str, h: &[(&str, String)]) -> AppResult<String> {
    let v = get(st, &format!("{api}/{object}/filters"), h).await?;
    let views = v["filters"].as_array().cloned().unwrap_or_default();
    let all = views.iter().find(|f| s(&f["name"]).to_lowercase().starts_with("all ")).or(views.first());
    all.map(|f| s(&f["id"])).filter(|id| !id.is_empty()).ok_or_else(|| source_error("Freshsales has no list view"))
}

fn fs_target(x: &Value) -> (String, String, String) {
    let id = s(&x["targetable_id"]);
    match s(&x["targetable_type"]).as_str() {
        "SalesAccount" => (id, String::new(), String::new()),
        "Contact" => (String::new(), id, String::new()),
        "Deal" => (String::new(), String::new(), id),
        _ => Default::default(),
    }
}

async fn freshsales(st: &AppState, host: &str, key: &str) -> AppResult<Bundle> {
    let path = if host.ends_with(".freshsales.io") { "/api" } else { "/crm/sales/api" };
    let api = format!("{}{path}", base(st, "freshsales", &format!("https://{host}")));
    let h = [("Authorization", format!("Token token={key}"))];
    let mut b = Bundle::default();
    for u in get(st, &format!("{api}/selector/owners"), &h).await?["users"].as_array().into_iter().flatten() {
        b.users.push(User { id: s(&u["id"]), email: s(&u["email"]), name: s(&u["display_name"]) });
    }
    for x in get(st, &format!("{api}/selector/deal_stages"), &h).await?["deal_stages"].as_array().into_iter().flatten()
    {
        let kind = match s(&x["forecast_type"]).to_lowercase().as_str() {
            "closed won" => "won",
            "closed lost" => "lost",
            _ => "open",
        };
        b.stages.push(SrcStage { id: s(&x["id"]), name: s(&x["name"]), kind: kind.into() });
    }
    let currencies: Vec<(String, String)> = get(st, &format!("{api}/selector/currencies"), &h)
        .await
        .map(|v| {
            v["currencies"].as_array().into_iter().flatten().map(|c| (s(&c["id"]), s(&c["currency_code"]))).collect()
        })
        .unwrap_or_default();
    let view = fs_view(st, &api, "sales_accounts", &h).await?;
    for a in fs_pages(st, &format!("{api}/sales_accounts/view/{view}"), "sales_accounts", &h, &mut b).await? {
        b.accounts.push(Account {
            id: s(&a["id"]),
            name: s(&a["name"]),
            phone: s(&a["phone"]),
            website: s(&a["website"]),
            street: s(&a["address"]),
            city: s(&a["city"]),
            region: s(&a["state"]),
            postal_code: s(&a["zipcode"]),
            country: s(&a["country"]),
            ..Default::default()
        });
    }
    let view = fs_view(st, &api, "contacts", &h).await?;
    for c in fs_pages(st, &format!("{api}/contacts/view/{view}?include=sales_accounts"), "contacts", &h, &mut b).await?
    {
        let account = [&c["sales_account_id"], &c["sales_accounts"], &c["sales_account_ids"]]
            .iter()
            .map(|v| first_id(v))
            .find(|x| !x.is_empty())
            .unwrap_or_default();
        b.contacts.push(Contact {
            id: s(&c["id"]),
            first_name: s(&c["first_name"]),
            last_name: s(&c["last_name"]),
            title: s(&c["job_title"]),
            email: s(&c["email"]),
            phone: Some(s(&c["mobile_number"])).filter(|p| !p.is_empty()).unwrap_or_else(|| s(&c["work_number"])),
            account,
            street: s(&c["address"]),
            city: s(&c["city"]),
            region: s(&c["state"]),
            postal_code: s(&c["zipcode"]),
            country: s(&c["country"]),
            ..Default::default()
        });
    }
    let view = fs_view(st, &api, "deals", &h).await?;
    for d in fs_pages(st, &format!("{api}/deals/view/{view}"), "deals", &h, &mut b).await? {
        let currency = currencies.iter().find(|(id, _)| *id == s(&d["currency_id"])).map(|c| c.1.clone());
        b.deals.push(Deal {
            id: s(&d["id"]),
            title: s(&d["name"]),
            account: s(&d["sales_account_id"]),
            amount: s(&d["amount"]),
            currency: currency.unwrap_or_default(),
            stage: s(&d["deal_stage_id"]),
            close_date: Some(s(&d["expected_close"])).filter(|x| !x.is_empty()).unwrap_or_else(|| s(&d["closed_date"])),
            closed_date: s(&d["closed_date"]),
            owner: s(&d["owner_id"]),
            created: s(&d["created_at"]),
            ..Default::default()
        });
    }
    for filter in ["open", "completed"] {
        for t in fs_pages(st, &format!("{api}/tasks?filter={filter}"), "tasks", &h, &mut b).await? {
            let (account, contact, deal) = fs_target(&t);
            b.tasks.push(Activity {
                id: format!("task:{}", s(&t["id"])),
                kind: "task".into(),
                subject: s(&t["title"]),
                body: s(&t["description"]),
                date: s(&t["due_date"]),
                done: filter == "completed",
                account,
                contact,
                deal,
                owner: s(&t["owner_id"]),
                ..Default::default()
            });
        }
    }
    // Logged calls and meetings ("sales activities"); notes have no list endpoint (docs/CRM-IMPORT.md).
    let types: Vec<(String, String)> = get(st, &format!("{api}/selector/sales_activity_types"), &h)
        .await
        .map(|v| {
            v["sales_activity_types"].as_array().into_iter().flatten().map(|t| (s(&t["id"]), s(&t["name"]))).collect()
        })
        .unwrap_or_default();
    match fs_pages(st, &format!("{api}/sales_activities"), "sales_activities", &h, &mut b).await {
        Ok(rows) => {
            for x in rows {
                let (account, contact, deal) = fs_target(&x);
                let kind = types.iter().find(|(id, _)| *id == s(&x["sales_activity_type_id"])).map(|t| t.1.clone());
                b.notes.push(Activity {
                    id: format!("activity:{}", s(&x["id"])),
                    kind: kind.unwrap_or_default(),
                    subject: s(&x["title"]),
                    body: s(&x["notes"]),
                    date: s(&x["start_date"]),
                    account,
                    contact,
                    deal,
                    owner: s(&x["owner_id"]),
                    ..Default::default()
                });
            }
        }
        Err(AppError::Api { code: "source_forbidden", .. }) => b.problems.push("notes_unavailable".into()),
        Err(e) => return Err(e),
    }
    b.problems.push("notes_unavailable".into());
    Ok(b)
}

// ---------------------------------------------------------------------------
// Bitrix24: inbound webhook (the secret is in the URL), classic CRM list methods, 50 per page
// ---------------------------------------------------------------------------

async fn bx_list(st: &AppState, hook: &str, method: &str, params: Value, b: &mut Bundle) -> AppResult<Vec<Value>> {
    let url = format!("{}/{method}.json", base_hook(st, hook));
    let mut out = Vec::new();
    let mut start = 0u64;
    for _ in 0..MAX_PAGES {
        let mut body = params.clone();
        body["start"] = json!(start);
        let v = call(st, Method::POST, &url, &[], Some(&body)).await?;
        if v["error"].is_string() {
            return Err(source_error(&format!("Bitrix24: {}", s(&v["error"]))));
        }
        out.extend(v["result"].as_array().cloned().unwrap_or_default());
        match v["next"].as_u64() {
            Some(next) if next > start => start = next,
            _ => return Ok(out),
        }
        // The standard plans drain two requests a second.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    b.problems.push("truncated".into());
    Ok(out)
}

/// The webhook, or its stand-in under the test server (`{test_base}/bitrix24/rest/1/code`).
fn base_hook(st: &AppState, hook: &str) -> String {
    match (&st.cfg.migrate.test_base, hook.split_once("/rest/")) {
        (Some(b), Some((_, path))) => format!("{b}/bitrix24/rest/{path}"),
        _ => hook.to_string(),
    }
}

/// The first value of a Bitrix24 multi-field (`PHONE`, `EMAIL`, `WEB`).
fn bx_multi(v: &Value) -> String {
    v.as_array().and_then(|a| a.first()).map(|x| s(&x["VALUE"])).unwrap_or_default()
}

/// Bitrix24 writes "0" for "no company / contact".
fn bx_id(v: &Value) -> String {
    Some(s(v)).filter(|x| x != "0").unwrap_or_default()
}

async fn bitrix24(st: &AppState, hook: &str) -> AppResult<Bundle> {
    let mut b = Bundle::default();
    for u in bx_list(st, hook, "user.get", json!({}), &mut b).await? {
        let name = format!("{} {}", s(&u["NAME"]), s(&u["LAST_NAME"])).trim().to_string();
        b.users.push(User { id: s(&u["ID"]), email: s(&u["EMAIL"]), name });
    }
    for x in bx_list(st, hook, "crm.status.list", json!({ "order": { "SORT": "ASC" } }), &mut b).await? {
        if !s(&x["ENTITY_ID"]).starts_with("DEAL_STAGE") {
            continue;
        }
        let kind = match s(&x["SEMANTICS"]).as_str() {
            "S" => "won",
            "F" => "lost",
            _ => "open",
        };
        b.stages.push(SrcStage { id: s(&x["STATUS_ID"]), name: s(&x["NAME"]), kind: kind.into() });
    }
    let params = json!({ "select": ["*", "PHONE", "EMAIL", "WEB"], "order": { "ID": "ASC" } });
    for c in bx_list(st, hook, "crm.company.list", params.clone(), &mut b).await? {
        b.accounts.push(Account {
            id: s(&c["ID"]),
            name: s(&c["TITLE"]),
            phone: bx_multi(&c["PHONE"]),
            email: bx_multi(&c["EMAIL"]),
            website: bx_multi(&c["WEB"]),
            street: s(&c["ADDRESS"]),
            city: s(&c["ADDRESS_CITY"]),
            region: s(&c["ADDRESS_PROVINCE"]),
            postal_code: s(&c["ADDRESS_POSTAL_CODE"]),
            country: s(&c["ADDRESS_COUNTRY"]),
            ..Default::default()
        });
    }
    for c in bx_list(st, hook, "crm.contact.list", params, &mut b).await? {
        b.contacts.push(Contact {
            id: s(&c["ID"]),
            first_name: s(&c["NAME"]),
            last_name: s(&c["LAST_NAME"]),
            title: s(&c["POST"]),
            email: bx_multi(&c["EMAIL"]),
            phone: bx_multi(&c["PHONE"]),
            account: bx_id(&c["COMPANY_ID"]),
            street: s(&c["ADDRESS"]),
            city: s(&c["ADDRESS_CITY"]),
            region: s(&c["ADDRESS_PROVINCE"]),
            postal_code: s(&c["ADDRESS_POSTAL_CODE"]),
            country: s(&c["ADDRESS_COUNTRY"]),
            ..Default::default()
        });
    }
    for d in bx_list(st, hook, "crm.deal.list", json!({ "select": ["*"], "order": { "ID": "ASC" } }), &mut b).await? {
        let status = match s(&d["STAGE_SEMANTIC_ID"]).as_str() {
            "S" => "won",
            "F" => "lost",
            _ => "open",
        };
        b.deals.push(Deal {
            id: s(&d["ID"]),
            title: s(&d["TITLE"]),
            account: bx_id(&d["COMPANY_ID"]),
            contact: bx_id(&d["CONTACT_ID"]),
            amount: s(&d["OPPORTUNITY"]),
            currency: s(&d["CURRENCY_ID"]),
            stage: s(&d["STAGE_ID"]),
            status: status.into(),
            close_date: s(&d["CLOSEDATE"]),
            owner: s(&d["ASSIGNED_BY_ID"]),
            description: s(&d["COMMENTS"]),
            created: s(&d["DATE_CREATE"]),
            ..Default::default()
        });
    }
    // Activities belong to a deal (2), contact (3) or company (4); leads (1) are not brought over.
    let params = json!({ "select": ["*"], "order": { "ID": "ASC" } });
    // Activities need an administrator's webhook; Bitrix24 says so with 401 or 403.
    let activities = match bx_list(st, hook, "crm.activity.list", params, &mut b).await {
        Err(AppError::Api { code: "source_forbidden" | "source_unauthorized", .. }) => {
            b.problems.push("tasks_unavailable".into());
            Vec::new()
        }
        other => other?,
    };
    for x in activities {
        let owner_id = s(&x["OWNER_ID"]);
        let (account, contact, deal) = match s(&x["OWNER_TYPE_ID"]).as_str() {
            "2" => (String::new(), String::new(), owner_id),
            "3" => (String::new(), owner_id, String::new()),
            "4" => (owner_id, String::new(), String::new()),
            _ => continue,
        };
        let kind = match s(&x["TYPE_ID"]).as_str() {
            "1" => "meeting",
            "2" => "call",
            "4" => "email",
            _ => "task",
        };
        let done = s(&x["COMPLETED"]) == "Y";
        let when = if done { s(&x["START_TIME"]) } else { s(&x["DEADLINE"]) };
        b.tasks.push(Activity {
            id: format!("activity:{}", s(&x["ID"])),
            kind: kind.into(),
            subject: s(&x["SUBJECT"]),
            body: s(&x["DESCRIPTION"]),
            date: if when.is_empty() { s(&x["DEADLINE"]) } else { when },
            done,
            account,
            contact,
            deal,
            owner: s(&x["RESPONSIBLE_ID"]),
            ..Default::default()
        });
    }
    Ok(b)
}

// ---------------------------------------------------------------------------
// Kommo (amoCRM): long-lived token of a private integration, API v4, 250 per page
// ---------------------------------------------------------------------------

async fn km_list(st: &AppState, url: &str, key: &str, h: &[(&str, String)], b: &mut Bundle) -> AppResult<Vec<Value>> {
    let mut out = Vec::new();
    for page in 1..=MAX_PAGES {
        let sep = if url.contains('?') { '&' } else { '?' };
        let v = get(st, &format!("{url}{sep}page={page}&limit=250"), h).await?;
        // 204 (no body) past the last page.
        let rows = v["_embedded"][key].as_array().cloned().unwrap_or_default();
        let last = rows.is_empty() || v["_links"]["next"].is_null();
        out.extend(rows);
        if last {
            return Ok(out);
        }
        tokio::time::sleep(Duration::from_millis(150)).await; // 7 requests a second at most
    }
    b.problems.push("truncated".into());
    Ok(out)
}

/// A Kommo field by code (PHONE, EMAIL, WEB, ADDRESS): its first value.
fn km_field(o: &Value, code: &str) -> String {
    o["custom_fields_values"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| s(&f["field_code"]) == code)
        .map(|f| first_value(&f["values"]))
        .unwrap_or_default()
}

fn first_value(v: &Value) -> String {
    v.as_array().and_then(|a| a.first()).map(|x| s(&x["value"])).unwrap_or_default()
}

async fn kommo(st: &AppState, host: &str, token: &str) -> AppResult<Bundle> {
    let api = format!("{}/api/v4", base(st, "kommo", &format!("https://{host}")));
    let h = [("Authorization", format!("Bearer {token}"))];
    let mut b = Bundle::default();
    let currency = s(&get(st, &format!("{api}/account"), &h).await?["currency"]);
    for u in km_list(st, &format!("{api}/users"), "users", &h, &mut b).await? {
        b.users.push(User { id: s(&u["id"]), email: s(&u["email"]), name: s(&u["name"]) });
    }
    for p in km_list(st, &format!("{api}/leads/pipelines"), "pipelines", &h, &mut b).await? {
        for x in p["_embedded"]["statuses"].as_array().into_iter().flatten() {
            // 142 is "closed – won" and 143 "closed – lost" in every pipeline.
            let kind = match s(&x["id"]).as_str() {
                "142" => "won",
                "143" => "lost",
                _ => "open",
            };
            b.stages.push(SrcStage { id: s(&x["id"]), name: s(&x["name"]), kind: kind.into() });
        }
    }
    for c in km_list(st, &format!("{api}/companies"), "companies", &h, &mut b).await? {
        b.accounts.push(Account {
            id: s(&c["id"]),
            name: s(&c["name"]),
            phone: km_field(&c, "PHONE"),
            email: km_field(&c, "EMAIL"),
            website: km_field(&c, "WEB"),
            street: km_field(&c, "ADDRESS"),
            ..Default::default()
        });
    }
    for c in km_list(st, &format!("{api}/contacts"), "contacts", &h, &mut b).await? {
        b.contacts.push(Contact {
            id: s(&c["id"]),
            name: s(&c["name"]),
            first_name: s(&c["first_name"]),
            last_name: s(&c["last_name"]),
            title: km_field(&c, "POSITION"),
            email: km_field(&c, "EMAIL"),
            phone: km_field(&c, "PHONE"),
            account: first_id(&c["_embedded"]["companies"]),
            ..Default::default()
        });
    }
    for d in km_list(st, &format!("{api}/leads?with=contacts"), "leads", &h, &mut b).await? {
        let contacts = d["_embedded"]["contacts"].as_array().cloned().unwrap_or_default();
        let main = contacts.iter().find(|c| c["is_main"] == true).or(contacts.first()).map(|c| s(&c["id"]));
        b.deals.push(Deal {
            id: s(&d["id"]),
            title: s(&d["name"]),
            account: first_id(&d["_embedded"]["companies"]),
            contact: main.unwrap_or_default(),
            amount: s(&d["price"]),
            currency: currency.clone(),
            stage: s(&d["status_id"]),
            close_date: unix(&d["closed_at"]),
            owner: s(&d["responsible_user_id"]),
            created: unix(&d["created_at"]),
            ..Default::default()
        });
    }
    for t in km_list(st, &format!("{api}/tasks"), "tasks", &h, &mut b).await? {
        let (account, contact, deal) = km_target(&t);
        // Kommo's built-in task types: 1 follow-up (a call), 2 meeting.
        let kind = match s(&t["task_type_id"]).as_str() {
            "1" => "call",
            "2" => "meeting",
            _ => "task",
        };
        let result = s(&t["result"]["text"]);
        b.tasks.push(Activity {
            id: format!("task:{}", s(&t["id"])),
            kind: kind.into(),
            subject: s(&t["text"]),
            body: result,
            date: unix(&t["complete_till"]),
            done: t["is_completed"] == true,
            account,
            contact,
            deal,
            owner: s(&t["responsible_user_id"]),
            ..Default::default()
        });
    }
    for (object, kind) in [("leads", "leads"), ("contacts", "contacts"), ("companies", "companies")] {
        for n in km_list(st, &format!("{api}/{object}/notes"), "notes", &h, &mut b).await? {
            let note_type = s(&n["note_type"]);
            let (kind_of, text) = match note_type.as_str() {
                "common" | "extended_service_message" => ("note", s(&n["params"]["text"])),
                "call_in" | "call_out" => {
                    ("call", [s(&n["params"]["phone"]), s(&n["params"]["text"])].join(" ").trim().to_string())
                }
                _ => continue, // system messages, SMS, attachments, geolocation
            };
            let id = s(&n["entity_id"]);
            let target = km_target(&json!({ "entity_type": kind, "entity_id": id }));
            b.notes.push(Activity {
                id: format!("note:{}:{}", object, s(&n["id"])),
                kind: kind_of.into(),
                body: text,
                date: unix(&n["created_at"]),
                account: target.0,
                contact: target.1,
                deal: target.2,
                owner: s(&n["responsible_user_id"]),
                ..Default::default()
            });
        }
    }
    Ok(b)
}

fn km_target(x: &Value) -> (String, String, String) {
    let id = s(&x["entity_id"]);
    match s(&x["entity_type"]).as_str() {
        "companies" => (id, String::new(), String::new()),
        "contacts" => (String::new(), id, String::new()),
        "leads" => (String::new(), String::new(), id),
        _ => Default::default(),
    }
}
