# Payroll and WPS

Payroll covers employees, monthly pay runs, the WPS salary information file (SIF) and end-of-service
gratuity. Salaries are sensitive: every page, API route and assistant tool requires the **Owner** or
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
offboarding links to the gratuity below for the last working day (`?tab=gratuity&as_of=`).

## Pay runs

1. **Create** a run for a salary month. It includes everyone employed in that month (joining date
   on or before the month end, no end date or an end date on or after the month start).
2. **Edit the draft**: variable pay (overtime, bonus, commission), deductions and unpaid leave days
   per employee.
   - Fixed pay (basic plus fixed allowances) is paid pro rata to the calendar days of the month for
     joiners, leavers and unpaid leave: `fixed × (days employed − unpaid leave days) / days in month`.
   - Net pay is `fixed paid + variable − deductions` and cannot be negative.
3. **Approve**: the run is locked and booked in the ledger. The WPS file can now be created.
4. **Mark as paid** with the payment date.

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
  no gratuity.

The **accounting provision** uses the same formula without the one-year minimum. It accrues from the
first day, as IAS 19 expects. Each approved pay run re-measures it at the month end. Gratuity counts on
the last basic wage, so after a pay cut the provision falls: the excess is released (Dr 2300, Cr 6310).

**Not verified:** the official law text could not be retrieved (uaelegislation.gov.ae returned 403).
The rules above match several secondary sources that quote the article. Other points:
- The sources disagree on which sub-clause carries the two-year cap.
- Gratuity for part-time workers and for employees in the optional savings scheme is not modelled.
- Gratuity payments at exit are not posted automatically; record them as a manual journal or bank
  payment.

## Ledger postings

| Event | Debit | Credit |
| ----- | ----- | ------ |
| Run approved (month end) | 6300 Salaries (gross) | 2200 Salaries payable (net), 6300 Salaries (deductions) |
| Run paid (payment date) | 2200 Salaries payable | payment account when it was marked paid (default 1010 Bank) |
| Gratuity provision rises (month end) | 6310 End-of-service gratuity | 2300 Gratuity provision |
| Gratuity provision falls (month end) | 2300 Gratuity provision | 6310 End-of-service gratuity |
| Employer costs on imported runs (month end) | 6300 Salaries | 2500 Accrued expenses |

These are the accrual-basis postings. On the cash basis a paid run books only 6300 Salaries (net pay)
against the payment account on the payment date; unpaid runs and the gratuity provision post nothing.
Employer costs stay at the month end on both bases, as payroll does not record their payment.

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
| GET | `/api/companies/:cid/payroll/gratuity?as_of=YYYY-MM-DD` | per-employee years, entitlement and provision |

Assistant and MCP tools (Owner or Admin only):
- `list_employees`;
- `get_payroll_summary`;
- `create_payroll_run`;
- `approve_payroll_run` (critical, needs confirmation);
- `get_gratuity_estimate`.
