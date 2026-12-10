//! Runtime configuration, read once from environment variables (see `.env.example`).

use std::net::SocketAddr;
use std::path::PathBuf;

use crate::crypto::KdfParams;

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
    /// AI provider base URLs (override for gateways or tests).
    pub ai_anthropic_url: String,
    pub ai_openai_url: String,
    pub ai_xai_url: String,
    pub ai_google_url: String,
    /// Stripe API base URL (override for tests).
    pub stripe_api_url: String,
}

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
        let ip_binding = match var("SESSION_IP_BINDING", "subnet").as_str() {
            "strict" => IpBinding::Strict,
            "off" => IpBinding::Off,
            "subnet" => IpBinding::Subnet,
            other => panic!("SESSION_IP_BINDING must be strict, subnet or off (got {other})"),
        };
        Self {
            database_url: std::env::var("DATABASE_URL").expect("DATABASE_URL must be set"),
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
            ai_anthropic_url: var("AI_ANTHROPIC_URL", "https://api.anthropic.com"),
            ai_openai_url: var("AI_OPENAI_URL", "https://api.openai.com"),
            ai_xai_url: var("AI_XAI_URL", "https://api.x.ai"),
            ai_google_url: var("AI_GOOGLE_URL", "https://generativelanguage.googleapis.com"),
            stripe_api_url: var("STRIPE_API_URL", "https://api.stripe.com"),
        }
    }

    pub fn cookie_name(&self) -> &'static str {
        if self.cookie_secure { "__Host-einv_sid" } else { "einv_sid" }
    }
}
