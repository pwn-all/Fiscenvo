# Bank facilities: loans, letters of credit, guarantees

**Bank → Bank facilities** keeps what a company owes or has promised through its banks: loans with their schedules,
letters of credit for imports, trust receipts that settle them, guarantees issued for the company or received from
suppliers, and the credit lines they draw on. Money a facility moves reaches the books as **bank lines matched to it**
(imported statements, feeds, or entries by hand: [BANK.md](BANK.md#cash-floats-and-entries-by-hand)); what moves no
money is posted by the facility itself. Everything is sealed with the company key; the kind, whether it is open and the
date its reminders read stay in plaintext (`bank_facilities`).

## Kinds

| Kind | What it holds | Posts |
| ---- | ------------- | ----- |
| `line` | A credit line: bank, limit, review date | Nothing. Its loans, credits and guarantees count against the limit (`utilised`, `available`, in AED: a limit in another currency at its `rate`). |
| `loan` | Principal (AED), drawn on (`start`), maturity (`expiry`), interest (`loan.rate`, % a year; `loan.variable` when it floats, e.g. EIBOR-linked), repayment (`loan.method`), `every` months, day count | Interest accrued (below). Drawdown and instalments come from bank lines. |
| `lc` | Letter of credit: amount and currency (`rate` AED per unit), opened, expiry, supplier, purchase order, cash margin % | Nothing itself: margin and charges are bank lines; a trust receipt makes a loan. |
| `guarantee` | `direction` `issued` (for the company: performance, advance payment, tender, retention, financial, customs, labour) or `received` (from a supplier or subcontractor), amount, issued, expiry, claim expiry, beneficiary, margin %, commission % a year every `commission_months` | An invocation's use of the margin. A received guarantee never posts. |

Every facility may name its **bank account** (`account_id`, a dirham account: its lines are suggested there) and its
**credit line** (`line_id`).

## Loans

- **Schedule.** `annuity` (equal instalments calculated by discounting each payment with that period’s day count, with the last instalment taking the rounding), `equal` (equal principal, the last taking the
  rounding), `bullet` (all at maturity: a trust receipt) or `custom` (the bank's schedule typed in: date, principal,
  interest, each from 0 to 100 billion; dated after the start, in order, the principal adding up to the loan; its last
  date is the maturity). Day
  count `30/360` (a twelfth of the yearly rate a month), `act/360` or `act/365`. Example: 120,000 at 6% over 12 months
  repays 10,327.97 a month. For long loans the annuity uses the present value of the payments, so even
  100 annual instalments at 100% fit. Equal principal divides the amount directly by the number of instalments.
  A short final period uses only the time to maturity. For 30/360 a regular scheduled month is 30 days.
  For a stub, month days above 30 count as 30. A loan of 120,000 at 12% with equal principal due on
  1 April and 1 May after a 1 January draw costs 3,600 then 600 in interest. Existing contracts keep the
  schedule used for their postings. New loans and eligible changes to loan terms use the new calculation.
- **Interest accrued** (accrual basis, IAS 23): each instalment's interest over its period by days, a share at each
  month end in it and the rest on its due date (`ledger::spread`): Dr 7150 Interest expense, Cr 2620 Accrued interest
  (`source: "facility"`). Nothing accrues after the loan is repaid in full. Interest accrues from the start date by the
  schedule, whether or not the drawdown is matched yet; a loan whose interest would fall in closed books is refused
  (`409 period_locked`), as is a change of its terms that moves posted interest.
- **Drawdown** (money in, `part: "drawdown"`): Dr bank, Cr 2610 Bank borrowings; never more than the principal
  (`422 links: exceeds_facility`). Cancelled loans reject bank matches (`422 links: closed`), including earlier
  suggestions. A loan can also **pay a bill directly** (event `bill_paid`, e.g. a vehicle loan paid
  to the dealer). Choose the bill before entering the amount in its currency. Send `amount_currency` with
  `bill_paid`. Omitting it confirms AED. A different currency from the locked bill returns
  `422 amount_currency: other_currency`. The amount stays in the bill currency in the event history,
  and the bill's rate determines the AED draw. The bill records a payment by `loan` (Dr 2000, Cr 2610). Bank draws and direct payments
  share the same cumulative AED limit. Drawing AED 8,000 of AED 10,000 leaves AED 2,000 for bills.
  Exceeding that limit returns `422 amount: exceeds_facility`. The bill must be posted, payable and free of
  pending payment batches (`409 not_posted`, `not_a_bill`, `in_payment_batch`). Pay imported bills after
  the cutover day (`422 date: before_cutover`), since the opening journal holds the balance at cutover.
- **Instalment** (money out, `part: "instalment"`). Match repayments in date order. Undo a later repayment
  before inserting an earlier one (`422 links: repayment_order`). Principal and interest follow the bank:
  - A line that is exactly the instalment the schedule asks next (its principal and interest still due) is split as
    the schedule says: the principal to 2610, the interest out of what accrued (Dr 2620).
    Principal repaid, and on a fixed rate interest paid, that differs from the schedule's by up to AED 1.00 in all is the
    bank's rounding: the next instalment stays as scheduled in the list, the suggestions and the forecast. The last
    instalment asks the principal really outstanding, and the interest difference stays in 2620 until the last
    repayment clears it. A larger shortfall is still due, and more principal repaid ahead comes off the next instalment.
  - Any other repayment needs **the bank's split** (`interest` on the match, from the statement): a prepayment, a
    partial prepayment, an early payoff, a payment short of the instalment, and every repayment of a variable-rate loan,
    even one of exactly the scheduled instalment (its schedule only estimates the interest, and a bank that keeps the
    instalment while the rate moves splits it otherwise). Without it the match is refused (`422 links: interest_required`). The app never guesses: a
    guess would expense principal or capitalise interest, and principal repaid is not interest expenditure
    (IFRS 9 3.3.1; Decree-Law 47/2022 Art. 30). The rest of the line is principal, at most what is outstanding
    on the line's day, money drawn later not counted
    (`exceeds_balance`; `not_drawn` before the first drawdown; `out_of_range` for an interest below 0 or above the line, `facility_part` on anything but an
    instalment). The interest pays what accrued and is unpaid by the repayment's date, or by the due date of the
    instalment it pays (Dr 2620); what the bank charged beyond that is the period's interest expense (Dr 7150). On a
    **variable rate** the bank's interest settles all that accrued by that day, or by a due date up to 7 days later: when
    the rate fell, what the schedule accrued beyond the bank's interest comes off interest expense (Cr 7150), so 2620 is
    zero after it (test `a_variable_rate_that_fell_leaves_no_interest_accrued`). A repayment of principal alone
    (interest 0) settles no interest.
  - A repayment **repays the loan** only when the principal it leaves is AED 0.01 or less, or when it is marked as the
    bank's **final settlement** (`payoff: true`, with its `interest`; `interest_required` without it). 2610 and 2620
    then clear, and what the line leaves beyond them goes to 7150: what the bank charged beyond or short of what
    accrued and, on a final settlement, the principal the app still showed beyond the bank's (IFRS 9 3.3.3). That gap
    comes from instalments matched at the schedule's split when the bank split them otherwise (a variable rate that
    fell: more principal, less interest), so it trues up the interest those instalments overstated; beyond AED 1.00
    the 7150 line says so in its note. Nothing accrues after it. An explicit final settlement also ends a partly drawn loan, cancels the undrawn balance and stops future instalments. Undo restores the schedule.
  - While an instalment is due more than **7 days** after the line (`PAYOFF_DAYS`: a bank may debit the last one early,
    over a weekend or a holiday), a final settlement whose own split (the line less its interest) leaves more than AED
    1.00 of the principal is refused (`422 links: principal_left`). This covers a bullet loan's single repayment and an
    amortising loan's last period. It is more likely a prepayment or an ordinary instalment marked by mistake, whose
    principal the bank still holds, and closing the loan would book that as negative interest, understating the
    interest expenditure Corporate Tax reads (Decree-Law 47/2022 Art. 30). An early payoff whose gap is the bank's own
    figure is sent again with that gap, `book_gap: "<amount>"`, which the user confirms on the bank screen: it shows the
    gap from the candidate's `outstanding` (the loan's principal as the app shows it) less the line's principal. The
    gap is booked only while it is the gap to the fils; a loan matched or undone meanwhile, or another figure, is refused
    again (`principal_left`), and the screen asks again with the new gap. `book_gap` is a critical action: the in-app
    assistant shows a confirmation card naming the loan and the amount, and an API token needs the `full` scope, over
    REST and MCP alike (`403 insufficient_scope`). From 7 days before the last instalment on, the gap is booked without
    asking (tests `a_final_settlement_leaving_principal_is_refused`,
    `a_final_settlement_before_the_last_instalment_is_due_is_refused`,
    `a_final_settlement_trues_up_interest_the_schedule_split_differently`).
  - A gap comes from instalments matched at the schedule's split, without the bank's interest (a fixed rate whose bank
    splits otherwise, or a variable-rate loan's instalments matched before every repayment needed its interest). The
    true-up corrects their interest in the settlement's own Tax Period, while their periods' returns deducted it: they
    overstated interest expenditure (Decree-Law 47/2022 Art. 30) and so understated taxable income. The line keeps the
    gap (`facility.trued_up`; a line matched before it did is read from the note on its 7150 split), so the true-up is
    known even when the 7150 line nets to nothing (interest charged beyond what accrued equal to the gap).
    - **Shares.** Each earlier Tax Period with a Corporate Tax return (from 1 June 2023 and the company's first Tax
      Period) gets a share of the gap in proportion to the interest its instalments of the loan booked (Dr 2620 and
      7150), of all the loan's instalments before the settlement. The share of the settlement's own period, and of
      any period before Corporate Tax, stays where it was booked.
    - **Where it is shown.** The match answers `warnings: [{ code: "interest_trued_up", amount, status, group?, periods:
      [{ start, amount, status, group? }] }]`, from the statement, a hand-made entry (`POST /bank/accounts/:id/entries`),
      the assistant (its card says it, as that is what a confirmed action keeps) and MCP alike. Each `status` is that of
      the Corporate Tax return covering the period (`open` while there is none, `in_review`, `approved`, `submitted`,
      `filed`): beside `amount` the settlement period's, in a share its period's. A period in one of the company's stays
      in a Tax Group is covered by the group's return (`group: true`, beside `amount` for the settlement period): `filed`
      once it is marked filed with the company in it, else `open`, whatever the company's own return of that period says
      (one approved before the group was recorded included). Which return covers a period follows the one rule of
      [CORPORATE-TAX.md](CORPORATE-TAX.md#tax-groups) (`tax_group::covering`): its stays are the group returns marked
      filed with it and its stay now (once it is out, its last one); any other period, the years between two stays
      included, is covered by its own return (tests `a_true_up_names_the_return_that_covered_each_period`,
      `each_membership_pattern_names_its_return`). The Corporate Tax return of the settlement's period
      shows the warning `ct_loan_interest_trued_up` with a link to each earlier period; the check's `detail` lists each
      loan's true-up in the same shape. It is read live on every return, approved and filed ones included, and is not
      part of the figures an approval keeps, so a status changing later is no change to them. A Tax Group's return
      names a member's true-ups (`interest_trued_up` in `GET /api/groups/:id/corporate-tax`).
    - **What to do.** The app changes no tax figure for a true-up: it stays in the period the settlement booked it in.
      Beside each share the warning says whether its return (for a Tax Group period, the group's) is marked filed here.
      That is information only: a return may have been submitted to the FTA outside the app, so the warning states the
      rule of Art. 10(1) of the Executive Regulation of the Tax Procedures Law (Cabinet Decision 74/2023 as amended by
      17/2026) for both cases:
      - Submitted to the FTA: where correcting it raises its Payable Tax by "more than (10,000) ten thousand
        Dirhams", a voluntary disclosure is due "within (20) twenty Business Days from the date when the Taxable Person
        became aware of the error" (Art. 10(1)(a)). Where the amount is "equal to (10,000) ten thousand Dirhams or
        less": "If the Taxable Person is obligated to submit a Tax Return to the Authority, correct the error in the Tax
        Return that has not become due for submission for a previous Tax Period or in the Tax Return for the Tax Period
        in which the error has been discovered, whichever is earlier" (Art. 10(1)(b)(1)), or by a voluntary disclosure
        "in the event that there is no Tax Return through which the error can be corrected according to subparagraph
        1" (Art. 10(1)(b)(2)). The AED 10,000 threshold applies to the combined Payable Tax impact of all errors
        affecting the same prior Tax Period (FTA Corporate Tax Returns Guide §9.5.1). A voluntary disclosure is
        prepared in the app on a return marked filed here, so the warning says to mark it filed first.
      - Not submitted yet: it is corrected before it is submitted.

      The user takes a share out of the settlement period's taxable income with the manual adjustment `other_deductions`
      (**Less: other deductions**) only where it is added back, so it is not taxed twice; a share added back nowhere
      stays taxed in the settlement period. Where it is added back depends on which return covers each period:
      - A share of the company's own earlier Tax Period, settled in a period of its own: on the earlier return, by a
        voluntary disclosure, or under **Errors of earlier Tax Periods** on the settlement period's return or a later
        one.
      - A share of the company's own earlier Tax Period, settled in a Tax Group period (`group: true` beside
        `amount`): the company files no return of its own for that period (Decree-Law 47/2022 Art. 40(5)), so neither
        its own return of it nor the group's takes the error
        ([CORPORATE-TAX.md](CORPORATE-TAX.md#errors-of-earlier-periods)). Unless a return of its own for an earlier Tax
        Period that is not due yet can take it (Art. 10(1)(b)(1)), there is no return through which the error can be
        corrected, and a voluntary disclosure of the return of the share's period is due within 20 Business Days (Art.
        10(1)(b)(2)); the warning says so, and that the app prepares it once that return is marked filed here.
      - A share of a Tax Group period: the Parent corrects the group's returns as the rules above require, as members do
        not file returns of their own (Decree-Law 47/2022 Art. 40(4)-(5)), and no return of the company's own takes it. The group's page has no
        field for errors of earlier Tax Periods, so the app records the correction as a voluntary disclosure of the
        group's return, prepared on the group's page (`POST /api/groups/:id/corporate-tax/disclosures`) once that return
        is marked filed here, with the share taken out of the settlement period by **Less: other deductions** on the
        company's own return of it (in a Tax Group period the member's own return, which the group's return reads
        until it is marked filed). When the settlement period is one of the same group's, correcting the group's return
        of the share's period raises its Payable Tax by an amount "equal to (10,000) ten thousand Dirhams or less" across
        all errors affecting that prior Tax Period (FTA Corporate Tax Returns Guide §9.5.1), and
        the group's return of the settlement period is the one Art. 10(1)(b)(1) names ("correct the error in the Tax
        Return that has not become due for submission for a previous Tax Period or in the Tax Return for the Tax Period
        in which the error has been discovered, whichever is earlier"), the Parent enters the share under **Errors of
        earlier Tax Periods** in that return in EmaraTax instead and takes it out there as a deduction too: the two
        cancel out, so neither is entered in the app and the group's figures in the app stay equal to the return filed.
        By "more than (10,000) ten thousand Dirhams" it is the voluntary disclosure, "within (20) twenty Business Days
        from the date when the Taxable Person became aware of the error" (Art. 10(1)(a)).

      When the settlement period's return is approved or submitted here, the warning says to reopen it for the
      adjustment if it has not been submitted to the FTA, and otherwise to mark it filed here and correct it by a
      voluntary disclosure (the app discloses a return marked filed). When it is marked filed, or the group's return is, the adjustment no
      longer reaches it, and the warning says to take the shares out by a voluntary disclosure of that return instead.
    - **Interest limitation.** `other_deductions` and an add-back of income leave net interest expenditure as booked.
      That is lower than the interest incurred by the share in the settlement period, and higher in the earlier one.
      Where net interest expenditure exceeds AED 12 million and the general interest limitation applies (Decree-Law
      47/2022 Art. 30), the share is deducted outside the limitation in the settlement period, so the limitation
      disallows less than it should there, and more than it should in the earlier period. The warning says so and
      asks the user's tax adviser to adjust net interest expenditure instead; the app has no adjustment for it.
    - Tests `a_true_up_of_earlier_tax_periods_interest_is_flagged`, `a_true_up_names_the_status_of_each_return`,
      `a_true_up_warning_leaves_the_ct_computation_alone`, `the_assistant_says_what_a_confirmed_settlement_trued_up`,
      `a_members_loan_true_up_is_named_on_the_group_return`, `a_true_up_names_the_return_that_covered_each_period`,
      `a_settlement_matched_before_lines_kept_the_gap_reads_it_from_the_note`.
  - **Variable rate** (`loan.variable`, e.g. EIBOR-linked) marks a loan whose schedule's interest is only an estimate:
    each of its repayments is matched with the interest the bank charged, so its principal never drifts from the
    bank's. Its next instalment is still suggested for a line of the schedule's amount, at most at medium confidence
    and with `interest_required: true`: the bank screen asks for the statement's interest beside **Accept**, "accept
    clear matches" and the rules never match it by itself, and it does not keep another clear match from being
    accepted. The assistant's `suggest_bank_matches` marks the loan `variable` (tests
    `a_variable_rate_instalment_waits_for_the_banks_interest`, `a_variable_rate_early_payoff_takes_the_banks_interest`).
  The schedule, bank suggestions and cash-flow forecast track unpaid
  principal and interest separately. Fixed interest is applied by amount, earliest first. For variable rates each
  payment carrying interest covers one estimated interest row, so an interest-only row stays due until it is paid and its repayment repays no
  principal. On the **cash basis** nothing accrues: interest is a cost when paid (the 2620 debit becomes
  7150, as gratuity and pensions are booked when paid, `ledger::derive`). A repayment that settles more than the bank
  charged costs what the bank charged, and leaves nothing on 2620 (test
  `an_interest_only_instalment_costs_what_the_bank_charged_on_both_bases`; from `ledger_rules2_from` on).
- Undo loan repayments in reverse order, including those matched on the same day. Undo them all before removing
  a bank drawdown or a bill payment financed by the loan (`409 facility_used`). Reset a facility line before
  categorising it by hand. Undoing a trust receipt removes the bill payment and loan in the same transaction,
  after checking the loan's own events, bank lines and closed interest periods.
- **Current and non-current** (IAS 1.69): `current` is the principal the schedule repays within 12 months, after what
  was repaid ahead; `non_current` the rest. The commitments report shows both, and the balance sheet splits 2610 by them at
  each of its dates ([LEDGER.md](LEDGER.md#financial-statements)).
- **Corporate Tax**: interest on 7150 (the company's code of the role) is the interest expenditure Corporate Tax reads
  for net interest (Decree-Law 47/2022 Art. 30, [CORPORATE-TAX.md](CORPORATE-TAX.md#interest)).

Example (tests `loans_accrue_interest_and_split_instalments`): drawn 1 January, instalments of 10,327.97 on 1 February
and 1 March: 2610 holds 100,495.42 at 31 March; 7150 holds 1,637.63 (January 580.65 and 1 February 19.35, February
531.67 and 1 March 19.69, March 486.27 of April's instalment); 2620 holds the 486.27 not paid yet.

Variable rate (test `a_variable_rate_repayment_books_the_banks_interest`): 30,000 in three instalments of 10,000 with
150, 100 and 50 of scheduled interest; the bank debits 10,180, 10,120 and 10,060, each matched with the interest its
statement shows. Each repays 10,000 (2610 holds 20,000 and then 10,000, as the bank says), 2620 pays what accrued and
7150 takes the 30, 20 and 10 beyond it: 360 in all.

Early payoff (test `a_variable_rate_early_payoff_takes_the_banks_interest`): the same loan schedule, its first
instalment paid, settled on 1 March with 20,090, 90 of it interest as EIBOR fell. With the 90 typed, 20,000 clears 2610,
the 100 accrued for February clears 2620 and 10 comes off 7150: the year's interest, also in the Corporate Tax
return, is the 240 the bank charged.

Prepayment (test `loans_prepayment_reduces_principal`): the same loan, 60,000 paid on 1 February with 600 of interest
on the statement (what accrued) is 59,400 of principal, so 2610 holds 60,600. The bank's settlement of 60,903 on 1 March
(60,600 and 303 of interest on the lower balance) repays the loan; the 248.36 accrued on the original schedule and not
charged comes off 7150, so the year's interest is 903 on both bases.

A small last instalment (test `a_loan_is_repaid_only_by_its_last_principal_or_the_banks_settlement`): 10,100 repaid by
10,000 + 200 and then 100 + 1. EIBOR rose and the bank debits 10,350, 350 of it interest: 10,000 is repaid and the
loan stays open for its last 100. A settlement of 100.50 with 0.60 of interest leaves 0.10 unless it is marked as the
bank's final settlement.

## Letters of credit and trust receipts

1. **Opened**: the credit's amount counts against its credit line. The **margin** the bank blocks is a bank line matched
   as `margin`: Dr 1190 Margin deposits (restricted cash, no creditor). A USD 100,000 credit at 3.6725 with a 10% margin
   blocks AED 36,725. The bank's **charges** (`charge`) become purchases of bank charges from the bank with 5% VAT,
   with zero input recovery until evidence is recorded. Enter the tax invoice receipt date and recoverable
   percentage on the purchase (VAT Decree-Law Art. 55). This applies to guarantee commissions too.
   When the invoice arrives after the return of the debit's period was filed, the purchase stays as filed
   (`409 late_tax_invoice`): enter its VAT in box 9's adjustment column of the return for the day it was received
   ([TAX-FILING.md](TAX-FILING.md#when-input-tax-is-recovered)). The books keep the full amount as a bank charge, and
   the return's VAT accounts list the VAT under *Entered*.
   Resetting a charge keeps the purchase and its VAT treatment. Matching the charge again reuses that purchase.
2. **Amended** (`amended`): a new amount or expiry.
3. **Documents presented** (`documents`): the supplier's bill, entered as a bill (from the purchase order), is drawn on
   the credit: 40,000 of 100,000 leaves 60,000 undrawn (`open_amount`).
4. **Settled by payment** (`settled`): the bank paid the supplier from the account; match that bank line to the bill.
   When the bank keeps the margin towards the payment, the line is less than the bill: write the difference off to 1190
   ([BANK.md](BANK.md#find-and-match)). Undo dependent settlements and releases before resetting the deposit. Margin must remain nonnegative on every movement date.
5. **Settled by a trust receipt** (`trust_receipt`, with its maturity and `loan: { rate, day_count }`): the bank paid
   the bill with a loan. Present that bill under the credit by the financing date. Its currency must match the
   credit and its open balance must fit the amount presented for it. The total presented must still fit the face
   value. A `loan` (bullet, the bill's open amount at the credit's rate) is made and pays the bill from
   2610: a 90-day trust receipt of USD 100,000 at 3.6725 and 8% act/360 puts 367,250 in 2610; 30 days of September
   accrue 2,448.33 (Dr 7150, Cr 2620); repaid at maturity with 7,345.00 of interest, 2610 and 2620 clear.
6. **Expired** or **cancelled**: closed; nothing more is drawn and the line is free again. The margin coming back is a
   bank line matched as `release` (Dr bank, Cr 1190).

The last event can be taken back (`DELETE …/events/last`) with the bill payment and the trust receipt's loan it made,
while no bank line is matched to that loan and neither closed books nor input tax of a filed VAT return would change. The
documents of a bill the credit's margin
paid stay until that bank line is undone (`409 facility_used`).

## Guarantees

- **Issued**: issuing posts nothing; an open issued guarantee is a **contingent liability** in the report (IAS 37.86).
  Its margin is a bank line (`margin`, Dr 1190); its **commission**, a percentage a year charged every
  `commission_months`, is suggested each period at that amount with 5% VAT and booked as a bank-charge purchase
  (`charge`): 50,000 at 1.5% a quarter is 187.50 plus 9.38 VAT. **Extended** (`extended`): its reminders move to the new
  date. **Released** (`released`, all or part): it secures less (a partial release lowers the line's use); the margin
  coming back is a bank line (`release`). **Invoked** (`invoked`): the margin held that day is used first (Dr 7900
  Other expenses, Cr 1190, on the invocation's date); what the bank pays beyond it is a bank line matched as
  `invocation` (Dr 7900). A margin used so is not held any more (`margin_held`): a release of it is refused
  (`422 links: exceeds_margin`). Each invocation funds only the balance after margin and previous debits,
  in AED at the guarantee rate. A debit beyond the unpaid claims on its date returns
  `422 links: exceeds_invocation`. Only an issued guarantee is invoked: a letter of credit or a guarantee received answers
  `422 links: facility_part`. Undo dependent bank lines before removing a claim (`409 facility_used`).
- **Received** from a supplier or subcontractor: a memo with its claim expiry (a contingent asset in the report, IAS
  37.89); **claimed** when called; it never posts (the money received is booked from its bank line).

## Reminders and the report

- **Reminders**: a facility expiring or maturing within 30 days (its claim expiry when later) is a notice in the bell
  (`facility_expiry`, red within 7 days) for members who reach the bank, and a weekly email to owners and admins
  (counts only). A new date reminds again.
- **Commitments report** (`GET /bank/facilities/report?date=&format=xlsx|pdf|csv`): guarantees issued and still open,
  letters of credit not drawn, guarantees received, loans with their current and non-current principal, and what each
  credit line leaves available. A past `date` reads the facilities as they stood that day: the bank lines matched, the
  bills a loan paid and the events up to it (a loan repaid in February owes all of it on 31 January; a guarantee
  released in February was open then); facilities started later are left out.

## API

All under `/api/companies/:cid/bank/facilities` (bank area; viewers read, accountants write; API tokens need the
`full` scope for `DELETE`).

| Method | Path | Body | Result |
| ------ | ---- | ---- | ------ |
| GET | `` | – | `Facility[]` with figures: loans `schedule` (`paid`), `drawn`, `repaid`, `outstanding`, `current`, `non_current`, `accrued_interest`; lines `utilised`, `available` (AED); credits and guarantees `open_amount`, `drawn`; all `margin_held`, `lines`, `status` |
| POST / PUT | `[/:id]` | `{ kind, name, bank, reference?, account_id?, line_id?, currency?, rate?, amount, start, expiry?, notes?, loan?: { rate, method, every, day_count, variable?, schedule? }, supplier?, purchase_order_id?, direction?, guarantee_kind?, counterparty?, claim_expiry?, link?: { kind, id }, margin_percent?, commission_percent?, commission_months? }` (`kind` fixed once made) | `Facility`; `422` field errors (loans in AED: `currency: invalid`; `loan.schedule: invalid`, `loan.schedule.N.principal` or `.interest: out_of_range`; `amount: terms_locked` once lines are matched); `409 period_locked`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| DELETE | `/:id` | – | `204`; `409 facility_used` while lines, events or other facilities refer to it |
| POST | `/:id/events` | `{ kind, date, amount?, amount_currency?, expiry?, expense_id?, note?, loan? }` | `Facility`; `422 kind: invalid \| closed`, `amount: required \| exceeds_open \| exceeds_facility`, `expense_id: required \| invalid \| not_presented \| other_currency`, `date: before_cutover`; a loan is `cancelled` only while nothing is drawn (`409 facility_used`) and none of its interest is in closed books (`409 period_locked`) |
| DELETE | `/:id/events/last` | – | `Facility` |
| GET | `/report?date&format` | – | `{ date, header, rows }`, or the file |

A bank line is matched to a facility with `POST /bank/transactions/:id/match { links: [{ kind: "facility", id, part,
interest?, payoff?, book_gap? }] }` (`part`: `drawdown`, `instalment`, `margin`, `release`, `charge`, `invocation`;
alone; dirham accounts; `interest`: an instalment's interest from the bank's statement, required unless the line is
exactly the next scheduled instalment of a fixed-rate loan; `payoff`: the bank's final settlement of the loan;
`book_gap`: the gap of an early one the user confirmed, a decimal string equal to the gap to the fils, which needs the
`full` scope on an API token): `422 links: facility_part \| exceeds_facility \| exceeds_margin \| exceeds_invocation
\| loan_repaid \| not_invoked \| closed \| repayment_order \| exceeds_balance \| out_of_range \| interest_required \|
principal_left`. The line is then categorised to the accounts above (`splits`) with `facility: { id, part }`, or (a
charge) matched to the purchase made from it; the answer is the line, with `warnings` when a final settlement trued up
interest of earlier Tax Periods (above). Undoing the line takes it back. The assistant's `suggest_bank_matches` lists,
for money out, each open loan's next instalment and `outstanding` principal (`loans`), so it can name the gap before it
asks.

## Limits

- Loans are in dirhams; a margin or charge moves through a dirham account (a foreign-currency loan would need 2610
  revalued).
- Charges are not capitalised into landed costs; a credit's charges stay bank charges.
- A credit's documents name a bill entered by hand (from the purchase order); the drawing does not create it.
- To spend an LC margin, match a smaller AED bank debit to one bill for the full amount and credit the
  difference to Margin deposits (normally 1190). The bill must identify one LC through its documents by that
  date. The settlement reduces `margin_held` and cannot exceed it. Undo restores the margin. Review older
  matches manually as the app does not infer a facility retrospectively.
