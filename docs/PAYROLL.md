# Payroll and WPS

Payroll covers employees, monthly pay runs, the WPS salary information file (SIF), end-of-service
gratuity, pension contributions of UAE and GCC nationals, loans and salary advances, final settlements with
the experience certificate, and the WPS payday calendar. Salaries are sensitive: every page, API route and
assistant tool requires the **Owner** or
**Admin** role. Accountants and viewers cannot see employees or pay. An owner or admin can give an
accountant or a viewer the payroll totals in their books (Team → Access, payroll **Totals only**; see
[SECURITY-MODEL.md → Access per area](SECURITY-MODEL.md#access-per-area)); the pages below stay closed to them.

Employees, pay runs and the employer WPS settings are encrypted with the company key, like all other
business records, and re-encrypted on key rotation.

The same employee record carries the HR profile kept in **People** ([PEOPLE.md](PEOPLE.md)): manager,
contract, documents (the department is a person field both edit). People never shows the pay and Payroll
never shows the HR profile. Someone People added before their pay was known shows **Pay details missing**;
a run for a month they are employed in is refused (`409 payroll_details_missing`) until their pay, labour card number and bank details are
added here, and a register import refuses their row (`employee: payroll_details_missing`). People's
offboarding links to the [final settlement](#final-settlement) for the last working day
(`?tab=runs&settle=<employee>&last_day=`).

## Pay runs

1. **Create** a run for a salary month. It includes everyone employed in that month (joining date
   on or before the month end, no end date or an end date on or after the month start).
2. **Edit the draft**: variable pay (overtime, bonus, commission), [typed deductions](#deductions) and
   unpaid leave days per employee. The month's [pension contributions](#pensions) and the [loan
   instalments](#loans-and-advances) due are on the lines already.
   - Fixed pay (basic plus fixed allowances) is paid pro rata to the calendar days of the month for
     joiners, leavers and unpaid leave: `fixed × (days employed − unpaid leave days) / days in month`.
   - Net pay is `fixed paid + variable − deductions` (the employee's pension share included) and cannot be
     negative.
3. **Approve**: the run is locked and booked in the ledger. The WPS file can now be created. Approval checks
   the deductions against the Labour Law's limits, the loan instalments against their loans and the
   [minimum wage for UAE nationals](#minimum-wage-for-uae-nationals); it warns about workers the
   [WPS 85% rule](#wps-payday-and-the-85-rule) may count as unpaid.
4. **Mark as paid** with the payment date, or match the WPS transfer on the bank statement to the run
   ([BANK.md](BANK.md#payroll-runs-and-returned-salaries)).

Only draft runs can be edited or deleted. Employees who appear in a run, or who have attendance or leave
records, cannot be deleted; set their last working day instead.

**Attendance.** A draft run lists what each employee's approved attendance timesheets suggest: overtime
pay (variable pay), unpaid leave and absence (unpaid leave days, in the WPS file) and half-pay sick days
(deductions). An admin adds them per employee with **Add to the run**; nothing is added silently, applying
again never counts twice, and **Take out** reverses them. Rules and legal sources:
[ATTENDANCE.md → Payroll](ATTENDANCE.md#payroll). A run changed by someone else since it was opened (edited, approved, paid or
replaced by an import) is not saved, approved or deleted: `409 run_changed`, reload it.

**Closed periods.** Approval books salaries, employer costs and the gratuity provision at the month end,
and the payment on its date. A run for a month that ends in a closed period (a filed VAT period, or on
or before the date the books are closed up to, [LEDGER.md → Closing the books](LEDGER.md#closing-the-books))
cannot be created, imported or approved, and a run cannot be marked paid on a date in a closed period
(`409 period_locked`).

## Deductions

Each deduction of a line has a type (`deduction_items`): a **loan** or **advance** instalment (it names its
loan), **absence** (pay not earned), a **penalty**, **overpaid wages**, **damage**, an **unemployment
insurance (ILOE) fine** or **other**, with an amount and a note. The line's `deductions` is their total with the
employee's pension share and attendance's half-pay sick days. Lines of runs approved before deductions had
types keep their total only, posted as before.

Federal Decree-Law No. 33 of 2021, Art. 25, checked at approval (`422 lines.N.deductions: exceeds_legal_limit`):

| Limit | Rule |
| ----- | ---- |
| All deductions together | at most 50% of the wage (Art. 25(2)); the pension share counts (Art. 25(1)(c)) |
| Overpaid wages | at most 20% (Art. 25(1)(b)) |
| Penalties | at most 5% (Art. 25(1)(f)) |
| Damage | at most five days' wage a month (Art. 25(1)(h)) |

The wage is the line's gross pay less absence and half-pay sick days, which are pay not earned rather than
deductions: 50.00% passes, 50.01% does not. A final settlement is not limited this way: what the worker owes
comes off the end-of-service benefits (Art. 51(7); Executive Regulation, Cabinet Resolution No. 1 of 2022,
Art. 29).

Postings: the pension share is owed to the fund (2310), loan and advance instalments repay 1460; absence,
penalties and the other deductions reduce the salary cost (6300) as before.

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
  is left in full.
- A loan an approved run recovered from keeps its terms (`409 loan_recovered`); its consent and note stay
  editable. A loan any run takes instalments of cannot be deleted (`409 loan_in_run`), nor an employee with
  loans (`409 employee_has_loans`). Dates in closed periods are refused (`409 period_locked`).
- The 85% WPS rule reads as capping deductions at about 15% of the wage: the run warns at that level
  (`under_85_lawful`, see below).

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
| ADPF (Abu Dhabi), first registered from 1 Dec 2023 | 11% | 15% | – | up to AED 100,000 |
| ADPF, members before | 5% | 15% | – | up to AED 150,000 |
| GCC national's home scheme | entered | entered, at most 15% (what the employer bears for a UAE national); the employee pays the excess | – | as entered |

- **Contribution salary**: the salary registered with the fund (set from the January salary each year,
  Decree-Law 57/2023 Art. 10(2)), or the fixed pay components chosen (all by default), raised to the floor and
  capped. Joiners and leavers pay for their days in the month, and nothing is due before the day first
  insured; unpaid leave does not reduce it.
- **Rates** can be overridden per employee (the Cabinet may change them).
- Example: an Emirati first insured in 2024 with a contribution salary of AED 10,000: AED 1,100 deducted,
  AED 1,250 booked as the employer's cost, AED 250 paid by the government (shown, not booked).
- **Gratuity**: a pension replaces it. Service for gratuity ends the day before the later of the joining day and
  the day first insured, so the provision does not grow while insured (`Pension.gratuity` keeps it accruing
  when the employer decides otherwise). The books count it so from the first approved run that records the
  pension: months booked before keep their provision, and that run releases what accrued since the day first
  insured, so a pension recorded late never moves a closed period. UAE nationals without a pension record keep
  no gratuity, as before.
- **Postings**: Dr 6300 gross, Cr 2200 net, Cr 2310 Pension contributions payable (employee's share); Dr 6305
  Employer pension contributions, Cr 2310 (employer's share). The payment to the fund is a bank line categorised
  to 2310. On the cash basis contributions are a cost when 2310 is paid (to 6305, both shares).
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
in Attendance; required when the company keeps no leave there, `422 leave_days: required`), the return ticket, unpaid days worked in the final month (only if no regular run pays them) and
other amounts the worker owes. Federal Decree-Law No. 33 of 2021:

| Item | Rule |
| ---- | ---- |
| Gratuity | Art. 51 on the last basic wage, with the one-year minimum; nothing for UAE nationals or the time a pension insured the worker |
| Unused annual leave | days × basic / 30 (Art. 29(9); Executive Regulation Art. 19) |
| Pay in lieu of notice | days × full monthly wage / 30 (Art. 43), paid by the employer or deducted when the worker did not serve it; none after an Art. 44 dismissal (`422 notice_days: not_due`) |
| Return ticket | as entered, unless the worker caused the termination: refused after an Art. 44 dismissal (`422 ticket: not_due`, Art. 13(12)) |
| Deductions | outstanding consented loans and advances in full, plus what is entered (Art. 51(7)) |
| Due date | the last working day + 14 days (Art. 53), shown, in the bell and emailed 3 days before |

Example: joined 1 Jan 2021, basic AED 10,000, fixed pay AED 15,000, 12 unused leave days, last day 31 Dec 2026,
30 days' notice paid by the employer, an AED 3,000 advance outstanding: net = Art. 51 gratuity + 4,000 + 15,000 −
3,000, due 14 Jan 2027.

- One settlement per employee (`409 settlement_exists`); a draft is changed by deleting it and creating it again
  (`409 settlement_run`). Approval sets the employee's end date to the last day if it is empty (a different one
  is refused: `422 last_day: end_date_differs`).
- In the SIF the entitlements are variable pay, the salary days fixed pay; the file has one EDR line.
- **Postings** on the last working day: Dr 2300 what the provision held for the employee, Dr (or Cr) 6310 the
  difference with the gratuity owed, Dr 6300 leave, notice and salary pay, Dr 6400 the ticket, Cr 1460 the loans
  recovered, Cr 6300 other deductions, Cr 2200 the net. The employee's provision is then 0 and stays so. On the
  cash basis the costs post on the payment date.
- **Statement**: `GET /payroll/runs/:id/statement` is a bilingual PDF with every amount and a line for the
  employee's signature.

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

## WPS payday and the 85% rule

Ministerial Resolution No. 340 of 2026 on the Wage Protection System (in force from 1 June 2026): a month's
wages are due on the 1st of the next month without a grace period, and a worker transferred less than 85% of the
wage due counts as unpaid.

- Every run shows `due_on` (the 1st of the next month; a settlement's Art. 53 date) and, once paid,
  `late_days` (paid on 3 Dec for November: 2).
- `under_85`: workers whose transfer is below 85% of the wage due even when the pension share and consented
  loan instalments are left out; `under_85_lawful`: below it only when they count. Readings of how lawful
  deductions count differ, so both are shown, and the approval answer lists them as `warnings`.
- **Bell**: owners and admins who reach payroll see wages due within 3 days, or late, while the month's regular run
  is not paid (once the company runs payroll here, for months with someone employed), and final settlements due
  within 3 days or late.
- **Email**: the hourly housekeeping emails owners and admins three days before payday and on payday while the
  month's run is not paid (companies that ran payroll in the last three months), and once for each settlement 3
  days before its due date. It holds no company key: the email is built from the runs' plaintext month, kind,
  status and due date and names no one and no amount; each stage is sent once (`payroll_reminders`).
- **WPS calendar** (`GET /payroll/wps-compliance?year=`): per month the due date, the run's status, payment date,
  days late or overdue and the workers below 85%; the year's settlements likewise. Months before the first
  regular run are not counted as overdue.

## Importing a register from another payroll system

If pay is calculated in an outside payroll system, import its monthly register instead of entering
the run by hand. Go to **Payroll → Import from your payroll system**.

1. **Upload** the register as CSV or Excel (`.xlsx`, first worksheet only). The file is read in the
   browser. One row per employee, with a header row.
2. **Map the columns.** Headers are matched automatically. You can change the mapping and save it
   as a **preset** for the company, for example one per payroll provider. Presets are stored
   encrypted with the payroll settings. No provider formats are built in; "Detect from headers" is
   the generic preset.

   | Field | Notes |
   | ----- | ----- |
   | Employee | Matched in this order: labour card / personal number (leading zeros ignored), Emirates ID, IBAN; the exact name only when the row has none of these. A match is never a guess: an identifier or name shared by two employees is `ambiguous`, identifiers pointing at different employees are `conflicting_ids`, and a row whose identifiers match nobody is a new employee even if the name exists. An `employee_id` field (our id) is accepted through the API. |
   | Basic, housing, transport, other allowances | The fixed pay as paid this month. It is already pro rata and net of unpaid leave, so it is not pro-rated again. |
   | Overtime | Overtime, bonus, commission and other variable pay. |
   | Deductions | Positive or negative in the file; always stored as a deduction. |
   | Net pay | Optional. Checked against `fixed + overtime − deductions` (±0.01). |
   | Employer costs | Optional, for example pension contributions on top of pay. |
   | Period start and end, unpaid leave days | Optional. By default, the employee's days in the month. |
   | Nationality, joining date, routing code, designation | Used only to create new employees. |
   | Monthly pay in the contract | Only for a new employee who did not work the whole month: the row's amounts are pro rata, so the contractual monthly gross is asked for (`employee.monthly_gross`) and split in the row's proportions. For a full month the row's amounts are the contract. |

3. **Check** (dry run). Each row shows how the employee was matched, its gross and net, and any
   problems:
   - `net_mismatch`;
   - `exceeds_pay`;
   - `outside_month`;
   - `duplicate` (the same employee twice);
   - `not_active` (the employee has no employment in the month) and `outside_employment` (the period
     starts before joining or ends after leaving);
   - the validation errors for an employee who has to be created, for example an invalid IBAN or a
     missing labour card number or bank routing code. These details are required for WPS.

   Missing employee details can be typed in next to the row and checked again.
4. **Import.** Employees who are not on the books yet are created only if you tick "Add the new
   employees". The result is a **draft pay run** marked *Imported* (`source: "imported"`). Approve
   it, create the WPS file and mark it as paid exactly as for any other run. The ledger postings are
   the same.

Re-importing a month replaces its draft run. If the run is already approved or paid, the import is
refused (`409 run_locked`). Approving, editing or marking a run paid checks that it is still in the
state it was read in: if an import replaced the draft meanwhile, the action fails with
`409 run_changed` instead of approving the new draft unseen. Nothing is written when a row has a problem. Importing and saving presets
need the Owner or Admin role and are recorded in the audit log (`payroll.imported`,
`payroll.import_presets_saved`).

A gratuity accrual column is not imported. Fiscenvo calculates its own end-of-service provision from
the contractual basic pay (see below), and booking the provider's figure as well would double it. If
the provider's figure differs, adjust the provision with a journal.

## WPS salary information file (SIF)

The SIF is plain text with comma-separated fields, one `EDR` line per employee, and one `SCR` control
line last. Lines end with CRLF.

```
EDR,<person id, 14 digits>,<agent routing code, 9 digits>,<IBAN or salary card>,<pay start YYYY-MM-DD>,<pay end YYYY-MM-DD>,<days in period>,<fixed income>,<variable income>,<unpaid leave days>
SCR,<employer id, 13 digits>,<employer bank routing code>,<creation date YYYY-MM-DD>,<creation time HHMM>,<salary month MMYYYY>,<EDR count>,<total salary>,AED,<employer reference>
```

- **IDs.** Person and employer IDs are left-padded with zeros to 14 and 13 digits.
- **Amounts.** Amounts have two decimals. The total is the exact sum of fixed plus variable over all
  `EDR` lines.
- **Deductions.** The SIF has no deduction field. Deductions come off the variable part first, then
  off the fixed part, so `fixed + variable` equals the net pay actually transferred.
- **File name.** The file name is `<employer id><YYMMDDHHMMSS>.SIF` and matches the `SCR` creation
  date and time (UAE time). The API returns the name and the content together, for that reason.
- **Employer reference.** If you set no reference, `NONE` is used. It cannot contain commas or line
  breaks, which would split the `SCR` record.
- **Expense claims** paid with a run ([EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md#with-a-payroll-run)) are not
  wages and stay out of the SIF and the run's net pay. The run lists them separately
  (`reimbursements`, `totals.reimbursements`); marking the run paid marks them reimbursed and posts
  Dr 2210 Employee reimbursements payable, Cr the payment account on the payment date.

**Sources:**
- [Mashreq WPS file format](https://netbanking.mashreqbank.com/B001/WPS_File_Format_eng.html), via
  search results; the page could not be fetched directly.
- [Emirates Islamic WPS file creation guide](https://www.emiratesislamic.ae/-/media/ei/pdfs/Business-Online/Salary-and-utility-payments/EI_businessONLINE_Salary_WPS_File_Creation_User_Guide.pdf).
- [WPS SIF validation guide (dev.to)](https://dev.to/monu180/check-a-uae-wps-salary-file-sif-in-python-before-the-bank-rejects-it-2m3b)
  and [peko.one](https://peko.one/ae/blogs/wps-payroll-and-hr/sif-file-format-uae).

**Not verified — check with your bank or exchange house (the WPS agent) before the first upload:**
- Some agents expect the `SCR` line first instead of last.
- Some accept an extra `EVP` line for allowances.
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
- **Minimum service.** Nothing is due before one year of continuous service.
- **Unpaid leave** is not counted as service. Unpaid leave days come from approved and paid runs.
- **Cap.** The total is capped at two years' wage (24 × monthly basic).
- **UAE nationals** are covered by the pension scheme instead. They are shown as "Pension" and have
  no gratuity; so are employees with a [pension](#pensions) for the time it insures them.
- **Leavers** with an approved [final settlement](#final-settlement) are shown as settled from their last working
  day: their gratuity was paid and their provision released.

The **accounting provision** uses the same formula without the one-year minimum. It accrues from the
first day, as IAS 19 expects. Each approved pay run re-measures it at the month end. Gratuity counts on
the last basic wage, so after a pay cut the provision falls: the excess is released (Dr 2300, Cr 6310).

**Not verified:** the official law text could not be retrieved (uaelegislation.gov.ae returned 403).
The rules above match several secondary sources that quote the article. Other points:
- The sources disagree on which sub-clause carries the two-year cap.
- Gratuity for part-time workers and for employees in the optional savings scheme is not modelled.

## Ledger postings

| Event | Debit | Credit |
| ----- | ----- | ------ |
| Run approved (month end) | 6300 Salaries (gross) | 2200 Salaries payable (net), 6300 Salaries (deductions) |
| Run paid (payment date) | 2200 Salaries payable | payment account when it was marked paid (default 1010 Bank) |
| Gratuity provision rises (month end) | 6310 End-of-service gratuity | 2300 Gratuity provision |
| Gratuity provision falls (month end) | 2300 Gratuity provision | 6310 End-of-service gratuity |
| Employer costs on imported runs (month end) | 6300 Salaries | 2500 Accrued expenses |
| Pension, employee's share (month end) | (in 6300 gross) | 2310 Pension contributions payable |
| Pension, employer's share (month end) | 6305 Employer pension contributions | 2310 Pension contributions payable |
| Loan or advance paid (its date) | 1460 Employee advances and loans | the cash or bank account |
| Loan instalment (month end) | (in 6300 gross) | 1460 Employee advances and loans |
| Final settlement (last working day) | 2300 provision held, 6310 the rest of the gratuity, 6300 leave, notice and salary, 6400 ticket | 2200 net, 1460 loans, 6300 other deductions |
| Salary returned by the bank (its date) | the bank account | 2200 Salaries payable (owed again) |
| Returned salary paid again (its date) | 2200 Salaries payable | the bank account |

These are the accrual-basis postings. On the cash basis a paid run books only 6300 Salaries (net pay)
against the payment account on the payment date; unpaid runs and the gratuity provision post nothing.
Employer costs stay at the month end on both bases, as payroll does not record their payment. Pension
contributions are a cost (6305) when a bank line pays 2310; a returned salary reduces 6300 until paid again.
1460, 2310 and 6305 are [accounts reserved for a role](LEDGER.md#accounts-reserved-for-a-role): where the company's
own account already held one of these codes, payroll books to the role account on the code the chart shows next to
it (a run with pensions or instalments, or a loan, is refused with `409 no_free_code` when none of the ten is free).

Deductions reduce the salary cost. Payroll postings are monthly totals, never per employee. They are in
the books (ledger reports, statements, Corporate Tax, the FAF, management packs) of owners and admins
(also with their payroll area restricted: they approve returns) and of accountants and viewers an owner
or admin granted payroll totals; for everyone else those figures leave salaries out. With one or two employees the totals can reveal a
person's salary, so the grant is never automatic.

## API

All routes require Owner or Admin.

| Method | Path | Body / result |
| ------ | ---- | ------------- |
| GET, PUT | `/api/companies/:cid/payroll/settings` | `{ employer_id, routing_code, reference?, payment_account?, import_presets? }` (PUT keeps the presets) |
| PUT | `/api/companies/:cid/payroll/import-presets` | `{ presets: [{ name, columns: { field: header }, date_format }] }`, at most 20 |
| POST | `/api/companies/:cid/payroll/import` | `{ month: "YYYY-MM", rows: [{ person_id?, emirates_id?, iban?, name?, employee_id?, basic, housing, transport, other_allowances, overtime, deductions, net?, employer_costs?, leave_days?, start?, end?, nationality?, joining_date?, routing_code?, designation?, monthly_gross? }], dry_run?, create_unknown? }`. Dry run → report `{ rows: [{ row, match, errors }], problems, new_employees, existing_run, replaces_draft, totals }`. Import → `201 { run, new_employees, replaced }`; `422` with the report when any row has a problem; `409 run_locked` |
| GET, POST | `/api/companies/:cid/employees` | Employee: `name, person_id, nationality, joining_date, end_date?, routing_code, iban, basic, housing, transport, other_allowances, emirates_id?, designation?, department?, notes?` |
| GET, PUT, DELETE | `/api/companies/:cid/employees/:id` | DELETE: `409 employee_has_payroll` once the person was paid, `409 employee_has_attendance` with shifts or leave |
| GET, POST | `/api/companies/:cid/payroll/runs` | POST `{ month: "YYYY-MM" }` → run (`409 run_exists`, `409 no_employees`) |
| GET, PUT, DELETE | `/api/companies/:cid/payroll/runs/:id` | PUT `{ lines: [{ employee_id, variable, deductions, leave_days }] }` (drafts only; `409 run_changed` when changed meanwhile) |
| POST | `/api/companies/:cid/payroll/runs/:id/approve` | draft → approved |
| POST | `/api/companies/:cid/payroll/runs/:id/paid` | `{ date }`, approved → paid |
| GET | `/api/companies/:cid/payroll/runs/:id/sif` | `{ name, content }` (approved or paid; `409 payroll_settings_missing`) |
| POST | `/api/companies/:cid/payroll/runs/:id/attendance` | `{ employee_ids, remove? }`: adds (or takes out) approved attendance timesheets' suggestions on a draft run; a draft run's `GET` lists them as `attendance: [{ employee_id, suggested }]` |
| GET | `/api/companies/:cid/payroll/gratuity?as_of=YYYY-MM-DD` | per-employee years, entitlement and provision; `pension` (the scheme) and `settlement_id` (settled) |
| PUT | `/api/companies/:cid/payroll/runs/:id` | also `lines[].deduction_items: [{ kind, amount, loan_id?, note? }]` (every typed deduction; without it `deductions` is one `other` deduction) |
| POST | `/api/companies/:cid/payroll/runs/:id/approve` | optional `{ minimum_wage_override: "reason" }`; answers the run with `warnings: [{ code: under_85 \| under_85_lawful, employee_id }]`; `422 lines.N: below_emirati_minimum_wage`, `422 lines.N.deductions: exceeds_legal_limit`, `422 lines.N.deduction_items.K.loan_id: consent_required`, `…amount: exceeds_balance` |
| GET | `/api/companies/:cid/payroll/runs/:id/pension` | CSV of the run's pension contributions by scheme |
| GET, POST | `/api/companies/:cid/payroll/loans?employee_id=` | Loan: `{ employee_id, kind: loan \| advance, date, amount, instalment, start_month: "YYYY-MM", paid_from?, consent_file?, note? }` → with `balance`, `recovered`, `recoveries` |
| GET, PUT, DELETE | `/api/companies/:cid/payroll/loans/:id` | `409 loan_recovered`, `409 loan_in_run` |
| POST | `/api/companies/:cid/payroll/settlements` | `{ employee_id, last_day, reason, notice_days?, notice_by_worker?, leave_days?, ticket?, salary_days?, deductions?: [{ kind, amount, note? }] }` → `201` draft run with `settlement`; `409 settlement_exists` |
| GET | `/api/companies/:cid/payroll/runs/:id/statement` | the settlement statement PDF (`409 not_settlement`) |
| GET | `/api/companies/:cid/payroll/wps-compliance?year=YYYY` | `{ months: [{ month, due_on, employees, run_id, status, paid_on, late_days, overdue_days, under_85, under_85_lawful }], settlements: [...] }` |
| GET, POST | `/api/companies/:cid/people/:id/certificates` | POST `{ kind: "experience" }` → PDF; GET → `[{ id, kind, number, issued_at, issued_by }]`; Payroll and People access; `409 no_settlement` |

Runs carry `kind` (`regular` or `settlement`), `due_on`, `late_days`, `under_85`, `under_85_lawful`, the
`pension_*` totals, `settlement`, `minimum_wage_override`, `bank_line` and `returns`. Employees carry `pension:
{ scheme: gpssa | adpf | gcc, registered_on, number?, country?, employee_rate?, employer_rate?, government_rate?,
salary?, components?, gratuity? }`. Payroll settings carry `minimum_wage_basis` (`basic` or `gross`).

Assistant and MCP tools (Owner or Admin only):
- `list_employees`;
- `get_payroll_summary`;
- `create_payroll_run`;
- `approve_payroll_run` (critical, needs confirmation);
- `get_gratuity_estimate`;
- `get_final_settlement`;
- `create_final_settlement` (critical, needs confirmation).

## Not verified

- The AED 3,000 GPSSA floor (reported by the national press quoting GPSSA; the law's text could not be
  retrieved), the ADPF rates and caps, and the GCC cap at the UAE employer's 15%: all are overridable per
  employee.
- No legal text was found that GCC nationals insured by their home scheme earn no gratuity: that is the default,
  and `Pension.gratuity` keeps it.
- Whether MOHRE's AED 6,000 minimum is the basic or the total salary (a setting).
- How lawful deductions count in the 85% test (both readings are shown).
- The Corporate Tax adjustment for pension contributions accrued and not paid at the year end is not fed from
  payroll: no rule making unpaid GPSSA contributions non-deductible was found (the 15% limit is for private
  pension funds); the manual `pension_excess` add-back stays.
