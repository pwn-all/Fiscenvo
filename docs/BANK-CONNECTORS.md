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
- **Capabilities beyond statements** ([Capabilities](#capabilities)) keep their last read answers (the ministry's
  WPS status and worker list) sealed with the connection, so they go when it goes; a refused capability is
  remembered there too. A refused consent or credentials while calling one marks the connection **Reconnect
  needed**, as a sync does.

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
| `GET /v1/providers` | – | `{ providers: [{ id, name, country, auth: "credentials" \| "redirect", fields: [{ name, label, secret, required }], features: ["statements", "balances", …], sandbox }] }` (`sandbox`: the bank's test environment, where no real money moves) |
| `POST /v1/connections` | `{ provider, credentials?, redirect_uri?, state? }` | `{ status: "connected", connection }` or `{ status: "redirect", redirect_url, pending }` (`redirect_url` must be `https://`, else `502 bank_unavailable`) |
| `POST /v1/connections/complete` | `{ provider, pending, callback: { …query parameters } }` | `{ status: "connected", connection }` |
| `POST /v1/accounts` | `{ provider, connection }` | `{ accounts: [{ id, name, iban?, currency, type? }], connection? }` |
| `POST /v1/statements` | `{ provider, connection, account, from, to, cursor? }` | `{ lines: [{ id, booking_date, value_date?, amount, currency, description, counterparty?, reference?, balance_after? }], next_cursor?, connection? }` |
| `POST /v1/balances` | `{ provider, connection, account }` | `{ current, available?, currency, as_of, connection? }` |
| `POST /v1/connections/revoke` | `{ provider, connection }` | `{ ok: true }` |
| `POST /v1/payroll_files` | `{ provider, connection, idempotency_key, account, value_date, purpose: "salary" \| "end_of_service", file_name, content }` | `{ status, reference, code?, records?: [{ row, status, code? }], connection? }` ([Capabilities](#capabilities)) |
| `POST /v1/payroll_files/status` | `{ provider, connection, idempotency_key }` | As `payroll_files`, or `status: "not_found"` |
| `POST /v1/wps_status` | `{ provider, connection, registration_number, emirates_id }` | `{ months: [{ month: "YYYY-MM", status, date? }], connection? }` |
| `POST /v1/wage_verification` | `{ provider, connection, registration_number, emirates_id }` | `{ employees: [{ emirates_id?, unified_number?, active, wage? }], connection? }` |

`type` is free text shown when mapping; a bridge that reports a credit card account sends `type: "card"` and its
lines signed like any account's (a purchase negative, a payment to the card positive), and the user maps it to
a credit card account in the app ([BANK.md](BANK.md#credit-cards)). Nothing else changes in the protocol.

For a redirect provider, Fiscenvo sends `redirect_uri` = `PUBLIC_URL/bank-feeds/callback` and a `state`;
the bank's consent page must send the user back there with `state` and its own parameters, which are
passed to `complete` as `callback`.

## Capabilities

Connecting, listing accounts and revoking are what every provider does; anything more is a capability, listed in
the provider's `features`. A call to a capability the provider does not list is never made, and a
`not_supported` answer (the bank turned it off for this client, or it has no subscription to it) hides that
capability for the connection until its accounts are loaded again (stored sealed with the connection). Other
modules call capabilities through the same client (`bankfeeds::capability`): one call per connection at a time,
like a sync, and errors that happen before the request leaves are the app's own (`not_supported`,
`bridge_unavailable`, `sync_running`), never `bank_*`, so a caller moving money can tell "not sent" from "sent,
answer unknown" (`bank_unavailable`).

| Capability | What it does | Used by |
| --- | --- | --- |
| `statements`, `balances` | Statement lines and the balance (above) | Bank feeds |
| `payroll_files` | The bank pays a WPS salary information file (SIF) from `account` on `value_date` | [PAYROLL.md → Through the bank](PAYROLL.md#through-the-bank) |
| `wps_status` | The employer's WPS status by salary month, as MOHRE reports it | Payroll → WPS |
| `wage_verification` | The workers MOHRE lists for the employer, with the registered wage when the bank gives it | Payroll → WPS |

**Money-moving capabilities** (`payroll_files`):
- `idempotency_key` is the app's id of the instruction (8 to 64 letters, digits, `-`, `_`). The bridge derives
  the bank's reference from it, so a request repeated is the same instruction at the bank; a refused duplicate is
  answered with the first one's status. The bridge never repeats such a call itself.
- A money-moving capability answers where an instruction is at `POST /v1/<name>/status`: as below, or `not_found`
  when the bank has nothing under the key (it never arrived).
- `status`: `processing` until the bank's answer is final, then `completed`, `partial` (some records were not paid:
  `records` by row of the file, `row` 1 being the first `EDR` record) or `rejected` (nothing paid, so never while a
  record is paid or unclear). `code` and the records' `code` are codes, never free text.
- The bridge checks the file before any bank sees it (each `EDR` record's IBAN check digits or salary card,
  amounts of at most two decimals and never negative, the `SCR` record last with their count and total, AED) and
  answers `invalid_request` otherwise.
- A timeout or a 5xx after sending is `provider_unavailable`: the app keeps the instruction as `unknown` and asks
  (`/status`). It sends the same one again (never a new one) only after `not_found`, at least 15 minutes after it
  last left, and a refusal of that copy leaves it `unknown`.

**Errors.** HTTP 4xx/5xx with `{ error, message, retry_after? }`; `error` is one of `invalid_credentials`,
`consent_expired`, `rate_limited`, `provider_unavailable`, `not_supported`, `invalid_request` (anything
else counts as `provider_unavailable`). The app answers with `bank_invalid_credentials`,
`bank_consent_expired`, `bank_rate_limited`, `bank_unavailable`, `bank_not_supported` or
`bank_invalid_request`, so a bank's answer is never confused with the app's own errors.

## API

See [API.md](API.md#bank-feeds).
