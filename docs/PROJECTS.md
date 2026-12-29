# Projects and time tracking

Projects collect the time and costs of a piece of work for a customer. Members log time by hand,
with a timer or in a weekly timesheet. Expenses and invoice lines can be tagged to a project.
Unbilled time and expenses become a draft invoice in one step, and each project shows its revenue,
costs, margin and budget use.

Code: `backend/src/projects.rs`, migration `0016_projects.sql`, UI `web/src/routes/c/[cid]/projects`,
`web/src/lib/components/{ProjectForm,ProjectTimer,Timesheet,TimeEntryForm}.svelte`, pickers in
`InvoiceEditor.svelte` and `ExpenseForm.svelte`.

## Billing methods

| `billing` | Time is invoiced | Rate |
| --------- | ---------------- | ---- |
| `project_rate` | by the hour | `hourly_rate` (required) |
| `member_rate` | by the hour | the member's `rate`, else `hourly_rate` |
| `fixed_fee` | no: invoice instalments of `fixed_fee` | – |
| `non_billable` | no | – |

Each time entry keeps a snapshot of its billing rate and cost rate when it is logged, so changing a
rate later does not reprice old work. A memo or duration edit, including a timesheet correction,
preserves those rates. Choose **Use current billing and cost rates** (`reprice: true` on PUT) to
price the entry again. Moving the entry uses the destination project's rates and currency.
Time can be tracked without a rate, but billing fails for the entire selection if a billable entry
has no recorded rate (`422 entry_ids missing_rate`). Set a member or fallback rate and reprice that entry.
The project currency stays fixed while the project has time entries. Billable projects need a customer.

## Data and encryption

| Table | Plaintext | Encrypted (`data`, company key, AAD `table:id`) |
| ----- | --------- | ----------------------------------------------- |
| `projects` | id, company, timestamps | name, code, customer, status, billing, currency, rates, fee, budgets, dates, notes, VAT category and exemption reason, member rates, R&D pre-approval |
| `time_entries` | id, company, project, member, billing invoice, timer start, timestamps | date, minutes, task, description, billable, rate and cost rate snapshots |
| `project_time_billings` | company, invoice, entry id and version | – |
| `project_expense_billings` | expense id, company, invoice id, project id, purchase line numbers, invalidation time | – |

Both `data` columns are re-encrypted on key rotation (`projects::ROTATED`) and included in the full
backup. Projects are archived, never deleted.

**What is billed.** An entry or expense is billed as long as an invoice, or its re-issued copy, holds it:

- a draft holds it until it is deleted;
- an issued invoice holds it until credit notes, one or several, took back all of its consideration. A part credit
  frees nothing. The credit note that completes it frees the work in the transaction that issues it (audited
  `project.work_released`): the time can be corrected, deleted and billed again;
- **credit and re-issue** passes the work to the copy, which holds it by the same rules.

Two invoices never hold the same entry or purchase line. Work of an invoice that was credited in full without freeing
it is released on the next `POST /automation/run` (`repaired.projects`).

Deleting a draft releases the work but preserves its original links. Restoration
and issue recheck the entry versions and expense allocations. If released time has changed, disappeared
or been billed elsewhere, or the costs are no longer available, the draft is refused
(`409 project_work_changed`). Changing the project, position or AED net of a released purchase line
invalidates that draft’s allocation. Make a new draft for the corrected work. Editing notes or
another project’s share leaves the allocation intact. Billed entries cannot be edited or deleted.

The purchase project is the default for its lines. Choose a different project on a line to
override it or leave the purchase project blank and tag individual lines. To combine lines,
choose the same project on each. The editor keeps each line’s VAT attribution, Corporate Tax
classification and employee-benefit evidence when you update its project or the purchase notes.
Invoice lines also accept `project_id`. An unknown project id
is never counted.

## Roles

- Every member, viewers included, logs, edits and deletes **their own** time, and runs their own timer
  and timesheet.
- Accountants and above manage projects, log or change anyone's time (`user_id`) and create invoices.

## Timer

One running timer per member (a partial unique index), stored as a time entry with `running_since`.
Starting a timer stops and saves a running one first. Stopping writes the duration rounded up to the
minute, at least 1 and at most 24 hours (a forgotten timer is capped; edit it afterwards). The timer
lives on the server, so it survives reloads, other devices and the AI assistant.

## Invoicing unbilled work

`POST /projects/:id/invoice` creates a **draft** invoice for the project's customer in the project
currency:

- one line per **task and rate** (on `member_rate` projects also per member), in the order the work
  was first done. The net is the minutes of its entries together at its rate, rounded to the fils.
  Lines use hours (`HUR`) when exact, otherwise minutes (`MIN`). If a four-decimal minute price would
  change the net, one service (`C62`) states the minutes and hourly rate in its description. VAT is
  calculated on the resulting net (VAT Executive Regulation Art. 61).
- one line for the unbilled share of each selected expense in this project, converted from AED at `exchange_rate`
  for non-AED projects. A split purchase can be billed independently to each project. While the invoice
  or draft is live, a billed purchase line keeps its position, project and AED net (`409 project_cost_billed`).
  You can still change unbilled lines and notes. Older invoices with an
  ambiguous project still reserve the full expense. Supplier credit notes lower the project's cost but are not re-billed, nor are releases of
  imported goods from a customs suspension (see Limits);
- for fixed-fee projects, one line for `fixed_amount`.

Lines carry the project's VAT category (with its exemption reason on an exempt `E` project) and
`project_id`; those for time and expenses also `project_work: true`, which keeps them out of the fixed fee. A project cannot use the domestic reverse charge (`AE`), which covers listed goods only
(Decree-Law Art. 48). The draft is created and the entries and expenses are marked billed in one
transaction; if another request billed some of them first, nothing is created and the call fails with
`409 already_billed`. Selected entries are locked and checked against the versions used to price them.
Send `entry_versions` (entry id to `updated_at`) to check the versions shown when selecting time as well.
A changed entry returns `409 time_changed`. A repeated id is `422 entry_ids/expense_ids invalid`. An entry billed while it is
being edited or deleted keeps its invoice (`409 billed`: delete the draft, or credit the issued invoice in full).

## Profitability

All amounts in AED, net of VAT, except where noted.

| Figure | Meaning |
| ------ | ------- |
| `revenue` | project lines on issued invoices, minus those on credit notes |
| `draft` | project lines on draft invoices |
| `unbilled_time` | unbilled billable time at its rates, as an invoice of all of it would bill it (project currency) |
| `unbilled_expenses` | tagged expenses not re-billed yet |
| `expenses` | all tagged expenses |
| `time_cost` | hours × each entry's cost rate |
| `stock_cost` | cost of the goods from stock on its invoice lines, order lines and credit notes ([Goods from stock](#goods-from-stock)); `null` for a member who may not see it |
| `margin` | `revenue − expenses − time_cost − stock_cost` (`margin_percent` of revenue); `null` with a hidden `stock_cost` |
| `used_amount` | time at its billing rate (or its cost rate when not billed hourly) plus expenses and goods from stock, in AED, compared with `budget_amount`. On a project in another currency the billable time is converted at the company's exchange-rate provider's rate of the day (the project's `fx`, [FX-RATES.md](FX-RATES.md)); `null` when no rate could be had, never a sum of two currencies, and with a hidden `stock_cost` |
| `hours_used_percent`, `amount_used_percent` | budget burn |
| `fee_remaining` | fixed fee minus what its invoices billed of it, drafts included, plus what credit notes took back (project currency); the invoice form proposes it |

Revenue and drafts include document discounts and charges in proportion to each project's net lines,
including unassigned lines in the allocation (IFRS 15.47, 81 and VAT Decree-Law Art. 39). Charges for
third parties are excluded. The AED figures use the invoice's booked exchange rate (VAT Decree-Law
Art. 69). For the remaining fee, a matching invoice currency needs no conversion. Other currencies
use the booked AED amount and the same project rate as `used_amount`. Without that rate the remaining
fee is unavailable.

**What uses up the fixed fee:** every line of the project except those for time and expenses passed on (`project_work`, or a
description ending in " (expense)" on documents made before lines were marked). A document discount is shared between
both. An advance ([SALES-ORDERS.md](SALES-ORDERS.md)) counts with the invoice that deducts it, not when it is asked: of a fee
of 1,000 with 200 in advance, the final invoice of 1,000 less 200 bills all of it.

### Goods from stock

Goods a project's documents take out of stock are a cost of the project at the value the books post for them
([ITEMS.md](ITEMS.md#ledger-postings-itemspostings)): on the invoice, or on the delivery note of a sales order when it is
delivered; a credit note for returned goods takes it back. The line's project decides; for goods billed again on a
[re-issued invoice](E-INVOICING.md#credit-and-re-issue), the line of the copy. Of
a delivery, the units an invoice bills belong to the project of the invoice line, those not invoiced to their order line's. A
kit counts its components. 100 tiles in stock at 40 sold at 50 bring 5,000 of revenue, 4,000 of cost and a margin of 1,000.

A purchase tagged to the project is its cost already. Units received on it (the purchase order's bill, or a stock receipt
linked to the purchase) are not counted again when the project's documents take them out: with 10 units bought for the
project and 15 sold on it, the purchase and a third of the 15 units' cost count.

The cost of stock is shown to members who see the inventory. Others get `null` for it, for the margin and for the budget used
of a project that has some, in the app, the API and the assistant alike.

## R&D projects

A project the Emirates Research and Development Council pre-approved is marked so in its form (*Pre-approved by the
Emirates Research and Development Council*: `rd: { council_ref, approved_on }`, the reference at most 50 characters,
the date not in the future; Cabinet Decision 215/2025 Art. 3(1)(b)). The project page shows an *R&D* badge with the
reference. Its spend can then be claimed for the UAE R&D tax credit in the Corporate Tax return of a Tax Period
starting from 1 January 2026, which shows for each such project the time logged on it at the members' cost rates and
the purchases tagged to it in the period as a starting point ([CORPORATE-TAX.md](CORPORATE-TAX.md#rd-tax-credit)).
Set the members' cost rates to what an hour of their time costs the company, salary and benefits included.

## API

All routes are under `/api/companies/:cid`.

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/projects` | – | `{ projects: Project[], members: { id, name }[] }` |
| POST | `/projects` | `ProjectData` | `201 ProjectDetail` |
| GET | `/projects/:id` | – | `ProjectDetail`: the project, `figures`, `entries` (newest first), `expenses`, `invoices`, `team` |
| PUT | `/projects/:id` | `ProjectData` | `ProjectDetail`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/projects/:id/invoice` | `{ entry_ids, entry_versions?, expense_ids, fixed_amount?, issue_date?, exchange_rate? }` | `201 { invoice_id, project }` |
| GET | `/time-entries?project_id=&from=&to=&mine=true` | – | `TimeEntry[]` (at most 500) |
| POST | `/time-entries` | `{ project_id, date, minutes, task?, description?, billable?, user_id? }` | `201 TimeEntry` |
| PUT | `/time-entries/:id` | same plus `updated_at?` and `reprice?` | `TimeEntry` |
| GET | `/time-entries/:id` | – | `TimeEntry`, whichever project it is on now |
| DELETE | `/time-entries/:id?updated_at=` | – | `204`; `409 time_changed` when it changed since that version |
| GET | `/timer` | – | `{ running: TimeEntry \| null }` |
| POST | `/timer` | `{ project_id, task?, description? }` | `{ running, stopped }` |
| POST | `/timer/stop` | – | `{ running: null, stopped }` |
| GET | `/timesheet?week=YYYY-MM-DD` | – | the caller's Monday–Sunday week: `{ start, days, rows, totals, minutes, projects }`; a row's `cells`: `{ date, minutes, entries, updated_at, locked }`, `updated_at` of its entry |
| PUT | `/timesheet` | `{ project_id, date, minutes, entries?, updated_at? }` | the week; with `entries` and `updated_at` as the cell showed them, `409 time_changed` when its time changed since; creates, changes or removes the single entry of that day (`409 several_entries` when there are more; `409 timesheet_busy` while another save of that day runs, e.g. in a second tab) |

Errors: `422` with field codes (`project_id: project_closed` for time on a project that is not active,
`minutes: out_of_range` outside 1–1440); `409 billed` / `running` for entries that are on an invoice
or still running.

## AI tools (in-app assistant and MCP)

| Tool | Access | Does |
| ---- | ------ | ---- |
| `list_projects` | read | projects with figures, goods from stock included |
| `get_project` | read | one project by id or name, with entries, expenses, invoices |
| `create_project` | write | a new project |
| `log_time` | write | the user's time: `hours` (1.5) or `minutes` |
| `start_timer`, `stop_timer` | write | the user's timer |
| `invoice_project` | write | draft invoice from all unbilled time (and optionally expenses or a fixed amount) |

So "log 2 hours on Website yesterday" or "invoice the unbilled work on Website" work by chat or voice.
Projects are found by id, exact name or code, or a single partial match among active projects.

## Limits

- The timesheet shows the caller's own week; managers see other members' time in each project.
- Draft invoices keep their lines when edited: removing a time line from a draft does not unbill the
  entries (delete the draft to release them).
- Goods from stock count at their cost on the day they leave. What a later supplier's bill or freight adds to goods already
  sold is in the cost of sales, not in the project. Freight tagged to the project and also shared over its goods as a landed
  cost counts in both: leave its project empty. A receipt entered without its purchase cannot be told from other stock: link
  it when the purchase is tagged.
- Profitability uses each expense's net amount; non-recoverable VAT is not added to project cost.
- Imported goods count once, as the ledger books them: on arrival (also under a customs suspension or in
  a designated zone). Their release from the suspension books only the import VAT ([TAX-FILING.md](TAX-FILING.md#imported-goods)),
  so a release tagged to a project is left out of it: not listed, not a cost, not re-billed (`422 expense_ids invalid`).
