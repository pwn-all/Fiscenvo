# Getting paid: statements, ageing, credit control

Knowing who owes what and chasing it, for customers and suppliers. Statements and ageing come from the documents
themselves, so they agree with the customer portal ([PORTAL.md](PORTAL.md)) and with the ledger's control accounts
(1100 receivables, 2000 payables). Payment reminders with levels and pauses are in [SALES.md](SALES.md#payment-reminders);
open invoices and bills brought in at a cut-over from a spreadsheet are in
[MIGRATION.md](MIGRATION.md#open-items-from-a-spreadsheet).

## Statements of account

A **customer's** account is its issued invoices and credit notes, the payments and refunds on them and what was written
off as a bad debt (and recovered), line for line as its portal shows it (`portal::statement`). A deemed supply asks
nobody for anything and is left out. An overpayment given back to the original payment is a refund line. Credit applied
between an invoice and a credit note moves no money and is left out (both documents count in full).

A **supplier's** account (the supplier profile, and the bills linked to it or, unlinked, the one profile that fits them)
is the other way round: a bill raises what we owe, a payment lowers it; a supplier credit note lowers it and money it
pays back raises it; an advance paid ahead lowers it. A purchase paid when bought shows the purchase and its payment.
Approved purchases only; reversed ones are out of the books and out of the statement.

Per currency (never converted), a statement shows:

- **Activity** (`type=activity`): the balance brought forward (every line before `from`), the period's lines with a
  running balance, the closing balance. An invoice or credit note counts from the day 1100 books it (its date of
  supply) and shows its own date, the one the customer has on it, with the day it counts from ("supplied on"): an
  invoice supplied on 30 March and issued on 2 April is on the 31 March statement, dated 2 April. The portal's
  statement does the same; the PDF, Excel and CSV show the document's date.
- **Open items** (`type=open`): the documents still open at the end of `to` with what each still asks: its total less
  every payment and credit applied by then and what was written off (less recovered). They add up to the closing
  balance (credit applied counts on both of its documents here, on neither in the activity). An invoice is open from
  the day it is booked, its date of supply (as in 1100); receipts recorded before that day (on invoices issued before
  the rule that a receipt before the supply goes through an advance) appear as an advance until then, net of completed
  refunds. Applying a credit requires
  both documents to have been issued by the application date. Automatic settlement uses the later issue date.
- On both: the **ageing** of what is open by due date (not yet due, 1–30, 31–60, 61–90, over 90 days). A credit note
  and an advance are never past due.

`to` is today and `from` the first of its month unless given. The PDF is bilingual (English and Arabic headings, one page
per currency, the ageing under the closing balance), the XLSX has a sheet per currency, the CSV one row per line with the
currency first.

### Sending statements

- **One customer** (`POST /customers/:id/statement/email`): the statement as a PDF attachment and a short bilingual
  email with the balance per currency; logged on the customer (its timeline shows it).
- **Many customers** (`POST /statements/email`, "Send statements" on the customers list): the chosen customers, or every
  customer the filter keeps: `balance` (something owed or credited at the end), `overdue` (an invoice past its due date
  on that day) or `all` (also customers with only lines in the period). Each gets its own statement in each of its
  currencies. Customers without an email address are reported (`no_email`), as are failed sends. 20 runs an hour per
  company; at most 1,000 customers per run (`more: true` beyond).
- **Each month** (Settings → Payments, or Sales → Recurring invoices: Monthly statements; sales settings `statements`): from the chosen day
  (1–28), the last calendar month's statement goes to every customer the filter keeps, once: each send is claimed by a
  row (`statement:YYYY-MM` on the customer) before it goes, so two automation runs at once send it once, and a customer
  claimed by a failed send is not retried that month. It runs with `POST /automation/run`, like every job that needs the
  company key ([SALES.md](SALES.md#automation-without-server-held-keys)).

## Ageing (aged receivables and payables)

Accounting → Reports → Aged receivables / Aged payables, and `GET /ledger/reports/aged-receivables|aged-payables`:

- Retention released is due from its release, not from its invoice's due date
  ([SALES-ORDERS.md](SALES-ORDERS.md#retention)). A document has one due date: while part of the invoice itself is
  unpaid, that is the invoice's.
- **As at any day** (`as_of`): payments, credit applied and write-offs dated after it are ignored.
- **By due date** (default) or **by document date** (`by=date`), in buckets of one's choice (`buckets=30,60,90`: one to
  six ascending day counts up to 999).
- **Per customer or supplier and currency** (the amounts in that currency), with the AED total of each row (at each
  document's own rate less the AED amounts actually cleared, including settlement rounding) and AED totals per bucket. Every document behind each figure is in `items` (the drill-down: a cell
  lists exactly its documents; the party's name opens its statement).
- **Reconciled** with the ledger (accrual basis): the control account on that day (1100, or 2000), the open documents,
  for payables what stock receipts and landed costs booked before their bill ("received, not billed": stock postings to
  2000; `unbilled` lists them receipt by receipt with the order, its supplier and the days they wait), the exchange revaluation of foreign-currency documents on the day of a revaluation run (`revaluation`: the run
  restates 1100 and 2000 at its rates and is reversed the next day, while the documents stay at their own rates), and
  the difference. A difference is the opening journal of documents not brought in, or a journal posted to the account
  itself. By document date, an invoice ages from the day it is booked.
- **From the day they are booked**, like the account: an invoice from its date of supply, a purchase from the day it
  counts (the later of its date, its supply and the day it was received, or its VAT return date). What was paid on one
  before that day is shown as an advance. A statement of account goes by the supplier's document date.
- Aged payables cover bills and supplier credit notes; advances are money held by the supplier (1450), not payables, and
  are left out (the supplier statement shows them).
- PDF, XLSX (summary and detail sheets) and CSV (the documents). Management packs offer both as standard sheets
  ([REPORTS.md](REPORTS.md#management-packs)).

## Credit control

A customer has a **credit limit** in AED (`credit_limit`, two decimals; empty: none) and a **credit hold**
(`credit_hold`), set by an owner or admin: another member's edit of the customer keeps them as they are (going past them
needs an owner or admin too). Sales settings `credit` (Settings → Payments, or Sales → Recurring invoices) decide what
happens:

| `mode` | A new invoice or confirmed sales order that takes the customer past its limit, or any while on hold |
| ------ | ---- |
| `off` (default) | nothing is checked; the customer page still shows the figures |
| `warn` | issued or confirmed; the warning is kept on the document (`credit_check`, outcome `warned`) |
| `block` | refused: `409 credit_limit_exceeded` (with the amounts) or `409 credit_hold` |

On hold, a document is refused in both `warn` and `block`. An **owner or admin** may go ahead with a reason
(`credit_override_reason`, 3–500 characters, in the issue body, the order's status change, edit or variation or, for an
invoice waiting for approval, the approval: [PURCHASING.md](PURCHASING.md#approvals)): the reason is kept, sealed,
on the document (`credit_check`, outcome `overridden`, with who and when) and the audit log records `customer.credit_override`
(ids only). Anyone else gets `403` with a reason, and so does an API token without the `full` scope.

**Exposure** is what the customer owes as of today in the UAE (in AED, each document at its own rate). An issued
invoice counts from the moment it is issued, even dated ahead; credit notes, payments and write-offs lower the balance
only from their effective dates. Add, with `include_orders`, what its confirmed sales orders still hold that no invoice bills yet
(an order invoiced in full holds nothing, also when its goods came back and were credited; an advance credited, and work or
goods a credit note gave back to be billed again, are held again until the order is closed),
plus the new document (what it leaves owing). The limit itself is allowed (AED 1,050.00 against 1,050 passes; 1,050.01
does not). Checked on:

- **Issuing an invoice** (and a debit note): not a credit note (it lowers what is owed), an advance asked for first (a
  tax invoice for a deposit), a deemed supply or a sale paid as it is issued (a point-of-sale sale takes no credit, even
  from a customer on hold). An invoice that bills a sales order takes its amount off what the order still holds, so the
  order is not counted twice.
- **Confirming or reopening a sales order.** Reopening checks just what remains unbilled. If the limit or
  hold blocks it, an earlier override cannot authorise the new commitment. Earlier checks stay on the order.
- **Raising a confirmed sales order**, by editing it or adding a variation: the order counts once, with its new amount. A
  change that does not raise what the customer owes is never refused.

The check locks the customer's row in the transaction that issues or confirms, so two documents at once never both use
the same room under the limit: the second waits, then counts the first. Every time a limit is exceeded the automation
event `customer.credit_exceeded` is queued (rules can notify, email or create a task: [CUSTOMIZATION.md](CUSTOMIZATION.md)).
A recurring invoice that would be issued past the limit stays a draft, its schedule pauses with the reason and the
owners and admins get an email. A payment-reminder level may put the customer on hold
([SALES.md](SALES.md#payment-reminders)).

## WhatsApp

"WhatsApp" next to "Send by email" (invoices, quotes, sales orders, delivery notes) and on the customer portal card opens
WhatsApp with the customer's mobile number and a short text in English and Arabic: the document's number, one amount
(what is still due on an invoice, what a credit note credits to the account, the total of a quote or order, none on a
delivery note) and the customer link (made or refreshed). Without a valid number (E.164, as customers store it) the phone's share sheet opens, else the text is
copied. Nothing is sent by the server: the send is logged with the document's emails (`origin: whatsapp`) and on the
customer's timeline. The link carries its key in the fragment, so whoever reads the chat can open the document, as with
an email; revoking the link (`DELETE /shares/:id`) closes it (`410`).

For automated reminders and monthly statements see [WhatsApp templates](MESSENGERS.md#customer-templates).
A consented customer with a configured template receives the link by WhatsApp. Otherwise automation uses
the existing email path. A failed send is recorded without silently sending a second message by email.

## API

| Method and path | Who | |
| --- | --- | --- |
| `GET /customers/:id/statement?from&to&type=activity\|open&format=json\|pdf\|xlsx\|csv` | Sales area | `Statement` |
| `POST /customers/:id/statement/email` | accountant; tokens `full` | `{ from?, until?, type?, to?, cc?, subject?, message?, language? }` → the email log; `424 email_failed` \| `email_try_later` \| `email_unconfirmed` ([SALES.md](SALES.md)) |
| `POST /statements/email` | accountant; tokens `full` | `{ customer_ids?, filter?: "balance"\|"overdue"\|"all", from?, until?, type?, message?, language? }` → `{ sent, failed, skipped, more, results: [{ customer_id, name, status: "sent"\|"failed"\|"no_email", error }] }` |
| `GET /suppliers/:id/statement?…` | Purchases area | as customers' (no email) |
| `GET /ledger/reports/aged-receivables?as_of&by=due\|date&buckets=30,60,90&format=json\|csv\|xlsx\|pdf` | Accounting and Sales areas | `Aging` |
| `GET /ledger/reports/aged-payables?…` | Accounting and Purchases areas | `Aging` |
| `POST /invoices/:id/whatsapp`, `/quotes/:id/whatsapp`, `/sales-orders/:id/whatsapp`, `/delivery-notes/:id/whatsapp` | accountant | `{ url, phone, number, company, currency, amount, date, pay_url }`; drafts `409 not_issued` |
| `POST /customers/:id/portal/whatsapp` | accountant | `{ url, phone, company, portal }` |

```ts
type Statement = { party: { id; name; trn?; email? }; from: string; to: string; accounts: Account[] };
type Account = {
  currency: string; opening: string; closing: string;
  lines: { date; doc_date?; kind: "invoice"|"credit_note"|"payment"|"refund"|"write_off"|"retention"|"bill"|"advance"; number; doc_id; amount; balance }[];
                                 // date: the day it counts (booked); doc_date: the document's own date when another day
  items: Item[];                 // open at `to`, by date
  aging: string[];               // not yet due, 1-30, 31-60, 61-90, over 90 (in the account's currency)
};
type Item = { doc_id; party_id; party; kind; number; date; due_date; currency; total; open; aed; days; bucket };
type Aging = {
  as_of; by: "due" | "date"; buckets: number[]; labels: string[];
  rows: { party_id; party; currency; amounts: string[]; total; total_aed }[];
  totals: string[]; total: string;  // AED, per bucket and in all
  items: Item[];
  reconciliation: { account: "1100" | "2000"; ledger; documents; received_not_billed: string | null; revaluation; difference;
    unbilled: { date; days: number; reference; description; party?; aed }[] };  // payables: receipts without their bill
};
```

Sales settings (`GET/PUT /sales/settings`, PUT owner or admin, tokens `full`) carry `statements: { enabled, day, type,
filter, message? }` and `credit: { mode: "off"|"warn"|"block", include_orders }` beside `reminders`. Customers carry
`credit_limit`, `credit_hold` and `dunning_pause: { until?, reason? }`; `GET /customers/:id` adds `credit: { limit, hold,
owed, orders, exposure, mode, include_orders }`. Issued invoices and confirmed orders that went past the limit carry
`credit_check: { limit, hold, exposure, outcome, reason?, by, at }`.

## Limits

- Statements and ageing decrypt the company's documents in memory, like every report (fine for SME volumes).
- Exposure for credit control counts open documents at their own rates (no revaluation) and no cheques not yet cleared.
- Statements go in the customer's documents' currencies; there is no converted all-currency statement.
