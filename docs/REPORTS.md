# Custom reports and management packs

Besides the fixed reports (profit and loss, balance sheet, trial balance, general ledger, budgets, VAT,
consolidation), a member builds **custom reports**: a table over one data source, filtered, grouped and
totalled, with an optional chart. Owners and admins bundle saved reports and the main statements into
**management packs** that are emailed as PDF and Excel on a schedule: weekly, monthly, quarterly or
yearly.

Code: `backend/src/reports.rs` (sources, the query engine, saved reports, exports),
`backend/src/packs.rs` (packs, schedules, delivery), `io.rs` (XLSX), `pdf.rs` (`pdf::tables`), migration
`0040_custom_reports.sql`. UI: **Accounting → Custom reports** (list), `/c/:cid/reports/:id` (builder),
**Settings → Management packs** (owners and admins).

## Custom reports

### Sources and fields

There is no query language and no SQL from users. Each source is a fixed list of fields (the allow-list
in `reports::SOURCES`, served by `GET …/custom-reports/sources`), filled from the records the app already
decrypts for its own pages. Every column, filter, grouping, total and sort key of a definition is checked
against that list on the server (`reports::check`); anything else is a `422` field error.

| Source | One row per | Notes |
| --- | --- | --- |
| `invoices` | invoice or credit note (drafts included) | status `draft`, `unpaid`, `partial`, `paid`, `overdue`, `written_off` (zero balance with an unrecovered write-off, also available in the status filter); credit notes count negative; balance, due date and days overdue as the invoice list and the ageing have them today (a payment dated ahead counts from its day, released retention is due from its release); AED at the document's rate; net (AED) and VAT (AED) as the ledger posts them: on a margin-scheme sale the VAT on its margins and the rest of the price, on a disclosed agent's invoice none (the principal's sale, so net + VAT is less than the total there) |
| `expenses` | booked expense | expenses waiting for approval or rejected stay out, as in the books; supplier credit notes count negative |
| `payments` | payment received on an issued invoice | AED at the settlement rate including rounding, excluding applied credit and pre-cutover settlements |
| `customers` | customer | issued invoices, accrual sales net of VAT and credits (advances count on the final invoice, excluding deemed supplies, agent sales and asset disposals) and balance due today (open invoices less open credit notes, a payment dated ahead from its day, so negative when the customer is in credit); no dates |
| `postings` | debit or credit line of the ledger | on the company's accounting basis; payroll postings (monthly totals) only for members who have them in their books (owners, admins, accountants and viewers granted payroll totals: [SECURITY-MODEL.md → Access per area](SECURITY-MODEL.md#access-per-area)), as in every ledger report |
| `vat` | VAT category of an issued document, or an expense | documents by tax point, expenses by date, without documents brought over from another app or billed as a disclosed agent, and a margin-scheme sale at its price less the VAT on its margins and that VAT (as the VAT return counts them) |
| `time` | time entry | hours, billable value (project currency), cost (AED), status `unbilled`, `billed`, `non_billable`, `running` |
| `payroll` | pay run line | **owners and admins only**, like the payroll pages (the payroll totals grant does not open it: the lines are per employee) |

The `invoices`, `expenses` and `customers` sources also offer the company's custom fields of sales
documents, purchases and customers as `cf.<key>` (links excepted; [CUSTOMIZATION.md](CUSTOMIZATION.md#lists-exports-imports-reports)).
A saved report that uses a custom field deleted since answers `422 columns.N: invalid` until it is edited.
The `postings` source also has a field per tracking dimension, `dim.<id>`, labelled with its name, to group or filter
by a value's name ([DIMENSIONS.md](DIMENSIONS.md#reports)); a line shared between values is a row per value with its
share, so grouping by a dimension gives the columns of the P&L by that dimension.

Field kinds: `money` (AED or ledger amounts), `amount` (in the record's own currency), `number`, `date`,
`text`, and `id` (filters only). Amounts in a record's own currency are added up only where every record
has the same currency; elsewhere the total stays empty instead of adding dirhams to dollars.

### Definition

```ts
type ReportDef = {
  name: string;                  // 1–100 characters
  source: "invoices" | "expenses" | "payments" | "customers" | "postings" | "vat" | "time" | "payroll";
  columns: string[];             // fields listed one row per record (required without grouping, at most 20)
  filters: {
    period?: "all" | "this_month" | "last_month" | "this_quarter" | "last_quarter"
           | "year_to_date" | "last_year" | "custom";
    from?: string; to?: string;  // YYYY-MM-DD, for "custom"
    customer: string[];          // customer ids
    status: string[]; category: string[];
    account: string[];           // account codes
    currency: string[];          // each list: up to 50 values; empty means all
  };
  group_by?: string | null;      // "month", "quarter" or a grouping field of the source
  aggregates: { func: "count" | "sum" | "avg"; field?: string }[]; // 1–6 with a grouping; sum/avg of numeric fields
  sort?: { field: string; desc: boolean } | null;                  // a column key of the result
  chart?: { kind: "bar" | "line"; column: string } | null;         // a total column; needs a grouping
};
```

- **Relative periods** are worked out on the day the report runs (UAE time). Months and quarters are
  calendar ones; "year to date" and "last year" follow the
  [financial year](LEDGER.md#financial-years), as Budgets do. A source without dates (`customers`) refuses a period.
- **Value filters** apply only where the source has the field (`filters.account` on invoices is
  `not_supported`).
- **Grouping** by month (`2026-11`), calendar quarter (`2026-Q4`) or a field; accounts group as
  "code name". Totals: count, sum, average (rounded half away from zero to 2 decimals). A grand total
  row covers every filtered record.
- **Sorting** by any result column; by default groups ascending, records newest first.
- **Limits**: a run or an export returns at most 5,000 rows (`truncated: true` and `count` tell when
  more matched); the builder's preview shows the first 200.

### API

All under `/api/companies/:cid`. Reading needs any role; building, saving and exporting need accountant or
above (exports like the CSV exports of Import and export). Payroll reports exist only for owners and
admins: others get `403` when building one and `404` for a saved one.

| Method | Path | Role | Body / query → result |
| --- | --- | --- | --- |
| GET | `/custom-reports/sources` | viewer | `{periods, sources: [{key, label, admin, allowed, date, fields: [{key, label, kind, group, values}]}], max_rows, preview_rows}` |
| GET | `/custom-reports` | viewer | `SavedReport[]` (payroll ones for owners and admins only) |
| POST | `/custom-reports` | accountant | `ReportDef` → `201 SavedReport` |
| GET / PUT / DELETE | `/custom-reports/:id` | viewer / accountant / accountant | `SavedReport` / `ReportDef` → `SavedReport` / `204`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/custom-reports/preview` | accountant | `ReportDef` (no name needed) → `Output` (200 rows) |
| GET | `/custom-reports/:id/run` | viewer | `Output` (5,000 rows) |
| GET | `/custom-reports/:id/export?format=csv\|xlsx\|pdf` | accountant | the file; `422 format: invalid` |

```ts
type SavedReport = ReportDef & { id: string; updated_at: string;
  saved_by: "owner" | "admin" | "accountant" | null };   // role of whoever last saved it; set by the server
type Output = {
  columns: { key: string; field: string; func: "sum" | "count" | "avg" | null;
             kind: "text" | "date" | "money" | "amount" | "number"; label: string }[];
  rows: (string | null)[][];      // decimals as strings, dates YYYY-MM-DD
  totals: (string | null)[] | null;
  count: number; truncated: boolean;
  from: string | null; to: string | null;   // the period the filter resolved to
};
```

Field errors (`422 fields`): `source: invalid`, `columns: required | too_many`, `columns.N: invalid`,
`filters.period: invalid | not_supported`, `filters.from|to: required | invalid_date | out_of_range`,
`filters.<name>: not_supported | too_many`, `group_by: invalid`, `aggregates: required | too_many |
requires_group`, `aggregates.N: invalid`, `sort.field: invalid`, `chart: requires_group`,
`chart.kind|column: invalid`, `name: required | too_long`.

Exports reuse the app's CSV writer (UTF-8 with BOM, every cell quoted, formulas neutralised), an XLSX
writer whose text cells are inline strings (never formulas) and the server PDF renderer (IBM Plex Sans
Arabic, A4, header row repeated on every page). Column titles in files are English. In a table's XLSX a column is
numeric when every value is a number, except identifiers a spreadsheet would show otherwise: whole numbers of more
than 11 digits (a TRN would read 1.00123E+14) and digits with a leading zero stay text.

## Management packs

A pack is a name, saved reports and/or standard statements, a period, a schedule, recipients and
formats. Owners and admins manage packs under **Settings → Management packs**.

| Statement | Content (AED, from the ledger on the company's accounting basis) |
| --- | --- |
| `profit_and_loss` | the profit and loss statement of **Accounting → Reports** (IFRS for SMEs, IAS 1 or IFRS 18 as the company's framework and the year say; [LEDGER.md](LEDGER.md#financial-statements)) |
| `balance_sheet` | the classified balance sheet at the period end; earnings of the current and of earlier financial years shown apart |
| `cash_flow` | the statement of cash flows by the indirect method (operating, investing and financing activities, the effect of exchange rates, cash at the start and at the end), the same as the report in the app ([LEDGER.md](LEDGER.md#cash-flows)) |
| `changes_in_equity` | share capital, retained earnings and other equity at the start, the profit, what each equity account moved and the end, for the period alone ([LEDGER.md](LEDGER.md#financial-statements)) |
| `cash_forecast` | the 13-week cash-flow forecast from the day the pack is made: each week's opening, in, out and closing balance ([below](#cash-flow-forecast)); expected, never booked |
| `aged_receivables` | open invoice balances at the period end by customer and currency: not yet due, 1–30, 31–60, 61–90 and over 90 days past due, less credit notes not yet applied or refunded (as "not yet due") and what was written off as a bad debt, with the AED total, the receivables account 1100 and the difference; payments dated after the period end are ignored ([STATEMENTS.md](STATEMENTS.md#ageing-aged-receivables-and-payables)) |
| `aged_payables` | the same for bills and supplier credit notes by supplier, reconciled with payables (2000) and what stock receipts and landed costs booked before their bill |
| `vat_summary` | the VAT 201 boxes as the return would prefill them for the period (Federal Decree-Law No. 8 of 2017 on VAT and its Executive Regulation; box layout as in EmaraTax), before return adjustments; a summary, not a filed return |

**Period** of a pack sent on day *D*: `last_month` and `last_quarter` are the last full calendar month or
quarter before *D*; `year_to_date` runs from the start of the financial year to the day before *D*;
`last_year` is the last full financial year before the one *D* is in. Saved reports in a pack use this
period instead of their own (except sources without dates). The three statements show the period **beside the one
before** (IAS 1.38), with the change and its percentage: the month, quarter or whole financial year before, and for the year
to date the same days a year earlier.

**Schedule** (the FTA Requirements Document asks for reports configured "weekly, monthly, quarterly,
annually", RD 3.2.4 item 12): weekly on a weekday (1 Monday … 7 Sunday), monthly on day 1–28, quarterly on
day 1–28 of January, April, July and October (after each calendar quarter, with `last_quarter`), or
yearly on day 1–28 of a chosen month (`month`, 1–12; with `last_year`, the month after the financial year
ends). `next_run` is the first scheduled day after the day the pack was saved.

**Recipients**: members (current members with key access; someone who left, or whose access awaits an
admin's re-grant after a password reset, is skipped) and outside addresses, at most 20 in total. An
address that belongs to a member counts as that member (their role, or skipped without key access). Each
recipient gets their own message, so outside recipients never see other addresses. **Formats**: one
PDF with every table, and/or one workbook with a sheet per table.

### When packs are sent

The server holds no company key on its own, so packs go out from `POST /api/companies/:cid/automation/run`:
the app calls it when a member (accountant or above) opens the company, and a scheduler can call it with
a full-scope API token. A due pack (`next_run` on or before today) is claimed by moving `next_run` to the
next scheduled day in one conditional update (`… WHERE next_run <= today`), so two visits or two
instances never send it twice, then sent once for the latest scheduled day. Scheduled days missed while
nobody opened the app are not sent again, nor is a claimed run that failed; one pack's failure does not
stop the others or the automation run.

Whoever's visit produced it, each recipient gets the pack as they see the books: payroll reports go only
to owners and admins and to the outside addresses, which only an owner or admin can set; payroll postings
in the statements and in ledger reports go to them and to accountants and viewers granted payroll totals.
Other accountants and viewers get the pack without payroll reports and with the books as their ledger
reports show them. A saved report in a pack shows at most what its last saver sees (`saved_by`, and
`saved_payroll`: whether payroll postings were in that saver's books, by the role when absent; reports
saved before `saved_by` was recorded count as an accountant's, payroll reports as an admin's), so a
member without payroll totals who edits a report an admin's pack uses (e.g. switches it to `postings`)
cannot make the pack carry payroll until an owner, an admin or a granted member saves it again. The
visiting member
gets only counts back (`{"packs": {"sent": n, "failed": n}}`), never the content. A pack with no table
left for a recipient (every saved report deleted, or only payroll reports for an accountant) is not
sent to them: the delivery is `failed` or `partial` with `build_failed`.

Mail goes through the company's SMTP server when one is configured, else the instance server
(`mail.rs`, `smtp.rs`). Without either the delivery is recorded as `failed` with `email_off`.

### Security

- Pack and report definitions are sealed with the company key (AAD `report_packs:id`,
  `custom_reports:id`), re-encrypted on key rotation and included in the full backup.
- Plaintext: ids, `report_packs.next_run` (like a recurring invoice's next run) and the delivery history
  (`report_pack_deliveries`: trigger, period, status, an error category, recipient count, who triggered
  it). No figures, names or addresses.
- Audit entries carry identifiers and counts only: `custom_report.created|updated|deleted|exported`
  (`report_id`, `format`), `report_pack.created|updated|deleted` (`pack_id`, number of outside
  addresses), `report_pack.sent` (`pack_id`, `delivery_id`, `trigger`, `status`, `recipients`,
  `external`).
- Sending outside the company is an external effect: through an API token, creating or changing a pack
  with outside addresses needs the **full** scope (`403 insufficient_scope` otherwise), and so do
  **Send now** (`POST …/report-packs/:id/email`, a critical path for every token) and the automation
  run. "Send now" is limited to 20 sends per company per hour.

### API (owners and admins)

| Method | Path | Body → result |
| --- | --- | --- |
| GET | `/report-packs` | `Pack[]`, each with its last delivery |
| POST | `/report-packs` | `PackDef` → `201 Pack` |
| GET | `/report-packs/:id` | `Pack` with the last 20 deliveries |
| PUT | `/report-packs/:id` | `PackDef` → `Pack` (the schedule restarts from today). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| DELETE | `/report-packs/:id` | `204` |
| POST | `/report-packs/:id/email` | **Send now**, for the period as of today → `Delivery`; the schedule is unchanged |

```ts
type PackDef = {
  name: string;                                   // 1–100 characters
  reports: string[];                              // saved report ids, up to 20
  standard: ("profit_and_loss" | "balance_sheet" | "cash_flow" | "changes_in_equity" | "cash_forecast" | "aged_receivables" | "aged_payables" | "vat_summary")[];
  period: "last_month" | "last_quarter" | "year_to_date" | "last_year";
  schedule: { every: "week" | "month" | "quarter" | "year"; weekday: number; day: number; month?: number };
  members: string[];                              // user ids of current members
  emails: string[];                               // outside addresses (stored lower-case)
  formats: ("pdf" | "xlsx")[];
};
type Pack = PackDef & { id: string; next_run: string; deliveries: Delivery[] };
type Delivery = { id: string; at: string; trigger: "schedule" | "manual";
  status: "sent" | "partial" | "failed"; error: "email_off" | "no_recipients" | "send_failed" | "build_failed" | null;
  recipients: number; period_start: string; period_end: string };
```

Field errors: `name`, `reports: required | too_many`, `reports.N: invalid`, `standard.N: invalid`,
`period: invalid`, `schedule.every: invalid`, `schedule.weekday | schedule.day | schedule.month: out_of_range`,
`members: required`, `members.N: invalid`, `emails.N: invalid_email | invalid`, `emails: too_many`,
`formats: required | invalid`.

## Cash-flow forecast

*Accounting → Cash-flow forecast* (`forecast.rs`): from today's accrual balance of assets classified as
cash in the statement of cash flows, including undeposited funds, the money expected in and out, week by
week for 13 weeks (`weeks` 1–26) or month by month (`months` 1–12, the first from today to the month's end), each
period's opening, in, out and closing balance. Payments and refunds already recorded for a future
date enter on that date at their actual AED value. Only the remaining unpaid amount follows the
due date, customer delay or promised date. Nothing is posted.

| Source | Expected |
| --- | --- |
| `receivable` | open invoices (less open credit notes) on their due date, in AED at their rate; with *Paid as late as usual* (`delay`) moved by the customer's average days late on invoices it paid in full |
| `payable` | open bills on their due date. With bank access, sent transfers use their execution date, frozen rate and remaining net amount after supplier credits |
| `recurring` | the next runs of recurring invoices and bills, with the company's payment terms |
| `payroll` | approved runs on their pay day, recorded future payments once on the payment date, and the months after the latest run at its net, on the 1st of the next month |
| `tax` | Unpaid assessed VAT, excise and Corporate Tax, plus VAT due within the horizon at the approved amount or current filing preview, including saved adjustments. The representative pays group VAT and members pay only for their own days outside the group (VAT Executive Regulation Arts. 12 and 64). |
| `loan` | facility instalments ([FACILITIES.md](FACILITIES.md)) |
| `cheque` | cheques waiting to clear, on their date (AED, excluding security cheques). One recorded without its document takes the place of its party's open AED documents of the forecast up to its amount, earliest first, then of its recurring AED invoices or bills not made yet, nearest to the cheque's date (rent cheques recorded next to the recurring rent bill count once) |
| `booked` | everything else the books already hold for a coming day, once, on that day: bank lines entered or booked by hand, journals, expense claims, assets bought or sold. A transfer between cash accounts is nothing. It takes the place of the plan it pays: a loan instalment entered ahead (matched to the loan, or a journal on 2610), VAT, excise or Corporate Tax paid from 2100, 2150 or 2600, salaries paid from 2200, earliest first |
| `manual` | what-if items (`POST /ledger/forecast-items { date, amount, description, scenario? }`, sealed): positive in, negative out; with a `scenario`, only when that scenario is chosen. An item with `document_id` (no amount) moves an open invoice's or bill's expected date instead (the last move wins) |

What is overdue is expected today. A member sees only the sources of the areas they reach (sales, purchases,
payroll totals, tax, bank). The report names the first period below zero (`shortfall`) and below the
**low-balance alert** (`low`): owners and admins set it (`PUT /ledger/forecast-settings { low_balance }`), and the
dashboard then warns of the week the forecast falls below it (`cash_low`). Downloads: `format=csv|xlsx|pdf`; the
pack statement `cash_forecast`.

Limits: Corporate Tax of a year not yet filed is not estimated; cheques in another currency, card balances and
deposits under margin are left out.

## Limits

- Reports run in memory over the decrypted records (like the dashboard and the ledger), capped at 5,000
  result rows; companies with hundreds of thousands of documents would need stored aggregates.
- Column titles in exports and packs are English; the app shows them in the interface language.
- One data source per report (no joins), no formulas or calculated columns.
- Charts appear in the app only, not in the PDF.
- The XLSX is a stored (uncompressed) zip; a pack of a few thousand rows stays well under a megabyte.
