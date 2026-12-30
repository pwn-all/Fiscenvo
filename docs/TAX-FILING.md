# VAT returns, Corporate Tax and the filing workflow

Fiscenvo prepares your **VAT 201** return and a **Corporate Tax filing pack** from the
invoices and expenses you record, and the monthly **Excise Tax return (EX200)** for excise-registered
companies ([EXCISE.md](EXCISE.md)). It asks your accountants to confirm that everything is in place,
reminds the team by email before deadlines, and keeps an approved, immutable snapshot of what was
filed.

> Facts were checked against FTA guides and Ministry of Finance decisions on 9 December 2026. This is
> software, not tax advice: a qualified accountant or tax adviser must review every return before it
> is filed. See the [disclaimer](DISCLAIMER.md).

## Can it file on EmaraTax automatically?

**Not directly, and no one else can either, unless they hold a private FTA arrangement.** There is no
public EmaraTax filing API: no specification, developer portal or partner onboarding is published. Zoho
markets itself as an FTA "Digital Tax Integrator", but how a vendor obtains that status is not public.

What the app does today:

1. **Manual filing (default).** You approve the return, then type the figures into EmaraTax, or let Fiscenvo fill
   EmaraTax's offline template and upload that ([EmaraTax offline template](#emaratax-offline-template)). Export JSON,
   CSV, XLSX or XML in EmaraTax box order, each sealed and naming the
   taxpayer and TRN, the period and the software name and version ([Return files](#return-files)), then *Mark as filed* with the FTA
   reference number. Submit or mark a return filed only after its reporting period has ended. Use the actual
   filing date, up to today in the UAE. For an individual VAT return covering part of a group membership
   period, use the end of the days reported. Marking it filed **locks the period** for what the return reads:
   no invoice, credit note, purchase or other entry that counts in it can be added, edited or deleted any more. The bank,
   payments, salaries and journals without VAT stay open until you [close the books](LEDGER.md#closing-the-books).
2. **Integrator bridge (prepared).** If you work with an FTA-approved tax integrator, set
   *Settings → Tax & filing → Integrator* to `http`. *Submit* then sends the approved figures to
   `POST {endpoint}/returns` with `Authorization: Bearer <key>` and
   `Idempotency-Key: <company>:<kind>:<period start>:<approval id>` (each approval is its own submission: a return reopened and approved again is sent as new; approvals stored before this key existed keep `<company>:<kind>:<period start>`). The body is the same JSON as the export. The reply
   `{ "id", "status": "submitted" | "filed" | "rejected", "reference", "message" }` updates the filing. Of a longer
   text the first 100, 60 and 500 characters are kept (`id`, `reference`, `message`), an unknown status counts as
   `submitted`. A `4xx` with a JSON object rejects the return, except `401`, `403`, `408` and `429`. Anything else is no
   answer about the return and fails as `integrator_error`: a reply that is not a JSON object (a gateway's or sign-in page,
   also with `200`), is cut off or above 1 MiB, a redirect, a `5xx`. The return stays approved, and submitting it again
   sends the same `Idempotency-Key`.
   The same SSRF protections apply as for e-invoicing endpoints. The key is write-only and stays only with the
   provider and endpoint it was given for: saving another endpoint or provider without a new key drops it.
3. **Filing plugin.** An owner or admin can select an enabled integrator with the `tax.file` permission
   in *Settings → Tax & filing*. Submit the approved return, then confirm the plugin's filing reference
   against EmaraTax. Disabling the plugin or withdrawing permission removes the submission option.
   One submission at a time is allowed per return. A concurrent submission receives
   `409 submission_in_progress`. Plugins receive the same per-approval `idempotency_key`
   as the HTTP connector and must use it to recognise retries.

## Return files

The VAT return exports as JSON, CSV, XLSX and XML (`VAT201-<start>-<end>.<ext>`), each in EmaraTax VAT 201
box order with the taxpayer's name and TRN, the period and due date, the status, the software name and version
(`Fiscenvo 0.1.0 (official build …)`) and the time it was made. The XML is `<VATReturn form="VAT201">` with
`Software` (`Name`, `Version`, `Build`, `VendorName`, `VendorFTARegistration`), `Taxpayer`, `Period`, `Status`,
`GeneratedAt`, `Currency`, `Approved`, one `Box id="…"` per box (`Label`, `Amount`, `VAT`, `Adjustment`;
an empty value has no element), `Payable`, `RefundRequested` and `ProfitMarginScheme`.

The FTA's *Requirements Document for Tax Accounting Software* (October 2017, section 3.1 and section 5) asks
for a return file that the software produces and the user cannot edit, encrypted with an FTA scheme. The FTA
has not published that scheme or the credentials it would use, so the files are not encrypted. Each one is
**sealed** instead, and so is every file of the Excise return (EX200: JSON, CSV, XLSX, PDF) and of the Corporate
Tax pack (JSON, CSV, the return in EmaraTax's layout as XLSX or PDF, [CORPORATE-TAX.md](CORPORATE-TAX.md#the-return-as-emaratax-shows-it),
and the transfer pricing schedule as CSV, XLSX or PDF):

| File | The seal | What it covers |
| ---- | -------- | -------------- |
| JSON | the `signature` field | the document without that field, as compact JSON with sorted keys; the file must be as the export wrote it (a key given twice, which a reader may take instead, is a change) |
| CSV | the last row, `"signature","…"` (after the details rows `form`, `taxpayer`, `trn`, `period_start`, `period_end`, `status`, `software`, `generated_at`) | every byte above that row; the row holds the label and the seal only |
| XLSX | the last row of the sheet, `Signature` | every part of the workbook, by name and byte for byte, with only the seal's text left out: a part added (a second sheet, shared strings), removed, renamed or edited (styles, relationships, the seal's row) is a change |
| XML | the last element, `<Signature>` | the document without that element, which holds the seal only (no attribute or child) |
| PDF | a last comment line after `%%EOF`, `%fiscenvo-seal …` | every byte before that line; nothing may follow it (an update appended to a PDF is a change) |

The seal is `hmac-sha256:<key id>:<hex>;ed25519:<public key id>:<signature>`. The first part is an HMAC-SHA256 of
the content (with the domain `fiscenvo/vat-return/v1` and the format) under a key only the server holds. The key is
made at the first export and kept in the server's database (`server_keys`, migration 0091): it is never sent to a
browser and is not in company backups. Whoever can write to that database can change the filed figures themselves,
so the key adds no new party to trust; on a self-hosted or local install the operator holds it. The key id tells a
file of another server apart from a changed one.

The second part is an **Ed25519 signature** of the same content under this installation's own key
(`server_keys.seal_ed25519`, made at the first export like the HMAC key), whose public half anyone may have:
*Settings → Preferences → Signing key for return files* and the public `GET /api/seal-key` (`{algorithm, key_id,
public_key}`, base64). With it a file is checked **offline**, without access to the server, by the program itself:

```sh
fiscenvo verify-seal --key <public key> VAT201-2026-10-01-2026-12-31.xlsx
fiscenvo verify-seal --key <public key> 100123456700003_FAF_2026-10-01_2026-12-31.csv 100123456700003_FAF_2026-10-01_2026-12-31.csv.seal
```

It prints `{format, status, key_id}` (`status` as the check below says it) and exits 0 only for an unchanged file.
Every format above, the audit trail and amendments exports and an FTA Audit File with its `.seal` verify this way.
What a signature proves depends on whose key it is: a file signed by the vendor's hosted service, whose public key
the vendor publishes, comes from that service unchanged; a file of a self-hosted install proves only that nothing
changed since it was exported there (its operator holds the key, and a modified build signs as well). Files sealed
before the signature existed (the HMAC alone) still check on their server and read as unsigned offline.

Every return file also carries the heads of the company's **integrity chains** at the time it was made
([SECURITY-MODEL.md](SECURITY-MODEL.md#other-controls) "Integrity chain"): `integrity` in the JSON (`{audit,
postings}`, each `{seq, hash}`), the rows `audit_chain` and `postings_chain` (`<seq>:<hash>`) in the CSV, lines of the
XLSX header, `<Integrity><Chain name="…">` in the XML and notes of the Excise tables. *Team → Integrity of the
records → Check against a file* (or `GET /integrity?audit=…&postings=…`) finds them again: a chain rebuilt after
the file was made no longer holds them.

**Check a return file.** *Tax → Check a return file* (`POST /filings/check-file`) reads any of these files and
answers *unchanged* (exactly as this server exported it), *changed* (a figure, the TRN, the period or the
seal was edited), *sealed by another server* or *no seal found* (not from Fiscenvo, exported before the seal
existed, or saved again by another program). A spreadsheet program that opens and saves a file rewrites it
(quotes, line ends, shared strings), so the check needs the file as downloaded. Nothing is stored.

**Vendor name and registration number.** The FTA gives the software vendor a registration number at
certification, and the return file names the vendor (RD section 5, test case 4). The operator sets them as
`FTA_VENDOR_NAME` and `FTA_VENDOR_REGISTRATION` (both empty by default, and nothing is written while
empty); every VAT return file then carries them (JSON and CSV `vendor_name` and `vendor_fta_registration`,
lines of the XLSX header, XML `Software/VendorName` and `Software/VendorFTARegistration`), and so does the
JSON export of the Excise and Corporate Tax returns.

Not done, because nothing is published to build it on: encrypting the file, the FTA's credential format,
filing on EmaraTax (above). The RD's return layout (Appendix 8) is the 2017 form; the files follow the
current EmaraTax VAT 201 numbering.

## EmaraTax offline template

EmaraTax offers each VAT 201 return as an Excel template to complete offline and upload ("Download offline template",
"Upload completed template": FTA EmaraTax VAT 201 user manual, October 2022, pp. 16-17). Fiscenvo fills that template
from the approved return, so nothing is typed by hand:

1. In EmaraTax, open the period's VAT 201 return and download the offline template.
2. On the approved return in Fiscenvo (approved, submitted or filed), *Upload to EmaraTax with its offline template* →
   choose the file (`POST /filings/vat/:start/emaratax-template`, at most 2 MB; accountants, admins and owners).
   Fiscenvo writes the approved figures into the template's input cells and gives the file back as
   `VAT201-<TRN>-<start>-<end>.xlsx` (a VAT group's: the group TRN); a copy is kept with the return in the
   [tax archive](#tax-archive) (filled again: a new version; two fills at once wait for each other, so they make one
   file with two versions) and the audit trail records `filing.template_filled` (the period and the file's id).
3. In EmaraTax, upload the completed template, check boxes 2 and 6 and submit.

**Tried on EmaraTax.** On 15 December 2026 a template filled this way (the VAT 201 offline template EmaraTax marks
"last updated 06/09/2022", with a demo company's return for August to October 2026) was uploaded into EmaraTax, and
EmaraTax read every box as filled: box 1b AED 44,900 and VAT 2,245, box 9 AED 1,000 and VAT 50, box 14 2,195
([FTA answer pack, test case 3](fta/test-cases.md#case-3-vat-return-file-in-the-fta-format)).

What is written, from the approved snapshot (a return approved before 14 December 2026 reads as today's form: a box 10
adjustment it held is box 9's):

| Box | Template cells |
| --- | -------------- |
| 1a–1g | Amount, VAT, and the adjustment as a **positive** number: the template subtracts it (box 8's adjustment is `-(O13+…+O25)`, its validation takes 0 to 99,999,999,999.99), where Fiscenvo and the online form show bad debt relief as a negative figure |
| 3, 7 | Amount and VAT (box 7 either sign) |
| 4, 5 | Amount |
| 9 | Amount, VAT and the adjustment (either sign): every input tax adjustment |
| 10 | Amount and VAT: the template, like the online form, has no box 10 adjustment |
| 2, 6 | Nothing: the template has no input cells for them, EmaraTax fills them from the tourist refund operator and customs, so the template's own totals leave them out until then |
| 8, 11–14 | The template's formulas stay; their cached values are what the formulas add up to (boxes 2 and 6 at the template's 0), so a reader that does not recalculate sees the totals too. The workbook is also set to recalculate on open (`fullCalcOnLoad`) |
| Refund, profit margin scheme | The Yes/No answer: the cell the buttons are linked to (1 Yes, 2 No) and the checked button |

Every other part of the file stays byte for byte as EmaraTax made it (styles, protection, formulas, the other cells).
The template can only be downloaded inside EmaraTax and its layout is published nowhere, so Fiscenvo checks it against
the template users download today (`backend/tests/fixtures/emaratax/vat201-template.xlsx`): the box number and label of
each row and the unlocked input cells. Any other file, or a template whose layout EmaraTax changed, is refused
(`422 file: template_unrecognised`) rather than filled in the wrong cells; then type the figures in. So is a file
carrying macros (a VBA project, refused in every Office upload) or a part named to unpack outside its folder or over
another part, as the filled file is kept in the tax archive. A figure outside the template's validation (more than
99,999,999,999.99 either way, or a positive box 1 adjustment) is refused too (`409 template_out_of_range`). The
voluntary disclosure (VD) template is not filled yet: no blank one was available to check against. Nor is the return
of a qualifying e-commerce registrant ([E-commerce supplies by emirate](#e-commerce-supplies-by-emirate)): EmaraTax
asks its box 1 rows split into e-commerce and other supplies, and the template that carries that split has not been
seen, so it is refused (`409 template_ecommerce`); enter that return on EmaraTax from the return's figures.

## Tax calendar

*Settings → Tax & filing*:

| Setting | Where to find it |
| ------- | ---------------- |
| VAT period length (monthly, quarterly or annual) | VAT registration certificate |
| First day of any VAT period | Certificate. It fixes your FTA "stagger": e.g. stagger 1 = Feb–Apr, May–Jul, … |
| Assigned first VAT period: last day (optional) | When the FTA assigned a first period that starts on the registration day (Executive Regulation Art. 62(2)): the first day above is then the registration day, this is the first period's last day (a month end) and the regular periods start the day after |
| Last day of VAT registration (optional) | On deregistration: the final VAT period ends that day; no period after it. Its return names the stock and fixed assets still owned that day (`goods_owned_at_deregistration`) |
| VAT periods changed by the FTA (optional) | The FTA's notice of another period length, or of quarters ending in other months (Executive Regulation Art. 62(2)-(3)): the first day of the new periods, their length and, when the first one is shorter or longer or does not start on the 1st of a month, its last day |
| Financial year end month | Corporate Tax registration (most companies: December) |
| Email reminders | On by default; sent to owners, admins and accountants |
| In the Tax Refunds for Tourists Scheme | Retailers registered with the scheme's operator (Cabinet Decision 41/2018): box 2 of the VAT return takes the refunds |

Without an assigned first period, the first day only fixes the stagger: periods before it exist too. A
change of the period length, the first day or the first period's end is refused once a VAT period is filed or the
books are closed, and while the company is in a VAT group (`409`/`422 period_locked`, `vat_group_history`); so is a
last day of registration inside a closed period.

**The FTA changes the periods.** Each change is kept with its first day (`vat_changes`), and every return, due date,
reminder, tax year, forecast and audit file takes the calendar in force on its date. An owner or admin adds one from
the day after the last filed period or closed books (`422 vat_changes.N.start: period_locked`, also for a period with
an approved return: reopen it first). The periods before it stay; one still open ends the day before. A return begun
for an old period that starts with a new one becomes that period's; one that starts within a new period is removed.
The tax year under way (Art. 55(1)-(5)) runs on to the first year end of the new periods, or ends with the old ones
when that would be more than 12 months (an odd first monthly period over 31 December starts the next year:
[tax year](#partial-exemption)); when the FTA names another end, record it in the recovery settings. In a VAT
group the representative records the change, signed in as an owner of every member, and it applies to all of them. When
a member's last day is recorded, the group's changes after it are taken off its calendar. A change and the last day of
registration can be saved together.

**Sales outside the registration.** Only a Registrant issues tax invoices (Decree-Law Art. 65(1)). A sale whose date of
supply (else its issue date) is before an assigned first period or after the last day of registration takes only
exempt or out-of-scope lines, whatever *VAT registered* says: issuing refuses the others (`422 lines.N.tax_category:
requires_vat_registration`), from the invoice page, a recurring schedule, an order, the API, the assistant and the
till, and so is a sale booked from a customer's self-billed invoice. A supply made up to the last day is taxed whenever
it is invoiced. An invoice that only deducts an advance taxed in the registration may give its tax back. Credit and
debit notes follow the sale they correct and issue on any day: one dated outside the registration shows that its VAT is
in no return (`vat_outside_registration`): the return of the sale is corrected by a voluntary disclosure. **Accounting →
Close** counts such documents, and bad debts with VAT dated so (`output_vat_not_registered`): VAT that was charged is
payable all the same (Art. 65(4)).

The dashboard estimates VAT for the current period only. With no current return available, it
shows VAT on this month's sales. A filed return with an outstanding balance remains on the
deadline card when it is the next payment due.

Due dates:
- **VAT:** 28 days after the period ends. When a member joins a VAT group mid-period, its standalone deadline runs from the day before joining.
- **Corporate Tax:** the last day of the 9th month after the year end.
- **Excise:** the 15th day after the month (Excise Executive Regulation Art. 18, [EXCISE.md](EXCISE.md#return)).

The dashboard opens the earliest outstanding return across the three taxes. Practice includes Excise in its deadline order and filters.

A deadline that falls on a day that is not a Business Day moves to the next one: "where the due date ... falls on a
weekend or a national holiday, the deadline ... is extended to the first business day thereafter" (FTA VAT Returns
User Guide 2.1; Tax Procedures Law Art. 49). A Business Day is "any day of the week, except weekends and official
holidays of the Federal Government" (VAT Executive Regulation Art. 1; Ministerial Decision 243/2025 Art. 1); the UAE
weekend is Saturday and Sunday.

**Official holidays.** The server keeps the official holidays of the Federal Government (`public_holidays`,
migration 0115): 2026 as the Federal Authority for Government Human Resources announced them for ministries and
federal entities, and 2027 with the fixed dates and the expected Islamic ones (moon sighting: marked *expected*
until announced). The operator adds later years and announced dates (a later release, or SQL:
`INSERT INTO public_holidays (day, name, source, confirmed) VALUES ('2027-03-10', 'Eid Al Fitr', 'FAHR circular', true)`).
When a date is announced or moved before the server's list is updated, an owner or admin corrects it for their own
company in *Settings → Tax & filing → Official holidays for tax deadlines*: add the announced day, or mark an expected
one as not a holiday. A correction applies to that company's deadlines only, because the list on a shared server is
every company's. Holidays recorded for attendance (*Time*) are the company's working calendar and do not move tax
deadlines. A return already filed keeps the due date it was filed with; open deadlines move. The same calendar counts
periods of Business Days (`filings::business_days_after`), such as the 20 Business Days of a voluntary disclosure.

The calendar (period lengths and dates) and the filing **status** are the only tax data stored
unencrypted, so reminders can be sent while nobody is logged in. Figures, adjustments, notes and the
filing reference stay encrypted.

## VAT 201 prefill

**Medical products.** From 1 October 2026 Cabinet Decision 195/2026 Arts. 2, 4 and 5 replaces Decision 56/2017.
For a standalone medical product use Z only with an Emirates Drug Establishment import permit or marketing,
conditional marketing, emergency use or exclusive marketing approval. Exclusions include cosmetics, nutritional
supplements and pharmaceutical products without medical effect (normally S, 5%). Check any ministerial exclusions.
Goods necessary for a qualifying zero-rated healthcare service have a separate test (Executive Regulation Art. 41(4)(b)).
Review catalogue items zero-rated under the 2017 list and sales and imports since 1 October. Keep the approval
or permit and check any catalogue suggestions before saving.

| Box | Source in the app |
| --- | ----------------- |
| 1a–1g | Standard-rated (`S`) sales and credit notes, each in the box of the emirate of the establishment that made the supply ([Emirate of each sale](#emirate-of-each-sale)), sales of fixed assets on an invoice line included ([LEDGER.md](LEDGER.md#selling-a-fixed-asset); zero-rated ones in box 4, exempt ones in box 5). Credit notes reduce the amounts. Profit margin scheme sales (`N`): the selling price less the VAT on the margin in the amount column, that VAT in the VAT column (FTA guide VATGPM1, January 2026, section 6.2). Adjustment column: the [bad debt relief](#bad-debt-relief) of write-offs dated in the period (VAT only, negative, added by the app) plus your own entry (negative values only); the VAT of a bad debt recovered is in the VAT column. |
| 2 | Tourist refunds. **Prefilled by EmaraTax** from the scheme's operator. A retailer in the Tax Refunds for Tourists Scheme (setting above) enters the amount and VAT as the portal shows them, zero or negative (`prefilled["2"]`); they lower boxes 8, 12 and 14. Without the setting box 2 is 0 and an entry is refused (`422 prefilled.2: invalid`); a figure entered while the setting was on stays on its return. |
| 3 | Expenses with treatment *reverse charge* (imported services, domestic reverse-charge purchases): self-assessed VAT. |
| 4 | Zero-rated (`Z`) sales, and income booked from a bank line as zero-rated ([Income outside invoices](#income-outside-invoices)). |
| 5 | Exempt (`E`) sales, and income booked from a bank line as exempt (interest on loans the company gives). |
| 6 | Imported goods whose VAT you declare in the return (reverse charge). **EmaraTax prefills this from customs.** It shows the imports recorded here, or, once entered (`prefilled["6"]`), customs' figure as the portal shows it, with the recorded one kept beside it (`recorded_6`) and the check `box6_differs_from_customs` listing the imports. Imports under a customs suspension are not in it ([Imported goods](#imported-goods)). |
| 7 | Adjustments to goods imported: "adjust the net amount field and/or the VAT amount field" where box 6 is incomplete or wrong (FTA VAT Returns User Guide, box 7). A signed net amount and a signed VAT, with the customs declaration and the reason (`box7`). When box 6 shows customs' figure, the recorded imports less it are proposed (`box7_proposed`) for you to accept. The suggestion updates as you edit box 6, even before saving. Returns saved before 14 December 2026 kept box 7 as a VAT figure only and are shown as they were. |
| 9 | Standard-rated expenses with a recoverable share (blocked costs such as entertainment, private-use vehicles and employee benefits default to 0% recoverable; one that recovers any VAT is in the amount column at its full net value, box 10 too), each line of a purchase with lines in its own box ([PURCHASING.md](PURCHASING.md#lines)), import VAT paid at customs, the recovered part of residual input tax ([Partial exemption](#partial-exemption)), and the purchase price of goods bought for the profit margin scheme (treatment `margin_goods`, amount column only, in the period they are bought: VATGPM1 section 6.3). Adjustment column, the only input one: your adjustment plus the yearly partial exemption correction, the actual-use adjustment, the [capital assets scheme](#capital-assets-scheme) and the input tax of bills that changed after their tax point, reverse-charge and import bills included ([Unpaid bills and cash payments](#unpaid-bills-and-cash-payments)). A purchase whose value paid in cash is above AED 100,000 is not in it ([Cash payments](#cash-payments)). |
| 10 | Recovery of the VAT in boxes 3 and 6, the residual part at the period's percentage. **No adjustment column**: EmaraTax's VAT 201, the online form and its offline template alike, has one for the inputs, box 9's (as the FTA VAT Returns User Guide describes it), so every input tax adjustment goes there and a box 10 adjustment is refused (`422 adjustments.10: use_box_9`; a zero is dropped). A box 10 adjustment a return stored before 14 December 2026 shows in box 9's column; approved and filed returns keep their snapshots. |
| 12–14 | Totals; box 14 = payable (negative = refundable, then box 15 asks whether to request a refund). |

The **tax point** is the invoice's *date of supply* when set, otherwise the issue date. A **credit note** has no
date of supply: it counts in the period of its own date (below). Out-of-scope
(`O`) sales are not reported. Invoices billed as a **disclosed agent** are the principal's supplies
(Federal Decree-Law 8/2017 Art. 9(1)) and are left out: the principal reports them. **Self-billed
invoices** are purchases: the expense booked when they are issued counts in box 9, and a self-billed credit
note's (a supplier credit note) reduces box 9 in the period of its date.
Documents brought over at a migration cut-over belong to the previous app's reporting ([MIGRATION.md](MIGRATION.md))
and are left out too; when the cut-over falls within a period, that period's return takes the previous app's figures
([The period you moved in](#the-period-you-moved-in)). The **VAT summary** report (`/reports/vat`) selects documents exactly so, by tax point
(Decree-Law Art. 25-26), and excludes sales between members according to their effective membership dates. The VAT due
again on a bad debt recovered in the dates is in its box 1 as in the return's; the relief of a write-off, an adjustment,
is only in the return.
It lists internal documents with VAT for review, including sales issued before recording the group.

**Deposits and deliveries** ([SALES-ORDERS.md](SALES-ORDERS.md)): a deposit is a tax invoice for an advance
(Art. 25(7), Executive Regulation Art. 19) and counts in box 1 (or 2–5) of the period it is issued in; the final
invoice deducts it with a negative line in the same category, so its period gets only the rest and the supply
is taxed once. An invoice drafted from delivery notes has the earliest delivery as its date of supply, so its
VAT falls in that delivery's period; delivered goods not invoiced within 14 days (Art. 67(1)) are flagged.

The return form asks whether the **profit margin scheme** was used in the period; that answer is how
the FTA is told the scheme is applied (Decree-Law Art. 43(1); VATGPM1 section 6.1). When the period has
margin-scheme sales or `margin_goods` purchases, the figures carry `profit_margin_scheme: true` and the
return page says to answer *Yes*. Domestic reverse-charge supplies **you make** (precious metals, electronic devices,
hydrocarbons, metal scrap) go in **no box**: the buyer accounts for the VAT in its box 3 ([Domestic reverse
charge](#domestic-reverse-charge)).

### The period you moved in

A period has one return. When the company's cut-over falls within a VAT period (first day <= cut-over < last day), the
return filed from here covers the days before it too, and their documents are not here. The return then has a section
**From your previous app, <first day> to <cut-over>**: the amount and VAT of each box (1a–1g, with the e-commerce part
apart when the return splits it, 3, 4, 5, 6, 9, 10) as the previous app's VAT report has them for those days, signed.
They are added to the Amount and VAT columns, so they count in the totals, the payable tax, the exports and the
EmaraTax template. The box table, the exported files (rows `previous_…`), the VAT summary of a report pack and the
[audit file's summary](FAF.md) name them as what they are; no document or listing row is made up for them. Boxes 2 and 7
are entered for the whole period as EmaraTax shows them, and so are adjustments (bad debt relief, box 9's).

- The cut-over is the one of the move or of the open items from a spreadsheet ([MIGRATION.md](MIGRATION.md)). Without
  either, an opening journal typed by hand counts: the first journal with equity (3xxx) and receivables (1100), payables
  (2000), VAT (1300, 2100) or retained earnings in credit (3100), when no document of the company's own is dated on or
  before it.
- Until the figures are entered, or it is confirmed that there were none, the check `previous_app_figures_missing`
  (error) stops the approval (`409 previous_app_required`).
- The figures belong to the days they were entered for. Another cut-over in the period asks for them again, and without an
  opening (its journal reversed) they leave the return and the audit file. An approved or filed return keeps those it has.
- A return approved or filed without them keeps its figures and warns (`previous_app_figures_unreported`). While it is
  not filed, reopen it. Once filed, correct it in a later return when its tax changes by AED 10,000 or less, or else by a
  [voluntary disclosure](#voluntary-disclosures) ([Corrections of earlier returns](#corrections-of-earlier-returns)).
- A **VAT group**'s return has the section for each member that moved within its days in the period, with the member's
  name; the representative enters it.
- The previous app's part is taken as it recovered it: the partial exemption percentage of the period and the yearly
  correction read the documents here only.

Example: quarters from January, moved on 31 August 2026. The previous app sold 100,000 + 5,000 VAT in July; 2,000 + 100
follow here in September. Box 1b of July to September: 102,000.00 and 5,100.00.

An **Excise** return is a calendar month of the movements recorded here: with a cut-over within the month, the check
`excise_cut_over_in_period` (warning) asks to record the movements before it with their own dates. Corporate Tax reads the
books, whose opening journal holds the income and expenses of the year up to the cut-over.

### Sales before a backdated registration

A registration often takes effect on a day before it is granted (Executive Regulation Art. 7(4): the first day of the
month after the threshold was passed), and tax is due on the taxable supplies made since then (Art. 7(7)). Sales billed
meanwhile carry no VAT (`O`). The return lists each one supplied since the registration took effect, debit notes on their
own date of supply, (`sales_before_registration`) and asks what it was; it cannot be approved while one is open:

- **Taxable at 5%**, with the price including the VAT (105,000 is 100,000 and 5,000) or the VAT on top of it (105,000 and
  5,250), **zero-rated**, or **exempt** with its reason: `POST /invoices/:id/charge-vat` takes the sale back with a credit
  note and bills it again with a debit note, both issued today. The tax counts in the return of the original date of
  supply (`retaxed_on`); the revenue moves on the day of the two notes, so days already closed in the books keep
  theirs. Once that return is filed (`409 period_locked`), a later return or a disclosure corrects it.
- **Outside the scope**: recorded in the return (`out_of_scope_sales`), nothing is issued. An invoice line marked
  *Supply made outside the UAE that would be taxable here* needs no answer.
- A sale credit notes took back in full needs none either; what is left counts its own discounts and charges, so a credit
  of the work leaves a setup charge open. One credited in part, or billing an advance, retention or an asset, is credited
  and billed again by hand, with its date of supply (`409 charge_by_hand`).
- A debit note that could not be issued (the customer is on credit hold) stays a draft, and **its sale stays open** until it
  is issued: the page links to it (`detail[].charge`). It cannot be deleted (`409 charge_not_issued`), as the credit note
  took the sale back already, and the sale is not charged twice (`409 charge_draft`).

Income booked from bank lines in those days is not listed: check its treatment. Tests
`sales_made_before_a_backdated_registration_are_declared`, `a_sale_before_the_registration_waits_until_its_charge_is_issued`.

### Credit and debit notes: their own period

A newly issued credit note prints the supply value immediately before and after the credit, the difference
and the VAT on that difference in AED for each linked invoice (Executive Regulation Art. 60(1)(e)).
Earlier credits reduce the starting value. Payments have no effect on it. For a tax invoice issued
elsewhere, supply its previous adjusted AED value before VAT. Reprints keep the amounts at issue.
The supplier's own margin VAT stays private.

A tax credit note's tax is "a reduction of the Output Tax for the Registrant" and "a reduction of the Input
Tax by the Recipient ... for the Tax Period during which the Tax Credit Note was received" (Federal Decree-Law
8/2017 Art. 63, as amended by Federal Decree-Law 18/2022); the supplier issues it within 14 days of the event
of Art. 61(1) (Art. 62(2)) and "can recover from the FTA the output tax which was previously accounted for ...
by reducing the output tax in the tax return for the tax period in which the adjustment is made" (FTA, *VAT
Guide: Taxable Person*, VATG001, section 12.4). An increase is due "for the Tax Period during which such an
increase was identified" (Art. 62(1)). The original supply's period is never reopened.

- A sales credit note (and a self-billed one) has no date of supply: one typed in is dropped when the draft
  is saved, and when it is issued. Its tax point is its issue date, so the return, the VAT summary, the FTA
  Audit File (its `InvoiceDate`), the reports and the ledger all put it in the period it is issued. A debit
  note enters the VAT return, audit file and ledger on the day the increase was identified
  (`debit_note.event_date`, defaulting to issue). Earlier issued notes keep their booked date.
- A supplier credit note is a purchase marked *Credit note* with the day it was received (`received_on`): it
  reduces box 9 (or 3, 6 and 10) of the period it was received in (Art. 63(2)), whether its own date's period is
  open, approved or filed. On a reverse-charge credit, the original supply date is retained for reference and both sides of the adjustment follow receipt.

### When input tax is recovered

A purchase counts in the return of its **tax point**: its date or, when its tax invoice arrived later, the day it
was received (`received_on`); the FAF keeps the supplier's date. Input tax is recovered in the first period the
tax invoice is held and payment is intended, or in the next one (Decree-Law Art. 55(1); Executive Regulation Art.
54(2); FTA public clarification VATP017): `vat_date` moves the claim to that next return. A later claim raises
`input_tax_recovered_late`: correct one of the first two returns by voluntary disclosure instead. A tax invoice
dated in a filed period but received after it is recorded in the open one. A purchase under the **reverse charge** (services
or goods from abroad) is different: its output VAT is due on the date of supply (Arts. 25, 48), whenever the invoice
arrives. When only the books are closed on that date and its return is not filed, the entry is refused (`409
reverse_charge_books_closed`): set the day the books are closed up to back before the date of supply, record the purchase,
and close them again. When the return of that date is filed the entry is refused (`409 reverse_charge_filed`), and there are two
steps. First declare the output VAT for the filed return: a [correction](#corrections-of-earlier-returns) in box 3
(services) or box 7 (goods) when the tax changes by AED 10,000 or less, else a voluntary disclosure. Then record the
purchase in the open period (`received_on`) as out of scope, so that its VAT is not declared twice, and enter the input
tax you may recover in box 9's adjustment column of the return for the day the invoice was received: a service of 3,000
gives 3,000 / 150 in box 3 and 150 in box 9, nothing to pay. A purchase already recorded in the filed
period without recovery (a bank charge booked from its debit) is not edited (`409 late_tax_invoice`): enter its VAT
in box 9's adjustment column of the return for the day the invoice was received. Purchases recorded before
`received_on` existed keep their date, so no filed figure moves. What a bill recovers changes later when it stays
unpaid, when its supplier writes it off and when it is paid in cash: [Unpaid bills and cash payments](#unpaid-bills-and-cash-payments).
- A filed period keeps its figures (the snapshot taken when it was approved), and nothing the return reads can be issued or
  recorded into it (`409 period_locked`); its money and other entries can until the books are closed ([LEDGER.md → Closing
  the books](LEDGER.md#closing-the-books)).
- A **sale of a filed period billed after it** (goods of 28 June, the return of June filed on 20 July, the invoice of 21
  July) states its date of supply (Executive Regulation Art. 59(1)(f)). Issuing the draft answers `409 supply_filed`.
  When the same taxable person files both returns, `POST /invoices/:id/late-supply` marks the draft (`supply_dropped`)
  so its VAT counts in the return of its issue date. If the company joined a VAT group or left one and the two
  returns belong to different taxable persons (`409 other_filer`), correct the filed return by voluntary disclosure instead.
  Membership of both parties, reverse-charge evidence, the issue deadline, the retention VAT deadline, the export
  register and whether a receipt is an advance follow the date of supply.
- The check `late_supplies` lists those sales. For each original return it counts their output VAT, including VAT
  on profit margins, together with [correction rows](#corrections-of-earlier-returns) and what other filed returns
  corrected through either route, excluding corrections a submitted disclosure already includes. Above AED 10,000
  the check warns the filer to submit a voluntary disclosure of the original return (Cabinet Decision 74/2023 Art. 10(1)).
  It also warns when the sales and rows together
  move supplies between emirates or change zero-rated or exempt supplies without a tax difference (FTA Decision 8/2024).
- A **late sale a disclosure restated** is declared there, not here: a [correction row](#corrections-of-earlier-returns)
  of the original return in the same box, with a minus before the amount and the VAT, takes it off again. The box then
  holds neither its amount nor its VAT, and what is left of the errors counts towards the AED 10,000. The adjustment
  column is not for it (bad debt relief and commercial property only). `late_supplies` warns when a late sale is taken off
  while no submitted disclosure of that return exists (the sale would be declared nowhere), and when one exists and no
  row takes a sale off (if the disclosure holds it, it would be declared twice). Example:
  220,000 + 11,000 of March billed in April, disclosed with another 10,000 + 500 of that quarter: the second quarter takes
  −220,000 and −11,000, a slip of 2,000 + 100 fits in it, and the next disclosure starts from 11,600 (test
  `late_sales_a_disclosure_restated_are_taken_off_by_a_row`). A business with exempt supplies counts the sale in the
  recovery percentage of the return that holds its invoice; the yearly correction evens it out within the tax year. A sale
  billed after its return was approved, filed as approved, is in no return: a disclosure starts without it.
- Credit notes issued before 13 December 2026 with a date of supply keep counting in that date's period, as they were
  reported; new ones never do.

### Unpaid bills and cash payments

The input tax a bill recovers at its tax point can change afterwards. Each change goes in box 9's adjustment column of
the return of the period holding its day, a reverse-charge or import bill's too (the inputs have no other adjustment
column: [VAT 201 prefill](#vat-201-prefill), box 10), is listed by the check `input_tax_adjusted` and in the return's *Unpaid bills and cash payments* card, and books on its
day ([LEDGER.md](LEDGER.md#input-vat-of-unpaid-bills)). The changes are worked out from the bill's due date, its
payments and a supplier's notice every time the return is: never stored, so a return worked out again never repeats
one, and a return already filed keeps its approved figures (a payment or a notice that would change it is refused,
`409 period_locked`).

**Six months unpaid (Executive Regulation Art. 54(2)).** Input tax is recovered "to the extent that the Taxable Person
intends to make the payment before the expiration of six months after the agreed date for the payment". When the
consideration is still unpaid then, the FTA's public clarification VATP017 says "the taxable person should reduce the
input tax in the VAT Return of the tax period following the expiry of the six-month period. However, once the payment
is made, the taxable person will again be entitled to recover the input tax" (also the FTA VAT Returns User Guide,
box 9's adjustment column). Fiscenvo reads "the tax period following the expiry" as the period holding the first day
after the six months (`expenses::unpaid_reduced_on`), as the FTA's own examples do and the earlier of the two
readings: a bill due 31 January has its six months end on 31 July, so the reduction is in the return holding 1 August
(July to September for calendar quarters), not in the first period starting after the expiry (October to December).
The six months are calendar months from the due date (31 December plus six months is 30 June). A payment on the last
day of the six months leaves nothing to reduce; one on the first day after reduces and recovers in the same return.

- What is taken back is the input tax on the unpaid share of the consideration: a bill half paid before the six months
  end gives back half its input tax, and each later payment recovers its share, in the return of the day it is paid,
  until the last one recovers the rest (each step rounded on the running total, so the pieces add up exactly).
- For a [register cheque](BANK.md#cheques) handed over against the bill by the end of its six months,
  the instalment runs from the later of the bill's due date and the date written on the cheque. A payment
  recorded before payments kept that date has the register's, unless the bill's six months ended on a day the company
  had closed by its `ledger_rules2_from`. Payment counts when the bank clears the cheque.
  On rent due 1 January, a cheque handed over that day, dated 1 October and cleared 15 October leaves
  the input tax in place. A cheque first handed over in November leaves the 2 July reduction in place
  until bank clearance recovers the tax.
- A return, bounce or cancellation ends the extension on that day. If the bill's six months have ended,
  any reduction still due falls on the day the cheque comes back. Otherwise it falls on the first day
  after those six months. For AED 12,000 rent plus AED 600 VAT due 1 January, a cheque handed over
  that day, dated 1 November and returned 3 November takes back AED 600 on 3 November.
- For [partial exemption](#partial-exemption), the reduction uses the amount recovered in the original VAT period
  (Executive Regulation Art. 55(7)). A bill due 31 March with AED 50 residual VAT recovered at 50% gives back AED 25
  in the return covering 1 October. Paying the full bill restores AED 25. For a VAT group, the original group
  percentage applies; a bill from before the company joined keeps what its own return recovered, and the group's
  return takes that back or recovers it again. The annual wash-up still covers all residual input tax for the year.
  A bill excluded under the cash limit enters the wash-up in the year of release. The calculation
  compares its final share with the amount allocated at the original period's percentage, including
  allocations frozen by approval or made by a VAT group.
- A tax invoice received after the six months already ended is recovered and taken back in the same return.
- The due date is the bill's (`due_date`; a bill saved to pay later without one is due on the supplier's payment
  terms, else on its date). Payments are every one recorded on the bill: bank lines, payment batches, by hand, and a
  supplier credit note or advance applied to it. An open supplier credit note not applied to the bill does not lower
  what it owes: apply it. When the credit names this bill, its applied share removes the corresponding
  consideration and VAT before the unpaid share is calculated. Other credits settle the bill like payments.

**The supplier's bad-debt notice (Decree-Law Art. 64(2)-(3)).** A supplier that wrote off the consideration as a bad
debt more than six months after the date of supply notifies the recipient (Art. 64(1)(c)-(d)), which "shall reduce the
recoverable Input Tax for the current Tax Period" by "the Tax related to the Consideration which has been written
off". On the bill, *Record the supplier's bad-debt notice* (`POST /expenses/:id/bad-debt-notice { date, amount }`,
the amount written off VAT included) takes back the input tax on that amount in the return of the notice's day, and
payments recover it again. A notice dated six months or less after the date of supply is refused (`422 date:
too_early`), and so is one for more than the bill still owed that day. The six-month rule and the notice never take
the same input tax twice: whichever takes more holds.

**Ledger.** On the accrual basis the input tax taken back moves from 1300 to **1310 Input VAT suspended** on its day and
back when paid, so 1300 always equals what the returns recovered. On the cash basis a bill's input tax reaches 1300
only as it is paid, so these changes book nothing and the reconciliation shows them as entered.

If a filed return omitted the reduction, review that return for correction. The app preserves the filed figures
and avoids a second recovery when you pay. An open bill brought over from another app at a cut-over changes the same way
after it, by the input tax entered for it ([MIGRATION.md](MIGRATION.md#the-vat-in-what-is-brought-over)); one whose six
months ended by the cut-over stays with the previous app's returns.

### Cash payments

Executive Regulation Art. 54(3) (added by Cabinet Decision 149/2026): "Input Tax may not be recovered on any supply
which has a value exceeding the amount specified in a decision issued by the Minister where the consideration is paid
or intended to be paid in cash". Ministerial Decision 256/2026 sets AED 100,000 for each supply and AED 1,000,000 for
all such supplies in twelve consecutive months (Art. 3), counts as cash "any payment made using banknotes, coins, or
any other means that does not enable verification of the transfer of Consideration through a licensed financial
institution", bans splitting a supply, its consideration, invoices or payments to avoid the threshold, and asks for
evidence of the method of payment on request (Art. 4). It applies to supplies with a date of supply from 1 January
2027 (Art. 5). The limit, the rolling twelve months and the cash report use the date of supply, including
the date on an incoming e-invoice. Where none is given they use the invoice date. The date the invoice
arrives still determines when the business can first recover input tax.

| Paid, or to be paid, in cash | In Fiscenvo |
| ----------------------------- | ----------- |
| A purchase paid when bought | Payment method *Cash* |
| A bill | Its payments made in cash (method cash, or out of 1000 Cash), and what it still owes when *How will it be paid?* (`intended_payment_method`) is *Cash*, including bills whose due date comes from supplier terms |
| Supplier advance | Applying an advance paid in cash counts as cash on the bill. The ledger clears the advance once. |
| Supplier credit note | A refund received in cash reverses the input tax on the credit. Set the recoverable share to match the original purchase. |
| Cash-basis books | Each payment applies the cash limit as of that day. When eligibility changes, that payment adjusts the cost and input VAT on the amount paid to date. |
| Retention | Withholding and releasing retention leave cash intent unchanged. The actual payment counts when made. |
| An employee's purchase (an expense claim) | *Paid in cash* on the receipt (`paid_in_cash`), carried into the booked purchase |

**The value and the limit (the app's reading, pending FTA guidance).** The decision compares the supply's *value*, and Decree-Law Art. 34(1) defines the value as "the
Consideration less the Tax": the VAT-exclusive value in AED at the document's rate, and only above AED 100,000.00
(AED 100,000.00 is recovered, 100,000.01 is not). For a supply paid partly in cash, the cash share of the value counts
(value × cash paid ÷ the consideration): when it is above AED 100,000 the whole input tax of the supply is not
recovered; when the value is above it but the cash share is not, the input tax is recovered and the warning
`cash_part_paid` asks the adviser to decide.

- **At the tax point**, a supply over the limit recovers nothing: it is not in box 9 or 10, its VAT is part of its cost,
  and partial exemption, the FAF and Corporate Tax agree (the check `input_tax_cash_over_limit` lists it; the purchase
  shows *Paid, or to be paid, in cash above AED 100,000*). A bill's tax point counts its payments up to that day and
  how it is to be paid.
- **Later payments** change it in the return of their day: a bill to be paid in cash and paid by bank transfer recovers
  its input tax then (Dr 1300 / Cr its cost), one paid in cash above the limit after its tax point gives it back
  then; the return of the tax point keeps what it showed. Residual input tax ([partial exemption](#partial-exemption))
  recovers what the percentage of the tax point's VAT period gives it: AED 6,000 of residual VAT on a bill of AED
  120,000 to be paid in cash, paid by bank in the next quarter, recovers AED 3,000 there at 50%. The tax point's
  period leaves it out of its apportionment.
- **Twelve months (Art. 3(2)).** The decision says neither how the months are counted nor which supplies lose recovery
  once AED 1,000,000 is passed, so nothing is disallowed silently: the error `input_tax_cash_over_aggregate` names the
  supplies of the return whose cash value takes the cash supplies of the twelve consecutive months ending on their date
  of supply (from the day after the same date a year before, the supply itself included) above AED 1,000,000. A bill received late triggers review on receipt if it puts a later supply day in a prior period over the limit.
  A later cash payment on an earlier bill also triggers review in the payment
  period if any twelve-month window including that supply exceeds the limit. The earlier filing stays as filed.
  The check blocks
  approval until the checklist item *Cash supplies over AED 1,000,000 in 12 months reviewed* is confirmed with the
  adviser's decision as its note (`cash_aggregate_reviewed`, `422 note: required` without one): set the recoverable
  share of the supplies to 0 where the adviser says so, or keep them and record why.
- **Splitting (Art. 4(2)).** The warning `cash_split_suspected` lists purchases under the limit paid in cash that, with
  the same supplier's other cash purchases dated 30 days either side, add up to more than AED 100,000.
- **Evidence (Art. 4(3)).** *Tax → Cash payments* (`GET /reports/cash-purchases`, CSV, XLSX or PDF) lists the
  purchases of a range by date of supply. Balances, cash status, payment evidence and recovered tax reflect
  the report end date. Recovery uses the residual VAT allocated in the original return and subsequent changes
  through that day, including releases and verification deferrals. The report lists
  the bank line or payment batch reference and the account of every payment, the method of a purchase paid when bought,
  what a bill still owes and how it is to be paid; and the cash supplies of the twelve months to its last day against
  AED 1,000,000.

Supplies dated before 1 January 2027 are not affected. A supplier credit note never takes the limit: one for a supply
the limit took recovers nothing only when its recoverable share is set to 0 by hand.

### Evidence of input tax

Input tax needs its documents (Decree-Law Art. 55(1)): the tax invoice received and kept, for imports the invoices and
import documents, and the tax invoice "in accordance with the Electronic Invoicing System, where it is required to be
issued or has been issued in the format of an Electronic Invoice" (Art. 55(1)(c), as amended by Federal Decree-Law
16/2024; FTA public clarification VATP046: a PDF or paper copy is then not enough). Since 1 January 2026 a reverse
charge needs no self-invoice, only the supporting documents (Art. 48(1) as replaced by Federal Decree-Law 16/2025).
The return warns, and never refuses:

| Check | Lists |
| ----- | ----- |
| `expense_without_tax_invoice` | Standard-rated purchases claiming input tax with no file attached (*Tax invoice or receipt* on the purchase; a file only linked to it in Files does not count), not converted from a received e-invoice nor booked by a self-billed invoice (whose tax invoice is the company's own). |
| `expense_without_einvoice` | Domestic standard-rated purchases claiming input tax from a supplier with a TRN, typed in (not linked to a received e-invoice, `inbound_invoices.expense_id`, nor to a self-billed invoice), dated from the company's go-live on the e-invoicing system (`filings::einvoicing_golive`). A **warning** from the supplier's day on the system: its profile's *Sends e-invoices from* (before which none is listed), else the first of its e-invoices converted here, and from 1 July 2027, when every business is on it (Ministerial Decision 244/2025 as amended by 66/2026); **information** from 1 January 2027 while the supplier's phase is unknown. The exclusions of Ministerial Decision 243/2025 Art. 4 (as replaced by 197/2026: sovereign government activities, international air passenger and cargo transport, exempt and zero-rated financial services, supplies within a VAT group) carry no UAE VAT, so they never qualify. |
| `expense_reverse_charge_undocumented` | Reverse-charge purchases and imports claiming input tax, dated from 1 January 2026, with no file attached, and imports without the customs declaration number (`permit_no`). |
| `expense_unreadable` | Older purchases that cannot be read (a wrong key or damaged data): the input tax changes of bills of any age are worked out from them, so those of the unreadable ones are not in the return (error). |

### Emirate of each sale

Boxes 1a–1g split standard-rated supplies by the emirate in which they "are considered to take place"
(RD Appendix 8): the emirate of the establishment to which the supply relates (Executive Regulation
Art. 72(2), whose records must prove it). Each invoice records that emirate (`emirate`):

- an empty one is set when the invoice is issued: the emirate of its stock location (*Inventory →
  Locations*, each with an optional emirate), else the company's address;
- in the invoice editor it can be chosen when the company's address and its active locations are in more than
  one emirate (for example a trader with an online shop in Dubai and branches in Abu Dhabi);
- a credit or debit note takes its invoice's, so it reduces (or adds to) the same box;
- it is frozen on issue: moving a location to another emirate later leaves what it sold where it was;
- invoices issued before 13 December 2026 have none and count in the company's emirate.

The VAT summary report applies the same destination rule as box 1 for each supply’s VAT period. The FTA Audit File has no column for it (its `Country`
column is the destination of exported goods), so it does not carry the emirate; its totals still reconcile
with box 1 as a whole.

### Automatic checks

| Code | Meaning |
| ---- | ------- |
| `drafts_in_period` | Draft invoices dated in the period: issue or delete them. |
| `expense_missing_trn` | Input VAT claimed without a supplier TRN: not recoverable without a valid tax invoice. |
| `expense_vat_mismatch` | VAT on a standard-rated expense is not 5% of the net amount (±AED 1). |
| `blocked_input_claimed` | Entertainment or vehicle costs with recoverable VAT. |
| `employee_benefit_input_claimed` | Employee benefits dated from 1 October 2026 claiming input tax without an exception that fully holds (a larger family than the employee, one spouse and three children; a new hire housed over 30 days): Executive Regulation Art. 53(1)(c) as amended by Cabinet Decision 149/2026, FTA Decision 17/2026 ([PURCHASING.md](PURCHASING.md#employee-benefits)). |
| `input_tax_recovered_late` | Input tax claimed later than the return after the one its tax invoice was received in (VATP017): needs a voluntary disclosure instead. A purchase used for exempt supplies recovers none, so it is never listed. |
| `input_tax_supplier_unverified` | Purchases dated from 1 October 2026 whose input tax the supplier charged and FTA Decision 13/2026 wants verified, without a supplier check in force on the purchase date (an enhanced one above AED 375,000) or without their supply checks; the return shows that input tax at risk (`unverified_input_tax`, live and outside the approved figures, so recording a check after approval does not flag the return as changed). A warning, and a figure only when the company [defers unverified input VAT](#deferring-unverified-input-vat): the FTA may reject it if the buyer should have known of tax evasion in the chain (Art. 54 bis, VATP048) ([SUPPLIERS.md](SUPPLIERS.md#verification-before-input-tax-is-deducted)). |
| `deferred_input_tax_expired` | Input tax deferred until verified that neither its own return nor the next one recovered: only a voluntary disclosure recovers it ([Deferring unverified input VAT](#deferring-unverified-input-vat)). Listed in every later return until the purchase is marked handled (a warning). |
| `input_tax_deferred` | Purchases whose input tax this return keeps out of box 9 until their supplier and supply checks are complete (the setting [Deferring unverified input VAT](#deferring-unverified-input-vat); information). |
| `input_tax_released` | Deferred input tax whose checks were completed, recovered in this return (information). |
| `input_tax_adjusted` | Bills whose input tax this return takes back (unpaid six months after the due date, written off by the supplier, paid in cash above the limit after the tax point) or recovers again (paid): in box 9's adjustment column ([Unpaid bills and cash payments](#unpaid-bills-and-cash-payments); information). |
| `input_tax_cash_over_limit` | Purchases of the period whose value paid, or to be paid, in cash is above AED 100,000: their input tax is not recovered (Executive Regulation Art. 54(3); [Cash payments](#cash-payments); error). |
| `input_tax_cash_over_aggregate` | Cash purchases taking a twelve-month total above AED 1,000,000, including earlier bills paid in cash this period (MD 256/2026 Art. 3(2)): not disallowed by the app, ask your adviser (error; approval waits for the checklist item `cash_aggregate_reviewed`, confirmed with the reason). |
| `cash_part_paid` | Paid partly in cash: the value is above AED 100,000, the cash share is not; recovered, the adviser decides (warning). |
| `cash_split_suspected` | Cash purchases from one supplier within 30 days that add up to more than AED 100,000 (MD 256/2026 Art. 4(2); warning). |
| `expense_without_tax_invoice`, `expense_without_einvoice`, `expense_reverse_charge_undocumented`, `expense_unreadable` | Input tax without its evidence, or purchases that cannot be read: [Evidence of input tax](#evidence-of-input-tax). |
| `customer_missing_trn` | Standard-rated sales to UAE businesses without a TRN on file. |
| `einvoice_not_sent` | E-invoices (sales, credit notes and self-billed documents) dated from the day e-invoicing applies to you (your phase's mandatory date, or your voluntary start: [E-INVOICING.md](E-INVOICING.md#your-phase-and-go-live)) not yet handed to your provider's live service; a consumer's simplified invoice and an excluded transaction are not listed. |
| `invoice_issued_late` | Tax invoices issued more than 14 days after their date of supply (a summary tax invoice: 14 days after the month of supply; a consumer's simplified one: on the date of supply): Decree-Law Art. 67(1), Executive Regulation Art. 59(13), AED 2,500 a case under Cabinet Decision 40/2017 Table 3 items 4-5 (warning; documents issued before this check existed carry no flag). |
| `credit_note_issued_late` | Tax credit notes issued more than 14 days after the event they record (the credit note's *date of the event*, else its own date): Decree-Law Art. 62(2), AED 2,500 a case (warning). |
| `expense_reverse_charge_no_vat` | Reverse-charge purchases and goods imported under it whose VAT is 0: the VAT you account for as the recipient is missing from boxes 3 or 6 and 10 (a received e-invoice converted before the recipient's VAT was computed shows the supplier's 0). Correct them while the period is open (warning). |
| `einvoice_not_reported` | E-invoices handed to a live provider whose report of the tax data to the FTA (corner 5) is not confirmed yet ([E-INVOICING.md](E-INVOICING.md#transmission)): make sure the FTA has them before filing. |
| `domestic_reverse_charge_sales` | You made domestic reverse-charge supplies: they go in no box, the buyer accounts for the VAT (information; the reference is their net). |
| `domestic_reverse_charge_conditions` | Reverse-charge supplies issued without the buyer's declarations or its verified TRN on the date of supply (issued while the company chose warnings, or before the check existed): they are standard rated, 5% in box 1 ([Domestic reverse charge](#domestic-reverse-charge); error). |
| `bad_debt_candidates` | Issued invoices with VAT still unpaid more than six months after their supply by the period's end: their VAT can be relieved once written off and the customer told ([Bad debt relief](#bad-debt-relief); information). |
| `retention_vat_undeclared` | On the return that ends the VAT registration: invoices whose taxed retention, left off them, is still held on the last day, so no return has its VAT. No tax invoice can bill it afterwards: release it with that day as the date of supply ([Retention](SALES-ORDERS.md#retention); warning). |
| `bad_debt_recovered` | Payments received in the period on invoices written off: the VAT of what they recover is due again, in box 1 (information). |
| `member_year_unreported` | A VAT group's return: the yearly correction of a member's last tax year before it joined is in no return, because the group's first return was filed without it. Names the amount of each member (`detail`: `[{company, amount}]`) until a correction or a voluntary disclosure of that return names box 9 ([VAT groups](#vat-groups); warning). |
| `export_evidence_missing` | Exports of goods not shown to have left the UAE by their deadline (90 days, or the FTA's extension) by the period's end or today, whichever is earlier: taxed at 5% as supplies in the UAE (Executive Regulation Art. 30(9)) until the evidence is recorded or a debit note charges the VAT ([Exports](#exports); warning). |
| `goods_owned_at_deregistration` | On the return that ends the VAT registration: the books hold stock or fixed assets on its last day (`detail`: `stock` and `assets`, at cost before any write-down, by company; of a VAT group, the members of that day). What a taxable person owns then is a deemed supply at its cost (Decree-Law Arts. 11(4), 37): issue a [deemed-supply invoice](E-INVOICING.md#deemed-supplies) dated on that day; one dated on it ends the warning. Exceptions, which the books cannot tell (Art. 12): no input tax was recovered on the goods, the supply is exempt, their input tax was adjusted under the capital assets scheme, or the output tax of all deemed supplies in 12 months is up to AED 2,000 (Executive Regulation Art. 5(2)(a); above it only the excess is due) (warning). |
| `designated_zone_shortage` | Items a stock count or an adjustment of the period took out of a designated zone as missing, used up or destroyed (goods used in other goods and units found under another batch left out). Where no VAT was paid on them they are treated as imported, also when the FTA excused the shortage for Excise Tax; nothing is due on goods really destroyed ([Release](#imported-goods); Executive Regulation Art. 51(9); information). |
| `dz_goods_standard_rated` | Goods sold at 5% by a company in a designated zone to a customer in one: outside the scope while they stay under customs control ([Designated zones](#designated-zones); warning). |
| `delivery_emirate_missing` | In a return that reports e-commerce supplies by emirate, e-commerce invoices without a UAE delivery emirate: they stay in box 1 of the emirate of the establishment until the delivery address is added ([E-commerce supplies by emirate](#e-commerce-supplies-by-emirate); warning; the references are the invoices). |
| `expense_recovery_percent_unknown` | Residual input tax, but no input tax attributed to only taxable or only exempt supplies (or no supplies, from 2028): the percentage cannot be worked out, so nothing of it is recovered this period; the yearly correction catches up. |
| `expense_import_suspended` | Imports under a customs suspension or in a designated zone: no VAT yet; record the release when the goods enter the UAE. |
| `bank_income` | Income booked straight from bank lines is in box 4 or 5: check its treatment (information). |
| `bank_income_treatment_unchosen` | Bank lines in box 5 because nobody chose a treatment (booked while exempt was the default, or by a rule saved then). Interest a bank pays on a deposit or account is outside the scope; undo the line and book it with its treatment, exempt included, or save the rule again ([Income outside invoices](#income-outside-invoices); warning; the references are the lines). |
| `bank_income_zero_rated` | Zero-rated income on bank lines dated from the company's e-invoicing go-live with no recorded reason for having no e-invoice (a consumer, an excluded transaction): lines categorised before that was refused (`422 vat: needs_einvoice`). Each needs an e-invoice (MD 243/2025 Art. 3, 6(1); [Income outside invoices](#income-outside-invoices); warning). |
| `correction_needs_voluntary_disclosure` | The [corrections](#corrections-of-earlier-returns) of one earlier period raise or lower its payable tax by more than AED 10,000, what filed returns raised it by already counted with an increase: that period needs a voluntary disclosure instead (error: approval is refused; the reference is the period). |
| `correction_other_taxable_person` | Corrections of a return another taxable person filed: a VAT group's in a company's own return, or the other way round (error: approval is refused; the references are the periods). |
| `sales_before_registration` | Sales billed out of scope because the company was not registered then, supplied since its registration took effect ([Sales before a backdated registration](#sales-before-a-backdated-registration)): an error until each is answered (approval is refused, `409 unregistered_sales`), a warning on a return approved or filed already; `detail`: `[{id, number, date, customer, currency, amount, charge}]`, `charge` the draft that charges it again. |
| `correction_no_tax_difference` | Corrections of one earlier period move supplies between emirates, or correct zero-rated or exempt supplies, with no difference in tax: FTA Decision 8/2024 requires a voluntary disclosure (error: approval is refused). |
| `correction_in_taxpayers_favour` | Corrections of one earlier period lower its payable tax by AED 10,000 or less: this return takes them, a voluntary disclosure is optional (information). |
| `correction_later_than_required` | A correction was found (`found_on`) when an earlier return was not due yet: it belongs in that return (warning). |
| `late_supplies` | [Sales billed after filing](#when-input-tax-is-recovered) whose VAT is in this return. The invoices can be issued. The check warns when one return's combined corrections exceed AED 10,000 or require disclosure [without a tax difference](#corrections-of-earlier-returns), when a row takes one of them off and no disclosure of that return is submitted, and when one is submitted and none is taken off. |
| `expense_pending_approval` | Purchases dated in the period still wait for approval: they are not counted until approved. |
| `invoice_dated_ahead` | Invoices issued in the period but dated after it. The tax invoice issued, or the payment, is their date of supply when it comes first (Decree-Law Art. 25(7)): if the buyer had one before the period ended, its VAT belongs in this return. Credit it and issue it again with the right date (warning). |
| `expense_dated_ahead` | Purchases dated after today, in the books or waiting for approval, whatever the return's period: a mistyped year (2062) leaves them out of every return. Correct the date (warning). |
| `previous_app_figures_missing` | The period holds the day the books were brought over, and the return says nothing of the days before it (error: approval is refused; `detail`: `[{company, from, to}]`): [The period you moved in](#the-period-you-moved-in). |
| `previous_app_figures_unreported` | The same of a return approved or filed without them: declare them by reopening it, a correction or a voluntary disclosure (warning). |
| `excise_cut_over_in_period` | The month holds the day the books were brought over: record the movements before it with their own dates (excise returns, warning). |
| `income_outside_documents` | Manual journals (a member's, the assistant's or MCP's) credit an income account in the period: no box reads them. A standard-rated sale needs a tax invoice; opening balances, accruals and reclassifications are fine (warning; the references are the journals). |
| `box6_differs_from_customs` | Box 6 as customs prefilled it differs from the imports recorded here: the references are the imports (with their customs declaration numbers), or box 6 itself (`6`) when none is recorded (customs reported an import no purchase holds). A warning until box 7 makes up the difference, then information. |

### Income outside invoices

Income can be booked straight from a bank line to an income account (4100 Other income, or any income
account): deposit interest, a dividend, an insurance payout, interest on a loan given. Such a line carries a VAT treatment (`vat` on
`POST /bank/transactions/:id/categorise`, also offered in the app when the account is an income account):

| Treatment | Box | FAF code | Use for |
| --------- | --- | -------- | ------- |
| `out_of_scope` (default) | none | `OS` | Interest a bank pays on a deposit or account and dividends (FTA public clarification VATP010: no consideration for a supply), insurance payouts, grants |
| `exempt` | 5, amount | `EX` | Interest on loans the company gives and other margin-free financial services, exempt under Executive Regulation Art. 42 |
| `zero` | 4, amount | `ZR` | A zero-rated supply paid without an invoice |

The amount is the line's AED posting, money out negative (reversed interest on a loan given reduces box 5). A
standard-rated supply generally needs a tax invoice (Decree-Law Art. 65): issue the invoice and match the line to it, so it
is not offered here. A zero-rated supply needs one too: from the company's e-invoicing go-live, zero-rated income
on a line is refused unless the line records why there is no e-invoice (a consumer, an excluded transaction), and
**Create invoice from this line** issues the e-invoice and matches the line ([BANK.md](BANK.md#zero-rated-income-after-the-e-invoicing-go-live));
the return lists such lines that record no reason, booked before this guard (`bank_income_zero_rated`, warning). A line split across several income accounts
reports each part with its own treatment. The lines are in the FTA Audit File's supply listing (customer = the counterparty,
invoice number = the bank reference) and, from tax years using the supplies-based partial exemption percentage,
in that percentage. Lines booked without a choice while exempt was the default stay exempt, and
so do the lines a rule saved then books: the return lists them once (`bank_income_treatment_unchosen`), as they lower the
supplies-based recovery percentage. A return approved before keeps its approved figures.

**Vending machines.** FTA Directive 8/2026 (19 November) waives the tax invoice requirement if the
seller keeps sufficient records. Keep the description, total consideration, tax and supply date.
In the app record a simplified consumer invoice per machine and collection. Use the collection date
(Art. 26(2)). With an operator use the earlier of receiving confirmation of the collection and its
amount or the collection date plus 31 days.

**Musataha.** A registered right is a single indivisible supply of goods (FTA Directive 7/2026,
19 November). Invoice the full consideration once, using the earliest of registration, receipt of
payment and invoice issue. Treat an unregistered agreement as a real estate lease.

VAT reaches the return only through documents, so the VAT accounts take no other entry but the opening journal's: any
other manual journal on 1300 or 2100 is refused (`422 lines.N.account: vat_account`, [LEDGER.md](LEDGER.md#journals)), and a bank line
cannot be categorised to 1300 (`422 account: vat_account`). VAT paid to or refunded by the FTA is a bank line
categorised to 2100. A VAT balance brought over from before the company used Fiscenvo stands on 2100 or 1300 in the
[opening journal](LEDGER.md#journals), and paying the FTA clears it. It is in no return here but the one of
[the period you moved in](#the-period-you-moved-in), whose payable tax holds the previous app's figures too.

Income booked by a manual journal to an income account (a member's, the assistant's or MCP's) reaches no box. It is
not refused, since opening balances, accruals and reclassifications credit income legitimately, but the return
lists those journals (`income_outside_documents`): a standard-rated sale needs a tax invoice.

### Reconciliation with the books

Each VAT return shows its VAT against the books (`vat_accounts`; FTA RD 3.2.2-3.2.3, "reconcile the information in
the tax and returns with the accounting records"): what entries dated in the period credit to **2100** (output VAT)
against box 12, and debit to **1300** (input VAT) against box 13, on the company's accounting basis. VAT paid to or
refunded by the FTA (bank lines on 2100) is left out, and so is what the opening journal of the period brought over, shown
in a column of its own (*Brought over*, `opening`; also VAT an older journal booked, or a reversal took back); the move of residual input tax to 7260 at the period's end
stays in, so 1300 holds what is recovered. The difference is split by cause:

| Column | What it holds |
| ------ | ------------- |
| Entered | Figures of the return that book nothing: the adjustment columns of 1a–1g (bad debt relief), 9 (your part) and 10, boxes 2 and 7, box 6 as customs prefilled it against the imports recorded, corrections of earlier returns, on the cash basis the input tax changes of bills (on the accrual basis they book on their day and are in the books' column), and for a VAT group's return filed without it, the last tax year of a member before it joined (the members' books hold the group's share of each period's residual input tax and of its yearly adjustments) |
| Previous app | Only in a period that holds a cut-over: the VAT of the previous app's figures in the return ([The period you moved in](#the-period-you-moved-in)). What *Brought over* holds beyond it is VAT of returns that app filed, still owed or refundable at the cut-over |
| Timing | The VAT of this return's documents booked in another period (on the cash basis, a sale or purchase not paid yet; an invoice issued before its entry was booked on its date of supply, with that date in an earlier period), less other returns' documents booked in this period. In an audit file whose dates cut a VAT period, also the part of the residual input tax moved to 7260 on that period's last day that belongs to purchases on the other side of the cut |
| Unexplained | What is left; *Reconciled* when it is 0.00 |

An invoice's entry is booked on its date of supply ([LEDGER.md](LEDGER.md#date-of-supply)), the date the return counts
it by (Decree-Law Art. 25-26): supplied on 28 September and issued on 5 October, its output VAT is in the Q3 return and
in Q3's 2100, with no timing difference. Documents issued before this rule keep their entry on the issue date and show
such a difference.

The FTA Audit File's summary carries the same reconciliation for its dates (`vat_accounts`), the reverse charge listed
(rows `RC` and corrections of boxes 3 and 6) against boxes 3 and 6 (`reverse_charge`), and the warning
`box7_not_in_faf` when a return of the dates has a box 7 figure, which no row of the file carries.

### Corrections of earlier returns

An error found in a return already filed is corrected in the return of the period it is found in, when it
changes the payable tax of that earlier period by AED 10,000 or less; above that the taxpayer files a voluntary
disclosure (Executive Regulation of the Tax Procedures Law, Cabinet Decision 74/2023 as amended by Cabinet Decision
17/2026, Art. 10(1)-(2)). The FTA's *VAT User Guide | Returns* (August 2021, boxes 1 and 9) puts the net amount
of the correction in the Amount column and its VAT in the VAT column of the box concerned; the Adjustment column
of boxes 1a–1g is for bad debt relief and commercial property only and takes negative values only, while that of
box 9 may be positive or negative. Fiscenvo follows that: the box 1 adjustment column still refuses positive
values.

A return's **corrections** (`corrections` on `PUT /filings/vat/:start`) are rows of `{ period, box, amount, vat,
note, found_on }`: the first day of the return corrected (earlier than this one), the box (1a–1g, 3, 4, 5 for
output figures, the RD's code `OA`; 9 or 10 for input tax, `IA`), the signed net amount and VAT (none for boxes 4
and 5), what was wrong, and optionally the day the error was found. They add to the box's Amount and VAT columns,
appear in the FTA Audit File's supply listing (`OA`, boxes 1a–1g, 4, 5) or purchase listing (`IA`, and `OA` for
box 3), dated on the last day of the reporting return. A correction books nothing: the books were right and
the return was not (a document missing from the books is recorded instead, dated in an open period, and lands in its
box by itself).

The corrections of each earlier period are routed as the law says (checks above; Executive Regulation of the Tax
Procedures Law, Cabinet Decision 74/2023 as amended by 17/2026, Art. 10(1); FTA Decision 8/2024 Art. 1-2):

| Corrections of one earlier period | Route | Check | Approval |
| --------------------------------- | ----- | ----- | -------- |
| Raise its payable tax (output VAT less input VAT) by AED 10,000.00 or less | This return (Art. 10(1)(b)(1)) | none | allowed |
| Raise it by more than AED 10,000.00 | A voluntary disclosure within 20 Business Days of finding the error (Art. 10(1)(a)) | `correction_needs_voluntary_disclosure` | refused (`409 voluntary_disclosure_required`) |
| No tax difference, but supplies moved between emirates (1a–1g), or zero-rated or exempt supplies under- or overstated (boxes 4, 5) | A voluntary disclosure (FTA Decision 8/2024 Art. 1-2) | `correction_no_tax_difference` | refused |
| Lower its payable tax by AED 10,000.00 or less | This return (FTA VAT Returns User Guide, boxes 1 and 9: errors of AED 10,000 or less either way); a voluntary disclosure is optional (Tax Procedures Law Art. 10(3)) | `correction_in_taxpayers_favour` | allowed |
| Lower it by more than AED 10,000.00 | Not a return: the regulation gives a lower tax no in-return route and the guide takes AED 10,000 at most, so a voluntary disclosure, optional, is the way to claim it | `correction_needs_voluntary_disclosure` | refused |
| Found (`found_on`) while an earlier return was not due yet | That return, or the one of the period it was found in, whichever is earlier (Art. 10(1)(b)(1)) | `correction_later_than_required` | allowed |

For either reduction above, a voluntary disclosure submitted from 10 November 2026 cannot lower the
Payable Tax determined by an FTA Tax Assessment for that return (Tax Procedures Law Art. 10(3), as amended
by Federal Decree-Law 15/2026). Check the assessment review route below.

A correction of AED 10,000.00 exactly stays in the return, more or less tax alike; AED 10,000.01 goes to a voluntary
disclosure. "The amount" of Art. 10(1) is what the return's payable tax is less than it should have been, so the errors
of one return that raise it add up. Both the rows and sales billed late count, in this return and in other filed
returns. If a sale adds AED 5,000 to a return already corrected by AED 6,000, the check warns even without a row.
If the sale comes first, a row for the AED 6,000 blocks approval. After
AED 1,000 in a filed return, another AED 9,000 goes in a return and AED 9,000.01 in a disclosure (test
`another_error_of_a_corrected_box_is_disclosed`). The sum is looked at again when a return is submitted or marked filed,
whichever is filed first: of two approved with AED 1,000 and AED 9,500 for one return, the second is refused (`409
correction_limit`). Reopen it, take its corrections out and disclose them, or confirm that the FTA has it as approved
(`accept_changes`; test `corrections_of_two_approved_returns_are_added_up_as_they_are_filed`). A lowering is measured on its own, and what a submitted disclosure
holds no longer counts: it restated the return. Each row names the return it corrects by its first day (`422 corrections.N.period: out_of_range` for
another day, which would split one return's corrections under the limit and slip past its disclosures); rows saved
before 14 December 2026 are added up by the return their day falls in. Boxes 2 and 6 are prefilled on EmaraTax and
cannot take corrections here (`422 corrections.N.box: invalid`): import adjustments go in box 7 (`box7`), or in a
voluntary disclosure above AED 10,000. A box 4 or 5
correction that comes with a tax difference (a standard-rated sale reported as zero-rated) is an ordinary correction.
Returns approved before 14 December 2026 keep their approval. A correction a submitted [voluntary
disclosure](#voluntary-disclosures) made (the same box, amount and VAT) is refused in a later return (`422
corrections.N.box: already_disclosed`); another error of that box is not.

A VAT group is a taxable person of its own (Decree-Law Art. 14(4)): an error of its returns goes in a return of the group
or a disclosure of the group's return, never in a company's own return, the former representative's included; an error of
a company's own return goes in its own returns or a disclosure, never in the group's (`422 corrections.N.period:
other_taxable_person`; saved before, `correction_other_taxable_person` stops the approval). With no return of the same
taxable person left, a disclosure is the route whatever the amount (Art. 10(1)(b)(2)).

### Bad debt relief

A supplier "may reduce the Output Tax in a current Tax Period to adjust the Output Tax paid for any previous Tax
Period" when the supply was made and its tax charged and paid, the consideration is written off in its accounts in
full or in part, more than six months have passed from the date of supply, and the recipient was told the amount
written off (Federal Decree-Law 8/2017 Art. 64(1)); the reduction is the tax of the consideration written off
(Art. 64(3)). The FTA reads "paid" as accounted for in its returns, takes a letter or an email as the notice, which
gives the tax invoice's number and date and the amount written off, and puts the relief in the **adjustment column**
of box 1, VAT only, in the box of the emirate the output tax was reported in (public clarification VATP024).

On an issued invoice (not an advance, a deemed supply or an invoice billed as a disclosed agent):

1. **Tell the customer** (`POST /invoices/:id/bad-debt-notice`): a letter in English and Arabic with those
   particulars and the AED relief remaining after credits and earlier write-offs, kept in Files linked to the invoice and the customer, and emailed through the company's mail server
   when asked.
2. **Write off** (`POST /invoices/:id/write-offs`) what is still owed, or part of it, on a date that is also the
   claim. Refused (422) on or before six months after the date of supply (supplied on 15 January: from 16 July,
   `date: too_early`), without a notice dated on or before it (`notified_on`), above what is owed, or above what is
   left once the invoice's own credit notes are counted, applied or not (`amount: credited`: their VAT already reduced
   the output tax, Art. 61); a document brought over at a cut-over only after it (`date: before_cutover`); refused (409)
   while the return holding the date of supply is not filed (`vat_not_reported`), while the FTA account lacks evidence of settlement by the claim date
   (`vat_unpaid`, Art. 64(1)(a)), and in a filed period or closed books (`period_locked`). A submission awaiting
   confirmation cannot support relief. A settled representative return covers its VAT group members. A return
   filed before the FTA account was kept has no assessment to settle and counts once filed. An invoice brought over at a
   cut-over follows the same rule when its supply falls in the return of [the period you moved in](#the-period-you-moved-in),
   which is filed here with the previous app's figures. An earlier return was filed from the previous app: the user confirms
   once per invoice that it reported the VAT and was paid (`previous_return_settled`, else `422 previous_return_settled:
   required`), and so when the return filed here has no figures of the previous app. Dated after the last day of
   VAT registration it relieves nothing, as no Tax Period is left to reduce output tax in: the whole amount goes to
   **6950** (`no_relief`), and the return of the supply need not be filed. A later payment first recovers what was relieved.

In the editable e-commerce split, each row shows its automatic relief beside the manual adjustment.
Enter only additional adjustments.

Every credit note consumes the original invoice's remaining amount by tax category, VAT and returned
quantities. Linked credits and debits inherit a missing establishment from the original, using the company emirate if the original has none. An invoice brought over from another app without an emirate leaves the note its own. All references must agree on establishment emirate, online flag and, for online sales, delivery emirate. For several references the original comes first, then the additional invoices in order.
Unapplying a credit does not restore the VAT. Issuing a credit and writing off a debt lock the same
invoice, so both operations check the outstanding consideration after all earlier credits.

Each write-off relieves the **remaining** VAT in proportion to the consideration left after credits (VATP024: 52.50 of a 105.00 invoice relieves 2.50; the
parts are rounded on the running total so they add up to the document's VAT), in the adjustment column of the
emirate box of the invoice for the write-off's period (`figures.bad_debt_relief`). The ledger moves the amount out of
1100 Receivables: its net share to 6950 Bad debts (an [account reserved for a role](LEDGER.md#accounts-reserved-for-a-role)),
its VAT out of 2100 ([LEDGER.md](LEDGER.md#bad-debts)); the reconciliation with the books counts these entries in the
return of their own date. What is written off is settled for the customer: the balance, the ageing, reminders, the
portal statement (an entry `write_off`) and payment links no longer ask for it; nothing more can be written off, and
a credit note is refused while part of the invoice is written off (`409 written_off`), as either would relieve the same
VAT twice.

**Paid after all.** A payment settles what is still open first; beyond it, it recovers what was written off: that
part goes back to the receivable and from bad debts, and its VAT is due again in the period of the payment, in the
**VAT column** of the same emirate box (the adjustment column takes no positive amount; the law has no clause for it,
but the relief only covers consideration not paid), listed in the FTA Audit File as a standard-rated row of VAT only.
A payment dated before a write-off it would have to recover is refused (`date: before_write_off`). Retention withheld
upfront ([SALES-ORDERS.md](SALES-ORDERS.md#retention)) is not owed until released: of an invoice of 1,050 holding
100 back, 950 can be written off (VAT 45.24), and 100 paid while the retention is still held recovers 100 of it (VAT
4.76 due again); a release makes the retention owed from its date, and what is paid after it settles the retention
first. A write-off entered by mistake is taken back (`DELETE /invoices/:id/write-offs/:wid`) while its period and
the later payments' are open.

The recipient's side (reducing its input tax on the notice, Art. 64(2)) is the purchases' ([PURCHASING.md](PURCHASING.md)).

### Domestic reverse charge

A supply of gold and other precious metals and stones (Cabinet Decision 127/2024), electronic devices, hydrocarbons
(Decree-Law Art. 48(3)) or metal scrap (Cabinet Decision 153/2025, from 14 January 2026) to a registered buyer who buys
to resell or to use in production is reverse charged: the supplier "shall not report such Tax in his Tax Return" (CD
127/2024 and 153/2025 Art. 2(1)(a); FTA VATP034, VATP047). An `AE` line is therefore in no box; the return shows its net
as information (`reverse_charge_sales`, check `domestic_reverse_charge_sales`) and the FTA Audit File lists it as `RC`
with no VAT. This is point D3 of the FTA pack ([fta/requirements.md](fta/requirements.md#detailed-points)).

Each applies to supplies from its first day, by the date of supply (a debit note's supply is its invoice's): gold and
diamonds from 1 June 2018 (Cabinet Decision 25/2018), the other precious metals and stones from 26 February 2025 (Cabinet
Decision 127/2024; the goods code is the same, so an earlier supply of them is for you to charge at 5%), electronic
devices from 30 October 2023 (Cabinet Decision 91/2023; VATP034), metal scrap from 14 January 2026, oil, gas and
hydrocarbons since VAT began. An `AE` line supplied earlier is refused whatever the evidence and the setting below (`422
lines.N.tax_category: rc_not_in_force`); one issued before this check is flagged in its return
(`domestic_reverse_charge_conditions`).

It applies only when, **before the date of supply**, the buyer gave its written declarations that it is registered and
buys for those purposes, and the supplier verified the registration with the FTA's TRN verification tool (Art. 2(3));
otherwise the supply is standard rated and reported in box 1 (Art. 2(4); VATP047). The customer records:

- `rc_declarations`: each declaration's goods (`RC_GOODS`), the day it was received, until when it holds; the signed
  copy is a file linked to the customer;
- `trn_verified_on`: the day the TRN was last verified (the result kept in Files).

Metal scrap is declared for **each supply** (VATP047): the invoice records the day its declarations were received
(`rc_declared_on`); a customer declaration naming metal scrap is refused (`per_supply`). Issuing an `AE` line whose
goods no declaration dated before the date of supply covers, or without a verification by then, is refused
(`422 lines.N.tax_category: rc_conditions_unmet`, `customer.trn_verified_on: required`), unless the company chose to
be warned instead (*Settings → Tax*, `rc_declarations: warn`): the return then flags it
(`domestic_reverse_charge_conditions`). The issued invoice keeps the buyer's declarations as they were when it was
issued. For missing evidence the live check also consults the same customer with the same TRN. Changing a registered customer's TRN clears its verification and declarations. Recording
a declaration later can clear the flag when its actual receipt, validity, goods and verification cover the supply.
For a sale billed after filing, both issue and the return check compare the evidence with the stated date of supply.
Scrap still needs the individual supply's declaration. Filed snapshots stay unchanged. The declarations the company **gives** its own suppliers are kept on the supplier (`rc_declarations_given`,
Decree-Law Art. 78(1)(j)); all of them are in the customers export and the backup.

### Exports

Goods are zero rated as a direct export when they leave the UAE (or enter a customs suspension) within 90 days of the
date of supply and the exporter keeps a customs declaration with commercial evidence (an air, sea or land waybill or
manifest), a shipping certificate with official evidence (UAE customs' exit or clearance certificate, or the
destination's certified entry), or the customs declaration of the suspension; an indirect export needs the same, with
the overseas customer's arrangement (Executive Regulation Art. 30(1)-(5), as amended by Cabinet Decision 100/2024). The
FTA may extend the 90 days on a written application (30(7)); goods not exported in time are taxed as a supply in the
UAE (30(9)). Goods moved into a designated zone are no export (30(3)). Services follow Art. 31 and are not checked.

An issued invoice of zero-rated goods to a buyer abroad, or flagged as an export, has its **export evidence**
(`PUT /invoices/:id/export-evidence`): direct or indirect, the day the goods left, the customs declaration, the
transport document, the official evidence, a suspension, the FTA's extension (`extension_until`) and a note; the
documents are files linked to the invoice. It changes no figure, so it is recorded after issue, also in a filed period,
and kept in the record's history. Its deadline is the date of supply plus 90 days (supplied on 10 January 2027: by 10
April), or the extension. Evidence counts when it is complete and the goods left by the deadline: goods that left later
are taxed all the same (30(9)). The bell reminds from day 60 (and more urgently from day 80) while evidence is missing;
the return flags exports past their deadline (`export_evidence_missing`) until such evidence is recorded or the VAT is charged.

**Charge 5%** on the invoice (`POST /invoices/:id/charge-vat`) does it in one step: a credit note takes the zero-rated
goods back (box 4) and a debit note bills them at the same price with 5% (box 1), both issued today and linked to the
invoice. The turnover counts once and the customer owes the VAT more; what it paid already is applied to the debit
note, which is left as a draft if it cannot be issued (a customer on credit hold). Services on the invoice stay as they were. A sale corrected already, or one
billing an advance, retention or an asset, is corrected by hand (`409 charge_by_hand`). Example (test
`charging_an_overdue_export_adds_the_vat_only`): 10,000 exported and never evidenced: box 4 −10,000, box 1 10,000 and
500; the customer owes 10,500, or 500 where it had paid.

The standard-rated goods on issued debit notes must cover each exported product's quantity and full value by the check date. For goods entered by hand,
match the description, HS code and unit. Delivery services and other products do not clear the warning. The invoice's own
charges (packing, say) are part of that value, and **Charge 5%** bills them with the goods.
The same evidence decides the **excise** deduction of exported
excise goods ([EXCISE.md](EXCISE.md)). The export's customs declaration, Incoterms rule and the goods' origin can also be
printed in the e-invoice ([E-INVOICING.md](E-INVOICING.md)).

### Designated zones

Goods supplied within or between designated zones are outside the scope while they stay under customs control and are
not released or consumed; services in a zone are taxed as in the State; goods consumed in a zone are taxed (Decree-Law
Art. 51; Executive Regulation Art. 51; FTA guide VATGDZ1). The company (its profile) and a customer record the zone they
are established in (`designated_zone`), named as the FTA's published list names it (Cabinet Decision 59/2017 as
amended): the app cannot keep the Cabinet's list current, so the user names the zone and the field stays empty for
the mainland and for free zones that are not designated zones.

The invoice editor suggests a line's category with the reason, and the user keeps the last word: goods between two
zones out of scope (`O`; 5% if consumed in the zone); goods from the mainland into a zone 5% (no export); goods from a
zone to the mainland 5%, or out of scope when the customer imports them (the importer of record decides); services 5%;
goods abroad zero rated as an export. A supply by or to a party in a zone is a free-zone e-invoice: issuing sets
transaction flag 1 with its beneficiary (MoF e-invoicing guidelines §10.4, scenario 1). The return flags goods sold at
5% between two zones (`dz_goods_standard_rated`). Purchases from zone suppliers are entered with their treatment as
before.

A Qualifying Free Zone Person that distributes goods in or from a designated zone also has the Corporate Tax
agreed-upon procedures report of FTA Decision 6/2026: its date, reminder and evidence file are in
[CORPORATE-TAX.md](CORPORATE-TAX.md#qualifying-free-zone-persons).

### Profit margin scheme records

The scheme's VAT is on the margin, the selling price less the purchase price, which includes the costs of buying the
goods whose input tax was not recoverable (Executive Regulation Art. 29(4)-(5), as amended by Cabinet Decision
149/2026). A margin-scheme line links the purchases its goods were bought with (`margin_sources`): the goods bought for
the scheme (`margin_goods`) and the costs of buying them with no input tax recovered; issuing sets the purchase price
from them (a car bought for 40,000 with a 1,000 fee from an agent who is not registered: 41,000; sold for 52,500, VAT
547.62). The app checks cash payments through the date of sale. A cost whose VAT was recovered is refused (`lines.N.margin_sources: input_tax_recovered`), a link without the
goods' purchase too (`no_purchase`), and one purchase backs one sale (`already_sold`; free again once the sale's goods
come back with a credit note). Each linked purchase represents a whole lot. If several lines of one invoice
name the same purchase, they share its cost in proportion to the units sold. The app rounds cumulative
allocations so the cost is counted exactly once. Record separate purchases for lots sold on separate invoices.
Lines without links keep the price typed. Once issued, a sale protects the goods and costs it used from
edits, deletion and reversal (`margin_source_used`). Record correcting notes referring to the original
documents and link any replacement sale to the corrected purchase. The original sale and its evidence stay
in the stock book.

For a price reduction, keep the line description and item of the original goods. The app calculates the
reduction in VAT on the remaining positive margin when you issue the credit. Earlier credits count even
if unapplied. A return also removes the original cost of the units coming back. For example, on a car
bought for AED 42,000 and sold for AED 52,500, a discount of AED 2,100 reverses AED 100 of the AED 500 VAT.

The **stock book** Art. 29(6)(a) asks for is the register `margin`: every good bought for the scheme with its cost and
its sale, or on hand, and the sales typed without a link. A combined sale shares its proceeds, VAT and
incidental costs among the goods in proportion to the allocated purchase costs. Each purchase appears
once per sale, even when it supplies several lines. The register applies sales, returns and price credits through the end date.
A partial return splits the cost and quantity between sold and on-hand rows. Only the units still
sold carry selling price and VAT. Quantity comes from linked sale lines and stays blank for a lot
that has never sold. For goods bought from a person who is not registered, the
purchase invoice Art. 29(6)(b) has the buyer issue (its name, address and TRN, the seller's name and address, the date,
the goods, the consideration and the seller's signature) is printed from the purchase
(`GET /expenses/:id/margin-purchase-invoice`).

### Tax-free tags

A retailer in the Tax Refunds for Tourists Scheme (the setting above) records the tourist's **tax-free tag** on the
sale (`tax_free_tag`, on invoices and at the point of sale). A tagged sale needs at least AED 250 of standard-rated
goods excluding VAT, after the document's discounts and charges (Cabinet Decision 41/2018; FTA): `422 tax_free_tag: below_minimum`; a catalogue item marked
*outside the scheme* (`tourist_refund_excluded`, a motor vehicle for example) does not count; a company not in the scheme
cannot tag (`not_in_scheme`). Box 2 takes the refunds as EmaraTax shows them (above); the register `tax_free` lists the
tagged sales and their VAT to reconcile with the operator's statement. The refunds the operator is reimbursed are a
bank line categorised as a VAT payment.

### Registers

*Tax → VAT registers* (`GET /reports/vat-registers/:kind?from&to&format`) lists for the dates: `bad_debts` (write-offs
and recoveries, with the VAT relieved and due again), `exports` (goods exports supplied, their deadline, evidence and
status), `margin` (the stock book up to the end date) and `tax_free` (tagged sales); as CSV, XLSX or PDF with `format`.
It needs the tax area and a view of sales and purchases.

## Partial exemption

A company that also makes exempt supplies (residential rent, sales of residential buildings, bare land, local
passenger transport, some financial services) recovers only the input tax that relates to its taxable supplies.
Fiscenvo applies the standard method of the Executive Regulation (Cabinet Decision No. 52 of 2017, Art. 55 as
replaced by Cabinet Decision No. 100 of 2024 and amended by No. 149 of 2026) and the FTA guide VATGIT1 "Input Tax
Apportionment" (June 2023). Texts checked on 12 December 2026 against the consolidated versions the Ministry of
Finance publishes; the Arabic text prevails.

**Setting it up.** *Settings → Tax & filing → Input VAT recovery*: say that you make exempt supplies. From then on
the purchase form asks what each purchase is used for:

| Choice | Means | Input tax |
| ------ | ----- | --------- |
| Taxable supplies only (default) | Used only for supplies at 5% or 0% (Decree-Law Art. 54(1)) | Recovered in full (Art. 55(6)(a)) |
| Exempt supplies only | Used only for exempt supplies | Not recovered: part of the cost (Art. 55(6)(b)) |
| Both (shared costs) | Overheads used for both | Residual: recovered at the period's percentage (Art. 55(6)(c), (7)) |

The *Recoverable VAT (%)* field still removes blocked input tax (Art. 53: entertainment, motor vehicles available for
private use) first; blocked tax is in none of the three classes, as VATGIT1 says. A company without exempt supplies
sees no change: every purchase stays "taxable".

**The percentage (Art. 55(7), each VAT period, (8)).**

- In force: input tax attributed to taxable supplies ÷ (that + input tax attributed to exempt supplies), "rounded to
  the nearest whole number" (61.50 → 62, VATGIT1's example), times the residual input tax. Reverse-charge and import
  VAT count by their attribution like any other input tax.
- For tax years commencing after 1 October 2027 (Cabinet Decision No. 149 of 2026, footnote 39): taxable supplies
  (standard-rated, zero-rated and domestic reverse-charge sales) ÷ all supplies (those plus exempt sales), leaving out
  supplies of capital assets (invoice lines selling a fixed asset, and disposal proceeds recorded in the fixed asset
  register alone) and reverse-charge receipts, rounded the same way. Register-only proceeds appear in the excluded
  value without reducing other supplies. Out-of-scope sales count
  for nothing, except a line marked *Supply made outside the UAE that would be taxable here* (`would_be_taxable`, at its
  value after the document's discounts and charges of its category;
  Decree-Law Art. 54(1)(b): input tax on such supplies is recoverable), which counts as a taxable supply; tax years on
  the input-tax method never read it. The switch follows each tax year's first day. The sales are the return's: profit margin scheme sales
  are standard-rated supplies (Decree-Law Art. 43) at their box 1 value, the price less the VAT on the margin
  (VATGPM1 section 6.2); sales billed as a disclosed agent are the principal's and count for neither.
- When it cannot be worked out (no attributed input tax, or no supplies on the 2028 basis), nothing of the residual tax
  is recovered in that period and the check `expense_recovery_percent_unknown` says so; the yearly correction
  catches up.

The recovered residual tax goes into box 9 (standard-rated purchases, VAT paid at customs) and box 10 (reverse charge
and imported goods); the amount column holds the full net value behind it, as for a purchase that recovers only a
share of its own VAT (FTA VAT Returns User Guide, box 10: half of the VAT on 1 million AED recoverable is 1 million in
the amount column and 25,000 in the VAT column; box 9 asks for "the total net value of the standard rated purchases on
which you're seeking to recover VAT"). Returns approved or filed before this rule keep the amounts they were approved with, and that difference alone is
no change since approval. A purchase marked "Both" that
carries no input tax (zero-rated, out of scope, margin goods) has nothing to apportion and adds nothing.

**Approvals over time.** Each approval holds for its own days. A new one with a later first day keeps the one before it
until the day before (`earlier_special`, also shown in the settings), so the returns filed under it stay as they are and
a renewal is not refused for them. One from the same day or an earlier one replaces it, which a filed period refuses.

**The tax year (Art. 55(1)-(5)).** Worked out from the VAT calendar: quarterly periods ending in January, February or
March end the tax year then (the stagger); monthly periods make up the calendar year. A tax year is whole VAT periods
(Art. 55(3), (10)): when the first of the monthly ones is longer and runs over 31 December (15 November to 31 January),
the year ends with the period before it and the next one starts with it, to 31 December of the year it ends in, so the
yearly correction compares with what the returns recovered. Tax years that ended before the company's posting rules date
(`ledger_rules2_from`) keep the calendar their returns were approved with. It ends early (Art. 55(4)) on
deregistration (the last day as a taxable person), on joining a tax group (the day before) or leaving one (the last
day as a member); Art. 58(13) adds a transfer of the business, and Art. 55(5) lets the FTA set the year in any other
case. Record these in the recovery settings (step *Tax years*) as the last day of the shortened year, which must end
a VAT period (`not_period_end`); the next tax year starts the day after. The shortened year has its own wash-up and
actual use, and a new tax year started that way counts for the switch to the supplies basis ("the first Tax year
commencing after 1 October 2027"). The year's adjustments go in the first period of the next tax year; after
deregistration there is none, so they go in the final return (judgement call: Art. 55(9) names only the first period
of the next year).
**The yearly correction (Art. 55(9)-(10)).** In the first return of the next tax year, Fiscenvo recalculates the
percentage over the whole year and compares the residual tax recoverable at it with what the year's returns
recovered, also when the year's residual tax nets to nil (a purchase and its credit note recovered at different
percentages). The difference goes in **box 9's adjustment column** (VATGIT1: "in the adjustments' column in its first VAT
return of the following tax year"; the FTA "VAT User Guide | Returns" (2021) lists "end of year adjustments to the
recoverable Tax and/or adjustments under the Capital Assets Scheme" for the adjustment column of the expenses section,
and under box 9 asks to "include any required adjustments to the Recoverable Tax under the 'Adjustment (AED)'
column"). Your own box 9 adjustment is added to it, never replaced. The return shows the calculations in the
*Partial exemption* card.

**FTA-approved percentage (Art. 55(13)-(18)).** In the same settings: the reference of the FTA notification, the
percentage (a whole number), and the first (and, when it expires, last) day it applies.

- *A fixed percentage based on last tax year* (Art. 55(16)): replaces each period's percentage; the yearly correction
  still uses the standard method, since the clause is "without prejudice to Clauses 9, 10 and 11".
- *Another method approved by the FTA* (Art. 55(13)-(14): floor space, transaction count, outputs, sector): the
  percentage it gives applies to each period and Fiscenvo computes no yearly correction for those periods (VATGIT1: an
  approved method is "applied ... as well as for the annual wash-up"). A method whose percentage changes each period
  needs the difference entered in box 9's adjustment column.

A change that would alter a filed VAT period or closed books is refused (`422 special.from: period_locked`).

**Actual use (Art. 55(11)-(12)).** After a tax year, the recovery the wash-up gives is compared with the recovery "a
calculation ... which reflects the actual use of the Goods and Services" would give; VATGIT1 2.4 requires that
calculation to use one of the special methods (outputs, transaction count, floor space, sectoral). In the recovery
settings (step *Tax years*) record, per tax year, the method and the percentage it gives; for the outputs method the
percentage may be left out and Fiscenvo takes the year's taxable supplies over all supplies, as the supplies-based
percentage counts them. The residual input tax of the year at that percentage, less what the wash-up recovers, is
the difference; when it **exceeds** AED 250,000 either way (a tax year shorter than 12 months: in proportion to its
months, Art. 55(12)), it is added to box 9's adjustment in the same return as the wash-up. VATGIT1's example: residual
AED 35,000,000, wash-up 33% = 11,550,000, outputs 40M / (40M + 360M) = 10% = 3,500,000, so 8,050,000 less input tax on
top of the 2,950,000 wash-up (`recovery.rs` tests). Under an FTA-approved alternative method there is no actual-use
adjustment ("the special method is based on actual use"). When the difference is not above the threshold the card
still shows it with 0.

A tax year shorter than 12 months (an assigned first period, a final one, a year ended by joining or leaving a VAT
group) takes the threshold in proportion (Art. 55(12)): its whole months plus the part of each month it covers in
days, over 12, in fils: a first tax year of 1 July to 31 December is AED 125,000.00 (only a difference above it is
adjusted), one of 16 to 31 January AED 10,752.69 (`recovery.rs` test `assigned_periods_and_ecommerce_windows`). With
annual VAT periods the tax year is the period (Art. 55(2)).

**Not computed:** the year's periods filed before you used Fiscenvo are not in the correction.

**Ledger.** Residual input tax is debited to 1300 with the purchase; at the end of each VAT period the part not
recovered moves to **7260 Input VAT not recovered (partial exemption)**, a cost. The yearly correction and the
actual-use adjustment post the difference between 1300 and 7260 on the first day of the next tax year (the last day
of the year after deregistration), once the year has ended. Input tax of purchases used only for exempt supplies is
part of the purchase's own cost ([LEDGER.md](LEDGER.md)).

## Capital assets scheme

Executive Regulation Art. 57 (Clause 1 replaced by Cabinet Decision No. 149 of 2026 from 1 October 2026) and Art. 58
(replaced by Cabinet Decision No. 100 of 2024); Decree-Law Art. 60. Texts checked on 12 December 2026 against the
consolidated Executive Regulation "as published by the Ministry of Finance" on tax.gov.ae (September 2026 edition).

**What qualifies (Art. 57).** "A business asset with a cost amounting to AED 5,000,000 or more, excluding Tax, on which
Tax is payable and which has an estimated useful life equal or longer than" 10 years (a building or part of one) or 5
years (other assets). Stock for resale never qualifies; staged payments for a building, its construction or fitting
out, or goods assembled from parts count together (Art. 57(3)). In the fixed asset register, tick **Under the VAT
capital assets scheme** on the asset; the form suggests it when the cost is AED 5,000,000 or more and the useful life
60 months or more. Fiscenvo does not refuse a smaller asset: staged payments can make one qualify.

**The figures (Art. 58).** The asset is monitored over 10 (buildings) or 5 consecutive tax years from its first use
in the business (58(1)). Year 1 is the tax year of acquisition (58(3)): for a capitalised purchase, of its date of
supply, whenever its tax invoice arrives. Select the first-use basis for
internally developed assets and those owned before VAT registration (58(14), (17)). The register keeps each
scheme’s selected calendar. Check it before entering changes of use.

| Letter | Meaning | In Fiscenvo |
| ------ | ------- | ----------- |
| W | Input tax incurred on the asset in Year 1 (58(4)) | Eligible input tax on all capitalised purchase lines at the end of Year 1, including release by bank payment in that year. Enter W for an asset added by hand. |
| X | The percentage recovered in Year 1, after its wash-up (58(5)) | For directly attributed lines, the share of their combined input tax actually recoverable. For residual use or an asset added by hand, enter the final Year 1 percentage after the wash-up. Payments after Year 1 do not change W or X. |
| Q | The percentage of recoverable tax for the asset in each later year (58(6)) | From the asset's use that year: taxable 100, exempt or not for business 0, both: the year's final percentage (an approved alternative method's, the actual use when its adjustment applies, else the wash-up percentage) |

The asset keeps its Year 1 use until you record a **change of use** from a year (2 to 10). Each year from Year 2,
R − Z = W/10 × Q − W/10 × X (buildings; W/5 for other assets): positive is more input tax, negative less
(58(7)-(11)). It goes in **box 9's adjustment column** of the first return of the next tax year (58(16), Art. 55(9);
the FTA "VAT User Guide | Returns" lists "adjustments under the Capital Assets Scheme" for that column), with a row per
asset in the return's *Partial exemption* card, also when it is nil (the register of 58(4)).

**Disposal (58(2), (12), (15)).** When the asset is sold or written off before the end (other than with the business,
below), say how the disposal is taxed (a sale on an invoice sets it from the line: taxable for a standard-rated or
zero-rated line, exempt for an exempt one):
the years after the year of disposal count as used for taxable supplies (a taxable sale), exempt supplies (an exempt
sale) or not in the course of business, and their adjustments go in the return of the period of the disposal. The
year of disposal itself is adjusted on its own use at its end. On deregistration with a deemed supply of the asset,
record it as disposed of on the last day with the deemed supply's treatment.

Example (`vat_recovery` test): a commercial building bought for AED 20,000,000 + 1,000,000 VAT in May 2023 (tax years
April to March), all recovered (X = 100%), let as housing (exempt) from Year 3: Q = 0, so −100,000 in the return from
1 April 2026; sold in May 2026 (exempt), Years 5 to 10 count as exempt: −600,000 more in the return for April to June
2026.

**A sale taken back by a credit note.** A credit note that takes the whole sale back corrects the supply in the period
it is issued (Decree-Law Art. 61-62); it does not rewrite the sale's return. The years the sale settled stay in that
return (and in the ledger of its date); their reversal is reported on the credit note's date, one row per year marked
*reversed* (`reversal: true`), and the years are then adjusted again as they end on the asset's use, never in a
period before the credit note. In the example, a credit note on 10 August 2026 leaves the April to June 2026 return at
−700,000 and puts +600,000 in box 9 of July to September 2026. A credit note for part of the price changes nothing,
and one that would change a scheme entry dated in a closed period is refused (`409 period_locked`), a VAT group
member's years the group's filed return adjusted included (filing it closes the period in the member). Sales taken back
before this rule keep what they showed; a sale made before it and taken back after is reversed the same way (its
treatment is read from the asset's scheme).

**Ledger.** The same day as the return: more input tax debits 1300 and credits 7260, less input tax the reverse
(source `vat_recovery`).

**Transfer with the business, tax groups (Art. 58(13), (15)).** A transfer of the whole or an independent part of a
business to a taxable person who continues it is not a supply (Decree-Law Art. 7(2); public clarification VATP015).
Art. 58(13): when a capital asset goes with such a transfer, or with its owner into or out of a tax group, "the Tax year
then applying shall end on the day" of the transfer, joining or leaving, and "on the next day, the next Tax year shall
commence with the owner of the Capital Assets". Art. 58(12)(c) leaves such a transfer out of the disposals whose
remaining years count as not for business, so nothing is deemed: the scheme carries on with the new owner.

| Who | In Fiscenvo |
| --- | ----------- |
| The seller | On the asset: **Went with the business on** (`transferred`); record the sale in the register too (disposal date and price, no disposal treatment needed). The year of the scheme holding that day is adjusted on its own use up to that day (a year used for both takes its percentage up to the transfer only) in the return of the period holding it (58(15)); nothing after it, whatever tax group the seller joins or leaves later. If the day ends a VAT period, record a `business_transfer` year end too, so the tax year ends there (58(13)). |
| The buyer | Add the asset by hand with **Received with a business: continues at year** (`continues`, 2 to 10 or 5), the first use the day after the transfer, and the seller's W and X from its register (58(4)-(5)): a transfer is not a supply, so the buyer's own purchase gives neither. The years from there are adjusted as usual. |
| A member joining a VAT tax group | The `tax_group_joined` year end (the day before joining, Art. 55(4)(b)) comes from the company's days in the group (its registration and the group periods filed for it, also restored: [VAT groups](#vat-groups)); record it by hand only for a group not registered here. The member's business is then the representative member's (Art. 12(1)(a), (g)): the member adjusts the year ending that day in its last return, and the group the years after. An asset the member sold before joining keeps its remaining years in that sale's return. |
| A member leaving it | The `tax_group_left` year end (the last day as a member, Art. 55(4)(c)), likewise; the group adjusts the year ending that day in its return of the period holding it (58(15)), and the member is a registrant again the next day (Art. 15(5)) and adjusts its scheme assets again from the next year. |

A VAT group registered here ([VAT groups](#vat-groups)) splits each asset the same way: the group's return adjusts a
member's asset (the representative's too) only for the years between the member's joining and leaving, cut on those
days even when the FTA set one within a period; the member's own returns the years before and after.

Example (tests `capital_assets_go_with_a_business_or_into_a_tax_group`, `capital_asset_transferred_with_the_business`):
the building above (W 1,000,000, X 100%, exempt from Year 3) goes with the business in Year 4. The seller adjusts Years
3 and 4 (−100,000 each, Year 4 in the return of the transfer); the buyer, continuing at Year 5 with W 1,000,000 and
X 100%, Years 5 to 10 (−600,000): −800,000 together, as if the seller had kept it.

**Not modelled:** a Year 1 in another app (enter W and X by hand; adjustments of years before you used Fiscenvo are
booked in its ledger too, so add the asset with care).

### VAT groups

An intra-group invoice preserves its price by calculating percentage discounts and charges on their original
categories before applying the group VAT treatment. The group return uses each member's e-invoicing start
date (MD 244/2025 Art. 5 as amended). Check links and input VAT changes open the member's own records.

Two or more companies registered with the FTA as one taxable person file one VAT return through their
**representative member**, and supplies between members are disregarded (Decree-Law Art. 14; Executive Regulation
Arts. 10-12; FTA Taxable Person Guide, tax groups).

**Registering it.** On **Consolidation**, pick a group of your companies that holds exactly the VAT group's members
(create one if needed) and open **VAT group**, with an owner of every member signed in: the representative member,
the group TRN from the certificate, then each member's first day in the group and, when it leaves, its last day (the
first and the last day of one of the group's VAT periods: a member whose registration
ends mid-quarter leaves at the end of a group period, Executive Regulation Art. 11(2)(a), `422 members.<id>.left:
not_period_end`; or any day the FTA set: below). Every member needs a tax calendar, its VAT registration, and its own TIN in its company profile, which cannot be the
group TRN's first ten digits (MoF E-invoicing Guidelines §2 and §13.2: each member keeps its own Peppol identifier).
One return covers all, so from its first day in the group a member takes the representative's VAT periods: a calendar
with other ones gets a change on that day ([Tax calendar](#tax-calendar)), its own last period ends the day before, and
the group's periods stay its own after it leaves until another change (one the group has after the member's last day is
not the member's).
The registration is sealed into every member and marks its profile as a VAT group member; joining is recorded as a
change of registered data to report to the FTA and the provider ([E-INVOICING.md](E-INVOICING.md)). Once saved, the
representative, the group TRN and a member's first day stay, and a last day once entered stays; a first day on or
before a filed period or closed books is refused, also one before a period the representative filed or closed for a
company new to the group (`422 members.<id>.joined: period_locked`): the group's filed return did not take it. The consolidation group's companies can no longer be removed; a
company that joins the VAT group later is added to the consolidation group, then to the registration with its first
day (an owner of every member signed in, as at registration; the members' records are sealed again with it).

**A day the FTA set within a period.** The FTA accepts a member's joining or leaving from the first day of the next
period or from "any date as determined by the Authority" (Executive Regulation Art. 11(2)). For a member other than the
representative, tick *The FTA set a day within a VAT period* (`fta_set`) and enter that day: the group's return of that
period takes the member's documents of its days in the group only, and the member's own return of that period the
rest (its days before joining, or after leaving), with the VAT accounts' reconciliation on the same days; filing the
group's return locks the member's days in it only, and filing the member's own return of that period locks its own
days only (the group's stay open until the group's return is filed), as the filed return records them
(`filings.reported_from`, `reported_until`). The member's tax calendar lists that period, for
its own return of its days. The input tax changes of the member's bills (unpaid six months, paid
again, the cash limit, deferral and release) follow the same days: the group's return reports those dated in the
member's days in the group, its own return the others. A deferral of input VAT until verified follows the setting and
the filed returns of the side whose days hold the purchase's tax point, so the member's own return filed for its days
does not decide its purchases in the group; its release is on the first day of the next period's part still open on
which the checks are complete (or no longer required), whichever part's return is filed first. A member's own filed
return also holds only the input tax changes of its own days: one dated in its days in the group is the group's to
report, never a sign that an older return left it out. The member's tax calendar, its return and the return's export
show the days its own return reports (`reporting_start`, `reporting_end`; a filed one keeps them, also restored); the
period keeps its first day as its name and address. A member that would join and leave within one period is refused
(`422 left: same_period`), as its own return would be two pieces. The FTA Audit File still covers dates no member
joined or left within (`409 vat_group_membership_changed`: split them on that day).

**Supplier verification.** The group is one taxable person (Executive Regulation Art. 12): the value of supplies
received from a supplier that decides which checks FTA Decision 13/2026 asks for (the AED 10,000 exception's AED
100,000 test of Art. 6(2), the AED 375,000 of Art. 3(4)) counts every member's purchases from it (by its TRN) in their
membership, for a member's purchases of its days in the group; a member's own purchases before it joined or after it
left were received by it, not the group, and count only for its own days outside the group (Executive Regulation
Art. 12(1)(e)). The group's return reads them with each member's key or grant, once per return; approving it keeps
the other members' purchases in the group of the period, of the 12 months before it and those recorded after it in
each member's share (each counted once), so the member's own books, purchase screens and supplier list count them too (before approval they
count its own). A member restored from a backup, without the registration, keeps its days in the group from the
group periods filed for it, for these counts and for which of its filed returns held a bill's input tax changes.

**Deferring unverified input VAT.** The group is one taxable person: the representative's setting
([Deferring unverified input VAT](#deferring-unverified-input-vat)) decides every member's days in the group. It is
plaintext like the setting itself, so a member's own books follow it without the representative's key (its filed
returns, which record what was deferred and released, are read only by the group's return); the member's own setting
covers its days outside the group. A member's settings show the group's setting; changing it there answers
`409 vat_group_setting`.

**Documents.** From a member's first day its invoices carry the group TRN with its own endpoint. A sale to another
member (the customer's TRN is the group's or that member's own) is issued out of scope, without VAT, and kept out of
e-invoicing until 31 December 2028 (MoF E-invoicing Guidelines §6.3.3); a purchase from another member is saved only
as out of scope (`422 treatment: out_of_scope`). The date of supply decides on both sides: an invoice issued after
joining for a supply made before is taxed, and a purchase invoice dated before joining is recovered whenever it is
received. A received e-invoice's date of supply (its tax point date, when before its invoice date) is kept with the
purchase (`supply_date`; kept on later edits by the same supplier while before the invoice's date) and decides it,
not the invoice's date. A credit or debit note follows the invoice it corrects as the return reads that invoice, so one for a sale
made before joining keeps its VAT, and one for an invoice issued or booked before the registration was recorded but
dated in the membership is out of scope like that invoice; a note of an invoice not in the books goes by that invoice's
date. A supplier's note charging VAT is for a supply made outside the group and adjusts input tax as any note does.
The same rule decides a sale a sister member raised under self-billing ([E-INVOICING.md](E-INVOICING.md#self-billed-by-your-customers)),
and, without a registration recorded here, a company whose profile holds the group's TRN (*We are a member of a VAT
group*) treats a customer with that TRN as another member. The day before a member joins and its last
day end its tax year (Art. 55(4)(b)-(c)) for partial exemption and the capital assets scheme.

**The return.** Only the representative prepares, approves and files the group's returns: a member's own return for
a period in the group answers `409 vat_representative`, and its tax calendar and reminders skip those periods. The
return pools the period's documents of every member without the supplies between them: box 1 by each member's
emirate, input tax, the checks and the reconciliation with all members' ledgers. Residual input tax is apportioned
over the whole group with the representative's partial exemption settings. Filing it closes the period in every
member as if each had filed (`vat_group_periods`), every member's company row locked with the representative's in id
order, as a registration change locks them. The return file carries the group TRN. A member's input tax the group's
return deferred until its supplier is verified ([below](#deferring-unverified-input-vat)) is released by the group's
next return, as the representative's filed return records it. Read as the group (the reconciliation and the group's
audit file), each member's books hold the share the group recovered of its own purchases (the rest moves to 7260 at
the period's end), not its own percentage's, and post their share of the group's yearly adjustments instead of their
own: the wash-up and actual-use adjustment by purchase (each purchase's share of what the year's final percentage
recovers, less its share of what each period recovered, both on running totals so the members' entries add up to the
return's to the fils) and the capital assets scheme years of their own assets at the group's percentage.

**The last tax year before joining.** Joining ends each member's tax year the day before, the representative's too
(Art. 55(4)(b)). Its wash-up and actual-use adjustment, at the member's own figures, belong in the first Tax Period of
the next tax year (55(9)-(11)), which is the group's, and the member's input tax is the representative's from then on
(Art. 12(1)(a), (g)): they go in the adjustment column of box 9 of the group's return of the period the member joins in,
one row per member (`member_years`), and the member's books post them on its first day in the group. A share waiting for
a supplier's verification follows in the group's return of its release. A group whose return of that period is already
filed without them keeps it as filed; its later returns name the amount (`member_year_unreported`).

**Each member keeps the group's figures.** Approving a group return (only then are its figures final) seals into
every member, with that member's key, what its purchases of the period recovered, its part of the yearly
adjustments the return reports and what the return deferred and released of its purchases until verified
(`companies.vat_group_shares_enc`; a new approval of the same period replaces it, and takes it from a member that left
before that period with nothing of it to keep, after the return was reopened), in the approval's own transaction
with every member's row taken: an approval refused (`409 filing_changed`, `key_rotated`) leaves none. A share counts
only while the group's return stays approved, submitted or filed: reopening it ends the share's effect without the
members' keys, and approving it again writes it anew. Once that return is filed, the member's own books and its later
returns (after it leaves too) follow what it deferred and released, without the representative's key or the
registration: the days it reported are the member's own record (`vat_group_periods`). The
member's own books, its bills' input VAT changes (an unpaid bill taken back after six months, a credit note) and its
own later returns then use the group's percentage for those purchases, without the other members' keys; before the
group's return is approved they show the member's own. After a member leaves, its tax year ends that day (Executive
Regulation Art. 55(4)(c)) and its input tax is no longer the representative's (Art. 12(1)(g) holds only while it is
registered in the group), so its new purchases are apportioned at its own percentage; a purchase from its time in the group keeps what
the group recovered, which is what Art. 54(2) and 55(7) take back or recover again.
Under FTA Directive 2/2026 (effective 1 August 2026), a leaver adjusts output or recovered input tax
in its own returns for supplies or purchases previously declared by the group. This includes credits
and qualifying write-offs after exit. Keep the group's original return and evidence linking each adjustment
to the transaction it reported. The tax year that ends as it
leaves was the group's: the group's wash-up at the end of its own tax year takes the member's purchases of those days,
and the member's own first return reports no wash-up of that year, nor do its books post one (when the group ends
with it, the group's final return reports it: below). A member that left before that later group wash-up keeps its share of it
too: approving the group's return reads it with its owner's key or grant like the other members and seals the
adjustments of its purchases from its days in the group into it (`left`), which its books post on the day the group's
return reports them (its own capital assets scheme entries and its own wash-up of the year after it left stay its
own, by the days of its purchases: a year that starts the day after it left within a period is its own). Once the
group's return reporting a tax year's wash-up is approved, a member's books post their share of it and never their
own wash-up of that year as well, whatever day their share is reported on (a share deferred until verified, on its
release) and also when the group has no wash-up (an FTA-approved alternative method). A group ends with its
representative: the group is deregistered (Art. 11(1)(d)), so its last tax year ends that day and its final return
washes it up on that day (Art. 55(4)(a)), every member's purchases of its days in, shared over them as above; the
representative's own next return does not again. The group's return shows that share as entered (it reads the books of its members of the period only), and the
member's own return of those days as booked by another return (entered, negative). Group periods approved before
this was kept show each member's own figures until the group's return is approved again (a filed one stays as filed).

**FTA Audit File.** Exported from the representative for dates within one membership (otherwise
`409 vat_group_membership_changed`: split them on the day a member joined or left), as [FAF.md](FAF.md#vat-group-export)
describes.

**Preparing it without every owner signed in.** The group's return and audit file read every member's books, which
needs each member's key. Whoever prepares them at the representative reads a member with their own key when they are
an owner of that member in a browser session; otherwise with that member's **grant**: in the member's **Settings →
Tax → VAT group return**, its owner (in a session of their own: never an admin, never an API token) lets the
representative prepare the group's return (`PUT /api/companies/{cid}/vat-group/grant {on}`, `409
not_vat_group_member` for a company that is not a member other than the representative, `409 background_unavailable`
without `PLUGIN_KEY`; audited `vat_group.access_granted`, `vat_group.access_revoked`). The grant is made like the
e-invoice webhooks' grant ([SECURITY-MODEL.md](SECURITY-MODEL.md)): the member's key sealed to a token of its own,
whose secret is wrapped under `PLUGIN_KEY`. Only the group return's reading of members (`vat_group::participants`)
opens it, and only while that member's own sealed registration is the group's; it reads with the granting owner's
access capped at accountant. Then whoever may prepare VAT returns at the representative (an accountant, an API token
with the scope the route needs) prepares and files the group return and its FAF. Turning it off deletes the sealed
key and rotates the member's key; the granting owner losing the membership, a replaced `PLUGIN_KEY` or a restore
ends it too. Without an owner signed in or a grant for every member: `403 vat_group_owner`.

**Restored, registered again, or a group that ended.** A backup restored into a new company leaves the registration
out, because it names the other members. Its days in groups stay: the group periods filed for it
(`vat_group_periods`; the representative's own days too, marked, since migration 0400 also for group returns filed
before), the shares in effect then (one of a group return reopened since is left out of it), what the group's filed
returns deferred and released, and the days its own return of a period it joined or left within reported. Every
question about a company's days reads these with the live registration, merged into runs of consecutive days
(`vat_group::Membership`), so it gets the same answer live, restored (before or after its own returns), registered
again, or after its group ended:
- its tax years end the day before each run and on its last day (Executive Regulation Art. 55(4)(b)-(c)), so neither
  its own returns nor its books wash a group's year up again, and the capital assets scheme passes to and from the
  group on those days (also seen from the group's return);
- its own return of a period the group's filed return reported in part reports the other days, also before that own
  return is filed; a period the group reported in full answers `409 vat_representative`, and its calendar and
  reminders skip it;
- its books apportion a period it joined or left within in two parts, each at the figures of the return reporting it
  (the period-end move to 7260 of each on that part's last day, a capitalised purchase's share by its part);
- archiving its filed return again makes the audit file of the days that return reported;
- a change to the use of a capital asset's scheme year the group's filed return adjusted is refused (`409
  period_locked`), the use compared, not the member's own percentage (a year used for both is the group's percentage);
- its supplier checks count the group's purchases of its days, and those recorded after them that the group's return
  counted for its purchases (the next 12 months of Decision 13/2026 Art. 6(2)).

The restored company is not a member: register it in a group again from the first period not filed yet (the filed ones
stay closed, `period_locked`). Its shares of days before the new registration's first day stay as restored (no return
of the new registration gave them, so its approvals and reopenings leave them be), also in its next backup; days that
continue the old ones are one run. A restored company not registered again is out of its group from the last day the
group filed for it. A group that ends with its representative leaves no return of the group to correct an error in:
an error found in one of its returns is disclosed (`required`, Tax Procedures Executive Regulation Art. 10(1)(b)(2)),
the representative's own later returns being another taxable person's; the disclosure's export names the group's TRN,
as the return's own does. Capital assets moved into or out of the group are entered as the table above says. A
restored company registered in another group from the day after its old group's last filed day is one run too (both
years are a group's, washed up by neither its own returns nor books): enter the year end between by hand (Settings →
Tax) if it matters.

### E-commerce supplies by emirate

A registrant whose taxable supplies through e-commerce exceeded AED 100,000,000 in a calendar year reports them in
box 1 of the emirate where the supply is received, not the one of its establishment, for two years from the first
VAT period of the next calendar year (for 2022: 18 months from the first period starting on or after 1 July 2023)
(Executive Regulation Art. 72(4)-(6), as amended by Cabinet Decision 99/2022; Ministerial Decision 26/2023; VATP033).

In **Settings → Tax & filing → Input VAT recovery**, the first step records each such year as EmaraTax's e-commerce
questionnaire asks for it (VAT 201 user manual for e-commerce reporting, July 2023): the day the threshold was
exceeded, that year's taxable e-commerce supplies (AED 100,000,000.00 does not count, 100,000,000.01 does) and the
"Qualifying Registrant" confirmation. A VAT group enters the group's total on its representative.

Within the window, invoices flagged as e-commerce go to box 1a-1g of their UAE delivery address's emirate; other
invoices are unchanged. Each emirate's box then shows its two rows as EmaraTax does: e-commerce supplies and other
standard-rated supplies, each with amount, VAT and adjustment (entered per row), the box being their sum; bad-debt
relief follows its invoice. A credit note is reported by the period of its own date: neither Art. 72 nor VATP033 says
which emirate takes a note of a sale from the other side of the window's first or last day (the total tax is the same).
Mark corrections and voluntary disclosure rows for online sales as e-commerce.
Use separate rows to correct both channels in one emirate. The check `delivery_emirate_missing` lists e-commerce invoices without a UAE delivery
emirate, which stay in the emirate of the establishment. The return's export and its JSON, CSV, XLSX and XML files
carry the rows after the boxes (`emirate_split`: `1c_online`, `1c_other`, …).

## Imported goods

For *Imported goods (customs)* the purchase form asks how the import VAT is met. Decree-Law Art. 48(1) (as amended
by Decree-Law No. 16 of 2025: no self-invoice), 49 and 50-51; Executive Regulation Art. 47, 48, 50 and 51.

| Choice | When | VAT 201 | Ledger | FAF code |
| ------ | ---- | ------- | ------ | -------- |
| Declared in the return (reverse charge, default) | A registered importer meeting the conditions of Executive Regulation Art. 48(1) | Box 6 (FTA-prefilled from customs) and box 10 | VAT owed to the FTA (2100) and recovered (1300); the supplier is paid the net | `RC` |
| Paid at customs | Not registered at import, Art. 48(1) not met, or goods going on to another GCC state (Decree-Law Art. 48(2)): the VAT is paid "before these Goods may be released" (Art. 50(1)) | Box 9 (see below); not box 6 | The VAT is paid with the goods and recovered (1300) | `SR` |
| Customs suspension or designated zone | Temporary admission, customs warehouse, transit, goods to be re-exported by the same person, or goods brought into a designated zone: "not treated as imported" (Art. 47(1)) | None: VAT must be 0 | Cost only | `OS` |

**When to declare.** For new reverse-charge purchases, enter the date of customs clearance or supply if it differs
from the invoice date. Under Decree-Law Arts. 25, 48 and 55, boxes 3 and 6 use the supply date even if the purchase
is received or claimed later. Box 10 uses the recovery date. Both dates are checked against closed periods. The books
credit 2100 and debit 1310 on the earlier day, clearing suspense as the purchase posts. Existing purchases without a
separate date keep their recorded tax point. Check earlier returns before correcting a delayed entry.

**Import value.** Enter the VAT base under Decree-Law Art. 35 in the document currency, including insurance,
freight, customs fees and Excise paid at import, excluding VAT. It defaults to the supplier net. Check the VAT
amount against the declaration. Each import line can have its own value. The supplier cost and the FAF purchase
listing use the supplier invoice amount. Enter separately paid costs once in their own records.

**Release.** When goods under a suspension, or from a designated zone, enter the UAE they are imported then
(Decree-Law Art. 25(4): the date of import under the Customs Legislation). Record the release declaration as another
imported-goods purchase, dated on the release, with its VAT treatment, and tick **Released from a customs suspension
or a designated zone**: enter the value for VAT (customs value plus duty and excise, Decree-Law Art. 35(1)) and the
VAT. It books only the VAT; the goods' cost was booked on arrival. Goods in a designated zone that the owner consumes
or that go missing are imported too (Executive Regulation Art. 51(9)): record them the same way. Re-exported goods
under a suspension never meet VAT; their export sale is reported as usual.

**Judgement calls.** No FTA text names the box for import VAT paid at customs. Fiscenvo uses box 9, as public
clarification VATP012 does for the statement of VAT an import agent paid ("can be recovered via Box 9"). Goods under a
suspension carry the FAF code `OS` (not imported for VAT yet), VAT paid at customs `SR` (RD Appendix 8: box 9 covers
"other purchases for which VAT has been paid"). Excise designated-zone stock (*Inventory*, [EXCISE.md](EXCISE.md)) books
excise only; VAT on the same goods is recorded here, and the two taxes stay separate.

### Settings API

| Method | Path | Who | Body / result |
| ------ | ---- | --- | ------------- |
| GET | `/api/companies/:cid/tax-settings/recovery` | members with Tax access | `{ exempt_supplies, special: null \| { kind: "specified" \| "alternative", reference, percent, from, until }, earlier_special?: [the same, each with its `until`], year_ends: [{ date, reason: "deregistration" \| "tax_group_joined" \| "tax_group_left" \| "business_transfer" \| "fta" }], actual_use: [{ year_end, method: "outputs" \| "transaction_count" \| "floorspace" \| "sectoral", percent? }] }` |
| PUT | `/api/companies/:cid/tax-settings/recovery` | admin (API tokens: `full`) | the same; `422` field errors (`special.percent` a whole number 0-100, `special.from` the 1st of a month, `year_ends.N.date: not_period_end \| duplicate`, `actual_use.N.year_end: not_year_end \| duplicate`, `actual_use.N.percent` a whole number 0-100, required unless `outputs`; `year_ends` / `actual_use: too_many` above 50; `special.from`, `year_ends` or `actual_use: period_locked` when the change would alter a filed VAT period or closed books); `409 not_configured` for year ends or actual use without a VAT calendar; the change is kept in the tax settings history and audited as `tax.recovery_updated` |

## Review workflow

```mermaid
stateDiagram-v2
    [*] --> open
    open --> in_review: Request review (emails the team)
    in_review --> approved: every checklist item confirmed + admin approves
    approved --> filed: Mark as filed (FTA reference) / integrator files
    approved --> submitted: Submit to integrator
    submitted --> filed
    approved --> open: Reopen
    submitted --> open: Reopen
    filed --> approved: Take back a mark set by mistake
    filed --> [*]: VAT and Excise: period locked
```

- **Checklist.** Any accountant, admin or owner can confirm each item (with a note).
- **Unsaved edits.** On the return's screen, an edit not saved yet (an adjustment, box 2, 6 or 7, a correction, the
  notes) is saved before *Request review*, a checklist item, *Mark handled* or the AI review runs, and before
  *Approve* asks, so its figures are on screen when the approval is confirmed and no edit is lost; a save the server
  refuses stops the action. Leaving the return with unsaved edits asks first. Every change names the version the screen shows, a return never saved too
  ([API.md](API.md#revisions)): a save, a checklist item, a review request or a reopening once another member saved,
  approved or reopened it meanwhile; an approval also once its figures changed (an invoice issued in the period since
  the screen showed them); a submission or *Mark filed* once the approval shown was reopened or replaced. Each is
  refused (`409 filing_changed`) and the screen shows the return as it is now, to review before trying again: a screen
  opened earlier never undoes another member's inputs, approves figures nobody reviewed or files an approval it did
  not show. A Corporate Tax row partly filled in (an IP asset without its name, a participation's
  income without its date or amount) is an edit, checked before the action, not dropped; only a row left as it was
  added is. A Free Zone classification or rule saves the pending edits first.
  - VAT items: sales complete, purchases complete, imports and reverse charge recorded, adjustments
    reviewed, figures reconciled.
  - CT items: revenue complete, expenses complete, adjustments reviewed, Small Business Relief decision,
    financial statements ready.
  - Excise items: movements complete, designated zones reconciled, deductions evidenced, stockpiling
    reviewed, figures reconciled ([EXCISE.md](EXCISE.md#return)).
- **Reopening** a return the integrator holds (`submitted`) is allowed, since an HTTP integrator reports no
  later rejection; the submission's reference stays in the audit trail (`filing.reopened`, `submission`),
  because the FTA may still file it. Approving it again sends a new submission.
- **Approval** (owner or admin) freezes a snapshot of the figures. If data changes afterwards, the
  filing shows *changed since approval*, so you can reopen before filing. Approval is refused while a correction
  needs a voluntary disclosure ([Corrections of earlier returns](#corrections-of-earlier-returns)).
- **Marking a VAT or Excise return filed** closes its period, and is serialised with every write: it holds the
  company record while it commits and counts the filing (`filed_seq`), so a write that checked the period before it
  is refused (`409 period_locked`) and nothing the return reads is booked into the period after the filing began. Under that lock the
  figures are computed again: when the books changed after approval, marking filed is refused
  (`409 changed_since_approval`) unless the approver confirms that the approved figures were filed on EmaraTax
  (`accept_changes: true`, recorded in the audit trail). The difference then goes into a later return.
- **Submitting through an integrator** checks the current figures and approval revision before sending.
  Reopen and approve again if the books changed. If they change while the bridge is answering, a filing
  receipt stays with the submitted return for an administrator to confirm. The period remains open until then.
- **AI review (optional).** The configured assistant reads the figures, the checks and an anonymised
  document list. Counterparty names and addresses are removed; amounts, dates, treatments and
  descriptions are sent. It returns findings for the accountant. It never approves or files anything,
  and does not run on a filed return. A large period is sampled: at most 300 sales documents and 300
  purchases, those the automatic checks flagged first whatever their amount, then the largest by net amount. The
  review states its **coverage** (`ai_review.coverage`: per kind `total`, `reviewed`, `flagged`, `left_out` and
  the net value left out), the model is told it sees a sample, and the return page says "The AI saw 300 of 812
  purchases…". The return's figures, its checks and the export always use every document.
- **A filing plugin's answer is confirmed, never applied on its own**. Opening a return submitted through a
  filing plugin asks the plugin (`filing_status`) and shows its answer (`integrator_answer: {status, reference,
  message}`) without writing anything: a plugin's `filed` (at *Submit* too) leaves the return `submitted` until an
  owner or admin confirms it with *Confirm filed*, which is *Mark as filed* with the plugin's reference filled in,
  with its checks (`409 changed_since_approval` when the books changed after approval). The submission keeps the
  SHA-256 of the approved figures it sent next to the plugin's reference (`filing.figures_sha256`), and the
  confirmation refuses `409 filing_changed` when the approved figures are no longer those. A `rejected` answer is
  shown too: reopen the return to correct it. An HTTP integrator's answer, from the bridge the admin set up, is
  applied automatically only if the approved figures are still current.
- **Corrections after filing** go into a later period: up to AED 10,000 net difference in a later return
  ([Corrections of earlier returns](#corrections-of-earlier-returns)), above that a [voluntary
  disclosure](#voluntary-disclosures) prepared here. A return the FTA has is not reopened.
- **A wrong filed mark.** An owner or admin, giving a reason, can
  - **correct the reference or the date** (`PUT …/mark-filed`, audited `filing.mark_corrected`): figures and period stay,
    the assessment in the FTA account moves to the new day, and the tax archive gets the files again. The date follows the
    same rules as when marking, and is not after a disclosure of the return or the FTA's answer to its refund;
  - **take back** the mark of a VAT, Excise or Corporate Tax return that was never filed (`POST …/take-back`, audited
    `filing.taken_back`). In one transaction the return is approved again with the same figures, its period opens (a VAT
    group's for every member, each audited `vat_group.taken_back`), its assessment leaves the
    [FTA account](#fta-account) with the refund it asked for, and its folder in the tax archive is renamed
    *… (taken back <date>)*. Mark it filed again or reopen it.

  Taking back is refused (`409`) while something rests on the return: `later_return_filed` (a later return of the tax is
  filed or submitted, for a VAT group any member's, for Corporate Tax a Tax Group's too), `return_disclosed`,
  `corrected_later` (a later return holds a correction of it), `books_closed` (an owner reopens them first),
  `provider_confirmed` (the integrator said the FTA has it), `tax_account_entries` (payments or penalties recorded against
  it, listed in `entries`: remove them, or undo their bank lines, first), `refund_answered` or `credit_in_use`. The reason
  is sealed with the return and shown on it (`filing_changes`); the audit log keeps the old reference and date.
- **Filing** writes what the return assessed into the [FTA account](#fta-account), and a VAT or Excise return's
  audit file, return files and audit trail into the [tax archive](#tax-archive).

## Reminders

The server records each recipient accepted by SMTP. While a reminder stage is current, the next
run retries only outstanding recipients. The stage counts as sent once all current recipients have
been accepted. This also applies to FTA account, registration and e-invoicing reminders.
Nothing is sent for filed periods or for periods more than
60 days overdue. Once a VAT registration has ended (its final period may end mid-month), the final return is the last
one reminded of, and the current return. Excise returns are reminded of once the company has worked on one here (the reminder job runs without
the company key, and the excise registration is sealed with it; an excise return row is not).

| VAT | Excise | Corporate Tax |
| --- | ------ | ------------- |
| Period closed: prepare and confirm (first 3 days after the period ends) | The same | 90, 30 and 7 days before the due date |
| 14, 7, 3 and 1 days before the due date | 7, 3 and 1 days before | Overdue |
| Overdue | Overdue | |

After filing, the [FTA account](#fta-account) sends one email when a filed return or a disclosure is still unpaid after
its due date, and one 90 and one 30 days before a credit lapses (owners and admins). The [registration
thresholds](#registration-thresholds) and the Exempt Person's application date email owners and admins once each,
from `POST /automation/run` (they read sealed figures).

The Tax page also shows **notices**:
- the transitional deadline for using or claiming older tax credits is **31 Dec 2026** (Federal
  Decree-Law 17/2025 Art. 3). Check the individual credit if it arose late,
- returns filed but unpaid, credits lapsing within 90 days, voluntary disclosures due, the registration thresholds
  and the Exempt Person's application date;
- the deadline to appoint an e-invoicing ASP;
- the date e-invoicing becomes mandatory for you. That date is estimated from your last 12 months of
  revenue (as booked: not what you billed as a disclosed agent, and a margin-scheme sale less the VAT on
  its margins): AED 50 M or more means 1 Jan 2027, otherwise 1 Jul 2027.

Penalties since 14 Apr 2026 (Cabinet Decision 129/2025):
- late filing: AED 1,000 (AED 2,000 for a repeat within 24 months);
- late payment: 14% a year, charged monthly (before, 2% and then 4% a month: [FTA account](#fta-account)).

## FTA account

The FTA may hold a refund until it finishes verification (Tax Procedures Law Art. 39(2)(d)).

Tax → **FTA account** settles what is filed (Decree-Law 8/2017 Art. 73-74; Tax Procedures Law Art. 9 and 38). Its
entries (`tax_account_entries`) seal the amount and the FTA reference with the company key. Kinds and dates stay readable,
like the tax calendar, with the days a return was settled or owed again and the last day a credit can be claimed: that is
what the daily reminders work from without the key, so their emails name the return and the dates, not the amount. For a VAT
group member's bad debt relief the same days tell whether the representative's return was settled on the day of the claim;
while a penalty on that return is open it counts as unsettled, and a payment made later changes nothing for an earlier day.

- **Filing a return** writes what it assessed: the approved payable (VAT box 14, Excise box 8, Corporate Tax payable),
  due on the return's due date. A payment date typed when marking it filed records its payment. A VAT return asking
  for its refund (box 15) records the amount available after settling earlier tax and penalties.
  No application is created if the full credit was used. Taking the filed mark back takes the assessment and that
  application out. Returns filed before the account existed are not in it:
  record a credit from one as a *credit from before the app*.
- **Credits.** A return with a negative payable, an overpayment, a disclosure in the company's favour and a credit from
  before the app are credits, usable until five years after the end of the period they arose in (Art. 74(3) as
  amended by Federal Decree-Law 16/2025): a credit of the quarter ending 31 March 2026 is usable on 31 March 2031 and
  lapsed on 1 April 2031 (a period ending 29 February runs to 28 February).
  Credits still held by the FTA whose five years ended before or during 2026 can be used or claimed up to
  31 December 2026 under the transitional provision (Federal Decree-Law 17/2025 Art. 3). If a credit arose
  during the final 90 days of its five years or later, the **refund application** has a separate deadline
  (Tax Procedures Law Art. 38(2)–(4)). Count one year from the day the credit arose from an FTA decision,
  or 90 days for other credits. The longer refund window does not extend offsets. Enter the actual date
  when bringing forward a late credit. The day you transfer the balance to Fiscenvo does not extend it.
- **The FTA's offsets.** The FTA uses credits against payable tax and penalties of the same tax (Art. 74(2)): the account
  offsets the oldest usable credit against the oldest liability as soon as both exist. An offset the FTA made against
  something outside the app is recorded as *credit used elsewhere*. Record entries in date order where
  possible. A refusal frees credit on the day of the decision. Backdating or removing an entry is refused
  if that leaves another offset or application unfunded.
- **Refunds.** A VAT201 Box 15 request reserves the remaining excess of that return. A separate
  application (VAT311) takes the amount from the oldest credits on the day it is made, so it no
  longer lapses; the FTA's decision gives back what it refused, on its credit's own clock; the refund received closes
  it (with its bank line, categorised to 2100); one paid in parts, once its last part is in. Money received before
  the decision is recorded caps it: a decision for less than was already paid out is refused (`422 amount:
  below_paid`), as it would give back as credit money already refunded. *Largest input tax* exports the period's
  purchases with the largest positive claims after attribution, residual allocation and bill adjustments,
  including releases on older bills. The representative’s schedule includes each authorised member’s purchases
  for its days in the group and the company ID (sealed CSV, XLSX, PDF).
- **Payments** are recorded on a return or a disclosure, or by categorising the bank line to 2100 (VAT), 2150 (Excise)
  or 2600 (Corporate Tax) with the return it pays (`tax_period`): resetting that line removes its payment. Payments above
  what is owed become a credit. A payment dated before the return was marked filed here counts from that filing (its
  own date still decides the late-payment estimate); a payment date typed when filing that is still to come records
  nothing. Penalties the FTA charged are recorded on the return they concern. The day a filed Excise return is fully
  paid is its TaxPaymentDate in the Excise FAF. A deleted payment stops counting immediately.
  Only legacy returns without an assessment use the date typed when filing.
- **Outstanding** is what was assessed and charged, less payments and offsets. A filed return still owing after its
  due date stays *overdue* on the tax calendar, with a notice, until paid.
- **Late payment (estimate).** 14% a year, charged monthly on what is unpaid: on the day after the due date and on the
  same day of each month after it, a month without that day on the 1st of the next (Cabinet Decision 40/2017 Table 1
  item 9 as amended by Cabinet Decision 129/2025 from 14 April 2026, with Cabinet Decision 49/2021; Corporate Tax:
  Cabinet Decision 75/2023). 100,000.00 due 28 January 2027: 1,166.67 on 29 January, then on 1 March and 29 March. A
  payment counts from the charge after it; charges are summed unrounded and the total rounded. Each charge follows
  the rule in force on its day (Cabinet Decision 129/2025 has no transitional provision): a VAT or Excise charge
  before 14 April 2026 is Cabinet Decision 49/2021's, 2% on the day after the due date and 4% on each monthly date
  from a month later (its 300% cap cannot be reached before then). 10,000 due 28 January 2026: 200 on 29 January, 400
  on 1 March and on 29 March, then 116.67 from 29 April. Tax due before 28 June 2021 (the 2017 schedule) has no
  estimate. The estimate is not part of what is outstanding; the FTA's own charge is recorded as a penalty.

Owners and admins record entries; every entry and removal is audited (`tax_account.entry_added`,
`tax_account.entry_removed`). What filing recorded, and a payment a bank line recorded, are not removed here.

## Voluntary disclosures

A filed return is corrected on EmaraTax by a voluntary disclosure (Tax Procedures Law Art. 10; Executive Regulation
Art. 10). Fiscenvo prepares it from what was filed: the return's approved figures, or the last submitted disclosure's,
are *previously declared*; the rows say what each box changes by; the corrected boxes, totals and payable follow.

- **Route.** Above AED 10,000 of tax difference a disclosure is *required*; with supplies moved between emirates (rows
  of distinct boxes 1a–1g, netted by box, up and down whose VAT nets to nil) too, whatever else changes, and with no difference but zero-rated
  or exempt supplies misreported (FTA Decision 8/2024), as a return's own corrections are routed; a difference in the
  company's favour makes it *optional*; up to AED 10,000 a later return may correct it instead, unless no return is
  left to take it (Art. 10(1)(b)(2): the VAT registration ended and its final return is filed, or was due, when the
  error was found; for Corporate Tax, a Tax Group's return covers the period the error was found in and no return of the
  company's own for a period before is still to be filed and not due; for VAT also when the company is in a VAT group and
  has no return of its own left), when it is *required* too. Submitted, it keeps the route it was approved with (test
  `a_grouped_companys_small_error_needs_a_disclosure`).
- **Tax Assessment.** For VAT, Excise and Corporate Tax including groups, a reduction submitted from
  10 November 2026 requires confirmation of any FTA Tax Assessment for that return and its Payable Tax.
  A reduction below that figure is refused (Federal Decree-Law 15/2026, amended Art. 10(3)).
  Consider applying for assessment review within 40 Business Days of notification (Art. 28).
  The audit penalty date is separate.
- **Deadline.** Count 20 Business Days from discovery (`aware_on`), skipping official holidays.
  A disclosure normally closes five years from the end of the relevant period, even when the 20 days
  would run later (Tax Procedures Law Art. 46(6)). Only record an earlier submission with its true day
  and FTA reference. A closed disclosure has no due notice. An approval covers the figures and the route they take,
  not the time limit: a disclosure approved in time and recorded later with an earlier submission day stays approved,
  and the limit is checked on that submission day (`409 disclosure_time_barred`).
- **Overclaimed refunds.** From 1 January 2026, if this error overstated a refund, select the affected
  application on the saved disclosure and review its deadline. The application must have drawn credit
  from this period. The exception lasts until the FTA decides it (Arts. 10(2) and 46(6)). For lapsed
  credits claimed under the 2026 transition, it also ends two years from the application (Federal
  Decree-Law 17/2025 Art. 3(2)). The ordinary deadline still applies if later. Tax Procedures Executive
  Regulation Art. 10(2) retains the correction rules for an error arising from a return.
- **Penalty.** By the rule in force on the day of the disclosure. From 14 April 2026 (and always for Corporate Tax,
  Cabinet Decision 75/2023): 1% of the Tax Difference for each month or part from the day after the return's due date
  to the disclosure (Cabinet Decision 40/2017 Table 1 item 11 as amended by Cabinet Decision 129/2025); 15% more when
  it follows an FTA audit notice (item 12). 10,001 on a return due 28 April 2026, disclosed 1 July: three months,
  300.03; 12,000 disclosed 20 August: four months, 480. A VAT or Excise disclosure submitted before 14 April 2026
  follows Cabinet Decision 49/2021 (items 11-12): 5%, 10%, 20%, 30% or 40% of the difference as it falls within the
  first, second, third or fourth year after the due date or later (on the anniversary still the year ending then);
  after an audit notice 50% and 4% for each month or part from the due date to the receipt of the tax assessment
  (item 12(2)(a); `assessment_on`, an estimate to the disclosure's day, `provisional`, until it is entered: 10,000 due
  28 January 2025, disclosed 10 February, assessed 10 April: 6,200). The form asks for that day after an audit notice
  and shows an estimate as such; an assessment received after the submission is recorded on the submitted
  disclosure (owners and admins): the estimate stays booked on the submission day, the rest of the penalty is booked
  the day it is recorded, as a change of estimate. 10,000 on a return due 28 April 2024:
  1,000 disclosed on 13 April 2026, 2,400 on 14 April. Disclosed on or before the return's due date, it corrects the
  return before it is due (item 10(3) of 2021, 10(1) of 2026), before the years counted from the due date begin:
  nothing under either rule without an audit notice. The fixed penalty for an incorrect return (item 10) is not
  estimated. A submission dated before 28 June 2021 (the 2017 schedule) is refused (`422 submitted_on:
  out_of_range`). Recording the submission shows the penalty for the day entered first (`GET …/disclosures/:id?submitted_on=`):
  an earlier day may fall under the earlier rule or other months, and that is what is booked.
- **Workflow.** Accountants prepare and change drafts; owners and admins approve and record the submission (EmaraTax
  reference and date): it is final from then on. *Approve* saves the form as shown first (an approved disclosure
  changed on screen goes back to draft) and then asks, so what is approved is what was on screen. An approval keeps
  the figures approved (before and after, the difference, the route, R&D credit later returns lose, loss transfers
  reduced): when another disclosure of the return submitted first moves them (it starts from that one's figures), the
  disclosure says so and is approved again before its submission is recorded, with or without the screen's revision.
  Every change names the version the screen shows ([API.md](API.md#revisions)): a save, an approval, a submission or
  an assessment day from a screen another member changed, approved again or assessed meanwhile is refused (`409
  disclosure_changed`) and the disclosure is shown as it is now, to review first; of two assessments recorded at once,
  the second is refused. Its tax is
  due 20 Business Days after the submission and goes into the [FTA account](#fta-account), where late payment then
  runs; a payment there is told apart from another disclosure of the period by its EmaraTax reference.
- **Books.** On its submission day the disclosure books the tax difference against the account it names (an expense
  account, or an asset account other than cash and bank, such as 1310 Input VAT suspended when it recovers deferred
  input tax; none when the books already hold the right figures, as after filing approved figures that differed from
  the books) with 2100, 2150 or 2600 (a Corporate Tax difference is added back for Corporate Tax on any expense account), and its penalty on **7370 Tax penalties** (a role account, added back as a fine for
  Corporate Tax). These entries are left out of the VAT accounts' reconciliation, as payments to the FTA are.
- **Before submission.** If a later return not filed yet corrects this period and box in the same direction, submission
  stops with `409 already_corrected`. Remove the draft correction first. (A row that takes a late sale off again lowers what
  the disclosure raises: it can stand there already.) For Corporate Tax this holds for any error of
  this period in a return not filed yet. The errors filed returns corrected stay there: the disclosure starts from the
  period with them, including the amounts and VAT of late invoices in their VAT boxes. It lists the corrections
  for VAT and Excise (`before.corrections_in_returns`), counts them for the AED 10,000 limit (`before.corrected_in_returns`)
  and, for Corporate Tax, hands on the losses those returns were already taxed on. Such a return cannot have its filed
  mark taken back (`409 return_disclosed`).
  Successive disclosures of one return are submitted in order: each starts from the one submitted before it, so none
  may be dated before it (on the same day, the one recorded first goes first, so one recorded earlier cannot follow it
  that day): `409 disclosure_order`.
- **Afterwards.** A later return cannot make the same correction again (another error of the box it can), and the FTA Audit File lists a
  VAT disclosure's rows (`OA`, `IA`) on its submission day, the Excise FAF an excise one's (imports with the purchases,
  releases and deductions with the supplies, as corrections of earlier months).
- **Export.** The previously declared and corrected figures, the reason, the dates and the penalty, as sealed JSON, CSV,
  XLSX or PDF ("Check a return file" reads them).

A Corporate Tax disclosure records the change to adjusted income **before** the general interest limitation
and loss relief in `taxable_income`. For omitted sales, add a separate `revenue` row for the change in gross
revenue. A cost-only change needs no revenue row. Small Business Relief is tested again against the corrected
revenue in this and later periods (MD 73/2023 Art. 2). A corrected AED 3,100,000 rules out relief even if the
return originally showed AED 2,900,000. The original approval and submission keep their figures. Later filed returns
that took the relief are listed (`relief_lost`): each needs its own disclosure, with a zero row if its own figures were
right.

The calculation reruns the interest cap (MD 126/2023 Arts. 8–10). An increase of AED 20m in income can raise
the limit from AED 12m to AED 15m and leave AED 5m of AED 20m interest to carry forward. A later filed year
keeps what it used. Check `ct_filed_return_interest_changed` if it used more than is now available.
A change to the carry or to revenue can be submitted even if tax payable stays the same.

An active Qualifying Free Zone Person needs a separate allocation between the 0% and 9% activities and a status
review. Correct those returns in EmaraTax with your adviser. A single income change cannot settle the tax
(CT Law Art. 3(2)). A return taxed under the ordinary rules after loss of status uses the ordinary calculation.
Each disclosure starts from the last submitted figures. For example, two successive reductions of AED 20,000
from AED 400,000 bring tax from AED 2,250 to AED 450 and then to zero.

The period's loss relief is worked out again as the return does it (CT Law Art. 37-39): a corrected loss is the
period's loss to carry forward, and losses brought in are used up to 75% of the corrected income. The disclosure shows
taxable income before losses, losses used, the loss of the period and the losses carried forward, before and after. A
change to the losses alone is submitted even with no tax difference: later periods are taxed on it. Later open
returns start from the corrected losses. A return approved or filed in between keeps the losses it used and passes the
rest on; when it used more than is now there, or less than it had to, the open return flags it
(`ct_filed_return_losses_changed`) for a disclosure of its own, which then starts from the losses that reach it now,
not those it carried in when filed. Losses given back keep the period they arose in; a return whose ownership
continuity failed passes none on, and one whose shareholder register fails from an earlier period's start passes on
none that arose in that period or before (`ct_result.continuity_cut`; the same for R&D credits). R&D tax credits follow the same path: a later return's disclosure uses the credits
an earlier disclosure left it, so the credit it used beyond them is paid
([CORPORATE-TAX.md](CORPORATE-TAX.md#rd-tax-credit)). A disclosure that leaves less of a loss transferred to another
company names that company (`transfers_reduced`) and is submitted though no tax changes: the other company's own
disclosure takes the reduction off what it received from that company (a row `losses_received`, negative, naming the
transferor in `company`; at most what is left of that transfer). So is one that changes
only the R&D credit carried forward or clawed back. Under Small Business Relief a
period still neither uses nor creates losses (Art.
21(2)(d)). A Tax Group's return is disclosed on the group's page the same way, member by member, with the members'
pre-grouping losses ([CORPORATE-TAX.md](CORPORATE-TAX.md#tax-groups)).

The corrected tax limits the foreign tax credit per source, then the R&D credits applied oldest first
(CT Law Arts. 44 and 47, Cabinet Decision 215/2025 Art. 6). Unused foreign tax credit lapses. Unused R&D credit
carries forward and cannot be refunded (Ministerial Decision 24/2026 Art. 2(2)). If R&D credits covered all
AED 11,250 of tax on AED 500,000 and the disclosure reduces income by AED 125,000, the payable stays at zero.
You can submit this change and the next open period receives the restored AED 11,250. Approved and filed returns
keep their original figures: a later one filed in between keeps the credit it used, and the restored credit passes
through it to the next open period (one it used that is no longer there is that return's own correction). The
corrected figures carry no EmaraTax tax summary (lines 1-26): the disclosure changes Taxable Income as one figure, and
the summary of the filed return is in *previously declared*.

## Registration thresholds

Qualifying turnover includes document charges and deducts allowances in AED (VAT Decree-Law Arts. 19, 20
and 39). If only part of a category counts, the adjustment follows that share by net value. Charges collected
for someone else are excluded.

A VAT group is one taxable person (Decree-Law Art. 14(4); Executive Regulation Art. 12): its representative's card and
notices count every member's supplies to outsiders and purchases from them in its days in the group, supplies between
members left out (test `registration_thresholds_count_the_whole_vat_group`). A member gets no conclusion of its own
(`registration.group: "member"`), nor the representative while a member's books cannot be read (`"unread"`: an owner of
every member, or each member's grant, reads them).

The Tax page compares the last 12 complete months with the VAT thresholds (Decree-Law 8/2017 Art. 13, 17, 19-22;
Executive Regulation Art. 7, 8 and 14; penalties: Cabinet Decision 40/2017 Table 1 items 3-4):

| Company | Test | Notice |
| ------- | ---- | ------ |
| Not registered | Taxable supplies of 12 months above AED 375,000.00 at the end of a month | `vat_registration_required`: apply within 30 days |
| Not registered | Taxable supplies and concerned imports expected in the next 30 days above AED 375,000.00 | `vat_registration_expected` |
| Not registered | Supplies or taxable expenses above AED 187,500.00 over the last 12 months or expected in the next 30 days | `vat_registration_voluntary` |
| Registered | Taxable supplies below AED 187,500.00 and taxable expenses not above it, over 12 consecutive months the books hold, with neither expected above it in the next 30 days at that month end | `vat_deregistration_due`: apply within 20 Business Days |

The forecast uses the first day the recorded supplies due within 30 days exceeded the threshold.
Sales (including drafts) and concerned imports count from the day first recorded. Zero-rated
bank income counts from categorisation. Goods under suspension count on release.
The clock keeps running after the supply date. **Company settings → Tax** lets you record earlier grounds,
such as a signed contract. Keep that date if a draft is later changed or removed. The earliest trigger sets
the 30-day deadline (Executive Regulation Art. 7(2),(5)). A deadline that falls on a weekend or an official holiday moves
to the next business day (Tax Procedures Law Art. 49).

Taxable supplies are the standard-rated, zero-rated, reverse-charge and margin-scheme lines of issued invoices (credit
notes netted, capital assets sold left out: Art. 20), zero-rated bank income net of refunds, and the services and goods received from abroad (reverse charge
and imports, Art. 19(2)), supplier credit notes netted; goods under a customs suspension count when released, not
when they arrive (Executive Regulation Art. 47(1)). A company not registered charges no VAT, so its sales carry `O`: they count, but for supplies
made outside the State and exempt ones. AED 375,000.00 exactly is not above the threshold; 375,000.01 is.

An Exempt Person of categories (f) to (i) (Corporate Tax Law Art. 4(3)) that has not recorded its application is
reminded to apply within 90 Business Days after the end of the Tax Period (FTA Decision 15/2026 Art. 2-3): the notice
`ct_exemption_apply_by` (for the Tax Period that ended last while those 90 Business Days run, else the current one) and
the check of the same name on the Corporate Tax return; recording the application day in the Corporate Tax profile
ends it.

## Deferring unverified input VAT

Settings → Tax → *Keep input VAT out of box 9 until the supplier and the supply are verified* (owners and admins,
off by default, kept in the settings' history). Under Art. 54 bis, the FTA may deny recovery if the buyer
should have known of tax evasion in the supply chain. The checks under Decision 13/2026 help prove otherwise
(VATP048, 11 November 2026). Missing evidence alone does not disallow the tax. This setting makes the return wait for checks
([SUPPLIERS.md](SUPPLIERS.md)):

- A purchase dated from 1 October 2026 that the decision wants checked (not under the AED 10,000 exception of Art. 6),
  with input tax on standard-rated lines, keeps that tax out of box 9 of its return while its supplier check or its
  supply check is missing: box 9's adjustment column takes it out, and the books move it from 1300 to 1310 Input VAT
  suspended on its tax point. Residual input tax on those lines ([partial exemption](#partial-exemption)) counts too:
  what the period's percentage recovers of it is kept out the same way, for a bill and a purchase paid when bought.
  VAT paid at customs on the same purchase remains outside this verification check.
- Complete the checks by the return's due date to recover the input VAT in that return. After a deferral, only
  the immediately following return can release it automatically, by that return's deadline and before filing
  (Decree-Law Art. 55(2), VATP017 p. 4). After both periods, every later return warns
  (`deferred_input_tax_expired`) and directs you to a voluntary disclosure for one of those returns. The amount stays
  suspended. Once dealt with (the disclosure submitted, with 1310 as the account it books against, or the input tax
  given up and 1310 written off by a journal), **Mark handled** on the warning, with how it was handled (accountants,
  `POST /expenses/:id/late-recovery { reason }`, audited `expense.late_recovery_handled`; also for a purchase in a
  filed period, as no figure changes), stops the warning; `DELETE` takes the mark back
  (`expense.late_recovery_reopened`).
- Filed deferrals and releases keep their recorded amounts and dates. A release recorded by any approved or filed return
  counts before the purchase's own return, when that one is filed later: it keeps the tax out whatever the setting or the
  checks say by then, so the tax is recovered once. A return approved recovering the tax leaves nothing for the next one
  to release. Turning off deferral or falling below the
  verification threshold releases an outstanding amount only within that same recovery window.
- What a [marketplace gives back of its fee](MARKETPLACES.md#fees-one-expense-input-vat-only-with-the-tax-invoice) is no
  longer deferred from the day of the credit (reason `credited` in `input_vat.changes`), so the release finds only the rest.
  It lowers what is held by the input tax the credit itself takes back.
- Switching it on or off is refused (`409 period_locked`) while that would move the input VAT of a purchase on a day of
  closed books. In a VAT group the representative's own closed days are checked, not the members'.
- A VAT group member's periods in the group follow the representative's setting and filed returns.
- A purchase's share of its tax year's [wash-up and actual-use adjustment](#partial-exemption) is input tax of that
  purchase: while the purchase is still deferred on the day the wash-up is reported, its share waits with it. The
  return reporting the wash-up leaves it out (`recovery.annual.deferred`, in box 9's adjustment), the return holding
  the purchase's release reports it (`recovery.released`), and the books keep it in 7260 until that day. A VAT group
  does the same by purchase (each member's share is posted on the release day). Only the supplier's part of the share
  waits: the part of a purchase's residual reverse-charge VAT is the buyer's own and is reported with the wash-up. A
  purchase whose own return recovers nothing of it (residual input tax at 0% that period) is still recorded as
  deferred, at nil (`input_vat.changes`, reason `deferred`, and `released` on its release), so its share of the
  wash-up waits for its checks once that return is filed. A group's last wash-up (the group ended) has no later
  group return: a share of it still deferred then is released by hand (a voluntary disclosure of the group's final
  return).
- A bill the [cash limit](#cash-payments) took at its tax point (to be paid in cash above AED 100,000) claims its
  input tax on the day it is paid another way: the deferral starts that day, the two returns that can release it are
  that one's and the next, and the bill is listed as unverified (`input_tax_supplier_unverified`) in the return of
  that day, which claims its input tax, not in its tax point's.
- Checks `input_tax_deferred` and `input_tax_released` list the purchases; the return shows the totals.

Nothing changes for a company that never switched it on. A check completed for a period whose books are closed but
whose VAT return is not filed moves that period's 1300/1310 entries: file the VAT return before closing (the
[close checklist](LEDGER.md#closing-a-period) lists unfiled returns).

## Tax archive

When a VAT or Excise return is marked filed or the books are closed, Fiscenvo saves a copy in
Files → **Tax archive**. Owners and admins with Tax access can open this managed folder. Retention
lasts at least seven years after the end of the latest version's UAE calendar year, as the records of a Corporate Tax
return are kept (Decree-Law 47/2022 Art. 56(1)). Extend this period where needed. The folder holds the
period's FTA Audit File with its `.seal`, the
return's sealed files (JSON; for VAT also CSV and XLSX) and the audit trail from the period's start (FTA Requirements
Document 3.1.3). When a closing spans more than five years, the folder covers the whole interval and holds a
separate audit file and seal for each consecutive period of up to five years. A large audit trail continues in numbered CSV files, oldest entries first. Keep the first file and
all its parts together. Each has a separate seal that **Check a return file** can verify. A filled [EmaraTax offline template](#emaratax-offline-template) is kept there too, each time one is
made. A VAT group's period a member joined or left within (a day the FTA set) has an audit file for each part of
the same membership (`<TRN>_FAF_<from>_<to>`), the member's own return one of its own days; a part that cannot be made
leaves the return's files and the audit trail archived all the same (the notice below names it). When the archive of a
filed return or of closed books was not written (the server stopped, a disk was full), the next `POST /automation/run`
of an owner or admin writes it (`tax_archive`), one per run, the oldest first, and tries again after a day if that
failed. Until then the notice `archive_missing` names the period. The return's own files hold the approved figures
whenever they are made. The audit file is of the books as they are then: closed books do not change, while a filed period
still takes payments, bank lines, salaries and journals without VAT until its books are closed. When the books give other
figures than the approved return (one filed over changed books), the notice `archive_differs` says so. Archiving again adds
versions; nothing is deleted. The folder of a return whose filed mark was taken back is renamed *… (taken back <date>)*
and keeps its files; the return filed again gets a folder of its own. Tax → Archive lists them; *Archive again* on a filed
return makes them for one filed before the archive existed ([FILES.md](FILES.md#tax-archive)). A company with real
estate keeps VAT records 15 years. Lengthen the folder's retention for those records.
Use the **Managed** folder. Earlier archives remain accessible in Files. Check their retention
and access and use **Archive again** to put a new copy in the managed archive.

## Corporate Tax filing pack

| Line | Source |
| ---- | ------ |
| Revenue | Issued invoices minus credit notes in the financial year (AED, net of VAT). |
| Expenses | All expenses in the year (net). |
| Non-recoverable VAT | VAT you paid but cannot recover: it is a cost. |
| Accounting profit | Revenue − expenses − non-recoverable VAT. *Simplified: no depreciation, accruals or payroll; replace it with your IFRS figure via the adjustments.* |
| Entertainment add-back | 50% of entertainment costs (Art. 32), editable. |
| Exempt income, other add-backs and deductions | Manual. |
| Tax losses used | Manual, capped at 75% of taxable income. |
| Taxable income × rate | 0% up to AED 375,000, 9% above. |
| Small Business Relief | Offered when revenue ≤ AED 3 M and the period ends by **31 Dec 2029** (Ministerial Decision 131/2026). Not for Qualifying Free Zone Persons or members of multinational groups. |

Federal Decree-Law 32/2021 on Commercial Companies, Art. 27, requires every mainland LLC and joint stock company to have its accounts audited annually regardless of the tax thresholds.

For Corporate Tax, audited financial statements are needed when revenue exceeds AED 50 M, for a Qualifying Free Zone Person, and for
every Tax Group from 2025 (MD 84/2025; the check `ct_audit_required`). The return also shows its figures as EmaraTax
lays them out, the accounting schedule and the tax summary lines 1-26 in whole dirhams
([CORPORATE-TAX.md](CORPORATE-TAX.md#the-return-as-emaratax-shows-it)); your adviser still reviews them.
