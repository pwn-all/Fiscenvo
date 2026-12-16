<div align="center">

**English** · [Русский](README.ru.md) · [العربية](README.ar.md)

<img src="web/static/icon.svg" width="88" height="88" alt="Fiscenvo logo">

# Fiscenvo

**Open-source accounting, tax compliance and CRM for UAE businesses, ready for the e-invoicing mandate.**

PINT AE e-invoices validated against the official rules · per-company encryption with member-held keys ·
English & Arabic (interface also in Russian, Chinese, Hindi, Spanish) · installable on phone, tablet and desktop

[![CI](https://github.com/pwn-all/Fiscenvo/actions/workflows/ci.yml/badge.svg)](https://github.com/pwn-all/Fiscenvo/actions/workflows/ci.yml)
[![License: AGPL v3](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)
[![PINT AE 1.0.5](https://img.shields.io/badge/PINT%20AE-1.0.5-0e7c66.svg)](docs/E-INVOICING.md)
[![Rust](https://img.shields.io/badge/server-Rust-orange.svg)](backend)
[![SvelteKit](https://img.shields.io/badge/web-SvelteKit%20PWA-ff3e00.svg)](web)

[Features](#features) · [Quick start](#quick-start) · [Security](#security) · [E-invoicing](#uae-e-invoicing) ·
[Architecture](#architecture) · [Roadmap](#roadmap) · [Contributing](#contributing) · [Disclaimer](#disclaimer)

</div>

---

> [!IMPORTANT]
> UAE e-invoicing becomes mandatory on **1 January 2027** for businesses with revenue of AED 50 M or
> more, and on **1 July 2027** for everyone else, who must appoint an Accredited Service Provider by
> 31 March 2027. Fiscenvo generates the required PINT AE documents and connects to an ASP of
> your choice. [Details →](docs/E-INVOICING.md)

## Why

UAE businesses pay per tier, per user and now per e-invoice for tools that host their data abroad,
handle Arabic badly or are not ready for the mandate ([market research](docs/MARKET-RESEARCH.md)).
Fiscenvo takes the other path. The table also shows where established products are ahead:

|  | Fiscenvo | Zoho Books | QuickBooks | Xero | Odoo | Wafeq |
| --- | :---: | :---: | :---: | :---: | :---: | :---: |
| Open source, self-hostable | ✅ AGPL | – | – | – | Community¹ | – |
| On the market since | 2026 (1.0.1-beta) | 2011 | 2000 | 2006 | 2005 | 2019 |
| FTA tax accounting software register² | – | Expired (Nov 2026) | – | ✅ to Mar 2027 | Expired (Jun 2025) | Expired (Aug 2026) |
| E-invoicing (PINT AE) | Any ASP, no markup³ | Own ASP, packs from AED 41 per 100 | Via Fonoa | Via Casim, in plan | Not for the UAE yet⁴ | Own ASP, in plan |
| Arabic UI + bilingual invoices | ✅ | ✅ | UI ✅, invoices ? | English UI, invoices ? | ✅ | ✅ |
| Where data is hosted | Where you choose | UAE?⁵ | AWS, region ? | US (AWS)⁵ | India or KSA⁵ | KSA |
| Users and currencies | Unlimited | By plan | By plan | Currencies on Premium only | Per user | Unlimited⁶ |
| Live UAE bank feeds | Through a separate bridge⁷ | Direct feeds + aggregator | 5 major UAE banks | 2 direct + partner | Enterprise; UAE ? | 1 direct |
| Apps and integrations | 20 plugins, Zapier, Make | 175 for Books (2,000+ all of Zoho) | 750+ | 1,000+ | 120k+ listings⁸ | 21 |
| Payment providers | 17, incl. N-Genius, Telr, Tap, Tabby, Tamara | PayTabs, Stripe, PayPal; Telr add-on | ? | PayTabs (its plugin) | Paymob, Stripe, Adyen | Stripe |
| Corporate Tax | ✅ groups, transfer pricing, QFZP | Return figures | – | – | CT report | Taxable income report |
| Point of sale | ✅ offline, terminals, printers | Zoho POS (separate) | Apps only | Apps only | ✅ offline | – |
| Sales orders, delivery notes, deposits | ✅ partial deliveries, deposits | Orders Professional+; challans | Orders Plus+; packing slips | Quotes, packing slips, prepayments | ✅ Sales + Inventory | Delivery notes Plus+; no orders |
| Batches, expiry, serials, bins, landed costs | ✅ all | Elite+¹⁰; landed cost Professional+ | Basic FIFO (Plus+) | Apps only | ✅ Inventory | Basic (Premium+) |
| Time and attendance → payroll | ✅ clock-in, schedules, leave, overtime | Zoho Payroll or People (separate) | Timesheets; no UAE payroll | Projects add-on; payroll apps | Attendance (Community); payroll Enterprise | Payroll Premium+; no attendance |
| HR records with expiring documents, recruitment | ✅ incl. careers page | Zoho People, Recruit (separate) | Basic employee profile | Apps only | ✅ Employees, Recruitment | Basic records |
| Documents, e-signature, document requests | ✅ simple e-signature | Folders; Zoho Sign Premium+ | E-signature Plus+ | Folders | Enterprise (Documents, Sign) | Attachments only |
| Custom fields, no-code automation | ✅ | Fields Standard+; workflows Professional+ | Workflows Advanced only | – | Rules (Community); Studio Enterprise | Fields Plus+; approvals Premium+ |
| Supplier portal, bank payment files | ✅ pain.001 or CSV | Portal Premium+; BillPay add-on | Bill Pay US only | Generic CSV; no portal | PO portal; ISO 20022 Enterprise | – |
| Post-dated cheques, cheque printing | ✅ register, PDC accounts, UAE leaves | No PDC (add-ons); printing US and Canada only | ? | – | Check printing; PDC via apps | ? |
| FTA Audit File (FAF) | ✅ VAT and excise | ✅ VAT and excise | ? | ✅ | ? | ? |
| Per-company encryption, device-bound sessions | ✅⁹ | – | – | – | – | – |

<sub>✅ yes · – not offered or not found in official documentation · ? could not verify. Checked on
11–12 December 2026 against vendor pages, help centres, app stores, the FTA register and the MoF ASP list (the
two registers again on 15 December 2026); sources in [docs/MARKET-RESEARCH.md](docs/MARKET-RESEARCH.md).<br>
¹ LGPL-3; full accounting and the UAE reports are Enterprise-only.<br>
² Status on the register on the check date. Fiscenvo is new and not accredited yet; its official signed releases
are prepared for accreditation ([RELEASES.md](docs/RELEASES.md)).<br>
³ PINT AE checked against the official Schematron in CI, handed to the ASP you contract through a
vendor-neutral bridge; you pay the ASP directly. Native adapters for A-Cube and Flick Network; any other ASP through the bridge.<br>
⁴ Odoo 19 has a PINT AE module, but Peppol stays hidden for UAE companies.<br>
⁵ Zoho opened UAE data centres in January 2026 but does not say Books runs there; Xero's statement is on an
older GDPR page; Odoo's Middle East region runs in India and Saudi Arabia.<br>
⁶ Wafeq's pricing page says unlimited; one of its blog posts lists 2 and 5 users on the lower plans.<br>
⁷ Statement files (CSV, MT940, CAMT.053) are built in; live feeds need a bank bridge deployed separately,
with its adapters distributed under their own terms.<br>
⁸ Every version of a module counts separately.<br>
⁹ Not yet independently audited.<br>
¹⁰ Zoho's help adds that batches, serials and bins need a paid Zoho Inventory organisation.</sub>

**Scope.** Fiscenvo covers invoicing and e-invoicing, VAT and Corporate Tax, the books, bank, payroll, time
and attendance, HR and recruitment, purchasing, projects and a CRM with AI outreach, for small and medium
businesses. It is not an ERP: there is no manufacturing. That connects through the API, MCP and webhooks.

## Features

**Invoicing and VAT**

- Tax invoices and credit notes with gapless numbering per company and document type.
- A draft → issued workflow. Issued documents are immutable, with frozen seller and buyer snapshots.
- Correct UAE VAT: standard 5%, zero-rated, exempt (with FTA reason codes), out of scope, and domestic
  reverse charge. `Decimal` arithmetic with per-line and per-category rounding.
- Foreign-currency invoices with AED tax totals and an exchange rate of up to 6 decimals.
- **Exchange rates** filled in for the document's date: the Central Bank of the UAE's rate on tax documents,
  as VAT law requires (Decree-Law 8/2017 Art. 69), with its source recorded; the ECB, Open Exchange Rates,
  ExchangeRate-API, Fixer or currencylayer for bank accounts and projects ([details](docs/FX-RATES.md)).
- **Exchange differences** on payments, including online receipts and refunds, at the settlement day's rate, credit applied
  across rates, period-end revaluation of open invoices, bills and foreign-currency balances reversed the next day, an
  exchange differences report and the general ledger in the document's currency
  ([details](docs/FX-RATES.md#exchange-differences)).
- Line discounts, goods vs services, HS codes, units, purchase-order and buyer references.
- Transaction types: free zone, deemed supply, summary (one calendar month), continuous supply (period, billing
  frequency IBT-008, contract reference and value), e-commerce, export.
- Partial payments, receivables, overdue tracking, a 12-month revenue chart.
- Credit notes applied to an open invoice or refunded to the customer; supplier credit notes reverse
  the purchase.
- Debit notes on sales and purchases: the additional tax invoice the VAT law asks for when the tax on
  an invoice goes up, referencing the original ([details](docs/E-INVOICING.md#debit-notes)).
- A VAT 201 helper for output-tax boxes for any period.
- A print-ready **bilingual A4 tax invoice** ("Tax Invoice / فاتورة ضريبية") with your logo.

**UAE e-invoicing**

- **PINT AE 1.0.5 / UBL 2.1** XML for invoices and credit notes, checked by the official
  OpenPeppol Schematron and the OASIS XSD in CI. The previous release, 1.0.4, is kept as **legacy** for providers
  that still validate it: chosen per company in Settings, each document keeps the release it was issued under
  ([PINT AE versions](docs/E-INVOICING.md#pint-ae-versions)).
- A pre-issue compliance check that points at the exact field to fix.
- An ASP connector: a built-in sandbox, native adapters for A-Cube and Flick Network (accredited ASPs with
  public APIs), plus a [vendor-neutral HTTP bridge](docs/E-INVOICING.md#bridge-protocol-http-provider)
  with idempotent retries. Optionally (owner's choice) Flick's signed and A-Cube's status webhooks are applied
  at once: the server only learns which document changed and asks the provider itself. With A-Cube, the
  company's registration there (status, the registry data A-Cube holds, Peppol capabilities) is shown and its
  capabilities can be published again.
- **Transmission on record**: e-invoices are sent as they are issued, queued and sent again while the provider
  does not answer, and checked until they are delivered to the buyer and reported to the FTA (two separate
  tracks). Refused versions can be corrected under the same number. One-step credit and reissue is available
  for accepted invoices without sales order or fixed asset links. Each live version’s exact XML is kept
  alongside the provider's answers, including immediate refusals
  ([details](docs/E-INVOICING.md#transmission)).
- **Sales to consumers (B2C)**, outside e-invoicing: simplified tax invoices that are numbered and counted in
  the VAT return but never sent to the ASP ([details](docs/E-INVOICING.md#sales-to-consumers-b2c)).
- **Profit margin scheme, disclosed agent billing and self-billing**: VAT on the margin of second-hand goods
  with no VAT shown, invoices issued for a principal (its TRN as Principal ID, kept out of your sales and VAT),
  and tax invoices raised as the buyer under a recorded agreement (with its end and scope) and booked as purchases
  ([details](docs/E-INVOICING.md#profit-margin-scheme)).
- **Self-billed by your customers**: a tax invoice or credit note a customer raises for you arrives as an e-invoice
  and is booked as your sale (never sent twice, never a purchase), checked against the agreement on the customer
  ([details](docs/E-INVOICING.md#self-billed-by-your-customers)).
- **Discounts and charges on the whole invoice** (a percentage or an amount, in its VAT category; fees collected for
  others such as the Tourism Dirham kept out of revenue), **supporting documents embedded** in the e-invoice, **one
  credit note for several invoices**, final invoices that reference their advance invoices, batch numbers, the paid
  amount of sales paid at the till, and e-invoices dated the day they are issued
  ([details](docs/E-INVOICING.md#discounts-and-charges-on-the-whole-document)).
- **Buyers not on Peppol and abroad**: a customer's e-invoicing status (with a participant lookup through your
  ASP) sends the e-invoice to its TIN or to the MoF predefined endpoints, with its TIN or its tax number abroad as
  buyer identifier; deliver-to addresses for e-commerce, exports and triangular sales; free-zone beneficiaries
  ([details](docs/E-INVOICING.md#buyers-not-on-peppol-and-buyers-abroad)).
- **Deemed supplies** (gifts, private use) reported to endpoint 9900000097 with only their VAT booked; the UAE
  payment means list; and a CI matrix that checks every combination of transaction types and tax categories the
  pre-issue check accepts against the official Schematron ([details](docs/E-INVOICING.md#deemed-supplies)).
- **Your phase and deadlines**: the go-live date follows the revenue of your last financial year in the books (or
  as entered), with government, consumer-only, voluntary and pilot cases and a readiness checklist; every
  e-invoice gets its deadline (14 days, 14 business days if not registered), with a worklist of late documents
  and the penalties at stake under Cabinet Decision 173/2026; the ASP appointment and go-live dates of your phase
  are reminded on the dashboard and by email 90, 30 and 7 days before
  ([details](docs/E-INVOICING.md#your-phase-and-go-live)).
- **Excluded transactions** (MD 197/2026: within your VAT group until 2028, exempt financial services, airline
  and sovereign cases) are not sent unless you choose to, and changes of registered data get their FTA and ASP
  deadlines ([details](docs/E-INVOICING.md#excluded-transactions-and-vat-groups)).

**Purchases, VAT returns and Corporate Tax**

- **Expenses** with the correct input-VAT treatment: standard, zero, exempt, out of scope, reverse charge
  and imports. Blocked input tax (entertainment, private vehicles, employee benefits without an exception of
  Art. 53(1)(c)) defaults to 0% recoverable.
- **Bills with lines**: one supplier invoice mixing standard, zero-rated, exempt and reverse-charge lines, each in
  its own VAT return box, FTA Audit File line and ledger account (custom accounts too); purchase orders bill line by
  line. A tax invoice received late is recovered in the period it arrived ([details](docs/PURCHASING.md#lines)).
- **Bills stay open until paid**: due dates from each supplier's payment terms, overdue bills, part payments by
  hand, by bank lines or in payment batches, supplier credit notes and advances applied to a bill, and the cash
  basis recognising each payment line by line ([details](docs/PURCHASING.md#bills-and-payments)).
- **Input VAT that follows the payments**: six months after the due date or on a supplier's bad-debt notice, a bill
  gives back the VAT recovered on its unpaid share, including apportioned VAT. Payment restores that credit.
  From 1 January 2027 a supply of more than AED 100,000 paid in cash recovers none. The app tracks the
  AED 1,000,000 limit over 12 months and reports how each purchase was paid. The VAT return also flags input VAT without its tax
  invoice on file, typed in instead of the supplier's e-invoice, or without the documents of a reverse charge or an
  import ([details](docs/TAX-FILING.md#unpaid-bills-and-cash-payments)).
- **Imported goods by customs treatment**: VAT declared in the return (reverse charge), paid at customs, or
  suspended in a customs warehouse, transit or a designated zone until the goods are released into the UAE
  ([details](docs/TAX-FILING.md#imported-goods)).
  The import VAT base includes duties and Excise separately from the supplier price.
- **Partial exemption** for companies with exempt supplies: each purchase says what it is used for, the VAT return
  computes the recovery percentage per period and the yearly correction (Executive Regulation Art. 55), and an
  FTA-approved percentage can replace it ([details](docs/TAX-FILING.md#partial-exemption)).
- **VAT groups and special periods**: the representative company of the VAT group prepares a single VAT return and a
  single FTA Audit File from the books of all its member companies. Sales between the member companies are outside the
  scope of VAT and stay out of e-invoicing until 2028. Companies can join later, and a member can join or leave on a
  day the FTA sets within a period (its own return takes the rest); the representative's input VAT deferral setting
  applies to every member. Input VAT used for both kinds of supply is recovered at the group's percentage, and once a
  group return is approved each member's own books and bills follow it. VAT periods assigned by the FTA (first, final
  and annual) are
  supported, and a shorter tax year gets a proportional actual-use threshold. E-commerce supplies above AED 100
  million are reported per emirate of receipt. Members with other owners can grant the representative a revocable
  access for the group return, so it is prepared without every owner signed in
  ([details](docs/TAX-FILING.md#vat-groups)).
- **Receipt scanning on the device.** A photo of a receipt fills the expense form: supplier, TRN, date, number,
  net amount, VAT, category and VAT treatment, with 5% and net + VAT = total checks.
  - Open-source OCR (Tesseract.js) runs in the browser, plus Chrome's built-in AI when it is available.
  - Nothing is uploaded and no API key is needed; it works offline after the first use.
  - Cloud AI (Claude, ChatGPT, Grok, Gemini, Qwen or DeepSeek) is optional.
- **Purchase orders** emailed to suppliers, partial receipts into stock, and several bills per order, each checked
  line by line against what was ordered or received and the order's prices (two- or three-way matching with
  tolerances); a bill beyond them is held from payment until an admin releases it. Supplier e-invoices are matched
  to open orders line by line. Each bill clears only the stock quantities it covers. When the supplier invoices an order in full before delivery, its goods can still be
  received as they arrive ([details](docs/PURCHASING.md)).
  Changes to a matched bill can require fresh approval before payment in a batch.
- **Supplier portal**: one encrypted link per supplier to acknowledge or reject its orders, follow its bills
  and payments, read remittance advice and send its invoice (PDF or PINT AE XML) into your purchases inbox for
  approval ([details](docs/SUPPLIERS.md)).
  Bill history shows both the original amount and the outstanding balance.
- **Supplier checks before input tax (FTA Decision 13/2026)**: each supplier's address with its emirate, the offices you deal with (purchases keep the address they were dealt with), its licence and representative; which purchases need checks (AED 10,000, 100,000 and 375,000), a step-by-step supplier check valid for 12 months with its evidence files, the supply checks on each purchase, the documented policy, a sealed register for an audit, and a VAT return warning with the input tax at risk. Owners and admins are reminded 30 days before a supplier check expires ([details](docs/SUPPLIERS.md#verification-before-input-tax-is-deducted)).
- **Paying suppliers**: due bills in a payment batch, exported as an ISO 20022 **pain.001** file or a CSV in
  your bank's layout, a second approval above an amount the owner sets, remittance advice by email, and the
  bills paid when the bank line is reconciled. Unused supplier credit carries forward. Cheque batches support
  up to 50 bills per supplier ([details](docs/SUPPLIERS.md#paying-suppliers)).
- **Paying through your bank**: where the bank connection makes payments and the owner allows it, an approved
  batch is sent to the bank from the app (sandbox or live shown before confirming; one instruction per transfer,
  never paid twice), the bank's statuses come back on the batch and its bills, and a rejected payment reopens its
  bills; utility bills (the amount due checked with the biller) are paid the same way after approval
  ([details](docs/BANK-PAYMENTS.md)).
- **Approvals** (optional): expenses, sales invoices, credit notes, purchase orders and manual journals wait for an
  admin or the owner other than the maker (accountants always, admins above an amount set per kind). An invoice
  gets its number when approved, a journal posts when approved, and until approved an expense stays out of the VAT
  return, the books and Corporate Tax ([details](docs/PURCHASING.md#approvals)).
- **Recurring bills and journals**: rent, subscriptions and accruals made each period; a bill waits as an expected
  bill, out of the books, until the supplier's invoice or e-invoice replaces it; a journal can be reversed on the
  1st of the next month ([details](docs/PURCHASING.md#recurring-bills)).
- **Bills by email**: a mailbox for bills whose PDFs land in the document inbox and whose e-invoice XML lands among
  the incoming e-invoices, with the sender, an allow-list of senders, and PDFs with active content refused
  ([details](docs/PURCHASING.md#bills-by-email)).
- **Employee expense claims**: staff photograph out-of-pocket receipts on their phone and submit a claim;
  an admin or the owner reviews that submission, confirming any repeated supplier document, before approving it or
  rejects the claim. Input tax recovery requires supporting evidence.
  Receipts can record reverse charge on imported services or goods. Reimbursements stay outside the WPS file
  ([details](docs/EXPENSE-CLAIMS.md)).
- A **document inbox**: upload photos (straight from the phone camera) or PDFs of receipts and supplier
  invoices. Photos are read on the device, or by your AI provider. You review them and save them as
  expenses, with the original attached.
- **Files** for the company's documents: folders limited to an area or to named people, versions, tags,
  search, links to customers, invoices, expenses, employees, projects, deals and contracts (shown on the
  record), retention per folder (5, 7, 10 or 15 years) that blocks deletion, encrypted share links with
  expiry and password, simple e-signature requests with a signed copy and audit trail, qualified signatures
  with UAE PASS for PDFs (the company's own UAE PASS client), and document requests with deadlines and reminders
  ([details](docs/FILES.md)).
  Signature requests name the reviewed version. Rejected uploads leave the document request open.
- A **VAT 201 return prefilled** in EmaraTax box order (1a–14), with adjustments, automatic data checks and an
  **accountant checklist**. "Request review" emails the team asking them to confirm everything is in place;
  approval freezes a snapshot; *Mark as filed* locks the period, serialised with every write into it. Excel (XLSX),
  XML, JSON and CSV exports, sealed against changes.
  - Boxes 2, 6 and 7 as EmaraTax shows them: tourist refunds for scheme retailers, customs' import figure beside
    the imports recorded, and box 7 as a net amount and VAT proposed from the difference.
  - **EmaraTax's offline template, filled for you**: upload the blank VAT 201 template downloaded from EmaraTax and
    get it back with every box of the approved return and the refund and profit margin scheme answers, ready to upload
    to EmaraTax; a copy is kept in the tax archive. Every input tax adjustment goes in box 9, as on EmaraTax, which has
    none in box 10 ([details](docs/TAX-FILING.md#emaratax-offline-template)).
  - Corrections of earlier returns routed as the law says: above AED 10,000, or with no tax difference (supplies
    moved between emirates, zero-rated or exempt supplies misreported), approval is refused in favour of a voluntary
    disclosure.
  - **Reconciliation with the books**: the VAT accounts against boxes 12 and 13, split into entered figures and
    timing; income booked by manual journals is flagged.
  - Due dates skip weekends and the official UAE holidays, with announced dates corrected per company.
  - **Output VAT rules the law sets**: bad debts written off after six months with a bilingual notice to the
    customer, their VAT relieved in the emirate's box 1 and due again when paid; domestic reverse-charge sales issued
    only with the buyer's declarations and a verified TRN; exports with their evidence and 90-day deadline (and the
    excise deduction per export); the margin scheme's purchases, stock book and purchase invoice; designated zones
    and tourist tax-free tags; all in **VAT registers** ([details](docs/TAX-FILING.md#bad-debt-relief)).
- A **Corporate Tax computation** built on the ledger ([rules and sources](docs/CORPORATE-TAX.md)):
  - Accrual or cash basis per return. Prepayments are deducted over the period they cover (accrual) or when
    paid (cash, revenue up to AED 3M). A change of basis reconciles amounts already counted and still pending.
  - Add-backs derived from expense tags: client entertainment 50% (staff 100% deductible), fines,
    donations, private use, connected persons.
  - A loss pool replayed across Tax Periods: mandatory use, 75% cap, ownership-continuity test of each loss and
    R&D credit from the period it arose in, from the shareholder register.
  - Small Business Relief: checks this and every earlier period, the exclusions and the window to
    31 Dec 2029, and shows the tax without the relief for comparison.
  - The 0%/9% bands, a first Tax Period of 6–18 months and transitions to a new financial year
    that preserve filed dates. Natural persons above AED 1M use calendar years from 2024.
  - **Tax Groups**: a parent and its 95% subsidiaries computed as one return, intra-group trade
    removed, one 0% band, group and pre-grouping losses, with a per-member breakdown; a filed group return keeps
    what it carried forward, so no loss is dropped however old, and is corrected by a voluntary disclosure that works the
    group's and each member's pre-grouping losses out again. The parent company keeps the group and its filed returns
    (in its backups), every other member only its own part; a member's own returns skip its group years and carry out only its pre-grouping losses
    (the parent takes the group's when it ends). **Tax Losses moved between group companies**
    (Art. 38) into both returns, used within the receiver's 75% cap.
    Group calculations allocate interest to members, eliminate unrealised stock margins and count
    shared R&D staff once per cost contribution arrangement.
  - **Transfer pricing disclosure**: tag related parties and connected persons (a connected person tested with
    its related parties), aggregate their transactions by type and see whether the AED 40M / 4M / 500K schedules
    are required; record the TP method and arm's length value per row (upward adjustments taxed, downward ones once
    the FTA approved them); listed and regulated companies pay connected persons without the market value limit
    (Art. 36(6)); master file and local file test (MD 97/2023) with the local file export; CSV, XLSX, PDF.
  - **Qualifying Free Zone Persons**: revenue classified by rule or per document, the de minimis test
    (5% / AED 5M; within it, the 9% tax, interest limits and tax loss relief apply to taxable operations), Qualifying IP by the nexus fraction, the
    yearly confirmations, and the loss of the status for the failing period and the next four. The **Free Zone
    schedule** of the return: revenue from Free Zone Persons, employees in a Free Zone, costs, outsourcing
    providers, EBITDA and salaries per emirate; a Designated Zone distributor's agreed-upon procedures date,
    reminder and evidence file (FTA Decision 6/2026).
  - **Exempt Persons**: the exemption's category, approval and date stop the computation and list what is still
    due; **interest limitation** in full (Schedule 19: adjusted EBITDA, the higher of AED 12M and 30%, ten years of
    carry-forward, oldest first) and the related-party add-back.
  - **Participation exemption** register (Art. 23: each dividend or gain exempt or the failed condition shown),
    the **foreign tax credit per source**, and the first-period **realisation basis** election.
    Later changes require exceptional FTA approval.
  - **UAE R&D tax credit** (Cabinet Decision 215/2025, Ministerial Decision 24/2026): projects pre-approved by the
    Emirates Research and Development Council; for each project, the qualifying spend, with the hours logged and the
    purchases tagged to it as a starting point; at least AED 500,000 per project; staff costs counted at 130%; rates
    of 15%, 35% and 50% by spend and R&D staff (at most AED 2M a year). The credit reduces the tax after the foreign
    tax credit; unused credit is carried forward and the oldest is used first, also in Tax Groups. It is not available
    with Small Business Relief, and the credits used must be repaid if, within five years of a claim, the company
    applies Small Business Relief, becomes a Qualifying Free Zone Person or stops being taxable.
  - **The return as EmaraTax shows it**: the accounting schedule (profit or loss, other comprehensive income,
    financial position, average employees, EBITDA, audit) and the tax summary lines 1–26 in whole dirhams, also for a
    Tax Group's aggregated statements; Excel and PDF, sealed; a warning when audited statements are required (MD
    84/2025).
- **After filing**: an **FTA account** with what each return owes, payments (recorded or from the bank line), the
  late-payment penalty estimate (14% a year, monthly; the earlier 2% and 4% a month before 14 April 2026, as for a
  disclosure's penalty), and separate deadlines for using credits and applying for refunds, including
  the 2026 transition. Credits first settle older tax and penalties. **Voluntary disclosures** start from the last declared figures and include recalculated Corporate Tax
  credits, the 20-business-day deadline, the penalty and sealed exports. Earlier Corporate Tax and Excise returns
  can be corrected up to AED 10,000. The **tax archive** keeps each filed period's audit file and return files
  ([details](docs/TAX-FILING.md#fta-account)).
  A disclosure checks the five-year limit and the exception for a pending overclaimed refund.
  Tax Groups can add a subsidiary from its approved joining date and keep earlier losses separate.
- **Compliance monitors**: the VAT registration and deregistration thresholds over 12 months, the Exempt Person's
  application date, and an optional hold on input VAT until the supplier and the supply are verified (FTA Decision
  13/2026).
- A **period-close checklist** (bank lines, drafts, approvals, payroll, clearing balances, stock, revaluation, returns)
  with own tasks and a sign-off before the books are closed; a reconciled purchase reversed and entered again keeps its
  bank match; a configuration readiness view against the FTA's requirements.
- **Email reminders** before VAT, Excise and CT deadlines, for returns filed but unpaid and credits about to lapse,
  plus notices for e-invoicing and VAT-refund deadlines.
- An **automatic EmaraTax submission bridge** for FTA-approved integrators. There is no public FTA API, so the
  default is a guided manual filing ([why](docs/TAX-FILING.md)).
- An optional **AI assistant (Claude, ChatGPT, Grok, Gemini, Qwen or DeepSeek)** with your own API key and explicit consent: it reads
  receipts and reviews returns before approval.
- A **chat agent** (the button at the bottom of every page) that answers questions about your data and does
  routine work: drafts invoices, adds customers and expenses, records payments and creates payment links.
  It never issues, deletes or files anything; that stays a human click. Chats are private to each user,
  encrypted, and deleted 90 days after the last message.
- **Economy models by default** (Claude Haiku, GPT Luna, Grok 4.3, Gemini Flash-Lite, Qwen Flash, DeepSeek Flash) so the AI bill stays small; stronger models
  are one click away in Settings, with their price per million tokens and a cost warning.

**Sales**

- A **product and service catalogue** with stock, moving-average cost and cost of sales. Items can be
  **added with AI** from text, a photo, a PDF or a price list ([details](docs/ITEMS.md)).
- **Price lists** per customer and register: a markup or markdown of the catalogue price, item prices by quantity,
  valid between dates; quotes, orders, invoices and the till take the customer's price
  ([details](docs/ITEMS.md#price-lists)).
- **Inventory across warehouses and shops**: stock per location, transfers with goods in transit, stock
  counts shared between counters with variances posted on approval, reorder points that turn into purchase orders
  to the preferred supplier, and a stock valuation by location as at any date (CSV, XLSX, PDF)
  ([details](docs/ITEMS.md#locations)).
- **Batches with expiry dates, serial numbers and bins**: first expiry first out, expiry alerts and report,
  unique and traceable serials, GS1 DataMatrix scanning in the forms and at the point of sale; **kits** sold as
  one line, **assembly and disassembly** orders with labour, **landed costs** (freight, duty, insurance,
  clearing) shared by quantity, value or weight, and optional **average cost per location** (IAS 2)
  ([details](docs/ITEMS.md#batches-serials-and-bins)).
- A **point of sale** for shops and counters, full screen on a tablet, phone or desktop: category tiles,
  barcode scanners and the camera, VAT-inclusive prices, discounts within a cashier limit, cash with change,
  card (through a terminal plugin or recorded by hand) and split payments, other currencies at the Central
  Bank rate and foreign cash with change in dirhams, **offline sales** queued encrypted on the device in the
  register's own receipt series, refunds as credit notes, registers that each sell from their own stock
  location, register sessions with cash in/out, the count at
  closing (over/short to the ledger) and a Z report per currency. The till prints a numbered 80 mm receipt
  in English and Arabic with the applicable commercial or tax title, through the
  dialog or straight to an ESC/POS printer (with the cash drawer), and a **cashier** role that sees no books
  ([details](docs/POS.md)).
- **Loyalty points** at the till: earned, spent as a tender, expiring and taken back on refunds, their value a
  liability in deferred revenue. Receipts and register reports show points separately. Each card on a split
  sale gets its own share of a refund
  ([details](docs/POS.md#loyalty-points)).
  Each award keeps its expiry terms. Points can be spent or refunded only in AED.
- **Quotes** (converted to invoices in one click), **recurring invoices** with automatic issuing and
  sending, **email** with a PDF copy and the PINT AE XML attached, **zero-knowledge share links**, and automatic
  **payment reminders** ([details](docs/SALES.md)).
- **Subscriptions** on recurring invoices: plan changes prorated by days as an invoice or a credit note,
  cancellations, and MRR, ARR, new, expansion, contraction and churn by month, also in the customer portal
  ([details](docs/SALES.md#subscriptions)).
  Recurring revenue ends with the last service period.
- **Proforma invoices** from quotes and sales orders, printed, emailed or shared by a link of their own, and the
  **UAE Dirham sign** in place of "AED" in the app and on PDFs as an option ([details](docs/SALES-ORDERS.md#proforma-invoices)).
- **Receipt and payment vouchers** (RV and PV, each number given once, in English and Arabic with the amount in words,
  listed in the customer portal) and the **total in words** in English and Arabic on invoices, credit and debit notes,
  quotes and orders ([details](docs/SALES.md#vouchers)).
- **Sales orders, delivery notes and deposits**: quote → order → partial deliveries → partial invoices, stock
  reserved by open orders and moved once at delivery (batches first expiry first out, serial numbers and bins
  named on the note, kits issued as their components, returns restoring each delivery's composition), signed proof of
  delivery (photo or drawn signature),
  the 14-day VAT invoice deadline of delivered goods in the bell and reports (Decree-Law Art. 25, 67), and
  deposits as tax invoices for advances held in customer advances and deducted on the final invoice
  ([details](docs/SALES-ORDERS.md)).
- **Progress billing and retention** for contracting: cumulative progress certificates, approved variations,
  advance recovery by percent, retention withheld with VAT now or invoiced with VAT when released (Decree-Law Art.
  26), release schedules, write-offs, a retention report with reminders, and retention on subcontractors' bills
  ([details](docs/SALES-ORDERS.md#progress-billing-certificates)).
- A **customer portal**: one private, encrypted link per customer with every issued invoice and credit
  note, quotes to accept or decline, a statement of account, PDF downloads and online payment; English
  and Arabic, revocable, with an expiry ([details](docs/PORTAL.md)).
- **Getting paid**: statements of account for customers and suppliers (the activity of a period or the open
  items, per currency, a bilingual PDF, Excel or CSV), emailed one by one, in bulk or every month; aged
  receivables and payables on any day with the documents behind each figure, reconciled with the ledger;
  customer credit limits and credit hold (warn or refuse, an owner's override with a reason); payment reminders
  in levels before and after the due date, one letter per customer, with pauses and escalation; sending on
  WhatsApp, and scheduled reminders and statements as approved templates from the company's own WhatsApp Business
  number to customers who agreed; open invoices and bills at a cut-over imported from a spreadsheet
  ([details](docs/STATEMENTS.md)).
  A credit check uses today’s balance and includes the unbilled share when reopening an order.
- **Direct debits** through the company's bank connection: customers' mandates registered with their banks, and
  invoices collected in one payment or in instalments as often as the mandate allows after the approval rule, sent by an owner or admin
  after confirming the specific instalment, amount and sandbox or live mode. A paid debit is recorded on the invoice, a debit
  returned unpaid lets the payment reminders go on ([details](docs/DIRECT-DEBITS.md)).
- **Projects and time tracking**: hourly, per-member or fixed-fee projects, a timer that keeps running
  on the server, a weekly timesheet, expenses tagged to projects, one-click invoicing of unbilled work
  and project profitability with budget burn ([details](docs/PROJECTS.md)).
  Time keeps its recorded rates and expenses are billed by project and purchase line.

**Accounting, bank and payroll**

- [Fixed asset classes and IFRS 16 leases](docs/LEDGER.md), [stock write-downs and lead-time reorders](docs/ITEMS.md),
  and [excise deductions traced to duty paid](docs/EXCISE.md).
- A **double-entry ledger** derived from your documents ([details](docs/LEDGER.md)):
  - chart of accounts and journals;
  - prepaid expenses, accruals and deferred revenue by service period;
  - fixed assets with depreciation;
  - profit and loss, a classified balance sheet, cash flows (indirect method) and changes in equity under IFRS for
    SMEs or IFRS 18, the trial balance and the general ledger, on the accrual or cash basis: by month, quarter or year
    or beside earlier periods with the change, every amount opening its ledger, as PDF, Excel or CSV.
- **Budgets** by account and month, drafted from last year's figures, with budget against actual
  by month, quarter or year to date ([details](docs/BUDGETS.md)).
- **Tracking dimensions**: up to four of your own (branch, cost centre, department) on invoice, purchase, journal,
  bank and payroll lines, with defaults from items, customers, suppliers, employees and shops, lines shared by
  percent (rent 60/40 between two branches), required where you choose; the P&L, trial balance and balance sheet
  for one value or with a column per value that adds up to the company, budgets per value and custom reports by
  dimension. Each invoice line can post to an income account of its own, from the item's sales account
  ([details](docs/DIMENSIONS.md)).
- **Custom reports**: your own tables and charts from invoices, expenses, payments, customers, ledger
  postings, VAT lines or time, with relative periods, grouping and totals, exported to CSV, Excel and PDF.
  **Management packs** email them with the P&L, balance sheet, cash flow, aged receivables and VAT
  summary on a weekly, monthly, quarterly or yearly schedule ([details](docs/REPORTS.md)).
- A **13-week cash-flow forecast** from today's cash and bank: open invoices (optionally as late as each customer
  pays) and bills, recurring documents, payroll, tax due, loan instalments and cheques, with what-if items, scenarios
  and a low-balance alert; nothing is booked ([details](docs/REPORTS.md#cash-flow-forecast)).
- **Custom fields** on customers, items, invoices, quotes and sales orders, delivery notes, purchases, supplier
  profiles, projects, deals, employees (Payroll and People) and files
  (text, number, date, yes/no, choices, links, email, web address; required, defaults, English and Arabic
  labels), in forms, lists, exports and imports, reports, the API and the assistant, encrypted with the
  record; printed on the PDF on request. **Automation rules**: "when an invoice is paid / overdue, a quote
  is accepted, goods are delivered, a batch or an employee's visa is about to expire, leave is requested, a deal
  moves… and the conditions hold, then email, notify, create a task, set a field or
  call a webhook", with a run log, a dry run and loop and flood guards ([details](docs/CUSTOMIZATION.md)).
- **Group consolidation** of your companies: profit and loss, balance sheet and trial balance with the trade between
  them eliminated by TRN. Intercompany balances and documents are reconciled; a sale to another member can become a
  draft purchase in that member's inbox; and the margin on stock sold between members is deferred until the goods are
  resold outside the group ([details](docs/CONSOLIDATION.md)).
- **Bank** ([details](docs/BANK.md)):
  - statement import from CSV, MT940, CAMT.053, OFX or QIF. Preview column mappings and amounts before importing.
    Live bank feeds use a separately deployed bank bridge ([details](docs/BANK-CONNECTORS.md));
  - **Verify with your bank**: a supplier's or an employee's UAE IBAN checked through the bank connection (whether it
    has an account and whose it is), kept as evidence for the supplier checks; a mismatch warns on the supplier's
    purchases and before the WPS file, and never blocks anything
    ([details](docs/BANK-CONNECTORS.md#iban-verification-verify_iban));
  - **virtual accounts**: a customer's own IBAN at your bank, opened on request through the bank bridge, printed on
    its invoices (e-invoices included) and statements; automatic matching checks the customer and leaves conflicting
    references for manual review. The bank's statement is kept as evidence ([details](docs/VIRTUAL-ACCOUNTS.md));
  - **bank notifications**: when the bank announces a credit or a debit, a new bank line appears before the next
    statement sync; it stays marked until the statement's own line is paired with it by the bank's reference and the
    amount, so nothing is counted twice ([details](docs/BANK-CONNECTORS.md#bank-notifications));
  - **credit card accounts** on a liability ledger code, reconciled like bank lines and paid from the bank;
  - **payment provider accounts** for Stripe, payment plugins and the till's card terminal: card payments booked
    there from a switch date, Stripe's balance read as their statement, fees booked as purchases (reverse charge for
    Stripe) and payouts matched as transfers;
  - provider **disputes** and their fees booked through the clearing account (a Stripe chargeback reopens the invoice
    it took back, a dispute won pays it again), Stripe's balance compared with the
    books on the same day (also in the month-end check), a **payout CSV** for payment plugins that report their
    settlements, and the letter-of-credit margin a bank uses at settlement, deducted from the margin held for that
    letter of credit;
  - **recorded payments** matched to their statement lines, cheques received into undeposited funds deposited together;
  - **cheque register**: post-dated cheques received and issued (PDC receivable 1120, PDC payable 2060), schedules of
    cheques for rent and instalments, deposits, clearing by the bank line that carries the cheque number (never before
    the cheque date), bounces with replacements, partial payment by the bank, maturity and stale-cheque reminders and a
    maturity calendar; **cheque books** with printing on the bank leaf (date boxes, amount in words in English or
    Arabic, A/C Payee Only, calibration print) and supplier payment batches paid by cheque
    ([details](docs/BANK.md#cheques));
  - reconciliation suggestions, one-click payment recording, AI categorisation and bulk acceptance; **find and match**
    across all open documents with a difference written off (bank charges, no VAT effect), **split lines**, and money
    back on supplier credit notes;
  - **rules** with conditions on text and amount ranges, account scope, priority, splits by percent or amount, and a
    dry run on the last 90 days;
  - **cash floats** (petty cash per keeper or branch) with entries by hand, top-ups from the bank, purchases paid from
    them and cash counts posting over or short;
  - **reconciliation statements** tying the bank to the ledger (outstanding entries, unmatched lines), signed off and
    locked, as PDF or Excel;
  - **bank facilities** ([details](docs/FACILITIES.md)): loans with amortisation schedules, monthly interest accrual,
    repayments split in date order (the schedule's split for its instalment, the bank statement's interest for anything else),
    current principal and direct payments in the bill currency.
    Letters of credit with margins, trust receipts paying the
    supplier's bill; guarantees issued and received with commission, release and invocation; credit-line use, expiry
    reminders and a commitments report.
- **Payroll** ([details](docs/PAYROLL.md)):
  - salary days counted once across the regular run and final settlement.
  - employees and monthly runs; a new employee's pay asked in the same flow as their HR profile (or marked not on
    payroll), and nobody missing pay is skipped or paid zero: the run names them and the bell tells who sets pay;
  - **WPS salary files (SIF)**;
  - end-of-service gratuity (Art. 51), with ledger postings;
  - pensions of UAE and GCC nationals (the General Pension and Social Security Authority, with rates by the date the
    person was first insured; the Abu Dhabi Pension Fund; the GCC extension) with the monthly contributions
    schedule, and the AED 6,000 minimum wage for UAE nationals;
  - deductions by type within the Labour Law's limits, and employee loans and salary advances recovered with the
    employee's consent;
  - final settlement (gratuity, unused leave, notice pay, the ticket home, loans) with its own WPS file and a
    settlement statement for the employee's signature, and the experience certificate;
  - a WPS payday calendar with the 85% rule and reminders, and WPS transfers and returned salaries matched on the
    bank statement;
  - with the bank connected through the bank bridge: the WPS file of an approved monthly payroll goes to the bank
    once, after a confirmation that says whether it is the bank's test environment or a live bank, and its processing
    is followed; the WPS calendar shows the employer's WPS status at MOHRE; the workers the ministry lists are
    compared with the employees;
  - bilingual salary slips (downloaded, emailed as encrypted links, in employee self-service) and salary
    certificates that employees ask for;
  - provisions for leave salary and air tickets, and unused leave paid in cash during the service;
  - gratuity and annual leave of part-time workers in proportion to their contracted hours, and DIFC DEWS or the
    alternative end-of-service savings scheme instead of gratuity;
  - categories and fines of the Involuntary Loss of Employment insurance (ILOE).
- **Time and attendance** ([details](docs/ATTENDANCE.md)):
  - every break kept in shift corrections, with removed shifts in the history.
  - work schedules and a calendar of UAE public holidays, days off, short days and Ramadan hours;
  - Islamic public holidays suggested for any year from the Umm al-Qura calendar, with their Hijri dates;
  - one-tap clocking for staff, with corrections and leave approved by a manager;
  - leave balances and overtime (night, rest day, public holiday) under the UAE Labour Law;
  - approved monthly timesheets that suggest overtime and unpaid days to the payroll run, with CSV and
    Excel reports.
- **People (HR) and recruitment** ([details](docs/PEOPLE.md)):
  - employee profiles and an org chart, kept apart from pay (HR can work without seeing salaries);
  - UAE documents (passport, residence visa, Emirates ID, work permit, insurance) with expiry reminders in
    the bell and by email;
  - employee self-service, onboarding and offboarding checklists and assigned assets;
  - the employees without an unemployment insurance (ILOE) policy, and an Emiratisation tracker (MoHRE targets, the
    Emiratis who count and the contribution for those missing);
  - job positions, a public careers page with a sealed apply form, an applicant pipeline with interviews,
    hiring into a profile, and automatic deletion of rejected applicants (UAE PDPL).
- **Incoming supplier e-invoices** ([details](docs/INBOUND.md)):
  - received e-invoices fetched from your ASP (A-Cube, Flick or the bridge), stored once each;
  - UBL / PINT AE import with arithmetic and buyer checks (a failed one is booked only with a reason) and
    duplicate detection;
  - converted line by line, each line in the VAT box of its category, with the recipient's VAT on reverse-charge
    lines and the received date deciding the VAT period; lines are matched to your items by GTIN or supplier item
    code and bill that item's purchase order line;
  - a **sealed inbox** for providers that the server cannot read until a member opens it.

**AI everywhere, with full control**

- **AI is optional and switched on per company** by an owner or admin, who takes responsibility for it.
  Where it is off, nothing reaches an AI model and no AI app or token can open the company.
- An **MCP server** with OAuth 2.1 and API tokens, so **ChatGPT, Claude, Grok and Gemini CLI** can work in the app with
  read, write or full scope ([connection guides](docs/INTEGRATIONS.md)). A connection holds the keys of the
  companies it was granted only, so it cannot open any other company, even of the same person.
- Critical actions (issue, send, delete, approve) ask for confirmation in the in-app chat. The autonomy
  level is a setting.
- **Voice control** in the assistant: speak, hear the answer, or use the hands-free conversation mode.
  Speech recognition runs on OpenAI, xAI or Google, with the browser as a fallback ([details](docs/VOICE.md)).
- **The assistant in Telegram and WhatsApp** (optional, per company): text or voice notes, Confirm buttons
  for critical actions, one chat per company. It lets the server open a linked company's key without a
  signed-in member, so read [the trade-off](docs/MESSENGERS.md#security-trade-off) first.

**CRM and AI outreach**

- A **CRM** with a customer timeline (notes, calls, meetings and every quote, invoice and payment), deals
  on a pipeline with your own stages (Kanban, also right-to-left), and tasks due on a day or at a time
  ("call back in 5 hours") with an email reminder when they come due ([details](docs/CRM.md)).
  Create a linked quote or draft invoice in the saved deal's currency.
- A **notification bell** next to your avatar: your tasks due now and later today (done or snooze in one
  tap), licence renewal, low stock and tax deadlines, the most urgent first, with a toast and an optional
  browser alert when a task comes due ([details](docs/CRM.md#notification-bell)).
- **Move your CRM in** from Salesforce, HubSpot, Zoho CRM, Pipedrive, Dynamics 365, Freshsales, Bitrix24 or
  Kommo: export files with ready presets, or a direct connection with a token (Salesforce through your own
  app); companies, people, deals, notes and tasks keep their links, stages and owners are matched, and a
  second run brings only what is new ([details](docs/CRM-IMPORT.md)).
  Each source account has its own import history.
  Choose the Salesforce currency for opportunities that arrive without a currency code.
- **Contracts** on customers and suppliers, encrypted, with terms read by AI on request, linked to
  invoices and expenses, and expiry and notice reminders.
- **"What was this payment for?"** in one click: a bank response pack with the invoice, the contract,
  the customer's details and a cover letter in English and Arabic that distinguishes receipts,
  applied credit and cheque returns.
- **AI campaigns** with a goal (collect overdue payments, book meetings, renew contracts, qualify leads):
  the assistant writes from your books, reads the replies through your mailbox and understands paid,
  promised, meeting, not interested or opt-out, then moves the deal or sets a task. Every message waits
  for approval unless you allow it to act within limits ([details](docs/OUTREACH.md)).
- **AI phone calls** through Twilio with OpenAI Realtime, Gemini Live or Grok Voice: the assistant says it is an AI,
  uses the facts in your books, records promises to pay and emails a payment link; transcripts are
  encrypted. Calling hours, a do-not-call list and attempt limits follow UAE telemarketing rules. Try it
  first as a test call in the browser ([details](docs/CALLS.md)).

**Integrations**

- **Service accounts in the panel**: owners and admins connect the company's own Twilio account (caller
  numbers, calling hours, longest call), Telegram bot and WhatsApp number, OAuth apps for moving and bank
  bridge in Settings → Services, with a connection test where the provider has one. Secrets are
  write-only; the server's environment stays the default for companies that set nothing
  ([what stays on the server](docs/OPERATIONS.md#set-in-the-panel-vs-set-on-the-server)).
- **Move from Zoho Books, QuickBooks Online, Xero** (sign in with OAuth) **or Tally** (XML) at a cut-over
  date: opening balances, customers, items, open documents with their original numbers and an archive
  of settled ones ([details](docs/MIGRATION.md)).
  Each company has one cut-over date and a retry skips the existing opening.
- **Webhooks** for Zapier, Make, n8n or your own systems: signed events (invoice issued or paid, payment,
  expense, filing, bank import and more) with retries ([details](docs/WEBHOOKS.md)).
- **Zapier and Make apps**: instant triggers (invoice issued or paid, new customer, new expense) and actions
  (create a customer, an invoice draft or an expense), connected with an API token and installed privately
  from this repository ([details](docs/ZAPIER-MAKE.md)).
- **Plugins**: signed WebAssembly packages that add a payment provider, a tax-filing integrator, buttons,
  dashboard widgets, assistant tools or background jobs, in a sandbox with one permission per box, owner
  consent for critical ones, an internet allow-list and a kill switch ([details](docs/PLUGINS.md)). A payment
  provider whose checkout expires within minutes works **on demand**: the invoice carries a lasting Fiscenvo
  pay link, and each click opens a fresh checkout for the amount due then, captured before it is recorded.
- **Card payments through N-Genius and Telr**: payment plugins for *Pay online* on an invoice; the payment is
  recorded once the provider reports it paid ([N-Genius](docs/plugins/ngenius.md), [Telr](docs/plugins/telr.md)).
- **Adyen card terminals at the till**: a plugin that sends the amount to an Adyen payment terminal through
  Adyen's cloud Terminal API, follows the payment until it is approved, declined or cancelled, and refunds
  approved payments to the card that paid; a cashier can use it ([details](docs/plugins/adyen-terminal.md)).
- **Buy now, pay later with Tabby and Tamara**: instalment plugins on a lasting pay link; each click opens a
  fresh checkout for the amount due and the payment is recorded once captured ([Tabby](docs/plugins/tabby.md),
  [Tamara](docs/plugins/tamara.md)).
- **PayTabs, Ziina and PayPal payments**: the same *Pay online* button through a PayTabs (UAE) invoice link, a
  Ziina payment page (cards, Apple Pay, Google Pay) or a PayPal invoice link for invoices in USD, EUR, GBP and
  other PayPal currencies ([PayTabs](docs/plugins/paytabs.md), [Ziina](docs/plugins/ziina.md),
  [PayPal](docs/plugins/paypal.md)).
- **Mamo Pay and MyFatoorah payment links**: payment plugins for *Pay online* on an invoice; the link stays
  valid for days and the payment is recorded once the provider reports it paid
  ([Mamo Pay](docs/plugins/mamo.md), [MyFatoorah](docs/plugins/myfatoorah.md)).
- **Card payments through Paymob, noon payments and Paymennt**: more payment plugins for *Pay online*, each
  a payment link the provider hosts ([Paymob](docs/plugins/paymob.md), [noon payments](docs/plugins/noonpay.md),
  [Paymennt](docs/plugins/paymennt.md)).
- **Tap, Adyen Pay by Link, Checkout.com and Amazon Payment Services**: payment links for *Pay online* that
  stay valid for weeks, and a credit note can refund the payment to the card that paid
  ([Tap](docs/plugins/tap.md), [Adyen Pay by Link](docs/plugins/adyen-paybylink.md),
  [Checkout.com](docs/plugins/checkoutcom.md), [Amazon Payment Services](docs/plugins/aps.md)).
- Interrupted store syncs resume with the existing drafts and retry unfinished review tasks.
- **Shopify and Amazon.ae** plugins: paid or shipped orders become draft invoices once each, with the 5%
  VAT taken out of VAT-inclusive prices exactly as the invoice computes it; refunds and cancellations
  become draft credit notes; one Shopify package for every shop, named at install
  ([Shopify](docs/plugins/shopify.md), [Amazon.ae](docs/plugins/amazon.md)).
- **WooCommerce** plugin ([Fiscenvo Sync for WooCommerce](docs/plugins/woocommerce.md)): paid orders of a store
  on its own domain become draft invoices once each, refunds draft credit notes, through a read-only REST API
  key; the store's site is named at install.
- **Marketplace settlements from noon, Amazon.ae and others**: import a settlement or statement report
  (CSV, tab-separated or Excel) with column mapping and presets. Each month's sales become a summary
  simplified tax invoice and the refunds a credit note. The fees become an expense whose input VAT is
  recovered only with the marketplace's tax invoice. The payout is suggested in bank reconciliation.
  Everything runs through a clearing account. A report is booked once, overlapping periods are flagged,
  and next to the Amazon.ae plugin only fees and payouts are booked ([details](docs/MARKETPLACES.md)).
  Fee credits use the original expense and its VAT recovery.
- **A practice view** for accountants: every client company with its VAT and Corporate Tax deadlines,
  filing status, receivables, approvals and drafts on one page, plus the next excise return, the WPS
  payday and a GPSSA date, and a work board of those jobs.
- **Registers, review, AML and sanctions**: registers of beneficial owners and of partners or shareholders
  (Cabinet Decision 109/2023) with owner details, dated exports and Corporate Tax loss continuity (Art. 39). A review queue for
  records made by API tokens or members below accountant; an optional AML profile for dealers in precious
  metals and stones and for real-estate brokers (AED 55,000 cash threshold, linked payments, cases); and
  local sanctions screening against a list the company loads ([details](docs/COMPLIANCE.md#registers-review-aml-sanctions-and-uae-pass)).
- Ownership registers preserve current entries and keep history for at least five years after dissolution or liquidation.
- AML cases support legal holds and five-year retention from the latest relevant event.
- **Payroll from another system**: import a payroll register (CSV or Excel) into a payroll run, the WPS
  file and the books ([details](docs/PAYROLL.md)).
- **FTA Audit File (FAF)** for a period, reconciled with the VAT return and the trial balance, read
  back against the FTA format with every problem shown, with the tax agent and customs permit numbers.
  VAT recovery follows each return’s percentage. The Excise file links each release to its payment.
  An optional companion file holds the master files (suppliers, customers and products with their IDs and locations) and traces every listing row to its document and ledger entries. ([details](docs/FAF.md)).
  The tax archive splits long closures into consecutive files and keeps the full audit trail in sealed parts.
- **Official signed releases and a user and auditor manual**: the version, commit and "official" or
  "community build" show in Settings, `/api/health`, PDFs and the FAF; releases are signed keylessly
  (Sigstore) and can be verified ([releases](docs/RELEASES.md), [manual](docs/manual/en.md),
  [hosting in the UAE](docs/HOSTING.md)).
- **One-file download for Windows, macOS and Linux**: Fiscenvo on your own computer with its own
  PostgreSQL, on this computer only unless you open it to your network (https with the install's own
  certificate) or to the internet behind your https tunnel ([download and run](#download-and-run)).
- **UAE Excise Tax** for importers, producers, stockpilers and designated-zone warehouse keepers: excise goods with
  the 2026 rates (sugar bands for sweetened drinks, minimum prices for tobacco), duty-suspended designated zones,
  imports, production, releases and deductions read from stock, the monthly EX200 return with its
  EX201/EX202A/EX202B/EX203 lines, ledger postings, digital tax stamp records with a release rule, and the Excise FAF
  with the FTA's transfer references, the stock held at registration, foreign-currency purchases and a read-back
  check. Box 5 is filled from an EX203D stockpiling schedule worked out from the stock history. A drink is taxed at a
  lower sugar band only with a laboratory report accepted by the FTA, kept in Files. Releases follow the movement
  date and destination. Paid duty follows the goods through transfers and returns, with the supporting supplier
  declaration version retained ([details](docs/EXCISE.md)).

**Payments**

- **Online card payments through Stripe**: one click creates a payment link for the amount due (card,
  Apple Pay, Google Pay), printed on the invoice as *Pay online*. Payments are recorded automatically,
  without webhooks: the app checks Stripe when invoices are opened. A link accepts one payment and is
  switched off when a manual payment (for example a bank transfer) changes the amount due. A credit note
  can refund an online payment back to the card it came from, through Stripe or the payment plugin that
  took it; the refund is recorded once the provider confirms it.

**Data management**

- A **mandatory 30-day trash** for customers, drafts, expenses and documents: restore anytime, purged
  automatically. An expense that was already in the books is voided instead and kept with its history,
  as UAE record keeping requires.
- **Full backup and restore:** every module and file of a company as AES-256 encrypted zip parts of the
  size you choose (100 MB to 1 GB, opened by 7-Zip, WinZip or Keka with your backup password), with a
  manifest of SHA-256 checksums and an HMAC; restore checks every part and file, then brings everything
  back into a new company with the same numbers, books and VAT figures ([details](docs/BACKUP.md)).
- **Import/export:** CSV exports, and import of customers and expenses from **Zoho Books, QuickBooks, Xero**
  or any spreadsheet, with column mapping and a dry run.

**Company setup and teams**

- A step-by-step company wizard: legal identity, licence authority, TRN/TIN, corporate tax TRN, LEI
  (checksum **and** live GLEIF lookup), D-U-N-S, address with emirate, bank (IBAN check), logo and
  branding.
- Roles: owner, admin, accountant, viewer, cashier (point of sale only), employee (own expense claims only).
  Invite by link; revoke instantly.
- **Access per area**: owners and admins narrow one member's access to each of 17 areas (sales, bank,
  payroll, tax…) to view only or no access, never above the role. Enforced on the server for the app, API
  tokens, AI connectors and the assistant; audited ([details](docs/SECURITY-MODEL.md#access-per-area)).
- **Your own mail server**: owners and admins can send the company's mail through its SMTP server, with
  TLS required and the password encrypted with the company key.
- **Passkeys** (Face ID, Touch ID, security keys) that also unlock your encryption keys through the WebAuthn
  PRF extension, plus email verification ([details](docs/PASSKEYS.md)).
- An **audit trail** of every sensitive action, filtered by dates, member, action and record, paged and exported as a
  sealed file, with the **amendments of a period** across records; posting actions write their entry in the same
  transaction. A purchase keeps **every version of its file** with its SHA-256, and multi-page paper documents are
  photographed page by page into one ordered PDF. A **History** on every accounting record and tax setting:
  who changed what and when, with the values before and after, encrypted like the record. The same history covers supplier profiles (bank details included, with an email to the owners and admins when they change), employees' pay, bank rules, approval thresholds, recurring invoices and purchase orders. A filed VAT
  period is locked, and the books can be **closed up to a date** (reopened only by the owner, with a reason);
  corrections go through credit notes and journal reversals ([details](docs/LEDGER.md#amendments)).
- **Tamper-evident records**: the audit trail and every posted document (issued invoices and credit notes, journals, purchases, filed returns) are linked by SHA-256 hash chains. **Integrity of the records** names the first entry deleted, edited or put back from an older copy outside the app, and the chains' last entries go into every sealed return file, the FAF summary and the backup, where a later check finds them again ([details](docs/SECURITY-MODEL.md#other-controls)).
- **Auditors for a time**: invite your external auditor or an FTA auditor who reads every area, the audit trail and the integrity check and changes nothing, each read in the audit trail; any membership can end on a date, after which the company key is replaced ([details](docs/SECURITY-MODEL.md#roles)).
- **Signed return files**: every return file, audit trail export and FAF seal also carries an Ed25519 signature that anyone checks offline with the installation's public key (`fiscenvo verify-seal`); a filing plugin's "filed" waits for an owner's confirmation, and the AI tax review says how many documents it saw ([details](docs/TAX-FILING.md#return-files)).
- A purchase whose supplier and document number are already recorded is refused unless confirmed, and an
  edit of an expense, customer or item that someone else changed meanwhile is refused instead of overwriting it.
  Tax returns, voluntary disclosures and Tax Groups go further: a save, approval, submission or filing is refused
  once the document or the figures on screen changed since, so nothing is approved or filed unseen ([details](docs/API.md#revisions)).
- Passwords of at least 12 characters; common and sequential ones are refused, and none of the last five can be reused.

**Experience**

- A soft, modern PWA: installable, with a bento dashboard (receivable, revenue vs expenses, receivables by
  age, VAT estimate, deadlines, recent activity), pill navigation, and a phone layout with quick actions and a
  bottom tab bar. Light and dark themes that follow the device (or a choice kept per browser), smooth page
  transitions and animated figures that turn off when the system asks for reduced motion.
- Full **Arabic RTL** interface and English, switchable at any time; the interface is also in **Russian, Chinese, Hindi and Spanish** (tax-return labels and printed documents stay in English and Arabic, as the FTA uses them).
- No business data is ever cached on the device.

## Screenshots

<p align="center">
  <img src="docs/screenshots/dashboard.png" width="64%" alt="Dashboard on desktop">
  <img src="docs/screenshots/mobile-invoice.png" width="24%" alt="Invoice on a phone (Arabic)">
</p>
<p align="center">
  <img src="docs/screenshots/vat201.png" width="64%" alt="VAT 201 return prefilled, with checklist and approval">
  <img src="docs/screenshots/mobile-documents-ar.png" width="24%" alt="Document inbox on a phone (Arabic)">
</p>
<p align="center">
  <img src="docs/screenshots/wizard.png" width="44%" alt="Company setup wizard">
  <img src="docs/screenshots/invoice-print.png" width="44%" alt="Bilingual tax invoice">
</p>
<p align="center">
  <img src="docs/screenshots/import-mapping.png" width="64%" alt="Import from Zoho Books CSV with column mapping">
</p>

## Download and run

Fiscenvo also runs on your own computer, without Docker or a server: download the file for your system
from the [releases](https://github.com/pwn-all/Fiscenvo/releases) (Windows, macOS Apple silicon or Intel,
Linux x86_64 or ARM64), unpack it and double-click `fiscenvo`. It brings its own PostgreSQL and opens in your
browser at `http://localhost:<port>`; close the window or press Ctrl+C to stop it. The current release,
`1.0.1-beta`, is a beta.

- The programs are not code-signed by Apple or Microsoft yet: on macOS choose **Open Anyway** in System
  Settings → Privacy & Security, on Windows **More info → Run anyway**. Check the download against the signed
  checksums first ([how](docs/RELEASES.md#downloads)).
- Only this computer can open it, until you choose otherwise in Settings → Preferences → **Who can open
  Fiscenvo**: other devices on your network (https with the install's own certificate) or the internet at your
  own domain (behind your https tunnel or proxy).
- Your data stays in your user's app-data folder. **Backups are yours to make**: copy that folder while
  Fiscenvo is stopped and download a backup of each company (Settings → Import / Export)
  ([details](docs/OPERATIONS.md#local-mode)).

## Quick start

Requires Docker with Compose.

```bash
git clone https://github.com/pwn-all/Fiscenvo.git
cd Fiscenvo
cp .env.example .env            # set POSTGRES_PASSWORD
docker compose up -d --build
```

Open **http://localhost:8080**, create your account and follow the company wizard.

> [!WARNING]
> At the end of the wizard you get a **recovery key**. Store it offline. Company data is encrypted
> with keys that only members hold. If every owner loses their password **and** the recovery key,
> the data cannot be recovered by anyone, including the server operator.

### First setup

After the recovery key, the wizard's last step, **Set up services**, lists what a company can connect:
email (SMTP), the e-invoicing provider (ASP), the AI assistant, online payments (Stripe or a payment
plugin), phone calls (Twilio), messenger bots, the bank, moving from another accounting app, importing
customers and team invites. Set each one up right there or skip it. Skipped and unfinished steps stay in the
notification bell under **Finish setting up** until you hide it, and every service stays in Settings.
Only owners and admins see this checklist.

### Deployment

1. Put a TLS reverse proxy in front (Caddy, nginx, Traefik). WebCrypto and `Secure` cookies require
   HTTPS everywhere except `localhost`. Caddy example:
   ```
   books.example.ae {
       reverse_proxy 127.0.0.1:8080
   }
   ```
2. Set `TRUST_PROXY=true` and keep `COOKIE_SECURE=true`. In this mode the server refuses to start on a
   plaintext link: `PUBLIC_URL` must be https, and PostgreSQL must use TLS (`sslmode=require` or
   `verify-full`) unless it runs on the same machine. Docker Compose sets this up for you.
3. Host the server, the database and the backups in a UAE region, and encrypt their disks at rest (LUKS
   or the cloud provider's KMS). Business data is encrypted with company keys, but users' emails and
   names, document numbers, statuses and dates are plaintext metadata. To keep processing in the UAE
   too, set `DATA_RESIDENCY=ae` ([details](docs/SECURITY-MODEL.md#data-residency)).
4. Back up the PostgreSQL volume. Backups contain only ciphertext for business data.
5. For high availability, run two or more instances behind the proxy. Rate limits, replay protection and
   background jobs are shared through PostgreSQL. Topology, backups with point-in-time recovery, restore
   drills and monitoring are in [docs/OPERATIONS.md](docs/OPERATIONS.md).

## Configuration

Owners and admins set each company's own Twilio account and calling rules, Telegram and WhatsApp bots,
migration OAuth apps and bank bridge in **Settings → Services**; the variables below marked *default* are
the instance-wide fallback for companies that set nothing. Keys, transport, residency and trust policy
stay on the server ([why](docs/OPERATIONS.md#set-in-the-panel-vs-set-on-the-server)).

| Variable | Default | Description |
| -------- | ------- | ----------- |
| `DATABASE_URL` | – (required) | PostgreSQL connection string. Migrations run at start-up. In production it must use TLS (`?sslmode=require` or `verify-full`) unless PostgreSQL is on this machine. |
| `BIND_ADDR` | `0.0.0.0:8080` | Listen address. |
| `WEB_DIR` | `../web/build` | Built PWA served at `/`. |
| `COOKIE_SECURE` | `true` | `Secure` + `__Host-` session cookie. Disable only for plain-http development. |
| `TRUST_PROXY` | `false` | Take the client IP from the last `X-Forwarded-For` hop. |
| `SESSION_IP_BINDING` | `subnet` | `strict` (same IP), `subnet` (same /24 or /48) or `off`. |
| `SESSION_TTL_HOURS` | `12` | Absolute session lifetime. |
| `SESSION_IDLE_MINUTES` | `60` | Idle timeout. |
| `ARGON2_MEMORY_KIB` / `ARGON2_ITERATIONS` / `ARGON2_PARALLELISM` | `65536` / `3` / `1` | Argon2id cost for new passwords. |
| `ALLOW_INSECURE_ASP` | `false` | Allow `http://` and private-network ASP endpoints (development only). |
| `PUBLIC_URL` | `http://localhost:8080` | Base URL used in email links. |
| `SMTP_URL` | – (email off) | `smtp://user:pass@host:587?tls=required` or `smtps://…:465`. Enables invitations, password reset and reminders by email. In production a plaintext URL to a network host stops the server at start-up (a loopback relay is allowed). Companies can also set their own server in the app. |
| `ALLOW_PRIVATE_SMTP` | `false` | Allow company SMTP servers on private networks (on-premises mail servers). |
| `ALLOW_INSECURE_SMTP` | `false` | Allow plaintext company SMTP to loopback addresses (development and tests only). |
| `MAIL_FROM` | `Fiscenvo <no-reply@localhost>` | Sender address. |
| `AI_ANTHROPIC_URL` / `AI_OPENAI_URL` / `AI_XAI_URL` / `AI_GOOGLE_URL` / `AI_QWEN_URL` / `AI_DEEPSEEK_URL` | official APIs | Override only for an API gateway, or for Qwen set the region where the key was created (`https://<region>.maas.qwencloudapi.com/compatible-mode`); API keys are configured per company in the app. |
| `STRIPE_API_URL` | `https://api.stripe.com` | Override only for testing; the Stripe key is configured per company in the app. |
| `DATA_RESIDENCY` | `off` | `ae`: company data is only sent to the hosts in `RESIDENCY_ALLOWED_HOSTS`; other providers are blocked and switched off in the app. |
| `RESIDENCY_ALLOWED_HOSTS` | – | Comma-separated in-country host names, e.g. an AI gateway, your ASP and your SMTP server. |
| `TELEGRAM_BOT_TOKEN` / `TELEGRAM_BOT_USERNAME` / `TELEGRAM_WEBHOOK_SECRET` | – (off) | Default: a Telegram bot for the assistant ([setup](docs/MESSENGERS.md#telegram)); companies can add their own. |
| `WHATSAPP_ACCESS_TOKEN` / `WHATSAPP_PHONE_NUMBER_ID` / `WHATSAPP_APP_SECRET` / `WHATSAPP_VERIFY_TOKEN` / `WHATSAPP_NUMBER` | – (off) | Default: a WhatsApp Cloud API number for the assistant ([setup](docs/MESSENGERS.md#whatsapp-meta-whatsapp-cloud-api)); companies can add their own. |
| `MESSENGER_KEY` | – | 32 bytes in hex (`openssl rand -hex 32`), required with Telegram or WhatsApp, the operator's or a company's own: encrypts linked chats' secrets and companies' bot credentials. Keep it in a secret store. |
| `WEBHOOK_KEY` / `ALLOW_PRIVATE_WEBHOOKS` | – (off) / `false` | 32 bytes in hex that encrypt webhook signing secrets; allow http and private addresses for a local n8n ([details](docs/WEBHOOKS.md)). |
| `ZOHO_CLIENT_ID` / `ZOHO_CLIENT_SECRET`, `QBO_CLIENT_ID` / `QBO_CLIENT_SECRET`, `XERO_CLIENT_ID` / `XERO_CLIENT_SECRET` | – (off) | Default OAuth apps for moving from those apps; redirect URI `${PUBLIC_URL}/migrate/callback` ([details](docs/MIGRATION.md)); companies can register their own. |
| `AGENT_KEY` | – (off) | 32 bytes in hex for the autonomous assistant of AI campaigns ([trade-off](docs/OUTREACH.md)). |
| `PLUGINS` / `PLUGIN_TRUSTED_KEYS` / `PLUGIN_REVOKED` / `PLUGIN_KEY` | `any` / – / – / – (no background work) | Which plugins may install (`off`, `verified`, `any`), extra trusted publisher keys, revoked keys or packages, and 32 bytes in hex for plugins' background work ([details](docs/PLUGINS.md#configuration)). |
| `TWILIO_ACCOUNT_SID` / `TWILIO_AUTH_TOKEN` / `TWILIO_FROM_NUMBER` | – (off) | Default Twilio account for phone calls by the AI (several caller numbers comma-separated); `CALL_HOURS` (default `9-18`, UAE time) and `CALL_MAX_MINUTES` (default `10`, also the cap on this account) limit them ([details](docs/CALLS.md)). Companies can set their own account and rules. |
| `BANK_BRIDGE_URL` / `BANK_BRIDGE_TOKEN` | – (off) | Default bank bridge for live bank feeds ([protocol](docs/BANK-CONNECTORS.md)); companies can set their own. |
| `FX_PROVIDER` / `FX_API_KEY` | `cbuae` / – | Default exchange-rate provider for conversions outside VAT (`cbuae`, `ecb`, `openexchangerates`, `exchangerate_api`, `fixer`, `currencylayer`) and the key of a keyed one ([details](docs/FX-RATES.md)); tax documents always use the Central Bank of the UAE. Companies can choose their own. |
| `RUST_LOG` | `info` | Log filter. |
| `LOG_FORMAT` | text | `json`: one JSON object per line for a SIEM; security events use the `security` target. |

## Security

The full design is in [docs/SECURITY-MODEL.md](docs/SECURITY-MODEL.md). In short:

- **Encryption with keys generated per company.** Creating a company generates a random 256-bit company
  key. It encrypts the profile, logo, ASP credentials, customers, invoices and payments with
  XChaCha20-Poly1305; each ciphertext is bound to its row.
- **Member-held keys.** The company key is sealed (X25519) to each member's public key. Each member's
  private key is protected by their password (Argon2id). **There is no server master key**: a stolen
  database plus the server's configuration reveal nothing.
- **Cryptographic revocation.** Revoking a member deletes their sealed key and rotates the company key,
  re-encrypting all data in one transaction.
- **Mandatory two-step sign-in.** Every account needs a passkey or an authenticator app; a password
  alone never reaches company data. Recovery needs the recovery key and a code sent by email.
- **Recovery** with a key shown once to the owner, rather than a backdoor.
- **Cookie theft protection:**
  - every request is signed by a **non-extractable WebCrypto device key**;
  - sessions are bound to the fingerprint, `User-Agent` and network;
  - signatures cannot be replayed;
  - a mismatch burns the session immediately.
- **Device-bound sessions (DBSC)**, off until verified with a real Chrome (`DBSC=on`), where the browser supports them (Chrome on Windows first): the session is also bound to a key in the computer's TPM, so copied browser files do not carry it elsewhere.
- **Breached passwords refused**: the 100,000 passwords most found in breach data are checked offline, whole and as the word inside a longer password.
- **Optional malware scan** (ClamAV, set by the operator) of every file from outside: CVs, supplier portal invoices, request links, employees' documents and bills by email.
- **More:** TOTP codes usable once; rate limiting and timing-safe login; a strict CSP with
  hashed bootstrap; HSTS; SSRF-safe outgoing requests; `no-store` API responses; an audit trail.
- **Monitoring:** security events go to the audit log, to JSON logs for a SIEM and, for sign-ins from a new
  device, repeated failed sign-ins, factor and team changes, to email alerts. Dependencies and code are
  scanned in CI ([operations guide](docs/OPERATIONS.md)).

Found a vulnerability? See [SECURITY.md](SECURITY.md).

## UAE e-invoicing

| You do | Fiscenvo does | Your ASP does |
| ------ | ------------------- | ------------- |
| Create and issue invoices | Calculates, numbers, validates and renders PINT AE 1.0.5 XML | Exchanges it over Peppol and reports to the FTA |

```bash
./scripts/validate-pint-ae.sh   # official XSD + Schematron on every supported scenario
```

Supported scenarios, the ASP bridge protocol and the field mapping are in
[docs/E-INVOICING.md](docs/E-INVOICING.md). VAT 201, Corporate Tax and the filing workflow are described
in [docs/TAX-FILING.md](docs/TAX-FILING.md).

## Architecture

```mermaid
flowchart LR
    subgraph Browser["Browser · SvelteKit PWA"]
        UI[UI · EN/AR · RTL] --> DK[Device key<br/>non-extractable P-256]
        SW[Service worker<br/>app shell only]
    end
    subgraph Server["Rust · axum"]
        MW[Session middleware<br/>signature · binding · replay] --> H[Handlers]
        H --> CR[Crypto<br/>Argon2id · X25519 · XChaCha20]
        H --> PA[PINT AE generator]
        PA --> ASP[ASP connector<br/>SSRF-safe]
    end
    Browser -- "signed JSON over HTTPS" --> MW
    H --> DB[(PostgreSQL<br/>ciphertext + metadata)]
    ASP --> C2[Accredited Service Provider] --> FTA[(FTA)]
```

```
backend/          Rust server (axum, sqlx, RustCrypto)
  src/auth.rs, passkeys.rs            accounts, sessions, device signatures, TOTP, passkeys
  src/crypto.rs                       key hierarchy and primitives
  src/company.rs                      company profile, validation, per-request key context
  src/team.rs                         invitations, revocation, key rotation, recovery, audit
  src/registry.rs                     extension points: agent/MCP tools, key rotation, ledger postings, routes
  src/invoices.rs                     drafts, issuing, payments, credit notes and refunds, dashboard
  src/sales.rs                        quotes, recurring invoices, email with PDF, share links, reminders
  src/orders.rs                       sales orders, delivery notes, deposits, invoice deadlines, reservations
  src/portal.rs                       customer portal: encrypted per-customer page, statement, quote answers
  src/pdf.rs                          bilingual PDF documents
  src/expenses.rs                     purchases, input VAT, receipt attachments, approvals
  src/purchasing.rs                   purchase orders and receipts into stock
  src/claims.rs                       employee expense claims: receipts, approval, reimbursement
  src/inbound.rs                      incoming supplier e-invoices, sealed provider inbox
  src/documents.rs                    document inbox (photos/PDF → expenses)
  src/files/                          Files: folders, versions, links to records, shares, signatures, requests
  src/items.rs                        catalogue, stock, moving-average cost
  src/inventory.rs                    locations, transfers, stock counts, reorder points, valuation report
  src/pos.rs                          point of sale: register sessions, sales, refunds, X/Z reports
  src/ledger.rs                       double-entry books, accruals, fixed assets, reports
  src/bank.rs                         statement import, reconciliation, rules
  src/payroll.rs                      payroll runs, WPS files, gratuity
  src/attendance.rs                   schedules, clocking, leave, timesheets, overtime
  src/people.rs, recruit.rs           HR profiles, documents, self-service; recruitment, careers page
  src/projects.rs                     projects, time tracking, timesheets
  src/budgets.rs, consolidation.rs    budgets, group consolidation
  src/dimensions.rs                   tracking dimensions (branch, cost centre) and reports by them
  src/filings.rs                      tax calendar, VAT 201 prefill, review workflow, reminders
  src/corporate_tax.rs                Corporate Tax computation
  src/tax_group.rs, transfer_pricing.rs, qfzp.rs   Tax Groups, TP disclosure, Free Zone Persons
  src/ai.rs, agent.rs, voice.rs       AI providers, chat agent, voice
  src/integrations.rs                 MCP server, OAuth 2.1, API tokens
  src/payments.rs                     Stripe and plugin payment links, on-demand pay page, payment sync
  src/pint_ae.rs                      PINT AE / UBL 2.1 generation and compliance check
  src/asp.rs                          e-invoicing provider connectors
  src/mail.rs, trash.rs, io.rs        email, 30-day trash, imports and exports
  src/backup/                         full backup and restore (encrypted zip parts)
  src/crm.rs, contracts.rs            CRM timeline, deals, tasks; contracts and bank response packs
  src/outreach.rs, calls.rs           AI campaigns (email, replies); AI phone calls and the audio bridge
  src/plugins/, bin/fiscenvo-plugin.rs  plugin packages, consent, sandbox and jobs; the packaging tool
  src/migrate.rs                      moving from Zoho Books, QuickBooks Online, Xero and Tally
  src/crm_import/                     importing a CRM: export files and API connections
  src/bankfeeds.rs, webhooks.rs       bank bridge client; signed outbound webhooks
  src/messengers.rs, practice.rs      Telegram and WhatsApp; the accountant's practice view
  src/faf.rs, payroll/import.rs       FTA Audit File (VAT and Excise); payroll register import
  src/excise.rs                       Excise Tax: goods, events, EX200 return, digital tax stamps
  migrations/                         PostgreSQL schema
  tests/                              end-to-end API tests (real database)
web/              SvelteKit PWA (Svelte 5, TypeScript, no UI framework)
integrations/     Zapier app (Node.js) and Make custom app (JSON)
docs/             API, security model, e-invoicing, tax, module guides, market research
scripts/          validation tooling
```

The HTTP API is documented in [docs/API.md](docs/API.md).

## Development

See [CONTRIBUTING.md](CONTRIBUTING.md) for the full setup. Short version:

```bash
createdb einv && createdb einv_test
(cd backend && DATABASE_URL=postgres://localhost/einv COOKIE_SECURE=false cargo run)
(cd web && npm install && npm run dev)       # http://localhost:5173
```

Tests:

```bash
cd backend && DATABASE_URL_TEST=postgres://localhost/einv_test cargo test   # unit + end-to-end
cd web && npm run check && npm test
./scripts/validate-pint-ae.sh
```

The end-to-end test drives the real API with signed requests through the whole lifecycle:
1. register, create a company, issue, credit and pay;
2. invite, revoke with key rotation;
3. a stolen cookie, a copied fingerprint, replay, brute force;
4. recovery, TOTP.

## Roadmap

- [x] Expenses and input VAT → complete VAT 201 prefill with review workflow; Corporate Tax pack
- [x] SMTP email: invitations, password reset, deadline reminders, review requests
- [x] AI assistant (Claude / ChatGPT / Grok / Gemini / Qwen / DeepSeek): receipt reading and pre-filing review
- [x] Document inbox, 30-day trash, import from Zoho Books / QuickBooks / Xero CSV, full encrypted backup and restore
- [x] Online payments (Stripe payment links), chat agent with 90-day history, economy AI models by default
- [x] Inbound e-invoices (accounts payable) with a sealed provider inbox
- [x] Quotes, recurring invoices, item catalogue with AI, emailing invoices to customers, payment reminders
- [x] Double-entry ledger, accruals and prepayments, fixed assets, bank statement import and reconciliation
- [x] Payroll with WPS files and gratuity; Corporate Tax computation on the accrual or cash basis
- [x] Passkeys (WebAuthn PRF) and email verification; MCP server, OAuth and API tokens; voice control
- [x] Purchase orders with receipts into stock; expense approvals; employee expense claims
- [x] Inventory across locations: transfers, stock counts with approval, reorder points to purchase orders,
      stock valuation as at a date
- [x] Batches with expiry, serial numbers, bins, kits and assembly, landed costs, per-location average cost
- [x] Projects, time tracking and timesheets with invoicing of unbilled work and profitability
- [x] Multiple instances (shared rate limits and replay protection), security alerts, JSON logs,
      dependency and code scanning
- [x] Assistant in Telegram and WhatsApp
- [x] Moving from Zoho Books, QuickBooks Online, Xero and Tally with opening balances and history
- [x] Live bank feeds through a bank bridge (provider adapters are distributed separately)
- [x] Exchange rates from the Central Bank of the UAE (the VAT rate), the ECB and four keyed services
- [x] Webhooks for Zapier, Make and n8n; practice view for accountants; payroll register import; FAF
- [x] Excise Tax: designated zones, EX200 return, digital tax stamp records, Excise FAF
- [x] Zapier and Make apps with instant triggers (REST hooks) and actions
- [x] CRM with pipeline, contracts and bank response packs; AI campaigns by email and AI phone calls
- [x] Plugins: signed WebAssembly packages with per-permission consent, an SDK and an example
- [x] Point of sale with register sessions, barcode scanning, 80 mm receipts and Z reports
- [x] Files with retention from the latest version, a managed tax archive, share links, simple e-signatures and document requests
- [x] Margin scheme, disclosed agent and self-billing PINT AE scenarios
- [x] Native adapters for ASPs with public APIs (A-Cube, Flick Network)
- [x] Supplier portal, supplier payments by ISO 20022 pain.001 or CSV file, credit card accounts, WooCommerce
- [x] Custom fields and automation rules (no scripting language)
- [x] Self-billed credit notes, sealed VAT return files (also XML) with an in-app check, the capital assets scheme and the actual-use adjustment, corrections by adjusting entries only, a required password change
- [x] DBSC device-bound sessions, tamper-evident chains over the audit trail and posted documents, return files signed with Ed25519 and checked offline, auditors for a time
- [x] Through the bank bridge (provider adapters distributed separately): supplier and utility payments, the WPS file
      of a payroll, direct debits, virtual accounts, IBAN checks and bank notifications
- [x] IFRS 18 statements, tracking dimensions, consolidation with intercompany reconciliation
- [x] Corporate Tax: R&D tax credit, Free Zone schedule, interest limitation, participations, foreign tax credit per
      source, loss transfers, and voluntary disclosures that work the losses out again, also for Tax Groups
- [x] VAT groups with one return and FAF, members joining later or on a day the FTA sets; EmaraTax's offline VAT 201
      template filled from the approved return (one uploaded into EmaraTax on 15 December 2026, every box read)
- [x] FTA account with penalties by the rule in force on the day, voluntary disclosures, tax archive, period-close checklist
- [x] E-invoice status webhooks under an owner's grant, the A-Cube registration check, received e-invoice lines
      matched to items, phase deadline reminders; PDFs signed with UAE PASS
- [ ] FTA tax accounting software accreditation (the FTA's test data was requested on 15 December 2026)
- [ ] Direct EmaraTax filing once the FTA publishes an integrator API
- [ ] EmaraTax's voluntary disclosure template, once a blank one is available to check against
- [ ] goAML report files, once the UAE FIU publishes its schema
- [ ] An independent security audit

## Contributing

Contributions are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) and the
[Code of Conduct](CODE_OF_CONDUCT.md). Security reports go through [SECURITY.md](SECURITY.md).

## Third-party components

| Component | Use | Licence |
| --------- | --- | ------- |
| [Tesseract.js](https://github.com/naptha/tesseract.js) and [tesseract.js-core](https://github.com/naptha/tesseract.js-core) | On-device OCR (WebAssembly) | Apache-2.0 |
| [tessdata `eng` model](https://github.com/tesseract-ocr/tessdata) via [@tesseract.js-data/eng](https://www.npmjs.com/package/@tesseract.js-data/eng) | OCR language model | Apache-2.0 (model), MIT (packaging) |
| [Google Sans Flex](https://github.com/googlefonts/google-sans-flex) via [@fontsource-variable/google-sans-flex](https://fontsource.org/fonts/google-sans-flex) | Interface typeface, self-hosted | SIL OFL 1.1 |
| [IBM Plex Sans Arabic](https://github.com/google/fonts/tree/main/ofl/ibmplexsansarabic) | Typeface of PDF invoices, embedded in the server | SIL OFL 1.1 |
| [krilla](https://github.com/LaurenzV/krilla) with [rustybuzz](https://github.com/harfbuzz/rustybuzz) and [unicode-bidi](https://github.com/servo/unicode-bidi) | PDF writing, Arabic shaping and bidirectional text | MIT / Apache-2.0 |
| [OpenPeppol PINT AE](https://docs.peppol.eu/poac/ae/) artefacts and [OASIS UBL 2.1](https://docs.oasis-open.org/ubl/os-UBL-2.1/) | Validation in CI (downloaded, not redistributed) | OpenPeppol / OASIS terms |
| [PostgreSQL](https://www.postgresql.org/) builds by [theseus-rs/postgresql-binaries](https://github.com/theseus-rs/postgresql-binaries) via [postgresql_embedded](https://github.com/theseus-rs/postgresql-embedded) | The database inside the downloads (local mode) | PostgreSQL License; crate Apache-2.0 / MIT |

Rust crates and npm packages are listed in `backend/Cargo.lock` and `web/package-lock.json`.

## License

[GNU Affero General Public License v3.0 or later](LICENSE). You may use, modify and self-host it
freely. If you offer a modified version as a network service, you must publish your changes under
the same licence.

The plugin SDK, the example plugin and the plugins published by Fiscenvo in [plugins/](plugins) are licensed
under the [MIT License](plugins/LICENSE): plugins built with the SDK may use any licence, including a
proprietary one.

## Disclaimer

> [!CAUTION]
> **Fiscenvo is provided "as is", without warranty of any kind.** Everything it produces must be
> reviewed by a qualified accountant or tax adviser before you rely on it.

- **No warranty.** The software is provided "as is" and "as available", without warranties of any
  kind, express or implied, including merchantability, fitness for a particular purpose, accuracy and
  non-infringement. See sections 15 and 16 of the [licence](LICENSE).
- **No liability.** To the maximum extent permitted by law, the authors and contributors are not liable
  for any loss or damage arising from its use, including tax assessments, penalties, interest, lost data
  or lost profits.
- **An accountant reviews everything.** Invoices, e-invoices, ledger entries, VAT returns, Corporate Tax
  computations, payroll and WPS files, and anything prepared by the AI assistant must be checked by a
  qualified accountant or tax adviser before they are issued, filed or paid. You remain responsible for
  your records and filings.
- **Not advice.** Fiscenvo is a tool, not tax, accounting or legal advice. Tax rules, rates and
  deadlines change; the rules built into it reflect the authors' reading of public sources on the dates
  given in the documentation and may be incomplete or out of date.
- **Not accredited.** Fiscenvo is not an Accredited Service Provider (ASP) and not FTA-accredited tax
  accounting software. Confirm your setup with your ASP and your tax adviser.
- **AI can be wrong.** Receipt reading, categorisation and the assistant's answers are suggestions to
  review, not decisions.
- **Third-party services** (ASPs, Stripe, AI providers, banks, GLEIF) are governed by their own terms.
- **Your keys.** If every owner loses both their password and the recovery key, nobody can recover the
  encrypted data. Keep the recovery key and backups safe.
