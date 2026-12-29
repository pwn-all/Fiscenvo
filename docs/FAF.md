# FTA Audit File (FAF)

The FTA can ask a VAT-registered business for an FTA Audit File (FAF) during a tax audit. The FAF is
one CSV file with the company details, the purchase and supply listings, and the general ledger for a
period. Fiscenvo builds it from the same documents as the VAT return and from the ledger. Companies
registered for excise can also download the [Excise Tax FAF](#excise-tax-faf).

Go to **Tax → FTA Audit File (FAF)**, choose the period, and **Check**. When the summary reconciles,
**Download** the file. Owners, admins and accountants can export; viewers cannot. Each download is
recorded in the audit log as `faf.exported`, with the period and whether the file reconciled.
Checking without downloading is not recorded. Changing the company, file type or dates discards
the previous check and seal. A pending response for the old selection will not start a download.

## Sources

| Source | Date | Used for |
| ------ | ---- | -------- |
| FTA, *Requirements Document for Tax Accounting Software*, section 4 and Appendix 5 "FTA VAT Audit File (FAF)" (pp. 28–34), published on tax.gov.ae | October 2017; read 10 December 2026 | Tables, field order, data types, default values, separators, version `FAFv1.0.0` |
| The same document, Appendix 2 (key data elements of the Excise FAF), Appendix 4 (excisable activities, tax codes) and Appendix 6 "FTA Excise Tax Audit File" (pp. 35–43) | read 11 December 2026 | The Excise FAF |
| FTA, *Certification Guidelines for Tax Accounting Software Providers*, Appendix 6, test cases 7, 10 and 11 | read 11 December 2026 | The 32 key data elements of the Excise FAF |
| Oracle NetSuite help, "UAE Tax Audit File" (UAE localisation) | read 10 December 2026 | How another vendor reads the spec: header rows, extra columns |
| GitHub `wahni-green/uae_compliance`, pull request #4 (FAF report for ERPNext) | read 10 December 2026 | How an open-source implementation reads the spec |
| FTA, *Certification Guidelines for Tax Accounting Software Providers*, Appendix 2 (self-review checklist) and Appendix 6 (test cases) | read 11 December 2026 | The test cases the FAF test follows, "notify users when the FAF is not generated correctly" |

No newer FAF specification from the FTA was found, so the 2017 document is the reference. Where the
other sources differ from it, Fiscenvo follows the FTA document. See the open points.

## Format

- Comma-separated values, UTF-8, lines end with CRLF. There is no column header row: the FTA
  document defines only the start and end marker rows.
- Commas and line breaks inside a value are replaced with spaces, because the FTA document forbids
  the separator inside fields. Strings are cut to the lengths the document gives (`String[n]`).
- Dates are `DD-MM-YYYY`. A missing date is the FTA default `31-12-9999`.
- Amounts have two decimals and no thousands separator. Credit notes are negative; a zero is always
  `0.00`, never `-0.00` (a credit note line without VAT).
- Without a foreign currency, the currency code is `XXX` and the foreign-currency amounts are
  `0.00`, which are the FTA defaults.

The file has four tables, in this order.

### 1. Company information

`CompInfoStart`, one row, `CompInfoEnd`.

| Field | Value |
| ----- | ----- |
| TaxablePersonNameEn, TaxablePersonNameAr | Legal name, Arabic legal name |
| TRN | Company TRN |
| TaxAgencyName, TAN, TaxAgentName, TAAN | The tax agency and tax agent that file for the company, from the company profile (Settings → Company → Tax → *Tax agency and tax agent*); empty when the company files itself |
| PeriodStart, PeriodEnd | The chosen period |
| FAFCreationDate | Today (UAE) |
| ProductVersion | The build: `Fiscenvo <version> (official build <commit>)`, or `community build` for any copy not made by the release workflow ([RELEASES.md](RELEASES.md)) |
| FAFVersion | `FAFv1.0.0` |

### 2. Purchase listing

`PurcDataStart`, one row per line of each approved expense, supplier credit note or supplier debit note in
the period (by its tax point: a tax invoice received after its date counts in the period received), sorted by
date and then document number, then the footer row
`PurcDataEnd,PurchaseTotalAED,VATTotalAED,TransactionCountTotal` (the count is of rows). An advance to a
supplier is no purchase and is not listed.

Fields: SupplierName, SupplierTRN, InvoiceDate (the supplier's date), InvoiceNo, PermitNo, LineNo (`1`..n: the
document's lines, [PURCHASING.md](PURCHASING.md#lines); `1` for a purchase without lines), ProductDescription
(the line's), PurchaseValueAED, VATValueAED, TaxCode (each line's own: SR, ZR, EX, RC, OS), FCYCode, PurchaseFCY,
VATFCY.

- PermitNo is the customs declaration (import permit) number of imported goods, entered on the
  purchase form when the treatment is *Imported goods* (at most 20 characters, as the FTA field). Imports
  under a customs suspension and their release into the UAE are listed too, each with its declaration
  (test case 1, item 11; [TAX-FILING.md](TAX-FILING.md#imported-goods)).
- A supplier credit note is negative; a supplier debit note (an extra invoice that raises an earlier
  one) is positive, like any purchase.

A reverse-charge line appears once, on the liability side in the period of supply. Its input tax contributes
to the reconciliation in the period of recovery, which may be later (VAT Decree-Law Arts. 25, 48 and 55). The recoverable VAT (boxes 9 and 10 of the return) is
part of the check, but it is not a FAF column: VATValueAED is the VAT on the document, including
VAT that cannot be recovered. The Requirements Document has no field for the recoverable part or for
partial exemption (test case 1, item 14), so the file is unchanged. For a range covering several VAT returns
the check totals the recoverable VAT in each period's boxes. A partial period uses the percentage and
rounding allocations of its full return for the purchases in the file. The check compares that amount with the VAT recovered
directly on documents plus the individual residual allocations used in the books
([TAX-FILING.md](TAX-FILING.md#partial-exemption)). The ledger table carries the `vat_recovery` entries (7260).

### 3. Supply listing

`SuppDataStart`, one row per invoice or credit note line in the period, sorted by the date of supply,
then `SuppDataEnd,SupplyTotalAED,VATTotalAED,TransactionCountTotal`.

Fields: CustomerName, CustomerTRN, InvoiceDate, InvoiceNo, LineNo, ProductDescription,
SupplyValueAED, VATValueAED, TaxCode, Country, FCYCode, SupplyFCY, VATFCY.

- Country is filled only for zero-rated supplies to customers outside the UAE (exports).
- After the documents: income booked straight from bank lines (one row each: the counterparty, the bank reference
  as invoice number, `EX`, `ZR` or `OS` by its treatment, [TAX-FILING.md](TAX-FILING.md#income-outside-invoices)),
  then the corrections of earlier returns to output figures (`OA`; boxes 3 and 6, and input tax `IA`, are in the
  purchase listing), dated on the last day of the return reporting them, numbered `Correction <period>`
  ([TAX-FILING.md](TAX-FILING.md#corrections-of-earlier-returns)): those of the returns whose last day is in the
  file's dates, so a period split into two files on the day a VAT group member joined or left has them, and
  `box7_not_in_faf`, once, in the file of its last part.
- Last, the VAT due again on bad debts recovered in the period: one `SR` row each, the customer and invoice number of
  the invoice written off, dated on the payment, a value of 0.00 and the VAT, as box 1 has it. The relief itself is in
  the return's adjustment column, which the listing does not carry ([TAX-FILING.md](TAX-FILING.md#bad-debt-relief)).
- A debit note is an invoice (an additional tax invoice, see [E-INVOICING.md](E-INVOICING.md#debit-notes)),
  so its lines are positive, under its own number and date.
- Each line shares in its category totals independently in AED and the document currency.
  The allocation also covers discounts, charges and credit notes. The VAT return
  rounds per category, so the lines add up exactly to the return: the rounding difference is spread a
  cent at a time over the largest lines, and never turns a line's sign (four AED 0.10 lines with AED
  0.02 VAT on the document show 0.01, 0.01, 0.00, 0.00, not a negative line).

### 4. General ledger

`GLDataStart`, one row per posting line dated in the period, sorted by date and account, then
`GLDataEnd,TotalDebit,TotalCredit,TransactionCountTotal,GLTCurrency` (`AED`).

Fields: TransactionDate, AccountID, AccountName, TransactionDescription, Name (customer or supplier),
TransactionID (`T` plus the posting number), SourceDocumentID, SourceType, Debit, Credit, Balance.

- Balance is the account's running balance, debit minus credit, including the opening balance at the
  start of the period. The last row of each account equals the trial balance at the end of the
  period.
- The ledger uses the company's accounting basis.
- SourceType is one of (Appendix 1 lists AR, AR credit notes, AP, AP credit notes, cash book and
  journal entries; every value fits the field's 20 characters):

  | Source | SourceType |
  | ------ | ---------- |
  | invoices and debit notes, bad debts recovered | `AR` |
  | receivables written off as bad debts ([LEDGER.md](LEDGER.md#bad-debts)) | `AR Cancel` |
  | credit notes | `AR Credit Note` |
  | expenses and supplier debit notes | `AP` |
  | supplier credit notes | `AP Credit Note` |
  | payments received, money back from a supplier | `Cash Receipt` |
  | refunds, expenses paid later | `Cash Disbursement` |
  | journals, revenue and costs spread over a period, partial exemption entries | `General Journal` |
  | bank | `Cash Book` |
  | stock | `Inventory` |
  | payroll | `Payroll` |
  | fixed assets, depreciation and disposals | `Fixed Assets` |

### Tax codes

| Code | Supplies | Purchases |
| ---- | -------- | --------- |
| `SR` | standard rated (S), profit margin scheme (N: the selling price less the VAT on the margin, and that VAT, as in box 1) | standard rated, goods bought for the margin scheme (`margin_goods`) |
| `ZR` | zero rated (Z) | zero rated |
| `EX` | exempt (E) | exempt |
| `RC` | reverse charge (AE) | reverse charge, imports of goods declared in the return |
| `OS` | out of scope (O); bank-line income out of scope | out of scope, other, goods under a customs suspension or in a designated zone (not imported for VAT yet, Executive Regulation Art. 47(1)) |
| `OA` | correction of an earlier return's output figures (boxes 1a–1g, 4, 5) | correction of the reverse charge output tax (boxes 3, 6) |
| `IA` | – | correction of an earlier return's input tax (boxes 9, 10) |

Imported goods whose VAT was paid at customs are `SR`: an input tax paid like a standard-rated purchase and
recovered in box 9 (RD Appendix 8: box 9 covers "other purchases for which VAT has been paid").

## Validation summary

The check and the download return the same summary:

| Part | Reconciles when |
| ---- | --------------- |
| Supplies | The standard-rated, zero-rated and exempt net values in the file equal the return's boxes 1a–1g, 4 and 5, and the standard-rated VAT equals the VAT in boxes 1a–1g. |
| Purchases | The purchases’ direct input tax at the recovery date, plus the residual input tax the period's partial exemption percentage recovers, equals boxes 9 and 10 of the return. |
| Reverse charge | The VAT of the purchase rows coded `RC` and of the corrections of boxes 3 and 6 equals the VAT of boxes 3 and 6 (`reverse_charge: { listed, return, ok }`). |
| Ledger | Debits equal credits, and every account's closing balance in the file equals the trial balance at the end of the period. |
| VAT accounts | What the books credit to 2100 and debit to 1300 in the period against boxes 12 and 13, split into figures entered in the returns, timing and the unexplained rest (`vat_accounts`; [TAX-FILING.md → Reconciliation with the books](TAX-FILING.md#reconciliation-with-the-books)). Shown; the file's `ok` does not depend on it. |
| File | The generated file, read back, follows Appendix 5: the start and end markers in order, the number of fields of every row, each value's data type (String[n] lengths, `DD-MM-YYYY` dates, Decimal[14,2] amounts, Long counts) and footer totals and counts that add up to the rows. |

The page shows the VAT accounts on the company's accounting basis. It flags an unexplained difference
even when all the file totals agree. The API reports this comparison separately in `vat_accounts.ok`.

The return figures are computed live for the period, from the same documents as the VAT return
page and the corrections of earlier returns reported in the returns whose last day is in the dates, before any
manual adjustments.

The file check is the output control of the FTA checklist ("notify users when the FAF is not
generated correctly"): each problem names the file line, the FTA field and what is wrong
(`too_long`, `invalid`, `missing`, `field_count`, `total_mismatch`); the page shows them in red and
tells the user not to send the file. The download still works, so the file can be inspected, and the
audit entry records `ok: false`. An amount of a trillion dirhams or more, for example, does not fit
Decimal[14,2] and is reported this way.

Warnings:
- `drafts_in_period`: draft invoices are not in the file;
- `expenses_pending_approval`: expenses awaiting approval are not in the file;
- `payroll_not_included`: the payroll postings are not in this member's books (an accountant without the
  payroll totals grant) and the company has payroll runs;
- `company_trn_missing`: the company has no TRN;
- `box7_not_in_faf`: a return of the dates has a box 7 figure (an adjustment to imports), which no row of the file
  carries;
- `previous_app_not_in_faf`: a return of the dates has figures of the app used before the company moved here
  ([TAX-FILING.md](TAX-FILING.md#the-period-you-moved-in)). The file has no rows for them, as their documents are in that
  app: keep its audit file or listings with this one. The summary names them (`previous_app: { supplies_net,
  supplies_vat, reverse_charge_vat, recoverable_vat, rows }`) and counts them between the listings and the return.

## API

| Method | Path | Who | Result |
| ------ | ---- | --- | ------ |
| GET | `/api/companies/:cid/faf/check?from=YYYY-MM-DD&to=YYYY-MM-DD` | accountant+ | the summary: `{ from, to, version, supplies, purchases, reverse_charge, ledger, vat_accounts, previous_app?, file: { ok, problems, errors: [{ line, field, error }] (first 50) }, ok, warnings }` |
| GET | `/api/companies/:cid/faf?from=YYYY-MM-DD&to=YYYY-MM-DD` | accountant+ | `{ name: "<TRN>_FAF_<from>_<to>.csv", content, summary, seal }`, and audits `faf.exported` |
| GET | `/api/companies/:cid/faf/master-files?from=YYYY-MM-DD&to=YYYY-MM-DD` | accountant+ | the companion file below: `{ name: "<TRN>_FAF_master_<from>_<to>.csv", content, summary: { suppliers, customers, products, rows, file }, seal }`, and audits `faf.master_files_exported` |

### Master files and cross-reference

Appendix 1 (section 2) lists master files the Appendix 5 layout has no table for: the supplier file (name, internal
id, location, the offices dealing with the company, TRN, reverse charges), the customer file (name, internal id,
location, zero-rating or out-of-scope indicator, TRN) and the product file (reference, description, tax code).
**Download → Master files and cross-reference** (beside the FAF) writes them as a companion file, so the FAF itself
stays byte for byte as Appendix 5 lays it out. Same conventions as the FAF (start and end markers, no header row,
CRLF, `String[n]`, an end row counting the rows; checked like it, `summary.file`) and sealed the same way
(`<name>.seal`):

| Table | Fields |
| ----- | ------ |
| `CompInfoStart` | as the FAF's |
| `SuppMasterStart` | `SupplierID` (the supplier profile's id; without a profile, an id made from the TRN, else the name, the same in every export), `SupplierName`, `SupplierTRN`, `Country`, `Emirate`, `Address`, `OfficesTransacting` (the addresses the period's purchases were dealt with, [SUPPLIERS.md](SUPPLIERS.md#address-offices-licence-and-representative)), `ReverseCharge` (`Y`/`N`) |
| `CustMasterStart` | `CustomerID`, `CustomerName`, `CustomerTRN`, `Country`, `Emirate`, `Address` (as on the invoices), `ZeroRatedOrOutOfScope` (`ZR`, `OS`) |
| `ProdMasterStart` | `ProductID`, `ProductCode` (SKU), `ProductDescription`, `TaxCode` (the item's tax category) |
| `XRefStart` | one row per listing row of the FAF, in its order (a bad debt's recovered VAT too: its invoice): `Listing` (`PURC`, `SUPP`), `InvoiceNo` and `LineNo` as the listing writes them, `SourceDocumentID` (the purchase, invoice or bank line), `PartyID`, `ProductID`, `GLTransactionIDs` (the general ledger's `TransactionID`s of that document in the period, separated by spaces; a document with more than the field's 250 characters hold, about 31, continues on further rows of the same listing row, so none is cut off) |

Each supplier, customer and product of the period's listings appears once, with the listing's name and TRN. Amounts in
the document's own currency are in the purchase and supply listings (`FCYCode`, `PurchaseFCY`/`SupplyFCY`,
`VATFCY`), where Appendix 5 has them; its general ledger table has none (amounts in AED, `GLTCurrency`), so neither
file adds them there. A
correction of an earlier return has no document, party or product; income booked from a bank line has no party.
For a foreign bank account each income part carries the account currency, its signed original
amount and the AED amount posted. Reversals reduce both columns.

### Seal

The RD says "The taxpayer should not be able to modify any value in the FAF" (3.1.3). Every export (VAT and
Excise) carries `seal`: the [return-file seal](TAX-FILING.md#return-files) (`hmac-sha256:<key id>:<hex>`,
format `faf`) over the CSV's exact bytes. Appendix 5 has no field for it and the file check refuses rows after
the last table, so the seal is a file of its own: the app saves it as `<name>.seal` beside the FAF, and the FAF
stays exactly in the FTA's format. **Tax → Check a return file** takes the FAF together with its `.seal`
(`POST /filings/check-file` with `{ file, seal }`) and answers unchanged, changed or sealed by another server;
a FAF without its seal reads as `{ format: "faf", status: "unsigned" }`. Files up to 6 MB can be checked (the
request limit, base64-encoded); a FAF saved again by another program (line ends, a byte order mark) is changed.

`422 to: out_of_range` when `to` is before `from` or the period is longer than five years. When closing more than
five years at once, the tax archive saves consecutive files and seals from the first newly closed day through
the closing date, including the Excise files for a registered company.

## FTA test data

The guidelines ask applicants to generate a FAF from "the test data provided by FTA" and to attach it,
and ask whether its content is "identical to the desired FAF output provided by FTA in Appendix 6".
That data is not public: Appendix 6 of the guidelines lists the test cases only, and the sample FAF
the Requirements Document says is "attached below" (Appendix 1, p. 16) is not in the published PDF
(it has no attachment or embedded file). The FTA sends the test data with the application; the vendor asked
the FTA for it on 15 December 2026.

Until then, `backend/tests/fta_faf.rs` books the closest equivalent through the API and compares the
generated file with `backend/tests/fixtures/fta/faf-expected.csv`, worked out by hand from the
documents, field by field (only the creation date and the product version are filled in at run time):

| Appendix 6 test case | Booked |
| -------------------- | ------ |
| 1. VAT return data: domestic sales, exports, intra-GCC supplies, exempt, out of scope, deemed supplies | Invoices to a UAE buyer (standard, exempt and out-of-scope lines, a deemed supply), a USD export to the US, an AED export to Saudi Arabia (no GCC state applies VAT yet, so an export) |
| 1. VAT return data: domestic purchases, imports of services and goods, other purchases, partial recovery | A standard purchase, imported services (reverse charge, USD), imported goods with their customs permit, zero-rated, blocked (entertainment), out-of-scope (unregistered supplier), exempt, and 60% recoverable purchases |
| 6. FAF data elements | Company names in English and Arabic, TRN, tax agency and agent, permit numbers, customer and supplier TRNs, export country, foreign-currency amounts, GL source types |
| 8, 9. Automatic FAF, FTA data types | The file through `GET /faf`, the file check, and the comparison |
| 12, 13. Tax invoices, credit and debit notes | A credit note and a debit note on the first invoice, a supplier credit note and a supplier debit note, and the payment of what is left |

The test also checks the VAT return boxes of the same quarter and that a sale beyond Decimal[14,2]
makes the summary fail with the line and field. Intra-GCC transfers and purchases (test case 1,
items 2, 4 and 12) have no UAE treatment until another GCC state applies VAT, and the excise FAF
(test cases 7, 10 and 11) is out of scope (point 9). When the FTA's own data arrives, book it the same
way and put its expected file next to this one.

The comparison also pins every GL line to an FTA source type (the SourceType table above), supplier credit
notes to `AP Credit Note`, and purchases of the same day to a fixed order.

## Open points

Checked against the sources above on 10–11 December 2026.

1. **Header rows.** The FTA document defines only the start and end marker rows. NetSuite and the
   ERPNext implementation add a row of column names after each start marker. Fiscenvo follows the
   FTA document: its sample FAF, which would settle it, is not published (see "FTA test data"). If the
   FTA's test data or an auditor asks for header rows, add them after each start marker.
2. **Purchase columns.** The FTA purchase table has no supplier country and no transaction id. Some
   vendors add them. Fiscenvo does not: the companion file ([Master files and cross-reference](#master-files-and-cross-reference))
   carries the supplier's location and ids and traces each row to its document and ledger entries.
3. **`OS` tax code.** The FTA document lists the tax codes only by example. `OS` (out of scope) is
   our code for out-of-scope supplies and purchases, which have no code in the document.
4. **Domestic reverse charge** (gold, electronic devices, hydrocarbons) is reported as `RC`, like
   imports. The document does not separate them.
5. **PermitNo.** The purchase form records the customs declaration
   number of imported goods (`permit_no`), and the FAF prints it.
6. **Tax agency and agent.** The company profile records the tax agency
   (name and TAN) and tax agent (name and TAAN), and the FAF prints them.
7. **GL sort order.** The document says the GL table is "sorted by InvoiceDate", which looks like a
   copy-paste from the other tables. Fiscenvo sorts by transaction date, then account.
8. **Payroll** postings are left out when the exporting member does not have them in their books, to
   keep salaries private: an accountant until an owner or admin grants payroll totals. The ledger then
   reconciles with the trial balance that member sees. Owners, admins and granted members get a
   complete file.
9. **Excise tax**: the Excise FAF (Appendix 6) is produced for excise-registered companies; see
   [Excise Tax FAF](#excise-tax-faf) and its own open points below.

## Excise Tax FAF

Appendix 6 of the FTA document defines a separate audit file for Excise Tax. Fiscenvo produces it for
companies registered for excise ([EXCISE.md](EXCISE.md)) under **Tax → FTA Audit File → Excise Tax**,
with the same format rules as the VAT file (CSV, CRLF, no header row, commas replaced, `DD-MM-YYYY`,
`31-12-9999`, two decimals, `FAFv1.0.0`). Each download is audited as `faf.exported` with `tax: "excise"`.
The file is named `<excise TRN>_ExciseFAF_<from>_<to>.csv`.

Five tables, in this order:

1. **Company information** (`CompInfoStart` … `CompInfoEnd`): as in the VAT file, with the excise TRN
   (the VAT TRN when the excise settings have none).
2. **Purchase listing** (`PurcDataStart` … `PurcDataEnd,PurchaseTotalAED,ExciseTaxTotalAED,TransactionCountTotal`):
   receipts of excise goods by date (imports and purchases, with production in the stock file). A receipt
   billed in parts has one row per linked bill line and a row for any unbilled remainder. The shares add to
   the receipt's full value and duty. SupplierName, SupplierTIN/TRN and InvoiceNo come from the linked purchase.
   PermitNo is the customs declaration recorded on an import; PurchaseValueAED is quantity × unit
   cost; ExciseTaxValueAED is the excise due on an import (box 1), else `0.00`. A receipt linked to a purchase
   in another currency shows that currency (FCYCode) and its value and excise at the purchase's rate
   (PurchaseFCY, ExciseTaxFCY); other receipts `XXX` and `0.00`.
3. **Supply listing** (`SuppDataStart` … `SuppDataEnd,SupplyTotalAED,ExciseTaxTotalAED,TransactionCountTotal`):
   invoice and credit note lines of excise goods by the stock movement date, matching EX200 and the stock
   file. Documents issued before release dates were recorded keep their issue date. SupplyValueAED is the line's net
   AED value (credit notes negative). ExciseTaxValueAED is the excise due on a release from a designated
   zone, or the deduction on an export (negative) as box 7 takes it: the tax paid on what left (Executive Regulation
   Art. 16; [EXCISE.md](EXCISE.md#taxable-events-and-deductions)), never more. Country follows the delivery destination for exports. A foreign billing
   address alone does not establish export. A direct export from a designated zone needs evidence of suspension. A
   document in another currency shows its value (SupplyFCY) and the excise at its rate (ExciseTaxFCY).
4. **General ledger**: the same table as in the VAT file, excise postings included (SourceType `Excise`).
5. **Stock file** (`SFStart` … `SFEnd`): for each excise good and each location that held it, an
   `Opening balance` row at the start of the period, then every movement in the period. A period holding the
   excise registration date has an `Opening stock at registration` row on that day with the quantity held then
   (Appendix 2 "Open stock balances when Excise law implemented"); for sweetened drinks also on 1 January 2026,
   when the sugar levy model (Cabinet Decision No. 197 of 2025) started.

   | Field | Value |
   | ----- | ----- |
   | WarehouseID | The FTA zone number of a designated zone, else the location's code or name |
   | ProductCode | SKU up to 20 characters. A longer SKU uses its first seven characters and a stable item ID suffix. Without an SKU the prefix is `item`. If two codes still coincide after CSV formatting, give the items distinct short SKUs before exporting. |
   | ExciseRate | The rate on the movement date: percent for ad valorem goods, AED per litre for sweetened drinks |
   | TransactionType | Opening balance, Import, Production, Purchase, Transfer in/out, Bin move, Sale, Return, Incorporated into other excise goods, Consumed in designated zone, Loss, Destroyed, Stock adjustment (excise goods are never assembled, so assembly rows do not occur) |
   | MovementDetails | Quantity, the location's balance after it, the document reference |
   | TransferID | The FTA's reference recorded on the transfer (`fta_reference`), else our transfer number (`TR-…`, also in MovementDetails) |
   | TransactionDate | The movement date |
   | TaxPaymentDate | The current FTA account settlement date of the return that taxed the movement, or `31-12-9999` when unpaid. Both transfer lines use the release period on dispatch. Only returns predating the account use their recorded filing payment date. |
   | StockDutyStatus | `Duty suspended` in a designated zone, `Duty paid` elsewhere |
   | StockAdjustment | The reason of an adjustment (write-off, loss, destruction) |
   | GoodsLocation | The location's name and address |

### Tax codes

Appendix 4 gives the excise tax type `ET` with the example codes `T` (taxable) and `D` (deductible); the
supply listing's TaxCode is `String[2]`.

| Code | Meaning |
| ---- | ------- |
| `T` | Excise due: an import, a release from a zone; also a correction of these in an earlier return |
| `D` | Deductible: an export of duty-paid goods; also a correction of deductions in an earlier return |
| `S` | Duty suspended: imported into, or exported from, a designated zone (ours) |
| `P` | Duty paid earlier: a purchase from a registered supplier or a UAE sale from a duty-paid location (ours) |

### Validation summary

| Part | Reconciles when |
| ---- | --------------- |
| Purchases | The excise on the listed imports equals the excise due on imports in the period (`lines` counts the rows as `PurcDataEnd` does, corrections of earlier returns included) |
| Supplies | The excise on the listed lines equals the excise due and deducted on invoices in the period |
| Stock | For every good and location, the opening balance plus the movements equals the stock at the end of the period |
| Ledger | As in the VAT file |
| File | The file read back against Appendix 6 (`verify_excise`): markers in order, field counts, data types (stock file dates included) and the listings' footer totals, each problem with its line and field (`file`) |

Warnings: `excise_trn_missing`, `exports_not_deducted` (proof of export is off), `payroll_not_included`,
`zone_transfer_reference_missing` (a transfer in or out of a designated zone without the FTA's reference; the
summary lists them in `transfers_without_reference`; the file still generates).
`409 excise_not_registered` when the company is not registered for excise.

| Method | Path | Who | Result |
| ------ | ---- | --- | ------ |
| GET | `/api/companies/:cid/faf/excise/check?from=&to=` | accountant+ | the summary: `{ from, to, version, tax: "excise", purchases, supplies, stock, ledger, file, transfers_without_reference, ok, warnings }` |
| GET | `/api/companies/:cid/faf/excise?from=&to=` | accountant+ | `{ name, content, summary, seal }` ([seal](#seal)), and audits `faf.exported` |

### Key data elements (Certification Guidelines, test case 7)

| # | Element | Where |
| - | ------- | ----- |
| 1, 3, 4 | Company name, TRN, FAF version | Company information |
| 2 | User ID | The audit log (`faf.exported` names the user) |
| 5, 13, 18, 19 | GL/ID, transaction IDs, receivables, payables | General ledger (AccountID, TransactionID, SourceType AR/AP) |
| 6, 8 | Locations of suppliers and customers | Supplier and customer country in the documents; Country on exports |
| 7 | Reverse charges | Not applicable to excise (no reverse charge) |
| 9 | Tax codes | TaxCode |
| 10, 11, 12 | Invoice numbers, dates, permit numbers | Purchase and supply listings |
| 14, 15 | Debit and credit amounts | General ledger |
| 16, 17 | Excise amounts in actual currency and AED | ExciseTaxValueAED; ExciseTaxFCY (see open points) |
| 20, 21, 24 | Product references, descriptions, codes | ProductDescription, ProductCode |
| 22, 32 | Designated zone identifiers, physical location | WarehouseID, GoodsLocation |
| 23 | Opening stock balances | `Opening stock at registration` rows (open point 3) and `Opening balance` rows |
| 25 | Excise rate per product | ExciseRate |
| 26, 27, 28, 29, 30, 31 | Transaction types, movement details, dates, tax payment dates, duty status, adjustments | Stock file |

### Excise open points

1. **Codes `S` and `P`** are ours; the FTA document lists only `T` and `D` by example.
2. **Foreign currency**: stock is valued in AED. A receipt not linked to its purchase (production, opening
   stock, a receipt entered alone) shows `XXX` and `0.00`; excise is computed in AED and shown in the foreign
   currency at the document's rate.
3. **Opening stock "when the Excise law was implemented"** (2017) predates most companies' use of
   Fiscenvo. The file gives the stock held at the excise registration date (and at 1 January 2026 for drinks);
   the balance at the start of any other period is its `Opening balance`.
4. **Stock file quantity**: the table has no quantity field, so the quantity is in MovementDetails.
5. **Stock file scope**: Appendix 2 asks for records "for each designated zone (warehouse)". Fiscenvo
   lists every location that held excise goods, with its duty status, so producers and importers outside
   zones have a stock file too.

## VAT group export

A VAT group files one return, so its audit file covers every member ([TAX-FILING.md](TAX-FILING.md#vat-groups)). It
is exported from the representative member, by an owner of every member signed in, for dates within one membership:
dates across a day a member joined or left answer `409 vat_group_membership_changed`, so split them there (the
requirement's "data residing in ... multiple sources", RD 3.1.3).

- The company table carries the group TRN, and so does the file name; so do the master files, whose supplier and
  product rows come from every member's supplier profiles and items.
- The purchase and supply listings hold every member's documents of the dates without the supplies between members,
  exactly as the group's return selects them.
- The general ledger holds each member's postings, its accounts prefixed by the member (`M1-1100`, `M2-1100`, …, in
  the order the summary lists the members), its totals over all members.
- The summary reconciles each member on its own (`members`: its company, prefix and summary) and the group as a
  whole; one member's failed check fails the group's.
