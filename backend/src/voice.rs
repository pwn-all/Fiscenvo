//! Voice for the assistant. Speech-to-text and spoken replies go through OpenAI, xAI or Google with
//! the company's AI key (or a separate voice key); audio is relayed and never stored. Without a cloud
//! provider the browser does both (Web Speech API, speechSynthesis) and nothing reaches this server.
//!
//! Verified 10 Dec 2026: OpenAI `POST /v1/audio/transcriptions` (multipart; `gpt-transcribe` detects
//! the language itself), xAI `POST /v1/stt` (multipart, `file` last) and `POST /v1/tts` (JSON),
//! Gemini `generateContent` with inline audio and a transcription prompt, and Gemini TTS
//! (`responseModalities: ["AUDIO"]`, unary replies are 24 kHz 16-bit mono WAV).
//! OpenAI's `/v1/audio/speech` is not used: all its models shut down on 6 Jan 2027.
use std::time::Duration;

use axum::extract::State;
use axum::http::header;
use axum::{Json, Router, routing::post};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::ai::{self, ai_error};
use crate::company::CompanyCtx;
use crate::error::{AppError, AppResult};
use crate::validate::Input;

/// Decoded audio limit; two minutes of Opus or AAC is well under 2 MB. The request body limit
/// (8 MiB, base64) is the hard ceiling.
pub const MAX_AUDIO: usize = 5 * 1024 * 1024;
pub const MAX_SPEECH_CHARS: usize = 2000;
/// Gemini TTS model for spoken replies (the cheaper of the two 3.8 TTS models; Arabic supported).
pub const GOOGLE_TTS_MODEL: &str = "gemini-3.8-flash-lite-tts";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/companies/{cid}/voice/transcribe", post(transcribe))
        .route("/api/companies/{cid}/voice/speak", post(speak))
}

/// Container from magic bytes: (MIME, file extension). Browsers record WebM/Opus (Chrome, Firefox)
/// or MP4/AAC (Safari).
pub fn sniff_audio(b: &[u8]) -> Option<(&'static str, &'static str)> {
    if b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some(("audio/webm", "webm"))
    } else if b.starts_with(b"OggS") {
        Some(("audio/ogg", "ogg"))
    } else if b.len() > 12 && &b[4..8] == b"ftyp" {
        Some(("audio/mp4", "m4a"))
    } else if b.starts_with(b"ID3") || (b.len() > 1 && b[0] == 0xFF && b[1] & 0xE0 == 0xE0) {
        Some(("audio/mpeg", "mp3"))
    } else if b.len() > 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WAVE" {
        Some(("audio/wav", "wav"))
    } else {
        None
    }
}

pub(crate) fn parse_audio(data_url: &str) -> AppResult<(Vec<u8>, &'static str, &'static str)> {
    let bytes = data_url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| AppError::field("audio", "invalid"))?;
    if bytes.len() > MAX_AUDIO {
        return Err(AppError::field("audio", "too_large"));
    }
    let (mime, ext) = sniff_audio(&bytes).ok_or_else(|| AppError::field("audio", "unsupported"))?;
    Ok((bytes, mime, ext))
}

/// `multipart/form-data` by hand (this reqwest build has no multipart feature). The file goes last,
/// as xAI requires; `file` is `(part name, file name, bytes)`.
pub(crate) fn multipart(fields: &[(&str, String)], file: (&str, &str, &[u8]), mime: &str) -> (String, Vec<u8>) {
    let (part, filename, file) = file;
    let boundary = format!("einv-{}", crate::crypto::hex(&crate::crypto::random_bytes::<12>()));
    let mut body = Vec::with_capacity(file.len() + 512);
    for (name, value) in fields {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{part}\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

fn not_configured() -> AppError {
    AppError::conflict("voice_not_configured", "Set up voice in Settings → AI assistant")
}

/// "en" or "ar" only: the app's two languages.
fn language(l: &Option<String>) -> Option<&'static str> {
    match l.as_deref() {
        Some("ar") => Some("ar"),
        Some("en") => Some("en"),
        _ => None,
    }
}

#[derive(Deserialize)]
struct TranscribeIn {
    audio: String,
    language: Option<String>,
}

async fn transcribe(
    State(st): State<AppState>,
    ctx: CompanyCtx,
    Input(req): Input<TranscribeIn>,
) -> AppResult<Json<Value>> {
    let (audio, _, _) = parse_audio(&req.audio)?;
    let (text, provider, model) = transcribe_audio(&st, &ctx, &audio, &req.language).await?;
    Ok(Json(json!({ "text": text, "provider": provider, "model": model })))
}

/// Speech to text with the company's provider: the voice endpoint and messenger voice notes. Returns
/// the text, the provider and the model.
pub(crate) async fn transcribe_audio(
    st: &AppState,
    ctx: &CompanyCtx,
    audio: &[u8],
    lang: &Option<String>,
) -> AppResult<(String, String, String)> {
    let s = ai::load(st, ctx).await?;
    let (provider, key) = s.speech_provider().ok_or_else(not_configured)?;
    st.guard.hit(&format!("voice:{}", ctx.auth.user_id), 120, 3600).await?;
    if audio.len() > MAX_AUDIO {
        return Err(AppError::field("audio", "too_large"));
    }
    let (mime, ext) = sniff_audio(audio).ok_or_else(|| AppError::field("audio", "unsupported"))?;
    let model = s.voice().model.unwrap_or_else(|| ai::default_stt_model(&provider).into());
    let text = if provider == "google" {
        google_transcribe(st, &key, &model, audio, mime, language(lang)).await?
    } else {
        cloud_transcribe(st, &provider, &key, &model, audio, mime, ext, lang).await?
    };
    ctx.audit(
        &st.db,
        "ai.voice",
        json!({ "kind": "transcribe", "provider": provider, "model": model, "bytes": audio.len() }),
    )
    .await;
    Ok((text, provider, model))
}

/// Gemini transcribes inline audio when asked to. Safari's MP4/AAC is listed by Google as `audio/m4a`.
async fn google_transcribe(
    st: &AppState,
    key: &str,
    model: &str,
    audio: &[u8],
    mime: &str,
    lang: Option<&str>,
) -> AppResult<String> {
    let mime = if mime == "audio/mp4" { "audio/m4a" } else { mime };
    let hint = match lang {
        Some("ar") => " The speaker most likely speaks Arabic, possibly mixed with English.",
        Some(_) => " The speaker most likely speaks English, possibly mixed with Arabic.",
        None => "",
    };
    let prompt = format!(
        "Generate a verbatim transcript of the speech in this recording, in the language spoken.{hint} \
         Reply with the transcript text only, without timestamps, labels or comments. Reply with nothing if there is no speech."
    );
    let body = json!({
        "contents": [{ "role": "user", "parts": [
            { "inlineData": { "mimeType": mime, "data": base64::engine::general_purpose::STANDARD.encode(audio) } },
            { "text": prompt },
        ] }],
    });
    let v = ai::google_post(st, None, key, model, &body).await?;
    // The dedicated transcription models answer in `audioTranscription`; general models in text.
    let parts = v["candidates"][0]["content"]["parts"].as_array().cloned().unwrap_or_default();
    let text: String = parts
        .iter()
        .filter(|p| p["thought"] != true)
        .filter_map(|p| p["text"].as_str().or_else(|| p["audioTranscription"]["text"].as_str()))
        .collect();
    Ok(text.trim().to_string())
}

#[allow(clippy::too_many_arguments)]
async fn cloud_transcribe(
    st: &AppState,
    provider: &str,
    key: &str,
    model: &str,
    audio: &[u8],
    mime: &str,
    ext: &str,
    lang: &Option<String>,
) -> AppResult<String> {
    let mut fields = vec![("model", model.to_string())];
    // gpt-transcribe detects the language itself and takes `languages`, never `language`.
    if let Some(l) = language(lang).filter(|_| model != "gpt-transcribe") {
        fields.push(("language", l.into()));
    }
    let url = if provider == "openai" {
        format!("{}/v1/audio/transcriptions", st.cfg.ai_openai_url)
    } else {
        format!("{}/v1/stt", st.cfg.ai_xai_url)
    };
    let (content_type, body) = multipart(&fields, ("file", &format!("speech.{ext}"), audio), mime);
    let res = st
        .outbound(reqwest::Method::POST, &url)?
        .bearer_auth(key)
        .header(header::CONTENT_TYPE, content_type)
        .body(body)
        .timeout(Duration::from_secs(90))
        .send()
        .await
        .map_err(|e| ai_error(format!("{provider} unreachable: {e}")))?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| ai_error(format!("{provider} sent invalid JSON: {e}")))?;
    if !status.is_success() {
        return Err(ai_error(format!(
            "{provider} error {status}: {}",
            v["error"]["message"].as_str().unwrap_or("unknown")
        )));
    }
    Ok(v["text"].as_str().map(str::trim).unwrap_or_default().to_string())
}

#[derive(Deserialize)]
struct SpeakIn {
    text: String,
    language: Option<String>,
}

/// A reply voiced by xAI or Gemini, returned as a data URL (played from a blob on the client).
async fn speak(State(st): State<AppState>, ctx: CompanyCtx, Input(req): Input<SpeakIn>) -> AppResult<Json<Value>> {
    let s = ai::load(&st, &ctx).await?;
    let (provider, key) = s.tts().ok_or_else(not_configured)?;
    if req.text.chars().count() > MAX_SPEECH_CHARS {
        return Err(AppError::field("text", "too_long"));
    }
    st.guard.hit(&format!("voice:{}", ctx.auth.user_id), 120, 3600).await?;
    let voice = s.voice().voice.unwrap_or_else(|| ai::default_voice(&provider).into());
    let b64 = base64::engine::general_purpose::STANDARD;
    let (mime, audio) = if provider == "google" {
        ("audio/wav", google_speech(&st, &key, &voice, &req.text).await?)
    } else {
        ("audio/mpeg", xai_speech(&st, &key, &voice, &req.text, &req.language).await?)
    };
    ctx.audit(
        &st.db,
        "ai.voice",
        json!({ "kind": "speak", "provider": provider, "voice": voice, "chars": req.text.chars().count() }),
    )
    .await;
    Ok(Json(json!({ "audio": format!("data:{mime};base64,{}", b64.encode(audio)) })))
}

/// Gemini TTS: the language is detected from the text. Unary replies are WAV; raw 16-bit PCM (the
/// streaming format) is wrapped in a WAV header so the browser can play it either way.
// shortcut: WAV is ~48 kB per second (about 6 MB for the longest reply); ask for a compressed format if Google adds one.
async fn google_speech(st: &AppState, key: &str, voice: &str, text: &str) -> AppResult<Vec<u8>> {
    let body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": text }] }],
        "generationConfig": { "responseModalities": ["AUDIO"], "speechConfig": { "voiceConfig": { "voice": voice } } },
    });
    let v = ai::google_post(st, None, key, GOOGLE_TTS_MODEL, &body).await?;
    let part = v["candidates"][0]["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["inlineData"]["data"].is_string())
        .ok_or_else(|| ai_error("Google sent no audio"))?;
    let data = base64::engine::general_purpose::STANDARD
        .decode(part["inlineData"]["data"].as_str().unwrap_or_default())
        .map_err(|_| ai_error("Google sent invalid audio"))?;
    Ok(if data.starts_with(b"RIFF") { data } else { wav(&data, 24_000) })
}

/// A 16-bit mono PCM WAV file around raw samples.
pub fn wav(pcm: &[u8], rate: u32) -> Vec<u8> {
    let len = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(pcm.len() + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes()); // bytes per second
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

async fn xai_speech(
    st: &AppState,
    key: &str,
    voice: &str,
    text: &str,
    language_in: &Option<String>,
) -> AppResult<Vec<u8>> {
    let lang = match language(language_in) {
        Some("ar") => "ar-AE",
        Some(l) => l,
        None => "auto",
    };
    let body = json!({ "text": text, "voice_id": voice, "language": lang,
                       "output_format": { "codec": "mp3", "bit_rate": 64000 } });
    let res = st
        .outbound(reqwest::Method::POST, &format!("{}/v1/tts", st.cfg.ai_xai_url))?
        .bearer_auth(key)
        .json(&body)
        .timeout(Duration::from_secs(90))
        .send()
        .await
        .map_err(|e| ai_error(format!("xai unreachable: {e}")))?;
    let status = res.status();
    let json_reply =
        res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.contains("json"));
    let bytes = res.bytes().await.map_err(|e| ai_error(format!("xai: {e}")))?;
    let b64 = base64::engine::general_purpose::STANDARD;
    if !status.is_success() {
        let v: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        return Err(ai_error(format!("xai error {status}: {}", v["error"]["message"].as_str().unwrap_or("unknown"))));
    }
    // The reference shows both raw audio and `{ "audio": base64 }`; accept either.
    Ok(if json_reply {
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| ai_error(format!("xai sent invalid JSON: {e}")))?;
        b64.decode(v["audio"].as_str().unwrap_or_default()).map_err(|_| ai_error("xai sent no audio"))?
    } else {
        bytes.to_vec()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_is_recognised_by_magic_bytes() {
        assert_eq!(sniff_audio(&[0x1A, 0x45, 0xDF, 0xA3, 1]).unwrap().1, "webm");
        assert_eq!(sniff_audio(b"OggS\0\x02").unwrap().1, "ogg");
        assert_eq!(sniff_audio(b"\0\0\0\x20ftypM4A \0\0").unwrap().1, "m4a");
        assert_eq!(sniff_audio(b"ID3\x04\0").unwrap().1, "mp3");
        assert_eq!(sniff_audio(b"RIFF\0\0\0\0WAVEfmt ").unwrap().1, "wav");
        assert!(sniff_audio(b"\x89PNG\r\n\x1a\n").is_none());
        assert!(sniff_audio(b"").is_none());
    }

    #[test]
    fn raw_pcm_becomes_a_playable_wav() {
        let w = wav(&[1, 0, 2, 0], 24_000);
        assert_eq!(w.len(), 48);
        assert!(w.starts_with(b"RIFF") && &w[8..16] == b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 24_000);
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 4);
        assert_eq!(sniff_audio(&w).unwrap().1, "wav");
    }

    #[test]
    fn multipart_puts_the_file_last() {
        let (ct, body) = multipart(&[("model", "m".into())], ("file", "speech.webm", b"AUDIO"), "audio/webm");
        let boundary = ct.strip_prefix("multipart/form-data; boundary=").unwrap();
        let text = String::from_utf8(body).unwrap();
        assert!(
            text.starts_with(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nm\r\n"))
        );
        assert!(text.ends_with(&format!(
            "filename=\"speech.webm\"\r\nContent-Type: audio/webm\r\n\r\nAUDIO\r\n--{boundary}--\r\n"
        )));
    }
}
