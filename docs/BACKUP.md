# Full backup and restore

An owner or admin downloads everything one company holds as encrypted zip parts, and an owner restores
them into a new, empty company: on the same server or another one. The database backups the operator
runs are a separate, whole-server safeguard ([OPERATIONS.md](OPERATIONS.md#backups-and-point-in-time-recovery)).

Code: `backend/src/backup/` (`mod.rs` jobs and endpoints, `archive.rs` the zip parts and the manifest,
`tables.rs` what is in and what is out). Tests: `backend/tests/full_backup.rs`. UI: Settings → Import / Export
(`web/src/lib/components/FullBackup.svelte`).

## What is in a backup

Every company table of every module, decrypted with the member's company key: the profile and the
settings of every module, customers, items and stock, sales and purchase documents with their frozen
snapshots and XML, expenses, received e-invoices, the ledger, fixed assets, budgets, tax returns, bank,
payroll, time and attendance, people (HR profiles, employee documents, positions, applicants;
[PEOPLE.md](PEOPLE.md#backup-and-key-rotation)), expense claims, CRM (deals, notes, tasks, contracts, outreach,
calls, do-not-call), projects and time, purchasing, point of sale, excise, marketplaces, reports and packs, custom
field definitions (their values are inside each record) and automation rules with their run log, so that a rule does not repeat what it already did for a document ([CUSTOMIZATION.md](CUSTOMIZATION.md)),
plugins' settings and data, record history, the folders of Files with their access rules and retention, and the
numbering sequences. Files are entries of their own: the logo, expense attachments, inbox documents, contract files,
expense claim receipts, employee document scans and CVs, and every version of every file in Files.
When a payment plugin is restored, its clearing account, payment links, receipts and refunds follow the new
installation ID. Re-enter the plugin's secret settings before using it again.

Left out: the careers page with its key (publish it again).

`backend/src/backup/tables.rs` lists every exported table, every excluded table with its reason, and the
columns left out. A test (`coverage_problems`, run by `tests/full_backup.rs`) compares those lists with the
database: a new table, or a new column of `companies`, fails it until someone decides whether it is
exported or excluded, and why.

## What is deliberately left out

The manifest lists each item under `excluded` with a group and a reason; the restore screen shows the
groups.

| Group | What | Why |
| ----- | ---- | --- |
| `secrets` | Credentials of connected services: e-invoicing (ASP) and filing provider, AI provider keys, payment providers, the company mail server and mailbox, the calling account, own sign-in apps, the bank bridge and bank feed connections, the exchange-rate provider and its key; API tokens and agent, payment and plugin grants; webhook endpoints (signing secrets); messenger bots and links; the inbound e-invoice address (its secret key); plugins' secret settings | A backup is a portable file: these stay on the server. Enter them again after a restore. |
| `members` | Members, pending invitations, assistant chats, bell notices from automation rules | Members hold the company key sealed to their own account; invite them again. Chats belong to their author. |
| `links` | Public share links, customer and supplier portals, the answers given on them and invoices suppliers sent that no member opened yet; the careers page; links of Files (shares, signature and document requests) and their files | Their keys are in links already sent; share again. Applied portal answers are already in the quotes and purchase orders, opened invoices in the purchases inbox; signed copies and received uploads are files. |
| `logs` | The audit log, the chain of posted documents | It stays on the server that wrote it (never purged there). An audit log brought in from a file could not be trusted. The restore writes its own entry; restored records join the chain when they are next written. |
| `transient` | The loaded sanctions list (load it again), queued webhook events, automation events and plugin jobs, imports and moves in progress, the mailbox read position, deliveries still sealed to the inbox key, a finished call's voicemail text | Work in progress, not records. |
| `consent` | Who switched AI, messengers or agents on | A person's consent is given again in the restored company. |
| `keys` | The company's id, keys, recovery key and creation time | The restored company keeps its own. |

Plugin installs are restored only when the server has the same plugin package; the check shows how many
are skipped.

A VAT group's registration is left out (it names the other member companies: register the restored company in a
group again from the first period not filed yet), but what the group's approved returns gave the company's own
purchases (`vat_group_shares_enc`) comes back with them, so its books stay as they were and its later returns take back
or recover again from the group's figures. Only the shares in effect when the backup is made go into it: one of a group
return reopened since is left out. The days the group's filed returns closed (`vat_group_periods`, the
representative's own marked), with what they deferred until the supplier is verified and released, and the days its own
return of a period it joined or left within reported (`filings.reported_from`, `reported_until`) come back too: the
restored company's tax years, own returns, books, capital assets scheme locks and audit files keep its days in the
group as they were ([TAX-FILING.md](TAX-FILING.md#vat-groups), "Restored, registered again"). Registered in a group
again, the shares of its days before that registration stay, in its next backup too.

A Corporate Tax Group the company is or was in (`tax_group_records`: the Parent's the whole group with its returns
marked filed and their disclosures, another member's only its own part of them) comes back as the restored company's own closed copy under a new group id, the company taken out of the group: its own
Corporate Tax returns keep its years in the group, from its first day to the last group return filed with it, as the group's and carry on with what it took
out after the last one, and the copy is never a Tax Group to work with or written into the live members (test
`a_restored_member_keeps_a_closed_copy_of_its_tax_group`; [CONSOLIDATION.md](CONSOLIDATION.md#encryption)).

Exchange rates (`fx_rates`) are not company data: public rates, fetched again when needed
([FX-RATES.md](FX-RATES.md#cache)).

## Format (version 2)

A backup is `NN` independent zip files named `<company>-<date>-part-01-of-NN.zip`. Each part is a complete
zip in which every entry is compressed (Deflate) and encrypted with **AES-256, WinZip AE-2** (7-Zip,
WinZip and Keka open it with the backup password). Entry names are not encrypted (zip keeps them in the
clear); they hold only table names and record ids.

```text
manifest.json                                   in every part
data/<table>/000001.jsonl                       rows of a table, JSON Lines, up to 4 MiB per entry
files/<table>/<column>/<record id>.<ext>        a file (logo: files/companies/logo_enc/company.png)
```

A part ends before the next entry would take it past the chosen size (100 MB, 250 MB, 500 MB or 1 GB;
the API accepts 1 to 4096 MB), so no entry spans two parts and losing a part loses only its own entries.
A file larger than the part size gets a part of its own. The manifest is added to every part last, so
all parts become downloadable together when the export finishes (each carries the complete manifest,
which is known only then).

**Rows.** One JSON object per line with every column of the table as PostgreSQL's `to_jsonb` writes it
(`bytea` as `"\\x…"` hex, dates and times as ISO 8601). A column encrypted with the company key holds
its decrypted value:

- `{"json": …}` a document (most `data` columns);
- `{"b64": "…"}` other bytes (base64url);
- `{"file": "files/…"}` a file entry;
- `null` when the column was empty or is left out.

`data/companies/000001.jsonl` holds only the columns a restore brings back (profile, logo, payroll
settings, first-setup state, numbering sequences, tax calendar, AI autonomy).

**`manifest.json`** is `{"manifest": {…}, "hmac": "<hex>"}`:

```json
{
  "format": "fiscenvo/full-backup", "version": 2,
  "export_id": "…", "exported_at": "2026-12-12T09:30:00Z", "generator": "Fiscenvo 0.1.0 …",
  "schema": 73,
  "company_id": "…", "company_name": "Falcon Trading LLC",
  "parts": 3,
  "tables": { "customers": 12, "invoices": 340, "…": 0 },
  "files": 57,
  "entries": [ { "name": "data/customers/000001.jsonl", "part": 1, "size": 18342, "sha256": "…" } ],
  "excluded": [ { "what": "companies.ai_enc", "group": "secrets", "reason": "AI provider keys: …" } ],
  "kdf": { "alg": "argon2id", "m_kib": 65536, "t": 3, "p": 1, "salt": "…" },
  "integrity": { "audit": { "seq": 412, "hash": "…" }, "postings": { "seq": 96, "hash": "…" } }
}
```

`integrity` holds the last entries of the company's integrity chains when the backup was made (absent in backups
made before them): the chains stay on the server, as the audit log does, and *Team → Integrity of the records →
Check against a file* finds these heads there again, so a history rewritten after the backup shows
([SECURITY-MODEL.md](SECURITY-MODEL.md#other-controls), "Integrity chain").

`hmac` is HMAC-SHA256 over the exact bytes of the `manifest` value, keyed with
`HKDF-SHA256(Argon2id(backup password, kdf.salt), info "fiscenvo/backup-manifest/v1")` (the Argon2id
output passes through the same `einv/kek/v1` HKDF step as account keys first, `crypto::derive_password_keys`).
`schema` is the highest database migration of the exporting server.

## Integrity checks on restore

All parts are uploaded (any order; a duplicate is ignored). Before anything is written the server checks,
and refuses with a reason:

| Check | Refusal |
| ----- | ------- |
| Each file is a zip with a `manifest.json` that opens with the password | `not_a_backup`, `wrong_password` |
| The manifest's HMAC is valid (format and version known) and within the [limits](#limits) | `manifest_altered`, `newer_version` |
| All parts carry the same manifest, and each part holds exactly the entries the manifest lists for it | `mixed_backups`, `unknown_part` |
| Every part `1..NN` is present | `missing_part` (with the part numbers) |
| Every entry decrypts (AE-2 authentication code) and has the listed size and SHA-256 | `entry_altered` (with the entry name) |
| The backup's schema is not newer than this server's | `newer_version` |
| Sales documents are what the app stores: each row's kind is its document's, only issued documents carry payments, payments are dated and in cents. A negative amount must reverse a previous receipt on the same invoice and match the cheque register and return date, or, a card chargeback, take back no more than a Stripe receipt of the same payment intent holds (a file re-signed by someone holding the password still passes the checks above) | `invalid_record` (with the entry name) |
| While restoring: every row gets a new id, and a reference to another record (a foreign key, the invoice or quote of a sent-email log, whose reminder stages are unique across companies) points to a record of this backup, never to one of another company. A sent-email log's customer (its timeline) that is not one of the backup's is left empty rather than refused (one purged from the trash after an invoice's reminder named it, in backups made before the purge cleared it): it never names another company's record | `invalid_record` (with the entry name) |

Whoever picks a backup password can sign a file, so the restore trusts nothing in it beyond the checks: every
row's `company_id` is set to the restoring company whatever the file says, and the columns a backup leaves
out (`excluded`) are cleared.

Each refusal is written to the audit log as `data.import_refused` with its reason. Payments inside filed
VAT periods are not refused here: the backup brings its own filed returns, and a payment can be recorded
in a filed period while its books are open (the JSON import below, which merges into a company with its
own returns, refuses them).

## Restoring

1. Create a new company (it gets its own keys and recovery key), open Settings → Import / Export in it.
2. Choose all parts and enter the backup password; **Check backup** uploads them in 4 MiB pieces, verifies
   everything and shows what the backup holds per module and what is not in it.
3. **Restore into this company**: in one database transaction the rows are written with new ids (every
   reference inside documents follows), every encrypted value is sealed with this company's key, files
   go back byte for byte, documents keep their numbers, snapshots and XML, the numbering sequences and the
   tax calendar continue where they were. The ledger and the VAT returns are computed from these records,
   so their figures are identical. For a backup made before migration 0540, the original ledger
   calculations apply through the last closed day or end of an approved or filed period, including
   VAT group periods. The Excise cutoffs an older backup lacks (warehouse movements, rounding, laboratory evidence of sugar,
   duty already paid) are set the same way, so the figures of filed Excise returns stay as filed. Newer backups carry their own cutoffs. Instructions to a bank keep the key the bank knows them by: a salary file or a
   virtual account whose key was its row id keeps the old id as its key, so after connecting the bank again it is
   asked about, and sent again, as the same instruction. As the audit log stays behind, a supplier payment batch
   or a pay run restored without a record of its downloaded bank or WPS file counts as downloaded: it is not sent
   through the bank as well. A direct-debit mandate from a backup made before mandates kept their signed form's id
   beside the record (migration 0316) has the form read out of its sealed record at the next visit of a member;
   until then nothing in that company's trash is purged, so the payer's signed form is never lost.

**Automatic work starts paused.** The company the backup came from may still be in use, on this server or another, with
the same customers and the same next numbers. So a restored company issues no recurring document, sends no payment
reminder, statement or management pack, runs no automation rule, plugin schedule or outreach campaign, and fetches
nothing from banks or providers until an owner or admin chooses **Resume automatic work** in the notice at the top of the app
(`POST /automation/resume`, `companies.automation_paused`). Schedules, rules and settings come back as they were and
carry on from there; what fell due meanwhile is then made. Opening the dashboard, an invoice or a tax return asks no
provider about payments, refunds or a filing either, so a customer's authorised payment is never captured by the copy.
**Check replies now** reads the mailbox and runs no step of a campaign.
What a member does by hand (issue or send a document, make a payment link, start a refund) is not held back, nor is a
customer's own visit to a payment link made here, and deadline reminders to the company's own members (tax, payroll, contracts, cheques) are sent from both copies.

A sanctions list is the server's public data and is not in a backup; the matches and the decisions on them are. They keep
holding invoices and payments in the restored company, and Settings → Compliance asks to load the list again, because
nobody new is screened before that ([COMPLIANCE.md](COMPLIANCE.md#sanctions-screening)).

If a register has recorded tenders and is still issuing the sale or refund, the export stops with
`pos_pending`. Finish the transaction on its register, then start a new backup. A paid draft cannot
be transferred safely to another company's register.

A receipt with extra trailing zeroes, such as `105.000`, restores with its original value.
Both backup formats reject amounts with a non-zero fraction of a fil.

An invoice receipt created during a bank match keeps the link to its statement line under the
restored id. Resetting an interrupted match removes that receipt before another match can post.

For full backups made before bills had separate payments, the restore date in Dubai is the cutoff used by
migration 0100. A planned transfer due after the purchase and still to come becomes the bill’s due date.
A transfer due that day stays paid if an account recorded the payment. Earlier payments stay as booked.
Newer backups keep their own cutoff. The original purchase and any filed return stay intact
(Cabinet Decision 74 of 2023, Arts. 2 and 4, accounting records and supporting documents).

After a successful restore, Settings reloads the restored company and its forms. A profile still
open in another tab will be refused on save (`409 profile_changed`). Reload that tab to edit.

**Only into an empty company.** The final check and restore hold the same exclusive company lock
as filing a return. A posting checked against the earlier books must reload and retry, so it
cannot change a restored filing (Cabinet Decision 74 of 2023, Articles 2 and 4). The server refuses with
`company_not_empty` when the company has any record. So nothing in it is a duplicate of something already
there, and every row of the backup comes back as it was, without the duplicate checks of manual entry and
imports: two purchases with the same supplier and document number on different dates (a duplicate the user
confirmed, FTA checklist 2.17) are both restored. Rows a new company gets on first use (module
settings, the untouched main stock location and deadline reminders sent) are replaced. Its own
history is kept. Adding a warehouse or editing the main location makes a company non-empty, even
before any stock movement.
References to people the restoring member shares no company with are cleared (for example who decided an
approval, when that person is on another server or never worked with them): keeping any account the file
names would let a file probe which accounts exist and show their names in the history.

The JSON backup of earlier versions (`format: "fiscenvo/backup"`, `version: 1`) is still restored by
`POST /import/backup` (Settings → Import / Export → Backup file from an earlier version): customers, invoices and
expenses, merged with duplicates skipped. There "duplicate" means a record the company already has: an invoice
with the same number, a draft with the same source UUID, a customer with the same TRN or name,
an expense with the same supplier, kind, document number
and date (without a number, the same amounts, currency and description), each matched once. Every expense of the file
that passes validation comes back, the same supplier document on two dates included. Purchase matching
and insertion take the same lock as manual entry and CSV import, so even simultaneous merges of the
same purchase record it only once.
Expected purchases remain unposted until confirmed. Use a full backup for purchases with a supplier
write-off notice (VAT Decree-Law Art. 64(2)) or a credit, advance, set-off, loan or retention settlement. A legacy merge
refuses those rows because omitting a notice or either side of the application changes the books.
Those files do not hold deleted customers, so an issued document
whose customer was deleted comes back with its frozen buyer and no customer link. A credit can still be
applied between two such documents if their frozen customer IDs and TRNs agree. The check uses the
recipient recorded at issue (VAT Executive Regulation Art. 60(1)(c)). Rows whose kind differs
from their document, payments on drafts, and payments dated in a filed VAT period or the closed books of
the company are refused row by row.

A draft must carry its source `id` (UUID). Two identical drafts with distinct IDs are separate records. The
first import keeps that ID alongside the new invoice so even issuing it or moving it to the trash cannot make
the original draft import again. Check the trash before restoring a missing draft. Old imports that discarded
the source ID cannot be matched reliably. Check their drafts before importing an older file again.

A pending online refund against a credit note blocks the whole legacy merge, including its preview.
Resolve it at the source and make a fresh backup, or restore a full backup. A partial merge could
otherwise make the reserved credit available to spend while the refund is in progress.

## Jobs, memory and storage

Export, check and restore run as background jobs started by the member's request: the task holds the
company key in memory only while it runs (the server has no company key of its own), and the browser
polls the job. One job runs per company at a time. A job reports at least once a minute; one silent for 10 minutes (its
instance stopped) is `failed` with `interrupted`, for every request alike: a restore can be checked again from the
files already uploaded, take more files or be deleted, and the company's next job can start. A restore writes its end
together with the restored records, so it never counts as failed once they are there.

The export reads one consistent snapshot (`REPEATABLE READ`) table by table with a database cursor: memory
holds one row and one data entry of up to 4 MiB; parts are written to the instance's temporary directory
and then stored in `backup_chunks` in 4 MiB chunks, so any instance can serve the download. A part's
chunks are deleted when the browser says it has the whole part (`POST …/parts/:n/received` with its size: the
server cannot see whether the last bytes arrived); a download that broke off is simply made again. Whatever is left is
deleted an hour after the job's last activity: every chunk downloaded and every part confirmed starts that hour again
(hourly housekeeping). Uploaded parts are stored the same way and copied to temporary files for
the check. The restore keeps a map of old to new ids in memory (about 64 bytes per record).

The audit log says `data.export_started` when a backup is asked for and `data.exported` (`format: "full"`), once, when
its last part has arrived. The [certification readiness](API.md#certification-readiness) check counts only the second: a backup that failed or was left on the server is
in nobody's hands.

Temporary disk space needed: the size of the backup, on the instance that runs the job.

## Limits

A file anyone can sign must not exhaust the server, so a restore refuses (`manifest_altered`) a manifest
beyond these bounds before reading anything else, and the upload stops at its cap:

| What | Limit | Why |
| ---- | ----- | --- |
| Parts | 256 (`backup/archive.rs` `MAX_PARTS`); an export that would need more fails with `too_many_parts` | A restore keeps every part open; the browser uploads up to 256 files |
| One entry | 64 MiB uncompressed (`ENTRY_MAX`) | It is read into memory to check its SHA-256; an export writes data entries of about 4 MiB and files of a few MiB, so more is a zip bomb |
| Argon2id of the manifest | `p` 1–8, `t` 1–10, `m_kib` from `8 × p` to 256 MiB, salt 16–64 bytes; exports clamp the server's own parameters to these | Memory and time per check. It runs once per check (every part must carry the same signed manifest) and waits for a slot of the server's KDF concurrency (one per CPU, shared with sign-ins) |
| Uploads waiting for a restore | 4096 chunks (16 GiB) per member, across jobs and companies, until the jobs are deleted or expire (`413 backup_too_large`); a member's uploads are counted one at a time, so parallel uploads cannot pass it together | They are stored in the shared database |
| Jobs | One running export, check or restore per company; starting one is atomic (`409 backup_running`) | A double click would otherwise start the same job twice or two exports at once |

A backup larger than 16 GiB can still be opened with 7-Zip and the backup password, but not restored through
the app.

## Endpoints

See [API.md → Full backup](API.md#full-backup). API tokens cannot reach them: a full backup is a
person's decision, confirmed with their password.
