# Direct debits

Collect issued invoices from your customers' bank accounts under the direct-debit mandates they sign (in the UAE,
the Central Bank's direct debit system). Fiscenvo registers a customer's mandate with their bank and sends the
collections through the company's **bank connection** ([BANK-CONNECTORS.md](BANK-CONNECTORS.md), capability
`direct_debits`). A connection whose bank does not offer direct debits, or has them off for the company, hides the
feature.

## Setup

1. Connect the bank in **Bank → Bank feeds** and map its account to a bank account in the app.
2. An owner or admin opens **Settings → Payments → Direct debits**, ticks **Collect invoices by direct debit** and
   chooses the account collections go into: only accounts whose connection offers direct debits are listed, with
   **Sandbox** (the bank's test environment: no real money moves) or **Live**. That connection also registers the
   mandates. Some banks need extra codes of the company's for direct debits: the connect form lists them as optional
   fields.
3. Optional: **Approvals → Documents → Direct debit collections** sets who needs a second person's approval before a
   collection can be sent (accountants always, admins above an amount, the owner never), as for invoices.

The settings are sealed with the company key (`dd_settings`); changes are audited as
`direct_debit.settings_saved` (the switch and the account id only).

## Mandates

A customer's page, **Statement of account** tab, lists its mandates. With the customer's signed mandate an owner or
admin presses **Register a mandate** and goes through three steps:

1. **Payer**: the account holder, the IBAN (a UAE one for a mandate in AED), company or individual, the
   identification (Emirates ID, 15 digits from 784, dashes allowed; passport, trade licence or other) and its number,
   the customer number the bank shows with each debit, mobile and email.
2. **Amounts and dates**: up to a limit (with an optional least amount) or the same amount every time; how often;
   from (today or later) and until; what it pays for; and the signed form (a PDF, JPEG or PNG of at most 1 MB, saved
   in Files with the customer) where the bank asks for a scan.
3. **Review and send**, with the connection's sandbox or live mode.

The bank answers **Waiting for the customer's bank** (pending) or **Refused** with its code. The customer's bank
approves it later: **Check status** (accountants up) and automation (every 15 minutes while pending) ask the bank,
and an approved mandate becomes **Active** with the scheme's mandate reference. An answer that never came leaves it
**Not confirmed**: **Send again** repeats the registration under the same reference, or **Cancel mandate** gives it up.
**Cancel mandate** (owners and admins) stops collections under it; tell the bank too when the customer did not cancel
it there. If a collection is being sent, cancellation returns `409 sync_running`. Check the collection and retry
cancellation. A cancelled mandate stays cancelled: a bank answer asked for before the cancellation and arriving after it
is not applied. A mandate registered through a sandbox connection never collects live, nor the other way round.

A mandate's IBAN is shown masked; everything the payer gave is sealed with the company key (`dd_mandates`).

## Collecting an invoice

On an issued invoice with something due, whose customer has an active mandate in the invoice's currency, the
**Direct debits** card offers **Collect by direct debit** (accountants up). Only mandates the collection account's
connection can collect under are offered and taken: registered with that bank, in its mode (sandbox or live); after
the collection account moved to another bank, register the mandate again through it (`409 mandate_not_active`).

- **In one payment**: what is due, on a day (today or later).
- **In instalments**: 2 to 24 debits, as often as the mandate allows: one a day, a week, a month, a quarter, half a
  year or a year after the one before, by the mandate's **How often** (a month after the 31st is the month's last
  day). Any spare cents go on the last debit or, if that would exceed the maximum, are shared across the last debits.

The form offers only counts that cover the full balance within the amount limits. It checks every date before
you can request collection. For example, a fixed AED 1,000 mandate allows two debits for AED 2,000. For AED 2,500,
choose another mandate or payment method.

Each debit must stay within the mandate: its dates and limits (a fixed mandate takes its amount only), never sooner
after the debit before than its frequency allows (`422 instalments.<n>.date: too_frequent`; two on one day never), and
together, on the day of each, they never exceed what the invoice owes by then (`422 instalments: above_due`): retention
released on a later day can be collected from that day. One collection per invoice is in progress at a
time (`409 collection_open`).

**Approval.** The request is a `dd_collection` in **Approvals → Documents** when the company's rule asks for one; an
admin or the owner other than the requester approves or rejects it there (`POST …/approve` / `…/reject`). The owner's
requests, and all requests while the rule is off, are approved at once.

**Sending.** An owner or admin presses **Send to the bank** when an instalment is due (its day has come): the
confirmation names the amount, the bank, the payer and the mandate, and whether the connection is a **sandbox (no
real money)** or **live**. Each send includes the confirmed mode (`live`), the instalment's one-based position
in the approved plan (`instalment`) and the exact `amount`. A change of mode (`409 bank_mode_changed`) or a
different instalment or amount (`409 instalment_changed`) requires a fresh confirmation. Automation and the assistant never send: there is no tool for it, and
automation only asks the bank for statuses. API tokens need the `full` scope for every direct-debit call that writes.

**One debit per cycle.** A send collects one instalment: the earliest one due. The next becomes due only once a full
cycle of the mandate's frequency has passed since the day the mandate's last debit was sent (a month for a monthly
mandate), whichever invoice it collected: the frequency binds the payer's account, and their bank refuses a second
debit within a cycle. This also holds when earlier sends were missed and
several instalments are due at once: they go one cycle apart, later than their planned days. An instalment
the bank never received (**Not received**) or that was cancelled does not count; one returned unpaid or refused
does. The collection shows `due` only on the instalment a send takes now, and `can_send` only while there is one and
sending it would go: one check decides both, so what the card offers is what a send does. When an instalment is due and
it cannot go, `send_blocked` says why with the code a send would answer (`direct_debits_off`,
`direct_debits_unavailable`: no connection offers direct debits for the collection account or it is another bank than
the first send's, `bank_mode_changed`, `mandate_not_active`: the mandate expired, ended or is at another bank or mode),
and the card shows it. The invoice offers a mandate (`collectable`) only when it
collects through the collection account's connection, in that account's currency.
One send per mandate runs at a time, also through another connection of the bank: it reads the mandate's debits and
marks its instalment sent before the next may start (`409 sync_running` meanwhile).

**Never twice.** Each instalment has its own random idempotency key, stored (sealed) before it is sent; the bridge
derives the bank's reference from it, so a repeated request is refused by the bank as a duplicate and answered with
the first one's status. An instalment whose answer never came stays **Not confirmed** and is never due again by
itself: once the bank has had nothing under its key for 15 minutes it becomes **Not received** and may be sent again,
under the same key. The instalment is marked sent (with its own time and day) just before it leaves, so one still
waiting its turn is never taken for one the bank did not receive; a send starts no debit after 8 minutes, inside the
connection's 10-minute lease, and what did not go stays due for the next **Send to the bank**.
Before anything is sent, the invoice must still owe what goes now plus what the bank may still collect
(`409 invoice_owes_less`).

**The bank's answers** come with **Check status** (accountants up) and automation (every 15 minutes while the bank has
an instalment):

| Status | Meaning | What Fiscenvo does |
| --- | --- | --- |
| At the bank | Taken by the bank, waiting for the payer's bank | Payment reminders of the invoice are paused ("Direct debit in progress"; the collection records that before it pauses them, so an answer that could not be kept, after a key rotation say, still lifts the pause later); a send the bank refused before taking anything (its limit, a wrong request) lifts that pause again when nothing else is at the bank |
| Paid | The payer's bank paid it | A payment is recorded on the invoice: payment means 49 (direct debit), into the collection account, on the day the bank paid it (the first open day after closed books; when a bad debt was written off on the invoice, after a filed VAT period too), reference `DD <bank's reference>`. The bank line then matches it like any recorded receipt ([BANK.md](BANK.md)) |
| Returned unpaid | The payer's bank returned it (insufficient funds, closed account…), with the bank's code | The invoice stays open and its payment reminders go on once nothing of the collection is at the bank (read again when the invoice was written meanwhile, so a collection that ends never leaves them paused). Decided from the instalments as they are, so a debit returned while another was still at the bank lets them go on when that one is answered, though later instalments are still to go; no later send pauses them again |
| Refused by the bank | The bank refused the instruction; nothing was debited | As returned unpaid |

A paid instalment whose payment cannot be recorded (the invoice was paid another way meanwhile, for example) shows
the reason; record it by hand. When a payment of the same amount was recorded on the invoice after the instalment was
sent (most likely its bank line, matched by hand before the bank answered), it is not recorded a second time and the
card asks to check it; that check holds for the version of the invoice the payment is written on, so a bank line
matched at the same moment is seen too. The other way round, a bank line matched to the invoice by hand records
nothing when a payment was recorded on the invoice after the match checked it (the bank's "paid" for that same
money, say): the match stops (`409 invoice_changed`) and the line is matched again to what stands. Only the payments the invoice's own instalments recorded (known by their id,
or by their `DD` reference before it was kept) are left out of that check: a bank line whose reference starts with
`DD` is still a bank line. When every instalment is final the collection is **Finished** and a new one may start.
**Cancel collection** (accountants up) cancels what is not sent yet; never while the bank has (or may have) an
instalment (`409 collection_at_bank`).

## Security

- Owners and admins register mandates and send collections; accountants request collections and check statuses;
  every member of the sales area sees them. The routes are in the sales area and also need the bank area
  (`access.rs`).
- Collections, mandates and settings are sealed with the company key and re-sealed by key rotation; a bank answer
  that arrives after a rotation is refused (`409 key_rotated`) rather than sealed with the old key, and the record stays
  as it was (not confirmed, or at the bank) for the next **Check status**. Backups carry them
  (a restored company knows what the bank already has, and the idempotency keys stay the same). A deleted customer
  with mandates stays in the trash rather than being purged after 30 days, so what banks were told is never lost; the
  signed form a mandate names is not deleted from Files (`409 file_in_use`), whatever the mandate's status, and one
  already in the trash is never purged (nor the folders holding it): the mandate keeps the form's id beside its sealed
  record (`dd_mandates.form_file_id`). A mandate recorded before that column existed keeps the company's whole trash
  from being purged until a member's next visit copies its form's id there.
- The audit trail holds ids and counts only: `direct_debit.mandate_sent`, `direct_debit.mandate_status`,
  `direct_debit.mandate_cancelled`, `direct_debit.requested`, `direct_debit.sent`, `direct_debit.paid`,
  `direct_debit.unpaid`, `direct_debit.cancelled`, `direct_debit.settings_saved`, and the approvals' own rows.
- The bridge's answers are read as statuses, references (letters, digits, dashes) and codes (capitals, digits,
  underscores) only; free text from a bank is never kept.

## API

See [API.md](API.md#direct-debits).
