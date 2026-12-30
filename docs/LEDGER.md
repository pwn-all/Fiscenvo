# Ledger and accounting

Fiscenvo keeps double-entry books without a second place to type numbers. Postings are
**derived** from the documents every time a report runs (issued invoices and credit notes, their
payments, expenses, fixed assets) plus the few things documents cannot carry: manual journal
entries, the fixed asset register and the chart of accounts. The books therefore always agree with
the documents, and editing a document corrects the books. Amounts are AED at the document's
exchange rate. Code: `backend/src/ledger.rs`; UI: **Accounting** (`/c/:cid/accounting`).

Posting rules hold from a day on. `companies.ledger_rules2_from`, named where it matters, is the day after the last day
closed or in an approved return when the company got the rules that name it; the days before keep the entries they were
closed or filed with. A year in its Tax Group's return, marked filed before those rules, counts too (`ledger::rules`).

## Returned foreign cheques

For sales and purchases a new return after exact settlement preserves the final AED rounding on the original
payment. The return reverses the actual cheque amount, reopens the debt at the document rate and posts the
difference on the return date (IAS 21.28). For example, two USD 1.05 payments at 3.6725 settle AED 7.71 as
3.86 and 3.85. Returning the second reopens AED 3.86 and accounts for one fils that day. Earlier returns
keep their original calculation. This leaves VAT conversion unchanged (VAT Decree-Law Art. 69 and Executive
Regulation Art. 61).

## Chart of accounts

Default codes (`ledger::acct`): 1000 Cash, 1010 Bank, 1100 Receivables, 1150 Accrued income,
1160 Marketplace clearing (money a marketplace collected and has not paid out, [MARKETPLACES.md](MARKETPLACES.md)), 1200 Inventory, 1250 Goods in transit (current asset, working capital), 1300 VAT recoverable, 1400 Prepaid expenses, 1450 Advances to suppliers ([PURCHASING.md](PURCHASING.md#supplier-advances)), 1460 Employee advances and loans ([PAYROLL.md](PAYROLL.md#loans-and-advances)), 1500 Property and equipment,
1590 Accumulated depreciation, 2000 Payables (also stock received and landed costs owed until their purchase posts, [ITEMS.md](ITEMS.md#ledger-postings-itemspostings)), 2050 Due to principals (what a disclosed agent billed for its
principals, below), 2100 VAT payable, 2150 Excise tax payable, 2200 Salaries payable,
2210 Employee reimbursements payable, 2300 Gratuity provision, 2310 Pension contributions payable ([PAYROLL.md](PAYROLL.md#pensions)), 2400 Deferred revenue and customer advances, 2500 Accrued expenses,
2600 Corporate Tax payable, 3000 Share capital, 3100 Retained earnings, 3200 Owner drawings,
4000 Sales, 4100 Other income, 5000 Cost of sales, 5100 Stock adjustments, 5150 Excise tax, 5160 Digital
tax stamps ([EXCISE.md](EXCISE.md#ledger)), 5180 Production costs absorbed (labour and overhead an assembly order
adds to the cost of the goods it makes, IAS 2.12, [ITEMS.md](ITEMS.md#kits-and-assembly)), 6100–7900 operating
costs (one per expense category, 6320 Staff benefits and 6305 Employer pension contributions among them, 7200 Depreciation, 7250 Capital purchases expensed on the cash
basis, 7260 Input VAT not recovered (partial exemption, below), 7350 Cash over and short: the counted minus the expected cash when a [POS](POS.md) register
session closes), 8000 Corporate Tax. Each bank account of the bank module has its own code (1010, 1011,
…, [BANK.md](BANK.md#ledger)), part of the chart under its name. Admins add custom 4-digit accounts (on a
code the chart does not show, a bank account's included); the first digit fixes the type (1 asset, 2 liability, 3 equity, 4 income, 5–9 cost).
A purchase (or each of its lines) can book its cost on a custom expense account instead of its category's
([PURCHASING.md](PURCHASING.md#lines)), and each invoice line its revenue on an income account of its own (the
item's sales account by default, else 4000). Income and expense lines carry the tracking dimension values of their
document line (branch, cost centre, department), and every report can be filtered or split into columns by them
([DIMENSIONS.md](DIMENSIONS.md)).

### Accounts reserved for a role

1105 Retention receivable, 2010 Retention payable, 1120 PDC receivable (cheques in hand), 1170 Undeposited funds, 1190 Margin deposits (restricted cash), 1250 Goods in transit, 1310 Input VAT
suspended, 1450 Advances to suppliers, 1460 Employee advances and loans, 2060 PDC payable (cheques issued), 2310 Pension
contributions payable, 2320 End-of-service scheme contributions payable, 2330 Leave salary provision, 2340 Air ticket
provision, 2610 Bank borrowings, 2620 Accrued interest payable, 4150 Interest income, 6305 Employer pension
contributions, 6320 Staff benefits, 6330 Leave salary, 6340 Air tickets, 6950 Bad debts, 7150 Interest expense, 1520
Right-of-use assets, 1592 Accumulated depreciation on rights of use, 2630 Current and 2640 Non-current lease
liabilities, 7160 Lease interest, 7210 Right-of-use depreciation, 7310 Unrealised exchange differences and 7370 Tax
penalties (`ledger::ROLE_ACCOUNTS`) are kept for a role: retention customers hold back on progress invoices and
retention held back on subcontractors' bills ([below](#retention)), cheques of the register held until they clear, and those
issued until the bank pays them ([BANK.md](BANK.md#cheques)), cheques and cash received and not yet deposited
([BANK.md](BANK.md#recorded-receipts)), margins, loans and their interest accrued ([FACILITIES.md](FACILITIES.md)),
ordered stock billed before delivery ([ITEMS.md](ITEMS.md#ledger-postings-itemspostings)), input VAT of
bills unpaid six months after the agreed payment date or written off by their supplier ([below](#input-vat-of-unpaid-bills)),
revaluation runs ([Exchange differences](#exchange-differences)), supplier advances and the `employee_benefits` category
([PURCHASING.md](PURCHASING.md)), pensions, savings schemes, leave salary, air tickets and employee loans
([PAYROLL.md](PAYROLL.md)), receivables written off ([Bad debts](#bad-debts); the code is computed when written off and
kept on the write-off), interest, where journals and bank lines book it and Corporate Tax reads net interest from ([CORPORATE-TAX.md](CORPORATE-TAX.md#interest)),
and penalties the FTA charges, booked by a voluntary disclosure or a journal and added back as fines for Corporate Tax
([TAX-FILING.md](TAX-FILING.md#voluntary-disclosures)). A company whose own account
already held one of these codes (made before the code was reserved, or restored from such a backup) keeps that account
as it is, with its balance: the role account then sits at the first of the nine codes after it, of the same type,
that is no default, role, bank-range or own account's code (4150 → 4151; `ledger::role_code`). The code is computed
from the company's own accounts, never stored. Own accounts are only ever added, never on a code the chart shows (the
chart shows every role account; `GET /ledger/accounts` gives it with `role`, its reserved code), and imports take
their codes under the same lock as `POST /ledger/accounts`, so a company's role codes never change. Every posting and
check reaches a role through `role_code`, never through the literal code: what is meant for the role never lands on
the unrelated account. When the company's own accounts hold all ten codes, the role has no account and what would book
to it is refused with `409 no_free_code` (an invoice with retention or releasing it, a bill's retention, goods billed ahead of delivery, a supplier advance or its application to a bill, a loan, a payroll run with
pensions, instalments, savings-scheme contributions, leave or ticket provisions, a staff-benefits line without an
account of its own, a bill to pay later, a supplier's bad-debt notice, or a bank facility's posting or bank line).

Bank-module codes: bank accounts 1010–1099, cash floats 1001–1009, credit cards 2020–2049 (`bank::bank_code_ok`).

### Input VAT of unpaid bills

A bill whose input VAT changes after its tax point (`StoredExpense::input_vat_changes`, [TAX-FILING.md](TAX-FILING.md#unpaid-bills-and-cash-payments))
books each change on its day, accrual basis, source `input_vat`: VAT taken back while the bill is unpaid six months
after the agreed payment date of each instalment, or after the supplier's write-off notice, moves from 1300 to 1310 Input VAT suspended (the company's
code of it), and back as the bill is paid; VAT the cash limit takes from a supply after its tax point, or gives back to
it, moves between 1300 and each eligible purchase line's cost account. Each line keeps its dimensions and its
Corporate Tax deductibility tag, even on a shared account (CT Law Arts. 32–33). Residual recovery is allocated by
input VAT within each box, with rounding on cumulative amounts. For a capital purchase the entry uses its expense
account because the asset register and 1500 keep the cost at the tax point. The ledger derives these entries
from the bill's payments and notices. A change that affects a closed date returns `409 period_locked`. Entries count
separately on each basis, including two identical transfers on the same day. For residual VAT, the adjustment uses
the amount recovered in the original VAT period. On the cash basis, input VAT reaches 1300 only on payment, so
the return lists these adjustments as entered and the ledger makes no separate entry.

**Adding a default account** is one row in `ROLE_ACCOUNTS` (reserved code, name, type) and nothing else: its code at
least ten from every other row's (the unit test `role_codes_stay_apart` checks it), so its ten codes are its own and
no company's role account moves. The defaults added before (2150 Excise tax payable, 5150 Excise tax, 5160 Digital
tax stamps, 7350 Cash over and short) stay as they are: a company's own account on their code keeps it and the
default account stays out of that company's chart. Moving them now would move postings of closed periods.

## Two bases

| | Accrual (default, IFRS / IFRS for SMEs) | Cash (Ministerial Decision No. 114 of 2023) |
|---|---|---|
| Revenue | On the date of supply ([below](#date-of-supply)), or spread by days over the invoice's service period (`period_start`–`period_end`) | When the payment is received, earliest receipt first whatever order they were recorded in, each split into sales and VAT in the invoice's proportion (the receipt that completes the invoice takes the rounding, so the parts add up to its sales and VAT); credit applied from a credit note takes that note's own lines, accounts and VAT off first ([below](#credit-applied-on-the-cash-basis)); money beyond the amount still due (e.g. two payment links both paid) is a credit on the customer (1100), not revenue or VAT, on both bases |
| Costs | On the expense date, or spread by days over the expense's service period | On `paid_at` (default: the expense date) |
| Ordered stock billed before delivery | From `ledger_rules2_from`, 1250 holds the billed cost until delivery or a short close | The payment clears its share of the goods from the day both payment and receipt are in the books |
| Advances to suppliers | An asset (1450) until applied to a bill | A cost of the day they are paid (7900 Other expenses); applied to a bill, they move to its accounts and 1300 ([PURCHASING.md](PURCHASING.md#supplier-advances)) |
| Capital purchases | Fixed asset (1500), depreciated monthly | Cost when paid (no depreciation) |
| Payroll | Pay at the run's month end through 2200 Salaries payable; gratuity provision (2300) | Net pay when the run is paid; no provision: gratuity is a cost when, and only as far as, money leaves a bank or cash account (10xx) against it, paid from 2300 or from another liability a journal moved it to first (e.g. 2200); money coming back (e.g. a reversed payment) undoes the cost |
| Asset sales | Gain or loss on disposal | Proceeds when received (4100) |
| Availability | Always | Revenue measured on the cash basis up to AED 3,000,000 |

The company setting is the default; every report and `profit_and_loss` can show either basis.
On the cash basis a chargeback first reduces excess payments held as customer credit. Only the part
that takes receipts below the amount due reduces sales and VAT. When upgrading, postings through
the last approved return or books closure retain their previous treatment.

#### Credit applied on the cash basis

Credit applied between an invoice and a credit note moves no money, and neither the credited part of the invoice nor
the note reaches revenue. What is received pays for what the credit leaves: the invoice's net, VAT, asset price,
charges collected for others and each income account and dimension, less the note's own, by the share of the note applied.
A supplier credit note does the same to a bill's costs, input VAT and self-assessed VAT, to the purchase's part of the
partial exemption and to the goods its payments clear ([ITEMS.md](ITEMS.md#ledger-postings-itemspostings)). Example: an
invoice of 1,000 standard-rated and 1,000 zero-rated (2,050) with the zero-rated line credited: the 1,050 received is
sales of 1,000 and VAT of 50. Credit applied after a receipt or a payment moves the difference on the day it is applied;
credit that settles a document alone books only what its accounts and VAT differ by. In a company with
`ledger_rules2_from`, entries before that day keep the split in the whole document's proportion; the first entry from
that day on takes the difference.

Credit applied between a document brought over from another app and one made here crosses the opening balance: its journal
holds the first in 1100 or 2000, sold or bought before the cut-over, while the cash books have nothing of the second yet. So
the one made here is settled out of 1100 or 2000 on the day the credit is applied, in its own proportion. Example: a new sale of
1,000 and 50 VAT is collected and credited, and the credit settles an old invoice of 1,050: Dr 4000 1,000, Dr 2100 50 / Cr 1100
1,050. Applied before `ledger_rules2_from`, it posted nothing.

When one journal clears several provisions, the cash books allocate the net payment once, in
order of gratuity, pension, savings contributions and accrued interest. A balance transferred to
another liability waits for payment. A refund unwinds the expense it originally settled.

### Date of supply

An invoice's entry (receivable, output VAT, revenue) is booked on its **date of supply** (`supply_date`, else the issue
date: `filings::tax_date`), the day its VAT return counts it (Federal Decree-Law No. 8 of 2017, Art. 25-26). An invoice
supplied on 28 December 2026 and issued on 5 January 2027 books its 2100 credit on 28 December: the Q4 2026 return and
the Q4 movement of 2100 agree, and the return's reconciliation with the books shows no timing difference
([TAX-FILING.md](TAX-FILING.md#reconciliation-with-the-books)). A deemed supply books its VAT on that day too. The date
of supply is never after the issue date (`422 supply_date: out_of_range`), and a credit or debit note has none: it is
booked on its own date. Issuing is refused when the date of supply is in a closed period (`409 period_locked`; a sale
billed after the return of that day was filed: [TAX-FILING.md](TAX-FILING.md#when-input-tax-is-recovered)).

For a fixed asset billed in the next quarter the register also uses the supply day. The gain or loss and output
VAT appear in the earlier quarter only. Both quarters reconcile to the FAF.

The rule is recorded on each document when it is issued (`booked_on_supply`); documents issued before it keep their
entry on the issue date (with their revenue moved to an earlier date of supply through 1150 Accrued income, and a fixed
asset's income on its date of supply, `asset_income_on_supply`), so closed books never move. The cash basis is
unchanged: revenue when received.

### Service periods ("advance payments")

A document whose period does not lie entirely in its own month is spread over the period by days,
one share per calendar month dated at the month's last day inside the period (rounding goes to the
last share; a rounded-up share never exceeds what is left, so no share is negative). Relative to the document date:

- shares after the document wait in **1400 Prepaid expenses** (costs) or **2400 Deferred revenue**
  (invoices issued ahead, customer advances);
- shares before the document are **2500 Accrued expenses** or **1150 Accrued income** until the
  document arrives.

Example (tested): AED 120,000 rent for 1 Jan–31 Dec 2027, paid on 20 Dec 2026.
Accrual: rent in 2026 = 0 and 1400 Prepaid = 120,000 at 31 Dec 2026; rent in 2027 = 120,000.
Cash: rent in 2026 = 120,000.

Every month a document's period reaches is one of its posting dates: an invoice is not issued, and an
expense not created, edited or deleted, while any of them lies in a closed period (`409 period_locked`,
[Amendments](#amendments)). A credit or debit note drafted from an invoice does not copy its service period
(only a summary invoice's, which PINT AE requires it to state, ibr-138-ae): a change of price is revenue of
the period it is made in (IFRS 15.88), so the note posts on its own date and never reaches back into the
invoice's months, which may be filed. The original summary period remains on a new credit or debit note
as a reference only. Existing issued notes keep their original revenue schedules.

### Expense payments

A purchase **paid when bought** credits the bank (or cash when `payment_method` is `cash`) on its tax point, or
on its `paid_at` (the day a cheque cleared, a credit card bill was settled) through **2000 Payables** on the
accrual basis; the cash basis uses that payment day only. A **bill** ([PURCHASING.md](PURCHASING.md#bills-and-payments))
credits 2000 on its tax point and each payment recorded on it debits 2000 and credits the account it left (a bank
account's code, 1000 cash, 1450 for an advance applied) on its own day; credit applied moves no money (the credit
note's own entry reduced 2000). Unpaid, a bill stays in 2000 whatever the date. On the cash basis each payment of
a bill recognises the same share of every line's cost and of its input and self-assessed VAT, each rounded on the
running total paid so the shares add up to the whole, the last payment taking the rest. Every posting date of a
purchase entered, edited or deleted (tax point, payment days, spread months) must lie in an open period. A payment
recorded on a bill or removed from it is refused in closed books, and in a filed VAT period only where it moves input tax.

**Which bank account.** Payments the bank reconciliation records post to the ledger account of the
statement's bank account (1010, 1011…): an invoice payment from a matched line (`Payment.account`), the
payment of an imported bill a line settles and an expense made from a line (`paid_account`). A payment typed
on an invoice can name the account it went to (`account`: a bank account, 1000 cash or 1170 Undeposited funds;
[BANK.md](BANK.md#recorded-receipts)), and a payment provider's receipts from its switch date go to its clearing
account ([BANK.md](BANK.md#payment-providers)). Other payments use 1010 (or cash, 1160, 2210 by their method).

**Deposits.** Money in hand (1000 Cash, 1170 Undeposited funds) that a bank line deposits stays on its own day in
its account, and a deposit entry (source `deposit`) moves it to the line's bank account on the line's date: Dr 101x /
Cr 1170, on either basis. A receipt typed as a bank payment moves instead to the line's account and date.

An expense paid by an employee (`payment_method: "employee"`, the receipts of an approved expense claim)
credits **2210 Employee reimbursements payable** on its date. The reimbursement (a matched bank line or a
paid payroll run) debits 2210 and credits the account the money left. On the cash basis the expense counts
only once reimbursed: its `paid_at` is set to the reimbursement date. See [EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md#ledger).

Reverse-charge and import VAT is booked as both input (recoverable part, 1300) and output (2100);
VAT that cannot be recovered is part of the cost, for every treatment. Import VAT paid at customs is paid
with the goods (bank or payables) and recovered (1300). Goods under a customs suspension or in a designated
zone carry no VAT; their release into the UAE is a second purchase marked *released* that books only the
VAT (1300, and 2100 or the bank), never the goods again ([TAX-FILING.md](TAX-FILING.md#imported-goods)).

### Partial exemption

A company with exempt supplies says what each purchase is used for ([TAX-FILING.md](TAX-FILING.md#partial-exemption)):

| Used for | Input VAT |
| -------- | --------- |
| Taxable supplies | 1300, recovered |
| Exempt supplies | Part of the purchase's cost (its expense account, or the asset) |
| Both (residual) | 1300 with the purchase; at the end of its VAT period the part the period's percentage does not recover moves to **7260 Input VAT not recovered** except the share in new capital purchases (below) |

The yearly correction (Executive Regulation Art. 55(9)-(10)) and the actual-use adjustment (Art. 55(11)) post the
difference between 1300 and 7260 on the first day of the next tax year (the year's last day after deregistration),
once the year has ended: more recovery credits 7260, less debits it. Capital assets scheme adjustments (Art. 58) post
the same way on the day of the return that reports them: the first day of the next tax year, or the disposal date for
the years left after a sale ([TAX-FILING.md](TAX-FILING.md#capital-assets-scheme)).
These entries (source `vat_recovery`, SourceType `General Journal` in the FAF) are derived from the
purchases, invoices and VAT calendar like every other posting, on both bases, and use the same figures as
the VAT return; without a VAT calendar they are not made and residual VAT stays in 1300.
On the cash basis each purchase's share of the adjustment moves only as it is paid, on the later
of the adjustment date and the payment date. A cheque counts when cleared. The VAT return keeps
the allocation for the original VAT period (Executive Regulation Art. 55).

## Exchange differences

Documents and their VAT stay at the document's rate (Decree-Law Art. 69). A payment carries the rate it was worth
(`rate`, AED per unit): typed, implied by the bank line that recorded it, or the day's rate of the company's provider
([FX-RATES.md](FX-RATES.md#exchange-differences)). What it settles of the receivable or payable is at the document's rate;
what reached or left the bank at its own; the difference is a **realised exchange difference** on **7300** (IAS 21.28),
in the payment's entry, on both bases:

| Paid | Debit | Credit |
| --- | --- | --- |
| A USD 1,000 invoice at 3.6725, received at 3.6700 | Bank 3,670.00, 7300 2.50 | 1100 3,672.50 |
| The same received at 3.6800 | Bank 3,680.00 | 1100 3,672.50, 7300 7.50 |
| A USD 100 bill at 3.6725, paid at 3.7000 | 2000 367.25, 7300 2.75 | Bank 370.00 |

A refund on a credit note and a supplier credit note's money back work the other way round. **Credit applied**
between an invoice and a credit note at different rates is accepted: the invoice books the difference on the day it is
applied (its receivable at its rate against the credit at the credit note's), so 1100 nets to zero once both are
settled; a supplier credit note applied to a bill (by hand or set off in a payment batch) the same on the bill's side
(2000). **An advance paid before the bill** it is applied to leaves 1450 at its own rate, and that part of the bill costs what
was paid for it (IFRIC 22.8, `ledger::paid_ahead`): the difference is in the bill's cost accounts (or the cost of its asset, or
month by month over its service period), shared over its lines by their cost, from the day it is applied, and in the price of the
goods the bill covers ([ITEMS.md](ITEMS.md#ledger-postings-itemspostings)). Only an advance paid after the bill, or after the goods
it pays for came in, which settles a debt, makes an exchange difference. Example: EUR 10,000 of goods billed at 4.104286, 4,000 of it paid ahead at 3.90, cost
15,600.00 + 24,625.72 = 40,225.72. An application saved without the day its advance was paid (`paid_on`) takes it from the advance, and
a bank match that dates the advance dates it on its bills too. Advances applied before `ledger_rules2_from`, on a bill brought over or on a lease's bill keep
the difference on 7300. On the cash basis applied credit books no exchange difference, unless one side was brought over (its opening balance is in 1100 or 2000). Payments recorded before rates were kept have none and post at
the document's rate.

The payment or credit application that clears the balance takes the remaining fils. A later
overpayment leaves that allocation in place. For imported invoices the balance starts at its
actual AED opening amount. Settlements already posted in closed or approved periods when this
rule was introduced keep their original amounts.

**Revaluation runs** (`POST /ledger/fx-revaluations`, Accounting → Settings → Exchange revaluation) restate, at the end
of a day, what the books hold in other currencies (IAS 21.23 monetary items): what invoices and credit notes leave open
in 1100 that day (less payments and refunds, and what is written off as a bad debt and not recovered) with the
retention they withhold upfront still held in 1105, open bills and supplier credit notes (2000) and supplier
retention still payable (2010), and purchases paid on a later day than bought (a credit card settled since), unless an
employee paid (runs from `ledger_rules2_from` on), and goods received at their own rate and not billed yet (2000; a run keeps
in `receipts` that it includes them, saved runs without it stay as they are). Example: EUR 1,000 received at 4.00 is owed as
4,000; a run at 4.10 restates it to 4,100 and the goods stay at 4,000. The carrying value is the posted AED amount less the actual settlement
entries, including rounding. The run also restates foreign-currency bank, card and clearing accounts (their opening balance and the
lines matched or posted, including receipts explicitly entered in that bank currency before reconciliation and, in runs that
keep `cheques`, cheques marked cleared by hand from that day until a bank line takes the marking over; in runs that keep
`moved`, money the line of another own account moved there until the day of its own line, purchases paid at once, from their
own day until that of the bank line matched to them, and
payments of documents in another currency or without an account: [BANK.md](BANK.md#balances-and-totals)) at the rates they were posted at: a line categorised or matched
before the account's rate changed keeps the rate it had, and so does the opening balance. All at the run's closing
rate (typed, else the Central Bank of the UAE's for that day); the first run, and the period-end checklist, find
currencies held only in bank accounts too. The difference posts to **7310 Unrealised exchange differences** (source
`fx_revaluation`, one entry per currency) and is **reversed the next day**, so the settlement later books the whole
difference as realised. Example: an open USD 1,000 invoice at 3.6725 revalued on 31 December at 3.6800 posts 7.50 to
7310 that day and takes it back on 1 January; paid at 3.6900 on 10 January, 17.50 is realised. Runs are accrual only
(the cash basis books money only), one per day (`409 conflict`), and refused (and kept) when the day or the next is in
closed books (`409 period_locked`). The FX report (`GET /ledger/reports/fx`, Accounting → Reports → Exchange
differences) gives the realised and unrealised amounts per currency with what makes them up, transfer spreads and
employee claim differences included; unrealised amounts appear on accrual only. The general ledger shows each
receivable, payable and payment line's amount in the document's currency (`fcy`). This includes post-cutover
settlements of imported invoices and bills from the company's ledger rules date. The FX report includes
realised differences on retention release invoices and on their credit notes under `retention_release`. On the cash
basis it follows the cash books: a cheque counts on the day it clears, and retention releases and credit applied
are left out except credit applied between an imported document and one made here.

## Fixed assets

The register holds manual assets (cost, acquisition date, residual value, useful life in months,
the account they were paid from) and every expense marked **Capital purchase**, whose cost, date and
life come from the expense. The default class uses 1500/1590/7200 and straight-line monthly depreciation from the month of acquisition, dated
at month ends; the last month takes the rounding. A disposal stops depreciation (months ending after
the disposal date are not depreciated) and books the gain (4100) or loss (7900). Depreciation is
derived, not run: a change to an asset is refused when it would alter any of its entries, on either
basis, dated in closed books (`409 period_locked`); recording the disposal of an asset bought on a
closed day is fine as long as the disposal and the depreciation it stops fall after the closed books.

### Asset classes and changes in value

An admin creates a class for tangible or intangible assets. Use separate custom asset accounts for cost and
accumulated depreciation and expense accounts for depreciation and impairment, or the defaults (impairment
uses 7900). The register snapshots the class. Omitting `class_id` keeps the historical default class and rounding.
Purchases select their class on the expense. Set `in_use_from` to the date available for use (IAS 16.55),
and optionally record `tag`, `location` and `custodian`. A blank method inherits the class method.

- `straight_line` spreads depreciable cost over useful life. `declining_balance` applies annual percentage
  `rate` to opening book value in twelve instalments, with the remaining depreciable balance in the last month.
- `units_of_production` uses `total_units` and month-end `production` counts. Unused capacity carries no charge.
- Enter `production`, `impairments` and `partial_disposals` as separate lists of `{date, amount}` in increasing
  date order. Month-end depreciation precedes same-day changes. Positive impairment debits expense and credits
  accumulated impairment. Negative amounts reverse losses up to the carrying amount without impairment
  (IAS 36.117). For a partial retirement without proceeds, enter the component's original cost. Its share of
  accumulated charges is released and its net carrying amount expensed. Future depreciation uses the revised base.
- What an advance adds to or takes off the cost after the last month of the asset's life, and what it takes off beyond the
  carrying amount, is depreciation of the day it is applied: the carrying amount never goes below zero.
- The [IAS 16](https://www.ifrs.org/issued-standards/list-of-standards/ias-16-property-plant-and-equipment/)
  paragraph 73 roll-forward reconciles opening net book value, additions, disposals, depreciation and impairment
  to closing book value by class. Compare dedicated class accounts against the accrual trial balance, excluding
  unrelated journals. With [corrections by adjusting entries only](#corrections-by-adjusting-entries) on, the class,
  method, rate, units and date available for use stay as posted and the entries already in the three lists stay as
  they are; tag, location and custodian stay editable, and the next production month, impairment or partial
  retirement is added after the last one, like a first disposal.

New capital purchases include the unrecovered residual input VAT in depreciable cost at the acquisition VAT
period's percentage (IAS 16.16(a)). AED 100,000 plus AED 5,000 VAT at 40% recovery gives cost AED 103,000
and AED 2,000 recoverable. This reclassifies the period expense on accrual books. Box 9, subsequent annual
wash-ups and capital-assets-scheme adjustments keep their existing treatment. Older purchases keep 7260.

### Leases

Select full IFRS in Accounting settings to enable the register. MD 114/2023 Art. 4 allows IFRS for SMEs
where revenue does not exceed AED 50 million. Choose the framework actually used. Switching away is blocked
once leases exist. An accountant records `name`, first-of-month `start`, `term_months` (1–600 including
reasonably certain options), fixed AED `payment` excluding VAT in arrears, `annual_rate` as a percentage,
optional `incentive` deducted from the first payment and `options` notes. Annual payments require whole
years. With `monthly: true`, the monthly rate is the annual rate divided by twelve. An elected `exemption`
of `short_term` (up to 12 months) or `low_value` leaves rent expensed. Check eligibility before electing.

Under [IFRS 16](https://www.ifrs.org/issued-standards/list-of-standards/ifrs-16-leases/) paragraphs 26,
36 and 45, accrual books recognise the present value as a right of use and a liability. The schedule shows
contractual maturities and splits principal due within twelve months from later amounts. Each month's entries
include straight-line depreciation and interest (annual interest spread over the payment year). Link the
landlord's single rent purchase with `lease_id` to debit the current liability while preserving invoice VAT.
Only the VAT-exclusive amount settles that liability. Blocked VAT is expensed in 7260 and the
recoverable share follows the usual input VAT rules.
Actual bills drive settlement, so reconcile their net amounts to the schedule. Cash books expense rent when paid.
Remeasure on a later payment-period boundary with replacement terms for the remaining term. Earlier months
stay intact. Handle scope reductions, variable consideration and irregular payments separately. A lease entered
by mistake can be deleted with its entries while no purchase is linked to it, none of its entries is in closed
books and corrections by adjusting entries only is off (`409 lease_in_use`, `period_locked`,
`adjusting_entries_only`). Saving or restoring a rent purchase locks its lease until the purchase is
recorded. For new and remeasured terms the principal due within twelve months has a floor of zero.
Interest accruing during a rent-free interval cannot create a negative current balance. If removal finishes first, the purchase is refused with `422 lease_id: invalid`.

### Selling a fixed asset

**Total loss handed to an insurer.** Without separate consideration this transfer is outside VAT
(FTA Directive 6/2026, 18 November). Neither the insurance compensation nor the insurer's valuation is a sale price.
Write off the asset with no proceeds, record the payout on the bank line as `out_of_scope` and attach the loss
and settlement evidence. Invoice only a separate sale. The insurer accounts for its own subsequent sale.

A sale of a business asset is a supply (Federal Decree-Law No. 8 of 2017 Art. 5): it needs a tax invoice and
its VAT. It is made on an invoice line that names the asset (`asset_id`, the register's id: a manual asset or
a capitalised purchase), standard-rated, zero-rated or exempt (a residential building, bare land). A company that is not
registered for VAT on the date of supply sells it in category O, out of scope (standard- and zero-rated lines are refused:
`requires_vat_registration`); a registered one is refused O on issue (`lines.N.tax_category: invalid`; test
`a_company_outside_vat_sells_a_fixed_asset_out_of_scope`). **Sell on an
invoice** in the asset's form opens such an invoice. When the invoice is issued, in the same transaction:

| Where | What |
| ----- | ---- |
| Invoice (accrual) | Receivable and VAT (2100) as on any invoice, on the date of supply ([Date of supply](#date-of-supply)); the line's net to **4100 Other income**, not 4000 Sales (an invoice issued before entries were booked on the date of supply kept its entry on the issue date and its asset income waited in 1150 Accrued income) |
| Register | The asset is disposed of at the invoice's tax date with the line's net (AED) as proceeds (`sale` on the asset). The disposal entry debits 4100 with those proceeds instead of the bank, and books cost (1500), accumulated depreciation (1590) and the gain (4100) or loss (7900) as before: 4100 keeps only the gain |
| Cash basis | The receipts credit the line's share to 4100 (no sales); the register posts no disposal of its own |

For newly issued invoices, each document allowance or charge is shared by the eligible lines of its own
VAT category in proportion to their net prices (VAT Decree-Law Art. 39, IFRS 15.81). Amounts collected
for others are separate. The adjusted asset value determines disposal proceeds and the capital asset
exclusion from input tax apportionment. Previously issued documents keep their original allocation.

So the income, the bank and the VAT are counted once, and box 1 (or 4) and the FAF supply listing carry the sale.
The income is booked on the date of supply, the day the disposal takes the asset out (IAS 16.67-71; CT Law Art. 20):
a van with a net book value of 55,000 delivered on 28 December 2026 and invoiced on 5 January 2027 for 50,000 shows
its 5,000 loss in 2026 and nothing in 2027 (`tests/vat_recovery.rs`). Invoices issued before this rule keep their
income on their issue date (`asset_income_on_supply`, frozen on issue), so closed books never move.
An asset already sold or disposed of is refused (`409 asset_disposed`); the sale cannot predate its acquisition
(`422 issue_date: out_of_range`). In the register a disposal with proceeds is refused (`422 proceeds:
invoice_required`): only a scrapping or write-off (no proceeds) is recorded there, or a transfer with the business,
which is no supply (Decree-Law Art. 7(2)): its price with **Went with the business on** the same day under the
capital assets scheme ([TAX-FILING.md](TAX-FILING.md#capital-assets-scheme)). Disposals recorded with
proceeds before this rule are kept as they are (no VAT was charged by Fiscenvo on them: the sale's own invoice,
if any, was issued as an ordinary sale); editing other fields of such an asset is not refused.

**Credit and debit notes.** A credit note of that invoice keeps the asset line and debits 4100 with the amount
credited. A price reduction alone leaves the asset sold. To take it back, issue a credit note for cancellation
or return (VAT Law Art. 61(1)(a) or (d)) for the remaining consideration, including debit notes. A credit or
debit note cannot predate the disposal (`422 issue_date: out_of_range`). The disposal entry
stays on its day and its reversal (`Asset returned`) is posted on the credit note's, and depreciation goes on from
there, skipping the months it was away (the rest of its life follows). A partial credit note only reduces the
income. A debit note adds to the proceeds' income only. An asset an invoice sold cannot be reversed, deleted or
un-capitalised while the sale stands (`409 sold_on_invoice`); an asset taken back once is not sold on an invoice
again. Record a zero-proceeds write-off after the return (IAS 16.67). Invoice issue and register changes lock the purchase before its asset row. Under the capital assets scheme the sale sets the disposal treatment: taxable for
a standard-rated or zero-rated line, exempt for an exempt one ([TAX-FILING.md](TAX-FILING.md#capital-assets-scheme)),
kept with the sale (`sale.disposal`). A return clears the register's treatment; the years the sale settled stay in
its return and their reversal is reported on the credit note's date. Any invoice or credit note with an asset line
is refused (`409 period_locked`) when it would change a scheme entry dated in a closed period. Asset lines need full
Accounting access ([SECURITY-MODEL.md](SECURITY-MODEL.md#access-per-area)).

### Retention

Retention ([SALES-ORDERS.md](SALES-ORDERS.md#retention)) waits in 1105 Retention receivable, accrual basis,
source `invoice` and `retention`; the code is frozen on the document when it is issued (`InvoiceDoc::retention_account`).

| Event | Entry |
| --- | --- |
| Invoice, retention with VAT upfront | Dr 1100 the total less what is held, Dr 1105 what is held, Cr 4000 net, Cr 2100 VAT on the whole |
| Its release (`retention`, on its date) | Dr 1100, Cr 1105 (at the invoice's rate; the last one takes what is left in AED) |
| Invoice, VAT on release | Dr 1100 the total due, Dr 1105 the net left off, Cr 4000 the work certified, Cr 2100 VAT on what is billed |
| The release's tax invoice | Dr 1100 with its VAT, Cr 1105 at the rate the retention came in at (the last release takes what is left in AED), Cr 2100; a different rate is an exchange difference (7300) |
| Write-off (`retention`) | Dr 6950 Bad debts (the company's code of it), Cr 1105 |

Work certified is revenue when certified whatever is held (IFRS 15.105-107: a contract asset until the customer owes
it). On the cash basis retention moves nothing until it is paid. On bills, retention held back is a payment
(`method: "retention"`): Dr 2000 / Cr 2010 Retention payable, and its release Dr 2010 / Cr 2000, no money moved and
nothing on the cash basis ([PURCHASING.md](PURCHASING.md#retention)).

**Loyalty points** redeemed at the till ([POS.md](POS.md#loyalty-points)) are a payment of the sale out of 2400
Deferred revenue and customer advances, where the points earned wait as a liability (IFRS 15.B39-B43).

## Credit notes, refunds and supplier credit notes

- **Accrual:** a credit note reverses its invoice's entry on its date (debit sales and output VAT,
  credit receivables), not over the invoice's service period ([Service periods](#service-periods-advance-payments)).
  A refund recorded on it debits receivables and credits the bank or cash.
- **Cash:** a credit note counts when the money goes back: each refund debits sales and output VAT
  in proportion and credits the bank.
- An **overpayment refunded** (money paid beyond an invoice's total, given back to the original payment
  through its provider without a credit note, docs/API.md "Online payments") debits receivables (the
  customer's credit) and credits the bank on the day it is confirmed, on both bases: sales and VAT never
  included it. A payment of that invoice cannot be removed while the rest paid beyond its total would no
  longer cover its refunded or pending overpayment refunds (`409 overpayment_refunded`).
- **Applied credit** (a credit note set against an open invoice of the same customer) moves no money:
  it is skipped on both sides, so the receivable nets to zero (accrual) and neither the credited part
  of the invoice nor the credit note ever reaches revenue (cash), unless one of them was brought over
  ([above](#credit-applied-on-the-cash-basis)).
- A **supplier credit note** expense posts the entries of the same purchase with debits and credits
  swapped; its totals are negative, so it lowers costs, input VAT (VAT 201 box 9) and Corporate Tax
  figures. It cannot be a capital purchase.
- **Deposits** (tax invoices for advances on a sales order, [SALES-ORDERS.md](SALES-ORDERS.md#deposits-tax-invoices-for-advances)):
  on the accrual basis their net is credited to **2400** (a contract liability, IFRS 15.106), not sales; the
  final invoice's deduction lines (quantity −1) debit 2400 and its sales line carries the supply's full net,
  so 2400 nets to zero once the advance is deducted; in another currency at the deposit's exchange rate, the
  sales line taking the difference (IAS 21.23, IFRIC 22). A credit note of a deposit debits 2400. On the cash
  basis an advance is sales when received, like any invoice.
- **Delivery notes** post the cost of the goods delivered (Dr 5000 / Cr 1200, source `delivery`) on the
  delivery date; the invoice that bills them moves no stock ([ITEMS.md](ITEMS.md#ledger-postings-itemspostings)).
- **Landed costs** (freight, duty, insurance, clearing on received goods) are split once, on their date: the
  share of the receipt's units still in stock (first in, first out per location) Dr 1200 Inventory, the share
  of those already gone Dr 5000 Cost of sales, both Cr 2000 until the purchase posts (IAS 2.10–11, 2.34; as
  Odoo applies them to the remaining valuation layers). Later sales, returns, transfers and counts never split
  them again; the capitalised part moves with the average cost. Not in a closed period; cancelling one
  removes exactly what it posted ([ITEMS.md](ITEMS.md#landed-costs)).
  On cash books, receipts and landed charges draw on the same payment. Each clears its share of the
  amount actually posted to its cost account and dimensions, including any rounding on the bill.
- **Debit notes** are additional invoices (VAT Decree-Law Art. 62(1)): a sales debit note posts like
  any invoice on its own date (receivables, sales, output VAT) and a **supplier debit note** like any
  purchase. Both keep a reference to the invoice they raise ([E-INVOICING.md](E-INVOICING.md#debit-notes)).

### Bad debts

**Allowance before write-off.** Review the aged receivables at each reporting date. Under IFRS 9.5.5.15
use lifetime expected credit losses for trade receivables and contract assets without a significant financing
component. For those with significant financing this simplified approach is a policy choice. Under IFRS for SMEs
11.21–22 recognise impairment on objective evidence of a loss. Estimate it outside the app. Create a separate
current asset account for the allowance, debit Bad debts (role 6950) and credit the allowance for the increase.
Reverse decreases. This journal leaves 1100, the customer's open amount and VAT unchanged. On actual write-off,
reverse that debt's allowance against Bad debts and use the invoice write-off so the expense counts once.

A receivable written off as a bad debt ([TAX-FILING.md](TAX-FILING.md#bad-debt-relief)) posts on the write-off's date
(source `bad_debt`, FAF `AR Cancel`; `ledger::write_off_postings`, called by `invoice_postings`): Dr 6950 Bad debts the
net share, Dr 2100 the VAT relieved (Decree-Law Art. 64(1)), Cr 1100 the amount. A payment received after it books as
any payment (Dr bank, Cr 1100) and the part that recovers the write-off comes back (source `bad_debt_recovered`, FAF
`AR`): Dr 1100, Cr 6950 its net share, Cr 2100 its VAT, due again. Amounts in AED at the document's rate; the VAT is the
document's in proportion, rounded on the running total so the parts add up to it, and a recovery of everything left
takes exactly what was relieved. Accrual basis only: the cash basis never booked the unpaid receivable or its VAT, and
books a payment after a write-off like any receipt (sales and VAT when received). The return's reconciliation with the
books counts these entries in the period of their own date, whichever return holds the invoice.

## PINT AE special scenarios

Postings for the scenarios of [E-INVOICING.md](E-INVOICING.md#profit-margin-scheme) (tested in
`tests/pintae_scenarios.rs`):

- **Profit margin scheme.** The document shows no VAT, but VAT is owed on the margin (Executive
  Regulation Art. 29): the invoice debits receivables with the total and credits output VAT (2100) with
  the VAT on the margins (`totals.margin_vat_aed`) and sales with the rest. Example: a used car sold for
  20,000, bought for 10,000, and one sold for 5,000, bought for 20,000: Dr 1100 25,000 / Cr 2100 476.19 /
  Cr 4000 24,523.81. On the cash basis each receipt splits in the same proportion. Goods bought for the
  scheme are expenses with the treatment `margin_goods` (no input VAT; the cost is the price).
- **Disclosed agent billing.** The sale is the principal's (Decree-Law Art. 9(1)): what the buyer owes
  is collected for the principal, never our revenue or VAT. Accrual: Dr 1100 receivables / Cr **2050 Due
  to principals**, the whole total; the buyer's payment clears 1100 as usual. Cash basis: each receipt
  debits the bank and credits 2050. Our commission is an ordinary invoice to the principal (sales and
  output VAT); paying the principal what is left is a bank line categorised to 2050, or a journal that
  sets the commission invoice off against 2050 (Dr 2050 / Cr 1100).
- **Self-billing.** A self-billed invoice is a purchase: issuing it books an expense (its category,
  supplier, net, VAT), whose postings are those of any purchase (Dr cost and 1300 input VAT / Cr bank,
  or 2000 when paid later). The self-billed document itself posts nothing, so it is never counted twice.
  A self-billed credit note books a supplier credit note expense (the same postings reversed: Dr bank or
  2000 / Cr cost and 1300). While its invoice's purchase is a bill still owed, the credit is applied to it when
  issued, so 2000 falls by the credit at once and the bill's payments take only the rest from the bank; otherwise
  the refund counts on its own date (E-INVOICING.md "Self-billed credit notes").

### Discounts and charges on the whole document

A discount or charge on the whole document ([E-INVOICING.md](E-INVOICING.md#discounts-and-charges-on-the-whole-document))
is part of the document's net: sales (4000) take the lines less the discounts plus the charges, output VAT (2100) the
VAT of each category after them, receivables the total. Example: AED 1,000 of goods less 5%: Dr 1100 997.50 / Cr 4000
950 / Cr 2100 47.50. Revenue is the consideration net of discounts (IFRS 15.47, 15.51), so no separate discount
account is needed.

### Charges collected for others

A charge collected for someone else (`on_behalf`: the Tourism Dirham a hotel collects for the government) is no
revenue of ours (IFRS 15.47: amounts collected on behalf of third parties are excluded from the transaction price):
accrual, it is credited to **2050 Due to principals** in the document's entry; cash basis, each receipt credits 2050
with the same share. Paying it over is a bank line categorised to 2050. Reports that read the documents (invoices,
customer revenue) leave it out of revenue; the VAT rows keep it in its category (out of scope, `O`). Example: a room
of 900 with a 7% municipality fee of 63 (standard-rated) and a Tourism Dirham of 20: Dr 1100 1,031.15 / Cr 4000 963
/ Cr 2100 48.15 / Cr 2050 20.

### Deemed supplies

A deemed supply (Decree-Law Art. 11, transaction flag 2, [E-INVOICING.md](E-INVOICING.md#deemed-supplies)) owes
output VAT on goods at cost (Art. 37). For services use market or comparable value divided by (1 + last year's
net profit margin, sector average if unavailable) times last year's share of direct and indirect costs bearing
input tax (FTA Directive 5/2026, 20 July). Nobody pays the invoice. Issuing books only the VAT,
the same on both bases, on the issue date: Dr **7900 Other expenses** (the cost of a gift or a sample), or Dr
**3200 Owner drawings** when the recipient is the company itself (its own TIN: private use, goods held at
deregistration) / Cr 2100. No revenue (4000), no receivable (1100): its balance is zero, so it never reaches
reminders, customer statements, the aging or payment links. Goods taken from stock leave it at cost as on any
sale. A credit note of it takes the VAT back. Example: gift hampers that cost 1,000: Dr 7900 50 / Cr 2100 50;
VAT 201 box 1 shows 1,000 and 50. Reports count no revenue for it, only its VAT. The rule is recorded on each
document when it is issued (`deemed`); documents issued before it keep the revenue and receivable they were booked
with, and a credit or debit note books as the invoice it corrects. Billed as a disclosed agent (flag 6), the tax is
the principal's: nothing is booked.

## Journals

Balanced manual entries (opening balances, accruals, corrections). They are never edited or deleted:
**Reverse** posts the opposite entry, so the audit trail stays complete (once: a second reversal, also
one sent at the same moment, gets `409 already_reversed`), dated today or on the `date` given: the screen asks for
it, so an accrual of 31 December typed back on 20 January is reversed on 1 January. Neither a journal nor its
reversal can be dated in closed books (`409 period_locked`); a year-end adjustment of a quarter whose VAT return is filed can. **Reverse and re-enter** in the
journal list opens a copy to correct and save once the reversal posts. While a reversal waits for approval,
the original stays in the books (`reversal_pending: true`, `reversed: false`). After approval, choose **Copy**
on the original to enter the correction. Rejection makes **Reverse** available again.

A manual journal (also one the assistant posts) cannot touch the VAT accounts 1300 and 2100 (`422
lines.N.account: vat_account`): the VAT return reads documents, so VAT booked by a journal would be in the books
and in no return. VAT comes from invoices and purchases, payments to the FTA are bank lines on 2100, and a
correction of a filed return is entered on a later return ([TAX-FILING.md](TAX-FILING.md#income-outside-invoices)).
Reversing an older journal that touched them stays possible.

One journal per company may touch them: the **opening journal** of a move, which brings over the VAT owed (2100) or to
be recovered (1300) of earlier periods. It is dated on the cut-over, before any invoice, purchase, booked bank line or
filed return of the company, and on the cut-over of the open items when they are already here. Another is refused until
that one is reversed. It is entered in the app or through the API, never by the assistant. The VAT is in no return here;
each return's reconciliation shows it apart ([TAX-FILING.md](TAX-FILING.md#reconciliation-with-the-books)), and a bank
line on 2100 clears it (test `an_opening_journal_brings_over_the_vat_owed`).

When the company's rules ask for it ([PURCHASING.md](PURCHASING.md#approvals): accountants always, admins above an
amount, the owner never), a new journal or reversal waits for an admin or the owner other than its maker (`202 {
id, approval: "pending" }`): it is listed (`posted: false`, `approval`) but is in no report, trial balance or return
until approved; approving posts it (`POST /journals/:id/approve`, refused into closed books), a rejected one never
posts and is not reversed (`409 not_posted`).

### Recurring journals

Accruals, allocations and other entries that repeat (Accounting → Journal → **Recurring journals**,
`/ledger/recurring-journals`): a schedule holds the entry (memo, lines; not the VAT accounts 1300 and 2100) and its cadence as
recurring invoices do; each run of the automation posts it dated on the run (a monthly accrual: start on a month's last
day). With `reverse` the entry is reversed on the first day of the next month in the same run (`auto_reversal` on the
reversal, which posts with its journal and waits for approval with it). Each date is made once, also by two runs at the
same moment, and no copy of a month is made again once it is done; a run dated in closed books is not made: the schedule
pauses with the reason and that date is skipped, so resuming it goes on with the next one (the closed month is not made
later). A filed VAT return stops only an entry on Input VAT suspended (normally 1310). Edits of a schedule are in the amendment
history as `recurring_journals` (recurring bills: `recurring_bills`), each in its own area.

## Amendments

The FTA's Tax Accounting Software checklist asks that recorded entries are protected once a period is
closed, that amendments go through adjusting entries, and that each amendment records the person, the
date, the previous and the current entry. Fiscenvo derives the books from documents, so it draws the
line at **posting**:

| Record | Before it is posted | Posted | Correction of a posted record |
|---|---|---|---|
| Invoice, credit note | Draft: editable | Issued: immutable | Credit note (or a new invoice) |
| Journal | – | On save: immutable | Reverse, then a new journal, both dated after the closed books |
| Expense, supplier credit note | Editable until its VAT period is filed or the books are closed over it (an edit that needs approval goes back to the approvers); with [corrections by adjusting entries only](#corrections-by-adjusting-entries) on, only its non-posting fields | Locked (`409 period_locked`, also for trash and restore) | Supplier credit or debit note, **reverse and re-enter**, or a journal dated after the closed books |
| Stock movements, landed costs, assembly orders, the per-location costing date, transfers, stamp range costs, POS session close (today) | – | Locked in a filed VAT period and in closed books | As above |
| What no VAT return reads ([two locks](#closing-the-books)): payments and applied credit of invoices and bills (a card payment or refund a provider reports for a closed day is booked on the first open day after it), bank reconciliation (match, categorise, reset), cheques, journals, loans and guarantees, leases, revaluations, fixed asset entries (acquisition, depreciation, disposal), payroll runs (create, import, approve: the month end; paid: the payment date) | – | Locked in closed books; in a filed VAT period only where it moves VAT | As above |

A period is **closed** for what its VAT return reads when that return is filed, and for everything when it lies on or
before the "close the books" date ([below](#closing-the-books)); every module checks it through the same functions
(`filings::ensure_unlocked` for both, `filings::ensure_books_open` for closed books alone, `backend/src/filings.rs`).

Deleting an expense that was ever booked (even if an edit sent it back for approval) in an unfiled period
voids it: it leaves the books and returns but is kept, with its history, and never purged; expenses that
never left the approval queue go to the ordinary 30-day trash
([API.md → Trash](API.md#trash-mandatory-recycle-bin)).

An edit of an unfiled record is not an adjusting posting: the books are derived again from the
corrected document, as they would be if it had been entered correctly. What keeps it auditable is the
**amendment history**: every change keeps who made it, when, through which API token or connector, and
the previous and the new version of the record, written in the same transaction as the change
(`revisions`, sealed with the company key; `backend/src/revisions.rs`). This covers expenses (supplier
TRN included), invoice drafts and the payments, applied credit and e-invoice status of issued documents,
customers, items, bank line categorisation and matching, fixed assets, and the tax master data: the
company profile (TRN, VAT registration), tax settings (VAT periods, Corporate Tax year), the Corporate
Tax profile and the ledger settings (basis, accounts). The records whose changes move money or decide who
approves keep it too: supplier profiles (bank details included) and their checks, employees (pay, bank
details and WPS person ID, from Payroll or People; readable only by members who reach payroll), bank rules (made and deleted: they book lines on their
own), the approval thresholds of purchases and supplier payments, recurring invoices, draft purchase orders, sales
orders (their edits while nothing is delivered or invoiced), draft payroll runs (variable pay, deductions, leave;
readable only by members who reach payroll), and the supplier verification policy. Creating a record is not an amendment; the audit log records it. The web app shows it as **History** on each of these records, and
`GET /api/companies/:cid/history/:kind/:id` returns it (docs/API.md).

Why not post every edit as a dated adjustment: the VAT return and the FAF report a purchase in the
period of its tax date. An adjustment dated on the day of the edit would move part of a purchase into
another period than its invoice, which the return must not do. A correction after filing belongs in a
later return or a voluntary disclosure ([TAX-FILING.md](TAX-FILING.md), "Corrections after filing"),
which the lock enforces.

## Corrections by adjusting entries

FTA checklist 2.23 asks that amendments to recorded entries are made only through adjusting entries. An
owner or admin can make Fiscenvo work that way: **Accounting → Settings → Corrections by adjusting entries
only** (`PUT /ledger/settings { adjusting_entries_only }`). It is off by default;
**switch it on for FTA-accredited use**. A company created in the web app's onboarding as
VAT-registered starts with it on (`adjusting_entries_only: true` on `POST /companies`), and the *Corrections by
adjusting entries* step of Set up services shows it; Tax → Archive → *Certification readiness* shows a configuration
with it off as not conforming. Each switch is kept in the accounting settings' History and in the audit log
(`ledger.adjusting_entries_only`).

While it is on:

- **A posted purchase** (an expense, supplier credit note or debit note in the books: approved, or approvals
  off) keeps everything that reaches the books, the VAT return or the FAF: date, supplier (name, TRN,
  country), document number and the document it adjusts, description, category (its account), currency and
  rate, amounts, VAT treatment, recoverable share, attribution, customs fields, service period,
  capitalisation and its tracking dimensions (they post with its costs, [DIMENSIONS.md](DIMENSIONS.md); sent as
  posted, they are not filled again from today's defaults). An edit of any of these, and deleting it, answers
  `409 adjusting_entries_only`.
- **Still editable** (they post nothing): notes, project, custom fields (none of them posts), the Corporate
  Tax tags (`deductibility`, `private_percent`, `connected_person`: see
  [below](#corporate-tax-tags-on-expenses)), the attached file (a new version only: the file it had is kept, and
  removing it answers `409 adjusting_entries_only`, [FILES.md](FILES.md#purchase-files)) and the supplier profile
  it is paid to. Such an edit never sends the purchase back for approval.
- **The payment is not a correction.** The paid date and payment method record the settlement of the bill,
  not the purchase: they can still be set or changed in the form, by a bank match (and its undo), by a
  supplier payment batch and by an expense claim's reimbursement, each with history. They move only the
  payment entry (and, on the cash basis, the cost) and never the VAT return, which follows the tax date.
  Invoice payments and applied credit are recorded and removed as with the setting off.
- **Drafts** stay editable and deletable: purchases waiting for approval or rejected are not in the books.
- **A fixed asset** keeps its acquisition (date, cost, account paid from) and depreciation (residual value,
  useful life, tracking dimensions) and its name; a disposal is recorded once and then kept; notes stay editable. Under the VAT
  capital assets scheme its changes of use and the first disposal's treatment stay open too: they record what
  happens next, not a correction (the period locks still apply). A capitalised purchase's asset is corrected
  through the purchase.

The correction is **Reverse and re-enter** (also available with the setting off). `POST
/expenses/:id/reverse` with the corrected purchase as `replacement`, in one transaction: the purchase leaves
the VAT return, the FAF purchase listing, Corporate Tax and the reports (like a deleted one), while the general
ledger (and the FAF General Ledger) keeps its entries and adds their **reversal, dated as the entries it
reverses**, memo `Reversal: …`. Dated so, purchase, reversal and correction stay in the VAT period of the tax
invoice, where input tax is recovered (Decree-Law 8/2017 Art. 55(1)), instead of moving part of it into the
period of the correction (the reason given above for not posting edits as dated adjustments). The corrected copy is a
new purchase (checked, numbered against duplicates and sent for approval as any: while it waits, the purchase
stays in the books and is not reversed again (`409 correction_pending`), and the approval reverses it, unless the
purchase changed since the copy was made (`409 correction_outdated`); so approvals still apply and nothing is ever
out of the books twice) and keeps the file;
the copy of a purchase order's bill takes its place on the order and on the stock receipts it covers
([PURCHASING.md](PURCHASING.md#several-bills-and-matching)); the two
link both ways: `reversal: { at, by, replaced_by }` on the original (also in its History) and `corrects` on the
copy; the audit log has `expense.reversed`. Without `replacement` it is the reversal alone (what a deletion
was). A reversed purchase is never edited, deleted or reversed again (`409 already_reversed`). A reversed
capital purchase leaves the register; its acquisition, depreciation and disposal stay in the ledger with their
reversal, up to the day of the reversal (it is not depreciated after it). Manual fixed assets have the same action (`POST /fixed-assets/:id/reverse`). A journal is reversed and
entered again ([Journals](#journals)). A stock entry or an order's receipt taken back keeps its entry with its reversal the same
way ([ITEMS.md](ITEMS.md#taking-an-entry-back)). Every entry of the reversal must be in an open period
(`409 period_locked`): the entries up to the day of the reversal, which it reverses, and the later month-ends,
whose depreciation it removes, and so must the capital assets scheme adjustments the reversal takes away; a closed period
is corrected by an entry dated in an open one. The acquisition, depreciation and disposal of a manual fixed asset, and a
journal without VAT accounts, only have to lie after the closed books, as no VAT return reads them.

A purchase matched to a bank line is reversed and entered again in one step with `rematch: true` (web: the form
asks): the line's match moves to the corrected copy in the same transaction, so the line stays reconciled. The copy must
keep the amount paid to the supplier, the currency and the supplier, and must not wait for approval (`422
replacement: rematch_mismatch`, `409 approval_pending`); a bill whose payments are recorded on it is corrected after its
payments are removed. Moving the match writes the bank line, so a line inside a signed-off bank
reconciliation keeps its match: `409 reconciliation_locked` until an owner reopens that reconciliation
([BANK.md](BANK.md#reconciliation-statements)), as for every change of a line it covers. This is intended: what a
signed-off statement shows does not change under it.

Not reversed so, and why: a purchase matched to a bank line without `rematch` (`409 reconciled`), one booked from an
approved expense claim (`409 claim_expense`: the claim fixes
what the employee is owed; its [approval can be taken back](EXPENSE-CLAIMS.md#taking-an-approval-back)), one whose cost landed costs took into stock
(`409 landed_cost`: cancel them first), and an open bill brought over at a cut-over (`409 opening_balance`: the
opening journal holds it; [delete it and import the right one](MIGRATION.md#correcting-what-was-brought-over)).

Every write path goes through these checks: the API, the AI assistant and MCP tools (they call the same
handlers), imports (they only add purchases), bank matching, payment batches and claims (payment fields only),
the supplier link, automation rules (custom fields only) and the trash (nothing posted can be deleted while it
is on). Issued invoices and credit notes were already immutable; draft documents, stock counts and transfers,
and payroll runs before approval are drafts. Assembly orders, landed costs and point of sale sessions keep
their own cancel or void (dated, under the period lock).

## Closing the books

An owner or admin closes the books up to a date (`PUT /settings` with `books_closed_until`, web
**Accounting → Settings → Close the books**): from then on nothing dated on or before it can be added,
changed or deleted in any module (`409 period_locked`). It closes a month
or a financial year independently of VAT: inside a VAT quarter whose return is open, and for a company
not registered for VAT.

**Two locks.** A **filed VAT return** closes its period for what the return reads: invoices, credit notes, purchases, the stock
documents behind them, income booked from a bank line as zero-rated or exempt, and every change of the input tax or bad
debt relief it reported. **Closed books** close everything. So the bank statement that arrives after the return is
still reconciled, a payment is recorded on the day it was made, salaries are paid, and the accountant posts depreciation,
accruals and other year-end adjustments of December after the return of 28 January, until the books are closed
(`filings::ensure_books_open` and `ensure_unlocked_all`; a filed return's figures stay as approved either way, and
`changed_since_approval` says when the documents would give others). Closing the books at the end of the work is
what makes a year final: a filed Corporate Tax return offers it. The date cannot be in the future (`422 out_of_range`); closing further needs an
owner or admin.

Moving the date back, or clearing it, reopens closed periods: the **owner** only (`403` for anyone else),
with a `reason` (3–500 characters, `422 required`). The change and the reason are kept, sealed, in the
ledger settings' history (`GET /history/ledger_settings/:cid`); the audit log records
`ledger.books_closed` or `ledger.books_reopened` with the old and the new date only. Filed VAT periods
stay locked whatever the date.

The lock is a date range from the beginning of time to the close date, checked, for what a VAT return reads, together with
the filed VAT periods: such a date is locked when it is in a filed period or on or before the close date. When returns
are filed in order this is `max(last filed period end, close date)`; a period left unfiled before a filed
one stays open until its own return is filed, so a late return can still be completed. The date is kept
in plaintext (`companies.books_closed_until`), like the filed periods, because the lock is checked where
no company key is at hand.

Settings the entries of a closed day read are closed with it. A foreign-currency bank account keeps the opening balance,
opening date and currency a [revaluation](FX-RATES.md#revaluation) of a closed day restated, and no account that would
have been part of it is opened (`409 period_locked`); a rate changed later leaves the entries of closed days alone. Input
VAT deferral is not switched on or off while that moves input VAT on a closed day. The VAT calendar, recovery settings,
excise registration, stock tracking and location costing are checked the same way, facility terms and lease schedules
against closed books.
How an account is classified in the statements is presentation, and applies to all periods shown.

Closing waits for the writes already under way, and a write whose request started before the books were
closed is refused at its transaction (`409 conflict`; retrying it checks the new date); moving a record to
the trash and restoring one are such writes, and restoring an expense checks its payment date and spread
months as deleting it does. Of two requests closing the books at once, the second gets `409 conflict`. A
request that changes `basis` and `books_closed_until` together saves both or neither.

## Financial years

One rule gives the financial year of a day (`ledger::Years`), for the balance sheet's earnings of this and of earlier
years, the default range of the reports, the close checklist, the dashboard, budgets, saved reports and report packs:

- the first Tax Period as entered in the tax settings, 6 to 18 months (`ct_first_period_start`, `ct_first_period_end`):
  Federal Decree-Law 32/2021 Art. 28 allows a first financial year of up to 18 months, and the Tax Period is the
  financial year (Decree-Law 47/2022 Art. 57);
- the period of a recorded change of the year end (`ct_transitions`), the years before it ending as they did;
- else the twelve months to the year-end month (December without tax settings).

The books carry the result of each year to the next by themselves: the balance sheet shows the earnings of earlier years
not yet closed to retained earnings, and no closing entry is due. A journal that moves income or costs to an account of
sub-type `retained_earnings` (3200 Owner drawings aside) and touches nothing else (`ct_closing_entries`) would leave the
year without its profit: the journal form says so, and a Corporate Tax return names every such journal up to its last
day, unless it is reversed with its own date. A correction of an earlier year's result is the same entry and stays.
Tests: `closing_entries_are_the_journals_of_the_result_alone`, `a_return_from_journals_alone`.

Days of closed books keep the financial years they were closed with when the tax settings change them later; opened again,
they take the new ones; a year end that comes with an imported backup of an earlier version keeps them too. The year before
another one always ends the day before that one starts: closed to June under a December year end that moves to June, last year
is January to June. The year before
the first Tax Period ends the day before it, so reports from before the company was formed show that period whole. Days before `ledger_rules2_from` are read without the first Tax Period. A budget has twelve
months: in a longer year it starts with the year or with its last twelve months. A consolidation uses
its group's own year end. The web app takes the year of today and the days a budget may start on from `GET /settings`.
Tests: `financial_years_follow_the_tax_settings`, `a_first_year_of_sixteen_months_is_one_year`,
`a_new_year_end_leaves_the_closed_years_alone`, `an_imported_year_end_leaves_the_closed_years_alone`,
`budgets_follow_a_long_first_year_and_a_new_year_end`, `a_year_end_moved_after_a_midyear_close_cuts_the_year_there`.

## Closing a period

**Accounting → Close** is the checklist before closing the books to a day (`GET /close/:period_end`), for the days from
the one after the current close date (the start of the [financial year](#financial-years) when the books were
never closed; the tax archive of a closing covers the same days):

| Check | Blocks closing |
| ----- | -------------- |
| Bank lines not reconciled, dated on or before the day, those of archived accounts included (`accounts` names these accounts: unarchive one to reconcile or ignore its lines) | yes |
| Draft invoices and credit notes with an issue date or posting date in the period, including an earlier supply date, or whose stock left in it (a stock item or kit released before the invoice; goods already delivered on a delivery note do not count) (`href` opens the invoice list on them) | yes |
| Purchases waiting for approval dated in the period | yes |
| Payroll runs of its months not approved | yes |
| Deliveries not invoiced | no, to review |
| Balances left on 1160 marketplace clearing, 1170 undeposited funds and 3999 migration clearing | no |
| Items with negative stock at the day | no |
| Write-downs and reversals of stock in the period that no longer give the value recorded, because of what was entered later with an earlier date ([ITEMS.md](ITEMS.md#valuation)) | no |
| Foreign-currency balances and no revaluation run on the day ([Exchange differences](#exchange-differences)) | no |
| Payments and refunds in another currency of the period whose day's rate could not be had yet, so their exchange difference is missing ([FX-RATES.md](FX-RATES.md#exchange-differences)); record them again with the rate typed to close without waiting (`payments_without_rate`) | no |
| Unfiled VAT periods and Excise months ending in the interval, including those with no draft (VAT ER Art. 62 and Excise ER Art. 17) | no |
| Purchases of a company not registered for VAT that claim input tax ([PURCHASING.md](PURCHASING.md#lines)) | no |
| Bank and card accounts in AED with lines up to the day that no signed [reconciliation statement](BANK.md#reconciliation-statements) covers | no |
| Receivables (1100) and payables (2000) at the day that the open documents do not explain ([STATEMENTS.md](STATEMENTS.md#ageing-aged-receivables-and-payables)) | no |
| A payment provider's clearing account on 1010 with the receipts recorded without an account (made before clearing accounts started at 1011; `clearing_on_bank_code` lists them in `accounts`: [BANK.md](BANK.md#payment-providers)) | no |

**Mainland companies.** [Federal Decree-Law 32/2021 on Commercial Companies](https://uaelegislation.gov.ae/en/legislations/1542), Arts. 103, 241, 243, 308 and 309.
These reviews do not block closing or post journals. Free zone forms are excluded. When payroll totals are
hidden, ask a member with complete books to review.

- At the financial year end the checklist estimates the statutory reserve from positive full-year accrual
  profit after tax. The rate is 5% for an LLC and 10% for a public or private joint stock company. Reaching half
  of share capital (3000) does not end the allocation by itself: the partners or the general assembly may decide
  to stop it. When the year's allocation takes the reserve past half, the check says so beside the ordinary
  amount and stays open for review until that amount is posted. Check paid-up capital for a joint stock company
  and any higher requirements in the articles. Deduct reserves before distributing profits.
- Debit 3100 and credit a custom equity account named **Statutory reserve**, **Legal reserve**,
  **الاحتياطي القانوني** or **احتياطي قانوني**. The check counts that year's net journal transfers from 3100,
  including reversals. It shows the annual target and the balance to post.
- When accumulated losses (accounts classified as retained earnings, by default 3100 and
  distributions on 3200, plus unclosed prior and current earnings) reach half of 3000, LLC managers
  must put dissolution to the general assembly. At three quarters, partners holding a quarter may request
  dissolution. For joint stock companies check issued capital. The board must call the assembly within 30 days
  of disclosure and convene it within 30 days of the call.

The company's own **tasks** (`PUT /close/:period_end { tasks }`: title, the member they are for, `open` or `done`;
who marked one done and when is kept) are sealed with the company key. **Closing** (`POST /close/:period_end/close`,
owners and admins) checks the blocking entries and tasks after waiting for earlier writers, then signs and sets
the close-the-books date under the same company lock. The signature records the period start for subsequent
checks. Saving the tasks and closing both send the checklist's `updated_at` as read: when another member changed it
since, the answer is `409 close_changed` and nothing is saved or closed. Both closing routes freeze capitalised residual VAT, and asset edits compare depreciation including that VAT.
A closed period's task list is read-only until the books are reopened. **Reopening ends the sign-off** of every checklist
after the new date, whichever page it is done from: who signed, when and the reason stay in the checklist
(`signed_before`) and the audit log. Those days are closed again with a new sign-off only: the close-the-books date in the
settings refuses to pass a day signed off before (`409 sign_off_needed`), the checklist signs it. On the screen, **Close the books** saves tasks
not saved yet first, and changing the date with unsaved tasks asks before dropping them. While a blocking check fails
or a task is
open it answers `409 close_checks_failed`, unless an **owner** gives a `reason` (3–500 characters), kept with the
sign-off; the audit log has `ledger.close_signed` (with `override`) and `ledger.books_closed`.

## Financial statements

**Accounting → Reports** shows, besides the general ledger, exchange differences and the ageing, five statements built
from the same derived postings (`backend/src/ledger/statements.rs`). They meet what Ministerial Decision
114/2023 Art. 1 counts as financial statements (with the statement of changes in equity and of cash flows) under IFRS or
IFRS for SMEs (Art. 4). For years beginning from 1 January 2027 the IFRS for SMEs label means
the third edition. Section 23 uses a five-step revenue model. Prepare the reconciliation of financing liabilities
in the notes separately. The finance and operating lease model continues.

The statements of a closed period are worked out each time they are shown, with the lines and account sub-types of today.
Total assets, equity, profit and the change in cash stay as closed; an amount can stand on another line than in a copy made
earlier (the long-term part of a loan, an asset bought on credit in the cash flows). Keep the copy that was signed.

| Statement | What it shows |
|---|---|
| Profit and loss | revenue, cost of sales, gross profit, other income, operating expenses, **finance costs** on their own line (IFRS for SMEs 5.5(b); IAS 1.82(b)), profit before tax, income tax (8xxx), profit for the period. Labelled IFRS for SMEs, or IAS 1 for a company that ticked *Full IFRS* (Accounting → Settings). For full IFRS and statements whose latest period is in a financial year beginning on or after 1 January 2027, **IFRS 18** (IFRS 18.C1; its comparatives, 2026 included, the same way, C2-C3): operating profit, income from investments (interest and dividends received, IFRS 18.53), **profit before financing and income taxes**, finance costs (IFRS 18.59), profit before income taxes (IFRS 18.69) |
| Balance sheet | classified current and non-current (IAS 1.60; IFRS for SMEs 4.4): non-current assets, current assets, total assets; equity with the earnings of earlier years and of this year not yet closed to retained earnings; non-current and current liabilities. 2610 Bank borrowings stands in both: the principal its [facilities](FACILITIES.md) repay more than twelve months after the column's date is non-current, the rest current (IAS 1.69); what no facility explains follows the account's sub-type. The Corporate Tax return's schedule and a Tax Group's split it the same way |
| Cash flows | the indirect method (IAS 7.18(b); IFRS for SMEs 7.8), [below](#cash-flows) |
| Changes in equity | share capital, retained earnings and other equity: at the start, the profit for the period, each equity account's movement (contributions, drawings, distributions), at the end; the end equals the balance sheet's equity. No other comprehensive income is booked (IAS 1.106; IFRS for SMEs 6.3) |
| Trial balance | each account's debit or credit balance at a date. The balance check here and in the balance sheet compares exact amounts, ignoring trailing zeros. |

**Reporting policies and separate notes.** For years beginning on or after 1 January 2027 the IFRS for SMEs
label refers to the [third edition](https://www.ifrs.org/issued-standards/ifrs-for-smes/). Section 20 retains
operating and finance leases. Under Section 23 identify the contract and promises, determine and allocate the
price and recognise revenue as each promise is fulfilled. Use separate documents or journals where promises
have different service periods. Expense costs of obtaining a contract. Choose consistently under Appendix A27
between retrospective application of Section 23 and prospective application to contracts beginning after initial
application. For the latter keep existing contracts on the previous policy and disclose the change and absence
of comparative restatement (A32, A34). The label does not make the election or restate documents.

Prepare these notes separately from the statements.

- IFRS for SMEs 7.19A–C requires a reconciliation of financing liabilities including non-cash movements and
  supplier finance disclosures. Under 11.43–43B age amortised-cost financial assets by due date, separating
  gross amounts and impairment, and analyse contractual undiscounted liability maturities by category.
- Under IFRS 18 prepare the line-by-line transition reconciliation of the preceding comparative to IAS 1,
  the expense-by-nature note for operating expenses presented by function (depreciation, amortisation,
  employee benefits, impairment and inventory write-downs), and the note reconciling management-defined
  performance measures used in public communications, including tax and non-controlling interests.
  The profit and loss keeps exchange differences on cash in operating. Justify undue cost or effort for each
  item or reclassify in the final statements to the category of the underlying income or expense
  ([IASB project summary](https://www.ifrs.org/content/dam/ifrs/project/primary-financial-statements/ifrs-standard/projectsummary-ifrs18-april2024.pdf)).

**Columns** (profit and loss, balance sheet, cash flows). One period; or by month, by quarter (counted from the
first month of the [financial year](#financial-years)) or by financial year inside the range, with a total column (a balance sheet shows the
balance at each period's end, without a total; the cash flows' total starts from the first period's opening cash and
ends at the last one's closing cash); or beside 1 to 12 earlier periods (IAS 1.38): the previous period, as
long as the range (in months when it runs from a month's first to a month's last day, else in days), or the same
dates a year earlier (a month's last day stays the last: February 2025 beside 1-29 February 2024). A whole financial year
stands beside the financial years before it, however long each is. Beside earlier
periods, the change of the first column against the second and its percentage of the second (none of nothing). At
most 24 columns.

**Drill-down.** An account's amount opens its general ledger for that column's dates (a balance from the year's start
to the column's date): the movements of the period, or the closing balance, equal the amount.

**Files.** Every statement and the general ledger download as CSV, XLSX or PDF, with English labels; management packs
carry the profit and loss, balance sheet and cash flows beside the period before ([REPORTS.md](REPORTS.md#management-packs)).

### Account sub-types

Each account has a sub-type: where the statements, the cash flows and the Corporate Tax return's schedule show it
([CORPORATE-TAX.md](CORPORATE-TAX.md#the-return-as-emaratax-shows-it)). Owners and admins change it in **Accounting →
Accounts** (*In the statements*); the default is kept by the account's role or code, so a company that never
changes one keeps them all. An account of your own on a code reserved for a role (the role's account then has another
code) takes the default of its type and range only, never the role's:

| Type | Sub-types | Defaults |
|---|---|---|
| Asset | `current`, `cash` (cash and cash equivalents), `ppe`, `intangible`, `financial`, `non_current` (other) | `cash`: 1000-1099 (cash, bank, cash floats, clearing accounts) and 1170 Undeposited funds (IAS 7.6: cash on hand; post-dated cheques in 1120 are not cash yet); `ppe`: 1500, 1590, 1520, 1592; `non_current`: any other code from 1500 (an account of your own there: set *Intangible* or *Financial* yourself); `current`: the rest |
| Liability | `current`, `non_current` (provisions), `borrowings` (borrowings and lease liabilities due within twelve months), `borrowings_non_current` | `non_current`: 2300 Gratuity provision; `borrowings`: 2610 Bank borrowings, 2630 Current lease liabilities; `borrowings_non_current`: 2640; `current`: the rest, accounts of your own included |
| Equity | `share_capital`, `retained_earnings`, `other_equity` | `share_capital`: 3000; `retained_earnings`: 3100 and 3200 Owner drawings (a drawing is a distribution out of earnings); `other_equity`: the rest |
| Income | `operating`, `interest`, `dividends`, `fx` | 4150 Interest income `interest`; the rest `operating` |
| Expense | `operating`, `salaries`, `depreciation`, `finance_cost`, `fx` | 6300, 6305, 6310, 6320, 6330, 6340 `salaries`; 7200, 7210 `depreciation`; 7150, 7160 `finance_cost`; 7300, 7310 `fx`; the rest `operating` |

An income account of sub-type `interest` or an expense of `finance_cost` counts as interest for Corporate Tax too
(`corporate_tax::is_interest`, with the roles and the profile's interest accounts), and an expense of `depreciation`
in EBITDA with the depreciation accounts of asset classes (`Books::depreciation_codes`), so the return, its schedule
and the statements read interest and depreciation alike. A change is kept in the accounting settings' history (`ledger_settings.subtypes`, sealed) and
audited (`ledger.account_classified`, the code only); an approved return keeps its snapshot.

### Cash flows

Every line of every posting of the period with money (an account of sub-type `cash`) or with income and costs is in
exactly one place, so operating, investing and financing activities with the effect of exchange rates add up to the
change in cash to the fils (`ledger::statements::flows`):

- a posting with neither money nor income or costs that touches a non-current asset, equity, borrowings or income tax (an
  asset or a lease taken on credit, an opening balance in kind) is no cash flow (IAS 7.43). One between working-capital
  accounts (an invoice for a later period: 1100, 2400 and 2100) moves each of their lines, so each line is the change of
  its account (IAS 7.20(a)) but for what those entries and the purchases of fixed assets moved on it;
- **operating**: profit before tax; what a posting without money moved on non-current assets against income or costs
  (depreciation, amortisation, impairment, an asset sold on an invoice at its carrying amount), or on equity and
  borrowings (interest the bank added to a loan, a cost the owner paid), added back; the gains and
  losses of disposals for money moved to investing; unrealised exchange differences on cash taken out (shown as the
  effect of exchange rates, IAS 7.28); the change of each working-capital account (current assets, liabilities but
  borrowings and lease liabilities; provisions included); income tax paid (Corporate Tax 8xxx and 2600 Corporate Tax
  payable). Interest paid and received stay in operating (IAS 7.33; IFRS for SMEs 7.14) but under full IFRS from 2027;
- **investing**: money for non-current assets, all the money paid for a capitalised purchase, when bought or on its bill
  (a payment recorded on it, a matched bank line or a payment batch all post under the bill; test
  `bank_payment_of_a_capitalised_bill_is_investing`), its VAT and realised exchange difference included, so neither is
  working capital or an operating flow (IAS 7.16(a); on the cash basis the purchase is a cost, operating), and each receipt's gross fixed-asset share including attributable VAT and realised FX.
  Mixed invoices allocate actual cash proportionally on both bases (IAS 7.16(b), 25), to what credit notes applied leave of
  them that day: an asset and a service at 10,000 each and 5% VAT with the service credited, the 10,500 received is all
  investing. Credit applied after a receipt moves the difference on the day it is applied (from `ledger_rules2_from` on), as
  the cash books do. Money paid on a capitalised bill is investing whatever credit settled the rest. An advance to the supplier is operating
  when paid (1450) and moves to investing on the day it is applied to a capitalised purchase: the period it was paid in stays
  as reported. AED 40,000 paid in December and applied in January to an asset of 105,000, 65,000 of it paid then: December has
  -40,000 in operating, January -105,000 in investing and 40,000 back in operating; within one period all 105,000 is
  investing. An advance applied before `ledger_rules2_from` stays in operating;
- **financing**: equity, borrowings and lease liabilities, per account (capital introduced, drawings, loans drawn and
  repaid, lease principal). When money went both ways on an account in the period, what came in and what went out are two
  rows (`flow`: `receipts`, `payments`; IAS 7.21, IFRS for SMEs 7.10): 120,000 drawn and 109,723.39 repaid, not 10,276.61.
  Money a reversal takes back is taken off its own side. A dividend declared first (a journal from equity to a liability, such as Dr 3200, Cr an account
  of your own "Dividends payable") is shown on the equity account when a journal or bank line pays it, also in a later
  period, as one paid at once is (IAS 7.17, 7.31). Of one entry that declares 9,000 and pays 4,000 of them, 4,000 are
  financing on its day and the 5,000 it leaves owed when they are paid; both entries reversed, in either order, leave nothing; what the account owes beyond it stays operating. Against an account of
  the default chart only a journal from 3200 counts as a dividend: one from retained earnings can correct an earlier year. A linked rent bill moves to cash flows on settlement, proportionately for instalments.
  VAT remains operating. Interest counts when paid against accrued charges, first on the linked lease or oldest
  first for a direct liability payment (IFRS 16.50). Reversing the payment makes the interest it settled unpaid again.
- **full IFRS from 2027** (the profit and loss in IFRS 18; IAS 7.34A-34D as IFRS 18 amends them): interest and dividends
  received are investing and interest paid (finance costs, with the accrued interest 2620 they settle) financing;
  operating activities start from **operating profit** (IAS 7.18(b) as IFRS 18 amends it), so interest and dividends
  are already outside them. They are received when an entry brings in money with them: accrued against a receivable,
  or a dividend taken in shares, nothing is received and the part of the receivable or the shares the interest or
  dividend makes is a non-cash investing item (IAS 7.43); the rest of the same entry (a sale booked on the same
  receivable) stays a working-capital change; cash that later clears such a receivable (a current asset) by a journal or a bank line is the interest
  received, up to what was accrued on it and not collected yet, in investing; a customer's payment of a document on
  the same account stays operating. An accrual reversed (interest debited against the receivable, in full or in part)
  is the same non-cash item with the other sign: no cash moves, and less is left to collect as interest. A collection
  reversed (cash put back on the receivable by journal or bank line, such as the collecting journal reversed) is the
  same with the other sign: what was received as interest goes back out of investing first, operating is untouched,
  and it is left to collect again, so the next collection is interest received (test
  `accrued_interest_is_not_received_cash`).

The opening and closing cash are the trial balance's cash accounts at the day before the period and at its end; the
business scenarios check both bases after every phase (`tests/scenarios/support.rs`, `check_statements`).

## Corporate Tax tags on expenses

Expenses carry tax tags that do not change the books but are summarised for the Corporate Tax
computation: `deductibility` (`normal`, `client_entertainment` — default for the entertainment
category —, `staff_entertainment`, `fine_penalty`, `donation_non_qualifying`, `donation_qualifying`,
`bribe`, `distribution`, `corporate_tax`, `foreign_tax`, `owner_drawings`, `pension`),
`private_percent` (owner's private use) and `connected_person`. `ProfitAndLoss.tax` sums the P&L
cost of the period per tag (business share only), the private share and the connected-person total
(depreciation of a capitalised expense counts against that expense's tags). A normal purchase and a fine on
account 7900 retain separate tags. Each tag receives its share of each payment on the cash basis or of each month
of service on the accrual basis. The largest cost absorbs any rounding difference within the account. Credit notes
reverse the same allocations (test `lines_sharing_an_account_keep_their_own_tags`), also when one settles a bill of
another tag on the cash basis (test `credit_keeps_the_tax_tags_of_both_sides`). So a cost that is 50%
private is never added back beyond its amount: the private half, plus the business half by its tag.

## API

All under `/api/companies/:cid/ledger`. Dates are `YYYY-MM-DD`; amounts are decimal strings.
Report queries accept `basis=accrual|cash` (default: company setting); `from` defaults to the start
of the financial year of `to`/`as_of` (which default to today).

| Method | Path | Role | Body / query → result |
|---|---|---|---|
| GET | `/settings` | viewer | `{ basis, accounts: Account[], cash_basis_limit, books_closed_until, adjusting_entries_only, financial_year: { start, end }, budget_starts: string[] }` (the financial year today is in; the days a budget may start on around it) |
| PUT | `/settings` | admin | `{ basis?, books_closed_until?, reason?, adjusting_entries_only? }`; `adjusting_entries_only`: [corrections by adjusting entries only](#corrections-by-adjusting-entries), audited; cash refused (`cash_basis_over_limit`) when the last 12 months' cash-basis income exceeds AED 3m. `books_closed_until`: close the books up to a date (not in the future); an earlier date or `null` reopens, owner only, with `reason` ([Closing the books](#closing-the-books)) |
| GET | `/accounts?as_of` | viewer | `Account[]` (`code`, `name`, `type`, `custom`, `role`: the reserved code of an [account reserved for a role](#accounts-reserved-for-a-role), else null; `subtype`, [Account sub-types](#account-sub-types)) with `balance` in the account's natural direction |
| POST | `/accounts` | admin | `{ code, name, type }` → chart; `422 code: taken` for any code the chart shows (role accounts and bank accounts included) |
| GET | `/journals` | viewer | `Journal[]` (newest first, with `reversed`, `posted`, `approval`, `auto_reversal`) |
| POST | `/journals` | accountant | `{ date, memo, reference?, lines: [{ account, debit, credit, dims? }] }` (`dims`: tracking dimension values, [DIMENSIONS.md](DIMENSIONS.md)) → `201 { id }`, or `202 { id, approval: "pending" }` when it waits for approval; `422 lines.N.account: vat_account` on 1300 or 2100, but in the opening journal ([Journals](#journals)) |
| POST | `/journals/:id/reverse` | accountant | `{ date? }` → `{ id }` (`202` when it waits); `409 period_locked` for a date in closed books, or in a filed VAT period when the journal touches a VAT account (also on create); `409 not_posted` for a journal not approved |
| POST | `/journals/:id/approve`, `/journals/:id/reject` | admin | `{ comment?, updated_at? }` (a reason to reject) |
| GET / POST | `/recurring-journals` | viewer / accountant | `{ name?, frequency, interval, start_date, end_date?, max_runs?, reverse, journal: { memo, reference?, lines } }` |
| GET / PUT / DELETE | `/recurring-journals/:id` | viewer / accountant | With `upcoming` and `history` (`status`: posted, pending, rejected). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/recurring-journals/:id/pause` | accountant | `{ paused }` |
| GET | `/postings?from&to&basis` | viewer | `Posting[]` (every derived posting) |
| GET | `/fixed-assets` | viewer | the register: assets with `accumulated_depreciation`, `net_book_value`, `cost_held` (the cost in the books today: none before the acquisition or after a disposal, less after a partial one; the page's total adds these up), `monthly_depreciation`, `schedule`; then the reversed manual assets (`reversal` set); a corrected copy has `corrects` |
| POST | `/fixed-assets` | accountant | `{ name, acquired, cost, residual, useful_life_months, paid_from, disposed?, proceeds?, notes?, capital_scheme? }` |
| GET, POST | `/asset-classes` | viewer, admin | List or create a class with `name`, `intangible`, `cost_account`, `accumulated_account`, `expense_account`, `impairment_account`, `useful_life_months` and method fields above |
| GET | `/fixed-assets/roll-forward?from=&to=&format=` | viewer | Inclusive dates, JSON, CSV, XLSX or PDF |
| GET, POST | `/leases` | viewer, accountant | List with plans or create with the terms above, full IFRS only |
| POST | `/leases/:id/modify` | accountant | Replacement terms with effective `start`, returns revised plan. Takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| DELETE | `/leases/:id` | accountant | `204`; `409 lease_in_use` (rent purchases linked), `period_locked`, `adjusting_entries_only` |
| PUT | `/fixed-assets/:id` | accountant | same; for a capitalised expense (id = expense id) the purchase controls class, cost, acquisition date and life. A new or changed disposal with proceeds: `422 proceeds: invoice_required` ([Selling a fixed asset](#selling-a-fixed-asset)); an asset sold on an invoice keeps the invoice's disposal (`sale`: `{ invoice_id, date, proceeds, credited, returned }`, read-only). `409 period_locked` when a change (or a new asset) would alter an acquisition, depreciation or disposal entry dated in closed books, or a capital assets scheme entry dated in a filed VAT period or closed books; names and notes alone never do. With corrections by adjusting entries only on, `409 adjusting_entries_only` for any change but the notes, the tag, location and custodian, a first disposal (with its capital assets scheme treatment), the scheme's changes of use and new `production`, `impairments` and `partial_disposals` entries after those recorded. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/fixed-assets/:id/reverse` | accountant | `{ replacement?: { name, acquired, cost, … } }` → `201 { id, replaced_by }`: a manual asset leaves the register, its entries stay with their reversal; the replacement is entered in the same transaction, checked as an edit of the asset it replaces (a new disposal with proceeds: `422 proceeds: invoice_required`). `409 from_purchase` (reverse the purchase), `already_reversed`, `period_locked`, `sold_on_invoice` |
| GET | `/reports/statement?kind&from&to\|as_of&basis&columns\|compare&count&format` | viewer | `Statement` ([Financial statements](#financial-statements)): `kind` `profit_and_loss` (default), `balance_sheet`, `cash_flow`, `changes_in_equity`, `trial_balance`; `columns` `month`, `quarter`, `year`, or `compare` `previous_period`, `previous_year` with `count` 1-12 (default 1; not for the trial balance and changes in equity); `format` `json` (default), `csv`, `xlsx`, `pdf`. `422` `kind`, `columns` (`invalid`, `too_many` above 24), `compare`, `count` (`out_of_range`), `format`, `from` (`out_of_range` after `to`) |
| PUT | `/accounts/:code` | admin | `{ subtype }` (one of the [sub-types](#account-sub-types) of the account's type; absent or null: the default) → chart; `404` for a code the chart does not show, `422 subtype: invalid`. A ledger setting: API tokens need the `full` scope |
| GET | `/reports/profit-and-loss?from&to&basis` | viewer | `ProfitAndLoss` |
| GET | `/reports/balance-sheet?as_of&basis` | viewer | `BalanceSheet` (earnings of earlier and current financial years shown separately) |
| GET | `/reports/trial-balance?as_of&basis` | viewer | `TrialBalance` |
| GET | `/reports/general-ledger?account&from&to&basis&format` | viewer | opening, lines with running balance and `fcy` (`{ currency, amount }` in the document's currency, on receivable, payable and payment lines), closing; `format=csv\|xlsx\|pdf` for a file |
| GET | `/reports/by-dimension?dimension&report=pl\|tb\|bs&from&to&basis` | viewer | a column per value of a tracking dimension, the unassigned part and the total ([DIMENSIONS.md](DIMENSIONS.md#reports)); the reports above (and `/postings`) take `dimension` and `value` (a value id or `none`) for one value's figures |
| GET | `/reports/fx?from&to&basis` | viewer | exchange differences per currency: `{ from, to, total, currencies: [{ currency, realised, unrealised, total, items: [{ date, kind, source_id, reference, amount, gain }] }] }`; gains positive ([Exchange differences](#exchange-differences)) |
| GET | `/fx-revaluations` | viewer | runs, newest first: `{ id, date, rates, sources, effect }` (`effect`: the gain per currency on its day) |
| POST | `/fx-revaluations` | accountant | `{ date, rates?: { USD: "3.68" } }` → `201` run; each currency the books hold that day at the rate given, else the Central Bank's (`422 rates.<CUR>: required` when none); `422 date: out_of_range` (future); `409 conflict` (the day has one); `409 period_locked`; `409 no_free_code` (7310) |
| DELETE | `/fx-revaluations/:id` | accountant | `204`; `409 period_locked` when its day or the next is in closed books |

`capital_scheme` (the VAT capital assets scheme, [TAX-FILING.md](TAX-FILING.md#capital-assets-scheme)): `{ building,
first_use?, first_use_year?, input_tax?, initial_percent?, uses: [{ year, attribution }], disposal?, transferred?, continues? }`.
`input_tax` (W) and `initial_percent` (X, a whole number) default to the capitalised purchase's (X: 100 or 0 for a
purchase used only for taxable or only for exempt supplies) and are required for a manual asset; X is also required
for a purchase used for both. `uses.N.year` is 2 to 10 (buildings) or 5, each year once; `disposal` (`taxable`,
`exempt`, `non_business`) is required once the asset is disposed of, unless it went with the business. `transferred`:
the day it went with a transfer of the business (between acquisition and any disposal); `continues`: an asset received
so, the year of the scheme (2 to 10 or 5) its first tax year is, with W and X then always required. `422` codes under
`capital_scheme.*`: `required`, `invalid`, `invalid_date`, `out_of_range`, `invalid_decimal`. With corrections by
adjusting entries only on, a first `transferred` is accepted like a first disposal.

`Statement`: `{ kind, layout (ifrs_smes, ias1, ifrs18; classified, indirect, components, trial_balance), basis,
columns: [{ key, from, to }], rows: [{ kind, key, name?, amounts }], income? }`. A column is a `period` (`from`-`to`; a
balance at `to` without `from`) or `total`, `change`, `percent`, `debit`, `credit`, an equity component
(`share_capital`, `retained_earnings`, `other_equity`, `total`). A row is a `heading`, an `account` (its code in
`key`, its `name`), a `line`, a `subtotal` or a `total`, `amounts` following the columns (`null` for the percentage of
nothing). `income` (a one-period profit and loss): `{ accrual, cash }`, all income on each basis.

`ProfitAndLoss`: `lines` (`code`, `name`, `group`: revenue / other_income / cost_of_sales /
operating_expenses / tax, `amount`), totals (`revenue`, `cost_of_sales`, `gross_profit`,
`operating_expenses`, `other_income`, `profit_before_tax`, `corporate_tax`, `net_profit`),
`income_accrual_basis` and `income_cash_basis` (all income of the period on each basis, for the
AED 3m cash-basis and Small Business Relief tests and the AED 50m IFRS for SMEs test),
`disposal_proceeds` (sale proceeds this basis's income does not hold yet: accrual, the proceeds minus
the gain; cash, none; so threshold revenue counts each sale once), and `tax` (see above). Rust callers use `ledger::profit_and_loss`.

Agent and MCP tools: `get_profit_and_loss`, `get_balance_sheet`, `get_trial_balance`,
`get_account_ledger`, `list_fixed_assets` (read), `create_journal_entry`, `create_fixed_asset`
(write, accountant).

## Storage and security

`ledger_settings`, `journals` and `fixed_assets` hold one encrypted document per row (company key,
AAD `table:id`; settings use the company id), re-encrypted on key rotation (`ledger::ROTATED`).
Only ids, `expense_id` links and timestamps are plaintext. `revisions` keeps the kind, record id, user
and time in plaintext (like the audit log) and the previous and new version sealed (AAD `revisions:id`,
`revisions::ROTATED`); a record purged from the trash takes its revisions with it. The lines of an undone
bank import that have revisions are voided and kept with them ([BANK.md](BANK.md)).

## Known limits

- A credit note must use the rate of the invoice it corrects (`409 exchange_rate_mismatch` on issue), so its VAT
  adjustment matches the VAT charged; credit between other documents at different rates is applied with its exchange
  difference ([Exchange differences](#exchange-differences)).
- A payment batch pays bills at their own rates; a bill in AED is not paid from an account in another currency.
- Other modules may post to account codes outside the chart; they appear under their code.
- An expense recorded as paid before a bank line is matched to it keeps the account of its payment method
  (1010 for a bank transfer), whichever bank account the line is on; only payments the reconciliation
  records itself go to the line's account.
- Closing books mid-period freezes the asset VAT share. Any later difference goes to 7260 at period end.
  Reopening the acquisition date releases the freeze.
