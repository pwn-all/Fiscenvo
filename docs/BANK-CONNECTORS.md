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
- **Capabilities beyond statements** ([Capabilities](#capabilities)) keep their last read answers (the ministry's
  WPS status and worker list) sealed with the connection, so they go when it goes; a refused capability is
  remembered there too. A refused consent or credentials while calling one marks the connection **Reconnect
  needed**, as a sync does.

## How a sync works

1. For each mapped account, statements are requested from the last booking date received minus 5 days
   (the first sync: 90 days) to today, following `next_cursor` pages (at most 200 per sync).
   - **Handover.** When an app account is mapped, the feed starts the day after the last line already
     in it (from statement files, for example): earlier lines are not imported, as their ids differ from
     the file's and would come in twice. A line from the bank's notifications does not count, as its
     statement still has to bring it, nor does a line entered by hand or dated after today: remove the
     entries by hand the feed brings again. The mapping shows this date as `from`.
   - **The same bank again.** The first sync asks for 5 days more, but never for a day a statement file or
     another feed reached; a notified line is of the feed whose statement confirmed it. When it finds the account's last line among the feed's own (a consent renewed, an
     account mapped again), on whichever page of the fetch, the feed starts with those days, so what the bank
     booked late arrives, and the lines already there are left out by their `id`. When that line comes on a
     page a later sync reads, the account is reported `incomplete` and the next sync reads the days again (test `a_bank_connected_again_brings_its_late_lines_once`).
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
   whichever arrives first, and a statement line with the notified line's own id is that posting too
   (a bank may give both the same id); such lines pair first, so another posting of the same reference and
   amount listed before it in the statement stays a line of its own. A statement line takes over a notified
   line: the statement sets the booking date and amount on an unmatched line, along with its text and balance.
   A change of date alone confirms a reconciled line on its existing date and reports `date_kept`; the line keeps
   the bank's day (`booked_on`), after which another feed or file takes over. Resetting the line (or no longer ignoring it) moves it to that day while neither day
   is in closed books or a signed-off statement, so a line notified on 31 October and booked on 2 November leaves October's reconciliation.
   A changed reconciled amount or a locked change leaves the line provisional for retry. The sync continues
   and lists the affected line IDs and booking dates in `accounts[].issues`. Review the linked lines under
   Bank feeds. For an amount change outside closed books, reset the match and sync again.
   A notification arriving
   after its statement line adds nothing: it is recorded on that line (its own id first, as above). Two identical
   charges under one reference pair with two lines. The pairing key is a salted hash (`bank_transactions.refkey`),
   like the duplicate key, and the paired line keeps the notification's duplicate key (`alt`; its own when both had
   the same id), so neither comes in again and a paired line pairs with nothing else: a later posting of the same
   reference and amount stays a line of its own. Paired by reference only, it is a guess the statement settles: the
   statement's ids are the bank's postings, so when it brings a notification's id as a posting of its own (the bank
   gives a notification its statement line's id, and the notification was another line's guess), that posting is a
   new line which takes the notification, in the same write, and the first line waits for its own; nothing is lost
   whichever pull brings what. A statement line takes over a notified line under the line's
   reconciliation lock: while a match or its undo runs on it, the sync stops (`409 already_reconciled`, nothing
   acknowledged or moved on) and the next one pairs it. Undoing an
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
6. **Pushed to the bridge, pulled by the app.** A bank that announces postings calls the bridge, never
   Fiscenvo: the app only pulls them from the bridge, over HTTPS with the bridge token, so it has no endpoint a
   push could reach. How the bridge authenticates the bank's calls depends on what the bank offers (a signature,
   mutual TLS, an IP allow-list); until a bank documents one, the bridge's push URL carries a long secret path
   (compared in constant time; any other path is a 404) and what arrives is treated as a hint: a notified line is
   never booked on its own (above), and a `payment_status` event is only counted. No payment state (a batch's
   transfers, a WPS file, a direct debit, a virtual account) changes on anything pushed: only on the answer to the
   app's own status query, which the bridge must answer from the bank's enquiry API, never from a push it kept
   ([Payments](#payments)).

## Protocol v1

JSON over HTTPS. Every call sends `Authorization: Bearer <BANK_BRIDGE_TOKEN>`. Amounts are decimal
strings (signed on statement lines: money in is positive); dates are `YYYY-MM-DD`. `connection` and
`pending` are opaque strings owned by the bridge (it may encrypt them); a `connection` in any response
replaces the stored one.

| Call | Request | Response |
| --- | --- | --- |
| `GET /v1/providers` | – | `{ providers: [{ id, name, country, auth: "credentials" \| "redirect", fields: [{ name, label, secret, required }], features: ["statements", "balances", …], sandbox }] }` (`sandbox`: a bank's test environment, whose answers are test data and where no real money moves) |
| `POST /v1/connections` | `{ provider, credentials?, redirect_uri?, state? }` | `{ status: "connected", connection }` or `{ status: "redirect", redirect_url, pending }` (`redirect_url` must be `https://`, else `502 bank_unavailable`) |
| `POST /v1/connections/complete` | `{ provider, pending, callback: { …query parameters } }` | `{ status: "connected", connection }` |
| `POST /v1/accounts` | `{ provider, connection }` | `{ accounts: [{ id, name, iban?, currency, type? }], connection? }` |
| `POST /v1/statements` | `{ provider, connection, account, from, to, cursor? }` | `{ lines: [{ id, booking_date, value_date?, amount, currency, description, counterparty?, reference?, balance_after?, bank_reference? }], next_cursor?, connection? }` |
| `POST /v1/balances` | `{ provider, connection, account }` | `{ current, available?, currency, as_of, connection? }` |
| `POST /v1/verify_iban` | `{ provider, connection, iban, name? }` | `{ iban, valid, result: "matched" \| "not_matched" \| "unknown", account_title?, bank_name?, bic?, reference?, checked_at, connection? }` |
| `POST /v1/virtual_accounts` | `{ provider, connection, action, account, … }`, see [Virtual accounts](#virtual-accounts-virtual_accounts) | `{ virtual_account: { id?, iban?, currency?, status, reason? }, connection? }`, or `{ lines, connection? }` for `statement` |
| `POST /v1/events` | `{ provider, connection, ack?: [event ids] }` | `{ events: [{ id, at, kind: "transaction", account, line } \| { id, at, kind: "payment_status", status, reference? }], more, connection? }` |
| `POST /v1/connections/revoke` | `{ provider, connection }` | `{ ok: true }` |
| `POST /v1/payroll_files` | `{ provider, connection, idempotency_key, account, value_date, purpose: "salary" \| "end_of_service", file_name, content }` | `{ status, reference, code?, records?: [{ row, status, code? }], connection? }` ([Capabilities](#capabilities)) |
| `POST /v1/payroll_files/status` | `{ provider, connection, idempotency_key }` | As `payroll_files`, or `status: "not_found"` |
| `POST /v1/wps_status` | `{ provider, connection, registration_number, emirates_id }` | `{ months: [{ month: "YYYY-MM", status, date? }], connection? }` |
| `POST /v1/wage_verification` | `{ provider, connection, registration_number, emirates_id }` | `{ employees: [{ emirates_id?, unified_number?, active, wage? }], connection? }` |
| `POST /v1/direct_debits/mandates` | `{ provider, connection, idempotency_key, payer: { name, iban, type, id_type, id_number, reference, mobile?, email? }, currency, start_date, expiry_date?, amount_type, max_amount, min_amount?, frequency, purpose?, form? }` | `{ status, reference?, mandate_reference?, reason?, connection? }` |
| `POST /v1/direct_debits/mandates/status` | `{ provider, connection, reference }` | as above |
| `POST /v1/direct_debits/collections` | `{ provider, connection, account, idempotency_key, mandate, payer_iban, amount, currency }` | `{ idempotency_key, status, reference?, reason?, processed_on?, connection? }` |
| `POST /v1/direct_debits/collections/status` | `{ provider, connection, idempotency_key, mandate, sent_on, reference? }` | as above |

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
`bank_invalid_request`, so a bank's answer is never confused with the app's own errors. A `2xx` counts only with a JSON
object, and the lists asked for (`providers`, `accounts`, `lines`) must be in it, empty or not: a page that broke off or
a gateway's web page is `provider_unavailable`, never an empty last page, and the next sync reads the whole range again.

## Capabilities

Statements are what every provider does; anything more is a **capability** the provider lists in `features` (one
route `POST /v1/<capability>` each; a money-moving one also answers `POST /v1/<capability>/status`). Other modules
call them through one client in `bankfeeds.rs`: `offers`/`offer` pick the connection (a connected connection whose
provider lists the capability, and for some the one mapping the app's bank account), `capability`/`call_locked` make
the call. A call to a capability the provider does not list is never made. A bank may also turn a service off for one
client (or the client has no subscription to it): the call answers `not_supported`, and the app hides that capability
for this connection for a day, or until its accounts are loaded again (sealed with the connection, so a new
connection starts afresh). While the bridge cannot be reached nothing is offered. A capability call takes the
connection's sync lock (`409 sync_running` during a sync), saves a renewed `connection`, and only `consent_expired`
or `invalid_credentials` mark the connection **Reconnect needed**; any other failure belongs to that call alone.
Errors that happen before the request leaves are the app's own (`not_supported`, `bridge_unavailable`,
`sync_running`), never `bank_*`, so a caller moving money can tell "not sent" from "sent, answer unknown"
(`bank_unavailable`).

| Capability | What it does | Used by |
| --- | --- | --- |
| `statements`, `balances` | Statement lines and the balance (above) | Bank feeds |
| `verify_iban` | Whether an IBAN has an account and whose it is | [IBAN verification](#iban-verification-verify_iban) |
| `payments`, `bill_payments` | Transfers and utility bills from a connected account | [Payments](#payments) |
| `direct_debits` | Customers' mandates and collections under them | [Direct debits](#direct-debits) |
| `virtual_accounts` | An IBAN per customer at the bank, its status and statement | [Virtual accounts](#virtual-accounts-virtual_accounts) |
| `events` | What the bank announces between statements (lines, payment statuses) | [Bank notifications](#bank-notifications) |
| `payroll_files` | The bank pays a WPS salary information file (SIF) from `account` on `value_date` | [PAYROLL.md → Through the bank](PAYROLL.md#through-the-bank) |
| `wps_status` | The employer's WPS status by salary month, as MOHRE reports it | Payroll → WPS |
| `wage_verification` | The workers MOHRE lists for the employer, with the registered wage when the bank gives it | Payroll → WPS |

### Payroll files (`payroll_files`)

A money-moving capability:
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
  (`cached: true`) without asking the bank, and a company asks the bank at most 60 times an hour. An answer of a test
  environment is never reused once the connection offering the check is live (nor the other way round).
- **Off switch.** Owners and admins turn IBAN checks with the bank off in Settings (the supplier verification policy
  card: `PUT /tax-settings/iban-checks { off }`, API tokens `full`, audited as `verification.iban_checks_updated`):
  the button goes, `POST …/iban-check` answers `409 iban_checks_off`, and the answers already kept stay. The switch and
  the rest of the policy (`PUT /tax-settings/verification`, which keeps the switch unless it names it) are each written
  over the policy as stored, one save at a time, so two admins saving both at once never undo each other.
- **Payments.** "Send through your bank" lists the suppliers whose latest check warns and asks the owner or admin to
  confirm them ([BANK-PAYMENTS.md](BANK-PAYMENTS.md#sending-a-batch)).
- **Access.** API tokens read the state with any scope and need `full` to ask the bank (`iban-check`, like every
  call out); the audit log records `iban.checked` with the record and check ids only.

### Payments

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
- **From the bank, never from a push.** Every status answer (`…/status` here, and the payroll file, direct debit and
  virtual account status calls) comes from the bank's own enquiry. A status the bank pushed to the bridge may be
  forged (a push is authenticated by its URL alone), and the app acts on these answers: a `rejected` opens bills
  to be paid again, a `completed` ends the checks. A bridge may queue pushes as events (`payment_status`), which the
  app only counts.
- **No answer** (a timeout, a 5xx, `provider_unavailable`) means the instruction may have arrived: Fiscenvo keeps it
  from every other way of paying and asks for its status, or sends it again with the same keys. Any other error means
  nothing was sent.
- A provider whose bank has the service off for this client answers `not_supported`: Fiscenvo hides the feature for
  that connection as any capability (above).

### Direct debits

A provider listing `direct_debits` in `features` registers customers' mandates with their banks and collects under
them ([DIRECT-DEBITS.md](DIRECT-DEBITS.md)). The calls carry no free text back: statuses, references (letters,
digits, dashes) and the bank's codes (capitals, digits, underscores).

- **Mandates.** `payer.type` is `individual` or `business`; `payer.id_type` `emirates_id`, `passport`,
  `trade_licence` or `other`; `payer.reference` the payer's number in the company's books; `amount_type` `fixed`
  (`max_amount` is the amount of each debit, no `min_amount`) or `variable` (up to `max_amount`, from `min_amount`);
  `frequency` `daily`, `weekly`, `monthly`, `quarterly`, `half_yearly` or `yearly`; `form` the signed mandate as
  `{ file_name, content }` (a `.pdf`, `.jpg` or `.png`, base64, at most 1 MiB) for banks that take a scan. The answer's
  `status` is `pending` (the payer's bank decides), `active` (with `mandate_reference`, which collections name),
  `rejected` (with `reason`), `cancelled`, `expired` or `not_found`. `idempotency_key` is the caller's id of the
  mandate: a repeated registration carries the same bank reference.
- **Collections.** One debit of `amount` (positive, two decimals at most) into the connection's `account`, under the
  mandate's `mandate_reference`, from `payer_iban`. `idempotency_key` is the caller's id of the instruction: the bridge
  derives the bank's reference from it, so the same key never collects twice; a repeated request answers with the
  first one's status. `status` is `pending`, `paid` (with `processed_on`), `bounced` (returned unpaid by the payer's
  bank, with `reason`), `rejected` (refused by the bank, nothing debited) or `not_found` (the bank has nothing under
  the key: it never arrived, and the same key may be sent again). `sent_on` is the day it was sent, where the bridge
  searches the bank's records from.
- **Money moves.** The bridge never repeats a collection on its own. An answer that does not come, or
  `provider_unavailable` after the bank may have taken it, means "unknown": the caller asks the status with the same
  key before anything else. Any other error means nothing was sent. A client the bank has not subscribed, or that
  lacks the bank's codes for direct debits, answers `not_supported`.

### Virtual accounts (`virtual_accounts`)

An IBAN per payer at the bank, whose payments arrive in one of the connection's accounts (`account`, the bank's
id of it) and name the payer ([VIRTUAL-ACCOUNTS.md](VIRTUAL-ACCOUNTS.md)). One `action` per call:

| `action` | Further fields | Answer |
| --- | --- | --- |
| `create` | `reference` (the payer's id at the company, 1–105 characters), `name?` (shown at the bank, up to 105), `idempotency_key` | `virtual_account` |
| `status` | `idempotency_key` (of a `create`) | `virtual_account`; `status: "not_found"` only when the bank says it never received it (any answer without the request is `pending`): `create` may be sent again with the same key |
| `close` | `id` (the virtual account's number), `idempotency_key` | `virtual_account` (`closed`, or `pending` while the bank works); safe to repeat with the same key |
| `statement` | `id`, `from`, `to` | `{ lines }`, one complete list of at most 5,000 valid statement lines as `/v1/statements` gives them (money in positive): the bank's own record of the virtual account; `provider_unavailable` with `retry_after` while the bank prepares it |

`virtual_account` is `{ id?, iban?, currency?, status: "pending" | "active" | "rejected" | "closed" | "not_found",
reason? }`: `id` once the bank has numbered it, `iban` only with valid check digits, `reason` a bank code (never free
text) when it refused. Banks open virtual accounts asynchronously, so `create` may answer `pending`. The bridge
derives the bank's request reference from `idempotency_key`, so a repeated request is the same request at the bank.
Fiscenvo forgets a `create` that fails, so any error other than `provider_unavailable` (outcome unknown: kept as
being opened, then asked with `status`) must mean the bank did not take the request; once the bank has it, an answer
that cannot be read is `pending`, never an error (the same for `close`).
Fiscenvo sends `create` and `close` only for an owner or admin (signed in, or an API token with the `full` scope),
with the virtual account's id as the key (`<id>:close` to close it; `<id>:close:<n>` after n refused closes, so a refusal the bridge maps from the bank's
answer to that key is never final), checks every field of the answer, and prints an
IBAN only when its check digits hold.

## API

See [API.md](API.md#bank-feeds-session-only-no-api-token-reaches-these).
