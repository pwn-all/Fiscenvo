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
| FTA, *Certification Guidelines for Tax Accounting Software Providers*, Appendix 2 (self-review checklist) and Appendix 6 (test cases) | read 11 December 2026 | The test cases the FAF test follows, "notify users when the FAF is not generated correctly" |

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
| TaxAgencyName, TAN, TaxAgentName, TAAN | The tax agency and tax agent that file for the company, from the company profile (Settings → Company → Tax → *Tax agency and tax agent*); empty when the company files itself |
| PeriodStart, PeriodEnd | The chosen period |
| FAFCreationDate | Today (UAE) |
| ProductVersion | The build: `Fiscenvo <version> (official build <commit>)`, or `community build` for any copy not made by the release workflow ([RELEASES.md](RELEASES.md)) |
| FAFVersion | `FAFv1.0.0` |

### 2. Purchase listing

`PurcDataStart`, one row per approved expense, supplier credit note or supplier debit note in the
period, sorted by date and then document number, then the footer row
`PurcDataEnd,PurchaseTotalAED,VATTotalAED,TransactionCountTotal`.

Fields: SupplierName, SupplierTRN, InvoiceDate, InvoiceNo, PermitNo, LineNo (`1`),
ProductDescription, PurchaseValueAED, VATValueAED, TaxCode, FCYCode, PurchaseFCY, VATFCY.

- PermitNo is the customs declaration (import permit) number of imported goods, entered on the
  purchase form when the treatment is *Imported goods* (at most 20 characters, as the FTA field).
- A supplier credit note is negative; a supplier debit note (an extra invoice that raises an earlier
  one) is positive, like any purchase.

The rows are the expenses the VAT return uses. The recoverable VAT (boxes 9 and 10 of the return) is
part of the check, but it is not a FAF column: VATValueAED is the VAT on the document, including
VAT that cannot be recovered.

### 3. Supply listing

`SuppDataStart`, one row per invoice or credit note line in the period, sorted by the date of supply,
then `SuppDataEnd,SupplyTotalAED,VATTotalAED,TransactionCountTotal`.

Fields: CustomerName, CustomerTRN, InvoiceDate, InvoiceNo, LineNo, ProductDescription,
SupplyValueAED, VATValueAED, TaxCode, Country, FCYCode, SupplyFCY, VATFCY.

- Country is filled only for zero-rated supplies to customers outside the UAE (exports).
- A debit note is an invoice (an additional tax invoice, see [E-INVOICING.md](E-INVOICING.md#debit-notes)),
  so its lines are positive, under its own number and date.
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
- SourceType is one of (Appendix 1 lists AR, AR credit notes, AP, AP credit notes, cash book and
  journal entries; every value fits the field's 20 characters):

  | Source | SourceType |
  | ------ | ---------- |
  | invoices and debit notes | `AR` |
  | credit notes | `AR Credit Note` |
  | expenses and supplier debit notes | `AP` |
  | supplier credit notes | `AP Credit Note` |
  | payments received, money back from a supplier | `Cash Receipt` |
  | refunds, expenses paid later | `Cash Disbursement` |
  | journals, revenue and costs spread over a period | `General Journal` |
  | bank | `Cash Book` |
  | stock | `Inventory` |
  | payroll | `Payroll` |
  | fixed assets, depreciation and disposals | `Fixed Assets` |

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
| File | The generated file, read back, follows Appendix 5: the start and end markers in order, the number of fields of every row, each value's data type (String[n] lengths, `DD-MM-YYYY` dates, Decimal[14,2] amounts, Long counts) and footer totals and counts that add up to the rows. |

The return figures are computed live for the period, from the same documents as the VAT return
page, before any manual adjustments.

The file check is the output control of the FTA checklist ("notify users when the FAF is not
generated correctly"): each problem names the file line, the FTA field and what is wrong
(`too_long`, `invalid`, `missing`, `field_count`, `total_mismatch`); the page shows them in red and
tells the user not to send the file. The download still works, so the file can be inspected, and the
audit entry records `ok: false`. An amount of a trillion dirhams or more, for example, does not fit
Decimal[14,2] and is reported this way.

Warnings:
- `drafts_in_period`: draft invoices are not in the file;
- `expenses_pending_approval`: expenses awaiting approval are not in the file;
- `payroll_not_included`: an accountant exports, and payroll postings are visible only to owners and
  admins;
- `company_trn_missing`: the company has no TRN.

## API

| Method | Path | Who | Result |
| ------ | ---- | --- | ------ |
| GET | `/api/companies/:cid/faf/check?from=YYYY-MM-DD&to=YYYY-MM-DD` | accountant+ | the summary: `{ from, to, version, supplies, purchases, ledger, file: { ok, problems, errors: [{ line, field, error }] (first 50) }, ok, warnings }` |
| GET | `/api/companies/:cid/faf?from=YYYY-MM-DD&to=YYYY-MM-DD` | accountant+ | `{ name: "<TRN>_FAF_<from>_<to>.csv", content, summary }`, and audits `faf.exported` |

`422 to: out_of_range` when `to` is before `from` or the period is longer than five years.

## FTA test data

The guidelines ask applicants to generate a FAF from "the test data provided by FTA" and to attach it,
and ask whether its content is "identical to the desired FAF output provided by FTA in Appendix 6".
That data is not public: Appendix 6 of the guidelines lists the test cases only, and the sample FAF
the Requirements Document says is "attached below" (Appendix 1, p. 16) is not in the published PDF
(it has no attachment or embedded file). The FTA sends the test data with the application.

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

What the comparison changed: credit notes, payments of expenses, assets and spread revenue and costs
had internal source names (such as `credit_note` or `expense_payment`) instead of FTA source types,
supplier credit notes showed as plain `AP`, and purchases of the same day had no fixed order.

## Open points

Checked against the sources above on 10–11 December 2026.

1. **Header rows.** The FTA document defines only the start and end marker rows. NetSuite and the
   ERPNext implementation add a row of column names after each start marker. Fiscenvo follows the
   FTA document: its sample FAF, which would settle it, is not published (see "FTA test data"). If the
   FTA's test data or an auditor asks for header rows, add them after each start marker.
2. **Purchase columns.** The FTA purchase table has no supplier country and no transaction id. Some
   vendors add them. Fiscenvo does not.
3. **`OS` tax code.** The FTA document lists the tax codes only by example. `OS` (out of scope) is
   our code for out-of-scope supplies and purchases, which have no code in the document.
4. **Domestic reverse charge** (gold, electronic devices, hydrocarbons) is reported as `RC`, like
   imports. The document does not separate them.
5. **PermitNo**: resolved on 11 December 2026. The purchase form records the customs declaration
   number of imported goods (`permit_no`), and the FAF prints it.
6. **Tax agency and agent**: resolved on 11 December 2026. The company profile records the tax agency
   (name and TAN) and tax agent (name and TAAN), and the FAF prints them.
7. **GL sort order.** The document says the GL table is "sorted by InvoiceDate", which looks like a
   copy-paste from the other tables. Fiscenvo sorts by transaction date, then account.
8. **Payroll** postings are left out when an accountant exports, to keep salaries private. The
   ledger then reconciles with the trial balance that accountant sees. Owners and admins get a
   complete file.
9. **Excise tax** (Appendix 6 of the FTA document) is not produced. Fiscenvo does not handle excise
   goods.
