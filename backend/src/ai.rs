//! Optional AI assistant: Claude (Anthropic Messages API), ChatGPT (OpenAI), Grok (xAI) or Gemini
//! (Google `generateContent`, which keeps nothing server-side, unlike the stored-by-default Interactions API).
//!
//! Used for two narrow tasks with JSON-schema-constrained output:
//! reading a purchase invoice into an expense suggestion, and reviewing a tax return before approval.
//! It is off by default, per company, and needs explicit consent because decrypted documents are sent to
//! the provider. Every call is audited.

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::validate::{Errors, Input};
use crate::{AppState, rfc3339};

pub const PROVIDERS: [&str; 5] = ["none", "anthropic", "openai", "xai", "google"];

/// A selectable model with its price tier. Defaults are the cheapest tier so a company does not burn
/// its balance by accident; stronger models are an explicit choice in Settings → AI assistant.
pub struct ModelInfo {
    pub id: &'static str,
    pub tier: &'static str,
    /// USD per million input / output tokens, where verified.
    pub price: Option<(f64, f64)>,
}

// shortcut: model ids and prices change often; any other id can still be typed in settings.
pub const CATALOG: [(&str, &[ModelInfo]); 4] = [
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

pub async fn load(st: &AppState, ctx: &CompanyCtx) -> AppResult<AiSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT ai_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    enc.map(|d| open_doc(&ctx.dek, "companies-ai", ctx.id, &d)).transpose().map(Option::unwrap_or_default)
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
    Ok(Json(settings_out(&load(&st, &ctx).await?)))
}

pub async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<AiSettings>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Admin)?;
    let mut current = load(&st, &ctx).await?;
    let previous = current.clone();
    let mut e = Errors::default();
    if !PROVIDERS.contains(&req.provider.as_str()) {
        e.add("provider", "invalid");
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
    }
    e.finish()?;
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
    Ok(Json(settings_out(&current)))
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
        .http
        .post(format!("{}/v1/messages", st.cfg.ai_anthropic_url))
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
        return Err(ai_error(format!(
            "Anthropic error {status}: {}",
            v["error"]["message"].as_str().unwrap_or("unknown")
        )));
    }
    Ok(v)
}

/// `POST /v1/chat/completions` (OpenAI or xAI).
pub async fn openai_post(st: &AppState, s: &AiSettings, mut body: Value) -> AppResult<Value> {
    let base = if s.provider == "openai" { &st.cfg.ai_openai_url } else { &st.cfg.ai_xai_url };
    body["model"] = json!(s.model());
    let res = st
        .http
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(s.api_key.as_deref().unwrap_or_default())
        .timeout(Duration::from_secs(180))
        .json(&body)
        .send()
        .await
        .map_err(|e| ai_error(format!("{} unreachable: {e}", s.provider)))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| ai_error(format!("{} sent invalid JSON: {e}", s.provider)))?;
    if !status.is_success() {
        return Err(ai_error(format!(
            "{} error {status}: {}",
            s.provider,
            v["error"]["message"].as_str().unwrap_or("unknown")
        )));
    }
    Ok(v)
}

/// `POST /v1beta/models/{model}:generateContent` (Google Gemini).
pub async fn google_post(st: &AppState, key: &str, model: &str, body: &Value) -> AppResult<Value> {
    let res = st
        .http
        .post(format!("{}/v1beta/models/{model}:generateContent", st.cfg.ai_google_url))
        .header("x-goog-api-key", key)
        .timeout(Duration::from_secs(180))
        .json(body)
        .send()
        .await
        .map_err(|e| ai_error(format!("Google unreachable: {e}")))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| ai_error(format!("Google sent invalid JSON: {e}")))?;
    if !status.is_success() {
        return Err(ai_error(format!(
            "Google error {status}: {}",
            v["error"]["message"].as_str().unwrap_or("unknown")
        )));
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
    st.guard.hit(&format!("ai:{}", ctx.id), 60, 3600)?;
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
        google_text(&google_post(st, s.api_key.as_deref().unwrap_or_default(), &model, &body).await?)?
    } else {
        // OpenAI and xAI share the Chat Completions shape.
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
