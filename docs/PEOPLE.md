# People (HR) and recruitment

People covers what a UAE company keeps about its employees, apart from their pay:

- employee profiles and the org chart;
- UAE documents with expiry dates and reminders;
- employee self-service;
- onboarding and offboarding checklists, and the assets given to each employee.

Recruitment covers job positions, a public careers page, the applicant pipeline and hiring.

Pay, WPS files and end-of-service gratuity stay in [Payroll](PAYROLL.md). Code: `backend/src/people.rs`,
`backend/src/recruit.rs`, migration `0086_people.sql`. Web: `/c/:cid/people`, `/c/:cid/recruitment`,
`/c/:cid/profile` (self-service) and the public `/careers/:id`.

## Who sees what

People is its own functional area, **`people`** ("People (HR)" in Team → Access;
[SECURITY-MODEL.md → Access per area](SECURITY-MODEL.md#access-per-area)). It is separate from `payroll`.

- **Roles.** Like Payroll, only owners and admins reach People and Recruitment
  (`access::role_level`). Personal data of employees and applicants is no wider than pay.
- **An HR manager without pay.** Make them an admin and, as the owner, set **Payroll: None**. They then
  manage profiles, documents and recruitment, and they never see wages, IBANs or pay runs. The reverse is
  **People: None**: payroll without HR files.
- **Self-service.** Any member whose login HR linked to an employee record reaches `people/me`. This is
  usually the **Employee** role, which reaches nothing else but their own expense claims. Self-service is
  outside every area (`Scope::Shell`) because it only ever returns the caller's own record.
- **Why People is an area, not part of Payroll.** HR and payroll are different jobs. Each can be closed on
  its own, and the assistant's People tools are a separate group.

## One employee record

People extends the payroll employee; it does not duplicate it.

- `employees.data` keeps the person and the pay: name, nationality, Emirates ID, labour card
  number, job title, department (also edited in Payroll and used by attendance reports), joining and end
  dates, bank, pay.
- The new `employees.hr_enc` holds the HR profile.
- `employees.user_id` links the employee's own login: the same link time and attendance uses for clocking
  (set here or in **Time → Setup → People**). Revoking the member's access to the company clears the link, so
  inviting them again does not bring self-service back until HR links them again.

People reads and writes the person fields and the HR profile, never the pay. Payroll keeps reading and
writing everything it did. Each side saves under the row lock and keeps the other side's fields.

**Custom fields.** The company's employee fields ([CUSTOMIZATION.md](CUSTOMIZATION.md), record type
`employee`) are the same in both: People's profile and hiring form show them and enforce the required ones
(`422 custom_fields.<key>: required`), and Payroll's form does. Automation rules have the employee twice:
`person` (People's view, people area, never the pay; also `document_expiring`) and `employee` (Payroll's);
a change from either side is heard by both.

**Files.** Files of Files can be linked to an employee or an applicant and show on their page. Such a file is
personal data: only members who reach People see it at all, in Files too ([FILES.md](FILES.md)). The
employees' UAE documents with a file are listed in Files → *From records* for owners and admins who reach
People, opened through People without being copied.

## Adding an employee

**New employee** (and **Hire** in Recruitment) is one flow: the person and the job, then the **pay**. The pay step is
shown only to members who may change pay (owners, and admins whose Payroll access is full); it offers three choices:

- **Set the pay now**: the basic salary (required), the housing, transport and other allowances (optional), and,
  if known, the bank routing code and the IBAN or salary card. Pay is monthly, in AED, from the joining date (WPS
  pays monthly; a joiner's first month is pro rata, [PAYROLL.md](PAYROLL.md#pay-runs)). A part-time contract also asks
  the contracted hours a week. The amounts are checked like Payroll's, before anything adds them up: at most AED 10
  million each, two decimals, the basic above zero (`pay.basic: required | out_of_range | invalid_decimal`, and so on
  for `pay.housing`, `pay.transport`, `pay.other_allowances`, `pay.hours_per_week`; `pay.iban: invalid_iban`,
  `pay.routing_code: invalid`).
- **Later, in Payroll**: the employee shows **Pay details missing** until an owner or admin sets it.
- **Not on payroll**: a partner, a contractor or anyone paid outside payroll (`off_payroll`). They are never in a pay
  run and never show as missing pay; Payroll can put them on payroll later. Pay with it is refused
  (`off_payroll: with_pay`).

The pay goes straight into the Payroll record, sealed with the company key like any pay; People's answer never shows
it. Later changes are Payroll's: `PUT /people/:id` ignores `pay` and `off_payroll`, and Payroll's amendment history
keeps every change after the first ([LEDGER.md → Amendments](LEDGER.md#amendments)). A [change of
pay](PAYROLL.md#a-change-of-pay) still to come shows on the person with its first day (`pay_changes_on`), without amounts and only
to who reaches Payroll. Dates that put service after an approved final settlement are refused (`409 employee_settled`). The audit log records whether the
pay was set (`people.profile_created` and `recruitment.applicant_hired` carry `pay: set | pending | off_payroll`),
never the amounts.

**HR without pay.** A member who reaches People but not Payroll (or only views it) never sees the pay step; sending
`pay` or `off_payroll` is refused (`403 area_restricted`). After saving they are told that pay is set in Payroll by an
owner or admin, and those who may set it get a bell notice.

**Employees without pay yet.** Someone added without pay (by HR, or with "Later"), or whose bank details are still
missing, shows **Pay details missing** (`payroll_ready: false`):

- on the People list and on the person, prominently for those who reach Payroll, with **Set the pay** opening their
  Payroll record (`/payroll?tab=employees&employee=<id>`); others see that Payroll sets it;
- in Payroll → Employees, and in Payroll → Pay runs as the people a run for the chosen month would leave out;
- in the bell of owners and admins who reach Payroll: `pay_missing` with their count, for those not yet gone. Dismissed,
  it comes back once someone else is added without pay.

They are never paid without pay details, and never paid zero:

- a pay run for a month in which they are employed is refused (`409 payroll_details_missing`, the message names each
  of them) until an admin completes the pay, labour card and bank details in Payroll, or marks them not on payroll;
- a payroll register import refuses the row (`employee: payroll_details_missing`; `not_on_payroll` for someone
  marked so).

The labour card (MOHRE person) number is optional in People, because it exists only once the work permit is
issued. Payroll still requires it for the WPS file. A number or an Emirates ID that another current employee has is refused
(`person_id: taken`, `emirates_id: taken`).

## Profile

| Field | Rule |
| ----- | ---- |
| Department, job title | Free text. |
| Manager | Another employee. A loop, even across simultaneous changes, is refused (`manager_id: cycle`). |
| Work email and phone | Set by HR. |
| Personal email, phone, address, emergency contact | Set by HR or by the employee (self-service). |
| Contract type | The work patterns of the Labour Law: full-time, part-time, temporary and flexible (Federal Decree-Law No. 33 of 2021, Art. 7(1)), plus remote work and job sharing (Cabinet Resolution No. 1 of 2022, Art. 5). |
| Start date, contract end | The contract end, if any, cannot be before the start date. Contracts are fixed-term but have had no maximum length since Federal Decree-Law No. 14 of 2022 amended Art. 8, so none is enforced. |
| Probation end | At most six months after the start date (Art. 9). Otherwise `probation_too_long`. Attendance pays no sick leave until then ([ATTENDANCE.md](ATTENDANCE.md#leave)). |
| Notice period | 30 to 90 days (Art. 43(1)). |
| Last working day | The payroll end date. Once it is set, the employee's document reminders stop (see below). |
| Login | A member of the company, linked to one employee at most (`user_id: taken`). |
| Skilled job | Whether the job is skilled as MoHRE classifies the work permit's occupation (`skilled`): the [Emiratisation](#emiratisation) targets of companies of 50 or more count these. |
| Work location | Where the employee spends most of the working time, from each date: the emirate and whether in a Free Zone (`work_locations: [{ from, emirate, free_zone }]`, up to 50). A Qualifying Free Zone Person's Corporate Tax return counts its full-time employees in a Free Zone and its salaries per emirate from it ([CORPORATE-TAX.md](CORPORATE-TAX.md#qualifying-free-zone-persons)); only counts and payroll totals leave People. |

**Org chart.** `GET /people/org-chart` returns the current employees as a tree under their managers. Someone
whose manager left or is unknown appears at the top.

## UAE documents

Each document has:

- a kind;
- a number;
- an issue date and an expiry date;
- an optional note, for example the issuing country or emirate;
- an optional sealed file: PDF, PNG, JPEG or WebP, up to 5 MB, recognised by its content. A PDF with active
  content is refused as on the careers form (`file: active_content`): HR opens these files in the browser. When the
  operator set up a malware scanner (`CLAMD_URL`), a flagged file is refused too (`file: malware`) and nothing of it
  is stored.

The kinds are passport, residence visa, Emirates ID, work permit / labour card, health insurance, unemployment
insurance (ILOE), driving licence and other. When a document becomes current, it replaces the current one of the same
kind, which is kept as history (`replaced`): a renewed ILOE policy replaces the old one. Kind `other` never replaces
anything. People → Documents lists the current employees without a current ILOE policy (every employee must hold one,
Federal Decree-Law No. 13 of 2022, except investors, domestic workers, workers on temporary contracts, those under 18
and retirees receiving a pension); Payroll shows each employee's ILOE category and fines
([PAYROLL.md](PAYROLL.md#unemployment-insurance-iloe)).

### Why these documents are mandatory

Official English translations, read on the official portals except where noted. The Arabic text prevails.

- **Work permit.** No one may work in the UAE, and no employer may employ a worker, without a MOHRE work
  permit (Federal Decree-Law No. 33 of 2021, Art. 6(1)).
- **Residence visa.** A foreigner must leave when the visa or residence permit expires unless it is renewed
  (Federal Decree-Law No. 29 of 2021 on Entry and Residence of Foreigners, Art. 5(5)–(6)). The employer must
  report changes to the foreigner's residence and work data (Art. 5(3)). Employing a foreigner in breach of
  the law costs AED 50,000 per worker, up to AED 5 million (Art. 25). The u.ae portal quotes AED 50 per day of
  overstay; the instrument behind that rate was not found.
- **Emirates ID.** No one may be employed or kept on without the identity card (Federal Law No. 9 of 2006 on
  the Population Register and Identity Card, as amended, Art. 10). Fines are set by the Cabinet up to
  AED 1,000 (Art. 16). The u.ae portal quotes AED 20 per day after one month, capped at AED 1,000.
- **Health insurance.** In Dubai, the employer enrols its employees, pays for the cover, keeps it valid for
  the whole service and shows the policy when residence permits are issued or renewed (Dubai Law No. 11 of
  2013, Art. 9(a)(2) and Art. 10).
  - Abu Dhabi: Law No. 23 of 2005, Art. 5. Not verified; read only in summaries.
  - Since 1 January 2025, a Cabinet resolution has made cover mandatory for private-sector employees in the
    other emirates. The instrument number could not be verified.
- **Records.** The employer must keep each worker's file for at least two years after the end of service
  (Federal Decree-Law No. 33 of 2021, Art. 13(1)). For this reason, documents of leavers are never deleted
  automatically.

### Expiry reminders

The reminder stages are configurable under People → Reminders: up to five numbers of days, by default 60, 30
and 7.

- **Email.** The hourly housekeeping (`people::send_reminders`) emails owners, and admins whose People access
  is not None. Each document sends one email per stage: when it reaches a stage, the smallest configured stage
  at or above its days left. A document added after a stage has passed gets one reminder, never one per
  missed stage.
  - The email holds a count, never names or numbers. The server holds no company key, so it works only from
    plaintext calendar metadata: the document's kind, status and expiry date, plus the stage already sent.
    Contract reminders work the same way.
  - Each round is audited (`people.expiry_reminder`, with the count). Without a mail server, or nobody to
    tell, no stage is spent: the reminder goes out once mail is set up (the bell shows the documents meanwhile).
- **Bell.** `GET /notifications?notices=true` returns `hr_documents: {expiring, pending, certificates,
  emiratisation}` to owners and to admins who reach People. `expiring` counts current documents within the largest
  stage, or expired. `pending` counts uploads waiting for HR, `certificates` the certificates employees asked for. In
  May and November, before MoHRE's deadlines, `emiratisation` counts the Emiratis short of the target (for those who
  reach payroll too; 0 otherwise).
- **Leavers.** Once a last working day is set, in People or in Payroll, the employee's documents stop reminding
  and leave the bell and the report (`reminded = 0`), uploads waiting for HR included. Clearing the date turns
  the reminders back on.
- **Report.** People → Documents lists the uploads to check and the current documents of current employees,
  soonest expiry first, with a filter of 30, 60 or 90 days. The assistant reads the same report
  (`list_expiring_documents`).

## Self-service

HR links an employee to a member's login. This is usually a member invited with the **Employee** role. That
member gets **My profile** (`/c/:cid/profile`; the Employee role sees only it and their expense claims):

- they read their profile, manager, contract dates, work contacts and documents; HR's own notes are left out
  (the onboarding and offboarding checklist, the last working day before HR tells them, the admin-only custom
  fields and Payroll's readiness);
- they update their own contacts and emergency contact (`PUT /people/me`), unless HR changed the record since the page was
  opened (`409 employee_changed`: the page then shows what is saved now). This applies at once and is
  audited (`people.self_updated`), without an approval step: these are their own details;
- they upload a renewed document with its file (`POST /people/me/documents`, 30 an hour). It waits as
  **pending** until HR accepts it, which makes it current and replaces the old one, or refuses it with a
  reason the employee sees;
- they download their own salary slips of approved and paid runs (`payslips` in `GET /people/me`, `GET
  /people/me/payslips/:run_id`; [PAYROLL.md](PAYROLL.md#payslips-and-salary-certificates));
- they ask for a salary or an experience certificate, addressed to a bank, an embassy or "to whom it may concern"
  (`POST /people/me/certificates {kind, addressee?}`, one open request of a kind), see HR's answer (`certificates` in
  `GET /people/me`: pending, issued with its number, or refused with HR's reason) and download what was issued
  (`GET /people/me/certificates/:id`);
- they never reach another employee, the People lists, HR's document routes or anyone else's pay. Requests for
  another record answer `404`, and every other route answers `403`.

## Onboarding, offboarding and assets

Each profile has two light checklists, onboarding and offboarding, of free-text steps that can be ticked.
**Add the usual UAE steps** inserts the common ones in the user's language:

- onboarding: offer letter and MOHRE contract, work permit and visa, Emirates ID, health insurance, salary
  account and WPS details, laptop and access, unemployment insurance (ILOE) subscription;
- offboarding: resignation or termination letter and notice, assets returned, access removed, work permit
  and visa cancelled, insurance cancelled, final settlement.

The **final settlement** step opens Payroll's final settlement for this employee and the last working day
(`/payroll?tab=runs&settle=<id>&last_day=`), where the gratuity (Art. 51), unused leave, notice pay, ticket and
loans are worked out and paid within 14 days (Art. 53; 10 for a death, Art. 15): [PAYROLL.md](PAYROLL.md#final-settlement). People does
not calculate gratuity again.

The **experience certificate** of Decree-Law 33/2021 Art. 13(11) is issued once the settlement is approved
(`POST /people/:id/certificates {kind: "experience"}`): a bilingual PDF numbered per company with the joining
and end dates, total service, job title, last wage and the reason the contract ended, in neutral words. It shows
the wage, so it needs payroll access as well: [PAYROLL.md](PAYROLL.md#experience-certificate).

**Certificates.** The person's **Certificates** tab (for those who reach payroll: certificates show pay) lists what
was issued and what the employee asked for, issues a salary certificate (or an experience certificate after the final
settlement) with an optional addressee, and issues or refuses the employee's requests:
[PAYROLL.md](PAYROLL.md#payslips-and-salary-certificates).

**Assets** list what was given and when it was returned: laptop, phone, car, SIM card, access card or other,
with a description and a serial or plate number.

## Emiratisation

`GET /people/emiratisation?as_of=` (People and Payroll: it counts nationals by their wage) works out MoHRE's targets
for the current employees at that date (default today), shown as a card on People → Employees:

- **Companies of 50 or more employees:** Emiratis in 2% of their skilled jobs by 31 December 2022, one point more each
  half-year (30 June, 31 December), 10% by 31 December 2026, kept after (no later target was announced). The target
  is the skilled jobs × the rate of the next deadline, a fraction counted as one more person: 40 skilled jobs at 10%
  is 4.
- **Companies of 20 to 49 employees in one of the 14 sectors MoHRE listed:** one Emirati in 2024, two from 2025.
- An Emirati **counts** when employed at that date, registered with the GPSSA or the ADPF ([PAYROLL.md](PAYROLL.md#pensions)),
  paid at least the minimum wage for nationals (AED 6,000 by their last approved run, compared as the payroll
  setting says: [PAYROLL.md](PAYROLL.md#minimum-wage-for-uae-nationals)) and, in the larger band, in a skilled job.
  Those who do not count are listed with the reason (`no_pension`, `below_minimum_wage`, `not_skilled`).
- **Settings** (People → Reminders → Emiratisation): the size band when the employees here are not all the work
  permits MoHRE counts (default: from the current employees), whether the company is in a listed sector, and the
  yearly contribution per Emirati missing (default AED 120,000, MoHRE's 2026 figure). The answer gives `shortfall` and
  `fine` (shortfall × contribution).
- Leavers, future joiners and people marked [not on payroll](PAYROLL.md#pay-terms) (partners, contractors) are left out: they
  are not the company's employees. The bell reminds in May and November.
- **Private healthcare facilities of 50 or more** must fill half of the yearly 2% with specialised healthcare professions
  (MoHRE, June 2026; from the second half of 2026, checked from early 2027). The card does not check it: it knows only
  skilled and other jobs.

Example: 60 employees, 40 in skilled jobs, two Emiratis of whom one is paid AED 5,500: one counts, 4 are due by
31 December 2026, 3 are missing. **Not verified** against the resolutions' text (secondary sources): the half-year
steps, the rounding up, the 2026 contribution and the list of sectors; MoHRE's own count from the work permits is the
one that matters.

## Recruitment

### Positions

A position has a title, a department, a location, a contract type, a description and a status: `draft`,
`open` or `closed`. Only open positions are on the careers page. Deleting a position keeps its applicants,
without a position.

### Careers page

An owner or admin publishes it from Recruitment → Careers page. It gets a random link,
`https://<server>/careers/<id>`, to share on the company website. Taking it offline keeps the link and the
key, so applications already sent stay readable.

- **What it shows.** The company's trading name, its brand colour, the open positions and the retention
  period. The company publishes this on purpose, so the snapshot is stored as published. This is a judgement
  call: unlike share links, there is no key in the URL fragment, so the page can be indexed and linked like
  any careers page. Every change to a position, and every change to the retention period, republishes it.
- **The apply form.** Name, email, optional phone and message, a CV, and the consent checkbox.
  - **CV.** PDF, PNG or JPEG, at most 3 MB, recognised by its first bytes and never by its name. A PDF with
    JavaScript, launch actions, embedded files, rich media or XFA forms is refused
    (`cv: active_content`), also when the name is written with `#` escapes or sits in a compressed object
    stream; so is an encrypted PDF, or one whose object streams cannot be read, since it cannot be checked.
  - **Download only.** The app never shows a CV inline; it downloads it as an attachment, under the app's
    strict Content-Security-Policy and `nosniff`. When the operator set up a malware scanner (`CLAMD_URL`,
    [SECURITY-MODEL.md](SECURITY-MODEL.md#other-controls)), every CV is scanned before it is stored: a flagged one is
    refused (`cv: malware`, the applicant sees why) and nothing of it is stored; a scanner that does not answer
    refuses the application (`503 scanner_unavailable`) unless the operator chose otherwise.
- **Spam.**
  - Five tries an hour per address and 200 stored applications a day per page (the honeypot and refused
    forms do not count against the page); over either answers `429`.
  - A honeypot field that people never see: a bot that fills it is thanked and nothing is stored.
  - The position must be open (`job_id: closed`).
- **Sealing.** No member is present to hold the company key. The server therefore seals each application,
  CV included, at once to the careers key pair (X25519); the secret key is sealed with the company key. The
  next owner or admin who lists applicants opens the pending applications into records sealed with the
  company key, as the inbound e-invoice inbox does, ten at a time (each carries a CV of up to 3 MB).

### Pipeline

Automation rules hear an applicant's `stage_changed` (people area).

- **Stages.** Configurable, 2 to 12, by default New, Screening, Interview and Offer. New applicants start in
  the first. A stage that still has active applicants cannot be removed (`stages: stage_has_applicants`).
  Hiring and rejecting are actions, not stages. The stages a company starts
  with are shown in each reader's language until they are renamed.
- **Each applicant** has contacts, a position, a stage, a rating from 1 to 5, an offer (start date,
  monthly salary in AED, note), notes with author and time, the CV and the time consent was given. Applicants
  can also be added by hand, with an optional CV.
- **Interviews** have a date and time (UAE time), a length, a place and interviewers chosen from the
  members. With **email**, the applicant gets an invitation and the interviewers a note, sent through the
  company's mail server ([SMTP](API.md#company-email-server-smtp)), else the instance's. Both are bilingual. Letters to
  applicants have the company's name as the sender, and an answer goes to the company's email address (else to whoever
  sent them).
- **Reject.** Optionally emails a short, polite bilingual note, with an optional personal message.
- **Hire.** Opens a form prefilled from the application and the offer: name, personal email and phone, start
  date, and the position's title, department and contract type, with the pay step of
  [Adding an employee](#adding-an-employee) (the offer's salary shown beside it). It creates the employee profile,
  marks the applicant hired and links the two.
- **Erase.** Deletes an applicant and their CV for good, at once.

### Privacy and retention (UAE PDPL)

The Personal Data Protection Law is Federal Decree-Law No. 45 of 2021. Read on uaelegislation.gov.ae, it
provides:

- **Art. 5** sets the principles that applications follow here:
  - personal data is collected for a specific and clear purpose and not used in a way incompatible with it
    (Art. 5(2));
  - it is limited to what is necessary (Art. 5(3));
  - it is kept securely (Art. 5(6));
  - it is not kept once the purpose is exhausted, unless anonymised (Art. 5(7)).
- **Art. 4(8)** allows processing without consent for employment obligations; it applies to employees.
- **Applicants are not yet employees**, so the careers form asks for consent (Art. 6: clear, provable,
  withdrawable). The consent text names the company, the purpose (assessing the applicant for this position),
  the retention period, and the rights to see, correct and delete (Art. 13 and Art. 15).
- **Retention.** Rejected applicants and their CVs are deleted automatically by the hourly housekeeping once
  the company's retention period has passed after the decision (`recruit::purge`, default 180 days, between
  30 and 1,095).
  - This needs no key: it works from the status and the decision time.
  - Each purge is audited per company with the count (`recruitment.applicants_purged`).
  - **Erase** deletes anyone earlier, as Art. 15 allows.
  - Hired applicants stay linked to their employee record.
- **Data protection.** Applicant data is sealed: the sealed application, then the company key. Plaintext
  columns hold only identifiers, the status, the stage id and dates.
- **Scope of the law.** The PDPL does not apply to companies in free zones with their own data protection law,
  such as DIFC and ADGM (Art. 2(2)(g)). Its Executive Regulations had not been issued as of December 2026.
  Settings the law may later fix are configurable here: the retention period and the consent text, which is
  built from the retention period.

## Assistant and MCP

Three read tools, for owners and admins, in the People area:

- `list_people`: HR profiles, without pay;
- `list_expiring_documents`: documents expiring within `days` (default 60) or expired, and the uploads
  waiting for approval;
- `list_applicants`: positions, and applicants with stage, status, rating and next interview.

## Hooks for time and attendance

Time and attendance and leave build on the same employee:

- the employee's id (`employees.id`);
- the profile (`people::Person`, `people::load_all`);
- the employee's own login (`employees.user_id`, with `people/me` for self-service and `attendance/me` for
  clocking);
- the People area for HR screens.

People keeps no schedules, attendance or leave: those are Time and attendance's ([ATTENDANCE.md](ATTENDANCE.md)).

## API

Everything is under `/api/companies/:cid`. Owners and admins only, area `people`, except `people/me`.

| Method and path | What |
| --------------- | ---- |
| `GET`, `POST /people` | Profiles, without pay (`payroll_ready`, `off_payroll`). Create one: `name`, `nationality`, `joining_date` required; HR fields as above; `user_id` links a login; `custom_fields` (employee fields, required ones enforced); optional pay terms `pay: {basic, housing?, transport?, other_allowances?, routing_code?, iban?, hours_per_week?}` or `off_payroll: true`, from members with full Payroll access only (`403 area_restricted` otherwise; [Adding an employee](#adding-an-employee)). |
| `GET`, `PUT`, `DELETE /people/:id` | A profile with its `documents`; `PUT` with the `updated_at` it was read with is refused when the person changed since, here, in Payroll or by linking their login in Time (`409 employee_changed`, nothing saved; left out, the last write wins); `DELETE` as Payroll's (refused with payroll history). |
| `GET /people/org-chart` | `{roots: [{id, name, designation, department, reports: […]}]}` |
| `GET`, `PUT /people/settings` | `{reminder_days, retention_days, stages: [{id, name}], emiratisation: {band: large \| small \| null, listed_sector, fine}}` |
| `GET /people/emiratisation?as_of=` | `{as_of, employees, skilled, band, applies, deadline, rate, target, emiratis, counted, not_counted: [{employee_id, name, reason}], shortfall, fine_per_emirati, fine}`; needs the payroll area too. |
| `POST /people/:id/documents` | Add a current document: `kind`, `number`, `issued_on`, `expires_on`, `note`, `file` (data URL), `filename`. |
| `GET`, `POST /people/:id/certificates` | `POST {kind: experience \| salary, addressee?, request_id?}`: a numbered certificate (PDF; `409 no_settlement` before an approved final settlement, `409 employee_left` for a leaver's salary certificate and `409 not_joined_yet` before the joining date (it says the person is employed), `409 not_requested` for a request already answered); `GET`: issued and requested ones (`status`, `number`, `addressee`, `note`, `issued_at`, `issued_by`). Needs the payroll area too. Audited as `people.certificate_issued`. |
| `POST /people/:id/certificates/:cert/reject` | `{note?}`: refuses an employee's request (`people.certificate_rejected`). |
| `GET /people/documents` | Current and pending documents of current employees, with `employee_name` and `days_left`, soonest first. |
| `PUT`, `DELETE /people/documents/:doc` | Edit (a new expiry date restarts the reminders) or delete. |
| `GET /people/documents/:doc/file` | The file. |
| `POST /people/documents/:doc/approve`, `/reject` | Decide an employee's upload; `reject` takes `{note}`. `409 not_pending` once decided. |
| `GET`, `PUT /people/me` | Self-service: own profile with `manager_name` and `documents`, without `checklist`, `end_date`, `custom_fields`, `payroll_ready` and `off_payroll`; `PUT` takes the contact fields and the `updated_at` read (`409 employee_changed`; left out, the last write wins). `404 no_profile` when nothing is linked. |
| `POST /people/me/documents`, `GET /people/me/documents/:doc/file` | Upload a renewed document (`pending`, file required); read own files. |
| `GET /people/me/payslips/:run_id` | Own salary slip (PDF) of an approved or paid run; `404` otherwise. `GET /people/me` lists them (`payslips`). |
| `POST /people/me/certificates`, `GET /people/me/certificates/:id` | Ask for a certificate (`{kind, addressee?}`, `409 already_requested`; 10 an hour); download an issued one. `GET /people/me` lists them (`certificates`). |
| `GET`, `POST /recruitment/jobs`, `PUT`, `DELETE /recruitment/jobs/:id` | Positions: `title`, `status`, `department`, `location`, `contract_type`, `description`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| `GET`, `POST`, `DELETE /recruitment/careers` | The careers page: `{enabled, active, url, refreshed_at}`; `POST` publishes; `DELETE` takes it offline. |
| `GET`, `POST /recruitment/applicants` | The pipeline (opens sealed applications first); add one by hand (`cv` optional). |
| `GET`, `PUT`, `DELETE /recruitment/applicants/:id` | One applicant with notes, interviews, offer; edit (active only); erase. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| `GET /recruitment/applicants/:id/cv` | The CV, as an attachment. |
| `POST /recruitment/applicants/:id/notes` | `{text}` |
| `POST /recruitment/applicants/:id/interviews` | `{at: "YYYY-MM-DDTHH:MM", minutes, location, interviewers: [user ids], notify}`; answers `emailed`. Letters to applicants count toward the company's 200 letters an hour to customers (`429 rate_limited`, nothing saved). |
| `POST /recruitment/applicants/:id/reject` | `{notify, message}`; answers `emailed`. |
| `POST /recruitment/applicants/:id/hire` | A profile as for `POST /people` (pay terms included), prefilled from the application where empty; answers `{applicant, employee}`. `409 not_active` if already decided. |

Public routes, without a session:

- `GET /api/careers/:id`: the published page, `{company, brand_color, retention_days, jobs}`;
- `POST /api/careers/:id/apply`: `{job_id, name, email, phone, message, cv, cv_name, consent, website}`.
  Answers `202 {received: true}`, `422` with field errors, `429` past the limits, or `404` when the page is
  unknown or offline.

**API tokens.** A `full` scope is needed to:

- publish the careers page;
- schedule an interview or reject with `notify: true` (an email goes out);
- accept an upload (`approve`);
- link or unlink an employee's login (`user_id`), which decides whose record self-service and the clock show;
- delete anything;
- change the settings.

## Backup and key rotation

- **Full backup.** It includes `employees.hr_enc`, `employee_documents` with their files, `people_settings`,
  `job_positions` and `applicants` with their CVs. Employees' login links (`employees.user_id`) are kept only
  for members the restoring member shares a company with, as for every link to a member. It leaves out:
  - the careers page and its key (`careers`): publish it again;
  - applications still sealed to it: open them by listing applicants before the backup.
- **Key rotation.** Rotating the company key re-encrypts every new sealed column, including the careers
  secret key.

## Limitations

- **Malware scanning only with the operator's scanner.** CVs and documents are always checked by type, size and
  (PDF) active-content names, and a malware scanner checks them only when the operator set one up (`CLAMD_URL`, a
  ClamAV daemon). Files are only ever downloaded, never shown inline from an applicant.
- **No calendar invitation.** Interview emails carry the date and time as text; there is no `.ics` file.
- **Email reminders give a count only.** The bell and the report show which documents.
- **Unverified instruments.** The Abu Dhabi health insurance article and the 2025 northern emirates
  resolution, as noted above.
