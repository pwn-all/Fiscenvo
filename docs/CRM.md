# CRM, contracts and bank payment justification

The CRM keeps the relationship with each customer in one place: a **timeline** of notes, calls,
meetings and emails next to what happened in sales (quotes, invoices, payments, contracts), **deals**
moving through a configurable pipeline, and follow-up **tasks** due on a day or at a time, with email
reminders and a **notification bell**. **Contracts**
(PDF or photo) are stored encrypted with their key terms and linked to invoices or expenses. From a bank
line, an invoice payment or an invoice, the app assembles the answer to a bank's
*"what was this payment for?"*: the invoice, the contract, the customer's details and a cover letter in
English and Arabic, as one PDF or a ZIP of the originals.

**Campaigns** (CRM → Campaigns) let the AI pursue a goal by email and calls, read the replies and
update deals, tasks and the timeline: [OUTREACH.md](OUTREACH.md).

**Import** (CRM → Import) brings companies, people, deals, notes and tasks over from Salesforce, HubSpot,
Zoho CRM, Pipedrive, Dynamics 365, Freshsales, Bitrix24, Kommo or CSV files, with stages and owners
mapped: [CRM-IMPORT.md](CRM-IMPORT.md). Imported deals, notes and tasks carry `source`
(`"salesforce:deal:006…"`); an edit keeps it.

Code: `backend/src/crm.rs`, `backend/src/contracts.rs` (contracts and justification), `pdf::bundle`
(cover letter + embedded PDFs and images), migrations `0028_crm.sql` and `0070_crm_task_time.sql` (task
times). UI: `web/src/routes/c/[cid]/crm` (Sales → CRM), `web/src/routes/c/[cid]/customers/[id]` (customer
page), `web/src/routes/c/[cid]/justify` (bank response), components `{DealForm,TaskForm,ContractForm}.svelte`
and `Bell.svelte` (notifications, logic in `web/src/lib/notify.ts`), strings
`web/src/lib/i18n/modules/crm.ts` and `notify.ts`.

## Pipeline and deals

Stages are per company (`GET|PUT /crm/settings`, admin to change). The default pipeline is
Lead (10 %) → Qualified (25 %) → Proposal (50 %) → Negotiation (75 %) → Won (100 %) / Lost (0 %).
Each stage has an `id`, a `name`, a default `probability` and a `kind`: `open`, `won` or `lost`.
The six stages a company starts with are shown in each reader's language until an admin renames them; the API gives their
English names.
A pipeline needs 2–20 stages and at least one stage of each kind (`needs_open_won_lost`); a stage
that still holds deals cannot be removed (`stage_in_use`: move the deals first). A deal restored from the trash whose
stage was removed meanwhile comes back into the first open stage.

A deal has a title, an optional customer, a value and currency, an expected close date, an owner, a
stage and an optional probability override. Its weighted value is `value × probability`. Every stage
change is kept in the deal's history (stage, time, who: `by` and `by_name`, also of a member who left) and shown on the customer timeline. Moving a
deal into a `won` or `lost` stage sets `closed_at`. Totals on the board are summed per currency;
deals are not converted.

A won deal with a customer can become a **quote** or a **draft invoice** in one step
(`POST /crm/deals/:id/document`): one line with the deal title and value, linked back to the deal. The line is
standard-rated for a VAT-registered company and outside the scope of VAT (`O`) for one that is not, which may charge
no VAT (Decree-Law Art. 65). These are sales documents: a member whose sales access is below full gets
`403 area_restricted` and the deal form offers neither.
Save edits first: the form offers no document while the deal has unsaved changes. Send the deal's `updated_at` and
the `currency` the form showed with the request. An explicit `exchange_rate` is AED per unit of that currency and
only applies to foreign currencies. Invoice drafts can also use the [rate service](FX-RATES.md) (VAT Decree-Law,
Article 69). A missing `currency` or `updated_at` returns `422 required`, a stale version `409 deal_changed`, and a
currency other than the deal's saved one `422 currency: invalid`; nothing is created then. The draft and its link
commit together under the deal's row lock. A stage move during preparation is kept, and a change to the title,
customer, amount or currency cancels the draft. An edit or a stage change of the deal keeps a document linked
meanwhile; any other change made since the edit read the deal refuses it with `409 deal_changed`. Nothing is issued
or sent.

A deal lists its documents: the quotes and invoices made from it, and the invoice (`invoice_ids`) or sales order
(`order_ids`) its quote was converted into. A further invoice for a sale that has one of these already (deleted and
cancelled ones aside) answers `409 deal_invoiced`; the form asks, and `another: true` makes it. So does converting its
quote into an invoice or a sales order ([SALES.md](SALES.md)). Both take the deal's row before they look, so two members at
once make one document. A deleted invoice is not listed; restored, it is again.

The board supports drag and drop and the keyboard: focus a card and use the arrow keys to move it to
the next or previous stage (the arrows follow the reading direction, so in Arabic → moves backwards).
On phones the columns scroll sideways; the stage can also be changed in the deal form.

## Timeline and notes

`GET /customers/:id/timeline` merges, newest first:

| `type` | Source |
| ------ | ------ |
| `note`, `call`, `meeting`, `email` | CRM notes (text, author) |
| `deal_created`, `deal_stage` | deals of the customer |
| `quote_created`, `quote_sent`, `quote_accepted` | quotes |
| `invoice_issued`, `credit_note_issued` | issued invoices and credit notes |
| `payment`, `refund` | payments recorded on them (with `payment_id`) |
| `contract` | contracts of the customer |

Each event carries `at`, `title`, `id`, and where relevant `amount`, `currency` and an app `link`.
A note can belong to a customer, a deal or both (a deal note inherits the deal's customer). Only the
author or an admin can edit or delete a note. With **private notes** on (pipeline settings), notes are
visible only to their author and to admins, in the trash too: others neither see a deleted private
note there nor restore it.

## Tasks and reminders

A task has a title, notes, an assignee (a member), optional customer and deal links, and is due on a
**day** (`due_date`) or at a **time** (`due_at`). A time is a moment (ISO 8601; without an offset it is UAE
time, UTC+4, no daylight saving), kept to the minute; the task's `due_date` is then its UAE day, which is
the day the server uses for "today" everywhere. Tasks imported from another CRM, and older ones, are
date-only. The form has a date and an optional time, and quick choices: in 1, 2 or 5 hours and tomorrow
9:00 (so "call back in 5 hours" at 11:00 is today 16:00). The browser enters and shows times in its own
time zone, the same as UAE time for a UAE user.

`GET /crm/tasks?scope=mine` (default) lists the caller's open tasks, the soonest due first (on one day the
timed ones, then those due any time that day); `scope=all`, `include_done=true`, `customer_id` and
`deal_id` widen or narrow it. A task made by an automation rule names what it is about (`about`: the kind of record) and is
shown only to members who may read that record ([CUSTOMIZATION.md](CUSTOMIZATION.md)). A task is `overdue` from its exact time, or, date-only, from the next UAE day.

Reminders run every minute: each assignee gets one email when tasks come due (a timed task at its time, a
date-only task on its day) and then **once a day** while they stay overdue, through the instance mailer.
Each task remembers the UAE day it last reminded (`reminded_on`); a new due date, time or assignee
(snoozing is a new time) re-arms it. The tasks are claimed in the same statement that selects them, so with
several instances every reminder goes out once. Contracts send owners and admins an email **once a week**
(hourly housekeeping) while the notice date (end date − notice days) or the end date is within 7 days.
Reminders run without any company key, so they read only plaintext dates, times, flags and addresses, and
the emails contain a count and where to look, never titles, names or amounts. Changing a contract's dates
re-arms its reminder.

## Notification bell

A bell next to the avatar (top right, also on phones) lists what needs the member's attention:

- their own CRM tasks due today or earlier, with the time, customer and deal and a link that opens the
  task; **Done** and **Snooze 1 hour** (the due time moves an hour on, from now or from a later due time,
  which re-arms the email reminder); accountants and above, as for any task edit;
- the company notices: trade licence renewal (3 months before expiry),
  items at or below their reorder point, batches expired or expiring within the warning window
  ([ITEMS.md](ITEMS.md#batches-serials-and-bins)) and the regulatory deadlines from `GET /filings`. Each can be
  dismissed on this device (the tax page shares the dismissals); it comes back at its next stage;
- for members with the sales area, delivery notes with goods not yet invoiced (`to_invoice: { count,
  overdue }`), critical once past the 14-day tax invoice deadline (Decree-Law Art. 67(1),
  [SALES-ORDERS.md](SALES-ORDERS.md#vat-the-14-day-invoice-deadline));
- time and attendance ([ATTENDANCE.md](ATTENDANCE.md#notification-bell)): the member's own forgotten or
  overdue clock-out, and for owners and admins the edit and leave requests waiting for them;
- documents requested from the member, each with its upload link (warning, critical once overdue), and,
  for the member who asked, their overdue requests (critical) and the requests and signatures answered in
  the last 7 days (info) ([FILES.md](FILES.md#request-a-document)).

Every item has a severity, shown as a badge with an icon and a word, and the list is sorted by it, then by
time (the most overdue first; a date counts from the end of its day):

| Severity | Items |
| -------- | ----- |
| Critical (red) | task overdue (a timed task 30 minutes after its time, a date-only task from the next day), licence expired |
| Warning (amber) | task due now (its time came within 30 minutes) or due today, licence expiring, low stock, expiring batches, deadlines |
| Info (blue) | task due later today, the e-invoicing go-live date |

The bell shows the number of tasks due or overdue, else a dot when anything else waits, in the colour of
the most severe item. It refreshes on every navigation (with the notices) and every minute (tasks only).
When a timed task comes due while the app is open, a toast says so, and, if the member switched on
**Browser alerts** in the panel (stored on the device; the browser asks for permission), a system
notification with the task's title shows too. Employees and cashiers have a bell only when they clock in as an
employee, and it shows them only their own clock-out reminder.

There is no web push: nothing arrives while the app is closed (the email reminder covers that).

## Contracts

Upload a PDF, PNG, JPEG or WebP up to 5 MB (`POST /contracts`, file as a data URL). The type is
sniffed from the bytes, not trusted from the name or header, and the stored file name has any path
removed. Uploads are rate limited (100 per user per hour). A contract is with a **customer**
(`customer_id`, required) or a **supplier** (`supplier_name`, required).

Terms: title, parties, subject, value and currency, start and end date, renewal (`none`, `auto`,
`manual`), notice period in days and status (`active`, `terminated`; an active contract past its end
date reads as `expired`). A contract with renewal `auto` stays active: its end and notice date move on by its own length
(whole months in calendar months, else in days; it needs a start date) until each lies ahead. `term_end` gives the end of the
running term and `notice_date` the notice day that comes next, which for a short term falls in the term before it: a contract
of January that renews monthly with 30 days' notice shows 29 January, for the end of February. `end_date` stays as entered. The reminders follow from the company's next visit. Links: `invoice_ids` for customer contracts, `expense_ids` for supplier
contracts (each is checked to exist, at most 200; one from before whose document was deleted since is dropped on save). A contract and its invoices are the same customer's: another's
invoice is refused (`422 invoice_ids: other_customer`), and a link goes when the contract or the draft invoice is given
to another customer. An edit is partial: a field left out keeps its
value, while `null` or an empty string clears it (the end date and notice period with their reminder).
An invoice linked to a contract of its customer takes, when issued, the contract's title as its contract reference and its
value when in the invoice's currency (PINT AE IBT-012 and BTAE-05, [E-INVOICING.md](E-INVOICING.md#continuous-supplies-and-summary-invoices)),
unless its draft names a contract; keep the value current after a change of the contract (MoF guidelines §12.2(18)).

**AI reading** (`POST /contracts/:id/read`, AI switched on and configured) sends the file to the
company's AI provider and stores the result as a `suggestion` only. AI output is untrusted: values are
kept only when well formed (valid dates, non-negative decimals, ISO currency, known renewal). The terms
change only when a person saves them (`PUT`), which also clears the suggestion. If someone edits
the contract while extraction runs, the suggestion attaches to the latest terms and preserves
those edits and the reminder schedule. Audited as
`contract.read_by_ai`.

## Bank payment justification

`POST /justification` with `{bank_tx_id}` (a bank line) or `{invoice_id, payment_id?}` (an invoice and
one of its settlements, defaulting to the last entry or the open amount) returns the facts:

```ts
type Facts = {
  payment: { date: string | null; amount: string; currency: string; reference: string | null;
             payer: string | null; description: string | null;
             direction: "in" | "out" | "credit" | "cheque" | "cheque_return" | "reversal";
             recorded: boolean };   // false: an invoice with no payment yet (the open amount)
  company: { legal_name: string | null; trn: string | null };
  customer: { id: string; name: string; legal_name: string | null; trn: string | null;
              licence: string | null; licence_authority: string | null; address: string } | null;
  invoices: { id: string; number: string | null; kind: string; issue_date: string; total: string;
              due: string; currency: string; status: string }[];
  contracts: { id: string; title: string; subject: string | null; start_date: string | null;
               end_date: string | null; filename: string }[];   // linked to those invoices, or in contract_ids
  candidates: { id: string; title: string; start_date: string | null; end_date: string | null }[];
  missing: ("invoice" | "contract")[];
  letter_en: string; letter_ar: string;                         // template letters
};
```

A bank line brings the invoices it is matched to. `missing` says what a bank will ask for that is not
there yet: an unmatched line has no `invoice` (match it in Bank first), and an invoice without a
linked contract has no `contract`; `candidates` lists the customer's other contracts so one can be
linked. The template letters use only these facts; gaps stay visible as `[brackets]`. They follow
the money's direction and the documents: money in is *received from* the customer, money out (a bank
debit, or a credit note's refund) is *paid to* them, and a credit note is named as one. When no
payment is recorded (`payment.recorded: false`, an open invoice), the letter says the amount is *due*
and never that it was received. `due` is the current balance, including any credit applied, returns,
retention or write-offs. Credit applied to either document is a non-cash entry. Registered cheques
show their entry date until cleared, then use the bank date. Returns and other reversals have a
positive display amount and their own direction. These details come from the supporting records
kept under Cabinet Decision 74/2023, Article 2.

`POST /justification/draft` asks the AI provider for both letters from the same facts (the template
and candidates are not sent) and returns `{letter_en, letter_ar}` for the user to edit; nothing is
stored. `POST /justification/pdf` returns one PDF: a cover page with both letters and the list of
enclosures, then every invoice (rendered) and every contract (PDF pages embedded, photos fitted to a
page). `POST /justification/zip` returns the originals and `letter.txt`. Both accept the edited
`letter_en`/`letter_ar` and are audited as `justification.prepared`. Accountant and above.

In the app: **Prepare bank response** on a bank line (incoming), on an issued invoice and on each of
its payments, and on payment events of the customer timeline.

## Data and encryption

| Table | Plaintext | Encrypted (company key, AAD `table:id`) |
| ----- | --------- | --------------------------------------- |
| `crm_settings` | company, updated | stages, private notes setting |
| `crm_deals` | id, company, timestamps, trash | everything else (title, customer, value, stage, history, links) |
| `crm_notes` | id, company, timestamps, trash | customer, deal, kind, text, author |
| `crm_tasks` | id, company, assignee, due date, due time, done, reminded on, timestamps, trash | title, notes, customer, deal, the record a rule made it about |
| `contracts` | id, company, mime, size, end date, notice date, reminded on, timestamps, trash | `data`: terms, links, file name, suggestion; `file_enc`: the file (AAD `contracts-file:id`) |

All five encrypted columns are re-encrypted on key rotation (`crm::ROTATED`, `contracts::ROTATED`).
Deals, notes, tasks and contracts go to the 30-day **trash** (`deal`, `note`, `task`, `contract`)
and can be restored from there.

## Roles

| Action | Viewer | Accountant | Admin / owner |
| ------ | :----: | :--------: | :-----------: |
| Read deals, tasks, timeline, contracts | ✓ | ✓ | ✓ |
| Create and edit deals, tasks, notes, contracts; move stages | | ✓ | ✓ |
| Edit or delete someone else's note | | | ✓ |
| Prepare a bank response | | ✓ | ✓ |
| Pipeline stages and private notes | | | ✓ |

AI calls and outreach campaigns read the customer's open invoices, so they also need a view of sales; a member whose
sales access is none does not see campaigns, and a deal's quote or invoice needs full sales
([SECURITY-MODEL.md](SECURITY-MODEL.md#access-per-area)).

Deal owners and task assignees must be members of the company; left empty, they default to the caller. A person or record
is checked when it is chosen: a deal, task or contract that names a member who has left, or a customer, deal or purchase in
the trash, keeps it and takes every other change.

## API

All paths are under `/api/companies/:cid`.

| Method | Path | Body / query | Response |
| ------ | ---- | ------------ | -------- |
| GET | `/crm/settings` | – | `{stages, private_notes}` |
| PUT | `/crm/settings` | `{stages, private_notes}` | same (admin) |
| GET | `/crm/deals` | `?customer_id&stage` | `Deal[]` |
| POST | `/crm/deals` | `{title, customer_id?, value?, currency?, expected_close?, owner_id?, stage?, probability?, notes?}` | `201 Deal` |
| GET, PUT, DELETE | `/crm/deals/:id` | as POST, plus `updated_at?` for optimistic concurrency | `Deal`, `204` (trash) |
| POST | `/crm/deals/:id/stage` | `{stage}` | `Deal` |
| POST | `/crm/deals/:id/document` | `{kind: "quote" \| "invoice", updated_at, currency, exchange_rate?, another?}` | `{deal, document: {kind, id}}`; `422 currency: required\|invalid`, `422 updated_at: required`, `409 deal_changed` (the deal changed since `updated_at`), `409 deal_invoiced` (it has an invoice or a sales order: `another: true` makes one more) |
| POST | `/crm/notes` | `{customer_id?, deal_id?, kind?, text}` | `201 Note` |
| PUT, DELETE | `/crm/notes/:id` | `{text, kind?}` | `Note`, `204` |
| GET | `/crm/tasks` | `?scope=mine\|all&include_done&customer_id&deal_id` | `Task[]` |
| POST | `/crm/tasks` | `{title, notes?, due_date?, due_at?, assignee_id?, customer_id?, deal_id?}` | `201 Task` |
| PUT, DELETE | `/crm/tasks/:id` | as POST plus `done` | `Task`, `204`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| GET | `/notifications` | `?notices=true` | `{tasks, notices?, low_stock?, expiring?, to_invoice?, hr_documents?, alerts}` (`alerts`: notices from automation rules, [CUSTOMIZATION.md](CUSTOMIZATION.md#api)) |
| GET | `/customers/:id/timeline` | – | events, newest first |
| GET | `/contracts` | `?customer_id&invoice_id` | `Contract[]` |
| POST | `/contracts` | terms + `{file, filename}` | `201 Contract` |
| GET, PUT, DELETE | `/contracts/:id` | terms (partial) | `Contract`, `204`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| GET | `/contracts/:id/file` | – | the file |
| POST | `/contracts/:id/read` | – | `Contract` with `suggestion` |
| POST | `/justification` | `{bank_tx_id}` or `{invoice_id, payment_id?}`, `contract_ids?` | `Facts` |
| POST | `/justification/draft` | as above | `{letter_en, letter_ar}` |
| POST | `/justification/pdf`, `/justification/zip` | as above + `letter_en?, letter_ar?` | `application/pdf`, `application/zip` (`409 busy` for the PDF, when a contract is a PDF, while two other PDFs are being checked for 30 s) |

`Deal` adds to its fields `stage_name`, `stage_kind`, `probability` (effective),
`probability_override`, `weighted_value`, `customer_name`, `owner_name`, `history`, `quote_ids`,
`invoice_ids`. `Contract` adds `state`, `term_end`, `notice_date`, `customer_name`, `mime`, `size`, `suggestion`.

`Task` is `{id, title, notes, customer_id, deal_id, assignee_id, assignee_name, due_date, due_at, done,
overdue, source, created_at}`; `due_at` (RFC 3339, `null` for a date-only task) wins over `due_date` on
input (`422 due_at: invalid_date`); an edit sends the whole task, and one without `due_at` is date-only. `GET /notifications` returns the caller's own open tasks due by today
(UAE day), each with `customer_name` and `deal_title`; with `notices=true` also the `notices` of
`GET /filings`, the `low_stock` count of the dashboard and the `expiring` count of batches (both 0 without access to
Inventory; heavier, so the app asks only on navigation), plus `hr_documents: {expiring, pending}` for owners and
admins who reach People ([PEOPLE.md](PEOPLE.md#expiry-reminders)).
Every member reaches it. Employees and cashiers get only their own items: the clock-out reminder of time
and attendance and documents requested from them, never CRM tasks or company notices; a read API token sees
the token owner's tasks.

## AI tools (in-app assistant and MCP)

| Tool | Access | Role |
| ---- | ------ | ---- |
| `list_customer_timeline`, `list_deals`, `list_my_tasks`, `list_contracts` | read | viewer |
| `prepare_payment_justification` (facts + a link to review and download) | read | accountant |
| `add_customer_note`, `create_deal`, `move_deal_stage`, `create_task` | write | accountant |

Customers and deals can be named instead of given by id; an ambiguous name is refused (`ambiguous`).
`create_task` takes `due_date`, `due_at` (ISO 8601, UAE time without an offset) or `due_in_minutes`
(1 to 366 days' worth; "remind me to call Omar back in 5 hours" is 300), and the in-app assistant's prompt
carries the current UAE time.

## Not yet

Outgoing webhooks may want CRM events (deal stage changed, deal won, task due, contract notice date).
The webhooks track (0026) can add them as `deal.*`, `task.*` and `contract.*` events; the audit events
above mark where they would be emitted.
