# Files (company documents)

**Files** is the company's document store: nested folders, files with versions, tags and links to records,
search, retention per folder, public links (a share, a signature request, a document request), and a view of
the files other modules already keep. Code: `backend/src/files/` (`mod.rs` the store, `links.rs` the public
links), web app `web/src/routes/c/[cid]/files`, the public page `web/src/routes/f/[id]`. Migration
`0088_files.sql`.

Employee documents and their expiry dates belong to the HR profiles; members who reach People see them in
*From records* (below), and files can be linked to employees like any record (`employee` links).

## Access

Files is its own area (`files`) in [access per area](SECURITY-MODEL.md#access-per-area): owners, admins and
accountants have it in full, viewers can read, cashiers and employees have none. An owner or admin can lower
it per member like any area.

Each folder can narrow it further, for its files and everything below it:

- **An access area.** Only members who reach that area see the folder (view to open it, full to change what
  is in it), measured by their role and their restrictions together: a folder set to *payroll* is closed to
  accountants and viewers (their role has no payroll) and to an admin whose payroll the owner closed.
- **Named members.** Only these members see it. Owners and admins always do (they manage the folders); an
  area still applies to them.

A subfolder needs every folder above it. Only owners and admins set a folder's area, members and retention;
accountants create, rename and move folders within what they can change. A folder that someone cannot see
does not exist for them: its files are left out of lists, search, the trash and links, and direct requests
answer 404. Files at the top level follow the files area alone.

## Files

- **Upload**: drag and drop or pick several at once; each file is one request of at most **5 MB**. The type
  comes from the bytes, never from the browser: PDF, PNG, JPEG and WebP by their signature; Word, Excel and
  PowerPoint (`.docx`, `.xlsx`, `.pptx`) only when the zip holds that format's main part and no macros (a VBA
  project, or a macro-enabled content type); CSV and plain text only as UTF-8 without NUL bytes. Anything else is refused (`422 file: file_type`). Files are stored
  encrypted with the company key (`file_versions.file_enc`, the same sealed storage as receipts and
  contracts).
- **Preview** in the browser for PDFs and images; other types download (`Content-Disposition: attachment`).
- **Versions**: uploading a replacement adds a version; every earlier version stays and can be downloaded.
  Versions are never deleted on their own.
- **Rename, move, tag, date, describe, archive** (archived files leave the lists unless *Show archived* is on)
  and **delete** to the 30-day trash ([API.md](API.md#trash-mandatory-recycle-bin)).
- **Custom fields** of files ([CUSTOMIZATION.md](CUSTOMIZATION.md), record type `file`): on upload and edit,
  checked and sealed with the file's data; automation rules hear `file.created`, `updated` and
  `request_fulfilled` (a document request's first file), and reach only members who see the file's folder. A folder goes to the
  trash only when empty; a file comes back from the trash only into a live folder it may still change.
  Whatever goes into a folder (an upload, a move, a new subfolder, a restore) holds it until it is saved, and trashing
  the folder takes it first and then checks that it is empty: an upload racing the trash is refused
  (`422 folder_id: not_found`) or keeps the folder out of the trash (`409 folder_not_empty`), never hidden in it. A trashed
  folder that still holds a live file or folder (left by an earlier version) is never purged: restoring it brings them back.

### Search

By words in the name, tags, description and the labels of linked records, by tag, by linked record (a kind,
or one record), and by date (the document's date, else the date it was added). Search runs **in memory per
request** over the decrypted metadata of the files the member can see; nothing is indexed in plaintext.

File contents are not searched: there is no PDF text extractor among the dependencies, and parsing untrusted
PDFs by hand is neither cheap nor safe. A description written on the file is searched.

### Links to records

A file can be linked to customers and suppliers kept as contacts, invoices, sales orders, delivery notes,
expenses, supplier profiles, employees, applicants, projects, deals and contracts, and to the evidence of entries:
manual journals, fixed assets, bank lines, bank facilities, purchase orders, pay runs and payment batches. The
record's page shows its files (customer, invoice, sales order, delivery note, supplier, project, deal, contract,
expense, employee in People and Payroll, applicant, a journal entry's folder button, a fixed asset, a bank line in
the reconcile panel, a facility, a purchase order, a pay run, a payment batch) and can add one, uploaded to the top
level of Files and linked; a new journal entry can carry its files when it is posted. A correction starts with no files selected. The label is taken when
linking, so search finds a file by its customer's name.

A link respects both areas (Files, and the record's: `files::link_scope`):

| Kind | Area | Also needs a view of |
| ---- | ---- | -------------------- |
| `customer`, `invoice`, `sales_order` | sales | – |
| `delivery_note` | sales | inventory |
| `expense`, `supplier` | purchases | – |
| `employee`, `applicant` | people | – |
| `project` | projects | – |
| `deal`, `contract` | CRM | – |
| `journal`, `fixed_asset` | accounting | – |
| `bank_transaction`, `bank_facility` | bank | – |
| `purchase_order` | purchases | – |
| `payroll_run` | payroll (owners and admins) | – |
| `payment_batch` | purchases | bank |

- **Linking** needs a view of every area of the kind (`403 area_restricted`).
- **Seeing a link**: links to records of areas a member cannot see are left out of the files they are shown
  (with their labels: a customer's name is sales data), out of search by label, and `?link=` lists nothing
  for such a kind. Such links stay on the file when that member saves it.
- **Personal data**: a file linked to an employee or an applicant is not shown at all to a member who does
  not reach People (an accountant, an admin whose People access is None): not in lists, search, the trash or
  its links, and `404` when asked for. Employees are HR's records (People), not Payroll's: a payroll-only
  admin does not see them either.

### Files other modules keep

*From records* lists, without copying them, the expense receipts (purchases), the document inbox (purchases:
documents uploaded there, sent from Files to create an expense, and the PDF invoices suppliers send through
their portal, which land there through the inbox's own sealed insert), contract files (CRM) and employees'
UAE documents with a file (`employee_document`, People: owners and admins who reach it), each only for members
who reach its area, and opens them through their own endpoints. Employee claim receipts are not listed: a
claim is visible to its claimant and its approvers only.

### Purchase files

A purchase keeps every file it has had (FTA Requirements Document 3.2.2: "prevent the editing and deleting of
entries", with the previous and the current entry; VAT Decree-Law Art. 78). Replacing a purchase's file, or removing
it, moves the file it had into its version (`expense_files`, migration 0117, sealed with the company key like the
current file): each version keeps its number, SHA-256, type, size, pages, who added it and when, and who replaced or
removed it and when. The purchase's form lists them under **Versions of the file**, each can be opened as it was
(`GET /expenses/:id/attachments/:version`), and the purchase's history and the audit entry `expense.attachment_updated`
name the old and the new SHA-256. With **corrections by adjusting entries only** on, a booked purchase can gain a
file but never lose one (`409 adjusting_entries_only`); in a filed period or closed books nothing changes
(`409 period_locked`). A file a purchase had before 14 December 2026 stays where it was and gets its version row the
first time it is replaced or removed. Versions go with the purchase, in the full backup too. A document of the inbox
that became a purchase is its source and is never purged from the trash.

**Pages photographed one by one.** In the document inbox, **Photograph pages** takes a photo of each page of one paper
document, in order (pages can be moved up or down and removed before saving), and the server assembles them into one
PDF, every page in its place (FTA Decision 4/2026 Art. 2: an electronic copy "must include all the pages in the same
order as the original document"; partial scanning is not accepted). The inbox shows its page count, and so does the
purchase it becomes. When the text read on the device says "Page 1 of 3" and fewer pages were photographed, the
reading notes that pages are missing. Up to 30 pages, each at most 5 MB, together within the 8 MB request.

### Create an expense

*Create expense* copies the current version (a PDF or a photo) into the
[document inbox](API.md#document-inbox-receipts-invoices-pdfs--expenses) and opens it there, where the AI or
on-device reading fills the expense and a person checks it. The expense made from it is linked back to the
file. It needs full access to purchases. A version of a file has one document there: asked again, by the same person or
another, *Create expense* opens that document (taken out of the trash if it is there) with the purchase made from it, so
one receipt is not booked twice. A new version of the file is another document.

## Links

All three kinds are zero-knowledge, like invoice share links and customer portals: the page and its files are
encrypted (AES-256-GCM) with a random key that exists only in the link's URL fragment (`/f/{id}#{key}`, never
sent to the server) and, sealed with the company key, in `file_links.key_enc`, so members can copy the link
again. Whoever holds that URL downloads, signs or uploads, so the links list shows it (`url`) only to members
who may change the link's file or folder (`can_write`: an accountant or above with the files area in full and
the folder's rules), and a request's URL also to the member it is addressed to; they alone revoke it
(`403 area_restricted` otherwise). Links to records on a request show only those the member may see, and a
request linked to an employee or an applicant is People's, like such a file. Moving a file or a folder to the
trash revokes its links (restoring it does not bring them back). The page proves it holds the key with `X-Link-Proof: b64u(SHA-256("fiscenvo-files:" ‖ key))`; only
SHA-256 of the proof is stored, so an id alone opens nothing. Whatever arrives through a link is encrypted by
the visitor's browser with the same key, so the server cannot read it either; the next request of a member
holding the company key (opening Files, the links list, or the company's automation) turns it into files.
Revoked or expired links answer `410`; unknown ids and wrong proofs answer `404` alike. Public endpoints are
rate limited per address (an IPv6 network of 64 bits counts as one).

### Share a file or a folder

Expiry (7, 30, 90 days or a year), an optional **password** (at least 8 characters; an Argon2id verifier is
stored, the page sends it in `X-Link-Password` with every request; 10 wrong tries per address and link per
hour and 200 a day per link from everywhere, a right one clears the count; Argon2id runs within the server's KDF concurrency like logins), a
**download count**, and **revocation**. A folder link holds the files directly in the folder when it was made
(not its subfolders; at most 50 files and 100 MB), except files linked to an employee or an applicant: those
are personal data, shared one by one. Files added later need a new link, because the server cannot re-encrypt
them without a member's visit.

### Request a signature

For a PDF or an image. The request names the version opened for review, for both typed acceptance and
UAE PASS. If it has been replaced, open and check the new version before requesting a signature.
The signer opens the link, reads the document, types their name, ticks *I have read and
accept this document* and accepts, once. The server records the time and the IP address and browser it saw;
the typed name and the SHA-256 of the document the signer's browser received arrive encrypted. At the next
member visit the signed copy, named after the version and its signer (*offer (signed by Khalid Nasser)*), joins the file's
versions ([Signed copies](#signed-copies-and-new-versions)): an **audit trail page** (in English and
Arabic: the document's SHA-256 as sent, the hash the signer's browser computed, who asked and when, the
signer's name as given and as typed, the time, IP address and browser, the link id and what kind of signature
this is), then the document exactly as sent. The evidence is kept with that version, sealed with the company
key; the plaintext address and browser are cleared from the link then. An acceptance whose hash is not the
one of the document sent, or whose typed name is more than one line, is not stored: the link opens for signing
again (`file.signature_invalid`). A PDF the signed copy could not include is refused when the signature is
asked for (`409 file_type`). Emailing the link is optional (the company's mail server, else the instance's).

#### Signed copies and new versions

While the version that was signed is the current one, its signed copy becomes the current version. Several signers of one
version make a copy each, the last of them the current one. Once another version has replaced the signed one, a copy signed
afterwards is kept right under that newer version and never becomes the current file: previews, links and *Create expense*
go on using the newer text. Each signed copy says which version it signs (`signature.version_id`).

Uploading a new version while people are still asked to sign the old one asks whether their requests end. **End them and
upload** closes their links (`end_signatures: true`); **Keep them and upload** leaves them open. Without `end_signatures` the
API leaves them open.

#### What the law says, and what this signature fits

Sources: UAE Federal Decree-Law No. 46 of 2021 on Electronic Transactions and Trust Services (in force 2
January 2022; official English translation on u.ae and TDRA's reference translation), Cabinet Resolution No.
28 of 2023 on its Executive Regulation, Federal Law No. 1 of 2006 (repealed by Art. 53(1) of the 2021 law),
Federal Decree-Law No. 35 of 2022 on Evidence. Read on 12 December 2026; the Arabic text prevails.

- The law defines three kinds (Art. 1): an **electronic signature** (what this is), a **reliable** one (Art.
  19: under the signer's sole control, identifies them, reveals changes; "advanced" in TDRA's translation)
  and a **qualified** one (a reliable signature made with a qualified device and certificate, Art. 1 and 20).
- Only a qualified signature is equal to a handwritten one (Art. 18(3)). A reliable one has legal effect
  (Art. 18(7)). A simple one is not denied effect or admissibility for being electronic (Art. 5(1), 10,
  18(1)); its weight is for the court. Where a law requires a signature, an electronic one meets it if it
  identifies the person and shows their intent and is reliable for the purpose or proven by other evidence
  (Art. 8(1)), "unless the legislation in force provides otherwise" (Art. 8(2), 28(2)).
- The 2021 law has no list of excluded transactions; the Cabinet may add exclusions (Art. 2(2)). The repealed
  2006 law excluded personal status matters (marriage, divorce, wills), title deeds of real property,
  negotiable instruments, sale, lease over 10 years and other dispositions of real property and the
  registration of rights in it, and documents that must be notarised (Art. 2(2)). Those matters are now
  governed by their own laws (notaries, land registries, personal status, commercial transactions), which can
  still require a particular form.
- Under the Evidence Law, an electronic signature made by a means the parties agreed to binds them, and the
  party disputing it carries the burden (Art. 57, 58 as published by secondary sources; the official text was
  not reachable to verify). Agreeing in the document itself that the parties accept this way of signing makes
  the record stronger.
- The law keeps electronic records valid as originals when their integrity since the final version can be
  shown (Art. 6, 7, 9): the SHA-256 in the audit trail serves that.

**Fits**: quotes and order confirmations, NDAs, engagement letters, delivery and work acceptances,
acknowledgements of policies, commercial contracts between companies, confirmations of balances or invoices.
**Does not fit**: anything about real estate (sale, lease registration, title), personal status matters,
cheques and other negotiable instruments, documents that need a notary or a registration with a government
authority, filings where an authority sets the signature level, and any document that must carry a signature
equal to a handwritten one: use a qualified signature from a TDRA-licensed provider (for example UAE PASS) or
paper. The app never calls this signature qualified or reliable, and says so on the request form, the signing
page and the audit trail.

**UAE PASS signatures.** A PDF can be signed with UAE PASS instead (`method: "uaepass"`), once the company has
stored its own UAE PASS client in **Settings → Services** (staging or production; the secret is write-only, is
not in backups, and is kept only while the environment and client id stay the same; `409 not_configured` without
it, `409 file_type` for anything but a PDF). Only UAE PASS's two hosts are accepted: a plain http address on this
machine (a test double) only with `ALLOW_INSECURE_ASP`, and one saved before that rule is never sent the secret
(`409 not_configured`). The flow is the eSign flow
of the [UAE PASS signature integration guide](https://docs.uaepass.ae/feature-guides/signature-integration-guide):

1. Asking for the signature, the server takes an access token of the company's client (`client_credentials`, scope
   `urn:safelayer:eidas:sign:process:document`) and creates a signer process with the PDF
   (`POST /trustedx-resources/esignsp/v2/signer_processes`, multipart `process` and `document`): a qualified PAdES
   signature (labels `digitalid, server, qualified`) in a field on the last page, UAE PASS's timestamp, and the
   link's page as `finish_callback_url`. UAE PASS's signing address goes on the link's page (encrypted with the
   link key); the process (its id and the document's address) is sealed in the link with the company key, and only
   SHA-256 of its id is kept in plain (`file_links.uaepass_process`). Every address UAE PASS returns must be on its
   own host.
2. The signer opens the link and presses **Sign with UAE PASS**; the page keeps the link key in the tab's session
   storage (UAE PASS sends them back without the fragment) and sends them to UAE PASS, where they sign with the
   UAE PASS app (SOP1 accounts cannot sign).
3. UAE PASS sends them back to the link with `status` and `signer_process_id`; the page passes both on
   (`POST /api/file-links/:id/uaepass` with the link's proof). Only this link's process counts (`404` otherwise);
   `finished` marks the link signed once (audited `file.signature_accepted` with the address and browser), any
   other status (`failed`, `failed_documents`, `canceled`) changes nothing and the page offers to try again.
4. A member's next visit (the server holds no company key between visits) fetches the signed PDF
   (`GET {document}/content` with a new token) and keeps it among the file's versions, *(signed by … with UAE PASS)*,
   only when it is the document sent with a signature added after it. A PAdES signature is an incremental update:
   the signed file starts with every byte of the original, and a signature added after it (`ETSI.CAdES.detached`;
   UAE PASS's document timestamp and validation data (`/DSS`) may follow in later revisions) must cover the file
   from its first byte through the original, with its CMS `messageDigest` (SHA-256/384/512) equal to the digest of
   exactly the bytes its `/ByteRange` names. The signature value and the certificate chain are not verified here
   (the file comes from UAE PASS over TLS with the company's client; any PDF reader verifies them). The version's
   sealed evidence records the level (qualified: Decree-Law 46/2021 Art. 18(3), equal to a handwritten signature),
   the environment, the process, the SHA-256 of the document sent and of the signed file, the common name on the
   signing certificate (`certificate_name`; no other certificate attribute, such as an ID number, is kept) and the
   time of UAE PASS's signature timestamp (`timestamp`, UTC); the file's history shows that name and time. Neither
   is in the audit log. The process is deleted at UAE PASS only once that version is
   stored: a visit that cannot store it (the company key rotated meanwhile) leaves it for the next visit. A
   document UAE PASS no longer has, or one that is not the document sent (an early `finished`), is not kept: the
   link opens for signing again with the same process (audited `file.signature_invalid`).

Not done, and why: UAE PASS asks integrators to add long-term validation (LTV) after signing through a SOAP call
(`/trustedx-gw/SoapGateway`, client id and secret as a WS-Security user name and password), but its published
examples contradict each other (the operation, the header values, unbalanced elements, namespace addresses with
spaces), so it needs UAE PASS's staging to be built against; the signed PDF carries UAE PASS's timestamp meanwhile.
Advanced (SOP2) signing is requested only if UAE PASS allows it for the integration: the app asks for qualified
signatures. The SDK-based hash signing (the PDF never leaves the server) needs UAE PASS's utility and is not used.
Offering UAE PASS needs onboarding with UAE PASS (a Service Provider Agreement and production credentials); its
public staging credentials are for trying it out only. Not tried against UAE PASS's staging from this repository:
a staging signature needs a UAE PASS staging account on the UAE PASS app.

**Open point for the operator**: Art. 17(1)(a) lists "creating an electronic signature" among trust services,
which need a TDRA licence (Art. 15(1); penalties in Art. 45). Here the signer makes their own simple signature
and no certificate is issued; whether a software service that records it falls under that article is not
settled in the sources read. Take legal advice, or ask TDRA, before offering it commercially.

### Request a document

Ask a member, a contact (customer or supplier) or anyone with a name and an email address to upload a
document by a deadline. The upload link takes up to 10 files (the same types and size as uploads); each file
is encrypted in the uploader's browser and becomes a file in the chosen folder at the next member visit,
linked to the contact asked and to any records named on the request, *uploaded by "name (upload link)"*. A
file the app does not accept is dropped then (audited as `file.request_upload_refused`). Only the
first retained file marks the request received. If the entire submission is refused, the request
stays open for reminders and the recipient can try again with a fresh upload allowance. On upgrade, an
active request marked received reopens only if no uploads are pending and the audit log confirms that
every upload was refused. Requests with incomplete histories keep their existing status. Trashing the folder
revokes the request. What already arrived lands at the top level unless the folder or an ancestor
restricts access or has a retention period. In those cases the upload waits for the folder to be
restored. An accepted signature also waits if the file is in the trash. The 30-day purge skips
files and folders while they hold pending signatures or uploads.

- **Email**: optional when creating; the link is always shown to copy.
- **Reminders**: when the link was emailed, a reminder goes out when the deadline is two days away or past and
  no file has been accepted, at most every three days (to a member asked for it only while they are one), during the company's automation (a member opening the app, or
  `POST /automation/run`): the server holds no company key otherwise, and the address is sealed.
- **The bell**: a member asked for a document sees it with its upload link; the member who asked sees their
  overdue requests and the requests and signatures answered in the last 7 days
  ([CRM.md](CRM.md#notification-bell)).

Revoking a request closes it.

## Retention

Uploads, document requests, moves, new versions and trash changes recheck the folder tree in the
same transaction as the change. A concurrent upload either keeps the folder from being trashed or
finds that it is gone. Restore a trashed parent before copying a template that adds subfolders to it.
Purging an old folder skips it if any file, live subfolder or subfolder still within its own 30 days remains.

A folder can keep its files for **N years** (1 to 50; the folder settings offer 5, 7, 10 and 15). A file in it,
or in a folder below it, is protected through **31 December of its latest version’s UAE year plus N years**
(`409 retention`), and cannot move to a folder that keeps it for less time; the longest retention up the tree
applies. Only an owner can shorten a retention or move a folder out from under a longer one (`403 owner_only`);
both are audited (`folder.updated` with the old and new years).

The periods come from UAE law, listed with their sources in the [manual](manual/en.md#12-data-retention-in-the-uae)
and in [API.md](API.md#trash-mandatory-recycle-bin): **5 years** for accounting records and VAT records after
the tax period they relate to (Federal Decree-Law No. 28 of 2022, Art. 4; Cabinet Decision No. 74 of 2023,
Art. 3(1)(a)), **7** for Corporate Tax (Federal Decree-Law No. 47 of 2022, Art. 56(1)), **10** for capital
assets (Federal Decree-Law No. 8 of 2017, Art. 60(2)) and **15** for VAT records of real estate (Cabinet
Decision No. 52 of 2017, Art. 71(2)), longer during an audit or a dispute.

Judgement calls, documented here and in the folder form:

- The law counts from the end of the relevant tax period. Files uses the end of the calendar year in
  the UAE (UTC+4) of the most recent upload or signature (`files.signed_at`, which a full backup keeps although the
  signature links are not in it), wherever the signed copy stands. This protects the entire version
  history, even on a file created years earlier. Editing the document date has no effect.
  If the relevant tax period ends later, select a longer retention to cover it. The tax archive does this by itself.
- Retention blocks deletion; it does not delete anything when it ends. Files stay until a person deletes them.
- An audit or a dispute extends the periods; raise the folder's years for as long as it lasts.

## Tax archive

Filing a VAT or Excise return and closing the books keep the period's evidence in **Tax archive** at the top level of
Files (FTA Requirements Document 3.1.3): one folder per period (`VAT 2026-01-01 – 2026-03-31`, `Books closed 2026-01-01 –
2026-05-31`) with the FTA Audit File and its `.seal` (closing the books: the company's own, a VAT group member's too; the group's
is kept with its return), the return's sealed files, the filled EmaraTax offline template
(each time one is made: [TAX-FILING.md](TAX-FILING.md#emaratax-offline-template)) and the audit trail export. The folder
is for current owners and admins with Tax access. It keeps records through at least seven years after the end
of the UAE calendar year of the newest version, or seven years after the end of the Corporate Tax period that version
falls in when that is later (`409 retention` on deletion): the same books, bank and salary files support the Corporate
Tax return (Federal Decree-Law No. 47 of 2022, Art. 56(1)). A file of 10 October 2026 is kept until 31 December 2033,
or until 30 June 2034 when the financial year ends in June. Extend it for real estate.
A period whose files were not written is archived at the next visit of an owner or admin, and the notices say so until
then. Archiving a period again adds versions and keeps the earlier copies. The folder of a return whose filed mark was
taken back stays, renamed *… (taken back <date>)*. The archive is in the full backup
like every file ([TAX-FILING.md](TAX-FILING.md#tax-archive)).

Look for **Managed**. Only the archive writer can designate these folders. Names, parents and access
are fixed. Files in these folders stay in place while retained. A folder with the same name,
even one copied from a template, never receives automatic copies.
Older versions did not mark their archive folders. Existing files stay in place with their existing rules.
Check those folders’ access and retention in Files and use **Archive again** on old filed returns to
create protected copies. The new archive honours a longer retention on an older Tax-area archive root.

**Bank files** (Tax archive → Bank files): each file the app makes for a bank, exactly as it leaves, linked to its
record: a supplier payment batch's pain.001 or CSV at each download (`<batch number>.xml|csv`, a new version each time:
[SUPPLIERS.md](SUPPLIERS.md#paying-suppliers)), and a payroll run's WPS salary file when it is downloaded or sent through
the bank connection ([PAYROLL.md](PAYROLL.md#wps-salary-information-file-sif)), in its own **Payroll** folder (Payroll
area). Like the rest of the archive they are for owners and admins only, and the salary files only for those of them
who reach Payroll.

## Backup

Folders, files and every version, with their bytes, are in the [full backup](BACKUP.md) (`file_folders`,
`files`, `file_versions`; module `files`), and a restore brings them back with new ids, links pointing to the
restored records. Public links are left out like invoice share links and portals (`file_links`; their files
`file_link_items`): create them again. Signed copies and received files are files, so they are in it;
uploads and acceptances still waiting for a member's visit are not.

## Security notes

- Sealed with the company key and re-encrypted on key rotation: `file_folders.data` (name, area, members,
  retention), `files.data` (name, tags, description, date, links, archived), `file_versions.data` (file name,
  uploader, signature evidence) and `file_versions.file_enc`, `file_links.data` (recipient, title, message,
  record links, evidence) and `file_links.key_enc`.
- Plaintext: ids, the folder tree, types, sizes, timestamps, link status, deadlines and download counts; for
  an accepted signature not yet stored, the IP address and browser (as in the audit log) until the next
  member visit.
- The audit log has identifiers only: `file.uploaded`, `file.updated`, `file.version_added`, `file.trashed`,
  `folder.created`, `folder.updated`, `folder.trashed`, `file_link.created`, `file_link.revoked`,
  `file_link.reminded`, `file.signature_accepted` (with the signer's IP), `file.signed`,
  `file.request_uploaded`, `file.received`, `file.request_upload_refused`, `file.signature_invalid`.
- API tokens: creating a share, signature or document request and changing a folder need the `full` scope
  ([INTEGRATIONS.md](INTEGRATIONS.md)); uploads and edits need `write`.

## Assistant and MCP tools

| Tool | Access | What it does |
| ---- | ------ | ------------ |
| `find_documents` | read, viewer | Search by words, tag, linked record (`linked_kind`, `linked_id`) and dates; up to 50 files with their folder, tags, date, links and an app link |
| `link_document` | write, accountant | Link a file to a record (`file_id`, `kind`, `record_id`); refused at 20 links, or when the file left the member's reach meanwhile |
| `request_document` | critical, accountant | Ask a member (`member_email`), a contact (`customer_id`) or anyone (`name`, `email`) for a document by `due_date`, into `folder_id`; emails the link when an address is known |

## API

All under `/api/companies/:cid/files`; the `files` area (reads need view, the rest full), then each folder's
rules. Uploads, edits, versions, folders and links need an accountant or above.

```ts
type RecordLink = { kind: "customer" | "invoice" | "sales_order" | "delivery_note" | "expense" | "supplier" | "employee"
  | "applicant" | "project" | "deal" | "contract"; id: string; label: string };
type FileItem = {
  id: string; folder_id: string | null; folder: string; name: string; tags: string[]; description: string | null;
  date: string | null; links: RecordLink[] /* those the member sees */; archived: boolean; uploaded_by: string;
  mime: string; size: number; expires_on: string | null; custom_fields?: Record<string, unknown>;
  versions: number; version_id: string; keep_until: string | null; can_write: boolean; created_at: string; updated_at: string;
};
type Folder = { id: string; parent_id: string | null; name: string; path: string; area: Area | null; members: string[];
  retention_years: number | null; keep_years: number | null; can_write: boolean; managed_archive: boolean };
type PublicLink = { id: string; kind: "share" | "signature" | "request"; status: "open" | "received" | "accepted" | "signed";
  url: string | null /* the key: see Links */; can_write: boolean; file_id: string | null; folder_id: string | null; file_name: string | null; recipient: string | null;
  email: string | null; title: string | null; due_date: string | null; expires_at: string | null; revoked: boolean;
  expired: boolean; uses: number; last_used_at: string | null; done_at: string | null; created_at: string;
  has_password: boolean; evidence: object | null; requested_by: string; for_me: boolean };
```

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/files?folder=&q=&tag=&link=kind[:id]&from=&to=&archived=true&all=true` | – | `FileItem[]`: one folder's files (none: the top level), or a search across folders when `q`, `tag`, `link`, `from`, `to` or `all` is given |
| POST | `/files` | `{folder_id?, filename, file: dataUrl, name?, tags?, date?, description?, expires_on?, links?: [{kind, id}], custom_fields?}` | `201 FileItem` (`422 file: file_type \| file_too_large`, `links.N: not_found`, `custom_fields.<key>: …`; `403 area_restricted` for a record area not seen). `expires_on` is a plaintext date. Reminders at 60, 30 and 7 days go to the owners and to admins with the Files area, as a count only; the bell counts only files in folders the member sees. |
| GET | `/files/:id` | – | `FileItem & {history: Version[], public_links: PublicLink[]}` |
| PUT | `/files/:id` | `{name, folder_id, tags, date, description, archived, links, custom_fields, expires_on?}` | `FileItem` (`409 retention` for a move to a shorter retention). `expires_on` absent keeps the expiry, `""` clears it; a new date or taking the file out of the archive starts the reminders again. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| DELETE | `/files/:id` | – | `204` to the trash (`409 retention`) |
| GET | `/files/:id/content?version=` | – | the bytes (current version by default) |
| POST | `/files/:id/versions` | `{filename, file: dataUrl, end_signatures?}` | `FileItem & {history, public_links}`; `end_signatures: true` closes the file's open signature requests |
| POST | `/files/:id/expense` | – | the inbox `DocumentItem`, the same one each time for one version of the file (`409 file_type` unless a PDF or photo; needs full purchases) |
| GET | `/files/attachments` | – | `[{source: "expense" \| "inbox" \| "contract" \| "employee_document", id, name, mime, date, content, record}]` |
| GET | `/files/folders` | – | `Folder[]` the member sees, by path |
| POST | `/files/folders` | `{name, parent_id?, area?, members?, retention_years?}` | `201 Folder` (`403` for access or retention from a non-admin) |
| PUT | `/files/folders/:id` | same | `Folder` (`422 parent_id: invalid` for a cycle or past the depth limit, `403 owner_only` to shorten retention). A managed folder can only change retention (`409 managed_archive`). Its effective minimum is seven years (`422 retention_years: out_of_range`). Folders are made and moved one at a time per company, each checked against the tree as it is then, so two moves at once cannot make a loop. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| DELETE | `/files/folders/:id` | – | `204` to the trash (`409 folder_not_empty` or `managed_archive`) |
| GET | `/files/links` | – | `PublicLink[]` (shares, signatures and requests the member sees) |
| DELETE | `/files/links/:id` | – | `204` (revoked; `403 area_restricted` unless `can_write`) |
| POST | `/files/:id/share` | `{days?: 1..365, password?}` | `PublicLink` |
| POST | `/files/folders/:id/share` | same | `PublicLink` (`409 folder_empty \| too_many_files \| too_large`) |
| POST | `/files/:id/signature` | `{version_id, name, email?, message?, days?, send, method?: "simple" \| "uaepass"}` | `PublicLink & {emailed?, method?}` (`409 version_changed` on replacement, `409 file_type` unless a PDF or image (`uaepass`: a PDF), or for a PDF that cannot be read; `409 busy` while two other PDFs are being checked for 30 s; `uaepass`: `409 not_configured`, `409 uaepass_refused`, `424 uaepass_unavailable`) |
| GET | `/files/expiring` | – | `FileItem[]` expiring within 60 days that this member can see |
| PUT | `/uaepass/settings` | `{base_url: "https://id.uaepass.ae" \| "https://stg-id.uaepass.ae", client_id, client_secret?}` | `{secret: true}` (the secret is omitted to keep the saved one, for the same `base_url` and `client_id` only: `422 client_secret: required` otherwise; `409 key_rotated` when the company key rotated meanwhile) |
| GET | `/uaepass/settings` | – | `{base_url, client_id, secret}` (never the secret) |
| POST | `/api/file-links/:id/uaepass` (public, `X-Link-Proof`) | `{status, signer_process_id}` as UAE PASS sent them back | `{status: "accepted", done_at}` for `finished`, else `{status}` (`404` for another process, `409 already_signed`) |
| POST | `/files/requests` | `{title, message?, due_date?, folder_id?, member_id? \| customer_id? \| name, email?, links?, days?, send}` | `PublicLink & {emailed?}` (`422 recipient: required`, `due_date: in_past`) |

Public, without a session (header `X-Link-Proof`, and `X-Link-Password` for a protected share):

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET | `/api/file-links/:id` | – | `{kind, status, nonce, data, expires_at, done_at, uploads}` (`401 password_required \| wrong_password`, `404`, `410`) |
| GET | `/api/file-links/:id/items/:item` | – | `{nonce, data}`: a file sent with the link (counted as a download) |
| POST | `/api/file-links/:id/accept` | `{nonce, data}` (the browser-encrypted `{typed_name, accepted, sha256}`) | `{status: "accepted", done_at}` (`409 already_signed`) |
| POST | `/api/file-links/:id/upload` | `{nonce, data}` (the browser-encrypted `{"name": …}\n` + bytes) | `{uploads}` (`409 too_many_uploads`) |

## Limits

- One file is at most 5 MB (one request body, like receipts and contracts).
- Search and listing decrypt the company's file metadata per request: fine for thousands of files, not for
  millions.
- Signed copies, received uploads and reminders wait for a member's visit (or `POST /automation/run` from a
  scheduler with a full-scope token).
- A folder link is a copy made when it was created.
