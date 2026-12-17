# Paying through the bank

Where the company's bank connection can make payments, an approved supplier payment batch goes to the bank from
the app instead of as a file, and utility bills (power and water, telecoms, road tolls) are paid the same way.
The bank's answers come back on the batch and its bills; the books still change only when the bank line is
matched, as for a file ([SUPPLIERS.md](SUPPLIERS.md#paying-suppliers)).

It works through the [bank bridge](BANK-CONNECTORS.md): the bridge's provider must offer the `payments` capability
(transfers) or `bill_payments` (utility bills). Without it, or without a bridge, nothing here shows and batches are
paid by file or cheque.

## Setup

1. A bank bridge: the operator's, or the company's own in **Settings → Services → Bank bridge**.
2. **Bank → Bank feeds**: connect the bank and map its account to the app's bank account that pays.
3. **Purchases → Supplier payments → Payment rules**: the **owner** turns on *Pay through the bank connection*
   (`bank_payments`, off by default; only the owner changes it, as the approval amount). An owner or admin sets the
   **purpose of payment code** (`bank_purpose`, three capital letters) where the bank's transfers need one (UAE
   transfers carry a purpose code; ask the bank which code your supplier payments use).

The paying account then offers, per connection: transfers (when its provider lists `payments`) and utility bills
(`bill_payments`). A provider that answers `not_supported` for this connection (the bank has the service off for
the client) hides the feature for it for a day, or until the bank's accounts are loaded again (Bank feeds → **Load accounts**).

## Sending a batch

An approved batch (after its second approval when it is above the owner's amount: maker-checker) shows **Send
through your bank** to owners and admins. The confirmation step shows the bank, the account, the total, the number
of payments and whether the connection is a **sandbox** (the bank's test environment: no real money) or **live**,
and asks for the purpose code (prefilled from Payment rules). The request carries what the step showed
(`live`): if the connection changed between the two, the app answers `409 bank_mode_changed` and nothing is sent.

- One **instruction per transfer** (one supplier account, its bills less its credit notes, as in the file), each
  with its **idempotency key** `{batch id}:{transfer reference}`. The bridge derives the bank's reference from it,
  so a repeated instruction is never paid twice. Transfers its credit notes cover pay nothing and are settled as
  when a batch is marked sent.
- Before the first send the bills are checked as for a file (`409 batch_changed`), and the suppliers' screening
  holds as for an approval.
- The instructions are recorded **before** the bank is called. From then on the batch has no file and cannot be marked
  sent (`409 bank_batch`: it could be paid twice), and it cannot be cancelled while the bank has, or may have, any of
  it. What the bank rejected goes back to the bills to pay.
- **A file downloaded is the other way.** Once the batch's bank file (pain.001 or CSV) was downloaded, it may be paid
  with that file, so it is never sent through the bank as well: `409 batch_file_downloaded` (the batch's `file_at`
  records the first download, under the batch's version, so a download and a send racing each other cannot both
  pass, and only once the file's copy is in the archive: a download that failed records nothing; for a batch downloaded before that record existed, the audit log's `payment_batch.exported` counts, and a
  batch restored from a full backup without the record counts as downloaded, as the audit log that would tell stays
  on the old server). Mark it sent once the file is uploaded, or cancel it and make a new batch to pay through the
  bank.
- **IBANs the bank did not confirm.** When the latest IBAN check with the bank of a supplier in the batch warns
  (another holder, or no such account: [BANK-CONNECTORS.md](BANK-CONNECTORS.md#iban-verification-verify_iban)), the
  confirmation step lists those suppliers and the owner or admin ticks that they checked the IBANs with the
  suppliers; the request then carries `ibans_confirmed: true`, else `409 iban_unconfirmed` and nothing is sent. The
  audit log records `payment_batch.iban_warnings_confirmed` with the batch and supplier ids only.
- **Send again** applies to a batch still approved or sent, through the same provider in the same mode (sandbox or
  live; else `409 bank_payments_unavailable` or `bank_mode_changed`): a cancelled or paid batch is never sent again.
  Each attempt checks all bills, credits, payees and the sending account for the instructions that will go
  out. A change to a remaining bill or the payee's banking details stops the attempt with `409 batch_changed`.
  Transfers already accepted by the bank stay out of the retry even after reconciliation.
  The batch key is the one its instructions' keys carry, which a restored backup keeps; a live batch is never checked
  against a sandbox.

### What the bank says

| Status | Meaning | What the app does |
| --- | --- | --- |
| `pending` | The bank has it | The batch is **sent**; its bills show *payment in progress* |
| `completed` | The bank paid it | Shown on the batch and its bills; the bill is paid when the bank line is matched |
| `rejected` | Refused, final, nothing paid (with the bank's code) | Its bills and credit notes leave the batch and are **open again**; a batch whose payments were all rejected is cancelled, unless transfers its credit notes cover are left: those are set off and the batch is **paid** |
| `unknown` | Sent, no answer (the bridge or bank did not answer) | Nothing else pays it; **Check status**, or **Send again** with the same keys |
| `not_sent` | The bank has nothing under the key 15 minutes or more after it was sent | It never arrived: send again (it is `unknown` again until the bank answers, so a lost answer keeps it from a cancel), or cancel the batch |

A refusal before the request reaches the bank (a rate limit, refused credentials, an invalid request,
`not_supported`) undoes the attempt: the batch is as it was. **Check status** (accountants and above) asks the bank
about what is not final; when a member opens the company, automation does the same for batches not asked for 15
minutes (five per run, a few times an hour each). Automation and the assistant never send anything.

**Only the bank's own answer counts.** A status changes the batch only as the answer to the app's status query
(`…/status`), which the bridge answers from the bank's enquiry API. A status the bank pushed (a webhook to the
bridge) is no proof, as only a secret URL authenticates it: it reaches the app as a `payment_status` event that is
counted and never applied, so a forged "rejected" cannot release bills to be paid again, nor a forged "completed"
settle anything. The same holds for WPS files, direct debits and virtual accounts, whose statuses also come only from
the app's queries ([BANK-CONNECTORS.md](BANK-CONNECTORS.md#bank-notifications)).

## Utility bills

A batch of method **Utility bill through your bank** (`method: "biller"`) pays bills of one biller account:

1. **Account and biller**: the paying account, the biller (the bridge's list), the account number there
   (*consumer number*), and the bill type or PIN where the biller asks for them. **Check amount due** asks the
   biller through the bank.
2. **Bills**: the owed bills of the account's currency (no supplier bank details needed).
3. **Review**: the bills' total and what the biller said is due; **Create batch**.

It is then approved and sent like any batch (one payment for its bills); it has no file and is never marked sent
by hand. The PIN is sealed with the batch and never shown again.

## Security

- Owners and admins send, after the batch's approval and only where the owner allowed it; accountants check
  statuses and ask billers. API tokens need the `full` scope to send (`bank-send` is a critical verb).
- Everything about a payment (amounts, payees, IBANs, references, the bank's answers) is in the batch's sealed
  data. Audit rows carry ids and counts only: `payment_batch.bank_sent` (payments, attempt) and
  `payment_batch.bank_status` (how many are pending, completed, rejected, not sent, unknown), and
  `payment_batch.sent` / `.cancelled` with `by: "bank"`.
- One bridge call per connection at a time (`409 sync_running` while a sync or another payment call runs). Sends
  are limited to 30 an hour per company, status checks to 60 an hour per batch, biller inquiries to 60 an hour.

## API

See [API.md](API.md#payment-batches) and the protocol in [BANK-CONNECTORS.md](BANK-CONNECTORS.md#payments).

| Call | Who | What |
| --- | --- | --- |
| `GET /payment-batches/bank?account_id=` | accountant+ | `{ enabled, purpose, payments: { provider_name, sandbox } \| null, bill_payments: { provider_name, sandbox, billers? } \| null }` |
| `POST /payment-batches/bill-inquiry` | accountant+ | `{ account_id, biller, consumer_number, bill_type?, auth_code? }` → `{ amount_due, currency, bill_reference, customer_name }` |
| `POST /payment-batches` | accountant+ | as in [SUPPLIERS.md](SUPPLIERS.md#paying-suppliers); `method: "biller"` with `biller: { biller, name?, consumer_number, bill_type?, auth_code?, amount_due? }` |
| `POST /payment-batches/:id/bank-send` | owner, admin; token `full` | `{ live, purpose?, ibans_confirmed? }` → the batch |
| `POST /payment-batches/:id/bank-status` | accountant+ | the batch, statuses refreshed |

A batch read by an owner or admin carries `bank_route: { provider_name, sandbox, enabled, purpose, iban_warnings:
[{ supplier_id, name, result, valid }], file_downloaded }` while it can be sent; every batch carries `file_at` once its
file was downloaded; every batch carries `bank` once sent (`payments: [{ end_to_end, amount, status, reference, reason, released }]`,
`attempts`, `checked_at`, `live`) and `biller` for utility bills (`has_auth_code`, never the code). Bills to pay
carry `batch.bank`, their transfer's status.

Errors: `409 bank_payments_off`, `bank_payments_unavailable`, `bank_mode_changed`, `bank_batch`,
`batch_file_downloaded`, `iban_unconfirmed`, `batch_status`
(nothing left to send), `nothing_to_pay`, `sync_running`; the bridge's `bank_*` codes
([BANK-CONNECTORS.md](BANK-CONNECTORS.md#protocol-v1)); `422` on `method` (`bank_payments_off`, `bank_unavailable`),
`biller.*`, `purpose`, `live`.
