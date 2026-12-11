# HTTP API

All endpoints live under `/api` and exchange JSON (`Content-Type: application/json`).
Money, quantities and rates are **decimal strings** (`"1050.00"`), never floats.
Dates are `YYYY-MM-DD`, timestamps are RFC 3339 strings.

## Feature modules

Each module documents its own endpoints and behaviour:

| Module | Document |
| ------ | -------- |
| Ledger, reports, fixed assets | [LEDGER.md](LEDGER.md) |
| Budgets against actuals | [BUDGETS.md](BUDGETS.md) |
| Custom reports and scheduled management packs | [REPORTS.md](REPORTS.md) (`/custom-reports`, `/custom-reports/:id/run`, `/custom-reports/:id/export?format=csv\|xlsx\|pdf`, `/report-packs`, `/report-packs/:id/email`) |
| Group consolidation (account-level `/api/groups`) | [CONSOLIDATION.md](CONSOLIDATION.md) |
| Corporate Tax computation | [CORPORATE-TAX.md](CORPORATE-TAX.md) (`GET/PUT /api/companies/:cid/ct-profile`; CT returns under `/filings/ct/:start` accept `ct: { basis, cash_basis_approved, loss_continuity, turnover }`) |
| Tax Groups, transfer pricing disclosure, Qualifying Free Zone Persons | [CORPORATE-TAX.md](CORPORATE-TAX.md#api) (`PUT /ct-profile/related-parties`, `PUT /ct-profile/qfzp-rules`, `GET/PUT /filings/ct/:start/classification`, `GET /filings/ct/:start/transfer-pricing`, `PUT/DELETE /api/groups/:id/tax-group`, `GET /api/groups/:id/corporate-tax`) |
| Items and inventory | [ITEMS.md](ITEMS.md) |
| Projects, time tracking, timesheets | [PROJECTS.md](PROJECTS.md) |
| CRM (deals, pipeline, tasks, customer timeline), contracts, bank payment justification | [CRM.md](CRM.md) (`/crm/*`, `/customers/:id/timeline`, `/contracts`, `/justification`) |
| Quotes, recurring invoices, email, share links, reminders | [SALES.md](SALES.md) |
| Bank accounts and reconciliation | [BANK.md](BANK.md) |
| Payroll and WPS | [PAYROLL.md](PAYROLL.md) (register import: `POST /api/companies/:cid/payroll/import`, `PUT /api/companies/:cid/payroll/import-presets`) |
| FTA Audit File (FAF) | [FAF.md](FAF.md) (`GET /api/companies/:cid/faf/check`, `GET /api/companies/:cid/faf`) |
| Incoming e-invoices | [INBOUND.md](INBOUND.md) |
| Purchase orders and expense approvals | [PURCHASING.md](PURCHASING.md) |
| Passkeys and email verification | [PASSKEYS.md](PASSKEYS.md) |
| API tokens, OAuth 2.1, MCP | [INTEGRATIONS.md](INTEGRATIONS.md) |
| Zapier and Make apps, REST hooks (`POST /hooks`, `DELETE /hooks/:id`) | [ZAPIER-MAKE.md](ZAPIER-MAKE.md) |
| Voice | [VOICE.md](VOICE.md) |
| Assistant in Telegram and WhatsApp (webhooks under `/api/messengers`) | [MESSENGERS.md](MESSENGERS.md) |
| AI phone calls (Twilio media streams and callbacks under `/api/calls`) | [CALLS.md](CALLS.md) |
| AI outreach campaigns (email, calls, replies) | [OUTREACH.md](OUTREACH.md) (endpoints below) |
| Plugins: packages, consent, actions, widgets, providers, webhooks in (`/plugins`, `/api/plugin-hooks`; session only) | [PLUGINS.md](PLUGINS.md#api) |
| Moving from Zoho Books, QuickBooks Online, Xero or Tally | [MIGRATION.md](MIGRATION.md) (endpoints below under "Import and export") |

`POST /api/companies/:cid/automation/run` runs due work that needs the company key: recurring invoices,
reminders and bank rules, plus the company's due plugin jobs (each with its plugin's own background grant;
the answer's `plugins` counts them) and management packs (`packs: {sent, failed}`, [REPORTS.md](REPORTS.md)). The app calls it when a member opens it; an API token with the full scope can
call it from a scheduler (it issues and emails due invoices). The server never holds a company key on its own, except for companies with linked messenger
chats ([MESSENGERS.md](MESSENGERS.md)), the autonomous assistant on ([OUTREACH.md](OUTREACH.md)) or a
plugin granted background work ([PLUGINS.md](PLUGINS.md)).
When an owner or admin opens a company whose messenger links or assistant or plugin grants were revoked
because `MESSENGER_KEY`, `AGENT_KEY` or `PLUGIN_KEY` was replaced, this call rotates the company key once instead and answers
`{ "rotated": true }`; automation runs on the next call.

### Bank feeds (session only; no API token reaches these)

Through the operator's bank bridge ([BANK-CONNECTORS.md](BANK-CONNECTORS.md)); `configured: false` and
no other route works when `BANK_BRIDGE_URL` is unset.

```ts
type Feed = {
  id: string; provider: string; status: "pending" | "connected" | "needs_reconnect" | "error";
  last_sync_at: string | null; last_error: string | null; // a bridge error code
  accounts: { id: string; name: string; iban: string | null; currency: string; type: string | null;
              mapped_to: string | null; mapped_name: string | null }[];
  last: { at: string; accounts: { account: string; bank_account_id: string; imported: number; duplicates: number;
          skipped: number; invalid: number;
          balance: { bank: string; book: string; currency: string; as_of: string; difference: string | null } | null }[] } | null;
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/bank-feeds` | – | `{configured, connections: Feed[], bank_accounts: {id, name, currency}[]}` |
| GET | `/api/companies/:cid/bank-feeds/providers` | – | `{providers}` from the bridge (cached 5 minutes). Owner/admin |
| POST | `/api/companies/:cid/bank-feeds` | `{provider, credentials?}` | `Feed`, or `{id, status: "redirect", redirect_url}` for a consent page. Owner/admin. `422` field errors `credentials.<name>`; `bank_*` errors from the bridge |
| POST | `/api/companies/:cid/bank-feeds/:id/complete` | `{state, callback}` | `Feed`. Owner/admin who started it, within 15 minutes; `422 state: invalid \| expired` |
| POST | `/api/companies/:cid/bank-feeds/:id/accounts` | – | `Feed` with the bank's accounts. Owner/admin |
| PUT | `/api/companies/:cid/bank-feeds/:id/mapping` | `{mapping: {<bank account id>: <app bank account id> \| null}}` | `Feed`. Owner/admin; `422 mapping.<id>: invalid \| other_currency`; `409 sync_running` |
| POST | `/api/companies/:cid/bank-feeds/:id/sync` | – | `{imported, accounts, automation}` (`accounts[].incomplete`: the page cap or the 8-minute limit was hit, the next sync resumes). Accountant+; `409 not_connected \| bank_consent_expired` |
| DELETE | `/api/companies/:cid/bank-feeds/:id` | – | `204`; revoked at the bridge when possible, removed in any case. Owner/admin |

Automation (`POST /automation/run`) also syncs connections not synced for six hours.

### Messengers (session only; no API token reaches these)

```ts
type Messengers = {
  enabled: boolean; enabled_by: string | null; enabled_at: string | null; ai_enabled: boolean;
  can_manage: boolean; // owner or admin
  platforms: { id: "telegram" | "whatsapp"; configured: boolean; allowed: boolean /* data residency */ }[];
  links: { id: string; platform: "telegram" | "whatsapp"; user_name: string; mine: boolean; linked_at: string | null }[];
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/messengers` | – | `Messengers` (links: own; owners and admins see all) |
| PUT | `/api/companies/:cid/messengers/enabled` | `{enabled, consent}` | `Messengers`. Owner/admin. On: AI must be on (`409 ai_disabled`), `consent: true` required. Off: deletes every link and rotates the company key |
| POST | `/api/companies/:cid/messengers/links` | `{platform}` | `{id, platform, url, code, qr_svg, expires_in_minutes}`: a pending link, valid 10 minutes (`409 messenger_disabled`, `403 residency_blocked`) |
| DELETE | `/api/companies/:cid/messengers/links/:id` | – | `204` (own link, or any link for owners and admins) |

### Calls (session only; no API token reaches these)

AI phone calls and browser test calls ([CALLS.md](CALLS.md)). Placing and reading calls needs accountant
or higher; removing a number from the do-not-call list needs owner or admin.

```ts
type CallInfo = { ai: boolean; phone: boolean /* Twilio configured */; realtime: boolean /* OpenAI, Google or xAI */;
                  languages: string[] /* ISO 639 codes the company's realtime model can hold a call in */;
                  hours: { start: number; end: number } /* UAE time */; max_minutes: number };
type CallRow = { id: string; customer_id: string | null; provider: "twilio" | "browser";
                 status: "queued" | "ringing" | "in_progress" | "completed" | "busy" | "no_answer" | "failed" | "canceled";
                 outcome: string | null; created_at: string; started_at: string | null; ended_at: string | null;
                 duration: number | null /* seconds */ };
type CallDetail = CallRow & { phone: string; goal: string; language: string /* the call started in */;
                              ui_language: string /* app language of the caller: summary and translation */;
                              customer_name: string;
                              transcript: { who: "customer" | "assistant"; text: string }[];
                              translation: string[] | null /* one line per transcript line, in ui_language,
                                                              when the call was held in another language */;
                              summary: string; next_step: string | null;
                              promised_date: string | null /* a promise to pay the assistant recorded */ };
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/calls/info` | – | `CallInfo` |
| GET | `/api/companies/:cid/calls?customer_id=` | – | `CallRow[]`, newest first (200) |
| POST | `/api/companies/:cid/calls` | `{customer_id, goal, phone?, language?, ui_language?, voicemail?, record?}` | `201 {id}`: dialling. `language`: one of `CallInfo.languages` (default `en`); `ui_language`: `en`, `ar`, `ru`, `zh`, `hi` or `es` (default `en`). `phone` defaults to the customer's. `422 phone: invalid_phone \| required`, `goal: required`, `language: unsupported`; `409 calls_not_configured \| realtime_unsupported \| ai_not_configured \| quiet_hours \| do_not_contact \| dncr \| call_rejected \| opted_out \| do_not_call \| attempt_limit`; `502 telephony_failed \| telephony_unavailable` |
| POST | `/api/companies/:cid/calls/test` | `{customer_id, goal, language?, ui_language?}` | `201 {id, stream, token}`: a browser test call. Open a WebSocket to `stream` and speak the Media Streams protocol below |
| GET | `/api/companies/:cid/calls/:id` | – | `CallDetail` |
| POST | `/api/companies/:cid/calls/:id/hangup` | – | `204` (Twilio ended the call); `502 telephony_failed \| telephony_unavailable` when it did not |
| GET | `/api/companies/:cid/do-not-call` | – | `{id, phone, reason: "manual" \| "customer_request"}[]` |
| POST | `/api/companies/:cid/do-not-call` | `{phone}` | `204`. `422 phone: invalid_phone` |
| DELETE | `/api/companies/:cid/do-not-call/:id` | – | `204`. Owner/admin |

Provider endpoints (no session; see [CALLS.md](CALLS.md#call-token-security)):

| Method | Path | Notes |
| ------ | ---- | ----- |
| GET (WebSocket) | `/api/calls/stream/:call` | Twilio Media Streams JSON: `connected`, `start` (with `customParameters.t` = the call token), `media` (base64 8 kHz µ-law, 20 ms), `stop`. The server sends `media`, `clear`, and to browser test calls also `{event: "transcript", who, text}` and `{event: "tool", name}`. One stream per call |
| POST | `/api/calls/status/:call` | Twilio status callback, form-encoded, `X-Twilio-Signature` required (`403` otherwise) |
| POST | `/api/calls/amd/:call` | Twilio asynchronous answering machine detection callback (with `?k=` when a voicemail is waiting: its key), signed the same way |

Audit actions: `call.placed`, `call.ended` (ids, provider, status and outcome only),
`call.do_not_call_added`, `call.do_not_call_removed`. Webhook event: `call.ended`
(`{object: "call", id, status, outcome}`).

## Errors

Every non-2xx response has the same shape:

```json
{ "error": "validation_failed", "message": "Human readable text", "fields": { "profile.trn": "invalid_trn" } }
```

`fields` is present only for validation errors (HTTP 422). Field paths use dots and array
indexes (`lines.0.quantity`). Error codes are stable and can be translated by the client.

| Status | `error` codes |
| ------ | ------------- |
| 400 | `bad_request` |
| 401 | `unauthenticated`, `invalid_credentials`, `totp_required`, `invalid_totp`, `passkey_required`, `email_code_required`, `invalid_email_code`, `session_expired`, `session_binding_mismatch`, `bad_signature` |
| 403 | `forbidden`, `no_key_access` (membership exists but the company key has not been (re)granted yet), `mfa_setup_required` (the session has no second factor yet), `mfa_reauth_required`, `email_code_unavailable`, `residency_blocked` (data residency forbids sending data to that host) |
| 404 | `not_found` |
| 409 | `conflict`, `email_taken`, `key_rotated` (retry the request), `invoice_changed` (the invoice or credit note changed since the request read it; nothing was saved, reload and retry), `exchange_rate_mismatch` |
| 422 | `validation_failed` |
| 429 | `rate_limited` |
| 424 | `asp_error`, `ai_error`, `ai_key_rejected`, `ai_no_credit`, `payment_error`, `payment_not_found`, `integrator_error`, `lookup_failed`: an external service failed or refused (`message` has its reason); `payment_not_found`: Stripe does not know the invoice's payment link (another Stripe account or mode since). `ai_key_rejected`: the AI provider refused the company key (wrong, expired or revoked); `ai_no_credit`: no credit or quota left on it. Not 502, because proxies such as Cloudflare replace 502 bodies with their own page. |

## Session security (client obligations)

Authentication uses an `HttpOnly; Secure; SameSite=Strict` cookie (`__Host-einv_sid`, or `einv_sid`
when `COOKIE_SECURE=false` in development). A stolen cookie alone is useless because every request
is also bound to the device:

1. **Device key.** On register, login or recover, the browser generates a non-extractable
   ECDSA P-256 key pair with WebCrypto, stores the `CryptoKeyPair` in IndexedDB and sends the
   public key as `device_key`: base64url (no padding) of the 65-byte raw uncompressed point
   (`crypto.subtle.exportKey("raw", publicKey)`).
2. **Fingerprint.** `fingerprint` is a lowercase hex SHA-256 of stable browser traits
   (user agent, languages, time zone, hardware concurrency, platform, colour depth).
3. **Every authenticated request** carries:
   - `X-Einv-Ts`: current Unix time in milliseconds.
   - `X-Einv-Fp`: the same fingerprint hex.
   - `X-Einv-Sig`: base64url (no padding) of the ECDSA-SHA256 signature in raw `r||s` form
     (64 bytes, which is what WebCrypto produces) over the UTF-8 string
     `"{ts}\n{METHOD}\n{path_and_query}\n{hex_sha256(body)}"`.
     `path_and_query` is exactly what is sent, for example `/api/companies/…/invoices?kind=invoice`.
     `body` is the exact request body bytes (empty string when there is no body).

The server rejects requests whose timestamp is more than 60 s away from server time, signatures
it has already seen (replay), a different fingerprint or `User-Agent`, or a client IP outside the
bound network (`SESSION_IP_BINDING=strict|subnet|off`). A binding mismatch revokes the session.

## Auth

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/auth/register` | `{name, email, password, device_key, fingerprint}` | `201 {user}` + cookie |
| POST | `/api/auth/login` | `{email, password, totp?, email_code?, device_key, fingerprint}` | `200 {user}` + cookie, or `401 totp_required` / `passkey_required` / `email_code_required` |
| POST | `/api/auth/recover` | `{email, recovery_key, new_password, email_code?, device_key, fingerprint}` | `200 {user}` + cookie, or `401 email_code_required` |
| POST | `/api/auth/logout` | – | `204` |
| GET | `/api/me` | – | `{user, companies: [CompanyRef]}` (`companies` is empty while `user.mfa` is false) |
| POST | `/api/auth/password` | `{current_password, new_password}` | `204` (other sessions revoked) |
| GET | `/api/auth/sessions` | – | `[Session]`, the 100 most recently used |
| DELETE | `/api/auth/sessions/:id` | – | `204` |
| POST | `/api/auth/totp/setup` | – | `{secret, otpauth_url, qr_svg}` (nothing stored yet) |
| POST | `/api/auth/totp/enable` | `{secret, code, password}` | `204`; a session without a second factor becomes a full one |
| POST | `/api/auth/totp/disable` | `{code, password}` | `204`, or `422 last_factor` when no passkey is left |

Passwords must be 12–256 characters.

**Mandatory second factor.** Every account needs TOTP or a passkey (docs/SECURITY-MODEL.md,
"Multi-factor authentication"). A session is *restricted* until one is proven or enrolled: only
`GET /api/me`, `POST /api/auth/logout`, the TOTP setup/enable endpoints, the passkey options/register
endpoints and `POST /api/auth/verify-email/resend` answer; everything else returns
`403 mfa_setup_required`. Registration, recovery and password reset open restricted sessions; a
password sign-in opens one only for an account without any factor. A restricted session of a user who
already has a factor cannot enrol another (`403 mfa_reauth_required`): sign in again with it.

- **Login:** TOTP accounts send `totp`. Passkey-only accounts get `401 passkey_required` and must use
  the passkey sign-in. An account without a factor that already holds company keys gets
  `401 email_code_required` and a 6-digit code by email; it repeats the request with `email_code`.
- **Recover:** the first valid request (correct recovery key) emails a code and returns
  `401 email_code_required`; repeat it with `email_code`.
- Codes are valid for 10 minutes and 5 attempts; asking again sends a new one (5 per hour). Without
  SMTP these steps return `403 email_code_unavailable`: there is no single-factor fallback.

```ts
type User = { id: string; name: string; email: string; totp_enabled: boolean; email_verified: boolean; passkeys: number; mfa: boolean };
type CompanyRef = { id: string; name: string; role: Role; has_logo: boolean; has_key: boolean; ai_enabled: boolean };
type Role = "owner" | "admin" | "accountant" | "viewer";
type Session = { id: string; created_at: string; last_seen_at: string; ip: string; user_agent: string; current: boolean };
```

`has_key: false` means the member's access is waiting to be re-granted by an owner or admin, for
example after a password recovery. Company endpoints then return `403 no_key_access`.

**Recovery.** `recovery_key` is the key shown once when a company is created. It restores the
owner's access to that company after a forgotten password. Memberships in other companies need a
re-grant by one of their admins.

## Roles

| Capability | owner | admin | accountant | viewer |
| ---------- | :---: | :---: | :--------: | :----: |
| Read everything in the company | ✓ | ✓ | ✓ | ✓ |
| Customers, draft/issue invoices, payments, e-invoice submission | ✓ | ✓ | ✓ | |
| Edit company profile and e-invoicing settings, invite and revoke accountant/viewer, audit log | ✓ | ✓ | | |
| Invite and revoke admins, rotate keys, new recovery key | ✓ | | | |

## Companies

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies` | `{profile, logo?}` | `201 {company, recovery_key}` |
| GET | `/api/companies/:cid` | – | `Company` |
| PUT | `/api/companies/:cid` | `{profile}` | `Company` |
| GET | `/api/companies/:cid/logo` | – | image bytes (`image/png`, `image/jpeg` or `image/webp`), 404 if none |
| PUT | `/api/companies/:cid/logo` | `{logo: dataUrl \| null}` | `204` |
| GET | `/api/lookup/lei/:lei` | – | `{lei, legal_name, status, country, registration_status}` (GLEIF) |

`logo` is a `data:image/png|jpeg|webp;base64,…` URL of at most 512 KiB decoded. SVG is rejected.

```ts
type Emirate = "AUH" | "DXB" | "SHJ" | "AJM" | "UAQ" | "RAK" | "FUJ";
type Address = {
  street: string;          // required
  building?: string; additional?: string;
  city: string;            // required
  emirate?: Emirate;       // required when country == "AE"
  region?: string;         // state/province, required when country != "AE" (PINT AE needs a subdivision)
  po_box?: string; postal_code?: string;
  country: string;         // ISO 3166-1 alpha-2, default "AE"
};
type LegalIdType = "TL" | "EID" | "PAS" | "CD"; // trade licence, Emirates ID, passport, Cabinet decision

type CompanyProfile = {
  legal_name: string;              // 2..200, required
  legal_name_ar?: string;
  trade_name?: string;
  legal_form: "llc" | "sole_establishment" | "civil_company" | "free_zone_company" |
              "free_zone_establishment" | "branch" | "pjsc" | "private_jsc" | "partnership" | "other";
  legal_id_type: LegalIdType;      // default "TL"
  legal_id: string;                // trade licence number etc., required
  legal_id_authority?: string;     // required when legal_id_type == "TL" (e.g. "Dubai DET", "DMCC")
  passport_country?: string;       // ISO alpha-2, required when legal_id_type == "PAS"
  licence_expiry?: string;         // date
  vat_registered: boolean;
  trn?: string;                    // 15 digits, ^1\d{12}03$ — required when vat_registered
  tin?: string;                    // 10 digits ^1\d{9}$ — defaults to the first 10 digits of trn
  ct_trn?: string;                 // corporate tax TRN, 15 digits
  lei?: string;                    // ISO 17442, 20 chars, MOD 97-10 check
  duns?: string;                   // 9 digits (format only, no checksum since 2006)
  address: Address;
  phone?: string;                  // E.164, e.g. +97143001234
  email?: string;
  website?: string;                // https URL
  invoice_prefix: string;          // default "INV-"
  credit_note_prefix: string;      // default "CN-"
  payment_terms_days: number;      // 0..365, default 30
  bank?: { bank_name?: string; account_name?: string; iban?: string; swift?: string }; // iban: ISO 13616 mod-97
  invoice_footer?: string;
  brand_color?: string;            // #rrggbb
};

type Company = { id: string; role: Role; key_version: number; created_at: string; profile: CompanyProfile };
```

## Validation codes

Field errors use these codes: `required`, `too_short`, `too_long`, `invalid`, `invalid_email`,
`invalid_phone`, `invalid_url`, `invalid_trn`, `invalid_tin`, `invalid_lei`, `invalid_duns`,
`invalid_iban`, `invalid_date`, `invalid_decimal`, `out_of_range`, `invalid_image`, `image_too_large`.

## Customers

`GET|POST /api/companies/:cid/customers`, `GET|PUT|DELETE /api/companies/:cid/customers/:id`.

```ts
type Customer = {
  id: string; created_at: string; updated_at: string;
  kind: "business" | "government" | "individual";
  name: string;                    // display / trade name, required
  legal_name?: string;             // required for business and government
  legal_name_ar?: string;
  trn?: string;                    // ^1\d{12}03$
  tin?: string;                    // ^1\d{9}$, defaults from trn
  legal_id_type?: LegalIdType; legal_id?: string; legal_id_authority?: string; passport_country?: string;
  peppol_endpoint?: string;        // override, e.g. "9900000099" (export, buyer not on Peppol). Defaults to tin.
  email?: string; phone?: string;
  address: Address;
  notes?: string;
};
```

## Invoices and credit notes

```ts
type TaxCategory = "S" | "Z" | "E" | "O" | "AE"; // standard 5%, zero, exempt, out of scope, reverse charge
type ItemType = "G" | "S" | "B";                 // goods, services, both

type Line = {
  description: string;             // required
  name?: string;                   // defaults to description
  item_type: ItemType;
  hs_code?: string;                // required for G and B
  quantity: string;                // > 0, max 4 decimals
  unit_code: string;               // UN/ECE Rec 20: H87 piece, C62 unit, HUR hour, DAY, MON, KGM, MTR, LTR, E48 service
  unit_price: string;              // >= 0, max 4 decimals
  discount_percent?: string;       // 0..100
  tax_category: TaxCategory;       // rate is implied: S and AE → 5, Z → 0, E and O → none
  exemption_code?: "DL8.46.1" | "DL8.46.2" | "DL8.46.3" | "DL8.46.4"; // required for E
  rc_goods_type?: string;          // required for AE: DL8.48.3.1|DL8.48.3.2|DL8.48.3.3|DL8.48.8.1|DL8.48.8.2|DL8.48.8.3
  gtin?: string;                   // required for AE (Peppol scheme 0160)
};

type Payment = { id: string; date: string; amount: string; method: string; reference?: string;
                 online?: boolean;          // recorded from a Stripe payment link
                 applied_with?: string };   // credit applied between an invoice and a credit note: the other document's id
// On an invoice, entries are money received, or credit applied from a credit note.
// On a credit note, entries are refunds paid back to the customer, or credit applied to an invoice;
// `totals.due` is the credit left and `payment_status` is `unpaid` (open credit), `partial` or `paid` (used).

type Totals = {
  line_total: string; tax_exclusive: string; tax_total: string; tax_inclusive: string;
  paid: string; due: string;
  breakdown: { category: TaxCategory; rate: string | null; taxable: string; tax: string }[];
  tax_total_aed: string; tax_inclusive_aed: string;     // equal to the above when currency == AED
  lines: { net: string; tax: string; net_aed: string; tax_aed: string }[];
};

type Invoice = {
  id: string;
  kind: "invoice" | "credit_note";
  status: "draft" | "issued";
  payment_status: "unpaid" | "partial" | "paid";         // credit notes are always "paid"
  number: string | null;          // assigned on issue
  uuid: string | null;            // BTAE-07, assigned on issue
  type_code: string | null;       // 380, 480, 381 or 81 — assigned on issue
  customer_id: string;
  customer: Customer | null;      // snapshot frozen on issue; live record for drafts
  issue_date: string; due_date?: string; supply_date?: string; // supply_date must be before issue_date
  currency: string;               // ISO 4217, default "AED"
  exchange_rate?: string;         // to AED, max 6 decimals, required when currency != AED
  transaction_flags: string;      // BTAE-02, 8 chars of 0/1, default "00000000"
  purchase_order?: string; buyer_reference?: string;
  period_start?: string; period_end?: string;            // required for summary invoices (flag 4)
  payment_means: "10" | "30" | "42" | "48" | "49" | "54" | "55"; // cash, credit transfer, bank account, card, direct debit, credit card, debit card
  credit_note?: { original_invoice_id?: string; original_number?: string; original_issue_date?: string;
                  reason_code: "DL8.61.1.A" | "DL8.61.1.B" | "DL8.61.1.C" | "DL8.61.1.D" | "DL8.61.1.E" | "VD";
                  reason?: string };
  lines: Line[];
  notes?: string; terms?: string;
  payments: Payment[];
  totals: Totals;
  einvoice: { status: "not_sent" | "submitted" | "accepted" | "rejected" | "failed";
              asp_ref?: string; message?: string; updated_at?: string };
  b2c: boolean;                   // sold to a consumer (an individual without TRN, TIN or Peppol endpoint, not a
                                  // deemed supply): a simplified tax invoice, never an e-invoice (E-INVOICING.md
                                  // "Sales to consumers"); frozen on issue, on a draft what issuing would make it
  imported_cutover: string | null; // set only by a move from another app (MIGRATION.md): not e-invoiced, not in VAT
  created_at: string; updated_at: string; issued_at?: string;
};

type InvoiceSummary = Pick<Invoice, "id" | "kind" | "status" | "payment_status" | "number" |
  "issue_date" | "due_date" | "currency" | "customer_id"> & { customer_name: string; total: string; due: string;
  total_aed: string; einvoice_status: string; overdue: boolean };
```

Credit-note reasons (Art. 61(1) of the VAT Decree-Law): `A` supply cancelled, `B` tax treatment
changed, `C` consideration altered, `D` goods or services returned, `E` tax charged in error,
`VD` volume discount (no original invoice needed).

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/invoices?kind=invoice\|credit_note` | – | `[InvoiceSummary]` newest first |
| POST | `/api/companies/:cid/invoices` | `InvoiceInput` | `201 Invoice` (draft) |
| GET | `/api/companies/:cid/invoices/:id` | – | `Invoice` |
| PUT | `/api/companies/:cid/invoices/:id` | `InvoiceInput` | `Invoice` (drafts only) |
| DELETE | `/api/companies/:cid/invoices/:id` | – | `204` (drafts only) |
| POST | `/api/companies/:cid/invoices/:id/issue` | – | `Invoice` (422 lists PINT AE problems). A credit note with `original_invoice_id` is applied at once to what is still due on that invoice |
| POST | `/api/companies/:cid/invoices/:id/credit-note` | – | `201 Invoice` (draft credit note copied from an issued invoice; the assistant and plugins use `create_credit_note_draft`, which can also take lines and a reason) |
| POST | `/api/companies/:cid/invoices/:id/payments` | `{date, amount, method, reference?}` | `Invoice` (a payment on an invoice; a refund on a credit note; up to `due`) |
| POST | `/api/companies/:cid/invoices/:id/apply-credit` | `{invoice_id?, amount?, date?}` | `Invoice` (the credit note): applies credit left to an issued invoice of the same customer, currency and exchange rate, no money moves (`409 exchange_rate_mismatch` for another rate: record a refund and a payment instead). Defaults: the corrected invoice, the most both allow, today |
| DELETE | `/api/companies/:cid/invoices/:id/payments/:pid` | – | `Invoice` (applied credit is removed from both documents) |
| GET | `/api/companies/:cid/invoices/:id/xml` | – | `application/xml` PINT AE UBL 2.1 (issued only); `409 not_einvoice` for a B2C document |
| GET | `/api/companies/:cid/invoices/:id/pdf` | – | `application/pdf` copy (drafts marked DRAFT); quotes: `/quotes/:id/pdf` ([SALES.md](SALES.md#pdf-copies)) |
| POST | `/api/companies/:cid/invoices/:id/submit` | – | `Invoice` (sends XML to the configured ASP); `409 imported` for documents brought over from another app, `409 not_einvoice` for a B2C document (`b2c`) |
| POST | `/api/companies/:cid/invoices/:id/refresh` | – | `Invoice` (polls the ASP for status) |

`InvoiceInput` is the editable subset: `kind, customer_id, issue_date, due_date?, supply_date?,
currency, exchange_rate?, transaction_flags, purchase_order?, buyer_reference?, period_start?,
period_end?, payment_means, credit_note?, lines, notes?, terms?`.

### AI outreach (session only; no API token reaches these)

Under `/api/companies/:cid/outreach` ([OUTREACH.md](OUTREACH.md)).

```ts
type Agent = { available: boolean /* AGENT_KEY set */; enabled: boolean; enabled_by: string | null; enabled_at: string | null;
               ai_enabled: boolean; mailbox: boolean; consent_version: number };
type CampaignIn = {
  name: string; goal: "collect_overdue" | "book_meeting" | "renew_contract" | "qualify_lead" | "re_engage" | "custom";
  goal_text: string | null; // required for "custom"
  steps: { channel: "email" | "call"; delay_days: number /* 0–90 */ }[]; // 1–10
  language: "auto" | "en" | "ar"; tone: string; signature: string | null;
  max_touches: number /* 1–20 */; send_from: number; send_until: number /* UAE hours, from < until ≤ 24 */;
  end_date: string | null; mode: "approve" | "auto"; overdue_days: number | null; // filter applied on start
};
type Campaign = CampaignIn & { id: string; status: "draft" | "active" | "paused" | "ended"; created_at: string;
  results: { targets: number; states: Record<string, number>; outcomes: Record<string, number>; converted: number; conversion: number /* % */ };
  targets?: Target[] }; // targets on GET of one campaign
type Target = { id: string; customer_id: string; deal_id: string | null; customer_name: string | null;
  state: "pending" | "contacted" | "replied" | "outcome" | "done"; outcome: string | null; step: number; touches: number;
  next_at: string | null; last_error: string | null; promised_date: string | null; summary: string | null };
type Message = { id: string; target_id: string; direction: "out" | "in"; channel: "email" | "call";
  status: "draft" | "approved" | "sending" | "sent" | "skipped" | "failed" | "placed" | "completed" | "received" | "bounce" | "auto_reply";
  step: number | null; created_at: string; to: string | null; from: string | null; subject: string | null; body: string;
  outcome: string | null; detail: { summary?: string; date?: string | null; amount?: string | null } | null;
  call_id: string | null; error: string | null };
type Contact = { do_not_contact: boolean; dncr: boolean; call_consent: boolean; email_opt_out: boolean; call_rejected: boolean };
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/outreach/agent` | – | `Agent` |
| PUT | `/outreach/agent` | `{enabled, consent}` | `Agent`. Owner/admin. On: `409 agent_unavailable` (no `AGENT_KEY`), `409 ai_disabled`, `consent: true` required. Off: deletes the grant and rotates the company key |
| GET | `/outreach/mailbox` | – | `{configured, host, port, username, folder, has_password}`. Owner/admin |
| PUT | `/outreach/mailbox` | `{host, port, username, password?, folder?}` | Same. Owner/admin. Port 993; `422 host: private_address \| unresolved \| residency_blocked`; an empty password keeps the stored one for the same host and login |
| DELETE | `/outreach/mailbox` | – | `204`. Owner/admin |
| POST | `/outreach/mailbox/test` | – | `{ok, messages}`; `502 imap_failed` (the reason in the message). Owner/admin, 10 per 10 minutes |
| GET | `/outreach/campaigns` | – | `Campaign[]` |
| POST | `/outreach/campaigns` | `CampaignIn` | `201 Campaign` (draft). Owner/admin |
| GET | `/outreach/campaigns/:id` | – | `Campaign` with `targets` |
| PUT | `/outreach/campaigns/:id` | `CampaignIn` | `Campaign`. Owner/admin; `409 campaign_ended` |
| DELETE | `/outreach/campaigns/:id` | – | `204`. Owner/admin; `409 campaign_active` |
| POST | `/outreach/campaigns/:id/targets` | `{customer_ids?, deal_ids?}` (up to 1000) | `{added, targets}`. Owner/admin; a customer is in a campaign once |
| POST | `/outreach/campaigns/:id/status` | `{status: "active" \| "paused" \| "ended"}` | `Campaign`. Owner/admin; starting needs the assistant (`409 agent_disabled`) and adds the `overdue_days` filter's customers |
| GET | `/outreach/targets/:id` | – | `Target` fields with `campaign_id`, `contact: Contact`, `messages: Message[]` (oldest first) |
| GET | `/outreach/approvals` | – | Drafts waiting, `Message & {customer_name, campaign_id, campaign_name}` (up to 200) |
| POST | `/outreach/messages/:id/approve` | `{subject?, body?}` (emails) | `{ok, target, status}`: `sent`, or `approved` until the sending or calling hours open. Accountant+; `409 already_decided \| campaign_inactive \| agent_disabled \| busy \| draft_outdated` (an earlier step's draft, or the address or open invoices changed since drafting: a new draft follows) |
| POST | `/outreach/messages/:id/skip` | – | `{ok, target}`; the customer moves to the next step. Accountant+ |
| GET | `/outreach/contacts/:customer` | – | `Contact` |
| PUT | `/outreach/contacts/:customer` | `Partial<Contact>` | `Contact` (as stored). Owner/admin; only the flags sent change |
| POST | `/outreach/run` | – | `{replies, calls, steps}`: reads the mailbox now and runs due steps (none while the assistant or AI is off). Owner/admin; `409 busy` |

## Errors

Every non-2xx response has the same shape:

```json
{ "error": "validation_failed", "message": "Human readable text", "fields": { "profile.trn": "invalid_trn" } }
```

`fields` is present only for validation errors (HTTP 422). Field paths use dots and array
indexes (`lines.0.quantity`). Error codes are stable and can be translated by the client.

| Status | `error` codes |
| ------ | ------------- |
| 400 | `bad_request` |
| 401 | `unauthenticated`, `invalid_credentials`, `totp_required`, `invalid_totp`, `passkey_required`, `email_code_required`, `invalid_email_code`, `session_expired`, `session_binding_mismatch`, `bad_signature` |
| 403 | `forbidden`, `no_key_access` (membership exists but the company key has not been (re)granted yet), `mfa_setup_required` (the session has no second factor yet), `mfa_reauth_required`, `email_code_unavailable`, `residency_blocked` (data residency forbids sending data to that host) |
| 404 | `not_found` |
| 409 | `conflict`, `email_taken`, `key_rotated` (retry the request), `invoice_changed` (the invoice or credit note changed since the request read it; nothing was saved, reload and retry), `exchange_rate_mismatch` |
| 422 | `validation_failed` |
| 429 | `rate_limited` |
| 424 | `asp_error`, `ai_error`, `ai_key_rejected`, `ai_no_credit`, `payment_error`, `payment_not_found`, `integrator_error`, `lookup_failed`: an external service failed or refused (`message` has its reason); `payment_not_found`: Stripe does not know the invoice's payment link (another Stripe account or mode since). `ai_key_rejected`: the AI provider refused the company key (wrong, expired or revoked); `ai_no_credit`: no credit or quota left on it. Not 502, because proxies such as Cloudflare replace 502 bodies with their own page. |

## Session security (client obligations)

Authentication uses an `HttpOnly; Secure; SameSite=Strict` cookie (`__Host-einv_sid`, or `einv_sid`
when `COOKIE_SECURE=false` in development). A stolen cookie alone is useless because every request
is also bound to the device:

1. **Device key.** On register, login or recover, the browser generates a non-extractable
   ECDSA P-256 key pair with WebCrypto, stores the `CryptoKeyPair` in IndexedDB and sends the
   public key as `device_key`: base64url (no padding) of the 65-byte raw uncompressed point
   (`crypto.subtle.exportKey("raw", publicKey)`).
2. **Fingerprint.** `fingerprint` is a lowercase hex SHA-256 of stable browser traits
   (user agent, languages, time zone, hardware concurrency, platform, colour depth).
3. **Every authenticated request** carries:
   - `X-Einv-Ts`: current Unix time in milliseconds.
   - `X-Einv-Fp`: the same fingerprint hex.
   - `X-Einv-Sig`: base64url (no padding) of the ECDSA-SHA256 signature in raw `r||s` form
     (64 bytes, which is what WebCrypto produces) over the UTF-8 string
     `"{ts}\n{METHOD}\n{path_and_query}\n{hex_sha256(body)}"`.
     `path_and_query` is exactly what is sent, for example `/api/companies/…/invoices?kind=invoice`.
     `body` is the exact request body bytes (empty string when there is no body).

The server rejects requests whose timestamp is more than 60 s away from server time, signatures
it has already seen (replay), a different fingerprint or `User-Agent`, or a client IP outside the
bound network (`SESSION_IP_BINDING=strict|subnet|off`). A binding mismatch revokes the session.

## Auth

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/auth/register` | `{name, email, password, device_key, fingerprint}` | `201 {user}` + cookie |
| POST | `/api/auth/login` | `{email, password, totp?, email_code?, device_key, fingerprint}` | `200 {user}` + cookie, or `401 totp_required` / `passkey_required` / `email_code_required` |
| POST | `/api/auth/recover` | `{email, recovery_key, new_password, email_code?, device_key, fingerprint}` | `200 {user}` + cookie, or `401 email_code_required` |
| POST | `/api/auth/logout` | – | `204` |
| GET | `/api/me` | – | `{user, companies: [CompanyRef]}` (`companies` is empty while `user.mfa` is false) |
| POST | `/api/auth/password` | `{current_password, new_password}` | `204` (other sessions revoked) |
| GET | `/api/auth/sessions` | – | `[Session]`, the 100 most recently used |
| DELETE | `/api/auth/sessions/:id` | – | `204` |
| POST | `/api/auth/totp/setup` | – | `{secret, otpauth_url, qr_svg}` (nothing stored yet) |
| POST | `/api/auth/totp/enable` | `{secret, code, password}` | `204`; a session without a second factor becomes a full one |
| POST | `/api/auth/totp/disable` | `{code, password}` | `204`, or `422 last_factor` when no passkey is left |

Passwords must be 12–256 characters.

**Mandatory second factor.** Every account needs TOTP or a passkey (docs/SECURITY-MODEL.md,
"Multi-factor authentication"). A session is *restricted* until one is proven or enrolled: only
`GET /api/me`, `POST /api/auth/logout`, the TOTP setup/enable endpoints, the passkey options/register
endpoints and `POST /api/auth/verify-email/resend` answer; everything else returns
`403 mfa_setup_required`. Registration, recovery and password reset open restricted sessions; a
password sign-in opens one only for an account without any factor. A restricted session of a user who
already has a factor cannot enrol another (`403 mfa_reauth_required`): sign in again with it.

- **Login:** TOTP accounts send `totp`. Passkey-only accounts get `401 passkey_required` and must use
  the passkey sign-in. An account without a factor that already holds company keys gets
  `401 email_code_required` and a 6-digit code by email; it repeats the request with `email_code`.
- **Recover:** the first valid request (correct recovery key) emails a code and returns
  `401 email_code_required`; repeat it with `email_code`.
- Codes are valid for 10 minutes and 5 attempts; asking again sends a new one (5 per hour). Without
  SMTP these steps return `403 email_code_unavailable`: there is no single-factor fallback.

```ts
type User = { id: string; name: string; email: string; totp_enabled: boolean; email_verified: boolean; passkeys: number; mfa: boolean };
type CompanyRef = { id: string; name: string; role: Role; has_logo: boolean; has_key: boolean; ai_enabled: boolean };
type Role = "owner" | "admin" | "accountant" | "viewer";
type Session = { id: string; created_at: string; last_seen_at: string; ip: string; user_agent: string; current: boolean };
```

`has_key: false` means the member's access is waiting to be re-granted by an owner or admin, for
example after a password recovery. Company endpoints then return `403 no_key_access`.

**Recovery.** `recovery_key` is the key shown once when a company is created. It restores the
owner's access to that company after a forgotten password. Memberships in other companies need a
re-grant by one of their admins.

## Roles

| Capability | owner | admin | accountant | viewer |
| ---------- | :---: | :---: | :--------: | :----: |
| Read everything in the company | ✓ | ✓ | ✓ | ✓ |
| Customers, draft/issue invoices, payments, e-invoice submission | ✓ | ✓ | ✓ | |
| Edit company profile and e-invoicing settings, invite and revoke accountant/viewer, audit log | ✓ | ✓ | | |
| Invite and revoke admins, rotate keys, new recovery key | ✓ | | | |

## Companies

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies` | `{profile, logo?}` | `201 {company, recovery_key}` |
| GET | `/api/companies/:cid` | – | `Company` |
| PUT | `/api/companies/:cid` | `{profile}` | `Company` |
| GET | `/api/companies/:cid/logo` | – | image bytes (`image/png`, `image/jpeg` or `image/webp`), 404 if none |
| PUT | `/api/companies/:cid/logo` | `{logo: dataUrl \| null}` | `204` |
| GET | `/api/lookup/lei/:lei` | – | `{lei, legal_name, status, country, registration_status}` (GLEIF) |

`logo` is a `data:image/png|jpeg|webp;base64,…` URL of at most 512 KiB decoded. SVG is rejected.

```ts
type Emirate = "AUH" | "DXB" | "SHJ" | "AJM" | "UAQ" | "RAK" | "FUJ";
type Address = {
  street: string;          // required
  building?: string; additional?: string;
  city: string;            // required
  emirate?: Emirate;       // required when country == "AE"
  region?: string;         // state/province, required when country != "AE" (PINT AE needs a subdivision)
  po_box?: string; postal_code?: string;
  country: string;         // ISO 3166-1 alpha-2, default "AE"
};
type LegalIdType = "TL" | "EID" | "PAS" | "CD"; // trade licence, Emirates ID, passport, Cabinet decision

type CompanyProfile = {
  legal_name: string;              // 2..200, required
  legal_name_ar?: string;
  trade_name?: string;
  legal_form: "llc" | "sole_establishment" | "civil_company" | "free_zone_company" |
              "free_zone_establishment" | "branch" | "pjsc" | "private_jsc" | "partnership" | "other";
  legal_id_type: LegalIdType;      // default "TL"
  legal_id: string;                // trade licence number etc., required
  legal_id_authority?: string;     // required when legal_id_type == "TL" (e.g. "Dubai DET", "DMCC")
  passport_country?: string;       // ISO alpha-2, required when legal_id_type == "PAS"
  licence_expiry?: string;         // date
  vat_registered: boolean;
  trn?: string;                    // 15 digits, ^1\d{12}03$ — required when vat_registered
  tin?: string;                    // 10 digits ^1\d{9}$ — defaults to the first 10 digits of trn
  ct_trn?: string;                 // corporate tax TRN, 15 digits
  lei?: string;                    // ISO 17442, 20 chars, MOD 97-10 check
  duns?: string;                   // 9 digits (format only, no checksum since 2006)
  address: Address;
  phone?: string;                  // E.164, e.g. +97143001234
  email?: string;
  website?: string;                // https URL
  invoice_prefix: string;          // default "INV-"
  credit_note_prefix: string;      // default "CN-"
  payment_terms_days: number;      // 0..365, default 30
  bank?: { bank_name?: string; account_name?: string; iban?: string; swift?: string }; // iban: ISO 13616 mod-97
  invoice_footer?: string;
  brand_color?: string;            // #rrggbb
};

type Company = { id: string; role: Role; key_version: number; created_at: string; profile: CompanyProfile };
```

## Validation codes

Field errors use these codes: `required`, `too_short`, `too_long`, `invalid`, `invalid_email`,
`invalid_phone`, `invalid_url`, `invalid_trn`, `invalid_tin`, `invalid_lei`, `invalid_duns`,
`invalid_iban`, `invalid_date`, `invalid_decimal`, `out_of_range`, `invalid_image`, `image_too_large`.

## Customers

`GET|POST /api/companies/:cid/customers`, `GET|PUT|DELETE /api/companies/:cid/customers/:id`.

```ts
type Customer = {
  id: string; created_at: string; updated_at: string;
  kind: "business" | "government" | "individual";
  name: string;                    // display / trade name, required
  legal_name?: string;             // required for business and government
  legal_name_ar?: string;
  trn?: string;                    // ^1\d{12}03$
  tin?: string;                    // ^1\d{9}$, defaults from trn
  legal_id_type?: LegalIdType; legal_id?: string; legal_id_authority?: string; passport_country?: string;
  peppol_endpoint?: string;        // override, e.g. "9900000099" (export, buyer not on Peppol). Defaults to tin.
  email?: string; phone?: string;
  address: Address;
  notes?: string;
};
```

## Invoices and credit notes

```ts
type TaxCategory = "S" | "Z" | "E" | "O" | "AE"; // standard 5%, zero, exempt, out of scope, reverse charge
type ItemType = "G" | "S" | "B";                 // goods, services, both

type Line = {
  description: string;             // required
  name?: string;                   // defaults to description
  item_type: ItemType;
  hs_code?: string;                // required for G and B
  quantity: string;                // > 0, max 4 decimals
  unit_code: string;               // UN/ECE Rec 20: H87 piece, C62 unit, HUR hour, DAY, MON, KGM, MTR, LTR, E48 service
  unit_price: string;              // >= 0, max 4 decimals
  discount_percent?: string;       // 0..100
  tax_category: TaxCategory;       // rate is implied: S and AE → 5, Z → 0, E and O → none
  exemption_code?: "DL8.46.1" | "DL8.46.2" | "DL8.46.3" | "DL8.46.4"; // required for E
  rc_goods_type?: string;          // required for AE: DL8.48.3.1|DL8.48.3.2|DL8.48.3.3|DL8.48.8.1|DL8.48.8.2|DL8.48.8.3
  gtin?: string;                   // required for AE (Peppol scheme 0160)
};

type Payment = { id: string; date: string; amount: string; method: string; reference?: string;
                 online?: boolean;          // recorded from a Stripe payment link
                 applied_with?: string };   // credit applied between an invoice and a credit note: the other document's id
// On an invoice, entries are money received, or credit applied from a credit note.
// On a credit note, entries are refunds paid back to the customer, or credit applied to an invoice;
// `totals.due` is the credit left and `payment_status` is `unpaid` (open credit), `partial` or `paid` (used).

type Totals = {
  line_total: string; tax_exclusive: string; tax_total: string; tax_inclusive: string;
  paid: string; due: string;
  breakdown: { category: TaxCategory; rate: string | null; taxable: string; tax: string }[];
  tax_total_aed: string; tax_inclusive_aed: string;     // equal to the above when currency == AED
  lines: { net: string; tax: string; net_aed: string; tax_aed: string }[];
};

type Invoice = {
  id: string;
  kind: "invoice" | "credit_note";
  status: "draft" | "issued";
  payment_status: "unpaid" | "partial" | "paid";         // credit notes are always "paid"
  number: string | null;          // assigned on issue
  uuid: string | null;            // BTAE-07, assigned on issue
  type_code: string | null;       // 380, 480, 381 or 81 — assigned on issue
  customer_id: string;
  customer: Customer | null;      // snapshot frozen on issue; live record for drafts
  issue_date: string; due_date?: string; supply_date?: string; // supply_date must be before issue_date
  currency: string;               // ISO 4217, default "AED"
  exchange_rate?: string;         // to AED, max 6 decimals, required when currency != AED
  transaction_flags: string;      // BTAE-02, 8 chars of 0/1, default "00000000"
  purchase_order?: string; buyer_reference?: string;
  period_start?: string; period_end?: string;            // required for summary invoices (flag 4)
  payment_means: "10" | "30" | "42" | "48" | "49" | "54" | "55"; // cash, credit transfer, bank account, card, direct debit, credit card, debit card
  credit_note?: { original_invoice_id?: string; original_number?: string; original_issue_date?: string;
                  reason_code: "DL8.61.1.A" | "DL8.61.1.B" | "DL8.61.1.C" | "DL8.61.1.D" | "DL8.61.1.E" | "VD";
                  reason?: string };
  lines: Line[];
  notes?: string; terms?: string;
  payments: Payment[];
  totals: Totals;
  einvoice: { status: "not_sent" | "submitted" | "accepted" | "rejected" | "failed";
              asp_ref?: string; message?: string; updated_at?: string };
  b2c: boolean;                   // sold to a consumer (an individual without TRN, TIN or Peppol endpoint, not a
                                  // deemed supply): a simplified tax invoice, never an e-invoice (E-INVOICING.md
                                  // "Sales to consumers"); frozen on issue, on a draft what issuing would make it
  imported_cutover: string | null; // set only by a move from another app (MIGRATION.md): not e-invoiced, not in VAT
  created_at: string; updated_at: string; issued_at?: string;
};

type InvoiceSummary = Pick<Invoice, "id" | "kind" | "status" | "payment_status" | "number" |
  "issue_date" | "due_date" | "currency" | "customer_id"> & { customer_name: string; total: string; due: string;
  total_aed: string; einvoice_status: string; overdue: boolean };
```

Credit-note reasons (Art. 61(1) of the VAT Decree-Law): `A` supply cancelled, `B` tax treatment
changed, `C` consideration altered, `D` goods or services returned, `E` tax charged in error,
`VD` volume discount (no original invoice needed).

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/invoices?kind=invoice\|credit_note` | – | `[InvoiceSummary]` newest first |
| POST | `/api/companies/:cid/invoices` | `InvoiceInput` | `201 Invoice` (draft) |
| GET | `/api/companies/:cid/invoices/:id` | – | `Invoice` |
| PUT | `/api/companies/:cid/invoices/:id` | `InvoiceInput` | `Invoice` (drafts only) |
| DELETE | `/api/companies/:cid/invoices/:id` | – | `204` (drafts only) |
| POST | `/api/companies/:cid/invoices/:id/issue` | – | `Invoice` (422 lists PINT AE problems). A credit note with `original_invoice_id` is applied at once to what is still due on that invoice |
| POST | `/api/companies/:cid/invoices/:id/credit-note` | – | `201 Invoice` (draft credit note copied from an issued invoice; the assistant and plugins use `create_credit_note_draft`, which can also take lines and a reason) |
| POST | `/api/companies/:cid/invoices/:id/payments` | `{date, amount, method, reference?}` | `Invoice` (a payment on an invoice; a refund on a credit note; up to `due`) |
| POST | `/api/companies/:cid/invoices/:id/apply-credit` | `{invoice_id?, amount?, date?}` | `Invoice` (the credit note): applies credit left to an issued invoice of the same customer, currency and exchange rate, no money moves (`409 exchange_rate_mismatch` for another rate: record a refund and a payment instead). Defaults: the corrected invoice, the most both allow, today |
| DELETE | `/api/companies/:cid/invoices/:id/payments/:pid` | – | `Invoice` (applied credit is removed from both documents) |
| GET | `/api/companies/:cid/invoices/:id/xml` | – | `application/xml` PINT AE UBL 2.1 (issued only); `409 not_einvoice` for a B2C document |
| GET | `/api/companies/:cid/invoices/:id/pdf` | – | `application/pdf` copy (drafts marked DRAFT); quotes: `/quotes/:id/pdf` ([SALES.md](SALES.md#pdf-copies)) |
| POST | `/api/companies/:cid/invoices/:id/submit` | – | `Invoice` (sends XML to the configured ASP); `409 imported` for documents brought over from another app, `409 not_einvoice` for a B2C document (`b2c`) |
| POST | `/api/companies/:cid/invoices/:id/refresh` | – | `Invoice` (polls the ASP for status) |

`InvoiceInput` is the editable subset: `kind, customer_id, issue_date, due_date?, supply_date?,
currency, exchange_rate?, transaction_flags, purchase_order?, buyer_reference?, period_start?,
period_end?, payment_means, credit_note?, lines, notes?, terms?`.

### Totals algorithm (the client mirrors it for live previews; the server is authoritative)

Rounding is half away from zero to 2 decimals (`round2`).

1. `gross = round2(quantity × unit_price)`, `discount = round2(gross × discount_percent / 100)`, `net = gross − discount`.
2. `line tax = round2(net × rate / 100)` where rate is 5 for `S`, otherwise 0 (reverse charge `AE` shows 0 VAT; the buyer accounts for it).
3. Breakdown: group lines by (category, rate); `taxable = Σ net`; `tax = round2(taxable × rate / 100)`.
4. `line_total = tax_exclusive = Σ net`, `tax_total = Σ breakdown.tax`, `tax_inclusive = tax_exclusive + tax_total`.
5. `paid = Σ payments`, `due = max(tax_inclusive − paid, 0)`.
6. AED values: `x_aed = round2(x × exchange_rate)` (rate 1 for AED).

## E-invoicing settings

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/einvoicing` | – | `{provider, endpoint_url?, has_api_key}` |
| PUT | `/api/companies/:cid/einvoicing` | `{provider, endpoint_url?, api_key?}` | same as GET |

`provider` is `"none"`, `"sandbox"` (built-in simulator that accepts valid documents) or `"http"`
(generic connector, see `docs/E-INVOICING.md`). `api_key` is write-only; omit it to keep the stored key.

## Company email server (SMTP)

Owners and admins only (403 otherwise); API tokens are refused. Rules: `docs/SECURITY-MODEL.md`.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/smtp` | – | `SmtpOut` |
| PUT | `/api/companies/:cid/smtp` | `SmtpIn` | `SmtpOut`; 422 field errors |
| DELETE | `/api/companies/:cid/smtp` | – | 204: company mail goes through the instance server again |
| POST | `/api/companies/:cid/smtp/test` | – | `{ok: true, to}` (the caller's email); 409 `smtp_not_configured`; 502 `smtp_connect_failed` \| `smtp_tls_failed` \| `smtp_auth_failed` \| `smtp_rejected`; 429 after 5 per 10 minutes |

```ts
type SmtpIn = {
  host: string;                 // name or IP; must resolve to a public address
  port: 25 | 465 | 587 | 2525;
  security: "starttls" | "tls"; // STARTTLS required, or implicit TLS; no plaintext option
  username?: string;            // both empty: no sign-in
  password?: string;            // write-only; empty or absent keeps the stored one
  from_email: string;
  from_name?: string;           // empty: the company name on documents
  reply_to?: string;            // empty: the company email
};
type SmtpOut = { configured: false } | ({ configured: true; has_password: boolean } & Omit<SmtpIn, "password">);
```

Field errors: `host` `invalid` \| `private_address` \| `unresolved`, `port` `invalid`, `security` `invalid`,
`from_email`/`reply_to` `invalid_email`, `password` `required` (a username without a stored password).
When configured, documents to customers, payment reminders, purchase orders, review requests and team
notifications go through it, and `email_enabled` on sales cards and settings is true even without
`SMTP_URL`.

## Team and keys

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/members` | – | `{members: [Member], invitations: [Invitation]}` |
| POST | `/api/companies/:cid/invitations` | `{email, role}` | `201 {invitation, token}` |
| DELETE | `/api/companies/:cid/invitations/:id` | – | `204` |
| POST | `/api/invitations/preview` | `{token}` | `{company_name, email, role, invited_by, expires_at}` (no auth) |
| POST | `/api/invitations/accept` | `{token}` | `{company_id}` (signed; the user's email must match) |
| DELETE | `/api/companies/:cid/members/:uid` | – | `204` (revokes access **and rotates the company key**) |
| POST | `/api/companies/:cid/members/:uid/regrant` | – | `204` |
| POST | `/api/companies/:cid/rotate-key` | – | `{key_version}` |
| POST | `/api/companies/:cid/recovery-key` | `{password}` | `{recovery_key}` (old one stops working) |
| GET | `/api/companies/:cid/audit` | – | `[{id, at, actor, action, ip, details}]`: the 100 most recent entries, newest first; the client pages them 10 / 25 / 50 per page |

```ts
type Member = { user_id: string; name: string; email: string; role: Role; joined_at: string; has_key: boolean };
type Invitation = { id: string; email: string; role: Role; invited_by: string; expires_at: string };
```

The invite link is `{origin}/invite#{token}`. The token sits in the URL fragment so it never
reaches server logs or `Referer` headers. Invitations expire after 7 days and are invalidated by
key rotation.

## Dashboard and reports

`GET /api/companies/:cid/dashboard` → (all amounts in AED)

```ts
{ receivable: string; overdue: string; overdue_count: number; draft_count: number;
  revenue_month: string; vat_month: string; revenue_year: string; expenses_month: string;
  monthly: { month: "2026-01"; revenue: string; vat: string; expenses: string }[]; // last 12 months, oldest first
  aging: { current: string; days_1_30: string; days_31_60: string; days_61_plus: string }; // outstanding by days past due
  top_customers: { id: string; name: string; revenue: string }[];  // up to 4, by revenue this calendar year
  recent: InvoiceSummary[];                                        // 5 newest invoices and credit notes
  recent_expenses: { id: string; date: string; supplier_name: string; category: string; total: string }[] } // 5 newest
```

Revenue and expenses are net of VAT. The `aging` buckets add up to `receivable`.

`GET /api/companies/:cid/reports/vat?from=YYYY-MM-DD&to=YYYY-MM-DD` → output VAT helper for VAT 201

```ts
{ from: string; to: string; emirate: Emirate;
  rows: { category: TaxCategory; rate: string | null; taxable_aed: string; tax_aed: string; documents: number }[];
  totals: { taxable_aed: string; tax_aed: string };
  boxes: { box1_standard: { taxable: string; vat: string }; box4_zero: string; box5_exempt: string;
           out_of_scope: string; reverse_charge: string } }
```

Issued invoices minus issued credit notes, by issue date.

## Misc

`GET /api/health` → `{ "ok": true, "version": "x.y.z" }` (no auth).

---

# Email, expenses, tax filings, AI

## Instance features

`GET /api/health` → `{ ok, version, email: boolean, residency }`. `email` is `true` when SMTP is configured;
the UI shows "Forgot password?" only then. `GET /api/me` also returns `features: { email: boolean }`.

`residency` = `{ mode: "off" | "ae", services: { anthropic, openai, xai, google, qwen, deepseek, stripe, gleif: boolean } }`:
in `ae` mode a service is `true` only when its host is in `RESIDENCY_ALLOWED_HOSTS`; the UI disables the
others. Saving a provider that is not allowed (AI, voice, Stripe, an ASP or filing endpoint) fails with
`422` and the field error `residency_blocked`; calling one fails with `403 residency_blocked`.

## Password reset by email

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/auth/forgot` | `{email}` | `204` always (no account enumeration; rate limited) |
| POST | `/api/auth/reset` | `{token, new_password, device_key, fingerprint}` | `200 {user}` + cookie |

The email contains `{PUBLIC_URL}/reset#{token}` (valid 1 hour, single use). Because company keys are
sealed to the old key pair, a reset **does not restore data access**: every membership becomes
`has_key: false` until an owner/admin uses *Restore access* (owners and admins are emailed). Owners can
instead use `/recover` with the recovery key. TOTP and passkeys are switched off by a reset, and the
new session is restricted until a new second factor is enrolled.

Invitations: `POST /api/companies/:cid/invitations` now also returns `emailed: boolean` (the link is
emailed to the invitee when SMTP is configured; it is still returned for copying).

## Expenses (purchases, input VAT)

```ts
type ExpenseTreatment =
  | "standard"        // 5% VAT charged by a UAE supplier on a tax invoice → box 9
  | "zero" | "exempt" | "out_of_scope"   // no input VAT
  | "reverse_charge"  // imported services or domestic reverse-charge goods: self-assessed → boxes 3 and 10
  | "import_goods";   // goods imported through customs → boxes 6 and 10
type ExpenseCategory = "cost_of_sales" | "rent" | "utilities" | "salaries" | "travel" | "entertainment" |
  "vehicles" | "professional_fees" | "software" | "marketing" | "office" | "bank_charges" | "other";

type ExpenseInput = {
  date: string;                 // tax invoice date (decides the VAT period)
  supplier_name: string;        // required
  supplier_trn?: string;        // ^1\d{12}03$; needed to recover standard-rated VAT
  supplier_country: string;     // ISO alpha-2, default "AE"
  document_number?: string;
  description: string;         // required
  category: ExpenseCategory;
  currency: string;             // default "AED"
  exchange_rate?: string;       // required when currency != AED
  net_amount: string;           // excl. VAT, >= 0
  vat_amount: string;           // charged (standard) or self-assessed (reverse_charge/import_goods); 0 otherwise
  treatment: ExpenseTreatment;
  recoverable_percent: string;  // 0..100, default 100. Suggest 0 for entertainment and vehicles (blocked input tax)
  notes?: string;
  credit_note?: boolean;        // a supplier credit note: amounts as printed, every total counts negative
};
type Expense = ExpenseInput & {
  id: string; created_at: string; updated_at: string; has_attachment: boolean; attachment_type?: string;
  totals: { net_aed: string; vat_aed: string; recoverable_vat_aed: string; total_aed: string };
  locked: boolean;              // inside a filed VAT period: read-only
  imported_cutover: string | null; // brought over from another app (MIGRATION.md): no input VAT, posts only payments after it
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/expenses?from=&to=` | – | `[Expense]` newest first |
| POST | `/api/companies/:cid/expenses` | `ExpenseInput` | `201 Expense` |
| GET / PUT / DELETE | `/api/companies/:cid/expenses/:id` | `ExpenseInput` | `Expense` / `204` |
| PUT | `/api/companies/:cid/expenses/:id/attachment` | `{file: dataUrl \| null}` | `204` (png, jpeg, webp, pdf; max 5 MiB) |
| GET | `/api/companies/:cid/expenses/:id/attachment` | – | file bytes |
| POST | `/api/companies/:cid/expenses/extract` | `{file: dataUrl}` | `{suggestion: Partial<ExpenseInput>, confidence: "high"\|"medium"\|"low", notes?: string}` |

`extract` sends the image/PDF to the company's AI provider and returns a **suggestion only** (nothing is
saved). PDFs are supported with Anthropic, OpenAI and Google; xAI, Qwen and DeepSeek accept images only (DeepSeek reads them with `deepseek-flash`, whatever model is set) (`422 fields.file = unsupported_for_provider`).
`409 ai_not_configured` when AI is off.

Writes whose date falls inside a **filed** VAT period are refused with `409 period_locked`. This applies to
expenses, and to issuing invoices whose tax date (`supply_date` or `issue_date`) is in such a period.

## Tax settings (compliance calendar)

Stored **unencrypted** (dates only) so reminders can be scheduled without anyone logged in.

```ts
type TaxSettings = {
  configured: boolean;            // false until saved once
  vat_period_months: 1 | 3;       // from the FTA VAT registration certificate
  vat_first_period_start: string; // first day of any VAT period (fixes the FTA "stagger"), e.g. "2026-02-01"
  ct_year_end_month: number;      // 1..12, financial year ends on the last day of this month
  reminders: boolean;             // email reminders to owners, admins and accountants
};
```

`GET /api/companies/:cid/tax-settings`, `PUT` (admin+) with the same shape minus `configured`.

Filing integrator (encrypted; api_key write-only), `GET/PUT /api/companies/:cid/filing-provider`:
`{ provider: "manual" | "http" | "plugin:<install id>", endpoint_url?, api_key?, has_api_key }`.
`manual` = export and file on EmaraTax yourself. `http` = bridge to an FTA-approved tax integrator (see
`docs/TAX-FILING.md`). `plugin:<install id>` = a filing plugin granted `tax.file` ([PLUGINS.md](PLUGINS.md)):
*Submit* calls its `filing_submit`; opening a `submitted` return asks its `filing_status`.

## Filings (VAT returns and Corporate Tax)

Periods are derived from the tax settings. `start` in URLs is the period start date `YYYY-MM-DD`.

```ts
type FilingStatus = "open" | "in_review" | "approved" | "submitted" | "filed";
type FilingSummary = {
  kind: "vat" | "ct"; period_start: string; period_end: string; due_date: string;
  status: FilingStatus; days_left: number;      // negative when overdue
  state: "upcoming" | "current" | "due" | "overdue" | "done";
};
// GET /api/companies/:cid/filings
type FilingsOverview = { configured: boolean; vat: FilingSummary[]; ct: FilingSummary[];
  notices: { code: "vat_credit_refund_deadline" | "einvoicing_asp_deadline" | "einvoicing_golive"; date: string }[] };
// vat: the current period plus the previous 4; ct: the current financial year plus the previous 1. Newest first.

type ChecklistItem = { item: string; confirmed_by?: string; confirmed_at?: string; note?: string };
type AiFinding = { severity: "info" | "warning" | "error"; title: string; detail: string };

type VatBox = { box: "1a"|"1b"|"1c"|"1d"|"1e"|"1f"|"1g"|"2"|"3"|"4"|"5"|"6"|"7"|"8"|"9"|"10"|"11"|"12"|"13"|"14";
                amount: string | null; vat: string | null; adjustment: string | null };
type Filing = {
  kind: "vat" | "ct"; period_start: string; period_end: string; due_date: string; status: FilingStatus;
  checklist: ChecklistItem[];       // VAT items: sales_complete, purchases_complete, imports_reverse_charge,
                                    //   adjustments_reviewed, figures_reconciled
                                    // CT items: revenue_complete, expenses_complete, adjustments_reviewed,
                                    //   sbr_decision, financials_ready
  checks: { code: string; severity: "info" | "warning" | "error"; count: number; refs: string[] }[]; // deterministic data checks
  adjustments: Record<string, string>; // VAT: keys = box ids ("1b", "9", …); CT: see ct.adjustments
  notes?: string;
  ai_review?: { provider: string; model: string; at: string; findings: AiFinding[] };
  approved?: { by: string; at: string };
  changed_since_approval: boolean;     // live figures differ from the approved snapshot
  filing?: { reference?: string; filed_at?: string; paid_at?: string; via: "manual" | "integrator"; message?: string };
  vat?: {
    emirate: string;                   // box 1x used for standard-rated sales
    boxes: VatBox[];                   // EmaraTax VAT 201 layout, AED, adjustments applied
    payable: string;                   // box 14 (negative = refundable)
    refund_requested: boolean;         // box 15, only meaningful when payable < 0
    documents: { invoices: number; credit_notes: number; expenses: number };
    reverse_charge_sales: string;      // informational: domestic reverse-charge supplies you made
  };
  ct?: {
    revenue: string; expenses: string; non_recoverable_vat: string; accounting_profit: string;
    adjustments: { entertainment_addback: string; exempt_income: string; other_addbacks: string;
                   other_deductions: string; tax_losses_used: string };
    sbr_eligible: boolean; sbr_elected: boolean;  // Small Business Relief (revenue <= AED 3M)
    taxable_income: string; zero_rate_band: string; tax_due: string;
  };
};
```

Check codes: `drafts_in_period`, `expense_missing_trn`, `expense_vat_mismatch`, `blocked_input_claimed`,
`customer_missing_trn`, `einvoice_not_sent`, `foreign_currency_without_rate`.

| Method | Path | Body | Who | Effect |
| ------ | ---- | ---- | --- | ------ |
| GET | `/api/companies/:cid/filings/:kind/:start` | – | all | live figures (or the approved snapshot plus `changed_since_approval`) |
| PUT | `…/:kind/:start` | `{adjustments, notes?, sbr_elected?, refund_requested?}` | accountant+ | status `open`/`in_review` only. Editable VAT adjustments: 1a–1g (≤ 0: bad debt relief etc.), 7, 9, 10 (any sign); the totals 8 and 11 are computed (`422 adjustments.8: invalid`). Boxes 2 and 6 are prefilled by the FTA on EmaraTax; our figures are estimates for reconciliation. |
| POST | `…/:kind/:start/request-review` | – | accountant+ | status → `in_review`; emails owners, admins and accountants asking them to confirm the checklist |
| POST | `…/:kind/:start/confirm` | `{item, note?, confirmed: boolean}` | accountant+ | ticks or unticks a checklist item |
| POST | `…/:kind/:start/ai-review` | – | accountant+ | runs the AI reviewer, stores `ai_review` (not on a `filed` return: `409 conflict`) |
| POST | `…/:kind/:start/approve` | – | admin+ | every checklist item confirmed → freezes a snapshot, status `approved` |
| POST | `…/:kind/:start/reopen` | – | admin+ | back to `open` (not after `filed`) |
| POST | `…/:kind/:start/submit` | – | admin+ | `approved` → sends to the integrator (`http`) → `submitted`/`filed`; `manual` → `409` |
| POST | `…/:kind/:start/mark-filed` | `{reference, filed_at, paid_at?}` | admin+ | `approved`/`submitted` → `filed`; locks the VAT period |
| GET | `…/:kind/:start/export?format=json\|csv` | – | all | EmaraTax-ready figures (file download) |

Every change is written only over the filing as the request read it: a request that raced another
change (a reopen or AI review against marking the return filed) gets `409 filing_changed`; reload and retry.
A `submit` whose return was reopened (and perhaps approved again) while the integrator answered records
nothing and gets `409 filing_changed` too: the answer is about figures that are no longer the approved ones.

## AI assistant settings

AI is switched on per company first: `PUT /api/companies/:cid/ai/enabled` (owner/admin, never a token)
with `{ enabled: true, consent: true }`, where `consent` confirms that they decide to switch AI on and
take responsibility. `{ enabled: false }` revokes every API token and AI connector grant for the company
and rotates the company key. Response: `{ ai_enabled, ai_enabled_by, ai_enabled_at, ai_consent_version }`.
While AI is off every AI feature answers `403 ai_disabled`, a provider (or cloud voice) cannot be
chosen, and no token can reach the company ([INTEGRATIONS.md](INTEGRATIONS.md#ai-is-switched-on-per-company)).

`GET/PUT /api/companies/:cid/ai` (PUT admin+):
`{ provider: "none" | "anthropic" | "openai" | "xai" | "google" | "qwen" | "deepseek", model: string, api_key?: string, has_api_key: boolean, consent: boolean, catalog, voice }`,
plus the switch fields above.
Default models are the economy tier of `catalog`: `anthropic` → `claude-haiku-5-5`, `openai` → `gpt-6-luna`,
`xai` → `grok-4.3`, `google` → `gemini-3.5-flash-lite`, `qwen` → `qwen3.8-flash`, `deepseek` → `deepseek-flash` (any other id can be set).
Qwen and DeepSeek are called through OpenAI-compatible chat completions at `AI_QWEN_URL` / `AI_DEEPSEEK_URL`.
Check where a provider processes data before consenting: DeepSeek's privacy policy places processing in the
People's Republic of China, and Qwen Cloud keys belong to the region they were created in. Google is called through
`generateContent` (`x-goog-api-key`), which keeps no conversation state on Google's side.
`consent: true` is required to enable a provider: it acknowledges that the documents being analysed
(a receipt, or a period's figures and document list) are sent, decrypted, to that provider. Every
call is written to the audit log (`ai.request`).

`key_alert` is `null`, or `{ kind: "key_rejected" | "no_credit", at }` after the provider refused the
company key. It stays until the key passes a check or is replaced. The first refusal of each kind
(`ai.key_rejected`, `ai.no_credit` in the audit log) emails the company's owners and admins once; repeated
failures do not.

`POST /api/companies/:cid/ai/check` (admin+, AI on, signed-in session only: not API tokens) with `{ provider, model?, api_key? }` checks a key with
the provider using a one-output-token request (a fraction of a cent). Without `api_key` it checks the stored
key of that provider (`422 api_key: required` when there is none), with the stored model unless `model` is given. Response `200`:
`{ ok: true, model, balance: { currency, amount, available } | null }` (the balance comes from DeepSeek only)
or `{ ok: false, problem: "key_rejected" | "no_credit" | "error", message }` (a key without permission for the
model is an `error` with our own message, never the provider's, which can quote the key). A failed check raises no alert;
a passing check of the stored key clears `key_alert`. Limited to 30 checks per company per hour.

---

# Trash, document inbox, import/export

## Trash (mandatory recycle bin)

Deleting a customer, a draft invoice, an expense, a document or a CRM record (deal, note, task,
contract) **moves it to the trash**. It can be
restored for 30 days; after that it is purged automatically (hourly job). There is no "delete forever":
the 30 days always apply. Trashed records disappear from lists, reports and tax figures.

```ts
type TrashItem = { type: "customer" | "invoice" | "expense" | "document" | "deal" | "note" | "task" | "contract";
                   id: string; label: string;
                   deleted_at: string; deleted_by: string | null; purge_at: string };
```

| Method | Path | Response |
| ------ | ---- | -------- |
| GET | `/api/companies/:cid/trash` | `TrashItem[]` newest first |
| POST | `/api/companies/:cid/trash/:type/:id/restore` | `204` (accountant+; `409 period_locked` for an expense dated in a filed VAT period) |

## Document inbox (receipts, invoices, PDFs → expenses)

```ts
type DocumentItem = {
  id: string; status: "new" | "parsed" | "failed" | "converted";
  filename: string; mime: string; size: number; uploaded_by: string; created_at: string;
  parsed?: { suggestion: Partial<ExpenseInput>; confidence: "high" | "medium" | "low"; notes?: string; at: string };
  error?: string;           // last parse error
  expense_id?: string;      // set when converted
};
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/documents` | – | `DocumentItem[]` newest first |
| POST | `/api/companies/:cid/documents` | `{filename, file: dataUrl}` | `201 DocumentItem` (png, jpeg, webp, pdf; max 5 MiB; accountant+) |
| GET | `/api/companies/:cid/documents/:id` | – | `DocumentItem` |
| GET | `/api/companies/:cid/documents/:id/file` | – | file bytes |
| POST | `/api/companies/:cid/documents/:id/parse` | – | `DocumentItem` (AI; `409 ai_not_configured`; on AI failure the item has `status: "failed"` and `error`) |
| PUT | `/api/companies/:cid/documents/:id/parsed` | `{raw, engine: "ocr" \| "gemini-nano"}` | `DocumentItem`: stores a result read **on the user's device**; `raw` has the same shape as the AI output and is re-validated |
| POST | `/api/companies/:cid/documents/:id/convert` | `{expense: ExpenseInput}` | `{document, expense}`: creates the expense with this file as its attachment; the expense and the converted mark commit together, so a second conversion gets `409 conflict` and creates nothing |
| DELETE | `/api/companies/:cid/documents/:id` | – | `204` (to trash) |

## Import and export

| Method | Path | Body | Who | Response |
| ------ | ---- | ---- | --- | -------- |
| POST | `/api/companies/:cid/export` | `{password}` | admin+ | JSON backup download (`format: "fiscenvo/backup"`, `version: 1`): profile, tax settings, customers, invoices (with snapshots), expenses. Files (logo, receipts) are not included. |
| GET | `/api/companies/:cid/export/customers.csv` \| `invoices.csv` \| `expenses.csv` | – | accountant+ | CSV download (UTF-8 with BOM for Excel) |
| POST | `/api/companies/:cid/import/customers` | `{rows: CustomerInput[], dry_run?: boolean}` | accountant+ | `ImportResult` |
| POST | `/api/companies/:cid/import/expenses` | `{rows: ExpenseInput[], dry_run?: boolean}` | accountant+ | `ImportResult`. With expense approvals on, rows follow the same rule as a manual entry: they may be created `pending` (out of the books until approved) |
| POST | `/api/companies/:cid/import/backup` | `{backup: object, dry_run?: boolean}` | admin+ | `ImportResult` (customers, invoices, expenses). Pending and rejected expenses stay so; applied credit and credit notes keep pointing at their (restored or already present) documents |

```ts
type ImportResult = {
  dry_run: boolean;
  created: { customers?: number; invoices?: number; expenses?: number };
  skipped: number;                                        // duplicates: same TRN or name (customers); same supplier + document number + date (expenses); same number (invoices)
  errors: { section?: string; row: number; fields: Record<string, string> }[];  // row = 0-based index into `rows`; rows with errors are not created
};
```

Up to 5,000 rows per request. CSV files from other apps (Zoho Books, QuickBooks, Xero, any spreadsheet)
are parsed **in the browser**, mapped to these inputs and sent as rows. The server validates every row
exactly like a manual entry. Imported issued invoices keep their numbers, and the numbering sequence
continues after the highest imported number.

### Moving from another app (owner/admin, session only)

A whole company at a cut-over date: chart of accounts, opening balances, customers, items, open
documents and an archive of settled ones ([MIGRATION.md](MIGRATION.md)). API tokens and messenger
sessions get `403`.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/migrate` | – | `{sources: {zoho, qbo, xero, tally}: boolean, zoho_dcs: string[], redirect_uri, current: {id, source, status} \| null, archived: number}` |
| POST | `/api/companies/:cid/migrate` | `{source: "zoho"\|"qbo"\|"xero"\|"tally", cutover, zoho_dc?, sandbox?}` | `{id, authorize_url}` (`null` for Tally). Replaces an earlier unfinished move. `422` `source: not_configured`, `cutover: in_future`; 20 per company per hour |
| POST | `…/migrate/:id/callback` | `{state, code?, error?, realm_id?, accounts_server?}` | `{id, status: "fetching"}`; reading continues in the background. `409 invalid_state` (wrong, used or expired state, another user), `409 access_denied`, `502 source_error` |
| POST | `…/migrate/:id/tally` | `{xml}` | `MoveStatus`; `422 xml: invalid` |
| GET / DELETE | `…/migrate/:id` | – | `MoveStatus` / `204` |
| POST | `…/migrate/:id/import` | `{dry_run?, accounts?: {source_id: code \| "new"}, taxes?: {label: "S"\|"Z"\|"E"\|"O"}}` | dry run: `{dry_run: true, report}`; otherwise `{dry_run: false, result: counts}`; `409 cannot_import` while the report has blocking problems, `409 not_ready` before the data is read |
| GET | `/api/companies/:cid/archive?q=&from=&to=` | – | Settled documents from the old app, newest first, up to 200: `[{id, source, kind, number, date, contact, currency, total, tax, balance, status, lines}]` |

```ts
type MoveStatus = {
  id: string; source: string; cutover: string;
  status: "connecting" | "upload" | "fetching" | "ready" | "done" | "failed";
  error: string | null; connected: boolean;              // connected: tokens are held right now
  result: Counts | null;                                 // after the import
  report?: Report;                                       // when ready: the dry run with the suggested mapping
};
type Report = {
  organisation: string; cutover: string;
  accounts: { id: string; code: string | null; name: string; kind: string; balance: string; suggested: string; target: string }[];
  taxes: { label: string; rate: string; suggested: string; target: string }[];
  chart: { code: string; name: string; type: string }[];  // targets to choose from
  counts: Counts;
  checks: { debits: string; credits: string;
            receivables: { trial_balance: string; documents: string }; payables: { trial_balance: string; documents: string } };
  problems: { code: string; [k: string]: unknown }[];     // warnings
  blocking: string[];                                     // must be fixed before importing
};
type Counts = { accounts_new: number; journal_lines: number; customers_new: number; items_new: number;
  invoices: { count: number; amount: string }; credit_notes: …; bills: …; vendor_credits: …;
  archived: number; after_cutover: number; skipped: number; already_imported: number };
```

---

# Online payments, AI agent

## Online payments (Stripe)

Customers pay an issued invoice by card, Apple Pay or Google Pay through a Stripe-hosted payment link.
Paid sessions are recorded on the invoice **automatically** whenever a member opens the invoice, the
invoice list or the dashboard. No webhooks are needed: the Stripe key is encrypted with the company key,
so it can only be used inside a member's session.

`GET/PUT /api/companies/:cid/payment-settings` (PUT admin+):
`{ provider: "none" | "stripe", secret_key?: string, has_secret_key: boolean, mode: "test" | "live" | null }`.
Use a **restricted key** with write access to Prices and Payment Links and read access to Checkout Sessions.
`mode` is derived from the key prefix (`sk_test_`/`rk_test_` = test).

```ts
type OnlinePayment = {
  provider: "stripe" | `plugin:${string}`; url: string; amount: string; currency: string;
  active: boolean; created_at: string; last_checked_at?: string;
};
// Invoice gains: online_payment?: OnlinePayment
// Payment gains: online?: boolean   (method "54" = card; reference = Stripe payment intent id)
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies/:cid/invoices/:id/payment-link` | `{ provider?: "<plugin install id>" }` (optional; empty or `{}` = Stripe) | `Invoice` with an active `online_payment` for the current amount due (accountant+; issued invoices with `due > 0`; a previous link is first synced, then deactivated, so `409 conflict` when it was already paid). `409 payments_not_configured` when Stripe is not set up; a plugin that is not a runnable payment provider: `422 provider: invalid` or `409 provider_unavailable`. |
| DELETE | `/api/companies/:cid/invoices/:id/payment-link` | – | `Invoice` (link deactivated) |
| POST | `/api/companies/:cid/payments/sync` | – | `{ recorded: number }`: checks every invoice with an active link (the client calls this when it opens the invoice list or the dashboard) |

`GET /api/companies/:cid/invoices/:id` also syncs that invoice's link, at most once a minute. Recording a
manual payment deactivates a link whose amount no longer matches the amount due. A replaced or deactivated
link is still synced for 24 hours (a Checkout session opened on it can still be paid) and until one check
that started after that window succeeds; while such a link cannot be checked, creating a new link fails
with `424 payment_error`. A replaced link Stripe no longer knows (another account or mode since) is no
longer checked: it is written to the audit log as `payments.link_unreadable` for manual reconciliation.
Each Stripe payment is recorded once, by its payment intent id. A payment plugin's link is synced through its
`payment_status` and each payment it reports is recorded once by the provider's reference (never more than is
due: a larger one is written to the audit log as `payments.overpayment_skipped`).

## AI agent (chat)

A floating chat button on every company page opens the assistant. It uses the company's AI provider
(Settings → AI assistant, consent required) and can **read data** and **prepare work**. Each chat
belongs to the user who started it, is encrypted with the company key, and is **deleted automatically
90 days after its last message**.

```ts
type ChatAction = { tool: string; ok: boolean; summary: string; link?: string }; // link: app path, e.g. /c/{cid}/invoices/{id}
type ChatMessage = { role: "user" | "assistant"; text: string; at: string; actions?: ChatAction[] };
type Chat = { id: string; title: string; created_at: string; updated_at: string; expires_at: string;
              provider: string; model: string; messages: ChatMessage[] };
type ChatSummary = Pick<Chat, "id" | "title" | "updated_at" | "expires_at">;
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/chats` | – | `ChatSummary[]` (own chats, newest first) |
| POST | `/api/companies/:cid/chats` | `{message}` | `Chat`: new chat; the agent has answered |
| GET | `/api/companies/:cid/chats/:id` | – | `Chat` |
| POST | `/api/companies/:cid/chats/:id/messages` | `{message}` | `Chat` with the agent's reply appended |
| DELETE | `/api/companies/:cid/chats/:id` | – | `204` |

A message has at most 4,000 characters. Errors: `409 ai_not_configured`, `424 ai_error`, `429 rate_limited`.
Tools available to the agent:
- Read (everyone): search customers, list or open invoices, list expenses, dashboard figures, VAT return
  figures for a period, upcoming tax deadlines.
- Write (accountant and above): create a customer, create a **draft** invoice, create an expense, record a
  payment, create a payment link.

The agent never issues invoices, deletes anything, files returns or changes settings. For those it links
the user to the right page. Replies are plain text with `**bold**` and line breaks.

# Webhooks and the practice view

## Webhooks (owner and admin, browser sessions only)

Events, payloads, signatures and retries: [WEBHOOKS.md](WEBHOOKS.md).

```ts
type WebhookEndpoint = { id: string; url: string; description: string; events: string[]; active: boolean;
                         paused_reason: "failing" | "paused" | null; failures: number; created_at: string };
type WebhookDelivery = { id: string; event_id: string; type: string; state: "pending" | "delivering" | "delivered" | "failed";
                         attempts: number; last_status: number | null; last_error: string | null; duration_ms: number | null;
                         created_at: string; delivered_at: string | null; next_attempt_at: string };
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/companies/:cid/webhooks` | – | `{enabled, events: string[], endpoints: WebhookEndpoint[]}` (`enabled` is false without `WEBHOOK_KEY`) |
| POST | `/api/companies/:cid/webhooks` | `{url, events, description?}` | `201 {endpoint, secret}`: the signing secret, shown only here |
| PUT | `/api/companies/:cid/webhooks/:id` | `{url?, events?, description?, active?}` | `WebhookEndpoint`; `active: true` resumes and clears the failure count |
| DELETE | `/api/companies/:cid/webhooks/:id` | – | `204` |
| GET | `/api/companies/:cid/webhooks/:id/deliveries` | – | `WebhookDelivery[]` (latest 50) |
| POST | `/api/companies/:cid/webhooks/:id/test` | – | `{ok, status, error, duration_ms}`: a `webhook.test` event sent now |
| POST | `/api/companies/:cid/webhooks/:id/deliveries/:did/redeliver` | – | `202`: queued again |

Errors: `409 webhooks_disabled`; `422` with `url`: `invalid_url`, `https_required`, `private_address`,
`unresolved`, `residency_blocked`, `too_many` (20 endpoints per company); `events`: `required`, `invalid`.
API tokens and messengers cannot reach these routes.

### REST hooks (Zapier, Make)

Subscriptions for automation tools ([ZAPIER-MAKE.md](ZAPIER-MAKE.md#rest-hooks-api)): an owner or admin,
through an API token with the `full` scope or a browser session. A subscription is a webhook endpoint
owned by the token that created it and deleted with it.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies/:cid/hooks` | `{target_url, event}` | `201 {id, target_url, event, secret}` |
| DELETE | `/api/companies/:cid/hooks/:id` | – | `204` (a token removes only its own subscriptions) |

Errors as above, with the fields named `target_url` and `event`; `403 insufficient_scope` for `read` and
`write` tokens.

## Practice view

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/practice` | – | `{companies: PracticeRow[], total, truncated}` (first 200 companies) |

```ts
type Due = { period_start: string; due_date: string; days_left: number; status: string; state: string } | null;
type PracticeRow = { id: string; name: string; role: Role; available: boolean; // false: key not granted yet
  ai_enabled?: boolean; receivable?: string; overdue?: string; overdue_count?: number; draft_count?: number;
  tax_configured?: boolean; vat?: Due; ct?: Due; // the next unfiled period of each
  approvals?: number; // expenses waiting for a decision (owners and admins; 0 for others)
  last_bank_import?: string | null };
```

Only the signed-in person's own memberships, each read with their own keys. Browser sessions only
(`403` for API tokens and messengers).
