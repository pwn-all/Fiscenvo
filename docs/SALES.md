# Sales: quotes, recurring invoices, customer email, share links, reminders, WhatsApp

All amounts and documents follow the invoice rules (`InvoiceInput`, see [API.md](API.md)). Everything
below is encrypted with the company key like the rest of the books; plaintext columns hold only what
queries need (status, dates, ids).

## Quotes

A quote is a document with the shape of an invoice (`kind: "quote"`), numbered `QUO-00001` from its
own counter. It never counts as revenue or VAT. `due_date` is the date it is valid until.

| Status | Meaning |
| ------ | ------- |
| `draft` | being prepared (no watermark on the customer copy: a quote is not a tax document) |
| `sent` | emailed or marked as sent; the buyer is frozen at this point |
| `expired` | computed: `sent` and past `due_date` |
| `accepted` / `declined` | the customer's answer |
| `converted` | turned into an invoice draft (`invoice_id`); the invoice shows "From quote QUO-…"; or into a sales order (`sales_order: { id, number }`, `POST /quotes/:id/order`, [SALES-ORDERS.md](SALES-ORDERS.md)) |

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/api/companies/:cid/quotes` | – | `QuoteSummary[]` |
| POST | `/api/companies/:cid/quotes` | `InvoiceInput` (`kind` ignored) | `Quote` (201) |
| GET/PUT | `/api/companies/:cid/quotes/:id` | `InvoiceInput & { updated_at? }` | `Quote`. PUT only while `draft` or `sent`. The editor sends the original `updated_at`. An intervening edit, conversion or customer answer returns `409 quote_changed`. Without it, the write uses the version current when the request starts. |
| POST | `/api/companies/:cid/quotes/:id/status` | `{ status: "draft"\|"sent"\|"accepted"\|"declined" }` | `Quote` |
| POST | `/api/companies/:cid/quotes/:id/convert` | `{ another? }` (optional body) | `{ quote, invoice_id }`; 409 when not open; `409 deal_invoiced` when the quote's deal has an invoice or a sales order already (`another: true` makes one more). The draft and the quote's link to it are one write, so a double click never creates two invoices and a failure leaves the quote as it was |

## Customer links (zero-knowledge sharing)

`POST /api/companies/:cid/{invoices|quotes}/:id/share` creates the document's link, or refreshes the
active one with the current document (same key, new nonce, expiry extended to 90 days from now).
Invoices must be issued, sales orders confirmed and delivery notes delivered (`/sales-orders/:id/share`,
`/delivery-notes/:id/share`, same design; a delivery note's snapshot has no prices). The link is
`PUBLIC_URL/s/{id}#{key}`. A quote's or order's proforma invoice has a link of its own (`?proforma=1`, snapshot
`proforma: true`, `doc_kind` `proforma`; [SALES-ORDERS.md](SALES-ORDERS.md#proforma-invoices)).

- Editing a quote for the same customer refreshes the quote and proforma links without extending their expiry.
  Changing the customer revokes both links in the same transaction. Both answer `410`. Share again for the new customer.
- An invoice billed after filing shows its date of supply (`supply_date`) on the customer's page as on the PDF.
- The snapshot (document, seller, logo, pay-online URL) holds only what the page shows (`sales::for_customer` and
  `sales::seller_shown`, lists of fields; of the customer its names, TRN, TIN, address, email and phone; of the company its
  names, TRN, address, email, phone and brand colour, and, unless it is a delivery note, its bank account, footer and
  print options; no bank account on a deemed supply, which nobody pays). The contact's notes, credit limit and hold,
  credit checks and their reasons, reminder pauses, due diligence, the reasons and accounts of write-offs, the payment
  provider's state and errors, refund handling, e-invoice messages and a margin-scheme sale's purchase prices and
  margin VAT (the buyer is shown no VAT, Executive Regulation Art. 29(7)) never leave the company, nor do the owner's
  identity document, the Corporate Tax number, the tax agent or the company's settings. A live link made before that is
  trimmed to the same fields by the company's next automation run, or by sharing the document again, under the same key and
  URL. Until then `GET /api/share/:id` answers `503 share_updating` and its page says to try again later. The snapshot is
  encrypted with a random 256-bit key using AES-256-GCM with AAD `share:{id}`, so a snapshot cannot be moved
  to another link.
- The key exists only in the URL fragment, which browsers never send to servers, and sealed with the
  company key in `shares.key_enc`. A database copy or the public endpoint alone reveals nothing.
- `GET /api/share/:id` (public, rate-limited 120/hour per IP, `Cache-Control: no-store`,
  `X-Robots-Tag: noindex`) returns `{ kind, nonce, data, expires_at }`, ciphertext only. 410 when
  expired or revoked. The public page `/s/:id` decrypts in the browser with WebCrypto.
- `DELETE /api/companies/:cid/shares/:sid` revokes. A revoked or expired link is never reused.
- Every view increments a counter shown to members.

**Design note.** The server creates the snapshot and the key during a member's (or API token's)
request, when it already holds the decrypted document; the key is then kept only sealed with the
company key. This is what lets automation (recurring sends, reminders) include a working link, and
lets members copy the same link again later. The trust level is the same as any decrypted request: the
server sees the document while serving a member, never at rest.

A customer can also get one link for their whole account (every document, quotes to answer, a
statement of account): see [PORTAL.md](PORTAL.md).

## Email to customers

`POST /api/companies/:cid/{invoices|quotes}/:id/email`

```ts
{ to?: string[]; cc?: string[];          // default: the customer's email; at most 10 recipients
  subject?: string; message?: string;     // default subject: "Invoice INV-00004 from Falcon / فاتورة …"
  language?: "both" | "en" | "ar";        // default both (English, then Arabic)
  attach_xml?: boolean }                  // invoices: attach the PINT AE XML (default true; none for a
                                          // consumer's invoice or an excluded transaction)
```

A credit note is announced as one ("Credit note CN-00003 …", the amount credited to the account, nothing to pay). An
invoice's message (email and WhatsApp) names the balance due today and the day it fell due: once only released retention is
open, the day of its release ([SALES-ORDERS.md](SALES-ORDERS.md#retention)).

The email carries the customer link, a **PDF copy** of the document (reminders too) and, when active,
the Stripe pay-online link. The sender name is
the company; replies go to the company email (or the member's). Requires `SMTP_URL`: `409
email_disabled` otherwise. An SMTP failure is logged and returns `424 email_failed`, or `424 email_try_later` when the
mail server asks to send it later. `424 email_unconfirmed`: the server took the letter and the connection broke before
its reply, so it may have arrived; ask the recipient before sending it again (the log says *Not confirmed*). Sending a draft
quote marks it `sent`. A quote or sales order edited while its letter is on the way is not marked as sent: the letter has the
version before the edit, and the call answers `409 edited_while_sending` (the log keeps the letter). Send it again.

`GET /api/companies/:cid/{invoices|quotes}/:id/sales` returns the sidebar card:
`{ share, emails: EmailLog[], origin: { quote } | { recurring } | null, email_enabled }`. The log keeps
recipients, subject, origin (`manual`, `recurring`, `reminder`), result and attachments.

## PDF copies

`GET /api/companies/:cid/{invoices|quotes}/:id/pdf` returns `application/pdf` (`Content-Disposition:
attachment; filename="INV-00004.pdf"`), any member. Draft invoices render with a DRAFT label. The PDF
is rendered on the server from the decrypted document while serving the request (`backend/src/pdf.rs`,
A4, English and Arabic labels like the printed view) and is never stored. Long line descriptions and printed
item fields continue on a new page under the same line number. The quantities and amounts appear once.
An exempt or out-of-scope advance uses *Invoice · Advance Payment*. A taxable debit note prints as
*Tax Invoice · Debit Note* with the invoice it raises ([E-INVOICING.md](E-INVOICING.md#debit-notes)). The font is IBM Plex Sans
Arabic (Latin and Arabic glyphs, SIL OFL 1.1), embedded in the binary from `backend/assets/fonts/`.

## The Dirham sign

With **Show AED amounts with the Dirham sign** (Settings → Company → branding, `CompanyProfile.dirham_sign`) the
app and the PDFs of invoices, notes, quotes and orders write AED amounts with the UAE Dirham sign (U+20C3, encoded in
Unicode 18.0) left of the amount instead of "AED", never both (the Central Bank's guidelines). Fonts lag behind
Unicode, so the sign comes from a one-glyph font of its own (`scripts/dirham-font.py`): the web app loads it for that
character only (CSS `unicode-range`), the PDFs draw it from the same glyph and map it back to U+20C3, so a copy of the
text reads the sign. E-invoices keep the ISO code AED, receipt printers print AED, and with the option off the output
shows AED. An issued document prints as its seller was when it was issued.

## Amount in words

With **Print the total in words** (Settings → Company → branding, `CompanyProfile.amount_in_words`) tax invoices,
credit and debit notes, quotes and sales orders print their total in words below the totals, in English and Arabic, on
the PDF and the printed view alike (`words.rs`; the documents' JSON carries `totals.words: { en, ar }` either way). The
e-invoice XML is unchanged. English uses thousands, millions and billions with the British "and", closed by "Only": "One
Million Two Hundred and Thirty-Four Thousand Five Hundred and Sixty-Seven Dirhams and Eighty-Nine Fils Only". Arabic
is framed «فقط … لا غير» and counts its noun as Arabic does: «درهم واحد», «درهمان», «ثلاثة دراهم», «أحد عشر درهماً»,
«مائة درهم», «ألفا درهم»; a hundred or thousand and one or two joins the noun itself, «مائة ودرهم», «ألف ودرهمان»
(al-Radi, Sharh al-Kafiya: «مئة ورجل، ألف ورجلان»). AED reads dirhams and fils; USD, EUR, GBP, SAR, QAR, OMR, KWD, BHD (a thousand fils) and INR
their own units; any other currency keeps its code and prints its minor part as a fraction of 100. Vouchers and
cheques always print the amount in words.

## Vouchers

A **receipt voucher** (RV, money received) or **payment voucher** (PV, money paid) is a printable proof of one
payment, in English and Arabic: the company, its number and date, who paid or was paid (with the TRN), the amount in
figures and in words, how (cash, cheque with its number, bank and date from the cheque register, transfer with its
reference, card), each document it settles with what it paid of it and what is left after it, and lines to sign. It
posts nothing.

- **Which.** An invoice's payment gives an RV, a credit note's refund a PV (`GET /invoices/:id/payments/:pid/voucher`);
  a bill's payment (`?payment_id`, default its latest) or a purchase paid when bought gives a PV, a supplier's refund on
  its credit note an RV (`GET /expenses/:id/voucher`). The default selects the latest positive bank transfer,
  cash, cheque or card payment. Applying a credit or advance, withholding or releasing retention and clearing
  a bill through borrowing do not issue vouchers. Print the original advance payment once. Employee outlays
  and fees withheld by a marketplace have no direct supplier payment voucher.
- **One receipt for one payment.** A bank line matched to several invoices, or one cheque settling several, is one
  voucher listing them all, its number on each payment (a cheque presented again after a bounce pays anew: another
  receipt).
- **Numbering.** `RV-00001` and `PV-00001` series, given once when the voucher is first printed, in the transaction that
  stores it on the payment: printing again keeps it, and a payment deleted later keeps its number unused, never handed
  out again. Audited `voucher.numbered`. Numbering writes the document, so only a member who records its payments
  (accountant or above with full access to sales, or purchases for a bill) numbers a voucher; a viewer, an auditor or a
  read-only API token reprints numbered vouchers and gets `409 voucher_not_numbered` for one not printed yet.
- A new receipt voucher keeps the balance after that payment, including any returned excess if a cheque
  bounced. Later payments and refunds leave the printed balance unchanged.
- A printed purchase voucher protects the payment direction, supplier, document, date, method, currency,
  amount and balance after payment. A conflicting edit returns `409 voucher_locked`. Reverse and replace
  an immediate purchase, or remove the numbered bill payment before correcting it. Cancelling a payment
  retires the number and a replacement gets a new one. A voucher an employee claim got before employee outlays
  stopped getting one is retired when its reimbursement is undone or redated.
- **JSON.** `?format=json` gives what the PDF prints.
- **Portal.** The customer portal lists the receipt vouchers issued for the customer's payments, with their PDFs.

## Recurring invoices

```ts
RecurringIn = { updated_at?: string; name?: string; template: InvoiceInput; frequency: "weekly"|"monthly"|"quarterly"|"yearly";
  interval: number /* 1–52 */; start_date: string; end_date?: string; max_runs?: number;
  due_days?: number /* default: the customer's payment terms, else the company's (SUPPLIERS.md "Payment terms") */; auto_issue: boolean; auto_send: boolean /* needs auto_issue */;
  send_to: string[]; message?: string; subscription?: { plan: string } /* the log is the app's */ }
```

| Method | Path | |
| ------ | ---- | - |
| GET/POST | `/api/companies/:cid/recurring` | list / create |
| GET/PUT/DELETE | `/api/companies/:cid/recurring/:id` | detail with `upcoming` (next 5 dates) and `history`; DELETE (`?updated_at=`) keeps created invoices. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/api/companies/:cid/recurring/:id/pause` | `{ paused: boolean }`; resuming clears the last error |
| POST | `/api/companies/:cid/recurring/:id/change` | a subscription's change of plan (see Subscriptions); `{ …, prorated_document_id, prorated_credit_id }` (both `null` when the next invoice carries `subscription.pending`); `409 nothing_to_credit`, `409 credit_exceeds_period`, `422 date: beyond_next_period \| out_of_range` |
| POST | `/api/companies/:cid/recurring/:id/cancel` | a subscription's cancellation |
| GET | `/api/companies/:cid/reports/mrr` | MRR, ARR, new, expansion, contraction, churn by month |

A **continuous supply** schedule (transaction flag 5) gives each invoice the period it bills (from its run to the day
before the next) and its billing frequency (IBT-008: weekly WKY, monthly MTH, quarterly QTR, half-yearly HYR, yearly
YRL; other intervals none): [E-INVOICING.md](E-INVOICING.md#continuous-supplies-and-summary-invoices).

A **summary tax invoice** schedule (flag 4) gives each invoice the calendar month of its run as its period, with the run's
date as the date of supply (Executive Regulation Art. 59(6)). With both flags the period is the run's, so each must fall
within one calendar month (a monthly schedule from the 1st); any other is refused (`422 frequency: not_same_month`).

What belongs to one supply is never repeated: a customs declaration and clearance, scrap declarations, a tax-free tag. A
schedule of invoices excluded as an import agent's (`import_agent`) makes drafts, each waiting for its own consignment's
clearance; it cannot issue them on its own (`422 auto_issue: customs_per_supply`).

Dates are counted from the start, so month ends never drift (31 Jan → 28/29 Feb → 31 Mar).
Each run creates an invoice dated on its run date, due after `due_days`, issued and emailed when
enabled. Through an API token, creating or updating a schedule with `auto_issue` or `auto_send` needs
the `full` scope (`403 insufficient_scope`), as the matching MCP tool does. When invoices need approval ([PURCHASING.md](PURCHASING.md#approvals)), an invoice a
schedule issues on its own waits for it as one issued by the member who set the schedule up. Recurring bills and journals
use the same schedules (`recurring.kind`): [PURCHASING.md](PURCHASING.md#recurring-bills),
[LEDGER.md](LEDGER.md#recurring-journals).

## Subscriptions

A recurring invoice can be a **subscription** (`subscription: { plan }`): besides billing it, the app keeps the
plan and a log of its monthly recurring revenue (MRR, AED excluding VAT: a run's net over its months, a week as 52/12
of a month): its start (new), each change of plan and its cancellation.

- **Change plan** (`POST /recurring/:id/change { lines, plan?, date?, prorate?, reason? }`) updates the template
  for future runs and records the new MRR from `date`. With `prorate`, the old price applies up to the day before
  the change and the new price applies from that date. Net changes include discounts and charges and are grouped
  by VAT category and exemption code. Rounding the running total keeps the shares equal to the prorated net
  (VAT Decree-Law Arts. 3, 39, 45, 61(1)(c) and 62).
  - **Before the period's run**, its invoice carries a one-time allowance or charge for the earlier days.
    A monthly upgrade from AED 1,000 to AED 1,500 on 16 January bills AED 1,500 less AED 241.94,
    or AED 1,258.06. The allowance or charge is of the whole invoice, so the books share it over the invoice's lines of its VAT
    category, not by how much each line changed. The schedule shows the adjustments in `subscription.pending` for `pending_on`.
    The next month bills AED 1,500. A pending adjustment is an amount in the schedule's currency
    for one period: until its invoice is made, an edit keeps that currency (`409 pending_currency`), the start, the
    frequency and the interval (`409 pending_start`). One left from a skipped period goes when the currency, the frequency or
    the interval changes.
  - **After the period's run**, the same upgrade drafts an invoice for AED 258.06 (16/31 of AED 500).
    A reduction drafts a credit note against the issued invoice of that exact period (Executive Regulation
    Art. 60(1)(g)). A draft or missing original cannot be credited (`409 nothing_to_credit`).
    The credit comes off the issued invoices of that period's earlier changes first, the latest first, then off the
    period's own invoice, as far as earlier credit notes (drafts of the plan included) left them. One credit note names
    all of them; invoices at different exchange rates get one each (`more_credits` in the plan's log). When they hold less
    than the credit, nothing is changed (`409 credit_exceeds_period`): issue the last change's invoice first.
    What rises is invoiced and what falls is credited, by VAT treatment, income account, project and dimensions, discounts
    and charges on the whole invoice shared over its lines as the books share them: two
    services of 1,000 on projects of their own that become 1,600 and 800 on 16 April make an invoice of 300 for the first
    and a credit note of 100 for the second. Review both drafts in the plan history. Lines that only move to another account
    or project at the same price bill nothing.
    The drafts carry what the schedule's own invoices do: emirate, purchase order, buyer reference, contract, custom
    fields, delivery, location and exclusion from e-invoicing (a credit note, those of the invoice it credits), and on their
    lines the income account, project and dimensions of the plan's lines. An invoice credited and re-issued is its last issued copy.
    `prorated_document_id` identifies the single draft or the invoice of a pair. `prorated_credit_id`
    identifies the second draft when both are needed.
  - Enter changes in date order. Proration cannot precede the latest recorded plan change or go beyond
    the next run's period. Without proration a change starts on the next run's day at the latest, as that invoice bills
    the new prices whole. A later one is refused (`422 date: beyond_next_period`): enter it once that invoice is made. Nor
    does an edit of the start or frequency bring the next run before the day of an announced change (`409 pending_start`). A backdated change adjusts only the selected period. Review subsequent invoices
    already created at the old price separately. Editing prices directly records MRR from today without proration.
  - The plan, its pending adjustments and any prorated drafts are saved together, under the schedule's lock.
    A simultaneous repeat of the same price change sees the updated price and adds no second draft or allowance.
- **Cancel** (`POST /recurring/:id/cancel { date, reason? }`): no run on or after `date` (the schedule ends the day
  before); the log records the churn. To edit an existing subscription, send the `updated_at` returned
  by GET and keep `subscription.plan`. A stale edit returns `409 recurring_changed`. Even a fresh edit
  cannot remove the cancellation or move the last run past it. Existing invoices stay as issued.
- **Report** (`GET /reports/mrr?from=YYYY-MM&to=YYYY-MM&format=`; *Recurring → Subscriptions*): MRR and ARR at each
  month's end, the active subscriptions, and what moved MRR in the month: new, expansion, contraction, churn. A
  cancellation effective 1 April shows in April. A fixed term ends after the final run's service period.
  For example, a monthly plan starting on 1 January for three runs (or with 1 March as the last run
  date) counts through March and shows churn on 1 April. An earlier cancellation takes precedence.
  The detail, report and portal use `ends` for the first day without service. This does not change
  invoices or the VAT date of supply (VAT Decree-Law Art. 26(1)).
- The customer portal lists the customer's subscriptions (plan, amount, how often, next invoice or the day it ends);
  one cancelled with effect from today or earlier is no longer listed.

## Proforma invoices

A quote (or a sales order) prints or is emailed as a proforma invoice: [SALES-ORDERS.md](SALES-ORDERS.md#proforma-invoices).
`SendReq` takes `proforma: true` on quotes and orders (`422 proforma: invalid` on other documents).

## Automation without server-held keys

The server never holds a company key on its own (except for the opt-in messenger and outreach
assistants: [MESSENGERS.md](MESSENGERS.md), [OUTREACH.md](OUTREACH.md)), so due work runs inside
`POST /api/companies/:cid/automation/run`, which the app calls when an accountant, admin or owner opens
the company (and which an API token or an external scheduler can call). Sales automation does:

1. **Recurring runs**, catching up missed dates (up to 36 per schedule per call). Each run is claimed
   under a row lock (`FOR UPDATE SKIP LOCKED`) with a unique `(schedule, date)` row, and the claim, the
   draft and the next date commit together, so concurrent callers never bill twice and an interrupted
   run (crash, closed tab) never skips a date. If the draft cannot be created, nothing is claimed and
   the schedule is paused with the reason; if issuing fails, the draft stays linked and the schedule
   is paused. Issuing follows the commit: when it was cut off (the server stopped), the next run issues the draft and
   emails it once, to the recipients and with the message the schedule had when it made the draft (kept with the run, sealed,
   until it was tried), whatever the schedule says by then (test `an_interrupted_run_sends_to_the_customer_it_billed`). A draft
   a person changed since, or one of a schedule that no longer issues or sends by itself, stays a draft and the schedule says
   so (`last_error`); one sent for approval and one of a paused schedule stay as they are (test
   `a_run_cut_off_before_issuing_is_finished_by_the_next_visit`). Every run issues only the version of the draft it made. A
   schedule is worked on by one run at a time; one that
   stopped with the server gives way after at most ten minutes. After a run
   cut off between issuing and the email, the schedule asks to check whether the customer got the invoice. The web app asks before it saves or resumes a schedule
   (invoices, bills, journals) that would make two or more documents of past dates (`web/src/lib/schedules.ts`): all of
   them, or the next date as `start_date`; the API makes no such check.
2. **Payment reminders** for issued invoices due or overdue with email or a consented WhatsApp template.
3. **Monthly statements** to customers, once a month each ([STATEMENTS.md](STATEMENTS.md#sending-statements)).

A recurring invoice that credit control holds back (the customer past its limit or on hold,
[STATEMENTS.md](STATEMENTS.md#credit-control)) stays a draft, its schedule pauses with the reason and the owners and
admins get an email.

## Payment reminders

`GET/PUT /api/companies/:cid/sales/settings` (PUT: owner or admin; Settings → Payments, or Sales → Recurring invoices → Payment reminders)

```ts
{ reminders: {
    enabled: boolean;
    message?: string;              // put first in every reminder
    levels: {                      // at most 6, by days
      days: number;                // -30..365 from the due date: negative before it (a payment falls due), 0 on the day
      subject?: string;            // instead of the standard (bilingual) subject
      message_en?: string; message_ar?: string; // put first in the English and the Arabic part
      attach_statement?: boolean;  // attach the customer's open items (a statement at the day of the reminder)
      hold?: boolean;              // escalation: the customer goes on credit hold when this level goes out
    }[];
    offsets?: number[];            // settings saved before levels: each a level with the standard text (still accepted)
  } }
```

- **Levels per invoice.** An open invoice reaches the latest level its days from the due date allow; only that level is
  sent (an invoice found 40 days late gets the 30-day level, not three emails) and each level at most once per invoice:
  it is claimed in the email log (`overdue_14`, `before_3`; unique per invoice) before sending, so older stages keep
  their meaning. A failed send stays in the log and is not retried. Released retention counts from its release and has
  levels of its own (`overdue_14:2027-01-10`; [SALES-ORDERS.md](SALES-ORDERS.md#retention)).
- **One letter per customer.** A customer whose invoices just reached a level gets one email at the highest level among
  them, listing every invoice of it that reached a level (number, what is due, the due date, its link), the total due
  per currency and the invoices' PDFs (up to 10), with the statement of open items when the level says so. Beyond 20
  invoices the letter lists the 20 due first, counts the others in its number and total, and attaches the statement.
  Credit the customer has not used yet (credit notes, overpayments, advances) is named per currency. The letter
  is claimed on the customer for the day (`dunning:{day}`), so two automation runs at once send it once; it is logged
  on each invoice (`reminder`) and on the customer's timeline (`dunning`).
- **Pauses.** A customer (`dunning_pause: { until?, reason? }` on the customer: a dispute, a promise to pay) or one
  invoice (`PUT /invoices/:id/reminders` with `{ pause: { until?, reason? } }`, `{}` resumes; "Pause the reminders" on the
  invoice) gets nothing until the day given (included) or until resumed.
- **Escalation.** A level with `hold` puts the customer on credit hold once its letter is sent (audit
  `customer.credit_hold`): new invoices and orders then need an owner's or admin's reason. Automation rules on the
  invoice `overdue` event can still create a task for someone ([CUSTOMIZATION.md](CUSTOMIZATION.md)).

## WhatsApp

A [configured template](MESSENGERS.md#customer-templates) replaces the scheduled email for a customer
who opted in for that number and language. Reminders use the same levels, pauses, escalation and claims.
The single body parameter links to up to 20 invoice PDFs and the optional statement. Prepare the wording
in Meta. Email subject and message overrides apply only to email.

"WhatsApp" on the send-and-share card (invoices, quotes, sales orders, delivery notes) and on the customer portal card
opens WhatsApp in the member's browser or phone with the customer's number and a short bilingual text with the customer
link (`POST /invoices/:id/whatsapp` and the like return the link and the number; nothing is sent by the server). Details:
[STATEMENTS.md](STATEMENTS.md#whatsapp).

## Assistant and MCP tools

| Tool | Access |
| ---- | ------ |
| `list_quotes`, `list_recurring` | Read |
| `create_quote`, `convert_quote_to_invoice`, `create_recurring_invoice`, `pause_recurring` | Write |
| `send_invoice_email`, `send_quote_email` | Critical (sends to customers) |

## Limitations

- Quotes are never deleted; decline them instead.
- Emails are plain text (bilingual) with the PDF (and, for invoices, XML) attached.
- PDFs carry no company logo yet; the printed view and the share link show it.
- Automation runs only when a member (or an API token) triggers it; there is no background run while
  everyone is offline.
