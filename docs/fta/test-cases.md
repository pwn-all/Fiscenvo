# Test cases (Appendix 6): steps, results and evidence

Each case quotes the FTA *Certification Guidelines for Tax Accounting Software Providers* (September
2017), Appendix 6 "Test Cases" (pp. 28–30). "RD" is the FTA *Requirements Document for Tax Accounting
Software* (October 2017).

For each case: the steps a user takes in Fiscenvo, the expected result, the evidence file written by
`backend/tests/fta_evidence.rs` (paths relative to its output directory; `manifest.md` there lists them
all) and the screens of `scripts/fta-screens.mjs` ([below](#screens)). The sample company of the evidence
set is Falcon Trading LLC (فالكون للتجارة ذ.م.م), TRN 100123456700003, quarterly VAT periods; its Q3 2026
return is filed and Q4 2026 (1 October to 31 December) is approved. Figures below are from that set.

| Case | Subject | Result |
| ---- | ------- | ------ |
| [1](#case-1-vat-return-data-elements) | VAT return data elements | Met; items 2, 4, 6 and 12 not applicable in the UAE today |
| [2](#case-2-encrypted-vat-return-file-automatically) | Encrypted VAT return file, automatically | Partly: automatic, not encrypted |
| [3](#case-3-vat-return-file-in-the-fta-format) | VAT return file in the FTA format | Partly: EmaraTax VAT 201 boxes (not the 2017 layout), `.xlsx`, `.xml`, JSON and CSV |
| [4](#case-4-credentials-in-the-encrypted-vat-return-file) | Credentials in the encrypted file | Partly: software name and version, TRN, vendor name and registration once set; sealed, not encrypted |
| [5](#case-5-automatic-filing-on-the-e-tax-portal) | Automatic filing on the e-Tax portal | Not met (no public FTA API) |
| [6](#case-6-vat-faf-data-elements) | VAT FAF data elements | Met |
| [7](#case-7-excise-faf-data-elements) | Excise FAF data elements | Met (with stated interpretations) |
| [8](#case-8-automatic-vat-faf-by-a-user) | Automatic VAT FAF by a user | Met |
| [9](#case-9-vat-faf-data-types) | VAT FAF data types | Met |
| [10](#case-10-automatic-excise-faf-by-a-user) | Automatic Excise FAF by a user | Met |
| [11](#case-11-excise-faf-data-types) | Excise FAF data types | Met |
| [12](#case-12-tax-invoices) | Tax invoices | Met |
| [13](#case-13-creditdebit-notes) | Credit and debit notes | Met |

## Case 1: VAT return data elements

> "System should capture at least the following key data elements necessary for the generation of a VAT
> return file:" (14 items)

**Steps.** Record sales in **Sales → Invoices** (choose the tax category per line: standard `S`, zero
`Z`, exempt `E`, out of scope `O`; transaction flags such as *Deemed supply* or *Export*) and purchases in
**Purchases → Expenses** (choose the VAT treatment and the recoverable share). Then open **Tax → Returns**
and the period.

**Expected result.** Every item is captured with its treatment and lands in the right box of the VAT 201
return. Q4 2026 of the evidence set: box 1b 6,500.00 / VAT 325.00; box 3 367.25 / 18.36; box 4
9,922.50; box 5 60,000.00; box 6 20,900.00 / 1,045.00; box 9 4,400.00 / 150.00; box 10 21,267.25 /
1,063.36; payable (box 14) 175.00. RPB-2026-41 has a supplier net of 400.00 and import Excise of
500.00. Its Art. 35 VAT base is 900.00 and its self-assessed VAT is 45.00.

| No. | Data element (verbatim) | In Fiscenvo | Evidence (Q4 2026) | VAT 201 box |
| --- | ----------------------- | ----------- | ------------------ | ----------- |
| 1 | "Domestic sales (standard-rated supplies)" | Invoice lines with category `S` to UAE customers | INV-00002 (and the simplified INV-00007, INV-00009) | 1a–1g, by the emirate of the company's establishment |
| 2 | "Intra-FCC transfer of imported goods (standard-rated supplies)" | Not applicable: no GCC state is an implementing state for UAE VAT yet; goods leaving the UAE are exports | – | – |
| 3 | "Import from outside of GCC subject to reverse charge (standard-rated supplies)" | Expense treatment *Reverse charge* (imported services) or *Imported goods (customs)* | CC-2026-10 (services, USD); SZP-889, RPB-2026-41 (goods, with customs permit) | 3 and 10; 6 and 10 |
| 4 | "Intra-GCC purchase (standard-rated supplies)" | Not applicable (as item 2); recorded as an import | – | 3 or 6 |
| 5 | "Exports (zero-rated supplies)" | Invoice lines `Z` with the *Export* flag; the customer's country | INV-00003 (services to the US, USD), INV-00004 (goods to Saudi Arabia) | 4 |
| 6 | "Intra-GCC supplies (outside the scope of VAT supplies)" | Not applicable (as item 2); a supply to a GCC customer is an export | INV-00004 | 4 |
| 7 | "Exempt supplies (exempt supplies)" | Invoice lines `E` with the exemption reason (Decree-Law Art. 46) | INV-00005 line 1 (residential lease) | 5 |
| 8 | "Out of scope supplies (outside the scope of VAT supplies)" | Invoice lines `O` | INV-00005 line 2 (government fees) | not reported (FAF code `OS`) |
| 9 | "Deemed supplies (deemed supplies)" | Invoice with the *Deemed supply* transaction flag | INV-00006 (gift hampers) | 1a–1g |
| 10 | "Domestic purchase (standard-rated purchases)" | Expense treatment *Standard-rated* with the supplier TRN | DEWA-7781, AFF-5521, DEWA-CN-12 (supplier credit note), AFF-5521-D1 (supplier debit note) | 9 |
| 11 | "Import from outside of GCC (imports including imports under suspension, imports under normal VAT deferment scheme)" | Expense treatment *Imported goods (customs)* with the customs declaration number and how its VAT is met: declared in the return (reverse charge, the former deferment), paid at customs, or under a customs suspension or in a designated zone, with the release as a VAT-only entry ([TAX-FILING.md](../TAX-FILING.md#imported-goods)); test `backend/tests/vat_recovery.rs` | SZP-889 (permit 101-26-0012345), RPB-2026-41 | 6 and 10; paid at customs 9; suspended none |
| 12 | "Intra-GCC purchases (imports including imports under suspension, imports under normal VAT deferment scheme)" | Not applicable (as item 2); recorded as an import | – | 6 |
| 13 | "Other purchases (zero-rated, disallowed expenses, purchases from non-VAT registered suppliers, exempt outside the scope of VAT)" | Treatments *Zero-rated*, *Exempt*, *Out of scope*; blocked input tax at 0% recoverable | EK-445 (zero), ATL-3321 (entertainment, blocked), AC-17 (unregistered supplier, out of scope), GTB-1101 (exempt) | not in 9 (FAF lists them) |
| 14 | "Total recoverable input tax under partial exemption method (standard-rated purchases)" | *Recoverable VAT (%)* removes blocked input tax; a company with exempt supplies says what each purchase is used for, and the return computes the standard-method percentage per period, the yearly correction, the actual-use adjustment, the capital assets scheme adjustments and any FTA-approved percentage (Executive Regulation Art. 55, 57-58; [TAX-FILING.md](../TAX-FILING.md#partial-exemption)); test `backend/tests/vat_recovery.rs` | AFF-5521 and AFF-5521-D1 at 60% | 9 and 10 (recoverable VAT column); the yearly correction, actual-use and capital assets scheme adjustments in 9's adjustment column |

**Evidence.** `vat-return/2026Q4-approved.json` (boxes, data checks, checklist and approval),
`vat-return/2026Q4-export.json` and `.csv`, `faf/100123456700003_FAF_2026-10-01_2026-12-31.csv` (every
transaction with its tax code), `invoices/*.pdf`.
**Screens.** 06, 09, 12, 13. **Tests.** `backend/tests/fta_evidence.rs` asserts the boxes above on the
evidence set. `backend/tests/fta_faf.rs` books a smaller set of the same kinds of transaction and checks it box
by box and against an expected FAF (Q4 2026 there: box 1b 6,200.00 / 310.00, box 6 20,000.00 / 1,000.00, box 9
4,300.00 / 145.00, box 10 20,367.25 / 1,018.36; boxes 3, 4 and 5 as above). Also `backend/tests/phase2.rs`. **Manual.** [§4](../manual/en.md#4-sales), [§5](../manual/en.md#5-purchases),
[§6](../manual/en.md#6-vat-return-preparation-and-approval).

## Case 2: Encrypted VAT return file, automatically

> "System should automatically generate an encrypted VAT return file with no assistance required from the
> software vendor or any other IT specialist."

**Steps.** **Tax → Returns** → the period → confirm the checklist (accountant) → **Approve** (owner or
admin) → **Export JSON**, **Export CSV**, **XLSX** or **XML**; or **Upload to EmaraTax with its offline
template** → the blank template downloaded from EmaraTax, filled from the approved return
([TAX-FILING.md](../TAX-FILING.md#emaratax-offline-template)).

**Result: partly met.** The user produces the return file alone, from the approved snapshot, in one
click. Every file is sealed (HMAC-SHA256 under a key the server holds), and **Tax → Check a return
file** (also for the Excise and Corporate Tax files) tells whether it was changed after export. It is **not encrypted**. The RD (section 5, p. 11) describes the encryption
only as credentials the e-Tax portal would authenticate; no scheme or key has been published
([Gap 1](checklist.md#gaps)).

**Evidence.** `vat-return/2026Q4-export.json`, `.csv`, `.xlsx` and `.xml`; `vat-return/2026Q4-file-check.json`
(each export checked as unchanged, and as changed after one edit); `vat-return/2026Q4-emaratax-template.xlsx` (the
EmaraTax offline template filled from the approved return).
**Screens.** 13.
**Manual.** [§6.6](../manual/en.md#66-filing).

## Case 3: VAT return file in the FTA format

> "System should generate the VAT return file in the format mandated by the FTA."

**Result: partly met.** The file holds every box of the current EmaraTax VAT 201 (1a–14, amount, VAT and
adjustment columns) in the form's order, with the taxpayer and the period. The RD asks for `.xlsx` and
`.xml` (section 5) in its Appendix 8 layout, the 2017 ITAS form whose box numbers differ from today's
(for example the reverse charge is box 2 there and box 3 in EmaraTax); Fiscenvo follows EmaraTax and
writes JSON, CSV, `.xlsx` and `.xml` ([Gap 1](checklist.md#gaps)). The `.xlsx` names the taxpayer and
its TRN, the tax period, its due date and status, and the software name and version (row 2) above the
boxes.

The file EmaraTax itself takes is its offline VAT 201 template: Fiscenvo fills it from the approved return
(every box's input cells, the refund and profit margin scheme answers; the rest of the workbook byte for byte)
and refuses any other layout ([TAX-FILING.md](../TAX-FILING.md#emaratax-offline-template); test
`backend/tests/fta_gaps.rs` `the_emaratax_template_is_filled_from_the_approved_return`, golden test
`backend/src/emaratax.rs` against the template in `backend/tests/fixtures/emaratax/`). The return of a qualifying
e-commerce registrant, whose box 1 is split into e-commerce and other supplies, is not filled into the template; its
figures are typed in on EmaraTax.

**Upload to EmaraTax: done on 15 December 2026.** The VAT 201 offline template EmaraTax offered (marked "last
updated 06/09/2022") was filled by Fiscenvo from the approved return of a demo company for August to October 2026
and uploaded into EmaraTax, which read every box as filled: box 1b (Dubai) amount AED 44,900 and VAT 2,245, box 9
amount 1,000 and VAT 50, box 14 (payable tax) 2,195. The company's EmaraTax account and the uploaded file are
not in this repository.

**Evidence.** `vat-return/2026Q4-export.csv`, `.xlsx` and `.xml` (one row or element per box: box,
label, amount, VAT, adjustment); `vat-return/2026Q4-emaratax-template.xlsx`.
**Doc.** [TAX-FILING.md → VAT 201 prefill](../TAX-FILING.md#vat-201-prefill).

## Case 4: Credentials in the encrypted VAT return file

> "System should encrypt the VAT return file to contain the following details which will serve the purpose
> of credentials to authenticate upload onto Integrated Tax Administration System (ITAS):"

| Detail (verbatim) | In the export |
| ----------------- | ------------- |
| "Registration Number - a unique number which will be assigned to the vendor by the FTA at the time of certification and registration" | When set (`FTA_VENDOR_REGISTRATION`): `vendor_fta_registration` (JSON), `VendorFTARegistration` (XML); assigned only at certification |
| "Company Name - tax accounting software vendor name" | When set (`FTA_VENDOR_NAME`): `vendor_name` (JSON, CSV), `VendorName` (XML), a line of the `.xlsx` header |
| "Tax Accounting Software (TAS) name" | Yes: `generator` (JSON), row 2 of the `.xlsx` |
| "Tax Accounting Software (TAS) version number" | Yes: `generator` (for example `Fiscenvo 1.1.1-beta (official build …)`) |
| "Tax Registration Number (TRN) for which the VAT return is generated" | Yes: `taxpayer.trn` (JSON), row 2 of the `.xlsx` |

**Result: partly met**: sealed, not encrypted ([Gap 1](checklist.md#gaps)). The vendor's name and registration
number are written once set; the number is assigned at certification.

## Case 5: Automatic filing on the e-Tax portal

> "System should automatically file VAT returns on the FTA's e-Tax portal (ITAS)."

**Result: not met.** ITAS has been replaced by EmaraTax, which publishes no filing API for software
vendors. The user types the approved figures into EmaraTax, or uploads EmaraTax's offline template that
Fiscenvo filled from the approved return (tried on EmaraTax on 15 December 2026, case 3), and records the FTA
reference with **Mark as filed**, which locks the period for what the return reads. A bridge to an FTA-approved tax integrator is prepared
(**Settings → Tax & filing → How returns are filed → Through a tax integrator**). The RD itself calls this integration "not an immediate need"
(p. 13) ([Gap 2](checklist.md#gaps)).

**Evidence.** `vat-return/2026Q3-filed.json` (a return marked filed with its reference).
**Doc.** [TAX-FILING.md → Can it file on EmaraTax automatically?](../TAX-FILING.md#can-it-file-on-emaratax-automatically).

## Case 6: VAT FAF data elements

> "System should capture at least the following key data elements necessary for the generation of a VAT
> FTA Audit File (FAF):" (21 items)

| No. | Element (verbatim) | Where Fiscenvo captures it | In the VAT FAF |
| --- | ------------------ | -------------------------- | -------------- |
| 1 | "Company name" | Settings → Company (English and Arabic legal names) | `TaxablePersonNameEn`, `TaxablePersonNameAr` |
| 2 | "User ID" | Each user's account; every export is audited with the user | Audit entry `faf.exported` (the file format has no user field) |
| 3 | "TRN" | Company profile | `TRN` |
| 4 | "FAF version indicator" | Fixed | `FAFVersion` = `FAFv1.0.0`; `ProductVersion` names the software build |
| 5 | "GL/ID" | Chart of accounts | `AccountID`, `AccountName` |
| 6 | "Locations of suppliers" | Supplier country on each purchase; the supplier profile's address (emirate in the UAE) and offices, and on each purchase the address it was dealt with | The RD purchase table has no location column ([FAF.md](../FAF.md#open-points) point 2); the companion file's supplier file has them ([FAF.md](../FAF.md#master-files-and-cross-reference)) |
| 7 | "Reverse charges" | Expense treatment | `TaxCode` = `RC` |
| 8 | "Locations of customers" | Customer address (emirate or country) | `Country` on zero-rated supplies to customers outside the UAE; the companion file's customer file |
| 9 | "Tax codes" | Line category and expense treatment; corrections of earlier returns | `TaxCode` (`SR`, `ZR`, `EX`, `RC`, `OS`, `OA`, `IA`) |
| 10 | "Invoice numbers" | Document numbers | `InvoiceNo` |
| 11 | "Invoice dates" | Issue date, date of supply | `InvoiceDate` |
| 12 | "Permit numbers" | Customs declaration number on imported goods | `PermitNo` |
| 13 | "Transaction IDs" | Every posting | `TransactionID`, `SourceDocumentID` |
| 14 | "Debit amounts" | Ledger | `Debit` |
| 15 | "Credit amounts" | Ledger | `Credit` |
| 16 | "VAT amounts in actual currency" | Document currency and rate | `VATFCY` with `FCYCode` |
| 17 | "VAT amounts in AED" | Computed | `VATValueAED` |
| 18 | "Accounts receivable" | Ledger | `SourceType` `AR`, `AR Credit Note`, receivable account |
| 19 | "Accounts payable" | Ledger | `SourceType` `AP`, `AP Credit Note`, payable account |
| 20 | "Product/service references" | Items (SKU), line item type and HS code | `ProductDescription` (the RD table has no product code column); the companion file's product file and cross-reference |
| 21 | "Description of goods/services" | Line description | `ProductDescription` |

The tax agency (TAN) and tax agent (TAAN) of RD Appendix 1 are captured in the company profile and
printed in the company table.

**Evidence.** `faf/100123456700003_FAF_2026-10-01_2026-12-31.csv`, `company.json`, `audit-log.json`
(`faf.exported` by the accountant). **Screens.** 04, 14. **Tests.** `backend/tests/fta_faf.rs`.
**Doc.** [FAF.md](../FAF.md).

## Case 7: Excise FAF data elements

> "System should capture at least the following key data elements necessary for the generation of an
> Excise Tax FTA Audit File (FAF):" (32 items)

All 32 elements are mapped in [FAF.md → Key data elements](../FAF.md#key-data-elements-certification-guidelines-test-case-7).
Interpretations to know: element 7 (reverse charges) does not apply to excise; element 23 ("open stock
balances when Excise Tax law was implemented") is given as the stock held on the excise registration date
(`Opening stock at registration`, and on 1 January 2026 for sweetened drinks) and the balance at the start of the
requested period; the stock file has no quantity column, so the quantity is in `MovementDetails`; codes `S` and `P`
are Fiscenvo's ([FAF.md → Excise open points](../FAF.md#excise-open-points)).

**Evidence.** `faf/100234567800003_ExciseFAF_2026-10-01_2026-12-31.csv` (an energy drink import with its
customs permit, linked to the supplier's invoice; a duty-paid sale; the stock file), `faf/excise-faf-summary.json`.
The excise supply and stock listings use the physical release date and delivery destination where recorded.
**Screens.** 15. **Tests.** `backend/tests/excise.rs`, including `excise_stock_and_audit_file_follow_the_release_day`.
**Doc.** [EXCISE.md](../EXCISE.md).

## Case 8: Automatic VAT FAF by a user

> "System should allow automatic production of a VAT FAF by a user with no assistance required from the
> software vendor or any other IT specialist."

**Steps.** As an owner, admin or accountant: **Tax → FTA Audit File (FAF)** → choose **From** and **To**
(any period up to five years) → **Check** → read the summary → **Download FAF**.

**Expected result.** A file named `<TRN>_FAF_<from>_<to>.csv`, and a summary showing the supplies,
purchases, ledger and file parts reconciled. The download is in the audit log as `faf.exported` with the
period and whether the file reconciled.

**Evidence.** `faf/100123456700003_FAF_2026-10-01_2026-12-31.csv` (made by the accountant),
`faf/vat-faf-summary.json` (`ok: true`). **Screens.** 14. **Manual.** [§8.2](../manual/en.md#82-how-to-generate-it).

## Case 9: VAT FAF data types

> "The VAT FAF should be as per the data types specified by the FTA provided in the Requirements Document
> for Tax Accounting Software."

**Expected result.** Every value follows RD Appendix 5: `String[n]` cut to length (commas and line breaks
replaced), dates `DD-MM-YYYY` (default `31-12-9999`), amounts `Decimal[14,2]` with two decimals and no
thousands separator, counts as `Long`, `XXX` and `0.00` without a foreign currency, CSV in UTF-8 with
CRLF. The file check reads the file back and names any value that breaks a type.

**Evidence.** `faf/vat-faf-summary.json` (`file: { ok: true, problems: 0 }`) and
`faf/faf-check-not-correct.json`: for January 2027 a sale of AED 2 trillion does not fit `Decimal[14,2]`,
and the check reports `too_long` for `SupplyValueAED` on line 7 and every total it affects.
**Screens.** 14. **Tests.** `backend/src/faf.rs` (`verify`, unit tests), `backend/tests/fta_faf.rs`.
**Doc.** [FAF.md → Format](../FAF.md#format).

## Case 10: Automatic Excise FAF by a user

> "System should allow automatic production of an Excise Tax FAF by a user with no assistance required
> from the software vendor or any other IT specialist."

**Steps.** For a company registered for excise (**Tax → Excise**): **Tax → FTA Audit File (FAF)** →
**Excise Tax** tab → period → **Check** → **Download FAF**.

**Evidence.** `faf/100234567800003_ExciseFAF_2026-10-01_2026-12-31.csv`, `faf/excise-faf-summary.json`
(`ok: true`; the warning `exports_not_deducted` says proof of export is not switched on for this company).
**Screens.** 15. **Manual.** [§8.2](../manual/en.md#82-how-to-generate-it).

## Case 11: Excise FAF data types

> "The Excise Tax FAF should be as per the data types specified by the FTA provided in the Requirements
> Document for Tax Accounting Software."

**Expected result.** The format rules of case 9, applied to the five tables of RD Appendix 6.
**Evidence.** The Excise FAF above. **Tests.** `backend/tests/excise.rs`.
**Doc.** [FAF.md → Excise Tax FAF](../FAF.md#excise-tax-faf).

## Case 12: Tax invoices

> "System should produce tax invoices"

**Steps.** **Sales → Invoices → New** → customer, dates, lines → **Issue**. The number is assigned on
issue; amounts, tax and dates can no longer be edited. Only an e-invoice refused before the buyer or the FTA had it can have
its other details corrected under its number, with the previous version kept
([E-INVOICING.md](../E-INVOICING.md#correcting-a-refused-e-invoice)). **Download PDF**; for a business buyer, the PINT AE XML.

**Expected result.** A bilingual tax invoice with the particulars of Executive Regulation Art. 59
("Tax Invoice" / "فاتورة ضريبية", supplier and recipient TRN, sequential number, dates, description,
quantity, unit price, rate and VAT per category, AED totals and the exchange rate for foreign currency),
and a **Simplified Tax Invoice** for a consumer (Art. 59(5)). Business invoices are also PINT AE 1.0.5
e-invoices.

**Evidence.** `invoices/INV-00002.pdf` and `.xml` (standard rated), `INV-00003` (export in USD),
`INV-00004` (export of goods to Saudi Arabia), `INV-00005` (exempt and out-of-scope lines), `INV-00006`
(deemed supply), `INV-00007.pdf` (simplified tax invoice; no XML, it is not an e-invoice), `INV-00009`
(excise goods), `INV-00002-einvoice-record.json` (the e-invoice as handed to a provider: the SHA-256 of
`INV-00002.xml`, delivery and reporting). **Screens.** 07, 20, 22. **Tests.** `backend/tests/sales.rs`, `b2c.rs`,
`scripts/validate-pint-ae.sh` (official Schematron and XSD in CI). **Manual.** [§4.3](../manual/en.md#43-tax-invoices),
[§4.4](../manual/en.md#44-e-invoicing-pint-ae).

## Case 13: Credit/debit notes

> "System should produce credit/debit notes"

**Steps.** Open an issued invoice → **Create credit note** (or **Create debit note**) → keep the lines
being credited (or only the increase) → choose the reason → **Issue**. Supplier credit and debit notes:
**Purchases → Expenses** → **Document → Credit note / Debit note**.

**Expected result.** A tax credit note (Decree-Law Art. 62(2), Executive Regulation Art. 60) that refers
to the original invoice and reduces the return in its own period; a debit note as the additional tax
invoice of Art. 62(1), printed "Tax Invoice · Debit Note", referring to the original. Both are PINT AE
documents for business buyers.

**Evidence.** `invoices/CN-00001.pdf` and `.xml` (one laptop returned on INV-00002, reason D),
`invoices/INV-00008.pdf` and `.xml` (debit note on INV-00002, reason C, two more hours); in the FAF
purchase listing DEWA-CN-12 (supplier credit note, negative) and AFF-5521-D1 (supplier debit note).
**Tests.** `backend/tests/fta_faf.rs`, `sales.rs`. **Manual.** [§4.5](../manual/en.md#45-credit-notes),
[§5.3](../manual/en.md#53-supplier-credit-and-debit-notes). **Doc.** [E-INVOICING.md → Debit notes](../E-INVOICING.md#debit-notes).

## Checklist controls in the evidence set

The self-review checklist ([checklist.md](checklist.md)) also asks about controls that a file shows only
as a record of attempts. The evidence generator makes those attempts through the API the web app uses:

| File | Checklist heading | What was attempted |
| ---- | ----------------- | ------------------ |
| `access-control.md` | System Access | A viewer recording an expense or exporting the FAF, an accountant approving a return, downloading a backup, reading the audit log or inviting a user, an account without a second factor, short, common and reused passwords: all refused |
| `input-validation.md` | Data Capture | Non-numeric amounts, an impossible date, an invalid TRN, empty forms, issuing twice, a repeated purchase (same supplier, kind and document number): refused. The repeated purchase is accepted only with an explicit confirmation |
| `period-lock.md` | Data Security Controls | Changing, moving, deleting and adding expenses and issuing an invoice in the filed Q3 2026, editing an issued invoice, reopening the filed return: all refused. The books closed up to 31 October 2026 (inside the open Q4): an expense, a journal, a fixed asset and a payroll run refused, reopening refused to the admin and to the owner without a reason, then done by the owner with a reason |
| `amendments/expense-history.json`, `amendments/journals.json` | Data Security Controls | An expense amended by the admin (who, when, before, after); a journal on the wrong account, reversed and posted again |
| `backup/fiscenvo-backup.json`, `backup/restore-report.json` | Backup Controls | A full backup restored into a new company: 4 customers, 11 invoices and 12 expenses, all present after the restore |
| `audit-log.json` | Audit trail | Every audit entry of all of the above, as the sealed export of Team → Audit trail writes it (Tax → Check a return file verifies it) |
| `build.json` | Processing Logic | The build that produced the set |

## Screens

`scripts/fta-screens.mjs` signs in (password, then the authenticator code) and writes these PNG files.
It runs against a server URL and account given in the environment (see the script's header). Screens
07, 09–11 and 14–15 depend on the company's data in the chosen period.

| File | Shows | Cases and checklist items |
| ---- | ----- | ------------------------- |
| `01-login-second-factor.png` | Sign-in asking for the authenticator code after the password | 2.13 |
| `02-settings-security.png` | Settings → Security: password change, two-step sign-in, recent security activity | 2.14 |
| `03-team-roles-and-audit-log.png` | Team: members and their roles, invitations, the audit log | 2.11, 2.12, 2.24 |
| `04-company-profile.png` | Settings → Company: names in English and Arabic, TRN, tax agency and agent | Case 6 |
| `05-tax-settings.png` | Settings → Tax & filing: VAT periods, with its history | 2.24 |
| `06-invoices.png` | Sales → Invoices | Cases 1, 12 |
| `07-invoice-detail.png` | An issued invoice with its History | Cases 12, 13; 2.24 |
| `08-invoice-new-incomplete.png` | A new invoice saved empty: required fields flagged | 2.16 |
| `09-expenses.png` | Purchases → Expenses in the period | Case 1 |
| `10-expense-history.png` | An expense with its History | 2.24 |
| `11-expense-locked.png` | An expense in a filed period, read-only (when `FTA_LOCKED_FROM`/`TO` are set) | 2.22 |
| `12-tax-returns.png` | Tax: the returns and the FTA Audit File card | Cases 1, 8 |
| `13-vat-return.png` | A VAT return: boxes, data checks, checklist, approval | Cases 1–3 |
| `14-faf-check.png` | The VAT FAF checked: the validation summary | Cases 6, 8, 9; 2.21 |
| `15-faf-excise.png` | The Excise FAF checked (excise-registered companies) | Cases 7, 10, 11 |
| `16-journal.png` | Accounting → Journal: entries and reversals | 2.23 |
| `17-reports.png` | Accounting → Reports | RD 3.1.1 |
| `18-backup-restore.png` | Settings → Import / Export: full backup and restore | 2.25 |
| `19-about-build.png` | Settings → Preferences → About: version, official build, commit, program SHA-256 | 1.2, 2.27 |
| `20-invoice-detail-ar.png` | The invoice in Arabic (right to left) | Arabic support |
| `21-tax-ar.png` | The Tax page in Arabic | Arabic support |
| `22-mobile-invoice-ar.png` | The invoice in Arabic on a phone | Arabic support |
