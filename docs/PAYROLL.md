# Payroll and WPS

Payroll covers employees, monthly pay runs, the WPS salary information file (SIF), end-of-service
gratuity, pension contributions of UAE and GCC nationals, loans and salary advances, final settlements with
the experience certificate, the WPS payday calendar, salary slips and salary certificates, the leave salary and air
ticket provisions, part-time work and the savings schemes that replace gratuity. Salaries are sensitive: every page, API route and
assistant tool requires the **Owner** or
**Admin** role. Accountants and viewers cannot see employees or pay. An owner or admin can give an
accountant or a viewer the payroll totals in their books (Team → Access, payroll **Totals only**; see
[SECURITY-MODEL.md → Access per area](SECURITY-MODEL.md#access-per-area)); the pages below stay closed to them.

Employees, pay runs and the employer WPS settings are encrypted with the company key, like all other
business records, and re-encrypted on key rotation.

The same employee record carries the HR profile kept in **People** ([PEOPLE.md](PEOPLE.md)): manager,
contract, documents (the department is a person field both edit). People never shows the pay and Payroll
never shows the HR profile. People's offboarding links to the [final settlement](#final-settlement) for the last
working day (`?tab=runs&settle=<employee>&last_day=`).

## Pay terms

An employee's pay is monthly, in AED: the basic salary, the housing, transport and other allowances (each at most AED
10 million with two decimals, the basic above zero), the bank routing code and the IBAN or salary card, and the
labour card (MOHRE person) number for the WPS file. It applies from the joining date, a [change](#a-change-of-pay) from its
first day, and each change is kept in the
record's amendment history (who, when, before and after); a run keeps the pay it was made with.

- **Payroll → Employees → New employee** asks for all of it. HR details (manager, contract, documents) are kept in
  People.
- **People → New employee** and **Recruitment → Hire** ask for the pay in a second step, for members with full
  Payroll access: set now, later, or not on payroll ([PEOPLE.md](PEOPLE.md#adding-an-employee)).
- **One person, one employee.** A labour card number (leading zeros aside) or Emirates ID that another employee has while
  both are employed is refused, in Payroll, People and Recruitment (`422 person_id: taken`, `emirates_id: taken`): the
  person would be paid twice. Someone hired again after leaving is a new employee under the same number. A final settlement
  ends the service it paid out: once it is approved, a joining day or last working day that puts service after it is refused in
  Payroll and People (`409 employee_settled`), also when a resignation is withdrawn. Keep the dates and add the person as a
  new employee from their first day after it. A run names in `left_out` whoever has such dates all the same (a restored
  record, say) and pays them nothing after the day settled. A run with two lines
  for one person and the same days is not approved (`409 same_person`): end or delete the extra record and create the run
  again.
- **Pay details missing.** Someone added without pay, or whose bank details or labour card number are still missing,
  shows **Pay details missing** (`payroll_ready: false`) in both lists, in a bell notice to owners and admins who reach
  Payroll (`pay_missing`, a count), and in Pay runs as the people a run for the chosen month would leave out. A run for
  a month they are employed in is refused (`409 payroll_details_missing`, naming each of them) until their pay is set
  here, and a register import refuses their row (`employee: payroll_details_missing`). Nobody is skipped silently or
  paid zero.
- **Not on payroll** (`off_payroll`): a partner, a contractor or anyone paid outside payroll, marked so on purpose.
  They are never in a pay run, never counted for the WPS calendar or for
  [Emiratisation](PEOPLE.md#emiratisation) and need no pay; amounts given are still checked.
  A register row for them is refused (`employee: not_on_payroll`), and so are a final settlement and a salary
  certificate (`off_payroll: not_on_payroll`, `409 payroll_details_missing`). Unticking it asks for the full pay.

### A change of pay

A new basic salary or allowance in Payroll → Employees has a first day (`pay_from`, **This pay applies from**). The form
offers the first of the month being prepared, the month after the last approved run that paid the employee (before any, the
joining day); saved without a day, the pay counts from there.

- **A run uses the pay of its days.** A month before the change is paid on the pay before it, whenever its run is made. A
  month the change falls in is paid by the days of each pay, as a joiner's month is: 10,000 raised to 16,000 from 16
  December is 10,000 × 15 / 31 + 16,000 × 16 / 31 = 13,096.77 (tests `a_change_of_pay_counts_from_its_first_day`,
  `a_month_is_paid_by_the_days_of_each_pay`).
- **Everything that depends on the month's pay counts on that average**: unpaid days (five of them leave 13,096.77 × 26 / 31 =
  10,984.39), overtime and half-pay days of timesheets, the limits on deductions, pension and savings-scheme contributions,
  the minimum wage for UAE nationals, the fixed and variable pay of the WPS file, the salary slip. The run's line shows the
  pays (`lines[].pay_parts`).
- **What is owed at the month end counts on the last day's pay**: the gratuity and leave provisions, encashed leave, and in a
  final settlement gratuity, leave and notice, on the pay in force on the last working day. The settlement's salary days are
  each paid at their own pay.
- **A change still to come** is shown in the employees list and the form, in People as its day only, to who reaches Payroll
  (`pay_changes_on`), and in the assistant's list; until its day, certificates and the ministry's comparison use the pay of
  today. The same pay saved with another day moves the change. The pay before it, saved from the same day, withdraws it.
  Another pay from a later day follows it; from an earlier day it replaces it.
- **Approved runs keep their pay.** A change from a day in a month already approved pays nothing back: add the difference as
  variable pay, or [take the run back](#taking-a-run-back). A draft keeps the pay it was made with until it is
  [made again](#a-draft-made-again).
- The pays before the present one stay on the employee (`pay_before`), taken from the version each change replaced. Who made
  the change and when is in the amendment history.

## Pay runs

1. **Create** a run for a salary month. It includes everyone on payroll employed in that month (joining date
   on or before the month end, no end date or an end date on or after the month start), and is refused while one of
   them has no pay details ([Pay terms](#pay-terms)).
2. **Edit the draft**: variable pay (overtime, bonus, commission), [typed deductions](#deductions) and
   unpaid leave days per employee. The month's [pension contributions](#pensions) and the [loan
   instalments](#loans-and-advances) due are on the lines already.
   - Fixed pay (basic plus fixed allowances) is paid pro rata to the calendar days of the month for
     joiners, leavers and unpaid leave: `fixed × (days employed − unpaid leave days) / days in month`.
   - Net pay is `fixed paid + variable − deductions` (the employee's pension share included) and cannot be
     negative. While a draft is edited the page shows the figures the server works out for the edits (`PUT` with
     `preview: true`, which saves nothing), so the pension share, the limits on deductions and the unpaid days agree
     with what saving gives.
3. **Approve**: the run is locked and booked in the ledger. The WPS file can now be created. Approval checks
   the deductions against the Labour Law's limits, the loan instalments against their loans and the
   [minimum wage for UAE nationals](#minimum-wage-for-uae-nationals); it warns about workers the
   [WPS 85% rule](#wps-payday-and-the-85-rule) may count as unpaid.
   **Bank details corrected after approval.** A run approved with a wrong IBAN, routing code or labour card number takes the
   employees' details of today with **Use the new details** (`POST …/runs/:id/bank-details`), while nothing of it is paid
   (`409 not_approved`) or with the bank (`409 details_with_bank`; after the bank refused its file it can). Pay, entries and the
   approval stay. The next WPS file, or the next file to the bank, has the new details; the one downloaded before stays in the
   archive beside it. If you gave it to the bank, make sure first that it is not paid. Audited as
   `payroll.bank_details_renewed` with the employees' ids; the run's history keeps both versions. An API token needs the `full`
   scope.
4. **Mark as paid** with the payment date, or match the WPS transfer on the bank statement to the run
   ([BANK.md](BANK.md#payroll-runs-and-returned-salaries)).

Only draft runs can be edited or deleted; of an approved one only the bank details can be renewed, unless its approval is
[taken back](#taking-a-run-back). A deletion names the version the person saw (`DELETE …/runs/:id?updated_at=`): a draft someone
changed since is not deleted (`409 run_changed`). Employees with any run, loan, advance, attendance or leave
record cannot be deleted. Set their last working day instead.

**Attendance.** A draft run lists what each employee's approved attendance timesheets suggest: overtime
pay (variable pay), unpaid leave and absence (unpaid leave days, in the WPS file) and half-pay sick days
(deductions). A timesheet of an earlier month counts at that month's pay ([ATTENDANCE.md](ATTENDANCE.md#payroll)). An
admin adds them per employee with **Add to the run**; nothing is added silently, applying
again never counts twice, and **Take out** reverses them. Rules and legal sources:
[ATTENDANCE.md → Payroll](ATTENDANCE.md#payroll). A run changed by someone else since it was opened (edited, approved, paid or
replaced by an import) is not saved, approved or deleted: `409 run_changed`, reload it.

**An unpaid day is taken off once**, whichever run is approved first. A timesheet added to a later run gives back only the days
the month's approved run did not leave unpaid. The other way round, when an approved later run took unpaid days of the month
back, days typed on the month's draft are refused (`422 lines.N.leave_days: taken_by_later_run`): set them to 0, and enter a
day the timesheet does not have as an absence deduction. September's one day on 9,000, taken back by October: 9,000 + 8,700
(test `an_absence_is_taken_off_once_whichever_run_is_approved_first`).

**Timesheets are paid at the figures reviewed.** When an earlier month's run is approved at another pay after its
timesheet was added to a draft, or the overtime rates change, the draft's figures are out of date: its `attendance` marks
the line (`changed`), `problems` names it (`lines.N.attendance: attendance_changed`), and approval is refused
(`409 attendance_changed`) until **Update** takes the new figures. December's five unpaid days, added to January at
January's 12,000 (1,935.48), are 1,612.90 once December is approved at 10,000.

**Closed periods.** Approval books salaries, employer costs and the gratuity provision at the month end,
and the payment on its date. A run for a month that ends in closed books (on or before the date the books are closed
up to, [LEDGER.md → Closing the books](LEDGER.md#closing-the-books)) cannot be created, imported or approved, and a
run cannot be marked paid on a date there (`409 period_locked`). A filed VAT return holds no salaries and stops neither.

### A draft made again

A draft is made from the staff of the day. Approval compares it with who is employed in the month now and with their pension
and savings scheme, and refuses it with the names when they differ (`409 draft_outdated`): someone who joined since, a last
working day set or moved, an insurance or a scheme registered or changed. Otherwise the WPS file would leave out a worker and
the books a contribution. The draft shows them before (`outdated`), and **Make the draft again** (`POST …/runs/:id/redraft`)
makes its lines from the staff, pay, insurance and loans of now. What was typed for those who stay is kept: variable pay,
unpaid days, deductions, encashed leave, tickets; their timesheets are added again at the
new pay, and the claims of those who stay are still paid with it. A new pay alone is shown and does not stop the approval.
The wage of an earlier month added to the draft ([wages no run pays](#wps-payday-and-the-85-rule)) stays while it is owed as it
was: paid since, or another amount, it is named (`arrears`), stops the approval and leaves the draft made again.
Loan instalments are those of now: a loan recorded since is added, a corrected instalment replaces the old one. One changed
by hand or taken out to skip the month stays so until it is put back, however often the draft is made again and also when
another draft had the rest of the loan meanwhile (the line keeps in `offered` what was due when it was made and what was
taken out). Where a draft does not take what is due, it says so with the amount, also after it was made again, and can still
be approved: `loan` (an instalment due that is not on the line) and `loan_amount` (there with another amount). The
assistant's summary of the run and its confirmation of an approval name the same differences. Tests
`a_draft_made_again_takes_the_loans_of_now`, `an_instalment_taken_off_stays_off`, `the_card_names_what_is_not_as_on_the_run`.
Unpaid and half-pay days a settlement had left to the run go with that settlement: taken back, they are on their timesheet
again, and the run is refused until its draft is made again (test `unpaid_days_of_a_settlement_taken_back_count_once`).
An imported register pays whom the other system paid and is not compared (test
`a_draft_the_staff_outgrew_is_not_approved`).

### Taking a run back

An approved pay run or final settlement that turns out wrong is taken back with **Take back the approval**
(`POST …/runs/:id/reopen` with a `reason`; owners and admins, API tokens with the `full` scope). It is a draft again and has
done nothing: its entries, provisions and provisions taken over, loan instalments, encashed leave and pension shares carried
leave the books and balances, its timesheets and claims can be taken out or changed, and a claim paid by its own transfer
meanwhile is no longer the run's. A settlement also gives back the last working day it set; one entered before it stays. Then
correct what was wrong, [make the draft again](#a-draft-made-again) (a settlement: delete it and create it again) and approve.
The books, provisions, slips, loans, claims and time are then those of a run that was right at once (tests
`an_approval_taken_back_leaves_what_the_right_one_would_have`,
`a_settlement_taken_back_leaves_what_the_right_one_would_have`).

- **A change of pay** saved while the run was approved counts from the month after it: set its first day to the run's month, or
  save the change after taking the run back.
- **What stands in the way** has its own answer, each `409`: the run is marked as paid (`run_paid`) or a bank line is matched to
  it (`paid_by_bank`: undo the match there); the bank has, or may have, its file (`run_with_bank`; after a rejection it can go);
  a run or settlement approved later counts on it (`later_run` names it, and the run's `later_run`): it pays one of the same
  people, or the same month of their other record when they were hired again in it (the records owe one pension contribution),
  left out the leaver the settlement paid off, or shared out provisions brought in, so approvals are taken back in the
  reverse order; the month is in closed books (`period_locked`); an approved or filed Corporate Tax
  return counted it (`ct_return_approved`); the leaver was hired again as a new employee (`hired_again`).
- **A WPS file that was downloaded** may be paid by the bank: the request needs `confirm: true`, the word that the bank did not
  get it (`409 file_downloaded` before). The run approved again may then go through the bank or give a new file.
- **What it had given out stays on record** (`taken_back`): who approved it and when, its net, when the WPS file was downloaded
  and the salary slips were emailed, who took it back and why. The files stay in the archive, and the slips' links go on
  showing the old figures until they expire. The record goes with the draft when the draft is deleted; the audit log
  (`payroll.run_reopened`: the run, its month and kind, whether a file was downloaded) and the amendment history stay.
- **A payment marked by hand** is taken back with **Take back the payment** (`DELETE …/runs/:id/paid`): the run is approved and
  owed again, with the claims it paid. Refused in closed books or a period an approved Corporate Tax return counted, while a bank
  line is matched (`paid_by_bank`) and while the bank returned one of its salaries (`salary_returned`).

## Deductions

Each deduction of a line has a type (`deduction_items`): a **loan** or **advance** instalment (it names its
loan), **absence** (pay not earned), a **penalty**, **overpaid wages**, **damage**, an **unemployment
insurance (ILOE) fine** or **other**, with an amount and a note. The line's `deductions` is their total with the
employee's pension share and attendance's half-pay sick days. Lines of runs approved before deductions had
types keep their total only.

Federal Decree-Law No. 33 of 2021, Art. 25, checked at approval (`422 lines.N.deductions: exceeds_legal_limit`). A draft
regular run lists what approval would refuse on its lines, by field, in `problems`; the page names the employees:

| Limit | Rule |
| ----- | ---- |
| All deductions together | at most 50% of the wage (Art. 25(2)); the pension share counts (Art. 25(1)(c)), and what it alone exceeds is [carried forward](#pensions) |
| Overpaid wages | at most 20% (Art. 25(1)(b)), the pay of earlier months' unpaid days taken back through timesheets included |
| Penalties | at most 5% (Art. 25(1)(f)) |
| Damage | at most five days' wage a month (Art. 25(1)(h)) |

The wage is the line's gross pay less absence and half-pay sick days, which are pay not earned rather than
deductions: 50.00% passes, 50.01% does not. The amounts worked out here share that half once: the pension share first
(the rest is carried), then, beside what is entered, overpaid wages from timesheets (the rest is shown,
`attendance.unrecovered`) and pension shares given back. 25 unpaid November days on 10,000 leave 1,666.67: 833.33 goes to
the pension, 266.67 is carried, and 322.58 for an unpaid October day waits. A pension share a final settlement
[gives back](#pensions) is no wage: it is free for wages overpaid and for loans.

In a [final settlement](#final-settlement) what the worker owes comes off the end-of-service benefits without these
limits (Art. 51(7); Executive Regulation, Cabinet Resolution No. 1 of 2022, Art. 29); its salary days and overtime are
wages and keep them.

Postings: the pension share is owed to the fund (2310), loan and advance instalments repay 1460, an ILOE fine is owed to
the Ministry (2500 Accrued expenses); absence, penalties and the other deductions reduce the salary cost (6300).

### Unemployment insurance (ILOE)

Federal Decree-Law No. 13 of 2022 and Cabinet Resolution No. 97 of 2022: every employee holds an Involuntary Loss of
Employment policy, category A for a basic salary up to AED 16,000 (AED 5 a month) and B above it (AED 10 a month), the
premium being the employee's. Each employee shows their category (`iloe: { category, monthly_premium }`, to those who
reach payroll: it follows the salary). People keeps the policy as a document of kind `iloe` (expiry reminders, a
renewal replaces the old policy, and the employees without one: [PEOPLE.md](PEOPLE.md#uae-documents)). A fine the
Ministry collects through the WPS or the end-of-service pay is an **ILOE fine** deduction, in a run or a final
settlement; its note is the reference of the Ministry's instruction and is required (`422
lines.N.deduction_items.K.note: required`). Like any deduction it lowers net pay only: neither the gratuity nor the
pension contribution salary changes. The salary cost stays whole and the fine is owed to the Ministry on both bases: Cr 2500
until a bank line categorised to 2500 pays it. 400 withheld from 10,000: 6300 is 10,000, the employee gets 9,600, 2500 holds
400. Runs approved before the entry was made so keep theirs. **Not verified:** whether the collection rests on Cabinet Resolution 97/2022 Art. 8
or Ministerial Resolution 604/2022 Art. 9(4) (secondary sources differ).

## Loans and advances

**Payroll → Loans and advances** keeps what the company lends to employees: a salary advance or a loan, the
day it was paid, the amount, the cash or bank account it left (default the payroll payment account), the
monthly instalment, the first salary month and the employee's signed consent (a file in Files, linked to the
employee). Decree-Law 33/2021 Art. 25(1)(a): a loan is recovered with the worker's written consent and
without interest.

- The payment posts Dr 1460 Employee advances and loans, Cr the account it left, on its date (both bases);
  that bank line is then kept, not posted again.
- A new pay run suggests each consented loan's instalment from its first month, up to what is left after the
  other runs (drafts included). Removing it from a draft skips the month, which extends the schedule. A loan
  without the consent is never suggested and cannot be deducted (`422 …loan_id: consent_required`), nor more
  than is left (`422 …amount: exceeds_balance`).
- Instalments credit 1460 instead of the salary cost: 6300 stays the gross pay. On the cash basis the
  instalment withheld is salary cost on the payment date.
- The balance is the amount less the instalments of approved and paid runs; `GET /payroll/loans?employee_id=`
  is the employee's statement (each loan, its instalments and the balance). The final settlement deducts what
  is left, as far as the settlement pays, for loans already paid out by the last working day (Art. 51(7)). Approval rechecks
  the payout date and, for regular runs, the first recovery month (`422 …loan_id: not_due`). Neither a
  manual salary payment nor a bank match can recover an advance before disbursement.
- A loan an approved run recovered from keeps its terms (`409 loan_recovered`); its consent and note stay
  editable. A loan any run takes instalments of cannot be deleted (`409 loan_in_run`), nor an employee with
  loans (`409 employee_has_loans`). Dates in closed books are refused (`409 period_locked`).
- The 85% WPS rule leaves about 15% of the wage for deductions, instalments included: the run warns below it
  (`under_85`, see [below](#wps-payday-and-the-85-rule)).

## Pensions

UAE nationals, and GCC nationals under the GCC insurance protection extension, have a pension instead of
end-of-service gratuity. The employee form's **Pension** section sets the fund, the day the person was first
insured with it (with any employer: it picks the cohort), the pension number, and for a GCC national the home
country and its rates. Every run computes the month's contributions per line (`pension`): the employee's
share is deducted from pay, the employer's share is a cost, the government's share is shown only.

| Fund and cohort | Employee | Employer | Government | Contribution salary |
| --------------- | -------- | -------- | ---------- | ------------------- |
| GPSSA, first insured from 31 Oct 2023 (Federal Decree-Law No. 57 of 2023) | 11% | 15%, of which the government bears 2.5% while the contribution salary is below AED 20,000 (Art. 4) | 2.5% (below AED 20,000) | AED 3,000 to 70,000 (private sector) |
| GPSSA, insured earlier (Federal Law No. 7 of 1999) | 5% | 12.5% | 2.5% | AED 1,000 to 50,000 |
| ADPF (Abu Dhabi, Law No. 2 of 2000 as amended by Law No. 18 of 2023), first registered from 1 Dec 2023 | 11% | 15% | – | AED 6,000 to 100,000 |
| ADPF, members before | 5% | 15% | – | AED 6,000 to 150,000 |
| GCC national's home scheme | entered | entered, at most 15% (what the employer bears for a UAE national); the employee pays the excess | – | as entered |

- **Contribution salary**: the salary registered with the fund when it is typed on the employee, else the fixed pay
  components chosen (all by default), raised to the floor and capped.
- **GPSSA: January's pay counts all year** (Decree-Law 57/2023 Art. 10(2); Law 7/1999 Art. 10; GPSSA's clarification of
  12 November 2026). Without a typed salary the components are those of the pay in force in January of the run's year,
  or in the month of joining for who joined later in it: the pay of that month's approved run, else the employee as
  saved at that month's end in the amendment history (else as first saved here). A raise from 15,000 to 17,000 in July
  leaves the share at 1,650 until December; January counts 1,870. An approved run of that month settles it: later months
  use the contribution salary it counted. For a raise backdated to January, type the
  contribution salary, and review typed salaries each January: they stay until changed.
- **A draft keeps the pay it was made with.** Saved again or given its timesheets after the employee's pay changed, a line's
  pension and savings-scheme contributions still count its own basic pay and allowances, and a typed contribution salary
  as it was when the line was made. To take the new pay, [make the draft again](#a-draft-made-again). November drafted on a
  basic of 20,000 and saved after a raise to 24,000: a DEWS contribution of 1,666.00 (test
  `a_drafts_contributions_keep_the_pay_it_was_made_with`). Changed rates and a salary typed for the first time count at
  the next save. Lines made before the allowances were kept on them follow the employee.
- **Part months and unpaid leave.** For private-sector GPSSA, [Decree-Law 57/2023, Art. 11(3)](https://uaelegislation.gov.ae/en/legislations/2254)
  counts a partial month in full. [Law 7/1999, Art. 10(b)](https://gpssa.gov.ae/pages/en/laws-and-regulations/chapter-two-rules-calculation-subscriptions-article-10)
  counts the joining month in full and excludes a partial final month. Other funds use insured days in the month.
  Unpaid leave does not reduce the salary base, but a month (or the employed part of it) all on unpaid leave or absence owes no
  contribution (Decree-Law 33/2021 Art. 33(2); the unpaid extension of maternity leave for illness, Art. 30(2); Decree-Law
  57/2023 Art. 6(3)(a)). **Sick leave is contribution time also when it is not paid** (Decree-Law 57/2023 Art. 6(1) counts "any
  periods for which the Insured is not entitled to a salary", sick leave by name): a month of sick days past the 45th owes both
  shares in full, for every fund, the reading that never contributes too little. On 10,000 that is 1,100 and 1,250; no pay
  carries the 1,100, so the company pays it ahead (1460). The timesheet tells sick days from unpaid leave: days typed on the
  run are taken as unpaid leave. An insured person who asks the fund to continue during unpaid leave bears
  the contributions: they are paid outside the run. If the settlement pays the last salary days, it carries their
  share of the contribution. Earlier days on the regular run carry the remainder. A settlement without salary
  days makes no second deduction. Where the month's run was approved for more days than the leaver served, the settlement
  takes back what is not owed of its contributions: on 10,000 with a last day of 20 November, everything under Law 7/1999 (500
  to the employee, 1,250 of the employer's cost), nothing under Decree-Law 57/2023, ten of thirty days for the other funds
  (test `a_settlement_takes_back_contributions_not_owed`). Those funds count the pay of the days served: raised from 10,000 to
  16,000 on 16 November, the 20 days are owed on 11,500, unless the contribution salary was typed (test
  `contributions_of_an_early_departure_follow_the_pay_of_its_days`). Where pension details changed, approval asks to [make the draft again](#a-draft-made-again).
- **Hired again within the month they left** (two records of one person): the GPSSA month counts in full, once (Decree-Law 57/2023
  Art. 11(3): one insured person, one month), on the first record that has pay for it. All ten days of the first record unpaid,
  the new one's line has the whole contribution; typed as paid again, it goes back. A contribution on an approved run stays there,
  and other lines and settlements of the month take only what it leaves (test
  `a_month_hired_again_in_owes_its_pension_on_the_paid_record`), also of a share the first one has at a rate of zero: no
  government support after a contribution on AED 20,000.
  Under Law 7/1999 the partial final month is left out and the new record's joining month counts; other funds count the days of
  each.
- **A share larger than half the pay** (a national who joins in the last days of a month, a month mostly on unpaid
  leave): the fund is owed the share in full, half the wage comes off the pay (Art. 25(2)), and the company pays the
  rest for the employee into 1460 (`lines[].pension_carried`). The next runs take it back beside the month's own share,
  as far as half the wage and the other deductions leave room (`pension_carried` below 0); the final settlement takes
  what is left, also of the last month's own run. A run gives back only what is owed on its own date, and never what a later approved run takes back
  already. Joined on 28 October on 10,000: 1,290.32 of pay, 1,100 owed to the fund, 645.16 deducted, 454.84
  carried into November. A draft that takes back more than is still owed is refused at approval
  (`422 lines.N.deductions: exceeds_balance`): save it again.
- **Rates** can be overridden per employee (the Cabinet may change them).
- **GCC home rates** change: review them each January (Bahrain's employer rate rises by a point a year until 2028, Law
  No. 14 of 2022) and each July (Saudi Arabia, not confirmed officially). Runs keep the rates typed.
- Example: an Emirati first insured in 2024 with a contribution salary of AED 10,000: AED 1,100 deducted,
  AED 1,250 booked as the employer's cost, AED 250 paid by the government (shown, not booked).
- **Gratuity**: a pension replaces it. Service for gratuity ends the day before the later of the joining day and
  the day first insured, so the provision does not grow while insured (`Pension.gratuity` keeps it accruing
  when the contract promises both, for UAE nationals too: provision, entitlement and final settlement). The books count it so from the first approved run that records the
  pension: months booked before keep their provision, and that run releases what accrued since the day first
  insured, so a pension recorded late never moves a closed period. UAE nationals without a pension record keep
  no gratuity.
- **Postings**: Dr 6300 gross, Cr 2200 net, Cr 2310 Pension contributions payable (employee's share); Dr 6305
  Employer pension contributions, Cr 2310 (employer's share); Dr 1460 what the company pays for the employee, Cr 1460
  when it is given back. The payment to the fund is a bank line categorised
  to 2310. On the cash basis contributions are a cost when 2310 is paid (to 6305, both shares), except what of them the
  company paid for an employee: that part of the payment goes to 1460, and the pay that gives it back clears it (Dr 6300,
  Cr 1460). Payments clear the runs' shares oldest first; one reversed takes back the last shares cleared, the cost and the claim
  (test `a_reversed_payment_to_the_fund_takes_back_its_claim`). The 28 October joiner on the cash basis: 645.16 of salary and
  1,895.16 of the 2,350 paid to the fund are cost, 454.84 is owed by him.
- **Schedule**: **Pension contributions (CSV)** on an approved run (`GET /payroll/runs/:id/pension`) lists each
  insured employee by scheme: contribution salary, the three shares and `payable` (employee's and employer's),
  which adds up to what the run credits to 2310.

## Minimum wage for UAE nationals

From 1 January 2026 MOHRE requires at least AED 6,000 a month for UAE nationals in the private sector: for work
permits issued, renewed or amended from that day (joiners here) at once, and for everyone from 1 July 2026
(earlier contracts had until 30 June); below it they do not count towards Emiratisation targets. Approval of a
run with a UAE national below it is refused (`422 lines.N: below_emirati_minimum_wage`) unless the approver
gives a reason (`minimum_wage_override`, 3 to 500 characters): it is kept with the run and the audit log records
`payroll.minimum_wage_override` with the employees' ids. The announcement does not say which salary is meant:
**WPS settings → Minimum wage compared with** is the basic salary (default) or basic with fixed allowances.

## Final settlement

**Pay runs → Final settlement** (or People's offboarding step) creates a leaver's settlement: a pay run of its
own (`kind: "settlement"`) with one line, approved, paid and sent through WPS like any run. Inputs: the last
working day, why the contract ended (resignation, termination, end of the contract term, dismissal under
Art. 44, death), notice days not served and who owes them, unused leave days (default: the annual leave balance
in Attendance; required when the company keeps no leave there, `422 leave_days: required`), the return ticket, unpaid days worked in the final month (only if no regular run pays them), whether to
take the approved timesheets no run took, and other amounts the worker owes. Federal Decree-Law No. 33 of 2021:

| Item | Rule |
| ---- | ---- |
| Gratuity | Art. 51 on the last basic wage, with the one-year minimum; nothing for UAE nationals or the time a pension insured the worker, unless the contract also promises it ([Pensions](#pensions)) |
| Unused annual leave | days × basic / 30 (Art. 29(9); Executive Regulation Art. 19); for a member of DEWS work days × the [DIFC's Daily Wage](#difc-and-adgm) |
| Pay in lieu of notice | days × full monthly wage / 30 (Art. 43), paid by the employer or deducted when the worker did not serve it; none after an Art. 44 dismissal (`422 notice_days: not_due`) |
| Return ticket | as entered, unless the worker caused the termination: refused after an Art. 44 dismissal (`422 ticket: not_due`, Art. 13(12)) |
| Overtime | of the approved timesheets no pay run took, at each month's pay (Art. 53) |
| Savings scheme | the contribution for the salary days the settlement pays, or for a last month all unpaid that no run has ([below](#end-of-service-savings-schemes)) |
| Deductions | what is entered, in full; then outstanding consented loans and advances, notice not served and overpaid salary: from the benefits (gratuity, leave, notice pay, ticket) as far as they go (Art. 51(7)), from the salary days and overtime within the limits on wages (Art. 25, [Deductions](#deductions)) |
| Due date | the last working day + 14 days (Art. 53); for a death 10 days from the day the employer learned of it (`known_on`, default the last day; Art. 15(1)). Shown, in the bell and emailed 3 days before |

Example: joined 1 Jan 2021, basic AED 10,000, fixed pay AED 15,000, 12 unused leave days, last day 31 Dec 2026,
30 days' notice paid by the employer, an AED 3,000 advance outstanding: net = Art. 51 gratuity + 4,000 + 15,000 −
3,000, due 14 Jan 2027.

- **Owing more than the settlement can take** never stops it: the deductions worked out here end where the benefits and
  the limits on the last wages do, and the rest is shown on the settlement and its statement (`settlement.unrecovered`). A
  loan keeps that balance in 1460. A pension share given back for a last month that does not count was withheld from the
  same wages, so it goes the same way: 20,000 paid for all of November, the last day the 27th and no leave left: 2,000
  overpaid against 1,000 given back, net 0, 1,000 still owed (test `a_share_given_back_repays_what_the_leaver_owes`). 18 leave days on 10,000 against a loan of 20,000: 6,000 recovered, net 0, 14,000 still
  owed. Ten salary days of October on 9,300 (3,000) and nothing else, against 1,550 overpaid in September: 20%, 600, comes
  off, 2,400 is paid, 950 stays owed; against a loan of 2,000, half: 1,500. Amounts entered by hand are never lowered:
  more than the pay (`422 deductions: exceeds_pay`) or than these limits (`exceeds_legal_limit`) is refused.
- **Loans without the signed consent** are not deducted. The settlement and its statement name each with what is left of it
  (`settlement.without_consent: [{ kind, amount, loan_id }]`). To deduct one, attach the consent to the loan, delete the draft
  and create the settlement again (test `a_settlement_names_an_advance_without_consent`).
- **Approved timesheets no run took** are taken by the settlement (none is offered to a leaver's later run): their
  overtime is paid, their unpaid days come off the service and, where a run paid them, off the pay. Days after the last
  working day are left out. The last month's timesheet can be approved from the day after the last working day, once that
  day is set on the employee (**People** or **Payroll → Employees**), so the overtime is paid within the 14 days: approve
  it first, then create the settlement. Its unpaid days are paid by nobody: a regular run of the month made afterwards
  leaves them out too (`settlement.unpaid_on`). **Half-pay and unpaid days belong to whichever run or settlement pays their
  dates**: half-pay days the settlement's salary does not cover are left to the month's run, which takes half of each off as an
  `absence` deduction (`settlement.half_pay_on`; without it that run is refused, `409 salary_paid_by_settlement`). Sick 1 to 16
  November on 9,000, the last day at half: November is 8,850 in either order of approval (test
  `half_pay_days_cost_the_same_in_either_order`). The same holds for an earlier month no run was approved for yet: the
  settlement pays its overtime, that month's run leaves the days out, with their dates (the line's `settled_on`). Where the
  settlement pays that month's wages itself (someone registered after its run), they are those of the days worked: its unpaid
  days are no overpayment. Salary days above the days worked by it are refused (`422 salary_days:
  exceeds_days_worked`). `without_timesheets` (a tick in the form) leaves them out, for time given back as days off.
  Last day 31 October, October paid in full, then 16 hours on rest days and 5 unpaid days approved, on 10,000: 1,000.00
  of overtime, 1,612.90 taken back, 5 days less of service (test `a_settlement_takes_the_timesheets_no_run_took`).
- **Approval works the draft out again.** When the pay, bank details, loans, pension shares owed, approved timesheets or
  a run approved since give another settlement than the one reviewed, it is refused (`409 settlement_changed`): delete it
  and create it again.
- **Unpaid days in a draft run come first.** While a draft regular run up to the last month has unpaid days of the leaver,
  or one of any month holds a timesheet with earlier unpaid days, the settlement is neither created nor approved (`409
  unpaid_days_in_draft`): they are no service (Art. 51(4)). Approve that run first, or take the days out of it. Joined
  1 November 2025, last day 31 October 2026, five unpaid days: 360 days of service, no gratuity, not 7,000 for 365.
- **Nor may a draft hold the timesheets the settlement needs.** While the draft run of the month whose salary it pays, or of a
  later one, holds timesheets of the leaver, it is refused (`409 timesheet_in_draft`, at creation and at approval): take them out
  of the draft, whose line the settlement replaces, and the settlement counts their overtime and half-pay days (test
  `a_settlement_waits_for_the_timesheets_of_a_draft_run`).
- One settlement per employee (`409 settlement_exists`); a draft is changed by deleting it and creating it again
  (`409 settlement_run`). Approval sets the employee's end date to the last day if it is empty (a different one
  is refused: `422 last_day: end_date_differs`).
- **The final month’s salary is paid once.** A settlement never pays a day the month's approved run counted, paid or unpaid:
  its salary days are the last ones of the service, and the run's are those of its line. Approval checks both runs, including
  drafts prepared before the other run was approved. If payroll covered the days first, leave them out of the settlement
  (`409 salary_paid_by_run`, at creation and at approval; its message names the days). A run of 30 November days, two of them
  unpaid, leaves none to a settlement of 30 November. If the settlement
  covered them first, recreate the overlapping regular draft (`409 salary_paid_by_settlement`).
  The new run excludes the final days already covered. For a leaver earning AED 6,000 through 15 April,
  a settlement covering 15 days pays AED 3,000 and leaves the employee off April payroll. A settlement
  covering only five days leaves the earlier ten on payroll. Approval also checks service dates across
  months. [Make the draft again](#a-draft-made-again) if an employee left earlier or their joining date moved.
  A settlement cannot precede a later month of approved salary.
- **Salary paid past the last day is recovered.** When the month's approved run paid more days than the leaver
  worked (a run approved around the 25th for the whole month, then a last day of the 15th) and the settlement pays
  no salary days, it deducts the pay of the extra days as `overpayment` (Art. 25(1)(b), Art. 51(7)), up to what the
  settlement pays; `settlement.overpaid_days` keeps their number. AED 6,000 paid for April, last day 15 April:
  6,000 × 15 / 30 = 3,000 comes off the gratuity. Whatever the settlement cannot cover is a debt to claim otherwise.
  Of days after the last one that the run paid at half, only that half comes back: sick 1 to 25 November on 9,000, last day the
  20th: ten days, 3,000, less the 750 withheld for five of them (test
  `a_settlement_takes_back_what_the_days_after_it_were_paid`).
  The days earned are those to the last day less the run's unpaid days before it. Approved timesheets date theirs, as the run
  counted them when sickness recorded later moved them (test `a_settlement_takes_the_days_as_the_run_counted_them`).
  Unpaid days typed on the run, alone or beyond those of the timesheets applied to it, have no date, so only what is
  overpaid wherever they fell comes off: a deduction from a leaver's pay needs its basis (Art. 25). What more was
  overpaid had they fallen before the last day is shown on the settlement (`settlement.undated_overpayment`); add it
  as an `overpayment` deduction when they did. The run paid 25 of April's 30 days (5 unpaid days typed on it), last
  day 20 April: 5 days overpaid either way, 5,000 × 5 / 25 = 1,000 comes off, and another 1,000 is shown (unpaid 1–5
  April: 15 days earned, 10 overpaid, 2,000 in all). With 2 of the 5 dated 6–7 April by the timesheet and 3 typed:
  18 days earned, 7 overpaid, 1,400 comes off and 600 is shown (test
  `undated_unpaid_days_beside_a_timesheet_are_never_deducted_from_a_leaver`). Unpaid days lowered on the run below
  the timesheets' (some excused) leave which stay unpaid unknown: only as many as cannot all have fallen after the last
  day count before it, and the rest that might have are shown. Fixed pay 6,000, 3 unpaid days on 6–8 April and 2 on
  27–28 April lowered to 2: 28 days paid (5,600), 20 earned, 8 overpaid, 1,600 comes off and 400 is shown; 5 on 6–10
  April lowered to 2: both fell before the 20th, 18 earned, 2,000 (test
  `unpaid_days_lowered_below_the_timesheets_are_deducted_only_where_certain`).
- In the SIF the entitlements are variable pay, the salary days fixed pay; the file has one EDR line. It and the pension
  and savings-scheme schedules state the days the settlement's salary covers (11 to 15 December when it pays the last five
  and the month's run the first ten), or the whole last month when it pays none.
- **Postings** on the last working day: Dr 2300 what the provision held for the employee, Dr (or Cr) 6310 the
  difference with the gratuity owed, Dr 6300 leave, notice, salary and overtime, Dr 6400 the ticket, Cr 1460 the loans
  recovered, Cr 6300 other deductions, Cr 2200 the net. The employee's provision is then 0 and stays so (provisions of an
  opening entry included: [below](#provisions-made-before-payroll-ran-here)). On the
  cash basis the costs post on the payment date.
- **Statement**: `GET /payroll/runs/:id/statement` is a bilingual PDF with every amount and a line for the
  employee's signature. Approval keeps whom and what service it names (`settlement.particulars: { employer, name, person_id,
  joining_date }`), so it is printed again as it was signed when the employee or the company is corrected later; taking the
  approval back lets go of them (test `a_signed_settlement_is_printed_as_signed`). A settlement approved without them prints
  the company and the joining date of today.

## Experience certificate

Federal Decree-Law No. 33 of 2021, Art. 13(11): the employer gives the worker, free of charge and on request,
a certificate of experience at the end of the contract. **Experience certificate** on an approved settlement
(`POST /api/companies/:cid/people/:id/certificates {kind: "experience"}`) issues a bilingual PDF numbered per
company (`EXP-0001`, `EXP-0002`…) with exactly the joining date, end date, total service, job title, last wage
and the reason the contract ended, in neutral words (an Art. 44 dismissal reads "termination by the employer").
It shows pay, so it needs payroll as well as People (a member whose payroll is closed gets `403`). Issued
certificates are listed (`GET …/certificates`: number, date, issued by); the audit log records
`people.certificate_issued` with the employee id, kind and number. Without an approved settlement: `409
no_settlement`.

## Payslips and salary certificates

**Salary slips.** Every employee of an approved or paid run has a bilingual salary slip (English and Arabic, PDF),
made from the run line as booked, so nothing is stored twice: the period and days paid (a settlement's: its salary days,
left out when it pays none), unpaid leave days, the basic
salary and each allowance (housing, transport, other, as the line was split when it was made, whatever changed since; on lines
from before the split was kept, as the employee's pay splits it while it is unchanged, else the fixed allowances together), overtime with its hours, other variable pay, leave encashed and an air
ticket, gross pay, each deduction with its type and note, the pension share, half-pay sick days, total deductions,
net pay, the payment date (or the due date) and the WPS agent and account (masked), and the unused leave the run's
approval counted. A final settlement's slip lists its entitlements instead. The amounts add up to the line's gross,
deductions and net, and its net is what the WPS file pays.

- **Download:** Pay runs → a run → Salary slips (`GET /payroll/runs/:id/payslips/:employee_id`; a draft has none, `404`).
- **Email:** **Email the salary slips** sends each employee a link to their own slip, to their work email, else
  their personal email, else the email they sign in with (`POST /payroll/runs/:id/payslips/send` → `{ sent, skipped }`).
  The slip is encrypted with a key only the link holds, as document links are ([SALES.md](SALES.md)); the link
  lasts 90 days. Employees without an address are listed, to be given the PDF. Audited as `payroll.payslips_sent`
  (the run and how many); an API token needs the `full` scope.
- **Self-service:** employees linked to their record see their slips of approved and paid runs under My profile
  and download them (`GET /people/me` → `payslips`, `GET /people/me/payslips/:run_id`); another run, or a draft, is `404`.

**Certificates.** `POST /people/:id/certificates { kind, addressee?, request_id? }` issues a numbered bilingual
certificate: `experience` (Art. 13(11), [above](#experience-certificate)) or `salary`, for a current employee with pay
details: their job, joining date and contractual monthly pay (basic, each allowance, total), "To whom it may concern"
or addressed to a bank, an embassy or a landlord (`409 employee_left` after the last day: an experience certificate
instead). Numbers run per company and kind (`SAL-0001`…). Employees ask for either in self-service (`POST
/people/me/certificates { kind, addressee? }`, one open request of a kind: `409 already_requested`); HR sees the
requests on the person (the employees list and the bell count them), issues them (`request_id`, `409 not_requested`
once answered) or refuses them with a reason the employee sees (`POST /people/:id/certificates/:cert/reject { note? }`).
The employee downloads an issued certificate as it was printed (`GET /people/me/certificates/:id`). Audited as
`people.certificate_requested`, `people.certificate_issued` and `people.certificate_rejected`. Certificates are always
in English and Arabic together (no language choice).

## Leave salary and air tickets

**Leave salary provision** (IAS 19.13–16, accumulating paid absences): when a regular run is approved, each line keeps
the unused annual leave Attendance counts at the month end ([ATTENDANCE.md](ATTENDANCE.md#leave); leave approved for a
later month is still unused then, and unpaid days typed on the runs, this one included, earn none), less what the run encashes, and its value at a day's basic salary (default: what is owed for it at the end of the service, Decree-Law
33/2021 Art. 29(9)) or full salary (**WPS settings → Leave salary provision valued at**). The approval re-measures
2330 Leave salary provision to that value against 6330 Leave salary, as the gratuity provision is. A company that keeps
no leave in Attendance has no leave provision. Example: basic AED 6,000 and 10 unused days at the month end: 2330 =
2,000; 5 days taken the next month: re-measured to the new balance.

The provision counts leave from the first month of service, two days for each completed month (Art. 29(1)(b)), though the
balance shows none before six months: the obligation arises as the work is done, also while it cannot be taken yet
(IAS 19.13(a), 19.15). Joined 1 July on 10,000: 10 days, 3,333.33, at 30 November. The salary slip shows a balance once
the six months are over, unpaid days left out as in the balance itself (`provision.waiting` until then); a settlement within them releases the provision unless leave days are entered.

**Leave encashment.** By agreement, unused leave is paid in cash during the service at the wage of the time (Executive
Regulation, Cabinet Resolution No. 1 of 2022, Art. 19(1)): a draft line's **Leave encashed (days)** pays days × (basic
+ fixed allowances) / 30 (a [part-time](#part-time-and-temporary-work) worker's own) with the run (`lines[].leave_encashment_days`), on the contract's pay on an imported run too. More than Attendance's balance is refused
(`422 …leave_encashment_days: exceeds_leave_balance`), when the line is saved and again at approval (leave booked in
between lowers the balance). Once the run is approved, the days leave the balance
(Attendance shows them as `encashed`, the runs are their history) and the payment comes out of 2330.

**Air tickets.** A contractual ticket (`air_ticket: { amount, every_months }` on the employee) accrues its monthly
share (pro rata for part months) into 2340 Air ticket provision against 6340 Air tickets at each approval; a ticket
paid with a run (`lines[].air_ticket`) comes out of 2340. A ticket of 2,400 every 12 months accrues 200 a month; paying
it in the twelfth month clears 2340. The Labour Law itself owes only the ticket home at the end (Art. 13(12)).

**Final settlement.** Approval rechecks unused leave and days already encashed, including when a contractual
balance was entered manually. If either changed, check the balance and recreate the draft
(`409 leave_balance_changed`). Once settled, the paid leave is included in Attendance's encashed days
and a regular run cannot encash leave again. The unused leave and the ticket home come out of 2330 and 2340 where an approval measured them;
the difference is the settlement's cost (or release) in 6330 and 6340. Employees whose provisions no approval measured
(runs approved before these provisions, or no Attendance) settle directly: leave in 6300, the ticket in 6400.

Encashed leave and tickets are part of gross pay and the WPS file's variable pay. On the cash basis there are no
provisions: what is paid is the cost (6330, 6340) when paid. **Gratuity and provisions** (`GET /payroll/gratuity`)
lists each employee's `leave_days`, `leave_provision` and `ticket_provision` with totals equal to 2330 and 2340.

## Part-time and temporary work

The employee's **contracted hours a week** (`hours_per_week`) against the company's full-time week (**WPS settings →
Full-time hours a week**, default 48, the Labour Law's maximum, Art. 17(1)) give the share of a part-time worker:
- end-of-service gratuity: that share of "the value of the end of service pay under a full-time employment contract"
  (Executive Regulation Art. 30(1)). The basic salary on the employee is what is paid for the contracted hours, already
  that share of a full-time salary, so the gratuity on it is the worker's share and nothing more comes off: 20 of 40
  hours on 4,000, half of 8,000, give 8,400 for 3 years, half of a full-timer's 16,800. Do not enter the full-time salary
  for a part-time worker: the runs would pay it;
- annual leave: that share of the 30 days, part of a day counted as a day, never below five days a year (Art. 18):
  15 days a year at 20 of 40 hours, 20 at 32 of 48 ([ATTENDANCE.md](ATTENDANCE.md#leave)). The law pays the days not
  taken at the end of the service "in accordance with his basic salary" (Art. 19(2)), and those paid in cash by agreement
  at "the wage he earns at the time" (Art. 19(1)): the worker's own salary / 30 a day, so a year's 15 days on a basic of
  4,000 are 15 × 4,000 / 30 = 2,000, in the settlement and in the leave salary provision. A contract may give more: enter
  the days that make up its amount as **Leave days not taken** of the settlement. Leave taken uses whole days of the
  balance, also when the worker's day is shorter: correct the balance with the adjustment in Time where the contract
  counts hours.

A **temporary contract of less than a year** (People: contract type temporary, fewer than 365 days from the
joining date to the contract end, both counted) earns no end-of-service gratuity (Art. 30(2)): neither the entitlement nor the provision. The service
actually given decides: a worker kept on past the contract end (a later end date, or still employed) who reaches a
year earns gratuity (Art. 51(1)), and the final settlement always judges by its last day. Each run line
keeps the share and the temporary flag it was made with, so a later change moves no booked month. **Not modelled:**
a worker who moved between full and part time: the salary and hours as they are now apply to their whole
service (the provision is re-measured in the month they change).

## End-of-service savings schemes

An employee's **end-of-service scheme** (`eos: { scheme, from, basic? }`) replaces the gratuity from its start date:
- `dews`: DIFC Employee Workplace Savings (DIFC Employment Law No. 2 of 2019, Art. 66), from 1 February 2020 at the
  earliest; the gratuity for the service before is frozen in service and valued on the last basic wage;
- `savings`: the alternative end-of-service scheme (Cabinet Resolution No. 96 of 2023); the gratuity for the service
  before is valued on the basic wage at enrolment (`basic`, required when the employee joined earlier; Art. 5(3)).

Each month in the scheme the run line carries the contribution: 5.83% of the basic salary for the days in the scheme
during the first five years of service and 8.33% after, the service counted from the joining day (Art. 6); the month
the fifth year ends in pays each rate for its own days (the line's rate is what they average). DIFC applies the lower
rate "up to and including the day of the five (5) year anniversary" (Employment Law Art. 66(8)(c)(ii)): joined 16 November
2021, basic 20,000, November 2026 is 16 days at 5.83% and 14 at 8.33%, 1,399.33. For that month Art. 66(8)(c)(i) divides
"the Employee's Monthly Wage by the number of days in that month"; we read it as the Monthly Basic Wage, because the
percentages of Art. 66(7) are of the Monthly Basic Wage. Resolution 96/2023 has no such words, so
the savings scheme changes on the anniversary: 15 and 15 days, 1,416.00.

In any other month DIFC covers in part (joining, leaving, a scheme that starts within it) a day counts as the annual basic
wage / 365 (Art. 66(8)(c)): leaving on 15 December with a basic of 20,000 after five years is 240,000 × 15 / 365 =
9,863.01 × 8.33% = 821.59. The savings scheme takes the month's basic salary by its days. A pay that changes within the
month counts for the days it covers: raised from 10,000 to 16,000 and enrolled on 16 November, 16,000 × 15 / 30 × 5.83% = 466.40, also
when the settlement of those days is approved before the month's run (test
`savings_contributions_are_the_same_in_either_order`). A pension fund that counts days does the same. A final settlement that pays salary days carries the contribution for them (a contribution is pro rata in
the last month, DIFC Employment Law Art. 66(7)). Unpaid leave does not lower or stop it (Art. 66(8)(a)(iii)): where the whole
last month was unpaid, the settlement or the month's run carries it, whichever is approved first, 699.60 on 12,000. Where the
month's run had contributed for days after the last one, the settlement takes the difference back. For DEWS the basic salary counts as at least half the monthly pay
(Art. 66(8)(b)), in a whole month and in a part of one: 30,000 of which 10,000 basic is 15,000 × 5.83% = 874.50. DEWS contributions are due by the 21st of the
next month (Art. 66(17)). Approval
books it Dr 6310 / Cr 2320 End-of-service scheme contributions payable; paying the scheme from the bank clears 2320
(on the cash basis that payment is the cost). The gratuity provision stops growing from the first run with a
contribution. **Gratuity and provisions** shows the frozen entitlement and the scheme's contributions so far
(`scheme_contributions`); the final settlement pays only the frozen gratuity (the scheme pays the rest). The run's
contributions download as CSV (`GET /payroll/runs/:id/scheme-contributions`: scheme, employee, labour card, period,
rate, basic, contribution). Example (DIFC): joined 1 January 2018, DEWS from 1 February 2020: the gratuity counts the
service to 31 January 2020 on the final basic; contributions are 5.83% until December 2022 and 8.33% from January 2023.

**Less than a year before the scheme.** The gratuity of the time before the scheme is due once the whole service, scheme
included, reaches a year: DIFC Employment Law Art. 66(1) gives it to whoever completes a year "before or after the
Qualifying Scheme Commencement Date"; Decree-Law 33/2021 Art. 51(2)–(3) asks for a year of continuous service with the
employer, and Resolution 96/2023 Art. 5(3) for the gratuity "before implementing the alternative scheme", paid when the
employment ends. Joined 1 February 2025, enrolled 1 January 2026, left 30 November 2026, basic 10,000: 334 days,
7,000 × 334 / 365 = 6,405.48. A pension that takes over within the first year is treated alike (Art. 51(2)–(3)).

### DIFC and ADGM

DEWS is a scheme of DIFC employers, so an employee in it is one of the DIFC. **Unused leave** is then worth the Daily Wage for
each work day not taken (DIFC Employment Law Arts. 19(1)(c), 28(3)): the annual wage with its allowances / 260 for five work
days a week, else / (work days a week × 52), by the employee's schedule in Time (five without one), in the settlement and in
the leave provision. Ten days of 20,000 a month are 20,000 × 12 / 260 × 10 = 9,230.77. The days typed in a settlement are work
days. A balance Time counts in calendar days is turned into them: 60 calendar days at five of seven are 42.86 work days,
39,563.08 (test `difc_leave_is_worth_the_daily_wage`). The setting for the leave provision's value does not apply to them.

**Not modelled for DIFC employees**, for whom the rest of this guide's leave, sick pay and gratuity rules are the mainland's:
- the DIFC gratuity's own day rate (annual basic / 365) and its 50% basic floor (Art. 66(3));
- the top-up into a scheme for a UAE or GCC national whose employer pension contribution is AED 1,000 a month or more below
  what the scheme would cost (Art. 65(3));
- vacation leave of 20 work days a year, earned by a twelfth a month in the first year and expiring twelve months after it was
  carried forward (Arts. 27, 30): Time earns the mainland's 30 calendar days, which are 21.4 work days. Correct the balance
  with the person's adjustment where the contract gives the 20;
- leave paid in cash during the service, which needs a written agreement (Art. 27(5)): a run pays fixed pay / 30 a day. Enter the
  days that make up the amount agreed;
- sick pay of 10 work days in full and 20 at half (Art. 35), 65 work days of maternity leave (Arts. 37, 38), pay for holidays by
  the Daily Wage (Art. 32), and notice of 7, 30 or 90 days by length of service (Art. 62);
- the daily penalty for final pay later than 14 days (Art. 19(2)).

**Nothing marks an ADGM employee**, so all of the mainland's rules apply to them. The ADGM Employment Regulations 2024 differ,
as the Employment Affairs Office's guidance of February 2025 states them: 20 working days of leave, paid at the end at the
daily wage with allowances (Sections 21, 22); 10 working days of sick pay in full and 20 at half (Section 30); 65 working days of
maternity leave (Sections 32, 33); wages due within 14 days of the pay period and no Wage Protection System (Section 12). Type
the leave days of a settlement so that they make up the amount due.

## WPS payday and the 85% rule

Ministerial Resolution No. 340 of 2026 on the Wage Protection System (in force from 1 June 2026): a month's
wages are due on the 1st of the next month without a grace period. The establishment complies when it transfers at least
85% of the total wages due by then (Art. 2(1)). A worker who receives at least 85% of the wage due is not unpaid, provided
the difference is lawful deductions (Art. 2(2)): deductions explain a gap down to 85%, no further.

- Every run shows `due_on` (the 1st of the next month; a settlement's Art. 53 date) and, once paid,
  `late_days` (paid on 3 Dec for November: 2).
- **Salaries the bank returned** ([BANK.md](BANK.md#payroll-runs-and-returned-salaries)) were not transferred: `under_85`
  and `wps_ratio` count them as unpaid until they are paid again, the calendar shows them as `outstanding`, the month (or
  settlement) is overdue in it and in the bell, and `late_days` runs to the day of the last replacement. The reminder
  emails know only whether the run was marked paid.
- **Wages no run pays.** Someone who worked in a month and was registered after its run was approved is on no run of that
  month. The run lists them with the wage of their days (`left_unpaid`), the calendar counts them (`missing`,
  `missing_amount`; its workers, `outstanding`, `under_85` and ratio include them) and keeps the month open, and the bell
  gives their number (`wages_unpaid`). That starts with the month they joined, when a run was made here for it: somebody
  who joined earlier was paid another way until they were registered. The draft of a later month offers every such wage of
  the year before it (`arrears`): **Add to this run** puts it into the line's variable pay under its month
  (`lines[].arrears`), with the pension and savings contributions of those days, a row each in the funds' schedules. The
  final settlement of a leaver holds what is left of them, less the unpaid days of their approved timesheets. Nothing is
  added to a run by itself, as the wage may have been paid another way: record what was paid by hand as an
  [advance](#loans-and-advances) of its day and recover it in the same run. The month closes when the run that took the
  wage is paid, and shows how late that was. An imported register takes none. Tests:
  `a_joiner_registered_after_the_run_is_owed_the_month`,
  `arrears_carry_their_months_contributions_and_a_leaver_is_paid_them`.
- `under_85`: the workers whose transfer is below 85% of the wage due, whatever the deductions. `wps_ratio`: what the
  whole run transfers (before it is paid: is to transfer), as a percentage of the wages due (cut to two decimals); below
  85 the run warns. The wage due is
  the gross pay less pay not earned (absence, half-pay sick days). The approval answer lists both as `warnings`
  (`under_85` per employee, `run_under_85`).
- **Excluded workers** (Art. 4): among others those with a wage claim in court, a valid absconding report, a mission
  permit of up to three months, and those in detention or on approved unpaid leave, the last two only when the Ministry is
  notified with the documents. Notify MoHRE of unpaid leave: otherwise the worker counts as unpaid. The app does not leave
  excluded workers out of its lists.
- **A payroll delegate** (another company paying the wages) must be notified to the Ministry; the employer stays liable
  (Art. 5).
- **After the due date** (Annex 1; the days count from the day after it, so day 5 is the 6th of the month): day 2 alerts;
  day 5 no new work permits; day 11 the third category and the fines of Cabinet Resolution No. 21 of 2020, with a
  condition of a repeat within six months; day 16 a labour dispute is opened and permits are suspended (25 workers or
  more); day 21 an executive instrument, precautionary attachment, a travel ban and, on repeats, the Public Prosecution
  (50 workers or more, or listed sectors).
- **Bell**: owners and admins who reach payroll see wages due within 3 days, or late, while the month's regular run
  is not paid (once the company runs payroll here, for months with outstanding regular pay), and final settlements due
  within 3 days or late.
  The calendar and bell exclude days covered by an approved or paid final settlement from regular
  pay. The calendar counts workers still needing regular pay, or the workers on the approved run.
  A partial settlement leaves the earlier days due. Unpaid settlements keep their own deadlines.
- **Email**: the hourly housekeeping emails owners and admins three days before payday and on payday while the
  month's run is not paid (companies that ran payroll in the last three months), and once for each settlement 3
  days before its due date. It holds no company key: the email is built from the runs' plaintext month, kind,
  status and due date and names no one and no amount. Without a run it can only ask to check any
  remaining wages. Each stage is sent once (`payroll_reminders`).
- **WPS calendar** (`GET /payroll/wps-compliance?year=`): per month the due date, the run's status, payment date,
  days late or overdue, the workers below 85% and the run's ratio; the year's settlements likewise. Months before the first
  regular run are not counted as overdue. When the bank was asked for the ministry's WPS status ([Through the
  bank](#through-the-bank)), each month also shows the ministry's own reading (`ministry: { status, date }`).

## Through the bank

When the company's bank is connected through the bank bridge ([BANK-CONNECTORS.md](BANK-CONNECTORS.md)) and the
bank offers it, payroll can go through the bank instead of downloading the SIF and uploading it by hand. What the
connection does not offer stays hidden, and so does what the bank refuses for this client (`not_supported`) for a
day, or until its accounts are loaded again in **Bank → Bank feeds**.

**Setup** (**Payroll → WPS settings → Through the bank**, owners and admins, step by step): the bank connection; the
AED account the salaries are paid from (when the bank takes salary files); the employer's WPS registration number
and the employer's Emirates ID as registered with the Ministry of Human Resources and Emiratisation (MOHRE), for the
ministry's answers. Saved with the payroll settings (sealed, rotated, backed up); audited as
`payroll.bank_settings_updated`. The onboarding's bank step points here.

**Sending a run.** An approved run that is not paid yet shows **Send to the bank**. The confirmation says in capitals
whether the connection is the bank's **test environment** (no real money moves) or a **live** bank, shows the
number of employees, the net total and the account, takes the payment date (today in the UAE, or up to 30 days ahead) and
needs a tick before it sends. The request repeats what was confirmed (`mode: "sandbox" | "live"`): if the bank
connection changed meanwhile, nothing is sent (`409 bank_mode_changed`).

- What goes: the run's SIF exactly as **Download WPS file** builds it, with the account, the payment date and the
  purpose (`salary`, or `end_of_service` for a final settlement). Each line's IBAN (or a 14 to 16 digit salary card)
  and amounts are checked first; the bridge checks the file again (count and total of the `SCR` record, AED).
- **Not before the books take it.** The payment is booked on the payment date, so a day before a loan or advance the run
  recovers was paid out, or in closed books, is refused before anything is sent (`409 pays_too_early`, naming the first day
  that works; the run's `payable_from` is the loans' part of it).
- **Once only.** The file is stored (sealed, `payroll_bank_files`) before it leaves; its id is the idempotency key
  from which the bridge derives the bank's reference. One file per run is with the bank at a time: pressing again
  returns it. When the bank did not answer (`unknown`), **Send again** asks the bank first and takes its answer when
  it has the file; only when the bank has nothing under the file's key (`not_found`), at least 15 minutes after the
  file last left (`409 bank_file_unconfirmed` before that), does the same file go again under the same key. A
  refusal of that copy leaves the file `unknown`, as it may be the bank refusing a duplicate of a first one it paid.
  Only while the run is approved: a run marked paid meanwhile (paid another way) is never sent again
  (`409 not_approved`), as the bank might then pay it twice. After a rejection of a first send nothing was paid, and
  **Send a new file** makes a new instruction. The files are in the full backup, so a restored run shows what went
  to the bank and is never sent a second time: a restored file keeps the key the bank knows it by (the old id, in its
  sealed data), and once the bank is connected again (a new connection of the same provider, the same kind of bank,
  listing the file's account) it is asked about, and sent again, under that key. The same goes for a connection
  removed and made again. The confirmation of **Send again** shows the file as it was sent (its account, kind of
  bank and payment date), not today's settings, and names that file (`file_id`): when the bank refused it while the
  confirmation was open, nothing goes (`409 bank_file_changed`), never a new instruction of another day. A new file's
  confirmation names its connection and account (`connection`, `account`: an account's id is its bank's own, so two
  connections may both call theirs `acc-aed`) the same way, and names no file: when another member's file went
  unanswered while it was open, nothing goes (`409 bank_file_changed`), never that file of another day or account;
  sending an unanswered file again always names it. A run's file keeps its card (status, **Check status**,
  **Send again**) after the payroll bank settings changed; only a new file needs a connection taking salary files.
- **The WPS file or the bank, never both.** Downloading the run's WPS file records it on the run (`sif_at`, before the
  file leaves and once its copy is in the archive: a download that failed records nothing): the run is then never sent through the bank (`409 sif_downloaded`; pay it with the file and mark it
  paid). A run downloaded before that record existed counts through the audit log's `payroll.sif_created`, and a run
  restored from a full backup without the record counts as downloaded (the audit log stays on the old server). The
  other way round, a run the bank has, or may have, a file of (any but `rejected`) gives no WPS file
  (`409 bank_file_sent`). Both take the run's lease, so a download and a send at once cannot both pass.
- **Who.** Owners and admins in a session, and API tokens with the `full` scope; never automation or the assistant
  (there is no tool for it). One send or check per run at a time (`409 bank_file_busy`), and **Mark as paid** or a
  bank line's match waits for it too (`409 bank_file_busy`): a run is never marked paid while its file is on its way
  to the bank. The bank's answer is written under the company key the request holds; after a key rotation meanwhile
  it is refused (`409 key_rotated`) and the file stays as stored, to ask about again.
- **Following it.** `unknown` (sent, no answer), `processing`, `completed`, `partial` (the bank names the records it
  did not pay: the run shows those employees, to be paid another way) or `rejected` (with the bridge's or the bank's
  code). **Check status** asks the bank; automation asks again every 15 minutes for 30 days about files that are not
  final, and never sends. Marking the run paid stays a person's step (or the bank line's match): the transfer is
  booked on the day it shows on the statement.
- **Audit**: `payroll.bank_file_sent` with the run, the file and the status only (a copy the bank refused adds the
  app's error code), and `payroll.bank_file_status` whenever the bank's answer changes a file's status (the run, the
  file, the status and the one before); never an amount, a name or an IBAN.

**The ministry's answers** (Payroll → WPS):
- **WPS status**: the employer's WPS status by salary month, as MOHRE reports it (**Check now**). The months show in
  the WPS table's **Ministry** column, and the latest one next to the payroll page's title.
- **Workers at the ministry**: the workers MOHRE lists for the employer compared with the employees here by Emirates
  ID (**Compare now**), as a review list: `missing` (on the ministry's list, not employed here: unknown, or left
  here, with the date), `extra` (employed here, not listed as active there: no Emirates ID here, inactive there, or
  not listed) and `wage` (the wage registered there differs from the fixed monthly pay here, when the bank passes
  the wage on). Recomputed from the last answer whenever the page opens, so a fix here shows at once.
- The last answer of each is kept sealed with the bank connection and goes when the connection goes. Each check is
  audited as `payroll.ministry_checked` (which check, the connection). Twenty checks an hour per company.

## Importing a register from another payroll system

If pay is calculated in an outside payroll system, import its monthly register instead of entering
the run by hand. Go to **Payroll → Import from your payroll system**.

1. **Upload** the register as CSV or Excel (`.xlsx`, first worksheet only). The file is read in the
   browser. One row per employee, with a header row. The importer reads the whole amount,
   including scientific notation (`1.2E+4` is AED 12,000.00), and rounds to fils once. Correct
   any cells containing broken exponents, partial numbers or invalid grouping before importing: the app names
   the row and column of each. Unpaid leave is counted in whole days, so `0.5` is refused the same way.
2. **Map the columns.** Headers are matched automatically. You can change the mapping and save it
   as a **preset** for the company, for example one per payroll provider. Presets are stored
   encrypted with the payroll settings. No provider formats are built in; "Detect from headers" is
   the generic preset. Dates are read in the order one of them proves (the 25th is no month) for the whole file; when none
   does, choose it before checking. The order a preset was saved with is only said.

   | Field | Notes |
   | ----- | ----- |
   | Employee | Of several records of one person, hired again after leaving, the one employed in the month (or in the row's period) is meant. Matched in this order: labour card / personal number (leading zeros ignored), Emirates ID, IBAN; the exact name only when the row has none of these. A match is never a guess: an identifier or name shared by two employees is `ambiguous`, identifiers pointing at different employees are `conflicting_ids`, and a row whose identifiers match nobody is a new employee even if the name exists. An `employee_id` field (our id) is accepted through the API. |
   | Basic, housing, transport, other allowances | The fixed pay as paid this month. It is already pro rata and net of unpaid leave, so it is not pro-rated again. The line keeps the contract's monthly pay beside it, for leave encashed, the leave provision and the minimum wage. |
   | Overtime | Overtime, bonus, commission and other variable pay. |
   | Deductions | Positive or negative in the file; always stored as a deduction. |
   | Net pay | Optional. Checked against `fixed + overtime − deductions` (±0.01). |
   | Employer costs | Optional, for example pension contributions on top of pay. |
   | Period start and end, unpaid leave days | Optional. By default, the employee's days in the month. |
   | Nationality, joining date, routing code, designation | Used only to create new employees. |
   | Monthly pay in the contract | Only for a new employee who was not paid the whole month (a part-month period or unpaid leave days): the row's amounts are what was paid, so the contractual monthly gross is asked for (`employee.monthly_gross`) and split in the row's proportions. For a full month the row's amounts are the contract. |

3. **Check** (dry run). Each row shows how the employee was matched, its gross and net, and any
   problems:
   - `net_mismatch`;
   - `exceeds_pay`;
   - `outside_month`;
   - `duplicate` (the same employee twice);
   - `not_active` (the employee has no employment in the month: for someone hired again without a record yet, type the new
     joining date and the row makes a new employee), `settled` (an approved final settlement paid the service out before the
     period ends) and `outside_employment` (the period
     starts before joining or ends after leaving);
   - the validation errors for an employee who has to be created, for example an invalid IBAN or a
     missing labour card number or bank routing code. These details are required for WPS.

   Missing employee details can be typed in next to the row and checked again.
4. **Import.** Employees who are not on the books yet are created only if you tick "Add the new
   employees". The result is a **draft pay run** marked *Imported* (`source: "imported"`). Approve
   it, create the WPS file and mark it as paid exactly as for any other run. The ledger postings are
   the same, including the gratuity provision of part-time and short temporary staff ([below](#part-time-and-temporary-work)).

Checking the register returns `expected_run` with the month, draft ID and revision. With no draft, the ID
and revision are null. Repeat that object on import. A new, deleted or edited draft requires a fresh
preview (`409 run_changed`). Clients omitting it can only import into an empty month.
If the run is already approved or paid, the import is
refused (`409 run_locked`). Approving, editing or marking a run paid checks that it is still in the
state it was read in: if an import replaced the draft meanwhile, the action fails with
`409 run_changed` instead of approving the new draft unseen. Nothing is written when a row has a problem. Importing and saving presets
need the Owner or Admin role and are recorded in the audit log (`payroll.imported`,
`payroll.import_presets_saved`).

Each imported row covers that employee's attendance for the register month. Reconcile timesheets in
the external payroll system before importing. Other employees and months remain eligible for arrears.

The register's deductions and employer costs are aggregate amounts, including any external pension
contributions. Saving edits to an imported draft keeps those amounts without calculating local pension or
savings-scheme contributions on top. The aggregate alone cannot identify individual fund contributions.
At approval the service history still records when a pension replaced gratuity or a savings scheme
started. For the [alternative scheme](https://uaelegislation.gov.ae/en/legislations/2309) the provision
keeps only the gratuity earned before enrolment, valued at that date's basic wage (Cabinet Resolution
96/2023 Art. 5(3)). For example, an employee who joined on 1 January 2025 and enrolled on 1 January 2026
at AED 9,000 basic keeps AED 6,300 of gratuity even if imported pay rises to AED 10,000.

A gratuity accrual column is not imported. Fiscenvo calculates its own end-of-service provision from
the contractual basic pay (see below), and booking the provider's figure as well would double it. If
the provider's figure differs, adjust the provision with a journal. What the provider's books held before the first run here
belongs in the [opening entry](#provisions-made-before-payroll-ran-here).

## Checking salary IBANs with the bank

When the company's bank connection offers IBAN verification
([BANK-CONNECTORS.md](BANK-CONNECTORS.md#iban-verification-verify_iban)), an employee's page in **Payroll** shows
**Verify with your bank** for a UAE IBAN (owners and admins): the bank says whether the IBAN has an account and whether
its account title (often partly masked) fits the employee's name. The answer is kept sealed with the bank's reference;
the same question within 24 hours gets the stored answer. A run lists the employees whose latest check of the IBAN
the line pays found another holder or no account (`iban_warnings`), from the draft on and above **Download WPS file
(SIF)**: a warning only, the run and the file are never blocked. Salary cards of exchange houses are not IBANs and
cannot be checked this way. Deleting an employee who was never paid deletes their checks too.

## WPS salary information file (SIF)

The SIF is plain text with comma-separated fields, one `EDR` line per employee, and one `SCR` control
line last. Lines end with CRLF.

```
EDR,<person id, 14 digits>,<agent routing code, 9 digits>,<UAE IBAN or salary card>,<pay start YYYY-MM-DD>,<pay end YYYY-MM-DD>,<days in period>,<fixed income>,<variable income>,<unpaid leave days>
SCR,<employer id, 13 digits>,<employer bank routing code>,<creation date YYYY-MM-DD>,<creation time HHMM>,<salary month MMYYYY>,<EDR count>,<total salary>,AED,<employer reference>
```

- **IDs.** Person and employer IDs are left-padded with zeros to 14 and 13 digits.
- **Accounts.** WPS pays into an account at the UAE bank the routing code names, or onto an exchange house's
  salary card: an employee's `iban` is a UAE IBAN (`AE`, 23 characters) or a 14 to 16 digit card number; a foreign
  IBAN is refused (`422 iban: invalid_iban`), on the employee and again before a run goes to the bank.
- **Amounts.** Amounts have two decimals. The total is the exact sum of fixed plus variable over all
  `EDR` lines.
- **Deductions.** The SIF has no deduction field. Deductions come off the variable part first, then
  off the fixed part, so `fixed + variable` equals the net pay actually transferred.
- **File name.** The file name is `<employer id><YYMMDDHHMMSS>.SIF` and matches the `SCR` creation
  date and time (UAE time). The API returns the name and the content together, for that reason.
- **Employer reference.** If you set no reference, `NONE` is used. It cannot contain commas or line
  breaks, which would split the `SCR` record.
- **EVP records** (only with **Add EVP records** on): `EVP,<person id, 14 digits>,<agent routing code>,<housing>,
  <conveyance>,<medical>,<annual passage>,<overtime>,<all other allowances>,<leave encashment>` right after the `EDR`
  of an employee whose variable income is above 0, counted neither in the `SCR`'s record count nor in its total (the
  `EDR` holds the amount). The seven amounts add up to the `EDR`'s variable income: fixed allowances are fixed pay, so
  housing, conveyance and medical stay 0.00; the air ticket is annual passage, approved timesheets' overtime is
  overtime, encashed leave is leave encashment and the rest of the variable pay is all other allowances. Deductions
  come off them as they come off the variable income: other allowances first, then overtime, the ticket and the
  encashed leave. Which banks need the record and how they check it is bank-dependent: ask yours.
- **Archive.** Each salary file downloaded or sent through the bank is kept as it left in Files → Tax archive → Bank
  files → Payroll, linked to the run ([FILES.md](FILES.md#tax-archive)).
- **Expense claims** paid with a run ([EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md#with-a-payroll-run)) are not
  wages and stay out of the SIF and the run's net pay. The run lists them separately
  (`reimbursements`, `totals.reimbursements`). Adding, moving or removing a reimbursement changes each
  affected draft's revision. Review the revised totals before approving or replacing the draft.
  A WPS bank match covers wages only. Match separate transfers
  to their claims. Manually marking the run paid reimburses the outstanding claims and posts
  Dr 2210 Employee reimbursements payable, Cr the payment account on the payment date.

**Sources:**
- [Emirates Islamic WPS file creation guide](https://www.emiratesislamic.ae/-/media/ei/pdfs/Business-Online/Salary-and-utility-payments/EI_businessONLINE_Salary_WPS_File_Creation_User_Guide.pdf)
  (the `EVP` record after an `EDR` with variable pay, "mandatory only if variable amount is provided"; its seven
  allowance columns in that order as [HSBC's WPS notice](http://connect-content.us.hsbc.com/hsbc_pcm/onetime/15_r45_uae_wps.html)
  lists them).
- [WPS SIF validation guide (dev.to)](https://dev.to/monu180/check-a-uae-wps-salary-file-sif-in-python-before-the-bank-rejects-it-2m3b)
  and [peko.one](https://peko.one/ae/blogs/wps-payroll-and-hr/sif-file-format-uae).

**Not verified — check with your bank or exchange house (the WPS agent) before the first upload:**
- Some agents expect the `SCR` line first instead of last.
- Some ask for an extra `EVP` line after each `EDR` with variable pay (one bank's WPS file guide makes it mandatory
  then; no CBUAE source we could check does). Turn on **Add EVP records** in Payroll → Settings (`evp: true` on
  `PUT /payroll/settings`, owners and admins; off by default) only if your bank or exchange house asks for it.
- Some limit the reference field differently.
- Some reject `NONE` as a reference.

We follow the most common layout, with `SCR` last.

## End-of-service gratuity

Federal Decree-Law No. 33 of 2021, Article 51, as implemented:

- **Wage used.** The last **basic** wage. A day's wage is the monthly basic divided by 30. Article 67
  counts a month as 30 days.
- **Rate.** 21 days' wage for each of the first five years of service, and 30 days' wage for each
  further year.
- **Part-years** count pro rata: years = days of service / 365.
- **Minimum service.** Nothing is due before one year of continuous service with the employer (Art. 51(2)–(3)). The time
  in a [savings scheme](#end-of-service-savings-schemes) or insured by a pension counts towards the year, not towards the
  amount.
- **Unpaid leave** is not counted as service. Unpaid leave days come from approved and paid runs and count up to the last
  working day (the day asked for, in the estimate), by their dates where an approved timesheet dates them. Of days typed on a
  run without dates only as many count as cannot all have fallen after that day: days taken off a service need their basis.
  Joined 21 April 2025, last day 20 April 2026: unpaid 27 and 28 April leave 365 days and 7,000 on 10,000; the 6th and 7th
  leave 363 days and nothing. Once a pension or a
  savings scheme covers the employee, a day dated by a timesheet still counts when it fell before the cover, whichever run
  takes the timesheet: a scheme from January after a year's service less an unpaid December day freezes 364 days, also when
  January's run records it. Where the cover starts within the month, unpaid days typed on its run can lie on either side: the
  run is not approved without their dates (`422 lines.N.leave_days: unpaid_days_need_dates`). Record them as leave in Time,
  approve the timesheet and add it to the run. When the first day of the cover is corrected, the next approved run counts the
  service and the unpaid days before the new day, those of earlier months too; approved months stay as booked (test
  `an_enrolment_moved_takes_its_unpaid_days_along`).
- **Cap.** The total does not exceed two years' wage (Art. 51(6)). Article 1 defines the wage as the basic wage with the cash
  allowances and benefits in kind, and names the basic wage apart, which paragraphs (2) and (5) use for the amount. So the cap
  is 24 × (basic + fixed allowances): on a basic of 10,000 and allowances of 5,000 it is 360,000. The settlement, the provision
  and the report apply it alike. DIFC caps at two times the annual wage (Employment Law Art. 66(2)).
- **UAE nationals** are covered by the pension scheme instead. They are shown as "Pension" and have
  no gratuity; so are employees with a [pension](#pensions) for the time it insures them. A contract that promises both
  keeps it (`Pension.gratuity`).
- **Leavers** with an approved [final settlement](#final-settlement) are shown as settled from their last working
  day: their gratuity was paid and their provision released.

The **accounting provision** uses the same formula without the one-year minimum. It accrues from the
first day, as IAS 19 expects. Each approved pay run re-measures it at the month end. Gratuity counts on
the last basic wage, so after a pay cut the provision falls: the excess is released (Dr 2300, Cr 6310).

Approval freezes the joining, leaving and pension coverage dates used by that run. Older approvals
retain the service dates in force before the first subsequent edit. A correction in People or Payroll
affects the live entitlement estimate immediately. The next open run posts the resulting difference, also when a pension or a
savings scheme entered by mistake is taken off again: the gratuity runs on from then as if it had never been there. Approved runs keep
the provision they booked for part-time workers and at the cap; the next approved run re-measures it.
The as-of report shows the provision actually held in 2300 from approved runs through that date.

### Provisions made before payroll ran here

A company that comes with staff brings the provisions of its old books: in its opening journal, or by a
[move](MIGRATION.md#provisions-for-employees), as credits on 2300 (gratuity), 2330 (leave salary) and 2340 (air tickets). They
are provisions already made. The next approved run counts them as held, posts only the difference to what the employees have
earned, and says in one line what it took over (`taken_over`; `lines[].taken_over` per employee).

- **What counts**: what entries other than payroll's put on these accounts up to the first day of the first approved run's
  month, and a journal whose memo begins with "Opening balance" or الأرصدة الافتتاحية (a move's does) whatever its date, less what later entries took
  off again. Other journals after that day that add to a provision are left alone.
- **Never more than was earned.** Gratuity and leave are worked out in full for every employee by the runs, so the entry covers
  up to all of it; an air ticket covers what the months since the joining day have earned of the current ticket. What is left over
  is nobody's, also when no one had earned any of it yet: the approval names it once (`left_over`), later approvals do not take it
  over, and it stays on its account until you release it with a journal (Dr the
  provision, Cr 6310, 6330 or 6340).
- **Afterwards** each employee's provision is what the runs hold for them, so the final settlement empties it. A settlement
  approved before any run takes the entry over for the leaver.
- **A company whose books hold it twice**, because runs were approved before the entry was taken over, is put right by its next
  approved run, in that run's month and once. Runs approved before keep their entries. If you took the double off with a
  journal, nothing more comes off.

Joined 1 December 2021, basic 10,000, an opening entry of 34,438.36 on 31 October 2026: November costs 589.04 and 2300 holds
35,027.40; the settlement of 10 December (35,301.37) costs 273.97 and leaves 0 (test
`a_provision_brought_in_is_taken_over`).

**An employee who moves between two companies of one owner** and keeps their service (the joining date is entered as it was):
the new company's first run books all of it. Take over the provision with the balance the old company owes for it. In the new
company: before its first pay run, credit 2300 by the opening entry above; once it runs payroll, Dr the amount due from the old
company, Cr 6310, which the run's cost then meets. In the old company, when it pays no settlement: Dr 2300, Cr the amount due to
the new one.

A final settlement releases gratuity, leave and ticket provisions held on its posting date. A later
month-end payroll cannot accrue them again for that leaver. On the same day regular payroll posts
first. Previously approved pairs keep their original posting order.

- [Decree-Law 33/2021, Article 51(2)–(6)](https://uaelegislation.gov.ae/en/legislations/1541/download#page=34)
  sets the service rules, last basic wage and two-year cap.
- Part-time work and the savings schemes: see [Part-time and temporary work](#part-time-and-temporary-work) and
  [End-of-service savings schemes](#end-of-service-savings-schemes).

## Ledger postings

| Event | Debit | Credit |
| ----- | ----- | ------ |
| Run approved (month end) | 6300 Salaries (gross) | 2200 Salaries payable (net), 6300 Salaries (deductions) |
| Run paid (payment date) | 2200 Salaries payable | payment account when it was marked paid (default 1010 Bank) |
| Gratuity provision rises (month end) | 6310 End-of-service gratuity | 2300 Gratuity provision |
| Gratuity provision falls (month end) | 2300 Gratuity provision | 6310 End-of-service gratuity |
| Provisions made before payroll ran here (the approval that takes them over) | nothing: they are on 2300, 2330 and 2340, and the month's rise is posted less them | |
| Employer costs on imported runs (month end) | 6300 Salaries | 2500 Accrued expenses |
| Pension, employee's share (month end) | (in 6300 gross) | 2310 Pension contributions payable |
| Pension, employer's share (month end) | 6305 Employer pension contributions | 2310 Pension contributions payable |
| Loan or advance paid (its date) | 1460 Employee advances and loans | the cash or bank account |
| Loan instalment (month end) | (in 6300 gross) | 1460 Employee advances and loans |
| Pension share the pay cannot carry (month end); given back by a later run | 1460 Employee advances and loans; (in 6300 gross) | 2310 Pension contributions payable; 1460 |
| Final settlement (last working day) | 2300 provision held, 6310 the rest of the gratuity, 6300 leave, notice, salary and overtime, 6400 ticket | 2200 net, 1460 loans, 2500 ILOE fines, 6300 other deductions |
| Contributions the month's run booked for days after the last one (a settlement, last working day) | 2310, 2320 | 6305 (employer's share), 2200 (employee's), 6310 (savings scheme) |
| ILOE fine withheld (month end; on the cash basis the payment date) | (in 6300 gross) | 2500 Accrued expenses |
| Leave salary provision rises (month end) | 6330 Leave salary | 2330 Leave salary provision |
| Air ticket accrual (month end) | 6340 Air tickets | 2340 Air ticket provision |
| Leave encashed, ticket paid (month end) | 2330, 2340 (or 6330, 6340 where not provided) | (in 2200 net) |
| Savings-scheme contributions (month end) | 6310 End-of-service gratuity | 2320 End-of-service scheme contributions payable |
| Salary returned by the bank (its date) | the bank account | 2200 Salaries payable (owed again) |
| Returned salary paid again (its date) | 2200 Salaries payable | the bank account |

These are the accrual-basis postings. On the cash basis a paid run books only 6300 Salaries (net pay)
against the payment account on the payment date; unpaid runs and the gratuity provision post nothing.
Employer costs stay at the month end on both bases, as payroll does not record their payment. Pension
contributions are a cost (6305) when a bank line pays 2310; a returned salary reduces 6300 until paid again.
1460, 2310, 2320, 2330, 2340, 6305, 6330 and 6340 are [accounts reserved for a role](LEDGER.md#accounts-reserved-for-a-role): where the company's
own account already held one of these codes, payroll books to the role account on the code the chart shows next to
it (a run with pensions, instalments, scheme contributions or leave and ticket provisions, or a loan, is refused with
`409 no_free_code` when none of the ten is free).

Deductions reduce the salary cost. Payroll postings are monthly totals, never per employee. They are in
the books (ledger reports, statements, Corporate Tax, the FAF, management packs) of owners and admins
(also with their payroll area restricted: they approve returns) and of accountants and viewers an owner
or admin granted payroll totals; for everyone else those figures leave salaries out. With one or two employees the totals can reveal a
person's salary, so the grant is never automatic.

## API

All routes require Owner or Admin.

| Method | Path | Body / result |
| ------ | ---- | ------------- |
| GET, PUT | `/api/companies/:cid/payroll/settings` | `{ employer_id, routing_code, reference?, evp?, payment_account?, import_presets? }` (PUT keeps the presets; `evp`: write EVP records in the SIF, default `false`) |
| PUT | `/api/companies/:cid/payroll/import-presets` | `{ presets: [{ name, columns: { field: header }, date_format }] }`, at most 20 |
| POST | `/api/companies/:cid/payroll/import` | `{ month: "YYYY-MM", rows: [{ person_id?, emirates_id?, iban?, name?, employee_id?, basic, housing, transport, other_allowances, overtime, deductions, net?, employer_costs?, leave_days?, start?, end?, nationality?, joining_date?, routing_code?, designation?, monthly_gross? }], dry_run?, create_unknown?, expected_run? }`. Dry run → report `{ rows: [{ row, match, errors }], problems, new_employees, existing_run, expected_run: { month, id, updated_at }, replaces_draft, totals }`. Import → `201 { run, new_employees, replaced }`; `422` with the report when any row has a problem; `409 run_locked` |
| GET, POST | `/api/companies/:cid/employees` | Employee: `name, person_id, nationality, joining_date, end_date?, routing_code, iban, basic, housing, transport, other_allowances, emirates_id?, designation?, department?, notes?, off_payroll?` (`422 person_id \| emirates_id: taken` when a current employee has it; with `off_payroll: true` the pay and bank details are optional; read only: `payroll_ready`, `fixed_monthly` (today's), `coming_pay: { from, fixed_monthly }`, `next_pay_from`, `updated_at`, `pay_before: [{ from?, basic, housing, transport, other_allowances }]`) |
| GET, PUT, DELETE | `/api/companies/:cid/employees/:id` | PUT: also `pay_from` (`YYYY-MM-DD`, the first day of a changed pay; left out, `next_pay_from`; `422 pay_from: invalid_date`) and `updated_at` of the version read: `409 employee_changed` when the person changed since, here or in People (left out, the last write wins). `409 employee_settled` when the dates put service after an approved final settlement. DELETE: `409 employee_has_payroll` once the person was paid, `409 employee_has_attendance` with shifts or leave |
| GET, POST | `/api/companies/:cid/employees/:id/iban-check` | GET `{ iban, available, sandbox, provider, last }`; POST asks the bank about the salary IBAN with the employee's name → `IbanCheck` (`cached: true` within 24 hours; tokens need `full`; `409 iban_not_verifiable \| bank_not_supported`, `bank_*` errors). Shapes in [SUPPLIERS.md](SUPPLIERS.md#api); a run's `GET` adds `iban_warnings: [{ employee_id, result, valid }]` |
| GET, POST | `/api/companies/:cid/payroll/runs` | POST `{ month: "YYYY-MM" }` → run (`409 run_exists`, `409 no_employees`, `409 payroll_details_missing` naming who has no pay, `409 all_settled` when final settlements ended everybody's service; those `off_payroll` are left out). A draft regular run's `GET` has `left_out: [{ employee_id, name, last_day }]` and `outdated: [{ employee_id, name, why: added \| left \| coverage \| arrears \| pay \| loan \| loan_amount, amount? }]` (`amount`: the instalment due, of the last two) |
| GET, PUT, DELETE | `/api/companies/:cid/payroll/runs/:id` | PUT `{ updated_at?, lines: [{ employee_id, variable, deductions, leave_days }], preview? }` (drafts only; `409 run_changed` when changed meanwhile; `preview: true` answers the run as it would be and saves nothing). `DELETE ?updated_at=` (a draft; `409 run_changed` when changed since that version) |
| POST | `/api/companies/:cid/payroll/runs/:id/redraft` | `{ updated_at? }`: makes a regular draft again from the staff of now, keeping what was typed → the run; `409 not_draft \| settlement_run \| imported_run \| run_changed \| payroll_details_missing`, `422 lines.N.leave_days: out_of_range`, `422 lines.N.deductions: exceeds_pay` |
| POST | `/api/companies/:cid/payroll/runs/:id/reopen` | `{ reason, updated_at?, confirm? }`, approved → draft ([Taking a run back](#taking-a-run-back)); `409 not_approved \| run_paid \| paid_by_bank \| run_with_bank \| later_run \| period_locked \| ct_return_approved \| file_downloaded \| hired_again \| run_changed \| bank_file_busy`; tokens need `full`. An approved run's `GET` has `later_run` and `payable_from`, every run's `taken_back` |
| POST, DELETE | `/api/companies/:cid/payroll/runs/:id/paid` | POST `{ date }`, approved → paid; DELETE takes back a payment marked by hand, paid → approved (`409 not_paid \| paid_by_bank \| salary_returned \| period_locked \| ct_return_approved`); tokens need `full` |
| POST | `/api/companies/:cid/payroll/runs/:id/bank-details` | `{ updated_at }`: an approved run, nothing of it paid or with the bank, takes its employees' routing codes, IBANs and labour card numbers of today → the run; `409 not_approved \| details_with_bank \| run_changed \| bank_file_busy`, `422 lines.N.iban \| routing_code \| person_id: invalid`; tokens need `full`. An approved run's `GET` lists who has other details now: `details_changed: [employee_id]` |
| GET | `/api/companies/:cid/payroll/runs/:id/sif` | `{ name, content }` (approved or paid; `409 payroll_settings_missing`). The first download is recorded on the run (`sif_at`), which gives it a new `updated_at`: read the run again before the next change |
| POST | `/api/companies/:cid/payroll/runs/:id/attendance` | `{ updated_at?, employee_ids, remove? }`: adds (or takes out) approved attendance timesheets' suggestions on a draft run; a draft run's `GET` lists them as `attendance: [{ employee_id, suggested, changed }]` (`changed`: the line does not have these figures) |
| GET | `/api/companies/:cid/payroll/gratuity?as_of=YYYY-MM-DD` | per-employee years, entitlement and provision; `pension` (the scheme) and `settlement_id` (settled) |
| PUT | `/api/companies/:cid/payroll/runs/:id` | also `lines[].deduction_items: [{ kind, amount, loan_id?, note? }]` (every typed deduction; without it `deductions` is one `other` deduction) |
| POST | `/api/companies/:cid/payroll/runs/:id/approve` | `{ updated_at, minimum_wage_override? }`. Send the exact `updated_at` returned with the reviewed draft. Missing revision gives `422` and stale revision gives `409 run_changed`; answers the run with `warnings: [{ code: under_85 \| run_under_85, employee_id? }]`; `422 lines.N: below_emirati_minimum_wage`, `422 lines.N.deductions: exceeds_legal_limit`, `422 lines.N.leave_days: unpaid_days_need_dates`, `422 lines.N.deduction_items.K.loan_id: consent_required`, `…amount: exceeds_balance`; `409 salary_paid_by_run \| salary_paid_by_settlement` (a leaver's last month paid twice), `409 settlement_changed` (what a draft settlement was worked out from changed), `409 attendance_changed` (the figures of a line's timesheets did), `409 same_person` (two lines pay one person for the same days), `409 draft_outdated` (who is employed, or how they are insured, changed since the draft was made), `422 lines.N.leave_days: taken_by_later_run` |
| GET | `/api/companies/:cid/payroll/runs/:id/pension` | CSV of the run's pension contributions by scheme |
| GET, POST | `/api/companies/:cid/payroll/loans?employee_id=` | Loan: `{ employee_id, kind: loan \| advance, date, amount, instalment, start_month: "YYYY-MM", paid_from?, consent_file?, note? }` → with `balance`, `recovered`, `recoveries` |
| GET, PUT, DELETE | `/api/companies/:cid/payroll/loans/:id` | `409 loan_recovered`, `409 loan_in_run`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/api/companies/:cid/payroll/settlements` | `{ employee_id, last_day, reason, notice_days?, notice_by_worker?, leave_days?, ticket?, salary_days?, without_timesheets?, known_on?, deductions?: [{ kind, amount, note? }] }` (`known_on`: for a death, the day the employer learned of it, from the last day to today) → `201` draft run with `settlement`; `409 settlement_exists`; `409 unpaid_days_in_draft`, `409 timesheet_in_draft`, `409 salary_paid_by_run` (the month's approved run counted those days, which the message names; both at approval too); `422 salary_days: exceeds_days_worked` (more than its approved timesheet); `422 known_on: invalid_date \| out_of_range`; `422 deductions: exceeds_pay \| exceeds_legal_limit` |
| GET | `/api/companies/:cid/payroll/runs/:id/statement` | the settlement statement PDF (`409 not_settlement`) |
| GET | `/api/companies/:cid/payroll/wps-compliance?year=YYYY` | `{ months: [{ month, due_on, employees, missing, missing_amount, run_id, status, paid_on, late_days, overdue_days, outstanding, under_85, wps_ratio, ministry? }], settlements: [{ run_id, employee_id, name, last_day, due_on, status, paid_on, outstanding, late_days, overdue_days }], ministry_checked_at? }` (`outstanding`: what an approved run has not paid yet, returned salaries included) |
| GET | `/api/companies/:cid/payroll/bank` | `{ settings: { connection?, account?, registration_number?, emirates_id? }, connections: [{ id, provider, name, sandbox, features, accounts: [{ id, name, currency }] }], features, sandbox?, error?, wps_status?: { checked_at, months: [{ month, status, date? }] }, wage_check?: { checked_at, items: [{ kind: missing \| extra \| wage, … }] } }`; `features` lists what the chosen connection offers of `payroll_files`, `wps_status`, `wage_verification` |
| PUT | `/api/companies/:cid/payroll/bank/settings` | `{ connection: id \| null, account?, registration_number?, emirates_id? }` → as `GET`; `422 connection: invalid \| not_supported`, `account: invalid \| other_currency`, `registration_number`, `emirates_id: invalid`; tokens need `full` |
| POST | `/api/companies/:cid/payroll/bank/wps-status`, `/api/companies/:cid/payroll/bank/employees` | asks the bank for the ministry's WPS status or worker list → as `GET`; `409 bank_not_configured`, `409 not_supported`, `bank_*` errors ([BANK-CONNECTORS.md](BANK-CONNECTORS.md#protocol-v1)); `429` after 20 an hour; tokens need `full` |
| POST | `/api/companies/:cid/payroll/runs/:id/bank/submit` | `{ mode: sandbox \| live, value_date?, file_id?, connection?, account? }` (`file_id`: the `unknown` file the confirmation sends again, required to send one again; `connection`, `account`: the connection and account a new file's confirmation named; any of them changed meanwhile, or a new file confirmed while the run has an `unknown` one: `409 bank_file_changed`, nothing sent) → the file `{ id, status, reference?, code?, sandbox, provider, account, value_date, by, sent_at, checked_at?, records: [{ row, status, code?, employee_id?, name? }] }`; a run with a file not rejected gets it back (an `unknown` one: the bank is asked, and it goes again under its key only after `not_found`, else `409 bank_file_unconfirmed`); `409 not_approved`, `409 bank_not_configured`, `409 not_supported`, `409 bank_mode_changed`, `409 bank_file_busy`, `409 nothing_to_pay`, `409 payroll_settings_missing`, `409 pays_too_early`, `422 value_date: out_of_range`, `422 lines.N.iban: invalid_iban`; tokens need `full` |
| POST | `/api/companies/:cid/payroll/runs/:id/bank/status` | asks the bank about the run's file when it is not final → the file (with `error` when the bank did not answer); tokens need `full` |
| GET, POST | `/api/companies/:cid/people/:id/certificates` | POST `{ kind: experience \| salary, addressee?, request_id? }` → PDF; GET → `[{ id, kind, status: requested \| issued \| rejected, number, addressee, note, requested_at, issued_at, issued_by, downloadable }]`; Payroll and People access; `409 no_settlement`, `409 employee_left`, `409 not_requested` |
| POST | `/api/companies/:cid/people/:id/certificates/:cert/reject` | `{ note? }`: refuses an employee's request (`409 not_requested`) |
| GET | `/api/companies/:cid/payroll/runs/:id/payslips/:employee_id` | the salary slip PDF (approved or paid runs; `404` for a draft) |
| POST | `/api/companies/:cid/payroll/runs/:id/payslips/send` | emails each employee an encrypted link to their slip → `{ sent, skipped: [{ employee_id, name }] }`; `409 not_approved`, `409 email_disabled`, `429` after 10 sends an hour; tokens need `full` |
| GET | `/api/companies/:cid/payroll/runs/:id/scheme-contributions` | CSV of the run's savings-scheme contributions |

Runs carry `kind` (`regular` or `settlement`), `taken_over` and `left_over` (`{ gratuity?, leave?, ticket? }`: provisions made
before payroll ran here), `due_on`, `late_days`, `under_85`, `wps_ratio` (percent, a string), `left_unpaid` (an approved
or paid regular run) or `arrears` (a draft: what can be added, `[{ employee_id, name, month, amount }]`), the
`pension_*` totals, `settlement`, `minimum_wage_override`, `bank_line`, `returns` and `bank_file` (the latest file sent
to the bank, as above); their lines `leave_encashment {
days, amount }`, `air_ticket`, `provision { leave_days, leave, ticket }` (measured at approval), `scheme { scheme,
from, rate, salary, amount }`, `pension_carried`, `attendance { …, overpaid, overpaid_days, unrecovered, unpaid_on, insured_days }` (the
dates of the unpaid days; those of them that are sick leave), `allowances` (`[housing, transport, other]` of the fixed pay), `pay_parts` (the pays of a line whose pay changed within
it, each with its first day), `taken_over { gratuity, leave, ticket }`,
`hours_ratio`, `temporary` and `arrears: [{ month, amount, start, end, pension?, scheme? }]` (part of `variable`, with the
contributions of those days); `settlement` also `overtime`, `without_timesheets`, `unrecovered`, `without_consent`, `pension_owed`, `unpaid_on`, `half_pay_on` and `known_on`; `PUT …/runs/:id` takes `lines[].leave_encashment_days`,
`lines[].air_ticket` and `lines[].arrears: ["YYYY-MM"]` (months the draft offers, their wages included in `variable`; else
`422 lines.N.arrears: invalid`). Employees carry `hours_per_week`, `eos { scheme: dews | savings, from, basic? }`, `air_ticket
{ amount, every_months }` and (read only) `iloe { category, monthly_premium }`; payroll settings `full_time_hours` and
`leave_salary_basis` (`basic` or `gross`); the gratuity report `hours_ratio`, `temporary`, `scheme`,
`scheme_contributions`, `leave_days`, `leave_provision`, `ticket_provision` and their totals. Employees carry `pension:
{ scheme: gpssa | adpf | gcc, registered_on, number?, country?, employee_rate?, employer_rate?, government_rate?,
salary?, components?, gratuity? }`. Payroll settings carry `minimum_wage_basis` (`basic` or `gross`).

Assistant and MCP tools (Owner or Admin only):
- `list_employees`;
- `get_payroll_summary` (with a month, the run as `GET /payroll/runs/:id` has it: of a draft also `outdated` and `problems`);
- `create_payroll_run`;
- `approve_payroll_run` (critical, needs confirmation and the reviewed draft’s `updated_at` from `get_payroll_summary` or `create_payroll_run`);
- `get_gratuity_estimate` (of one employee, the totals are that one's);
- `get_final_settlement`;
- `create_final_settlement` (critical, needs confirmation; takes the last working day, reason, notice, leave days, ticket,
  `salary_days` and `without_timesheets` as the form does; the confirmation states them, and a value that cannot be read is
  refused, never taken as 0).

## Not verified

- Through the bank: the meaning of each status word the ministry reports (only `paid` is shown as good, anything else
  as a warning); whether a bank passes the registered wage on with the worker list (without it there is no `wage`
  item); which employer Emirates ID the ministry expects for a company (the owner's or the authorised signatory's):
  ask the bank.

- The GCC cap at the UAE employer's 15%: GPSSA's notice of 2022 gave 12.5% for private employers and 15% for government
  entities, before Decree-Law 57/2023. Ask GPSSA which applies now; the rates are typed per employee.
- Whether the ADPF minimum of AED 6,000 (Law 18/2023, Art. 1) was changed since by its Board.
- Day 11 of Annex 1 (Ministerial Resolution 340/2026): whether a first delay is fined, or only a repeat.
- No legal text was found that GCC nationals insured by their home scheme earn no gratuity: that is the default,
  and `Pension.gratuity` keeps it.
- Whether MOHRE's AED 6,000 minimum is the basic or the total salary (a setting).
- The Corporate Tax adjustment for pension contributions accrued and not paid at the year end is not fed from
  payroll: no rule making unpaid GPSSA contributions non-deductible was found (the 15% limit is for private
  pension funds); the manual `pension_excess` add-back stays.
