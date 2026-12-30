# Self-review checklist (Appendix 2): Fiscenvo's answers

Each item quotes the FTA *Certification Guidelines for Tax Accounting Software Providers* (September
2017), Appendix 2 "Self-Review Checklist" (the same form is in the *Certification Application Forms*,
pp. 8–14). "RD" is the FTA *Requirements Document for Tax Accounting Software* (October 2017), which
the checklist assesses against. Answers describe version `1.1.1-beta`, as the official signed release
or the vendor's hosted service ([RELEASES.md](../RELEASES.md)).

"Evidence" names a file written by the evidence generator (`backend/tests/fta_evidence.rs`, see
[README.md](README.md)); "Screen" names a screenshot of `scripts/fta-screens.mjs`
([test-cases.md → Screens](test-cases.md#screens)). The manual is [manual/en.md](../manual/en.md)
(Arabic: [manual/ar.md](../manual/ar.md)).

Answers that are not a plain "Yes" are explained, and every shortfall is listed under [Gaps](#gaps).

## Section 1: Applicant details (guidelines p. 12)

| No. | Item | Answer | Where to see it |
| --- | ---- | ------ | --------------- |
| 1.1 | Name(s) of tax accounting software | Fiscenvo | Settings → Preferences → About; manual [§1](../manual/en.md#1-about-this-manual-and-the-accredited-product) |
| 1.2 | Version number(s) of tax accounting software | `1.1.1-beta` (the release tag `v1.1.1-beta`) | Settings → Preferences → About, `GET /api/health` → `build`, the FAF `ProductVersion`; Screen 19; Evidence `build.json`; [RELEASES.md → Build identity](../RELEASES.md#build-identity) |
| 1.3 | Location of data centre(s) | The vendor's hosted service, in a UAE region (provider and emirate filled in by the vendor); backups in a second UAE location | [HOSTING.md](../HOSTING.md) "Where to host" and "Answers for the FTA application form" |

## Section 2: Compliance with principles (guidelines pp. 13–16)

### General

**2.1 "Does your tax accounting software comply with all the principles listed in the FTA guide on
requirements titled Requirements Document for Tax Accounting Software?"**

- **Answer: No, not all.** It meets the FAF principles (RD 3.1.2, 3.1.3), the reporting facility for VAT
  returns (RD 3.1.1, first part), tax invoices and credit/debit notes (RD 3.1), the user manual (RD 3.2.1),
  the internal controls of RD 3.2.2 (with the partial answers below), audit trails (RD 3.2.3) and
  archival (RD 3.2.4, partly). It exports the VAT return as `.xlsx`, `.xml`, JSON and CSV, each sealed and
  naming the vendor once its name and registration are set, but not as the encrypted file the RD describes
  (RD 3.1 and section 5, no scheme published), and does not file returns on the FTA portal automatically
  (RD 3.1.1, section 5). Self-billed invoices and credit notes
  (RD 3.1) are issued ([Gap 3](#gaps), closed). See
  [Gaps](#gaps) 1–2 and the RD summary table [below](#requirements-document-section-3-summary).
- **Where:** [test-cases.md](test-cases.md) cases 2–5; [TAX-FILING.md](../TAX-FILING.md) "Can it file on
  EmaraTax automatically?"; [E-INVOICING.md](../E-INVOICING.md) (self-billing, margin scheme and disclosed agents).

### Test Data

**2.2 "Did you use the test data provided by FTA when testing your software?"**

- **Answer: No, not yet.** The FTA's test data and its desired FAF output are not published: Appendix 6
  of the guidelines lists the test cases only, and the sample FAF the RD says is "attached below"
  (Appendix 1, p. 16) is not in the published PDF. Fiscenvo books the closest equivalent (every UAE data
  element of test case 1) and compares the generated FAF with an expected file worked out by hand, field
  by field. The vendor asked the FTA for its test data on 15 December 2026; it will be booked the same way
  when it is received.
- **Where:** `backend/tests/fta_faf.rs`, `backend/tests/fixtures/fta/faf-expected.csv`;
  [FAF.md → FTA test data](../FAF.md#fta-test-data); the evidence generator.

### FAF – Supply / Purchase / General Ledger listing

**2.3 "Is the software able to generate a FAF that has the same format as the FAF in Appendix 5 for VAT
and/or Appendix 6 for Excise Tax in the guide on requirements titled Requirements Document for Tax
Accounting Software?"**

- **Answer: Yes, both.** The VAT FAF has the four tables of RD Appendix 5 (company information, purchase
  listing, supply listing, general ledger) with their field order, data types, default values and
  version `FAFv1.0.0`. Excise-registered companies also get the Excise FAF of RD Appendix 6 (five
  tables, with the stock file). Format choices where the RD is silent (no column header rows, the `OS`
  code) are stated in [FAF.md → Open points](../FAF.md#open-points).
- **Where:** Tax → FTA Audit File (FAF) (Screens 14, 15); manual [§8](../manual/en.md#8-the-fta-audit-file-faf);
  [FAF.md](../FAF.md); tests `backend/tests/faf.rs`, `fta_faf.rs`, `excise.rs`; Evidence `faf/*.csv`.

**2.4 "Is the content of the generated FAF identical to the desired FAF output provided by FTA in
Appendix 6 in this document?"**

- **Answer: Cannot be confirmed yet.** Appendix 6 of the guidelines contains the test cases, not a
  desired output, and the FTA's expected file is not published (see 2.2). For the equivalent data, the
  generated file is identical, field by field, to the expected file worked out from the RD.
- **Where:** `backend/tests/fta_faf.rs` (`faf_matches_the_fta_test_cases`).

### Tax Codes

**2.5 "Did you adopt the tax codes listed in Appendix 1 and/or Appendix 2 of the guide on requirements
titled Requirements Document for Tax Accounting Software?"**

- **Answer: Partly.** The RD gives tax codes "by example" in its Appendices 3 and 4 (the guidelines'
  "Appendix 1 and/or 2" follow an older numbering). Fiscenvo uses `SR`, `ZR`, `EX` and `RC` as given,
  and the excise codes `T` and `D`, and `OA` and `IA` for corrections of earlier returns reported in a later
  return. It does not use `IG` (intra-GCC: no GCC state is an implementing state for UAE VAT yet, so those
  supplies are exports, `ZR`). It adds `OS` (out of scope) and the excise codes `S` (duty suspended) and `P`
  (duty paid earlier).

**2.6 "If no, have you attached a full list of all the tax codes used, including a description of each
tax code?"**

- **Answer: Yes.**

  | Code | Tax | Meaning in Fiscenvo |
  | ---- | --- | ------------------- |
  | `SR` | VAT | Standard rated (5%), supplies and purchases |
  | `ZR` | VAT | Zero rated: exports of goods and services (GCC states included), other zero-rated supplies and purchases |
  | `EX` | VAT | Exempt supplies and purchases |
  | `RC` | VAT | Reverse charge: imported services, domestic reverse charge (gold and other precious metals and stones, electronic devices, hydrocarbons, metal scrap), and imported goods whose VAT is declared in the return (VAT paid at customs is `SR`) |
  | `OS` | VAT | Out of scope supplies and purchases (also purchases from suppliers not registered for VAT, and goods under a customs suspension or in a designated zone, not imported for VAT yet) |
  | `OA` | VAT | Correction of an earlier return's output figures, reported in a later return (boxes 1a–1g, 3, 4, 5; box 6 is prefilled by customs, adjusted in box 7) or by a voluntary disclosure (box 6 too) |
  | `IA` | VAT | Correction of an earlier return's input tax (boxes 9, 10), reported in a later return or by a voluntary disclosure |
  | `T` | Excise | Excise due: an import, a release from a designated zone; also a correction of these in an earlier return |
  | `D` | Excise | Deductible: an export of duty-paid goods; also a correction of deductions in an earlier return |
  | `S` | Excise | Duty suspended: imported into, or exported from, a designated zone |
  | `P` | Excise | Duty paid earlier: bought from a registered supplier or sold from a duty-paid location |

- **Where:** [FAF.md → Tax codes](../FAF.md#tax-codes) and [Excise tax codes](../FAF.md#tax-codes-1); the list is
  `faf.rs` `TAX_CODES` and `EXCISE_CODES`, and test `checklist_codes_are_the_codes_the_faf_writes` keeps it and
  this table equal.

### Foreign Currency Transactions

**2.7 "Is the software able to capture foreign currency transactions?"**

- **Answer: Yes.** Invoices, credit and debit notes and expenses in any ISO currency with the exchange
  rate to AED (up to six decimals); VAT is computed in AED as the law requires.
- **Where:** manual [§4.3](../manual/en.md#43-tax-invoices) and [§5.2](../manual/en.md#52-expenses);
  Evidence `invoices/INV-00003.pdf` (USD), the Cloud Co expense in the FAF purchase listing.

**2.8 "If yes, please confirm that for each transaction, the equivalent Dirham amount for the
transaction value and the Tax amount are captured in the FAF."**

- **Answer: Yes.** Every purchase and supply row has the AED value and VAT (`PurchaseValueAED`,
  `VATValueAED`, `SupplyValueAED`) and, for a document in foreign currency, the currency code and both
  amounts in that currency (`FCYCode`, `PurchaseFCY`/`SupplyFCY`, `VATFCY`). Corrections of earlier returns
  and the VAT due again on a recovered bad debt are rows in AED only. The general ledger is in AED.
- **Where:** Evidence `faf/100123456700003_FAF_2026-10-01_2026-12-31.csv` (rows of `CC-2026-10` and
  `INV-00003`); `backend/tests/fta_faf.rs`.

### User manual (RD 3.2.1)

**2.9 "Do you provide with your software a user manual to assist auditors and users to understand how
the software operates?"**

- **Answer: Yes.** One manual for users and auditors, in English and Arabic, web-based and as PDF:
  getting started, roles, sales and purchases, VAT return, Corporate Tax, the FAF, audit trail, period
  lock, backup and restore, data retention, security, and a section for auditors.
- **Where:** [manual/en.md](../manual/en.md), [manual/ar.md](../manual/ar.md); `node
  scripts/manual-pdf.mjs` renders the PDF (right to left for Arabic). Feature references in `docs/*.md`.

**2.10 "If yes, please provide a copy of the user manual."**

- **Answer: Yes**, as the PDF of `docs/manual/en.md` and `docs/manual/ar.md`, rendered by
  `scripts/manual-pdf.mjs` from the current text ([Gap 15](#gaps)).

### System Access

**2.11 "Does the software have the capability to create multiple user accounts?"**

- **Answer: Yes.** Each person has their own account and is invited to a company by an owner or admin;
  one account can belong to several companies.
- **Where:** Team (Screen 03); manual [§2.6](../manual/en.md#26-invite-your-team) and
  [§3](../manual/en.md#3-roles-and-access); Evidence `users-and-roles.json` (four users, four roles).

**2.12 "If yes, does the software have the capability to assign each user account access to different
functions and modules?"**

- **Answer: Yes.** Each membership has one of six roles: owner, admin, accountant, viewer, and the
  restricted cashier (point of sale only) and employee (own expense claims, time and HR record only). On top
  of the role, an owner or admin sets each member's access to each of 17 functional areas (sales, purchases,
  inventory, point of sale, CRM, projects, files, bank, accounting, tax, AML, people (HR), payroll, time and
  attendance, reports, settings, team): full, view only
  or no access. Access is only narrowed below the role, with one explicit grant: an owner or admin can
  give an accountant or a viewer the payroll totals in their books (never employees, pay or runs, which
  stay owner and admin only). Owners are never restricted and only an owner restricts an admin. An external or
  FTA auditor is invited as an **auditor**: an accountant who reads every area and the audit trail, its export and
  the integrity check, and changes nothing (every write refused, every read in the audit log), for a time: a
  membership may end on a date, after which it is gone and the company key rotates as on a revocation (test
  `auditors_read_only_until_their_end_date`). The server checks the role and the area on every request, including
  API tokens (which also have their own read, write and full scopes), AI connectors and the assistant's
  tools; exports and reports that span areas need every area they show. Each change is in the audit log.
- **Where:** Team → Access (the grid of areas and levels); manual [§3](../manual/en.md#3-roles-and-access)
  (the table of tasks by role, "Access per area"); [API.md → Roles](../API.md#roles);
  [SECURITY-MODEL.md → Access per area](../SECURITY-MODEL.md#access-per-area); Evidence `access-control.md`
  (requests refused by role); tests `backend/tests/access.rs` (the matrix, tokens, MCP, the assistant,
  exports), `api_flow.rs`, `amendments.rs`, `claims.rs`, and the route coverage test in
  `backend/src/access.rs`.

**2.13 "Is it mandatory for users to access their user accounts by using a password?"**

- **Answer: Yes**, and a second factor is mandatory too: a password plus an authenticator code, or a
  passkey with user verification. A session without a second factor reaches only the enrolment pages.
- **Where:** manual [§2.3](../manual/en.md#23-set-up-two-step-sign-in-mandatory); Screen 01;
  Evidence `access-control.md` (`mfa_setup_required`); test `backend/tests/mfa.rs`.

**2.14 "If yes, does the software have the following password control features:"**

| Feature (verbatim) | Answer | How |
| ------------------ | ------ | --- |
| "Password change upon initial logon" | **Yes** | Nobody sets a password for someone else: invitations carry no password and users choose their own when they register, so the first password is already the user's own. A reset link also lets the user choose. In addition, an owner or admin can require a change at the next sign-in (**Team → Require password change**, audited); until then only the change and sign-out work (test `password_change_at_next_sign_in`). |
| "Minimum password length" | Yes | 12 characters (at most 256), on registration, change, reset and recovery. |
| "Password complexity (e.g. alphanumeric)" | Yes, as a blocklist | Following NIST SP 800-63B rev. 4 §3.1.1.2, there are no character-class rules; instead the server refuses passwords of previous breach corpuses (the 100,000 passwords found most often in the Have I Been Pwned data, as published by the UK NCSC, checked offline: whole, and as the base word of a longer password, such as "Summer2024!!" or "Emirates@2024"), common words with digits or symbols around them (letters written as digits included), repeated or sequential characters, and passwords containing the email's name. The same rules apply to the password of a full backup (test `breached_passwords_are_refused`). |
| "Password history" | Yes | The current password and the four before it cannot be reused, on change, reset and recovery. Only Argon2id verifiers are kept. |
| "Any other features (please specify)" | Yes | Mandatory second factor (authenticator or passkey); Argon2id password hashing; sign-in rate limits per network and per account; sessions bound to a non-extractable device key; idle and absolute session expiry; email alerts on new devices, password changes and repeated failures; changing the password signs out other sessions. |

- **Where:** manual [§2.1](../manual/en.md#21-create-your-account) and [§13](../manual/en.md#13-security);
  [SECURITY-MODEL.md → Passwords](../SECURITY-MODEL.md#passwords); Settings → Security (Screen 02);
  Evidence `access-control.md`; test `backend/tests/amendments.rs` (`password_rules_and_history`).

### Data Capture

**2.15 "Does your software have the capability to detect and prevent invalid data from being input into
the system (e.g. input of a non-numeric value in a numeric field)?"**

- **Answer: Yes.** The server validates every field (numbers, dates, TRN check, currency and country
  codes, tax category and reason codes, lengths) and refuses the record with the field named; the web
  app shows the error next to the field. A received e-invoice whose totals do not add up, that names another
  buyer, or that is a PINT AE document of a type the UAE does not use is not booked without a person's reason,
  kept with the expense and named in the audit trail ([INBOUND.md](../INBOUND.md#parsing-and-checks)).
- **Where:** Evidence `input-validation.md` (non-numeric amount, impossible date, invalid TRN);
  `backend/src/validate.rs`; tests `backend/tests/api_flow.rs`, `fta_faf.rs`, `inbound.rs`
  (`received_from_the_provider_and_checked_before_booking`).

**2.16 "Does your software have the capability to detect and prevent incomplete data from being input
into the system (e.g. submission of a transaction without filling in all the mandatory fields)?"**

- **Answer: Yes.** Mandatory fields are checked on save (`required`); an invoice is checked again
  before it is issued (seller and buyer details, lines, tax category, e-invoice fields).
- **Where:** Screen 08 (a new invoice saved empty); Evidence `input-validation.md`; manual
  [§4.3](../manual/en.md#43-tax-invoices).

**2.17 "Does your software have the capability to detect and prevent duplicate data from being input into
the system (e.g. submission of a transaction with the same invoice number as an earlier transaction which
was processed)?"**

- **Answer: Yes.** Sales documents issued in Fiscenvo get their number from the system in a gapless
  sequence per series when issued; documents a customer self-bills and open invoices brought over from
  another app keep their own numbers (with the customer's TIN or TRN added, or a suffix where the number is
  taken). The database refuses a repeated number, and an issued document cannot be issued again. A purchase
  with the same supplier document as one already recorded (not in the trash and not reversed; waiting for
  approval or rejected ones count) is refused with `409 duplicate`, whether it is typed in, saved from a
  scanned receipt, entered by the AI assistant or converted from a received e-invoice. "The same" means
  the same document kind and number (case and surrounding spaces aside) from the same supplier, by TRN when both
  have one, otherwise by name. The date does not matter, so a number repeated a year later is caught too;
  a supplier that really restarts its numbering is recorded only after the user confirms it in a dialog
  (`allow_duplicate`). Billing a purchase order with a supplier invoice number runs the same check and dialog.
  Bank entry and restoring an expense from Trash use that check too. An approver must confirm each
  repeated receipt in an employee claim, including a match with another receipt in that claim.
  CSV imports apply the same rule and import a flagged row only once the user ticks it
  (`allow_duplicates`); a restore keeps every purchase of the backup; bank statement lines already imported
  in the same format are skipped (keep to one format for an account).
- **Where:** Evidence `input-validation.md` (the refusal, and the explicit confirmation); manual
  [§5.2](../manual/en.md#52-expenses); tests `backend/tests/fta_gaps.rs`
  (`duplicate_purchases_need_a_confirmation`, `imported_and_restored_duplicate_purchases`), `full_backup.rs`,
  `inbound.rs`, `bank.rs`.

### Data Processing

**2.18 "Does the software process transactions in real-time (as opposed to collating and processing the
transactions by batches)?"**

- **Answer: Yes.** Each document is validated and stored in one database transaction when saved or
  issued; the ledger, reports, VAT return and FAF are derived from the stored documents when they are
  opened, so they include every transaction recorded in Fiscenvo. A filed return keeps its approved figures.
  In the period a company moved from another app, the return also has that app's figures for the days before
  the move, entered per box; the FAF names them in its summary and has no rows for them.
- **Where:** [LEDGER.md](../LEDGER.md); manual [§9.3](../manual/en.md#93-how-corrections-keep-the-history).

**2.19 "If no, does the software have the capability to ensure the integrity of the batched transactions
and files (e.g. software has a checksum function)?"**

- **Answer: Not applicable** (real-time). File imports (CSV, backups) are checked in full and shown
  before anything is imported.

**2.20 "Is there any data concurrency control feature in the software (e.g. data locks to prevent
simultaneous data editing)?"**

- **Answer: Yes.** Writes to invoices and credit notes (edit, issue, payments, applied credit),
  quotes, VAT returns, expense claims and pay runs succeed only if the record is unchanged since it was
  read; a simultaneous change gets `409 …_changed` and nothing is lost. Expenses, customers, items and employees
  are edited the same way: the form sends back the version it opened (`updated_at`), and a save after
  someone else changed the record is refused (`409 expense_changed`, `customer_changed`, `item_changed`, `employee_changed`)
  with a message to reopen it and see their change. The invoice confirmation, quote editor and Peppol
  lookup all use the revision originally displayed. A changed draft must be checked again before issue
  or approval. API clients should also send `updated_at`. A versionless write can overwrite an earlier
  change, with both versions kept in the record's history. Tax returns, voluntary disclosures and Tax Groups
  carry a `revision` (the version stored and a digest of the figures shown, a return never saved included): every
  save, checklist item, approval, submission, filing, assessment and Tax Group change sends it back and is refused
  once the document, or for an approval, submission or filing the figures, changed since (`409 filing_changed`,
  `disclosure_changed`, `group_changed`); without it the write still goes only over the version the request read
  ([API.md](../API.md#revisions)).
- **Where (tax documents):** tests `fta_gaps.rs` (`stale_screens_are_refused`,
  `an_assessment_received_after_the_submission`), `corporate_tax.rs` (`an_approved_disclosure_is_submitted_as_approved`),
  `ct_groups.rs` (`a_tax_group_changes_only_from_the_version_shown`,
  `a_return_marked_filed_while_the_dates_change_is_refused`).
- **Where:** tests `backend/tests/fta_gaps.rs` (`stale_edits_are_refused`), `api_flow.rs`
  (`concurrent_writes_fx_credit_and_provider_errors`), `phase2.rs`
  (`stale_filing_writes_never_unlock_a_filed_period`), `portal.rs`, `purchasing.rs` (`document_approvals`)
  and `pintae_scenarios.rs` (`buyers_not_on_peppol_and_abroad`).

### Output Controls

**2.21 "Does the software have the capability to notify users when the FAF is not generated correctly?"**

- **Answer: Yes.** Every FAF is read back against RD Appendix 5 (markers, number of fields, data types and
  lengths, footer totals and counts) and reconciled with the VAT return and the trial balance; the Excise FAF
  likewise against Appendix 6, its stock file included, and with the excise returns. Problems
  are listed by file line and FTA field under a red message that tells the user not to send the file, and the
  audit entry of the download records `ok: false`. The FAF summary also reconciles the reverse charge listed
  with boxes 3 and 6 and the VAT accounts of the books (2100, 1300) with boxes 12 and 13, and warns when a
  box 7 figure has no row in the file, or when the return includes figures of the app used before the company
  moved to Fiscenvo (`previous_app_not_in_faf`): the file has no rows for them, and the summary names them and
  counts them between the listings and the return. The VAT return refuses approval while corrections entered for an
  earlier return need a voluntary disclosure (more than AED 10,000 of payable tax either way, or no tax difference
  under FTA Decision 8/2024), warns when sales billed late for that return need one, and flags income booked by a
  manual journal that no box reads. The voluntary disclosure itself is prepared from the filed return, with its
  deadline, penalty and sealed exports, and its rows reach the FAF on the day it was submitted. From 10 November
  2026 a disclosure lowering tax checks the corrected amount against any tax assessed by the FTA for that return (Tax Procedures Law Art. 10(3), Federal Decree-Law 15/2026)
  ([TAX-FILING.md → Voluntary disclosures](../TAX-FILING.md#voluntary-disclosures)).
- **Where:** Tax → FTA Audit File → Check (Screen 14); manual [§8.4](../manual/en.md#84-the-validation-summary);
  Evidence `faf/faf-check-not-correct.json`, `faf/vat-faf-summary.json`; `backend/src/faf.rs` (`verify`,
  `verify_excise`), tests `backend/tests/fta_faf.rs`, `backend/tests/excise.rs`.

### Data Security Controls

**2.22 "Is transactional data protected from amendments once the accounting period is closed (e.g.
change of amount, deletion of an entry)?"**

- **Answer: Yes.** A period is closed in two ways: its VAT return is marked filed, or an owner or admin
  closes the books up to a date (**Accounting → Settings → Close the books**), which also works for a
  company not registered for VAT and for a month inside an open VAT quarter. In a filed period nothing its
  VAT return reads can be added, changed or deleted: invoices and credit notes, expenses (and their trash and
  restore), imports, stock movements and counts, and bank income booked as zero-rated or exempt. On or before
  the close date nothing that changes the books can: also journals and their reversals, payments, applied
  credit and refunds, bank reconciliation, fixed assets (acquisition, depreciation, disposal) and payroll
  (runs, approval, payment) (`409 period_locked`). A filed return cannot be reopened. A filed mark set by mistake, on a return the FTA does not have, can be taken back by an owner or admin with a
  reason, audited, while no later return, disclosure, payment or closed books rest on it and no integrator confirmed the
  filing; closed books are reopened only by the owner, with a reason kept in the accounting settings'
  history and the change in the audit log. The amounts, tax and dates of issued documents are fixed even before. Marking a VAT or
  Excise return filed holds the company record while it commits: a write that checked the period before is
  refused once the filing commits (`409 period_locked`), and a filing whose books changed after approval is
  refused (`409 changed_since_approval`) unless the approver confirms that the approved figures were filed.
- **Where:** manual [§10](../manual/en.md#10-period-lock); [LEDGER.md → Closing the books](../LEDGER.md#closing-the-books);
  Screen 11; Evidence `period-lock.md`, `vat-return/2026Q3-filed.json`; tests `backend/tests/fta_gaps.rs`
  (`closing_the_books_locks_every_module`), `amendments.rs`, `phase2.rs`, `inventory.rs`, `excise.rs`; test
  `filing_a_return_and_writes_into_its_period_never_interleave`.

**2.23 "Does the software have the capability to ensure that amendments to recorded entries can only be
made through adjusting the journal entries?"**

- **Answer: Yes**, with **Accounting → Settings → Corrections by adjusting entries only** on (the accredited
  configuration). Posted records are then corrected only by adjusting entries: issued invoices by credit
  notes or debit notes, purchases and fixed assets by supplier credit or debit notes or **Reverse and
  re-enter** (a reversal dated as the original entries, so the purchase stays in its VAT period, plus a
  linked corrected copy), journals by a reversal and a new journal, anything a filed VAT return reads and
  anything in closed books by an entry dated in an open period. Edits and deletions of posted purchases are
  refused (`409 adjusting_entries_only`);
  notes, tags, files and payments stay editable. The opening journal holds the principal of imported
  purchases, so both modes require an adjusting entry for those (`409 opening_balance`). With the
  setting off, other expenses of a period not yet filed
  are edited in place and each edit keeps who, when and the previous and new values ([Gap 8](#gaps)). A company
  created as VAT-registered in the web app starts with the setting on; Tax → Archive → *Certification readiness*
  shows a configuration with it off as not conforming. A purchase matched to a bank line is reversed and entered
  again in one step, its bank match moving to the corrected copy (`rematch`).
- **Where:** [LEDGER.md → Amendments](../LEDGER.md#amendments); manual
  [§9.3](../manual/en.md#93-how-corrections-keep-the-history); Accounting → Journal (Screen 16);
  Evidence `amendments/journals.json`; tests `backend/tests/amendments.rs`
  (`corrections_by_adjusting_entries_only`); [LEDGER.md](../LEDGER.md#corrections-by-adjusting-entries).

**2.24 "Can the software capture the following details for amendments to recorded entries made through
adjusting the journal entries:"**

| Detail (verbatim) | Answer | Where it is kept |
| ----------------- | ------ | ---------------- |
| "Person making modification" | Yes | Each journal, reversal and document records its creator in the audit log (issuing an invoice or credit note, posting or reversing a journal, reversing a purchase, and approving, submitting or filing a return write it in the same transaction as the action); each in-place amendment records the user in the record's History. |
| "Date of modification" | Yes | Creation time of every journal and document; time of every amendment in History; time of every audit entry. |
| "Details of previous entry" | Yes | A reversal names the journal it reverses (`reverses`) and copies its lines; a credit or debit note names the original invoice; History keeps each field's previous value, and a purchase keeps every file it has had, with its SHA-256. |
| "Details of current entry" | Yes | The new journal or note itself; History keeps each field's new value. |
| "Any other details (please specify)" | Yes | The API token or connector that made a change; the IP address in the audit log; the reason code and explanation of credit and debit notes. |

- **Where:** History on each record (Screens 07, 10); Team → Audit trail (Screen 03): every entry, filtered by
  dates, member, action and record, paged on the server, and exported as a sealed CSV or JSON; its Amendments
  tab lists the amendments of a period across records (kind, record, who, when, each field before and after),
  also as a sealed file; manual [§9](../manual/en.md#9-audit-trail-and-history); Evidence
  `amendments/expense-history.json`, `amendments/journals.json`, `audit-log.json`; `backend/src/revisions.rs`,
  tests `audit_trail_pages_filters_exports_and_commits_with_the_action`, `purchase_files_keep_every_version`.

### Backup Controls

**2.25 "Does the software have the capability to backup and restore electronic records?"**

- **Answer: Yes.** For the whole database the operator runs continuous backups with point-in-time
  recovery (encrypted, kept in a second UAE location) and a quarterly restore drill. In the app an owner
  or admin downloads a full backup of the company (password confirmed): every module's records and
  settings and every file (logo, receipts, attachments, contracts, inbox documents), as AES-256 zip parts
  of a chosen size. An owner restores it completely into a new company: documents keep their numbers,
  frozen details and XML, and the ledger and VAT figures are identical to the original. Credentials of
  connected services, members and their assistant chats, public and portal links, the registration in a VAT
  group and the audit log are deliberately not in the file (listed in it).
- **Where:** Settings → Import / Export (Screen 18); manual [§11](../manual/en.md#11-backup-and-restore);
  [BACKUP.md](../BACKUP.md); [OPERATIONS.md → Backups](../OPERATIONS.md#backups-and-point-in-time-recovery);
  test `backend/tests/full_backup.rs` (a company with data in every module exported in three parts,
  restored, and compared table by table, file by file, trial balance and VAT return); Evidence
  `backup/fiscenvo-backup.json`, `backup/restore-report.json` (the earlier JSON format, still restorable).

**2.26 "Does the software have the mechanisms for archival and restoration of archived data, which
ensure the integrity and readability of electronic records after an extended period (e.g. able to detect
corrupted backup files)?"**

- **Answer: Yes.** Every business record is sealed with authenticated encryption (XChaCha20-Poly1305),
  so a changed or corrupted record is detected when it is read. The audit trail and every posted document
  (issued invoices and credit notes, journals, purchases, filed returns) are linked by SHA-256 hash chains, so a
  row deleted, edited or put back from an older copy directly in the database is detected too: **Team → Integrity
  of the records** recomputes the chains, compares each record with its last entry and names the first break, and
  the chains' heads go into every sealed return file, the FAF summary and the backup manifest, where a later check
  finds them again ([SECURITY-MODEL.md → Other controls](../SECURITY-MODEL.md#other-controls), "Integrity chain";
  tests `an_untouched_company_verifies_and_tampering_is_named`, `concurrent_writers_make_one_chain`). Database
  backups are checked by the backup tool and restored in a drill every quarter; nothing that reached the books is purged, and a FAF
  can be produced for any past period (up to five years per file). The in-app full backup carries a
  manifest with the SHA-256 of every file in it and an HMAC keyed by the backup password, in every part;
  each entry is also authenticated by the zip encryption (AES-256, AE-2). A restore checks all of it first
  and refuses, with a clear reason and an audit entry, a wrong password, a missing part, or any changed or
  damaged file or manifest. The format is open and documented, so the backup stays readable
  ([BACKUP.md](../BACKUP.md)). Each e-invoice version is sealed before its first live submission, including XML
  rejected immediately. Its XML, SHA-256 and the provider's answers survive corrections. The invoice record
  serves each version and the full backup restores them byte for byte (MD 243/2025 Art. 11 as replaced by MD 197/2026; [E-INVOICING.md → Records](../E-INVOICING.md#records);
  tests `asp_adapters.rs`, `full_backup.rs`).
- **Where:** manual [§11.2](../manual/en.md#112-restoring-from-a-backup), [§11.4](../manual/en.md#114-how-to-verify-a-restore) and
  [§12](../manual/en.md#12-data-retention-in-the-uae); [SECURITY-MODEL.md → Key hierarchy](../SECURITY-MODEL.md#key-hierarchy);
  [OPERATIONS.md → Restore drill](../OPERATIONS.md#restore-drill).

### Processing Logic

**2.27 "Are changes to the processing logic of the software restricted to the tax accounting software
vendor (e.g., source codes are not provided to users)?"**

- **Answer: Yes, for the accredited product, with a remark.** Fiscenvo's source code is public. The
  accredited product is the vendor's official release, built only by the vendor's release workflow and
  signed (Sigstore), and the vendor's hosted service, which runs only those releases. A build made without
  the release workflow's flag reports itself as a community build in the app, the FAF and every export; the
  flag is a label anyone building the code could set, so the proof is the program's SHA-256, shown in
  Settings → Preferences → About, which matches the signed release's checksums only for the release itself
  ([Gap 12](#gaps)). For outputs, every return file, audit trail export and FAF seal also carries an Ed25519
  signature of the installation that made it, which anyone checks offline with its public key (Settings →
  Preferences → Signing key for return files; `fiscenvo verify-seal`): files of the vendor's hosted service,
  whose key the vendor publishes, are thereby told apart from those of any other install, a modified build
  included; a self-hosted install's signature proves only that the file is unchanged since export
  ([TAX-FILING.md → Return files](../TAX-FILING.md#return-files)).
- **Where:** Settings → Preferences → About (Screen 19); manual [§1](../manual/en.md#1-about-this-manual-and-the-accredited-product);
  [RELEASES.md](../RELEASES.md); Evidence `build.json`; `backend/src/version.rs`.

## Section 3: Required items (guidelines pp. 16–17)

Company items are prepared outside this repository. What the product provides:

| Required item | From the product |
| ------------- | ---------------- |
| "A copy of the FAF generated using the test data in Appendix 6" | Not until the FTA's test data is received (2.2; requested on 15 December 2026). Meanwhile: Evidence `faf/*.csv` from the equivalent data. |
| "A virus-free CD or DVD containing a copy of the software or a password if the software is a Software-as-a-Service (SaaS)" | A test company on the hosted service and an accountant account ([HOSTING.md](../HOSTING.md#answers-for-the-fta-application-form)); the signed release files ([RELEASES.md](../RELEASES.md)) for a copy. |
| "Documentation of communications plan for resellers / consumers" | Release notes and the upgrade notice in [HOSTING.md → Upgrades and customer communication](../HOSTING.md#upgrades-and-customer-communication) (the vendor fills in the notice period). |
| "Training programme for resellers / consumers" | The manual's structure can serve as the outline; the programme itself is the vendor's. |

## Requirements Document, section 3 summary

The minimum non-functional requirements of RD 3.2.4 (p. 8–9) and the principles of RD 3.1 (pp. 4–5):

| RD item | Answer | Note |
| ------- | ------ | ---- |
| 3.1 Non-editable VAT return file in the format of the Appendix, automatically | Partly | `.xlsx`, `.xml`, JSON and CSV in EmaraTax order, sealed with an in-app change check, not encrypted ([Gap 1](#gaps)) |
| 3.1 Automatic production of a FAF by a user | Yes | 2.3 |
| 3.1 Tax invoices, credit/debit notes | Yes | test cases 12, 13 |
| 3.1 Self-billed invoices | Yes | **Invoices → Self-billed**, with self-billed credit notes ([Gap 3](#gaps), closed) |
| 3.1.1 Reporting facility for VAT returns; filing automatically | Yes; No | Filing: [Gap 2](#gaps) |
| 3.1 Audit automation, self-test of tax data | Yes | VAT return data checks, FAF check, reconciliation |
| 3.2.4 (1) Reliability of processed data | Yes | 2.15–2.20 |
| (2) Industry-standard password security | Yes | 2.13, 2.14 |
| (3) Correct errors in transactions | Yes | Credit and debit notes, reversals, return adjustments |
| (4) Integrity of the information | Yes | Authenticated encryption per record, immutable issued documents, SHA-256 chains over the audit trail and the posted documents with the heads in sealed files (2.26) |
| (5) Prevent concurrent file update | Yes | 2.20 |
| (6) Notify users of relevant outputs | Yes | FAF check, VAT data checks, filing reminders |
| (7) Audit trail: date, person, previous and current entry | Yes | 2.24; chained, so a deleted or edited entry is detected (2.26); readable by auditors without other powers (2.12) |
| (8) No automatic purging of a customer's data | Yes | No accounting record is purged automatically. Drafts and never-booked records a user deleted are purged after 30 days, assistant chats 90 days after the last message, and rejected job applicants with their CVs after the period the company sets (180 days by default). Inbox documents that became purchases, a purchase's earlier files and the audit log are never purged |
| (9) Data archival and backup | Yes | 2.25, 2.26: complete in-app backup and restore, checked by SHA-256 and HMAC |
| (10) Hierarchy of users | Yes | Owner > admin > accountant > viewer |
| (11) Multiple user profiles with different access rights | Yes | 2.12 |
| (12) Configured reports weekly, monthly, quarterly, annually | Yes | Management packs are emailed weekly, monthly, quarterly or annually ([REPORTS.md](../REPORTS.md)) |
| (13) Ad hoc reports | Yes | Custom reports ([REPORTS.md](../REPORTS.md)) |
| (14) Reports as per agreed format | Yes | VAT 201 layout, FAF Appendix 5 and 6 |

**VAT rounding (RD Appendix 1, p. 15).** Fiscenvo rounds by simple arithmetic: half away from zero to two
decimals, per line for display and per tax category on each document for the VAT that is charged and
reported (`backend/src/calc.rs`, unit tested). A credit note for part of an invoice, or a progress certificate of
a contract, can carry up to 0.02 more or less than that, so that the parts add up to the VAT of the invoice or the
contract; the document prints it as *VAT rounding difference*
([E-INVOICING.md](../E-INVOICING.md#one-credit-note-for-several-invoices)). The FAF spreads each document's category rounding over
its lines so that the lines add up to the return exactly ([FAF.md → Supply listing](../FAF.md#3-supply-listing)).

**Excise rounding.** Excise per unit is rounded to four decimals half away from zero, then the total to the fils
(simple arithmetic rules), except movements of excise returns approved, and of books closed, before migration
0097, which keep their earlier rounding so filed and closed months do not change ([EXCISE.md](../EXCISE.md)).

## Gaps

Shortfalls against the checklist, the test cases and the RD, as of 15 December 2026. Each needs a
decision: close it before applying, or state it in the form's remarks. Closed gaps keep their line, so
the numbers used elsewhere stay valid.

1. **VAT return file (test cases 2–4; RD 3.1, section 5).** Exported as JSON, CSV, `.xlsx` and `.xml` in
   EmaraTax VAT 201 order with the taxpayer's TRN, the period, the software name and version, and the vendor's
   name and FTA registration number once `FTA_VENDOR_NAME` and `FTA_VENDOR_REGISTRATION` are set. Every VAT,
   Excise and Corporate Tax return file is sealed (HMAC-SHA256, server-held key, and an Ed25519 signature of the
   installation that anyone checks offline with its public key, `fiscenvo verify-seal`); **Tax → Check a return
   file** detects a file changed after export ([TAX-FILING.md](../TAX-FILING.md#return-files)). Left: not encrypted
   (the FTA has not published the scheme or credential format); the registration number is assigned only at
   certification. The RD's return layout (Appendix 8) is the 2017 ITAS form; Fiscenvo follows the current
   EmaraTax VAT 201 numbering, where boxes 2 and 7 mean other things than on the 2017 form.
   The VAT and Excise FAF are sealed too, by a `.seal` file kept beside them.
2. **Automatic filing on the FTA portal (test case 5; RD 3.1.1, section 5 option 2).** Not possible: there
   is no public EmaraTax filing API. The return is filed by typing the figures, by uploading EmaraTax's
   offline template filled from the approved return
   ([TAX-FILING.md](../TAX-FILING.md#emaratax-offline-template); not for a return that splits box 1 into e-commerce
   and other supplies, which is typed), or sent to an FTA-approved integrator through
   the prepared bridge ([TAX-FILING.md](../TAX-FILING.md)). The RD says the integration "is not an immediate
   need" (p. 13). On 15 December 2026 a template filled by Fiscenvo was uploaded into EmaraTax and every box was
   read as filled ([test-cases.md](test-cases.md#case-3-vat-return-file-in-the-fta-format)). Left: filing itself
   stays a person's step on EmaraTax.
3. **Self-billed invoices and credit notes (RD 3.1).** Closed. **Invoices → Self-billed**
   issues the tax invoice on the supplier's behalf (`389`) and, from it, the self-billed tax credit note
   (`261`, Executive Regulation Art. 60(4)), both as PINT AE Self-Billing validated against the official XSD
   and Schematron, with the margin scheme and disclosed-agent scenarios ([E-INVOICING.md](../E-INVOICING.md)).
   A self-billed credit note books a supplier credit note. It reduces the linked bill up to the amount
   still owed. Any unused credit remains open until applied or refunded. Only an actual refund moves cash.
   Box 9 falls in the credit's period (Decree-Law Art. 63(2)). Payment batches set supplier credit notes off against the bills of the same
   supplier, a larger one in part (the rest stays to come back;
   [PURCHASING.md](../PURCHASING.md#bills-and-payments)). The agreement's "period of approval" (RD 3.1): its
   optional last day and whether it covers credit notes are recorded and checked, and documents a customer
   self-bills for the company are booked as its sales ([E-INVOICING.md](../E-INVOICING.md#self-billed-by-your-customers)).
4. **Duplicate purchases (2.17).** Closed. Manual entry, received e-invoices and CSV imports
   apply one rule (folded supplier and number, same kind, any date). The import preview lists such rows, including
   repeats within the file, and imports only those the user ticks. A restore keeps every purchase: the full
   backup goes into an empty company; the older JSON backup skips only a record already present (same
   supplier, kind, number and date). The import checks and inserts under the lock manual entry takes, so a purchase
   typed in at the same moment is recorded once (`fta_gaps.rs`, `an_import_and_a_purchase_typed_in_at_once`).
5. **Concurrency of expenses, customers and items (2.20).** Closed.
6. **Fixed assets and payroll under the period lock (2.22).** Closed: closing the books locks them. A filed VAT
   return alone does not, as it reads neither (except the entries of the VAT capital assets scheme); close the books
   when the work of the period is done ([LEDGER.md](../LEDGER.md#closing-the-books)).
7. **Closing the books up to a date (2.22).** Closed.
8. **Corrections by adjusting entries only (2.23).** Closed, with the company setting on
   (**Reverse and re-enter** for purchases, fixed assets and journals; on from the start for a VAT-registered
   company created in the web app; bank-matched purchases keep their match through the reversal). Left: with the
   setting off, unfiled expenses are edited in place with history; claim, landed-cost and opening-balance purchases
   are refused a reversal and are corrected through their own path ([LEDGER.md](../LEDGER.md#corrections-by-adjusting-entries)).
9. **Access per function (2.12). Closed:** an owner or admin can set each member's access per
   functional area (full, view only or no access) below their role. Functions can be removed for one
   user but not granted above the role (by design, so nobody gains power over members or security).
10. **In-app restore (2.25).** Closed: the full backup holds every module and file, and the in-app restore
    brings it all back into a new company ([BACKUP.md](../BACKUP.md)). It does not restore into a company
    that already has records, and connected-service credentials, members, public and portal links, a VAT group's
    registration and the audit log are re-entered or stay on the original server by design. Automatic work stays
    paused in the restored company until an owner or admin resumes it.
11. **Backup integrity (2.26).** Closed: every part carries the manifest with each file's SHA-256 and an
    HMAC; a damaged or altered backup is refused before anything is restored.
12. **Open source (2.27).** The example in the question ("source codes are not provided to users") does
    not hold: the source is public. The answer relies on official signed releases and the hosted
    service being the accredited product; the FTA may not accept that.
13. **Quarterly and annual management packs (RD 3.2.4 item 12).** Closed.
14. **Test data (2.2, 2.4, Section 3).** The FTA's test data and desired FAF have not been received, so
    "identical to the desired output" cannot be confirmed, and the required FAF copy cannot be attached
    yet. The vendor asked the FTA for the test data on 15 December 2026.
15. **Arabic manual.** Closed: `docs/manual/ar.md` follows the English manual section by section with the terms of the UAE tax
    laws. A native speaker's terminology review is advisable before the manual is sent.
16. **Partial exemption (test case 1, item 14).** Closed. Each purchase says what its input
    tax is used for; the VAT return computes the standard-method percentage per period (Executive Regulation
    Art. 55(6)-(8) as amended by Cabinet Decisions 100/2024 and 149/2026), the yearly correction
    (Art. 55(9)-(10)) and the actual-use adjustment above AED 250,000, in proportion for a shorter year
    (Art. 55(11)-(12)), in box 9's adjustment column; tax years that end early (Art. 55(4)-(5), 58(13)); an
    FTA-approved percentage (Art. 55(13)-(18)); the capital assets scheme (Art. 57-58: W, X, Q per asset over 5
    or 10 tax years, changes of use, disposal) in box 9's adjustment column; and the ledger entries (7260).
    Capital assets that go with a business or into or out of a tax group follow Art. 58(13). Left: the
    actual-use percentage is measured by the user with an FTA special method (the outputs method is computed).
    VAT groups: a VAT tax group registered on a consolidation group gets one return from its
    representative member, pooled from every member's books without the supplies between them, with partial
    exemption over the group and joining and leaving ending the members' tax years
    ([TAX-FILING.md](../TAX-FILING.md#vat-groups)). A company can join the group
    later, and a member can join or leave on a day the FTA set within a period (Executive Regulation Art. 11(2)):
    the group's return takes its days in the group, its own return the rest.
17. **Imports under suspension or VAT deferment (test case 1, item 11).** Closed.
    Imported goods are recorded as declared in the return (the reverse charge that replaced the 2017
    "deferment scheme", boxes 6 and 10), paid at customs (box 9), or under a customs suspension or in a
    designated zone (no VAT, Executive Regulation Art. 47(1)), with their release into the UAE as a
    VAT-only entry ([TAX-FILING.md](../TAX-FILING.md#imported-goods)). Left: no FTA text names the box
    for import VAT paid at customs; box 9 follows public clarification VATP012.
18. **Password change on first logon (2.14).** Closed. An owner or admin can require a
    password change at the next sign-in, audited; first passwords are always the user's own.
