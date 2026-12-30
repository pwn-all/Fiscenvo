# Bank accounts and reconciliation

Import bank statements and reconcile every line with the books. Rules and unambiguous matches are
applied automatically; everything else gets ranked suggestions. With a bank bridge configured, lines
can also arrive by themselves as bank feeds ([BANK-CONNECTORS.md](BANK-CONNECTORS.md)).

## Statements

| Format | Notes |
| ------ | ----- |
| CSV | Any bank layout. The delimiter (`,` `;` tab `|`), the header row (preamble lines before it are skipped) and the columns are detected from their names: date, description (several columns can be joined), a signed amount or directional debit and/or credit columns (each column has one role), balance, reference, counterparty. Day-first dates unless the file proves otherwise; month names such as `01-OCT-2026`, ISO dates with or without a time, `(12.00)`, `12.00-`, `12.00 DR/CR` and `DR/CR 12.00` are understood, with or without the currency. The mark that says debit or credit counts before the amount as after it, in the languages of the banks' files (DR, DB, D, Debit, مدين, Soll or S; CR, C, Credit, دائن, Haben or H; and in French, Spanish, Russian and Chinese); an unknown mark is a row error. A decimal comma (`1.234,56`, `15,00`) is detected when the amounts can only be read that way; an amount that contradicts the decimal sign in use is a row error, never read without its separator. Arabic, Persian, Indian, full-width and other digits are read with their own marks (`١٬٢٣٤٫٥٦`, `１，２３４．５６`); any other mark between digits is a row error. Thousands may be grouped in India's way (`1,00,000.00`). A Unicode minus or `-100 DR` denotes a debit. Contradictory signs such as `-100 CR` flag a row error. Preview settings are remembered per account only for identical column headers in the same order; the remembered date order and decimal sign give way to what a file itself proves. A changed layout or an older mapping without a header fingerprint triggers fresh detection. Map unrecognised columns manually. A column *Account*, *Account number*, *Account no* or رقم الحساب filled on every line names the account of each: with several accounts in it the file is refused (remove the column when it holds something else). |
| MT940 | Separate files per account and currency. `:61:` lines with booking dates, `RC`/`RD` reversals and `:86:` details (structured `?NN` subfields become text); running balance from `:60F:`. A `:61:` line that cannot be read is an error with its details: they are not given to the line before, and the running balance is not known after it. An `:86:` after the closing balance is about the statement and is left out. |
| CAMT.053 | ISO 20022 entries (any version: elements are read by local name): booking date, credit/debit (a reversal, `RvslInd`, keeps the direction `CdtDbtInd` gives: a returned payment is money in), end-to-end reference, remittance text, counterparty; running balance from `OPBD`. Statements in one file must name the same account and currency. An aggregate entry stays one movement (`aggregate: true`) with the bank entry reference and transaction details for manual allocation. Rules and automatic matching skip it. |
| OFX | Separate files per account and currency. FITID identifies repeat imports within one account regardless of the displayed reference. An identical line imported without a stored ID still counts as a duplicate: the same movement imported before from the bank's CSV (same date, amount and text; the ID shown for want of a reference is left aside). It takes the ID, and is known by it alone from then on: an identical line with another ID is another movement. A CSV of days already imported as OFX adds its lines again, so keep to one format for an account. OFX 1.x (SGML, elements without closing tags) and 2.x (XML), bank (`STMTRS`) and credit card (`CCSTMTRS`) statements: `DTPOSTED`, signed `TRNAMT` (on a card a purchase is negative, a payment positive), `NAME` and `MEMO`, the reference from `REFNUM`, `CHECKNUM` or `FITID`; the account (`ACCTID`) and currency (`CURDEF`) for the warnings. [Corrections](#corrections-in-ofx-files) (`CORRECTFITID`) change the line they name. |
| QIF | `!Type:Bank` / `!Type:CCard` records: `D` date (day first unless a date proves otherwise; `12/1'26` style years too), `T` or `U` amount, `P` payee, `M` memo, `N` number; `!Account` blocks name the account of the records after them: a file with records of several is refused. |

A text file is read as UTF-8 or UTF-16, else the Windows encoding of Arabic (1256) or Western (1252) Excel, whichever gives whole words; if the
preview does not show the descriptions as you know them, save the file as UTF-8 and pick it again.

Changing any CSV option clears the parsed rows. Choose **Update preview** and check the amounts before importing.
The preview shows what will be imported, flags lines that are already in the account and warns when
the file names another IBAN or currency. A file of any format holding several accounts, or several currencies, is refused
at preview and import, before anything is imported, with their names (`422 content: mixed_statement`, `mixed: "Main, Reserve"`). A PDF, an Excel workbook, a picture or another file that is no text
is refused (`422 content: not_a_statement`). A CAMT currency must match the selected account
(`422 content: other_currency`). Duplicates are detected with a hash of date, amount,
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

### Corrections in OFX files

A bank corrects a line it sent before with a new one that names it (`CORRECTFITID`) and says `CORRECTACTION`:

- `REPLACE`: the line takes the new date, amount and text; `DELETE`: it leaves the account (voided, kept with its history).
  The line's earlier version stays in its history. The preview marks these lines (`correction`), and the result counts
  them (`corrected`). A correction may name a line of its own file.
- Each counts once: the same file again changes nothing, nor does the original line or the replacement sent again.
- A line imported before without the bank's ID (from its CSV file) takes the ID of the OFX line recognised as the same, so
  a later correction finds it. A file that brings nothing else is imported for that; the preview counts them (`identified`).
- The line must not be reconciled: a matched or categorised one refuses the file with that line (`409
  correction_reconciled`), before anything is imported. Undo it and import the file again. A replacement of a line the
  account does not have is refused too (`409 correction_unknown`): import the statement with the line first. A day
  under a signed-off reconciliation stays as signed (`409 reconciliation_locked`).
- Undoing an import takes its lines out as the bank last had them; importing its file again needs the correction's file
  again too.

## Balances and totals

The dashboard's **Bank accounts** card and the Bank page show every account in use with the same figures and totals
(`GET /bank/balances`):

- **Balance**: the opening balance plus the account's lines up to today, in the account's currency; a line dated ahead
  counts from its day. An account in another currency also shows its value in AED at today's rate
  ([FX-RATES.md](FX-RATES.md)), or, when none was published in the last week, at the rate of the first account in use in that
  currency (IAS 21.23(a)). A cash float holds what the books say. An account no statement was imported into (entries by
  hand are none) shows its opening balance plus what the books moved on it since: in another currency the receipts, bill
  payments, purchases, cheques marked cleared by hand and entries in it, as a [revaluation](LEDGER.md) counts them.
  Money the line of another own account moved to it counts from that line on, at the rate the account had then, until its
  own line; a payment of a document in another currency counts at the rate the account was opened with, and
  what else the books have on it in dirhams (a journal, salaries) at today's rate. A journal with an exchange difference
  counts when it moves money from or to another cash, bank or card account; one that only restates the account does not,
  nor does one that restates two accounts in other currencies against unrealised exchange differences (7310): a transfer
  between them has a realised difference (7300) or none.
  When the first statement starts later than the opening day, what the books moved on the account between the two
  (payments typed until then) is in the balance too: as the statement's own running balance says it began, or, when its lines
  carry none, as the books have it, without what one of its lines tells: a payment, a purchase paid at once or a transfer
  that stayed on its day in closed books, and, while a line is still to reconcile, a payment of the same amount up to ten
  days before it (what an entry by hand booked is on the account already). When the books moved nothing before the first
  line, a statement whose running balances add up from its first line to its last says itself what the bank held then; one
  that begins with the opening balance counts only its lines.
  A journal called *Opening balances*
  (or *Opening balance*), and its reversal, brings the opening balance whatever its amount; another journal of the opening
  day does when the amount is the same. A member who does not see payroll totals gets
  their own books' figure, salaries left out, as the notice above the figures says. The list of accounts
  (`GET /bank/accounts`) and the assistant's `list_bank_accounts` give the same balances, with the latest statement
  balance beside them (`statement_balance`).
- **Before the opening day.** The opening balance holds what came before its date. Lines of a file or feed dated earlier come
  in as ignored (the preview warns, `before_opening`): they are not counted, not matched and block no close, and stay so until
  the opening date moves. Moving it makes them lines to reconcile, or the other way round. An entry by hand is not dated
  before it, and an older line still to reconcile is not booked (`422 date: before_opening`): ignore it.
- **Total bank balance**: the bank accounts in AED. Cash floats, money with payment providers and what is owed on cards
  have their own totals. Archived accounts are in none.
- **In the books**: the ledger balance of the account's code in AED, as the statement of financial position has it. It
  shows where it differs from the balance: lines to reconcile, payments recorded by hand that no statement has brought
  yet, an opening balance without its [opening journal](#ledger), or an exchange difference not revalued yet.
  A [reconciliation statement](#reconciliation-statements) names each item. Payments recorded without an account are on
  1010; when no account has that code, an archived one included, they are listed as *Recorded without an account*.
- Book figures are for members who see the whole ledger: the accounting area, and payroll totals once the company runs
  payroll ([SECURITY-MODEL.md](SECURITY-MODEL.md#access-per-area)).

## Reconciliation

Each line is **to reconcile**, **matched**, **categorised** or **ignored**.

- **Matched to invoices** (money in): the payment is recorded on each invoice (method "credit
  transfer", reference = bank reference and the line id). One line can settle several invoices;
  allocations must add up to the line. Undoing the match removes those payments again. Not on a credit
  card: money in there is a refund or the card's payment (`422 links: card_money_in`; categorise it), and
  its suggestions list no invoices or payouts. On an account in another currency the payment is worth the
  account's rate. An invoice or a bill in **another currency than the account** (a USD invoice paid in dirhams) is matched
  alone, with its amount in its own currency (`{ kind: "invoice", id, amount: "1000" }`, `kind: "expense"` for a bill; `422
  links: amount_required` without it): the line's AED makes the payment's rate, and the difference from the document's rate is
  a realised exchange difference ([LEDGER.md](LEDGER.md#exchange-differences)). On a dirham account such a document is
  suggested when the bank's text names its number or party and the line is within 5% of what it is worth.
  A match follows the rules of a payment entered by hand on the line's day: not before the supply (`422 date:
  advance_required`; a payment of the invoice it [replaces](E-INVOICING.md#credit-and-re-issue) fits on its own day, one of
  an invoice dated ahead from the day it was issued, `dated_later` when its date is in a later VAT period), nor before the write-off of a bad debt it would recover (`before_write_off`); money for a debt written
  off brings it back. A [cash float](#cash-floats-and-entries-by-hand) receives in cash (means 10).
- **Matched to recorded payments** (`payment`, see [Recorded receipts](#recorded-receipts)).
- **Money back on a supplier credit note** (money in, `{ kind: "expense", id: <credit note> }`): a supplier's refund of
  an open credit note (a supplier credit note with a due date) is suggested when it is exactly what is left of it, with
  the supplier's name or the note's number in the text; accepting it records the refund on the note (Dr bank,
  Cr 2000, as the note's own payment), up to what is left (`422 links: bill_amount_mismatch`). A note in a payment batch
  is set off there instead (`in_payment_batch`).
- **A bank facility's movement** (`facility`, with `part`): a loan's drawdown or instalment, a margin held or released,
  the bank's charge, what an invoked guarantee cost ([FACILITIES.md](FACILITIES.md#api)).
- **A transfer between own accounts** (`transfer`): see [Payment providers](#payment-providers).
- **Matched to expenses** (money out): linked; the expense posts itself, paid from the line's account: an
  expense whose payment posts to another bank code (one entered on its own posts to 1010) gets this
  account's code (a credit card's 202x, a second bank account's), so the entries that changes must not be in closed books,
  nor the input tax it moves in a filed VAT return (`409 period_locked`); undoing the match restores it. A matched immediate expense keeps its payment
  amount, currency, rate, direction, method, date and account. Reset the match before changing them or turning
  it into a bill (`409 reconciled`). A **bill** (a purchase to pay later, or an open
  bill brought over from another app, [MIGRATION.md](MIGRATION.md), [PURCHASING.md](PURCHASING.md#bills-and-payments))
  is paid by the match: it records a payment of what the line allocates to it (unsaid: the line's amount when it
  names one bill, what is left of each when it names several), from this account on the line's date, up to what is
  still owed, so a bill can be paid **in parts** by
  several lines and stays open for the rest; more than it owes is refused (`422 links: bill_amount_mismatch`). An
  imported bill only by a line dated after the cut-over (`422 links: before_cutover`). The bills plus the other
  expenses matched with them (at what the supplier is paid: self-assessed VAT is left out; supplier credit notes
  count negative) must add up to the line (`422 links: allocations_must_equal_amount`). Suggestions offer a bill for
  what is left of it; a bill its credit notes cover in a payment batch is never matched or suggested alone
  (`422 links: batch_not_payable`). Undoing the match removes the payment it recorded, even if the match was
  interrupted before it saved the payment ID on the line. Only expenses whose payment the ledger books on the
  bank count: not one paid or refunded in cash, nor one pending approval or rejected. Each document is
  listed once (`422 links: duplicate`). An expense can be created from the line in one step (net and 5% VAT split from the amount paid,
  editable; for reverse charge and imports the amount paid is the net and 5% of it is self-assessed);
  the expense and the match commit together. The purchase must post a payment from this account for the full
  debit in its currency. A bill, cash payment outside a float, or purchase waiting for approval cannot close a
  bank debit. Enter it separately and match it when approved.

A line is reconciled once, and whole or not at all: the line and everything it settles (payments of invoices and
bills, claims, receipts, a batch and its status, a cheque, a pay run or a returned salary) are written in one
transaction with the audit entries, and so is an undo. A failure, a lost connection or a server that stops in the
middle leaves nothing behind. A second attempt (another tab, automation, the assistant) gets
`409 already_reconciled`, a document changed since the match checked it `409 invoice_changed`. Matching and undoing one
line never overlap: while either runs, the other gets the first 409. Two lines matched to the same bill or claim at once: one gets `409 already_reconciled`
(afterwards `422 links: already_linked`), so a bill is never settled twice. A Stripe payment link a recorded payment retires is switched off at Stripe only after
the line is released, so a slow Stripe never holds the line. An opening bill cannot be deleted.
Undoing a match still clears the payment if an earlier version put that bill in the trash.
A match or its undo locks the company's row (shared) and then its documents (invoices, then batches, then purchases,
each in id order), so a key rotation, a return filed or the books closed wait for it or come before it.

**Interrupted matches of earlier versions**, which wrote the payments one by one: `POST /automation/run` puts them right
before it sends or books anything (`repaired.bank`): a line with only some of its payments goes back to unmatched
without them (`undone`), a line that its pay run names but that does not know it is matched to the run (`completed`;
the run is freed when the line is gone or booked otherwise), and a batch whose bills are all paid is paid (`batches`).
Each once, and never in closed books or under a signed-off reconciliation, nor where it moves input tax or bad debt
relief of a filed VAT return. By hand the same happens: a
payment left by such a match is recognised by the line id in its reference, also after a full restore, so undoing the
line removes it and matching again reuses it; matching a salary line again completes its run, and undoing the line
frees the run.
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
  transfers), or [split across several](#split-lines).
- **Ignored**: kept for the record, not part of the books.

Every line has a **Files** panel (link kind `bank_transaction`): the bank's advice, a remittance, a cheque copy
([FILES.md](FILES.md#links-to-records)).

Suggestions are ranked by amount (exact, part payment or within 1%), invoice or document number in
the bank text, customer or supplier name, the customer's virtual account named in the bank text
([VIRTUAL-ACCOUNTS.md](VIRTUAL-ACCOUNTS.md)), and date (expenses within 5 days). Automation matches an invoice by
itself when the line is its exact amount and names its complete number, or its customer's virtual account. Confidence is high,
medium or low. "Accept clear matches" accepts every line whose best suggestion is high and at least 20
points ahead of the next one. Both checks consider all candidates, including those outside the five
shown, except a variable-rate loan's instalment (`interest_required`), which is matched only with the interest of the
bank's statement typed beside it ([FACILITIES.md](FACILITIES.md#loans)). A line naming several documents needs manual allocation. The keyboard works in the reconcile panel: Enter accepts the first
suggestion, I ignores, J moves to the next line.

**Ask AI** sends the line's text, date and amount (never other data) to the company's AI provider and
returns what the line most likely is: an expense with supplier, category and VAT treatment (validated
like manual input), or an account to post to.

### Payroll runs and returned salaries

A WPS transfer leaves the bank as one debit for the run's net pay
([PAYROLL.md](PAYROLL.md#pay-runs)):

- **Pay run** (`{ links: [{ kind: "payroll_run", id }] }`, money out): the line must be exactly the run's net pay
  in AED (`422 links: allocations_must_equal_amount`) of an approved or paid run, matched once. An approved run
  becomes paid on the line's date from the line's account. Match reimbursements on their own bank lines.
  A run marked paid on another date or from another account moves only the salary payment. Neither the old nor
  the new date may be in closed books (`409 period_locked`). Undoing the match puts back what it changed (an approved
  run is approved again and its net owed in 2200); a run that would become unpaid while a salary of it is
  returned keeps the match until that return is undone (`409 salary_returned`).
- **Returned salary** (`{ kind: "payroll_return", id: <run>, employee_id }`): money in that the bank returned for
  one employee of a paid run (at most their net pay) puts it back in 2200 Salaries payable, owed again; money out
  paying it again (at most what is open) clears it. On the cash basis the return reduces the salary cost until it
  is paid again. A replacement can also be returned. Each employee's movements are checked in bank
  date order, then match order on the same day. The amount still owed must stay between zero and net
  pay after every movement. A return cannot predate the run payment. Undo dependent movements first
  (`409 return_paid_again`).
- **Suggestions** list a run whose net equals a payment within 7 days of its payment or due date, or with WPS,
  SALARY or PAYROLL in the text; owners and admins who reach payroll also get a salary coming back (or paid again)
  for one employee when the text has those words. They are never accepted automatically.
- **Access**: matching a run needs the bank area and payroll totals in the books (owners, admins, and accountants
  or viewers granted payroll totals); a returned salary names an employee, so it needs an owner or admin with the
  payroll area. Either pays salaries as **Mark as paid** does: through an API token, matching or undoing them
  needs the `full` scope (`403 insufficient_scope`).

## Find and match

**Find and match** (`GET /transactions/:id/candidates?q=&kind=`) lists every open document of the line's direction,
not only the likely ones: invoices, recorded receipts and supplier credit notes for money in; bills and other
purchases, expense claims, payment batches and payments recorded on bills or refunds on credit notes for money out; a
facility's expected movements either way. A document in another currency names it (`currency`, its `amount` in it) and is
matched alone. `q` searches the number, name and amount, `kind` keeps one kind; the line's exact amount comes
first, then the nearest dates; at most 50, of the areas the member reaches. Several can be chosen, each with what it
takes of the line (an invoice or a bill may take part of its balance).

**A difference** (`difference: { account, amount }` on `/match`): when the documents do not add up to the line,
what they leave is posted to an account with no VAT effect: bank charges a customer's bank took from a transfer
(2,985 received for invoices of 1,000 and 2,000: both paid, 15 to 7100 Bank charges, 2100 unchanged), a discount, or a
margin the bank applied to a payment (to 1190). `amount` is the difference the member saw, unsigned; it must be the
real one (`422 difference: amount`), and the account any of the chart but the VAT accounts (1300, 1310, 2100), the
control accounts 1100, 2000 and 1160, whose documents would not show it, income accounts (consideration the VAT return
would not show) and bank-module accounts (the line's own or another's: a transfer) (`422 difference: account`).
An expense within 1% appears as a suggestion for manual review only. The bank debit must equal the amount paid
to the supplier, including on an immediately paid purchase, unless you explicitly post the difference.
An AED debit can match an immediately paid foreign purchase at the dirham amount posted to the bank, excluding
self-assessed VAT.
Without it, allocations that do not add up are refused (`422 links: allocations_must_equal_amount`); expense
claims, payouts, transfers, pay runs and facilities take none (`422 difference: invalid`). The difference posts from the line (`source: "bank"`, Dr the account and Cr the
bank when less came in or more went out, else the other way), at the account's rate of the day for a foreign account;
undoing the line takes back the payments and the difference.

## Split lines

A line can be posted to several accounts at once (`POST /transactions/:id/categorise { lines: [{ account, amount, vat?,
note? }] }`): a loan's principal and interest, a settlement's sales and fees, salary and a bank fee. The amounts
are in the line's currency, positive, and must add up to it (`422 lines: allocations_must_equal_amount`); each income
part has its own VAT treatment (out of scope, exempt, zero-rated) and reaches the VAT return and the FTA Audit File on
its own (`part` numbers the lines). Transfers and marketplace payouts stay whole-line (`422 lines.N.account:
transfer`). One entry posts the total to the bank and each share to its account in AED. The last share normally
takes the rounding. If that would reverse its sign, larger shares absorb the difference without crossing zero.
The VAT return and audit file use these same shares. Earlier entries retain their original rounding. Correct a
split by undoing it and posting the allocation again, while its day is not in closed books (with income zero-rated or
exempt, nor in a filed VAT period).

## Cash floats and entries by hand

A **cash float** (Add account → **Cash float**, kind `cash`) is petty cash kept by a person (`custodian`) or a
branch, with its own ledger code from **1001–1009** (allocated like bank codes, skipping the company's own accounts), in
dirhams (`422 currency: invalid` otherwise). It has no statement and no bank feed: its balance is the **ledger
balance** of its code, so it includes purchases paid from it in Purchases. An existing float's cash goes in the opening
journal, or comes as a top-up.

- **Entries by hand** (`POST /accounts/:id/entries`, any account; on a bank account for a bank kept without
  statements): money spent or received posted to an account (`account`, `vat`, or `lines` to split), a purchase
  (`expense`, money out), a **transfer** from or to another own account (`transfer_account_id`: a float topped up from
  the bank posts Dr 1001, Cr 1010 once; when the bank's statement shows the withdrawal, categorise its line to the float
  and the transfer still posts once), a facility's movement (`facility`), or nothing yet (a line to reconcile). The entry
  is a line like an imported one (`manual: true`), reconciled at once: a failure removes it. Entries in closed books are
  refused (`409 period_locked`), and in a filed VAT period those its return reads (a purchase, income zero-rated or
  exempt). In the app the amount is typed without a sign: spent, received, transfer in or out
  decides it (the API takes money out as a negative amount). An entry nobody reconciled can be removed (`DELETE /transactions/:id`: voided, out of
  lists and balances, kept for record retention); a statement line cannot (`409 not_manual`).
- **Purchases paid from a float**: in the purchase form, payment method cash → **Paid from** the float (`paid_account`,
  a float's code; `422 paid_account: invalid` otherwise). Its payment leaves the float's code, in cash (the AED 100,000
  cash limit of input tax counts it, MD 256/2026 Art. 4(1)); it is never suggested for a bank line, nor matched to one
  of another account (`422 links: paid_from_cash`).
- **Matched to a float**: what a float's entry pays or receives is cash. A purchase typed as paid otherwise becomes paid in
  cash from the float when it is matched, with the cash limit of its input tax (a purchase of 120,000 + 6,000 recovers
  nothing), as if it had been entered on the float; its return must be open (`409 period_locked`). A bill's payment and an
  invoice's receipt are recorded in cash, and so is a receipt recorded before as a transfer or a card that the match moves
  to the float. Undoing the match puts the purchase or the receipt back. A cheque never clears into a float.
- **Typed into or out of a float**: a payment of an invoice or a bill whose account is a float (or 1000 cash) is in cash,
  whatever method it is sent with.
- **Cash count** (`POST /accounts/:id/count { date, counted }`, floats only): the books' balance on the date against
  what was counted; a difference is posted over or short to 7350 Cash over and short by an entry on the float (1,480
  counted against 1,500 in the books posts 20 short). Counting again posts nothing more.
- Floats pay no supplier payment batches and have no reconciliation statement (they are counted).
- An account of the company's own made on one of 1001–1009 before floats took those codes (or on 1010–1099, a code no
  bank account had) stays an ordinary ledger account: floats skip its code, and a split line, a rule's split or a
  match difference may book to it like any other account (only the bank module's own accounts are transfers there).

## Reconciliation statements

**Reconciliation statement** (an AED bank, card or provider account): the bank's balance on a statement date
against the **ledger balance** of the account's code, with what lies between:

- **book entries not on the statement yet** (unpresented payments, outstanding receipts): entries on the code up to the
  date that no reconciled line of the account stands for, e.g. a cheque handed over and not cleared, a payment
  recorded by hand (a line stands for one payment of a document: of two transfers on one invoice on the same day, the
  one no line reconciled stays outstanding); entries before the statement's start (the account's opening date, else its first line) are in the
  balance it starts from, but for those a later line tells ([Balances](#balances-and-totals): a payment of a closed month whose line
  came with the first statement is outstanding at the month's end). When the first line comes later than the opening date and the bank's balance is exactly the
  books' with everything booked before that line, those entries are in the balance the statement began with too (`start` is
  then the first line's day). What the opening journal has more or less than the account's opening balance (a cheque not
  presented when the books began) is one of them, also when that journal is dated before the opening day;
- **statement lines not in the books**: lines up to the date still to reconcile, or ignored.

The statement lists ledger entries of any document, so it needs the accounting area (view) besides the bank's. It
should show the ledger balance, less the outstanding entries, plus the unmatched lines; the **difference** must be zero
to sign it off (`422 statement_balance: difference`). `GET
/accounts/:id/reconciliation?date&statement_balance` shows it with a `preview_hash`. The app clears the preview
on edits and sends its exact date, balance and hash to `POST /accounts/:id/reconciliations`. If the statement or
covered lines changed, sign-off returns `409 reconciliation_changed`. Direct API clients can omit the hash to sign
the current figures. Sign-off (accountant) seals the statement with who and when, after the last one (`422 date:
not_after_last`). The account's lines dated on or before a signed-off statement are then locked: matching, categorising,
ignoring, undoing, removing or adding them, and undoing an import that holds them, answer `409 reconciliation_locked`
until an **owner reopens** it (`POST /reconciliations/:id/reopen`, audited `bank.reconciliation_reopened`; API tokens
need `full`). If the company key changed while reopening, reload the signed statement and retry
after `409 key_rotated`. Sign-off and removal of manual entries run one at a time. An account with a signed or reopened
statement can be archived but deletion returns `409 lines_kept`; the database refuses it too (a deletion straight in
SQL fails while the account has statements; deleting the whole company removes both). This preserves supporting
records under Cabinet Decision 74/2023, Arts. 2–3. Statements are listed at `GET /reconciliations?account_id`, and each comes as PDF, XLSX or CSV for
auditors (`GET /reconciliations/:id?format=`). Example (`tests/bank.rs`): an opening balance of 10,000, a cheque of 500
not cleared and a 25 fee not categorised: the ledger shows 9,500, the statement 9,975, the difference is 0.

## Zero-rated income after the e-invoicing go-live

Income booked from a bank line as **zero-rated** and dated on or after the company's e-invoicing go-live
([E-INVOICING.md](E-INVOICING.md)) needs an e-invoice (MD 243/2025 Art. 3 and 6(1); a zero-rated supply needs a tax
invoice anyway, Decree-Law Art. 65(1)): categorising it is refused with `422 vat: needs_einvoice` unless
`einvoice_reason` says why there is none: `consumer` (a sale to a consumer, MD 244/2025 Art. 5(2)) or an exclusion of
MD 243/2025 Art. 4(1)(a)–(j) as replaced by MD 269/2026. Use the invoice editor for (g)–(i)
so the supporting details are kept. The bank line accepts the first six (`financial_services`, `sovereign`, `airline_ticket`, `airline_ancillary`, `airway_bill`,
`tax_group` from 1 January 2027 through 31 December 2028). The line keeps it and the audit log has `bank.zero_rated_without_einvoice`. Exempt income
(interest on loans the company gives, Executive Regulation Art. 42) and out-of-scope income (deposit interest) need none. **Create invoice from this line** (`POST
/transactions/:id/invoice/issue { customer_id, description }`, sales area; API tokens: `full`) issues an invoice of one
zero-rated service line for the amount received (credit transfer when the profile has an IBAN). It uses today's
issue date and the bank date for the payment and any earlier supply (VAT Decree-Law Art. 25). For a foreign
receipt, the invoice uses the Central Bank rate for the supply date (Art. 69). The match keeps the bank
rate and posts any exchange difference to 7300. It queues the invoice for e-invoicing and matches the line to it. Concurrent requests for the same line return `409 already_reconciled`
while the first runs. The line keeps its invoice ID through a reset that keeps the invoice ([What a line
created](#what-a-line-created)). Retrying with the same customer and description
on an unmatched line dates the saved draft on actual issue or matches the existing issued invoice unchanged. Check the original invoice if the
details differ (`409 invoice_changed`). Deleting a draft left that way lets the line create a new one.

The VAT return lists such lines that record no reason (booked before this
guard) in the check `bank_income_zero_rated` (warning); all bank income stays in the `bank_income` check (info).

## What a line created

A line remembers the purchase (**Create expense**, a rule, a facility's charge) or the invoice (**Create invoice from this
line**) it created. Claims, transfers and other documents are only matched: undoing the line frees them. Undoing a line
that created its document asks whether the document goes too. `POST /transactions/:id/reset` without an answer changes
nothing and returns

```ts
409 { error: "created_document", document: {
  kind: "expense" | "invoice", id, updated_at, label, date, amount, currency,
  action: "delete" | "reverse" | "credit" } } // what `remove` does to it
```

Send `{ created_document: "remove", document: { id, updated_at } }` (or `"keep"`; else `422 created_document: invalid`) with
the document as the question named it. An answer that names no document, another one or an earlier version changes nothing
and gets the question again; one about a document the line has no more to do with is `409 already_reconciled`. `remove` undoes the match and takes the
document out of the books in one transaction: a purchase goes to the trash, or is reversed under corrections by adjusting
entries only ([LEDGER.md](LEDGER.md#corrections-by-adjusting-entries)); an issued invoice gets a credit note of all of it
(`409 approval_required` where the member's credit notes need approval). It is refused whole when the document cannot go: its
date is in closed books or a filed VAT period, it has other payments, or a landed cost or a claim rests on it. API tokens need
`full`. `keep` leaves the document in the books as paid from the account; the line then suggests it. No question is asked
once the document left the books, nor for a line that cannot be undone (`409 period_locked`). Automation always keeps.

A rule does not create a purchase again for a line whose purchase was removed; a facility's charge matched again creates a
new one.

## Recorded receipts

A cheque or transfer typed on its invoice ([API.md](API.md#invoices-and-credit-notes)) is reconciled with its statement line without
recording it again: a link `{ kind: "payment", id: <invoice>, payment_id: <payment> }` (money in; money out: a refund on
a credit note, for a payment provider's statement). A payment typed on a **bill**, or money back typed on a supplier's
credit note, is reconciled the same way, `id` the purchase (the line then shows it as an `expense` link with
its `payment_id`); one paid in cash or by a cheque of the register is not (`payment_not_matchable`). The line must add up
to the payments it names, in its currency; a payment typed on a bill or an invoice in another currency counts what it was worth in
dirhams.
Loyalty points, applied credit, marketplace settlements and register cheques cannot be matched as receipts
(`422 links: payment_not_matchable`). On imported documents both the payment and the bank line must fall after the
cutover (`422 links: before_cutover`).

- **Where it was recorded.** A payment typed on an invoice can name the account the money went to (`account`):
  a bank account, 1000 Cash or **1170 Undeposited funds** (cheques and cash waiting to be deposited;
  `GET /invoices/deposit-accounts` lists them). Unsaid, the payment means decide (cash or 1010).
- **Deposited.** Money in hand (cash, undeposited funds) stays on its own day there; the match deposits it: Dr the
  line's account / Cr 1170 on the line's date. A cheque received into 1170 on 5 March and deposited on 8 March: 1170
  holds it from the 5th to the 8th, then nets to zero.
- **Moved.** A payment typed as a bank payment moves to the line's account and date.
- **Kept.** One typed on the line's own account stays on its day when that day is in closed books or in a signed-off
  statement of the account, or when its voucher is printed: the receipt of the month's last day, booked by the bank after
  the close, clears the item outstanding at the month end, and no closed entry moves. On another account a closed day
  refuses the match (`409 period_locked`).
- **When.** A payment cannot move before the supply (`422 date: advance_required`) nor before a write-off of the
  invoice it recovers (`before_write_off`): the debt would be paid before it was written off and the VAT relief stay. The
  line then stays to reconcile, also by automation.
- **Once.** A payment a line already reconciled (or recorded) cannot be reconciled by another (`409
  already_reconciled`; two lines at once: one of them). Undoing the line puts each payment back where it was; a bill's
  payment is shown as recorded by the line until then.
  To delete a reconciled transfer, undo its bank match first (`409 payment_linked`).
  Tests: `a_payment_typed_on_a_bill_is_reconciled_with_its_line`, `a_payment_of_a_closed_month_stays_there_when_its_line_comes`.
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
  received cheque posts on the day it is received, so one for retention released on a later day
  (`422 links.N.amount: released_later`) is recorded without the invoice and allocated on the day of the release. A
  **security cheque** (a tenant's, an employee's guarantee) is `held`: it settles and posts nothing, is never reminded of
and never counted in what is held or outstanding; it is returned at the end, or allocated to the documents a called
guarantee pays.
- **Schedules.** `count` cheques of one amount, numbered on from the first (000101, 000102…), dated every
  `every_months` from the first date, sharing one invoice or bill in date order; all or none are recorded, and
  together they may not settle more than the document asks.
- **Once.** A cheque typed again while one with the same number, bank, party, currency and amount is open is questioned
  (`409 duplicate`; `allow_duplicate: true` records it), alone or in a schedule.
- **Never before its date.** A cheque is not presented before the date written on it (Federal Decree-Law 50/2022
  Art. 648): depositing, clearing, bouncing or a part payment before it is refused (`422 date: before_cheque_date`), and
  bank suggestions never offer it before then. Clearing or returning a cheque cannot predate the payment it
  settles or reverses. This includes later allocations, partial payments and re-presentations (`before_allocation`). The register warns after six months (Art. 649). The drawee may still pay (Art. 651(1)), so late receipts and actual clearings can be recorded.
- **Clearing.** A bank line of exactly what the cheque holds, the right way (money in for a received cheque, out for an
  issued one), on or after its date, clears it: link `{ kind: "cheque", id }`. Suggestions rank the cheque number in the
  bank's text (a deposit slip or a cheque debit carries it), the party's name and the date; on import, a deposit with
  the number and the exact amount is matched by itself. Without bank statements, **Mark as cleared** records the day
  and account by hand; a line that shows it later takes the clearing over (and gives the hand marking back on its
  undo). Undoing the line takes the clearing back. An issued cheque can clear only on its drawing account,
  including when marked by hand. Reconciliation follows each payment's bank line, so a second cheque on the
  same document and day stays outstanding until matched.
- **Bounced, returned, cancelled.** What the cheque settled is owed again from that day, through a negative payment
  of the cheque on each document: the receipt and its return both stay on the invoice and on the customer's statement,
  so earlier periods do not move. If an excess card payment has already been refunded, the returned cheque
  reopens the balance after that refund. A replacement records a new cheque for the same party, amount and documents, linked
  both ways (`replaces`, `replaced_by`). It is received or handed over on or after the day the first one came back
  (`422 date: before_bounce`), and is another paper: one like a cheque still open is questioned (`409 duplicate`;
  `allow_duplicate: true` records it). A cheque a bank line cleared is paid: it no longer bounces; one only marked
  cleared by hand still can (the bounce takes the marking back, from the day it was made).
- **Partly paid.** When the account holds less, the bank may pay what it holds (Art. 648(2)): `partial { amount }`
  returns the rest to the documents and keeps the paid part waiting for its bank line. After clearing, record
  another collection up to the residual face amount. Each collection keeps its own date, payments and clearing.
  Undo newest first. Reset its bank line, then use **Undo latest collection** to withdraw the additional receipt
  while its day is not in closed books and restore the preceding clearing.
- **Bank charges** for a returned cheque come through their own statement line, categorised to 7100 Bank charges like
  any bank fee (with their VAT, when the bank's tax invoice shows it); the register does not book them twice.
- **Reminders.** The bell counts cheques received whose date is within a week (to deposit), cheques issued due within
  a week (keep the account funded), stale and bounced ones. Owners and admins get a weekly count-only email while
  cheques reach their date within 7 days. Automation rules have the object `cheque` with the events `maturing` (`days`
  before its date, at most 90) and `bounced`; webhooks have `cheque.bounced`.
- **Report.** The register's summary per direction and currency (`currencies`): held or outstanding in total and per bank, by month (the maturity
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
(Executive Regulation Art. 54(2)), a cheque given against the bill within those six months extends its
instalment to the later of the bill's due date and the cheque date kept on the payment (`cheque_date`).
Correcting the date updates each bill payment in the same transaction. A change to closed books or a
filed return is refused (`409 period_locked`). A bounce, return or cancellation ends the extension on
that day. A late handover leaves the bill's own deadline in force. A payment recorded before payments kept the cheque's date
has the register's, unless the bill's six months ended on a day the company had closed by its `ledger_rules2_from`. Payment counts
on bank clearance ([TAX-FILING.md](TAX-FILING.md#unpaid-bills-and-cash-payments)). The register's cheques settle documents in their own currency at the document's rate (no exchange
difference on foreign-currency cheques). Refunds by cheque to customers (credit notes) are recorded as payments on the
credit note, not in the register.

## Printing cheques

Cheque books belong to a bank account (Bank → Cheques → Cheque books): the first and last leaf numbers (their width
kept: 000550), handed out in order and never twice; a spoilt, torn or lost leaf is **voided** with its reason (`422
number: used` for one used or voided already; audited `cheque_book.leaf_voided`). An issued cheque recorded with its
book takes the next leaf. Ranges on one account cannot overlap, including at the endpoints. Leading zeros affect printing only. Each book reserves the numbers already used as well as those left. Voiding or issuing a leaf also checks earlier books, including numbers voided ahead.

Each book has a **print layout**: a preset leaf (`standard`: 203.2 × 88.9 mm, the common 8 × 3.5 inch UAE leaf) and
the fixed fields placed in millimetres from its top-left corner: the eight date boxes (DDMMYYYY, their width), the
payee, the amount in words on up to two lines (English or Arabic, `words.rs`), the amount in figures (its right end)
and the "A/C PAYEE ONLY" crossing. The **calibration print** draws the leaf's outline, a 10 mm grid and every field
with a sample: held against a real leaf it shows how far to move each field. No designer: the fields are always these.
Banks' leaves differ; measure yours and adjust before printing real cheques.

Printing (`POST /cheques/print`, accountants with purchases; the full scope for API tokens) puts each issued cheque on
a page the size of its leaf. A cheque printed before needs a reprint reason (`409 reprint`), kept in its history. The
amount in words shrinks down to 6 points to fit on its two lines; one that still does not fit, or a payee's name longer
than its line, is not printed (`409 cheque_words_overflow`, `cheque_payee_overflow`): use a smaller text or a wider line in
the book's layout.

**Payment batches by cheque.** A supplier payment batch made with `method: "cheque"` needs no IBANs: marking it sent
issues one cheque per supplier for its bills (from the account's newest cheque book when there is one) and the batch
is paid; the cheques clear one by one. It makes no bank file (`409 cheque_batch`). Supplier credit notes are not set off
in a cheque batch; apply them on the bills first.

## Payment providers

Stripe, payment plugins (Tabby, Tamara, N-Genius…) and card terminals pay out later, net of their fees. A **payment
provider balance** account (Add account → Payment provider balance; owners and admins) is a clearing account for one
provider (`stripe`, `pos` for card payments at the till, `plugin:<install>`): a bank-module account with its own code
(1011…), so its statement is reconciled like any other.

A clearing account made before clearing accounts started at 1011 can sit on **1010**, where payments recorded without an
account post too: its balance, and the provider comparison, then mix bank receipts in. The close checklist names such
accounts (`clearing_on_bank_code`, a warning that does not block closing: [LEDGER.md](LEDGER.md#closing-a-period)).
Check their entries, then make a new payment provider balance account (it takes 1011 or later) with the switch date
from which the provider's receipts go to it, and archive the old one.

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
  account (CSV). Use **Payouts CSV** for plugins that report settlement details (see [PLUGINS.md](PLUGINS.md)):
  a settlement's fee and payout rows appear from the day after its date, once its batch is complete.
  Moving the Stripe opening date earlier starts the next sync from the new date, including that day in Dubai.
  Existing transaction IDs are skipped. Older syncs without a recorded start date replay once from opening.
  Resetting a fee match keeps the purchase and its VAT treatment. A repeat sync uses the original purchase
  identified by the line's history. A changed or unavailable purchase needs review. This preserves the record of
  corrections under VAT Decree-Law Article 78(1)(i).
  For local standard-rated fees on plugin and terminal imports the exact description `Provider fee` books the fee
  against the account name as supplier. Check the supplier and supporting invoice. Use a rule or enter other fees manually.
- **Disputes.** A chargeback of a card payment recorded on an invoice (the dispute names the payment intent the
  receipt was recorded under) reopens the invoice: the line records a negative payment on it on the dispute's day
  (Dr 1100 Receivables / Cr clearing, "Payment reversed"), so the customer owes it again (reminders, statements,
  ageing); undoing the line removes it. A dispute won pays it again the same way. Each sync books disputes oldest
  first (a day's chargebacks before its wins), so a chargeback and its win read together both book. A charge never
  holds less than nothing nor more than its receipt: a chargeback whose dispute was won is undone only after the win's
  line (`409 dispute_order`, checked again on the version of the invoice the undo writes, so a win booked while the
  undo runs stops it too), and a chargeback of a charge whose overpayment was already refunded is left unmatched for
  review (booked, the invoice would show paid while the customer owes it). It is not a credit note: the sale and
  its VAT stand (a debt never recovered is written off as a bad debt, [TAX-FILING.md](TAX-FILING.md)). A dispute of a
  charge with no such receipt (before the switch date, another currency) debits other expenses (7900) against
  clearing, and its win reverses that entry.
  The customer payment stays recorded. Fee refunds are supplier credits. Review other adjustments manually.
- **Balance.** Give the Stripe connection Balance read access. A sync stores available plus pending for the account
  currency, replacing that Dubai day's earlier reading. Compare it with the ledger through that date in Bank.
  A sync books Stripe's transactions up to an hour before it, so sync at least an hour after the last transaction
  of the period's last day. The close checklist flags a difference or missing reading for that exact date for review.
  A missed historical reading cannot be reconstructed from today's balance; readings are kept for about 13 months.
- **Fees' VAT** (`fee_vat`): `reverse_charge` for a provider abroad that holds the company's TRN and charges no VAT
  (Stripe's UAE terms): the company accounts for 5% (boxes 3 and 10, Federal Decree-Law No. 8 of 2017 Art. 48);
  `standard` for one charging 5%, recovered only with its tax invoice (`fee_tax_invoice`, Art. 55(1)(a)).
- **The payout** leaves the clearing account and arrives in the bank: the bank line's suggestions offer the clearing
  account's payout line of the same amount within five days (`transfer`); accepting it categorises each line to the
  other's account in a single transaction. Both lines keep the selected counterpart. Undoing either frees
  the pair and leaves the other line categorised. Reset a pair before changing its category. For a transfer between currencies, the outgoing amount posts at its frozen rate and any difference
  on arrival goes to 7300 on the incoming date (IAS 21.28). Each incoming line clears only its own transfer.
  An equal transfer still in transit remains outstanding until its own bank credit arrives. The clearing account then holds what the provider has not paid out yet,
  as its balance at the provider.

Example (tested in `tests/scenarios/online_payments.rs`): three card payments of 3,675 with 112 of fees and a 3,563
payout: 1011 nets to zero, 7100 holds 112, boxes 3 and 10 show 5.60, the bank equals its statement. A credit note's
refund through Stripe then leaves 1011 (the fee stays in 7100), and a fee with 5% VAT is recovered only with the tax
invoice.

## Automation

Runs after every import and whenever an accountant opens the app (the server never holds company keys,
so it cannot run on its own):

1. **Rules**: a rule tests a line by its text ("contains X") and up to ten **conditions** on the text,
   description, reference, counterparty (contains, is, starts with, ends with) or the amount without its sign (is,
   between, bounds included), all of them or any (`any`), for the accounts it names (`account_ids`, none: every one)
   and a direction. Then it posts the line to an account (with the VAT treatment of an income account and the
   tracking dimension values of its `dims`, [DIMENSIONS.md](DIMENSIONS.md); a split names its own, and the form asks for the
   VAT treatment of each part that is income; left out over the API it is out of scope), **splits** it
   (by percent, a fixed amount, and one split taking the rest; or percentages adding up to 100, the last taking the
   rounding: a 70/30 split of 100.01 is 70.01 and 30.00; fixed amounts that leave nothing for the rest cannot book the line), or (money out)
   makes a purchase with a supplier (its profile's TRN and country with `supplier_id`), category and VAT treatment.
   Rules are tried **highest priority first** (`priority`), then the more specific (more conditions, an account scope or
   a direction), then the older; the first that fits applies. Rules marked automatic apply without asking; "Always post
   lines containing this text the same way" in the reconcile panel creates one. Rules are edited (`PUT /rules/:id`,
   history kept) and **tried** on the lines of the last 90 days before saving (`POST /rules/test`: how many fit and what
   each would post, or why it cannot: a tracking value archived since, zero-rated income that needs an e-invoice, a split
   larger than the line, money in on a purchase rule; each amount in its account's currency; nothing is written). A line an automatic rule fits and cannot book waits for a person; **Apply rules** says how many. Rules saved before conditions existed keep working as saved.
2. **Invoice payments**: a line paid in full whose text contains exactly one complete open invoice number (internal punctuation and spaces are optional) is
   matched and the payment recorded; a line whose text has the reference of exactly one recorded payment of its
   amount is reconciled with it (on a clearing account, refunds too). Everything else waits for a person.

A line from the bank's notification (`provisional`) is left to a person until its statement line pairs with it
([BANK-CONNECTORS.md](BANK-CONNECTORS.md#bank-notifications)).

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

Only categorised lines (and a match's difference) post from the bank module (matched documents post themselves): money in
debits the bank account's ledger code (1010, 1011, … one per account) and credits the chosen account,
money out the other way round. A line on an income account also carries its VAT treatment and lands in no box
(out of scope, the default: deposit interest, dividends), box 5 (exempt) or box 4 (zero-rated) of the VAT return
([TAX-FILING.md](TAX-FILING.md#income-outside-invoices)). A rule keeps the treatment it was saved with. A line of an account in another currency converts at the
Central Bank's rate of the line's date, as an invoice does (IAS 21.21; VAT Decree-Law Art. 69 for the boxes its income
reaches), frozen when it is categorised; only when no rate was published in the week up to that date does it take the
account's own AED rate. Lines categorised before this rule keep the rate they were posted at, and changing the
account's rate later converts only lines that take it from then on (posted lines, filed periods included, keep theirs;
a revaluation restates the lines matched or categorised and the opening balance from the rates they had,
[FX-RATES.md](FX-RATES.md#revaluation); changing the currency, opening balance or opening date it read is
`409 period_locked` once its day is in closed books). A transfer
between two own accounts posts once, from the money-out side, when both legs are categorised; when the legs differ in
AED (two currencies, the bank's spread) the money-in side posts the difference to 7300 FX differences,
so each account shows what really left and arrived. Within five days reciprocal categorisations
pair once, at equal amounts for the same currency or within 1% in AED for different currencies.
The second side pairs also when the first is in closed books or under a signed-off statement, as long as the entry there
stays as it is: money that left on 30 November, November closed, and arrived on 2 December. A pairing that would move
that entry to another day is refused (`409 period_locked`, `reconciliation_locked`). A same-currency receipt short by up to 10% of the amount sent (or up to 100 in its currency,
when that is more) is not categorised to the other account on its own (`422 account: confirm_transfer`): if the
shortfall is a bank fee, match it to the debit as a transfer. The fee posts to 7100 at the receiving line’s rate, with
any separate exchange difference on 7300. A wider gap is taken for another transfer; Suggestions still offers the pair.
For different currencies with a wider spread review the signed AED gain or loss in Suggestions and
match the specific counterpart with a transfer link. Reset breaks the saved pairing.

Each bank account has its own ledger code (1010, 1011, …, skipping codes of custom ledger accounts;
allocated one creation at a time). The codes are part of the chart: manual journals (e.g. an opening
balance) and fixed assets can use them, they are listed with their balances, and a custom account
cannot take one (`422 code: taken`).
Opening balances belong in the opening journal: one whose memo begins with "Opening balance" (or الأرصدة الافتتاحية), or one
dated the account's opening day or before it. When the bank's closing balance of 31 December opens books that begin on 1 January, a
journal of the week after that opens several accounts of the balance sheet at once counts too; the bank alone against equity is
money the owner put in, and adds to the balance. Archive an account with ledger activity. Even a reversed
journal or a zero balance preserves the account and its code (`409 lines_kept`, Cabinet Decision 74/2023
Arts. 2–3). An account added later skips codes retained by earlier journals or postings. Payments made
without specifying an account still use the built-in Bank code 1010.

## Security

Accounts, lines, import batches, rules, reconciliation statements and facilities are encrypted with the company key and re-encrypted on key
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
picker. Unarchiving brings it all back. Lines left to reconcile keep blocking the close of the books
([LEDGER.md](LEDGER.md#closing-a-period)): the screen says how many before it archives, and the close checklist names
the archived accounts that hold them.

A line dated in [closed books](LEDGER.md#closing-the-books) cannot be matched, categorised, turned into an expense or reset
(`409 period_locked`): each of these posts on the line's date. Ignoring it posts nothing and stays allowed. Resetting a
line also gives its expenses back their own payment date and account: it is refused too when that would change an entry
in closed books. In a **filed VAT period** whose books are open the bank is still reconciled, as statements often come after
the return: receipts, payments, transfers, charges and salaries are no part of it. What the return reads is refused there:
income booked as zero-rated or exempt, a purchase or invoice made from the line, input tax that a payment moves (a bill
paid after six months, the cash limit) and a bad debt it recovers. Test `money_of_a_filed_quarter_is_still_reconciled`.

## API

All under `/api/companies/:cid/bank`.

| Method | Path | Body | Result |
| ------ | ---- | ---- | ------ |
| GET | `/accounts` | – | `{ accounts: Account[], ledger_accounts: { code, name }[] }` with balances and counts |
| GET | `/balances` | – | `{ as_of, accounts: { id, name, kind, bank, iban, currency, balance, balance_aed, books, last_date, unmatched }[], totals: { bank, cash, clearing, card }, books: { bank, cash, clearing, card } \| null, unassigned }` ([Balances and totals](#balances-and-totals)): accounts in use, totals in AED (a card's is negative while money is owed); `books` null for a member who does not see the whole ledger |
| POST / PUT | `/accounts[/:id]` | `{ name, kind?: "bank" \| "card" \| "clearing", bank?, iban?, bic?, currency?, exchange_rate?, opening_balance?, opening_date?, provider?, fee_vat?, fee_tax_invoice? }` (`kind` only when adding: `422 kind: locked` later). `clearing` (owner or admin): `provider` (`stripe`, `pos`, `plugin:<install>`; one account each, `422 provider: taken`; fixed, `422 provider: locked`), `fee_vat` (`reverse_charge` default for Stripe, `standard`), `opening_date` required (the switch date) | `Account` (with `kind`, `bic`, `provider`, `fee_vat`, `fee_tax_invoice`). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| DELETE | `/accounts/:id` | – | `204` (admin; 409 `reconciled` \| `lines_kept`: archive it instead, also while ledger entries, journal requests, payments or reconciliation statements are recorded against it; 409 `payment_batches` while a supplier payment batch pays from it) |
| POST | `/accounts/:id/archive` | `{ archived }` | `Account` (admin) |
| POST | `/accounts/:id/preview` | `{ content, format?, mapping?, expected_currency? }` | format, mapping, headers, sample rows, `warnings` (`other_account`, `other_currency`, `before_opening`: lines the opening balance holds, which come in ignored), lines with `duplicate` and `correction` (`replace`, `delete`), counts `new`, `duplicates`, `corrections` and `identified` (lines already here that take the bank's ids); `422 content: mixed_statement` with `mixed`; `409 correction_reconciled \| correction_unknown` |
| POST | `/accounts/:id/import` | same + `filename?` | `{ import_id, imported, corrected, duplicates, identified, automation }` (`import_id` null without new lines). Send the reviewed currency on both requests. A currency change invalidates the import (`409 account_changed`). Saving the mapping and lines is atomic. |
| GET / DELETE | `/imports[/:id]` | – | batches (`reconciled` count) / undo |
| GET | `/transactions?account_id&status&q&line&limit&offset` | – | `{ total, items }`, newest first. Search text, counterparty, reference and amount before paging (zero-based offset, default limit 1,000, maximum 5,000). `line` looks up one UUID including archived accounts. `provisional: true` on a line from the bank's notification that its statement has not brought yet; `booked_on`: the bank's booking day of a line reconciled on its notified day, which a reset moves it to ([BANK-CONNECTORS.md](BANK-CONNECTORS.md#bank-notifications)) |
| GET | `/transactions/:id/suggestions` | – | ranked candidates |
| POST | `/transactions/:id/match` | `{ links: [{ kind, id, amount?, payment_id?, part? }], difference?: { account, amount } }`; `kind` also `payment` (a recorded payment of an invoice, credit note or bill, `payment_id`), `transfer` (`id`: the other own account's line), `expense` for money in (a supplier credit note) and `facility` (`part`, [FACILITIES.md](FACILITIES.md#api)) | line; `422 links: allocations_must_equal_amount \| amount_exceeds_due \| amount_required \| payment_not_matchable \| transfer_only \| before_cutover \| bill_amount_mismatch \| bill_changed \| batch_not_payable \| card_money_in \| duplicate \| …`; `409 already_reconciled \| period_locked`; `409 invoice_changed` when a payment was recorded on a matched invoice after the match checked it (the line records nothing and stays unmatched) |
| POST | `/transactions/:id/categorise` | `{ account, note?, vat?, einvoice_reason? }` or `{ lines: [{ account, amount, vat?, note? }] }` | line. `vat` only for an income account: `out_of_scope` (default), `exempt` or `zero`, its VAT return box ([TAX-FILING.md](TAX-FILING.md#income-outside-invoices)); `422 vat: invalid` otherwise, `vat: needs_einvoice` ([after the go-live](#zero-rated-income-after-the-e-invoicing-go-live)). `422 account: vat_account` for 1300 (input VAT comes from purchases) |
| POST | `/transactions/:id/expense` | paid expense fields in the line's currency (`409 duplicate` for a repeated supplier document, `allow_duplicate: true` after confirmation, also within `expense` on manual entries), no `pay_later` or `due_date` (`422 bank_payment_required`) | `{ transaction, expense }` |
| GET | `/transactions/:id/candidates?q&kind` | – | open documents for [Find and match](#find-and-match) |
| POST | `/transactions/:id/invoice/issue` | `{ customer_id, description }` | `{ invoice_id, number, transaction }` ([zero-rated income](#zero-rated-income-after-the-e-invoicing-go-live)) |
| DELETE | `/transactions/:id` | – | `204`, a line entered by hand not reconciled; `409 not_manual \| already_reconciled \| reconciliation_locked` |
| POST | `/accounts/:id/entries` | `{ date, amount, description, counterparty?, reference?, account? \| lines? \| expense? \| transfer_account_id? \| facility?, vat?, note?, einvoice_reason? }` | line (`201`) |
| POST | `/accounts/:id/count` | `{ date, counted }` | `{ date, book, counted, difference, line }` (floats; `422 account: not_cash`) |
| GET | `/accounts/:id/reconciliation?date&statement_balance` | – | the statement ([Reconciliation statements](#reconciliation-statements)); `422 account: aed_only \| cash_count` |
| POST | `/accounts/:id/reconciliations` | `{ date, statement_balance, preview_hash? }` | signed-off statement. `422 statement_balance: difference`, `date: not_after_last`, `409 line_in_progress` or `reconciliation_changed` |
| GET | `/reconciliations?account_id`, `/reconciliations/:id?format` | – | statements / one (or its PDF, XLSX, CSV) |
| POST | `/reconciliations/:id/reopen` | – | owner; `409 not_locked` |
| POST | `/transactions/:id/ignore` | `{ ignored }` | line |
| POST | `/transactions/:id/reset` | `{ created_document?: "remove" \| "keep", document?: { id, updated_at } }` ([What a line created](#what-a-line-created)) | line (undoes payments); `409 created_document` \| `already_reconciled` \| `period_locked` \| `reconciliation_locked` \| `dispute_order` \| `in_batch` |
| POST | `/transactions/:id/ai` | – | `{ kind, account, expense?, confidence, notes }` |
| POST | `/accept-suggestions` | `{ account_id? }` | `{ matched }` |
| GET / POST / PUT / DELETE | `/rules[/:id]` | `{ contains, direction, conditions?: [{ field, op, value, to? }], any?, account_ids?, priority?, account?, vat?, dims? \| splits?: [{ account, percent? \| amount?, vat?, dims? }] \| supplier, supplier_id?, category, treatment, auto }` (`422 dims: invalid \| archived`, `splits.N.dims`) | rules (highest priority first). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/rules/test` | a rule | `{ matched, lines: [{ id, date, amount, currency, description, status, would, refused }] }` of the last 90 days; `refused`: the code for a line it could not book (`archived`, `needs_einvoice`, `allocations_must_equal_amount`, `expense_rules_are_money_out`), `would` is `null` then |
| POST | `/rules/apply` | – | automation counts, `refused: [{ transaction_id, rule_id, error }]` |

Agent and MCP tools: `list_bank_accounts`, `list_bank_transactions`, `suggest_bank_matches` (read),
`reconcile_bank_transaction`, `categorise_bank_transaction`, `create_bank_rule` (write); `list_cheques` (read),
`record_cheque` (write).

The cheque register and cheque books ([API.md](API.md#cheques)):

| Method | Path | Body | Result |
| ------ | ---- | ---- | ------ |
| GET | `/api/companies/:cid/cheques?direction&status` | – | `{ items: Cheque[], summary: { received, issued } }`. Each side gives counts and `currencies[]` with amount, buckets, by_bank and by_month. Only single-currency lists have an overall monetary total. (the member's areas: received with sales, issued with purchases) |
| POST | `/cheques` | `{ direction, number?, bank?, party?, contact_id?, amount, currency?, date?, cheque_date, security?, memo?, links?: [{ id, amount? }], account_id? (issued), book_id?, payee_only?, allow_duplicate? }` | `201` `Cheque` |
| POST | `/cheques/schedule` | the same with `count` (2–60) and `every_months` (1–12), one link at most | `201` `Cheque[]` |
| GET / PUT | `/cheques/:id` | `{ number?, bank?, party?, memo?, cheque_date? }` while held or outstanding | `Cheque`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/cheques/:id/{deposit,clear,bounce,partial,undo_partial,return,cancel,allocate}` | `{ date?, account_id?, reason?, amount?, links? }` | `Cheque`; `409 cheque_status \| cheque_unallocated \| period_locked`, `422 date: before_cheque_date \| before_allocation` |
| POST | `/cheques/:id/replace` | `{ number?, bank?, cheque_date, date?, book_id?, allow_duplicate? }` | `201` the new `Cheque`; `422 date: before_bounce`, `409 duplicate` |
| POST | `/cheques/print` | `{ ids, reprint_reason? }` | PDF; `409 reprint`, `cheque_words_overflow`, `cheque_payee_overflow` |
| GET / POST | `/bank/cheque-books` | `{ account_id, first, last, layout? }` | `{ items, presets }` / `201` book, `409 cheque_book_overlap` |
| PUT | `/bank/cheque-books/:id` | `{ layout }` | book; `422 layout.<field>: out_of_range` |
| POST | `/bank/cheque-books/:id/void` | `{ number, reason }` | book |
| GET | `/bank/cheque-books/:id/calibration` | – | PDF |

Sign-off calculates the reconciliation under the company write lock. A new line on or before that date rejects
the whole import or feed batch (`409 reconciliation_locked`). Ask an owner to reopen before retrying. A sign-off
waits for no line: while a line it covers is being matched or undone it answers `409 line_in_progress` (try again),
and an undo that started while a sign-off covering its line was being saved stops with `409 reconciliation_locked`
before it changes any document. A receipt in hand that a line deposited is the one entry that line stands for on its
invoice: another receipt of the same invoice booked to the bank that day stays outstanding until its own line.

## Limits

- Reconciliation statements tie dirham accounts to the ledger; a foreign-currency account has no statement yet (its
  ledger entries are in AED only).
- Cheques: one bank layout preset (measured leaves of each bank would add presets); foreign-currency cheques post at
  the document's rate; refunds by cheque to customers stay payments on the credit note; a bounced cheque's bank charge is
  categorised from its statement line.

- The reconcile panel accepts one suggestion at a time; splitting one transfer over several invoices
  is available through the API and the assistant.
- Set suggestions of recorded payments cover all payments in hand of a deposit's 30 days, or one day of a provider's;
  any other combination is linked through the API.
- Rules match plain text and amounts, not regular expressions; contacts set by a rule are suppliers of purchases.
- Bank feeds (direct connections to UAE banks) are not available; statements are imported as files.
