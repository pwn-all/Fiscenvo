# Sales orders, delivery notes and deposits

A confirmed customer order sits between the quote and the invoice:

```
quote → sales order → delivery note(s) → invoice(s)
              └─ deposit (tax invoice for an advance) ─┘ deducted on the invoice
```

Code: `backend/src/orders.rs`, migration `0082_sales_orders.sql`, UI `web/src/routes/c/[cid]/orders` and
`web/src/routes/c/[cid]/deliveries`. Everything is encrypted with the company key like the rest of the books;
plaintext columns hold only ids, numbers (`SO-00001`, `DN-00001`), statuses and links.

## How it works

1. **Order.** Make one from scratch or with **Convert to sales order** on an open quote (the quote becomes
   `converted`; a quote makes at most one order). Lines follow the invoice rules; `due_date` is *deliver by*,
   `location_id` *ships from*. **Confirm** it: the buyer is frozen and the goods not yet delivered are
   **reserved** (items and inventory show *on hand*, *reserved* and *available* = on hand − reserved).
2. **Deliver.** **Deliver** makes a delivery note with everything still to deliver (or chosen quantities);
   **Mark delivered** takes the goods out of stock at the note's location on its date (delivered at once,
   `deliver: true`, the note is made only if the goods leave; under the order's lock, so an edit or a
   cancellation committed meanwhile is seen, as when asking for a deposit). Partial deliveries are fine; no line can be delivered beyond what was ordered (checked again under the order's lock, so two
   notes never deliver the same units). Record the **proof of delivery**: who received the goods, when, and
   optionally a photo or a signature drawn on the screen. A note is never a tax invoice.
3. **Invoice.** **Invoice delivered** drafts an invoice of the earliest unbilled delivery day and the services still to bill,
   dated today with that delivery day as its *date of supply*, less what is left of the
   order's deposits. Issue it as usual. Goods on an order are invoiced as they are delivered; bill ahead
   with a deposit.
4. **Close** a confirmed order when the rest will not be delivered (reservations end); **Cancel** or move
   back to **draft** only while nothing is delivered or invoiced. Cancelling an order with draft invoices (a deposit
   asked for) names them and deletes them with it when you agree (`409 open_drafts` without `delete_drafts: true`): an
   advance of a cancelled order cannot be issued (`409 order_cancelled`).

Editing a confirmed order or adding a variation, when it raises what the customer owes, goes through the credit limit like
confirming it ([STATEMENTS.md](STATEMENTS.md#credit-control)).

**Custom fields** ([CUSTOMIZATION.md](CUSTOMIZATION.md)): an order has the sales fields (the quote's carry to
it, and its own to the invoices it makes), a delivery note the delivery fields. Both are checked where people
enter them (the forms, the API, the order's **Deliver**, the assistant: types, choices, required fields), sealed
in the document, printed on its PDF when marked "print" (share links and the portal show those only), and added
to the report downloads. Files of Files can be linked to orders and notes and show on them. Automation rules
hear `sales_order.confirmed`, `delivery_note.delivered` and `delivery_note.invoice_due` (the invoice deadline
`days` or fewer away).

Delivery notes can also be made **on their own** (Deliveries → New): customer, location and lines (catalogue
items or free text). Delivering one keeps what each line sells at on the delivery date (`unit_price`): the price of the
customer's list, else the catalogue's, in AED. **Create invoice** bills those prices, whatever list the customer has by then
(a note delivered before prices were kept takes the customer's list as on its delivery date). Members see them, the customer's copy states none
(an item priced in another currency comes without a price, as in the invoice editor); a reverse-charge (`AE`) item takes the editor's
goods type (electronic devices) and its barcode as the GTIN, to check before issuing.

| Order status | Meaning |
| ------------ | ------- |
| `draft` | being prepared; editable; reserves nothing |
| `confirmed` | the customer's confirmed order; reserves stock; deliverable and invoiceable |
| `closed` | nothing more will be delivered; delivered goods can still be invoiced |
| `cancelled` | nothing was delivered or invoiced |

`delivered` (goods: `none`, `partial`, `full`, or `null` with services only) and `invoiced` (on issued invoices)
show how far an order is.

**Credit notes.** What a credit note takes off an order's invoice goes back to the order to be billed again:

- a **service** by the amount credited, whatever the reason: 10,000 of a certificate at 60% of 100,000 leaves 50% billed
  and 50,000 to bill. The quantity given back has four decimals, so credit a large lump sum by quantity rather than by an
  amount it cannot state;
- **goods that stay with the customer** (any reason but A and D) at the price they stand at, or once all that is asked for
  them is credited, on their line or with the whole invoice. A lower price agreed for them stands and gives nothing back:
  ten at 100 less 30 each stand at 70, and four credited at 70 are billed again;
- **goods that came back** (reasons A and D) do not: the order stays fulfilled, and what is credited later is of the units
  the customer still has. Nor does a sale charged again with its VAT ([TAX-FILING.md](TAX-FILING.md)).

What a credit note takes off is measured after its own discounts and charges, those on the whole document shared over its lines
of their VAT category as the books share them: ten days at 100 credited less 400 give back six, like ten days credited at 60.

An advance the invoice deducted, or retention it left off, pays for its part of the work until a credit note gives it back
too: with 1,000 of work less an advance of 400, crediting the 600 asked leaves 600 to bill, not 1,000 (the advance is used
once). Retention the credit note does not name stays held and counts towards the order's cap.

The order's *invoiced* status, its contract, certificates, retention cap, deadlines, *Deliveries not invoiced* and what it
holds of the customer's credit all follow. Bill it again with **Invoice delivered** or **Bill progress**, or use
[credit and re-issue](E-INVOICING.md#credit-and-re-issue) on the invoice, whose copy takes the order over. Delivered goods
billed again come first, name their own batches and serials, move no stock and are taxed on the new invoice's own day,
as the credit note is on its own day. A credit note that names batches or serials
takes those units. When an order line is billed on several invoice lines, the credit note is matched to the line of its
project, whose goods then cost the project they are billed to again. Close the order when the rest will not be billed.

## Stock: moved once, at delivery

A delivered note is a stock movement (`delivery`) valued like a sale at the weighted average of its date
([ITEMS.md](ITEMS.md#valuation)), posted Dr 5000 Cost of sales / Cr 1200 Inventory on the delivery date. An
invoice line that bills an order line or a standalone note (`order_line`) moves no stock, so goods never leave
twice; it must bill the item that left (`422 lines.N.item_id: invalid` on issue). Invoices made without an order move stock when issued; the point of sale and
marketplace orders are invoices without an order, so nothing changes for them. A credit note for returned
goods (reasons A and D) brings them back as usual.

**Batches, serials, bins and kits** ([ITEMS.md](ITEMS.md#batches-serials-and-bins)). A note's lines may name
the batches, serial numbers and bins to take (`lots`), on the draft or when delivering an order. **Mark
delivered** resolves them like an invoice does on issue, under the company's lot lock: named units must be at
the note's location (and bin) on its date (`422 lines.N.lots.M.lot: short | not_in_stock`, `….bin: invalid`),
the rest of a batch line is taken **first expiry first out** (never an expired batch), a serial item names
every unit (`422 lines.N.lots: required`), and the note freezes what left. A **kit** issues its components (as
an invoice does), frozen on the note, and so are the tracking dimensions of its cost of sales (the order line's,
else the item's, the customer's and the location's: [DIMENSIONS.md](DIMENSIONS.md)); a confirmed order of kits reserves
their components. The invoice that
bills delivered goods names the batches, serials and kit components that left (the earliest deliveries that wait for an
invoice) and takes the note's location when it has none; it moves nothing. The deliveries it bills are fixed when it is
issued (`billed_deliveries`): one recorded later with an earlier date is left for the next invoice. Its
credit note starts with those lines, so returned goods come back as the same batches and serials.
If a kit changes between deliveries, the invoice keeps the quantities and components of each version.
Goods returns use those quantities in delivery order, skipping units already returned. A price correction
leaves those quantities available. The note's PDF prints each line's batches or serial numbers and bins.

A delivery is refused on or before a closed period (a filed VAT period or closed books: `409 period_locked`)
and in the future. Cancelling a delivered note undoes its movement, so it needs the same: and nothing it
delivered may still be invoiced or on a draft invoice (`409 invoiced`; issue a credit note for returns instead).
Invoices bill the earliest deliveries that wait when they are issued and take their batches and serials: of two
deliveries with one invoiced, the other can be cancelled. Its batches and serials come back under the
lot lock; a serial in stock again meanwhile is refused (`422 lines.N.lots.M.lot: duplicate`).
Excise goods are sold by invoice only (`422 lines.N.item_id: excise_goods`): their release from a designated
zone is an excise event of the invoice ([EXCISE.md](EXCISE.md)).

## VAT: the 14-day invoice deadline

Federal Decree-Law No. 8 of 2017 on VAT (consolidated text published by the Ministry of Finance, checked
12 December 2026):

- **Art. 25** — the date of supply is the earliest of, among others: (1) the transfer of the goods under the
  supplier's supervision; (2) placing them at the recipient's disposal; (7) the receipt of payment or the
  issue of the tax invoice. A delivery is therefore a date of supply.
- **Art. 67(1)** — the registrant issues the tax invoice within **14 days** of the date of supply.
  Executive Regulation (Cabinet Decision No. 52 of 2017 as amended) **Art. 59(13)**: a simplified tax invoice
  (a consumer, Art. 59(5)(a)) on the date of supply itself.

So every delivered line not yet on an issued invoice carries a **deadline**: the delivery date + 14 days, or
the delivery date for a consumer. Orders, notes, the deliveries list (`?filter=to_invoice`), the report
*Deliveries not invoiced* and the notification bell show it, and what is past it is marked overdue. What was
invoiced is matched to the deliveries each invoice billed, the earliest that waited when it was issued; a note's lines
show what is invoiced of each. Each invoice covers a single delivery day, its
date of supply (Art. 59(1)(f)). If the return for that day is filed (`409 supply_filed`), the same filer can
[mark the draft as billed late](TAX-FILING.md#when-input-tax-is-recovered) and issue it. The invoice clears
the delivery matching its stated supply day and counts in the return of its issue date.

## Deposits: tax invoices for advances

Record the advance on its actual receipt date. A receipt before an issued invoice's tax point is refused
(`422 date: advance_required`), including a partial payment or cheque. Correct an already issued invoice
and account for the advance on its own document so the VAT and e-invoicing deadlines are preserved
(MD 243/2025 Art. 1 and Art. 6 as amended by MD 197/2026). A payment of an invoice that was credited and re-issued is no
advance for its replacement ([E-INVOICING.md](E-INVOICING.md#credit-and-re-issue)).

An advance payment is a date of supply in its own right (Art. 25(7): "the date of receipt of payment or the
date on which the Tax Invoice was issued"), to the extent of the payment (Executive Regulation Art. 19: the
tax is due "to the extent of the payment made or stated in the Tax Invoice", the rest of the supply when it
happens). The document for it is a **tax invoice**, due within 14 days like any other (Art. 67(1)):

- **Request deposit** on an order (a percent of its net, or an amount excl. VAT) drafts a tax invoice with
  one line per tax category of the order, in proportion (`deposit: true`, printed *Tax Invoice · Advance
  Payment*, or *Invoice · Advance Payment* with no VAT on it: a seller not registered, or only exempt or
  out-of-scope lines). It is numbered in the invoice series, is an e-invoice like any other, and its VAT goes in the
  return of the period it is issued in. Issuing it is the date of supply: if the money arrived first, set
  the day it arrived as its date of supply and issue it within 14 days.
- **Within the order.** The advances of an order, drafts included and issued credit notes taken off, come to its net at
  most (`422 percent` or `amount: exceeds_order`), also when two people ask at once. Issuing one checks it again against the
  issued ones (`422 lines.0.unit_price: exceeds_order`). An advance is in the currency of its order: a draft changed to
  another is not issued (`422 currency: order_currency`).
- **Ledger (accrual basis).** Its net is not revenue: Dr 1100 Receivables / Cr **2400 Deferred revenue and
  customer advances** / Cr 2100 VAT (a contract liability, IFRS 15.106). The payment clears 1100 as usual.
- **Final invoice.** *Invoice delivered* adds a deduction line per deposit and category: quantity −1, the
  advance left as the price, *Less advance payment, tax invoice INV-… of …* (EN 16931 keeps prices positive,
  so the line's quantity is negative). The invoice's base and VAT are the supply's less the advance:
  box 1 gets the remainder in its period, so across both returns the whole supply is taxed once. Its posting
  takes the advance back out of 2400 and books the supply's full revenue: Dr 1100 (rest) + Dr 2400 (advance)
  / Cr 4000 (full net) + Cr 2100 (VAT on the rest). In another currency the advance leaves 2400 at its
  deposit's exchange rate, frozen on the deduction line on issue (`deposit_rate`), and the revenue takes the
  rest at the invoice's rate (IAS 21.23, IFRIC 22): 2400 nets to zero whatever the rates. Partial deductions
  round each part at that rate; the one that leaves nothing of the deposit takes the AED left in 2400 instead
  (`deposit_aed`), and so does the credit note that gives back all its invoice deducted. The VAT stays each
  tax invoice's own: the advance's at its rate, the remainder's (supply less advance) at the final invoice's.
- **Cash basis.** An advance is revenue when received, so deposit and deduction post to sales like any
  invoice and the total is the supply's.
- **Checks on issue.** A deduction needs an issued deposit of the same customer and currency, at most what is
  left of it in that category (drafts count, so two drafts never deduct the same advance), and never takes a
  category below zero (`422 lines.N.unit_price` or `lines.N.deposit_id`). It takes no discount
  (`422 lines.N.discount_percent: invalid`, a negative allowance in the e-invoice) and is not on a
  disclosed-agent or margin-scheme invoice (`lines.N.deposit_id: invalid`); an invoice made by hand with
  `deposit: true` is refused on those schemes and with reverse-charge lines (`422 deposit: invalid`).
- **Credit notes and refunds.** A credit note of a deposit (cancelled order) gives the advance back:
  Dr 2400; refund it as any credit note. It moves no goods and deducts nothing, whatever its draft said, and
  gives back at most what is left of the advance in each category (`422 lines.N.unit_price: out_of_range`; what a bill
  inside a VAT group deducted out of scope comes off the categories the advance was taxed in):
  an advance a final invoice deducted already left 2400 and had its VAT reduced there, so it comes back by
  crediting that invoice. A credit note of a final invoice copies its deduction lines, so the advance is
  available again: at most what that invoice deducted of each deposit, less what its other credit notes gave
  back, never another deposit (`lines.N.deposit_id: invalid`) and never below zero in a category. These
  checks run under a lock of the invoices involved. The deposit's *remaining* follows both.
- **Portal.** Deposits are listed with the customer's documents, labelled *Advance payment*.

Not supported: deposits on margin-scheme, disclosed-agent or reverse-charge orders (`409 deposit_unsupported`);
deductions of a standalone deposit (no order) are added by hand (a line with `deposit_id`).

## Progress billing (certificates)

Contracts billed as the work goes (fit-out, construction, consulting) bill an order by **progress certificates**
instead of deliveries. **Bill progress** on a confirmed order asks how far each line is, as a cumulative percent
(one percent for every line, or per line a percent, a quantity or an amount excluding VAT); the draft invoice bills
each line's increment since the last certificate: certificates at 30%, 60% and 100% bill 30%, 30% and 40%. The
increment is a quantity of the order line (30% of 1 lump sum is 0.3), so the order's *invoiced* progress, the
*partially invoiced* status and the reports work as for any invoice of the order. The form only sends lines
you fill in. A percentage rounds to a four-decimal quantity and the preview shows the actual net increment.
A quantity must fit four decimals. An amount must equal the cumulative line net, including earlier issued
and draft increments and their discounts. An amount that cannot be billed exactly at the agreed price
answers `422 lines.N.amount: not_representable` (VAT Decree-Law Art. 34(1)). A cumulative value above 100% answers `422 …: out_of_range`, one below what invoices
(and drafts) already bill `below_billed`, goods beyond what is delivered `not_delivered` (goods are still invoiced
as delivered).

The certificates of a contract add up to it to the fils. Each line bills the work to date at the agreed price less what was
billed of it, so 2 units at 10.005 (20.01) are certified as 10.01 and then 10.00. The fils it differs by from its own
quantity at the price is kept on the line (`rounding`, at most 0.02, which PINT AE accepts: ibr-147-ae). The VAT of the
last certificate takes what is left of the contract's VAT the same way (`totals.vat_rounding`, aligned-ibrp-s-09): three
certificates of 10.10 on 30.30 with VAT of 1.52 carry 0.51, 0.51 and 0.50. Under the previous PINT AE release (1.0.4),
which takes no such line, only the VAT is settled so.

- The invoice carries a **certificate** (its number among the order's certificates, the contract value, the
  order's net certified before it and to date), set again when it is issued so it states the order as it stands. The number
  is the one after the highest issued, so a credited certificate's is never used again;
  the PDF and the printed view show the block (contract value, certified to date with its percent, previously
  certified, this certificate).
- **Advance recovery.** With `advance_recovery` on the order (a percent), each invoice deducts that share of its
  net from the order's deposits instead of all that is left of them: a 10% advance recovered 10% a certificate is
  30,000 of a 300,000 certificate. Without it, each invoice deducts all that is left of the deposits. Either way at
  most what the invoice asks for now, its net less the retention withheld in each VAT category: with 10% retention a
  certificate of 40,000 deducts 36,000 of an advance, and the next one goes on with the rest.
- **Variations.** An approved variation adds lines to a confirmed order (`POST /sales-orders/:id/variation`): the
  order's own lines, deliveries and invoices stay; the contract value grows and later certificates bill the new
  lines.
- The order's view shows the **contract**: value, certified to date and its percent, what is left to bill,
  retention held and advance left to recover; *Reports → Progress billing* lists them per order (CSV, XLSX, PDF).

From a quote: convert it to an order (the quote's retention terms go with it), then bill progress.

## Retention

A customer may hold back a share of the work certified until the work is complete or the defects-liability period
ends. `retention` on an order (or a quote, an invoice, a recurring template) sets the terms: a `percent` of the
work each invoice certifies (the net of its lines before advance deductions), an optional `cap` (on an order, for
all its invoices together), a release `schedule` (shares by due date, such as half at completion and half when the
defects-liability period ends) and the VAT treatment. An invoice of the order withholds at most the cap less what the
others withhold then. Its draft counts the other drafts too; when it is issued this is looked at again against the issued
invoices, so a draft edited meanwhile can be issued with less retention, and more to pay, than it showed:

- **`upfront`**: the tax invoice is billed and taxed in full; the retention is a part of the receivable not yet due.
  The amount withheld cannot exceed net consideration after allowances and advance deductions, excluding charges
  collected for others. If it does, reduce the percentage or set a cap (`422 retention.percent: out_of_range`).
  It waits in **1105 Retention receivable** (Dr 1100 for the rest, Dr 1105 for the retention / Cr 4000, Cr 2100),
  is not in the invoice's *due* (reminders, statements, payment links ask for the rest) and is stated in the
  e-invoice's payment terms (IBT-020), which keeps the whole amount. **Release** makes it due on its date
  (Dr 1100 / Cr 1105, no VAT: it was charged on the invoice). Payments settle the invoice itself first, then its
  releases, oldest first: once only released retention is open, the invoice is late (ageing, statements, reminders,
  *overdue*, messages to the customer, cash flow forecast) from the oldest release not settled, never from its original
  due date. A release dated later is not asked for before its day: the invoice's *due*, reminders, statements, portal and
  payment links leave it out, and the forecast shows it on that day. A payment, a credit applied or a direct debit
  instalment dated on that day or after may settle it (`due_later` on the invoice: day → what it asks for then).
- **`on_release`** (a percentage discount on the document is of the work before retention: 5% of 100,000 with 10,000
  left off is 5,000; documents issued by versions that took it after the retention keep their figures): the tax invoice
  deducts retention separately for each tax category and exemption
  reason. It rounds cumulative shares to keep the total exact, so VAT is on the rest. The work certified is earned all
  the same (IFRS 15.105-107: a contract asset), so the ledger books the full revenue with the retention in 1105.
  **Release** drafts a tax invoice of its own for the amount released, with VAT, dated the day it is issued: its
  lines name the invoice (`retention_of`) and take 1105 back, at that invoice's exchange rate (a difference is an
  exchange difference), never revenue again. The last release (or write-off) takes the AED left in 1105
  (`retention_aed`), so parts of a foreign retention leave nothing there: USD 2 at 3.6725 is 7.35, released as 3.67 and
  3.68. Creating a release draft reserves that amount: it stays outstanding, marked as being invoiced, until the release
  is issued. Each release,
  write-off and issue checks the remaining amount under a lock on the original invoice. Each release uses the
  remaining amounts by VAT category and exemption code after earlier releases and credits. A credit can restore
  only what that release billed in each category.

VAT: FTA guide VATGRE1 says retention follows the continuous-supply rules of Decree-Law Art. 26(1); certification
is not a tax point. Left off the tax invoice, the retention is a supply when its tax invoice is issued, when it falls
due or is paid, and at the latest **one year from the date of supply**, even when billed after filing
(Art. 26(1)(d) as amended by Decree-Law 18/2022). The retention report shows that day for each invoice and
the dashboard warns 30 days before it. Issue the release invoice by then.

**After the VAT registration.** Outside the registration no tax invoice is possible (Art. 65(1)): a release is billed out
of scope (category `O`), whatever category the retention was held in, up to what is still held, and the invoice says so
(`retention_outside_registration` on `GET /invoices/:id`). VAT due on it belongs to the final return, or to a voluntary
disclosure of it once filed. The return that ends the registration lists invoices whose taxed retention is still held on
its last day (check `retention_vat_undeclared`): issue the release with that day as its date of supply and category `S`
before you file, and the return declares its VAT.

**Write-off.** Retention that will never be paid is written off on a date (Dr bad debts 6950 / Cr 1105). Upfront
retention carried VAT on its invoice: to claim it back, release it first and write the invoice off as a bad debt
(docs/TAX-FILING.md "Bad debt relief"). On-release retention was never invoiced and carries no VAT. A release or
write-off entered by mistake is undone (`DELETE`). Neither moves VAT by itself, so a filed return leaves them alone; dates in
closed books answer `409 period_locked`. A release a later bad-debt write-off took stays while the write-off does (`409
bad_debt_written_off`: without it the write-off would be more than was owed on its day, and its VAT relief too), and
so does one whose removal would change a recovery in a filed or closed period (`409 period_locked`). A release dated
before a payment makes that payment settle it rather than recover a bad debt written off, or the reverse: one that
would move such a recovery in or out of a filed or closed period is refused the same way.

**Report and reminders.** *Reports → Retention* (`GET /reports/retention`) lists per invoice what is withheld,
released, written off and held (with what release drafts are about to invoice of it), its next scheduled release and days overdue, and for on-release retention the day
its VAT is due at the latest; totals in AED by age (not due, 1-30, 31-90, 91-180, over 180 days). As at an earlier
day (`as_of`) it counts only the releases, write-offs, release invoices and credit notes dated by then. The dashboard
reminds of releases due and of on-release retention whose VAT falls due within 30 days. The invoice's retention card
(`GET /invoices/:id`: `retention_totals: { withheld, held, being_invoiced, releasable }`, net of credit notes and of what
later issued invoices bill) offers a release or write-off only while something is held that no release draft bills.

**Subcontractors.** A subcontractor's bill can hold retention back too: see [PURCHASING.md](PURCHASING.md#retention).

A credit note of an on-release invoice keeps its negative retention quantities when edited and saved (it reverses the VAT and the 1105
of what it credits, and what the invoice still holds goes down by as much); on issue its retention lines must give
back retention its invoice still holds (`422 lines.N.retention: invalid | out_of_range`), and release lines only
those of the release invoice it credits (`lines.N.retention_of`), which take the retention back into 1105. To credit
an upfront invoice, release its retention first (undo a write-off of it to release it): until then a credit note of
it answers `409 retention_held` on issue, as the retention is no receivable yet.

**Statements and ageing.** Upfront retention not yet released is outside 1100 and so outside the invoice's open
amount in the aged receivables (which reconcile with 1100) and in statements of account, where it shows as a
*Retention* line on the invoice's date (−) and again on each release (+).

## Proforma invoices

A quote or an order prints as a **proforma invoice** (`GET /quotes/:id/pdf?proforma=1`,
`GET /sales-orders/:id/pdf?proforma=1`, or sent with `proforma: true` on `POST …/email`): titled *Proforma Invoice
/ فاتورة مبدئية*, with the bank details and the words *Not a tax invoice*, under the quote's or order's own number
(a series of its own is not needed). It books nothing and makes no e-invoice. An advance paid against it still
needs its tax invoice (*Request deposit*, Decree-Law Art. 25(7), within 14 days).

Its customer link is its own: `POST /quotes/:id/share?proforma=1` (or `/sales-orders/:id/share?proforma=1`; `422
proforma: invalid` on other documents) makes or refreshes it, and emailing with `proforma: true` sends that link. The
page shows the document titled *Proforma Invoice* with *This is not a tax invoice*; the quote's or order's own link
stays as it is. The card (`GET …/sales`) gives both: `share` and `proforma_share` (revoked like any link).

## API

All routes are under `/api/companies/:cid` (area **Sales**; delivery notes also need a view of **Inventory**,
as do delivering an order, `POST /sales-orders/:id/deliver` (full), and the report `view=uninvoiced`).
Reading needs any role, changes need accountant or above. Every write applies to the version it read
(`409 order_changed` / `note_changed`).

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET / POST | `/sales-orders` | `InvoiceInput` | `OrderSummary[]` / `201 Order` |
| GET / PUT | `/sales-orders/:id` | `InvoiceInput & { credit_override_reason? }` | `Order`; PUT while nothing is delivered or invoiced (a new customer: both portals refresh); a confirmed order raised past the credit limit: `409 credit_limit_exceeded \| credit_hold`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/sales-orders/:id/status` | `{ status: "confirmed" \| "draft" \| "closed" \| "cancelled", credit_override_reason?, delete_drafts?: boolean, drafts?: string[] }` | `Order`; `409 open_drafts`: cancelling an order with draft invoices needs `delete_drafts: true`; with the ids the person was asked about in `drafts`, `409 record_changed` when there are others now |
| POST | `/sales-orders/:id/deliver` | `{ date?, location_id?, lines?: [{ line, quantity, lots? }], notes?, deliver?: boolean, custom_fields? }` | `201 Delivery` (a draft, or delivered at once) |
| POST | `/sales-orders/:id/invoice` | – or `{ percent? } \| { lines: [{ line, percent? \| quantity? \| amount? }] }` (a progress certificate, cumulative) | `201 { invoice_id }` (draft); `409 nothing_to_invoice`; `422 …: out_of_range \| below_billed \| not_delivered \| invalid_decimal \| not_representable` |
| POST | `/sales-orders/:id/variation` | `{ lines: Line[], credit_override_reason? }` | `Order` (confirmed orders only); `409 credit_limit_exceeded \| credit_hold` |
| POST | `/invoices/:id/retention/release` | `{ amount?, date?, reason? }` | upfront: `Invoice`; on release: `201 { invoice_id }` (a draft tax invoice) |
| POST | `/invoices/:id/retention/write-off` | `{ amount?, date?, reason? }` | `Invoice` |
| DELETE | `/invoices/:id/retention/:event` | – | `Invoice`; `409 retention_paid` when payments already settle what a release made due; `409 bad_debt_written_off` when a later bad-debt write-off took it |
| GET | `/reports/retention?as_of&all&format=csv\|xlsx\|pdf` | – | `{ as_of, rows, ages, total_aed }` or a download |
| POST | `/sales-orders/:id/deposit` | `{ percent? } \| { amount? }` | `201 { invoice_id }` (draft deposit) |
| GET | `/sales-orders/:id/pdf` · POST `/share` · POST `/email` · GET `/sales` | `SendReq` for email | as for quotes ([SALES.md](SALES.md)); confirmed orders only |
| GET | `/sales-orders/report?view=open\|backlog\|progress\|uninvoiced&format=csv\|xlsx\|pdf` | – | `{ view, rows, total_aed }` or a download |
| POST | `/quotes/:id/order` | `{ another? }` (optional body) | `{ quote, order_id }`; `409 deal_invoiced` as for `/quotes/:id/convert` ([SALES.md](SALES.md)) |
| GET / POST | `/delivery-notes?filter=to_invoice` | `NoteIn` (standalone) | `DeliverySummary[]` / `201 Delivery` |
| GET / PUT | `/delivery-notes/:id` | `NoteIn` (drafts) | `Delivery`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/delivery-notes/:id/deliver` | `{ date? }` | `Delivery`; `409 period_locked` |
| POST | `/delivery-notes/:id/cancel` | – | `Delivery`; `409 invoiced` |
| POST / GET | `/delivery-notes/:id/proof` | `{ received_by, received_at?, file?: data URL (PNG/JPEG/WebP ≤ 2 MB) }` | `Delivery` (once: `409 proof_recorded`) / the image |
| POST | `/delivery-notes/:id/invoice` | – | `201 { invoice_id }` |
| GET | `/delivery-notes/:id/pdf` · POST `/share` · POST `/email` · GET `/sales` | | delivered notes only; no prices |

```ts
type Fill = 'none' | 'partial' | 'full';
type Retention = { percent; cap?; vat: 'upfront' | 'on_release'; schedule?: { date; percent }[] };
type Order = InvoiceLike & { kind: 'sales_order'; number; status; quote: { id; number } | null; quote_id;
  retention?: Retention; advance_recovery?;
  contract: { value; certified; percent; to_bill; retention_held; advance_left };
  advance_room;   // net the order leaves for another advance, those on drafts taken off
  progress: { line; goods; ordered; delivered; invoiced; drafted; to_deliver; to_invoice; on_hand }[];
  delivered: Fill | null; invoiced: Fill; to_invoice: boolean; deadline: string | null; overdue: boolean;
  deliveries: { id; number; status; date; received_by }[];
  invoices: { id; number; kind; status; deposit; issue_date; total; currency; remaining /* deposits */ }[] };
type NoteIn = { customer_id?; date?; location_id?; purchase_order?; notes?; custom_fields?;
  lines: { line?: number /* order notes */; item_id?; description?; quantity; unit_code?;
           lots?: LotLine[] /* batches, serials, bins to take (docs/ITEMS.md) */ }[] };
type Delivery = { id; number; status: 'draft' | 'delivered' | 'cancelled'; sales_order_id; order_number; customer;
  date; location_id; custom_fields?;
  lines: { line; item_id; description; quantity; unit_code; invoiced;
           lots? /* named, then as delivered */; components? /* a kit's, per unit, frozen on delivery */ }[];
  proof: { received_by; received_at; file /* mime */; recorded_by; recorded_at } | null;
  invoiced: Fill; deadline: string | null; overdue: boolean; invoices: { id; number; status }[] };
```

Invoices gained `sales_order_id`, `deposit` and, per line, `order_line: { id, line }` and `deposit_id`
([API.md](API.md#invoices-and-credit-notes)). Items' `stock` gained `reserved` and `available`; the bell
(`GET /notifications?notices=true`) gained `to_invoice: { count, overdue }` (for members who see Sales and Inventory); the customer portal's page gained
`orders` and `deliveries` and its documents `deposit`. Webhooks: `sales_order.created`, `sales_order.confirmed`,
`delivery_note.delivered`.

## Reports

Sales orders → **Reports**: *Open orders* (confirmed, not fully delivered and invoiced), *Backlog* (per line,
what is still to deliver, or for services to invoice, valued at the order price excl. VAT, with the AED total)
and *Deliveries not invoiced* (per delivered line, the deadline and days late). Each downloads as CSV, XLSX or
PDF.

## Assistant and MCP tools

| Tool | Access |
| ---- | ------ |
| `list_sales_orders`, `list_deliveries_to_invoice` | Read |

The delivery tools need a view of Inventory as well as Sales, like the delivery note routes.
| `create_sales_order` (optionally `confirm`; `custom_fields`), `convert_quote_to_sales_order`, `invoice_sales_order` (a draft), `request_deposit` (a draft) | Write |
| `deliver_sales_order` (a delivered note: stock moves; lines may name `lots`; `custom_fields`) | Write |

Issuing the drafts stays a separate, confirmed step (`issue_invoice`).

## Judgement calls

- **Cost of sales at delivery.** Control of the goods passes on delivery (IFRS 15.38), so their cost leaves
  stock then (IAS 2.34) and the invoice follows within 14 days. An order invoiced in the next month shows the
  cost a month before the revenue; the invoice's date of supply puts the revenue (accrued income 1150) and the
  VAT back on the delivery date when it falls in an earlier month. For a sale billed after filing, revenue and VAT
  count on issue. The delivery alone moves stock and cost of sales in either case.
- **Goods are invoiced as delivered** (lines with item type other than `S`); services as ordered. Bill ahead
  with a deposit, not an invoice for undelivered goods, so stock never moves twice.
- **Each delivery day has its own invoice.** Repeat the action and issue the drafts in delivery order.
  A progress certificate bills at most the quantities delivered on the first unbilled day.
- **Deposit lines are services (`S`)**, a payment on account with no customs code, in the order's tax
  categories in proportion to its net.
- **A delivery note is never a tax invoice**: it carries no prices and says so (Decree-Law Art. 65,
  Executive Regulation Art. 59).

## Limits

- One order per quote; one order's lines cannot change after something is delivered or invoiced (close it and
  make another).
- The PDF of a delivery note shows the proof as text; the photo or signature is in the app and the API.
- Reservations are company-wide per item (not per location).
