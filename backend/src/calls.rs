//! AI phone calls (docs/CALLS.md): the assistant calls a customer to pursue a goal. A telephony provider
//! (Twilio Programmable Voice) carries the call; its media stream is bridged to the realtime voice model
//! of the company's AI provider (OpenAI Realtime or Gemini Live).
//!
//! Keys: the server holds no company key. Placing a call issues a short-lived **call token** (its own key
//! pair, the company key sealed to it). Its secret travels in the call's TwiML to the provider and comes
//! back in the media stream, so whichever instance receives the stream can open the company for the
//! call's tools. The token is deleted when the call ends.
//!
//! Guardrails for real calls follow the UAE telemarketing rules (Cabinet Resolution 56 of 2024): calling
//! hours, a do-not-call list, attempts per number, an AI and transcription disclosure up front.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json, Router, routing::get, routing::post};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use hmac::{KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use time::OffsetDateTime;
use tokio_tungstenite::tungstenite;
use uuid::Uuid;

use crate::access::Area;
use crate::ai::{self, AiSettings, Part};
use crate::auth::Auth;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::integrations::{self, Scope};
use crate::registry::Rotated;
use crate::validate::{Errors, Input};
use crate::{AppState, config, crm, crypto, customers, invoices, payments, rfc3339};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
/// Realtime models, per AI provider. The text model of the same provider writes the summary.
const OPENAI_REALTIME: &str = "gpt-realtime-2.1-mini";
const GEMINI_LIVE: &str = "models/gemini-3.8-live";
/// Grok Voice 3.0: the OpenAI Realtime event schema at `wss://api.x.ai/v1/realtime` (checked 11 Dec 2026).
const XAI_REALTIME: &str = "grok-voice-3.0";

/// Languages a call can be held in (ISO 639 code, English name), per realtime model as each provider
/// documents them (checked 11 Dec 2026): OpenAI lists the Whisper languages under 50% word error rate,
/// Gemini 3.8 Live its base and additional languages, xAI the Grok Voice table. All three detect and switch
/// language mid-call on their own.
const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("af", "Afrikaans"),
    ("am", "Amharic"),
    ("ar", "Arabic (Gulf)"),
    ("az", "Azerbaijani"),
    ("be", "Belarusian"),
    ("bg", "Bulgarian"),
    ("bn", "Bengali"),
    ("bs", "Bosnian"),
    ("ca", "Catalan"),
    ("ceb", "Cebuano"),
    ("cs", "Czech"),
    ("cy", "Welsh"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("en", "English"),
    ("es", "Spanish"),
    ("et", "Estonian"),
    ("eu", "Basque"),
    ("fa", "Persian"),
    ("fi", "Finnish"),
    ("fil", "Filipino"),
    ("fr", "French"),
    ("gl", "Galician"),
    ("gu", "Gujarati"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hr", "Croatian"),
    ("ht", "Haitian Creole"),
    ("hu", "Hungarian"),
    ("hy", "Armenian"),
    ("id", "Indonesian"),
    ("is", "Icelandic"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("jv", "Javanese"),
    ("ka", "Georgian"),
    ("kk", "Kazakh"),
    ("kn", "Kannada"),
    ("ko", "Korean"),
    ("kok", "Konkani"),
    ("la", "Latin"),
    ("lb", "Luxembourgish"),
    ("lo", "Lao"),
    ("lt", "Lithuanian"),
    ("lv", "Latvian"),
    ("mai", "Maithili"),
    ("mg", "Malagasy"),
    ("mi", "Maori"),
    ("mk", "Macedonian"),
    ("ml", "Malayalam"),
    ("mn", "Mongolian"),
    ("mr", "Marathi"),
    ("ms", "Malay"),
    ("my", "Burmese"),
    ("nb", "Norwegian Bokmål"),
    ("ne", "Nepali"),
    ("nl", "Dutch"),
    ("nn", "Norwegian Nynorsk"),
    ("no", "Norwegian"),
    ("or", "Odia"),
    ("pa", "Punjabi"),
    ("pl", "Polish"),
    ("ps", "Pashto"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sd", "Sindhi"),
    ("si", "Sinhala"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("sq", "Albanian"),
    ("sr", "Serbian"),
    ("sv", "Swedish"),
    ("sw", "Swahili"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("tl", "Tagalog"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("vi", "Vietnamese"),
    ("zh", "Chinese (Mandarin)"),
];

fn languages(engine: &str) -> &'static [&'static str] {
    match engine {
        "openai" => &[
            "af", "ar", "az", "be", "bg", "bs", "ca", "cs", "cy", "da", "de", "el", "en", "es", "et", "fa", "fi", "fr",
            "gl", "he", "hi", "hr", "hu", "hy", "id", "is", "it", "ja", "kk", "kn", "ko", "lt", "lv", "mi", "mk", "mr",
            "ms", "ne", "nl", "no", "pl", "pt", "ro", "ru", "sk", "sl", "sr", "sv", "sw", "ta", "th", "tl", "tr", "uk",
            "ur", "vi", "zh",
        ],
        "google" => &[
            "af", "am", "ar", "az", "be", "bg", "bn", "ca", "ceb", "cs", "da", "de", "el", "en", "es", "et", "eu",
            "fa", "fi", "fil", "fr", "gl", "gu", "he", "hi", "hr", "ht", "hu", "hy", "id", "is", "it", "ja", "jv",
            "ka", "kn", "ko", "kok", "la", "lb", "lo", "lt", "lv", "mai", "mg", "mk", "ml", "mn", "mr", "ms", "my",
            "nb", "ne", "nl", "nn", "or", "pa", "pl", "ps", "pt", "ro", "ru", "sd", "si", "sk", "sl", "sq", "sr", "sv",
            "sw", "ta", "te", "th", "tr", "uk", "ur", "vi", "zh",
        ],
        "xai" => &["ar", "bn", "de", "en", "es", "fr", "hi", "id", "it", "ja", "ko", "pt", "ru", "tr", "vi", "zh"],
        _ => &[],
    }
}

/// The English name of a language code ("Russian"), for the model's instructions.
fn language_name(code: &str) -> &'static str {
    LANGUAGE_NAMES.iter().find(|(c, _)| *c == code).map_or("English", |(_, n)| *n)
}

/// The panel languages a summary can be written in.
const PANEL_LANGUAGES: [&str; 6] = ["en", "ar", "ru", "zh", "hi", "es"];
/// What a call can end with (the model reports it with `log_outcome`).
const OUTCOMES: &[&str] = &[
    "reached",
    "promise_to_pay",
    "paid",
    "dispute",
    "callback",
    "wrong_person",
    "not_interested",
    "opt_out",
    "voicemail",
    "other",
];
/// The model greets when the person has not spoken this long after the call connects.
const GREETING_AFTER: Duration = Duration::from_millis(2500);
/// A call with nobody speaking for this long is ended.
const SILENCE_LIMIT: Duration = Duration::from_secs(40);
/// A phone call stays silent until answering-machine detection says a person answered; Twilio reports
/// within 30 s (its default timeout, then `unknown`). Without any report by then, the call goes on.
const AMD_WAIT: Duration = Duration::from_secs(32);
const VOICEMAIL_AAD: &[u8] = b"calls-voicemail";
/// The company's Twilio account, copied into a call under the call's own key (`calls.account_sealed`).
const ACCOUNT_AAD: &[u8] = b"calls-account";
const SETTINGS_AAD: &str = "companies-calls";

pub const ROTATED: &[Rotated] = &[
    Rotated {
        column: "calls.data",
        aad: "calls",
        select: "SELECT id, data FROM calls WHERE company_id = $1",
        update: "UPDATE calls SET data = $2 WHERE id = $1",
    },
    Rotated {
        column: "calls.transcript_enc",
        aad: "calls-transcript",
        select: "SELECT id, transcript_enc AS data FROM calls WHERE company_id = $1 AND transcript_enc IS NOT NULL",
        update: "UPDATE calls SET transcript_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "calls.summary_enc",
        aad: "calls-summary",
        select: "SELECT id, summary_enc AS data FROM calls WHERE company_id = $1 AND summary_enc IS NOT NULL",
        update: "UPDATE calls SET summary_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "companies.calls_enc",
        aad: SETTINGS_AAD,
        select: "SELECT id, calls_enc AS data FROM companies WHERE id = $1 AND calls_enc IS NOT NULL",
        update: "UPDATE companies SET calls_enc = $2 WHERE id = $1",
    },
    Rotated {
        column: "do_not_call.data",
        aad: "do_not_call",
        select: "SELECT id, data FROM do_not_call WHERE company_id = $1",
        update: "UPDATE do_not_call SET data = $2 WHERE id = $1",
    },
];

// ---------------------------------------------------------------------------
// Configuration: the operator's environment, overridden per company in Settings
// ---------------------------------------------------------------------------

/// The instance-wide default (environment). A company can set its own Twilio account, calling hours and
/// longest call in Settings (`PhoneSettings`); `Rules` is what applies to it.
#[derive(Clone, Debug)]
pub struct CallsConfig {
    pub twilio: Option<Twilio>,
    /// `TWILIO_API_URL`: Twilio's REST base for every account (tests point it at a fake).
    pub api: String,
    /// Hard limit of one call.
    pub max_seconds: u64,
    /// Calling hours in UAE time, `[start, end)` (Resolution 56 of 2024, Art. 5: 9:00 to 18:00).
    pub hours: (u8, u8),
    /// Calls to one number per UAE day and per 7 days.
    pub per_day: usize,
    pub per_week: usize,
}

impl Default for CallsConfig {
    fn default() -> Self {
        Self {
            twilio: None,
            api: "https://api.twilio.com".into(),
            max_seconds: 600,
            hours: (9, 18),
            per_day: 1,
            per_week: 2,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Twilio {
    pub sid: String,
    pub token: String,
    /// Caller IDs of the account in E.164; a call uses `caller_id`.
    pub from: Vec<String>,
}

impl fmt::Debug for Twilio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Twilio").field("sid", &self.sid).field("from", &self.from).finish_non_exhaustive()
    }
}

impl CallsConfig {
    pub fn from_env() -> Self {
        let var = |n: &str| std::env::var(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let twilio = match (var("TWILIO_ACCOUNT_SID"), var("TWILIO_AUTH_TOKEN"), var("TWILIO_FROM_NUMBER")) {
            (Some(sid), Some(token), Some(from)) => {
                Some(Twilio { sid, token, from: from.split(',').map(|n| n.trim().to_string()).collect() })
            }
            (None, None, None) => None,
            _ => panic!("TWILIO_ACCOUNT_SID, TWILIO_AUTH_TOKEN and TWILIO_FROM_NUMBER must be set together"),
        };
        let mut c = Self { twilio, ..Self::default() };
        if let Some(api) = var("TWILIO_API_URL") {
            c.api = api;
        }
        if let Some(m) = var("CALL_MAX_MINUTES").and_then(|m| m.parse::<u64>().ok()) {
            c.max_seconds = m.clamp(1, 60) * 60;
        }
        if let Some((a, b)) = var("CALL_HOURS").and_then(|h| h.split_once('-').map(|(a, b)| (a.parse(), b.parse()))) {
            c.hours = (a.unwrap_or(9), b.unwrap_or(18));
        }
        c
    }
}

/// A company's own calling setup (`companies.calls_enc`, sealed with the company key). Each part left
/// out falls back to the operator's environment.
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct PhoneSettings {
    twilio: Option<Twilio>,
    hours: Option<(u8, u8)>,
    max_minutes: Option<u64>,
}

/// What applies to one company's calls.
struct Rules {
    twilio: Option<Twilio>,
    /// The account is the company's own (not the operator's).
    own: bool,
    hours: (u8, u8),
    max_seconds: u64,
}

async fn load_settings(st: &AppState, ctx: &CompanyCtx) -> AppResult<PhoneSettings> {
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT calls_enc FROM companies WHERE id = $1").bind(ctx.id).fetch_one(&st.db).await?;
    Ok(enc.map(|d| open_doc(&ctx.dek, SETTINGS_AAD, ctx.id, &d)).transpose()?.unwrap_or_default())
}

fn resolve(st: &AppState, s: PhoneSettings) -> Rules {
    let env = &st.cfg.calls;
    let own = s.twilio.is_some();
    // On the operator's account the operator's limit is a ceiling: it pays for the minutes.
    let max_seconds =
        s.max_minutes.map_or(env.max_seconds, |m| if own { m * 60 } else { (m * 60).min(env.max_seconds) });
    Rules { twilio: s.twilio.or_else(|| env.twilio.clone()), own, hours: s.hours.unwrap_or(env.hours), max_seconds }
}

async fn rules_for(st: &AppState, ctx: &CompanyCtx) -> AppResult<Rules> {
    Ok(resolve(st, load_settings(st, ctx).await?))
}

/// The caller ID for a call to `to`: the account's number sharing the longest prefix with it (a local
/// number for a local call), else the first.
fn caller_id<'a>(from: &'a [String], to: &str) -> &'a str {
    let shared = |f: &&String| f.chars().zip(to.chars()).take_while(|(a, b)| a == b).count();
    from.iter().rev().max_by_key(shared).map_or("", String::as_str)
}

// ---------------------------------------------------------------------------
// Audio: G.711 µ-law and resampling (telephone audio is µ-law at 8 kHz)
// ---------------------------------------------------------------------------

pub mod audio {
    /// G.711 µ-law byte to a linear 16-bit sample.
    pub fn ulaw_to_pcm(u: u8) -> i16 {
        let u = !u;
        let t = ((((u & 0x0f) as i32) << 3) + 0x84) << ((u & 0x70) >> 4);
        (if u & 0x80 != 0 { 0x84 - t } else { t - 0x84 }) as i16
    }

    /// A linear 16-bit sample to G.711 µ-law.
    pub fn pcm_to_ulaw(s: i16) -> u8 {
        const BIAS: i32 = 0x84;
        let mut v = s as i32;
        let sign = if v < 0 {
            v = -v;
            0x80
        } else {
            0
        };
        v = (v + BIAS).min(32_635 + BIAS);
        let exp = (7 - ((v >> 7) as u32).leading_zeros().saturating_sub(24).min(7)) as i32;
        let exp = exp.clamp(0, 7);
        let mantissa = (v >> (exp + 3)) & 0x0f;
        !(sign | (exp << 4) as u8 | mantissa as u8)
    }

    pub fn decode(ulaw: &[u8]) -> Vec<i16> {
        ulaw.iter().map(|&u| ulaw_to_pcm(u)).collect()
    }

    pub fn encode(pcm: &[i16]) -> Vec<u8> {
        pcm.iter().map(|&s| pcm_to_ulaw(s)).collect()
    }

    /// Linear-interpolation resampling: enough for speech between 8, 16 and 24 kHz.
    pub fn resample(pcm: &[i16], from: u32, to: u32) -> Vec<i16> {
        if from == to || pcm.is_empty() {
            return pcm.to_vec();
        }
        if from > to && from % to == 0 {
            // Downsampling by an integer factor: average each group (a simple low-pass).
            let k = (from / to) as usize;
            return pcm.chunks(k).map(|c| (c.iter().map(|&s| s as i32).sum::<i32>() / c.len() as i32) as i16).collect();
        }
        let n = (pcm.len() as u64 * to as u64 / from as u64) as usize;
        (0..n)
            .map(|i| {
                let pos = i as f64 * from as f64 / to as f64;
                let (j, frac) = (pos as usize, pos.fract());
                let a = pcm[j.min(pcm.len() - 1)] as f64;
                let b = pcm[(j + 1).min(pcm.len() - 1)] as f64;
                (a + (b - a) * frac) as i16
            })
            .collect()
    }

    pub fn pcm_bytes(pcm: &[i16]) -> Vec<u8> {
        pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    pub fn pcm_from_bytes(b: &[u8]) -> Vec<i16> {
        b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn ulaw_round_trip_is_close() {
            for s in [-32_000i16, -8000, -1000, -100, 0, 100, 1000, 8000, 32_000] {
                let back = ulaw_to_pcm(pcm_to_ulaw(s)) as i32;
                let err = (back - s as i32).abs();
                assert!(err <= (s as i32).abs() / 16 + 8, "{s} → {back}");
            }
            assert_eq!(pcm_to_ulaw(0), 0xff, "silence is 0xFF");
            assert_eq!(ulaw_to_pcm(0xff), 0);
        }

        #[test]
        fn resampling_keeps_duration() {
            let pcm: Vec<i16> = (0..800).map(|i| (i % 100) as i16 * 100).collect();
            assert_eq!(resample(&pcm, 8000, 16_000).len(), 1600);
            assert_eq!(resample(&pcm, 24_000, 8000).len(), 267);
            assert_eq!(resample(&[1, 2, 3, 4, 5, 6], 24_000, 8000), vec![2, 5]);
        }
    }
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

/// What a call is about (sealed): the number, the goal and the context the model works with.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct CallData {
    pub phone: String,
    pub goal: String,
    pub context: Value,
    pub language: String,
    /// The app language of the person who placed the call: the summary and the transcript translation.
    pub ui_language: String,
    pub customer_name: String,
    /// The provider records the audio (announced at the start of the call).
    pub record: bool,
    /// The call's own key (hex; base64url in calls placed before Basic-auth callbacks) when it runs on
    /// the company's own Twilio account: it opens `calls.account_sealed` for hanging up. The callbacks
    /// carry it as their Basic password.
    pub key: Option<String>,
}

/// One line of a transcript.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Said {
    pub who: String,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Summary {
    pub summary: String,
    pub next_step: Option<String>,
    /// Each transcript line in the caller's app language, when the call was held in another one.
    pub translation: Option<Vec<String>>,
    /// The date of a promise to pay the assistant recorded (YYYY-MM-DD).
    pub promised_date: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
struct DncData {
    phone: String,
    reason: String,
}

/// A call to place. `campaign_target` links it to an outreach campaign.
pub struct CallRequest {
    pub customer_id: Uuid,
    pub phone: String,
    pub goal: String,
    pub context: serde_json::Value,
    pub language: String,
    /// The app language of whoever placed the call (summaries and translations).
    pub ui_language: String,
    pub campaign_target: Option<Uuid>,
}

/// E.164 (`+9715…`), from common ways of writing it; `None` when it is not a valid number.
pub fn e164(raw: &str) -> Option<String> {
    let s: String = raw.chars().filter(|c| !matches!(c, ' ' | '-' | '(' | ')' | '.')).collect();
    let s = s.strip_prefix("00").map(|r| format!("+{r}")).unwrap_or(s);
    let digits = s.strip_prefix('+')?;
    let ok = (8..=15).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) && !digits.starts_with('0');
    ok.then_some(s)
}

/// UAE time (UTC+4, no daylight saving).
fn uae_now() -> OffsetDateTime {
    OffsetDateTime::now_utc().to_offset(time::UtcOffset::from_hms(4, 0, 0).expect("offset"))
}

/// The UAE rules for a real call: calling hours, the customer's contact restrictions (docs/OUTREACH.md),
/// the do-not-call list, attempts per number. Run under the number's lock (`open_call_row`).
async fn check_rules(
    st: &AppState,
    db: &mut sqlx::PgConnection,
    ctx: &CompanyCtx,
    (start, end): (u8, u8),
    customer: Uuid,
    phone: &str,
) -> AppResult<()> {
    let hour = uae_now().hour();
    if hour < start || hour >= end {
        return Err(AppError::conflict(
            "quiet_hours",
            format!("Calls are allowed between {start}:00 and {end}:00 UAE time"),
        ));
    }
    let flags = sqlx::query(
        "SELECT do_not_contact, dncr, call_rejected, email_opt_out FROM outreach_contacts \
         WHERE company_id = $1 AND customer_id = $2",
    )
    .bind(ctx.id)
    .bind(customer)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(f) = flags {
        // Every channel stops on do-not-contact and an opt-out; calls also on the DNCR and a refusal.
        let stop = [
            ("do_not_contact", "This customer is on the do-not-contact list"),
            ("dncr", "This customer's number is on the national Do Not Call Registry"),
            ("call_rejected", "This customer declined calls"),
            ("email_opt_out", "This customer opted out of contact"),
        ]
        .into_iter()
        .find(|(k, _)| f.get::<bool, _>(*k));
        if let Some((code, message)) = stop {
            return Err(AppError::conflict(if code == "email_opt_out" { "opted_out" } else { code }, message));
        }
    }
    if do_not_call_list(&mut *db, ctx).await?.iter().any(|(_, d)| d.phone == phone) {
        return Err(AppError::conflict("do_not_call", "This number is on the do-not-call list"));
    }
    let rows = sqlx::query(
        // Refused by the provider: never dialled (`place_call`).
        "SELECT id, data, created_at FROM calls WHERE company_id = $1 AND provider <> 'browser' \
         AND created_at > now() - interval '7 days' AND (status <> 'failed' OR provider_ref IS NOT NULL)",
    )
    .bind(ctx.id)
    .fetch_all(&mut *db)
    .await?;
    let today = uae_now().date();
    let (mut day, mut week) = (0, 0);
    for r in rows {
        let d: CallData = open_doc(&ctx.dek, "calls", r.get("id"), &r.get::<Vec<u8>, _>("data"))?;
        if d.phone == phone {
            week += 1;
            let at: OffsetDateTime = r.get("created_at");
            day += usize::from(at.to_offset(uae_now().offset()).date() == today);
        }
    }
    if day >= st.cfg.calls.per_day || week >= st.cfg.calls.per_week {
        return Err(AppError::conflict("attempt_limit", "This number was already called as often as allowed"));
    }
    Ok(())
}

async fn do_not_call_list<'e>(db: impl sqlx::PgExecutor<'e>, ctx: &CompanyCtx) -> AppResult<Vec<(Uuid, DncData)>> {
    let rows = sqlx::query("SELECT id, data FROM do_not_call WHERE company_id = $1").bind(ctx.id).fetch_all(db).await?;
    rows.iter()
        .map(|r| {
            let id: Uuid = r.get("id");
            Ok((id, open_doc(&ctx.dek, "do_not_call", id, &r.get::<Vec<u8>, _>("data"))?))
        })
        .collect()
}

async fn add_do_not_call(st: &AppState, ctx: &CompanyCtx, phone: &str, reason: &str) -> AppResult<()> {
    if do_not_call_list(&st.db, ctx).await?.iter().any(|(_, d)| d.phone == phone) {
        return Ok(());
    }
    let id = Uuid::now_v7();
    let data = DncData { phone: phone.into(), reason: reason.into() };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("INSERT INTO do_not_call (id, company_id, created_by, data) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(ctx.id)
        .bind(ctx.auth.user_id)
        .bind(seal_doc(&ctx.dek, "do_not_call", id, &data))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    ctx.audit(&st.db, "call.do_not_call_added", json!({ "reason": reason })).await;
    Ok(())
}

/// The realtime model of the company's AI provider.
fn realtime(s: &AiSettings) -> AppResult<(&'static str, &'static str)> {
    if !s.enabled() {
        return Err(AppError::conflict("ai_not_configured", "Enable an AI provider in Settings → AI assistant"));
    }
    match s.provider.as_str() {
        "openai" => Ok(("openai", OPENAI_REALTIME)),
        "google" => Ok(("google", GEMINI_LIVE)),
        "xai" => Ok(("xai", XAI_REALTIME)),
        _ => Err(AppError::conflict(
            "realtime_unsupported",
            "AI calls need OpenAI, Google or xAI as the AI provider (realtime voice)",
        )),
    }
}

/// Creates the call row and its call token. Returns the call id and the token (`<id>.<secret>`). A phone
/// call checks the rules under a per-number lock held until the row is in, so two requests for one
/// number cannot both pass the attempt limit. `key` (phone calls) seals the voicemail and, on the
/// company's own account, a copy of the account for the callbacks.
async fn open_call_row(
    st: &AppState,
    ctx: &CompanyCtx,
    provider: &str,
    req: &CallRequest,
    rules: &Rules,
    key: Option<&crypto::Secret32>,
) -> AppResult<(Uuid, String)> {
    let customer = customers::load(&st.db, ctx, req.customer_id).await?;
    let (engine, _) = realtime(&ai::load(st, ctx).await?)?;
    let language = if req.language.is_empty() { "en" } else { req.language.as_str() };
    if !languages(engine).contains(&language) {
        return Err(AppError::field("language", "unsupported"));
    }
    let mut tx = ctx.begin(&st.db).await?;
    if provider != "browser" {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("call:{}:{}", ctx.id, req.phone))
            .execute(&mut *tx)
            .await?;
        check_rules(st, &mut tx, ctx, rules.hours, req.customer_id, &req.phone).await?;
    }
    let (token_id, secret) = integrations::insert_token_tx(
        &mut tx,
        &ctx.auth,
        ctx.id,
        std::slice::from_ref(ctx),
        "Phone call",
        Scope::Write,
        None,
        None,
        true,
        "call",
    )
    .await?;
    // Valid for the longest call plus 10 minutes; deleted as soon as the call ends.
    sqlx::query("UPDATE api_tokens SET expires_at = now() + make_interval(secs => $2) WHERE id = $1")
        .bind(token_id)
        .bind((rules.max_seconds + 600) as f64)
        .execute(&mut *tx)
        .await?;
    let id = Uuid::now_v7();
    let data = CallData {
        phone: req.phone.clone(),
        goal: req.goal.trim().chars().take(1000).collect(),
        context: req.context.clone(),
        language: language.into(),
        ui_language: if PANEL_LANGUAGES.contains(&req.ui_language.as_str()) {
            req.ui_language.clone()
        } else {
            "en".into()
        },
        customer_name: customer.data.name.clone(),
        record: req.context["record"] == true && provider != "browser",
        key: key.filter(|_| rules.own).map(|k| crypto::hex(k.as_slice())),
    };
    // The voicemail text (name, invoice, balance) is not kept in clear while the call runs.
    let voicemail = req.context["voicemail"].as_str().map(|v| v.chars().take(400).collect::<String>());
    let voicemail = key.zip(voicemail).map(|(k, v)| crypto::encrypt(k, VOICEMAIL_AAD, v.as_bytes()));
    let account = key
        .zip(rules.twilio.as_ref().filter(|_| rules.own))
        .map(|(k, tw)| crypto::encrypt(k, ACCOUNT_AAD, &serde_json::to_vec(tw).expect("serialisable")));
    sqlx::query(
        "INSERT INTO calls (id, company_id, customer_id, campaign_target, created_by, provider, token_id, voicemail, data, recording, account_sealed) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(id)
    .bind(ctx.id)
    .bind(req.customer_id)
    .bind(req.campaign_target)
    .bind(ctx.auth.user_id)
    .bind(provider)
    .bind(token_id)
    .bind(voicemail)
    .bind(seal_doc(&ctx.dek, "calls", id, &data))
    .bind(data.record)
    .bind(account)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((id, format!("{token_id}.{}", crypto::b64u(secret.as_slice()))))
}

/// Places a phone call with the AI. `ctx` comes from a member's session or an outreach agent; the call
/// runs on its own call token, so it keeps working after the request that started it returns.
pub async fn place_call(st: &AppState, ctx: CompanyCtx, req: CallRequest) -> AppResult<Uuid> {
    ctx.require(Role::Accountant)?;
    let rules = rules_for(st, &ctx).await?;
    let tw = rules.twilio.clone().ok_or_else(|| {
        AppError::conflict("calls_not_configured", "Set up phone calls in Settings → Services (Twilio account)")
    })?;
    realtime(&ai::load(st, &ctx).await?)?;
    let phone = e164(&req.phone).ok_or_else(|| AppError::field("phone", "invalid_phone"))?;
    if req.goal.trim().is_empty() {
        return Err(AppError::field("goal", "required"));
    }
    st.guard.hit(&format!("calls:{}", ctx.id), 60, 3600).await?;
    // The call's own key, carried only by the callback URLs (as their Basic password): the callbacks have
    // no company key, and open the voicemail and the company's own account with it.
    let key = crypto::random_key();
    let k = crypto::hex(key.as_slice());
    let voicemail = req.context["voicemail"].is_string();
    let req = CallRequest { phone: phone.clone(), ..req };
    let (id, token) = open_call_row(st, &ctx, "twilio", &req, &rules, Some(&key)).await?;
    let base = st.cfg.public_url.trim_end_matches('/');
    let stream =
        format!("{}/api/calls/stream/{id}", base.replacen("https://", "wss://", 1).replacen("http://", "ws://", 1));
    let twiml = format!(
        "<Response><Connect><Stream url=\"{stream}\"><Parameter name=\"t\" value=\"{token}\"/></Stream></Connect></Response>"
    );
    let status_cb = callback_url(base, &format!("/api/calls/status/{id}"), &k);
    let amd_cb = callback_url(base, &format!("/api/calls/amd/{id}"), &k);
    let max = rules.max_seconds.to_string();
    let form: Vec<(&str, &str)> = vec![
        ("To", &phone),
        ("From", caller_id(&tw.from, &phone)),
        ("Twiml", &twiml),
        ("StatusCallback", &status_cb),
        ("StatusCallbackMethod", "POST"),
        ("StatusCallbackEvent", "initiated"),
        ("StatusCallbackEvent", "ringing"),
        ("StatusCallbackEvent", "answered"),
        ("StatusCallbackEvent", "completed"),
        // With a voicemail to leave, wait for the greeting to end (the beep); otherwise hang up early.
        ("MachineDetection", if voicemail { "DetectMessageEnd" } else { "Enable" }),
        ("AsyncAmd", "true"),
        ("AsyncAmdStatusCallback", &amd_cb),
        ("TimeLimit", &max),
    ];
    let mut form = form;
    if req.context["record"] == true {
        // Recording only when asked for, and the assistant announces it first (instructions()).
        form.push(("Record", "true"));
    }
    match twilio(st, &tw, "Calls.json", &form).await {
        Ok(v) => {
            sqlx::query("UPDATE calls SET provider_ref = $2, status = 'ringing' WHERE id = $1")
                .bind(id)
                .bind(v["sid"].as_str())
                .execute(&st.db)
                .await?;
        }
        Err(e) => {
            // Without the provider's answer the phone may have rung: it counts as an attempt (`check_rules`).
            if matches!(e, AppError::Api { code: "telephony_unavailable", .. }) {
                sqlx::query("UPDATE calls SET provider_ref = 'unanswered' WHERE id = $1")
                    .bind(id)
                    .execute(&st.db)
                    .await?;
            }
            end_without_stream(st, id, "failed").await?;
            return Err(e);
        }
    }
    ctx.audit(&st.db, "call.placed", json!({ "call_id": id, "provider": "twilio" })).await;
    Ok(id)
}

/// The outcome and summary of a finished call: `None` while it is running.
pub async fn outcome(st: &AppState, ctx: &CompanyCtx, call_id: Uuid) -> AppResult<Option<(String, Summary)>> {
    let r = sqlx::query("SELECT outcome, summary_enc, ended_at FROM calls WHERE id = $1 AND company_id = $2")
        .bind(call_id)
        .bind(ctx.id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    if r.get::<Option<OffsetDateTime>, _>("ended_at").is_none() {
        return Ok(None);
    }
    let summary = match r.get::<Option<Vec<u8>>, _>("summary_enc") {
        Some(b) => open_doc::<Summary>(&ctx.dek, "calls-summary", call_id, &b)?,
        None => Summary::default(),
    };
    Ok(Some((r.get::<Option<String>, _>("outcome").unwrap_or_else(|| "other".into()), summary)))
}

/// A call that ends before any media flowed (no answer, busy, failed): status only, token deleted, and
/// `call.ended` recorded once, by whichever request makes the transition.
async fn end_without_stream(st: &AppState, id: Uuid, status: &str) -> AppResult<()> {
    let Some(r) = sqlx::query(
        "UPDATE calls SET status = $2, outcome = COALESCE(outcome, $2), ended_at = now(), voicemail = NULL \
         WHERE id = $1 AND started_at IS NULL AND ended_at IS NULL RETURNING company_id, token_id, outcome",
    )
    .bind(id)
    .bind(status)
    .fetch_optional(&st.db)
    .await?
    else {
        return Ok(());
    };
    if let Some(t) = r.get::<Option<Uuid>, _>("token_id") {
        sqlx::query("DELETE FROM api_tokens WHERE id = $1 AND kind = 'call'").bind(t).execute(&st.db).await?;
    }
    let (company, outcome): (Uuid, String) = (r.get("company_id"), r.get("outcome"));
    let event = json!({ "object": "call", "id": id, "status": status, "outcome": outcome });
    crate::webhooks::emit(st, company, "call.ended", event).await;
    let details = json!({ "call_id": id, "outcome": outcome, "status": status });
    crate::audit(&st.db, Some(company), None, "call.ended", details, "").await;
    Ok(())
}

/// Calls still open after two hours (a lost callback or a crashed stream) end as failed, with
/// `call.ended` like any other end.
pub async fn expire_stale(st: &AppState) -> AppResult<()> {
    let rows = sqlx::query(
        "UPDATE calls SET status = 'failed', outcome = COALESCE(outcome, 'failed'), ended_at = now(), \
         provider_ref = COALESCE(provider_ref, 'unanswered'), voicemail = NULL, token_id = NULL \
         WHERE ended_at IS NULL AND created_at < now() - interval '2 hours' \
         RETURNING id, company_id, outcome",
    )
    .fetch_all(&st.db)
    .await?;
    for r in rows {
        let (id, company, outcome): (Uuid, Uuid, String) = (r.get("id"), r.get("company_id"), r.get("outcome"));
        let event = json!({ "object": "call", "id": id, "status": "failed", "outcome": outcome });
        crate::webhooks::emit(st, company, "call.ended", event).await;
        let details = json!({ "call_id": id, "outcome": outcome, "status": "failed" });
        crate::audit(&st.db, Some(company), None, "call.ended", details, "").await;
    }
    // The copy of a company's Twilio account outlives the call only for its late status callbacks.
    sqlx::query("UPDATE calls SET account_sealed = NULL WHERE account_sealed IS NOT NULL AND ended_at < now() - interval '1 hour'")
        .execute(&st.db)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Twilio
// ---------------------------------------------------------------------------

/// A Twilio REST call on the account (form-encoded, basic auth).
async fn twilio(st: &AppState, tw: &Twilio, path: &str, form: &[(&str, &str)]) -> AppResult<Value> {
    let url = format!("{}/2010-04-01/Accounts/{}/{path}", st.cfg.calls.api.trim_end_matches('/'), tw.sid);
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
    let res = st
        .outbound(reqwest::Method::POST, &url)?
        .basic_auth(&tw.sid, Some(&tw.token))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .timeout(Duration::from_secs(20))
        .body(body)
        .send()
        .await
        .map_err(|e| {
            AppError::new(StatusCode::BAD_GATEWAY, "telephony_unavailable", format!("Twilio: {}", e.without_url()))
        })?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or_default();
    if refused(status, &v) {
        let msg = v["message"].as_str().unwrap_or("request refused");
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "telephony_failed", format!("Twilio: {msg}")));
    }
    if !status.is_success() || !v.is_object() {
        let msg = format!("Twilio: an unreadable answer (HTTP {})", status.as_u16());
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "telephony_unavailable", msg));
    }
    Ok(v)
}

/// Whether an answer surely means that nothing was done: Twilio's own error (they have a `code`) with a 4xx other than a
/// timeout. A gateway's error page, or any 5xx, may follow a call Twilio took.
fn refused(status: StatusCode, answer: &Value) -> bool {
    status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT && answer["code"].is_number()
}

/// `X-Twilio-Signature`: base64 HMAC-SHA1 of the URL followed by the sorted form fields.
pub fn twilio_signature(token: &str, url: &str, params: &BTreeMap<String, String>) -> String {
    let mut mac = hmac::Hmac::<sha1::Sha1>::new_from_slice(token.as_bytes()).expect("any key length");
    mac.update(url.as_bytes());
    for (k, v) in params {
        mac.update(k.as_bytes());
        mac.update(v.as_bytes());
    }
    B64.encode(mac.finalize().into_bytes())
}

/// The Basic username of the callback URLs; the password is the call's key. Twilio first calls a
/// callback without credentials and sends those of the URL in `Authorization` after a 401 carrying
/// `WWW-Authenticate` (twilio.com/docs/usage/security), so the key never appears in a request line.
const CALLBACK_USER: &str = "calls";
const CALLBACK_CHALLENGE: &str = "Basic realm=\"fiscenvo-calls\"";

/// A callback URL with the call's key as its Basic password (hex: no character Twilio's URL
/// credentials could trip on).
fn callback_url(public: &str, path: &str, k: &str) -> String {
    let plain = format!("{}{path}", public.trim_end_matches('/'));
    let Ok(mut u) = url::Url::parse(&plain) else { return plain };
    if u.set_username(CALLBACK_USER).is_err() || u.set_password(Some(k)).is_err() {
        return plain;
    }
    u.into()
}

/// The URL Twilio signs for a callback: the URL it was given without its credentials and, over https,
/// without a port (twilio.com/docs/usage/security, "voice over HTTPS"). `path` includes the query.
fn signed_url(public: &str, path: &str) -> String {
    let base = public.trim_end_matches('/');
    match url::Url::parse(base) {
        Ok(mut u) if u.scheme() == "https" && u.port().is_some() => {
            let _ = u.set_port(None);
            format!("{}{path}", u.as_str().trim_end_matches('/'))
        }
        _ => format!("{base}{path}"),
    }
}

/// The call's key from `Authorization: Basic` with the callback user.
fn basic_key(headers: &HeaderMap) -> Option<String> {
    let (scheme, value) = headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let pair = String::from_utf8(B64.decode(value.trim()).ok()?).ok()?;
    let (user, k) = pair.split_once(':')?;
    (user == CALLBACK_USER).then(|| k.to_string())
}

/// A call's key from its text: hex, or base64url in calls placed before Basic-auth callbacks.
pub(crate) fn parse_key(k: &str) -> Option<[u8; 32]> {
    let bytes = match k.len() {
        64 => data_encoding::HEXLOWER_PERMISSIVE.decode(k.as_bytes()).ok()?,
        _ => crypto::b64u_decode(k)?,
    };
    bytes.try_into().ok()
}

/// The Twilio account of a call: the company's own, opened from the call's copy with its key, or the
/// operator's. `None`: a copy the key does not open.
fn account_of(st: &AppState, sealed: Option<&[u8]>, key: Option<&[u8; 32]>) -> Option<Twilio> {
    let Some(sealed) = sealed else { return st.cfg.calls.twilio.clone() };
    serde_json::from_slice(&crypto::decrypt(key?, ACCOUNT_AAD, sealed).ok()?).ok()
}

async fn call_account(st: &AppState, id: Uuid, key: Option<&[u8; 32]>) -> Option<Twilio> {
    let row: Option<Vec<u8>> = sqlx::query_scalar("SELECT account_sealed FROM calls WHERE id = $1")
        .bind(id)
        .fetch_optional(&st.db)
        .await
        .ok()??;
    account_of(st, row.as_deref(), key)
}

/// A Twilio callback, checked: the call's key from the Basic credentials, then `X-Twilio-Signature`
/// with the auth token of the call's account over the URL Twilio signs. Returns the account and the
/// key; `Err` is the answer: `401` asks Twilio for the URL's credentials, `403` refuses.
async fn verified(
    st: &AppState,
    headers: &HeaderMap,
    id: Uuid,
    q: &CallbackQ,
    path: String,
    params: &BTreeMap<String, String>,
) -> Result<(Twilio, Option<[u8; 32]>), Response> {
    let forbidden = || StatusCode::FORBIDDEN.into_response();
    let row: Option<(Option<Vec<u8>>, bool)> =
        sqlx::query_as("SELECT account_sealed, voicemail IS NOT NULL FROM calls WHERE id = $1")
            .bind(id)
            .fetch_optional(&st.db)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let Some((sealed, voicemail)) = row else { return Err(forbidden()) };
    let key = match basic_key(headers).or_else(|| q.k.clone()) {
        Some(k) => Some(parse_key(&k).ok_or_else(forbidden)?),
        None => None,
    };
    // Only a call with something sealed under its key needs it; others are checked by signature alone.
    if key.is_none() && (sealed.is_some() || voicemail) {
        let challenge = [(axum::http::header::WWW_AUTHENTICATE, CALLBACK_CHALLENGE)];
        return Err((StatusCode::UNAUTHORIZED, challenge).into_response());
    }
    let tw = account_of(st, sealed.as_deref(), key.as_ref()).ok_or_else(forbidden)?;
    let url = signed_url(&st.cfg.public_url, &q.path(path));
    let given = headers.get("x-twilio-signature").and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !crypto::ct_eq(given.as_bytes(), twilio_signature(&tw.token, &url, params).as_bytes()) {
        return Err(forbidden());
    }
    Ok((tw, key))
}

#[derive(Deserialize)]
struct CallbackQ {
    // shortcut: `?k=` (base64url) is the callback URL of calls placed before Basic-auth callbacks; drop it
    // in the next release (a call lives at most two hours).
    k: Option<String>,
}

impl CallbackQ {
    fn path(&self, base: String) -> String {
        match &self.k {
            Some(k) => format!("{base}?k={k}"),
            None => base,
        }
    }
}

/// Status callback: ringing, answered, completed, busy, no answer, failed.
async fn status_hook(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<CallbackQ>,
    headers: HeaderMap,
    Form(params): Form<BTreeMap<String, String>>,
) -> Result<StatusCode, Response> {
    verified(&st, &headers, id, &q, format!("/api/calls/status/{id}"), &params).await?;
    let status = match params.get("CallStatus").map(String::as_str) {
        Some("queued" | "initiated") => "queued",
        Some("ringing") => "ringing",
        Some("in-progress") => "in_progress",
        Some("completed") => "completed",
        Some("busy") => "busy",
        Some("no-answer") => "no_answer",
        Some("canceled") => "canceled",
        Some(_) => "failed",
        None => return Ok(StatusCode::BAD_REQUEST),
    };
    let duration: Option<i32> = params.get("CallDuration").and_then(|d| d.parse().ok());
    let r = if ["completed", "busy", "no_answer", "canceled", "failed"].contains(&status) {
        // Media never flowed: nothing to summarise. With media, the bridge finishes the call.
        let r = end_without_stream(&st, id, status).await;
        let _ = sqlx::query("UPDATE calls SET duration = COALESCE($2, duration) WHERE id = $1")
            .bind(id)
            .bind(duration)
            .execute(&st.db)
            .await;
        r
    } else {
        sqlx::query("UPDATE calls SET status = $2 WHERE id = $1 AND ended_at IS NULL")
            .bind(id)
            .bind(status)
            .execute(&st.db)
            .await
            .map(|_| ())
            .map_err(Into::into)
    };
    if let Err(e) = r {
        tracing::warn!("call status update failed: {e:?}");
        return Ok(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Answering-machine detection: a person lets the assistant speak (`converse` waits for this); for a
/// machine, leave the prepared voicemail, or hang up.
async fn amd_hook(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<CallbackQ>,
    headers: HeaderMap,
    Form(params): Form<BTreeMap<String, String>>,
) -> Result<StatusCode, Response> {
    let (tw, key) = verified(&st, &headers, id, &q, format!("/api/calls/amd/{id}"), &params).await?;
    let answered = params.get("AnsweredBy").map(String::as_str).unwrap_or_default();
    let Ok(Some(row)) = sqlx::query(
        "UPDATE calls SET answered_by = $2 WHERE id = $1 AND ended_at IS NULL RETURNING provider_ref, voicemail",
    )
    .bind(id)
    .bind(answered)
    .fetch_optional(&st.db)
    .await
    else {
        return Ok(StatusCode::NO_CONTENT);
    };
    if !answered.starts_with("machine") && answered != "fax" {
        return Ok(StatusCode::NO_CONTENT);
    }
    let sid: Option<String> = row.get("provider_ref");
    let text = row
        .get::<Option<Vec<u8>>, _>("voicemail")
        .zip(key)
        .and_then(|(sealed, k)| crypto::decrypt(&k, VOICEMAIL_AAD, &sealed).ok())
        .and_then(|t| String::from_utf8(t.to_vec()).ok());
    let twiml = match text {
        Some(text) if answered.starts_with("machine_end") => {
            format!("<Response><Say>{}</Say><Hangup/></Response>", xml_escape(&text))
        }
        _ => "<Response><Hangup/></Response>".into(),
    };
    if let Some(sid) = sid {
        let _ = twilio(&st, &tw, &format!("Calls/{sid}.json"), &[("Twiml", &twiml)]).await;
    }
    let _ = sqlx::query("UPDATE calls SET outcome = 'voicemail' WHERE id = $1").bind(id).execute(&st.db).await;
    Ok(StatusCode::NO_CONTENT)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Ends a call at Twilio, on the account it was placed with (`key`: the call's own, from its data).
async fn hang_up(st: &AppState, id: Uuid, key: Option<&str>, sid: &str) -> AppResult<()> {
    if let Some(tw) = call_account(st, id, key.and_then(parse_key).as_ref()).await {
        twilio(st, &tw, &format!("Calls/{sid}.json"), &[("Status", "completed")]).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The media stream and the realtime model
// ---------------------------------------------------------------------------

async fn stream(ws: WebSocketUpgrade, State(st): State<AppState>, Path(id): Path<Uuid>) -> Response {
    ws.max_message_size(1 << 20).on_upgrade(move |socket| async move {
        if let Err(e) = run_stream(st, id, socket).await {
            tracing::warn!("call {id} stream ended: {e:?}");
        }
    })
}

/// Opens the company for a call from its token. Refuses ended calls and tokens of other calls.
async fn open_call(st: &AppState, id: Uuid, token: &str) -> AppResult<(CompanyCtx, CallData, Live)> {
    let invalid = || AppError::unauthorized("invalid_token");
    let (tid, secret) = token.split_once('.').ok_or_else(invalid)?;
    let tid: Uuid = tid.parse().map_err(|_| invalid())?;
    let secret = crypto::b64u_decode(secret).ok_or_else(invalid)?;
    let row = sqlx::query(
        "SELECT company_id, customer_id, provider, provider_ref, token_id, data FROM calls \
         WHERE id = $1 AND ended_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(invalid)?;
    if row.get::<Option<Uuid>, _>("token_id") != Some(tid) {
        return Err(invalid());
    }
    let session = integrations::open_token(st, tid, &secret, "call", "call").await?;
    let ctx = CompanyCtx::load(st, Auth(Arc::new(session)), row.get("company_id")).await?;
    let data: CallData = open_doc(&ctx.dek, "calls", id, &row.get::<Vec<u8>, _>("data"))?;
    // One stream per call: a second connection with the same token is refused.
    let started = sqlx::query(
        "UPDATE calls SET status = 'in_progress', started_at = now() WHERE id = $1 AND started_at IS NULL AND ended_at IS NULL",
    )
    .bind(id)
    .execute(&st.db)
    .await?;
    if started.rows_affected() != 1 {
        return Err(invalid());
    }
    let live = Live {
        id,
        customer: row.get::<Option<Uuid>, _>("customer_id").unwrap_or_default(),
        browser: row.get::<String, _>("provider") == "browser",
        provider_ref: row.get("provider_ref"),
        token: tid,
        transcript: Vec::new(),
        outcome: None,
        notes: Vec::new(),
        promised_date: None,
    };
    Ok((ctx, data, live))
}

/// The state of a call in progress.
struct Live {
    id: Uuid,
    customer: Uuid,
    browser: bool,
    provider_ref: Option<String>,
    token: Uuid,
    transcript: Vec<Said>,
    outcome: Option<String>,
    notes: Vec<String>,
    promised_date: Option<String>,
}

type ModelWs = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_model(st: &AppState, s: &AiSettings, engine: &str, model: &str) -> AppResult<ModelWs> {
    use tungstenite::client::IntoClientRequest;
    let base = match engine {
        "openai" => &st.cfg.ai_openai_url,
        "xai" => &st.cfg.ai_xai_url,
        _ => &st.cfg.ai_google_url,
    };
    let url = reqwest::Url::parse(base).map_err(|_| AppError::internal("bad AI URL"))?;
    let host = url.host_str().unwrap_or_default().to_string();
    if url.scheme() != "https" && !(url.scheme() == "http" && config::is_local(&host)) {
        return Err(AppError::internal(format!("refusing plaintext realtime connection to {host}")));
    }
    st.cfg.residency_check(&host)?;
    let ws_base = base.trim_end_matches('/').replacen("https://", "wss://", 1).replacen("http://", "ws://", 1);
    let key = s.api_key.clone().unwrap_or_default();
    let target = if engine == "google" {
        format!("{ws_base}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent")
    } else {
        format!("{ws_base}/v1/realtime?model={model}")
    };
    let mut req = target.into_client_request().map_err(|e| AppError::internal(format!("realtime request: {e}")))?;
    let (name, value) =
        if engine == "google" { ("x-goog-api-key", key.clone()) } else { ("authorization", format!("Bearer {key}")) };
    req.headers_mut().insert(name, value.parse().map_err(|_| AppError::internal("bad key header"))?);
    let (ws, _) = tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(req))
        .await
        .map_err(|_| ai_err("the realtime model did not answer"))?
        .map_err(|e| ai_err(&format!("realtime connection failed: {}", redact(&e.to_string(), &key))))?;
    Ok(ws)
}

fn ai_err(msg: &str) -> AppError {
    AppError::new(StatusCode::FAILED_DEPENDENCY, "ai_error", msg)
}

fn redact(s: &str, key: &str) -> String {
    if key.is_empty() { s.to_string() } else { s.replace(key, "***") }
}

/// The model's instructions for this call.
fn instructions(company: &str, data: &CallData) -> String {
    let language = language_name(&data.language);
    format!(
        "You are an AI assistant making a phone call to {customer} on behalf of {company}.\n\
         Goal of this call: {goal}\n\n\
         Rules:\n\
         - Start by saying you are an AI assistant calling on behalf of {company}, the purpose of the call, and that the call is {kept} for the company's records. Introduce yourself once only, not again after a tool call.\n\
         - Start in {language}. If the person asks whether you speak another language, asks for one or speaks one, switch at once without asking, and keep using that language for the rest of the call (also after using a tool, and even if they go on in the first language) until they ask to change back.\n\
         - Short sentences, one question at a time, polite and calm.\n\
         - Stay on the goal. Use the tools for every fact about invoices, amounts and dates; never guess or invent.\n\
         - Never ask for or accept card numbers, passwords or one-time codes. For a payment, offer to email a secure payment link (send_payment_link) or to repeat the bank details on the invoice.\n\
         - If the person says they do not want calls, apologise, call mark_do_not_call and end politely. Stop after the first clear no.\n\
         - If they ask for a person, say a colleague will call back and call schedule_follow_up.\n\
         - If they promise to pay, confirm the date and amount and call record_promise_to_pay.\n\
         - Before saying goodbye, call log_outcome.\n\
         Context from the books: {context}",
        customer = data.customer_name,
        goal = data.goal,
        context = data.context,
        kept = if data.record { "recorded and transcribed" } else { "transcribed" },
    )
}

/// The tools a call may use: reads plus safe writes. Never an irreversible or critical action.
fn tool_specs() -> Vec<(&'static str, &'static str, Value)> {
    let obj = |props: Value, required: &[&str]| json!({ "type": "object", "properties": props, "required": required });
    vec![
        (
            "get_account",
            "The customer's open invoices: number, total, amount due, due date, overdue.",
            obj(json!({}), &[]),
        ),
        (
            "log_outcome",
            "Record how the call went, before ending it.",
            obj(
                json!({ "outcome": { "type": "string", "enum": OUTCOMES }, "note": { "type": "string" } }),
                &["outcome"],
            ),
        ),
        (
            "schedule_follow_up",
            "Create a follow-up task for a colleague (call back, send documents…).",
            obj(
                json!({ "date": { "type": "string", "description": "YYYY-MM-DD" }, "note": { "type": "string" } }),
                &["date", "note"],
            ),
        ),
        (
            "record_promise_to_pay",
            "The person promised to pay: amount (AED), date, and the invoice if known.",
            obj(
                json!({ "date": { "type": "string", "description": "YYYY-MM-DD" }, "amount": { "type": "string" },
                        "invoice": { "type": "string", "description": "invoice number, e.g. INV-00012" } }),
                &["date", "amount"],
            ),
        ),
        (
            "send_payment_link",
            "Email the customer a secure online payment link for an invoice.",
            obj(json!({ "invoice": { "type": "string", "description": "invoice number" } }), &["invoice"]),
        ),
        ("mark_do_not_call", "The person asked not to be called again.", obj(json!({}), &[])),
    ]
}

async fn run_tool(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &CallData,
    live: &mut Live,
    name: &str,
    args: &Value,
) -> Value {
    match call_tool(st, ctx, data, live, name, args).await {
        Ok(v) => v,
        Err(e) => crate::agent::failure(e),
    }
}

async fn call_tool(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &CallData,
    live: &mut Live,
    name: &str,
    args: &Value,
) -> AppResult<Value> {
    let s = |k: &str| args[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    match name {
        "get_account" => {
            // The member who placed the call may have lost sight of the sales area since.
            ctx.need(Area::Sales, false)?;
            let today = invoices::today();
            let open: Vec<Value> = open_invoices(st, ctx, live.customer)
                .await?
                .iter()
                .map(|i| i.summary(&data.customer_name, today))
                .map(|v| {
                    json!({ "number": v["number"], "total": v["total"], "due": v["due"], "currency": v["currency"],
                                 "due_date": v["due_date"], "overdue": v["overdue"] })
                })
                .collect();
            Ok(json!({ "customer": data.customer_name, "open_invoices": open }))
        }
        "log_outcome" => {
            let o = s("outcome").filter(|o| OUTCOMES.contains(&o.as_str())).unwrap_or_else(|| "other".into());
            live.outcome = Some(o.clone());
            if let Some(n) = s("note") {
                live.notes.push(n);
            }
            Ok(json!({ "logged": o }))
        }
        "schedule_follow_up" => {
            let note = s("note").unwrap_or_default();
            let task = crm::TaskIn {
                title: format!("Follow up after AI call: {}", note.chars().take(120).collect::<String>()),
                notes: Some(note),
                due_date: s("date"),
                due_at: None,
                assignee_id: None,
                customer_id: Some(live.customer),
                deal_id: None,
                ..Default::default()
            };
            crm::insert_task(st, ctx, task).await?;
            if live.outcome.is_none() {
                live.outcome = Some("callback".into());
            }
            Ok(json!({ "scheduled": s("date") }))
        }
        "record_promise_to_pay" => {
            let (date, amount) = (s("date").unwrap_or_default(), s("amount").unwrap_or_default());
            let on = s("invoice").map(|i| format!(" for {i}")).unwrap_or_default();
            let text = format!("Promise to pay AED {amount}{on} by {date} (AI call).");
            crm::insert_note(
                st,
                ctx,
                crm::NoteIn {
                    customer_id: Some(live.customer),
                    deal_id: None,
                    kind: Some("call".into()),
                    text: text.clone(),
                },
            )
            .await?;
            let task = crm::TaskIn {
                title: format!("Check payment promised{on}: AED {amount}"),
                notes: Some(text),
                due_date: Some(date.clone()),
                due_at: None,
                assignee_id: None,
                customer_id: Some(live.customer),
                deal_id: None,
                ..Default::default()
            };
            crm::insert_task(st, ctx, task).await?;
            live.outcome = Some("promise_to_pay".into());
            live.promised_date = crate::validate::parse_date(&date).map(|d| d.to_string());
            Ok(json!({ "recorded": { "amount": amount, "date": date } }))
        }
        "send_payment_link" => {
            // A payment link is a change to the invoice: as `payments/link`, it needs full sales access.
            ctx.need(Area::Sales, true)?;
            let wanted = s("invoice").unwrap_or_default();
            let inv = invoices::load_all(st, ctx)
                .await?
                .into_iter()
                .find(|i| {
                    i.doc.input.customer_id == Some(live.customer)
                        && i.number.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&wanted))
                })
                .ok_or_else(|| AppError::field("invoice", "not_found"))?;
            let saved = payments::create_for(st, ctx, inv.id).await?;
            let url = saved.doc.online_payment.as_ref().map(|o| o.url.clone()).unwrap_or_default();
            let to = customers::load(&st.db, ctx, live.customer).await?.data.email.filter(|e| !e.is_empty());
            let Some(to) = to else {
                return Ok(json!({ "error": "the customer has no email address on file" }));
            };
            let number = saved.number.clone().unwrap_or_default();
            let body = format!(
                "As discussed on the phone, you can pay {number} securely here:\n{url}\n\n\
                 كما تحدثنا هاتفيًا، يمكنكم دفع {number} بأمان عبر الرابط أعلاه."
            );
            let Some(mailer) = crate::smtp::mailer(st, ctx).await?.or_else(|| st.mailer.clone()) else {
                return Ok(json!({ "error": "email is not set up; read the bank details on the invoice instead" }));
            };
            // Awaited: the model tells the person the link was sent only once the mail server took it.
            let subject = format!("Payment link for {number}");
            let company = ctx.profile(&st.db).await?;
            let letter = crate::mail::Outgoing::from_company(ctx, &company, to.clone(), subject, body);
            match tokio::time::timeout(Duration::from_secs(20), mailer.send_full(&letter)).await {
                Ok(Ok(())) => Ok(json!({ "sent_to": mask_email(&to) })),
                failed => {
                    tracing::warn!("call {}: payment link email failed: {failed:?}", live.id);
                    Ok(json!({ "error": "the email could not be sent; read the bank details on the invoice instead" }))
                }
            }
        }
        "mark_do_not_call" => {
            if !data.phone.is_empty() {
                // A browser test call has no number to block.
                add_do_not_call(st, ctx, &data.phone, "customer_request").await?;
            }
            live.outcome = Some("opt_out".into());
            Ok(json!({ "do_not_call": true }))
        }
        _ => Err(AppError::field("tool", "unknown")),
    }
}

fn mask_email(e: &str) -> String {
    match e.split_once('@') {
        Some((u, d)) => format!("{}***@{d}", u.chars().next().unwrap_or('*')),
        None => "***".into(),
    }
}

/// Audio and control towards the caller (the provider's media stream).
fn media(sid: &str, ulaw_b64: &str) -> Message {
    Message::Text(json!({ "event": "media", "streamSid": sid, "media": { "payload": ulaw_b64 } }).to_string().into())
}

fn clear(sid: &str) -> Message {
    Message::Text(json!({ "event": "clear", "streamSid": sid }).to_string().into())
}

fn model_msg(v: Value) -> tungstenite::Message {
    tungstenite::Message::Text(v.to_string().into())
}

async fn run_stream(st: AppState, id: Uuid, mut socket: WebSocket) -> AppResult<()> {
    // The provider says "connected", then "start" with our token in its custom parameters.
    let start = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(Ok(m)) = socket.recv().await {
            if let Message::Text(t) = m
                && let Ok(v) = serde_json::from_str::<Value>(&t)
                && v["event"] == "start"
            {
                return Some(v);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| AppError::bad_request("no start event"))?;
    let sid = start["start"]["streamSid"].as_str().unwrap_or_default().to_string();
    let token = start["start"]["customParameters"]["t"].as_str().unwrap_or_default();
    let (ctx, data, mut live) = match open_call(&st, id, token).await {
        Ok(x) => x,
        Err(e) => {
            let _ = socket.send(Message::Close(None)).await;
            return Err(e);
        }
    };
    let settings = ai::load(&st, &ctx).await?;
    let result = converse(&st, &ctx, &data, &mut live, &settings, &sid, &mut socket).await;
    let _ = socket.send(Message::Close(None)).await;
    // Ended here (time limit, silence, the model went away): hang up. When the line ended the stream
    // (the person hung up, or a voicemail took over the call) there is nothing to hang up.
    if !live.browser
        && !matches!(result, Ok(true))
        && let Some(sid) = &live.provider_ref
        && let Err(e) = hang_up(&st, id, data.key.as_deref(), sid).await
    {
        tracing::warn!("call {id}: hanging up failed: {e:?}");
    }
    finish(&st, &ctx, &settings, &data, &live, if result.is_ok() { "completed" } else { "failed" }).await?;
    result.map(|_| ())
}

/// The conversation: provider audio in, model audio out, tools, barge-in, time limits. `true` when the
/// line ended it.
async fn converse(
    st: &AppState,
    ctx: &CompanyCtx,
    data: &CallData,
    live: &mut Live,
    s: &AiSettings,
    sid: &str,
    socket: &mut WebSocket,
) -> AppResult<bool> {
    let (engine, model) = realtime(s)?;
    let company = ctx.profile(&st.db).await?.display_name().to_string();
    let ws = connect_model(st, s, engine, model).await?;
    let (mut tx, mut rx) = ws.split();
    let specs = tool_specs();
    let rules = instructions(&company, data);
    let gemini = engine == "google";
    if gemini {
        let decls: Vec<Value> = specs
            .iter()
            .map(|(n, d, p)| json!({ "name": n, "description": d, "parametersJsonSchema": ai::google_schema(p) }))
            .collect();
        tx.send(model_msg(json!({ "setup": {
            "model": model,
            "generationConfig": { "responseModalities": ["AUDIO"] },
            "systemInstruction": { "parts": [{ "text": rules }] },
            "tools": [{ "functionDeclarations": decls }],
            "inputAudioTranscription": {}, "outputAudioTranscription": {},
        } })))
        .await
        .map_err(|e| ai_err(&format!("realtime send: {e}")))?;
    } else {
        let tools: Vec<Value> = specs
            .iter()
            .map(|(n, d, p)| json!({ "type": "function", "name": n, "description": d, "parameters": p }))
            .collect();
        // The phone's µ-law passes through unchanged both ways. xAI takes the voice and turn detection
        // at the top of the session (its cookbook phone agent), OpenAI under `audio`.
        let session = if engine == "xai" {
            json!({ "instructions": rules, "tools": tools, "voice": "eve", "turn_detection": { "type": "server_vad" },
                    "audio": { "input": { "format": { "type": "audio/pcmu" }, "transcription": { "model": "grok-transcribe" } },
                               "output": { "format": { "type": "audio/pcmu" } } } })
        } else {
            json!({ "type": "realtime", "instructions": rules, "tools": tools,
                    "audio": {
                        "input": { "format": { "type": "audio/pcmu" }, "turn_detection": { "type": "server_vad" },
                                   "transcription": { "model": "gpt-4o-mini-transcribe" } },
                        "output": { "format": { "type": "audio/pcmu" }, "voice": "marin" },
                    } })
        };
        tx.send(model_msg(json!({ "type": "session.update", "session": session })))
            .await
            .map_err(|e| ai_err(&format!("realtime send: {e}")))?;
    }
    let started = tokio::time::Instant::now();
    let deadline = started + Duration::from_secs(rules_for(st, ctx).await?.max_seconds);
    let mut last_activity = started;
    let (mut ready, mut heard, mut greeted, mut responding) = (!gemini, false, false, false);
    // A phone call: nothing reaches the model, and it does not greet, until a person is known to have
    // answered, so it never talks to an answering machine (`amd_hook` leaves the voicemail instead).
    let mut answered = live.browser;
    let (mut said_in, mut said_out) = (String::new(), String::new());
    let mut heard_item: Option<String> = None;
    let mut written: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut line_ended = false;
    // A function call is announced twice (arguments done, output item done); it runs once.
    let mut calls_run: std::collections::HashSet<String> = std::collections::HashSet::new();
    loop {
        tokio::select! {
            msg = socket.recv() => {
                let Some(Ok(msg)) = msg else { line_ended = true; break };
                let Message::Text(t) = msg else { continue };
                let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                match v["event"].as_str() {
                    Some("media") if ready && answered => {
                        let payload = v["media"]["payload"].as_str().unwrap_or_default();
                        let out = if gemini {
                            let ulaw = B64.decode(payload).unwrap_or_default();
                            let pcm = audio::resample(&audio::decode(&ulaw), 8000, 16_000);
                            json!({ "realtimeInput": { "audio": { "data": B64.encode(audio::pcm_bytes(&pcm)), "mimeType": "audio/pcm;rate=16000" } } })
                        } else {
                            json!({ "type": "input_audio_buffer.append", "audio": payload })
                        };
                        if tx.send(model_msg(out)).await.is_err() { break; }
                    }
                    Some("stop") => { line_ended = true; break }
                    _ => {}
                }
            }
            msg = rx.next() => {
                let text = match msg {
                    Some(Ok(tungstenite::Message::Text(t))) => t.to_string(),
                    Some(Ok(tungstenite::Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                    Some(Ok(_)) => continue,
                    _ => break,
                };
                let Ok(e) = serde_json::from_str::<Value>(&text) else { continue };
                let mut to_model: Vec<Value> = Vec::new();
                if gemini {
                    if e.get("setupComplete").is_some() { ready = true; }
                    if let Some(sc) = e.get("serverContent") {
                        if sc["interrupted"] == true {
                            let _ = socket.send(clear(sid)).await;
                        }
                        for p in sc["modelTurn"]["parts"].as_array().into_iter().flatten() {
                            if let Some(d) = p["inlineData"]["data"].as_str() {
                                let pcm = audio::pcm_from_bytes(&B64.decode(d).unwrap_or_default());
                                let ulaw = audio::encode(&audio::resample(&pcm, 24_000, 8000));
                                if socket.send(media(sid, &B64.encode(ulaw))).await.is_err() { break; }
                                last_activity = tokio::time::Instant::now();
                            }
                        }
                        if let Some(t) = sc["inputTranscription"]["text"].as_str() {
                            said_in.push_str(t);
                            heard = true;
                            last_activity = tokio::time::Instant::now();
                        }
                        if let Some(t) = sc["outputTranscription"]["text"].as_str() { said_out.push_str(t); }
                        if sc["turnComplete"] == true || sc["interrupted"] == true {
                            flush(live, socket, "customer", &mut said_in).await;
                            flush(live, socket, "assistant", &mut said_out).await;
                        }
                    }
                    for fc in e["toolCall"]["functionCalls"].as_array().into_iter().flatten() {
                        let name = fc["name"].as_str().unwrap_or_default();
                        let out = run_tool(st, ctx, data, live, name, &fc["args"]).await;
                        tool_event(live, socket, name).await;
                        let response = if out.is_object() { out } else { json!({ "result": out }) };
                        to_model.push(json!({ "toolResponse": { "functionResponses": [
                            { "id": fc["id"], "name": name, "response": response }] } }));
                    }
                    if e.get("goAway").is_some() { break; }
                } else {
                    let kind = e["type"].as_str().unwrap_or_default();
                    let function_call = match kind {
                        "response.function_call_arguments.done" => Some(&e),
                        "response.output_item.done" if e["item"]["type"] == "function_call" => Some(&e["item"]),
                        _ => None,
                    };
                    if let Some(c) = function_call.filter(|c| calls_run.insert(c["call_id"].as_str().unwrap_or_default().to_string())) {
                        let name = c["name"].as_str().unwrap_or_default();
                        let args: Value = serde_json::from_str(c["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                        let out = run_tool(st, ctx, data, live, name, &args).await;
                        tool_event(live, socket, name).await;
                        to_model.push(json!({ "type": "conversation.item.create", "item": {
                            "type": "function_call_output", "call_id": c["call_id"], "output": out.to_string() } }));
                        to_model.push(json!({ "type": "response.create" }));
                    }
                    match kind {
                        "session.updated" => ready = true,
                        "input_audio_buffer.speech_started" => {
                            heard = true;
                            last_activity = tokio::time::Instant::now();
                            // Barge-in: the caller talks over the assistant. The line may still be playing
                            // audio of a finished response (it arrives faster than real time), so always clear.
                            // shortcut: the model is not told where it was cut off (conversation.item.truncate);
                            // add it if answers start referring to words the caller never heard.
                            let _ = socket.send(clear(sid)).await;
                            if responding {
                                to_model.push(json!({ "type": "response.cancel" }));
                            }
                        }
                        "response.created" => responding = true,
                        "response.done" => responding = false,
                        "response.output_audio.delta" => {
                            if let Some(d) = e["delta"].as_str() {
                                if socket.send(media(sid, d)).await.is_err() { break; }
                                last_activity = tokio::time::Instant::now();
                            }
                        }
                        "response.output_audio_transcript.done" => {
                            if let Some(item) = heard_item.as_ref().filter(|_| !said_in.trim().is_empty()) {
                                written.insert(item.clone(), live.transcript.len());
                            }
                            flush(live, socket, "customer", &mut said_in).await;
                            let mut t = e["transcript"].as_str().unwrap_or_default().to_string();
                            flush(live, socket, "assistant", &mut t).await;
                        }
                        // xAI sends the line again as it grows: keep the latest text per item, write it once.
                        "conversation.item.input_audio_transcription.completed" => {
                            let item = e["item_id"].as_str().unwrap_or_default();
                            let latest = e["transcript"].as_str().unwrap_or_default().trim().to_string();
                            if let Some(line) = written.get(item).and_then(|&i| live.transcript.get_mut(i)) {
                                // A repeat after the line was written: keep the longer, later text in place.
                                if !latest.is_empty() { line.text = latest; }
                            } else {
                                if heard_item.as_deref() != Some(item) {
                                    if let Some(prev) = heard_item.as_ref().filter(|_| !said_in.trim().is_empty()) {
                                        written.insert(prev.clone(), live.transcript.len());
                                    }
                                    flush(live, socket, "customer", &mut said_in).await;
                                    heard_item = Some(item.to_string());
                                }
                                said_in = latest;
                            }
                        }
                        "error" => tracing::warn!(
                            "realtime model error on call {}: {}",
                            live.id,
                            redact(e["error"]["message"].as_str().unwrap_or_default(), s.api_key.as_deref().unwrap_or_default())
                        ),
                        _ => {}
                    }
                }
                for m in to_model {
                    if tx.send(model_msg(m)).await.is_err() { break; }
                }
            }
            _ = tick.tick() => {
                let now = tokio::time::Instant::now();
                if now >= deadline { break; }
                if !answered {
                    let by: Option<String> = sqlx::query_scalar("SELECT answered_by FROM calls WHERE id = $1")
                        .bind(live.id)
                        .fetch_one(&st.db)
                        .await
                        .unwrap_or_default();
                    answered = conversation_open(by.as_deref(), now - started);
                    if answered { last_activity = now; }
                }
                if ready && answered && !heard && !greeted && now - started >= GREETING_AFTER {
                    // Nobody spoke first: the assistant opens the call.
                    greeted = true;
                    let open = if gemini {
                        json!({ "clientContent": { "turns": [{ "role": "user", "parts": [{ "text": "(The call is connected. Greet the person now.)" }] }], "turnComplete": true } })
                    } else {
                        json!({ "type": "response.create" })
                    };
                    if tx.send(model_msg(open)).await.is_err() { break; }
                }
                if now - last_activity >= SILENCE_LIMIT && !responding { break; }
            }
        }
    }
    flush(live, socket, "customer", &mut said_in).await;
    flush(live, socket, "assistant", &mut said_out).await;
    let _ = tx.close().await;
    Ok(line_ended)
}

/// Whether the model may hear and speak: a person (or Twilio's "unknown") answered, or no verdict came
/// within `AMD_WAIT`. A machine or fax verdict never opens the conversation.
fn conversation_open(answered_by: Option<&str>, waited: Duration) -> bool {
    match answered_by.filter(|b| !b.is_empty()) {
        Some(b) => matches!(b, "human" | "unknown"),
        None => waited >= AMD_WAIT,
    }
}

/// Shows a browser test call which tool the assistant used.
async fn tool_event(live: &Live, socket: &mut WebSocket, name: &str) {
    if live.browser {
        let _ = socket.send(Message::Text(json!({ "event": "tool", "name": name }).to_string().into())).await;
    }
}

/// Adds a finished utterance to the transcript (and shows it to a browser test call).
async fn flush(live: &mut Live, socket: &mut WebSocket, who: &str, text: &mut String) {
    let t = text.trim().to_string();
    text.clear();
    if t.is_empty() {
        return;
    }
    if live.browser {
        let _ = socket
            .send(Message::Text(json!({ "event": "transcript", "who": who, "text": t }).to_string().into()))
            .await;
    }
    live.transcript.push(Said { who: who.into(), text: t });
}

/// After the call: transcript and summary sealed, an entry on the CRM timeline, the token deleted.
async fn finish(
    st: &AppState,
    ctx: &CompanyCtx,
    s: &AiSettings,
    data: &CallData,
    live: &Live,
    status: &str,
) -> AppResult<()> {
    // Numbered, so a translation keeps one string per line.
    let text: String =
        live.transcript.iter().enumerate().map(|(i, l)| format!("{}. {}: {}\n", i + 1, l.who, l.text)).collect();
    let (mut outcome, mut summary) = (live.outcome.clone(), Summary::default());
    if !text.is_empty() {
        let ui = if data.ui_language.is_empty() { "en" } else { data.ui_language.as_str() };
        let schema = json!({ "type": "object", "additionalProperties": false,
            "required": ["outcome", "summary", "next_step", "translation"],
            "properties": { "outcome": { "type": "string", "enum": OUTCOMES }, "summary": { "type": "string" },
                            "next_step": ai::nullable("What should happen next, if anything"),
                            "translation": { "anyOf": [{ "type": "array", "items": { "type": "string" } }, { "type": "null" }],
                                             "description": "Every transcript line translated, in order; null when all of it is already in the target language" } } });
        let system = format!(
            "Summarise this phone call between an AI assistant of the company and {}. Goal: {}. \
             Two or three plain sentences: what was said and agreed. Facts only from the transcript. \
             Write the summary and next step in {lang}. If any transcript line is not in {lang}, also return \
             `translation`: the {n} numbered lines translated into {lang}, exactly one string per line in the same \
             order, without the number or speaker label; otherwise null.",
            data.customer_name,
            data.goal,
            lang = language_name(ui),
            n = live.transcript.len(),
        );
        let mut answer =
            ai::json_call(st, ctx, s, "call_summary", &system, vec![Part::Text(text.clone())], schema).await;
        if answer.is_err() {
            // A long call can make the translation too long for one answer: the summary matters more.
            let mut short = json!({ "type": "object", "additionalProperties": false, "required": ["outcome", "summary", "next_step"],
                "properties": { "outcome": { "type": "string", "enum": OUTCOMES }, "summary": { "type": "string" },
                                "next_step": ai::nullable("What should happen next, if anything") } });
            let system = format!("{system} Leave out the translation.");
            answer = ai::json_call(
                st,
                ctx,
                s,
                "call_summary",
                &system,
                vec![Part::Text(text.clone())],
                std::mem::take(&mut short),
            )
            .await;
        }
        match answer {
            Ok(v) => {
                summary.summary = v["summary"].as_str().unwrap_or_default().to_string();
                summary.next_step = v["next_step"].as_str().map(str::to_string);
                // A translation that does not line up with the transcript would put words in the wrong mouth.
                summary.translation = v["translation"]
                    .as_array()
                    .filter(|t| t.len() == live.transcript.len())
                    .map(|t| t.iter().map(|x| x.as_str().unwrap_or_default().to_string()).collect());
                if outcome.is_none() {
                    outcome = v["outcome"].as_str().map(str::to_string);
                }
            }
            Err(e) => tracing::warn!("call summary failed: {e:?}"),
        }
    }
    if !live.notes.is_empty() {
        summary.summary = format!("{} {}", summary.summary, live.notes.join(" ")).trim().to_string();
    }
    summary.promised_date = live.promised_date.clone();
    let outcome = outcome.unwrap_or_else(|| if text.is_empty() { "no_conversation".into() } else { "reached".into() });
    // The company key may have been rotated during the call: the token's grant follows it, so reopen.
    let ctx = &CompanyCtx::load(st, ctx.auth.clone(), ctx.id).await.unwrap_or_else(|_| ctx.clone());
    let end = "UPDATE calls SET status = $2, ended_at = now(), duration = EXTRACT(EPOCH FROM now() - started_at)::int, \
               outcome = COALESCE(outcome, $3), voicemail = NULL, token_id = NULL WHERE id = $1";
    let sealed = async {
        let mut tx = ctx.begin(&st.db).await?;
        sqlx::query(end).bind(live.id).bind(status).bind(&outcome).execute(&mut *tx).await?;
        sqlx::query("UPDATE calls SET transcript_enc = $2, summary_enc = $3 WHERE id = $1")
            .bind(live.id)
            .bind(seal_doc(&ctx.dek, "calls-transcript", live.id, &live.transcript))
            .bind(seal_doc(&ctx.dek, "calls-summary", live.id, &summary))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        AppResult::Ok(())
    }
    .await;
    if let Err(e) = sealed {
        // Without the key (AI switched off during the call) the call still ends; nothing said is kept.
        tracing::warn!("call {} transcript not saved: {e:?}", live.id);
        sqlx::query(end).bind(live.id).bind(status).bind(&outcome).execute(&st.db).await?;
    }
    if !live.browser && !text.is_empty() {
        let note = format!("AI call: {}. {}", outcome.replace('_', " "), summary.summary);
        let _ = crm::insert_note(
            st,
            ctx,
            crm::NoteIn { customer_id: Some(live.customer), deal_id: None, kind: Some("call".into()), text: note },
        )
        .await;
    }
    sqlx::query("DELETE FROM api_tokens WHERE id = $1 AND kind = 'call'").bind(live.token).execute(&st.db).await?;
    if !live.browser {
        let event = json!({ "object": "call", "id": live.id, "status": status, "outcome": outcome });
        crate::webhooks::emit(st, ctx.id, "call.ended", event).await;
    }
    // Last: the audit entry marks the end of the wrap-up.
    ctx.audit(&st.db, "call.ended", json!({ "call_id": live.id, "outcome": outcome, "status": status })).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// HTTP API
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct CallIn {
    customer_id: Uuid,
    phone: Option<String>,
    goal: String,
    #[serde(default)]
    language: Option<String>,
    /// The app language of the person placing the call ("en", "ar", "ru", "zh", "hi" or "es").
    #[serde(default)]
    ui_language: Option<String>,
    /// Leave this message when a machine answers (otherwise hang up).
    #[serde(default)]
    voicemail: Option<String>,
    /// Have the provider record the audio (announced to the person).
    #[serde(default)]
    record: bool,
}

async fn customer_phone(st: &AppState, ctx: &CompanyCtx, req: &CallIn) -> AppResult<String> {
    match req.phone.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => Ok(p.to_string()),
        None => customers::load(&st.db, ctx, req.customer_id)
            .await?
            .data
            .phone
            .ok_or_else(|| AppError::field("phone", "required")),
    }
}

/// The customer's issued invoices with something left to pay.
async fn open_invoices(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<Vec<invoices::Stored>> {
    Ok(invoices::load_all(st, ctx)
        .await?
        .into_iter()
        .filter(|i| i.doc.input.customer_id == Some(customer) && i.kind == "invoice" && i.number.is_some())
        .filter(|i| i.doc.totals().due > rust_decimal::Decimal::ZERO)
        .collect())
}

async fn context_for(st: &AppState, ctx: &CompanyCtx, customer: Uuid) -> AppResult<Value> {
    let open = open_invoices(st, ctx, customer).await?.len();
    Ok(json!({ "open_invoices": open, "today": invoices::today().to_string() }))
}

async fn place(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<CallIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    let phone = customer_phone(&st, &ctx, &req).await?;
    let mut context = context_for(&st, &ctx, req.customer_id).await?;
    if let Some(v) = &req.voicemail {
        context["voicemail"] = json!(v);
    }
    if req.record {
        context["record"] = json!(true);
    }
    let call = CallRequest {
        customer_id: req.customer_id,
        phone,
        goal: req.goal,
        context,
        language: req.language.unwrap_or_else(|| "en".into()),
        ui_language: req.ui_language.unwrap_or_else(|| "en".into()),
        campaign_target: None,
    };
    let id = place_call(&st, ctx, call).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))).into_response())
}

#[derive(Deserialize)]
pub struct TestIn {
    customer_id: Uuid,
    goal: String,
    #[serde(default)]
    language: Option<String>,
    /// The app language of the person placing the call ("en", "ar", "ru", "zh", "hi" or "es").
    #[serde(default)]
    ui_language: Option<String>,
}

/// A test call in the browser: the member plays the customer with their microphone. Same bridge,
/// tools and transcript as a phone call, without a phone number or the calling-hour rules.
async fn test_call(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<TestIn>) -> AppResult<Response> {
    ctx.require(Role::Accountant)?;
    if ctx.auth.token.is_some() {
        return Err(AppError::forbidden());
    }
    realtime(&ai::load(&st, &ctx).await?)?;
    if req.goal.trim().is_empty() {
        return Err(AppError::field("goal", "required"));
    }
    st.guard.hit(&format!("calls-test:{}", ctx.auth.user_id), 30, 3600).await?;
    let call = CallRequest {
        customer_id: req.customer_id,
        phone: String::new(),
        goal: req.goal,
        context: context_for(&st, &ctx, req.customer_id).await?,
        language: req.language.unwrap_or_else(|| "en".into()),
        ui_language: req.ui_language.unwrap_or_else(|| "en".into()),
        campaign_target: None,
    };
    let (id, token) = open_call_row(&st, &ctx, "browser", &call, &rules_for(&st, &ctx).await?, None).await?;
    ctx.audit(&st.db, "call.placed", json!({ "call_id": id, "provider": "browser" })).await;
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "stream": format!("/api/calls/stream/{id}"), "token": token })))
        .into_response())
}

#[derive(Deserialize)]
struct ListQ {
    customer_id: Option<Uuid>,
}

async fn list(State(st): State<AppState>, ctx: CompanyCtx, Query(q): Query<ListQ>) -> AppResult<Json<Vec<Value>>> {
    let rows = sqlx::query(
        "SELECT id, customer_id, provider, status, outcome, created_at, started_at, ended_at, duration FROM calls \
         WHERE company_id = $1 AND ($2::uuid IS NULL OR customer_id = $2) ORDER BY created_at DESC LIMIT 200",
    )
    .bind(ctx.id)
    .bind(q.customer_id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(
        rows.iter()
            .map(|r| {
                let at = |k: &str| r.get::<Option<OffsetDateTime>, _>(k).map(rfc3339);
                json!({ "id": r.get::<Uuid, _>("id"), "customer_id": r.get::<Option<Uuid>, _>("customer_id"),
                        "provider": r.get::<String, _>("provider"), "status": r.get::<String, _>("status"),
                        "outcome": r.get::<Option<String>, _>("outcome"), "created_at": at("created_at"),
                        "started_at": at("started_at"), "ended_at": at("ended_at"),
                        "duration": r.get::<Option<i32>, _>("duration") })
            })
            .collect(),
    ))
}

async fn detail(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    ctx.require(Role::Accountant)?;
    let r = sqlx::query(
        "SELECT provider, status, outcome, created_at, ended_at, duration, data, transcript_enc, summary_enc \
         FROM calls WHERE id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(ctx.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(AppError::not_found)?;
    let data: CallData = open_doc(&ctx.dek, "calls", id, &r.get::<Vec<u8>, _>("data"))?;
    let transcript: Vec<Said> = match r.get::<Option<Vec<u8>>, _>("transcript_enc") {
        Some(b) => open_doc(&ctx.dek, "calls-transcript", id, &b)?,
        None => Vec::new(),
    };
    let summary: Summary = match r.get::<Option<Vec<u8>>, _>("summary_enc") {
        Some(b) => open_doc(&ctx.dek, "calls-summary", id, &b)?,
        None => Summary::default(),
    };
    Ok(Json(json!({
        "id": id, "provider": r.get::<String, _>("provider"), "status": r.get::<String, _>("status"),
        "outcome": r.get::<Option<String>, _>("outcome"), "created_at": rfc3339(r.get("created_at")),
        "ended_at": r.get::<Option<OffsetDateTime>, _>("ended_at").map(rfc3339), "duration": r.get::<Option<i32>, _>("duration"),
        "phone": data.phone, "goal": data.goal, "language": data.language, "customer_name": data.customer_name,
        "transcript": transcript, "translation": summary.translation, "ui_language": data.ui_language,
        "summary": summary.summary, "next_step": summary.next_step, "promised_date": summary.promised_date,
    })))
}

async fn hangup(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let (sid, data): (Option<String>, Vec<u8>) =
        sqlx::query_as("SELECT provider_ref, data FROM calls WHERE id = $1 AND company_id = $2 AND ended_at IS NULL")
            .bind(id)
            .bind(ctx.id)
            .fetch_optional(&st.db)
            .await?
            .ok_or_else(AppError::not_found)?;
    if let Some(sid) = sid {
        let data: CallData = open_doc(&ctx.dek, "calls", id, &data)?;
        hang_up(&st, id, data.key.as_deref(), &sid).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct DncIn {
    phone: String,
}

async fn dnc_list(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Vec<Value>>> {
    ctx.require(Role::Accountant)?;
    Ok(Json(
        do_not_call_list(&st.db, &ctx)
            .await?
            .into_iter()
            .map(|(id, d)| json!({ "id": id, "phone": d.phone, "reason": d.reason }))
            .collect(),
    ))
}

async fn dnc_add(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<DncIn>) -> AppResult<StatusCode> {
    ctx.require(Role::Accountant)?;
    let phone = e164(&req.phone).ok_or_else(|| AppError::field("phone", "invalid_phone"))?;
    add_do_not_call(&st, &ctx, &phone, "manual").await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn dnc_remove(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Path((_, id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    ctx.require(Role::Admin)?;
    let done = sqlx::query("DELETE FROM do_not_call WHERE id = $1 AND company_id = $2")
        .bind(id)
        .bind(ctx.id)
        .execute(&st.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    ctx.audit(&st.db, "call.do_not_call_removed", json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// What the app shows before offering calls.
async fn info(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    let ai = ai::load(&st, &ctx).await.ok();
    let engine = ai.as_ref().and_then(|s| realtime(s).ok()).map(|(e, _)| e);
    let realtime_ok = engine.is_some();
    let r = rules_for(&st, &ctx).await?;
    let (start, end) = r.hours;
    Ok(Json(json!({
        "ai": ctx.ai_enabled, "phone": r.twilio.is_some(), "realtime": realtime_ok,
        "languages": engine.map_or(&[][..], languages),
        "hours": { "start": start, "end": end }, "max_minutes": r.max_seconds / 60,
    })))
}

// ---------------------------------------------------------------------------
// Settings → Services → Phone calls (owners and admins, in the app)
// ---------------------------------------------------------------------------

fn settings_admin(ctx: &CompanyCtx) -> AppResult<()> {
    ctx.require(Role::Admin)?;
    if ctx.auth.token.is_some() { Err(AppError::forbidden()) } else { Ok(()) }
}

/// The company's settings and the operator's defaults; never the auth token.
fn settings_json(st: &AppState, s: &PhoneSettings) -> Value {
    let env = &st.cfg.calls;
    let hours = |(start, end): (u8, u8)| json!({ "start": start, "end": end });
    json!({
        "own": s.twilio.is_some(),
        "account_sid": s.twilio.as_ref().map(|t| &t.sid),
        "has_token": s.twilio.is_some(),
        "from_numbers": s.twilio.as_ref().map_or(&[][..], |t| &t.from[..]),
        "hours": s.hours.map(hours),
        "max_minutes": s.max_minutes,
        "instance": { "phone": env.twilio.is_some(), "hours": hours(env.hours), "max_minutes": env.max_seconds / 60 },
        "allowed": st.cfg.url_allowed(&env.api),
    })
}

async fn get_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    settings_admin(&ctx)?;
    Ok(Json(settings_json(&st, &load_settings(&st, &ctx).await?)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HoursIn {
    start: u8,
    end: u8,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PhoneIn {
    /// Empty: no own account, calls use the operator's.
    account_sid: String,
    /// Write-only. Empty keeps the stored one for the same account.
    auth_token: Option<String>,
    from_numbers: Vec<String>,
    /// `None`: the operator's default.
    hours: Option<HoursIn>,
    max_minutes: Option<u64>,
}

async fn put_settings(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<PhoneIn>,
) -> AppResult<Json<Value>> {
    settings_admin(&ctx)?;
    let current = load_settings(&st, &ctx).await?;
    let sid = req.account_sid.trim().to_string();
    let token = req.auth_token.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    // Kept only for the same account: never send a token to an account it was not entered for.
    let token = token.or_else(|| current.twilio.as_ref().filter(|t| t.sid == sid).map(|t| t.token.clone()));
    let mut e = Errors::default();
    let mut numbers = Vec::new();
    if !sid.is_empty() {
        if !(sid.len() == 34 && sid.starts_with("AC") && sid[2..].bytes().all(|b| b.is_ascii_hexdigit())) {
            e.add("account_sid", "invalid");
        }
        match &token {
            None => e.add("auth_token", "required"),
            Some(t) if t.len() > 128 || !t.bytes().all(|b| b.is_ascii_alphanumeric()) => e.add("auth_token", "invalid"),
            Some(_) => {}
        }
        let given: Vec<&str> = req.from_numbers.iter().map(|n| n.trim()).filter(|n| !n.is_empty()).collect();
        for n in &given {
            match e164(n) {
                Some(n) if !numbers.contains(&n) => numbers.push(n),
                Some(_) => {}
                None => e.add("from_numbers", "invalid_phone"),
            }
        }
        if given.is_empty() {
            e.add("from_numbers", "required");
        } else if numbers.len() > 20 {
            e.add("from_numbers", "too_many");
        }
    }
    if req.hours.as_ref().is_some_and(|h| h.start >= h.end || h.end > 24) {
        e.add("hours", "invalid");
    }
    if req.max_minutes.is_some_and(|m| !(1..=60).contains(&m)) {
        e.add("max_minutes", "invalid");
    }
    e.finish()?;
    let twilio = (!sid.is_empty()).then(|| Twilio { sid, token: token.unwrap_or_default(), from: numbers });
    if twilio.is_some() {
        st.cfg.residency_check(
            url::Url::parse(&st.cfg.calls.api).ok().as_ref().and_then(|u| u.host_str()).unwrap_or_default(),
        )?;
    }
    let s = PhoneSettings { twilio, hours: req.hours.map(|h| (h.start, h.end)), max_minutes: req.max_minutes };
    let mut tx = ctx.begin(&st.db).await?;
    sqlx::query("UPDATE companies SET calls_enc = $2 WHERE id = $1")
        .bind(ctx.id)
        .bind(seal_doc(&ctx.dek, SETTINGS_AAD, ctx.id, &s))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let details = json!({ "own_account": s.twilio.is_some(), "numbers": s.twilio.as_ref().map_or(0, |t| t.from.len()),
                          "hours": s.hours.is_some(), "max_minutes": s.max_minutes.is_some() });
    ctx.audit(&st.db, "call.settings_updated", details).await;
    Ok(Json(settings_json(&st, &s)))
}

async fn remove_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<StatusCode> {
    settings_admin(&ctx)?;
    sqlx::query("UPDATE companies SET calls_enc = NULL WHERE id = $1").bind(ctx.id).execute(&st.db).await?;
    ctx.audit(&st.db, "call.settings_removed", json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Fetches the company's own Twilio account: the SID and auth token are accepted, and its status.
async fn test_settings(State(st): State<AppState>, ctx: CompanyCtx) -> AppResult<Json<Value>> {
    settings_admin(&ctx)?;
    st.guard.hit(&format!("calls-settings-test:{}", ctx.id), 10, 600).await?;
    let tw = load_settings(&st, &ctx)
        .await?
        .twilio
        .ok_or_else(|| AppError::conflict("calls_not_configured", "Save the company's Twilio account first"))?;
    let url = format!("{}/2010-04-01/Accounts/{}.json", st.cfg.calls.api.trim_end_matches('/'), tw.sid);
    let res = st
        .outbound(reqwest::Method::GET, &url)?
        .basic_auth(&tw.sid, Some(&tw.token))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| {
            AppError::new(StatusCode::BAD_GATEWAY, "telephony_unavailable", format!("Twilio: {}", e.without_url()))
        })?;
    if !res.status().is_success() {
        let msg = if res.status() == StatusCode::UNAUTHORIZED {
            "the SID or auth token was refused"
        } else {
            "request refused"
        };
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "telephony_failed", format!("Twilio: {msg}")));
    }
    let v: Value = res.json().await.ok().filter(Value::is_object).ok_or_else(|| {
        AppError::new(StatusCode::BAD_GATEWAY, "telephony_unavailable", "Twilio: an unreadable answer")
    })?;
    Ok(Json(json!({ "ok": true, "status": v["status"].as_str() })))
}

pub fn routes() -> Router<AppState> {
    let p = "/api/companies/{cid}";
    Router::new()
        .route(&format!("{p}/calls"), get(list).post(place))
        .route(&format!("{p}/calls/info"), get(info))
        .route(&format!("{p}/calls/settings"), get(get_settings).put(put_settings).delete(remove_settings))
        .route(&format!("{p}/calls/settings/test"), post(test_settings))
        .route(&format!("{p}/calls/test"), post(test_call))
        .route(&format!("{p}/calls/{{id}}"), get(detail))
        .route(&format!("{p}/calls/{{id}}/hangup"), post(hangup))
        .route(&format!("{p}/do-not-call"), get(dnc_list).post(dnc_add))
        .route(&format!("{p}/do-not-call/{{id}}"), axum::routing::delete(dnc_remove))
}

/// The provider's media stream (authenticated by the call token) and its signed callbacks.
pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/calls/stream/{id}", get(stream))
        .route("/api/calls/status/{id}", post(status_hook))
        .route("/api/calls/amd/{id}", post(amd_hook))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_twilios_own_4xx_surely_means_not_called() {
        let own = json!({ "code": 21215, "message": "Account not authorized" });
        for (status, answer, no_call) in [
            (400, &own, true),
            (401, &own, true),
            (429, &own, true),
            (408, &own, false),
            (500, &own, false),
            (504, &own, false),
            (403, &Value::Null, false), // a proxy's page
            (200, &own, false),
        ] {
            assert_eq!(refused(StatusCode::from_u16(status).unwrap(), answer), no_call, "{status} {answer}");
        }
    }

    #[test]
    fn machines_never_open_the_conversation() {
        let late = AMD_WAIT + Duration::from_secs(5);
        assert!(conversation_open(Some("human"), Duration::ZERO));
        assert!(conversation_open(Some("unknown"), Duration::ZERO));
        assert!(!conversation_open(None, Duration::from_secs(5)));
        assert!(conversation_open(None, late) && conversation_open(Some(""), late));
        for v in ["machine_start", "machine_end_beep", "machine_end_other", "fax"] {
            assert!(!conversation_open(Some(v), late), "{v}");
        }
    }

    #[test]
    fn callback_keys_travel_as_basic_credentials() {
        let k = crypto::hex(&[0xab; 32]);
        let url = callback_url("https://books.example.ae/", "/api/calls/status/1", &k);
        assert_eq!(url, format!("https://calls:{k}@books.example.ae/api/calls/status/1"));
        // Twilio signs the URL without the credentials, and without the port over https.
        assert_eq!(
            signed_url("https://books.example.ae", "/api/calls/status/1"),
            "https://books.example.ae/api/calls/status/1"
        );
        assert_eq!(signed_url("https://books.example.ae:8443", "/x?k=1"), "https://books.example.ae/x?k=1");
        assert_eq!(signed_url("http://localhost:8080", "/x"), "http://localhost:8080/x");
        let header = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(axum::http::header::AUTHORIZATION, v.parse().unwrap());
            h
        };
        let basic = |pair: &str| format!("Basic {}", B64.encode(pair));
        assert_eq!(basic_key(&header(&basic(&format!("calls:{k}")))).as_deref(), Some(k.as_str()));
        assert_eq!(basic_key(&header(&basic(&format!("other:{k}")))), None, "the callback user only");
        assert_eq!(basic_key(&header(&format!("Bearer {k}"))), None);
        assert_eq!(basic_key(&HeaderMap::new()), None);
        // Hex now; base64url in the URLs of calls placed before.
        assert_eq!(parse_key(&k), Some([0xab; 32]));
        assert_eq!(parse_key(&crypto::b64u(&[0xab; 32])), Some([0xab; 32]));
        assert_eq!(parse_key("nonsense"), None);
    }

    #[test]
    fn the_caller_id_shares_the_longest_prefix() {
        let from = ["+14155550100".to_string(), "+97143000000".into(), "+97145000000".into()];
        assert_eq!(caller_id(&from, "+971501234567"), "+97143000000", "a UAE number, the first of equals");
        assert_eq!(caller_id(&from, "+971451234567"), "+97145000000");
        assert_eq!(caller_id(&from, "+447700900000"), "+14155550100", "no match: the first");
        assert_eq!(caller_id(&[], "+971501234567"), "");
    }

    #[test]
    fn phone_numbers_normalise_to_e164() {
        assert_eq!(e164("+971 50 123 4567").as_deref(), Some("+971501234567"));
        assert_eq!(e164("00971-50-123-4567").as_deref(), Some("+971501234567"));
        assert_eq!(e164("050 123 4567"), None, "a national number needs the country code");
        assert_eq!(e164("+0123456789"), None);
        assert_eq!(e164("+97150"), None);
    }

    #[test]
    fn twilio_signature_matches_the_documented_example() {
        // Twilio's documented example (Security → Validating requests).
        let params: BTreeMap<String, String> = [
            ("CallSid", "CA1234567890ABCDE"),
            ("Caller", "+12349013030"),
            ("Digits", "1234"),
            ("From", "+12349013030"),
            ("To", "+18005551212"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let sig = twilio_signature("12345", "https://mycompany.com/myapp.php?foo=1&bar=2", &params);
        assert_eq!(sig, "0/KCTR6DLpKmkAf8muzZqo1nDgQ=");
    }
}
