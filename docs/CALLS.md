# AI phone calls

The assistant can phone a customer to pursue a goal you set, for example "remind them of the overdue
invoice and agree a payment date". It talks through the realtime voice model of the company's AI
provider, looks facts up in your books with tools, and leaves a sealed transcript, a summary, the
outcome and an entry on the customer's CRM timeline.

A **test call in the browser** uses the same assistant, tools and transcript with your microphone playing
the customer, so you can try a goal before anyone's phone rings.

> [!IMPORTANT]
> Automated calls are regulated. In the UAE, marketing calls follow the TDRA telemarketing rules
> (see [Compliance](#compliance-uae)). The app enforces calling hours, a do-not-call list and attempt
> limits, and the assistant always says that it is an AI, but **the company placing the calls remains
> responsible** for its approvals, numbers and the national Do Not Call Registry.

## How a call runs

1. A member (owner, admin or accountant) with a view of sales opens a customer → **Calls**, writes the goal and
   presses **Call now**. Calls read the customer's invoices, so every `calls` route needs a view of sales
   (`403 area_restricted`, [SECURITY-MODEL.md](SECURITY-MODEL.md#access-per-area)); the do-not-call list does not. A deal has a **Call the customer** link that opens the same form with the deal as goal.
2. The server checks the rules (number in E.164, calling hours, the customer's contact restrictions,
   do-not-call list, attempts), creates a **call token** (below) and asks Twilio to dial the number. The
   rules are checked and the call recorded under a lock per number, so two requests at once (a campaign
   call and a manual one, say) cannot both pass the attempt limit. The TwiML is sent inline with the request:
   `<Connect><Stream url="wss://PUBLIC_URL/api/calls/stream/{call}"><Parameter name="t" value="{token}"/>`.
3. When the call is answered, Twilio opens a Media Streams WebSocket to that URL (8 kHz µ-law audio in
   20 ms frames). Whichever server instance receives it opens the company with the token and connects
   to the realtime model. Until answering machine detection reports a person (or `unknown`), nothing
   reaches the model and it does not speak; without any report within 32 seconds the call goes on.
4. The assistant introduces itself as an AI calling on behalf of the company, says why it calls and that
   the call is transcribed (and recorded, when chosen), and pursues the goal. If nobody has spoken when
   a person is detected (at least 2.5 seconds into the call), it greets.
5. The call ends when either side hangs up, after the time limit (the company's longest call, else
   `CALL_MAX_MINUTES`; also sent to Twilio as `TimeLimit`), or after 40 seconds of silence.
6. Afterwards: the transcript and an AI summary are sealed with the company key, the outcome is stored,
   a "call" note is added to the CRM timeline, the call token is deleted, the audit log records
   `call.ended` (no content) and the `call.ended` webhook fires. A call that ends before anyone answers
   (busy, no answer, failed, cancelled) records `call.ended` and fires the webhook too, once.

**Live status:** ringing, in progress and the end are shown on the customer page; Twilio's status
callbacks (signed, see below) keep the record up to date. *Hang up* ends a call at any time; if
Twilio refuses or does not answer, the app says so (`502 telephony_failed` / `telephony_unavailable`)
and the call goes on, so try again.

**Answering machines:** Twilio's asynchronous answering machine detection runs on every call, and the
assistant stays silent until it reports a person. A machine or fax verdict never opens the conversation;
only when no verdict arrives within 32 seconds does the call go on as answered. When a machine answers,
the call hangs up, or, if you wrote a voicemail message, Twilio waits for the beep and reads it
(`<Say>`), then hangs up. The outcome is `voicemail`. The message is sealed with the call's own key, which
Twilio sends back as the callback's Basic credentials (the callback arrives with no company key, see
[per company](#operator-account-or-per-company)), and the text is deleted when the call ends.

**Languages:** the form offers every language the company's realtime model documents (OpenAI about
57, Gemini 3.8 Live about 80, Grok Voice 16; `GET …/calls/info` lists them). The assistant starts in the
chosen one and switches at once, for the rest of the call, when the person asks for another language or
speaks it. The summary and next step are written in the app language of whoever placed the call; when the
call was held in another language, the transcript keeps the original lines and a line-by-line translation
(shown by default, the original one click away). Campaign calls start in the campaign's language.

**Barge-in:** when the person speaks over the assistant, the queued audio is cleared on the phone line
(Media Streams `clear`) and the model's response is cancelled (OpenAI and xAI `response.cancel`; Gemini
Live interrupts itself and the server clears the line).

## Setup

Calls need two things: a realtime-capable AI provider for the company, and a Twilio account: the
company's own, set in the panel, or the server's.

**AI provider.** Settings → AI assistant must be **OpenAI**, **Google** or **xAI**. Other providers have
no realtime voice model and are refused (`409 realtime_unsupported`).

| Provider | Model | Audio |
| --- | --- | --- |
| OpenAI | `gpt-realtime-2.1-mini` (Realtime API, WebSocket) | `audio/pcmu` both ways: the phone's µ-law passes through unchanged |
| Google | `models/gemini-3.8-live` (Live API, WebSocket) | µ-law 8 kHz → PCM16 16 kHz in; PCM16 24 kHz → µ-law 8 kHz out, converted on the server |
| xAI | `grok-voice-3.0` (Grok Voice, OpenAI Realtime event schema at `wss://api.x.ai/v1/realtime`) | `audio/pcmu` both ways, unchanged; voice `eve` |

Transcription of the caller uses the provider's own (OpenAI `gpt-4o-mini-transcribe`, Gemini input
transcription, xAI `grok-transcribe`). The summary afterwards uses the company's normal text model.

**Twilio Programmable Voice, in the panel.** An owner or admin opens **Settings → Services → Phone
calls** and, step by step:

1. *Account*: the company's own Twilio account (account SID `AC…`, auth token, and one or more caller
   numbers of that account in E.164), or the server's account if the operator set one up.
2. *Calling rules*: calling hours in UAE time and the longest call (1–60 minutes). Left empty, the
   server's defaults apply.
3. *Check*, then **Test connection** fetches the account from Twilio with the SID and token
   (`GET /2010-04-01/Accounts/{sid}.json`) and shows whether Twilio accepts them.

The auth token is write-only: it is never shown again, and saving without it keeps the stored one only
for the same account SID. Everything is sealed with the company key (`companies.calls_enc`, re-sealed by
key rotation); API tokens cannot reach these settings. Each call uses the caller number sharing the
longest prefix with the number called (a UAE number for UAE calls), else the first. Changes are audited
as `call.settings_updated` / `call.settings_removed` (no SID, token or numbers).

**The server's default** (operator environment), used by companies that set no account of their own:

| Variable | Description |
| --- | --- |
| `TWILIO_ACCOUNT_SID` | Account SID (`AC…`). |
| `TWILIO_AUTH_TOKEN` | Auth token: authenticates REST calls and verifies `X-Twilio-Signature` on callbacks. |
| `TWILIO_FROM_NUMBER` | The caller ID: a number of the account in E.164 (`+9714…`), or several, comma-separated. |
| `CALL_MAX_MINUTES` | Longest call, 1–60 minutes. Default 10. On the server's account it is also the most a company can set (the operator pays for those minutes). |
| `CALL_HOURS` | Calling hours in UAE time, `start-end`. Default `9-18` (see [Compliance](#compliance-uae)). |

The three `TWILIO_*` variables go together; without them, and without a company account, only browser
test calls are available. `TWILIO_API_URL` (tests) points every account, the server's and companies',
at another REST base. `PUBLIC_URL` must be the https address Twilio can reach: it builds the `wss://`
stream URL and the callback URLs, and it is part of every signature check. With `DATA_RESIDENCY=ae`,
both the AI provider's host and Twilio's API host (`api.twilio.com`) must be listed in
`RESIDENCY_ALLOWED_HOSTS` (saving a company account is refused otherwise); the number being called is
sent to Twilio, the conversation to the AI provider.

In the Twilio console: buy or port a number, enable the destination countries under *Voice → Settings →
Geo permissions*, and keep the auth token secret. Nothing else needs configuring: every call carries its
own TwiML and callback URLs.

### Operator account or per company

Twilio's callbacks (status, answering machine) arrive with nobody signed in: verifying their
`X-Twilio-Signature` needs the auth token of the account that placed the call, and the server holds no
company key at that moment to open the company's sealed settings. So each call carries what its
callbacks need:

1. Placing a call creates a random **per-call key**. On the company's own account, the account (SID and
   auth token) is encrypted under it into `calls.account_sealed`; the voicemail text, if any, too.
2. The key (64 hex characters) is the **HTTP Basic password** of the call's two callback URLs given to
   Twilio, `https://calls:<key>@PUBLIC_HOST/api/calls/status/{call}` and `…/api/calls/amd/{call}`,
   and goes into the call's data, which is sealed with the company key. Twilio calls a callback first
   without credentials; the server answers `401` with `WWW-Authenticate: Basic realm="fiscenvo-calls"`,
   and Twilio repeats the request with `Authorization: Basic` ([Twilio: HTTP
   authentication](https://www.twilio.com/docs/usage/security)). The key is therefore never in a request
   line, so access logs of proxies and load balancers do not hold it (do not log `Authorization`
   headers, as for any request).
3. A callback opens the copy with the key from `Authorization`, then checks `X-Twilio-Signature` with
   that token over the URL as Twilio documents it: without the credentials (Twilio drops them before
   signing) and, over https, without a port. Any other form is refused. A missing key gets the `401`
   challenge; a wrong key, an unsigned request or another account's token get `403`. A call with nothing
   sealed under its key (the server's account, no voicemail) is checked by the signature alone. The same
   copy hangs up and leaves the voicemail; a member hanging up from the app (or the media stream ending
   the call) opens the key from the call's sealed data instead.
4. The copy is deleted an hour after the call ends (late status callbacks arrive within that time).

The token is therefore never stored in plaintext: in the company's settings it is sealed with the
company key; in a call, encrypted under a key that only Twilio (as callback credentials) and the
company's sealed call data hold. A call on the server's account stores no copy (its callbacks use
`TWILIO_AUTH_TOKEN`). The media stream URL (`wss://PUBLIC_HOST/api/calls/stream/{call}`) holds no
secret either: the call token travels as a TwiML `<Parameter>` inside the stream's `start` message.
Calls placed before Basic-auth callbacks carry the key (base64url) in a `?k=` query instead; that form
is still accepted, signed with the query, until those calls have ended, and goes away in the next release.

**Twilio's Webhooks configuration API.** An account that has *Rules* matching these URLs sends webhooks
with the Rule's Setting, and Twilio then "ignores anything the webhook URL carries", credentials
included (only the *system* Setting reads them from the URL). The callbacks then never present the key:
calls on the company's own account (and voicemails on any account) get `401`, so call statuses are not
recorded (calls end as `failed` by housekeeping after two hours) and voicemails are not left. If the
company uses such Rules, exclude `PUBLIC_URL/api/calls/` from them (no Rule matching it, or one using
the system Setting); accounts without Rules use the URL's credentials as described.
Changing or removing the company's settings does not affect calls already running: they keep their
copy. Other providers (Vonage, Telnyx, a SIP trunk) fit the same seam (`calls::Twilio`): dial with a
stream URL, deliver 8 kHz audio over a WebSocket, sign callbacks.

### Alternative: OpenAI Realtime over SIP

OpenAI's Realtime API can also take calls over SIP: a SIP trunk (for example Twilio Elastic SIP
Trunking) sends the call to `sip:<project id>@sip.api.openai.com;transport=tls`, OpenAI notifies a
webhook (`realtime.call.incoming`), the server accepts it with `POST /v1/realtime/calls/{call_id}/accept`
and the session settings, and follows the call (tool calls, transcript) on a WebSocket opened with that
`call_id`. For outbound calls Twilio dials the customer and bridges them to the SIP address.

Audio then flows between the carrier and OpenAI without passing through this server, which saves a hop
of latency and bandwidth. It is not used here because it works for OpenAI only (not Gemini), needs a SIP
trunk and an OpenAI project per company or operator with its webhook secret, and the webhook would again
arrive without a company key. The Media Streams bridge works with both providers and needs only a
WebSocket. Switching an OpenAI company to SIP later would replace the bridge, not the tools, rules or
records.

## Call token security

The server holds no company key on its own ([SECURITY-MODEL.md](SECURITY-MODEL.md)). A call must keep
working after the request that placed it returns, on whichever instance Twilio's WebSocket reaches, so:

- Placing a call creates a **call token**: an API token of kind `call` with its own X25519 key pair; the
  company key is sealed to it like any token grant. It is valid for the longest call plus 10 minutes and
  **deleted when the call ends** (or by housekeeping when the stream never arrived).
- Its secret (`<token id>.<secret>`) is put in the call's TwiML as a `<Parameter>` and comes back in the
  stream's `start` message. It is never stored by Fiscenvo.
- **It transits Twilio.** The secret is sent to Twilio over TLS and appears in the call's TwiML in the
  Twilio account (call logs). Anyone with access to that Twilio account during the call's lifetime could
  read it. What the token can do is narrow:
  - it opens only that call's media stream, and only **once**: the stream marks the call started, and a
    second connection is refused; an ended call cannot be reopened;
  - it is not an API token: HTTP and MCP authentication accept kind `api` only;
  - the stream exposes only the call tools (below), for that call's customer;
  - it dies with the call.
- Twilio's callbacks are verified with `X-Twilio-Signature` (HMAC-SHA1 of the URL and the sorted form
  fields, keyed with the auth token of the call's account, see
  [above](#operator-account-or-per-company)); unsigned or mismatched callbacks get `403`.
- A token is created only while AI is switched on for the company. Switching AI off deletes its grant:
  a call whose stream has not started can no longer open the company; a call already running finishes
  with the key it opened. A key rotation during a call is followed (the grant is resealed).
- A browser test call gets the same kind of token, returned to the signed-in member who started it.

## What the assistant may do

Rules given to the model on every call:

- Say it is an AI assistant calling on behalf of the company, the purpose, and that the call is
  transcribed (and recorded, when chosen).
- Use tools for every fact about invoices, amounts and dates; never guess.
- Never ask for or accept card numbers, passwords or one-time codes. Payments go through a secure link
  sent by email, or the bank details on the invoice.
- If the person does not want calls: apologise, add the number to the do-not-call list, end politely.
  Stop after the first clear "no".
- If the person asks for a human: promise a call back and create a follow-up task.

Tools (reads and safe writes only; nothing irreversible or critical):

| Tool | Effect |
| --- | --- |
| `get_account` | The customer's open invoices: number, total, amount due, due date, overdue. |
| `log_outcome` | Records the outcome (`reached`, `promise_to_pay`, `paid`, `dispute`, `callback`, `wrong_person`, `not_interested`, `opt_out`, `voicemail`, `other`) and a note. |
| `schedule_follow_up` | A CRM task for a colleague, with a date. |
| `record_promise_to_pay` | A "call" note and a task to check the payment on the promised date. |
| `send_payment_link` | Creates the invoice's online payment link and emails it to the customer's address on file. Refused unless the member who placed the call has full sales access. |
| `mark_do_not_call` | Adds the number to the company's do-not-call list. |

The assistant cannot issue, cancel or delete documents, record payments, change settings or reach other
customers.

## Compliance (UAE)

The UAE regulates telemarketing by **Cabinet Resolution No. 56 of 2024 on regulating telemarketing**
(in force since 27 August 2024), supervised by the TDRA with the Ministry of Economy, with penalties in
**Cabinet Resolution No. 57 of 2024**. The rules most relevant to automated calls:

| Rule | In Fiscenvo |
| --- | --- |
| Marketing calls only between **9:00 and 18:00** | The company's calling hours (Settings → Services), else `CALL_HOURS` (default `9-18`, UAE time); calls outside are refused with `409 quiet_hours`. |
| Do not call numbers on the national **Do Not Call Registry (DNCR)** | Not checked against the registry: check the DNCR through your telecom provider and set the customer's **DNCR** flag in the CRM (`409 dncr`). The company's own **do-not-call list** blocks numbers (`409 do_not_call`); people who say no are added by the assistant. The customer's other contact restrictions ([OUTREACH.md](OUTREACH.md#compliance-uae)) stop every call, manual ones included: do not contact (`409 do_not_contact`), declined calls (`409 call_rejected`) and an opt-out (`409 opted_out`). |
| Stop when the person refuses; no repeated calls | The assistant ends after the first clear "no" and blocks the number. |
| An unanswered number at most **once a day and twice a week** | One call per number per UAE day and two per 7 days (`409 attempt_limit`). Browser test calls do not count, nor calls Twilio refused to place (its own error answer, HTTP 4xx); one without an answer, with a gateway's error or any HTTP 5xx does, as the phone may have rung. |
| Calls from numbers registered locally in the company's name, with prior approval | With its own Twilio account the company calls from its own numbers; on the server's account, from the operator's. Use a UAE number licensed for the purpose and obtain the approvals before calling. |
| Disclose who is calling and why; recorded calls must be announced | The assistant's opening line; audio is recorded only when chosen, and then announced. |

Penalties under Resolution 57 reach **AED 150,000** per violation, for example AED 10,000, 25,000 and
50,000 for a first, second and third call outside the permitted hours, and up to AED 150,000 for
calling without approval or ignoring the DNCR (published figures for DNCR violations vary between
sources; check the current text).

Payment reminders to your own customers about their invoices are arguably not marketing, but Fiscenvo
applies the same rules to every call. Other law to keep in mind: personal data in transcripts falls
under the UAE Personal Data Protection Law (Federal Decree-Law No. 45 of 2021); calls to other countries
follow their rules (for example, in the US the FCC ruled in February 2024 that AI-generated voices are
"artificial" under the TCPA, so prior express consent is required).

Sources: TDRA telemarketing guidance (tdra.gov.ae); Cabinet Resolutions No. 56 and 57 of 2024
(uaelegislation.gov.ae); UAE Government portal u.ae, "Telemarketing"; FCC Declaratory Ruling FCC 24-17
(8 February 2024).

**What is stored:** the number, goal and context, the transcript and the summary are sealed with the
company key (`calls`, `do_not_call`, covered by key rotation). A voicemail message waiting for its call
is sealed with a per-call key (above). Plain columns hold status, times, outcome, the answering machine
verdict and the provider's call id only. Audio is not stored by Fiscenvo; when recording is chosen, Twilio keeps
the recording in the operator's account under Twilio's retention settings.

## Costs

A call is billed by two providers, both to the accounts configured:

- **Twilio:** per minute of the outbound call at the destination's rate (UAE mobile numbers are among
  the more expensive destinations), plus answering machine detection per call and recording per minute
  when chosen, plus the phone number's monthly fee. See twilio.com/en-us/voice/pricing.
- **The realtime model:** billed per audio token in and out, to the company's own API key. Audio input
  and output are billed separately from text, and output costs more. See openai.com/api/pricing and
  ai.google.dev/gemini-api/docs/pricing.
- **The summary:** one text request to the company's model after each call with a transcript.

The 10-minute default limit, the 40-second silence limit and hanging up on answering machines keep
calls from running on. A browser test call costs only the model usage.

## API

See [API.md](API.md#calls-session-only-no-api-token-reaches-these). For other parts of the app (an
outreach campaign, an agent) the server exposes `calls::place_call(state, company, CallRequest)` and
`calls::outcome(state, company, call_id)`; `CallRequest.campaign_target` links a call to a campaign.
