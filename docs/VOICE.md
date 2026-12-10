# Voice for the assistant

Members can talk to the in-app assistant and hear its answers. Three ways to use it:

- **Tap the microphone** to start, tap again to stop. **Or hold it** and release when done. The
  transcript goes into the message box and is sent automatically (a per-device setting).
- **Hands-free**: the headset button starts a conversation loop. The assistant listens, a pause ends
  your turn, it answers out loud and listens again. A big **Stop** button, or Esc, ends it; so does
  15 seconds of silence.
- **Read replies aloud**: the speaker button reads every answer.

Esc first stops listening or speaking; a second Esc closes the chat. Recording stops after two
minutes. Animations follow the voice level and are switched off with *reduce motion*.

## Engines

Settings → AI assistant → Voice (admins). Speech recognition:

| Choice | What happens |
| ------ | ------------ |
| Automatic (default) | OpenAI, xAI or Google when that is the AI provider, otherwise the browser |
| OpenAI | `POST /v1/audio/transcriptions`, default model `gpt-transcribe` |
| xAI (Grok) | `POST /v1/stt`, default model `grok-voice-transcribe-2.0` |
| Google (Gemini) | `generateContent` with the audio inline and a transcription prompt, default model `gemini-3.5-flash-lite` |
| Browser | Web Speech API (Chrome, Edge, Safari). Not sent to our server |
| Off | No microphone in the chat |

Claude has no speech-to-text API: with Claude as the AI provider, choose OpenAI, xAI or Google and enter a
separate **voice API key** (used only for speech), or use the browser.

Spoken replies: **this device** (`speechSynthesis`, free, offline voices; each person can pick a
voice), **xAI** (`POST /v1/tts`, voice `eve` by default, needs an xAI key) or **Gemini**
(`gemini-3.8-flash-lite-tts`, voice `Kore` by default, needs a Google AI key; the language follows the
text, Arabic included). Gemini returns WAV (24 kHz mono), about 48 kB per second of speech.

Personal choices (auto-send, read aloud, device voice, allowing the browser's recogniser) are stored
on the device, not on the server.

## Privacy and security

- Audio is relayed to the provider and **never stored**; the server keeps no transcript either (the
  text only becomes a chat message when it is sent). Every call is audited as `ai.voice` with the
  provider, model and size — not the audio or the words.
- Cloud speech works only while AI is switched on for the company (`403 ai_disabled` otherwise, see
  [INTEGRATIONS.md](INTEGRATIONS.md#ai-is-switched-on-per-company)) and needs the same explicit AI
  consent as the assistant. A voice key belongs to one
  provider: switching provider drops it, and keys are never returned by the API.
- Uploads are limited to 5 MB and must be real audio (WebM, Ogg, MP4/M4A, MP3 or WAV, checked by
  magic bytes). Rate limit: 120 voice requests per user per hour.
- `Permissions-Policy: microphone=(self)` allows the microphone for this origin only (no iframes).
  The CSP gains `media-src 'self' blob:` for playing cloud audio; nothing else changed.
- **Browser engine**: in Chrome and Edge the browser sends the audio to Google or Microsoft. The
  settings say so, and each person can switch the browser engine off on their device.

## API

`POST /api/companies/:cid/voice/transcribe` `{ audio: "data:audio/webm;base64,…", language?: "en" | "ar" }`
→ `{ text, provider, model }`. Errors: `409 voice_not_configured`, `422` on `audio`
(`invalid`, `too_large`, `unsupported`), `424 ai_error`, `429 rate_limited`.

`POST /api/companies/:cid/voice/speak` `{ text (≤ 2,000 characters), language?: "en" | "ar" }`
→ `{ audio: "data:audio/mpeg;base64,…" }` (xAI voice) or `data:audio/wav;base64,…` (Gemini voice).

`GET/PUT /api/companies/:cid/ai` carry `voice`:
`{ input: "auto"|"openai"|"xai"|"google"|"browser"|"off", output: "browser"|"xai"|"google", model?, voice?, api_key? }`.
GET adds `has_api_key`, and the effective `engine` (`openai`, `xai`, `google`, `browser`, `off`) and
`speaker` (`browser`, `xai`, `google`). A voice id belongs to one speaker provider: switching the
speaker drops it. A PUT without `voice` keeps the stored voice settings.

## Provider facts (verified 10 December 2026)

- OpenAI speech-to-text: models `gpt-transcribe` (recommended), `whisper-1`, `gpt-4o-transcribe`,
  `gpt-4o-mini-transcribe`; all but `gpt-transcribe` shut down on 26 February 2027. `gpt-transcribe`
  detects the language and takes `languages`, not `language`, so we send no language hint to it.
  https://developers.openai.com/api/docs/guides/speech-to-text ·
  https://developers.openai.com/api/docs/deprecations
- OpenAI text-to-speech (`/v1/audio/speech`: `tts-1`, `tts-1-hd`, `gpt-4o-mini-tts`) shuts down on
  6 January 2027 with only a Realtime API replacement, so it is not used.
- xAI: `POST https://api.x.ai/v1/stt` (multipart, `file` last, `grok-voice-transcribe-2.0`) and
  `POST https://api.x.ai/v1/tts` (`text`, `voice_id`, `language` such as `ar-AE`,
  `output_format.codec`). https://docs.x.ai/developers/model-capabilities/audio/speech-to-text ·
  https://docs.x.ai/developers/rest-api-reference/inference/voice
- Google: inline audio (WAV, MP3, AAC, OGG, FLAC, M4A, Opus, WebM…, up to 20 MB per request) is
  transcribed by any Gemini model when asked to; Safari's MP4/AAC is sent as `audio/m4a`. Gemini TTS
  (`responseModalities: ["AUDIO"]`, `speechConfig.voiceConfig.voice`) answers with 24 kHz 16-bit mono
  WAV in unary calls; raw PCM is wrapped in a WAV header. `gemini-3.5-transcribe` (dedicated, $2/M audio
  tokens) can be set as the model; its REST examples only show uploaded files, so inline use is untested.
  https://aistudio.google.com/docs/audio · https://aistudio.google.com/docs/transcribe ·
  https://aistudio.google.com/docs/speech-generation

## Browser support

Recording uses `MediaRecorder` (Chrome, Edge, Firefox, Safari 14.1+); Safari records MP4/AAC, the
others WebM/Opus. The browser recogniser exists in Chrome, Edge and Safari (not Firefox). The
microphone needs HTTPS (or `localhost`).
