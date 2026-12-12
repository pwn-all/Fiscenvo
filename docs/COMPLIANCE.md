# Compliance with UAE e-invoicing accreditation requirements

This document maps each security requirement of the accreditation checklist to how Fiscenvo meets it,
what the organization operating it must do, and where an auditor finds the evidence.

> [!IMPORTANT]
> Software alone cannot be certified. ISO/IEC 27001 and ISO 22301 certify the **organization** that
> operates the service, with a scope covering this product. Fiscenvo provides the technical controls
> and the evidence those certifications rely on. Read the [disclaimer](../README.md#disclaimer).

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
  statuses and dates, the tax calendar, and IP addresses (kept for security logs). The operator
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
| 5.33 Protection of records | Issued documents are immutable; filed periods are locked; 30-day trash. |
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
  scripts/manual-pdf.mjs` renders it to PDF (right to left for the Arabic version, which is produced
  from the English text with DeepL).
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
- **Transactions protected once the period is closed.** Filing a VAT return locks its period: issued
  documents were already immutable; expenses, their trash and restore, and journals dated in it answer
  `409 period_locked`. [LEDGER.md → Amendments](LEDGER.md#amendments).
- **Amendments only through adjusting entries.** Posted records (issued invoices and credit notes,
  journals, anything in a filed period) are never edited: credit notes, supplier credit notes and journal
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
