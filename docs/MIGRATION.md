# Moving from Zoho Books, QuickBooks Online, Xero or Tally

Settings → Import / Export → **Move from Zoho Books, QuickBooks, Xero or Tally** brings a company's
books over at a **cut-over date**. Zoho Books, QuickBooks Online and Xero are read through their
official OAuth 2.0 APIs (read-only scopes). Tally is read from a TallyPrime XML export the user uploads.

Only owners and admins can do this, and only in a signed-in session: API tokens, AI connectors and the
messenger assistant cannot. (The CSV mapping in the same tab remains for spreadsheets and partial imports.)

## What comes over

| From the old app | Here |
| ---------------- | ---- |
| Chart of accounts | Each account maps to one of ours: suggested by name and type, changeable in the wizard. "New account" adds a custom account with the source name and a free code in the right range. The account the old app itself marks as the control account of its customers or suppliers (Zoho's types `accounts_receivable` and `accounts_payable`, QuickBooks' "Accounts Receivable" and "Accounts Payable", Xero's system accounts `DEBTORS` and `CREDITORS`, Tally's debtors and creditors) stays on 1100 or 2000: later payments of the open documents clear those, so another target (a new account included) blocks the import. Any other account is a free choice, whatever its name: "VAT Receivable" is suggested for 1300, "Retention receivable" for 1105, "Loan payable to director" as a new account. Our bank accounts' codes (1010, 1011, …) are targets too. |
| Trial balance at the cut-over | **One opening journal** dated on the cut-over, posted to the mapped accounts. More than 99 accounts split into several journals that balance through account 3999 "Opening balance clearing" (net zero). A rounding difference up to AED 1 goes to 3999; a larger one blocks the import. A trial balance that cannot be read (or comes back empty while there are open documents) blocks the import. A cut-over in a filed VAT period or in closed books is refused at import (`409 period_locked`). |
| Contacts | Customers (existing ones are reused: matched on the name among those with the TRN, else on a TRN only one customer has, else on the name). Members of a VAT group share a TRN: a contact that fits several customers blocks the import until the right customer has that name; one matched by TRN under another name is listed. Suppliers stay as names on their bills. |
| Items | Items (matched on name). Stock quantities are not moved. |
| Invoices and credit notes **open** at the cut-over | Issued documents with their **original numbers**, lines, VAT categories and the customer snapshot. Whatever was already paid before the cut-over is carried as one prior payment, so the amount due matches the source **as of the cut-over** to the fils (Xero and QuickBooks report today's balance; what was paid or credited after the cut-over is added back). |
| Bills and supplier credits **open** at the cut-over | Unpaid purchases (expenses) for the open amount, out of VAT scope. Bills keep the source due date for ageing and the cash forecast. |
| Documents **settled** by the cut-over | A read-only, encrypted **archive** (Settings → Import / Export, search by number or name). Not in the books, not in VAT. |
| Documents dated **after** the cut-over | Nothing; they are counted in the report. Keep using the old app until the cut-over, then switch. |

Tax codes map to the UAE VAT categories S (standard 5%), Z (zero-rated), E (exempt) and O (out of
scope). The wizard suggests a category from the code's name and rate; the user reviews it.

Discounts, shipping, adjustments and roundings on open sales documents come over as lines with their sign, each with the VAT the
source gives it. Tally, and QuickBooks where its tax codes cannot be read, state the VAT of the whole document only: 5%
is put on all lines, or on all but the one without which 5% gives that VAT (government fees of 500 beside a sale of 1,000 with
VAT of 50). A price with too many decimals to give the amount back (1,200 screws for 1,000) becomes one unit at the whole amount.

When the lines still do not give the source's total and VAT (VAT rounded line by line, a tax code mapped to another rate), the
document comes over as one amount with the source's total, VAT and balance, split as below, and the check lists it to look at
(`document_by_total`: `count`, and `numbers` of the first 20). VAT is 5% of the net of its category, so some
VAT rounded line by line can stay in the net: VAT of 1.02 on two items of 10.10 comes over as 20.21 and 1.01. The nearest VAT
that 5% of a net gives is taken, and the list shows both: `E1 (VAT 1.02 / 1.01)`. When the source states no VAT for the document,
that of its lines counts, unless they come to the total without it (a reverse charge).
Prices the source says include VAT hold it, whether or not it states the document's VAT. A document without lines is brought over the same way. Only an open balance above the total, or a total that cannot be read, blocks the import.
The only prior payment recorded is the difference between the source total and the amount open.

### Provisions for employees

End-of-service gratuity, leave salary and air tickets provided for in the old books go to the accounts payroll measures: 2300, 2330
and 2340 (or the code the chart shows for a role account). The wizard suggests them by name, also for accounts the old app
calls "payable". The first pay run approved here takes these amounts over as provisions already made and posts only the
difference to what the employees have earned, and the final settlements empty them
([PAYROLL.md](PAYROLL.md#provisions-made-before-payroll-ran-here)). With an opening journal of your own, credit the same
accounts and let its memo begin with "Opening balances". Enter each employee with their real joining
date. An amount kept on an account of its own instead is not taken over: payroll would provide for the past service again.

### How imported documents behave

Imported invoices, credit notes and purchases carry `imported_cutover` (the cut-over date). This is a
database column set only by the move and by open items from a spreadsheet (below, with the same safeguards), never on
a document entered here, so it cannot be used to keep a document out of VAT.

- **Ledger.** Their value is already inside the opening receivables and payables, so issuing them
  posts nothing. Only payments dated **after** the cut-over post (Dr bank / Cr receivables, a refund
  of a credit note Dr receivables / Cr bank, a bill paid Dr payables / Cr bank). A payment or paid
  date on or before the cut-over is refused (`before_cutover`), and the carried prior payment cannot
  be deleted (`409 opening_settlement`). Credit applied between an imported document and one made here settles both; on
  the cash basis that day books the sale or cost of the one made here against receivables or payables
  ([LEDGER.md](LEDGER.md#credit-applied-on-the-cash-basis)).
- **Credit and advances.** Apply them strictly after the cut-over of both the bill and any
  imported supplier credit. This includes credit applied by a payment batch. An application on the
  cut-over date returns `422 date: before_cutover`.
- **Corrections.** An imported purchase keeps its posted details even before any payment. You can
  change notes and due dates and record payments. A wrong document is
  [deleted and imported right](#correcting-what-was-brought-over); what already counts on one is corrected by an
  adjustment in an open period.
- **Bank.** Matching a bank line dated after the cut-over to an open imported bill sets its paid date
  (bank transfer), so the payment posts; undoing the match clears it again. The line must pay the
  whole bill in its currency; part payments of imported bills are not supported.
- **Backups.** A backup marks them with `imported_cutover`; restoring a backup skips them
  (`not_restorable`), since without their opening journal they would be booked twice.
- **VAT.** They are left out of VAT returns here: their VAT belongs to the old app's report. When the cut-over falls
  within a VAT period, the return of that period takes that report's figures
  ([TAX-FILING.md](TAX-FILING.md#the-period-you-moved-in)). What happens to them after the cut-over is yours: see
  [The VAT in what is brought over](#the-vat-in-what-is-brought-over).
- **E-invoicing.** They are never submitted (`409 imported`) and show a "Brought over" badge.
- **Numbering.** Our invoice and credit-note sequences continue after the highest imported number. A
  number that already exists here gets the source as a suffix (`INV-0001-XERO`, then `-2`, `-3`… if that
  is taken too) and the report says so.
- **Dashboard.** Their revenue is not counted again; what is still due counts in receivables.

### The VAT in what is brought over

A document brought over keeps the VAT in its total, though no return here declares it again, because what happens to it
later changes the VAT of an open period:

- a **credit note** on an invoice gives its VAT back in box 1 and in the books on the day of the note (Decree-Law
  8/2017 Arts. 61-63), at most the VAT the invoice holds;
- a **bad debt** relieves the VAT of what is unpaid (Art. 64(1)), and the rest is the cost, once that VAT was reported and
  paid: in the return of the period you moved in, filed here, or in one of the old app's, which you confirm once per invoice
  ([TAX-FILING.md](TAX-FILING.md#bad-debt-relief));
- a **bill** still unpaid six months after its due date gives its input tax back (Executive Regulation Art. 54(2)) in
  the return of that day, and recovers it when it is paid; a supplier's bad-debt notice works as on any bill. Only days
  after the cut-over count. What the old app had taken back by then is never taken back again, and is recovered here as the
  bill is paid, once: all of it when the six months ended by the cut-over, else nothing, unless the opening item says how
  much (`vat_taken_back`). Taken back less than was due, the rest goes back on the first day here. The recovery books Dr
  1300, Cr 1310: put what the old app held as input VAT taken back on 1310 in the opening journal. Days closed or filed
  when the company was upgraded to this rule (`companies.ledger_rules2_from`) keep their figures: there a bill whose six
  months had ended by the cut-over recovered nothing;
- a **bill without a due date** in the source gets one, as its six months run from it: from its own credit period (Tally),
  else its supplier's payment terms, else your company's. The check lists the last ones (`bill_due_by_terms` with `count`,
  `days` and up to 20 `numbers`; `due_by_terms` for a spreadsheet): correct the terms, or the due date on the purchase later;
- a payment changes nothing about it.

An invoice is stored as a standard-rated line of the net whose 5% is the VAT, and an out-of-scope line of the rest, which
add up to the total to the fils. An old app that rounds line by line may state a little more VAT than 5% of the net:
up to 1% of it (or 0.05) stays in the total. A bill keeps the VAT stated, as far as its amount was still open; enter only
input tax you recovered.

Where the VAT comes from: the document's lines and tax in a move; the column or the answer in a spreadsheet (below). A
move warns when open documents came without lines and without VAT (`document_without_vat`, with `count` and up to 20
`numbers`).

**Entering it later.** A document that came as one amount without VAT takes it once, on the invoice's page or the
purchase's (`POST /invoices/:id/opening-vat` or `/expenses/:id/opening-vat` `{ vat }`, accountant, signed-in session),
until a credit note, a bad debt or a supplier's notice used it (`409 opening_vat`). More than 5% in the amount is
refused (`422 vat: out_of_range`), and so is a bill whose reduction would fall in a filed or closed period
(`409 period_locked`). For a bill `vat` is the input tax in what was open at the cut-over. The total, the balance and
the opening journal stay. Audited `invoice.opening_vat_entered`, `expense.opening_vat_entered`.

### The checks

Before anything is written the wizard shows a dry run: counts, the trial balance totals, and
receivables and payables in the trial balance against the open documents. A mismatch is shown (for
example documents in another currency, or a manual journal to the receivables account), and the user
decides. "Check again" re-runs the dry run with the edited mapping. **Import** writes everything in one
database transaction, together with the move's "done" state; one import runs per company at a time
(another gets `409 busy`), so concurrent requests cannot bring anything twice.

The first opening fixes **one cut-over date per company**, including a move with a trial balance
and no open documents. Repeat the move with the same source and date. The import remembers each
source id in `migration_records` and skips the existing opening. A second trial balance from another
connector or a different cut-over appears in `report.blocking` and cannot be applied (`409 cannot_import`).
Spreadsheets share the date, which can be [corrected](#correcting-what-was-brought-over) while nothing counts on it. If an old
opening is wrong after that, reconcile the control accounts and correct the books in an open period. Re-importing does not replace an earlier opening or a filed return.
Keep the source trial balance and supporting documents (Tax Procedures Executive Regulation,
Cabinet Decision 74 of 2023, Article 2).

## Open items from a spreadsheet

For an app without a connector here (or a manual ledger), Settings → Import / Export → **Open invoices and bills at the
cut-over** brings in the customers' invoices and credit notes, or the suppliers' bills and credit notes, still open at
the cut-over, from the old app's aged receivables or payables export (CSV or XLSX, mapped in the browser: number, date,
due date, customer or supplier, TRN, currency, exchange rate, total, the VAT in the total, what is still open, a the input VAT already taken back on a bill, a type
column for credit notes). Step by step: what and when, the file, the columns, then a check before the import. A CSV is read as UTF-8 or UTF-16, else the Windows encoding of Arabic (1256) or
Western (1252) Excel, whichever gives whole words.

Map a credit flag such as `IsCredit` or a document type. `TRUE`, `Yes`, `1`, `Credit Note`, `CN`,
`Credit Memo` and `Return` all reduce the balance. `FALSE`, `No`, `0`, `Invoice`, `Bill` and a blank
cell leave a positive amount as debt. A negative open amount also denotes a credit. The preview
flags unrecognised values by line so you can correct the file or choose the right column.
The order of day and month comes from the file when one of its dates can only be read one way (`25/11/2026`) and then
holds for every row; when nothing in the file shows it, the step asks. The purchase, CRM and marketplace imports read
dates the same way (`dateOrder` in `web/src/lib/importers.ts`).
If you change the document type, cut-over date, file, date format or column mapping, run the
check again. The confirmation applies to the rows and opening account in the latest check.

They behave exactly as the documents a move brings over (above): issued with their numbers and `imported_cutover`,
posting nothing (the opening journal holds them), out of VAT returns and e-invoicing; statements, ageing, reminders and
the portal show them, and payments after the cut-over clear them (Dr bank, Cr 1100; Dr 2000, Cr bank). An invoice carries
its total, with what was settled before as one payment on the cut-over; a bill is its open amount
(as a move brings it), linked to the supplier profile that fits it. New customers are created. A row
belongs to the customer of its name among those with its TRN, else to the only one with that TRN (listed in `matched`:
`{contact, customer}`), else to the one of its name; when several fit, as members of a VAT group do, the check answers
`422 rows.N.contact: several_customers`. Two names with one TRN in the file, neither here yet, stay two customers. Our numbering continues after the imported numbers.

**VAT.** A VAT-registered company says what VAT the totals hold ([The VAT in what is brought
over](#the-vat-in-what-is-brought-over)): a column with the VAT of each document (`vat`), and for the rows without it one
answer, *These totals include 5% VAT* or *These totals include no VAT* (`"vat": "included" | "none"`). Without either the check
answers `422 vat: required`; nothing is guessed. A company not registered for VAT is not asked, and VAT in its file is
refused (`422 vat: requires_vat_registration`).

Safeguards, because such a document never reaches a VAT return:

- Owners and admins only, in a signed-in session (never an API token or a messenger link: `403`).
- **One cut-over per company.** The first import (or move) fixes it; another date answers `409 cutover_fixed`
  ([correcting it](#correcting-what-was-brought-over)).
- **An opening journal on that day** (the old app's trial balance) must be posted first (`409 no_opening_journal`).
  The check compares it with the documents (1100 for invoices, 2000 for bills; those already brought in count with
  what they had open at the cut-over, whatever was paid since) and shows the difference (AED 1 tolerance); importing
  with a difference is the user's decision. This journal may carry the VAT owed or to be recovered on 2100 and 1300
  ([LEDGER.md](LEDGER.md#journals)).
- Every document dated on or before the cut-over (`422 rows.N.date: after_cutover`).
- Refused once the company has a document of its own (sales, self-billed or purchase) dated on or before the cut-over,
  a filed VAT return starting on or before it, or closed books over it (`409 documents_before_cutover`,
  `409 period_locked`). The import re-checks this holding the company row, so nothing slips in between.
- Rows are checked one by one (`422 rows.N.field`: numbers up to 60 characters, positive amounts in fils up to
  1,000,000,000,000, what is open never above the total, a known currency with a rate for any but AED, a valid TRN).
- **Reruns add nothing**: an invoice whose number this customer already brought in at this cut-over, or a bill of the
  same supplier, kind and number, is counted as `already`. Repeating a new bill in the file gives
  `422 rows.N.number: duplicate` even with two spellings of a supplier sharing a TRN or profile.
  An invoice number used by another document is refused
  (`422 rows.N.number: taken`).
- Audited (`opening_items.imported`: kind, cut-over and counts).

`POST /api/companies/:cid/opening-items/preview` and `/opening-items/import` take
`{ cutover, kind: "invoices" | "bills", vat?: "included" | "none", rows: [{ number, date, due_date?, contact, trn?,
currency?, rate?, total?, vat?, vat_taken_back?, open, credit? }] }` (at most 2,000 rows; `vat_taken_back`: bills, of the
input tax on what is open, `422 rows.N.vat_taken_back: out_of_range` above it) and answer `{ cutover, kind, new, customers_new,
already, amount, due_by_terms: { count, days, numbers }, checks: { account,
journal, documents, difference, matches } }`.

## Correcting what was brought over

**A wrong document** (two rows swapped, another customer, a wrong amount) is deleted on its own page by an owner or admin, in a
signed-in session, with a reason: `POST /api/companies/:cid/opening-items/:id/delete` `{ reason, updated_at? }` → `204`, for an
invoice, a credit note or a bill. It posted nothing, so the ledger and the VAT returns stay. Run the import again with the
corrected rows: those still here count as `already`, the deleted ones come in, and the check compares the totals again. An
invoice gives its number back, and a move run again brings the document too. The deleted row stays encrypted in the trash
without being restorable (`409 opening_deleted`). Refused:

- `409 opening_in_use`: a payment after the cut-over, a refund, applied credit, a credit or debit note (a draft too), a bank
  match, a write-off, a supplier's notice, an active payment link, a direct debit, or an approved or filed return that gave the
  bill's input tax back. Undo that first;
- `409 in_payment_batch`: a payment batch pays the bill;
- `409 period_locked`, `409 documents_before_cutover`: an import could not bring the right document any more.

**A wrong cut-over date.** Enter the right date in the import: it answers `409 cutover_fixed`, and **Change the cut-over**
moves everything there: `POST /api/companies/:cid/opening-items/cutover` `{ cutover, reason }` → `{ cutover, documents,
journals }`. The documents and what was settled on them before take the new day. Each journal dated on the old cut-over is
reversed on that day and entered again on the new one. Amounts stay: they are those of the old app on the right day. Refused:

- `409 cutover_declared`: a VAT or Corporate Tax return ending on or after either day is approved or filed;
- `409 ct_return_approved`, `409 period_locked`: a Tax Group's return counted one of the days, or the books are closed over one;
- `409 documents_before_cutover`: the company has a document of its own on or before the new day;
- `409 cutover_documents`: documents brought over are dated after the new day, or were paid or, by a supplier's notice of a bad
  debt, written off on or before it (the first 20 are named). Remove such a notice first and record it again afterwards;
- `409 cutover_reversal`: a reversal of an opening journal, which the message names, waits for approval. Approve or reject it
  first.

Both are audited with the reason (`opening_items.deleted`, `opening_items.cutover_changed`).

## Choosing the cut-over date

**The last day of a VAT period is the simplest.** The old app then reports everything up to it, and the first return
here has documents entered here only. On any other day the period has one return for both apps: it is filed from here and
asks for the old app's VAT figures from the period's first day to the cut-over, box by box, before it can be approved
([TAX-FILING.md](TAX-FILING.md#the-period-you-moved-in)). Take the old app's VAT report for those days while you can still
open it. The wizard and the open items form say so beside the date.

The cut-over cannot be in the future. Enter everything up to that day in the old app first; after it, enter new
documents here only.

For **Zoho Books** the cut-over is always today, so move on the last day of a VAT period to avoid entering figures: its lists report today's balances without settlement
dates, so an earlier day cannot be reconstructed (`must_be_today`). Xero and QuickBooks can move as of
an earlier day: payments, applied credits and allocations dated after it are added back to each open
document's balance. Xero [invoices](https://developer.xero.com/documentation/api/accounting/invoices)
and [credits](https://developer.xero.com/documentation/api/accounting/creditnotes) must have
`AUTHORISED` or `PAID` status. Documents awaiting approval (`SUBMITTED`) and unknown statuses
are skipped. Tally works from the vouchers in the export.

## Security

- The OAuth `state` is 256 random bits, stored only as a SHA-256 hash, single use (claimed before the
  code is exchanged, so the same callback arriving twice goes on once and never fails the move), bound to
  the company and the user who started, and valid for 30 minutes. A callback with any other state is refused.
- Access and refresh tokens are sealed with the company key (like every company record) and kept only
  during the move: they are deleted when the import is done or fails, and every move row is deleted
  after 24 hours whatever its state.
- Everything read from the source (the snapshot used for the dry run, the archive) is sealed with the
  company key and covered by key rotation.
- All calls to the providers go through the server's outbound policy: https only, and with
  `DATA_RESIDENCY=ae` only to hosts in `RESIDENCY_ALLOWED_HOSTS` (see below). A rate-limited answer
  (429) is retried after the provider's `Retry-After`, up to five times.
- Audited: `migration.started` (source, cut-over), `migration.completed` (source, counts),
  `migration.failed` (source). No names, amounts or tokens go into the audit log.
- At most 20 moves per company per hour.

## Server setup (operator)

Each provider needs an OAuth app: the company's own, or the operator's for every company. A source
without either shows as "Not set up". Tally needs nothing.

**The company's own app (panel).** An owner or admin registers the app with the provider (steps below,
same redirect URI) and enters its client ID and secret in **Settings → Services → Apps for moving**,
which also shows the redirect URI to copy. The company's app replaces the operator's for that provider;
removing it brings the operator's back. The apps are sealed with the company key
(`companies.migrate_enc`, re-sealed by key rotation), the secret is write-only (kept, when not entered
again, only for the same client ID), API tokens cannot reach them, and changes are audited as
`migration.app_saved` / `migration.app_removed` (the provider only). There is no connection test: these
providers have no call an app can make without a user signing in, so the move checks the app when it
starts (the provider's sign-in page refuses an unknown client ID; the code exchange, a wrong secret).
The OAuth callback runs in the member's session, which opens the company's app with the company key.

**The operator's apps (environment)**, the default for companies without their own:

The redirect URI for all three is:

```
${PUBLIC_URL}/migrate/callback          e.g. https://books.example.ae/migrate/callback
```

`PUBLIC_URL` must be the https address users open. Set the variables in `.env` (both of a pair, or
neither; the server refuses to start with only one):

```
ZOHO_CLIENT_ID=     ZOHO_CLIENT_SECRET=
QBO_CLIENT_ID=      QBO_CLIENT_SECRET=
XERO_CLIENT_ID=     XERO_CLIENT_SECRET=
```

**Zoho Books.** In the Zoho API Console create a *Server-based Application* with the redirect URI
above. In its settings turn on **Multi-DC** so users in every data centre can sign in; the user picks
the data centre (`.com`, `.eu`, `.in`, `.com.au`, `.jp`, `.ca`, `.sa`, `.uk`) in the wizard. Scopes
requested: `ZohoBooks.settings.READ`, `contacts.READ`, `invoices.READ`, `creditnotes.READ`,
`bills.READ`, `debitnotes.READ`, `accountants.READ`, `reports.READ`.

**QuickBooks Online.** In the Intuit developer portal create an app with the *Accounting* scope and
add the redirect URI under the keys. Development keys work only with sandbox companies (tick
"QuickBooks sandbox company" in the wizard); production keys only with real companies. Scope:
`com.intuit.quickbooks.accounting`.

**Xero.** In the Xero developer portal create a *Web app* with the redirect URI above. Scopes:
`offline_access accounting.settings.read accounting.contacts.read accounting.transactions.read
accounting.reports.read`. If the organisation has more than one Xero tenant connected, the first one
is read.

**Data residency.** With `DATA_RESIDENCY=ae`, add the hosts of the providers you offer to
`RESIDENCY_ALLOWED_HOSTS`:

- Zoho: `accounts.zoho.<dc>` (Canada: `accounts.zohocloud.ca`) and `www.zohoapis.<dc>`;
- QuickBooks: `oauth.platform.intuit.com`, `quickbooks.api.intuit.com`,
  `sandbox-quickbooks.api.intuit.com`;
- Xero: `identity.xero.com`, `api.xero.com`.

These services are outside the UAE: moving data from them brings it in, and only the OAuth code,
tokens and read requests go out.

## Tally

In TallyPrime: *Export → Masters and Transactions*, format **XML**, for the company and a period that
ends on or after the cut-over. Upload the file in the wizard (up to about 6 MB; split a larger export
by period and run the move once per file, which brings nothing twice).

- Groups map to account types through Tally's primary groups; ledgers become accounts. Party ledgers
  under Sundry Debtors and Sundry Creditors become contacts, and their balances roll into receivables
  and payables.
- Opening balances are the ledgers' opening balances plus posted vouchers up to the cut-over.
  Cancelled and [optional vouchers](https://help.tallysolutions.com/create-optional-voucher/)
  do not affect balances, documents or settlements.
- Sales and Credit Note vouchers become invoices and credit notes, Purchase and Debit Note vouchers
  bills and supplier credits.
- Open amounts come from **bill-wise details** (New Ref against Agst Ref). When a purchase
  [splits into several references](https://help.tallysolutions.com/credit-purchases/), the importer
  nets each reference separately for that party and adds the remainders. Entries against a reference count with their
  sign, so a receipt that bounced and was reversed settles nothing. The due date is the earliest of the references still
  open, by their credit period (`BILLCREDITPERIOD`: days, weeks, months or a date), else by the party's own. A bill has one
  due date, so the input tax of one with several outstanding parts follows the earliest: 1,050 with 525 due in January and
  525 in April gives its whole 50 back six months after January. When that matters, bring it over as several rows of the
  spreadsheet (`B-1/1`, `B-1/2`), each with its part, VAT and due date. Without bill-wise details every document
  goes to the archive and the report warns that receivables come over as one balance.

## Limits

- The importer reads up to 200 pages per list from Zoho Books or QuickBooks Online and 500 from
  Xero. A list that continues beyond that limit or promises more data on an empty page fails
  the move. No incomplete preview is available to import. Zoho supports both forms of
  [page context](https://www.zoho.com/books/api/v3/invoices/).

- The opening balances are taken in AED as the source's trial balance reports them. Foreign-currency
  documents keep their currency and the source's exchange rate; the receivables and payables checks
  then show any revaluation difference.
- Stock quantities, fixed-asset registers, bank rules, recurring profiles, attachments and payroll
  are not moved. Enter each item's quantity and cost as opening stock and tick that its value is in the opening journal:
  the trial balance brought it to 1200 already ([ITEMS.md](ITEMS.md#ledger-postings-itemspostings)). **Inventory →
  Valuation** shows the ledger balance of 1200 beside the items and says when the two differ.
- For Zoho, archived documents keep their header (number, date, contact, totals, status) without
  lines, to save API calls.
- Tokens are not refreshed: a fetch that takes longer than the provider's access-token lifetime
  (Zoho and QuickBooks 1 hour, Xero 30 minutes) fails and is started again.
- The connection to the old app is never written to: all scopes are read-only.
