# Compliance with UAE e-invoicing accreditation requirements

This document maps each security requirement of the accreditation checklist to how Fiscenvo meets it,
what the organization operating it must do, and where an auditor finds the evidence.

> [!IMPORTANT]
> Software alone cannot be certified. ISO/IEC 27001 and ISO 22301 certify the **organization** that
> operates the service, with a scope covering this product. Fiscenvo provides the technical controls
> and the evidence those certifications rely on. Read the [disclaimer](DISCLAIMER.md).

## Summary

| Requirement | Mandatory | Product controls | Operator |
| --- | :---: | --- | --- |
| Multi-Factor Authentication (MFA) | Yes | MFA is mandatory for every user and cannot be switched off: passkey (with user verification) or password + TOTP. No single-factor path to company data or keys. | Nothing to enable; keep SMTP configured for email codes. |
| Encryption at rest | Yes | All business data and every credential (ASP, payment, AI, SMTP, filing) is sealed with per-company keys held by members (XChaCha20-Poly1305); no server master key; database backups hold only ciphertext. | Encrypt the database volume and backups (LUKS or cloud KMS) to cover plaintext metadata. |
| Encryption in transit | Yes | In production the server refuses to start with plaintext links: `PUBLIC_URL` https, PostgreSQL TLS, SMTP TLS, https for every API; HSTS; TLS 1.2+ outbound; company SMTP TLS-only with certificate checks. | TLS certificates on the reverse proxy; TLS on PostgreSQL (Compose does it). |
| Regular security monitoring | Yes | Every security event is audited and logged on target `security` (JSON for a SIEM); email alerts to users and admins; per-user security activity; weekly `cargo audit`, `npm audit`, CodeQL; Dependabot. | Ship logs to a SIEM, review alerts, act on scan results. |
| ISO/IEC 27001 (scope covers the product) | Yes | Technical controls mapped to Annex A [below](#5-isoiec-27001). | Certify the ISMS with this product in scope. |
| Data residency and storage | Yes | `DATA_RESIDENCY=ae` blocks every outbound connection to a host not declared in-country; AI is off by default and switched on per company; AI tokens hold keys only for granted companies. | Host servers, database and backups in the UAE; declare allowed hosts. |
| ISO 22301 business continuity | Yes | Several instances share state through PostgreSQL; background jobs run once across instances; backup, point-in-time recovery, RTO/RPO and restore drills in [OPERATIONS.md](OPERATIONS.md). | Certify the BCMS; run and record restore drills. |

## 1. Multi-Factor Authentication

Design: [SECURITY-MODEL.md → Multi-factor authentication](SECURITY-MODEL.md#multi-factor-authentication).

- **Factors.** A passkey with user verification counts as two factors on its own. Otherwise password +
  TOTP. A password alone never opens a full session (`passkey_required`, `totp_required`).
- **Restricted sessions.** A session without a proven second factor reaches only the enrolment
  endpoints; everything else answers `403 mfa_setup_required`. New accounts, invitations, password
  resets and recoveries start restricted. Sessions created before the upgrade start restricted too.
- **No bypass through recovery.** Account recovery needs the recovery key **and** a code sent to the
  account's email. Accounts created before MFA was mandatory prove their email before enrolling.
- **The last factor cannot be removed** (`422 last_factor`, checked under a row lock).
- **Tokens.** API tokens and OAuth grants can be created only from a full multi-factor session.
- **Evidence:** `backend/tests/mfa.rs` (every path and bypass attempt), `backend/tests/passkeys.rs`.

## 2. Encryption at rest

Design: [SECURITY-MODEL.md → Key hierarchy](SECURITY-MODEL.md#key-hierarchy).

- **Encrypted with the company key:** customers, invoices, expenses, documents and attachments, ledger,
  bank, payroll, items, projects, budgets, chats, filings, the company profile and logo, and every
  credential: ASP, payment provider, AI provider, filing bridge and the **company SMTP password**
  (`companies.smtp_enc`, write-only through the API, never logged).
- **Key custody:** the company key is sealed to each member's X25519 key, which only the member's
  password, passkey or recovery key unlocks. There is no server master key: a stolen database plus the
  server configuration reveals no business data.
- **AI tokens** hold their own key pair; the company key is sealed to them only for granted companies.
- **Rotation:** revoking a member or switching AI off rotates the company key and re-encrypts all data
  in one transaction (covered columns are checked against the schema by a test).
- **Backups:** database backups contain only ciphertext for business data. The JSON export is a
  decrypted copy for portability: only an admin can make it, after re-entering the password.
- **Plaintext metadata** (needed to run the service): user emails and names, document numbers,
  statuses and dates, the tax calendar and the dates (not the amounts) of the FTA account, and IP addresses (kept for
  security logs). The operator
  encrypts the database volume and backups to cover it.
- **Evidence:** `backend/tests/smtp.rs` (no plaintext in the raw column, readable after rotation),
  `backend/tests/ai_scope.rs`, `registry::rotated_columns` schema guard test.

## 3. Encryption in transit

Design: [SECURITY-MODEL.md → Encryption in transit](SECURITY-MODEL.md#encryption-in-transit).

- **Browser ↔ server:** HTTPS through the reverse proxy, HSTS (2 years), `Secure` + `__Host-` session
  cookie, strict CSP. Every request is also signed by a non-extractable device key.
- **Enforced at start-up in production** (`COOKIE_SECURE=true`): the server refuses to start if
  `PUBLIC_URL` is not https, if PostgreSQL is reached without TLS (unless on the same machine), if an
  API override (AI, Stripe) is not https, or if `SMTP_URL` would send mail without TLS.
- **Outbound:** HTTP clients use TLS 1.2 or later; the ASP client is https-only and SSRF-safe.
- **Company SMTP:** STARTTLS required or implicit TLS, certificate verified against the host name,
  connection to the checked IP (no DNS rebinding), private addresses refused unless the operator allows
  them.
- **Docker Compose** runs PostgreSQL with TLS and the app with `sslmode=require`.
- **Evidence:** unit tests in `backend/src/config.rs` and `backend/src/mail.rs`; `backend/tests/smtp.rs`.

## 4. Regular security monitoring

Design: [OPERATIONS.md → Monitoring and alerting](OPERATIONS.md#monitoring-and-alerting).

- **Audit trail:** sign-ins, failures, MFA and passkey changes, recoveries, suspicious sessions, token
  and OAuth events, member and key changes, SMTP and AI switches, settings changes, filings. Each entry
  has the actor, company, IP and time.
- **SIEM feed:** every audit event is also written to the log on target `security`;
  `LOG_FORMAT=json` gives one JSON object per line. No secrets or business data in log lines.
- **Alerts by email** (English and Arabic, rate-limited, sent once across instances): new device or
  network, repeated failed sign-ins, password, MFA and passkey changes, recovery, suspicious sessions,
  OAuth token reuse, new API tokens; to owners and admins: member changes, key rotation, recovery key
  replaced, SMTP changes, AI switched on or off.
- **User view:** Settings → Security lists the user's recent security activity.
- **Vulnerability management:** `.github/workflows/security.yml` runs `cargo audit`, `npm audit` and
  CodeQL on every change and weekly; `.github/dependabot.yml` proposes dependency updates.
- **Evidence:** `backend/tests/shared_state.rs` (alerts sent once, failed-login threshold), CI history.

## 5. ISO/IEC 27001

Fiscenvo supports these Annex A (2022) controls. The others (policies, people, physical security,
supplier management) are the operator's.

| Control | How the product supports it |
| --- | --- |
| 5.15 Access control, 5.18 Access rights | Roles owner, admin, accountant, viewer, cashier, employee; token scopes read, write, full; revocation is immediate and rotates the key. |
| 5.16 Identity management | Accounts with verified email; invitations; audit of membership changes. |
| 5.17 Authentication information | Argon2id; TOTP and passkeys; recovery keys shown once. |
| 5.23 Information security for cloud services | Self-hosted; data residency mode; per-company encryption. |
| 5.24–5.28 Incident management, evidence | Security alerts, audit trail with IP and time, incident procedure in OPERATIONS.md. |
| 5.30 ICT readiness for business continuity | Multi-instance, PITR backups, restore drills. |
| 5.33 Protection of records | Issued documents are immutable; what a filed VAT return reads and closed books are locked; 30-day trash. |
| 5.34 Privacy and protection of PII | Encryption of personal data in customer, employee and payroll records; data export. |
| 8.2 Privileged access rights | Admin-only settings (SMTP, AI, ASP, payments); critical actions need confirmation or full scope. |
| 8.3 Information access restriction | Company isolation by key; AI tokens limited to granted companies cryptographically. |
| 8.5 Secure authentication | Mandatory MFA; device-bound signed sessions; rate-limited, timing-safe login. |
| 8.8 Management of technical vulnerabilities | cargo audit, npm audit, CodeQL, Dependabot. |
| 8.9 Configuration management | Start-up checks refuse insecure configuration; posture line in the log. |
| 8.10 Information deletion | Trash purge after 30 days; chats after 90 days; token and session expiry. |
| 8.12 Data leakage prevention | Data residency allow-list; AI off by default; no business data in logs. |
| 8.13 Information backup | Database backups hold ciphertext; PITR guidance; admin-only JSON export. |
| 8.14 Redundancy | Several instances behind a load balancer; PostgreSQL replica. |
| 8.15 Logging, 8.16 Monitoring activities | Audit trail, `security` log target, JSON logs, alerts. |
| 8.20–8.21 Network security | TLS everywhere, HSTS, SSRF-safe outbound connections. |
| 8.24 Use of cryptography | XChaCha20-Poly1305, X25519, Argon2id, HKDF-SHA256, ECDSA P-256 signatures; key rotation. |
| 8.25–8.29 Secure development and testing | CI with tests, clippy, type checks, PINT AE conformance, security scans. |
| 8.32 Change management | Git history, pull requests, CI gates. |

## 6. Data residency and storage

Design: [SECURITY-MODEL.md → Data residency](SECURITY-MODEL.md#data-residency).

- **Storage:** the operator hosts the servers, PostgreSQL and backups in a UAE region.
- **Processing:** with `DATA_RESIDENCY=ae`, every outbound connection (AI providers, voice, Stripe,
  GLEIF, ASP, filing bridge, company and instance SMTP) must target a host listed in
  `RESIDENCY_ALLOWED_HOSTS`; anything else fails with `residency_blocked`, and Settings shows which
  features are unavailable.
- **AI is opt-in per company.** Only an owner or admin can switch it on, with recorded consent (who,
  when, consent version). In a company where AI is off, no AI feature runs and no AI token can reach its
  data: tokens hold the key only for the companies they were granted. Switching AI off revokes every
  grant and rotates the company key.
- **Inbound AI connections** (ChatGPT, Claude, Grok, Gemini through MCP) are authorized per company
  by a person and can be revoked at any time.
- **Messengers (Telegram, WhatsApp)** are off unless the operator configures a bot and an owner or admin
  switches them on per company with consent. Messages then flow through Telegram's or Meta's servers
  outside the UAE (not end-to-end encrypted for bots), and the server can open the key of a company with
  linked chats without a signed-in member ([MESSENGERS.md](MESSENGERS.md)). With `DATA_RESIDENCY=ae`
  the bots are blocked unless their hosts are allowed; an accredited deployment that must keep data in
  the UAE should leave them off.
- **Evidence:** `backend/tests/residency.rs`, `backend/tests/ai_scope.rs`, `backend/tests/messengers.rs`.

## 7. ISO 22301 business continuity

Details: [OPERATIONS.md](OPERATIONS.md).

- **No single point of failure in the application:** rate limits and replay protection live in
  PostgreSQL; background jobs take leases and row locks there, so any number of instances can run.
- **Backups and recovery:** WAL archiving with point-in-time recovery, encrypted, kept in the UAE;
  suggested RTO and RPO; a restore drill procedure.
- **Key continuity:** company recovery keys and their custody, so data stays recoverable if owners
  leave.
- **Evidence:** `backend/tests/shared_state.rs` (two instances on one database), restore drill records
  kept by the operator.

## FTA Tax Accounting Software checklist

How Fiscenvo answers the self-review checklist of the FTA's Certification Guidelines for Tax Accounting
Software Providers (Appendix 2), with the section of the Requirements Document for Tax Accounting
Software (2017) each item comes from. The complete answer pack, item by item with the evidence, the
test cases of Appendix 6 and the gaps, is in [fta/](fta/README.md).

- **Processing logic restricted to the vendor (3.2.2, "Processing Logic").** The accredited product is
  the vendor's official signed release and the vendor's hosted service; self-built or modified copies
  are community builds and say so. Every build reports its version, commit, build date and whether it is
  official (Settings → Preferences → About, `GET /api/health` → `build`, the FAF `ProductVersion`, PDF
  metadata, export `generator` fields), and the running program reports its own SHA-256. Official
  releases are built only by `.github/workflows/release.yml` and their checksums are signed keylessly
  (Sigstore, workflow identity, public transparency log), so a modified copy cannot pass as one. The
  hosted service runs only verified release images, with `PLUGINS=verified`. **Evidence:**
  [RELEASES.md](RELEASES.md), [HOSTING.md](HOSTING.md), `backend/src/version.rs` (unit test),
  `backend/tests/faf.rs` and `backend/tests/phase2.rs` (ProductVersion and `/api/health`).
- **User manual for users and auditors (3.2.1).** [manual/en.md](manual/en.md): getting started, roles,
  sales and purchases, VAT return, Corporate Tax, the FAF, audit trail, period lock, backup and restore,
  data retention with its legal sources, security, and a section for auditors. `node
  scripts/manual-pdf.mjs` renders it to PDF (right to left for the Arabic version).
- **Hosting facts the application form asks for** (location of data centres, support centres, backup).
  [HOSTING.md](HOSTING.md): UAE regions, PostgreSQL with TLS and encrypted storage, backups in a second
  UAE location, `DATA_RESIDENCY=ae`, monitoring, incidents, support, and a table of answers for the form.
- **Multiple user accounts, access per function.** Each person has their own account; roles (owner,
  admin, accountant, viewer, and the restricted cashier and employee) decide what they may do in each company, checked on every request; API
  tokens are scoped (read, write, full). An owner or admin can also lower one member's access per functional
  area (view only or no access). [API.md → Roles](API.md#roles),
  [SECURITY-MODEL.md → Access per area](SECURITY-MODEL.md#access-per-area).
- **Mandatory password, change on first logon.** Every account has a password and a second factor. No
  flow sets a password for someone else (invitees create their own account), so the first password is
  always the user's own choice. An owner or admin can also require a member to change their password at the
  next sign-in (e.g. after a suspected compromise); until then the member reaches nothing else.
  [SECURITY-MODEL.md → Passwords](SECURITY-MODEL.md#passwords).
- **Minimum length, complexity.** 12–256 characters; complexity as NIST SP 800-63B recommends it: a
  blocklist of repeated or sequential characters, common words with digits or symbols, and the email's
  name, instead of composition rules.
- **Password history.** None of the last five passwords can be reused, on change, reset and recovery;
  only Argon2id verifiers are kept.
- **Transactions protected once the period is closed.** Filing a VAT return locks what it reported: issued
  documents were already immutable; expenses, their trash and restore dated in it answer `409 period_locked`. Closing the
  books locks everything up to a day, journals, payments and bank lines included. [LEDGER.md → Amendments](LEDGER.md#amendments).
- **Amendments only through adjusting entries.** Posted records (issued invoices and credit notes,
  journals, purchases of a filed VAT period, anything in closed books) are never edited: credit notes,
  supplier credit notes and journal
  reversals dated in an open period correct them. With **corrections by adjusting entries only** switched on
  (recommended for accredited use), posted purchases and fixed assets of an unfiled period are no longer
  edited or deleted either: **reverse and re-enter** posts their reversal on their own dates and enters the
  corrected copy. With it off, they are corrected in place with the history below.
  [LEDGER.md → Corrections by adjusting entries](LEDGER.md#corrections-by-adjusting-entries).
- **Person, date, previous and current entry.** Every amendment of expenses, invoices (drafts, payments,
  applied credit, e-invoice status), customers, items, bank categorisation and matching, fixed assets,
  the company profile, tax settings, the Corporate Tax profile and the ledger settings keeps the user,
  the time, the API token or connector used, and the previous and new version, sealed with the company
  key and shown as **History** on the record (`GET /api/companies/:cid/history/:kind/:id`).
- **Record retention.** Nothing that reached the books disappears: issued documents, journals,
  reconciled bank lines and approved payroll runs cannot be deleted, and deleting a booked expense voids
  it (out of the books and returns, kept with its history, never purged). Only drafts and never-booked
  items are purged from the trash after 30 days. Legal periods and sources:
  [API.md → Trash](API.md#trash-mandatory-recycle-bin).
- **Evidence for the access, password, amendment and retention items:** `backend/tests/amendments.rs`
  (password rules and history, every record kind, period lock, key rotation, trash purge, voided records
  kept), `backend/src/auth.rs` and `backend/src/revisions.rs` (unit tests).
- **FAF identical to the FTA's desired output (Appendix 2 "Test Data", Appendix 6 cases 6, 8, 9).** The
  FTA's test data and sample FAF are not public; `backend/tests/fta_faf.rs` books the closest
  equivalent (every UAE data element of test case 1) through the API and compares the generated file
  with `backend/tests/fixtures/fta/faf-expected.csv` field by field. **Evidence:** [FAF.md](FAF.md)
  "FTA test data".
- **Notify users when the FAF is not generated correctly (3.2.2, "Output Controls").** Every FAF is read
  back against Appendix 5 (markers, field counts, data types, footer totals) and reconciled with the
  VAT return and the trial balance; problems are listed by line and field in red, and the export's
  audit entry records `ok: false`. **Evidence:** `backend/src/faf.rs` (`verify`, unit test),
  `backend/tests/fta_faf.rs`.
- **Tax invoices and credit/debit notes (3.1, Appendix 6 cases 12, 13).** Tax credit notes, and debit
  notes as the additional tax invoice of VAT Decree-Law Art. 62(1) (PINT AE has no debit-note type),
  on sales and purchases; reverse-charge documents state that the recipient accounts for the VAT
  (Executive Regulation Art. 59(1)(l)). **Evidence:** [E-INVOICING.md](E-INVOICING.md#debit-notes),
  `backend/tests/fta_faf.rs`, `scripts/validate-pint-ae.sh` (`debit-note.xml`,
  `reverse-charge-invoice.xml`).
- **FAF key data elements (Appendix 1; Appendix 6 case 6).** Tax agency and agent (TAN, TAAN) in the
  company profile and the customs permit number on imported goods are recorded and printed in the
  FAF. **Evidence:** [FAF.md](FAF.md), `backend/tests/fta_faf.rs`.
- **Excise Tax FAF (Appendix 6 test cases 7, 10, 11).** The 32 key data elements, produced by a user
  automatically, in the FTA data types: Tax → FTA Audit File → Excise Tax builds the Appendix 6 file
  (company, purchases, supplies, general ledger, stock file per designated zone) with a validation
  summary; excise returns (EX200) with designated-zone and producer declarations, period lock after
  filing. **Evidence:** [FAF.md](FAF.md#excise-tax-faf), [EXCISE.md](EXCISE.md), `backend/tests/excise.rs`.

## Production configuration checklist

| Setting | Value |
| --- | --- |
| `COOKIE_SECURE` | `true` (turns on the transport checks) |
| `TRUST_PROXY` | `true` behind the reverse proxy |
| `PUBLIC_URL` | `https://…` |
| `DATABASE_URL` | `…?sslmode=verify-full` (or `require`) |
| `SMTP_URL` | `smtps://…:465` or `smtp://…:587?tls=required` |
| `DATA_RESIDENCY` / `RESIDENCY_ALLOWED_HOSTS` | `ae` / the in-country hosts you use (ASP, SMTP, AI gateway) |
| `LOG_FORMAT` | `json`, shipped to the SIEM |
| Instances | 2 or more behind the load balancer |
| Storage | Encrypted database volume and backups in a UAE region |

## Evidence for auditors

- Tests: `backend/tests/mfa.rs`, `smtp.rs`, `ai_scope.rs`, `residency.rs`, `shared_state.rs`,
  `integrations.rs`, `passkeys.rs`, `api_flow.rs` (stolen cookies, replay, brute force, recovery).
- CI: `.github/workflows/ci.yml` (tests, clippy, PINT AE conformance, container build) and
  `.github/workflows/security.yml` (cargo audit, npm audit, CodeQL); run history on GitHub.
- Design documents: [SECURITY-MODEL.md](SECURITY-MODEL.md), [OPERATIONS.md](OPERATIONS.md),
  [INTEGRATIONS.md](INTEGRATIONS.md).
- Runtime: the audit log, the `security` log stream and the start-up posture line.

## Registers, review, AML, sanctions and UAE PASS

### Registers of shareholders and beneficial owners

Cabinet Decision No. 109 of 2023, Articles 3, 5, 8, 10, 11 and 15 (`backend/src/registers.rs`). Owners and admins
keep the register. Each save is the register from a date: the rows in force on that day end there, and a change dated
before a later one becomes history that ends where the later change starts (the company row is held while saving, so a
double submit cannot add the register twice). Rows are sealed with the company key; the dates are plaintext.

Use the same ID or registration number (`person.id_number`) in every entry for a person, including indirect
holdings and nominees' principals. The register uses this number and the type of person to add holdings and
check continuity, including after a name change. The number identifies a person only together with the **country that
issued it** (`person.id_country`, a code or an English name): the same number from two countries is two people. Two names
under one number need it (`422 people.N.id_country: required`); a number saved without it matches the same name only.
Entries without an ID match by type and name; when one ID is given for that name, they are the person with that ID, directly
and through companies. When two IDs stand under the name, the register asks which one an entry without an ID is
(`422 …id_number: required`). What one entry says of the document and the other leaves out is joined: the number here, its
country of issue there. Two countries for one document are a conflict to correct.
Supply IDs for namesakes and check earlier entries when adding or renewing a document. The number remains in
the sealed register and is omitted from related-party suggestions.

A beneficial owner is a natural person who owns 25% or more through any chain of legal persons, or who controls the
company by other means, or, when nobody is identified, the senior manager (Article 5(1), (5), (6)). Exactly 25% counts;
24.99% does not. A legal person is not listed: its stake is walked through the people who own it; a nominee's stake
goes to the person represented (Article 10(2)-(3)). The company's own shareholders add up to 100%; the owners of a
legal person add up to at most 100% (the rest identifies nobody). The register warns when there is nobody to list. A share
of 25% or more that ends in a legal person without owners entered is named as not explained, on the page
(`unexplained: [{name, percent}]`), in the spreadsheet and in the PDF: a natural person may own it through that company.

A change creates a task due 15 days later (Articles 8(1), 10(1) and 15(2)), except for DIFC, ADGM and other financial
free zones and companies wholly owned by government (Article 3(2)). Correct mistakes by saving
the register again on the same date. The new version supersedes the earlier one and keeps the history.

The current register stays. Even a superseded row cannot be deleted until an admin records
the date of dissolution or liquidation. Keep it through the fifth calendar anniversary of that
date, or through the company's longer retention period (Articles 11(8) and 15(1)). The date
cannot be in the future or precede a register change. Clear a mistaken date before recording
a later change. No existing company is assumed to have dissolved.

Export: the current register, or the register as of a date (the rows that had started on that day and had not yet
ended), as a spreadsheet or a PDF, in English or Arabic (`lang=ar`; the PDF uses the report font, which draws Arabic
names). Cabinet Decision 109/2023, Article 8(2) requires the full name, nationality, birth date and place,
residence or address for notices, travel document or identity card number, country of issue, issue and expiry dates,
basis of ownership and dates acquired and ceased. **Owner details** collects the personal fields. Each new
beneficial-owner snapshot retains the details from direct holdings, legal-person chains or represented owners.
Consecutive periods with the same beneficial owner count as continuous, including when a direct owner becomes an
indirect one; the owners of each period are worked out from its shareholders. Enter the actual start of ownership when recording history.

Older records can be incomplete. A missing field or conflicting particulars for the same person must be resolved
before filing. The register combines holdings by ID number and country of issue, and by name only for entries without one (above), so give
namesakes their IDs and check the original records if two people share a name. The owner details sheet flags incomplete data. Use XLSX for the full text because the
PDF is a summary. Keep the underlying share classes, voting rights, employer details and identity copies required
for the separate partners or shareholders register (Article 10) with your company records.

**Corporate Tax loss continuity** (Federal Decree-Law No. 47 of 2022, Article 39(1)(a)). Losses carried forward stay
when the same person or persons continuously owned at least 50% from the start of the Tax Period in which the loss was
incurred to the end of the period that uses it. The return takes the start of the period of the oldest loss still
carried, and the register on that day and after every change up to the period's end; for each person the smallest
share they held counts. Every holder counts at any size, looked through companies that hold shares (Article 39(2)
counts a change in the direct or the indirect ownership); the part of a company's stake whose owners are not entered
stays with that company. Exactly 50% keeps the losses; 49.99% forfeits them (warning `losses_forfeited_continuity`).
Holders are followed by ID number; an entry saved without one is the holder of the same type and name with a number
(adding a passport number later is no change of persons), unless two numbered holders share that name. An entry corrected
on the day it started never counted, nor does one that starts after the period: a later holder of the same name changes no
earlier year. When the answer depends on whether two names under one number, without its country of
issue, are one person, the register does not decide: the return's own answer does.
The register decides only when it covers that first day and the return has no answer of its own: the box "the same
business continues" (Article 39(1)(b), a judgement only the user can make) wins when ticked or unticked (when it says
the losses continue against a register that shows a change of more than 50%, the data check
`ct_register_ownership_changed` points at it), and a filed or approved return keeps its snapshot. Earlier periods that are not approved are worked out the same way, so a loss
forfeited in one year is not carried into the next. A listed company (Article 39(3)) should not keep the register here
for this purpose. A Tax Group member with no ownership figure is prefilled from the register (the direct holding under
the parent's legal ID, or its legal name for unnumbered entries without a conflicting ID, at `effective_from`, Corporate
Tax Articles 40 and 41); it is not forced to 95%. A later transfer cannot qualify an earlier formation. Check the other
conditions, including voting rights and entitlement to profits and net assets. `GET /registers/related-parties` suggests holders of 50% or more as
related parties and connected persons; nothing is saved onto the transfer pricing profile.

### Review

A record enters review when it is created with an API token or by a member below accountant (purchases, invoices and
credit notes, journals, bank lines entered by hand; a purchase also when such a member or token changes it or confirms
an expected bill), by the assistant (invoices, journals, purchases made or changed), by an import (invoices of a
migration, a backup, opening items, a marketplace settlement or a buyer's self-billed e-invoice; purchases of a CSV
import, a backup, a migration, opening items or a marketplace settlement's fees; journals of a migration) or by a rule
(recurring invoices, bills and journals, automatic reversals, purchases a bank rule makes from a line)
(`backend/src/review.rs`). Statement
lines are not flagged on import (they post nothing until reconciled, and a provider's feed brings one per
transaction), nor are sales at the till (the register session is counted and closed). The queue shows only the record
kinds whose area the member's role and restrictions reach (payroll runs: owners and admins). A note is sealed; a
mention gives that member a task. Marking an item reviewed records who and when. When the amounts, tax, party, dates,
category, account, asset class, lease, capitalisation, way of payment (whether a bill is to be paid in cash too) or connected-person mark of a reviewed document, or the
split of a bank line, its VAT treatment or a match's written-off difference, change afterwards, whoever or whatever changes them, it needs review again and keeps its notes; a
payment, a bank match, a file, a tag or a note does not reopen it. Each such change is another `revision` of the item, also while it is
open: an item is marked reviewed only as the revision looked at. A record in the trash is not in the queue or its count
and is back when it is restored; purging it removes the flag.
Concurrent notes are appended in turn. Adding a note preserves a completed review.
The audit stores the kind and the record id, never the note.

### Practice work

The practice row shows the next excise return, the WPS payday and a GPSSA date. Wages are due on the 1st of the next
month (Ministerial Resolution 340/2026); on the 1st, that day. The GPSSA date is the 15th of this month, or of the next
month once the 15th has passed: contributions are payable from the 1st of the month after, by the 15th (Federal Decree-Law No. 57 of 2023, Art. 12).

`POST /api/practice/jobs` creates one task per company and kind for the next unfiled period
(`practice:<kind>:<period>`), sealed with that company's key; generating again does not add a second task. The board
reads each company with that membership's key; status changes use the existing task routes. Copying a template
(accounts, custom fields, rules, folders, report packs) is for an admin of both companies, re-seals with the target
key, and audits both. Account codes and custom fields the target already has are skipped. Copied automation rules
arrive switched off (their emails, webhooks and assignees were the template's) and keep filters that name the
template's records. New copies identify rules, folders, custom reports and packs by source record and destination company.
Repeating a copy preserves edits, and adds nothing below a folder closed to the member there. Older copies lack this identity and may need manual cleanup.

### AML

Optional (`backend/src/aml.rs`): `none` until an owner or admin chooses `dpms` (dealer in precious metals and stones) or
`broker` (real estate). Movements dated before the day it was turned on are ignored. Amounts are compared in AED at
the rate the money was worth (the payment's rate, else the document's). AED 55,000 is the threshold (MoE Circular
08/AML/2021, Circular 05/2022, Cabinet Resolution 134/2025 Art. 3); 54,999 is under it. A card and a cheque never
count. The means of an invoice's payment count by their code (10 cash, 20 and 21 cheque, 30 credit transfer, 48, 54
and 55 card), and a payment recorded by matching a bank line, a cash float's entry or a cheque of the register counts as
one entered by hand: at a cash float it is cash, on the float's day, and needs the customer's identification, also when a
receipt recorded before is moved there. A purchase
counts on the day it was paid. A broker counts cash and the virtual-asset part of a property deal (the deal's
`property_cash` and `property_virtual_asset`, in AED). A dealer counts what the FIU asks for in its
[frequently asked questions](https://uaefiu.gov.ae/en/policies-guidance/frequently-asked-questions/) ("What are the DPMSR
reporting requirements?"), received and paid alike:

| Paid by or to | Cash | Cheque, card | Bank transfer inside the UAE | From or to another country, or through an exchange house |
| ------------- | ---- | ------------ | ---------------------------- | --------------------------------------------------------- |
| An individual | counts | no | no | no |
| A company | counts | no | no | counts |

A transfer counts when the company's address is outside the UAE. That one with a company inside the UAE came from or went
to an account abroad, or went through an exchange house, the app cannot see: `GET /aml/transfers` and the page list those of
the last three months that reach the threshold within the window, and `POST /aml/transfers/:id/count` counts one. The FIU
answers both ways on transfers in US dollars between two banks of the UAE, so those are decided in that list too. Its closing
words "All international wire transfers need to be reported in DPMSR" are read as being about companies: the circular asks for
cash alone from individuals, and the same answer leaves their bank transactions out.

A sale (an invoice payment, a point-of-sale sale, a broker's deal) of AED 55,000 or more, alone or with the customer's
movements linked to it (below), is refused until the
customer has identification under due diligence (`409 cdd_required`): an ID number for an individual, a trade licence
for a business. The walk-in customer is nobody and is refused. A purchase (a bill or its payment) is recorded and can
open a case, but is never refused: the seller's identification is kept outside the app. It is recorded however it is
entered: by hand, from a scanned document or a received e-invoice, an import, a bank line, a cheque, an approved expense
claim (what an employee paid out of pocket counts as cash, as the claim does not say how), a recurring bill, or by the
assistant. A supplier with a TRN, a trade licence or a legal form in its name (LLC, FZE, Ltd, ذ.م.م and the like) is a business. For any
other the supplier page asks a dealer whether it is a company or an individual (`kind`), and until that is said it is
taken for a company; saying *individual* takes its transfers out again, but for those already in a case. Movements of one contact
within 30 days (or the window set) are linked: when they reach the threshold, one case opens, due 14 days after the
movement that reached it, and the linked movements join it. The order they are recorded in does not matter: a receipt
recorded late, dated before others already recorded, links with them too, and brings an open case's due date forward when
it shows that the threshold was reached earlier (a case already filed keeps its date). A movement without a contact is
never linked to another. Until it joins a case, a movement follows the record it comes from: a payment removed or
replaced, a purchase or a deal deleted, and a deal's cash or virtual assets set to zero leave the window; an edited one
counts with its new amount and contact, and a payment given its day's exchange rate later at that rate; a purchase entered again as its corrected copy counts once. One in a case stays as
it was: it is what the case was opened on.

Simultaneous receipts for the same contact and report type join one open case. Reopening an older case
while another is open for that contact and type returns `409 case_open`. Adding evidence preserves the
latest status unless the reviewer explicitly changes it. A reason once given stays with the case when it is
opened again. The movements of a case closed as not reportable count towards no other one.

A case lists its movements (`GET /aml/cases/:id/movements`): the day, received or paid, the contact and the identification on
file, the invoice, bill or deal, the receipt or voucher number, how it was paid, and the amount in its currency and in AED.
The CSV and XML packs hold the same.

Filing a case needs an evidence note (`409 evidence_required`). The goAML reference is kept. A case can also be closed as
not reportable (`status: "not_reportable"`) with a reason the member types (`reason`, `422 reason: required`); it is kept as a
filed one is. That fits a purchase that is no metal or stone and, by the FIU's answers, transfers inside one group, letters
of credit, gold for gold, margin calls and loans of a bank, trade with banks abroad, and further instalments of an invoice
already reported.
Cases stay out of the 30-day trash. Before a filed or not reportable case can be deleted, an admin must record when
the relationship ended or the one-off transaction was completed. Record the latest applicable account closure, inspection
or investigation completion date, or final judgment too. Keep the case through the fifth calendar anniversary of the
latest applicable date ([Cabinet Resolution 134 of 2025, Article 25](https://uaelegislation.gov.ae/en/legislations/3857/download#page=28)).
The app also checks the case creation date and latest linked transaction. Open or unresolved cases,
cases with no end date and cases on legal hold cannot be deleted. Reopening clears the end date. Deleting a case
deletes the movements recorded in it too (their retention ends with the case).

The XML and the CSV are a data pack in the app's own layout, not a goAML
schema. The FIU's page [How to submit a report](https://uaefiu.gov.ae/en/policies-guidance/how-to-submit-a-report/) leads to
the portal and its guides. No public UAE validation XSD was located (searched on 15 December
2026: uaefiu.gov.ae's guides answer 403 to automated access and name no schema; the UNODC goAML site publishes none;
a DFSA circular said to attach "XSD (XML Schema)" is not reachable; the goAML 5.0.2 schemas Malta's FIAU and
Switzerland's fedpol publish carry their own report types and code lists, so XML valid against them would not be a
UAE DPMSR or REAR report). The UAE schema and lookup values come with registration on the FIU's goAML portal
(services.uaefiu.gov.ae) or from goaml@uaefiu.gov.ae. Use the pack to complete the report in the
portal. Nothing is sent to goAML. One reminder email a week before the due date carries a count, not the case.
Members restricted from the AML area get `403`.

### Sanctions screening

`backend/src/sanctions.rs`. An admin loads a list (the UN Consolidated List XML, or a spreadsheet whose first visible sheet, in the
workbook's order, has `name` and `dob` columns; an unpacked part over 64 MB is refused) with a version label. The rows are stored on the
server, but only the company that loaded a list screens with it: another company's upload never screens or holds this
company's contacts, and two companies may give their lists the same label. Loading a list turns screening on and screens
every customer and supplier again. A contact is also screened whenever it is written, in the same transaction, so none is
stored without its hold: created or edited, brought in by an import (a spreadsheet, a CRM, another accounting app, open
items) or taken out of the trash. Screening everybody after a list was loaded takes one request at a time. Names are matched
in memory, 500 contacts at a time, and only a contact whose match changes is read again, as it is then, and written; how far it
got is kept (`screening_settings.screened_to`). Loading a list gives it a minute, a later visit five seconds: what is left, also
after an interruption, goes on from there at the next visit (`screened` once done). Until then an invoice, payment or direct debit first
screens its own customer, and waits for nobody else's screening. Loading a list waits for the contacts an import is
writing at that moment, then screens them too. A list loaded meanwhile takes over: the earlier one's screening stops. The same list can be loaded again: a decision stays
while the contact and the listed person are the same.
A company restored from a backup keeps its matches and decisions, which hold on their own, but not the list: load it
again to screen new contacts (`GET /screening/lists` answers `loaded: false` until then). A list loaded before every name
and date of birth on it was read stays in use, but misses the matches those would give: `complete: false`, with the day it
was loaded (`loaded_at`). In both cases Settings → Compliance says so, and the bell asks owners and admins once
(`sanctions_reload`). A match restored without its
list goes only when its unchanged contact matches nobody on the new one, or when an admin decides.

**Names.** Every alias of an entry, of any quality, and every name in its original script counts as its name, as does the
name without an abbreviation in brackets (`FOREIGN TRADE BANK (FTB)`), and several names written in one field
("A; B", "A (B; C)") count one by one. A match by an alias shows it (`alias`), and says when the list calls it of low quality
(`alias_low`): a person decides. A customer is screened by its display name, legal name and Arabic legal name, and the best
match nobody has decided about counts; a supplier's profile has one name. Punctuation is no part of a name ("Mohammed, Shariff
Omar"), and letters with points between them are one word ("L.L.C."). The registers of owners are not screened.

**Dates of birth.** All of an entry count: a full date for that day, a year alone for any day in it, "between" for the years
it names. A contact's date rules a match out only when it fits none of them; an approximate date, or one the list only
describes ("30-35 years old"), rules out none. Spreadsheets give one `dob` per row: a date (`YYYY-MM-DD`) or a year; cells
are placed by their reference, so an empty one shifts nothing.

Names are folded (the same letters, Arabic letter forms, Mohamed/Muhammad, token order) and compared with Jaro-Winkler
at 0.92, or an exact key. A potential hit holds the customer's money ("What a hold stops" below) until an admin clears it as a false
positive with a reason. **A decision is about one listed person and the contact as it was**: a contact like several people on the
list is held until each of them is cleared, one after the other (`cleared` lists those decided), and a new list version, another
display, legal or Arabic name or date of birth opens the match again (an edit of any other field keeps it). The decision names the
`revision` of the match the person saw: when the contact, the list or the decision changed since, it is refused
(`409 screening_changed`). A confirmed hit stays about its person while that person is listed. Editing a
contact never lifts a hold: a potential or confirmed hit stays until an admin decides, or until a new list version no
longer has its listed person (the same name and date of birth), when it is removed. A confirmed hit also blocks
approving a supplier payment batch. The reason is sealed; the audit stores the decision and the hit id. A potential
match has five UAE business days (Saturday and Sunday are not business days) for the partial name match report
(Cabinet Decision 74/2020); editing its contact does not move that deadline. Matching runs on the server: no name is
sent anywhere, and the server never downloads a list itself.

**What a hold stops.** Every way to issue to the customer, to take its money or to send it money asks the hold first and answers
`409 sanctions_hold`:

| Way | On hold |
| --- | --- |
| Issuing an invoice or credit note; a payment or refund entered by hand, by the assistant or a plugin | Refused |
| A bank line matched to an invoice, by hand or a rule | Refused: the line stays in the list to reconcile, so the money is in sight |
| A cheque received: registering it, allocating it, replacing it, depositing it | Refused |
| A refund through the payment provider that took the money | Refused before the provider is asked |
| A payment link; a payment page opened from a link sent earlier | Refused; whoever opens the page only reads that it could not be opened |
| A payment a plugin's provider has authorised but not taken | Not captured while the hold lasts |
| A direct debit: mandate, collection, sending an instalment | Refused |
| A sale at the till to the named customer, a refund of one, in cash or by card terminal | Refused before money changes hands |

Money that arrived all the same is recorded, as refusing it would only hide it, and its invoice says that the customer is on hold
(`sanctions_hold: true`): a payment through a link sent earlier, a direct debit the bank had already collected, a cheque the bank
paid, a till sale or refund a card terminal already completed, and the past payments of an import or a restored backup. The
customers an import brings in are screened in the same step, so the hold stands from then on.

### UAE PASS

Built (`backend/src/uaepass.rs`, `files/links.rs`): a company stores its own UAE PASS client in **Settings →
Services** (staging or production; the secret is write-only and is not in backups), and a PDF sent for signature with
`method: "uaepass"` is signed in UAE PASS following its signature integration guide: the signer process created with
the document, the signer sent to UAE PASS from the link's page and back with UAE PASS's status, the signed PDF fetched
at a member's next visit and kept only when it is the document sent with a signature added; a qualified signature
(Decree-Law 46/2021, Article 18(3)). Steps, checks and what is not done (UAE PASS's LTV call, whose published examples
contradict each other, and hash signing) in [FILES.md](FILES.md). A UAE PASS Service Provider Agreement is
organisational and is not obtained by the app.

### API

Company routes under `/api/companies/:cid`. Registers, screening and UAE PASS are owner and admin; AML needs the AML
area; review needs the record's area (writes: accountant). API tokens need the `full` scope for any write here.

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| GET/PUT | `/registers/settings` | `{jurisdiction: "mainland"\|"difc"\|"adgm"\|"financial_free_zone"\|"government", retention_days?: 1825..36500, dissolved_on?: date or null}` | `{jurisdiction, retention_days, dissolved_on}`. Omission preserves the period and date. Use null to clear a date. |
| GET | `/registers/shareholders?as_of=` | – | `{people: [{id, effective_on, ended_on, created_at, person}]}` (default `as_of` is today in the UAE) |
| PUT | `/registers/shareholders` | `{effective_on, people: Person[]}` | `201 {effective_on, due_on, beneficial, warn, unexplained, filing}` (`422 people: percent_total`, `…id_country` or `…id_number: required`) |
| DELETE | `/registers/shareholders/:id` | – | `204` for expired history only. `409 register_retained` for current entries, active companies or unexpired retention. |
| GET | `/registers/beneficial?as_of=` | – | `{beneficial: [{name, percent, basis: "ownership"\|"control"\|"senior", complete, …personal fields of Person}], warn, unexplained: [{name, percent}], as_of}` |
| GET | `/registers/export?as_of=&format=pdf\|xlsx&lang=en\|ar` | – | the file |
| GET | `/registers/related-parties` | – | `{suggestions: [{name, percent, related_party, connected_person}]}` |
| GET | `/review?open=true\|false` | – | `[{kind, record_id, open, flagged_by, reason, notes, reviewed_by, reviewed_at, revision, created_at}]` |
| GET | `/review/count` | – | `{open}`: the open items this member's areas reach (the nav badge reads this, not the records; an auditor's reads of it are not logged) |
| PUT | `/review/:kind/:id` | `{reviewed?: true, revision?, note?, mention?: user_id}` | the item (`403 area_restricted`; `409 record_changed` when `revision`, the one looked at, is no longer the present one: nothing is marked) |
| GET/PUT | `/aml/settings` | `{profile: "none"\|"dpms"\|"broker", window_days?: 1..365, enabled_on?, mlro?}` | `{profile, window_days, enabled_on}` |
| GET | `/aml/cases` | – | `[{id, contact_id, name, report_kind: "dpmsr"\|"rear", status, due_on, goaml_ref, created_at, ended_on, last_action_on, on_hold, reason}]` |
| GET | `/aml/transfers` | – | a dealer's bank transfers with companies inside the UAE that reach the threshold, in no case: `[{id, name, date, amount}]` |
| POST | `/aml/transfers/:id/count` | – | its account is abroad or it went through an exchange house: `{case_id}` (the case it is in, or null under the threshold) |
| PUT | `/aml/cases/:id` | `{status?: "open"\|"filed"\|"cannot_complete"\|"not_reportable", evidence?, reason?, goaml_ref?, ended_on?, last_action_on?, on_hold?}` | `{id, status, report_kind, due_on, evidence}` (`409 evidence_required` or `case_open`). Only admins set the dates (or null) and hold flag. Omitted fields keep their values. |
| DELETE | `/aml/cases/:id` | – | `204` (`409 aml_retained` while open, unresolved, on hold or within the retention period) |
| GET | `/aml/cases/:id/movements` | – | `[{date, direction: "received"\|"paid", name, identification, document, document_id, voucher, method, currency, amount, amount_aed, source_kind, source_id}]`: `amount` in `currency` |
| GET | `/aml/cases/:id/goaml.xml`, `/aml/cases/:id/pack` | – | the data pack (XML or CSV): the movements with these fields |
| GET | `/screening/lists` | – | `{enabled, version, loaded, complete, loaded_at, id}`: `loaded: false` with `enabled: true` in a company restored without its list, `complete: false` for a list to load again |
| POST | `/screening/lists` | `{version, filename, file: dataUrl}` | `201 {version, entries}` (`422 file: empty`). `409 key_rotated` when the company key was rotated while contacts were screened: the next visit finishes it |
| GET | `/screening/hits` | – | `[{id, kind, contact_id, name, listed_name, listed_born, alias, alias_low, list_version, status, deadline, reason, revision, cleared: [{listed_name, reason}]}]` |
| PUT | `/screening/hits/:id` | `{decision: "false_positive"\|"confirmed"\|"potential", reason, revision}` | `{id, status}`: `potential` after a false positive when the contact is like somebody else listed too. `409 screening_changed` when the match is not the one of `revision` any more |
| GET/PUT | `/uaepass/settings`; public POST `/api/file-links/:id/uaepass` | see [FILES.md](FILES.md#api) | |

```ts
type Person = { name: string; kind: "natural" | "legal"; percent: string; control?: boolean; senior?: boolean;
  nationality?: string; birth?: string; birth_place?: string; address?: string; id_number?: string;
  id_country?: string; id_issued?: string; id_expiry?: string; // dates as YYYY-MM-DD
  owners?: Person[]; represented?: Person };
```

Customers carry `cdd?: {id_number?, expiry?, nationality?, dob?, address?, purpose?, trade_licence?, representative?}`;
a broker's CRM deals carry `property_price?, property_unit?, property_cash?, property_virtual_asset?` (AED).
`409 cdd_required` and `409 sanctions_hold` come from the sales and payment routes named above.

