# The assistant in Telegram and WhatsApp

Members can talk to the Fiscenvo assistant from a Telegram bot or a WhatsApp business number, by text
or voice note. It is the same assistant as the chat in the app, with the same tools, the member's own
role, and the same rule that actions which issue, send or delete wait for a person's Confirm.

> [!IMPORTANT]
> **This relaxes one security property, for the companies that opt in.** Everywhere else, the server
> cannot open a company's data unless a member is signed in or an AI token presents its secret. A bot
> must answer when a message arrives, with nobody signed in, so for a linked chat the server can open
> that company's key on its own. Read [the trade-off](#security-trade-off) before switching it on.

## How it works

1. **A bot exists** for the company: its own, added by an owner or admin in Settings → Services
   ([below](#a-companys-own-bot)), or the operator's, set with the environment variables below. Without
   either the feature is hidden.
2. **An owner or admin** switches AI on for the company, then switches on *Assistant in Telegram and
   WhatsApp* in Settings → Integrations, with an explicit consent. Who and when are recorded.
3. **Each member** links their own chat in Settings → Integrations: *Connect Telegram* opens
   `https://t.me/<bot>?start=<code>`, *Connect WhatsApp* opens `https://wa.me/<number>?text=link <code>`
   (also as a QR code). The code is single-use and valid for 10 minutes. The bot confirms the company and
   the member's role.
4. From then on the chat talks to that company. `/stop` (or `stop`) in the chat disconnects it, `/help`
   explains what the bot can do. One chat reaches one company; linking it again replaces the old link.

**Voice notes** are downloaded from the platform, transcribed with the company's speech-to-text
provider (Settings → AI assistant → Voice) and answered like text; the bot first shows what it heard.

**Confirmations:** a critical action (issue an invoice, email it, cancel a payment…) comes back as a
message with *Confirm* and *Cancel* buttons (Telegram inline keyboard, WhatsApp reply buttons). A button
only works in the chat whose conversation prepared it. In messengers a person always confirms, even
when the company lets the in-app assistant act without asking. The text next to the buttons is written
by the server, not the model: for a recurring invoice that issues or emails on its own it names the
customer, the cadence, the amount and whether auto-issue and auto-send are on.

The conversation is a normal chat of the member: encrypted with the company key, visible in the app's
chat history, deleted 90 days after the last message.

## Security trade-off

| | API tokens and AI connectors | Messenger links |
| --- | --- | --- |
| Key pair, company key sealed to it | yes | yes (the link is a token of kind `messenger`) |
| Who holds the secret that opens it | the client (AI app, script) | until the code is used: nobody (wrapped under the one-time code); after: **the server**, encrypted under `MESSENGER_KEY` |
| Covered by key rotation, member removal, AI switch-off | yes | yes |
| Can authenticate an HTTP API request | yes | **never** |

What this means:

- A stolen database alone still opens nothing: link secrets are encrypted under a key derived from
  `MESSENGER_KEY`, which lives only in the server's environment.
- A link code that is never used gives the server nothing: until the code arrives from the member's
  chat, the link's secret is wrapped under the code itself (stored only as a hash). Unused codes expire
  after 10 minutes and are deleted, token and grant included.
- Someone who controls the running server (or has the database **and** `MESSENGER_KEY`) can read the
  data of companies that have **linked** chats. Keep `MESSENGER_KEY` in a secret store, never in the
  repository.
- **If `MESSENGER_KEY` leaks, replace it and restart.** At start-up the server revokes every link made
  under another key (each link records a fingerprint of its key, never the key) and logs how many. The
  key of each affected company is rotated the next time an owner or admin opens it in the app, so data
  written afterwards is safe from the old key. Members then link their chats again.
- Messages to bots pass through Telegram's or Meta's servers and are **not end-to-end encrypted** for
  bots. Do not switch this on where company data must not leave the UAE.
- The chat id is never stored, only a keyed hash of it (on WhatsApp the chat id is the phone number).
- Group chats are ignored: company data only goes to a private chat.
- **Revocation:** `/stop` in the chat; *Disconnect* in Settings (a member for their own links, owners
  and admins for everyone's); removing the member; switching AI off; switching the messenger assistant
  off (this also revokes codes not used yet). The last two also **rotate the company key**. Settings
  keep showing linked chats and the switch even after the operator removes a bot, so they can still be
  revoked.
- Every message re-checks that the link exists, the person is still a member (and uses their current
  role), and AI and the messenger assistant are still on.
- Audit trail: `messenger.enabled`, `messenger.disabled`, `messenger.linked`, `messenger.unlinked`, and
  each assistant turn as `ai.agent` with `via_token: Telegram|WhatsApp` (no message text). Owners and
  admins are emailed when the switch changes; members when a chat is linked to their account.

## Data residency

With `DATA_RESIDENCY=ae` the bots only work when their API hosts are in `RESIDENCY_ALLOWED_HOSTS`
(`api.telegram.org`; `graph.facebook.com` and, for WhatsApp voice notes, the media host Meta returns,
usually `lookaside.fbsbx.com`). Telegram and Meta process messages outside the UAE, so a deployment
that must keep data in the country should leave messengers off.

## A company's own bot

Owners and admins can give the company its own Telegram bot and WhatsApp number in **Settings →
Services → Telegram and WhatsApp bots**, so members talk to a bot with the company's name instead of the
operator's. The operator's bots stay the default for companies without their own.

- **Telegram:** create the bot with @BotFather and paste its token. The server checks it (`getMe`, which
  also gives the username for `t.me` links), creates a random webhook secret and registers the webhook
  at the company's own URL `PUBLIC_URL/api/messengers/telegram/{bot}` (`setWebhook`). **Test connection**
  checks the token again and re-registers the webhook, for example after `PUBLIC_URL` changed.
- **WhatsApp:** enter the phone number ID, a permanent access token and the app secret (the Meta app
  steps are as for the operator, [below](#whatsapp-meta-whatsapp-cloud-api)). The server reads the
  business number from Meta (`GET /{phone number id}?fields=display_phone_number`, which also proves the
  token) and generates a verify token. The panel then shows the company's callback URL
  `PUBLIC_URL/api/messengers/whatsapp/{bot}` and the verify token to enter in Meta's webhook settings.
  The verify token is shown because it only answers Meta's subscription check; the access token and app
  secret are write-only and kept, when not entered again, only for the same phone number ID.

**Webhooks arrive with no company key.** The bot's settings are therefore stored encrypted under a key
derived from `MESSENGER_KEY` and the bot id (`messenger_bots.wrapped`, with the key's fingerprint), like
link secrets. The bot id in the webhook URL only finds the row; each delivery is still authenticated by
the bot's own secret (Telegram's secret-token header, WhatsApp's `X-Hub-Signature-256` with the
company's app secret). Without `MESSENGER_KEY` on the server a company cannot add a bot (`409
messenger_key_missing`) and the panel says that the operator must set it.

**Linking and rotation work as for the operator's bot.** A company with its own bot links new chats
through it (the link code only works on that bot); chats already linked through the operator's bot keep
working. A person's chat with the company's bot is a different chat from their chat with the operator's
bot (chat hashes are keyed by the bot). Removing the bot disconnects the chats linked through it and
deletes the webhook at Telegram; replacing its token keeps them. After `MESSENGER_KEY` is replaced, links
are revoked at start-up as always, and each company bot shows *enter it again*: its settings were
wrapped under the old key. If the old key leaked, the bots' tokens should also be replaced at BotFather
and Meta. Changes are audited as `messenger.bot_saved` and `messenger.bot_removed` (platform and bot id
only).

## Operator setup

Generate the server key once: `openssl rand -hex 32` → `MESSENGER_KEY`.

### Telegram

1. Talk to [@BotFather](https://t.me/BotFather): `/newbot`, pick a name and a username ending in `bot`.
   Copy the token.
2. Optional: `/setprivacy` → *Enable* (the bot only reads messages sent to it).
3. Set the variables and restart. At start-up the server registers its webhook
   (`setWebhook` to `PUBLIC_URL/api/messengers/telegram`, with `TELEGRAM_WEBHOOK_SECRET` as the secret
   token, for `message` and `callback_query` updates) and logs the result.

| Variable | Value |
| --- | --- |
| `TELEGRAM_BOT_TOKEN` | the token from BotFather |
| `TELEGRAM_BOT_USERNAME` | the bot's username, without `@` |
| `TELEGRAM_WEBHOOK_SECRET` | a random string (A–Z, a–z, 0–9, `_`, `-`), e.g. `openssl rand -hex 24` |

### WhatsApp (Meta WhatsApp Cloud API)

1. In [Meta for Developers](https://developers.facebook.com/), create an app of type *Business* and add
   the *WhatsApp* product. Add and verify the business phone number.
2. Note the **phone number ID** (WhatsApp → API setup) and create a **permanent access token** for a
   system user with the `whatsapp_business_messaging` permission (Business settings → System users).
3. Copy the **app secret** (App settings → Basic).
4. WhatsApp → Configuration → Webhook: callback URL `PUBLIC_URL/api/messengers/whatsapp`, verify token
   = `WHATSAPP_VERIFY_TOKEN`; subscribe to the `messages` field.

| Variable | Value |
| --- | --- |
| `WHATSAPP_ACCESS_TOKEN` | the permanent token |
| `WHATSAPP_PHONE_NUMBER_ID` | the phone number ID |
| `WHATSAPP_APP_SECRET` | the app secret (checks `X-Hub-Signature-256` on every delivery) |
| `WHATSAPP_VERIFY_TOKEN` | any random string, also entered in Meta's webhook settings |
| `WHATSAPP_NUMBER` | the business number in international format, for `wa.me` links |
| `WHATSAPP_API_URL` | optional, default `https://graph.facebook.com/v24.0`; move to a newer Graph API version when Meta retires this one |

Business-initiated messages need approved templates; the bot only ever **replies** to a message the
member sent, within WhatsApp's 24-hour service window, so no template is needed.

All variables of a platform must be set together, and `MESSENGER_KEY` whenever any platform is set;
otherwise the server refuses to start. `TELEGRAM_API_URL` and `WHATSAPP_API_URL` (tests, or a newer Graph
API version) apply to companies' own bots too.

## Webhooks

| Method | Path | Checked by |
| --- | --- | --- |
| POST | `/api/messengers/telegram` | header `X-Telegram-Bot-Api-Secret-Token` (constant-time) |
| GET | `/api/messengers/whatsapp` | `hub.verify_token` (Meta's subscription check; echoes `hub.challenge`) |
| POST | `/api/messengers/whatsapp` | `X-Hub-Signature-256`: HMAC-SHA256 of the raw body with the app secret |
| POST, GET | `/api/messengers/telegram/{bot}`, `/api/messengers/whatsapp/{bot}` | the same checks, with the company bot's own secret, verify token and app secret; `404` for an unknown bot or one wrapped under another `MESSENGER_KEY` |

Bodies are limited to 256 KB. WhatsApp deliveries for other business numbers of the same Meta app are
ignored (`metadata.phone_number_id` must be `WHATSAPP_PHONE_NUMBER_ID`).

Each delivery is **stored before it is acknowledged**, encrypted under a key derived from
`MESSENGER_KEY`; if the database is unavailable the webhook answers `503` and the platform retries.
Each Telegram `update_id` and WhatsApp message id is stored once per bot (platforms retry deliveries), then
answered in the background, and its payload is deleted once handled. Deliveries of one chat run in
arrival order, one at a time across instances. During a long turn the worker renews the delivery
and link leases together every minute. A worker on every instance checks for waiting deliveries
every few seconds. If a restart interrupts a turn, the chat gets a message asking the member to
check before repeating it. The original turn may already have completed some actions.

Each link is limited to 30 assistant turns per 10 minutes; a voice note counts before it is downloaded
or transcribed, and voice notes from chats that are not linked are not downloaded at all.

## Customer templates

In Services during setup or in Settings, an owner or admin connects the company's own WhatsApp number as
above. Test the connection and subscribe the app to message webhooks. Enter each approved reminder or
statement template name for English (`en`) or Arabic (`ar`); create the templates in Meta with exactly these language
codes (one in `en_US` or `en_GB` is not found under `en`). Leave unused names blank. Each
[Meta template](https://www.postman.com/meta/whatsapp-business-platform/request/o65u5m5/send-message-template-text)
needs a single body text parameter `{{1}}` for the link. Include instructions to open it within seven days.
The link grants anyone with it access to the shared PDF files. Meta receives the number and link.

Record the customer's explicit opt-in, date and language on the customer. Clear it on withdrawal.
Changing the number requires fresh consent. Scheduled sends use only a matching number and language.
The timeline reflects API acceptance or a hold, then signed delivery updates. Manual WhatsApp links remain available.
