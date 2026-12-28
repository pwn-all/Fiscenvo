//! Optional AI assistant: Claude (Anthropic Messages API), ChatGPT (OpenAI), Grok (xAI), Qwen, DeepSeek or Gemini
//! (Google `generateContent`, which keeps nothing server-side, unlike the stored-by-default Interactions API).
//!
//! Used for two narrow tasks with JSON-schema-constrained output:
//! reading a purchase invoice into an expense suggestion, and reviewing a tax return before approval.
//! It is off by default, per company: an owner or admin switches AI on for the company and accepts
//! responsibility for it (`put_switch`), then picks a provider with explicit consent because decrypted
//! documents are sent to it. While AI is off nothing reaches a model: `load` refuses every AI feature,
//! and API tokens and AI connectors cannot open the company at all. Every call is audited.

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};
use crate::{AppState, rfc3339};

pub const PROVIDERS: [&str; 7] = ["none", "anthropic", "openai", "xai", "google", "qwen", "deepseek"];

/// A selectable model with its price tier. Defaults are the cheapest tier so a company does not burn
/// its balance by accident; stronger models are an explicit choice in Settings → AI assistant.
pub struct ModelInfo {
    pub id: &'static str,
    pub tier: &'static str,
    /// USD per million input / output tokens, where verified.
    pub price: Option<(f64, f64)>,
}

// shortcut: model ids and prices change often; any other id can still be typed in settings.
pub const CATALOG: [(&str, &[ModelInfo]); 6] = [
    (
        "anthropic",
        &[
            ModelInfo { id: "claude-haiku-5-5", tier: "economy", price: Some((0.10, 0.50)) },
            ModelInfo { id: "claude-sonnet-5-5", tier: "balanced", price: Some((2.0, 10.0)) },
            ModelInfo { id: "claude-opus-5-5", tier: "best", price: Some((4.0, 20.0)) },
        ],
    ),
    (
        "openai",
        &[
            ModelInfo { id: "gpt-6-luna", tier: "economy", price: None },
            ModelInfo { id: "gpt-6.1-terra", tier: "balanced", price: None },
            ModelInfo { id: "gpt-6.2-sol", tier: "best", price: None },
        ],
    ),
    (
        "xai",
        &[
            ModelInfo { id: "grok-4.3", tier: "economy", price: None },
            ModelInfo { id: "grok-4.7", tier: "best", price: None },
        ],
    ),
    (
        // Verified 10 Dec 2026 (aistudio.google.com/docs/models, /docs/pricing, paid tier, prompts <= 200k).
        "google",
        &[
            ModelInfo { id: "gemini-3.5-flash-lite", tier: "economy", price: Some((0.30, 2.50)) },
            ModelInfo { id: "gemini-4-hydrogen", tier: "balanced", price: Some((1.50, 7.50)) },
            ModelInfo { id: "gemini-4-carbon", tier: "best", price: Some((4.0, 20.0)) },
        ],
    ),
    (
        // Qwen Cloud (Alibaba Cloud Model Studio), OpenAI-compatible mode; verified 11 Dec 2026.
        "qwen",
        &[
            ModelInfo { id: "qwen3.8-flash", tier: "economy", price: None },
            ModelInfo { id: "qwen3.8-max", tier: "balanced", price: None },
            ModelInfo { id: "qwen4-max", tier: "best", price: None },
        ],
    ),
    (
        // DeepSeek API, OpenAI-compatible; verified 11 Dec 2026. Only deepseek-flash reads images.
        "deepseek",
        &[
            ModelInfo { id: "deepseek-flash", tier: "economy", price: None },
            ModelInfo { id: "deepseek-v4-pro", tier: "best", price: None },
        ],
    ),
];

pub fn default_model(provider: &str) -> &'static str {
    CATALOG.iter().find(|(p, _)| *p == provider).map(|(_, models)| models[0].id).unwrap_or("")
}

fn catalog_json() -> Value {
    CATALOG
        .iter()
        .map(|(p, models)| {
            let list: Vec<Value> = models
                .iter()
                .map(|m| json!({ "id": m.id, "tier": m.tier, "input_per_mtok": m.price.map(|p| p.0), "output_per_mtok": m.price.map(|p| p.1) }))
                .collect();
            (p.to_string(), json!(list))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AiSettings {
    pub provider: String,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub consent: bool,
    /// `None` until an admin saves voice options (a PUT without `voice` keeps the stored ones).
    pub voice: Option<VoiceSettings>,
    /// The company these settings belong to, so a refused key raises an alert there. Never stored.
    #[serde(skip)]
    pub company: Option<uuid::Uuid>,
}

/// Company-wide voice options. Personal ones (auto-send, reading replies aloud) stay on the device.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct VoiceSettings {
    /// Speech-to-text: "auto" (the AI provider when it has speech, otherwise the browser),
    /// "browser" (Web Speech API), "openai", "xai", "google" or "off".
    pub input: String,
    /// Replies read aloud by "browser" (on the device), "xai" or "google".
    pub output: String,
    /// Key of the speech provider when it is not the AI provider.
    pub api_key: Option<String>,
    pub model: Option<String>,
    /// Voice id for spoken replies (xAI or Gemini).
    pub voice: Option<String>,
}

pub const VOICE_INPUTS: [&str; 6] = ["auto", "browser", "openai", "xai", "google", "off"];
/// Providers that transcribe speech.
pub const SPEECH_PROVIDERS: [&str; 3] = ["openai", "xai", "google"];
/// Providers that voice replies.
pub const VOICE_OUTPUTS: [&str; 3] = ["browser", "xai", "google"];

/// Verified 10 Dec 2026: OpenAI recommends `gpt-transcribe` (whisper-1 and gpt-4o-*-transcribe shut
/// down 26 Feb 2027); xAI's REST speech-to-text model is `grok-voice-transcribe-2.0`; Gemini
/// transcribes inline audio when asked to (the economy Flash-Lite model is plenty for short commands).
pub fn default_stt_model(provider: &str) -> &'static str {
    match provider {
        "openai" => "gpt-transcribe",
        "xai" => "grok-voice-transcribe-2.0",
        "google" => "gemini-3.5-flash-lite",
        _ => "",
    }
}

/// Base URL of a provider's API, to check it against data residency.
fn provider_url<'a>(cfg: &'a crate::config::Config, provider: &str) -> &'a str {
    match provider {
        "anthropic" => &cfg.ai_anthropic_url,
        "openai" => &cfg.ai_openai_url,
        "xai" => &cfg.ai_xai_url,
        "qwen" => &cfg.ai_qwen_url,
        "deepseek" => &cfg.ai_deepseek_url,
        _ => &cfg.ai_google_url,
    }
}

/// Default voice for spoken replies.
pub fn default_voice(output: &str) -> &'static str {
    if output == "google" { "Kore" } else { "eve" }
}

impl AiSettings {
    pub fn enabled(&self) -> bool {
        self.provider != "none" && !self.provider.is_empty() && self.api_key.is_some() && self.consent
    }
    pub fn model(&self) -> String {
        self.model.clone().unwrap_or_else(|| default_model(&self.provider).into())
    }
    pub fn voice(&self) -> VoiceSettings {
        self.voice.clone().unwrap_or_default()
    }
    /// Cloud speech-to-text provider the voice input asks for, if any.
    fn speech_cloud(&self) -> Option<&str> {
        match self.voice.as_ref().map_or("auto", |v| if v.input.is_empty() { "auto" } else { &v.input }) {
            "auto" if SPEECH_PROVIDERS.contains(&self.provider.as_str()) => Some(&self.provider),
            p => SPEECH_PROVIDERS.iter().copied().find(|s| *s == p),
        }
    }
    /// Key for a speech provider: the voice key, or the AI key when the AI provider is the same.
    fn speech_key(&self, provider: &str) -> Option<String> {
        if !self.consent {
            return None;
        }
        let voice_key =
            self.voice.as_ref().and_then(|v| v.api_key.clone()).filter(|_| self.speech_cloud() == Some(provider));
        voice_key.or_else(|| (self.provider == provider).then(|| self.api_key.clone()).flatten())
    }
    /// Speech-to-text provider and key, when speech is transcribed in the cloud.
    pub fn speech_provider(&self) -> Option<(String, String)> {
        let p = self.speech_cloud()?;
        self.speech_key(p).map(|k| (p.to_string(), k))
    }
    /// Effective input engine for the client: "openai", "xai", "google", "browser" or "off".
    pub fn voice_input(&self) -> String {
        let input = self.voice.as_ref().map_or("auto", |v| if v.input.is_empty() { "auto" } else { &v.input });
        match (self.speech_provider(), input) {
            (Some((p, _)), _) => p,
            (None, "auto" | "browser") => "browser".into(),
            _ => "off".into(), // a cloud engine without a usable key never falls back to Google silently
        }
    }
    /// Provider and key for spoken replies, when replies are voiced in the cloud.
    pub fn tts(&self) -> Option<(String, String)> {
        let output = self.voice().output;
        if !["xai", "google"].contains(&output.as_str()) {
            return None;
        }
        self.speech_key(&output).map(|k| (output, k))
    }
}

/// Version of the responsibility statement an owner or admin accepts when switching AI on.
pub const CONSENT_VERSION: i32 = 1;

pub fn ai_disabled() -> AppError {
    AppError::new(
        StatusCode::FORBIDDEN,
        "ai_disabled",
        "AI is switched off for this company. An owner or admin can switch it on in Settings → AI.",
    )
}

/// Settings for an AI feature: refused while AI is switched off for the company.
pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<AiSettings> {
    if !ctx.ai_enabled {
        return Err(ai_disabled());
    }
    stored(st, ctx).await
}

async fn stored(st: &AppState, ctx: &CompanyCtx) -> AppResult<AiSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT ai_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    let mut s: AiSettings =
        enc.map(|d| open_doc(&ctx.dek, "companies-ai", ctx.id, &d)).transpose().map(Option::unwrap_or_default)?;
    s.company = Some(ctx.id);
    Ok(s)
}

/// Whether AI is on, who switched it on and when.
async fn switch_json(st: &AppState, company: uuid::Uuid) -> AppResult<Value> {
    let r = sqlx::query(
        "SELECT c.ai_enabled, c.ai_enabled_at, c.ai_consent_version, u.name FROM companies c \
         LEFT JOIN users u ON u.id = c.ai_enabled_by WHERE c.id = $1",
    )
    .bind(company)
    .fetch_one(&st.db)
    .await?;
    let on: bool = r.get("ai_enabled");
    Ok(json!({
        "ai_enabled": on,
        "ai_enabled_by": if on { r.get::<Option<String>, _>("name") } else { None },
        "ai_enabled_at": if on { r.get::<Option<time::OffsetDateTime>, _>("ai_enabled_at").map(rfc3339) } else { None },
        "ai_consent_version": r.get::<Option<i32>, _>("ai_consent_version"),
    }))
}

async fn with_switch(st: &AppState, ctx: &CompanyCtx, s: &AiSettings) -> AppResult<Json<Value>> {
    let mut out = settings_out(s);
    if let (Some(o), Value::Object(sw)) = (out.as_object_mut(), switch_json(st, ctx.id).await?) {
        o.extend(sw);
    }
    out["key_alert"] = match key_event(&st.db, ctx.id, &key_fingerprint(s.api_key.as_deref())).await? {
        Some((action, at, _)) if action != "ai.key_ok" && action != "ai.key_replaced" => {
            json!({ "kind": action.trim_start_matches("ai."), "at": rfc3339(at) })
        }
        _ => Value::Null,
    };
    Ok(Json(out))
}

/// The latest event about the AI key with fingerprint `key`: refused (`ai.key_rejected`, `ai.no_credit`),
/// checked (`ai.key_ok`) or saved (`ai.key_replaced`), or a later save of another key (then `key` is no
/// longer the company's). A refusal stands until the key is checked or replaced. Events about other keys
/// (a check of an earlier key that finished late) never hide this key's. `(action, when, key fingerprint)`.
async fn key_event(
    db: &sqlx::PgPool,
    company: uuid::Uuid,
    key: &str,
) -> AppResult<Option<(String, time::OffsetDateTime, Option<String>)>> {
    // The literal list matches the partial index `audit_ai_key_idx`; events without `key` predate fingerprints.
    Ok(sqlx::query_as(
        "SELECT action, created_at, details->>'key' FROM audit_log WHERE company_id = $1 \
         AND action IN ('ai.key_rejected', 'ai.no_credit', 'ai.key_ok', 'ai.key_replaced') \
         AND (coalesce(details->>'key', $2) = $2 OR action = 'ai.key_replaced') ORDER BY id DESC LIMIT 1",
    )
    .bind(company)
    .bind(key)
    .fetch_optional(db)
    .await?)
}

/// A short fingerprint of a key (12 hex digits of SHA-256): tells keys apart in the audit log without
/// revealing anything about them.
fn key_fingerprint(key: Option<&str>) -> String {
    use sha2::Digest;
    crate::crypto::hex(&sha2::Sha256::digest(key.unwrap_or_default().as_bytes())[..6])
}

/// What a provider's refusal means for the company: `"no_credit"`, `"key_rejected"`, `"key_forbidden"` (no
/// alert: the key works, not for this request) or `None` (anything else,
/// such as a rate limit or a bad request). Matched on the provider's error code and specific phrases only,
/// so a per-minute rate limit or a tool named `get_balance_sheet` in a schema error is not "no credit".
fn classify(status: StatusCode, err: &Value) -> Option<&'static str> {
    let message = err["message"].as_str().or(err.as_str()).unwrap_or_default();
    let m = format!("{message} {} {} {}", err["code"], err["type"], err["status"]).to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    const NO_CREDIT: [&str; 13] = [
        "insufficient_quota",
        "exceeded your current quota",
        "quota exhausted",
        "credit balance",
        "insufficient balance",
        "insufficient_balance",
        "balance is too low",
        "any credits",
        "available credits",
        "out of credits",
        "spending limit",
        "arrearage",
        "payment required",
    ];
    const BAD_KEY: [&str; 7] = [
        "invalid_api_key",
        "invalid api key",
        "incorrect api key",
        "api key not valid",
        "api_key_invalid",
        "api key expired",
        "invalid x-api-key",
    ];
    if status == StatusCode::PAYMENT_REQUIRED || has(&NO_CREDIT) {
        Some("no_credit")
    } else if status == StatusCode::UNAUTHORIZED || has(&BAD_KEY) {
        Some("key_rejected")
    } else if status == StatusCode::FORBIDDEN && has(&["api key", "api_key"]) {
        // A key without permission for this request (a model, say) is not revoked.
        Some(if has(&["permission"]) { "key_forbidden" } else { "key_rejected" })
    } else {
        None
    }
}

/// A provider's refusal. A dead key or an empty balance stops every AI feature until someone acts, so
/// it gets its own code and an alert to owners and admins: once per change, again after a day if it
/// still happens (the alert emails are rate-limited per recipient as well).
async fn refused(
    st: &AppState,
    provider: &str,
    company: Option<uuid::Uuid>,
    key: Option<&str>,
    status: StatusCode,
    err: &Value,
) -> AppError {
    let message = err["message"].as_str().or(err.as_str()).unwrap_or("unknown");
    let (code, text) = match classify(status, err) {
        Some("no_credit") => ("ai_no_credit", "The AI provider refused: no credit or quota left on this key"),
        Some("key_rejected") => {
            ("ai_key_rejected", "The AI provider rejected the key: it may have expired or been revoked")
        }
        // Not the provider's words: they can quote part of the key.
        Some(_) => {
            return ai_error(format!(
                "{provider} error {status}: this key has no permission for this request (check the model and the key's permissions)"
            ));
        }
        None => return ai_error(format!("{provider} error {status}: {message}")),
    };
    let action = if code == "ai_no_credit" { "ai.no_credit" } else { "ai.key_rejected" };
    if let Some(c) = company {
        let fp = key_fingerprint(key);
        let day_ago = time::OffsetDateTime::now_utc() - time::Duration::days(1);
        match key_event(&st.db, c, &fp).await {
            // Another key was saved since this request started: the refusal is about the old one.
            Ok(Some((_, _, Some(last)))) if last != fp => {}
            Ok(Some((last, at, _))) if last == action && at > day_ago => {}
            _ => crate::audit(&st.db, Some(c), None, action, json!({ "provider": provider, "key": fp }), "").await,
        }
    }
    // Not the provider's own words: they can quote part of the key, and every member sees this error.
    tracing::info!(provider, %status, code, "AI provider refused the key");
    AppError::new(StatusCode::FAILED_DEPENDENCY, code, format!("{text} ({provider})"))
}

#[derive(Deserialize)]
pub struct SwitchIn {
    /// Required: an empty or misspelled body must not switch AI off (which revokes grants and rotates).
    enabled: bool,
    /// The owner or admin accepts responsibility for AI in this company (required to switch it on).
    #[serde(default)]
    consent: bool,
}

/// Switches AI on or off for the company: an owner's or admin's decision (never a token's). Switching
/// off revokes every token and AI connector grant for the company and rotates the company key, so a
/// copy of a token secret plus an old database dump cannot read anything written afterwards.
pub async fn put_switch(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<SwitchIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    if req.enabled {
        if !req.consent {
            return Err(AppError::field("consent", "required"));
        }
        sqlx::query(
            "UPDATE companies SET ai_enabled = true, ai_enabled_by = $2, ai_enabled_at = now(), ai_consent_version = $3 \
             WHERE id = $1",
        )
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .bind(CONSENT_VERSION)
        .execute(&st.db)
        .await?;
        ctx.audit(&st.db, "ai.enabled", json!({ "consent_version": CONSENT_VERSION })).await;
    } else if ctx.ai_enabled {
        let mut tx = crate::db::begin(&st.db).await?;
        sqlx::query(
            // The messenger and autonomous assistants need AI: they go off too (token grants, revoked below).
            "UPDATE companies SET ai_enabled = false, ai_enabled_by = NULL, ai_enabled_at = NULL, \
             ai_consent_version = NULL, messenger_enabled = false, agent_enabled = false WHERE id = $1",
        )
        .bind(ctx.id)
        .execute(&mut *tx)
        .await?;
        let revoked: i64 = sqlx::query_scalar(
            // Plugin background grants are not AI access: they stay (docs/PLUGINS.md).
            "WITH d AS (DELETE FROM token_company_keys WHERE company_id = $1 \
               AND token_id NOT IN (SELECT id FROM api_tokens WHERE kind = 'plugin') RETURNING 1) SELECT count(*) FROM d",
        )
        .bind(ctx.id)
        .fetch_one(&mut *tx)
        .await?;
        crate::integrations::drop_orphans(&mut tx).await?;
        let version = crate::team::rotate(&mut tx, &ctx).await?;
        tx.commit().await?;
        ctx.audit(&st.db, "ai.disabled", json!({ "grants_revoked": revoked, "key_version": version })).await;
    }
    Ok(Json(switch_json(&st, ctx.id).await?))
}

fn settings_out(s: &AiSettings) -> Value {
    let provider = if s.provider.is_empty() { "none" } else { &s.provider };
    let v = s.voice();
    let cloud = s.speech_cloud().unwrap_or_default();
    let voice = json!({
        "input": if v.input.is_empty() { "auto" } else { &v.input },
        "output": if VOICE_OUTPUTS.contains(&v.output.as_str()) { &v.output } else { "browser" },
        "has_api_key": v.api_key.is_some(),
        "model": v.model.clone().unwrap_or_else(|| default_stt_model(cloud).into()),
        "voice": v.voice.clone().unwrap_or_else(|| default_voice(&v.output).into()),
        "engine": s.voice_input(),
        "speaker": s.tts().map_or_else(|| "browser".into(), |(p, _)| p),
    });
    json!({ "provider": provider, "model": s.model(), "has_api_key": s.api_key.is_some(), "consent": s.consent,
            "catalog": catalog_json(), "voice": voice })
}

pub async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    with_switch(&st, &ctx, &stored(&st, &ctx).await?).await
}

pub async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<AiSettings>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let cloud_voice = req.voice.as_ref().is_some_and(|v| {
        SPEECH_PROVIDERS.contains(&v.input.as_str()) || ["xai", "google"].contains(&v.output.as_str())
    });
    if (req.provider != "none" || cloud_voice) && !ctx.ai_enabled {
        return Err(ai_disabled()); // a provider is chosen after someone took responsibility for AI
    }
    let mut current = stored(&st, &ctx).await?;
    let previous = current.clone();
    let mut e = Errors::default();
    if !PROVIDERS.contains(&req.provider.as_str()) {
        e.add("provider", "invalid");
    } else if req.provider != "none" && !st.cfg.url_allowed(provider_url(&st.cfg, &req.provider)) {
        e.add("provider", "residency_blocked");
    }
    if req.provider != "none" && !req.consent {
        e.add("consent", "required");
    }
    e.opt_text("model", &req.model, 100);
    e.opt_text("api_key", &req.api_key, 4096);
    if req.provider != "none"
        && req.api_key.is_none()
        && (current.api_key.is_none() || current.provider != req.provider)
    {
        e.add("api_key", "required");
    }
    let voice = req.voice.clone().map(|mut v| {
        if v.input.is_empty() {
            v.input = "auto".into();
        }
        if v.output.is_empty() {
            v.output = "browser".into();
        }
        v
    });
    if let Some(v) = &voice {
        if !VOICE_INPUTS.contains(&v.input.as_str()) {
            e.add("voice.input", "invalid");
        }
        if !VOICE_OUTPUTS.contains(&v.output.as_str()) {
            e.add("voice.output", "invalid");
        }
        e.opt_text("voice.model", &v.model, 100);
        e.opt_text("voice.voice", &v.voice, 100);
        e.opt_text("voice.api_key", &v.api_key, 4096);
        if SPEECH_PROVIDERS.contains(&v.input.as_str()) && !req.consent {
            e.add("consent", "required");
        }
        // Browser speech recognition sends the audio to the browser vendor's cloud.
        let input_blocked = match v.input.as_str() {
            "browser" => st.cfg.residency_ae,
            p if SPEECH_PROVIDERS.contains(&p) => !st.cfg.url_allowed(provider_url(&st.cfg, p)),
            _ => false,
        };
        if input_blocked {
            e.add("voice.input", "residency_blocked");
        }
        if ["xai", "google"].contains(&v.output.as_str()) && !st.cfg.url_allowed(provider_url(&st.cfg, &v.output)) {
            e.add("voice.output", "residency_blocked");
        }
    }
    e.finish()?;
    let key_replaced = req.api_key.is_some() || req.provider != current.provider;
    if req.provider != current.provider {
        current.api_key = None; // a key never moves to another provider
    }
    current.provider = req.provider;
    current.model = req.model.filter(|m| m != default_model(&current.provider));
    current.consent = req.consent;
    if req.api_key.is_some() {
        current.api_key = req.api_key;
    }
    let new_voice_key = voice.as_ref().is_some_and(|v| v.api_key.is_some());
    if let Some(mut v) = voice {
        let old = current.voice();
        v.api_key = v.api_key.or(old.api_key);
        v.model = v.model.or(old.model);
        current.voice = Some(v);
    }
    // A voice key and model belong to one speech provider: never carry them over to another.
    if current.speech_cloud() != previous.speech_cloud() {
        if let Some(v) = current.voice.as_mut() {
            if !new_voice_key {
                v.api_key = None;
            }
            let previous_model = previous
                .voice()
                .model
                .unwrap_or_else(|| default_stt_model(previous.speech_cloud().unwrap_or_default()).into());
            if v.model.as_deref().is_none_or(|m| m == previous_model) {
                v.model = None;
            }
        }
    }
    let default_stt = default_stt_model(current.speech_cloud().unwrap_or_default());
    // A voice id belongs to one speaker provider too (the form re-sends the one it showed).
    let (old_output, old_voice) = (previous.voice().output, previous.voice().voice);
    let old_voice = old_voice.unwrap_or_else(|| default_voice(&old_output).into());
    if let Some(v) = current.voice.as_mut() {
        v.model = v.model.take().filter(|m| m != default_stt);
        if v.output != old_output && v.voice.as_deref().is_none_or(|x| x == old_voice) {
            v.voice = None;
        }
        v.voice = v.voice.take().filter(|x| x != default_voice(&v.output));
    }
    let mut e = Errors::default();
    if SPEECH_PROVIDERS.contains(&current.voice().input.as_str()) && current.speech_provider().is_none() {
        e.add("voice.api_key", "required");
    }
    let output = current.voice().output;
    if ["xai", "google"].contains(&output.as_str()) && current.tts().is_none() {
        e.add("voice.output", if output == "google" { "google_key_required" } else { "xai_key_required" });
    }
    e.finish()?;
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET ai_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, "companies-ai", ctx.id, &current))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(
        &st.db,
        "ai.settings_updated",
        json!({ "provider": current.provider, "model": current.model(), "voice": current.voice_input() }),
    )
    .await;
    if key_replaced {
        ctx.audit(
            &st.db,
            "ai.key_replaced",
            json!({ "provider": current.provider, "key": key_fingerprint(current.api_key.as_deref()) }),
        )
        .await;
    }
    with_switch(&st, &ctx, &current).await
}

#[derive(Deserialize)]
pub struct CheckIn {
    provider: String,
    #[serde(default)]
    model: Option<String>,
    /// A key typed but not saved yet; without one the stored key of the same provider is checked (with the
    /// stored model when `model` is not given).
    #[serde(default)]
    api_key: Option<String>,
}

/// Checks an AI key with the smallest request a provider bills (one output token), so a typo, an expired
/// key, an empty balance or a wrong model shows before anyone relies on it. DeepSeek also reports its
/// balance. A passing check of the stored key clears the key alert; a check never raises one (the
/// person checking is already looking at it).
pub async fn check_key(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<CheckIn>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    if !ctx.ai_enabled {
        return Err(ai_disabled());
    }
    let mut e = Errors::default();
    if !PROVIDERS.contains(&req.provider.as_str()) || req.provider == "none" {
        e.add("provider", "invalid");
    } else if !st.cfg.url_allowed(provider_url(&st.cfg, &req.provider)) {
        e.add("provider", "residency_blocked");
    }
    e.opt_text("model", &req.model, 100);
    e.opt_text("api_key", &req.api_key, 4096);
    e.finish()?;
    let saved = stored(&st, &ctx).await?;
    let typed = req.api_key.filter(|k| !k.trim().is_empty());
    let stored_key = typed.is_none();
    let Some(key) = typed.or_else(|| (saved.provider == req.provider).then_some(saved.api_key).flatten()) else {
        return Err(AppError::field("api_key", "required"));
    };
    st.guard.hit(&format!("ai-check:{}", ctx.id), 30, 3600).await?;
    let s = AiSettings {
        provider: req.provider,
        // The stored key is checked with the stored model unless the form names another one.
        model: req.model.filter(|m| !m.trim().is_empty()).or(if stored_key { saved.model } else { None }),
        api_key: Some(key),
        consent: true,
        ..Default::default() // no company: a failed check raises no alert
    };
    let out = match ping(&st, &s).await {
        Ok(()) => {
            if stored_key {
                ctx.audit(
                    &st.db,
                    "ai.key_ok",
                    json!({ "provider": s.provider, "key": key_fingerprint(s.api_key.as_deref()) }),
                )
                .await;
            }
            let balance = if s.provider == "deepseek" { deepseek_balance(&st, &s).await } else { None };
            json!({ "ok": true, "model": s.model(), "balance": balance })
        }
        Err(AppError::Api { code, message, .. }) => {
            let problem = match code {
                "ai_key_rejected" => "key_rejected",
                "ai_no_credit" => "no_credit",
                _ => "error",
            };
            json!({ "ok": false, "problem": problem, "message": message })
        }
        Err(other) => return Err(other),
    };
    Ok(Json(out))
}

/// One-token request to the provider with the given settings.
async fn ping(st: &AppState, s: &AiSettings) -> AppResult<()> {
    let hi = "Reply with OK.";
    match s.provider.as_str() {
        "anthropic" => {
            anthropic_post(st, s, json!({ "max_tokens": 1, "messages": [{ "role": "user", "content": hi }] }), "low")
                .await?;
        }
        // 16 is the smallest output limit the Responses API takes.
        "openai" => {
            openai_responses(st, s, json!({ "max_output_tokens": 16, "input": hi })).await?;
        }
        "google" => {
            let body =
                json!({ "contents": [{ "parts": [{ "text": hi }] }], "generationConfig": { "maxOutputTokens": 1 } });
            google_post(st, None, s.api_key.as_deref().unwrap_or_default(), &s.model(), &body).await?;
        }
        _ => {
            openai_post(st, s, json!({ "max_tokens": 1, "messages": [{ "role": "user", "content": hi }] })).await?;
        }
    }
    Ok(())
}

/// DeepSeek's balance (`GET /user/balance`): `{ currency, amount, available }`, or `None` when unknown.
async fn deepseek_balance(st: &AppState, s: &AiSettings) -> Option<Value> {
    let res = st
        .outbound(Method::GET, &format!("{}/user/balance", st.cfg.ai_deepseek_url))
        .ok()?
        .bearer_auth(s.api_key.as_deref().unwrap_or_default())
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .ok()?;
    let v: Value = res.error_for_status().ok()?.json().await.ok()?;
    let info = &v["balance_infos"][0];
    Some(json!({
        "currency": info["currency"].as_str()?,
        "amount": info["total_balance"].as_str()?,
        "available": v["is_available"].as_bool().unwrap_or(true),
    }))
}

/// A piece of user content: text, or a base64 file the model should read.
pub enum Part {
    Text(String),
    Image { mime: String, data: Vec<u8> },
    Pdf(Vec<u8>),
}

pub fn ai_error(message: impl Into<String>) -> AppError {
    AppError::new(StatusCode::FAILED_DEPENDENCY, "ai_error", message)
}

/// Models that accept `output_config.effort`.
fn supports_effort(model: &str) -> bool {
    ["claude-opus-5", "claude-fable-5", "claude-sonnet-5-5", "claude-mythos-5", "claude-haiku-5-5"]
        .iter()
        .any(|p| model.starts_with(p))
}

/// Models with a server-side refusal fallback (Claude Haiku 5.5 has none).
fn supports_fallbacks(model: &str) -> bool {
    ["claude-opus-5", "claude-fable-5", "claude-sonnet-5-5", "claude-mythos-5"].iter().any(|p| model.starts_with(p))
}

/// `POST /v1/messages` (Anthropic). On current models it sets the effort and enables the server-side
/// refusal fallback, so a declined request is retried on a fallback model within the same call.
pub async fn anthropic_post(st: &AppState, s: &AiSettings, mut body: Value, effort: &str) -> AppResult<Value> {
    let model = s.model();
    body["model"] = json!(model);
    let mut req = st
        .outbound(Method::POST, &format!("{}/v1/messages", st.cfg.ai_anthropic_url))?
        .header("x-api-key", s.api_key.as_deref().unwrap_or_default())
        .header("anthropic-version", "2026-10-21")
        .timeout(Duration::from_secs(180));
    if supports_effort(&model) {
        body["output_config"]["effort"] = json!(effort);
    }
    if supports_fallbacks(&model) {
        body["fallbacks"] = json!("default");
        req = req.header("anthropic-beta", "server-side-fallback-2026-07-01");
    }
    let res = req.json(&body).send().await.map_err(|e| ai_error(format!("Anthropic unreachable: {e}")))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| ai_error(format!("Anthropic sent invalid JSON: {e}")))?;
    if !status.is_success() {
        return Err(refused(st, "anthropic", s.company, s.api_key.as_deref(), status, &v["error"]).await);
    }
    Ok(v)
}

/// `POST /v1/chat/completions` (OpenAI, xAI, Qwen or DeepSeek).
pub async fn openai_post(st: &AppState, s: &AiSettings, mut body: Value) -> AppResult<Value> {
    let base = provider_url(&st.cfg, &s.provider);
    body["model"] = json!(s.model());
    let res = st
        .outbound(Method::POST, &format!("{base}/v1/chat/completions"))?
        .bearer_auth(s.api_key.as_deref().unwrap_or_default())
        .timeout(Duration::from_secs(180))
        .json(&body)
        .send()
        .await
        .map_err(|e| ai_error(format!("{} unreachable: {e}", s.provider)))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| ai_error(format!("{} sent invalid JSON: {e}", s.provider)))?;
    if !status.is_success() {
        return Err(refused(st, &s.provider, s.company, s.api_key.as_deref(), status, &v["error"]).await);
    }
    Ok(v)
}

/// `POST /v1/responses` (OpenAI): the only OpenAI endpoint where reasoning models take function tools.
/// Called with `store: false`, so OpenAI keeps no copy of the conversation.
pub async fn openai_responses(st: &AppState, s: &AiSettings, mut body: Value) -> AppResult<Value> {
    body["model"] = json!(s.model());
    body["store"] = json!(false);
    let res = st
        .outbound(Method::POST, &format!("{}/v1/responses", st.cfg.ai_openai_url))?
        .bearer_auth(s.api_key.as_deref().unwrap_or_default())
        .timeout(Duration::from_secs(180))
        .json(&body)
        .send()
        .await
        .map_err(|e| ai_error(format!("openai unreachable: {e}")))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| ai_error(format!("openai sent invalid JSON: {e}")))?;
    if !status.is_success() {
        return Err(refused(st, "openai", s.company, s.api_key.as_deref(), status, &v["error"]).await);
    }
    Ok(v)
}

/// `POST /v1beta/models/{model}:generateContent` (Google Gemini). `company` is set when `key` is the
/// company's AI key (not a separate voice key), so a refusal raises the key alert.
pub async fn google_post(
    st: &AppState,
    company: Option<uuid::Uuid>,
    key: &str,
    model: &str,
    body: &Value,
) -> AppResult<Value> {
    // The model name goes into the URL path: no `/`, `?` or `#` may steer the request elsewhere.
    if model.is_empty() || !model.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
        return Err(AppError::field("model", "invalid"));
    }
    let res = st
        .outbound(Method::POST, &format!("{}/v1beta/models/{model}:generateContent", st.cfg.ai_google_url))?
        .header("x-goog-api-key", key)
        .timeout(Duration::from_secs(180))
        .json(body)
        .send()
        .await
        .map_err(|e| ai_error(format!("Google unreachable: {e}")))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| ai_error(format!("Google sent invalid JSON: {e}")))?;
    if !status.is_success() {
        return Err(refused(st, "google", company, Some(key), status, &v["error"]).await);
    }
    if let Some(reason) = v["promptFeedback"]["blockReason"].as_str() {
        return Err(ai_error(format!("The model declined this request ({reason})")));
    }
    Ok(v)
}

/// The first candidate's answer text (thought summaries excluded), or why there is none.
pub fn google_text(v: &Value) -> AppResult<String> {
    match v["candidates"][0]["finishReason"].as_str() {
        Some("MAX_TOKENS") => return Err(ai_error("The model response was cut off")),
        Some("STOP") | None => {}
        Some(other) => return Err(ai_error(format!("The model declined this request ({other})"))),
    }
    let text: String = v["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["thought"] != true)
        .filter_map(|p| p["text"].as_str())
        .collect();
    if text.is_empty() { Err(ai_error("The model returned no text")) } else { Ok(text) }
}

/// Our content parts in Gemini form: files first, then the text, as for Claude.
pub fn google_parts(parts: &[Part]) -> Vec<Value> {
    let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);
    let mut out: Vec<Value> = Vec::new();
    for p in parts {
        match p {
            Part::Image { mime, data } => out.push(json!({ "inlineData": { "mimeType": mime, "data": b64(data) } })),
            Part::Pdf(data) => out.push(json!({ "inlineData": { "mimeType": "application/pdf", "data": b64(data) } })),
            Part::Text(_) => {}
        }
    }
    out.extend(parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(json!({ "text": t })) } else { None }));
    out
}

/// Our JSON schemas in the form Gemini documents: a nullable `anyOf` of plain types becomes a type
/// array (`["string", "null"]`); everything else is kept (unsupported keywords are ignored by the API).
pub fn google_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let simple_types = v.as_array().and_then(|branches| {
                    branches
                        .iter()
                        .map(|b| b.as_object().filter(|o| o.len() == 1).and_then(|o| o.get("type")).cloned())
                        .collect::<Option<Vec<Value>>>()
                });
                match (k.as_str(), simple_types) {
                    ("anyOf", Some(types)) => {
                        out.insert("type".into(), Value::Array(types));
                    }
                    _ => {
                        out.insert(k.clone(), google_schema(v));
                    }
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(google_schema).collect()),
        other => other.clone(),
    }
}

/// Calls the configured provider and returns JSON that conforms to `schema`.
pub async fn json_call(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &AiSettings,
    feature: &str,
    system: &str,
    parts: Vec<Part>,
    schema: Value,
) -> AppResult<Value> {
    if !s.enabled() {
        return Err(AppError::conflict("ai_not_configured", "Enable an AI provider in Settings → AI assistant"));
    }
    st.guard.hit(&format!("ai:{}", ctx.id), 60, 3600).await?;
    // shortcut: DeepSeek's other models ignore images without an error; revisit when they read them.
    let vision;
    let s = if s.provider == "deepseek" && parts.iter().any(|p| matches!(p, Part::Image { .. })) {
        vision = AiSettings { model: Some("deepseek-flash".into()), ..s.clone() };
        &vision
    } else {
        s
    };
    let model = s.model();
    let b64 = |d: &[u8]| base64::engine::general_purpose::STANDARD.encode(d);

    let text = if s.provider == "anthropic" {
        let mut content: Vec<Value> = Vec::new();
        for p in &parts {
            match p {
                Part::Image { mime, data } => content.push(json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": b64(data) } })),
                Part::Pdf(data) => content.push(json!({ "type": "document", "source": { "type": "base64", "media_type": "application/pdf", "data": b64(data) } })),
                Part::Text(_) => {}
            }
        }
        for p in &parts {
            if let Part::Text(t) = p {
                content.push(json!({ "type": "text", "text": t }));
            }
        }
        let body = json!({
            "max_tokens": 16000,
            "system": system,
            "output_config": { "format": { "type": "json_schema", "schema": schema } },
            "messages": [{ "role": "user", "content": content }],
        });
        let v = anthropic_post(st, s, body, "medium").await?;
        match v["stop_reason"].as_str() {
            Some("refusal") => return Err(ai_error("The model declined to process this document")),
            Some("max_tokens") => return Err(ai_error("The model response was cut off")),
            _ => {}
        }
        v["content"]
            .as_array()
            .and_then(|blocks| blocks.iter().find(|b| b["type"] == "text"))
            .and_then(|b| b["text"].as_str())
            .map(str::to_string)
            .ok_or_else(|| ai_error("The model returned no text"))?
    } else if s.provider == "google" {
        let body = json!({
            "systemInstruction": { "parts": [{ "text": system }] },
            "contents": [{ "role": "user", "parts": google_parts(&parts) }],
            "generationConfig": {
                "maxOutputTokens": 16000,
                "responseFormat": { "text": { "mimeType": "APPLICATION_JSON", "schema": google_schema(&schema) } },
            },
        });
        google_text(&google_post(st, s.company, s.api_key.as_deref().unwrap_or_default(), &model, &body).await?)?
    } else if s.provider == "openai" {
        // The Responses API takes PDFs as files (chat completions only takes images).
        let content: Vec<Value> = parts
            .iter()
            .map(|p| match p {
                Part::Text(t) => json!({ "type": "input_text", "text": t }),
                Part::Image { mime, data } => {
                    json!({ "type": "input_image", "image_url": format!("data:{mime};base64,{}", b64(data)) })
                }
                Part::Pdf(data) => json!({ "type": "input_file", "filename": "document.pdf",
                                           "file_data": format!("data:application/pdf;base64,{}", b64(data)) }),
            })
            .collect();
        let body = json!({
            "instructions": system,
            "input": [{ "role": "user", "content": content }],
            "text": { "format": { "type": "json_schema", "name": "result", "strict": true, "schema": schema } },
        });
        let v = openai_responses(st, s, body).await?;
        if v["status"] == "incomplete" {
            return Err(ai_error("The model response was cut off"));
        }
        let content: Vec<Value> = v["output"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o["type"] == "message")
            .flat_map(|o| o["content"].as_array().cloned().unwrap_or_default())
            .collect();
        if let Some(refusal) = content.iter().find_map(|c| c["refusal"].as_str()) {
            return Err(ai_error(format!("The model declined: {refusal}")));
        }
        content
            .iter()
            .find_map(|c| c["text"].as_str())
            .map(str::to_string)
            .ok_or_else(|| ai_error("The model returned no content"))?
    } else {
        // xAI, Qwen and DeepSeek: the Chat Completions shape.
        let mut content: Vec<Value> = Vec::new();
        for p in &parts {
            match p {
                Part::Text(t) => content.push(json!({ "type": "text", "text": t })),
                Part::Image { mime, data } => content.push(
                    json!({ "type": "image_url", "image_url": { "url": format!("data:{mime};base64,{}", b64(data)) } }),
                ),
                Part::Pdf(_) => return Err(AppError::field("file", "unsupported_for_provider")),
            }
        }
        let body = json!({
            "messages": [{ "role": "system", "content": system }, { "role": "user", "content": content }],
            "response_format": { "type": "json_schema", "json_schema": { "name": "result", "strict": true, "schema": schema } },
        });
        let v = openai_post(st, s, body).await?;
        let message = &v["choices"][0]["message"];
        if let Some(refusal) = message["refusal"].as_str() {
            return Err(ai_error(format!("The model declined: {refusal}")));
        }
        if v["choices"][0]["finish_reason"] == "length" {
            return Err(ai_error("The model response was cut off"));
        }
        message["content"].as_str().map(str::to_string).ok_or_else(|| ai_error("The model returned no content"))?
    };

    ctx.audit(&st.db, "ai.request", json!({ "feature": feature, "provider": s.provider, "model": model })).await;
    serde_json::from_str(&text).map_err(|e| ai_error(format!("The model returned malformed JSON: {e}")))
}

pub fn now() -> String {
    rfc3339(time::OffsetDateTime::now_utc())
}

/// JSON-schema helper: a nullable string.
pub fn nullable(description: &str) -> Value {
    json!({ "anyOf": [{ "type": "string" }, { "type": "null" }], "description": description })
}

#[cfg(test)]
mod refusal_tests {
    use super::classify;
    use axum::http::StatusCode;
    use serde_json::json;

    #[test]
    fn only_real_key_and_credit_problems_raise_the_alert() {
        let e = |m: &str| json!({ "message": m });
        // Real refusals seen from the providers.
        assert_eq!(
            classify(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "message": "You exceeded your current quota, please check your plan and billing details.", "code": "insufficient_quota" })
            ),
            Some("no_credit")
        );
        assert_eq!(
            classify(
                StatusCode::FORBIDDEN,
                &e("Your team abc has either used all available credits or reached its monthly spending limit.")
            ),
            Some("no_credit")
        );
        assert_eq!(
            classify(StatusCode::BAD_REQUEST, &e("Your credit balance is too low to access the Anthropic API.")),
            Some("no_credit")
        );
        assert_eq!(classify(StatusCode::PAYMENT_REQUIRED, &e("Insufficient Balance")), Some("no_credit"));
        assert_eq!(
            classify(
                StatusCode::BAD_REQUEST,
                &json!({ "message": "Access denied, please make sure your account is in good standing.", "code": "Arrearage" })
            ),
            Some("no_credit")
        );
        assert_eq!(
            classify(StatusCode::UNAUTHORIZED, &e("Authentication Fails, Your api key is invalid")),
            Some("key_rejected")
        );
        assert_eq!(
            classify(StatusCode::BAD_REQUEST, &e("API key not valid. Please pass a valid API key.")),
            Some("key_rejected")
        );
        assert_eq!(
            classify(StatusCode::BAD_REQUEST, &e("API key expired. Please renew the API key.")),
            Some("key_rejected")
        );
        // Not the key or the money: rate limits, schema errors naming tools, model access.
        assert_eq!(
            classify(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "message": "Rate limit reached for gpt-6-luna on tokens per min (TPM). Visit https://platform.openai.com/account/rate-limits to learn more.", "code": "rate_limit_exceeded" })
            ),
            None
        );
        assert_eq!(
            classify(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({ "message": "Resource has been exhausted (e.g. check quota).", "status": "RESOURCE_EXHAUSTED" })
            ),
            None
        );
        assert_eq!(
            classify(
                StatusCode::BAD_REQUEST,
                &e("Invalid schema for function 'get_balance_sheet': 'apply_credit_note' is not valid")
            ),
            None
        );
        assert_eq!(
            classify(
                StatusCode::FORBIDDEN,
                &e("The model `gpt-6.2-sol` does not exist or you do not have access to it.")
            ),
            None
        );
        // A key that may not use a model: no alert, and the provider's text (which may quote the key) is withheld.
        assert_eq!(
            classify(StatusCode::FORBIDDEN, &e("API key sk-...a1b2 does not have permission to use model gpt-6.2-sol")),
            Some("key_forbidden")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_schema_uses_type_arrays_for_nullable_fields() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "trn": nullable("TRN"),
                "lines": { "type": "array", "items": { "type": "object", "properties": { "qty": nullable("q") } } },
                "mixed": { "anyOf": [{ "type": "string" }, { "type": "object", "properties": {} }] }
            }
        });
        let g = google_schema(&schema);
        assert_eq!(g["properties"]["trn"], json!({ "type": ["string", "null"], "description": "TRN" }));
        assert_eq!(g["properties"]["lines"]["items"]["properties"]["qty"]["type"], json!(["string", "null"]));
        assert_eq!(g["properties"]["mixed"], schema["properties"]["mixed"], "a complex anyOf is kept");
        assert_eq!(g["additionalProperties"], false);
    }

    #[test]
    fn gemini_parts_put_files_first_and_read_pdfs() {
        let parts = google_parts(&[
            Part::Text("Read this".into()),
            Part::Pdf(b"%PDF-1.7".to_vec()),
            Part::Image { mime: "image/png".into(), data: vec![1, 2] },
        ]);
        assert_eq!(parts[0], json!({ "inlineData": { "mimeType": "application/pdf", "data": "JVBERi0xLjc=" } }));
        assert_eq!(parts[1]["inlineData"]["mimeType"], "image/png");
        assert_eq!(parts[2], json!({ "text": "Read this" }));
    }

    #[test]
    fn gemini_text_skips_thoughts_and_reports_why_it_stopped() {
        let ok = json!({ "candidates": [{ "finishReason": "STOP", "content": { "role": "model", "parts": [
            { "text": "thinking", "thought": true }, { "text": "{\"a\":" }, { "text": "1}" }
        ] } }] });
        assert_eq!(google_text(&ok).unwrap(), "{\"a\":1}");
        let cut =
            json!({ "candidates": [{ "finishReason": "MAX_TOKENS", "content": { "parts": [{ "text": "{" }] } }] });
        assert!(google_text(&cut).is_err());
        let blocked = json!({ "candidates": [{ "finishReason": "SAFETY" }] });
        assert!(format!("{:?}", google_text(&blocked).unwrap_err()).contains("SAFETY"));
    }

    #[test]
    fn google_voice_settings() {
        let mut s =
            AiSettings { provider: "google".into(), api_key: Some("g".into()), consent: true, ..Default::default() };
        assert_eq!(s.voice_input(), "google", "auto uses Gemini for speech");
        assert_eq!(s.tts(), None, "replies stay on the device until chosen");
        s.voice = Some(VoiceSettings { input: "auto".into(), output: "google".into(), ..Default::default() });
        assert_eq!(s.tts(), Some(("google".into(), "g".into())));
        assert_eq!(
            (default_model("google"), default_stt_model("google"), default_voice("google")),
            ("gemini-3.5-flash-lite", "gemini-3.5-flash-lite", "Kore")
        );
    }
}
