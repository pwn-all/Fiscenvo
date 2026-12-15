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
- **Roles.** Owners and admins connect, map accounts, switch the bank's notifications and disconnect;
  accountants sync; everyone else sees the status. Only signed-in sessions reach these routes, never API
  tokens or messenger links.
- **Audit.** `bankfeed.connected`, `bankfeed.disconnected` (both also emailed to owners and admins),
  `bankfeed.synced` (counts only), `bankfeed.failed` (error code only) and `bankfeed.events_changed`
  (notifications on or off).

## How a sync works

1. For each mapped account, statements are requested from the last booking date received minus 5 days
   (the first sync: 90 days) to today, following `next_cursor` pages (at most 200 per sync).
   - **Handover.** When an app account is mapped, the feed starts the day after the last line already
     in it (from statement files, for example; a line from the bank's notifications does not count, as
     its statement still has to bring it): earlier lines are neither requested nor imported, as their
     ids differ from the file's and would come in twice. The mapping shows this date as `from`.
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

## Bank notifications

Some banks also announce a posting as it happens, before their statement shows it. When the provider
lists `events` in its `features`, every automation run takes the connection's notifications from the
bridge (`POST /v1/events`), after the statement sync when one is due (and so does **Sync now**):

1. **Lines ahead of the statement.** A `transaction` event carries a statement line of one of the
   connection's accounts. It goes through the same import path into the mapped app account, marked
   **Notified** (`provisional: true` on the line) until the statement brings it; a person can reconcile
   it at once, while automatic bank rules and matching wait until its statement line pairs with it (a
   posting the statement never confirms is never booked twice). Lines of unmapped or archived
   accounts, from before the handover date, inside a signed-off reconciliation, in another currency or
   without the bank's reference are left out, and so are lines dated on or before the account's newest
   imported line that has no bank reference (a statement file or a sync from before notifications,
   which may hold the posting already): the statement brings them.
2. **Pairing.** A notified line and the statement's line are one posting. They are paired one to one by
   the bank's reference of the posting (`bank_reference`, the same in both), the amount and the feed,
   whichever arrives first. A statement line takes over a notified line: the line keeps its date,
   amount and reconciliation, and takes the statement's id, text and balance. A notification arriving
   after its statement line adds nothing. Two identical charges under one reference pair with two
   lines. The pairing key is a salted hash (`bank_transactions.refkey`), like the duplicate key, and the
   paired line keeps the other source's duplicate key (`alt`), so neither comes in again. Undoing an
   import frees both keys, as it frees the duplicate key. A line its statement took over leaves its
   notification batch: a notified line the statement never brings (a posting the bank reversed, or
   reported under another reference) stays marked **Notified** and out of automatic booking, and undoing
   its notification batch (Bank → Imports) removes it while the batch's lines the statement brought stay.
3. **At least once.** Each answer is acknowledged with the next call (`ack`), after its lines are stored.
   If a run stops halfway, the bridge sends the rest again and the lines deduplicate on their ids. At
   most 10 calls per connection and run; the rest waits for the next run.
4. **What the page shows.** The connection shows when the bank recorded its newest notification. An
   owner or admin turns notifications off for a connection (`PUT …/bank-feeds/:id/events`, audited as
   `bankfeed.events_changed`). A bridge answering `not_supported` (the bank does not send them for this
   client) hides the switch until the connection's accounts are loaded again; any other failure leaves
   the bridge's queue as it is for the next run. `payment_status` events are counted only: payment
   batches ask the bank for their status themselves.
5. **No keys outside a run.** Like statements, notifications need the company key: they are taken only
   while a member has the company open, never by the server alone. Until then the bridge holds them.

## Protocol v1

JSON over HTTPS. Every call sends `Authorization: Bearer <BANK_BRIDGE_TOKEN>`. Amounts are decimal
strings (signed on statement lines: money in is positive); dates are `YYYY-MM-DD`. `connection` and
`pending` are opaque strings owned by the bridge (it may encrypt them); a `connection` in any response
replaces the stored one.

| Call | Request | Response |
| --- | --- | --- |
| `GET /v1/providers` | – | `{ providers: [{ id, name, country, auth: "credentials" \| "redirect", fields: [{ name, label, secret, required }], features: ["statements", "balances", "events"] }] }` |
| `POST /v1/connections` | `{ provider, credentials?, redirect_uri?, state? }` | `{ status: "connected", connection }` or `{ status: "redirect", redirect_url, pending }` (`redirect_url` must be `https://`, else `502 bank_unavailable`) |
| `POST /v1/connections/complete` | `{ provider, pending, callback: { …query parameters } }` | `{ status: "connected", connection }` |
| `POST /v1/accounts` | `{ provider, connection }` | `{ accounts: [{ id, name, iban?, currency, type? }], connection? }` |
| `POST /v1/statements` | `{ provider, connection, account, from, to, cursor? }` | `{ lines: [{ id, booking_date, value_date?, amount, currency, description, counterparty?, reference?, balance_after?, bank_reference? }], next_cursor?, connection? }` |
| `POST /v1/balances` | `{ provider, connection, account }` | `{ current, available?, currency, as_of, connection? }` |
| `POST /v1/events` | `{ provider, connection, ack?: [event ids] }` | `{ events: [{ id, at, kind: "transaction", account, line } \| { id, at, kind: "payment_status", status, reference? }], more, connection? }` |
| `POST /v1/connections/revoke` | `{ provider, connection }` | `{ ok: true }` |

`type` is free text shown when mapping; a bridge that reports a credit card account sends `type: "card"` and its
lines signed like any account's (a purchase negative, a payment to the card positive), and the user maps it to
a credit card account in the app ([BANK.md](BANK.md#credit-cards)). Nothing else changes in the protocol.

**Events.** `bank_reference` is the bank's own reference of a posting, the same on its statement line and
in the notification of it. An event's `id` is stable (a bank repeating a notification gives the same id),
at most 128 printable characters; `at` is when the bank recorded it (RFC 3339); a `transaction`'s
`line` has the statement line's fields and needs `bank_reference`, which a bridge offering events also
sends on its statement lines (a statement line without it pairs with nothing). The bridge keeps events per
connection until their ids come back in `ack`, which Fiscenvo sends with its next call once it has stored
them; anything not acknowledged is sent again (at-least-once delivery). Oldest first; `more: true` when
more are waiting.

For a redirect provider, Fiscenvo sends `redirect_uri` = `PUBLIC_URL/bank-feeds/callback` and a `state`;
the bank's consent page must send the user back there with `state` and its own parameters, which are
passed to `complete` as `callback`.

**Errors.** HTTP 4xx/5xx with `{ error, message, retry_after? }`; `error` is one of `invalid_credentials`,
`consent_expired`, `rate_limited`, `provider_unavailable`, `not_supported`, `invalid_request` (anything
else counts as `provider_unavailable`). The app answers with `bank_invalid_credentials`,
`bank_consent_expired`, `bank_rate_limited`, `bank_unavailable`, `bank_not_supported` or
`bank_invalid_request`, so a bank's answer is never confused with the app's own errors.

## API

See [API.md](API.md#bank-feeds).
