# Bank feeds and the bank bridge

Bank feeds bring statement lines from a bank into **Bank** by themselves. The lines go through the same
deduplication, rules, AI categorisation and match suggestions as imported statement files
([BANK.md](BANK.md)), so nothing reaches the ledger without the usual review.

Fiscenvo talks to banks through a separately deployed **bank bridge**: a small service that holds the
provider adapters and speaks the vendor-neutral protocol below. Provider adapters are distributed
separately under their own terms; this repository contains only the client side. Without a bridge
the feature is hidden and statement files remain the way to bring lines in.

## Setup

**The company's own bridge (panel).** An owner or admin enters the bridge URL and its token in
**Settings → Services → Bank bridge**; **Test connection** lists the bridge's providers with that token
(`GET /v1/providers`). The URL must be a public https address (checked when saved and on every call,
like e-invoicing endpoints: no private, loopback or link-local addresses, no redirects, unless the
development switch `ALLOW_INSECURE_ASP` is set) and is checked against data residency. The setting is
sealed with the company key (`companies.bridge_enc`, re-sealed by key rotation); the token is
write-only, kept when not entered again only for the same URL. A connection belongs to the bridge that
made it, so the bridge cannot change while the company has connections (`409 bank_feeds_connected`):
disconnect them first. A connection made while the bridge was being changed is not stored and is revoked at the bridge that made it, best effort (`409 bridge_changed`). Changes are audited as `bankfeed.bridge_saved` / `bankfeed.bridge_removed`.

**The operator's bridge (environment)**, the default for companies without their own:

| Variable | Description |
| --- | --- |
| `BANK_BRIDGE_URL` | Base URL of the bridge, e.g. `https://bank-bridge.example.ae`. https unless it runs on this machine. |
| `BANK_BRIDGE_TOKEN` | Bearer token the bridge expects from this server. |

Both or neither. With `DATA_RESIDENCY=ae` the bridge host must be listed in `RESIDENCY_ALLOWED_HOSTS`
([SECURITY-MODEL.md](SECURITY-MODEL.md#data-residency)); keep the bridge in a UAE region too.

## Security model

- **Per company, sealed.** A connection belongs to one company. The bridge's opaque connection string,
  a pending consent step and the account mapping are stored encrypted with the company key
  (`bank_feeds.data`), covered by key rotation. The in-app backup leaves connections out: they are
  live credentials, so a restored company connects again.
- **Credentials pass through once.** When a provider takes credentials, they go to the bridge to
  connect and are not kept afterwards (for a consent redirect, only until it completes). Nothing
  secret is returned to the browser.
- **No server-held keys.** A sync needs the company key, so it runs when a member opens the company
  (connections not synced for six hours) or presses **Sync now**. One sync per connection at a time,
  across instances; loading the bank's accounts and saving the mapping take the same lock, so a sync
  never writes back an older mapping (`409 sync_running` while one runs).
- **Consent redirects** carry a random `state` bound to the company, the user who started it and the
  pending connection; it expires after 15 minutes.
- **Roles.** Owners and admins connect, map accounts and disconnect; accountants sync; everyone else
  sees the status. Only signed-in sessions reach these routes, never API tokens or messenger links.
- **Audit.** `bankfeed.connected`, `bankfeed.disconnected` (both also emailed to owners and admins),
  `bankfeed.synced` (counts only) and `bankfeed.failed` (error code only).

## How a sync works

1. For each mapped account, statements are requested from the last booking date received minus 5 days
   (the first sync: 90 days) to today, following `next_cursor` pages (at most 200 per sync).
   - **Handover.** When an app account is mapped, the feed starts the day after the last line already
     in it (from statement files, for example): earlier lines are neither requested nor imported, as
     their ids differ from the file's and would come in twice. The mapping shows this date as `from`.
   - **Remapping** an account (or unmapping it) forgets its progress; the next sync starts afresh
     with a new handover date.
   - **Page cap.** When the 200 pages run out, the sync keeps the period and the cursor reached and
     reports the account as `incomplete`; the next sync continues from that cursor before the
     checkpoint moves on.
2. Lines become bank lines through the bank module's import path. They are deduplicated on the bridge's
   line `id`, so overlapping periods add nothing twice. Lines in another currency than the app account,
   or without an id, booking date, amount or currency, are skipped and counted.
3. The bank's balance is compared with the app's (opening balance plus lines) and the difference shown.
4. Rules and unambiguous matches run as after a file import.

`consent_expired` or `invalid_credentials` mark the connection **Reconnect needed**; other failures are
recorded and the next sync tries again.

## Protocol v1

JSON over HTTPS. Every call sends `Authorization: Bearer <BANK_BRIDGE_TOKEN>`. Amounts are decimal
strings (signed on statement lines: money in is positive); dates are `YYYY-MM-DD`. `connection` and
`pending` are opaque strings owned by the bridge (it may encrypt them); a `connection` in any response
replaces the stored one.

| Call | Request | Response |
| --- | --- | --- |
| `GET /v1/providers` | – | `{ providers: [{ id, name, country, auth: "credentials" \| "redirect", fields: [{ name, label, secret, required }], features: ["statements", "balances", "verify_iban", "payments", "bill_payments"], sandbox }] }` (`sandbox`: a bank's test environment, whose answers are test data) |
| `POST /v1/connections` | `{ provider, credentials?, redirect_uri?, state? }` | `{ status: "connected", connection }` or `{ status: "redirect", redirect_url, pending }` (`redirect_url` must be `https://`, else `502 bank_unavailable`) |
| `POST /v1/connections/complete` | `{ provider, pending, callback: { …query parameters } }` | `{ status: "connected", connection }` |
| `POST /v1/accounts` | `{ provider, connection }` | `{ accounts: [{ id, name, iban?, currency, type? }], connection? }` |
| `POST /v1/statements` | `{ provider, connection, account, from, to, cursor? }` | `{ lines: [{ id, booking_date, value_date?, amount, currency, description, counterparty?, reference?, balance_after? }], next_cursor?, connection? }` |
| `POST /v1/balances` | `{ provider, connection, account }` | `{ current, available?, currency, as_of, connection? }` |
| `POST /v1/verify_iban` | `{ provider, connection, iban, name? }` | `{ iban, valid, result: "matched" \| "not_matched" \| "unknown", account_title?, bank_name?, bic?, reference?, checked_at, connection? }` |
| `POST /v1/connections/revoke` | `{ provider, connection }` | `{ ok: true }` |

`type` is free text shown when mapping; a bridge that reports a credit card account sends `type: "card"` and its
lines signed like any account's (a purchase negative, a payment to the card positive), and the user maps it to
a credit card account in the app ([BANK.md](BANK.md#credit-cards)). Nothing else changes in the protocol.

For a redirect provider, Fiscenvo sends `redirect_uri` = `PUBLIC_URL/bank-feeds/callback` and a `state`;
the bank's consent page must send the user back there with `state` and its own parameters, which are
passed to `complete` as `callback`.

**Errors.** HTTP 4xx/5xx with `{ error, message, retry_after? }`; `error` is one of `invalid_credentials`,
`consent_expired`, `rate_limited`, `provider_unavailable`, `not_supported`, `invalid_request` (anything
else counts as `provider_unavailable`). The app answers with `bank_invalid_credentials`,
`bank_consent_expired`, `bank_rate_limited`, `bank_unavailable`, `bank_not_supported` or
`bank_invalid_request`, so a bank's answer is never confused with the app's own errors.

## Capabilities

Statements are what every provider does; anything more is a **capability** the provider lists in `features` (one
route `POST /v1/<capability>` each). Fiscenvo offers a capability through the company's first connected connection
whose provider lists it. A bank may also turn a service off for one client: the call answers `not_supported`, and the
app then hides that capability for this connection for a day, or until its accounts are loaded again, before asking
again (sealed with the connection, so a new connection starts afresh). While the bridge cannot be reached nothing is offered; a call already started answers
`bank_unavailable`. A capability call takes the connection's sync lock (`409 sync_running` during a sync), saves a
renewed `connection`, and only `consent_expired` or `invalid_credentials` mark the connection **Reconnect needed**;
any other failure belongs to that call alone.

### IBAN verification (`verify_iban`)

The bank checks whether an IBAN has an account and whose it is: `valid` is whether it knows the account, `result`
compares its account title with `name` (`matched`, `not_matched`, or `unknown` without a name or a title to compare;
`not_matched` also when there is no account). Banks usually mask the titles of other people's accounts (a few letters
of each word); the bridge compares what is visible and leaves legal forms such as LLC aside, and the app shows the
title as the bank returned it. `reference` is the bank's reference of the check, `checked_at` its time (RFC 3339).
Nothing moves money.

Fiscenvo uses it for UAE IBANs (`AE…`, the central bank's records behind the banks' verification services), as
**Verify with your bank**:

- **Suppliers** (Purchases → the supplier → Supplier checks; accountants and above): the supplier's IBAN with its
  name. For suppliers above AED 375,000 a year this supports, without replacing, the written bank confirmation of
  FTA Decision 13/2026 Art. 3(4)(a); ticking that confirmation in the supplier check stays the company's decision
  ([SUPPLIERS.md](SUPPLIERS.md#verification-before-input-tax-is-deducted)). A mismatch warns on the supplier and on
  its purchases; nothing is blocked.
- **Employees** (Payroll → the employee; owners and admins): the salary IBAN with the employee's name. A payroll run
  lists the lines whose latest check warns before the WPS file is downloaded ([PAYROLL.md](PAYROLL.md)).
- **Evidence.** Each answer is kept sealed with the company key (`iban_checks.data`, re-sealed by key rotation and in
  the full backup) with the IBAN and name asked, the provider and whether it was a test environment (shown as test
  data, never as evidence). The register of supplier checks prints the latest answer for the supplier's current
  IBAN.
- **Once a day.** The same IBAN and name of the same supplier or employee within 24 hours returns the stored answer
  (`cached: true`) without asking the bank, and a company asks the bank at most 60 times an hour.
- **Access.** API tokens read the state with any scope and need `full` to ask the bank (`iban-check`, like every
  call out); the audit log records `iban.checked` with the record and check ids only.
## Payments

Providers that list `payments` or `bill_payments` in `features` move money from a connected account
([BANK-PAYMENTS.md](BANK-PAYMENTS.md)). `sandbox: true` marks a bank's test environment (no real money); a provider
that does not say is treated as live. Fiscenvo sends these only after its approval flow, for an owner or admin.

| Call | Request | Response |
| --- | --- | --- |
| `POST /v1/payments` | `{ provider, connection, account, batch_key, execution_date, purpose?, payments: [{ idempotency_key, amount, currency, creditor_name, creditor_iban, creditor_bic?, creditor_country, remittance? }] }` | `{ payments: [{ idempotency_key, status, reference?, reason? }], connection? }` |
| `POST /v1/payments/status` | `{ provider, connection, batch_key, payments: [{ idempotency_key, reference? }] }` | as above |
| `POST /v1/bill_payments/billers` | `{ provider, connection }` | `{ billers: [{ id, name, needs_type, needs_auth_code }] }` |
| `POST /v1/bill_payments/inquiry` | `{ provider, connection, biller, consumer_number, bill_type?, auth_code? }` | `{ amount_due, currency, bill_reference?, customer_name? }` |
| `POST /v1/bill_payments` | `{ provider, connection, account, batch_key, execution_date, payments: [{ idempotency_key, biller, consumer_number, bill_type?, auth_code?, amount, currency, amount_due? }] }` | as `POST /v1/payments` |
| `POST /v1/bill_payments/status` | as `POST /v1/payments/status` | as `POST /v1/payments` |

- `account` is the account's `id` from `/v1/accounts`; `execution_date` is `YYYY-MM-DD`; amounts are positive
  decimal strings with two decimals; `purpose` is a purpose of payment code (three capital letters), where the
  bank's scheme needs one.
- **Idempotency.** `batch_key` is Fiscenvo's batch id and each `idempotency_key` is `{batch id}:{transfer
  reference}`, at most 128 printable characters. A request repeated with the same keys must never pay twice: the
  bridge answers with what became of the first one.
- **Statuses.** `pending` (the bank has it), `completed`, `rejected` (final; nothing paid; `reason` is the bank's
  code), `not_found` (the bank has nothing under the key: it never arrived, so sending it again is safe). Only a final
  answer may say `rejected`.
- **No answer** (a timeout, a 5xx, `provider_unavailable`) means the instruction may have arrived: Fiscenvo keeps it
  from every other way of paying and asks for its status, or sends it again with the same keys. Any other error means
  nothing was sent.
- A provider whose bank has the service off for this client answers `not_supported`: Fiscenvo hides the feature for
  that connection as any capability ([Capabilities](#capabilities)).

## API

See [API.md](API.md#bank-feeds).
