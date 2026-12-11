# FTA Audit File (FAF)

The FTA can ask a VAT-registered business for an FTA Audit File (FAF) during a tax audit. The FAF is
one CSV file with the company details, the purchase and supply listings, and the general ledger for a
period. Fiscenvo builds it from the same documents as the VAT return and from the ledger.

Go to **Tax → FTA Audit File (FAF)**, choose the period, and **Check**. When the summary reconciles,
**Download** the file. Owners, admins and accountants can export; viewers cannot. Each download is
recorded in the audit log as `faf.exported`, with the period and whether the file reconciled.
Checking without downloading is not recorded.

## Sources

| Source | Date | Used for |
| ------ | ---- | -------- |
| FTA, *Requirements Document for Tax Accounting Software*, section 4 and Appendix 5 "FTA VAT Audit File (FAF)" (pp. 28–34), published on tax.gov.ae | October 2017; read 10 December 2026 | Tables, field order, data types, default values, separators, version `FAFv1.0.0` |
| Oracle NetSuite help, "UAE Tax Audit File" (UAE localisation) | read 10 December 2026 | How another vendor reads the spec: header rows, extra columns |
| GitHub `wahni-green/uae_compliance`, pull request #4 (FAF report for ERPNext) | read 10 December 2026 | How an open-source implementation reads the spec |

We found no newer FAF specification from the FTA, so the 2017 document is the reference. Where the
other sources differ from it, Fiscenvo follows the FTA document. See the open points.

## Format

- Comma-separated values, UTF-8, lines end with CRLF. There is no column header row: the FTA
  document defines only the start and end marker rows.
- Commas and line breaks inside a value are replaced with spaces, because the FTA document forbids
  the separator inside fields. Strings are cut to the lengths the document gives (`String[n]`).
- Dates are `DD-MM-YYYY`. A missing date is the FTA default `31-12-9999`.
- Amounts have two decimals and no thousands separator. Credit notes are negative.
- Without a foreign currency, the currency code is `XXX` and the foreign-currency amounts are
  `0.00`, which are the FTA defaults.

The file has four tables, in this order.

### 1. Company information

`CompInfoStart`, one row, `CompInfoEnd`.

| Field | Value |
| ----- | ----- |
| TaxablePersonNameEn, TaxablePersonNameAr | Legal name, Arabic legal name |
| TRN | Company TRN |
| TaxAgencyName, TAN, TaxAgentName, TAAN | Empty (see open points) |
| PeriodStart, PeriodEnd | The chosen period |
| FAFCreationDate | Today (UAE) |
| ProductVersion | The build: `Fiscenvo <version> (official build <commit>)`, or `community build` for any copy not made by the release workflow ([RELEASES.md](RELEASES.md)) |
| FAFVersion | `FAFv1.0.0` |

### 2. Purchase listing

`PurcDataStart`, one row per approved expense or supplier credit note in the period, sorted by date,
then the footer row `PurcDataEnd,PurchaseTotalAED,VATTotalAED,TransactionCountTotal`.

Fields: SupplierName, SupplierTRN, InvoiceDate, InvoiceNo, PermitNo (empty), LineNo (`1`),
ProductDescription, PurchaseValueAED, VATValueAED, TaxCode, FCYCode, PurchaseFCY, VATFCY.

The rows are the expenses the VAT return uses. The recoverable VAT (boxes 9 and 10 of the return) is
part of the check, but it is not a FAF column: VATValueAED is the VAT on the document, including
VAT that cannot be recovered.

### 3. Supply listing

`SuppDataStart`, one row per invoice or credit note line in the period, sorted by the date of supply,
then `SuppDataEnd,SupplyTotalAED,VATTotalAED,TransactionCountTotal`.

Fields: CustomerName, CustomerTRN, InvoiceDate, InvoiceNo, LineNo, ProductDescription,
SupplyValueAED, VATValueAED, TaxCode, Country, FCYCode, SupplyFCY, VATFCY.

- Country is filled only for zero-rated supplies to customers outside the UAE (exports).
- Each line's AED amounts are its share of its tax category's total on the document. The VAT return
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
- SourceType is one of:

  | Source | SourceType |
  | ------ | ---------- |
  | invoices | `AR` |
  | expenses | `AP` |
  | payments | `Cash Receipt` |
  | refunds | `Cash Disbursement` |
  | journals | `General Journal` |
  | bank | `Cash Book` |
  | stock | `Inventory` |
  | payroll | `Payroll` |
  | depreciation and disposals | `Fixed Assets` |

### Tax codes

| Code | Supplies | Purchases |
| ---- | -------- | --------- |
| `SR` | standard rated (S) | standard rated |
| `ZR` | zero rated (Z) | zero rated |
| `EX` | exempt (E) | exempt |
| `RC` | reverse charge (AE) | reverse charge, imports of goods |
| `OS` | out of scope (O) | out of scope, other |

## Validation summary

The check and the download return the same summary:

| Part | Reconciles when |
| ---- | --------------- |
| Supplies | The standard-rated, zero-rated and exempt net values in the file equal the return's boxes 1a–1g, 4 and 5, and the standard-rated VAT equals the VAT in boxes 1a–1g. |
| Purchases | The recoverable VAT on the listed purchases equals boxes 9 and 10 of the return. |
| Ledger | Debits equal credits, and every account's closing balance in the file equals the trial balance at the end of the period. |

The return figures are computed live for the period, from the same documents as the VAT return
page, before any manual adjustments.

Warnings:
- `drafts_in_period`: draft invoices are not in the file;
- `expenses_pending_approval`: expenses awaiting approval are not in the file;
- `payroll_not_included`: an accountant exports, and payroll postings are visible only to owners and
  admins;
- `company_trn_missing`: the company has no TRN.

## API

| Method | Path | Who | Result |
| ------ | ---- | --- | ------ |
| GET | `/api/companies/:cid/faf/check?from=YYYY-MM-DD&to=YYYY-MM-DD` | accountant+ | the summary: `{ from, to, version, supplies, purchases, ledger, ok, warnings }` |
| GET | `/api/companies/:cid/faf?from=YYYY-MM-DD&to=YYYY-MM-DD` | accountant+ | `{ name: "<TRN>_FAF_<from>_<to>.csv", content, summary }`, and audits `faf.exported` |

`422 to: out_of_range` when `to` is before `from` or the period is longer than five years.

## Open points

Checked against the sources above on 10–11 December 2026.

1. **Header rows.** The FTA document defines only the start and end marker rows. NetSuite and the
   ERPNext implementation add a row of column names after each start marker. Fiscenvo follows the
   FTA document. If the FTA or an auditor asks for header rows, add them after each start marker.
2. **Purchase columns.** The FTA purchase table has no supplier country and no transaction id. Some
   vendors add them. Fiscenvo does not.
3. **`OS` tax code.** The FTA document lists the tax codes only by example. `OS` (out of scope) is
   our code for out-of-scope supplies and purchases, which have no code in the document.
4. **Domestic reverse charge** (gold, electronic devices, hydrocarbons) is reported as `RC`, like
   imports. The document does not separate them.
5. **PermitNo** (the customs permit for imports) is not recorded in Fiscenvo, so it is empty. A
   permit can be put in the expense's document number if an auditor needs it.
6. **Tax agency and agent** (TaxAgencyName, TAN, TaxAgentName, TAAN) are empty, because they are not
   in the company profile yet.
7. **GL sort order.** The document says the GL table is "sorted by InvoiceDate", which looks like a
   copy-paste from the other tables. Fiscenvo sorts by transaction date, then account.
8. **Payroll** postings are left out when an accountant exports, to keep salaries private. The
   ledger then reconciles with the trial balance that accountant sees. Owners and admins get a
   complete file.
9. **Excise tax** (Appendix 6 of the FTA document) is not produced. Fiscenvo does not handle excise
   goods.
