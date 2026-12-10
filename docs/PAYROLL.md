# Payroll and WPS

Payroll covers employees, monthly pay runs, the WPS salary information file (SIF) and end-of-service
gratuity. Salaries are sensitive: every page, API route and assistant tool requires the **Owner** or
**Admin** role. Accountants and viewers cannot see employees or pay.

Employees, pay runs and the employer WPS settings are encrypted with the company key, like all other
business records, and re-encrypted on key rotation.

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

Only draft runs can be edited or deleted. Employees who appear in a run cannot be deleted; set their
last working day instead.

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
- **Employer reference.** If you set no reference, `NONE` is used.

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
first day, as IAS 19 expects. Each approved pay run re-measures it at the month end.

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
| Run paid (payment date) | 2200 Salaries payable | payment account (default 1010 Bank) |
| Gratuity provision (month end) | 6310 End-of-service gratuity | 2300 Gratuity provision |

Deductions reduce the salary cost. Payroll postings appear only in reports viewed by owners and
admins, so they don't reveal salaries to other roles.

## API

All routes require Owner or Admin.

| Method | Path | Body / result |
| ------ | ---- | ------------- |
| GET, PUT | `/api/companies/:cid/payroll/settings` | `{ employer_id, routing_code, reference?, payment_account? }` |
| GET, POST | `/api/companies/:cid/employees` | Employee: `name, person_id, nationality, joining_date, end_date?, routing_code, iban, basic, housing, transport, other_allowances, emirates_id?, designation?, notes?` |
| GET, PUT, DELETE | `/api/companies/:cid/employees/:id` | DELETE: `409 employee_has_payroll` once the person was paid |
| GET, POST | `/api/companies/:cid/payroll/runs` | POST `{ month: "YYYY-MM" }` → run (`409 run_exists`, `409 no_employees`) |
| GET, PUT, DELETE | `/api/companies/:cid/payroll/runs/:id` | PUT `{ lines: [{ employee_id, variable, deductions, leave_days }] }` (drafts only) |
| POST | `/api/companies/:cid/payroll/runs/:id/approve` | draft → approved |
| POST | `/api/companies/:cid/payroll/runs/:id/paid` | `{ date }`, approved → paid |
| GET | `/api/companies/:cid/payroll/runs/:id/sif` | `{ name, content }` (approved or paid; `409 payroll_settings_missing`) |
| GET | `/api/companies/:cid/payroll/gratuity?as_of=YYYY-MM-DD` | per-employee years, entitlement and provision |

Assistant and MCP tools (Owner or Admin only):
- `list_employees`;
- `get_payroll_summary`;
- `create_payroll_run`;
- `approve_payroll_run` (critical, needs confirmation);
- `get_gratuity_estimate`.
