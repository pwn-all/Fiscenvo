//! Runtime configuration, read once from environment variables (see `.env.example`).

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use axum::http::StatusCode;
use sqlx::postgres::{PgConnectOptions, PgSslMode};

use crate::crypto::KdfParams;
use crate::error::{AppError, AppResult};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IpBinding {
    /// Session is valid only from the exact IP it was created from.
    Strict,
    /// Session is valid from the same /24 (IPv4) or /48 (IPv6) network.
    Subnet,
    Off,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub database_url: String,
    pub bind: SocketAddr,
    pub web_dir: PathBuf,
    pub cookie_secure: bool,
    pub trust_proxy: bool,
    pub ip_binding: IpBinding,
    pub session_ttl_secs: i64,
    pub session_idle_secs: i64,
    pub kdf: KdfParams,
    /// Allows plain-http and private-network e-invoicing endpoints. Development only.
    pub allow_insecure_asp: bool,
    /// Base URL used in email links, e.g. `https://books.example.ae`.
    pub public_url: String,
    /// `smtp://user:pass@host:587?tls=required` or `smtps://…:465`; email is disabled when unset.
    pub smtp_url: Option<String>,
    pub mail_from: String,
    /// Lets company SMTP servers sit on private networks (on-premises mail servers).
    pub allow_private_smtp: bool,
    /// Allows plaintext company SMTP to loopback addresses. Development and tests only.
    pub allow_insecure_smtp: bool,
    /// AI provider base URLs (override for gateways or tests).
    pub ai_anthropic_url: String,
    pub ai_openai_url: String,
    pub ai_xai_url: String,
    /// Qwen Cloud OpenAI-compatible base (the region of the key, e.g. `https://ap-southeast-1.maas.qwencloudapi.com/compatible-mode`).
    pub ai_qwen_url: String,
    pub ai_deepseek_url: String,
    pub ai_google_url: String,
    /// Stripe API base URL (override for tests).
    pub stripe_api_url: String,
    /// `DATA_RESIDENCY=ae`: company data may only be sent to the hosts in `residency_hosts`.
    pub residency_ae: bool,
    /// `RESIDENCY_ALLOWED_HOSTS`: in-country hosts (lowercase) the operator allows outbound calls to.
    pub residency_hosts: Vec<String>,
    /// Telegram and WhatsApp bots for the assistant (docs/MESSENGERS.md).
    pub messengers: crate::messengers::MessengerConfig,
    /// AI phone calls: the Twilio account and calling rules (docs/CALLS.md).
    pub calls: crate::calls::CallsConfig,
    /// `AGENT_KEY`: the autonomous assistant for AI outreach (docs/OUTREACH.md).
    pub agent: crate::outreach::AgentConfig,
    /// `BANK_BRIDGE_URL` and `BANK_BRIDGE_TOKEN`: the bank feed bridge (docs/BANK-CONNECTORS.md).
    pub bank_bridge: Option<crate::bankfeeds::Bridge>,
    /// How long one run under a bank connection's lease starts bridge calls (`bankfeeds::SYNC_BUDGET`; tests shorten it,
    /// never longer than the lease).
    pub bank_budget: std::time::Duration,
    /// Direct-debit instalments fall due as on this many days after today: 0, except in tests of what falls due later.
    pub dd_days_ahead: i64,
    /// Outbound webhooks: `WEBHOOK_KEY` and `ALLOW_PRIVATE_WEBHOOKS` (docs/WEBHOOKS.md).
    pub webhooks: crate::webhooks::WebhookConfig,
    /// OAuth apps for moving from Zoho Books, QuickBooks Online and Xero (docs/MIGRATION.md).
    pub migrate: crate::migrate::MigrateConfig,
    /// Plugins: `PLUGINS`, `PLUGIN_TRUSTED_KEYS`, `PLUGIN_REVOKED`, `PLUGIN_KEY` (docs/PLUGINS.md).
    pub plugins: crate::plugins::PluginConfig,
    /// Local mode: the data folder of this install (`local.rs`); `None` on a server.
    pub local: Option<PathBuf>,
    /// Exchange rates: `FX_PROVIDER`, `FX_API_KEY`, `FX_API_URL` (docs/FX-RATES.md).
    pub fx: crate::fx::FxConfig,
    /// `FTA_VENDOR_REGISTRATION`: the number the FTA gives the software vendor at certification, written into every
    /// VAT return file when set (docs/TAX-FILING.md "Return files").
    pub fta_registration: Option<String>,
    /// `FTA_VENDOR_NAME`: the software vendor's company name, written next to the registration number when set.
    pub fta_vendor_name: Option<String>,
    /// `CLAMD_URL`: the operator's ClamAV daemon that scans files from outside (`tcp://host:3310` or
    /// `unix:/run/clamav/clamd.ctl`; `files::scan`, docs/SECURITY-MODEL.md "Files from outside"). Off when unset.
    pub clamd: Option<String>,
    /// `CLAMD_FAIL_OPEN=true`: a file is taken unscanned when the scanner does not answer (logged); by default it is
    /// refused (`503 scanner_unavailable`).
    pub clamd_fail_open: bool,
    /// `DBSC=on`: Chrome's device-bound sessions (`dbsc.rs`). Off by default until checked with a real browser's
    /// refreshes: then no session is offered the binding and a bound one goes on without its cookie.
    pub dbsc: bool,
}

/// GLEIF's public LEI API (company wizard lookup).
pub const GLEIF_API: &str = "https://api.gleif.org";

fn var(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

fn num<T: std::str::FromStr>(name: &str, default: T) -> T {
    match std::env::var(name) {
        Ok(v) => v.parse().unwrap_or_else(|_| panic!("{name} must be a number")),
        Err(_) => default,
    }
}

fn flag(name: &str, default: bool) -> bool {
    matches!(var(name, if default { "true" } else { "false" }).as_str(), "1" | "true" | "yes")
}

impl Config {
    pub fn from_env() -> Self {
        Self::with_database(std::env::var("DATABASE_URL").expect("DATABASE_URL must be set"))
    }

    /// The environment's configuration with this database (local mode runs its own).
    pub fn with_database(database_url: String) -> Self {
        let ip_binding = match var("SESSION_IP_BINDING", "subnet").as_str() {
            "strict" => IpBinding::Strict,
            "off" => IpBinding::Off,
            "subnet" => IpBinding::Subnet,
            other => panic!("SESSION_IP_BINDING must be strict, subnet or off (got {other})"),
        };
        let residency_ae = match var("DATA_RESIDENCY", "off").as_str() {
            "off" => false,
            "ae" => true,
            other => panic!("DATA_RESIDENCY must be off or ae (got {other})"),
        };
        let cfg = Self {
            database_url,
            bind: var("BIND_ADDR", "0.0.0.0:8080").parse().expect("BIND_ADDR must be host:port"),
            web_dir: var("WEB_DIR", "../web/build").into(),
            cookie_secure: flag("COOKIE_SECURE", true),
            trust_proxy: flag("TRUST_PROXY", false),
            ip_binding,
            session_ttl_secs: num("SESSION_TTL_HOURS", 12i64) * 3600,
            session_idle_secs: num("SESSION_IDLE_MINUTES", 60i64) * 60,
            kdf: KdfParams {
                m_kib: num("ARGON2_MEMORY_KIB", 65_536),
                t: num("ARGON2_ITERATIONS", 3),
                p: num("ARGON2_PARALLELISM", 1),
            },
            allow_insecure_asp: flag("ALLOW_INSECURE_ASP", false),
            public_url: var("PUBLIC_URL", "http://localhost:8080").trim_end_matches('/').to_string(),
            smtp_url: std::env::var("SMTP_URL").ok().filter(|s| !s.is_empty()),
            mail_from: var("MAIL_FROM", "Fiscenvo <no-reply@localhost>"),
            allow_private_smtp: flag("ALLOW_PRIVATE_SMTP", false),
            allow_insecure_smtp: flag("ALLOW_INSECURE_SMTP", false),
            ai_anthropic_url: var("AI_ANTHROPIC_URL", "https://api.anthropic.com"),
            ai_openai_url: var("AI_OPENAI_URL", "https://api.openai.com"),
            ai_xai_url: var("AI_XAI_URL", "https://api.x.ai"),
            ai_qwen_url: var("AI_QWEN_URL", "https://maas.qwencloudapi.com/compatible-mode"),
            ai_deepseek_url: var("AI_DEEPSEEK_URL", "https://api.deepseek.com"),
            ai_google_url: var("AI_GOOGLE_URL", "https://generativelanguage.googleapis.com"),
            stripe_api_url: var("STRIPE_API_URL", "https://api.stripe.com"),
            residency_ae,
            residency_hosts: var("RESIDENCY_ALLOWED_HOSTS", "")
                .split(',')
                .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect(),
            messengers: crate::messengers::MessengerConfig::from_env(),
            calls: crate::calls::CallsConfig::from_env(),
            agent: crate::outreach::AgentConfig::from_env(),
            bank_bridge: crate::bankfeeds::Bridge::from_env(),
            bank_budget: crate::bankfeeds::SYNC_BUDGET,
            dd_days_ahead: 0,
            webhooks: crate::webhooks::WebhookConfig::from_env(),
            migrate: crate::migrate::MigrateConfig::from_env(),
            plugins: crate::plugins::PluginConfig::from_env(),
            local: None,
            fx: crate::fx::FxConfig::from_env(),
            fta_registration: std::env::var("FTA_VENDOR_REGISTRATION")
                .ok()
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty()),
            fta_vendor_name: std::env::var("FTA_VENDOR_NAME")
                .ok()
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty()),
            clamd: std::env::var("CLAMD_URL").ok().map(|u| u.trim().to_string()).filter(|u| !u.is_empty()),
            clamd_fail_open: flag("CLAMD_FAIL_OPEN", false),
            dbsc: match var("DBSC", "off").as_str() {
                "off" => false,
                "on" => true,
                other => panic!("DBSC must be on or off (got {other})"),
            },
        };
        if let Err(problems) = cfg.check_transport() {
            panic!("insecure configuration: {problems}");
        }
        cfg
    }

    /// Data residency: may company data be sent to this host? Always true outside residency mode.
    /// Every outbound call (HTTP and SMTP) goes through this check, via `residency_check`.
    pub fn outbound_allowed(&self, host: &str) -> bool {
        let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
        !self.residency_ae || self.residency_hosts.iter().any(|h| h.eq_ignore_ascii_case(host))
    }

    /// `outbound_allowed` as a handler error.
    pub fn residency_check(&self, host: &str) -> AppResult<()> {
        if self.outbound_allowed(host) {
            return Ok(());
        }
        Err(AppError::new(
            StatusCode::FORBIDDEN,
            "residency_blocked",
            format!("Data residency: {host} is not an approved in-country host"),
        ))
    }

    /// Whether the service at this URL may receive company data (shown in the UI).
    pub fn url_allowed(&self, url: &str) -> bool {
        url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| self.outbound_allowed(h))).unwrap_or(false)
    }

    /// Production (`COOKIE_SECURE=true`) refuses plaintext links: the public URL and the AI and Stripe
    /// overrides must be https, and PostgreSQL must use TLS, unless they are on this machine.
    pub fn check_transport(&self) -> Result<(), String> {
        let mut bad = Vec::new();
        // The instance mail server is an outbound processor too: data residency applies in every mode.
        let smtp_host = self.smtp_url.as_deref().and_then(|u| url::Url::parse(u).ok()?.host_str().map(str::to_string));
        if let Some(host) = smtp_host.filter(|h| !is_local(h) && !self.outbound_allowed(h)) {
            bad.push(format!("SMTP_URL host {host} is not in RESIDENCY_ALLOWED_HOSTS"));
        }
        if !self.cookie_secure {
            return if bad.is_empty() { Ok(()) } else { Err(bad.join("; ")) };
        }
        for (name, url) in [
            ("PUBLIC_URL", &self.public_url),
            ("AI_ANTHROPIC_URL", &self.ai_anthropic_url),
            ("AI_OPENAI_URL", &self.ai_openai_url),
            ("AI_XAI_URL", &self.ai_xai_url),
            ("AI_QWEN_URL", &self.ai_qwen_url),
            ("AI_DEEPSEEK_URL", &self.ai_deepseek_url),
            ("AI_GOOGLE_URL", &self.ai_google_url),
            ("STRIPE_API_URL", &self.stripe_api_url),
        ] {
            if !https_or_local(url) {
                bad.push(format!("{name} must be https unless it points to this machine (got {url})"));
            }
        }
        if let Some(u) = self.fx.url.as_ref().filter(|u| !https_or_local(u)) {
            bad.push(format!("FX_API_URL must be https unless it points to this machine (got {u})"));
        }
        if let Some(b) = self.bank_bridge.as_ref().filter(|b| !https_or_local(&b.url)) {
            bad.push(format!("BANK_BRIDGE_URL must be https unless it points to this machine (got {})", b.url));
        }
        if self.database_url.parse::<PgConnectOptions>().is_err() {
            bad.push("DATABASE_URL is not the address of a PostgreSQL database".into());
        } else if !db_secure(&self.database_url) {
            bad.push(
                "DATABASE_URL must use TLS (sslmode=require or verify-full) unless PostgreSQL runs on this machine"
                    .into(),
            );
        }
        if bad.is_empty() { Ok(()) } else { Err(bad.join("; ")) }
    }

    /// One line for the start-up log: transport checks, database link and data residency.
    pub fn posture(&self) -> String {
        let transport = if self.cookie_secure { "enforced" } else { "off (development)" };
        let db = match self.database_url.parse::<PgConnectOptions>() {
            Ok(o) if o.get_socket().is_some() => "unix socket".to_string(),
            Ok(o) => format!("{} (sslmode={:?})", o.get_host(), o.get_ssl_mode()).to_lowercase(),
            Err(_) => "unparsable URL".into(),
        };
        let residency = match (self.residency_ae, self.residency_hosts.is_empty()) {
            (false, _) => "off".to_string(),
            (true, true) => "UAE, no outbound hosts allowed".into(),
            (true, false) => format!("UAE, allowed hosts: {}", self.residency_hosts.join(", ")),
        };
        format!("security posture: TLS checks {transport}; database {db}; data residency {residency}")
    }

    /// `Secure` and the `__Host-` prefix on the session cookie. Local mode on plain http://localhost goes
    /// without: Safari drops `Secure` cookies there (Chrome and Firefox keep them), and the traffic never
    /// leaves this computer. Servers and local mode behind https keep both (docs/OPERATIONS.md "Local mode").
    pub fn secure_cookie(&self) -> bool {
        self.cookie_secure && !(self.local.is_some() && self.public_url.starts_with("http://"))
    }

    pub fn cookie_name(&self) -> &'static str {
        if self.secure_cookie() { "__Host-einv_sid" } else { "einv_sid" }
    }
}

/// `localhost` or a loopback address: traffic that never leaves this machine.
pub fn is_local(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn https_or_local(url: &str) -> bool {
    url::Url::parse(url)
        .is_ok_and(|u| u.scheme() == "https" || (u.scheme() == "http" && u.host_str().is_some_and(is_local)))
}

/// TLS to PostgreSQL, or a connection that stays on this machine (unix socket or loopback).
fn db_secure(url: &str) -> bool {
    url.parse::<PgConnectOptions>().is_ok_and(|o| {
        o.get_socket().is_some()
            || is_local(o.get_host())
            || matches!(o.get_ssl_mode(), PgSslMode::Require | PgSslMode::VerifyCa | PgSslMode::VerifyFull)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn cfg() -> Config {
        Config {
            database_url: "postgres://u:p@localhost/db".into(),
            bind: "127.0.0.1:0".parse().unwrap(),
            web_dir: "/nonexistent".into(),
            cookie_secure: true,
            trust_proxy: false,
            ip_binding: IpBinding::Subnet,
            session_ttl_secs: 1,
            session_idle_secs: 1,
            kdf: KdfParams { m_kib: 64, t: 1, p: 1 },
            allow_insecure_asp: false,
            public_url: "https://books.example.ae".into(),
            smtp_url: None,
            mail_from: "x <x@example.ae>".into(),
            ai_anthropic_url: "https://api.anthropic.com".into(),
            ai_openai_url: "https://api.openai.com".into(),
            ai_xai_url: "https://api.x.ai".into(),
            ai_qwen_url: "https://maas.qwencloudapi.com/compatible-mode".into(),
            ai_deepseek_url: "https://api.deepseek.com".into(),
            ai_google_url: "https://generativelanguage.googleapis.com".into(),
            stripe_api_url: "https://api.stripe.com".into(),
            residency_ae: false,
            residency_hosts: vec![],
            allow_private_smtp: false,
            allow_insecure_smtp: false,
            messengers: Default::default(),
            calls: Default::default(),
            agent: Default::default(),
            bank_bridge: None,
            bank_budget: crate::bankfeeds::SYNC_BUDGET,
            dd_days_ahead: 0,
            webhooks: Default::default(),
            migrate: Default::default(),
            plugins: Default::default(),
            local: None,
            fx: Default::default(),
            fta_registration: None,
            fta_vendor_name: None,
            clamd: None,
            clamd_fail_open: false,
            dbsc: false,
        }
    }

    #[test]
    fn docker_compose_passes_every_setting_on() {
        let (compose, example) = (include_str!("../../docker-compose.yml"), include_str!("../../.env.example"));
        // Set by the compose file and the image themselves, or read by Docker Compose alone.
        let own = ["POSTGRES_PASSWORD", "FISCENVO_IMAGE", "BIND_ADDR", "WEB_DIR"];
        for line in example.lines() {
            let Some((name, _)) = line.trim_start_matches("# ").split_once('=') else { continue };
            let setting = name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if setting && !own.contains(&name) {
                assert!(compose.contains(&format!("\n      {name}:")), "{name} in .env does not reach the app");
            }
        }
    }

    #[test]
    fn only_local_mode_on_plain_localhost_drops_the_secure_cookie() {
        assert!(cfg().secure_cookie());
        assert_eq!(cfg().cookie_name(), "__Host-einv_sid");
        let dev = Config { public_url: "http://localhost:8080".into(), ..cfg() };
        assert!(dev.secure_cookie(), "a server on localhost keeps it");
        let local = Config { public_url: "http://localhost:23456".into(), local: Some("/data".into()), ..cfg() };
        assert!(!local.secure_cookie());
        assert_eq!(local.cookie_name(), "einv_sid");
        let exposed = Config { public_url: "https://books.example.ae".into(), local: Some("/data".into()), ..cfg() };
        assert!(exposed.secure_cookie(), "local mode behind https keeps it");
        assert!(!Config { cookie_secure: false, ..cfg() }.secure_cookie());
    }

    #[test]
    fn production_refuses_plaintext_links() {
        assert_eq!(cfg().check_transport(), Ok(()));
        let c = Config { public_url: "http://books.example.ae".into(), ..cfg() };
        assert!(c.check_transport().unwrap_err().contains("PUBLIC_URL"));
        let c = Config { public_url: "http://localhost:8080".into(), ..cfg() };
        assert_eq!(c.check_transport(), Ok(()), "localhost may stay on http");
        let c = Config { ai_openai_url: "http://gateway.example.ae".into(), ..cfg() };
        assert!(c.check_transport().unwrap_err().contains("AI_OPENAI_URL"));
        let c = Config { stripe_api_url: "http://127.0.0.1:9".into(), ..cfg() };
        assert_eq!(c.check_transport(), Ok(()), "a local fake is fine");
        let c = Config { public_url: "http://x.ae".into(), cookie_secure: false, ..cfg() };
        assert_eq!(c.check_transport(), Ok(()), "development mode is not checked");
        let mut c = cfg();
        (c.residency_ae, c.smtp_url) = (true, Some("smtps://mail.example.com:465".into()));
        assert!(c.check_transport().unwrap_err().contains("SMTP_URL host mail.example.com"));
        c.residency_hosts = vec!["mail.example.com".into()];
        assert_eq!(c.check_transport(), Ok(()), "an allowed mail server");
    }

    #[test]
    fn production_requires_tls_to_a_remote_database() {
        for (url, ok) in [
            ("postgres://u:p@db.example.ae/books", false),
            ("postgres://u:p@db.example.ae/books?sslmode=prefer", false),
            ("postgres://u:p@db.example.ae/books?sslmode=require", true),
            ("postgres://u:p@db.example.ae/books?sslmode=verify-full", true),
            ("postgres://u:p@127.0.0.1:5432/books", true),
            ("postgres://u:p@[::1]/books", true),
            ("postgres:///books?host=/var/run/postgresql", true),
        ] {
            let c = Config { database_url: url.into(), ..cfg() };
            assert_eq!(c.check_transport().is_ok(), ok, "{url}");
        }
    }

    #[test]
    fn residency_allows_only_listed_hosts() {
        let off = cfg();
        assert!(off.outbound_allowed("api.anthropic.com"));
        let ae =
            Config { residency_ae: true, residency_hosts: vec!["ai.gateway.ae".into(), "127.0.0.1".into()], ..cfg() };
        assert!(ae.outbound_allowed("ai.gateway.ae"));
        assert!(ae.outbound_allowed("AI.Gateway.ae."));
        assert!(ae.outbound_allowed("127.0.0.1"));
        assert!(!ae.outbound_allowed("api.anthropic.com"));
        assert!(!ae.outbound_allowed("gateway.ae"));
        assert!(ae.url_allowed("https://ai.gateway.ae/v1"));
        assert!(!ae.url_allowed("https://api.stripe.com"));
        assert!(!ae.url_allowed("not a url"));
        assert!(matches!(ae.residency_check("api.x.ai"), Err(AppError::Api { code: "residency_blocked", .. })));
    }
}
