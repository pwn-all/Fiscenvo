//! Connectors to Accredited Service Providers (ASPs, "corner 2" of the UAE 5-corner model).
//!
//! * `sandbox`: built-in simulator that accepts any document that passed the pre-issue check.
//! * `http`: a small vendor-neutral protocol (see docs/E-INVOICING.md), meant to sit in front of an
//!   ASP's own API or be implemented by the ASP directly.
//!
//! The endpoint URL is configured by company admins, so outgoing requests refuse non-public
//! addresses (SSRF protection), ignore redirects and time out.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::company::AspSettings;
use crate::error::{AppError, AppResult};
use crate::invoices::EInvoiceState;
use crate::{AppState, rfc3339};

pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xC0) == 64) // carrier-grade NAT 100.64.0.0/10
                || o[0] >= 224)
        }
        IpAddr::V6(v6) => {
            // Global unicast only (NAT64 64:ff9b::/96 and the like reach IPv4 hosts), minus 2001::/23 (Teredo…),
            // documentation (2001:db8::/32, 3fff::/20) and 6to4 (2002::/16).
            let [s0, s1, ..] = v6.segments();
            (s0 & 0xe000) == 0x2000
                && !((s0 == 0x2001 && s1 < 0x200)
                    || (s0 == 0x2001 && s1 == 0xdb8)
                    || s0 == 0x2002
                    || (s0 == 0x3fff && s1 < 0x1000))
        }
    }
}

/// DNS resolver that only returns public addresses, so a hostname cannot point the server at
/// internal services (including via DNS rebinding, since the filtered result is what gets dialled).
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|a| is_public(a.ip())).collect();
            if addrs.is_empty() {
                return Err("refusing to connect to a non-public address".into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

pub fn client(allow_insecure: bool) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("Fiscenvo/", env!("CARGO_PKG_VERSION")))
        .min_tls_version(reqwest::tls::Version::TLS_1_2);
    let builder = if allow_insecure { builder } else { builder.https_only(true).dns_resolver(Arc::new(PublicOnly)) };
    builder.build().expect("HTTP client")
}

fn asp_error(message: impl Into<String>) -> AppError {
    AppError::new(StatusCode::FAILED_DEPENDENCY, "asp_error", message)
}

fn endpoint(st: &AppState, s: &AspSettings, path: &str) -> AppResult<reqwest::Url> {
    checked_url(st, s.endpoint_url.as_deref(), path)
}

/// Builds `{base}{path}` and refuses anything but public https endpoints (unless ALLOW_INSECURE_ASP).
pub fn checked_url(st: &AppState, base: Option<&str>, path: &str) -> AppResult<reqwest::Url> {
    let base = base.ok_or_else(|| asp_error("Endpoint URL is not configured"))?;
    let url =
        reqwest::Url::parse(&format!("{}{path}", base.trim_end_matches('/'))).map_err(|e| asp_error(e.to_string()))?;
    // IP literals bypass the resolver, so check them here.
    let literal = match url.host() {
        Some(url::Host::Ipv4(ip)) => Some(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => Some(IpAddr::V6(ip)),
        _ => None,
    };
    if !st.cfg.allow_insecure_asp && (url.scheme() != "https" || literal.is_some_and(|ip| !is_public(ip))) {
        return Err(asp_error("Endpoint must be a public https URL"));
    }
    st.cfg.residency_check(url.host_str().unwrap_or_default())?;
    Ok(url)
}

/// Maps the bridge protocol response `{ "id", "status", "message" }` to our state. Only a 4xx
/// (rejected) or a 2xx JSON object with a reference is recorded; anything else (5xx, a redirect, an
/// HTML error page, no `id`) is an `asp_error` and nothing changes, so a retry is safe.
async fn read_state(res: reqwest::Response, fallback_ref: Option<&str>) -> AppResult<EInvoiceState> {
    let code = res.status();
    let body: Value = res.json().await.unwrap_or_default();
    let message = body["message"].as_str().map(str::to_string);
    let blank = |r: &&str| !r.trim().is_empty();
    let asp_ref = body["id"].as_str().filter(blank).or(fallback_ref.filter(blank)).map(|r| r.trim().to_string());
    if !code.is_client_error() && (!code.is_success() || !body.is_object() || asp_ref.is_none()) {
        return Err(asp_error(
            message.unwrap_or_else(|| format!("Provider returned an unusable response (HTTP {code})")),
        ));
    }
    let status = if code.is_client_error() {
        "rejected"
    } else {
        match body["status"].as_str() {
            Some("accepted" | "delivered") => "accepted",
            Some("rejected") => "rejected",
            Some("failed") => "failed",
            _ => "submitted",
        }
    };
    Ok(EInvoiceState { status: status.into(), asp_ref, message, updated_at: Some(rfc3339(OffsetDateTime::now_utc())) })
}

pub async fn submit(st: &AppState, s: &AspSettings, xml: &str, uuid: Uuid) -> AppResult<EInvoiceState> {
    match s.provider.as_str() {
        "sandbox" => Ok(EInvoiceState {
            status: "accepted".into(),
            asp_ref: Some(format!("SANDBOX-{uuid}")),
            message: Some("Sandbox: validated locally, nothing was transmitted".into()),
            updated_at: Some(rfc3339(OffsetDateTime::now_utc())),
        }),
        "http" => {
            let mut req = st
                .asp_http
                .post(endpoint(st, s, "/documents")?)
                .header(reqwest::header::CONTENT_TYPE, "application/xml")
                .header("Idempotency-Key", uuid.to_string()) // retries never create duplicates
                .body(xml.to_string());
            if let Some(key) = &s.api_key {
                req = req.bearer_auth(key);
            }
            read_state(req.send().await.map_err(|e| asp_error(format!("Provider unreachable: {e}")))?, None).await
        }
        _ => Err(AppError::conflict("conflict", "No e-invoicing provider is configured (Settings → E-invoicing)")),
    }
}

pub async fn status(st: &AppState, s: &AspSettings, asp_ref: &str) -> AppResult<EInvoiceState> {
    match s.provider.as_str() {
        "sandbox" => Ok(EInvoiceState {
            status: "accepted".into(),
            asp_ref: Some(asp_ref.into()),
            message: Some("Sandbox: validated locally, nothing was transmitted".into()),
            updated_at: Some(rfc3339(OffsetDateTime::now_utc())),
        }),
        "http" => {
            let path =
                format!("/documents/{}", url::form_urlencoded::byte_serialize(asp_ref.as_bytes()).collect::<String>());
            let mut req = st.asp_http.get(endpoint(st, s, &path)?);
            if let Some(key) = &s.api_key {
                req = req.bearer_auth(key);
            }
            read_state(req.send().await.map_err(|e| asp_error(format!("Provider unreachable: {e}")))?, Some(asp_ref))
                .await
        }
        _ => Err(AppError::conflict("conflict", "No e-invoicing provider is configured")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_ip_filter() {
        for ip in [
            "10.0.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::a00:1",
            "::a9fe:a9fe",
            "2001::a9fe:a9fe",
            "2001:db8::1",
            "2002:a9fe:a9fe::1",
            "3fff::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} must be blocked");
        }
        for ip in ["1.1.1.1", "94.200.1.1", "2a00:1450:4001::200e"] {
            assert!(is_public(ip.parse().unwrap()), "{ip} must be allowed");
        }
    }
}
