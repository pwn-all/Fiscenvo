# Time and attendance

Employees clock in and out from their phone. The company sets working hours, public holidays and other
changes to the calendar. Managers approve corrections, leave and each month's timesheet. Approved
timesheets suggest overtime pay and unpaid days to payroll.

- UI: **Time** (`/c/:cid/time`).
- Code: `backend/src/attendance.rs` (storage, routes, tools) and `backend/src/attendance/calc.rs` (the
  arithmetic, unit tested).
- Migration: `0087_attendance.sql`.
- Project time ([PROJECTS.md](PROJECTS.md)) is separate: it records billable work per project. Attendance
  records presence and working hours per employee.

## Who does what

| | Employee (any member linked to an employee record) | Owner and admins with the attendance area |
| - | - | - |
| Clock | Clock in and out, take breaks, add a note | Add or correct anyone's shift, with a reason |
| Corrections | Ask for one; it counts only once approved | Approve or reject (a reason is required to reject) |
| Leave | Request it, cancel it while it waits | Approve or reject it, record it for someone, cancel it |
| Timesheet | See their own month | Approve a month once it has ended, reopen it |
| Setup, reports | – | Schedules, calendar, rules, people, reports and exports |

- **Employees see only their own time.** The `attendance/me…` routes find the member's employee record
  through `employees.user_id` and never take an employee id from the request. A member with the
  `employee` role reaches these routes, the bell and their expense claims; everything else answers
  `403` ([SECURITY-MODEL.md](SECURITY-MODEL.md#roles)). A cashier who is also an employee clocks the
  same way.
- **Linking.** An admin links each employee to the member who clocks as them in **Time → Setup →
  People**. A member is linked to at most one employee of a company. Employees come from Payroll.
  - The link also decides whose HR record a member's self-service (`people/me`) shows, so changing it
    needs the People area as well (`403 area_restricted` otherwise).
  - People keeps the same link. A changed link is saved only over the version of the employee it was read with
    (`updated_at` of the person; `409 employee_changed`, nothing saved; left out, the last write wins).
- **Nobody decides on their own time.** Only the owner may approve or correct their own requests,
  corrections, leave or timesheet, or change their own profile (schedule, probation, exemption, leave
  adjustment, link: `409 own_request`), or link their own login to an employee. This is the same rule as
  for expense claims.
- **Managers are the owner and admins.** There is no separate team-lead role.

## Access area

Attendance is an area of its own, **Time and attendance** (`attendance` in
[SECURITY-MODEL.md → Access per area](SECURITY-MODEL.md#access-per-area)).

- Everyone's attendance includes sick leave and lateness, which is personal data. So, like payroll, only
  owners and admins reach it. An owner can lower an admin's access to view or none.
- A member's own clock is outside the areas, so a restriction never takes it away.
- **Pay belongs to Payroll.** Overtime amounts are calculated only in a payroll run (payroll area) and
  in the report's overtime cost column. That column is filled only for members who also reach payroll.
  The attendance area shows hours and days, never money.
- A payroll run's suggestions show the hours they pay for, so payroll shows them too.

## Schedules and the calendar

**Schedules.**
- A schedule has working days with a start, an end and an unpaid break. An end at or before the start
  ends the next day (a night shift).
- Normal hours are the span minus the break. Days without hours are weekly rest days.
- The first schedule applies to everyone without their own.
- A schedule marked **shift work** gets no night premium (Art. 19(3)).

**Warnings, not refusals.** The Cabinet may allow longer hours in some sectors (Art. 17(2)), so the app
warns instead of refusing in these cases:
- a day of more than 8 normal hours, or a week of more than 48 (Art. 17(1));
- a day of more than 5 hours with less than an hour of breaks (Art. 18).

**Calendar exceptions.** Each applies to a date range, for the whole company or for chosen employees.

| Kind | Effect |
| ---- | ------ |
| `holiday` | Public holiday: no work expected, paid (Art. 28(1)); work on it is holiday work |
| `day_off` | No work expected (a day the company gives) |
| `short_day` | Normal hours for the day (`hours`); the day ends earlier by the difference |
| `ramadan` | Two hours less each working day (`hours` to give more; less is refused), Executive Regulation Art. 15(2) |
| `event` | A meeting or training at `start`–`end`; `extra: true` adds it to the required time, so working it counts as overtime |

- **Order of resolution.** First a holiday or a day off. Then the lowest of short day and Ramadan; a
  holiday beats Ramadan. Events add on top.
- **Ramadan for everyone.** The reduction applies to every private-sector employee, Muslim or not
  (MOHRE, u.ae guidance), without a cut in pay.
- **Public holidays.**
  - **Time → Setup → Calendar → UAE public holidays** suggests the year's list from Cabinet Resolution
    No. 27 of 2024: New Year, Eid Al Fitr, Arafah Day, Eid Al Adha, Hijri New Year, the Prophet's
    Birthday and National Day. Ramadan is suggested too.
  - Islamic holidays follow the moon sighting. Their expected dates come from the Umm al-Qura calendar (the Hijri
    calendar Saudi Arabia publishes, as the ICU library ships it), built in for 1440–1500 AH, so for any year from 2019
    to 2076: 1–3 Shawwal and, when Ramadan has 30 days, 30 Ramadan (Eid Al Fitr), 9 Dhu al-Hijjah (Arafah Day), 10–12 Dhu al-Hijjah (Eid Al Adha), 1 Muharram
    (Hijri New Year), 12 Rabi al-Awwal (the Prophet's Birthday) and Ramadan, every one that touches the year (some
    years see two). They are marked **Moon sighting** and show the Hijri date beside them; the Cabinet may still move
    a holiday or add days (FAHR's announcements).
  - In 2027 the calendar gives Ramadan 29 days (Eid Al Fitr 9–11 March); if the sighting makes it 30, the holiday is
    9–12 March.
  - A holiday that falls on a weekend or on another holiday gives no substitute day (Cabinet Resolution 27/2024, Art. 3).
  - Nothing is added until an admin confirms the list, with any dates changed.
  - Fixed holidays are suggested for any year.
  - People shows an employee's document expiry dates in the Hijri calendar too (Umm al-Qura, from the browser).
- **Approved months keep their calendar.** Changing an exception inside a month with an approved
  timesheet is refused (`409 timesheet_approved`).

## Clocking

- **One tap.**
  - The big button is **Clock in**, **Clock out** or **End break**; **Start break** sits next to it
    while the employee is clocked in.
  - The page shows today's plan (hours, holiday, events, reduced hours) and the running total.
  - The server's clock time is used, never the device's.
- **Each punch records:**
  - the kind (`in`, `break_start`, `break_end`, `out`) and the time in UAE time;
  - its source: `app`, `api`, `manager` (a correction), `request` (an approved edit) or `auto` (a
    forgotten clock-out closed);
  - an optional note;
  - and, only if the company switched it on, the network it came from.
- **Network, not location.**
  - **Keep the network each punch comes from** stores the network part of the address only:
    IPv4 /24, IPv6 /48 (for example `94.200.12.0/24`).
  - That is enough to tell the office network from elsewhere, not to identify a device or a person's
    whereabouts.
  - No GPS location is ever taken; the employee may type a note such as "client site, Al Quoz" instead.
  - It is off by default, and the employee sees when it is on.
  - This follows the data-minimisation principle of the UAE Personal Data Protection Law (Federal
    Decree-Law No. 45 of 2021).
- **Breaks.** Breaks are not working time (Art. 18). When the employee clocked no break on a day of more
  than 5 hours worked, the schedule's break is taken off: on a public holiday or a day off the weekday's own, on a rest
  day the schedule's usual one (the middle one of its working days). 08:00 to 17:00 with a one-hour break is 8 hours on
  any day. Without a schedule nothing is taken off.
- **Forgotten clock-outs.**
  - **Forgotten.** A shift still open 16 hours after its clock-in is treated as forgotten. No legal day
    is longer: 8 normal hours, at most 2 of overtime, and the breaks.
  - **Reminder.** The employee's bell reminds them from one hour after their planned end.
  - **Clocking out** of a forgotten shift is refused (`409 forgotten`).
  - **Clocking in** closes the forgotten shift at its planned end (never before its last punch), marked
    `auto`, and opens the new one. The day shows **No clock-out** and counts to the planned end until a
    correction is approved. It is not counted absent.
  - **A planned end too far away.** When the planned end is more than 16 hours after the clock-in (a
    clock-in after midnight on a night-shift day: that day's plan ends the next morning), the shift
    counts only to its last punch until corrected, so no phantom overtime is paid.
- **Corrections.**
  - **By the employee.** They propose the times of a past shift, or of a day they forgot to clock, with
    a reason. Nothing changes until a manager approves (`pending` until then). A rejected request for a
    missing day leaves nothing behind.
  - Both correction forms show each break in order. **Add break** adds another pair of times.
    Changing clock-out keeps all the breaks, including breaks after midnight.
  - **By a manager.** A manager adds, changes or deletes a shift with a reason. A shift without a
    clock-out stays open, so a manager can clock someone in. A correction or removal retires any
    waiting proposal and keeps it with the change. Decisions refer to the specific proposal shown.
  - **Kept and audited.** Every change keeps the previous punches, who made it, when and why with the
    shift. A deleted shift no longer counts toward hours, open shifts or pending requests. Managers
    can expand **Removed shifts** below the monthly timesheet to see its corrections and the reason
    for deletion. The audit log records the shift and employee ids only (`attendance.corrected`,
    `attendance.request_approved`, …).
- **No overlapping shifts.** A shift added, corrected, asked for or approved that covers time another
  shift of the employee already covers (that day, or a night shift of the day before or after) is
  refused (`422 punches: overlap`). Should two overlap anyway, a day counts their common time once.

## Leave

| Kind | Pay | Source |
| ---- | --- | ------ |
| `annual` | Full | Decree-Law 33/2021 Art. 29 |
| `sick` | After probation: 15 days full, 30 half, the rest unpaid, 90 days a service year; unpaid during probation | Art. 31(2)–(3) |
| `maternity` | 45 days full, 15 half, counted through one unbroken leave; further leave unpaid | Art. 30(1)–(2) |
| `parental` | Full (5 working days within 6 months of the birth) | Art. 32 |
| `bereavement` | Full (5 days for a spouse, 3 for close family) | Art. 32 |
| `study` | Full (10 working days a year after 2 years, at the employer's discretion) | Art. 32(2) |
| `national_service` | Full | Art. 32 |
| `unpaid` | Unpaid; not service | Art. 33 |
| `other` | Paid or unpaid, as agreed | – |

- **Hajj leave is not in the law.** Decree-Law 33/2021 has no Hajj leave (u.ae still lists it, carried
  over from the 1980 law). Record it as `other` or `unpaid`, as agreed.
- **Requests.** An employee requests leave, and a manager approves or rejects it. A manager can also
  record leave directly, for example a sick day phoned in.
- **Refusals.** Overlapping leave is refused (`422 from: overlap`, checked under a lock on the employee,
  so two requests sent at once never both pass), and so is leave in a month with an approved timesheet.
- **On the calendar.** Approved leave fills the attendance calendar and is never counted as absence.
  A public holiday inside a paid leave stays a holiday. Inside unpaid leave, or the unpaid part of maternity leave, it is
  an unpaid day: such leave is neither service nor contribution time (Arts. 30(2), 33(2)), so a month wholly inside it
  owes no pension contribution.
- **Annual leave balance** (Art. 29(1)), as of today:
  - nothing in the first six months;
  - 2 days for each month of service from six months to a year;
  - after a year, 30 days a year, the last part-year pro rata (30 × days of service / 365). A year is 365 days of
    service, as for the gratuity: 1 January to 30 December 2028 earns 30 days.
- **What reduces it.**
  - Unpaid leave is excluded from service (Art. 33(2)). Unpaid days and approved absences count
    only from joining through the balance date or last service day, whichever is earlier.
  - Unpaid days typed on an approved pay run count too, by month, less those a leave or an approved timesheet already
    dates in it: typed on the run or recorded here, the same days give the same balance.
  - Unpaid absence (absent days of approved timesheets) is treated the same way. The law has no express
    rule for leave; Art. 51(4) excludes it for the gratuity.
- **Part-time workers** (Payroll: contracted hours a week against the full-time week) earn their hours' share of the
  30 days, part of a day counted as a day and never below five days a year (Executive Regulation, Cabinet Resolution
  No. 1 of 2022, Art. 18): 15 days a year at 20 of 40 hours, exactly 20 at 32 of 48
  ([what one is worth](PAYROLL.md#part-time-and-temporary-work)).
- **Balance** = earned + adjustment − approved annual leave − days encashed by approved payroll runs (`encashed`:
  leave paid in cash by agreement, Executive Regulation Art. 19(1); [PAYROLL.md](PAYROLL.md#leave-salary-and-air-tickets)).
  Approved leave counts as soon as it is approved; `ahead` gives its days after the date, still unused on it (the
  leave salary provision counts them). Future approved cash payouts also reserve days immediately.
  They reduce the provision on their posting date.
  - The per-person **adjustment** carries in leave from before the app, or corrects the balance. Unpaid days typed on pay
    runs are taken off by themselves: an adjustment that takes them off too counts them twice, so remove that part of it.
  - Leave carried forward needs the employer's approval and is limited to half the year's leave
    (Art. 29(5), Executive Regulation Art. 19(1)). The app does not expire carried leave.
- **Counting days.** The law says "thirty days" and does not say whether these are calendar or working
  days, so the app asks: **Setup → Rules → Count annual leave in**.
  - **Calendar days** count rest days and public holidays inside the leave as part of it (Art. 29(7)).
  - **Working days** is more favourable, which Art. 29(7) allows.
  - Until the company chooses, calendar days are counted, and the leave tab says so.
  - Other leave counts calendar days.
  - For an employee in DEWS, a DIFC employer's, a day not taken is paid by the work day; a balance in calendar days is
    turned into work days by the person's schedule. The DIFC's and ADGM's other leave and sick pay rules are not modelled
    ([PAYROLL.md](PAYROLL.md#difc-and-adgm)).
- **Sick leave.**
  - Sick leave counts per service year. The new allowance starts on the joining anniversary itself
    (1 March in a non-leap year for a 29 February start). The law says "per year" and does
    not define it.
  - The probation end is the one on the employee's profile in People, unless **Time → Setup → People** sets another for
    attendance. Sick days on or before it are unpaid (Art. 31(2)) and do not
    use up the paid days: the 15 full and 30 half days count from the end of probation (Art. 31(3)).
- **Maternity leave** (Art. 30(1)) is per birth: its 45 full and 15 half days count through one
  unbroken leave (adjacent requests continue it), whatever the joining anniversary.
  - The employee is reminded to send the medical report within 3 working days (Art. 31(1)).
  - Unpaid sick leave for misconduct (Executive Regulation Art. 20) is recorded as unpaid leave.

## Timesheets

A month's figures per employee, from the schedule, the calendar, the shifts and approved leave. Days
before joining or after leaving are left out.

| Figure | Meaning |
| ------ | ------- |
| expected | Required minutes on working days (normal plus required events); 0 on leave |
| worked | Clocked time without breaks (and without the schedule's break, see above) |
| overtime | Minutes beyond the day's normal hours on a working day or a day off, outside 22:00–04:00 |
| night | Overtime between 22:00 and 04:00 (none for shift work, Art. 19(3)); the last minutes worked are the overtime |
| rest_day | All work on the weekly rest day (Art. 19(4)) |
| holiday | All work on a public holiday (Art. 28(2)) |
| late, early | Minutes after the start (beyond the grace minutes) and before the end |
| absent_days | Working days that have ended with no work, no leave and no request waiting |
| paid / half-pay / unpaid leave days | Calendar days of approved leave by pay |
| over_daily_cap | Days with more than 2 hours of overtime (Art. 19(1); allowed only to prevent serious loss, Executive Regulation Art. 15(3)) |

- **Approval.** A manager approves a month once it has ended (`409 period_open` before), or, for someone who leaves in it,
  once their last working day (the employee's end date) has: the final pay is due within 14 days of it (Decree-Law 33/2021
  Art. 53). If they stay on after all, reopen the month: it holds the days to the end date it was approved with. And once no
  edit request, pending leave or open shift is left in it (`409 unresolved`).
  - The approval stores the month's figures: they no longer change.
  - Shifts, leave and calendar changes in that month are refused (`409 timesheet_approved`) until it is
    reopened.
  - The figures are read under the same locks those changes take (the company's settings, then the
    employee): a change sent while the month is approved is either in the approved figures or refused.
- **Reopening** is refused while a payroll run uses the timesheet (`409 in_payroll`); take it out of
  the run first.
- **Late and early minutes are only reported.** They are never deducted automatically: a deduction is a
  disciplinary penalty under the company's work regulations, not arithmetic.

## Overtime pay (payroll)

Decree-Law 33/2021:
- **Overtime** (Art. 19(2)): the hourly wage plus at least 25%.
- **Night** (Art. 19(3)): between 22:00 and 04:00, plus at least 50%.
- **Rest day** (Art. 19(4)): another day off, or "the Remuneration of that day according to the Remuneration prescribed for
  normal Working Days, plus an increase of not less than (50%) fifty percent of the Basic Salary for that day".
- **Public holiday** (Art. 28(2)): the same.

**The hourly wage** is the monthly wage / 30 (Art. 67: a month is 30 days) / the normal hours of the
schedule's average working day.
- The law gives no formula; basic ÷ 30 ÷ 8 is common practice.
- **Which wage.** Overtime and night work are on the basic wage, the hour and its increase (Art. 19(2) and (3) say so). Work
  on a rest day or a public holiday is worth the wage of the day, which includes the fixed allowances (Art. 1 defines the
  Remuneration as the basic wage with the allowances), and only the increase is on the basic wage. That is the minimum and
  the default. A company can choose **basic plus fixed allowances** instead: everything, the increases included, is then on
  the full wage.
- **Company rates.** The company sets its own multiples, never below the law: 1.25, 1.5, 1.5 and 1.5
  (`422 policy.rates.*: out_of_range`). For a rest day or a public holiday 1 is the day's wage and the rest the increase.
- **Time off instead of pay.** The company can give rest-day and holiday work back as another day off;
  record that day off in the calendar.
- **Overtime-exempt employees.** Executive Regulation Art. 15(4) exempts supervisors with the
  employer's authority (and others) from the maximum hours. Whether overtime pay falls away too is a
  reading the app does not make: it is a per-person setting (**Overtime not paid**), off by default.
- **Worked example** (unit test `overtime_pay_follows_article_19`), basic AED 6,000, fixed allowances
  AED 3,000 and an 8-hour day, so the hourly basic wage is AED 25 and a day's wage AED 300:

  | Work | Pay |
  | ---- | --- |
  | 2 h overtime × 1.25 | 62.50 |
  | 2 h at night × 1.5 | 75 |
  | An 8-hour rest day | 300 + 50% × 200 = 400 |
  | An 8-hour public holiday | 300 + 50% × 200 = 400 |

  On basic plus fixed allowances the rest day is 300 × 1.5 = 450.

## Payroll

A draft payroll run lists, per employee, what their approved timesheets up to the run's month suggest:

| Suggestion | Added to the line |
| ---------- | ----------------- |
| Overtime pay | variable pay |
| Unpaid leave and absent days | unpaid leave days (pro rata fixed pay, the SIF "unpaid leave days" field) |
| Half-pay sick and maternity days | deductions: half a day's fixed wage each (fixed monthly / 30 / 2; the "wage" of Arts. 30 and 31 includes allowances) |

- **Nothing is added silently.** An admin clicks **Add to the run** per employee, or **Add all**
  (`POST /payroll/runs/:id/attendance`).
- **Each month counts at its own pay.** A timesheet of an earlier month (the normal case when a run is paid before the
  month ends) is priced at the pay of that month's approved run, or the line's where no run paid it here. Its unpaid days
  and half-pay days were already paid in full then, so they come back as an amount (`overpaid`: the month's fixed pay ×
  days / that month's days, less the days its run already left unpaid), not as unpaid days of the run's own month; they are
  still no gratuity service. Overpaid wages come back within 20% of the wage (Art. 25(1)(b)) and, with the pension share and
  the other deductions, half of it (Art. 25(2)): `unrecovered` shows the rest,
  to be deducted as overpaid wages in later runs. May's 5 unpaid days on 10,000, added to June after a raise to 12,000:
  10,000 × 5 / 31 = 1,612.90.
- **Figures that changed are reviewed again.** When the earlier month's run is approved at another pay, or the overtime
  rates change, after a timesheet was added, the run is not approved (`409 attendance_changed`) until **Update** takes the
  new figures.
- <a id="leave-recorded-late"></a>**Leave recorded late moves later days on.** Sick days are paid by their order in the service
  year, and maternity days by their order in one leave. Leave recorded for days before a month that is approved already
  makes that month's later days later ones: 15 sick days of October were paid in full, and are the 16th to 30th, at half pay,
  once 15 of September are recorded. Recording or approving such leave says how many days of which months it moves (`moved`),
  and the next run proposes the difference like other days of paid months, at the pay of their month: 9,000 × 15 / 60 =
  2,250 (`recounted` lists the days; test `sickness_recorded_late_is_settled_by_the_next_run`). A timesheet a draft run
  holds is counted again by that draft, and by no other run (test `days_a_draft_holds_are_corrected_by_it_alone`). Leave
  cancelled later gives back what was taken (`owed`, variable pay). A timesheet no run took yet is suggested at the pay of now. The approved
  timesheet itself does not change.
- **A leaver's timesheets** no run took are taken by the [final settlement](PAYROLL.md#final-settlement).
- **Applying twice counts once.** The amounts added are kept on the line (`attendance`), so applying again
  replaces them instead of adding twice, and **Take out** reverses them exactly.
- **Each timesheet goes into one run only.** Earlier months not yet paid are offered too, for companies
  that pay overtime a month late. Applying locks every run of the company while the timesheets are
  claimed, so two runs applied at once never take one timesheet, and reopening it waits.
- **Imported runs** keep the pay of the payroll system they came from (already net of its unpaid leave):
  they get no suggestions, and applying is refused (`409 imported_run`). Each imported employee's month
  is covered even if the local timesheet is approved later. Other months remain eligible for arrears.
  If a later run already includes that attendance, the import fails with `409 attendance_in_run`.
- **WPS stays correct.**
  - Overtime is variable income.
  - Unpaid days reduce the fixed income pro rata and appear in the SIF's unpaid leave field.
  - Deductions come off variable pay first ([PAYROLL.md](PAYROLL.md#wps-salary-information-file-sif)).
  - The gratuity counts the unpaid days as for any payroll run.
- **Unpaid sick days** beyond 45 count as unpaid leave days. They stay contribution time for a pension
  ([PAYROLL.md](PAYROLL.md#pensions)).

## Reports and exports

- **The report.** `GET /attendance/report?from=YYYY-MM&to=YYYY-MM&format=json|csv|xlsx` (12 months at
  most) gives hours per employee and month (approved figures, or the current ones), totals per
  department, and overtime cost for members who reach payroll.
- **Exports.** **Time → Timesheets → CSV / Excel** exports the month with the shared `io.rs` CSV and XLSX
  writers.
- **Department.** It is a field of the employee record (Payroll → Employees).
- **Cost uses the employee's record.** The report's overtime cost uses the pay the employee's record gives for the month
  ([a change of pay](PAYROLL.md#a-change-of-pay) counts from its first day); the payroll run uses the pay on the run.

## Notification bell

- **Employees:** "You are still clocked in since …", from one hour after the planned end, or once the
  shift is forgotten.
- **Owners and admins with the attendance area:** the number of edit and leave requests waiting.
- **Employees and cashiers** who clock get the bell for this reminder only. No CRM tasks or company
  notices are shown to them.

## Automation rules

Rules ([CUSTOMIZATION.md](CUSTOMIZATION.md)) hear `leave.requested` (an employee's request), `leave.approved`
(a request approved, or leave a manager records) and `timesheet.approved`, once each. They are records of the
attendance area: rules and their notices reach owners and admins who reach it. Their texts can name the
employee (`{employee_name}`).

## Data and encryption

| Table | Plaintext | Sealed with the company key |
| ----- | --------- | --------------------------- |
| `employees.user_id` | the member linked to the employee | – |
| `attendance_settings` | company, version | rules, schedules, calendar, per-person schedule, probation, exemption, leave adjustment |
| `attendance_shifts` | id, employee, the UAE date it starts, open, an edit request waiting | punches (times, sources, notes, networks), the request, the change history |
| `leave_requests` | id, employee, status | kind, dates, note, pay, decision |
| `attendance_timesheets` | id, employee, month | the approved figures, who approved and when |

- **Rotation and backup.** All sealed columns are re-encrypted on key rotation (`attendance::ROTATED`)
  and are in the full backup. A restore keeps a member link only for people the restoring member shares
  a company with.
- **Records are kept.** An employee with shifts, leave or an approved timesheet cannot be deleted (`409 employee_has_attendance`);
  set the last working day instead. Decree-Law Art. 13(1) requires workers' records to be kept for at
  least two years after the end of service.

## API

`/api/companies/:cid/attendance/…`. Times are RFC 3339; minutes are integers; dates `YYYY-MM-DD`;
months `YYYY-MM`.

**The member's own time** (any role, linked; no area):

| Method | Path | Body / result |
| ------ | ---- | ------------- |
| GET | `me?month=` | `{ linked: false }`, or `{ linked, employee, now, today: { plan, line, leave }, state, open, remind, month, sheet: { days, totals, status }, shifts, leave, balances, record_network, annual_leave_days }` |
| POST | `me/punch` | `{ action: in\|break_start\|break_end\|out, note? }` → as `GET me`. `409 already_in`, `not_in`, `forgotten`, `invalid_order`, `not_employed`, `timesheet_approved`; `404 not_linked` |
| POST | `me/requests` | `{ shift_id? \| date, punches: [{ kind, at }], reason }`: an edit request (closed punches only). `422 punches: required\|invalid_order\|not_chronological\|too_long\|open\|wrong_day\|future\|overlap`; `409 shift_running` |
| POST | `me/leave` | `{ kind, from, to?, note? }` → `201`, pending. `422 kind\|from: overlap\|not_employed`, `to: out_of_range` |
| DELETE | `me/leave/:id` | Cancels a pending request |

**Managing** (owner or admin, attendance area; `own_request` when deciding on one's own time unless owner):

| Method | Path | Body / result |
| ------ | ---- | ------------- |
| GET, PUT | `settings` | `{ version, policy: { grace_minutes, annual_leave_days, record_network, rates: { overtime, night, rest_day, holiday, basis, pay_rest_days } }, schedules, exceptions }`; GET adds `people` and `minimum`. `409 changed` on a stale version |
| PUT | `people/:employee_id` | `{ user_id, schedule_id, probation_end, overtime_exempt, annual_adjustment, updated_at? }` (`updated_at` of the person in `GET settings`). `422 user_id: not_member\|linked_elsewhere`; `409 own_request`, `employee_changed`; `403 area_restricted` to change `user_id` without the People area |
| GET | `holidays?year=` | Suggested public holidays `{ kind, name, from, to, moon }` |
| GET | `team` | Today: `people` (state, since, line, plan), `requests` (edit requests), `leave` (pending) |
| POST | `shifts` | `{ employee_id, date, punches, reason }` → `201`. `422 punches: overlap` |
| PUT | `shifts/:id` | `{ punches, reason }`; `punches: []` deletes. `422 punches: overlap` |
| POST | `shifts/:id/approve`, `shifts/:id/reject` | `{ request_at, comment? }` (copy `request.at` from `team`, comment required to reject) → as `team`. `409 no_request` or `changed` for old proposals. Approving: `422 punches: overlap` |
| GET, POST | `leave` | GET: `{ requests, balances, annual_leave_days }`; POST `{ employee_id, kind, from, to?, paid?, note? }` records approved leave → it, with `moved: [{ month, days }]`: days of approved months paid otherwise since |
| POST | `leave/:id/approve`, `leave/:id/reject` | `{ comment? }` → as `team`; approving adds `moved` as above |
| DELETE | `leave/:id` | Cancels pending or approved leave |
| GET | `timesheets?month=` | `{ month, closed, employees: [{ employee_id, name, department, totals, status }] }` |
| GET | `timesheets/approved` | `{ timesheets: [{ id, employee_id, name, month }] }`: the latest 200 approved, newest first (the rule tester's list) |
| GET | `timesheets/:employee_id?month=` | `{ employee, month, closed, sheet, shifts, deleted_shifts, leave, balances }` |
| POST | `timesheets/:employee_id/approve`, `…/reopen` | `{ month }`. `409 period_open`, `unresolved`, `already_approved`, `in_payroll` |
| GET | `report?from=&to=&format=json\|csv\|xlsx` | See above |

**Payroll** (owner or admin, payroll area):

| Method | Path | Body / result |
| ------ | ---- | ------------- |
| POST | `/payroll/runs/:id/attendance` | `{ employee_ids, remove? }` on a draft run → the run, with `attendance` suggestions and each line's applied `attendance`. `409 not_draft`, `imported_run` |

**Assistant and MCP tools** (owner and admin):
- `get_attendance_today`: who is in, and the requests waiting;
- `get_timesheets`: a month's figures per employee.

## Legal sources

Federal Decree-Law No. 33 of 2021 on the Regulation of Labour Relations, as amended (by Decree-Laws 14 of
2022, 20 of 2023 and 9 of 2024, none touching these articles), and its Executive Regulation (Cabinet
Resolution No. 1 of 2022).

- **Read:** MOHRE's consolidated English text (16 October 2025 edition, through an archived copy).
  uaelegislation.gov.ae and mohre.gov.ae could not be reached directly.
- **Checked against:** the u.ae guidance pages on working hours, leave, Ramadan and public holidays.
- **The Arabic text prevails** (Art. 66); it was not compared.
- **Holidays:** Cabinet Resolution No. 27 of 2024. Islamic dates are the Umm al-Qura calendar's expected dates (the
  2027 ones match what the press reported in December 2026), to be confirmed at the moon sighting.
- **Amendments:** an amending Federal Decree-Law was announced on 17 December 2026 (number, commencement and the Cabinet
  resolution on maternity leave pending; read through summaries of the official announcement). Until that resolution,
  maternity leave stays 45 days in full and 15 at half pay. An absence caused by forced labour is not unauthorised and
  stays paid: record it as paid `other` leave.

| Rule | Article |
| ---- | ------- |
| 8 hours a day, 48 a week | Decree-Law Art. 17(1) |
| Breaks: at least an hour within 5 consecutive hours, not working time | Art. 18 |
| Ramadan: 2 hours less a day | Executive Regulation Art. 15(2) |
| Overtime: 2 hours a day, 144 hours of total work in 3 weeks | Art. 19(1) (the 3-week total is not checked) |
| Overtime +25% on the basic wage | Art. 19(2) |
| Night 22:00–04:00 +50%, not for shift workers | Art. 19(3) |
| Rest-day work: another day or +50% | Art. 19(4) |
| Paid weekly rest day | Art. 21 |
| Public holidays paid; work: another day or +50% | Art. 28 |
| Annual leave, holidays inside it, carry-forward | Art. 29, Executive Regulation Arts. 18–19 |
| Maternity | Art. 30 |
| Sick leave | Art. 31, Executive Regulation Art. 20 |
| Other leave | Art. 32 |
| Unpaid leave not service | Art. 33(2) |
| A month is 30 days | Art. 67 |
| Records kept 2 years after the end | Art. 13(1) |

## Limits

- **Not modelled:**
  - juveniles' hours (Art. 5);
  - the midday outdoor work ban;
  - the 3-week cap of 144 total hours;
  - more than two consecutive rest days worked (Art. 19(5)).
- **Half days of leave** are not supported.
- **Leave balances at the end of service:** cash in lieu of leave at termination (on the basic wage,
  Art. 29(9)) is not calculated.
- **Attachments:** medical certificates are not attached to sick leave.
- **Shifts and days:** a shift belongs to the day it starts. Rotating rosters are schedules marked shift
  work, not per-day rosters.
- **Mid-month approval:** a month can only be approved once it has ended.
