# Bank accounts and reconciliation

Import bank statements and reconcile every line with the books. Rules and unambiguous matches are
applied automatically; everything else gets ranked suggestions. With a bank bridge configured, lines
can also arrive by themselves as bank feeds ([BANK-CONNECTORS.md](BANK-CONNECTORS.md)).

## Statements

| Format | Notes |
| ------ | ----- |
| CSV | Any bank layout. The delimiter (`,` `;` tab `|`), the header row (preamble lines before it are skipped) and the columns are detected from their names: date, description (several columns can be joined), a signed amount or separate money-in/money-out columns, balance, reference, counterparty. Day-first dates unless the file proves otherwise; month names, ISO dates, `1.234,56`, `(12.00)`, `12.00-` and `12.00 DR/CR` are understood. The mapping can be adjusted in the preview and is remembered per account. |
| MT940 | `:61:` lines with booking dates, `RC`/`RD` reversals and `:86:` details (structured `?NN` subfields become text); running balance from `:60F:`. |
| CAMT.053 | ISO 20022 entries (any version: elements are read by local name): booking date, credit/debit (a reversal, `RvslInd`, keeps the direction `CdtDbtInd` gives: a returned payment is money in), end-to-end reference, remittance text, counterparty; running balance from `OPBD`. |
| OFX | OFX 1.x (SGML, elements without closing tags) and 2.x (XML), bank (`STMTRS`) and credit card (`CCSTMTRS`) statements: `DTPOSTED`, signed `TRNAMT` (on a card a purchase is negative, a payment positive), `NAME` and `MEMO`, the reference from `REFNUM`, `CHECKNUM` or `FITID`; the account (`ACCTID`) and currency (`CURDEF`) for the warnings. |
| QIF | `!Type:Bank` / `!Type:CCard` records: `D` date (day first unless a date proves otherwise; `12/1'26` style years too), `T` or `U` amount, `P` payee, `M` memo, `N` number; `!Account` blocks are skipped. |

The preview shows what will be imported, flags lines that are already in the account and warns when
the file names another IBAN or currency. Duplicates are detected with a hash of date, amount,
description, reference and the occurrence number of identical lines in the file, salted with a secret
kept inside the encrypted account, so the hash reveals nothing. Overlapping statements only add new
lines. With a running balance, the account shows the statement's closing balance beside the books' one: the
last day's, whatever order the file lists that day's lines in. A day that ends where it began closes on the day
before's when it starts from it; otherwise (an earlier statement ending elsewhere) none is shown. An import
can be undone as long as none of its lines is reconciled (checked with its lines locked: a
match or categorisation of one of them at that moment gets `409 already_reconciled`, and deleting an
account works the same way). Undoing it deletes the lines
that were never touched; a line that was ever reconciled, categorised or ignored (it has an amendment
history) is **voided and kept** with that history, for record keeping ([API.md](API.md#trash-mandatory-recycle-bin)):
it leaves the lists, balances and matching, and importing the statement again adds it as a new line. The
audit entry `bank.import_undone` lists the kept lines' ids (`kept`), whose history stays readable at
`/history/bank_transactions/:id`.

## Reconciliation

Each line is **to reconcile**, **matched**, **categorised** or **ignored**.

- **Matched to invoices** (money in): the payment is recorded on each invoice (method "credit
  transfer", reference = bank reference and the line id). One line can settle several invoices;
  allocations must add up to the line. Undoing the match removes those payments again. Not on a credit
  card: money in there is a refund or the card's payment (`422 links: card_money_in`; categorise it), and
  its suggestions list no invoices or payouts. On an account in another currency the payment is worth the
  account's rate. An invoice in **another currency than the account** (a USD invoice paid in dirhams) is matched
  alone, with its amount in its own currency (`{ kind: "invoice", id, amount: "1000" }`; `422 links:
  amount_required` without it): the line's AED makes the payment's rate, and the difference from the invoice's rate is
  a realised exchange difference ([LEDGER.md](LEDGER.md#exchange-differences)).
- **Matched to recorded payments** (`payment`, see [Recorded receipts](#recorded-receipts)).
- **A transfer between own accounts** (`transfer`): see [Payment providers](#payment-providers).
- **Matched to expenses** (money out): linked; the expense posts itself, paid from the line's account: an
  expense whose payment posts to another bank code (one entered on its own posts to 1010) gets this
  account's code (a credit card's 202x, a second bank account's), so the entries that changes must be in open
  periods (`409 period_locked`); undoing the match restores it. A **bill** (a purchase to pay later, or an open
  bill brought over from another app, [MIGRATION.md](MIGRATION.md), [PURCHASING.md](PURCHASING.md#bills-and-payments))
  is paid by the match: it records a payment of what the line allocates to it (unsaid: the line's amount when it
  names one bill, what is left of each when it names several), from this account on the line's date, up to what is
  still owed, so a bill can be paid **in parts** by
  several lines and stays open for the rest; more than it owes is refused (`422 links: bill_amount_mismatch`). An
  imported bill only by a line dated after the cut-over (`422 links: before_cutover`). The bills plus the other
  expenses matched with them (at what the supplier is paid: self-assessed VAT is left out; supplier credit notes
  count negative) must add up to the line (`422 links: allocations_must_equal_amount`). Suggestions offer a bill for
  what is left of it; a bill its credit notes cover in a payment batch is never matched or suggested alone
  (`422 links: batch_not_payable`). Undoing the match removes the payment it recorded. Only expenses whose payment the ledger books on the
  bank count: not one paid or refunded in cash, nor one pending approval or rejected. Each document is
  listed once (`422 links: duplicate`). An expense can be created from the line in one step (net and 5% VAT split from the amount paid,
  editable; for reverse charge and imports the amount paid is the net and 5% of it is self-assessed);
  the expense and the match commit together.

A line is reconciled once: the match claims it before any payment is recorded, so a second attempt
(another tab, automation, the assistant) gets `409 already_reconciled`, and a failure removes the
payments it recorded. Matching and undoing one line never overlap: while either runs, the other gets
the same 409. Two lines matched to the same bill or claim at once: one gets `409 already_reconciled`
(afterwards `422 links: already_linked`), so a bill is never settled twice. A Stripe payment link a recorded payment retires is switched off at Stripe only after
the line is released, so a slow Stripe never holds the line. Undoing a match also clears the paid date of a settled bill that is in the trash. A payment left by an interrupted match is recognised by the line id in its
reference: undoing the line removes it, and matching again reuses it instead of adding another.
- **Matched to a supplier payment batch** (money out, [SUPPLIERS.md](SUPPLIERS.md#paying-suppliers)): a
  line of exactly an approved or sent batch's total, from the batch's account, is suggested as *Payment batch*;
  accepting it (`{ links: [{ kind: "batch", id }] }`) matches the line to each bill of the batch for what the
  batch pays it, recording each bill's payment from the line's account on its date (undoing the match removes
  them). A bill of a batch can also be matched on its own (a bank that books each transfer as its
  own line), for exactly what the batch pays it. A batch whose bills are all matched is paid. A bill edited
  since the batch was made (amount, supplier) or sent back for approval is not what the bank paid
  (`422 links: bill_changed`), nor is a batch cancelled while the match ran (`batch_not_payable`).
- **Matched to expense claims** (money out): an approved employee expense claim
  ([EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md#by-bank-transfer)) is reimbursed by the line, which must equal
  the claims' total in AED and link only claims (`422 links: claims_only`). The claim posts Dr 2210,
  Cr this account's ledger code; undoing the match makes it owed again. The expenses an employee paid
  are not suggested on their own.
- **Payroll runs and returned salaries** (see below): a WPS transfer pays a pay run; a salary the bank
  returned, or paid again, is linked to the run and the employee.
- **Marketplace payouts** (money in, or out when the seller owes the marketplace): a line of exactly a
  booked settlement's payout is suggested as *Marketplace payout*; accepting it categorises the line to
  1160 Marketplace clearing and marks the payout as in the bank. One line per payout
  (`422 links: already_linked`); undoing the line frees it ([MARKETPLACES.md](MARKETPLACES.md)).
- **Categorised**: posted straight to a ledger account (bank charges, owner drawings or capital, VAT
  paid to or refunded by the FTA, Corporate Tax, other income, or another own bank account for
  transfers).
- **Ignored**: kept for the record, not part of the books.

Suggestions are ranked by amount (exact, part payment or within 1%), invoice or document number in
the bank text, customer or supplier name, and date (expenses within 5 days). Confidence is high,
medium or low. "Accept clear matches" accepts every line whose best suggestion is high and at least 20
points ahead of the next one. The keyboard works in the reconcile panel: Enter accepts the first
suggestion, I ignores, J moves to the next line.

**Ask AI** sends the line's text, date and amount (never other data) to the company's AI provider and
returns what the line most likely is: an expense with supplier, category and VAT treatment (validated
like manual input), or an account to post to.

### Payroll runs and returned salaries

A WPS transfer leaves the bank as one debit for the run's net pay
([PAYROLL.md](PAYROLL.md#pay-runs)):

- **Pay run** (`{ links: [{ kind: "payroll_run", id }] }`, money out): the line must be exactly the run's net pay
  in AED (`422 links: allocations_must_equal_amount`) of an approved or paid run, matched once. An approved run
  becomes paid on the line's date from the line's account, as **Mark as paid** does (with the expense claims paid
  with it). A run marked paid on another date or from another account moves its payment to the line's: the old
  and the new dates must be open (`409 period_locked`). Undoing the match puts back what it changed (an approved
  run is approved again and its net owed in 2200); a run that would become unpaid while a salary of it is
  returned keeps the match until that return is undone (`409 salary_returned`).
- **Returned salary** (`{ kind: "payroll_return", id: <run>, employee_id }`): money in that the bank returned for
  one employee of a paid run (at most their net pay) puts it back in 2200 Salaries payable, owed again; money out
  paying it again (at most what is open) clears it. On the cash basis the return reduces the salary cost until it
  is paid again. A return its payment again relies on cannot be undone first (`409 return_paid_again`).
- **Suggestions** list a run whose net equals a payment within 7 days of its payment or due date, or with WPS,
  SALARY or PAYROLL in the text; owners and admins who reach payroll also get a salary coming back (or paid again)
  for one employee when the text has those words. They are never accepted automatically.
- **Access**: matching a run needs the bank area and payroll totals in the books (owners, admins, and accountants
  or viewers granted payroll totals); a returned salary names an employee, so it needs an owner or admin with the
  payroll area. Either pays salaries as **Mark as paid** does: through an API token, matching or undoing them
  needs the `full` scope (`403 insufficient_scope`).

## Recorded receipts

A cheque or transfer typed on its invoice ([API.md](API.md#payments)) is reconciled with its statement line without
recording it again: a link `{ kind: "payment", id: <invoice>, payment_id: <payment> }` (money in; money out: a refund on
a credit note, for a payment provider's statement). The line must add up to the payments it names, in its currency.

- **Where it was recorded.** A payment typed on an invoice can name the account the money went to (`account`):
  a bank account, 1000 Cash or **1170 Undeposited funds** (cheques and cash waiting to be deposited;
  `GET /invoices/deposit-accounts` lists them). Unsaid, the payment means decide (cash or 1010).
- **Deposited.** Money in hand (cash, undeposited funds) stays on its own day there; the match deposits it: Dr the
  line's account / Cr 1170 on the line's date. A cheque received into 1170 on 5 March and deposited on 8 March: 1170
  holds it from the 5th to the 8th, then nets to zero.
- **Moved.** A payment typed as a bank payment moves to the line's account and date (its old and new dates must be
  open, `409 period_locked`).
- **Once.** A payment a line already reconciled (or recorded) cannot be reconciled by another (`409
  already_reconciled`; two lines at once: one of them). Undoing the line puts each payment back where it was.
- **Suggestions** offer a recorded payment of exactly the line's amount (higher with its reference or the invoice
  number in the bank text, the customer's name, a near date, the same account), and **sets**: the payments in hand of
  the 30 days before a deposit (or those of the line's day on its own account, a provider's day of card payments) when
  they add up to the line. Automation matches a payment whose reference is in the bank text by itself (a provider's
  charge with its payment intent).

## Cheques

Bank → Cheques is the register of cheques received (customers, tenants) and issued (suppliers, landlords), post-dated
ones included (UAE rent, instalments, distributor terms). A cheque holds its number, the bank it is drawn on, who
signed it or is paid by it, its amount and currency, the day it was received or handed over, the **date written on
it**, the documents it settles and its history. Statuses: received `in_hand` → `deposited` → `cleared`, or `bounced`
→ deposited again, `returned` or `replaced`; `partly_paid` when the bank pays what the account holds; issued
`issued` → `cleared`, or `bounced`, `cancelled` (stopped), `returned`, `replaced`; a security cheque `held` → `returned`,
or allocated when the guarantee is called on (it then waits like any cheque).

- **Allocated to documents.** A received cheque settles issued invoices of its currency (several, amounts adding up to
  the cheque), an issued one bills. It records a payment on each: the invoice or bill shows it paid by the cheque, and
  the payment cannot be deleted there (`409 cheque_payment`); the register changes it. A cheque can be recorded without
  documents (rent cheques before their invoices) and **allocated** later; then it posts nothing until allocated. A
  **security cheque** (a tenant's, an employee's guarantee) is `held`: it settles and posts nothing, is never reminded of
and never counted in what is held or outstanding; it is returned at the end, or allocated to the documents a called
guarantee pays.
- **Schedules.** `count` cheques of one amount, numbered on from the first (000101, 000102…), dated every
  `every_months` from the first date, sharing one invoice or bill in date order; all or none are recorded, and
  together they may not settle more than the document asks.
- **Never before its date.** A cheque is not presented before the date written on it (Federal Decree-Law 50/2022
  Art. 648): depositing, clearing, bouncing or a part payment before it is refused (`422 date: before_cheque_date`), and
  bank suggestions never offer it before then. Received six months after its date it is refused as stale (Art. 649:
  presentment within six months; `422 cheque_date: stale`); one held that long is flagged stale.
- **Clearing.** A bank line of exactly what the cheque holds, the right way (money in for a received cheque, out for an
  issued one), on or after its date, clears it: link `{ kind: "cheque", id }`. Suggestions rank the cheque number in the
  bank's text (a deposit slip or a cheque debit carries it), the party's name and the date; on import, a deposit with
  the number and the exact amount is matched by itself. Without bank statements, **Mark as cleared** records the day
  and account by hand; a line that shows it later takes the clearing over (and gives the hand marking back on its
  undo). Undoing the line takes the clearing back.
- **Bounced, returned, cancelled.** What the cheque settled is owed again from that day, through a negative payment
  of the cheque on each document: the receipt and its return both stay on the invoice and on the customer's statement,
  so earlier periods do not move. A replacement records a new cheque for the same party, amount and documents, linked
  both ways (`replaces`, `replaced_by`). A cheque a bank line cleared is paid: it no longer bounces; one only marked
  cleared by hand still can (the bounce takes the marking back, from the day it was made).
- **Partly paid.** When the account holds less, the bank may pay what it holds (Art. 648(2)): `partial { amount }`
  returns the rest to the documents and keeps the paid part waiting for its bank line.
- **Bank charges** for a returned cheque come through their own statement line, categorised to 7100 Bank charges like
  any bank fee (with their VAT, when the bank's tax invoice shows it); the register does not book them twice.
- **Reminders.** The bell counts cheques received whose date is within a week (to deposit), cheques issued due within
  a week (keep the account funded), stale and bounced ones. Owners and admins get a weekly count-only email while
  cheques reach their date within 7 days. Automation rules have the object `cheque` with the events `maturing` (`days`
  before its date, at most 90) and `bounced`; webhooks have `cheque.bounced`.
- **Report.** The register's summary per direction: held or outstanding in total and per bank, by month (the maturity
  calendar), what is due already, within a week, a month or later, and how many are stale or bounced.

### Ledger of cheques

| Step | Accrual basis | Cash basis |
| ---- | ------------- | ---------- |
| Received, allocated | Dr 1120 PDC receivable / Cr 1100 on the day received | nothing |
| Cleared | Dr the bank / Cr 1120 on the clearing day | Dr the bank / Cr sales and VAT on the clearing day |
| Bounced, returned (held) | Dr 1100 / Cr 1120 on that day | nothing |
| Issued, allocated | Dr 2000 / Cr 2060 PDC payable on the day handed over | nothing |
| Paid by the bank | Dr 2060 / Cr the bank on that day | the bill's cost and input VAT, Cr the bank, on that day |
| Bounced, cancelled, returned (issued) | Dr 2060 / Cr 2000 on that day | nothing |

1120 and 2060 are accounts reserved for a role ([LEDGER.md](LEDGER.md#accounts-reserved-for-a-role)): a company whose
own account holds the code keeps it, the role takes the next free one. For the six-month rule on unpaid bills
(Executive Regulation Art. 54(2)) a bill paid by cheque counts as paid on the day the bank paid it; a cheque returned
counts as nothing. The register's cheques settle documents in their own currency at the document's rate (no exchange
difference on foreign-currency cheques). Refunds by cheque to customers (credit notes) are recorded as payments on the
credit note, not in the register.

## Printing cheques

Cheque books belong to a bank account (Bank → Cheques → Cheque books): the first and last leaf numbers (their width
kept: 000550), handed out in order and never twice; a spoilt, torn or lost leaf is **voided** with its reason (`422
number: used` for one used or voided already; audited `cheque_book.leaf_voided`). An issued cheque recorded with its
book takes the next leaf.

Each book has a **print layout**: a preset leaf (`standard`: 203.2 × 88.9 mm, the common 8 × 3.5 inch UAE leaf) and
the fixed fields placed in millimetres from its top-left corner: the eight date boxes (DDMMYYYY, their width), the
payee, the amount in words on up to two lines (English or Arabic, `words.rs`), the amount in figures (its right end)
and the "A/C PAYEE ONLY" crossing. The **calibration print** draws the leaf's outline, a 10 mm grid and every field
with a sample: held against a real leaf it shows how far to move each field. No designer: the fields are always these.
Banks' leaves differ; measure yours and adjust before printing real cheques.

Printing (`POST /cheques/print`, accountants with purchases; the full scope for API tokens) puts each issued cheque on
a page the size of its leaf. A cheque printed before needs a reprint reason (`409 reprint`), kept in its history.

**Payment batches by cheque.** A supplier payment batch made with `method: "cheque"` needs no IBANs: marking it sent
issues one cheque per supplier for its bills (from the account's newest cheque book when there is one) and the batch
is paid; the cheques clear one by one. It makes no bank file (`409 cheque_batch`). Supplier credit notes are not set off
in a cheque batch; apply them on the bills first.

## Payment providers

Stripe, payment plugins (Tabby, Tamara, N-Genius…) and card terminals pay out later, net of their fees. A **payment
provider balance** account (Add account → Payment provider balance; owners and admins) is a clearing account for one
provider (`stripe`, `pos` for card payments at the till, `plugin:<install>`): a bank-module account with its own code
(1011…), so its statement is reconciled like any other.

- **Switch date.** The provider's receipts (online payments, card tenders at the till) and refunds dated from the
  account's opening date ("Receipts booked here from") are booked to it instead of 1010; earlier ones stay where they
  were, so filed periods never change.
- **Its statement.** For Stripe it is read from Stripe's balance transactions (Settings → Payments → "Read the
  Stripe balance now", and whenever an accountant opens the app, at most every 10 minutes; `POST /payments/balance-sync`):
  each transaction once, by its id, from the switch date. A charge is a line of its gross with its payment intent as
  reference (automation reconciles it with the recorded payment), its fee a line of its own, booked as a purchase from
  Stripe (bank charges, 7100) paid from the clearing account, as are Stripe's fees billed on their own (`stripe_fee`,
  `stripe_fx_fee`, `tax_fee`); refunds (reconciled with the refund recorded on the credit note), disputes, adjustments
  and payouts are lines as they are. Stripe Payments Europe, Limited (Ireland) is the Stripe of UAE accounts, so its
  fees are an imported service. Another provider's settlement report is imported as a statement of the clearing
  account (CSV), its fee lines turned into purchases with a rule or by hand.
- **Fees' VAT** (`fee_vat`): `reverse_charge` for a provider abroad that holds the company's TRN and charges no VAT
  (Stripe's UAE terms): the company accounts for 5% (boxes 3 and 10, Federal Decree-Law No. 8 of 2017 Art. 48);
  `standard` for one charging 5%, recovered only with its tax invoice (`fee_tax_invoice`, Art. 55(1)(a)).
- **The payout** leaves the clearing account and arrives in the bank: the bank line's suggestions offer the clearing
  account's payout line of the same amount within five days (`transfer`); accepting it categorises each line to the
  other's account, so the transfer posts once. The clearing account then holds what the provider has not paid out yet,
  as its balance at the provider.

Example (tested in `tests/scenarios/online_payments.rs`): three card payments of 3,675 with 112 of fees and a 3,563
payout: 1011 nets to zero, 7100 holds 112, boxes 3 and 10 show 5.60, the bank equals its statement. A credit note's
refund through Stripe then leaves 1011 (the fee stays in 7100), and a fee with 5% VAT is recovered only with the tax
invoice.

## Automation

Runs after every import and whenever an accountant opens the app (the server never holds company keys,
so it cannot run on its own):

1. **Rules**: "text contains X" (money in, out or both) → post to an account, or (money out) create an
   expense with a supplier, category and VAT treatment. Rules marked automatic apply without asking;
   "Always post lines containing this text the same way" in the reconcile panel creates one.
2. **Invoice payments**: a line paid in full whose text contains exactly one open invoice number is
   matched and the payment recorded; a line whose text has the reference of exactly one recorded payment of its
   amount is reconciled with it (on a clearing account, refunds too). Everything else waits for a person.

## Credit cards

An account can be a **credit card** (Type → Credit card when it is added; the type cannot change later). A
card is a liability: its ledger code is in **2020–2049** (the chart lists it as a liability, the balance sheet
under liabilities), so purchases on it are owed to the card company until the card is paid. Its statement is
imported like a bank statement (CSV, OFX and QIF are what card portals export; purchases are money out, the
payment money in), and its lines are reconciled the same way:

- **A purchase** (money out): create the expense from the line (the expense is paid from the card's code:
  Dr cost and VAT, Cr 202x), or match an expense already entered (it then gets the card's code too).
- **Paying the card** from the bank: categorise the bank line (money out) to the card's account and the card's
  payment line (money in) to the bank account. As for any transfer between own accounts, it posts once
  (Dr 202x, Cr 101x). The card shows "Owed on the card" as a positive amount.
- **Card feeds.** The bank bridge's protocol v1 lists accounts with a free `type`
  ([BANK-CONNECTORS.md](BANK-CONNECTORS.md)); a bridge that reports card accounts (with signed lines, as for any
  account) can be mapped to a card account like any other. Without such a bridge, cards come in by statement
  import.
- A card pays no supplier payment batches (they are bank transfers).

## Ledger

Only categorised lines post from the bank module (matched documents post themselves): money in
debits the bank account's ledger code (1010, 1011, … one per account) and credits the chosen account,
money out the other way round. A line on an income account also carries its VAT treatment and lands in box 5
(exempt, the default: deposit interest), box 4 (zero-rated) or no box (out of scope) of the VAT return
([TAX-FILING.md](TAX-FILING.md#income-outside-invoices)). Accounts in another currency convert at the account's AED rate, the
rate of the day the line was categorised: changing the account's rate later converts only lines
categorised after it (posted lines, filed periods included, keep theirs). A transfer between two own
accounts posts once, from the money-out side, when both legs are categorised; when the legs differ in
AED (two currencies, the bank's spread) the money-in side posts the difference to 7300 FX differences,
so each account shows what really left and arrived.

Each bank account has its own ledger code (1010, 1011, …, skipping codes of custom ledger accounts;
allocated one creation at a time). The codes are part of the chart: manual journals (e.g. an opening
balance) and fixed assets can use them, they are listed with their balances, and a custom account
cannot take one (`422 code: taken`).
Opening balances belong in the opening journal.

## Security

Accounts, lines, import batches and rules are encrypted with the company key and re-encrypted on key
rotation. Plaintext columns: account and import ids, booking date, status and the salted duplicate
hash. Viewers can read; accountants import and reconcile; admins delete accounts (only without
reconciled lines, and without lines kept for record retention: voided or with an amendment history,
`409 lines_kept`). Every action is audited (`bank.*`).

**Archiving** is the way out for an account that cannot be deleted (owner or admin, `bank.account_archived`
/ `bank.account_unarchived`). An archived account keeps its lines, their postings and history, and still
shows in the account list (marked `archived`) and in the lines list when asked for by `account_id`. It
leaves everything that adds to it: imports and bank feeds (`409 account_archived`; a feed sync skips it
and keeps its checkpoint for when it is unarchived), automatic matching and rules, manual reconciliation
of its lines (`409 account_archived`), the default lines list, the feed mapping picker and the import
picker. Unarchiving brings it all back.

A line dated in a filed VAT period cannot be matched, categorised, turned into an expense or reset
(`409 period_locked`): each of these posts on the line's date. Ignoring it posts nothing and stays
allowed. Resetting a line also gives its expenses back their own payment date and account: it is refused
too when that would change an entry in a closed period.

## API

All under `/api/companies/:cid/bank`.

| Method | Path | Body | Result |
| ------ | ---- | ---- | ------ |
| GET | `/accounts` | – | `{ accounts: Account[], ledger_accounts: { code, name }[] }` with balances and counts |
| POST / PUT | `/accounts[/:id]` | `{ name, kind?: "bank" \| "card" \| "clearing", bank?, iban?, bic?, currency?, exchange_rate?, opening_balance?, opening_date?, provider?, fee_vat?, fee_tax_invoice? }` (`kind` only when adding: `422 kind: locked` later). `clearing` (owner or admin): `provider` (`stripe`, `pos`, `plugin:<install>`; one account each, `422 provider: taken`; fixed, `422 provider: locked`), `fee_vat` (`reverse_charge` default for Stripe, `standard`), `opening_date` required (the switch date) | `Account` (with `kind`, `bic`, `provider`, `fee_vat`, `fee_tax_invoice`) |
| DELETE | `/accounts/:id` | – | `204` (admin; 409 `reconciled` \| `lines_kept`: archive it instead, also while payments are recorded into it; 409 `payment_batches` while a supplier payment batch pays from it) |
| POST | `/accounts/:id/archive` | `{ archived }` | `Account` (admin) |
| POST | `/accounts/:id/preview` | `{ content, format?, mapping? }` | format, mapping, headers, sample rows, warnings, lines with `duplicate` |
| POST | `/accounts/:id/import` | same + `filename?` | `{ import_id, imported, duplicates, automation }` |
| GET / DELETE | `/imports[/:id]` | – | batches (`reconciled` count) / undo |
| GET | `/transactions?account_id&status&limit` | – | `{ total, items }` |
| GET | `/transactions/:id/suggestions` | – | ranked candidates |
| POST | `/transactions/:id/match` | `{ links: [{ kind, id, amount?, payment_id? }] }`; `kind` also `payment` (a recorded payment, `payment_id`) and `transfer` (`id`: the other own account's line) | line; `422 links: allocations_must_equal_amount \| amount_exceeds_due \| amount_required \| payment_not_matchable \| transfer_only \| before_cutover \| bill_amount_mismatch \| bill_changed \| batch_not_payable \| card_money_in \| duplicate \| …`; `409 already_reconciled \| period_locked` |
| POST | `/transactions/:id/categorise` | `{ account, note?, vat? }` | line. `vat` only for an income account: `exempt` (default), `zero` or `out_of_scope`, its VAT return box ([TAX-FILING.md](TAX-FILING.md#income-outside-invoices)); `422 vat: invalid` otherwise. `422 account: vat_account` for 1300 (input VAT comes from purchases) |
| POST | `/transactions/:id/expense` | expense fields | `{ transaction, expense }` |
| POST | `/transactions/:id/ignore` | `{ ignored }` | line |
| POST | `/transactions/:id/reset` | – | line (undoes payments); `409 already_reconciled` \| `period_locked` |
| POST | `/transactions/:id/ai` | – | `{ kind, account, expense?, confidence, notes }` |
| POST | `/accept-suggestions` | `{ account_id? }` | `{ matched }` |
| GET / POST / DELETE | `/rules[/:id]` | `{ contains, direction, account? \| supplier, category, treatment, auto }` | rules |
| POST | `/rules/apply` | – | automation counts |

Agent and MCP tools: `list_bank_accounts`, `list_bank_transactions`, `suggest_bank_matches` (read),
`reconcile_bank_transaction`, `categorise_bank_transaction`, `create_bank_rule` (write); `list_cheques` (read),
`record_cheque` (write).

The cheque register and cheque books ([API.md](API.md#cheques)):

| Method | Path | Body | Result |
| ------ | ---- | ---- | ------ |
| GET | `/api/companies/:cid/cheques?direction&status` | – | `{ items: Cheque[], summary: { received, issued } }` (the member's areas: received with sales, issued with purchases) |
| POST | `/cheques` | `{ direction, number?, bank?, party?, contact_id?, amount, currency?, date?, cheque_date, security?, memo?, links?: [{ id, amount? }], account_id? (issued), book_id?, payee_only? }` | `201` `Cheque` |
| POST | `/cheques/schedule` | the same with `count` (2–60) and `every_months` (1–12), one link at most | `201` `Cheque[]` |
| GET / PUT | `/cheques/:id` | `{ number?, bank?, party?, memo?, cheque_date? }` while held or outstanding | `Cheque` |
| POST | `/cheques/:id/{deposit,clear,bounce,partial,return,cancel,allocate}` | `{ date?, account_id?, reason?, amount?, links? }` | `Cheque`; `409 cheque_status \| cheque_unallocated \| period_locked`, `422 date: before_cheque_date` |
| POST | `/cheques/:id/replace` | `{ number?, bank?, cheque_date, date?, book_id? }` | `201` the new `Cheque` |
| POST | `/cheques/print` | `{ ids, reprint_reason? }` | PDF; `409 reprint` |
| GET / POST | `/bank/cheque-books` | `{ account_id, first, last, layout? }` | `{ items, presets }` / `201` book |
| PUT | `/bank/cheque-books/:id` | `{ layout }` | book; `422 layout.<field>: out_of_range` |
| POST | `/bank/cheque-books/:id/void` | `{ number, reason }` | book |
| GET | `/bank/cheque-books/:id/calibration` | – | PDF |

## Limits

- Cheques: one bank layout preset (measured leaves of each bank would add presets); foreign-currency cheques post at
  the document's rate; refunds by cheque to customers stay payments on the credit note; a bounced cheque's bank charge is
  categorised from its statement line.

- The reconcile panel accepts one suggestion at a time; splitting one transfer over several invoices
  is available through the API and the assistant.
- Set suggestions of recorded payments cover all payments in hand of a deposit's 30 days, or one day of a provider's;
  any other combination is linked through the API.
- A Stripe dispute is a line of the clearing account the accountant books by hand (the invoice's payment stays
  recorded). Payment plugins have no payout export yet: their settlement reports are imported as statements.
- Rules match plain text, not regular expressions or amounts.
- Bank feeds (direct connections to UAE banks) are not available; statements are imported as files.
