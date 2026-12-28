# Importing a CRM from another app

CRM → **Import** brings a company's CRM over from Salesforce, HubSpot, Zoho CRM, Pipedrive, Microsoft
Dynamics 365 Sales, Freshsales, Bitrix24 or Kommo (amoCRM), or from any CSV or Excel files. Companies,
people, deals, notes, logged calls, meetings and emails, and tasks come over with the links between them,
the deal stages mapped to your pipeline and the owners mapped to your members. Running the import again
brings only what is new.

Code: `backend/src/crm_import/` (`mod.rs`: the plan and the import; `apis.rs`: the API readers), migration
`0068_crm_import.sql`. UI: `web/src/lib/components/CrmImport.svelte` (opened from the CRM page),
`web/src/lib/crmimport.ts` (file reading, presets, mapping), `web/src/routes/crm/import/callback`
(Salesforce sign-in), strings `web/src/lib/i18n/modules/crmimport.ts`. Tests: `backend/tests/crm_import.rs`,
fixtures in `backend/tests/fixtures/crm/` (checked by the web self-checks too).

## Two ways in

| App | Export files (preset) | API connection |
| --- | --- | --- |
| Salesforce | Setup → Data Export ZIP (or its CSVs) | the company's own External Client App (OAuth 2.0 + PKCE) |
| HubSpot | Export from each index page (CSV/XLSX) | private app token or service key |
| Zoho CRM | Setup → Data Administration → Export, per module | – (needs an OAuth app: use files) |
| Pipedrive | Tools and apps → Export data | personal API token |
| Dynamics 365 Sales | Export to Excel from each view | – (needs an Azure app registration: use files) |
| Freshsales | Admin Settings → Export data (ZIP of CSVs) | API key |
| Bitrix24 | List → Export to CSV or Excel | inbound webhook (cloud portals) |
| Kommo / amoCRM | Pipeline or list → Export (CSV/Excel) | long-lived token of a private integration |
| Any CSV | columns picked by hand | – |

**Files** are read on the user's device: CSV (`,` `;` or tab; UTF-8, UTF-16 with its mark, or the older
encoding: Windows-1251 for Bitrix24 and Kommo, else Arabic Windows-1256 or Western Windows-1252, whichever gives whole
words), XLSX
(the first worksheet), Bitrix24's ".xls" (an HTML table) and ZIP archives (the CSVs the preset knows are
taken, the rest ignored). Each file is recognised by its name and columns as companies, people, deals,
notes and logged activities, tasks and planned activities, users (to read owner ids as emails) or stages
(to read stage ids, and which are won or lost). The user can change what a file holds, which column feeds
which field, and the order of day and month when the dates of the files do not show it themselves. When a mapped cell is empty, another column that fits the same field is
used (Salesforce `Phone` empty, `MobilePhone` filled). Only the mapped records are sent, in one request
of up to 8 MB; a larger CRM is imported in turns (companies and people first, then deals, then notes and
tasks): later files link to what earlier runs brought.

**API connections** are read by the server in the background (paging, rate limits); the page shows the
progress and can be closed. The credentials are forgotten as soon as the data is read.

## What comes over

| From the other app | Here |
| --- | --- |
| Company (account, organisation) | A **business customer**: name and legal name, TRN when a column holds one (15 digits in any script; anything else is kept in the notes), email, phone, address. Matched to an existing customer by TRN, then by name; companies of one name with different TRNs stay separate customers. Left out and counted (`customer_ambiguous`) when several customers here fit, as members of a VAT group with one TRN do. |
| Person at a company | A **note on the company's timeline** (`Contact: name`, title, email, phone); the first person's email and phone fill a new company's empty ones. Fiscenvo keeps people as customers, not as contacts of a customer. |
| Person on their own | An **individual customer** (matched by name like any customer). |
| Deal (opportunity, lead in Kommo) | A **deal**: title, customer (the company, else the person), value and currency, expected close date, owner, stage, description as its notes. A won or lost deal gets `closed_at`: the day the app says it was won or lost, else the close date (never after today). Its history starts at the source's creation date. |
| Note, logged call, meeting, email | A **timeline entry** of that kind on the customer and deal, by its author (the mapped owner), at its date. HTML (HubSpot, Pipedrive) is turned into text; a "<" that starts no HTML tag ("price < 5000") stays. |
| Task, planned call or meeting | A **task**: title (a call or meeting is prefixed "Call:" / "Meeting:"), notes, due date, and the due time where the app gives one, assignee (the mapped owner), customer and deal, done or open. A *done* call, meeting or email is history and becomes a timeline entry instead. |

A timestamp that says its time zone counts on its **UAE day**: a task due at 21:00 UTC on 1 January is due at 01:00 on
2 January. A date, or a time without a zone in a file, is taken as written.

Values the checks here refuse are not lost: a phone number that cannot be written as E.164 (a UAE number
written the local way, `050…` or `04…`, gets `+971`) or a malformed email goes into the customer's notes;
an address in a country that cannot be named keeps an empty country for the user to pick (no address at
all gets the usual UAE default); the emirate comes from the region or city. Amounts that are not numbers
come over as 0 and unreadable dates as empty, each counted in the report. Unknown currency codes
are reported and treated as AED except in Salesforce imports, which reject invalid codes.

[Salesforce](https://developer.salesforce.com/docs/platform/object-reference/guide/field-types.html)
omits `CurrencyIsoCode` for single-currency organisations. If any new deals lack a code, pick the
organisation's currency at **Match** and check it in the preview. The choice fills only missing
codes. It does not convert values or change deals that already have a currency.

Every imported deal, note and task carries `source` (`salesforce:deal:006…`), returned by the CRM API,
for traceability; customers keep theirs in the import ledger below.

### Links between records

Links are resolved by the other app's id first, then by name (a record exported without an id links by
name only):

- a person → their company (`AccountId`, `Associated Company IDs`, `COMPANY_ID`…, else the company name; a
  company named but not exported becomes a new business customer);
- a deal → its company, else its person (Dynamics' "Potential Customer" can be either), else a company by
  that name;
- a note or task → its deal, company or person, by id, by name, or through Salesforce's and Zoho's untyped
  parent (`WhatId`, `ParentId`, "Related To", Dynamics' "Regarding"); a note on a deal also shows on the
  deal's customer. A note that links to nothing here (a lead, for example) is left out and counted.

A name shared by two records links to neither (a deal that names only such a company comes over without a customer). Ids from an earlier run count: deals imported last week
take this week's notes.

### Stages

The report lists the other app's stages that hold deals, with how many, and proposes one of yours for
each: the same name; else by kind (won, lost); else by the usual words (proposal and quote → Proposal,
negotiation and contract → Negotiation, qualification and discovery → Qualified, new and prospect → Lead);
else the first open stage. The user changes any of them. A stage's kind comes from the export when it has
it (Salesforce `OpportunityStage.IsWon/IsClosed`, HubSpot pipeline probability 1.0/0.0, Bitrix24
semantics, Kommo statuses 142/143, Freshsales forecast type) or from its name. Pipedrive and Dynamics keep
a won or lost deal in its last stage with a status: those deals show as **Won** / **Lost** rows. To bring a
custom stage over as its own stage, add it under Pipeline stages first, then pick it.

### Owners

Owners are matched to members by email, then by name (Salesforce, HubSpot, Pipedrive, Freshsales, Bitrix24
and Kommo ids are read through their user lists). Each can be changed; one without a match goes to the
member importing. Employees and cashiers cannot own deals or tasks.

## Running it again

**Source account** identifies the organisation the files came from. Enter the same name for every
file from that account, including later task exports. Separate accounts can both have deal 17.
For an account also connected here, enter its portal hostname (no scheme or path), HubSpot Hub ID
or Salesforce organisation ID. Connections read this automatically. Names ignore case and extra
spaces. Never use a credential or webhook URL as the account name.

Earlier imports that predate source accounts stay separate until you choose to link them. Only link
them if they all came from this account. The choice applies to the whole earlier import history for
this app, on import only. If earlier imports combined accounts, keep them separate and check the
preview before proceeding. A connection read before the update may need to be reconnected.

Every record brought over is remembered by its source id in `migration_records`
(source `crm:<app>:<account hash>`,
kinds `account`, `contact`, `deal`, `note`, `task`); rows without an id (Dynamics without its hidden
column, some Kommo exports) are remembered by a fingerprint of the whole row, every field included: two
rows that differ only in a link or an owner (two deals with the same title for different people) are two
records, an identical row is the same one. A second run, a run after more records were added in the other
app, or an interrupted import brings nothing twice: those records count as "already imported". A record
that appears twice in one import (overlapping export files) comes over once, in the dry run and the import
alike. A record deleted here is not brought back. Changes made in the other app to a record already
imported are not carried over: the import adds, it does not synchronise.

Customers matched to ones you already had are not changed. The import writes everything in one database
transaction, and one import runs per company at a time (`409 busy`).

## Roles and security

| Action | Viewer | Accountant | Admin / owner |
| --- | :-: | :-: | :-: |
| Import files (dry run and import) | | ✓ | ✓ |
| Connect an app, import what it read | | | ✓ |

- Signed-in sessions only: API tokens, AI connectors and messenger links get `403`.
- Customers are the sales area's records: an import that would create customers needs full sales access
  (`403 area_restricted`; the dry run still shows the plan).
- Tokens, API keys, the Bitrix24 webhook URL and the Salesforce consumer secret, access and refresh tokens
  and PKCE verifier are sealed with the company key in `crm_imports` (AAD `crm_imports:id`), covered by key
  rotation and left out of backups. They are deleted when the read finishes or fails (a read that cannot be
  saved because the company key was rotated meanwhile deletes the whole connection); the data read is
  deleted when it is imported; every row is deleted after 24 hours whatever its state.
- Hosts the user types are held to the vendor's own domains: `*.pipedrive.com`, `*.myfreshworks.com` /
  `*.freshsales.io`, `*.kommo.com` / `*.amocrm.ru` / `*.amocrm.com`, Bitrix24's cloud domains
  (`*.bitrix24.com`, `.eu`, `.de`, …; on-premise portals are not supported), Salesforce My Domain
  `*.my.salesforce.com`; Salesforce's `instance_url` must be on `*.salesforce.com` (or `.salesforce.mil`)
  and `nextRecordsUrl` a path on it. Every call goes through the server's outbound policy (https only,
  data residency, no redirects).
- The Salesforce `state` is 256 random bits, kept as a SHA-256 hash, single use (claimed before the code
  exchange: the same callback arriving twice goes on once), bound to the company and
  the user who started, valid for 30 minutes. PKCE uses S256.
- Audited: `crm.import_connected` (app), `crm.import_failed` (app), `crm.imported` (app, counts). No
  names, amounts or credentials go into the audit log.
- At most 20 connections per company per hour.

**Data residency.** With `DATA_RESIDENCY=ae`, add the hosts of the apps you connect to
`RESIDENCY_ALLOWED_HOSTS`: `api.hubapi.com`; `<company>.pipedrive.com`; `<account>.myfreshworks.com`;
`<portal>.bitrix24.<tld>`; `<account>.kommo.com`; `login.salesforce.com` (or `test.salesforce.com`, or the
My Domain) and the org's `<domain>.my.salesforce.com`. These services are outside the UAE: the import
brings data in; only the credentials and read requests go out. File imports call nothing.

## Setting up an API connection

**HubSpot.** Settings → Integrations → *Service keys* (since late 2026; existing *private apps* keep
working) with the read scopes `crm.objects.companies.read`, `crm.objects.contacts.read`,
`crm.objects.deals.read`, `crm.objects.owners.read`, and where offered the notes, calls, meetings, tasks
and emails read scopes and `sales-email-read`. A kind the key may not read is skipped and reported. Read
with CRM v3 lists (100 per page, `paging.next.after`, associations on the list), owners (active and
archived) and deal pipelines.

**Pipedrive.** Personal preferences → API → personal token, plus the company address
(`falcon.pipedrive.com`). Read with API v2 (`x-api-token` header, cursor paging, 500 per page) for stages,
organisations, people, deals and activities, and v1 for users and notes (v1 lists of the other objects are
out of support since August 2026).

**Freshsales.** Profile settings → API settings: the API key and the account address
(`falcon.myfreshworks.com`, or the classic `falcon.freshsales.io`). Accounts, contacts and deals are read
through their "All …" views, tasks (open and completed) and sales activities (logged calls and meetings)
through their lists, owners, stages and currencies through the selectors. Freshsales has no list of notes:
they are reported as not read (export them).

**Bitrix24.** Developer resources → Other → Inbound webhook with the CRM and Users permissions, created by
an administrator (activities need one). The webhook URL is the secret. Companies, contacts, deals (stage
semantics give won and lost), deal stages of every pipeline, users and activities (a deal's, contact's or
company's; leads' are not brought over) are read 50 per page, pacing two requests a second. Timeline
comments and the tasks module are not read.

**Kommo / amoCRM.** Settings → Integrations → create a private integration → Keys and scopes → long-lived
token, plus the account address. Companies, contacts, leads (deals, with their main contact and company),
pipelines, users, tasks and the notes of leads, contacts and companies (text notes and calls; system
messages are skipped) are read 250 per page, at most seven requests a second. The deal currency is the
account's.

**Salesforce.** Salesforce no longer lets new connected apps be created; the org's admin creates a local
**External Client App** (Setup → External Client App Manager → New, distribution *Local*): enable OAuth,
callback URL `${PUBLIC_URL}/crm/import/callback` (shown in the dialog), scopes `api` and
`refresh_token, offline_access`, *Require secret for Web Server Flow* and *Require PKCE* on; then permit
the users who will connect. The consumer key and secret are entered in the dialog (with the My Domain when
the org blocks `login.salesforce.com`, or *Sandbox* for `test.salesforce.com`). After consent the server
exchanges the code (with the PKCE verifier) and reads with SOQL through REST API v62.0: users, opportunity
stages, accounts, contacts, opportunities (with `CurrencyIsoCode` in multi-currency orgs), tasks, events
and classic notes, following `nextRecordsUrl`. An expired access token is refreshed once.

## API

All paths are under `/api/companies/:cid`.

| Method | Path | Body | Response |
| --- | --- | --- | --- |
| GET | `/crm/import` | – | `{apis, unscoped: {app: records}, redirect_uri, current: {id, source, status} \| null, imported: {app: records}}` (accountant) |
| POST | `/crm/import` | `{source, namespace, bundle, source_currency?, stages?, owners?, adopt_legacy?, dry_run?}` (files) or `{job, source_currency?, stages?, owners?, adopt_legacy?, dry_run?}` (a connection, admin) | dry run `{dry_run: true, report: Report}`; else `{dry_run: false, result: Counts}`. `409 busy`, `409 import_not_ready` |
| POST | `/crm/import/connect` | `{source, token?, host?, client_id?, client_secret?, sandbox?}` | `201 {id, status: "fetching" \| "connecting", authorize_url}` (Salesforce: the URL to send the browser to). Replaces an earlier connection. `422` per field (`required`, `invalid`); 20 per company per hour |
| POST | `/crm/import/jobs/:id/callback` | `{state, code?, error?}` | `{id, status: "fetching"}`; `409 invalid_state`, `409 access_denied`, `502 source_error` |
| GET / DELETE | `/crm/import/jobs/:id` | – | `{id, source, status, error, counts \| null, result \| null}` / `204` |

`namespace` is the source account for files (1–200 characters). When `unscoped` includes this app,
send `adopt_legacy` (true to link the earlier records, false to keep separate).

`source`: `salesforce`, `hubspot`, `zoho`, `pipedrive`, `dynamics`, `freshsales`, `bitrix24`, `kommo` or
`other`. `stages` maps the report's stage names to stage ids, `owners` its owner keys to member ids; what
is left out takes the suggestion. Job `status`: `connecting` (Salesforce, waiting for consent),
`fetching`, `ready`, `done`, `failed` (`error` says why).

When `report.missing_currency` is positive, send a code from `report.currencies` as `source_currency`
on import. A missing or invalid choice returns `422` and leaves the connection ready to retry.

```ts
type Bundle = {
  accounts: { id?; name; trn?; email?; phone?; website?; street?; city?; region?; postal_code?; country? }[];
  contacts: { id?; name?; first_name?; last_name?; title?; email?; phone?; account?; account_name?;
              street?; city?; region?; postal_code?; country? }[];
  deals: { id?; title; account?; account_name?; contact?; contact_name?; amount?; currency?;
           stage?; status?: "open" | "won" | "lost"; close_date?; owner?; description?; created? }[];
  notes: Activity[];   // notes and logged calls, meetings, emails
  tasks: Activity[];   // to-dos; done calls, meetings and emails among them go to the timeline
  users: { id; email?; name? }[];
  stages: { id?; name; kind?: "open" | "won" | "lost" }[];
};                     // every field a string; dates YYYY-MM-DD or RFC 3339
type Activity = { id?; kind?: "note" | "call" | "meeting" | "email" | "task"; subject?; body?; date?; done?: boolean;
                  account?; account_name?; contact?; contact_name?; deal?; deal_name?; parent?; parent_name?; owner? };
type Report = {
  source: string;
  missing_currency: number;
  currencies: string[];
  counts: Counts;
  stages: { source: string; kind: string; deals: number; suggested: string; target: string }[];
  owners: { source: string; label: string; records: number; suggested: string | null; target: string | null }[];
  pipeline: Stage[];                                   // ours, to choose from
  members: { id: string; name: string; email: string }[];
  problems: { code: string; count: number }[];
};
type Counts = { customers; customers_matched; contacts; deals; notes; tasks; already: number };
```

Problem codes: `account_without_name`, `contact_without_name`, `deal_without_title`,
`task_without_title`, `empty_note`, `unlinked_note`, `invalid_amount`, `invalid_currency`,
`invalid_date`, `contact_account_missing`, `notes_unavailable`, `activities_unavailable`,
`tasks_unavailable`, `truncated`, `read_incomplete`.

## Limits and what to check with real exports

- The presets follow the vendors' documentation and published samples; the test fixtures are synthetic.
  Salesforce (API field names), HubSpot and Dynamics headers are well documented. **Pipedrive, Zoho CRM,
  Freshsales, Bitrix24 and Kommo export headers are partly unverified** (they follow the account language
  and settings): check the detected file kinds and the *Columns* of the first real export, and fix the
  preset in `crmimport.ts` if a column is missed. The API readers of Freshsales (response keys, the
  per-page maximum), Bitrix24 (legacy address fields) and Kommo (`_links.next`) follow the docs but have
  not met a live account.
- Not brought over: leads (Salesforce, Zoho, Bitrix24), Salesforce enhanced notes (`ContentNote`) and
  files, attachments, emails' full bodies where the app redacts them, custom fields (map one onto a field
  by hand), products and quotes on deals, Bitrix24 timeline comments and tasks module, Freshsales notes.
- A deal's probability comes from our stage, not from the other app.
- `shortcut: an API read stops after 200 pages per list` (20 000 – 100 000 records) and reports
  `truncated`; the rest can be imported from export files.
- `shortcut: one file import is one request of up to 8 MB`; import big CRMs in turns as above.
- Open tasks keep their due dates: overdue ones appear in the daily task reminder of their assignee.
- Zoho CRM and Dynamics 365 have no token-only API (both need an OAuth app registration): use files. A
  Salesforce-style connection for them is the natural next step (per-company OAuth app settings).
