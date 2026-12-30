# Features

Everything Fiscenvo does, by area. Each line links to the document with the rules, the sources and the API.
The [documentation index](README.md) lists every document.

**Scope.** Fiscenvo covers invoicing and e-invoicing, VAT and Corporate Tax, the books, bank, payroll, time
and attendance, HR and recruitment, purchasing, projects and a CRM with AI outreach, for small and medium
businesses. It is not an ERP: there is no manufacturing. That connects through the API, MCP and webhooks.

## Contents

- [Sales and invoicing](#sales-and-invoicing)
- [UAE e-invoicing](#uae-e-invoicing)
- [Purchasing and suppliers](#purchasing-and-suppliers)
- [Inventory and point of sale](#inventory-and-point-of-sale)
- [Accounting and reporting](#accounting-and-reporting)
- [Banking and payments](#banking-and-payments)
- [Tax: VAT, Corporate Tax, Excise and filing](#tax-vat-corporate-tax-excise-and-filing)
- [People, attendance and payroll](#people-attendance-and-payroll)
- [AI assistant](#ai-assistant)
- [CRM and AI outreach](#crm-and-ai-outreach)
- [Integrations, plugins and automation](#integrations-plugins-and-automation)
- [Company, teams and data](#company-teams-and-data)
- [Security](#security)
- [Interface and installation](#interface-and-installation)

## Sales and invoicing

- Tax invoices and credit notes with gapless numbering per company and document type.
- A draft → issued workflow. Issued documents are immutable, with frozen seller and buyer snapshots.
- Correct UAE VAT: standard 5%, zero-rated, exempt (with FTA reason codes), out of scope, and domestic
  reverse charge. `Decimal` arithmetic with per-line and per-category rounding.
- Foreign-currency invoices with AED tax totals and an exchange rate of up to 6 decimals.
- Line discounts, goods vs services, HS codes, units, purchase-order and buyer references.
- Transaction types: free zone, deemed supply, summary (one calendar month), continuous supply (period, billing
  frequency IBT-008, contract reference and value), e-commerce, export.
- Partial payments, receivables, overdue tracking, a 12-month revenue chart.
- Credit notes applied to an open invoice or refunded to the customer; supplier credit notes reverse
  the purchase.
- Debit notes on sales and purchases: the additional tax invoice the VAT law asks for when the tax on
  an invoice goes up, referencing the original ([details](E-INVOICING.md#debit-notes)).
- A print-ready **bilingual A4 tax invoice** ("Tax Invoice / فاتورة ضريبية") with your logo.
- **Quotes** (converted to invoices in one click), **recurring invoices** with automatic issuing and
  sending, **email** with a PDF copy and the PINT AE XML attached, **zero-knowledge share links**, and automatic
  **payment reminders** ([details](SALES.md)).
- **Subscriptions** on recurring invoices: plan changes prorated by days as an invoice or a credit note,
  cancellations, and MRR, ARR, new, expansion, contraction and churn by month, also in the customer portal
  ([details](SALES.md#subscriptions)).
  Recurring revenue ends with the last service period.
- **Proforma invoices** from quotes and sales orders, printed, emailed or shared by a link of their own, and the
  **UAE Dirham sign** in place of "AED" in the app and on PDFs as an option ([details](SALES-ORDERS.md#proforma-invoices)).
- **Receipt and payment vouchers** (RV and PV, each number given once, in English and Arabic with the amount in words,
  listed in the customer portal) and the **total in words** in English and Arabic on invoices, credit and debit notes,
  quotes and orders ([details](SALES.md#vouchers)).
- **Sales orders, delivery notes and deposits**: quote → order → partial deliveries → partial invoices, stock
  reserved by open orders and moved once at delivery (batches first expiry first out, serial numbers and bins
  named on the note, kits issued as their components, returns restoring each delivery's composition), signed proof of
  delivery (photo or drawn signature),
  the 14-day VAT invoice deadline of delivered goods in the bell and reports (Decree-Law Art. 25, 67), and
  deposits as tax invoices for advances held in customer advances and deducted on the final invoice
  ([details](SALES-ORDERS.md)).
- **Progress billing and retention** for contracting: cumulative progress certificates, approved variations,
  advance recovery by percent, retention withheld with VAT now or invoiced with VAT when released (Decree-Law Art.
  26), release schedules, write-offs, a retention report with reminders, and retention on subcontractors' bills
  ([details](SALES-ORDERS.md#progress-billing-certificates)).
- **Price lists** per customer and register: a markup or markdown of the catalogue price, item prices by quantity,
  valid between dates; quotes, orders, invoices and the till take the customer's price
  ([details](ITEMS.md#price-lists)).
- A **customer portal**: one private, encrypted link per customer with every issued invoice and credit
  note, quotes to accept or decline, a statement of account, PDF downloads and online payment; English
  and Arabic, revocable, with an expiry ([details](PORTAL.md)).
- **Getting paid**: statements of account for customers and suppliers (the activity of a period or the open
  items, per currency, a bilingual PDF, Excel or CSV), emailed one by one, in bulk or every month; aged
  receivables and payables on any day with the documents behind each figure, reconciled with the ledger;
  customer credit limits and credit hold (warn or refuse, an owner's override with a reason); payment reminders
  in levels before and after the due date, one letter per customer, with pauses and escalation; sending on
  WhatsApp, and scheduled reminders and statements as approved templates from the company's own WhatsApp Business
  number to customers who agreed; open invoices and bills at a cut-over imported from a spreadsheet
  ([details](STATEMENTS.md)).
  A credit check uses today’s balance and includes the unbilled share when reopening an order.
- **Projects and time tracking**: hourly, per-member or fixed-fee projects, a timer that keeps running
  on the server, a weekly timesheet, expenses tagged to projects, one-click invoicing of unbilled work
  and project profitability with budget burn ([details](PROJECTS.md)).
  Time keeps its recorded rates and expenses are billed by project and purchase line.

## UAE e-invoicing

| You do | Fiscenvo does | Your ASP does |
| ------ | ------------------- | ------------- |
| Create and issue invoices | Calculates, numbers, validates and renders PINT AE 1.0.5 XML | Exchanges it over Peppol and reports to the FTA |

The official XSD and Schematron check every supported scenario: `./scripts/validate-pint-ae.sh`.

- **PINT AE 1.0.5 / UBL 2.1** XML for invoices and credit notes, checked by the official
  OpenPeppol Schematron and the OASIS XSD in CI. The previous release, 1.0.4, is kept as **legacy** for providers
  that still validate it: chosen per company in Settings, each document keeps the release it was issued under
  ([PINT AE versions](E-INVOICING.md#pint-ae-versions)).
- A pre-issue compliance check that points at the exact field to fix.
- An ASP connector: a built-in sandbox, native adapters for A-Cube and Flick Network (accredited ASPs with
  public APIs), plus a [vendor-neutral HTTP bridge](E-INVOICING.md#bridge-protocol-http-provider)
  with idempotent retries. Optionally (owner's choice) Flick's signed and A-Cube's status webhooks are applied
  at once: the server only learns which document changed and asks the provider itself. With A-Cube, the
  company's registration there (status, the registry data A-Cube holds, Peppol capabilities) is shown and its
  capabilities can be published again.
- **Transmission on record**: e-invoices are sent as they are issued, queued and sent again while the provider
  does not answer, and checked until they are delivered to the buyer and reported to the FTA (two separate
  tracks). Refused versions can be corrected under the same number. One-step credit and reissue is available
  for accepted invoices without sales order or fixed asset links. Each live version’s exact XML is kept
  alongside the provider's answers, including immediate refusals
  ([details](E-INVOICING.md#transmission)).
- **Sales to consumers (B2C)**, outside e-invoicing: simplified tax invoices that are numbered and counted in
  the VAT return but never sent to the ASP ([details](E-INVOICING.md#sales-to-consumers-b2c)).
- **Profit margin scheme, disclosed agent billing and self-billing**: VAT on the margin of second-hand goods
  with no VAT shown, invoices issued for a principal (its TRN as Principal ID, kept out of your sales and VAT),
  and tax invoices raised as the buyer under a recorded agreement (with its end and scope) and booked as purchases
  ([details](E-INVOICING.md#profit-margin-scheme)).
- **Self-billed by your customers**: a tax invoice or credit note a customer raises for you arrives as an e-invoice
  and is booked as your sale (never sent twice, never a purchase), checked against the agreement on the customer
  ([details](E-INVOICING.md#self-billed-by-your-customers)).
- **Discounts and charges on the whole invoice** (a percentage or an amount, in its VAT category; fees collected for
  others such as the Tourism Dirham kept out of revenue), **supporting documents embedded** in the e-invoice, **one
  credit note for several invoices**, final invoices that reference their advance invoices, batch numbers, the paid
  amount of sales paid at the till, and e-invoices dated the day they are issued
  ([details](E-INVOICING.md#discounts-and-charges-on-the-whole-document)).
- **Buyers not on Peppol and abroad**: a customer's e-invoicing status (with a participant lookup through your
  ASP) sends the e-invoice to its TIN or to the MoF predefined endpoints, with its TIN or its tax number abroad as
  buyer identifier; deliver-to addresses for e-commerce, exports and triangular sales; free-zone beneficiaries
  ([details](E-INVOICING.md#buyers-not-on-peppol-and-buyers-abroad)).
- **Deemed supplies** (gifts, private use) reported to endpoint 9900000097 with only their VAT booked; the UAE
  payment means list; and a CI matrix that checks every combination of transaction types and tax categories the
  pre-issue check accepts against the official Schematron ([details](E-INVOICING.md#deemed-supplies)).
- **Your phase and deadlines**: the go-live date follows the revenue of your last financial year in the books (or
  as entered), with government, consumer-only, voluntary and pilot cases and a readiness checklist; every
  e-invoice gets its deadline (14 days, 14 business days if not registered), with a worklist of late documents
  and the penalties at stake under Cabinet Decision 173/2026; the ASP appointment and go-live dates of your phase
  are reminded on the dashboard and by email 90, 30 and 7 days before
  ([details](E-INVOICING.md#your-phase-and-go-live)).
- **Excluded transactions** (MD 243/2025 Art. 4(1)(a)–(j) as replaced by MD 269/2026, including VAT groups
  through 2028, financial services, airline and sovereign cases, board duties, qualifying natural persons
  and qualifying imports through agents) are not sent unless you choose to, and changes of registered data get their FTA and ASP
  deadlines ([details](E-INVOICING.md#excluded-transactions-and-vat-groups)).
- **Incoming supplier e-invoices** ([details](INBOUND.md)):
  - received e-invoices fetched from your ASP (A-Cube, Flick or the bridge), stored once each,
    with earlier receipt evidence, purchase order references and checks for unordered charges,
  - UBL / PINT AE import with arithmetic and buyer checks (a failed one is booked only with a reason) and
    duplicate detection;
  - converted line by line, each line in the VAT box of its category, with the recipient's VAT on reverse-charge
    lines and the received date deciding the VAT period; lines are matched to your items by GTIN or supplier item
    code and bill that item's purchase order line;
  - a **sealed inbox** for providers that the server cannot read until a member opens it.

## Purchasing and suppliers

- **Expenses** with the correct input-VAT treatment: standard, zero, exempt, out of scope, reverse charge
  and imports. Blocked input tax (entertainment, private vehicles, employee benefits without an exception of
  Art. 53(1)(c)) defaults to 0% recoverable.
- **Bills with lines**: one supplier invoice mixing standard, zero-rated, exempt and reverse-charge lines, each in
  its own VAT return box, FTA Audit File line and ledger account (custom accounts too); purchase orders bill line by
  line. A tax invoice received late is recovered in the period it arrived ([details](PURCHASING.md#lines)).
- **Bills stay open until paid**: due dates from each supplier's payment terms, overdue bills, part payments by
  hand, by bank lines or in payment batches, supplier credit notes and advances applied to a bill, and the cash
  basis recognising each payment line by line ([details](PURCHASING.md#bills-and-payments)).
- **Purchase orders** emailed to suppliers, partial receipts into stock, and several bills per order, each checked
  line by line against what was ordered or received and the order's prices (two- or three-way matching with
  tolerances); a bill beyond them is held from payment until an admin releases it. Supplier e-invoices are matched
  to open orders line by line. Each bill clears only the stock quantities it covers. When the supplier invoices an order in full before delivery, its goods can still be
  received as they arrive ([details](PURCHASING.md)).
  Changes to a matched bill can require fresh approval before payment in a batch.
- **Supplier portal**: one encrypted link per supplier to acknowledge or reject its orders, follow its bills
  and payments, read remittance advice and send its invoice (PDF or PINT AE XML) into your purchases inbox for
  approval ([details](SUPPLIERS.md)).
  Bill history shows both the original amount and the outstanding balance.
- **Supplier checks before input tax (FTA Decision 13/2026)**: each supplier's address with its emirate, the offices you deal with (purchases keep the address they were dealt with), its licence and representative; which purchases need checks (AED 10,000, 100,000 and 375,000), a step-by-step supplier check valid for 12 months with its evidence files, the supply checks on each purchase, the documented policy, a sealed register for an audit, and a VAT return warning with the input tax at risk. Owners and admins are reminded 30 days before a supplier check expires ([details](SUPPLIERS.md#verification-before-input-tax-is-deducted)).
- **Paying suppliers**: due bills in a payment batch, exported as an ISO 20022 **pain.001** file or a CSV in
  your bank's layout, a second approval above an amount the owner sets, remittance advice by email, and the
  bills paid when the bank line is reconciled. Unused supplier credit carries forward. Cheque batches support
  up to 50 bills per supplier ([details](SUPPLIERS.md#paying-suppliers)).
- **Approvals** (optional): expenses, sales invoices, credit notes, purchase orders and manual journals wait for an
  admin or the owner other than the maker (accountants always, admins above an amount set per kind). An invoice
  gets its number when approved, a journal posts when approved, and until approved an expense stays out of the VAT
  return, the books and Corporate Tax ([details](PURCHASING.md#approvals)).
- **Recurring bills and journals**: rent, subscriptions and accruals made each period; a bill waits as an expected
  bill, out of the books, until the supplier's invoice or e-invoice replaces it; a journal can be reversed on the
  1st of the next month ([details](PURCHASING.md#recurring-bills)).
- **Bills by email**: a mailbox for bills whose PDFs land in the document inbox and whose e-invoice XML lands among
  the incoming e-invoices, with the sender, an allow-list of senders, and PDFs with active content refused
  ([details](PURCHASING.md#bills-by-email)).
- **Employee expense claims**: staff photograph out-of-pocket receipts on their phone and submit a claim;
  an admin or the owner reviews that submission, confirming any repeated supplier document, before approving it or
  rejects the claim. Input tax recovery requires supporting evidence.
  Receipts can record reverse charge on imported services or goods. Reimbursements stay outside the WPS file
  ([details](EXPENSE-CLAIMS.md)).
- A **document inbox**: upload photos (straight from the phone camera) or PDFs of receipts and supplier
  invoices. Photos are read on the device, or by your AI provider. You review them and save them as
  expenses, with the original attached.
- **Receipt scanning on the device.** A photo of a receipt fills the expense form: supplier, TRN, date, number,
  net amount, VAT, category and VAT treatment, with 5% and net + VAT = total checks.
  - Open-source OCR (Tesseract.js) runs in the browser, plus Chrome's built-in AI when it is available.
  - Nothing is uploaded and no API key is needed; it works offline after the first use.
  - Cloud AI (Claude, ChatGPT, Grok, Gemini, Qwen or DeepSeek) is optional.

## Inventory and point of sale

- A **product and service catalogue** with stock, moving-average cost and cost of sales. Items can be
  **added with AI** from text, a photo, a PDF or a price list ([details](ITEMS.md)).
- **Inventory across warehouses and shops**: stock per location, transfers with goods in transit, stock
  counts shared between counters with variances posted on approval, reorder points that turn into purchase orders
  to the preferred supplier, and a stock valuation by location as at any date (CSV, XLSX, PDF)
  ([details](ITEMS.md#locations)).
- **Batches with expiry dates, serial numbers and bins**: first expiry first out, expiry alerts and report,
  unique and traceable serials, GS1 DataMatrix scanning in the forms and at the point of sale; **kits** sold as
  one line, **assembly and disassembly** orders with labour, **landed costs** (freight, duty, insurance,
  clearing) shared by quantity, value or weight, and optional **average cost per location** (IAS 2)
  ([details](ITEMS.md#batches-serials-and-bins)).
- A **point of sale** for shops and counters, full screen on a tablet, phone or desktop: category tiles,
  barcode scanners and the camera, VAT-inclusive prices, discounts within a cashier limit, cash with change,
  card (through a terminal plugin or recorded by hand) and split payments, other currencies at the Central
  Bank rate and foreign cash with change in dirhams, **offline sales** queued encrypted on the device in the
  register's own receipt series, refunds as credit notes, registers that each sell from their own stock
  location, register sessions with cash in/out, the count at
  closing (over/short to the ledger) and a Z report per currency. The till prints a numbered 80 mm receipt
  in English and Arabic with the applicable commercial or tax title, through the
  dialog or straight to an ESC/POS printer (with the cash drawer), and a **cashier** role that sees no books
  ([details](POS.md)).
- **Loyalty points** at the till: earned, spent as a tender, expiring and taken back on refunds, their value a
  liability in deferred revenue. Receipts and register reports show points separately. Each card on a split
  sale gets its own share of a refund
  ([details](POS.md#loyalty-points)).
  Each award keeps its expiry terms. Points can be spent or refunded only in AED.

## Accounting and reporting

- A **double-entry ledger** derived from your documents ([details](LEDGER.md)):
  - chart of accounts and journals;
  - prepaid expenses, accruals and deferred revenue by service period;
  - fixed assets with depreciation;
  - profit and loss, a classified balance sheet, cash flows (indirect method) and changes in equity under IFRS for
    SMEs or IFRS 18, the trial balance and the general ledger, on the accrual or cash basis: by month, quarter or year
    or beside earlier periods with the change, every amount opening its ledger, as PDF, Excel or CSV.
- [Fixed asset classes and IFRS 16 leases](LEDGER.md), [stock write-downs and lead-time reorders](ITEMS.md),
  and [excise deductions traced to duty paid](EXCISE.md).
- **Exchange rates** filled in for the document's date: the Central Bank of the UAE's rate on tax documents,
  as VAT law requires (Decree-Law 8/2017 Art. 69), with its source recorded; the ECB, Open Exchange Rates,
  ExchangeRate-API, Fixer or currencylayer for bank accounts and projects ([details](FX-RATES.md)).
- **Exchange differences** on payments, including online receipts and refunds, at the settlement day's rate, credit applied
  across rates, period-end revaluation of open invoices, bills and foreign-currency balances reversed the next day, an
  exchange differences report and the general ledger in the document's currency
  ([details](FX-RATES.md#exchange-differences)).
- **Budgets** by account and month, drafted from last year's figures, with budget against actual
  by month, quarter or year to date ([details](BUDGETS.md)).
- **Tracking dimensions**: up to four of your own (branch, cost centre, department) on invoice, purchase, journal,
  bank and payroll lines, with defaults from items, customers, suppliers, employees and shops, lines shared by
  percent (rent 60/40 between two branches), required where you choose; the P&L, trial balance and balance sheet
  for one value or with a column per value that adds up to the company, budgets per value and custom reports by
  dimension. Each invoice line can post to an income account of its own, from the item's sales account
  ([details](DIMENSIONS.md)).
- **Custom reports**: your own tables and charts from invoices, expenses, payments, customers, ledger
  postings, VAT lines or time, with relative periods, grouping and totals, exported to CSV, Excel and PDF.
  **Management packs** email them with the P&L, balance sheet, cash flow, aged receivables and VAT
  summary on a weekly, monthly, quarterly or yearly schedule ([details](REPORTS.md)).
- A **13-week cash-flow forecast** from today's cash and bank: open invoices (optionally as late as each customer
  pays) and bills, recurring documents, payroll, tax due, loan instalments and cheques, with what-if items, scenarios
  and a low-balance alert; nothing is booked ([details](REPORTS.md#cash-flow-forecast)).
- **Group consolidation** of your companies: profit and loss, balance sheet and trial balance with the trade between
  them eliminated by TRN. Intercompany balances and documents are reconciled; a sale to another member can become a
  draft purchase in that member's inbox; and the margin on stock sold between members is deferred until the goods are
  resold outside the group ([details](CONSOLIDATION.md)).
- A **period-close checklist** (bank lines, drafts, approvals, payroll, clearing balances, stock, revaluation, returns)
  with statutory reserve and capital loss reviews for mainland LLCs and joint stock companies, own tasks and a signed period range. A reconciled purchase reversed and entered again keeps its
  bank match; a configuration readiness view against the FTA's requirements.
- **A practice view** for accountants: every client company with its VAT and Corporate Tax deadlines,
  filing status, receivables, approvals and drafts on one page, plus the next excise return, the WPS
  payday and a GPSSA date, and a work board of those jobs.

## Banking and payments

- **Bank** ([details](BANK.md)):
  - every account's balance and the total in AED on the dashboard, beside what the books say
    ([details](BANK.md#balances-and-totals));
  - statement import from CSV, MT940, CAMT.053, OFX or QIF. Preview column mappings and amounts before importing. Search
    and page through the full account history.
    Live bank feeds use a separately deployed bank bridge ([details](BANK-CONNECTORS.md));
  - **Verify with your bank**: a supplier's or an employee's UAE IBAN checked through the bank connection (whether it
    has an account and whose it is), kept as evidence for the supplier checks; a mismatch warns on the supplier's
    purchases and before the WPS file, and never blocks anything
    ([details](BANK-CONNECTORS.md#iban-verification-verify_iban));
  - **virtual accounts**: a customer's own IBAN at your bank, opened on request through the bank bridge, printed on
    its invoices (e-invoices included) and statements; automatic matching checks the customer and leaves conflicting
    references for manual review. The bank's statement is kept as evidence ([details](VIRTUAL-ACCOUNTS.md));
  - **bank notifications**: when the bank announces a credit or a debit, a new bank line appears before the next
    statement sync; it stays marked until the statement's own line is paired with it by the bank's reference and the
    amount, so nothing is counted twice ([details](BANK-CONNECTORS.md#bank-notifications));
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
    the cheque date), bounces with replacements, successive partial payments by the bank, totals per currency, maturity and stale-cheque reminders and a
    maturity calendar; **cheque books** with printing on the bank leaf (date boxes, amount in words in English or
    Arabic, A/C Payee Only, calibration print) and supplier payment batches paid by cheque
    ([details](BANK.md#cheques));
  - reconciliation suggestions, one-click payment recording, AI categorisation and bulk acceptance; **find and match**
    across all open documents with a difference written off (bank charges, no VAT effect), **split lines**, and money
    back on supplier credit notes;
  - **rules** with conditions on text and amount ranges, account scope, priority, splits by percent or amount, and a
    dry run on the last 90 days;
  - **cash floats** (petty cash per keeper or branch) with entries by hand, top-ups from the bank, purchases paid from
    them and cash counts posting over or short;
  - **reconciliation statements** tying the bank to the ledger (outstanding entries, unmatched lines), signed off and
    locked, as PDF or Excel;
  - **bank facilities** ([details](FACILITIES.md)): loans with amortisation schedules, monthly interest accrual,
    repayments split in date order (the schedule's split for a fixed rate's instalment, the bank statement's interest for
    anything else and every variable-rate repayment; a variable-rate instalment is suggested with a field for the
    statement's interest), a final settlement that leaves principal confirmed for its amount, its true-up shared among
    the earlier Tax Periods that overstated the interest and flagged on the settlement's Corporate Tax return; current
    principal and direct payments in the bill currency.
    Letters of credit with margins, trust receipts paying the
    supplier's bill; guarantees issued and received with commission, release and invocation; credit-line use, expiry
    reminders and a commitments report.
- **Paying through your bank**: where the bank connection makes payments and the owner allows it, an approved
  batch is sent to the bank from the app (sandbox or live shown before confirming; one instruction per transfer,
  never paid twice), the bank's statuses come back on the batch and its bills, and a rejected payment reopens its
  bills; utility bills (the amount due checked with the biller) are paid the same way after approval
  ([details](BANK-PAYMENTS.md)).
- **Direct debits** through the company's bank connection: customers' mandates registered with their banks, and
  invoices collected in one payment or in instalments as often as the mandate allows after the approval rule, sent by an owner or admin
  after confirming the specific instalment, amount and sandbox or live mode. A paid debit is recorded on the invoice, a debit
  returned unpaid lets the payment reminders go on ([details](DIRECT-DEBITS.md)).
- **Online card payments through Stripe**: one click creates a payment link for the amount due (card,
  Apple Pay, Google Pay), printed on the invoice as *Pay online*. Payments are recorded automatically,
  without webhooks: the app checks Stripe when invoices are opened. A link accepts one payment and is
  switched off when a manual payment (for example a bank transfer) changes the amount due. A credit note
  can refund an online payment back to the card it came from, through Stripe or the payment plugin that
  took it; the refund is recorded once the provider confirms it.
- **Card payments through N-Genius and Telr**: payment plugins for *Pay online* on an invoice; the payment is
  recorded once the provider reports it paid ([N-Genius](plugins/ngenius.md), [Telr](plugins/telr.md)).
- **Adyen card terminals at the till**: a plugin that sends the amount to an Adyen payment terminal through
  Adyen's cloud Terminal API, follows the payment until it is approved, declined or cancelled, and refunds
  approved payments to the card that paid; a cashier can use it ([details](plugins/adyen-terminal.md)).
- **Buy now, pay later with Tabby and Tamara**: instalment plugins on a lasting pay link; each click opens a
  fresh checkout for the amount due and the payment is recorded once captured ([Tabby](plugins/tabby.md),
  [Tamara](plugins/tamara.md)).
- **PayTabs, Ziina and PayPal payments**: the same *Pay online* button through a PayTabs (UAE) invoice link, a
  Ziina payment page (cards, Apple Pay, Google Pay) or a PayPal invoice link for invoices in USD, EUR, GBP and
  other PayPal currencies ([PayTabs](plugins/paytabs.md), [Ziina](plugins/ziina.md),
  [PayPal](plugins/paypal.md)).
- **Mamo Pay and MyFatoorah payment links**: payment plugins for *Pay online* on an invoice; the link stays
  valid for days and the payment is recorded once the provider reports it paid
  ([Mamo Pay](plugins/mamo.md), [MyFatoorah](plugins/myfatoorah.md)).
- **Card payments through Paymob, noon payments and Paymennt**: more payment plugins for *Pay online*, each
  a payment link the provider hosts ([Paymob](plugins/paymob.md), [noon payments](plugins/noonpay.md),
  [Paymennt](plugins/paymennt.md)).
- **Tap, Adyen Pay by Link, Checkout.com and Amazon Payment Services**: payment links for *Pay online* that
  stay valid for weeks, and a credit note can refund the payment to the card that paid
  ([Tap](plugins/tap.md), [Adyen Pay by Link](plugins/adyen-paybylink.md),
  [Checkout.com](plugins/checkoutcom.md), [Amazon Payment Services](plugins/aps.md)).

## Tax: VAT, Corporate Tax, Excise and filing

### VAT

- A **VAT 201 return prefilled** in EmaraTax box order (1a–14), with adjustments, automatic data checks and an
  **accountant checklist**. "Request review" emails the team asking them to confirm everything is in place;
  approval freezes a snapshot; *Mark as filed* locks what the return reads of its period, serialised with every write into it. Excel (XLSX),
  XML, JSON and CSV exports, sealed against changes.
  - Boxes 2, 6 and 7 as EmaraTax shows them: tourist refunds for scheme retailers, customs' import figure beside
    the imports recorded, and box 7 as a net amount and VAT proposed from the difference.
  - **EmaraTax's offline template, filled for you**: upload the blank VAT 201 template downloaded from EmaraTax and
    get it back with every box of the approved return and the refund and profit margin scheme answers, ready to upload
    to EmaraTax; a copy is kept in the tax archive. Every input tax adjustment goes in box 9, as on EmaraTax, which has
    none in box 10 ([details](TAX-FILING.md#emaratax-offline-template)).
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
    and tourist tax-free tags; all in **VAT registers** ([details](TAX-FILING.md#bad-debt-relief)).
- A VAT summary by tax point and emirate, with a list of internal group invoices carrying VAT to review.
- VAT311 support lists purchases by VAT recovered across the filing members.
- Voluntary disclosures reducing tax from 10 November 2026 check the corrected amount against FTA assessments.
- **Input VAT that follows the payments**: six months after the due date or on a supplier's bad-debt notice, a bill
  gives back the VAT recovered on its unpaid share, including apportioned VAT. Payment restores that credit.
  From 1 January 2027 a supply of more than AED 100,000 paid in cash recovers none. The app tracks the
  AED 1,000,000 limit over 12 months and reports how each purchase was paid. The VAT return also flags input VAT without its tax
  invoice on file, typed in instead of the supplier's e-invoice, or without the documents of a reverse charge or an
  import ([details](TAX-FILING.md#unpaid-bills-and-cash-payments)).
- **Imported goods by customs treatment**: VAT declared in the return (reverse charge), paid at customs, or
  suspended in a customs warehouse, transit or a designated zone until the goods are released into the UAE
  ([details](TAX-FILING.md#imported-goods)).
  The import VAT base includes duties and Excise separately from the supplier price.
- **Partial exemption** for companies with exempt supplies: each purchase says what it is used for, the VAT return
  computes the recovery percentage per period and the yearly correction (Executive Regulation Art. 55), and an
  FTA-approved percentage can replace it ([details](TAX-FILING.md#partial-exemption)).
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
  ([details](TAX-FILING.md#vat-groups)).
- **Compliance monitors**: the VAT registration and deregistration thresholds over 12 months and 30-day forecasts of supplies and taxable expenses, the Exempt Person's
  application date, and an optional hold on input VAT until the supplier and the supply are verified (FTA Decision
  13/2026).

### Corporate Tax

- A **Corporate Tax computation** built on the ledger ([rules and sources](CORPORATE-TAX.md)):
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
    (in its backups), every other member only its own part; a member's own returns skip its group years (the years between two stays are its own) and carry out only its
    pre-grouping losses after each stay (the parent takes the group's when it ends). **Tax Losses moved between group companies**
    (Art. 38) into both returns, used within the receiver's 75% cap.
    Group calculations allocate interest to members, eliminate unrealised stock margins and count
    shared R&D staff once per cost contribution arrangement.
  - **Transfer pricing disclosure**: tag related parties and connected persons (a connected person tested with
    its related parties), aggregate their transactions by type and see whether the AED 40M / 4M / 500K schedules
    are required. Record the TP method and arm’s length values, deduct and disclose every Art. 34(1) decrease,
    and confirm evidence. From 2026, related-party market income feeds the revenue thresholds.
    For the market value rule, listed and regulated companies pay connected persons without the market value limit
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

### Excise Tax and the FTA Audit File

- **UAE Excise Tax** for importers, producers, stockpilers and designated-zone warehouse keepers: excise goods with
  the 2026 rates (sugar bands for sweetened drinks, minimum prices for tobacco), duty-suspended designated zones,
  imports, production, releases and deductions read from stock, the monthly EX200 return with its
  EX201/EX202A/EX202B/EX203 lines, ledger postings, digital tax stamp records with a release rule, and the Excise FAF
  with the FTA's transfer references, the stock held at registration, foreign-currency purchases and a read-back
  check. Box 5 is filled from an EX203D stockpiling schedule worked out from the stock history. A drink is taxed at a
  lower sugar band only with a laboratory report accepted by the FTA, kept in Files. Releases follow the movement
  date and destination. Paid duty follows the goods through transfers and returns, with the supporting supplier
  declaration version retained ([details](EXCISE.md)).
- **FTA Audit File (FAF)** for a period, reconciled with the VAT return and the trial balance, read
  back against the FTA format with every problem shown, with the tax agent and customs permit numbers.
  VAT recovery follows each return’s percentage. The Excise file links each release to its payment.
  An optional companion file holds the master files (suppliers, customers and products with their IDs and locations) and traces every listing row to its document and ledger entries. ([details](FAF.md)).
  The tax archive splits long closures into consecutive files and keeps the full audit trail in sealed parts.

### After filing

- **After filing**: an **FTA account** with what each return owes, payments (recorded or from the bank line), the
  late-payment penalty estimate (14% a year, monthly; the earlier 2% and 4% a month before 14 April 2026, as for a
  disclosure's penalty), and separate deadlines for using credits and applying for refunds, including
  the 2026 transition. Credits first settle older tax and penalties. **Voluntary disclosures** start from the last declared figures and include recalculated Corporate Tax
  credits, the 20-business-day deadline, the penalty and sealed exports. Earlier Corporate Tax and Excise returns
  can be corrected up to AED 10,000. The **tax archive** keeps each filed period's audit file and return files
  ([details](TAX-FILING.md#fta-account)).
  A disclosure checks the five-year limit and the exception for a pending overclaimed refund.
  Tax Groups can add a subsidiary from its approved joining date and keep earlier losses separate; one admitted again
  declares its pre-grouping losses, filled in from its last filed return.
- **Email reminders** before VAT, Excise and CT deadlines, for returns filed but unpaid and credits about to lapse,
  plus notices for e-invoicing and VAT-refund deadlines.
- An **automatic EmaraTax submission bridge** for FTA-approved integrators. There is no public FTA API, so the
  default is a guided manual filing ([why](TAX-FILING.md)).

## People, attendance and payroll

- **Payroll** ([details](PAYROLL.md)):
  - salary days counted once across the regular run and final settlement.
  - employees and monthly runs; a new employee's pay asked in the same flow as their HR profile (or marked not on
    payroll), and nobody missing pay is skipped or paid zero: the run names them and the bell tells who sets pay;
  - **WPS salary files (SIF)**;
  - end-of-service gratuity (Art. 51), with ledger postings;
  - pensions of UAE and GCC nationals (the General Pension and Social Security Authority, with rates by the date the
    person was first insured; the Abu Dhabi Pension Fund; the GCC extension) with the monthly contributions
    schedule, and the AED 6,000 minimum wage for UAE nationals;
  - an approved run, a final settlement or a payment marked by mistake taken back with a reason, while no bank file, later run,
    closed books or approved Corporate Tax return counts on it, and a draft made again when the staff changed;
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
- **Time and attendance** ([details](ATTENDANCE.md)):
  - every break kept in shift corrections, with removed shifts in the history.
  - work schedules and a calendar of UAE public holidays, days off, short days and Ramadan hours;
  - Islamic public holidays suggested for any year from the Umm al-Qura calendar, with their Hijri dates;
  - one-tap clocking for staff, with corrections and leave approved by a manager;
  - leave balances and overtime (night, rest day, public holiday) under the UAE Labour Law;
  - approved monthly timesheets that suggest overtime and unpaid days to the payroll run, with CSV and
    Excel reports.
- **People (HR) and recruitment** ([details](PEOPLE.md)):
  - employee profiles and an org chart, kept apart from pay (HR can work without seeing salaries);
  - UAE documents (passport, residence visa, Emirates ID, work permit, insurance) with expiry reminders in
    the bell and by email;
  - employee self-service, onboarding and offboarding checklists and assigned assets;
  - the employees without an unemployment insurance (ILOE) policy, and an Emiratisation tracker (MoHRE targets, the
    Emiratis who count and the contribution for those missing);
  - job positions, a public careers page with a sealed apply form, an applicant pipeline with interviews,
    hiring into a profile, and automatic deletion of rejected applicants (UAE PDPL).
- **Payroll from another system**: import a payroll register (CSV or Excel) into a payroll run, the WPS
  file and the books ([details](PAYROLL.md)).

## AI assistant

- **AI is optional and switched on per company** by an owner or admin, who takes responsibility for it.
  Where it is off, nothing reaches an AI model and no AI app or token can open the company.
- An optional **AI assistant (Claude, ChatGPT, Grok, Gemini, Qwen or DeepSeek)** with your own API key and explicit consent: it reads
  receipts and reviews returns before approval.
- A **chat agent** (the button at the bottom of every page) that answers questions about your data and does
  routine work: drafts invoices, adds customers and expenses, records payments and creates payment links.
  It never issues, deletes or files anything; that stays a human click. Chats are private to each user,
  encrypted, and deleted 90 days after the last message.
- **Economy models by default** (Claude Haiku, GPT Luna, Grok 4.3, Gemini Flash-Lite, Qwen Flash, DeepSeek Flash) so the AI bill stays small; stronger models
  are one click away in Settings, with their price per million tokens and a cost warning.
- An **MCP server** with OAuth 2.1 and API tokens, so **ChatGPT, Claude, Grok and Gemini CLI** can work in the app with
  read, write or full scope ([connection guides](INTEGRATIONS.md)). A connection holds the keys of the
  companies it was granted only, so it cannot open any other company, even of the same person.
- Critical actions (issue, send, delete, approve) ask for confirmation in the in-app chat, and run only on the version of
  the record the card showed. The autonomy level is a setting.
- **Voice control** in the assistant: speak, hear the answer, or use the hands-free conversation mode.
  Speech recognition runs on OpenAI, xAI or Google, with the browser as a fallback ([details](VOICE.md)).
- **The assistant in Telegram and WhatsApp** (optional, per company): text or voice notes, Confirm buttons
  for critical actions, one chat per company. It lets the server open a linked company's key without a
  signed-in member, so read [the trade-off](MESSENGERS.md#security-trade-off) first.

## CRM and AI outreach

- A **CRM** with a customer timeline (notes, calls, meetings and every quote, invoice and payment), deals
  on a pipeline with your own stages (Kanban, also right-to-left), and tasks due on a day or at a time
  ("call back in 5 hours") with an email reminder when they come due ([details](CRM.md)).
  Create a linked quote or draft invoice in the saved deal's currency.
- A **notification bell** next to your avatar: your tasks due now and later today (done or snooze in one
  tap), licence renewal, low stock and tax deadlines, the most urgent first, with a toast and an optional
  browser alert when a task comes due ([details](CRM.md#notification-bell)).
- **Move your CRM in** from Salesforce, HubSpot, Zoho CRM, Pipedrive, Dynamics 365, Freshsales, Bitrix24 or
  Kommo: export files with ready presets, or a direct connection with a token (Salesforce through your own
  app); companies, people, deals, notes and tasks keep their links, stages and owners are matched, and a
  second run brings only what is new ([details](CRM-IMPORT.md)).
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
  for approval unless you allow it to act within limits ([details](OUTREACH.md)).
- **AI phone calls** through Twilio with OpenAI Realtime, Gemini Live or Grok Voice: the assistant says it is an AI,
  uses the facts in your books, records promises to pay and emails a payment link; transcripts are
  encrypted. Calling hours, a do-not-call list and attempt limits follow UAE telemarketing rules. Try it
  first as a test call in the browser ([details](CALLS.md)).

## Integrations, plugins and automation

- **Service accounts in the panel**: owners and admins connect the company's own Twilio account (caller
  numbers, calling hours, longest call), Telegram bot and WhatsApp number, OAuth apps for moving and bank
  bridge in Settings → Services, with a connection test where the provider has one. Secrets are
  write-only; the server's environment stays the default for companies that set nothing
  ([what stays on the server](OPERATIONS.md#set-in-the-panel-vs-set-on-the-server)).
- **Move from Zoho Books, QuickBooks Online, Xero** (sign in with OAuth) **or Tally** (XML) at a cut-over
  date: opening balances, customers, items, open documents with their original numbers and an archive
  of settled ones ([details](MIGRATION.md)).
  Each company has one cut-over date and a retry skips the existing opening. Moving within a VAT period, its return
  takes the old app's figures for the days before.
- **Webhooks** for Zapier, Make, n8n or your own systems: signed events (invoice issued or paid, payment,
  expense, filing, bank import and more) with retries ([details](WEBHOOKS.md)).
- **Zapier and Make apps**: instant triggers (invoice issued or paid, new customer, new expense) and actions
  (create a customer, an invoice draft or an expense), connected with an API token and installed privately
  from this repository ([details](ZAPIER-MAKE.md)).
- **Plugins**: signed WebAssembly packages that add a payment provider, a tax-filing integrator, buttons,
  dashboard widgets, assistant tools or background jobs, in a sandbox with one permission per box, owner
  consent for critical ones, an internet allow-list and a kill switch ([details](PLUGINS.md)). A payment
  provider whose checkout expires within minutes works **on demand**: the invoice carries a lasting Fiscenvo
  pay link, and each click opens a fresh checkout for the amount due then, captured before it is recorded.
- **Shopify and Amazon.ae** plugins: paid or shipped orders become draft invoices once each, with the 5%
  VAT taken out of VAT-inclusive prices exactly as the invoice computes it; refunds and cancellations
  become draft credit notes; one Shopify package for every shop, named at install
  ([Shopify](plugins/shopify.md), [Amazon.ae](plugins/amazon.md)).
- Interrupted store syncs resume with the existing drafts and retry unfinished review tasks.
- **WooCommerce** plugin ([Fiscenvo Sync for WooCommerce](plugins/woocommerce.md)): paid orders of a store
  on its own domain become draft invoices once each, refunds draft credit notes, through a read-only REST API
  key; the store's site is named at install.
- **Marketplace settlements from noon, Amazon.ae and others**: import a settlement or statement report
  (CSV, tab-separated or Excel) with column mapping and presets. Each month's sales become a summary
  simplified tax invoice and the refunds a credit note. The fees become an expense whose input VAT is
  recovered only with the marketplace's tax invoice. The payout is suggested in bank reconciliation.
  Everything runs through a clearing account. A report is booked once, overlapping periods are flagged,
  and next to the Amazon.ae plugin only fees and payouts are booked ([details](MARKETPLACES.md)).
  Fee credits use the original expense and its VAT recovery.
- **Custom fields** on customers, items, invoices, quotes and sales orders, delivery notes, purchases, supplier
  profiles, projects, deals, employees (Payroll and People) and files
  (text, number, date, yes/no, choices, links, email, web address; required, defaults, English and Arabic
  labels), in forms, lists, exports and imports, reports, the API and the assistant, encrypted with the
  record; printed on the PDF on request. **Automation rules**: "when an invoice is paid / overdue, a quote
  is accepted, goods are delivered, a batch or an employee's visa is about to expire, leave is requested, a deal
  moves… and the conditions hold, then email, notify, create a task, set a field or
  call a webhook", with a run log, a dry run and loop and flood guards ([details](CUSTOMIZATION.md)).

## Company, teams and data

- A step-by-step company wizard: legal identity, licence authority, TRN/TIN, corporate tax TRN, LEI
  (checksum **and** live GLEIF lookup), D-U-N-S, address with emirate, bank (IBAN check), logo and
  branding.
- Roles: owner, admin, accountant, viewer, cashier (point of sale only), employee (own expense claims only).
  Invite by link; revoke instantly.
- **Access per area**: owners and admins narrow one member's access to each of 17 areas (sales, bank,
  payroll, tax…) to view only or no access, never above the role. Enforced on the server for the app, API
  tokens, AI connectors and the assistant; audited ([details](SECURITY-MODEL.md#access-per-area)).
- **Your own mail server**: owners and admins can send the company's mail through its SMTP server, with
  TLS required and the password encrypted with the company key.
- **Passkeys** (Face ID, Touch ID, security keys) that also unlock your encryption keys through the WebAuthn
  PRF extension, plus email verification ([details](PASSKEYS.md)).
- An **audit trail** of every sensitive action, filtered by dates, member, action and record, paged and exported as a
  sealed file, with the **amendments of a period** across records; posting actions write their entry in the same
  transaction. A purchase keeps **every version of its file** with its SHA-256, and multi-page paper documents are
  photographed page by page into one ordered PDF. A **History** on every accounting record and tax setting:
  who changed what and when, with the values before and after, encrypted like the record. The same history covers supplier profiles (bank details included, with an email to the owners and admins when they change), employees' pay, bank rules, approval thresholds, recurring invoices and purchase orders. What a filed VAT
  return reads is locked, and the books can be **closed up to a date** (reopened only by the owner, with a reason);
  corrections go through credit notes and journal reversals ([details](LEDGER.md#amendments)).
- **Tamper-evident records**: the audit trail and every posted document (issued invoices and credit notes, journals, purchases, filed returns) are linked by SHA-256 hash chains. **Integrity of the records** names the first entry deleted, edited or put back from an older copy outside the app, and the chains' last entries go into every sealed return file, the FAF summary and the backup, where a later check finds them again ([details](SECURITY-MODEL.md#other-controls)).
- **Auditors for a time**: invite your external auditor or an FTA auditor who reads every area, the audit trail and the integrity check and changes nothing, each read in the audit trail; any membership can end on a date, after which the company key is replaced ([details](SECURITY-MODEL.md#roles)).
- **Signed return files**: every return file, audit trail export and FAF seal also carries an Ed25519 signature that anyone checks offline with the installation's public key (`fiscenvo verify-seal`); a filing plugin's "filed" waits for an owner's confirmation, and the AI tax review says how many documents it saw ([details](TAX-FILING.md#return-files)).
- A purchase whose supplier and document number are already recorded is refused unless confirmed, and an
  edit of an expense, customer or item that someone else changed meanwhile is refused instead of overwriting it.
  Tax returns, voluntary disclosures and Tax Groups go further: a save, approval, submission or filing is refused
  once the document or the figures on screen changed since, so nothing is approved or filed unseen ([details](API.md#revisions)).
- Passwords of at least 12 characters; common and sequential ones are refused, and none of the last five can be reused.
- **Files** for the company's documents: folders limited to an area or to named people, versions, tags,
  search, links to customers, invoices, expenses, employees, projects, deals and contracts (shown on the
  record), retention per folder (5, 7, 10 or 15 years) that blocks deletion, encrypted share links with
  expiry and password, simple e-signature requests with a signed copy and audit trail, qualified signatures
  with UAE PASS for PDFs (the company's own UAE PASS client), and document requests with deadlines and reminders
  ([details](FILES.md)).
  Signature requests name the reviewed version. Rejected uploads leave the document request open.
- A **mandatory 30-day trash** for customers, drafts, expenses and documents: restore anytime, purged
  automatically. An expense that was already in the books is voided instead and kept with its history,
  as UAE record keeping requires.
- **Full backup and restore:** every module and file of a company as AES-256 encrypted zip parts of the
  size you choose (100 MB to 1 GB, opened by 7-Zip, WinZip or Keka with your backup password), with a
  manifest of SHA-256 checksums and an HMAC; restore checks every part and file, then brings everything
  back into a new company with the same numbers, books and VAT figures ([details](BACKUP.md)).
- **Import/export:** CSV exports, and import of customers and expenses from **Zoho Books, QuickBooks, Xero**
  or any spreadsheet, with column mapping and a dry run.
- **Registers, review, AML and sanctions**: registers of beneficial owners and of partners or shareholders
  (Cabinet Decision 109/2023) with owner details, dated exports and Corporate Tax loss continuity (Art. 39). A review queue for
  records made by API tokens or members below accountant; an optional AML profile for dealers in precious
  metals and stones and for real-estate brokers (AED 55,000 cash threshold, linked payments, cases); and
  local sanctions screening against a list the company loads ([details](COMPLIANCE.md#registers-review-aml-sanctions-and-uae-pass)).
- Ownership registers preserve current entries and keep history for at least five years after dissolution or liquidation.
- AML cases support legal holds and five-year retention from the latest relevant event.

## Security

The full design is in [SECURITY-MODEL.md](SECURITY-MODEL.md); vulnerabilities are reported as
[SECURITY.md](../SECURITY.md) says.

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
  scanned in CI ([OPERATIONS.md](OPERATIONS.md)).

## Interface and installation

- A soft, modern PWA: installable, with a bento dashboard (bank accounts and their total, receivable and
  payable, revenue, expenses and profit from the books, receivables by age, VAT estimate, deadlines, recent activity), pill navigation, and a phone layout with quick actions and a
  bottom tab bar. Light and dark themes that follow the device (or a choice kept per browser), smooth page
  transitions and animated figures that turn off when the system asks for reduced motion.
- Full **Arabic RTL** interface and English, switchable at any time; the interface is also in **Russian, Chinese, Hindi and Spanish** (tax-return labels and printed documents stay in English and Arabic, as the FTA uses them).
- No business data is ever cached on the device.
- **One-file download for Windows, macOS and Linux**: Fiscenvo on your own computer with its own
  PostgreSQL, on this computer only unless you open it to your network (https with the install's own
  certificate) or to the internet behind your https tunnel ([download and run](GETTING-STARTED.md#download-and-run)).
- **Official signed releases and a user and auditor manual**: the version, commit and "official" or
  "community build" show in Settings, `/api/health`, PDFs and the FAF; releases are signed keylessly
  (Sigstore) and can be verified ([releases](RELEASES.md), [manual](manual/en.md),
  [hosting in the UAE](HOSTING.md)).
