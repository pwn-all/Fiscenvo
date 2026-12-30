# Requirements Document crosswalk

Fiscenvo checked line by line against the FTA *Requirements Document for Tax Accounting Software* (October
2017, "RD"): sections 3 to 5, Appendix 7 (which transactions go in which VAT return box), both parts of
Appendix 8 (the VAT and Excise Tax returns) and Appendices 1 and 2 (key data elements). The RD was read
again on 13 December 2026, and the code is as of 30 December 2026 (version 1.1.1-beta).
`backend/tests/fta_pack.rs` checks that the code lists, the functions and the tests this pack names exist (code is
named by function, never by line). The checklist answers are in [checklist.md](checklist.md) and the test cases in
[test-cases.md](test-cases.md).

Answers: **Yes**, **Partly**, **No**, **N/A** (not for the software, or no longer in UAE law or on
EmaraTax). Code paths are under `backend/src/`, tests under `backend/tests/`. Points D1–D6 are explained
under [Detailed points](#detailed-points).

## 1. VAT return

### 1.1 The 2017 form (Appendix 8) and EmaraTax VAT 201

The RD's return is the 2017 ITAS form. Fiscenvo fills and exports the current EmaraTax VAT 201
(`filings.rs` `VAT_LABELS`). Two box numbers mean different things on the two forms: **2** and **7**.

| RD Appendix 8 (2017) | EmaraTax VAT 201 | Fiscenvo |
| -------------------- | ---------------- | -------- |
| Main: form type, document locator, filing type, submission date | Set by EmaraTax | N/A |
| Taxable person: TRN, names in English and Arabic, address, tax agency, TAN, tax agent, TAAN | Prefilled by EmaraTax from the TRN | Return files carry the legal name and TRN (`filings.rs` `export_json`). The FAF carries all of these but the address, for which its layout has no field. |
| Tax year; VAT return period reference number | Period | Period start, end and due date |
| 1a–1g Standard rated supplies by emirate | 1a–1g | 1a–1g |
| 2 Supplies subject to the reverse charge | 3 | 3 |
| 3 Zero rated supplies | 4 | 4 |
| 4 Supplies to registered customers in other GCC implementing states | None | N/A: no other GCC state applies VAT, so these are exports (box 4) |
| 5 Exempt supplies | 5 | 5 |
| 6 Import VAT accounted through UAE customs | 6 Goods imported into the UAE (prefilled by EmaraTax from customs) | 6: the imports recorded, or customs' figure as EmaraTax shows it, with the recorded figure kept beside it and the check `box6_differs_from_customs` |
| 7 Amendments or corrections to output figures | No box. Corrections go in the box amounts, reductions in the adjustment column of 1a–1g. **Box 7 is now "Adjustments to goods imported into the UAE".** | 7 = adjustments to imports: a net amount and its VAT with the customs declaration and the reason, proposed as the recorded imports less box 6 |
| 8 Totals | 8 | 8 |
| 9 Standard rated expenses | 9 | 9 |
| 10 Supplies subject to the reverse charge (inputs) | 10 | 10 |
| 11 Amendments or corrections to input figures | No box: the adjustment column of 9 (box 10 has none, on the form and in its offline template) | Box 9's adjustment column, every input tax adjustment (a box 10 adjustment is refused) |
| 12 Totals (inputs) | 11 | 11 |
| 12, 13, 14 Due, recoverable, net VAT | 12, 13, 14 | 12, 13, 14 |
| 15 Refund request Y/N | Refund question | `refund_requested` |
| Profit margin scheme Y/N | Same question | `profit_margin_scheme` (`filings.rs` `vat_figures`) |
| Goods transferred to GCC states; VAT paid on personal imports via agents; own goods moved to GCC states; recoverable VAT paid in GCC states | None | N/A (no GCC implementing state) |
| Tax refunds for tourists, by emirate (negative in 1a–1g) | 2, prefilled by the FTA | 2: for a retailer in the Tax Refunds for Tourists Scheme (setting), the refunds as EmaraTax shows them (zero or negative), in boxes 8, 12 and 14; 0 otherwise: without the setting an entry is refused, and a figure entered while in the scheme stays on its return (`filings.rs` `vat_figures`, `update`) |
| Declaration: user, declarant, Emirates ID, mobile, email | Entered on EmaraTax | N/A |

### 1.2 Appendix 7: transaction types, boxes and code

Invoice line categories: `S` standard, `N` profit margin scheme, `Z` zero, `E` exempt, `AE` domestic reverse
charge, `O` out of scope. Purchase treatments: `standard`, `zero`, `exempt`, `out_of_scope`, `reverse_charge`,
`import_goods` (customs: `reverse_charge`, `paid_at_customs`, `suspended`), `margin_goods`, each with an
attribution (`taxable`, `exempt`, `residual`). All the code is in `filings.rs` `vat_figures` unless another
file is named, and the FAF codes are in `faf.rs` `supply_code` and `purchase_code`.

| RD Appendix 7 box: description (code) | EmaraTax | Fiscenvo treatment (FAF code) | Code | Test | Answer |
| ------------------------------------- | -------- | ----------------------------- | ---- | ---- | ------ |
| Standard rated supplies: "Net outputs, output tax including credit notes thereof, domestic sales in Abu Dhabi/ Ajman/ Fujairah/ Ras al-Khaimah/ Sharjah/ Umm al-Quwain" (`SR`; the RD leaves out Dubai) | 1a–1g | `S` and `N` lines, net of credit notes, plus debit notes, deposits and deemed supplies, all in the box of the emirate of the establishment that made the supply (D2) (`SR`). For `N` the amount column holds the price less the VAT on the margin. | `filings.rs` `emirate_box` | `fta_faf.rs` `faf_matches_the_fta_test_cases` (1b); `pintae_scenarios.rs` `profit_margin_scheme_taxes_the_margin_and_shows_no_vat`; `fta_gaps.rs` `standard_rated_supplies_go_in_the_emirate_of_the_establishment` | Yes (D1, D2 fixed) |
| Supplies subject to the reverse charge (outputs): "Net outputs, output tax including credit notes thereof, imported goods and services from foreign suppliers" (`RC`) | 3, and 6 for goods through customs (as Appendix 8 box 2 says) | `reverse_charge` purchases (imported services, domestic reverse-charge purchases): full net and VAT in 3. `import_goods` + `reverse_charge`: 6. Supplier credit notes are negative. (`RC`) | `vat_figures` | `fta_faf.rs` (3, 6); `vat_recovery.rs` `imported_goods_by_customs_treatment` | Yes |
| Zero rated supplies: "Net outputs and credit notes thereof, Zero rated sales in UAE" (`ZR`) | 4 | `Z` lines, exports included (`ZR`) | `vat_figures` | `fta_faf.rs` (4) | Yes |
| Supplies to registered customers in other GCC implementing states (`IG`) | None | `Z` export in box 4 (`ZR`); `IG` is not used | `vat_figures` | `fta_faf.rs` (Saudi export in 4) | N/A |
| Exempt supplies: "Net outputs and credit notes thereof" (`EX`) | 5 | `E` lines and bank-line income treated as exempt (`EX`) | `filings.rs` | `fta_faf.rs` (5), `fta_gaps.rs` `income_from_bank_lines_reaches_the_return` | Yes |
| Amendments or corrections to output figures, tax not above AED 10,000 (`OA`) | Amount and VAT columns of 1a–1g, 3, 4, 5 (boxes 2 and 6 are prefilled on EmaraTax; import adjustments go in box 7) | Corrections of earlier returns reported on the return (`corrections`), FAF `OA` dated on the return's last day (a period split into two files for a VAT group member joining or leaving within it: in its last part's file, once). Routed as the law says (`filings.rs` `correction_checks`): payable tax raised or lowered by more than AED 10,000 for one period (an increase together with the sales of that period billed late and what other filed returns raised it by already; FTA VAT Returns User Guide, boxes 1 and 9: AED 10,000 or less either way in the return), or supplies moved between emirates or zero-rated or exempt supplies misreported with no tax difference (FTA Decision 8/2024), are errors that block approval (a voluntary disclosure, Tax Procedures Executive Regulation Art. 10(1)(a)); sales billed late without a correction beside them only warn (`late_supplies`); a lower tax of AED 10,000 or less is information (a voluntary disclosure is optional subject to the assessed tax floor in Art. 10(3) from 10 November 2026); each correction names the first day of the return it corrects; a correction found when an earlier return was not due yet belongs in that one (Art. 10(1)(b)(1), `found_on`). The 1a–1g adjustment column stays negative-only (FTA VAT User Guide, Returns, 2021) | `correction_checks` | `fta_gaps.rs` `corrections_of_earlier_returns_and_the_faf_seal`, `corrections_the_law_routes_to_a_voluntary_disclosure` | Yes |
| Standard rated purchase: "Net inputs, input tax including credit notes thereof, including domestic purchase and other purchases for which VAT has been paid" (`SR`) | 9 | `standard` with recoverable VAT, and `import_goods` + `paid_at_customs`: recoverable share in 9, with the full net value of a purchase that recovers any VAT in the amount column (FTA VAT Returns User Guide, boxes 9 and 10). Blocked or exempt-use VAT is left out, and so is VAT of a supply paid in cash above AED 100,000 (Executive Regulation Art. 54(3), MD 256/2026). Residual VAT is recovered at the period's percentage. `margin_goods`: amount only (VATGPM1 6.3). Bills unpaid six months after their due date, or written off by the supplier, give their VAT back in 9's adjustment column and recover it when paid, residual VAT as its period recovered it (Art. 54(2), Decree-Law Art. 64(2); [TAX-FILING.md](../TAX-FILING.md#unpaid-bills-and-cash-payments)). (`SR`) | `vat_figures`; `recovery.rs` `boxes`, `residual_bills`; `StoredExpense::input_vat_changes_with` | `fta_faf.rs` (9); `vat_recovery.rs` (`partly_recovered_purchases_report_their_full_net_value`, `unpaid_bills_give_back_their_input_tax`, `an_unpaid_bills_residual_input_tax_is_taken_back_as_recovered`, `cash_payments_above_the_limit`) | Yes (VAT paid in GCC states: N/A) |
| Supplies subject to the reverse charge (inputs): "Net inputs, input tax including credit notes thereof ... including imports of goods and services" (`RC`) | 10 | Recoverable share of 3 and 6, with residual at the period's percentage, at the full net value in the amount column (the FTA VAT Returns User Guide's example: 1,000,000 and 25,000 when half is recoverable); unpaid reverse-charge and import bills in 9's adjustment column, as box 10 has none (`RC`) | `vat_figures` | `fta_faf.rs` (10); `vat_recovery.rs` | Yes |
| Amendments or corrections to input figures, not above AED 10,000 (`IA`) | Amount and VAT columns of 9 and 10 | Corrections of earlier returns (`corrections`), FAF `IA`, routed as for `OA` | `correction_checks` | `fta_gaps.rs` `corrections_of_earlier_returns_and_the_faf_seal` | Yes |

Not reported, on purpose: `O` lines (`OS`); `zero`, `exempt` and `out_of_scope` purchases, and imports under a
customs suspension (`OS`, until released: TAX-FILING.md "Imported goods"); documents billed as a disclosed agent,
between members of a VAT group, or brought over at a cut-over (`in_returns`; when the cut-over falls within a period, its
return takes the previous app's figures by box, `previous_app`, which the FAF summary names and the file has no rows for);
purchases waiting for approval (warning `expense_pending_approval`). The tax point of a sale is the date of supply, else the issue
date (`tax_date`); a sale billed after the return of its date of supply was filed counts on its issue date, and a debit note on
the day of the event it charges for, when recorded. Input tax counts from the latest of the purchase's date, its date of supply,
the day its tax invoice was received and a later VAT date entered for it (`tax_point`); reverse-charge output VAT is due on the
date of supply, else that same day (`liability_day`), and a credit note for it counts on the day it was received.

### Detailed points

| # | Answer | What | Evidence |
| - | -------- | ---- | -------- |
| D1 | Yes | **Sale of a fixed asset is an invoice line.** A line naming the asset (`asset_id`, S/Z/E; `O` only outside the VAT registration or within a VAT group, in no box) puts the sale and its VAT in box 1 (4, 5) and the FAF; on issue the register disposes of the asset at the tax date with the line's net as proceeds, the invoice credits 4100 (not sales) and the disposal clears it (only the gain or loss remains); a credit note for the whole sale returns the asset when the supply was cancelled or the goods came back (not for a price reduction). The register refuses a disposal with proceeds (`invoice_required`) except a transfer with the business (Decree-Law Art. 7(2)); disposals recorded with proceeds before this change are kept. `ledger.rs` `sell_assets`; test `vat_recovery.rs` `selling_a_fixed_asset_on_an_invoice`. register edits and reversals, un-capitalising, deleting or reversing the purchase serialise with the invoice that sells the asset (test `scenarios/concurrency.rs` `invoice_sale_serializes_with_register_and_purchase_changes`); an asset a credit note took back can be written off later. The scenario `asset_sale_across_vat_periods` checks the gain, disposal, VAT 201, ledger and FAF when issue follows supply in the next quarter (VAT Law Art. 25). |
| D2 | Yes | Each invoice records the emirate of the establishment making the supply (Executive Regulation Art. 72(2)). It is set on issue from its stock location's emirate, else the company's, can be chosen in the editor when establishments span several emirates, and is copied to credit and debit notes. Boxes 1a–1g and the VAT summary split by it, except that the online sales of a qualifying e-commerce registrant go to the emirate of delivery (Art. 72(4)-(6); `filings.rs` `reporting_emirate`); invoices issued before 13 December 2026 count in the company's emirate. The FAF has no column for it. `invoices.rs` (issue), `filings.rs` `emirate_box`; test `fta_gaps.rs` `standard_rated_supplies_go_in_the_emirate_of_the_establishment`. |
| D3 | Yes | **Domestic reverse-charge supplies made (`AE`) are in no box**, as the FTA says the supplier "shall not report such Tax in his Tax Return" (Cabinet Decisions 127/2024 and 153/2025 Art. 2(1)(a); VATP034; VATP047, which sends a supply without the buyer's declarations to box 1). The return shows their net as information (`domestic_reverse_charge_sales`) and the FAF lists them as `RC` with no VAT. Issuing one needs the buyer's written declarations received before the date of supply (metal scrap: for each supply) and its TRN verified by then, or the company chose to be warned (`domestic_reverse_charge_conditions`). `filings.rs` `vat_figures`; `faf.rs` `supply_code`; `invoices.rs` `rc_unmet`; test `output_vat.rs` `domestic_reverse_charge_needs_declarations`. |
| D4 | Yes | Bank-line income carries a VAT treatment (out of scope by default, box 5 exempt or 4 zero-rated) and is in the FAF and the supplies-based recovery ratio; manual journals on the VAT accounts 1300/2100 are refused, but for the one opening journal that brings a balance over. Income a manual journal (a member's, the assistant's or MCP's) credits to an income account in the period is flagged (`income_outside_documents`: opening balances, accruals and reclassifications credit income legitimately, so it is not refused), and the return reconciles the VAT accounts with boxes 12 and 13 (`vat_accounts`). Test `fta_gaps.rs` `the_return_reconciles_with_the_vat_accounts`. After the e-invoicing go-live, zero-rated bank-line income needs an e-invoice or a recorded reason (`422 vat: needs_einvoice`, check `bank_income_zero_rated`; test `bank.rs` `bank_zero_rated_income_after_golive_needs_an_einvoice`). |
| D5 | Yes | Excise per unit rounds half away from zero, like VAT; movements up to each company's last approved excise return keep the earlier rounding so filed months do not move (migration 0097). |
| D6 | Yes | Decree-Law Art. 63 and FTA VATG001 §12.4: a credit note reduces output tax in the period of the adjustment (its issue), and input tax in the period received. Credit notes keep no date of supply; filed periods keep their snapshots, and older credit notes keep the period they were reported in. A received e-credit note dated in a filed period is recorded on its receipt date. Test `fta_gaps.rs` `credit_notes_count_in_the_period_they_are_issued`. |


## 2. Excise Tax return (Appendix 8, second part)

| RD Appendix 8 (2017) | EmaraTax EX200 | Fiscenvo | Code | Answer |
| -------------------- | -------------- | -------- | ---- | ------ |
| Main, taxable person details (agent, TAAN, agency, TAN, TRN, names, address) | Prefilled by EmaraTax | Return JSON: legal name and excise TRN | `filings.rs` `export_json` | N/A |
| Importation of excise goods from outside the UAE (value, tax) | 1 | Receipts with event `import` at a duty-paid location | `excise.rs` `figures` | Yes |
| Production of excise goods within the UAE | 2 | Receipts with event `production` | `excise.rs` `figures` | Yes |
| Release of excise goods from a designated zone | 3 (without customs clearance), 4 (with) | Transfers out of a zone, UAE sales from a zone, consumption or loss in a zone | `excise.rs` `release_box`, `figures` | Yes |
| Stockpiling, split into tobacco, carbonated drinks and energy drinks | 5 | EX203D items by category, prior duty and exclusions feed the return | `excise.rs` `schedule` | Yes |
| A: total value of excise goods / due tax | 6 | 1 to 5 | `excise.rs` `figures` | Yes |
| B (±): tax declared in error and identified in the same month | None | Correct the movement before the return is approved: the return is derived | – | N/A |
| C (−): deductible tax for tax paid in error, below AED 10,000 | 7 | Entered in box 7 | `filings.rs` `update`, `excise.rs` `check_adjustments` | Yes |
| D (−): other deductible tax | 7 | Derived: exports of duty-paid goods (with proof), goods used to make other excise goods, goods entering a zone. The duty paid on the receipt or batch, plus the share of an approved EX203D's tax on the same goods, limits the claim (ER Art. 16). Supplier-paid goods need a declaration. A rate fall and the 2026 sugar transition are entered. | `excise.rs` `allocate`, `deductions_consume_original_duty_across_sugar_change` | Yes |
| E (+): under-declared tax of the previous period, above AED 10,000 | None (voluntary disclosure on EmaraTax) | Prepared as a voluntary disclosure from the filed return (`disclosures.rs` `corrected`); up to AED 10,000 a correction of an earlier month in boxes 1-5 and 7 (the return's corrections; `excise_correction_needs_voluntary_disclosure` above it) | `disclosures.rs`, `excise.rs` `figures` | Yes (filed on EmaraTax) |
| F: total payable (excess refundable) | 8; excess carried forward | 8; `carried_forward` | `excise.rs` `figures` | Yes |
| Declaration | Entered on EmaraTax | – | – | N/A |

Tests: `backend/tests/excise.rs` `excise_from_import_to_filed_return`, `approval_refuses_a_negative_box_7`.
Details: [EXCISE.md](../EXCISE.md#return).

## 3. Key data elements: VAT (Appendix 1)

The RD's FAF format (Appendix 5) has no master-file tables and no product, supplier-location or customer-id
columns. Fiscenvo writes them in a companion file beside the FAF, which stays byte for byte in the Appendix 5
layout: the supplier, customer and product files of the period with their internal ids, and the cross-reference of
every listing row to its document, party, product and general ledger transactions ([FAF.md](../FAF.md#master-files-and-cross-reference),
`faf.rs` `master_files`; test `fta_audit_file`). Where an element is captured but in neither file, the answer is
Partly.
[FAF.md](../FAF.md) and test case 6 ([test-cases.md](test-cases.md)) map the guidelines' 21 elements.

| Element | Answer | Where |
| ------- | ------ | ----- |
| Taxable person name (English, Arabic), TRN, tax agency name, TAN, tax agent name, TAAN | Yes | FAF company information (`faf.rs` `company_table`) |
| Supplier: name, TRN | Yes | Purchase listing `SupplierName`, `SupplierTIN/TRN` |
| Supplier: GL/ID (internal identifier) | Yes | Supplier profile id (without a profile, an id made from the TRN, else the name, the same in every export): companion file `SupplierID` (the FAF has the name only) |
| Supplier: location (country or emirate) | Yes | The supplier profile's address with its emirate in the UAE (`422 address.emirate: required`); companion file `Country`, `Emirate`, `Address` |
| Supplier: location of the offices dealing with the company | Yes | The profile's offices; each purchase keeps the address it was dealt with (`suppliers.rs` `place`; test `supplier_addresses_offices_and_history`); companion file `OfficesTransacting` |
| Supplier: reverse charges | Yes | Treatment `reverse_charge` / imports; `TaxCode` `RC` |
| Customer: name, TRN | Yes | Supply listing `CustomerName`, `CustomerTIN/TRN` |
| Customer: GL/ID | Yes | Customer id: companion file `CustomerID` (the FAF has the name only) |
| Customer: location (country or emirate) | Yes | Customer address (emirate required in the UAE); companion file `Country`, `Emirate`, `Address`; in the FAF, `Country` on exports only |
| Customer: indicator for zero rating / out of scope | Yes | `TaxCode` `ZR`/`OS` on each line; companion file `ZeroRatedOrOutOfScope` for each customer, from its lines in the period |
| Purchase documents: invoice no., permit no., date, line no. | Yes | Purchase listing; `PermitNo` from `permit_no` |
| Purchase documents: GL/ID, transaction ID | Yes | GL `AccountID`, `TransactionID` and `SourceDocumentID`; the companion file's cross-reference gives each purchase listing row its document id, supplier id and `GLTransactionIDs` |
| Purchase and sales documents: debit and credit amounts, in actual currency and AED; VAT in actual currency and AED | Yes | Signed AED values and `FCYCode` with FCY amounts in the listings; GL `Debit`/`Credit` (in AED only) |
| Sales documents: customer ID, invoice no., date, transaction ID, line no. | Yes | Supply listing; the cross-reference adds the customer id, the document id and the `GLTransactionIDs` |
| Payments: payment date | Yes | GL `Cash Receipt` / `Cash Disbursement` rows on the payment date |
| GL: source type (AR, AR cancel, AP, AP cancel, cash book, journals) | Yes | `SourceType` (FAF.md "General ledger"); receivables written off as bad debts are `AR Cancel` (`faf.rs` `source_type`) |
| GL: customer and supplier GL/ID, source document ID | Yes | `Name` and `SourceDocumentID` in the GL; the cross-reference maps each document's `TransactionID`s to its party id |
| GL: debit and credit in actual currency and AED; VAT amounts | Yes | The FAF GL section is AED (its columns are fixed); the in-app general ledger (`GET /ledger/reports/general-ledger`, its CSV export) shows each receivable, payable and payment line's amount in the document's currency beside the AED (`fcy`). VAT as postings to 1300/2100 |
| Product file: product/service reference, description, VAT code | Yes | Items' id, SKU, description and tax category: companion file `ProdMasterStart`; the cross-reference gives each supply line its `ProductID` |
| VAT rounding statement | Yes | [checklist.md → VAT rounding](checklist.md#requirements-document-section-3-summary); `calc.rs` `round2` |

## 4. Key data elements: Excise (Appendix 2)

| Element | Answer | Where |
| ------- | ------ | ----- |
| Company information (as Appendix 1) | Yes | Excise FAF company information, with the excise TRN |
| Supplier file (name, GL/ID, location, offices, TIN/TRN, reverse charges) | Partly | Captured as in Appendix 1 (the profile's address, emirate and offices); the companion file is written for the VAT FAF only; reverse charge does not apply to excise |
| Customer file (name, GL/ID, location, TIN/TRN) | Partly | Name and TRN; `Country` on exports |
| Purchases: invoice no., permit no., date, line, amounts, excise in actual currency and AED | Yes | Excise purchase listing by linked bill line and unbilled remainder. A receipt linked to a foreign-currency purchase shows its currency, value and excise at the purchase's rate; others `XXX`/`0.00` (FAF.md excise open point 2) |
| Sales: invoice no., date, line, amounts, excise in actual currency and AED | Yes | Supply listing; `SupplyFCY` and `ExciseTaxFCY` at the document's rate |
| Payments, general ledger | Yes | As for VAT; excise postings have `SourceType` `Excise` |
| Product file: reference, description, excise tax code | Yes | `ProductCode`, `ProductDescription`, `TaxCode` (`T`, `D`, `S`, `P`) |
| Stock file: designated zone identifier | Yes | `WarehouseID` |
| Stock file: opening stock "when Excise law implemented" | Yes | `Opening stock at registration` on the excise registration date (and 1 January 2026 for drinks), besides each period's `Opening balance` (excise open point 3) |
| Stock file: product code, excise rate applied | Yes | `ProductCode`, `ExciseRate` |
| Stock movement: transaction type, details, date, tax payment date, duty status, adjustments, physical location | Yes | Stock file (FAF.md "Excise Tax FAF") |
| Stock movement: transfer licence reference | Yes | `TransferID` is the FTA reference recorded on the transfer (`fta_reference`), our `TR-…` number when none (then the FAF check warns: `zone_transfer_reference_missing`) |
| Excise rounding statement | Yes | Half away from zero, four decimals per unit, then to the fils ([EXCISE.md](../EXCISE.md) "Rates"); movements of excise returns approved before migration 0097 keep their earlier rounding |

Tests: `backend/tests/excise.rs`, `backend/tests/faf.rs`.

## 5. Tax codes (Appendices 3 and 4)

See checklist 2.5 and 2.6. Fiscenvo uses `SR`, `ZR`, `EX` and `RC` and the excise codes `T` and `D`, and adds
`OS`, `S` and `P`. It uses `OA` and `IA` for corrections of earlier returns, and not `IG` (N/A) (other corrections go through documents and adjustment
columns, section 1.2).

## 6. Sections 3 to 5, sentence by sentence

"Checklist" names the answer in [checklist.md](checklist.md) that covers the sentence ("table" is its
[RD section 3 summary](checklist.md#requirements-document-section-3-summary)). "None" means no checklist
answer covers it.

| RD | Requirement (short quote) | Answer | Where | Checklist |
| -- | ------------------------- | ------ | ----- | --------- |
| 3.1 | "automatic production of an non-editable VAT return files based on the format" in the Appendix | Partly | Sealed `.xlsx`, `.xml`, JSON and CSV in EmaraTax order, not encrypted ([TAX-FILING.md](../TAX-FILING.md#return-files), `return_file.rs`; `fta_gaps.rs` `vat_return_files_are_sealed`) | table, Gap 1 |
| 3.1 | "automatic production of a FAF by a user with no assistance" | Yes | [FAF.md](../FAF.md); `faf.rs`; `fta_faf.rs` | table, 2.3 |
| 3.1 | "issuance of tax invoices, credit/debit notes and self-billed invoices that comply with the VAT Legislation" | Yes | [E-INVOICING.md](../E-INVOICING.md); `invoices.rs`, `pint_ae.rs`; test cases 12, 13 | table |
| 3.1 | "reporting facility for the efficient generation of information necessary to prepare tax and returns" | Yes | VAT 201, EX200, CT pack, VAT summary report ([TAX-FILING.md](../TAX-FILING.md)) | table |
| 3.1 | "comprehensive user-guide documentation" | Yes | [manual/en.md](../manual/en.md), [manual/ar.md](../manual/ar.md) | 2.9 |
| 3.1 | "adequate internal controls and tax protection controls" | Yes | Section 3.2.2 rows below | 2.11–2.27, table (1)–(5) |
| 3.1 | "adequate audit trails" | Yes | Record history, the audit trail (paged, filtered, exported sealed) and the amendments of a period (`team.rs`, `revisions.rs`) | 2.24, table (7) |
| 3.1 | "archival and restoration of archived data mechanisms" | Yes | [BACKUP.md](../BACKUP.md); `full_backup.rs` | 2.25, 2.26, table (9) |
| 3.1 | "captures key data elements necessary for the generation of a VAT return file" | Yes | Section 1.2; test case 1 | None (test case 1) |
| 3.1 | "helps the taxpayer in filing VAT returns automatically" | Partly | Prefill, checks, review, sealed files, EmaraTax's offline template filled from the approved return, integrator bridge; no EmaraTax API | table, Gap 2 |
| 3.1 | "captures key data elements necessary for the generation of a FAF" | Partly | Sections 3 and 4 | 2.3, 2.8 |
| 3.1 | "documentation to assist auditors and users in their understanding of the system, the processing, and its environment" | Yes | Manual (section for auditors), [LEDGER.md](../LEDGER.md), [SECURITY-MODEL.md](../SECURITY-MODEL.md), [OPERATIONS.md](../OPERATIONS.md) | 2.9 |
| 3.1 | "facilities to allow audit automation ... self-test their tax data" | Yes | VAT checks, FAF check (`faf.rs` `verify`) | table |
| 3.1 | Tax invoice "must fulfil the prescribed particulars" | Yes | `invoices.rs` validation; test case 12 | table |
| 3.1 | Credit/debit note on a change of "quantity, tax rate, or cancellation" | Yes | Reason codes of Art. 61(1); test case 13 | table |
| 3.1 | Self-billed invoices by an approved recipient "for a period of approval effective until a given date" | Yes | The agreement's date, its optional last day and whether it covers credit notes are recorded on the supplier; self-billed documents outside it are refused, an agreement ending within 30 days is on the dashboard (current law asks only for a written agreement, Executive Regulation Art. 59(9), so an open-ended one keeps working). Self-billed documents a customer raises for the company are booked as its sales under the customer's agreement ([E-INVOICING.md](../E-INVOICING.md#self-billing)). `pintae_scenarios.rs` `self_billing_agreements_end_and_may_leave_credit_notes_out`, `self_billed_documents_from_customers_are_booked_as_sales` | table, Gap 3 |
| 3.1.1 | "obtain the necessary information required for the preparation and filing of tax returns ... automatic filing" | Yes; No | As above | table, Gap 2 |
| 3.1.2 | Key data elements of Appendices 1 and 2 | Partly | Sections 3 and 4 | 2.3 |
| 3.1.3 | "flexibility to select the time-period that the FAF is required to span over" | Yes | Any `from`–`to`, up to five years per file, with adjacent files covering longer book closures ([FAF.md → API](../FAF.md#api)) | None |
| 3.1.3 | "pure collection of data in the comma separated values (csv) file format"; "should not be an image file" | Yes | [FAF.md → Format](../FAF.md#format) | 2.3 |
| 3.1.3 | "broken down by ... invoices, credit notes etc." | Yes | Listings per document line; GL source types | 2.3 |
| 3.1.3 | "The taxpayer should not be able to modify any value in the FAF." | Yes | Values come only from the books; the VAT and Excise FAF are sealed by a detached `.seal` file, and **Tax → Check a return file** detects any change ([FAF.md](../FAF.md) "Seal") |
| 3.1.3 | "create the FAF at different stages, e.g. when a transaction is recorded, or when data is archived" | Yes | On demand for any period at any time, and written automatically when a VAT or Excise return is filed and when the books are closed: the FAF, its `.seal`, the sealed return files (JSON; for VAT also CSV and XLSX) and the audit trail from the period's first day to the day of archiving, complete, in individually sealed CSV parts, kept in the managed Files → Tax archive folders, with at least seven years of retention from the end of the latest version’s UAE calendar year ([TAX-FILING.md → Tax archive](../TAX-FILING.md#tax-archive)); the archive is in the full backup | None |
| 3.1.3 | "generated from data residing in either a single source or multiple sources" | Yes | One database fed by every module, imports, connectors and migration ([MIGRATION.md](../MIGRATION.md)); a VAT group's FAF combines the books of every member company ([FAF.md](../FAF.md#vat-group-export)); another system's data must be imported first | None |
| 3.1.3 | FAF does not remove the duty to keep records | N/A | The taxpayer's duty; source files are kept (manual §12) | – |
| 3.2.1 | "user manual (printed and/or web-based) and thorough system-based help files" | Yes | Manual on the web and as PDF, in English and Arabic, opened from the app (account menu → **User manual**, Arabic in the Arabic interface); field hints, inline explanations and error messages throughout the app. |
| 3.2.2 | Controls to "prevent, detect, reverse and correct errors" | Yes | Validation, period lock, adjusting entries | 2.15–2.23 |
| 3.2.2 | "there should not be any unrecorded assets, liabilities, entries or events, or undisclosed items" | Yes | Every posting comes from a stored document or journal, and the FAF ledger reconciles with the trial balance. The VAT return reads documents: income a manual journal books is flagged (`income_outside_documents`), and the VAT accounts reconcile with boxes 12 and 13 (`vat_accounts`, D4). | 2.21 |
| 3.2.2 | System access, password controls | Yes | | 2.11–2.14 |
| 3.2.2 | Data capture: invalid, incomplete, duplicate data; "sequence checks" | Yes | Gapless numbering, duplicate purchase check | 2.15–2.17 |
| 3.2.2 | Data processing: "prevent concurrent file update" | Yes | | 2.20 |
| 3.2.2 | Output controls: correct format, users "alerted to take necessary follow-up actions" | Yes | FAF check, VAT checks | 2.21 |
| 3.2.2 | Data security: no editing or deleting of entries; changes by adjusting entries with person, date, previous and current entry | Yes | | 2.22–2.24 |
| 3.2.2 | Backup controls for AP, AR, GL and fixed assets, with verification | Yes | | 2.25, 2.26 |
| 3.2.2 | Processing logic: changes restricted | Yes, with a remark | Signed releases | 2.27, Gap 12 |
| 3.2.3 | "reconcile the information in the tax and returns with the accounting records" | Yes | The return: its VAT accounts (2100, 1300) against boxes 12 and 13, the difference split into figures entered in the return, timing, the previous app's figures in a period that holds a cut-over, and any unexplained rest, with VAT brought over by an opening journal shown apart (`filings.rs` `vat_accounts`). FAF summary: supplies and purchases against the return, the reverse charge listed against boxes 3 and 6, the VAT accounts, GL against the trial balance. Bank: reconciliation statements tie each AED bank account's ledger balance to the bank statement, signed off and locked ([BANK.md](../BANK.md#reconciliation-statements)) | 2.21 |
| 3.2.3 | "must not allow anyone to amend the records without creating the necessary audit trails" | Yes | | 2.24 |
| 3.2.4 | FAF "not only for the current year, but also for past years" | Yes | Any past period; nothing booked is purged | 2.26 |
| 3.2.4 | "restore the archived data and verify that the restoration process is complete" | Yes | Restore report; manual §11.4 | 2.25 |
| 3.2.4 | Minimum requirements 1–14 | Yes | | table (1)–(14) |
| 4 | Businesses "should be able to generate the FAF" | Yes | As 3.1 | 2.3 |
| 5 | "generate a VAT return file as per the FTA format" to fill in the return on the portal | Partly | EmaraTax VAT 201 order (section 1.1). EmaraTax takes no vendor file of its own format; it takes its offline template, which Fiscenvo fills from the approved return, except one that splits box 1 into e-commerce and other supplies (`409 template_ecommerce`), which is entered on EmaraTax by hand (uploaded into EmaraTax on 15 December 2026, every box read as filled: [test-cases.md](test-cases.md#case-3-vat-return-file-in-the-fta-format)) | table, Gap 1, Gap 2 |
| 5 | "generate the VAT return file in both excel (.xlsx) and .xml formats" | Yes | `return_file.rs` `xlsx_file`, `xml`; unit tests `every_format_round_trips_and_shows_a_change`, `xml_is_well_formed_with_the_boxes` | table |
| 5 | Credentials: vendor's TRN; vendor's company name; TAS name; TAS version; taxpayer's TRN | Partly | `FTA_VENDOR_REGISTRATION` (empty until certification) and `FTA_VENDOR_NAME` written once set (`filings.rs` `export_json`); TAS name, version and the taxpayer's TRN always written; every file also signed with the installation's Ed25519 key, checked offline with its public key (`return_file.rs` `verify_offline`, test `files_verify_offline_with_the_public_key`) | Gap 1 |
| 5 | Option 1, step 1: "generate the encrypted VAT return file" | No | No FTA scheme is published | Gap 1 |
| 5 | Option 1, steps 3–10; option 2, steps 4–9 | N/A | The FTA's systems | – |
| 5 | Option 2: "TAS will call the ITAS API to upload this file" | No | No public API; "not an immediate need" (p. 13) | Gap 2 |
| 5 | "generate the non-editable tax return files in the required format" | Partly | Every VAT, Excise and Corporate Tax return file sealed (`return_file.rs`), not encrypted | table, Gap 1 |
