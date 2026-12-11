# CRM, contracts and bank payment justification

The CRM keeps the relationship with each customer in one place: a **timeline** of notes, calls,
meetings and emails next to what happened in sales (quotes, invoices, payments, contracts), **deals**
moving through a configurable pipeline, and follow-up **tasks** with email reminders. **Contracts**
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
(cover letter + embedded PDFs and images), migration `0028_crm.sql`. UI:
`web/src/routes/c/[cid]/crm` (Sales → CRM), `web/src/routes/c/[cid]/customers/[id]` (customer page),
`web/src/routes/c/[cid]/justify` (bank response), components `{DealForm,TaskForm,ContractForm}.svelte`,
strings `web/src/lib/i18n/modules/crm.ts`.

## Pipeline and deals

Stages are per company (`GET|PUT /crm/settings`, admin to change). The default pipeline is
Lead (10 %) → Qualified (25 %) → Proposal (50 %) → Negotiation (75 %) → Won (100 %) / Lost (0 %).
Each stage has an `id`, a `name`, a default `probability` and a `kind`: `open`, `won` or `lost`.
A pipeline needs 2–20 stages and at least one stage of each kind (`needs_open_won_lost`); a stage
that still holds deals cannot be removed (`stage_in_use`: move the deals first).

A deal has a title, an optional customer, a value and currency, an expected close date, an owner, a
stage and an optional probability override. Its weighted value is `value × probability`. Every stage
change is kept in the deal's history (stage, time, who) and shown on the customer timeline. Moving a
deal into a `won` or `lost` stage sets `closed_at`. Totals on the board are summed per currency;
deals are not converted.

A won deal with a customer can become a **quote** or a **draft invoice** in one step
(`POST /crm/deals/:id/document`): one line with the deal title and value, linked back to the deal.
Foreign-currency deals need an `exchange_rate` for the invoice. Nothing is issued or sent.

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

A task has a title, notes, a due date, an assignee (a member) and optional customer and deal links.
`GET /crm/tasks?scope=mine` (default) lists the caller's open tasks; `scope=all`, `include_done=true`,
`customer_id` and `deal_id` widen or narrow it. Tasks past their due date are flagged `overdue`.

The hourly housekeeping job emails each assignee **once a day** while they have tasks due or overdue,
through the instance mailer. Contracts send owners and admins an email **once a week** while the
notice date (end date − notice days) or the end date is within 7 days. Reminders run without any
company key, so they read only plaintext dates, flags and addresses, and the emails contain a count
and where to look, never titles, names or amounts. Changing a task's due date or assignee, or a
contract's dates, re-arms its reminder.

## Contracts

Upload a PDF, PNG, JPEG or WebP up to 5 MB (`POST /contracts`, file as a data URL). The type is
sniffed from the bytes, not trusted from the name or header, and the stored file name has any path
removed. Uploads are rate limited (100 per user per hour). A contract is with a **customer**
(`customer_id`, required) or a **supplier** (`supplier_name`, required).

Terms: title, parties, subject, value and currency, start and end date, renewal (`none`, `auto`,
`manual`), notice period in days and status (`active`, `terminated`; an active contract past its end
date reads as `expired`). Links: `invoice_ids` for customer contracts, `expense_ids` for supplier
contracts (each is checked to exist, at most 200). An edit is partial: a field left out keeps its
value, while `null` or an empty string clears it (the end date and notice period with their reminder).

**AI reading** (`POST /contracts/:id/read`, AI switched on and configured) sends the file to the
company's AI provider and stores the result as a `suggestion` only. AI output is untrusted: values are
kept only when well formed (valid dates, non-negative decimals, ISO currency, known renewal). The terms
change only when a person saves them (`PUT`), which also clears the suggestion. Audited as
`contract.read_by_ai`.

## Bank payment justification

`POST /justification` with `{bank_tx_id}` (a bank line) or `{invoice_id, payment_id?}` (an invoice and
one of its payments; without `payment_id` the latest payment, or the open amount) returns the facts:

```ts
type Facts = {
  payment: { date: string | null; amount: string; currency: string; reference: string | null;
             payer: string | null; description: string | null; direction: "in" | "out";
             recorded: boolean };   // false: an invoice with no payment yet (the open amount)
  company: { legal_name: string | null; trn: string | null };
  customer: { id: string; name: string; legal_name: string | null; trn: string | null;
              licence: string | null; licence_authority: string | null; address: string } | null;
  invoices: { id: string; number: string | null; kind: string; issue_date: string; total: string;
              currency: string; status: string }[];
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
and never that it was received.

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
| `crm_tasks` | id, company, assignee, due date, done, reminded on, timestamps, trash | title, notes, customer, deal |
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

Deal owners and task assignees must be members of the company; left empty, they default to the caller.

## API

All paths are under `/api/companies/:cid`.

| Method | Path | Body / query | Response |
| ------ | ---- | ------------ | -------- |
| GET | `/crm/settings` | – | `{stages, private_notes}` |
| PUT | `/crm/settings` | `{stages, private_notes}` | same (admin) |
| GET | `/crm/deals` | `?customer_id&stage` | `Deal[]` |
| POST | `/crm/deals` | `{title, customer_id?, value?, currency?, expected_close?, owner_id?, stage?, probability?, notes?}` | `201 Deal` |
| GET, PUT, DELETE | `/crm/deals/:id` | as POST | `Deal`, `204` (trash) |
| POST | `/crm/deals/:id/stage` | `{stage}` | `Deal` |
| POST | `/crm/deals/:id/document` | `{kind: "quote" \| "invoice", exchange_rate?}` | `{deal, document: {kind, id}}` |
| POST | `/crm/notes` | `{customer_id?, deal_id?, kind?, text}` | `201 Note` |
| PUT, DELETE | `/crm/notes/:id` | `{text, kind?}` | `Note`, `204` |
| GET | `/crm/tasks` | `?scope=mine\|all&include_done&customer_id&deal_id` | `Task[]` |
| POST | `/crm/tasks` | `{title, notes?, due_date?, assignee_id?, customer_id?, deal_id?}` | `201 Task` |
| PUT, DELETE | `/crm/tasks/:id` | as POST plus `done` | `Task`, `204` |
| GET | `/customers/:id/timeline` | – | events, newest first |
| GET | `/contracts` | `?customer_id&invoice_id` | `Contract[]` |
| POST | `/contracts` | terms + `{file, filename}` | `201 Contract` |
| GET, PUT, DELETE | `/contracts/:id` | terms (partial) | `Contract`, `204` |
| GET | `/contracts/:id/file` | – | the file |
| POST | `/contracts/:id/read` | – | `Contract` with `suggestion` |
| POST | `/justification` | `{bank_tx_id}` or `{invoice_id, payment_id?}`, `contract_ids?` | `Facts` |
| POST | `/justification/draft` | as above | `{letter_en, letter_ar}` |
| POST | `/justification/pdf`, `/justification/zip` | as above + `letter_en?, letter_ar?` | `application/pdf`, `application/zip` |

`Deal` adds to its fields `stage_name`, `stage_kind`, `probability` (effective),
`probability_override`, `weighted_value`, `customer_name`, `owner_name`, `history`, `quote_ids`,
`invoice_ids`. `Contract` adds `state`, `customer_name`, `mime`, `size`, `suggestion`.

## AI tools (in-app assistant and MCP)

| Tool | Access | Role |
| ---- | ------ | ---- |
| `list_customer_timeline`, `list_deals`, `list_my_tasks`, `list_contracts` | read | viewer |
| `prepare_payment_justification` (facts + a link to review and download) | read | accountant |
| `add_customer_note`, `create_deal`, `move_deal_stage`, `create_task` | write | accountant |

Customers and deals can be named instead of given by id; an ambiguous name is refused (`ambiguous`).

## Not yet

Outgoing webhooks may want CRM events (deal stage changed, deal won, task due, contract notice date).
The webhooks track (0026) can add them as `deal.*`, `task.*` and `contract.*` events; the audit events
above mark where they would be emitted.
