# Custom fields and automation rules

Two ways for a company to shape Fiscenvo to how it works, without code:

- **Custom fields**: extra fields on customers, items, sales documents (sales orders too), delivery notes,
  purchases, supplier profiles, projects, CRM deals, employees and files (a PO reference on invoices, a tier on
  customers, a vehicle on delivery notes, a visa expiry on employees).
- **Automation rules**: "when *event* [and *conditions*] then *actions*" (thank a customer when an invoice
  is paid, create a call task when one is a week late, notify the team when a quote is accepted).

Owners and admins set both up under **Settings → Customize**. Code: `backend/src/custom_fields.rs`,
`backend/src/rules.rs`, migration `0084_customization.sql`. UI: `web/src/lib/custom.ts`,
`CustomFields.svelte` (forms), `CustomValues.svelte` (detail pages), `CustomFieldsSettings.svelte`,
`AutomationRules.svelte`, `RuleEditor.svelte`.

## Custom fields

**Settings → Customize** saves the whole list. Keep the `updated_at` returned by the last
read or save and send it back with the next edit. Before the first save it is null. A concurrent
edit returns `409 fields_changed`. Reload and apply your changes to the current list.

A practice template adds missing record and key pairs to the destination while its list is locked.
It preserves locally defined fields, including fields added while the template was being copied.

### Record types

| Record type | Fields appear on | Area |
| --- | --- | --- |
| `customer` | customers (also the contacts used as suppliers for self-billing) | sales |
| `item` | catalogue items | sales |
| `sales` | invoices, credit notes, quotes and sales orders (a quote's values carry to its sales order or invoice, an order's to the invoices it makes; recurring templates to the invoices they make) | sales |
| `delivery` | delivery notes ([SALES-ORDERS.md](SALES-ORDERS.md)) | sales, with a view of inventory |
| `purchase` | expenses (purchases) and purchase orders (an order's values carry to the purchase it is billed as) | purchases |
| `supplier` | supplier profiles ([SUPPLIERS.md](SUPPLIERS.md)) | purchases |
| `project` | projects | projects |
| `deal` | CRM deals | CRM |
| `employee` | employees, in Payroll (payroll area) and in People (the HR profile, people area): the same values; owners and admins | payroll / people |
| `file` | files of Files ([FILES.md](FILES.md)); a file's folder limits who sees its values like the file, and who changes them like the file (`403 area_restricted` in a folder the member only reads) | files |

Orders and purchases keep their own copy of the supplier; supplier fields belong to the supplier's profile. A
supplier kept as a contact (self-billing) has the customer fields. Self-billed invoices are the supplier's
documents and carry no sales fields.

### A field

| Setting | Notes |
| --- | --- |
| `key` | `[a-z][a-z0-9_]*`, at most 40 characters, unique per record type. It names the value in the API, imports (`cf_<key>` columns), report columns (`cf.<key>`) and rules. Fixed once saved. |
| `label`, `label_ar` | English and Arabic label (the app shows the Arabic one in Arabic). |
| `type` | `text` (≤ 1,000 characters), `number` (decimal string, ≤ 6 decimals), `date` (`YYYY-MM-DD`), `yes_no` (true/false), `choice` and `multi_choice` (from `options`, at most 50), `link` (a record id: customer, item, invoice, quote, expense, purchase order, project, deal, employee, or a team member), `email`, `url` (http or https). Fixed once saved: delete the field and add another. |
| `required` | Forms, the API, imports and the assistant refuse a record without it (`custom_fields.<key>: required`). |
| `default` | Filled in on new records entered by people (not for links). |
| `help`, `help_ar` | A hint under the input. |
| `print` | Sales documents (sales orders included) and delivery notes: shown with the document facts (number, dates) on the PDF and the document view. Items: shown under the line and sent as a PINT AE item attribute (below). |
| `list` | A column in the record list (customers, invoices), and a filter for choices and yes/no. |

At most 30 fields per record type.

### Values

- **Stored in the record**, inside its sealed document (`custom_fields`), encrypted with the company key
  like the rest of it: key rotation, the trash, the amendment history and the full backup carry them with
  the record. The definitions are a company setting, sealed in `custom_fields` (AAD
  `custom_fields:<company id>`). Nothing about either is plaintext.
- **Checked where people enter them** (forms, the API, imports, the assistant, the documents and bank
  conversions; sales orders, the order's **Deliver**, delivery notes, supplier profiles, files, People's
  profile and hiring form): known keys, types, choices, existing linked records (`not_found`), required
  fields, and defaults on new records. An unknown key is `invalid`, except a value of a field deleted since
  that an edit sends back unchanged: it is dropped. Records the app makes or copies itself (a point-of-sale
  customer, a marketplace summary invoice, a bank rule's expense, a quote's invoice or sales order, an
  order's invoice, a recurring run, a credit note, a file received through an upload link) carry what they
  copy, normalised, without the values of fields deleted since, and are never refused for a required field.
- **Any record, one write path**: `PUT /custom-fields/values/:object/:id` sets some values (`null`
  clears one), checked the same way, with the record's area and role (employees: owners and admins). It
  is how an **issued invoice** changes the fields it did not print: values printed on it are frozen at
  issue and cannot change (`custom_fields.<key>: locked`). A printed field the invoice was issued
  without (added since, or required since) is not required there either, so its other fields stay
  editable.

### Documents and PINT AE

On issue, the invoice or credit note freezes its printed fields (`printed`: label, Arabic label, value)
and, for each line that sells a catalogue item, the item's printed fields (`lines[].attributes`), like the
buyer and seller. The PDF and the document view show them; later edits of the definitions or of the item
never change an issued document. Drafts and quotes show the fields as they are now. Share links and the
customer portal show the printed fields only, never the others (`sales::for_customer`).

**PINT AE.** Custom fields never change the e-invoice, except where the specification has an optional
element meant for them. Checked against PINT AE 1.0.5 (Billing, semantic model,
<https://docs.peppol.eu/poac/ae/v1.0.5/pint-ae/trn-invoice/semantic-model/>):

- **Item attributes, IBG-32** (0..n per line; IBT-160 *Item attribute name*, IBT-161 *Item attribute
  value*): "information about properties of the goods and services invoiced". Item fields marked
  "print" are sent there, as `cac:Item/cac:AdditionalItemProperty` (`cbc:Name` the English label,
  `cbc:Value` the value), after `cac:ClassifiedTaxCategory` as UBL orders it.
- **Document-level fields: never.** The model has no element for user-defined document data. IBT-022
  *Invoice note* (0..1, unstructured) already carries the invoice notes, IBT-010 *Buyer reference* and
  IBG-24 *Additional supporting documents* have their own meanings (and their own fields in the app), and
  the UAE-specific BTAE terms are all defined by the FTA. Sales fields stay on the PDF only.

### Lists, exports, imports, reports

- **Lists**: fields marked "show in the list" appear as badges on customers and as columns on invoices,
  with a filter per choice and yes/no field (in the browser, over the list already loaded).
- **CSV exports** (`/export/customers.csv`, `invoices.csv`, `expenses.csv`) add a `cf_<key>` column per
  field of the record type: text, decimals, dates, `yes`/`no`, multiple choices as `a; b`, links as ids. The
  sales order reports add their fields too (CSV, XLSX, PDF; links left out): *Open orders* the sales fields,
  *Deliveries not invoiced* the delivery note's.
- **Imports** (`/import/customers`, `/import/expenses`) take `custom_fields: {…}` in a row, or flat
  `cf_<key>` keys; the CSV import in the browser maps `cf_<key>` columns and columns named after a field's
  label (either language). Each row is checked like a new record.
- **Report builder** ([REPORTS.md](REPORTS.md)): the `invoices`, `expenses` and `customers` sources offer
  every field except links as `cf.<key>` (numbers add up and average, dates are dates, text, choices and
  yes/no group). A saved report that uses a deleted field answers `422 columns.N: invalid` until edited.
  CSV, XLSX and PDF exports of reports and management packs include them.

### API, webhooks, assistant

- Records carry `custom_fields` in every read and write of their own endpoints (`/customers`, `/items`,
  `/invoices`, `/quotes`, `/sales-orders`, `/delivery-notes` (and `/sales-orders/:id/deliver`), `/expenses`,
  `/purchase-orders`, `/suppliers`, `/projects`, `/crm/deals`, `/employees`, `/people` (and the hiring form),
  `/files`); the invoice list rows too.
- **Webhooks stay thin** ([WEBHOOKS.md](WEBHOOKS.md)): deliveries are sent without the company key, so
  they never carry values. Receivers fetch the record (with its `custom_fields`) through the API.
- **Assistant and MCP**: `get_custom_fields` (definitions) and `set_custom_fields` (`object`, `id`,
  `values`, the same checks and access as the endpoint); record tools return `custom_fields` with the
  record, and the create tools apply defaults and required fields (`create_sales_order` and
  `deliver_sales_order` take `custom_fields`).

## Automation rules

### A rule

```ts
type RuleDef = {
  name: string;                     // 1–100 characters
  active: boolean;
  object: "customer" | "item" | "invoice" | "quote" | "sales_order" | "delivery_note" | "expense" | "purchase_order"
        | "supplier" | "payment_batch" | "project" | "deal" | "employee" | "person" | "leave" | "timesheet" | "applicant" | "file"
        | "cheque";
  event: string;                    // below
  field?: string | null;            // field_changed: the custom field (none: any)
  days?: number | null;             // overdue: 1–365 days past the due date; invoice_due: 0–14 days before the deadline;
                                    // maturing: 0–90 days before the cheque's date
  weekday?: number | null;          // weekly: 1 Monday … 7 Sunday
  conditions: { field: string; op: "eq" | "ne" | "contains" | "gt" | "lt" | "empty" | "not_empty"; value?: string }[]; // all must hold, ≤ 10
  actions: Action[];                // 1–10, in order
};
```

| Event | Objects | When |
| --- | --- | --- |
| `created` | all with custom fields | a new record (not one brought in by a CSV import, a backup or a move from another app) |
| `updated` | all with custom fields | an edit; `field_changed` too when custom fields changed |
| `field_changed` | all with custom fields | a custom field (or the chosen one) changed, also by a rule |
| `issued`, `paid` | invoice | issued (also credit notes), paid in full once per settlement, including split tenders, bank matches, online payments, cheques and applied credits |
| `overdue` | invoice | due amount left `days` or more after the due date; once per invoice |
| `accepted`, `converted` | quote | accepted by a member or on the customer portal; turned into an invoice |
| `confirmed` | sales_order | confirmed (a draft becoming the customer's order) |
| `credit_exceeded` | customer | an invoice or sales order would take it past its credit limit, or it is on credit hold (refused, warned or overridden: [STATEMENTS.md](STATEMENTS.md#credit-control)) |
| `delivered` | delivery_note | marked delivered (the goods left stock) |
| `invoice_due` | delivery_note | delivered goods not yet invoiced whose VAT invoice deadline (Decree-Law Art. 67(1): 14 days, a consumer's the same day) is `days` or fewer away, or passed; once per note |
| `submitted`, `approved` | expense | waiting for approval (new or resubmitted); approved |
| `submitted` | invoice | an invoice or credit note sent for approval instead of being issued (its approval issues it: `issued`) |
| `submitted`, `approved` | purchase_order | waiting for approval before it is emailed or marked sent; approved |
| `sent` | purchase_order | emailed or marked sent |
| `acknowledged` | purchase_order | the supplier accepted it on the supplier portal (written into the order by the next member request) |
| `approved`, `sent` | payment_batch | approved (by the second member, or when made below the owner's amount); marked sent to the bank |
| `stage_changed` | deal | moved to another stage (form, Kanban, assistant, outreach, a rule) |
| `stage_changed` | applicant | moved to another stage of the recruitment pipeline |
| `below_reorder` | item | at or below a reorder point (inventory's reorder suggestions); at most weekly per item; the saver and recipients need the inventory area too |
| `batch_expiring` | item | a batch in stock expired or expiring within the inventory's warning window; at most weekly per item; the saver and recipients need the inventory area too |
| `document_expiring` | person | a current UAE document expired or within the largest People reminder stage (leavers excluded); at most weekly per employee |
| `requested`, `approved` | leave | an employee asked for leave; leave approved (a request, or leave a manager records) |
| `approved` | timesheet | a month's timesheet approved |
| `request_fulfilled` | file | the first file a document request received (once per request) |
| `maturing` | cheque | a cheque received and held, or issued and not yet paid, `days` or fewer before the date written on it (or past it); once per cheque ([BANK.md](BANK.md#cheques)) |
| `bounced` | cheque | a cheque recorded as bounced |
| `daily`, `weekly` | all with custom fields | every record meeting the conditions, at most 50 a run: those the rule acted on least recently first, so beyond 50 each gets its turn on the following runs |

After a trigger change the new schedule starts from today. Only runs of that trigger on the same
record count toward its reminder limit in the 90-day history. For example, a daily run does not
suppress a later overdue notice.

Objects: `employee` is the payroll employee (payroll area, its record holds the pay), `person` the same
employee as People shows it (people area, never the pay); a change in either queues both. `leave`,
`timesheet`, `applicant`, `payment_batch` and `cheque` have no custom fields; their records read as stored (`status`,
the leave's `kind` and dates, `employee_name` for leave and timesheets, the batch's `number`). A sales order
reads as its page (`totals`, `delivered`, `invoiced`, `deadline`), a delivery note with `days_to_deadline`.

**Conditions** compare a field of the record as the API returns it (`status`, `payment_status`,
`totals.due`, `days_overdue`, `stage`, `address.country`, …) or a custom field (`cf.<key>`). Numbers
compare as decimals, dates as `YYYY-MM-DD`, text case-insensitively; a multiple choice holds when one of
its items does. The editor offers the usual fields per record and every custom field.

**Actions**

| `kind` | Settings | Does |
| --- | --- | --- |
| `email` | `to`: `customer` (customers, invoices, quotes, sales orders, delivery notes, projects, deals) or `members` (+ `members`), `subject`, `text` | one plain-text email per recipient through the company's mail server (its own SMTP when set, else the server's, as every email the company sends; `email_off` without either) |
| `notify` | `members`, `text` | a notice in each member's bell (sealed), with a link to the record |
| `task` | `text` (title), `member` (default: the rule's saver), `days` | a CRM task due in `days`, on the record's customer and deal |
| `set_field` | `field`, `value` | sets a custom field (`null` clears it); on deals also `stage` |
| `add_tag` | `field` (a multiple-choice field), `value` | adds a choice to the list as stored at that moment (tags added meanwhile are kept): tags are a multiple-choice custom field |
| `assign_owner` | `member`, `field` | a deal's owner (a current member at each run, else `invalid_value`), or a "link to a team member" custom field |
| `webhook` | `endpoint` | an `automation.rule` event to one endpoint of Settings → Webhooks, thin: `{object, id, number, status, rule_id}` |

Texts take placeholders: `{number}`, `{name}`, `{title}`, `{status}`, `{totals.due}`, `{customer.name}`,
`{cf.<key>}`, `{company}` (any path of the record); `{{` and `}}` are braces. Members receiving an email
or a notice must be able to see the record's area and the areas it shows (a delivery note: inventory too; a
payment batch: the bank), checked when saved and again at each run, and the record itself (a file: its
folder). So must the member a task is given to: its title can quote the record, an employee's pay for example. A notice
stays in the bell, and a task in the lists, the bell, the trash and the assistant's answers, only for members who still see
the record; a task cannot be handed to anybody else. When nobody named can receive a notice, an email or a task, the action
fails (`no_recipients`) and is tried again like any other.

### When rules run

The server holds no company key on its own ([API.md](API.md), "automation"), so rules run in
`POST /api/companies/:cid/automation/run`, like recurring invoices and management packs: when a member
opens the app, or when a scheduler calls it with a full-scope API token. A change queues an event
(`automation_events`: object, record id, event, the keys of the custom fields that changed, the chain of
rules that caused it) only when an active rule listens to it; each run takes up to 100 events, oldest
first, claimed by deleting them so two visits never run one twice, then the scheduled and time-based
rules whose day has come (`next_run`, moved on in one conditional update). Editing a scheduled rule whose
next run is after today schedules it from tomorrow, so an edit never runs it twice in a day. Scheduled file rules take the files in folders the rule's
saver sees, whoever's visit runs them. Effects arrive at the next automation run, not instantly.

### Authority and access

A rule acts **as the member who last saved it**: their role and their access per area as of each run,
whoever's visit or token runs it (the company key is the visitor's; the actor recorded in the audit log is
the saver, from IP `automation`). Saving makes the saver the rule's actor, so nobody lends a rule more
access than they have. A saver who left the company, lost key access, became a viewer or lost the record's
area stops the rule (`skipped: owner_gone | owner_access`). Saving checks the same: the record's area
(view), its area in full for field actions (also checked at each run, a deal's stage included), CRM for
tasks, settings for webhooks, sales for customer emails, inventory for `below_reorder` and
`batch_expiring`. Rules are owner and admin pages (`403` otherwise); through an API token, writes need the full
scope (they email customers and call webhooks).

### Guards

- **No recursion**: an event remembers the rules whose actions caused it (`chain`). A rule never runs on
  an event it is in the chain of (`skipped: loop`), and chains stop after 3 rules.
- **Once**: each change queues its event once (a status reached, an answer applied, a request's first
  file); time-based events run once per record (overdue, invoice due) or at most weekly per record. A run that failed
  counts only for the actions it did: the next day the rule goes on with the rest (the letter the mail server refused),
  and what was done is not done again. A run that has begun finishes although its own actions changed a field its
  conditions name; every other condition, and all of them for a run that did nothing yet, is asked again. A daily or
  weekly rule starts from its first action on a record that meets all conditions.
- **Floods**: a company runs at most 100 rules an hour (`skipped: rate_limited`), sends at most 200
  rule emails an hour, keeps at most 1,000 waiting events, and has at most 50 rules.
- A failed action stops the rule's remaining actions (`failed` with the code); the other rules go on. An email that
  reached some of its recipients counts as done and is logged `failed: partly_sent`.
- A member or webhook a rule names is checked when chosen: a rule that names a member who left can still be edited, and
  they receive nothing. The name is kept for the same kind of action only: to give them a task instead of a notice is a new
  choice.

### Run log and test

Every run is logged (`automation_runs`: rule, record id, event, `ok | failed | skipped`, an error code,
the actions done, those of the failed runs it goes on from included), kept 90 days: **Settings → Customize** shows each rule's last 50 runs. A run whose
conditions do not hold is not a run and is not logged. **Test** evaluates a rule on a chosen record
without acting: each condition with the value found, whether the event applies (overdue long enough,
below reorder), and each action with its texts filled in and its recipient count. Nothing is sent,
changed or logged.

## API

All under `/api/companies/:cid`.

| Method | Path | Who | Body → result |
| --- | --- | --- | --- |
| GET | `/custom-fields` | any member | `{fields: FieldDef[], updated_at: string \| null}` |
| PUT | `/custom-fields` | owner, admin (settings area, full scope for tokens) | `{fields: FieldDef[], updated_at}` (the whole list) → `{fields, updated_at}`. `409 fields_changed`, `422 fields.N.<setting>: invalid \| required \| too_many \| locked \| not_supported`, `fields.<record>: too_many` |
| PUT | `/custom-fields/values/:object/:id` | the record's write role and areas (a file: its folder, `403 area_restricted` when the member only reads it; `404` for objects without fields) | `{values: {key: value \| null}}` → `{custom_fields}`; `422 custom_fields.<key>: invalid \| required \| invalid_choice \| invalid_number \| invalid_date \| invalid_email \| invalid_url \| too_long \| out_of_range \| not_found \| locked` |
| GET | `/automation-rules` | owner, admin | `{rules: Rule[], runs: Run[]}` (the company's last 50 runs) |
| POST | `/automation-rules` | owner, admin | `RuleDef` → `201 Rule`; `409 too_many` past 50 |
| GET / PUT / DELETE | `/automation-rules/:id` | owner, admin | `Rule` with its last 50 `runs` / `RuleDef` → `Rule` / `204`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/automation-rules/test` | owner, admin | `{rule: RuleDef, record_id}` → `{matched, trigger, conditions: [{field, op, value, actual, ok}], actions: [{kind, recipients, subject, text, field, value}]}` |
| DELETE | `/notifications/:id` | the member | dismisses a rule's bell notice → `204` |

`GET /notifications` adds `alerts: [{id, rule_id, object, record_id, text, at}]`, the member's notices
from rules (for records of areas they reach). `POST /automation/run` adds `rules: {ran, failed, skipped}`.

```ts
type Rule = RuleDef & { id: string; saved_by: string | null; saved_by_name: string | null; next_run: string | null; runs?: Run[] };
type Run = { id: string; rule_id: string; record_id: string | null; trigger: string;
  status: "ok" | "failed" | "skipped"; error: string | null; actions: number; at: string };
```

Rule field errors: `name`, `object`, `event`, `field`, `days`, `weekday`, `conditions: too_many`,
`conditions.N.field | op | value`, `actions: required | too_many`, `actions.N.kind | to | subject | text |
members | member | days | field | endpoint`. Run error codes: `loop`, `rate_limited`, `owner_access`,
`owner_gone`, `no_owner`, `email_off`, `no_customer`, `no_email`, `no_recipients`, `send_failed`,
`task_failed`, `invalid_value`, `access`, `endpoint_off`, `failed`.

## Data and encryption

| Table | Plaintext | Sealed with the company key |
| --- | --- | --- |
| `custom_fields` | company, updated at | the definitions (AAD `custom_fields:<company>`) |
| record tables | unchanged | the values, in each record's document |
| `automation_rules` | id, saver, object, event, active, next run day | name, conditions, actions (AAD `automation_rules:id`) |
| `automation_events` | object, record id, event, changed field keys, rule chain (deleted once run) | – |
| `automation_runs` | rule, record id, event, outcome, error code, actions done | – |
| `automation_notices` | member, rule, object, record id | the notice text (AAD `automation_notices:id`) |

The audit log has `custom_fields.updated` (count), `custom_fields.values_set` (object, record id),
`automation_rule.created | updated | deleted` (rule id) and the actions' own entries under the saver. The
full backup ([BACKUP.md](BACKUP.md)) restores the definitions, the values (in their records) and the
rules; a rule whose saver is not a member of the new company does not run until an owner or admin saves
it again (`no_owner`). The run log comes back too, so a rule does not act twice on a record; the queue and the bell
notices are left out.

## Limits

- No scripting language and no formulas: conditions compare fields, actions are the list above.
- Rules run at the next automation run (a member's visit or a scheduler), not the moment the change
  happens; a company nobody opens and no scheduler calls runs nothing.
- Scheduled rules act on at most 50 records a run (daily and weekly ones take turns beyond that); overdue
  rules once per invoice (within the 90 days the run log is kept), below-reorder rules at most weekly per
  item.
- No custom fields on journals, bank lines, expense claims, time entries, POS sales, payment batches, leave,
  timesheets or applicants; no per-member custom columns (a field is in the list for everyone or no one);
  list filters only on customers and invoices.
- Custom fields are not in the report builder for payments, VAT lines, postings, time or payroll, and
  link fields are not offered there.
- Choice options are shown as typed in both languages (no Arabic label per option).
