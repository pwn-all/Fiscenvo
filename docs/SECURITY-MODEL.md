# Security model

This document describes how Fiscenvo protects company data and sessions, and what it
deliberately does **not** protect against. If you find a gap, please follow [SECURITY.md](../SECURITY.md).

## Goals

1. A stolen database (dump, backup, replica, leaked volume) reveals no business data.
2. Stolen server secrets plus a stolen database still reveal no business data: there is no master key.
   Opt-in exceptions: a company that links Telegram or WhatsApp chats lets the server open its key
   for those chats (see [Messenger links](#messenger-links-telegram-whatsapp)); so do the autonomous
   assistant and plugins granted background work (see [Plugins](#plugins)).
3. Access to a company is cryptographic. Removing a member removes their ability to decrypt.
4. A stolen session cookie is useless on another device.
5. Every security-relevant action leaves an audit record.

## Non-goals (read this before deploying)

- **This is not end-to-end encryption.** Decryption happens on the server while a member's
  authenticated request is in flight, because the server must compute totals, build PINT AE XML
  and talk to the e-invoicing provider. An attacker who controls the running server process can
  observe data of users who log in during that time.
- **Metadata is plaintext:** user emails and display names, row counts, timestamps, invoice numbers,
  draft/issued status, membership roles, expense dates, expense claim numbers, statuses and claimants, document file types and sizes, trash timestamps,
  the tax calendar (VAT period length, period start, financial year end), filing statuses, the kinds and dates of
  the FTA account's entries with the days each return was settled or owed again and the last day a credit can be claimed (never an
  amount or an FTA reference), the labels and events of webhooks, the date the
  books are closed up to (the period lock is checked before a company key is at hand), and the next
  send day and delivery history (status, period, recipient count) of management packs, and the
  first-setup checklist (which setup steps were marked done or skipped). Reminders
  need the calendar while nobody is logged in. Everything a customer, line item, amount, address,
  identifier, note, receipt, logo, tax figure or credential contains is encrypted.
  The audit log (`audit_log.details`) is plaintext too, so it holds only row ids, statuses, counts
  and such metadata; migration 0035 stripped amounts, file names, filing references and mail server
  hosts that older versions logged there. One free text is in it: the reason an admin types to delete a document of the
  opening balances or to correct the cut-over, and the form says so.
- Browser fingerprinting is a weak signal on its own. It is one layer among several (see below).

## Primitives

| Purpose | Algorithm | Crate |
| ------- | --------- | ----- |
| Password stretching | Argon2id (default 64 MiB, t=3, p=1; per-user parameters) | `argon2` |
| Key derivation | HKDF-SHA256 with domain-separated `info` labels | `hkdf`, `sha2` |
| Symmetric encryption | XChaCha20-Poly1305 with random 192-bit nonces | `chacha20poly1305` |
| Public-key sealing | X25519 ECDH → HKDF-SHA256 → XChaCha20-Poly1305 (ephemeral sender key, contributory check) | `x25519-dalek` |
| Request signatures | ECDSA P-256 / SHA-256 (WebCrypto, non-extractable key) | `p256` |
| Two-factor (mandatory) | TOTP (RFC 6238, SHA-1, 6 digits, ±1 step, each step usable once) or a passkey with user verification | `totp-rs`, own WebAuthn checks |

Every ciphertext carries **associated data** that binds it to its place, for example `invoices:<id>` or
`dek:<company>:<user>:<key version>`. A ciphertext copied into another row or another member's slot
fails authentication instead of decrypting.

All implementations are in [`backend/src/crypto.rs`](../backend/src/crypto.rs) (under 300 lines, unit tested).

## Key hierarchy

```mermaid
flowchart TD
    P[Password] -->|Argon2id + salt| M[Master key]
    M -->|HKDF 'auth'| A[Auth key<br/><i>only SHA-256 stored</i>]
    M -->|HKDF 'kek'| K[KEK]
    K -->|encrypts| U[User X25519 secret key]
    K -->|encrypts| T[TOTP secret]
    D[Company key DEK<br/><i>random, per company, versioned</i>] -->|sealed to| U
    D -->|sealed to| R[Recovery key pair<br/><i>seed shown once to the owner</i>]
    D -->|encrypts| X[Company profile, logo, ASP and SMTP credentials,<br/>customers, invoices, payments]
    S[Session key<br/><i>lives only in the cookie</i>] -->|encrypts| U2[Copy of user secret key<br/>in the session row]
```

### What happens when…

| Event | Effect |
| ----- | ------ |
| **A company is created** | A random 256-bit DEK and a recovery key are generated. The DEK is sealed to the owner's public key and to the recovery public key. The recovery seed is shown once (as `XXXX-XXXX-…`) and never stored. |
| **Login** | Argon2id runs once; HKDF splits the result into the auth key (compared in constant time with the stored hash) and the KEK, which decrypts the user's X25519 secret. A session row stores that secret encrypted with a fresh session key that only the cookie holds. |
| **An authenticated request** | The cookie's session key decrypts the user secret; it opens the member's sealed DEK; the DEK decrypts the records the request touches. Keys are zeroised when dropped. |
| **A member is invited** | The DEK is encrypted with a key derived from a random 256-bit token. Only `SHA-256(token)` is stored. The token travels in the link's URL fragment (`/invite#token`), so it never appears in server logs or `Referer` headers. It is single-use and expires after 7 days. Accepting requires being signed in with the invited email address. |
| **A member is revoked** | Their sealed DEK is deleted **and the company key is rotated in the same transaction**: a new DEK re-encrypts every record, is sealed to the remaining members and the recovery key, and pending invitations are dropped. A copy of the old DEK, for example from an old backup, no longer matches current data. |
| **Key rotation races** | Writers lock the company row `FOR KEY SHARE` and verify the key version (`CompanyCtx::begin`; a test over the source refuses a sealed value written outside it); rotation locks it `FOR UPDATE`. A request that unwrapped the old key gets `409 key_rotated` and retries. Rotation reads at most 8 MB of records, or one file or tax return, at a time. |
| **Password change** | The user secret and TOTP secret are re-encrypted under the new KEK; other sessions are revoked. The old password's verifier moves to the password history (see [Passwords](#passwords)). It also clears a change an owner or admin required. |
| **Forgotten password** | The owner uses the company recovery key **and a code emailed to the account**: a new password and key pair are created, and the recovered companies are re-sealed. Every other membership of that user is marked *waiting for re-grant* until an owner or admin of that company re-grants it. The old TOTP and passkeys are removed, so the new session must enrol a new factor first. |

## Roles

| Role | Reaches |
| ---- | ------- |
| Owner | Everything, including admins, key rotation, the recovery key, and changing a member's role |
| Admin | Everything but the above; payroll; HR records; everyone's time and attendance; deciding on expense and claim approvals |
| Accountant | Reads everything except payroll, HR records and others' attendance, and writes the books (payroll totals only if granted, see below) |
| Viewer | Reads everything except payroll, HR records and others' attendance (payroll totals only if granted, see below) |
| Cashier | The point of sale only: its own register sessions and receipts ([POS.md](POS.md)); no books |
| Employee | The company's name, their own expense claims ([EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md)), their own time and leave ([ATTENDANCE.md](ATTENDANCE.md)) and their own HR record once HR linked it ([PEOPLE.md](PEOPLE.md#self-service)); nothing else |

An owner changes a member's role with `PUT /members/:uid/role` and their password. A member cannot
promote themself. The last owner cannot step down (`409 last_owner`; two owners stepping down at once are
counted one after the other). The member keeps the area restrictions that still lower the new role, so a
role change never opens an area an owner or admin closed (an owner has none). The change does not rotate the
company key (the member already holds it) and emails the owners and admins. Revoking a member still rotates
the key. After a handover the new owner issues a new recovery key, so whoever handed the company over does
not hold it.

Any member linked to an employee record (any role) clocks in and out and sees only their own time: the
`attendance/me` routes find the record from the member, never from the request (`employees.user_id`).

**Members for a time, and auditors** (FTA Requirements Document 3.1: auditors retrieve the records; 3.2.1 and
3.2.3: documentation and audit trails for internal and government auditors). An invitation may carry an end date
(`valid_until`, the last UAE day; up to five years ahead), copied to the membership; an owner or admin moves or lifts it
for a member they manage while it lasts (`PUT /members/:uid/until`, audited `member.until_changed` and emailed to the
owners and admins; an auditor's is never lifted). The first request after it
finds the membership ended (`403 membership_expired`) and ends it as a revocation does: the membership row, the
member's tokens' grants to the company and their employee link go, and hourly housekeeping does the same for
memberships no request touched (`team::expire`, audited as `member.expired`). Until then the app already writes no
email to them: every reminder, alert and approval request reads the addresses of current members at each try, and a
letter to one person (the decision on what they submitted, also on their own expense claim, or the reminder of a
document they were asked for) goes only while they are a member. The server holds no company key, so
the key rotates at the next owner's or admin's visit (`companies.rotate_requested`, `POST /automation/run` answers
`{rotated: true}`), as after a replaced server key. An **auditor** is an accountant invited with `auditor: true`
(an end date is required): every area their role reaches is capped at view whatever is stored for them
(`access::read_only`, so no tool of the assistant, MCP or a plugin writes either), every request that writes is
refused before its handler (`403 auditor_read_only`; the read-only POSTs `access::reads_only` lists, such as
checking a return file, pass), they read the audit trail, its export, the amendments and the integrity check
without the admin role (`CompanyCtx::require_audit_reader`), and each read is in the company's audit log
(`auditor.read` with the path, the practice view's included; the app's own polling of badge counts, the bell, plugin widgets and the company's
name is left out). Payroll and HR stay closed, as for every accountant, unless an owner grants payroll totals. A
new role makes an auditor an ordinary member of that role; making a member owner clears their end date, so a company
never loses its last owner to a date.

**How the employee role is enforced.** The employee restriction is **access control on the server,
not cryptography**.

- An employee holds the company key, wrapped for them like any other member's. They need it: their
  claims and receipts are sealed with it, and the server opens it from their session for each request.
- Every company request is checked before any handler runs. For an employee, `CompanyCtx` allows only
  the company name, the logo, `/claims`, their own time (`/attendance/me`), `/people/me` (their own HR
  record) and the bell (`GET /notifications`, which shows them only their own clock-out reminder), and
  refuses everything else with `403`. A route added later
  is therefore closed to employees by default.
- Every non-HTTP way into a company refuses employees (and cashiers, the other role below viewer):
  `CompanyCtx::load` serves consolidation, the practice view, MCP, messengers, assistants and plugin grants.
- API tokens never open a company where their owner is an employee or a cashier.

**What this does not protect against.** A key holder who can also read the database would be able to
decrypt the company's data. This is the same non-goal as above: the role is not end-to-end
encryption.

**Revoking access.** Revoking an employee rotates the company key, as for any member. Give staff the
employee role, not viewer, when they only need to claim expenses.

### Access per area

Within a role, an owner or admin can lower one member's access to each functional area (FTA checklist
2.12): sales, purchases, inventory, point of sale, CRM, projects, files, bank, accounting, tax, AML, people (HR), payroll,
time and attendance, reports, settings, team. Each area is **full** (the role's own access, the default), **view**
or **none**, and
payroll can also be **totals** (`memberships.access`, migration 0074; code in `backend/src/access.rs`).

- **Restrict-only, with one grant.** A stored level is always below the role's own (`access::role_level`);
  `full` means the role's access and is never stored. The one exception is **payroll totals**
  (`payroll: totals`), which an owner or admin can grant to an accountant or a viewer (see below). Nothing
  else is granted above the role, so access cannot give anyone power over members, security or owners.
  Owners are never restricted; only an owner restricts an admin, an admin restricts (and grants to)
  accountants and viewers, and nobody restricts themselves. Cashiers and employees are already limited to
  one function and cannot be restricted further or granted anything.
- **Payroll totals in the books.** Payroll posts monthly aggregates to the ledger ("Salaries", "Employer
  contributions", "Salaries paid", the gratuity provision), never per employee. They are in a member's
  books, and so in their ledger reports, statements, Corporate Tax computation, FTA Audit File, budget
  actuals, consolidation and management packs, when `access::split` says so: always for an owner or an
  admin (also with payroll restricted: they approve returns, whose figures must be complete), and for an
  accountant or a viewer only with the grant.
  Without them those figures leave out the salaries and the money lent to employees: the dashboard, Accounting, the
  cash forecast and the Corporate Tax return say so above the figures (`payroll_hidden` of `GET /companies/:cid` and of
  the dashboard), downloads and packs under the title, the FAF with `payroll_not_included`. A cash float's balance
  counts everything paid from it for whoever sees the bank area, as a bank account's statement shows its salary
  payments: a cash count against less would post a shortage nobody has. The grant
  opens no payroll page: employees, individual pay, runs and their lines, WPS files and the `payroll`
  report source stay owner and admin only, and the member's menu keeps payroll closed. It is not a
  restriction (the member still receives management packs and runs automation), it is audited like any
  access change, applies from the next request and is revoked by setting payroll back to **none**. With
  one or two employees the totals can reveal a person's salary; the access editor says so. Plugins are
  capped at accountant and never see payroll postings, whoever granted them.
- **Time and attendance.** Everyone's attendance holds sick leave and lateness, personal data like pay, so
  the area is the owner's and admins' only, like payroll (an accountant's or a viewer's role closes it,
  which is not a restriction for whole-company copies). A member's own clock (`attendance/me`) belongs to
  no area, so no restriction removes it. Overtime amounts are payroll's: the attendance report fills its
  cost column only for members who also reach payroll ([ATTENDANCE.md](ATTENDANCE.md#access-area)).
- **One central map, checked first.** `access::route_scope` maps every company route to its area and the
  other areas whose records it shows. The `CompanyCtx` extractor checks it before any handler runs: reads
  (`GET`, `HEAD`) need view, every other method needs full, and the other areas need view. A few POSTs are
  reads (a report preview, a payment justification) and need only view. Writing your own time
  (`Scope::Own` on projects: time entries, the timer and the timesheet) needs view of projects, and
  only for your own user. A route missing
  from the map is refused to a restricted member, and a unit test fails when a route in the source has no
  area. The role checks in the handlers still apply on top.
- **Every way in.** API tokens and OAuth/MCP connections act as their member, so the same restrictions
  apply to them. Creating one is the settings area of every company it is granted
  (`integrations::grant_targets`), not only of the company the request names. Agent and MCP tools have
  areas too (`access::tool_scope`, a test checks every tool):
  the in-app assistant is not offered a restricted tool, MCP and plugins refuse to run one, and plugin
  grants carry the granting member's restrictions as of each run. A tool also needs the member's role to
  reach each of its areas at all (`Scope::allows_member`: an accountant never runs a People, attendance or
  payroll tool, whatever is stored), and a test checks that every tool is within reach of its own minimum
  role. Messenger links, calls and AI outreach
  open the member's context, so their tools follow.
- **No leaks through shared views.** Whole-company copies (full backup and restore, CSV exports, the
  archive, migration), custom reports and management packs need every area visible (payroll closed by an
  accountant's or a viewer's role is not a restriction, so it does not count). The trash, the
  amendment history and the notification bell show only the areas the member reaches (a self-billed
  invoice is a purchase there too: it needs purchases as well as sales, to list, restore or read its
  history); bank match suggestions list open invoices and marketplace payouts only with sales and
  expenses or expense claims only with purchases (a view is enough), so the bank area alone shows neither;
  the dashboard needs
  sales and purchases, the FTA Audit File sales, purchases and accounting, the practice view's figures
  sales, purchases, tax and bank, a consolidation group accounting in every member, and a project (its
  invoices, expenses and profit) sales and purchases, and a view of inventory for what its goods from stock cost and any
  figure that would tell it; time entries, the timer and the timesheet need a
  view of projects and must be the member's own (the app's projects page keeps them, without the project
  list, for such a member). Sales orders
  are the sales area; delivery notes (they move stock at a location) also need a view of inventory, as do
  the `deliver_sales_order` and `list_deliveries_to_invoice` tools, the bell's deliveries to invoice (never
  shown to a cashier or an employee), the values endpoint of a note's custom fields and automation notices
  about notes (a payment batch's: the bank). Landed costs (`stock/landed-costs`: they list purchases and move
  their cost into stock) need inventory and a view of purchases. CRM reaches into sales only with sales access:
  a deal's quote or invoice (`crm/deals/:id/document`) and customers created by a CRM import need full sales;
  AI calls and outreach campaigns (`calls`, `outreach`: they read a customer's open invoices aloud or into drafts)
  need a view of sales, and the payment links they send need full sales (otherwise the call's assistant is
  refused and a campaign's drafts carry none). Without the
  team area the member list (`GET members`, for pickers) gives names only.
  Restricted members receive no management packs, and their visits do not run the company's automation,
  except an admin whose only restrictions are payroll, people or attendance (automation touches none of them).
- **People (HR) apart from pay.** Employee profiles, their UAE documents and applicants are the `people`
  area, which only owners and admins reach, like payroll; neither shows the other's data (People never
  returns pay, Payroll never the HR profile). An HR manager is an admin with payroll set to **none**.
  Self-service (`/people/me`) is outside every area: it returns only the employee record linked to the
  caller's login, and it is the one HR route the employee role reaches ([PEOPLE.md](PEOPLE.md#who-sees-what)).
- **Fixed assets on invoices.** An invoice or credit note line that names a fixed asset (`asset_id`) sells it or
  brings it back, changing the register: saving such a draft, issuing it and drafting a credit or debit note of an
  invoice that has one need full accounting access too (`invoices::need_assets`, `403 area_restricted`). The invoice
  editor says so on the line, and **Sell on an invoice** shows only with full accounting access.
- **Links across areas.** A file linked to a record needs both areas: linking needs a view of the record's
  area (and of the areas it shows: a delivery note's inventory), a link to a record a member cannot see is
  left out of what they are shown (its label is that area's data) and kept when they save the file, and a
  file linked to an employee or an applicant is People's personal data, shown to no member without People
  ([FILES.md](FILES.md#links-to-records)). Automation rules reach a member (notice, email or task; the task is listed for nobody else) only for records
  of every area the record shows and, for a file, its folder; a notice leaves the bell when its member no
  longer sees its record.
- **Folders narrow the files area.** A folder of Files can be limited to members who reach one area (role and
  restrictions together, so a *payroll* folder stays closed to accountants) and/or to named members (owners
  and admins always pass that list; an area applies to them too). A subfolder needs every folder above it; a
  folder a member cannot see is left out of lists, search, the trash and links, and answers 404. Only owners
  and admins set these rules (API tokens need the `full` scope), and they are sealed with the company key
  like the folder's name ([FILES.md](FILES.md#access)).
- **Records written through another area.** A write that changes another area's records needs full
  access there too: a self-billed invoice is our purchase, so creating, editing, issuing, submitting or
  deleting one also needs purchases (reading it, and the self-billed list, a view of purchases); bank
  reconciliation that records or removes invoice payments, or matches a marketplace payout to a line or
  moves it off one (reset, another account), needs sales, and one that creates, matches or
  settles expenses or expense claims needs purchases (`bank::need_areas`, for the app, the assistant and
  bank rules alike).
- **Audited, immediate.** A change is audited as `member.access_changed` with the member's id, role and
  the stored levels only. Restrictions are read from the membership on each request, so a change applies
  to the next request, including requests through existing tokens.
- **Limits.** The ledger is the books of every area, so a member who can view accounting sees totals of
  sales and bank postings there (payroll ones only as above). A record shows the names of what it links to
  in another area (a deal's or project's customer, a bank line's matched invoice number); the linked
  record itself stays closed. Like the roles, this is access control on the server, not
  cryptography: the member still holds the company key (see "How the employee role is enforced"). Reads
  sent as `POST` (report previews, the payment justification) need full access to their area.

## Session protection (cookie theft)

A session must pass **all** of these checks on every request:

1. **Cookie:** `__Host-einv_sid`, `HttpOnly`, `Secure`, `SameSite=Strict`, path `/`. It contains the
   session id (stored only as a hash) and the session key (never stored). Only local mode on plain
   `http://localhost` drops `Secure` and the prefix (`einv_sid`), because Safari refuses `Secure` cookies
   there and the traffic never leaves the computer ([OPERATIONS.md](OPERATIONS.md#signing-in-on-httplocalhost)).
2. **Device-bound signature:** at login the browser creates a **non-extractable** ECDSA P-256 key with
   WebCrypto and registers its public key with the session. Every request is signed over
   `timestamp, method, path+query, SHA-256(body)`. JavaScript, an extension or malware that copies the
   cookie cannot copy the private key out of the browser's key store.
3. **Freshness and replay:** timestamps must be within ±5 minutes. Each signature (normalised to
   low-S, so a malleated copy is caught) is accepted only once. The same signed request again does nothing, gets no data
   and answers `409 request_repeated`. It does not end the session: a browser repeats a request by itself when its
   connection closed without an answer. A wrong signature ends it.
4. **Binding:** the browser fingerprint (hash of stable traits), the exact `User-Agent` and the client
   network (`SESSION_IP_BINDING`: `strict` = same IP, `subnet` = same /24 or /48, `off`) recorded at login.
5. **Lifetime:** absolute TTL (`SESSION_TTL_HOURS`, default 12) and idle timeout
   (`SESSION_IDLE_MINUTES`, default 60).
   **When a session ends under an open page**, a request the user made leads to the sign-in page, and signing in returns
   to the page left (kept in `sessionStorage`, forgotten on signing out). With unsaved work, or when only a timer noticed,
   the page stays and a sign-in dialog covers it: its backdrop hides the page, only signing in or leaving closes it, and
   it offers what the sign-in page offers. Only the same user goes on with that page; anyone else is taken to their own
   start. Nothing is sent again by itself. Signing in in one tab opens the others of the same user and closes
   another user's (`web/src/lib/auth.ts` `signedInElsewhere`).
6. **Device-bound sessions** (W3C Device Bound Session Credentials, Chrome 146 on Windows first). **Off by
   default** (`DBSC=on` turns them on) until they are verified with a real Chrome's refreshes: off, the server offers no
   registration and asks no session for the bound cookie, so sessions bound while it was on go on without it. On, the
   response that makes a session full (a sign-in with a second factor, a passkey sign-in, a first factor
   enrolled) carries `Secure-Session-Registration: (ES256);path="/api/auth/dbsc/register";challenge=…;
   authorization=…`. A browser that supports it registers a key kept in the device's TPM with a `dbsc+jwt` proof
   (ES256, the public key as `jwk`, `jti` = the challenge, the single-use authorization token of the same header;
   the user agent and network must match the session's binding; one registration per session). From then on every
   request of that session also needs the bound cookie `__Host-einv_bound` (`Path=/; Secure; HttpOnly;
   SameSite=Strict; Max-Age=600`), else `401 dbsc_refresh_required`. The browser renews it at
   `/api/auth/dbsc/refresh`: `403` with `Secure-Session-Challenge` first, then a proof of that challenge signed with
   the registered key (no `jwk`) for a new cookie; the previous value keeps working for 60 s, for requests already
   on their way. Challenges are single use and live 5 minutes (`dbsc_challenges`, purged hourly), refreshes are
   rate-limited per session, a proof from another key revokes the session like a bad signature
   (`session.revoked_suspicious`, reason `dbsc`), and a session that signed out answers `{continue: false}`. The
   bound cookie is an extra credential beside `__Host-einv_sid`, which alone carries the session key the server
   never stores. Malware that copies the browser profile takes both cookies but not the TPM key. A bound session
   whose cookie lapsed is never let go on the WebCrypto device signature alone (a profile copy carries that key's
   records too): it keeps answering `401 dbsc_refresh_required` until the browser renews the cookie or the person
   signs in again. Browsers without
   DBSC, and local http mode, are unaffected. Tested with simulated requests only (`tests/dbsc.rs`): the Chromium
   that tests the UI (Chrome for Testing 160 on Linux) registers no session, with or without
   `--enable-features=DeviceBoundSessions` (15 December 2026, a local server asking with both header names); a check
   in a real browser needs Chrome on Windows with a TPM.

A binding mismatch or an invalid signature **revokes the session immediately** and writes an audit
event, so a thief also locks themselves out. A request without any device headers (for example an
address-bar visit to an API URL) is refused without revoking. Users can list and revoke their sessions.

CSRF is impossible by construction: the cookie is `SameSite=Strict`, and every API call needs custom
signed headers that a cross-site page cannot set.

## Multi-factor authentication

A second factor is mandatory for every account: TOTP or a passkey. No single-factor path reaches company
data or keys.

- **Factors.** A TOTP code (each 30-second step accepted once) after the password, or a passkey with
  user verification, which is possession plus biometrics/PIN on its own. A passkey-only account cannot
  sign in with the password alone (`passkey_required`).
- **Restricted sessions.** `sessions.mfa` records whether the session proved or enrolled a factor. Until
  it does, the middleware answers only `/api/me` (without company names), logout, the TOTP and passkey
  enrolment endpoints and the verification-email resend; everything else is `403 mfa_setup_required`.
  API tokens and OAuth grants can therefore only be created from full sessions; token-authenticated
  requests count as full because their token came from one. Sessions that existed before this control
  start restricted.
- **First factor only.** A restricted session can enrol a factor only while the account has none
  (`mfa_reauth_required` otherwise), so a stolen password cannot add an attacker's authenticator next
  to the owner's.
- **Enrolment.** A new account enrols before it can create or join a company, so there is no data
  behind the password alone yet. An account that already holds company keys but has no factor (created
  before MFA was mandatory) must also enter a 6-digit code emailed to its address before the restricted
  session opens.
- **Recovery** needs the recovery key **and** a code emailed to the account. The code is sent only
  after the recovery key checks out. TOTP cannot serve as the second proof here: its secret is
  encrypted under the forgotten password.
- **Password reset by email** opens a restricted session and keeps every company key paused until an
  owner or admin re-grants it after checking the person out of band.
- **Email codes** are random 6-digit numbers, stored as a SHA-256 hash bound to the user and purpose,
  valid for 10 minutes and 5 attempts; at most 5 are sent per account per hour. Without SMTP, the
  steps that need one return `email_code_unavailable`: an administrator must configure email; there is
  no single-factor fallback. Local mode on its own computer (a loopback request to a local host name with no
  proxy in front and no forwarding headers, [OPERATIONS.md](OPERATIONS.md#who-can-open-it)) shows the code in
  Fiscenvo's own window and data folder instead of emailing it (`401 local_code_required`): being at the
  computer is the second proof, as it is for the data folder. The request's address alone proves nothing,
  since a raw TCP relay to the computer looks the same; the code never goes over the network.
- **Removing factors.** The last factor cannot be removed (`422 last_factor`): disabling TOTP needs a
  passkey, removing the last passkey needs TOTP. Both lock the user row, so two parallel removals cannot
  both pass the check.
- **Audit.** `user.login` (with `method` and `mfa`), `user.totp_enabled`, `user.totp_disabled`,
  `user.totp_failed` (a right password with a wrong authenticator code: the password is known, so the user is
  emailed and sees it in Settings → Security), `user.totp_reused` and `user.totp_replayed` (a right code whose
  30 seconds were used already, answered `totp_reused`: from the browser and address that used it first it is a
  retry after a lost answer and only recorded; from another device or address it is a replay of a password and
  code someone saw, and the user is emailed. The details hold both devices' identifiers and the first address;
  `users.totp_last_device` and `totp_last_ip` keep who used the last code), `user.passkey_added`,
  `user.passkey_removed`, `user.email_code_sent`, `user.local_code_shown`, `user.email_code_failed`,
  `user.recovered`, `user.recover_failed`.

## Passwords

- **Who sets them.** Every password is chosen by its user at sign-up: an invitation links a company to
  an account the invitee creates (or already has); no flow sets, imports or mails a password for
  someone else. "Change on first logon" therefore holds by construction: the first password is already
  the user's own. A reset or recovery is again chosen by the user.
- **Change required at the next sign-in** (FTA checklist 2.14). An owner or admin can require a member
  they manage (an owner anyone but themselves, an admin accountants, viewers, cashiers and employees) to
  change their password, e.g. after a suspected compromise: **Team → Require password change**,
  `POST /api/companies/:cid/members/:uid/require-password-change` (`team::require_password_change`), in
  the company's audit log as `member.password_change_required`. It sets `users.password_change_required`
  and ends every session of that user at once. Until the user changes it, every session of theirs reaches
  only `/api/me`, `/api/auth/logout` and `/api/auth/password`; anything else answers
  `403 password_change_required` (`auth::authenticate`). The gate comes before the second-factor one, so a
  session without a factor cannot enrol a passkey or an authenticator meanwhile (it would outlive the
  change). **Scope.** The password and the sessions are the account's, so the required change and the
  sign-out reach all of the user's companies: a password one company suspects is the password of every
  company. Tokens are per company: the user's API tokens, OAuth and MCP connectors, messenger links,
  plugin grants and call tokens **lose this company for good** (their grants to it are deleted, and a token
  left with no company is deleted, as when a member is revoked), so the change does not bring them back;
  their grants to other companies keep working, since only those companies' owners and admins may judge
  them (each can require the change there too). REST hook subscriptions of a token cut off this company
  go with its grant (their foreign key to `token_company_keys` cascades). While the change is
  pending, no new grant is made: a token, connector, messenger or plugin grant request already past sign-in
  waits for the company row this request locks and is then refused (`403 password_change_required`,
  `integrations::insert_token_tx`). Repeating the request only signs the user out again, and
  each time is in this company's audit log. The change is the ordinary one: the
  current password is proven, and the user's X25519 secret and TOTP secret are re-encrypted under the new
  KEK, so company keys sealed to the user stay readable; other sessions end, and the flag clears in the
  same `UPDATE`. A reset or a recovery clears it as well (the user chose a new password).
- **Length and guessability** (NIST SP 800-63B rev. 4 §3.1.1.2: a minimum length, no composition rules, a
  blocklist instead): 12 to 256 characters, and not `too_common`: fewer than five different characters,
  part of a keyboard, alphabet or digit sequence, a password of the breach corpus (the 100,000 passwords
  the UK NCSC found most often in the Have I Been Pwned data, as a sorted list of 32,000 entries the check can
  match in `backend/assets/passwords/`, about 270 KB in the program, checked offline by binary search), one of the
  most used base words or a breached word of four letters or more (`password`, `qwerty`, `welcome`, `summer`,
  `emirates`, …, and the product's name) with only digits or symbols around it, letters written as digits
  included ("P@ssw0rd2026!", "Summer2024!!"), or containing the name part of the account's email. The same rules
  apply to the password of a full backup's zip parts.
  Checked on registration, change, reset and recovery (`auth::password_rules`, unit tested); the web
  app shows a strength meter as a hint.
- **History.** A new password may not be the current one or one of the four before it
  (`password_reused`), on change, reset and recovery. `password_history` keeps, per replaced password,
  exactly what `users` keeps for the current one: salt, Argon2id parameters and the SHA-256 of the
  HKDF auth key. No password, no KEK and no old encrypted private key are kept, so an old verifier
  unlocks nothing; offline guessing against it costs the same Argon2id as against the current one. The
  check is one Argon2id run per kept verifier. A reset link is spent only once the new password is
  accepted; in a recovery the check runs once the recovery key is proven and before an emailed code is
  spent, so neither path reveals old passwords to someone without those proofs.

## Other controls

- **Brute force:** per-address and per-account rate limits on login, registration, recovery, TOTP, emailed
  codes and password confirmation. Every limit per address counts an IPv6 network of 64 bits, what one home or server
  line has, as one address; the audit log and the session binding keep the full address. Argon2id runs on a bounded blocking pool. Unknown emails still cost one KDF
  run, so timing does not reveal which accounts exist.
- **Re-authentication** (password) for TOTP changes and for issuing a new recovery key.
- **Input validation at the trust boundary:** every write is validated server-side, including TRN, TIN,
  LEI (ISO 7064 MOD 97-10), DUNS, IBAN (MOD 97), emails, phones, dates, decimals and sizes. The client
  repeats the checks only for instant feedback.
- **Uploads:** logos are limited to 512 KiB, the type is sniffed from magic bytes (PNG/JPEG/WebP only;
  SVG is refused), and they are encrypted like any other data. The client re-encodes images through a
  canvas, which also strips metadata.
- **Files from outside: malware scan**. When the operator sets `CLAMD_URL` (a ClamAV daemon,
  `tcp://host:3310` or `unix:/run/clamav/clamd.ctl`), every file that arrives from outside is scanned before
  anything of it is stored (`files::scan`, the clamd `INSTREAM` command): CVs of the careers form and those HR
  adds, invoices from supplier portals, employees' own documents, attachments of the mailbox for bills, and files
  sent through request links (encrypted in the sender's browser, so scanned when a member's visit opens them). A
  hit refuses the file (`422 …: malware`, the mailbox's `refused: ["malware"]`, an upload link's
  `file.request_upload_refused`) and logs the signature's name only. A scanner that does not answer within 30 s
  refuses uploads (`503 scanner_unavailable`) unless `CLAMD_FAIL_OPEN=true` takes them unscanned (logged). It is
  the hosting's service, so it is set by the operator, not in a company's Settings: a company admin could otherwise
  point the server at internal hosts. The active-content check of PDFs stays on either way.
- **Resource limits on what others send.** An MCP request carries at most 20 JSON-RPC messages. A
  response from an endpoint an admin configured is read up to a cap (an e-invoicing provider or a filing integrator
  1 MiB, the bank bridge 16 MiB); one IMAP command of the outreach mailbox collects at most 8 MiB, and UIDs above
  32 bits are ignored. An API token is refused (`403 token_not_allowed`) on any path with a `%` escape, as
  its scope rules read the raw path while the routes see it decoded. Plugin modules: see [Plugins](#plugins).
- **Concurrent account changes:** changing the password, enabling TOTP and adding a passkey write only over
  the account state they read (`409 account_changed` when a reset or recovery came in between); a key
  rotation never re-seals a member key that a reset cleared, a re-grant locks the member's public key, a
  recovery re-opens each company key under the company lock, and removing a member locks the company first,
  so a token the member is creating meanwhile never receives the rotated key.
- **SSRF:** admin-configured e-invoicing endpoints must be public `https` URLs. The outgoing client
  resolves DNS through a filter that drops private, loopback, link-local, CGNAT, multicast and other special
  addresses (IETF protocol assignments 192.0.0.0/24, benchmark networks 198.18.0.0/15, 6to4), so DNS rebinding cannot
  reach internal services. Redirects are disabled.
- **Letters through the operator's server** cannot be used for bulk mail: a company sends at most 200 invitations a
  day, one mailbox gets at most 10 invitation letters a day from all companies together (above that the invitation is
  made and its link shown, without a letter), and letters to customers and applicants stop at 200 an hour per company,
  to suppliers at 200 an hour. The server log names a letter that failed by its place in the code and the kind of failure,
  never the recipient or the mail server's text.
- **Spreadsheets:** a text that a spreadsheet would run as a formula gets a leading `'` in every CSV, made by the server
  or in the browser.
- **HTTP headers:** a strict CSP (the SPA bootstrap script is allowed by SHA-256 hash, computed at
  start-up), `frame-ancestors 'none'`, HSTS, `nosniff`, `Referrer-Policy: no-referrer`, COOP/CORP,
  a restrictive `Permissions-Policy`, and `Cache-Control: no-store` on every API response.
- **The service worker never caches `/api`**: no business data is persisted in the browser.
- **Audit log:** logins, failed logins, suspicious-session revocations, company/profile changes,
  invitations, joins, revocations, re-grants, key rotations, recovery, issued documents, payments and
  e-invoice submissions. Each entry records the actor, IP and time; owners, admins and auditors can read it.
  Whatever posts or changes a posting (documents, payments, purchases, claims, payroll, settlements, cheques, loans,
  leases, assets, stock, marketplaces, the till's sessions, returns, disclosures, imports, deletions and restores)
  writes its entry in its own transaction (`audit_tx`): an entry that cannot be written stops the posting, so none
  stands without its trail (FTA Requirements Document 3.2.3; a source test keeps new code to it). Sign-ins, reads,
  emails and settings that post nothing are logged beside their action, and a failure to log them does not stop it.
- **Integrity chain** (FTA Requirements Document 3.2.4 minimum requirements 4 and 7, 3.2.3; checklist 2.26).
  A company's audit log entries, and every write of its posted documents (issued invoices and credit notes,
  journals, purchases, filed returns: `posting_chain`, an entry with the SHA-256 of the record's plaintext exactly
  as sealed, written by the application in the transaction of the write), are linked when their transaction
  commits: `hash = SHA-256(previous hash ‖ the entry's columns)`, under a per-company advisory lock taken by a
  deferred trigger (migration 0210), so the lock is the last one a transaction takes and concurrent writers make
  one chain in commit order. Each check reads the chains, file references and records from one database
  snapshot. A posting committed during the check appears on the next check. `GET /integrity` (owners, admins, auditors; 30 checks per company an hour, then
  `429 rate_limited`, as the check is heavy) recomputes every link and every hash
  from the rows, opens every posted record with the company key and compares it with its last entry, and names
  the first break: an entry deleted (`missing`), edited (`edited`) or linked elsewhere (`relinked`), a record
  deleted, changed or put back from an older copy (`missing`, `changed`, `unreadable` after a key rotation). Key
  rotation re-encrypts the same plaintext, so it keeps matching; draft invoices are not records of the chain, every
  version of a purchase is, and one purged from the trash (it never reached the books) leaves an entry without
  content saying so. Whoever can write the database could delete the latest entries of a chain or rebuild it from
  scratch, which the chain alone cannot show: its heads therefore go out with every sealed return file
  (`integrity` in the JSON, rows in CSV, notes in XLSX, `<Integrity>` in XML), the FAF summary and the backup
  manifest, and the check finds a head again (`?audit=<seq>:<hash>&postings=<seq>:<hash>`). The chains start
  with migration 0210 (earlier rows stay unlinked); records brought in by an import or a restore join when they
  are next written.
- **Amendment history:** the audit log names records only, so each change to a recorded entry or to tax
  master data also keeps the previous and the new version in `revisions`, sealed with the company key
  like the record itself and re-encrypted on key rotation; the user, time and record id are plaintext,
  as in the audit log. Any member can read it, as they can read the record ([LEDGER.md →
  Amendments](LEDGER.md#amendments)).

## Encryption in transit

With `COOKIE_SECURE=true` (production, the default) the server refuses to start on a plaintext link,
and lists every problem it found:

| Link | Rule |
| --- | --- |
| Browser → server | `PUBLIC_URL` must be `https`, except `localhost`. TLS ends at your reverse proxy; HSTS (2 years, subdomains) and `Secure` cookies keep browsers on https. |
| Server → PostgreSQL | `DATABASE_URL` must use `sslmode=require`, `verify-ca` or `verify-full`, except a unix socket or a loopback address. Use `verify-full` with `sslrootcert=` when the database is on another machine you do not fully control. |
| Server → AI, speech, Stripe | `AI_*_URL` and `STRIPE_API_URL` must be `https`, except loopback (a local gateway or test fake). |
| Server → ASP, filing bridge | `https` only, public addresses only (`ALLOW_INSECURE_ASP` is for development). |
| Server → UAE PASS | Its two `https` hosts only (`stg-id.uaepass.ae`, `id.uaepass.ae`); a local test double only with `ALLOW_INSECURE_ASP`. |
| Server → SMTP | See the email settings: TLS is required. |

Every outgoing HTTP call goes through one function (`AppState::outbound`), which refuses plain `http`
to anything but this machine; the clients require TLS 1.2 or later. The Docker Compose setup runs
PostgreSQL with TLS (a self-signed certificate made on first start, TLS 1.2 minimum, `hostssl` only for
network clients) and connects the app with `sslmode=require`. At start-up the server logs one line
with its security posture: the transport checks, the database link and the data residency mode.

## Data residency

Self-hosting decides where the data is stored: run the server, PostgreSQL and the backups in a UAE
region (for example AWS me-central-1, Azure UAE North, or a UAE data centre) and the stored data stays in
the UAE. Encrypt the database volume and the backups at rest as well (LUKS, or the cloud provider's
KMS-backed disk encryption): business data is already encrypted with company keys, but users' emails and
names, document numbers, statuses and dates are plaintext metadata. IP addresses are kept in plaintext on
purpose, for the security logs.

What can make data leave the country is processing by outside services. With `DATA_RESIDENCY=ae` the
server sends company data only to the hosts listed in `RESIDENCY_ALLOWED_HOSTS` (exact host names, for
example an in-country AI gateway, your ASP and your SMTP server):

- every outgoing call (AI, speech, Stripe, GLEIF, ASP, filing bridge, email, plugins, exchange rates) is checked against the list
  in one place (`Config::residency_check`); a call to any other host fails with `403 residency_blocked`
  before a connection is opened;
- settings refuse such providers when saved (`422`, field error `residency_blocked`), and the web app
  disables them with an explanation and shows a "Data stays in the UAE" badge;
- the browser's own speech recognition and network voices are switched off, because browsers send the
  audio or text to their vendor's cloud. On-device voices still work;
- `GET /api/health` reports the mode and which built-in services are allowed.

Connections that AI assistants open to the MCP server are inbound and are not covered by this list:
whoever connects an assistant decides where that data goes.

## Messenger links (Telegram, WhatsApp)

The assistant can answer in a Telegram or WhatsApp chat ([MESSENGERS.md](MESSENGERS.md)). A bot must
reply when a message arrives, with nobody signed in, so **for a company that opts in, the server can
open the company key on its own while a chat is linked.** This and the autonomous assistant below are
the only exceptions to goal 2.

- **Opt-in per company:** an owner or admin switches it on (AI must already be on) and accepts a consent
  that says so; who, when and the consent version are stored.
- **A link is a token of kind `messenger`:** its own X25519 key pair, the company key sealed to it only
  for that company, exactly like an AI connector grant. Key rotation re-seals it; removing the member,
  switching AI off or switching the messenger assistant off deletes it, and the two switches rotate the
  company key.
- **When the server can open it:** a new link starts with its secret wrapped under HKDF(one-time code,
  link id), and the code is stored only as a hash, so a link nobody has used opens nothing, even with
  `MESSENGER_KEY`. When the member's chat sends the code, the server unwraps the secret and re-wraps it
  under HKDF(`MESSENGER_KEY`, link id); from then until the link is revoked, the database **plus**
  `MESSENGER_KEY` (or control of the running server) opens that company. A database dump alone opens
  nothing. A messenger token can never authenticate an HTTP API request. Unused codes expire after 10
  minutes and are deleted with their token and grant.
- **Replacing `MESSENGER_KEY`** (for example after a leak) revokes every link at start-up (each paired
  link records a fingerprint of the key that wrapped it), and the key of each affected company is rotated
  the next time an owner or admin opens it. Members link their chats again.
- **Linking** needs a one-time code (10 minutes, stored hashed) created by the member in a multi-factor
  session; the token, its grant and the link row are created in one transaction that conflicts with the
  two switches, so switching off revokes every grant, used or not. Chats are stored only as a keyed hash
  of their id; group chats are ignored.
- **Webhooks** are verified before any work (Telegram secret token; WhatsApp HMAC-SHA256 signature with
  the app secret and the configured business number), size-limited, and stored before they are
  acknowledged (encrypted under a key derived from `MESSENGER_KEY`, payload deleted once handled), so a
  database error makes the platform retry and a restart loses nothing. Deliveries of a chat run in order,
  one at a time across instances; one interrupted by a restart is not run again (its actions may be
  done), the chat is told instead. Each link is rate-limited, before any voice note is downloaded.
- **Critical actions** always wait for a Confirm button pressed in the same chat, whatever the company's
  autonomy setting. One whose card is longer than a chat shows (1,000 characters) is confirmed in the app only. Every message re-checks the membership, role and both switches.
- Messages to bots pass through Telegram's or Meta's servers without end-to-end encryption, and with
  `DATA_RESIDENCY=ae` the bots are blocked unless their hosts are explicitly allowed.

## The autonomous assistant (AI outreach)

AI outreach campaigns ([OUTREACH.md](OUTREACH.md)) email and call customers and read their replies with
nobody signed in, so **for a company that opts in, the server can open the company key on its own while
the assistant is on.**

- **Opt-in per company:** an owner or admin switches it on (AI must already be on) and accepts a consent
  that says so; who, when and the consent version are stored, and owners and admins are emailed.
- **A token of kind `agent`:** its own X25519 key pair, the company key sealed to it for that company
  only. Its secret is wrapped under HKDF(`AGENT_KEY`, token id) with a fingerprint of `AGENT_KEY`; the
  database **plus** `AGENT_KEY` (or control of the running server) opens that company, a database dump
  alone opens nothing. An agent token can never authenticate an HTTP API request.
- **Bounded:** it acts with the role of the member who switched it on, capped at accountant; every round
  re-checks the grant, the key fingerprint, the membership and both switches. Removing that member,
  switching AI off or switching the assistant off revokes it; the switches rotate the company key.
- **Replacing `AGENT_KEY`** revokes every grant at start-up and rotates each affected company's key the
  next time an owner or admin opens it.
- Mailbox credentials (IMAP) are sealed with the company key; replies are stored sealed; the audit log
  records that a message went out, never its content.

## Plugins

Plugins ([PLUGINS.md](PLUGINS.md)) are third-party code that runs inside the server, so they are boxed
in by the host, not trusted:

- **Signed packages.** Ed25519 over SHA-256(manifest bytes) ‖ SHA-256(wasm); a broken signature is refused.
  A key on the trusted list (the built-in Fiscenvo key plus `PLUGIN_TRUSTED_KEYS`) makes the publisher
  *verified*. An unverified one needs an owner who ticks "I understand the risks"; `PLUGINS=verified`
  refuses them and `PLUGINS=off` disables plugins. Keys and package hashes on `PLUGIN_REVOKED` neither
  install nor run. An update must carry the installed plugin's publisher key.
- **Consent per permission.** One box per permission and per internet host; required ones must be ticked;
  critical ones (and anything for an unverified publisher) only by an owner. Risky pairs (payroll, bank,
  files or tax data with internet access; critical permissions with background work) are pointed out. An
  update's new permissions wait (`pending`) until an owner or admin accepts them; removed ones end at once.
  Installs, updates asking for more and new grants are audited and emailed to owners and admins.
- **Sandbox.** WebAssembly (Wasmtime through Extism) without WASI: no files, clock, environment or
  sockets. A fresh instance per call and company, 32 MiB of memory, 20 seconds, 1 MiB of output. Extism
  instantiates a module before it starts the clock and the memory limit, so instructions are metered too
  (10^8 for start-up code, 5×10^10 a call), and a module that could run or allocate in that gap is refused
  before it loads: a start function or `_initialize` export, garbage-collected types, more than one memory
  or one above 32 MiB, tables without a maximum or above 100,000 elements ([PLUGINS.md](PLUGINS.md)). One company
  cannot take the processor from the others: at most four calls of its plugins run at a time on a server, a widget has
  two seconds and all widgets together a quarter of the cores, and modules are compiled one at a time, at most 120 an
  hour per company, with a limit on the size and number of their functions.
- **Host functions re-check every call:** the grant as it is now (switched off, revoked or killed takes
  effect at the next call), the permission of the function, and for a member's button that member's role
  (the effective right is the intersection; a cashier's till call reads no payments or files). Reads and
  writes go through the app's own functions, so
  validation, roles and audit apply as for a person. Each critical change from a button needs the member's
  confirmation of that one: the host stops at it (`409 confirmation_required`) with a summary it writes itself
  from the records, a confirmation lets through exactly the change shown, once, on the version shown, and the next one
  stops the run again. From background work they are audited as `plugin.critical`.
- **Internet:** https on port 443 to an exact granted host only (no wildcards, IP addresses or local
  names in manifests), data residency checked, private, loopback and metadata addresses refused when
  dialling, redirects never followed, 20 requests per call, 1 MiB out, 2 MiB in, 15 seconds each. Each
  request is logged to the `security` target with the host and status.
- **Data:** settings, write-only secrets and the plugin's own storage (256 KiB) are sealed with the
  company key and re-encrypted on rotation. What a plugin returns is data: action and widget output is
  reduced to text, https links and small tables, payment and filing answers are validated, and tool
  output given to the AI assistant is wrapped as untrusted data under the plugin's name. A payment plugin
  never records more than is due, and each provider reference once.
- **Background work** (events, schedules, webhooks in) needs `PLUGIN_KEY`: a token of kind `plugin` with
  its own key pair, the company key sealed to it, its secret wrapped under HKDF(`PLUGIN_KEY`, token id)
  with a key fingerprint, as for the autonomous assistant. It does not need AI switched on (granting
  background work is its own consent), acts with the granting member's role capped at accountant, and
  stops when that member leaves. The kill switch, revoking the background permissions or uninstalling
  deletes the grant and rotates the company key; replacing `PLUGIN_KEY` revokes every grant at start-up,
  and their webhook addresses (a new grant gets new ones).
  Queued work holds identifiers only (thin events as webhooks send them); a received webhook body is
  encrypted under HKDF(`PLUGIN_KEY`, job id) and deleted once handled. Webhook addresses carry a secret
  derived from `PLUGIN_KEY`; only its hash is stored.
- **On-demand payment links** (a provider whose sessions expire within minutes): the invoice carries a public
  pay link with a random 128-bit token kept in the encrypted invoice. A click opens the company with that
  plugin's background grant (so such a plugin needs `jobs.background`), checks the token in constant time,
  computes the amount due itself and lets the plugin only call its sites (no `write`, no `notify`).
  Answers are the same `404` for any mismatch; 60 requests an hour per address, 10 new sessions an hour
  per invoice, one click at a time per invoice. Authorised payments are captured only when they pass the
  checks for recording them.
- **Never grantable:** company or member keys, passwords, sessions and tokens, the company's own bank,
  Stripe, SMTP, AI or ASP credentials, the audit log, other companies, users and roles, other plugins and
  the trust list, SQL, files, raw sockets. API tokens never reach `/plugins` endpoints.

## Email, AI and data export

- **Email** (optional, SMTP). System mail goes through the instance server (`SMTP_URL`) and carries only
  dates, roles and links, never business data: registration, verification, password reset,
  invitations, security notices and the tax deadline reminders sent with nobody logged in. Invitation
  and password-reset tokens sit in the link's URL fragment. Reset links expire after 1 hour and work
  once. In production (`COOKIE_SECURE=true`) the server refuses to start with a plaintext `SMTP_URL`
  to a network host: it must be `smtps://` or `smtp://…?tls=required` (a loopback relay is exempt).
  Letters the mail server asks to repeat later wait in memory, never in the database: their links are secrets
  ([OPERATIONS.md](OPERATIONS.md#letters-refused-for-now)).
- **Company mail server.** Owners and admins can set the company's own SMTP server (Settings → Email
  server). Everything sent on behalf of the company while its key is available then goes through it:
  documents to customers, payment reminders, purchase orders, review requests and team notifications.
  - The settings are sealed with the company key (`companies.smtp_enc`, AAD bound to the company id)
    and re-encrypted on key rotation. They are not part of backups or exports.
  - The password is write-only: the API only says whether one is stored, and it is never logged or
    audited. API tokens cannot read or change the settings (session only), and accountants and viewers
    get 403.
  - TLS is mandatory, either STARTTLS required or implicit TLS, with certificate verification against
    the configured host name and TLS 1.2 or later. There is no plaintext option. `ALLOW_INSECURE_SMTP`
    allows plaintext to loopback only, for development and tests.
  - The host is resolved and must be a public address (unless `ALLOW_PRIVATE_SMTP` for on-premises
    servers). This is checked on save and again before every connection, which dials the checked
    address, so DNS rebinding cannot point it at internal services. Only ports 25, 465, 587 and 2525
    are accepted.
  - Errors come back as categories (`smtp_connect_failed`, `smtp_tls_failed`, `smtp_auth_failed`,
    `smtp_rejected`), never as the server's own text. Test messages are rate-limited, and changes are
    audited (`smtp.settings_updated`, `smtp.settings_removed`, `smtp.test_sent`) without secrets.
- **Service accounts in the panel.** Owners and admins set the company's own Twilio account, Telegram
  and WhatsApp bots, OAuth apps for moving, bank bridge and exchange-rate provider in Settings → Services; the operator's
  environment stays the default ([OPERATIONS.md](OPERATIONS.md#set-in-the-panel-vs-set-on-the-server)).
  Secrets are write-only, session only (no API token), audited with identifiers only.
  - Twilio, OAuth apps and the bridge are sealed with the company key (`companies.calls_enc`,
    `migrate_enc`, `bridge_enc`) and re-encrypted on key rotation. Twilio's callbacks arrive with no
    company key: a call on the company's account carries a copy encrypted under a per-call key that only
    Twilio (as the callbacks' HTTP Basic credentials, never in a URL it requests) and the call's sealed
    data hold ([CALLS.md](CALLS.md#operator-account-or-per-company)).
  - Bots must answer webhooks with nobody signed in, so their credentials are wrapped under
    `MESSENGER_KEY` like link secrets (`messenger_bots`): the database alone opens nothing.
  - A bridge URL is dialled only at public https addresses (like ASP endpoints); every host entered is
    checked against data residency.
  - The exchange-rate provider's API key (`companies.fx_enc`, sealed and rotated with the company key) is
    used only in a member's request. Rates it fetched are cached under the company's id, never served to
    another company, and the cache (`fx_rates`) holds no key. Provider errors never log the request URL,
    which can carry the key ([FX-RATES.md](FX-RATES.md#cache)).
- **Password reset by email cannot unlock company data.** The old private key is gone, so every
  membership of that user is paused until an owner or admin uses *Restore access*. Those owners and
  admins get an email telling them to verify the person out of band first: this human check is the
  security boundary. TOTP and passkeys are switched off by a reset, and the new session must enrol a
  new second factor before anything else.
- **Receipt reading runs on the user's device by default.** The open-source OCR engine Tesseract.js
  (WebAssembly in a Web Worker, models served from our own origin) reads the photo. Chrome's built-in
  model (Gemini Nano) structures the result when it is already installed, and a rule-based parser
  handles it otherwise. The photo is uploaded only when the user saves the expense, and the result is
  re-validated by the server. The CSP allows `'wasm-unsafe-eval'`, which permits WebAssembly
  compilation only, not JavaScript `eval`.
- **AI is switched on per company** by an owner or admin, who confirms they take responsibility for it
  (stored with who and when, audited `ai.enabled`). It is off by default, there is no account-wide
  switch, and while it is off no AI feature, AI connector or API token can reach the company
  (`403 ai_disabled`, or 404 for a token). Switching it off revokes every token's grant for the company
  and rotates the company key. Details in [INTEGRATIONS.md](INTEGRATIONS.md#ai-is-switched-on-per-company).
- **AI assistant** (Claude, ChatGPT, Grok, Gemini, Qwen or DeepSeek) then needs a provider chosen by an admin with explicit
  consent, because decrypted content leaves the server:
  - a receipt image or PDF when reading an expense;
  - the figures plus an anonymised document list when reviewing a return (no counterparty names or
    addresses).

  With Gemini the app uses the stateless `generateContent` API, not the Interactions API (which stores
  conversations by default); what Google keeps for abuse monitoring follows the Gemini API terms of the
  company's own Google account and its billing tier. With OpenAI the chat agent uses the Responses API
  with `store: false`: the conversation and the model's encrypted reasoning travel with each request,
  and OpenAI keeps no stored copy of the conversation.
  API keys are stored encrypted with the company key. Every call is audited (`ai.request`). AI output is
  treated as untrusted: every suggested field passes the same validators as manual input, and nothing is
  saved until a person confirms it.
- **Chat agent** uses the same provider and consent. What it reads through its tools (customers,
  invoices, expenses, VAT figures) is sent to the provider, as the chat panel says.
  - It acts with the permissions of the user chatting: viewers get read-only tools. Settings, the team and
    filing on EmaraTax have no tool. Actions that reach outside or are hard to undo (issuing an invoice,
    submitting an e-invoice, deleting a record or a payment, approving a tax return) are critical tools: an admin
    chooses in Settings → AI assistant whether they are not offered, wait for the member's *Confirm* (the
    default) or run at once ([INTEGRATIONS.md](INTEGRATIONS.md#in-app-assistant-critical-actions)).
  - Every tool input goes through the same validation as the HTTP API. Every conversation turn is
    audited (`ai.agent`), and records it creates appear in the normal audit trail.
  - Chats belong to one user (other members, owners included, cannot read them). They are encrypted
    with the company key, re-encrypted on key rotation, and purged 90 days after the last message.
  - Prompt injection: text inside customer names or receipts could try to steer the model. The blast
    radius is what the member's own role and areas allow through the tools offered. With *Prepare only* and
    *Ask before critical actions* that is the write tools (customers, drafts, expenses, recorded payments, payment
    links): a critical action does nothing until the member confirms its card. The app writes the card from the input
    that will run, never from the model's words: the document with its amount and customer, every e-mail address (the
    one on file too, when none was given), the whole text of the letter, the person or supplier, the month, and that a
    paused schedule starts again with what it will send unattended. Those records, addresses and versions are what
    runs. A tool without a card cannot be confirmed. Results of the tools reach the model marked as data. With **Act without
    asking** nobody confirms: such a text could make the assistant issue or submit an invoice, delete records or
    approve a return in that member's name. Every action appears as a card in the chat and in the audit trail.
- **Online payments (Stripe)**: the company's Stripe key is stored encrypted with the company key. A
  restricted key is recommended, with only *Prices: write*, *Payment Links: write* and
  *Checkout Sessions: read* (and *Balance transactions: read* for a Stripe clearing account, whose statement
  is read from Stripe's balance under a lease, once per transaction id, at most every 10 minutes when an
  accountant opens the app; docs/BANK.md "Payment providers"). There are no webhooks, so no inbound endpoint and no webhook secret: the app
  polls Stripe for completed checkout sessions when invoices are opened (at most once a minute per
  invoice). A payment is recorded once per Stripe payment intent. Stripe sees your company name, the invoice
  number and UUID, and the amount; never the customer's details.
- **E-invoice status webhooks** (Flick, A-Cube; [E-INVOICING.md](E-INVOICING.md), "Status webhooks"): an owner's
  optional grant, made like the Stripe pay page's (`einvoice_grants`): a token of kind `plugin` with the company key
  sealed to it, its secret wrapped under HKDF(`PLUGIN_KEY`, token id) with a key fingerprint. The database **plus**
  `PLUGIN_KEY` (or control of the running server) opens that company, as for any background grant.
  - **What the server can then do with nobody signed in:** when the provider's webhook names a document, open the
    company with the granting owner's role capped at accountant, read that document and the e-invoicing settings,
    ask the provider about the document and record its answer (the same check as Refresh, under the document's
    lease). No other code opens this grant.
  - **What it cannot:** believe anything in a webhook but which document (the status is the provider's answer to the
    server's own request); reach a document of another company (the document is looked up in the company of the
    address only); act for an admin's or an API token's decision (only the owner, in a session of their own, grants
    it); survive revoking, another provider or account, a replaced `PLUGIN_KEY`, or the granting owner leaving the
    company or stepping down from owner (the grant is deleted then, with its sealed copy, and the key rotates).
  - **Checks before any work:** the per-company address carries a secret derived from `PLUGIN_KEY` and the grant
    (compared in constant time; unknown, guessed or revoked addresses answer `404`); then Flick's HMAC-SHA256
    signature over the raw body, or A-Cube's shared token (it signs nothing for its UAE service), against the
    secret the owner pasted, which is write-only and encrypted under HKDF(`PLUGIN_KEY`, company id), both compared
    in constant time (`401`); only then is the body parsed. 64 KiB at most, 120 calls a minute per company counted
    only once the address matched (the company id alone cannot use them up), each event
    id taken once (replays are answered and dropped). The worst a forged call with a leaked token can do is make the
    server ask the provider about one of the company's documents again.
  - **Data:** no webhook body is stored. A SHA-256 of the provider's document reference sits next to the sealed
    document (`invoices.einvoice_ref_hash`) so the document can be found without the key; logs carry identifiers
    only. Revoking deletes the token and its sealed copy of the key and rotates the company key; key rotation
    re-seals the copy (the grant stays); backups leave the grant out.
- **VAT group return** (members of a VAT group; [TAX-FILING.md](TAX-FILING.md#vat-groups)): a member's owner's
  optional grant, made the same way (`vat_group_grants`), so the representative's return and FAF can be prepared
  without an owner of that member signed in.
  - **What it opens:** that member's books, read with the granting owner's access capped at accountant, by the code
    that pools the group's return and audit file (`vat_group::participants`) and by nothing else, and only while the
    member's own sealed registration names the same group, representative and members as the representative's.
    Filing the group's return then locks the member's period as filing with an owner signed in does, and approving it
    seals into the member its share of the group's figures (`companies.vat_group_shares_enc`, TAX-FILING.md "Each
    member keeps the group's figures"), as an owner signed in would.
  - **Who uses it:** whoever may prepare VAT returns at the representative, in a browser or with an API token of the
    representative (`read` to see the return and the FAF, `full` to file). That is the consent the owner gives: the
    representative files for the member and is liable with it (Decree-Law Art. 14).
  - **What it cannot:** be made by an admin or an API token (only the owner, in a session of their own); be made by a
    company that is not a member other than the representative (`409 not_vat_group_member`); open another member;
    survive turning it off (the sealed copy deleted, the member's key rotated), the owner leaving, a replaced
    `PLUGIN_KEY` or a restore (backups leave it out).
- **Writes run to their end.** A request that changes something (any method but GET and HEAD) runs in a task of its
  own (`auth::require_session`): a client that disconnects, a closed tab or a proxy's timeout (Cloudflare's 100 s) only
  loses the answer, never stops a write between its steps (a bank line saved as matched before its payment is
  recorded, a payment batch sent before it is settled). A handler that panics, a read included, answers the generic
  `500 internal` (the router's panic layer); what it said goes to the log only. Leases are released on
  every path; dropping one outside a runtime leaves it to expire.
- <a id="answers-kept-for-repeated-requests"></a>**Answers kept for repeated requests.** A write sent with an
  `Idempotency-Key` is done once ([API.md](API.md#repeating-a-request-safely)). For 24 hours (removed by the hourly
  housekeeping) `idempotency_keys` holds:
  - **`id`**: HKDF-SHA256 of the key in the header with the user's id. No user, company, path or IP address is stored.
  - **`request`**: HKDF of the key with the SHA-256 of method, path and body, so a body with a password or an amount
    cannot be guessed from it.
  - **`answer`**: status, headers and body of a successful answer up to 1 MiB (or of a refusal that came after a part of
    the work was saved), which can hold business data or a secret shown
    once (a new API token), encrypted (XChaCha20-Poly1305) under a key derived from the key in the header and the user's id.

  The key is stored nowhere, is taken off the request before a handler runs and is not logged, so a copy of the database
  opens none of it. That rests on a key nobody can guess: the web app's are random UUIDs. Behind a key of the client's own
  (`order-1001`) the answer also needs the exact request to open, but someone with a copy of the database could try keys and
  requests: use random ones where answers matter. Keep `Idempotency-Key` out of your reverse proxy's logs if it logs request
  headers, and the paths `/api/idempotency/…` too: they carry the key of a write whose answer was lost. That route tells the
  user who sent the write whether it was done, never its answer. An answer is given
  only after the full check of the session or token, to a freshly signed request with the same body; the person gets what
  they were already given, also when their role changed since. The rows are in no company backup, and rotating a company
  key does not concern them.
- **Upstream errors** from AI, Stripe, the ASP or the integrator return `424` with the provider's message
  (for example "credit balance is too low"), not `502`, which reverse proxies such as Cloudflare replace
  with their own page.
- **Full backup export** decrypts everything, so it requires an owner or admin and their account password,
  is audited, and is never available to API tokens. The parts are AES-256 zips (WinZip AE-2) under a backup
  password of at least 12 characters that the server does not keep; the manifest carries the SHA-256 of
  every entry and an HMAC keyed by that password, so a damaged or altered part is refused on restore.
  Credentials of connected services are never in a backup ([BACKUP.md](BACKUP.md)).
- **Full backup restore** treats the file as untrusted: anyone who picks the password can sign one. Rows
  land in the restoring company only (every `company_id` is set to it, every row gets a new id, a reference
  to a record outside the backup refuses it with `invalid_record`), people are kept only if the restoring
  member shares a company with them (no probing for accounts), and the resources the file can claim are
  bounded: 256 parts, 64 MiB per entry (no zip bombs), Argon2id at most 256 MiB, run once per check within
  the server's KDF concurrency, and 16 GiB of uploads per member ([BACKUP.md](BACKUP.md#limits)).
- **Trash:** deleted records stay encrypted for 30 days, are re-encrypted on key rotation like live
  data, and are then purged automatically. There is no immediate hard delete, so an attacker with a
  stolen session cannot silently destroy data. Issued invoices can never be deleted.

## Feature modules

None of these gives the server a way to read company data on its own:

- **Passkeys** ([PASSKEYS.md](PASSKEYS.md)).
  - The WebAuthn PRF output unwraps the user's X25519 secret, just as the password does. The server
    never stores the PRF output or the key derived from it.
  - Authenticators without PRF are refused.
  - A password reset deletes passkeys, because they wrap the old key.
- **Email verification.** When SMTP is configured, an unverified account cannot create a company or
  accept an invitation.
- **Group consolidation** ([CONSOLIDATION.md](CONSOLIDATION.md)).
  - A group is sealed with a key derived from its user's own secret; each report opens every member
    company with that user's membership key and needs the Accountant role there.
  - A Corporate Tax Group ([CORPORATE-TAX.md](CORPORATE-TAX.md#tax-groups)) is kept by its companies, each
    record under that company's key, and what an admin of one company sees in its backups follows from that:
    - **The Parent's admins see every member's filed figures, by design.** The Parent files the group's returns
      (CT Law Art. 40(5)) and keeps them as tax records (Art. 56): its record holds every member's lines (revenue,
      accounting income, interest, eliminations, pre-grouping losses and balances), the accounting schedule, and
      every disclosure with its rows, reason and dates. An admin of the Parent only, who is no member of a
      Subsidiary, reads all of that in the Parent's backup.
    - **A Subsidiary's admins see only its own part**: the group's dates, its own ownership, joining day and
      pre-grouping losses, and of each return filed with it its own line, balance and disclosure rows (a
      disclosure correcting only others keeps none of its reason, audit flag, dates or reference). Nothing of the
      Parent's, the group's or another member's figures.
    - Working with the group (computing, marking filed, disclosures) needs the Owner role in every member; tokens
      never reach it.
  - Budgets ([BUDGETS.md](BUDGETS.md)) are company data under the company key, like journals.
- **API tokens and OAuth** ([INTEGRATIONS.md](INTEGRATIONS.md)).
  - A token is a "headless session" with an X25519 key pair of its own; its private key is encrypted
    under a key derived from the token secret, and only a hash of the secret is stored.
  - It never holds the member's key. The key of each company the member granted it (AI must be on
    there) is sealed to its public key, so it cannot open any other company of the member: the
    isolation is cryptographic, not only a permission check.
  - Tokens are limited to their companies and a scope:
    - read: GET only;
    - write: no critical actions;
    - full: what the role allows.
  - Account, team, key and AI-switch endpoints are never reachable with a token.
  - Key rotation re-seals the new key to granted tokens. Removing a member deletes their tokens' grants
    for the company; switching AI off deletes every grant and rotates the key; a password reset or
    recovery deletes the user's tokens.
  - OAuth access-token secrets are kept only under the one-time code until it is exchanged, and PKCE S256
    is required.
  - OAuth access tokens last one hour. A refresh token renews them: it wraps the grant's private key under
    its own secret (only a hash is stored), is bound to its client, works once and is replaced on every use.
    Replaying a used refresh token revokes the whole grant (a same-client retry within 60 seconds is
    only refused). Grants end after a year at most.
  - Tokens are only issued for this server (RFC 8707 `resource` is checked on authorization and token
    requests), so another server's metadata cannot obtain a token here and replay it.
- **MCP.** AI assistants act through the same registry of tools and the same validation, permissions and
  audit as the app. Critical tools need the full scope; in the in-app chat they also need a click on
  Confirm, unless an admin chose "act without asking".
- **Automation** (recurring invoices, reminders, bank rules, automation rules) runs only while a member is
  signed in, or when an API token calls it. There is no background decryption.
- **Custom fields and automation rules** ([CUSTOMIZATION.md](CUSTOMIZATION.md)). Field values are sealed
  inside each record and the definitions as a company setting. A rule acts as the member who last saved
  it: the visiting member's company key opens the records, but the rule's role and access per area are
  its saver's as of each run, so saving a rule never lends it more than its saver has, and a saver who
  loses access stops it. Emails and bell notices go only to members who may see the record's area.
  Plaintext is limited to identifiers (rule trigger, record ids, outcome codes, the keys of changed
  fields while an event waits). Rules never run on their own changes (a chain guard) and are rate-limited
  per company. Share links and the portal show only the fields printed on the document.
- **Share links** ([SALES.md](SALES.md)).
  - The document snapshot is encrypted with a random AES-256-GCM key. That key is stored sealed with the
    company key, so recurring emails and reminders can reuse the link.
  - In plain form the key exists only in the link's `#fragment`, and the public endpoint serves only
    ciphertext.
- **Customer portal** ([PORTAL.md](PORTAL.md)). The same design for a customer's whole account: the
  snapshot and the PDFs are encrypted with the link key, refreshed only while a member's request holds the
  company key. The page also proves it holds the key (a hash of it, never the key) before the server
  serves ciphertext or records a quote answer, so the link id alone, as in access logs, opens nothing.
- **Supplier portal** ([SUPPLIERS.md](SUPPLIERS.md)). The customer portal's design for a supplier's orders,
  bills and remittance advice. What the supplier sends back (an invoice file, the note of an answer) is checked
  and then sealed at once to the link's own X25519 key, whose private key is sealed with the company key: the
  server cannot read it until a member's request moves it into the purchases inbox. The supplier never writes
  the books.
- **Supplier payments** ([SUPPLIERS.md](SUPPLIERS.md#paying-suppliers)). Payees, IBANs and amounts are
  sealed; a batch above the owner's amount needs a second admin or the owner (maker-checker) before its bank
  file exists, replacing a supplier's bank details on file needs an admin, and every step is audited (ids only).
- **Files** ([FILES.md](FILES.md)). Folders, files and every version are sealed with the company key. Their
  public links (a share, a signature request, a document request) follow the portal's design, and what
  arrives through them is encrypted by the visitor's browser with the link key: an uploaded file and a
  signer's typed name stay unreadable to the server until a member's request turns them into files. A
  share can add a password (an Argon2id verifier; 10 tries an hour per address and link, 200 a day per link). An acceptance records
  the IP address and browser in plaintext, as the audit log does, until that member visit seals them into
  the signed copy's evidence. Signatures are simple electronic signatures, never presented as reliable or
  qualified ones.
- **Sealed inbox for incoming e-invoices** ([INBOUND.md](INBOUND.md)).
  - Providers deliver to a secret URL. Each delivery is sealed to an inbox X25519 public key whose
    private key is encrypted with the company key, so the server cannot read deliveries until a member
    opens the inbox.
- **Voice** ([VOICE.md](VOICE.md)).
  - Audio is relayed to the company's provider under the same AI consent, only while AI is switched on
    for the company, and is never stored.
  - Browser speech recognition, used when no key is set, may send audio to the browser vendor. It can be
    switched off per device.
  - The microphone permission is limited to the app's own origin.
- **Point of sale** ([POS.md](POS.md)). Roles are ordered `employee < cashier < viewer < accountant < admin < owner`.
  The cashier role sees no books: the company context refuses it every company route except the app shell
  and the till's (`pos::cashier_route`), and there it reaches only its own sessions and receipts, a catalogue
  without cost and a name/TRN customer search. It can hold no API token or AI connector, receives no
  management pack and gets no practice-view figures. Discounts are capped server-side and prices always come
  from the catalogue. Note that every member, a cashier included, holds the company key: the role is enforced
  by the server, not by cryptography.
  Offline sales wait on the till device encrypted (AES-256-GCM under a non-extractable WebCrypto key per register
  session, shredded at closing; the threat model is in [POS.md](POS.md#offline-sales)); the server re-checks every
  one, and a session takes sales only from the device that opened it. A card is recorded only after the server
  itself asked the terminal plugin (which only an owner can grant `pos.terminal`) that it was approved.
  `Permissions-Policy` allows the camera (barcodes) and WebUSB/Web Serial (receipt printers) for the app's own
  origin only. Barcode frames from the camera are read in the browser and never
  uploaded; the camera permission is limited to the app's own origin.
- **Payroll.** Salary data is visible only to owners and admins, in the API, tools and UI. An accountant or
  a viewer sees the monthly payroll totals in the books only when an owner or admin grants them ("Access
  per area").
- **Projects and time** ([PROJECTS.md](PROJECTS.md)). Project details and time entries are encrypted like
  other records; the plaintext links (project, member, billing invoice, timer start) reveal who logged
  time on which project, not what or how much. Viewers may write only their own time entries.

## Security tests

Two suites guard the controls above on every build; both run in the normal `cargo test` (CI job
"Server") and again with more iterations in the CI job "Security tests". For the sweep `SECURITY_ITERATIONS` is a
multiplier of its sampled loops (default 1, CI 25); for the fuzz tests it is the iteration count per target (never
below the target's default, CI 10,000), so a local run stays within a few minutes.

- **The security sweep** (`backend/tests/security_sweep.rs`, technique modules in `backend/tests/security/`) is
  data-driven over every route. It reads the route list from the source (`.route(…)` calls, as
  `access::route_scope`'s own test does) and classifies each as public, session, company or company + record.
  It then checks, per route and method: no session → `401`; a cookie without the device signature → `401`
  (CSRF); another company's id → `404`, and another company's record ids under one's own company → never that
  company's data, never a server error, its rows bit-for-bit unchanged (IDOR); each role below owner against the
  role ladder above (`403`/`404` where the role ends); one admin restricted per area → `403 area_restricted`;
  API tokens of each scope against the scope table in [INTEGRATIONS.md](INTEGRATIONS.md); hostile query
  parameters; and on every create body the injection matrix (SQL, script, template and format strings, CR/LF,
  path traversal, 100 KB, NUL, RTL override, zero-width, emoji, Arabic, ANSI escapes, invalid UTF-8: stored
  literally or refused with a `4xx`), forged fields (mass assignment), out-of-range numbers and dates (also
  amounts a decimal holds alone but not once added or multiplied: `Decimal::MAX`, the same huge amount on two
  copies of an array element, every amount huge at once; `tests/overflow.rs` sends them to the routes the sweep
  does not seed), and size limits. Public endpoints are probed with guessed ids, tokens and proofs (only the
  documented refusals, the same answer and timing for a real id with a wrong proof), rate limits and single-use
  tokens; rendered PDFs must be inert and email headers immune to CR/LF. The technique modules cover path
  traversal and download names, upload and decompression bombs, CSV/XLSX formula injection, SSRF, open redirects,
  timing-safe comparison, pathological inputs and log injection, each as its own named test.
- **Parser fuzz tests** (`fuzz_*` unit tests) mutate valid samples of every parser of untrusted input.

**Adding a route.** A new `.route(…)` fails `route_inventory` until it is covered: a public route needs an
entry in `PUBLIC` and in `public::CASES` (what a stranger with guessed tokens gets); a path parameter needs a
value in `KEYS`, seeded in `seed` (a real record of that kind, so cross-company checks hit a real row) or listed
in `UNSEEDED` with the reason; a new record kind with a create body belongs in `seed`, which also feeds the
injection, mass assignment and number sweeps. **Adding a parser** of outside input (a file format, a
webhook, an import): add a `fuzz_*` test with valid samples and, where it is reachable over HTTP, a case in
the matching technique module.

### Parser robustness (fuzz tests)

Every parser of untrusted input has a deterministic fuzz test that runs in the normal `cargo test` and
`npm test`: a seeded xorshift generator (no fuzzing dependency), structure-aware mutations of valid samples
(bit flips, truncation, duplication, ~100 KB fields, deep nesting, invalid UTF-8, BOMs, mixed line endings,
format tokens) and named corpora of hostile cases. A parser may refuse anything, but it must not panic, hang
(each input has a time limit), allocate without bound or answer with more than its input warrants. Every
test is named `fuzz_*`; `SECURITY_ITERATIONS=<n>` raises each target's iteration count to `n` (never below
its default), and a failure prints the input and reproduces from the fixed seed.

| Area | Tests (`backend/src/fuzz.rs` unless noted) | Default iterations |
|---|---|---|
| Bank statements: CSV (with random column mappings), MT940, CAMT.053, OFX, QIF | `fuzz_bank_csv`, `fuzz_bank_mt940`, `fuzz_bank_camt053`, `fuzz_bank_ofx`, `fuzz_bank_qif`, `fuzz_bank_extreme_amounts` | 3,000 each |
| CSV edge cases: formula prefixes kept as text and neutralised on export (`=`, `+`, `-`, `@`, tab, CR), mixed delimiters, unterminated quotes, 1 MB lines, BOMs | `fuzz_csv_edge_cases` | corpus |
| Inbound UBL / PINT AE, Tally XML | `fuzz_inbound_ubl`, `fuzz_tally_xml`, `fuzz_tally_extreme_amounts` | 3,000 each |
| XML attacks on UBL, CAMT.053 and Tally: XXE (`file://`, `http://`), parameter entities, billion laughs, quadratic blowup, 200,000-deep nesting, 1 MB attributes, 50,000 attributes behind a quote in a comment, CDATA, namespace look-alikes | `fuzz_xml_attacks` | corpus |
| GS1 barcodes; dates, times, IBAN, TRN, BIC, email, phone, amounts | `fuzz_gs1`, `fuzz_dates_and_identifiers` | 5,000 each |
| PDF active content, file type sniffing, data URLs (receipts, CVs, logos, audio) | `fuzz_pdf_active`, `fuzz_file_sniff`, `fuzz_data_urls` | 3,000 / 2,000 / 3,000 |
| The guard before the PDF reader: brackets in strings, escaped strings, hex strings and comments, object streams behind `#` escapes, a `%obj` comment, `(stream)`, `stream` and a lone CR, uncompressed or with a predictor, a Flate stream that does not inflate, malformed ASCII85 or ASCIIHex before Flate, a 65 MB Flate bomb (also behind ASCIIHex or inside a second Flate), Flate twice, object streams by `/N` and `/First` alone, filters by reference, under `/F` or more than four; no false refusal for `/Fl` in stream data, a signature's `/Filter` or an outline's `/First` | `fuzz_pdf_reader_guard` | corpus |
| Polyglots and type confusion: PDF/ZIP, PDF/HTML, PNG with a script after the image, JPEG with a payload in EXIF, GIFAR, SVG with script, HTML named `.pdf`, `.docm` and `.xlsx`/`.docx` with a VBA project (also behind 1 MiB of padding, a character reference or UTF-16 content types), encrypted PDFs, `/Launch` and `/EmbeddedFile` behind `#` escapes or in compressed object streams (also behind a `%obj` comment, `(stream)` or `endstream`) | `fuzz_file_polyglots` | corpus |
| Full backup: signed manifest, mutated parts on disk | `fuzz_backup_manifest`, `fuzz_backup_parts` | 2,000 / 300 |
| Zip tricks: `../../x`, absolute, `C:\`, NUL and RTL names, symlinks, unlisted entries, a part given twice or from another backup, huge declared sizes, sizes that do not match, 65,535 claimed entries, nested zips, a 64 MiB zip bomb, encrypted entries | `fuzz_zip_attacks` | corpus |
| CRM import bundle, marketplace settlement rows | `fuzz_crm_import_bundle`, `fuzz_marketplace_settlement` | 3,000 each |
| Plugins: manifest, signed `.fpk` package (mutations re-signed so they reach validation), WebAssembly module | `fuzz_plugin_manifest`, `fuzz_plugin_package`, `fuzz_plugin_wasm` | 3,000 / 1,500 / 3,000 |
| Webhooks (Telegram, WhatsApp), call keys, API tokens | `fuzz_webhook_payloads` | 3,000 |
| Passkey authenticator data and COSE keys (CBOR) | `fuzz_passkey_auth_data` (`backend/src/passkeys.rs`) | 3,000 |
| Files we write from stored text: ISO 20022 pain.001 (well-formed, every name round-trips, one transfer per account), bank CSV, XLSX | `fuzz_pain001`, `fuzz_xlsx_writer` | 1,500 / 500 |
| Outreach replies (MIME) and the IMAP client against a hostile server | `fuzz_outreach_mail`, `fuzz_outreach_imap` | 2,000 / 1,500 |
| Central bank exchange-rate pages (CBUAE, ECB) | `fuzz_fx_feeds` | 3,000 |
| Device-bound session proofs (`dbsc+jwt`), and return files and `.seal` texts checked by the server and offline | `fuzz_dbsc_proofs`, `fuzz_return_file_seals` | 3,000 / 2,000 |
| The EmaraTax offline VAT 201 template: the file, and each part the filler reads (sheet, shared strings, styles, workbook, drawing, radio button) inside a valid zip | `fuzz_emaratax_template` | 300 / 80 per part |
| Import endpoints with hostile JSON (bank preview, payroll register, marketplace preview, CRM dry run, Tally upload, inbound upload, EmaraTax template): only `2xx`/`4xx` | `fuzz_api_imports` (`backend/tests/fuzz_api.rs`, needs `DATABASE_URL_TEST`) | 60 per endpoint |
| Web: CSV, XLSX and zip reading (zip bombs capped at 64 MB, encrypted entries skipped), XML attacks, HTML-as-xls tables, CRM files, receipt OCR text, import value normalisers, `safeUrl` | `fuzz_csv_parser`, `fuzz_xlsx_reader`, `fuzz_zip_archive_tricks`, `fuzz_xml_attacks`, `fuzz_html_table_reader`, `fuzz_crm_read_file`, `fuzz_receipt_parser`, `fuzz_import_values`, `fuzz_safe_url` (`web/src/lib/selfcheck.test.ts`) | 300 to 5,000 |

What the tests check and the code enforces:

- **No entity is ever expanded or fetched.** The XML parser (roxmltree) refuses any DTD, so XXE, parameter
  entities and billion laughs end in a parse error; the tests prove it for each XML reader.
- **Archive entry names are never paths.** A full backup is read into memory entry by entry and checked
  against its signed manifest (size, SHA-256); nothing is extracted next to the parts. Office files are
  opened only to check their main part, their content types (read whole, as UTF-8, with references decoded,
  as Office reads them; anything else is refused) and that they carry no VBA project. Zips we write name each
  entry once as unpacked (after paths and trailing dots are made safe, case aside).
- **Outside PDFs are read as a PDF reader tokenises them.** The active-content check and the guard before
  the PDF reader (bundles, signature requests) share one tokenizer: strings, comments and stream data are opaque,
  names are compared with `#xx` decoded, and every `stream` outside stream data that a reader may start data
  at (the line after the keyword, or a reader's fallback to the first `stream` past the dictionary) is checked
  with every name back to the last stream boundary. Filters are applied in their order, each Flate layer and
  ASCIIHex or ASCII85 under one budget; a dictionary with `/N` and `/First` is an object stream even without
  `/Type /ObjStm` (the reader goes by those two). Each dictionary is read from the tokens with its own keys: a
  comment or NUL between a key and its value changes nothing, every value is followed to its end (so a name
  that is a value, `/X /Filter`, is no key), and an unmatched `[` or `<<` hides no later dictionary. The guard refuses nesting past 64 (also brackets a reader
  sent into a comment or a string would see), a Flate stream that does not decode, filters it cannot follow
  (by reference, under `/F`, more than four, Flate after a filter it does not decode), and an object stream
  that is not plain Flate or holds a stream; the active-content check counts such object streams as active.
- **The PDF reader runs in a child process first.** A PDF from outside reaches the reader in the server only
  after the guard and then the same reading in a child (the server program again, with a hidden argument):
  the child reads the PDF, embeds every page into a throwaway document and finishes it, with 1 GiB of address
  space, 20 s of CPU and a 1 MiB stack (less than the server's 2 MiB), and is killed after 20 s. A failure, a
  signal or the timeout refuses the file (a "could not include" page in a bundle, `409 file_type` for a
  signature request), so a page tree that loops or runs thousands deep, which the guard cannot see, stops the
  child and not the server. At most two children run at once: a request with a PDF from outside to check waits
  for its turn before any blocking work starts (so waiting never holds a thread of the blocking pool), at most
  30 s, then gets `409 busy`; one with only images or our own PDFs does not wait. Our own
  invoices in a bundle skip both checks. On Windows (the desktop build) the child puts itself in a Job Object
  of its own with the same limits (1 GiB of memory for the process, 20 s of user CPU time;
  `pdf::windows_limits`): an allocation past the cap fails and ends the child, never the server, and a child
  that cannot set the job up refuses the file without reading it. The Windows build is cross-checked
  (`cargo clippy --target x86_64-pc-windows-gnu`) and the job's figures are unit-tested on every platform; it has
  not been run on Windows.
- **XML attribute cap.** The count of attributes per element skips comments, CDATA and processing
  instructions, so a quote in one (`<!-- Seller's copy -->`) cannot hide an attribute flood from it.
- **Amounts at the edge of `Decimal`.** Bank statements and Tally exports read amounts beyond 10^13 as
  unreadable (as inbound e-invoices already did), so running balances and sums cannot overflow, and
  divisions by a near-zero quantity are checked.
- **XML we write** (PINT AE, pain.001, XLSX) drops the characters XML 1.0 forbids (controls, U+FFFE,
  U+FFFF), and every value in a pain.001 file is escaped, validated or not.
- **Debug builds** compile `rust_decimal` optimised: its parser recurses once per digit, and an amount
  with 100,000 leading zeros would overflow the stack of an unoptimised build (release builds are unaffected).

Not covered: image decoding inside PDF generation (a member's own logo), the API responses of connected
apps (Zoho, QuickBooks, Xero, CRM APIs; authenticated providers) and browser-only code (OCR, the browser's
own decompression).

## Operational guidance

- Run behind a TLS-terminating reverse proxy and set `TRUST_PROXY=true` so the client IP is correct.
- Keep `COOKIE_SECURE=true` in production. WebCrypto requires a secure context: HTTPS, or `localhost`.
  It also turns on the transport checks above.
- Host the server, the database and the backups in the UAE, and encrypt their disks; set
  `DATA_RESIDENCY=ae` when company data must not be processed abroad.
- Back up PostgreSQL normally: backups are already encrypted at the data level. **Without a member's
  password or the recovery key, nobody, including you as the operator, can restore a company's data.**
- Rate limits, the request replay cache and background jobs are shared through PostgreSQL, so several
  instances can run behind a load balancer. See [OPERATIONS.md](OPERATIONS.md) for high availability,
  backups, monitoring and security alerts.

## Known limitations and roadmap

- Metadata listed under [Non-goals](#non-goals-read-this-before-deploying) is plaintext in the
  database; protect it with disk encryption of the database volume and backups.
- Device Bound Session Credentials (DBSC) are off by default (`DBSC=on`) until verified with a real Chrome's
  refreshes; on, they are used where the browser supports them (Chrome on Windows first). The custom request
  signatures stay for every browser.
- A self-hosted operator can modify the server. Choose an operator you trust, or host it yourself.
