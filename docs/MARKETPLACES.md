# Marketplace settlements (noon, Amazon.ae and others)

noon's public seller API cannot list orders, and Amazon.ae pays out in settlements. Sellers therefore
bring the marketplace's **settlement or statement report** instead. Fiscenvo books each report once:

- the sales to customers and the refunds;
- the marketplace's fees, with their VAT;
- the payout, matched to the bank line it arrives on.

UI: **Sales → Marketplace settlements** (`/c/:cid/marketplaces`). Code: `backend/src/marketplaces.rs`,
`web/src/lib/importers.ts` (parsing and presets), `web/src/lib/components/MarketplaceImport.svelte`.

## Importing a report

1. **Report.** Choose the marketplace and the report format, then the file: CSV, tab-separated text or
   Excel (.xlsx). The file is read on the device; only the mapped lines go to the server.
2. **Columns.** These are filled in from the format and can be changed:
   - the date (with a second column used when the first is empty), the order number, the settlement or
     statement number, the currency, and the payout amount and date;
   - up to three columns that together give each line's type;
   - the amount columns, each with what it holds: customer sales and refunds (VAT included),
     marketplace fees (without VAT), VAT on the fees, other, or "depends on the row type";
   - "Fees are shown as positive amounts" flips the sign of fees when the report prints them as positive.
3. **Row types.** Each distinct type in the report, with its line count and total, gets a kind. Besides
   the four kinds above it can be a **payout** (a transfer to the bank) or **ignored** (subtotals,
   opening balances).
4. **Check and book.** The server shows what will be booked: the documents with their totals, warnings,
   and what stays in the clearing account. Here you enter:
   - the company that bills the fees and its TRN;
   - the number of the marketplace's tax invoice for the fees in this file. Choosing another file or
     marketplace clears the invoice evidence, original fee selection and overlap confirmation.
   - whether the orders are already invoices in Fiscenvo;
   - the payouts.

   **Book the settlement** then books it all. The mapping is remembered per marketplace by column names, so
   the next report with the same layout maps itself. The order of day and month comes from the report's own dates when one
   proves it, else from the remembered mapping, else you choose it.

Lines in another currency than AED, or without a date or a readable amount, are listed and left out.
Amounts are signed from the seller's side: positive is money to the seller.

### Formats

| Preset | Source of the layout | Status |
| --- | --- | --- |
| noon, statement detail report | noon help centre, "New statement detail report" (columns `statement_nr`, `order_nr`, `fee_name`, `ordered_date` … `returned_date`, `currency_code`, `net_proceeds`, `referral_fee`, `fbn_outbound_fee`, `noon_markup`, `noon_promo`, `shipping_fee`, `other_amounts`, `total_payment`) | **Unverified**: built from the help centre's table, not a real file |
| noon, transaction view export | noon help centre, "Understanding the transaction view" (`Transaction Date`, `Order Number`, `Transaction Type`, `Net Proceeds`, `Referral Fee`, `Fulfillment & Logistic Fee`, `Shipping Credits`, `Other Order Fee`, `Order Subsidies`, `Non-Order Fee`, `Non-Order Subsidy`, `Others`, `Total`) | **Unverified** |
| Amazon.ae, settlement report flat file V2 | Amazon SP-API "Report type values: settlement" (`GET_V2_SETTLEMENT_REPORT_DATA_FLAT_FILE_V2`, tab-separated; columns `settlement-id` … `promotion-id`) | Columns as documented. The values of `transaction-type`, `amount-type` and `amount-description` are not published by Amazon: the preset classifies them by rule (item price, promotions, shipping and their tax → customer money; fees and commission → fees; tax on a fee → VAT on fees; reserves, reimbursements, transfers → other) and every unknown type lands in *other*, visible in step 3 |
| Choose the columns myself | – | Any marketplace |

How each noon column is used, and **what must be checked against a real noon file**, is listed at the end.

## What is booked

### Customer money: summary documents (default)

On noon and Amazon.ae the seller is the supplier to the customer:

- noon's seller terms 4.3(c) make "the primary invoicing relationship … between you and the Customer";
  noon "may raise invoices and credit notes on your behalf" with the seller's VAT details (4.4);
- Amazon.ae's Business Solutions Agreement (S-2.1) has the seller "ensure that you are the seller" and
  include tax invoices in shipments.

A VAT-registered seller must issue a tax invoice for every taxable supply (Federal Decree-Law No. 8 of
2017, Art. 65). To a recipient that is not registered, it may be a simplified tax invoice (Executive
Regulation, Cabinet Decision No. 52 of 2017 as amended, Art. 59(5)(a)). By the time the settlement
arrives, these invoices have already been issued per order, by the marketplace on the seller's behalf or
by the seller outside Fiscenvo. Fiscenvo's job is to bring those supplies into the books and into the
VAT return, in the period of supply. Map the delivery emirate for every sale and refund before grouping the rows. A qualifying registrant
must supply it during its destination-reporting periods (FTA VATP033). New summaries carry the e-commerce
flag and the destination, if supplied. For each destination and each part of a calendar month that one VAT return covers,
the report makes:

- **one summary simplified tax invoice** to a consumer customer named after the marketplace ("noon
  customers", "Amazon.ae customers", created on the first import). It is dated on the last day with
  customer money of that part, with its net sales on one standard-rated line. The VAT is taken out
  of the VAT-inclusive amount, so that net + 5% gives the amount back, or comes within one fil of it. It
  covers the first to the last day of that part in the report. It is numbered in the company's invoice
  series. Being to a consumer, it is never an e-invoice and is never sent to the ASP
  ([E-INVOICING.md](E-INVOICING.md#sales-to-consumers-b2c)). It counts in the VAT return in the period of
  its date;
- **one or more credit notes** for the refunds of that part, split by establishment, online status, e-invoicing treatment and reference limit. Each is a tax credit note (Decree-Law Art. 70, Executive
  Regulation Art. 60) with the reason *goods returned* (`DL8.61.1.D`, as at the point of sale). It corrects the summaries of the same
  customer and destination (in AED) up to its date, the newest first, each up to what earlier credit notes left on it:
  the first is the credit note's original, the others its further references (at most 50). A summary stands for many
  sales, so its credit notes are limited by value and VAT, never by its one unit. What no summary can take stays in the
  clearing account and a warning says so; the rest of the report is booked. One credit note corrects one establishment
  (Executive Regulation Art. 72): when the summaries differ in the emirate of the establishment, the e-commerce flag or
  their e-invoicing treatment, the refund makes a credit note for each, and so it does beyond 51 summaries. The VAT is
  the one the credit note is issued with, so the last refund of a summary takes the VAT left on it: 52.61 refunded as
  26.30 and 26.31 leaves nothing. It is worked out again when the credit note
  is issued, so an interrupted import whose summary was credited meanwhile books what is left.

The output tax so stays in the return of the supplies. Most VAT periods start on the first of a month and the part is
the whole month; a month is split where a return starts within it: the first or last day of the registration, periods the
FTA changed from a day within a month, or a VAT group joined or left on a day the FTA set
([TAX-FILING.md](TAX-FILING.md)). Customer money is netted **per order, part of the month and destination** before it
is split into sales and refunds. A promotion inside an order lowers that order's sale. An order sold and
refunded in the same part nets to nothing; refunded after it, it is a sale and a refund. An order whose money is negative was refunded.
Without an order number nothing says which sale a refund belongs to: it is never netted with sales, and the refunds of a day are
asked about together.

The document notes say what the summary is: the period, the settlement number, and that the
customers were invoiced by the marketplace or outside Fiscenvo.

A company that is not registered for VAT books the summaries out of scope (`O`), at what the customers
paid. After it registers, a refund of an order sold before then takes back no VAT, because none was charged (Decree-Law Art. 61).
A report does not say when a refunded order was sold, so while such a summary has something left, and in the first six months
from a known registration day (the first VAT period has its own end in the tax calendar), the check lists every refund
(`refunds_to_date`) and the import asks for each whether its order was sold before the registration. Those are credited on the
summaries without VAT, whatever their destination; the others on the summaries with VAT. What was sold before the
registration in another app has no summary here: its refund stays in the clearing account and takes back no VAT. March's 3,150 without VAT, then in
April sales of 10,500 and an order of March of 2,100 sent back: box 1 keeps 10,000 and 500.

### Customer money: orders mode

When every order is already an invoice in Fiscenvo, a summary would book the same sales twice. This
happens with the [Amazon.ae plugin](plugins/amazon.md) or with invoices entered by hand. For this, *Each order is
already an invoice in Fiscenvo* (remembered per marketplace) books **no sales or refunds**:

- the money of each order **pays that order's invoice** (payment method `marketplace`, into 1160). The
  order must identify exactly one AED invoice. Enter a line such as `Amazon.ae order ABC-123`,
  `noon order NAEH4001` or `Marketplace order S-1` in the notes, purchase order or buyer reference.
  The Amazon plugin already writes the reference. For several orders use `Amazon.ae orders A-1 and A-2`.
  Unlabelled or ambiguous references leave the money in clearing for reconciliation. An invoice
  for several orders gets their money together, in one payment, up to what it still owes;
- the money of orders without an open invoice here, refunds, and money without an order number stay in
  the clearing account, shown as *order money with no invoice here*.

**With the Amazon.ae plugin installed, an Amazon.ae report is always booked in orders mode**, and the
check step shows the option switched on and locked. This is the rule that keeps the two from
double-booking:

- the plugin books the orders (and cancellations) as invoices;
- the settlement books only the fees and the payout, and settles those invoices with the order money.

Returns after delivery are not booked by either. The plugin cannot see them, and the settlement leaves
them in the clearing account until a credit note is issued on the order's invoice.

### Fees: one expense, input VAT only with the tax invoice

The report's fees become **one expense** from the company that bills them, dated on the report's last
day and paid by the marketplace keeping them (payment method `marketplace`, from 1160):

- noon: *noon E Commerce (Noon AD Holdings One Person Company LLC)*, the site operator named in noon's
  seller terms;
- Amazon.ae: *Souq.com FZ LLC (Amazon.ae)*, the contracting party of the Business Solutions Agreement.

Both names can be changed: the fee invoice names the entity that counts. When the report gives more
back than it charges, the expense is a supplier credit note. The fee expense is booked at once, also when
[expense approvals](PURCHASING.md#expense-approvals) are on: the marketplace already kept the money from
the payout, so it is not a member's purchase to approve, and waiting would leave 1160 overstated.

Both marketplaces publish their fees without VAT and add 5%. noon says so for every seller, registered or
not, and issues a weekly "noon fee" tax invoice; Amazon.ae lists its fees "excluding applicable VAT". The
VAT comes from the report's *VAT on fees* lines.

**Input tax is recoverable only with the tax invoice** (Federal Decree-Law No. 8 of 2017, Art. 55(1)(a)).
So the expense's VAT is recoverable (100%) only when three things hold:

- the company is registered;
- the number of the marketplace's fee tax invoice is entered;
- the supplier's TRN is known.

Otherwise the VAT is part of the cost (0% recoverable). When the invoice arrives, add its number and set
100% on the expense; that is allowed until the VAT period is filed, and Art. 55(2) allows the claim in a
later period.

**A fee invoice recorded already is paid, not booked again.** When a purchase has the same supplier (by TRN, else by
name) and the number entered here, whichever way it came (typed, received as an e-invoice, from a bank line or a claim),
the settlement records what the marketplace kept as a payment of that bill, out of 1160 (`marketplace`), and its input VAT
stays as recorded. One fee invoice can be paid by several settlements this way. A bill that waits for approval, is paid,
or has less open than was kept is refused (`409 duplicate`; `fee_document` in the preview): look at it first, or confirm
that this is another document with the same number (`allow_duplicate`). An invoice received after the settlement is
refused as a duplicate of the settlement's purchase, as any repeated document is.

**A payment a settlement recorded stays with it**, on a customer's invoice and on the marketplace's bill alike: it cannot be
removed on its own (`409 settlement_payment`), since the report imported again would not bring it back. Correct the
document with a credit note.

A **fee credit** reverses the input VAT attributable to the original fee in the period the credit is
received (VAT Decree-Law Art. 63(2)). Select the original fee expense. A single exact match for that
marketplace and supplier can be linked automatically. The supplier must agree by TRN where both
are recorded, otherwise by name. For a partial credit or more than one match, choose the
expense explicitly. A credit cannot exceed the remaining charge or VAT, and pending or reversed fees
cannot support a credit. The supplier credit note carries the original invoice number when known.
For partial credits, Fiscenvo rounds the cumulative share of the input tax recovered on that invoice
and deducts the amount already reversed by earlier credits. If necessary the credit's effective
recovery percentage uses up to 12 decimal places so the remaining tax is exact to the fil.
The original return and expense remain unchanged. While the fee's input VAT is
[deferred until verified](TAX-FILING.md#deferring-unverified-input-vat), the credit takes back its share in full and as much
of what is held is no longer deferred. A supplier credit note recorded already that several settlements pay back lowers it
once, by its whole input VAT; one for several fees, by each fee's part of what they paid back. Over all returns a fee given back in full recovers nothing, whichever comes first,
the return, the credit or the release.

A report without any VAT on its fees gets a warning: the expense is then *out of scope*,
and the VAT is probably on a line the mapping missed.

Penalties, damaged-return and dispute claims arrive from noon as separate claim notes, outside the fee
invoice. Map them as fees (they are on the expense) or as other.

### The clearing account and the payout

Everything above goes through **1160 Marketplace clearing**, a new default asset account: the money the
marketplace collected for the company and has not paid out yet.

| Booked | Debit | Credit |
| --- | --- | --- |
| Summary invoice and its payment by the marketplace | 1100, then 1160 | 4000, 2100; then 1100 |
| Credit note and its refund through the marketplace | 4000, 2100; then 1100 | 1100, then 1160 |
| Fee expense | 7900 Other expenses, 1300 (recoverable VAT) | 1160 |
| Payout, once its bank line is matched | Bank (10xx) | 1160 |

On the cash basis, money the marketplace collected counts as received when the payment is recorded: an
agent's receipt is the principal's.

**Payouts.** Each payout is kept with its date, amount and reference:

- Amazon's comes from the report's first line (`total-amount`, `deposit-date`). Its currency also applies
  to blank detail currencies. A non-AED settlement header stops the import, including the payout.
- noon's transaction view gives its payment lines. Individual order totals are never treated as payouts.
- otherwise the check step proposes the report's net, which you can change, add to or remove.

In [bank reconciliation](BANK.md) a line of exactly that amount is suggested as **Marketplace payout**.
The suggestion scores higher within a week of the payout date and when the marketplace's name or the
reference is in the bank text; it is accepted like any suggestion, also by *Accept clear matches*. Accepting
it categorises the line to 1160. Undoing the line frees the payout again; a payout matches one line only
(`422 links: already_linked`), and only a line in AED of exactly its amount
(`allocations_must_equal_amount`).

**What stays in 1160.** After the payout, 1160 holds what the report did not explain:

- reserves the marketplace holds back (they come back in a later report);
- *other* lines (compensation, balance transfers);
- unbooked order money;
- the fil of VAT rounding.

Each settlement shows this as *Left in 1160 Marketplace clearing*. A reserve clears itself; anything else
is booked with a journal once it is known.

## Once and only once

- **The same report again changes nothing.** A report is fingerprinted with a salted SHA-256 (the salt
  sits in the encrypted marketplace settings). The fingerprint is of its settlement or statement number
  when it has one, else of its lines in any order. Importing it again answers `{ duplicate: true }` with the
  settlement already booked.
- **Overlapping periods are detected.** A report of the same marketplace whose period overlaps an
  imported one by more than a shared boundary day is refused (`409 overlap`) unless the check step's
  *Book it anyway* is ticked (`overlap_ok`). The same file mapped without its statement number is caught
  here. Consecutive reports often end and start on the same day; that is not an overlap.
- **An interrupted import resumes.** Each document's id is saved with the settlement in the same
  transaction that creates it, and each payment carries the settlement's reference. A resumed order
  payment uses the remaining due. The settlement counts only payments actually made and puts any
  difference into the unbooked order money and clearing balance. The next `POST /automation/run` finishes it
  (`marketplaces.resumed`), and importing the same report again does too; neither books anything twice. One that cannot
  go on (its period was filed meanwhile) keeps the status `importing`. Imports of one company run one at a time
  (`409 busy`).
- **Filed periods.** A report with a document or a payment (orders mode) dated in a filed VAT period or
  closed books is refused before anything is stored or booked (`409 period_locked`).
- **The final VAT period.** Sales up to the last day of VAT registration are taxable, also when their report arrives
  once *VAT registered* is off in the company profile. Such a report is refused (`422 rows: final_vat_period`): tick
  *VAT registered*, book the reports of the final period, then clear it again. A report that goes on after the last day
  is split at it, and its later part booked with *VAT registered* off; with it on, sales outside the registration are
  refused (`422 rows: outside_vat_registration`).

## Security

- Settlements and the per-marketplace settings (supplier, TRN, the remembered mapping, the customer, the
  fingerprint salt) are encrypted with the company key and re-encrypted on key rotation.
- Plaintext columns: ids, the import status and the salted fingerprint.
- The report file itself is never uploaded.
- Viewers read the settlements; accountants and above preview and import.
- An API token needs the `full` scope to import, because importing issues invoices. The preview needs
  `write`.
- Audit: `marketplace.settlement_imported` with the settlement id, the marketplace and the number of
  documents and payments; each document is audited as usual (`invoice.issued`, `expense.created`, …).

## API

All under `/api/companies/:cid/marketplaces`.

| Method | Path | Body | Result |
| --- | --- | --- | --- |
| GET | `` | – | `{ settlements: Settlement[], profiles: { noon, amazon, other: { supplier_name, supplier_trn, orders_invoiced, customer_id, mapping } }, amazon_plugin }` |
| POST | `/preview` | `ImportIn` | what would be booked: `documents`, `payments`, `sales`, `refunds`, `fees`, `fee_vat`, `other`, `unbooked`, `left`, `payouts`, `warnings`, `fee_document` (`{ id, date, number, open, pays }` or null), `refunds_to_date` (`[{ order, date?, amount }]`; refunds without an order number are one entry per day, with that day in `order` and `date`; none when there is nothing to ask), `duplicate`, `overlaps`; nothing is written |
| POST | `/import` | `ImportIn` | `{ duplicate, settlement }`; `409 overlap \| period_locked \| duplicate \| busy`; `422` field errors (`rows.N.date`, `rows.N.kind`, `rows: fee_vat_sign`, `rows: final_vat_period`, `supplier_trn: invalid_trn`, `before_registration: required`, …) |

`ImportIn`: `{ marketplace: "noon" | "amazon" | "other", reference?, rows: [{ date, order?, emirate?, kind: "sale" | "fee" | "fee_vat" | "other", amount }], payouts: [{ date, amount, reference? }], fee_invoice?, fee_expense_id?, supplier_name?, supplier_trn?, orders_invoiced, overlap_ok?, allow_duplicate?, before_registration?, mapping? }`.
Notes on the fields:

- up to 50,000 rows. `emirate` is a UAE code such as `SHJ` (`422 rows.N.emirate` if invalid or required but absent),
- amounts are signed from the seller's side;
- `supplier_name` is required for `other`;
- `fee_expense_id` identifies the original expense for a fee credit with VAT. The credit step returns that id in `original`.
- `before_registration`: of the orders in `refunds_to_date`, those sold before the VAT registration (`[]`: none). The import needs it
  when that list is not empty.
- `mapping` is opaque, kept for the next report.

Warnings:

| Warning | Meaning |
| --- | --- |
| `plugin` | Orders mode beside the Amazon.ae plugin |
| `not_vat_registered` | The company is not registered for VAT (on the report's last day) |
| `no_fee_vat` | The report has no VAT on its fees |
| `fee_vat_not_recoverable` | The VAT on fees is a cost |
| `refunds_without_invoice` | Refunds beyond what is left to credit on the summaries of their destination; the excess is in `unbooked` |
| `orders_unbooked` | Order money with no open invoice here |
| `no_payout` | No payout was given |
| `period_locked:<date>` | A document or payment would be dated in a filed VAT period or closed books |

`Settlement`: `{ id, status: "importing" | "booked", marketplace, reference, start, end, orders_mode, rows,
orders, sales, refunds, fees, fee_vat, other, recoverable, fee_invoice, supplier_name, unbooked, left,
payouts: [{ id, date, amount, reference, bank_line: { id, date } | null }], documents: [{ kind, date, month, emirate,
amount, vat, total, id, number, done, original, recorded }], payments }` (`recorded`: the fee invoice was recorded before
and paid by this settlement).

Bank: `GET /bank/transactions/:id/suggestions` returns `kind: "payout"` candidates; `POST
/bank/transactions/:id/match` with `{ links: [{ kind: "payout", id }] }` categorises the line to 1160
(`422 links: payout_only` when mixed with other documents).

## Limitations

- AED only. All customer money is standard-rated (or out of scope for an unregistered company): sales
  to other GCC countries, zero-rated exports and other currencies are not told apart. Book those by hand
  and map them as *other*.
- One expense per report for all fees, on the default *other* category (7900); change the category on
  the expense if your chart separates selling fees.
- Settlements cannot be undone. Their documents are ordinary issued documents: correct them with credit
  notes and journals.
- noon's storage fees come on a separate monthly FBN statement, and service fee invoices from noon's other
  business units are separate too. Import them as their own reports, or book them as expenses.
- Amazon.ae payouts of other marketplaces or currencies on the same report are refused line by line
  (currency).

## Checking against a real noon file

The noon presets come from noon's help centre, not from a real file. With a real sample, check:

1. Is the file .xlsx or .csv? Are there extra rows above the header, or a totals row at the end (map its
   type to *ignore*)? Are the header names spelt as above (snake_case or display names)?
2. Signs: are fees negative? Are returns negative `net_proceeds` with a `returned_date`? If fees are
   positive, tick *Fees are shown as positive amounts*.
3. Where is the VAT on fees: a `VAT Payable` line per fee or one per statement, in which column? Does it
   equal the *Statement VAT* line and the PDF fee invoice?
4. Is `net_proceeds` what the customer paid, VAT included, and is `noon_promo` the part noon funded? What is
   `noon_markup`? It is mapped to *other* until known.
5. Does `reference number` carry the fee invoice number or the payout's bank transaction id?
6. Which entity, and which TRN, is on the fee and FBN invoices?
7. Does the sum of `total_payment` over a statement equal its payout?
8. For Amazon.ae: the date and number formats in a real AED file, and how the VAT on fees appears.

## Sources

Checked on 11 December 2026:

- noon help centre (helpcenter.noon.partners):
  - finance and payments: new statement detail report, understanding the transaction view, the new
    statements view, statement of account, understanding the noon fees invoices, managing your invoices
    and credit notes, payments processing policy;
  - fulfilled by noon (FBN) fees in the UAE;
  - VAT frequently asked questions;
  - UAE seller terms and conditions.
- Amazon SP-API, report type values: settlement (developer-docs.amazon.com/sp-api).
- Amazon.ae Business Solutions Agreement, 8 November 2024.
- sell.amazon.ae/pricing.
- Federal Decree-Law No. 8 of 2017, consolidated text published 28 November 2025 (tax.gov.ae).
- Executive Regulation, Cabinet Decision No. 52 of 2017 and amendments, consolidated text of the
  Ministry of Finance (mof.gov.ae, October 2026).
