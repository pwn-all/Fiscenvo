<!-- Source of the user and auditor manual. Render to PDF with scripts/manual-pdf.mjs. The Arabic manual (docs/manual/ar.md) follows it section by section: change both together. -->

# Fiscenvo user and auditor manual

**About this manual.** This manual explains how to use Fiscenvo for UAE accounting, VAT, Corporate Tax
and e-invoicing. It is written for the people who use the software every day and for the internal and
government auditors who review its records. Each section describes what the software does and how you
do a task, step by step. It meets the Federal Tax Authority (FTA) requirement for "a user manual
(printed and/or web-based)" in section 3.2.1 of the *Requirements Document for Tax Accounting
Software* (2017). Fiscenvo prepares figures; it does not give tax advice. A qualified accountant or tax
adviser must review every return before it is filed.

## Contents

1. [About this manual and the accredited product](#1-about-this-manual-and-the-accredited-product)
2. [Getting started](#2-getting-started)
3. [Roles and access](#3-roles-and-access)
4. [Sales](#4-sales)
5. [Purchases](#5-purchases)
6. [VAT return preparation and approval](#6-vat-return-preparation-and-approval)
7. [Corporate Tax](#7-corporate-tax)
8. [The FTA Audit File (FAF)](#8-the-fta-audit-file-faf)
9. [Audit trail and history](#9-audit-trail-and-history)
10. [Period lock](#10-period-lock)
11. [Backup and restore](#11-backup-and-restore)
12. [Data retention in the UAE](#12-data-retention-in-the-uae)
13. [Security](#13-security)
14. [For auditors](#14-for-auditors)
15. [Appendix: glossary](#appendix-glossary)

---

## 1. About this manual and the accredited product

### Who this manual is for

| Reader | What to read first |
| ------ | ------------------ |
| Business owners and administrators | Sections 2, 3, 6, 10, 11 and 13 |
| Accountants and bookkeepers | Sections 4 to 9 |
| Internal auditors and FTA auditors | Sections 1, 8, 9, 10, 12 and 14 |

This manual opens from the app itself: the account menu (your initials, top right) → **User manual**, in
Arabic when the app is in Arabic. Menu paths are written in bold, for example **Tax → FTA Audit File (FAF)**. They match the English
interface. The interface is also available in Arabic and other languages; the menu structure is the
same in every language.

To jump to any page, settings tab or "New …" action, use the search button next to the house icon (or
press Ctrl+K or `/`); on a phone, type in the search field at the top of the **More** sheet. Only pages
you can open are listed. A window or sheet closes when you tap outside it (on a phone you can also swipe
it down); if you have typed something that is not saved, it asks before discarding it.

### The accredited product

Fiscenvo is open-source software. Anyone can build and change it. For this reason the accredited
product is defined precisely:

- **Accredited:** the vendor's official signed release, and the vendor's hosted service that runs it
  ([HOSTING.md](../HOSTING.md)).
- **Not accredited:** any copy built from the source code by someone else, or changed in any way.
  Fiscenvo calls these copies **community builds**, and says so in the app.

### How to see which build you are using

Open **Settings → Preferences** and look at **About Fiscenvo**. It shows the version (for example
`0.1.0`), **Official build** or **Community build**, the **Commit** the program was built from, the
date it was **Built**, and the **Program SHA-256** (the checksum of the server program that is
running). The same details appear in other places; `GET /api/health` needs no sign-in:

| Where | What it shows |
| ----- | ------------- |
| `GET /api/health` (no sign-in needed) | The `build` object: `version`, `commit`, `built`, `official`, `product` and `binary_sha256` |
| PDF copies (invoices, reports) | The build in the document's Creator metadata |
| The FTA Audit File (FAF) | The `ProductVersion` field, for example `Fiscenvo 0.1.0 (official build 1a2b3c4d5e6f)` |
| Tax return export files and the full backup | The `generator` field |

"Official build" is a label set when the program is built; a label alone is not proof. The proof is the
Program SHA-256: it must match the checksum list published and signed with the official release. On an ARM server the
proof is the signature of the container image.

### Verifying a release

Each official release publishes a list of SHA-256 checksums, signed in the release workflow with a
keyless Sigstore (cosign) signature. The commands to verify a download, and to compare it with a
running server, are in [RELEASES.md](../RELEASES.md). **About Fiscenvo** links to them as **How to
verify a release**.

---

## 2. Getting started

### 2.1 Create your account

1. Open the Fiscenvo address your company uses and choose **Create account**.
2. Enter your **Full name**, **Email** and **Password**, then repeat the password.
3. Choose **Create account**.

Password rules:

| Rule | What Fiscenvo does |
| ---- | ------------------ |
| Length | At least 12 and at most 256 characters. The server refuses anything else. |
| Strength | The form shows a strength indicator (Weak, Good, Strong). The server refuses common passwords (a common word with digits or symbols), repeated or sequential characters (such as `123456789012`) and passwords built from your email address. A passphrase of several words works well. |
| Complexity, history, expiry | No character-class rules: the list of refused passwords replaces them, as NIST SP 800-63B recommends. You cannot reuse your current password or any of the four before it, when you change, reset or recover it. No forced expiry. |
| First sign-in | Nobody else ever sets your password. Invitations do not contain a password, and a reset link lets you choose a new one. So there is no "change your password at first sign-in" step. An owner or admin can still require you to change it at your next sign-in, for example after a suspected compromise ([§3](#changing-or-removing-access)). |
| Storage | The server never stores your password. It stores only a value derived from it with Argon2id. |
| Changing it | **Settings → Security → Change password**. You must enter the current password. Your other sessions are signed out. |
| Guessing | Sign-in attempts are rate-limited per network address and per account. |

### 2.2 Confirm your email address

When the server can send email, Fiscenvo emails you a confirmation link. The link works once and
expires after 48 hours. Until you confirm your address, you can sign in but you cannot create a
company or accept an invitation. If the server has no email configured, this step is skipped.

### 2.3 Set up two-step sign-in (mandatory)

Every account must have a second step at sign-in. You cannot skip it. Until you set it up, Fiscenvo
shows only the **Protect your account** page.

Choose one:

- **Passkey** (recommended): Face ID, Touch ID, Windows Hello or a security key.
  1. Choose **Create a passkey**.
  2. Confirm with your password.
  3. Follow your device's prompt.
- **Authenticator app**: Google Authenticator, Microsoft Authenticator, 1Password or any app that
  shows 6-digit codes.
  1. Choose **Set up an authenticator app**.
  2. Scan the QR code, or type the key into the app.
  3. Enter the 6-digit code the app shows and your password, then choose **Turn on**.

You can add more passkeys later in **Settings → Security**. You cannot remove your last second step:
add another one first.

### 2.4 Create a company

Choose **Add a company**. The wizard has five steps:

1. **Legal identity**: legal name (also in Arabic), legal form, trade licence or other legal ID and
   the issuing authority.
2. **Tax & identifiers**: VAT registration, TRN, Corporate Tax TRN, LEI and D-U-N-S. Each number is
   checked: a TRN must have 15 digits in the FTA format, and an LEI is checked against its check digits
   and, when allowed, against the GLEIF register.
3. **Address & contact**: the address, including the emirate. The emirate decides which VAT return box
   (1a to 1g) your standard-rated sales go to, unless a sale is made by an establishment in another emirate
   (6.2).
4. **Branding & invoicing**: logo, invoice and credit note prefixes (default `INV-` and `CN-`),
   payment terms and bank details. The IBAN is checked. Tick **Show AED amounts with the Dirham sign** to write AED
   amounts with the UAE Dirham sign instead of "AED" in the app and on PDFs (e-invoices keep the code AED).
5. **Review**: check everything and create the company.

At the end, Fiscenvo shows the company **recovery key** once. See 2.7. You become the company's
**owner**.

### 2.5 Set up the tax calendar

Before you prepare returns, open **Settings → Tax & filing** and enter:

| Setting | Where to find it |
| ------- | ---------------- |
| VAT period (monthly, quarterly or annual) | Your VAT registration certificate |
| First day of any VAT period | Your VAT registration certificate. It fixes your FTA "stagger". |
| Assigned first VAT period: last day | Only if the FTA gave you a first period that starts on your registration day: then enter that day as the first day above, and the last day of that first period here. |
| Last day of VAT registration | Only when you deregister: your final VAT period ends that day. |
| VAT periods changed by the FTA | Only if the FTA later gives you another period length, or quarters that end in other months: choose **Add a change** and enter the first day of the new periods and their length. Periods already filed stay as they are. |
| Financial year end month | Your Corporate Tax registration (most companies: December) |
| Email reminders | On by default. Sent to owners, admins and accountants. |
| We refund VAT to tourists under the Tax Refunds for Tourists Scheme | Tick it only if you are registered with the scheme's operator: box 2 of your returns then takes the refunds. |

After the last day of VAT registration your invoices take only **Exempt** or **Out of scope** lines. A sale supplied up to
that day still carries VAT, whenever you invoice it: enter its date of supply. A credit note dated after it can be issued,
but no return takes its VAT back: correct the return of the sale with a voluntary disclosure.

The VAT return is due 28 days after the period ends. The Corporate Tax return is due on the last day
of the 9th month after the financial year ends. If a due date falls on the UAE weekend or an official holiday of
the Federal Government, Fiscenvo moves it to the next business day.

**Official holidays for tax deadlines** (same page) lists the year's holidays Fiscenvo uses. Islamic holidays show
**Expected** until their dates are announced. If a date is announced or moved before Fiscenvo's list is updated, an
owner or admin can add the announced day under **Add an announced holiday**, or mark an expected one **Not a
holiday**; **Undo the correction** goes back to Fiscenvo's list. Your corrections change your company's deadlines
only, and a return already filed keeps its due date. Holidays you set up for attendance do not move tax deadlines.

### 2.6 Invite your team

1. Open **Team** and choose **Invite a member**.
2. Enter the person's **Email** and choose a **Role** (see section 3).
3. Choose **Create invitation**.

Fiscenvo shows an invitation link and, when email is configured, emails it to the person. A company can make
200 invitations a day; one person gets at most 10 invitation emails a day, so send the link yourself if Fiscenvo
does not say it was emailed. The link
works once and expires after 7 days. The person must sign in (or create an account) with the same email
address, confirm the address, set up two-step sign-in, and then accept the invitation.

When Fiscenvo runs on your own computer, only the first account is created freely: everyone after it creates
their account from the invitation link (open the link, then **Create account**). Without one, sign-up says an
invitation is needed.

**Access until a date.** Fill in **Access until** to give someone access for a time only, for example temporary
staff: their access ends after that day (UAE time). Leave it empty to keep it until you revoke it. Until that day has
passed, **Access until** beside the member in **Team** moves it, or lifts it when you empty the date; an auditor's can be
moved, not lifted.

**An auditor.** For your external auditor, or an FTA auditor, tick **Auditor (read-only)** and choose the last day
of their access. An auditor reads every area an accountant reads, the **Audit trail** with its exports and the
**Integrity of the records** check, and changes nothing: every change they try is refused. Each page they open is
recorded in the audit trail (`auditor.read`), so you can see what they looked at. Payroll and HR stay closed unless
you grant payroll totals (section 3). When the date passes, their access ends at their next click or within the hour,
and the company key is replaced the next time an owner or admin opens the company, as when someone is removed.

### 2.7 The recovery key and forgotten passwords

Company data is encrypted with a key that only the company's members hold (see section 13). The
**recovery key** is the only way back to the data if every owner loses their password.

To store it:

1. When **Save your recovery key** appears, choose **Download .txt** or print the key.
2. Keep two copies in separate, locked places. Never send the key by email or chat.
3. Tick **I stored the recovery key in a safe place** and choose **Continue to dashboard**.

An owner can create a new key in **Team → New recovery key**. The old key stops working at once.

If you forget your password:

- **Any member:** choose **Forgot password?** on the sign-in page. The reset link is valid for 1 hour.
  After the reset, your access to each company is paused until an owner or admin chooses **Restore
  access** for you on the **Team** page. They should first confirm it is really you, by phone or in
  person.
- **An owner:** choose **Use a recovery key** instead. Enter the recovery key, a new password and the
  6-digit code Fiscenvo emails to you. Your access to that company is restored at once; other
  companies wait for **Restore access**. When Fiscenvo runs on your own computer without email, open it on that
  computer (`http://localhost:<port>`): the 6-digit code appears in the Fiscenvo window there (and in
  `sign-in-code.txt` in its data folder) instead of an email.

A reset or recovery removes your passkeys and authenticator app. Set up two-step sign-in again.

> Screenshot: the Protect your account page with the Passkey and Authenticator app choices

### 2.8 Theme, codes and suggestions

- **When your session ends** (an hour without use, or another network) while you have something unsaved, the page stays
  and **Sign in to continue** opens over it: sign in, then save. Otherwise you come back to the page you were on. Closing
  a form, going back in the browser or reloading asks first when something in it is not saved.
- **When the connection breaks while you save**, the app says that the server's answer was lost. Press the same button again
  without changing anything: if it was saved already, you get that result and nothing is recorded twice. If you change
  something first, the app asks the server about the first version. Was it saved, your changes are not sent and the app says
  so: close the form, open the saved record and change it there. When you close the form or leave the page, the app finds out
  in the background and tells you if your action went through after all. After reloading the app, look first whether the
  record is there. If the AI provider stops in the middle of a request to the assistant,
  the chat shows what was already done.
- **When two people change one record**, the first one to save is kept. The second one is told **Changed by someone else**:
  nothing of theirs was saved, and what they typed is still in the form. **Load the present version** puts the record as it
  is now into the form, with the other person's change; make yours there and save. **Cancel** leaves the form as typed, to
  copy from it first. This goes for every record with a form: orders, schedules, price lists, projects, bank rules, fixed
  assets, budgets, tasks and the rest. A button that sends, accepts, converts, delivers, receives, bills, cancels or posts
  what the page shows is refused the same way when somebody changed the record after you opened it: look at the present
  version, then press it again. An employee's record is the exception: close it and open it again to
  see the change.
- **Amounts** can be typed as `1500.50`, `1,500.50`, `1500,50` or `1 500,50`; when you leave the field you see how the amount
  was read. In Russian and Spanish `1,500` and `15.000` could mean two amounts, so the app asks you to write them another
  way: `15000`, or `15,0`.
- **Dates.** Saving a document dated more than a year from today asks **Is 27 Dec 2062 right?**, because the document counts
  in the period of its date.
- **Theme.** Fiscenvo follows your device's light or dark setting and switches when the device does. To keep one,
  open the account menu (your initials) and pick **Match device**, light (sun) or dark (moon), or use **Settings →
  Preferences → Theme**. The choice is kept in this browser. Printing always uses the light theme.
- **6-digit codes.** An authenticator or email code goes in six boxes: type it, paste it into any box, or let your
  phone fill it in. The sixth digit sends it (the button stays); after a wrong code the boxes empty for another try.
- **Suggestions** appear in the notification bell, never as strips above the page: adding a passkey after a password
  sign-in (**Add a passkey** or **Not now**) and, for owners and admins, the first-setup steps left (**Continue
  setup** or **Hide**). They count in the bell's number. Only what stops you working stays at the top of the page:
  no connection, and an email address still to confirm.

### 2.9 The dashboard

Every figure on the dashboard is a report's as of today, in AED; press a card to open what is behind it.

- **Bank accounts**: each account in use with its balance, and the total bank balance. Cash floats, money with payment
  providers and what you owe on cards are shown apart. **In the books** appears where the ledger differs from the
  balance: reconcile the lines waiting, or look for a payment the bank has not shown yet. An account in another currency
  is valued at today's rate.
- **Receivable**, **Overdue** and **Receivables by age**: what customers owe, as in Accounting → Reports → Aged
  receivables. **Less credit** is what you owe them: credit notes, overpayments and advances not used yet.
- **To pay**: open supplier bills, how much of them is overdue, and what falls due within 7 days.
- **Revenue**, **Expenses** and **Profit before tax**: the profit and loss, this month to today. The arrow compares with
  the same days of last month. Without access to Accounting you see **Sales** and **Purchases** instead.
- A yellow note says when payroll is left out of your figures. An owner or admin can grant you payroll totals under
  **Team** ([Access per area](#access-per-area)).

---

## 3. Roles and access

Each member of a company has one role. The person who creates the company is the **owner**. The owner
role cannot be given by invitation.

| Task | Owner | Admin | Accountant | Viewer |
| ---- | :---: | :---: | :--------: | :----: |
| Read customers, invoices, expenses, returns, reports and the books (payroll totals: see the notes) | Yes | Yes | Yes | Yes |
| Download VAT return exports (JSON, CSV) | Yes | Yes | Yes | Yes |
| Create and edit customers, quotes, draft invoices and expenses | Yes | Yes | Yes | |
| Issue invoices and credit notes, record payments, send e-invoices | Yes | Yes | Yes | |
| Purchase orders, document inbox, bank import and reconciliation | Yes | Yes | Yes | |
| Journal entries and fixed assets | Yes | Yes | Yes | |
| Move records to the trash and restore them | Yes | Yes | Yes | |
| Prepare returns: adjustments, request review, confirm checklist items | Yes | Yes | Yes | |
| Download the FTA Audit File (FAF) and CSV exports | Yes | Yes | Yes | |
| Approve, reopen, submit and mark returns as filed | Yes | Yes | | |
| Approve or reject expenses | Yes | Yes | | |
| Payroll (employees, pay runs, WPS files) | Yes | Yes | | |
| Everyone's time and attendance: schedules, corrections, leave, timesheet approval | Yes | Yes | | |
| People and recruitment (employee profiles, documents, applicants) | Yes | Yes | | |
| Company settings: profile, e-invoicing, tax and filing, email server, AI, accounting basis, chart of accounts | Yes | Yes | | |
| Read the company audit log | Yes | Yes | | |
| Full backup export | Yes | Yes | | |
| Restore a full backup into a new company | Yes | | | |
| Invite and revoke accountants, viewers, cashiers and employees | Yes | Yes | | |
| Restore a member's access after a password reset | Yes | Yes | | |
| Require a member to change their password at the next sign-in | Yes | Yes | | |
| Invite and revoke admins | Yes | | | |
| Rotate the company key, create a new recovery key | Yes | | | |
| Change a member's role (the last owner cannot step down) | Yes | | | |

Changing a role asks for the owner's password, does not rotate the company key, and tells the other
owners. Revoking a member still rotates the key. After someone becomes an owner, issue a new recovery
key from the Team page.

An accountant with view access to projects can record their own time. They cannot record someone
else's time, and they cannot create a project. A viewer can run a report preview and read a payment
justification. Creating an invoice still needs the sales area in full.

**Review queue** (Compliance → Review): a purchase recorded with an API token or by a member below
accountant waits there for an accountant. Add internal notes (mention a member to give them a task), then
**Mark reviewed**: the queue records who reviewed it and when. If its amounts, accounts, tax, party, dates or way of
payment change afterwards, it waits for review again and keeps its notes. If they changed after you opened it, it is not
marked: load the present version and look at the record again. A note you have not sent stays with its record.

Notes:

- Two restricted roles sit below viewer and see no books: a **cashier** only works the point of sale
  (their own register sessions and receipts), an **employee** only submits their own expense claims and
  records their own time and leave.
- Accountants and viewers never see employees or individual pay. Their books (ledger reports, profit
  and loss, balance sheet, Corporate Tax, the FAF, management packs) leave payroll out unless an owner or
  admin gives them payroll **Totals only** (see "Access per area" below); then their figures equal the
  owner's.
- When expense approvals are on, nobody decides on their own expense except the owner (see 5.4).
- A Tax Group (section 7) needs the owner role in every member company.

### Access per area

An owner or admin can narrow what one member reaches, area by area, without changing their role. The
areas follow the app's menu:

| Area | What it covers |
| ---- | -------------- |
| Sales and customers | Invoices, credit notes, quotes, recurring invoices, customers, items, marketplaces, online payments |
| Purchases and expenses | Expenses, the document inbox, received e-invoices, purchase orders, expense approvals, expense claims |
| Inventory | Stock, locations, counts, transfers, valuation |
| Point of sale | The till, register sessions and receipts |
| AML and compliance cases | The money laundering register of dealers and brokers: its settings, cases and data packs |
| CRM and contracts | Deals, notes, tasks, contracts, calls, AI outreach |
| Projects and time | Projects, time entries, timesheets |
| Files | The company's document store: folders, files and their versions, share, signature and document request links (a folder can narrow it further, 12.5) |
| Bank | Bank accounts, statement import, reconciliation, bank feeds |
| Accounting | Journals, the chart of accounts, fixed assets, budgets, ledger reports |
| Tax returns and filing | VAT, Corporate Tax and Excise returns, tax settings, the VAT report |
| People (HR) | Employee profiles, the org chart, UAE documents and their reminders, onboarding and offboarding, recruitment and the careers page |
| Payroll | Employees, pay runs, WPS files; for an accountant or a viewer, only whether the payroll totals are in their books |
| Time and attendance | Everyone's clocking, leave, timesheets, schedules and the working calendar (owners and admins only; each member's own clock is never restricted) |
| Dashboard and reports | The dashboard, custom reports, management packs |
| Settings and integrations | Company profile, e-invoicing, email server, AI, API tokens, webhooks, plugins, messengers, import and export |
| Team and audit log | The Team page: invitations, revoking, access, the audit log, key rotation (the members' names stay visible in pickers) |

For each area choose one of (the default is the role's own level):

- **Full**: everything the member's role allows there.
- **View only**: they can read it but change nothing, their own entries included (time, expense claims).
- **No access**: the area disappears from their menu, its pages show "No access", and its records are
  left out of the trash, history and notifications.
- **Totals only** (payroll, for an accountant or a viewer): the monthly salary totals are added to their
  books, statements, Corporate Tax and FAF, so these match the owner's. Employees, individual pay, pay
  runs, WPS files and payroll reports stay closed, and Payroll stays out of their menu. With one or two
  employees, the totals can reveal a person's salary. **No access**, the role's default, leaves salaries
  out of their figures.

To change it:

1. Open **Team**.
2. Next to the member, choose **Access**.
3. In the grid, pick a level for each area. The role's own level is marked **Role**; levels above it are
   not offered, except **Totals only** for an accountant's or a viewer's payroll.
4. Choose **Save**. **Back to the role's access** clears every restriction.

Members with a restriction or payroll totals show a **Custom access** badge.

Rules:

- Access is only ever narrowed, never raised above the role. A viewer can be set to **No access** in an
  area, not to **Full**. The one exception is payroll **Totals only**, which only an owner or admin can
  give, to an accountant or a viewer (owners and admins already see payroll). Setting payroll back to
  **No access** takes it away from the next request on.
- Owners always have full access. Only an owner can restrict an admin; an admin can restrict accountants
  and viewers. Nobody can restrict themselves. Cashiers and employees already reach one function only.
- The restriction applies everywhere the member works: in the app, through their API tokens, connected AI
  apps (MCP), messenger links, the assistant and plugins they granted. The assistant is not offered the
  tools of a restricted area.
- Things that span the whole company need every area open (at least view only): the full backup and
  restore, CSV exports, the archive, moving from another app, custom reports and management packs. A
  restricted member receives no management packs by email, and their visits do not run the company's
  automation (recurring invoices, bank rules).
- The dashboard needs Sales and Purchases; the FTA Audit File needs Sales, Purchases and Accounting.
- CRM uses Sales where it touches sales records: making a quote or an invoice from a won deal, and a CRM import
  that adds customers, need **Full** Sales; AI calls and outreach campaigns read the customer's invoices, so they
  need at least **View only** Sales, and sending a payment link needs **Full** Sales.
- The Accounting area shows the books of every area: journals and ledger reports include sales and bank
  postings, and payroll postings for owners, admins (even with Payroll restricted) and members given
  **Totals only**. Restrict Accounting too when an admin must not see those totals.
- A record still shows the name of what it links to in another area, such as the customer of a deal or a
  project. The linked record itself stays closed.
- A change applies from the member's next request and is recorded in the audit log
  (`member.access_changed`, with the member's id and the restricted areas).

### Changing or removing access

1. Open **Team**.
2. Next to the member, choose **Revoke access** and confirm.

The person loses access at once. Fiscenvo then rotates the company key and re-encrypts all data, so an
old copy of their key no longer works. Pending invitations must be sent again.

An owner gives someone a different role: open **Team**, choose **Role** next to the member, pick the new role and choose
**Change role**.

To make a member change their password, for example after a suspected compromise:

1. Open **Team**.
2. Next to the member, choose **Require password change** and confirm.

They are signed out everywhere at once, and the member list shows **Password change pending**. At their
next sign-in (password and second step as usual) they see only **Choose a new password** and **Sign out**
until they change it. Their API tokens and connectors lose access to this company for good (as when a member
is removed); their access to other companies stays. The new password keeps their access to every company. The
password belongs to their account, so the change and the sign-out apply in all their companies. The audit log records `member.password_change_required`. An owner can require it of anyone
except themselves; an admin of accountants, viewers, cashiers and employees.

### API tokens

Programs and AI assistants connect with API tokens. A token acts as you, with your role and your access
per area, only in the companies you choose.

1. Open **Settings → Integrations → API tokens**.
2. Enter a **Name** that says where the token is used.
3. Choose a **Scope**:

   | Scope | What it allows |
   | ----- | -------------- |
   | **Read only** | Look up data. No changes. |
   | **Read and write** | Also create and change customers, drafts, expenses and payments. Nothing irreversible: no issuing, sending, deleting, approving, filing or settings changes. |
   | **Full control** | Everything your role allows, including issuing invoices, sending e-invoices, moving records to the trash and approving returns. |

4. Choose when it **Expires** (30, 90 or 365 days, or never) and choose **Create token**.
5. Copy the token now. It is shown only once.

Tokens can reach only companies where AI is switched on (section 13). A token can never manage the
team, keys, tokens, the AI switch or backups. Every action through a token is in the audit log with
the token's name. To stop a token, choose **Revoke** next to it. Owners and admins see every token
that reaches their company and can cut any of them off.

### Time and attendance

Staff clock in and out on **Time** (`/c/:cid/time`), on a phone or a computer.

1. In **Payroll → Employees** (or **People**), make sure every employee exists. Add their department if you
   want hours by department.
2. In **Time → Setup**:
   - choose how annual leave days are counted (calendar or working days: the Labour Law does not say);
   - check the overtime rates (never below the law's). Work on a rest day or a public holiday that you do not give back as a
     day off is paid the full wage of the day, allowances included, and at least half the basic wage of the day on top;
   - add a work schedule;
   - add the year's UAE public holidays: Islamic ones are suggested for any year with their expected Umm al-Qura
     dates and the Hijri date beside them (confirm or change them when the moon sighting is announced);
   - under **People**, link each employee to the member who clocks in as them (the same link as
     self-service in **People**). Give staff who only clock in and claim expenses the **employee** role.
3. Employees tap **Clock in**, **Start break**, **End break** and **Clock out**. They ask for corrections
   and leave on the same page. An owner or admin decides on **Time → Today**. Keep each break when correcting
   a shift. A supervisor’s correction supersedes the pending request. **Removed shifts** shows the earlier
   punches, corrections and removal reason. Sick leave starts a new service year on the joining anniversary.
4. After the month ends, approve each employee's month in **Time → Timesheets**. For someone who leaves, set the last
   working day on the employee: their last month can be approved from the day after it. The approved month is
   locked. Export it to CSV or Excel.
5. In the payroll run, choose **Add to the run** under "From approved timesheets" to add overtime, unpaid
   days and half-pay sick days to the run. A month already paid counts at its own pay: overtime is added and unpaid days
   are taken back as an amount. If that month's pay is approved or changed later, the run asks you to **Update** the
   figures and review the pay before you approve it. If you record sick leave for days before an approved month, that month's
   sick days may be paid less: the app says so, and the next run proposes the difference.

Rules, legal sources and limits: [ATTENDANCE.md](../ATTENDANCE.md).

### People and recruitment

**People → Employees** keeps each employee's HR profile: job, department, manager, contract, contacts,
documents, onboarding and offboarding steps and the assets given to them. Pay stays in **Payroll**. To let
someone run HR without seeing pay, make them an admin and set their **Payroll** access to **No access**.
Details and legal sources: [PEOPLE.md](../PEOPLE.md).

1. Add an employee in **People** (or hire an applicant): first the person and the job, then the **Pay** step,
   if you may change pay. Choose **Set the pay now** (the basic salary, allowances and, if known, the bank details;
   monthly, in AED, from the joining date), **Later, in Payroll**, or **Not on payroll** for a partner or a
   contractor, who is never in a pay run. HR members without payroll access skip the step: the owners and admins
   who set pay get a notice in the bell. Until the pay and bank details are set in **Payroll → Employees**, the
   employee shows **Pay details missing** (open them and choose **Set the pay**) and a pay run for a month they
   work in is refused, naming them.
2. Open the employee → **Documents** and add the passport, residence visa, Emirates ID, work permit and
   health insurance with their expiry dates and scans. The bell and an email to owners and admins remind
   you 60, 30 and 7 days before each expiry (change the days under **People → Reminders**).
   **People → Documents** lists what expires soon.
3. To give an employee **self-service**, invite them with the **Employee** role (Team), then pick their
   login under **Self-service** in their profile. They see **My profile**, update their contacts and send
   renewed documents, which you accept or refuse under **People → Documents**. They never see anyone else.
4. When someone leaves, set their **Last working day** and use **Onboarding and assets → Offboarding**. The
   **Final settlement** step opens the employee's final settlement in Payroll for that day (see Payroll below).
5. **Certificates** (on the employee, for those who also reach payroll): issue a salary certificate, addressed to a
   bank or an embassy or "to whom it may concern", and answer the certificates employees ask for in **My profile**
   (the employees list and the bell show the requests). Employees also download their salary slips there.
6. **Unemployment insurance**: add each employee's ILOE policy as a document of that kind; **People → Documents**
   lists who has none. Tick **Skilled job** on the profile where MoHRE classifies the job as skilled: the
   **Emiratisation** card on **People → Employees** shows the target for the next deadline (30 June or 31 December),
   the Emiratis who count (registered with the pension fund, paid at least AED 6,000) and the yearly contribution
   for those missing. Set the company's size band, sector and the contribution under **People → Reminders**.
7. **Two people, one record.** If someone else changed the person after you opened them, here or in Payroll, your save is
   refused and nothing of theirs is lost: close the person, open them again and make your change.

### Payroll

**Payroll** (owners and admins) pays employees through the Wage Protection System. Details and legal sources:
[PAYROLL.md](../PAYROLL.md).

1. **Employees**: **New employee** asks for the pay, bank details and, for UAE and GCC nationals, the **Pension**
   fund (GPSSA, Abu Dhabi Pension Fund or the home GCC scheme) with the day first insured. Contributions are worked
   out on each run: the employee's share is deducted, the employer's booked, the government's shown. For GPSSA the pay of
   January counts all year. A share above half the pay is paid by the company and taken back in the next runs. HR details
   stay in **People**. One labour card number or Emirates ID is one current employee: a second record with it is refused, so
   nobody is paid twice; someone hired again after leaving is entered anew, and a month they left and came back in owes the GPSSA
   one contribution, on the record that has pay for it. After an approved final settlement the person's dates
   stay: if they stay or come back, add them as a new employee. When you change the pay, **This pay applies from** asks its first
   day (the month being prepared unless you change it): a month the change falls in is paid by the days of each pay, and a change
   still to come shows in the list. Tick **Not on payroll** for a partner or a contractor. **Pay runs** lists who a run for the
   chosen month would leave out because their pay or bank details are missing; complete them first.
2. **Loans and advances**: record a salary advance or loan with the employee's signed consent. Pay runs suggest
   the instalments; remove one from a run to skip a month. A draft names the instalments due that it does not take.
3. In **Pay runs**, create the month's run and adjust variable pay, unpaid leave and typed deductions.
   Choose **Save changes**, review the saved totals and then **Approve**. If someone else changed the draft,
   reopen it and review the new figures. Deductions above the Labour Law's limits (half the wage in all) and UAE nationals paid below
   AED 6,000 stop the approval; for the minimum wage you can approve anyway with a reason, which is kept. In the month a pension
   or a savings scheme starts, unpaid days need their dates: record them as leave in **Time**, approve the timesheet and add it
   to the run. An unemployment insurance fine you withhold stays owed to the Ministry: categorise its payment to 2500.
   Download the WPS file (kept as downloaded in **Files → Tax archive → Bank files → Payroll**; if your bank or exchange house
   asks for EVP lines, turn on **Add EVP records** in Payroll → Settings first). If an IBAN, routing code or labour card number
   turns out wrong after approval, correct it on the employee and choose **Use the new details** on the run, as long as nothing
   of it is paid or with the bank. If anything else is wrong, choose **Take back the approval** and give the reason: the run is a
   draft again and its entries leave the books. Correct it (a changed pay on the employee, with its first day in this month),
   choose **Make the draft again** and approve. That also takes loans recorded or corrected since; an instalment you changed or
   removed yourself stays as you left it until you put it back. Take back a payment marked by hand first, and a later run or settlement of the
   same people before this one. It is not possible once the bank has the file, the books are closed for the month or the
   Corporate Tax return that covers it is approved. When people joined, left or
   were insured since the draft was made, the approval asks you to make it again; what you typed for the others stays. If your opening balances hold provisions for gratuity, leave or air tickets, the first
   approval takes them over and says so. Download also the **Pension contributions**
   schedule, then mark the run paid, or match the WPS
   transfer on the bank statement to the run in **Bank**. With a bank connection that verifies IBANs, check each
   employee's salary IBAN on their page (**Verify with your bank**); the run, from its draft on, warns about
   employees whose IBAN the bank did not confirm. A WPS transfer settles wages only. Match separate transfers to
   the employee’s expense claims. Use **Mark as paid** on a run with reimbursements only when you paid those too.
   Record salary returns and replacement payments in date order, including a replacement returned by the bank.
4. **Final settlement**: for a leaver, choose the last working day and the reason. Gratuity, unused leave,
   notice pay, the ticket home, overtime of approved timesheets no run took and outstanding loans are worked out; approve and pay it
   within 14 days, or within 10 days of learning of an employee's death (enter that day when it is later than the last one).
   What the leaver owes comes off the gratuity, leave, notice pay and ticket in full, and off the last
   salary and overtime within the limits on deductions from wages; the rest is shown as still owed. A loan or advance
   without the employee's signed consent is not deducted: the settlement names it, so you can get the consent first. Download
   the statement for the employee to sign, and issue the **Experience certificate**. The last month's salary is
   paid once: a settlement never pays days the month's approved run already counted, paid or unpaid. If a draft pay run holds the
   leaver's timesheets, take them out of it first, so that the settlement counts them. If you approve the settlement
   first, recreate any overlapping draft pay run. It will cover only the days left after the settlement, less the unpaid and
   half-pay days among them. If the month's run already paid days after the last working day, the
   settlement takes their pay back as an overpayment deduction. Unpaid days dated by an approved timesheet before
   the last day count before it (the deduction's note says how many). Unpaid days the run cannot date are never
   deducted: those typed on it and, when you lowered a line's unpaid days below its timesheets', those that may have
   fallen after the last day. The settlement shows what more was overpaid if they fell before it; add it as a
   deduction in the draft when they did. If unused leave, the pay, a loan, unpaid days or timesheets changed since you drafted
   the settlement, recreate it. Where a draft pay run has unpaid days of the leaver, approve that run first or take the
   days out of it: they shorten the service the gratuity counts. Approve the last month's timesheet before you create the settlement (from the day after
   the last working day).
   Salary in the settlement carries its share of pension contributions. If the month's run had contributed for days after the
   last one, the settlement takes back what is not owed and returns the employee's share.
   If the person stays, or the last day was wrong, take the approval back: the last working day it set is open again.
5. **WPS calendar**: wages are due on the 1st of the following month. The calendar shows each month's due and
   payment dates, late payments and workers paid below 85% of their wage; a salary the bank returned counts as unpaid
   until you match its replacement. The bell and an email remind you before payday. If you register someone who already worked
   in a month whose run is approved, the calendar and the bell say so, and the next draft offers that wage: choose **Add to
   this run**. If you paid it by hand, also record it as an advance of that day and take it back in the same run. Where a final settlement covers the whole salary period, no regular run is due for that person.
6. **Salary slips**: on an approved run, download each employee's bilingual salary slip, or **Email the salary
   slips** (each employee gets an encrypted link to their own). Employees linked to their record find them in
   **My profile**.
7. **Leave salary and air tickets**: with leave kept in **Time**, each approved run measures the unused leave and
   books the leave salary provision; a contractual air ticket (on the employee) accrues monthly. In a draft run,
   open an employee's line to pay **Leave encashed (days)** or an **Air ticket paid** out of these provisions.
   **Gratuity and provisions** shows them per employee. For a member of DEWS (DIFC) unused leave is worth the annual wage / 260
   for each work day. Leave is provided for from the first month, though it can be taken
   only after six.
8. **Part-time and savings schemes**: on the employee, set the contracted hours a week of a part-time worker
   and the salary paid for them (the gratuity and the days of leave are then the share of a full-timer's, and a day of
   leave paid in cash is worth a thirtieth of the worker's own salary; the full-time week is set in **WPS settings**) or the end-of-service
   scheme (DIFC DEWS or the savings scheme) with its start: runs then book the monthly contribution instead of the
   gratuity provision (5.83% of the basic wage for the first five years of service, then 8.33%: from the fifth anniversary
   day, with DEWS from the day after it, the month split there; in a part month of joining or leaving, a DEWS day counts
   as a year's basic wage / 365). The gratuity earned before the scheme stays due once the whole
   service reaches a year; download it per run as CSV.
9. **Through the bank**: when your bank is connected in **Bank → Bank feeds** and offers it, set it up in
   **Payroll → WPS settings → Through the bank** (the connection, the AED account salaries are paid from, and the
   employer's WPS registration number and Emirates ID at MOHRE). An approved run then shows **Send to the bank**:
   the confirmation says whether it is the bank's **test environment** (no real money) or a **live** bank; tick the
   box and send. The run shows what the bank did (**Check status**; employees the bank did not pay are named). If
   the bank did not answer, **Send again** asks the bank first and sends the same file again only when the bank has
   no record of it some minutes after it was sent; it shows the account and the kind of bank the file first went
   to, and sends nothing if the bank refused that file while you were confirming (look again, then send a new file).
   Likewise **Send to the bank** sends nothing when another member's file for the run went unanswered while you were
   confirming: look again and choose **Send again** for that file.
   A run's file and its checks stay on the run after you change these settings. A run is paid either with its WPS file or through the bank, never both: once you download its WPS file it is
   not sent through the bank (pay it with the file and mark it paid), and a run the bank has offers no WPS file. A
   run restored from a backup counts as downloaded unless the bank already has it. In **WPS**, **Check
   now** shows the ministry's WPS status per month, and **Compare now** lists the workers the ministry has that are
   not employees here, employees it does not list, and different wages.

**Recruitment.** Add positions, then publish the **careers page** (**Recruitment → Careers page and
privacy**) and share its link. Applications arrive encrypted for the company. Move applicants through the
stages, add notes, rate them, schedule interviews (with email invitations), record the offer, then
**Hire** (the employee profile is prefilled) or **Reject** (optionally with a polite email). Rejected
applicants are deleted automatically after the retention period you set (180 days by default), and
**Erase** deletes anyone at once.

---

## 4. Sales

For scheduled WhatsApp reminders and statements, connect your business number under Settings → Services.
Enter approved [template names](../MESSENGERS.md#customer-templates). With the customer's permission,
record consent, date and language beside their phone. Check delivery on their timeline and clear consent
if they withdraw it. The PDF link expires after seven days.

### 4.1 Customers

1. Open **Sales → Customers** and choose **New customer**.
2. Choose the **Customer type**: **Business**, **Government** or **Individual**.
3. Enter the legal name (also in Arabic if you have it), the TRN, the address and contact details. If another customer
   already has the TRN, Fiscenvo asks: save a second one only for a branch that shares it.

Before you move a customer to the trash, the question says how many drafts, open quotes and orders and recurring invoices
use it. Until you restore it or choose another customer, they cannot be issued or invoiced.

Fiscenvo checks every identifier when you save, for example the TRN format, email and phone. A customer of type
**Individual** with no TRN, TIN or Peppol address is a **consumer**. (With 9900000098 as the Peppol
address it is a business not on e-invoicing yet, and its invoices are reported.) Sales to consumers are made on a
simplified tax invoice and are not sent as e-invoices (see 4.4).

Under **E-invoicing** you record whether the customer receives e-invoices: leave the status empty for a
business on Peppol with its TIN; choose **Not on e-invoicing yet** (with its start date: 1 July 2027 for most
businesses, 1 October 2027 for government entities) or **Outside UAE e-invoicing** otherwise. For such a buyer
the e-invoice is only reported to the FTA, so also send it the PDF tax invoice (**Send**). On a saved customer,
**Check on Peppol** asks your e-invoicing provider and sets the status for you. A negative result clears a
start date already reached. Let the app choose reporting addresses. A tourist buying privately can have a
foreign tax number. Choose Business for someone buying as a sole trader. For a buyer abroad, enter its
**Peppol participant ID** if it has one (for example `0088:5790000435951`), else its **tax number abroad**.
**Delivery addresses** are the places you deliver this customer's goods to, offered on its invoices.

Deleting a customer moves it to the trash. Issued invoices are not affected: each one keeps a frozen
copy of the customer's details from the day it was issued.

**Medical products.** Check catalogue suggestions against the Emirates Drug Establishment approval or
import permit. Review items zero-rated under Cabinet Decision 56/2017 and sales from 1 October 2026.
Standalone cosmetics and nutritional supplements normally carry 5% (Cabinet Decision 195/2026).

### 4.1.1 Price lists

**Items → Price lists → New price list** sets trade, wholesale, branch or negotiated prices: a markup or markdown of
the catalogue price in percent (-10 is 10% off) and prices of single items from a quantity (for example AED 9.50
from 10 units, AED 9 from 100), valid between two dates. Choose the list in a customer's form (**Price list**): its
quotes, orders, invoices and recurring invoices take the list's price when you pick an item or change its quantity,
and so does the till (also per register, in **Point of sale → Sessions and settings**; without the network too). You can still change a price by
hand. If the customer's price could not be read, the line says so: press **Try again**, or confirm the price shown when
you save. Issued documents
keep their prices; a list that has expired or is archived falls back to the catalogue. A list in use cannot be
deleted: archive it. Details: [ITEMS.md](../ITEMS.md#price-lists).

### 4.2 Quotes

1. Open **Sales → Quotes** and create a quote like an invoice. Quotes are numbered `QUO-00001` and up.
2. Send it by email, or mark it as sent.
3. Record the customer's answer: accepted or declined.
4. To bill it, convert it. Fiscenvo creates a draft invoice that shows "From quote QUO-…", or, with
   **Convert to sales order**, a draft sales order (section 4.10). If the quote's deal was invoiced already, it asks first.

A quote is never revenue or VAT. Quotes cannot be deleted: decline them instead.

**Proforma.** On a quote or a sales order, **Proforma** downloads it as a *Proforma Invoice* (for an advance, a
letter of credit or customs), and **Send** offers **Send as a proforma invoice**. It states that it is not a tax
invoice and books nothing. **Copy proforma link** under **Customer link** copies a customer link to the proforma (its own
link: the quote's link stays the quote).

### 4.3 Tax invoices

To create and issue an invoice:

1. Open **Sales → Invoices** and choose **New invoice**.
2. Choose the customer, the issue date and, if different, the **date of supply**. The date of supply
   (or the issue date when there is none) decides the VAT period. An invoice with VAT for a date before 1 January 2018,
   when UAE VAT began, cannot be issued.
3. Add lines: description, goods or services, quantity, unit, unit price, discount and VAT category:

   | Category | Meaning |
   | -------- | ------- |
   | Standard 5% | Standard-rated supply |
   | Zero-rated 0% | Zero-rated supply, for example an export |
   | Exempt | Exempt supply; choose the exemption reason |
   | Out of scope | Not a supply for VAT |
   | Reverse charge | Domestic reverse charge (gold, electronic devices, hydrocarbons); needs the customer's TRN |

4. For a foreign currency, Fiscenvo fills in the Central Bank of the UAE's rate for the date of supply. You
   can type another rate (up to 6 decimals); see section 4.8.
5. Save. The draft is checked on every save, and problems are shown next to the field to fix.
6. Choose **Issue** and confirm.

Issuing does three things at once: it assigns the next number, it freezes the seller and buyer details,
and it locks the document. The confirmation says: "Issuing assigns the next number and locks the
document. Corrections then require a credit note."

**Numbering.** Invoices and credit notes have separate number series per company, for example
`INV-00001` and `CN-00001`. A number is given only at issue, and the counter and the issue are saved
together, so there are no gaps. Two documents can never share a number: if a number is already in use
in an ordinary series, Fiscenvo asks you to change the prefix in **Settings → Company**.
`SB-` and `SBCN-` are reserved for self-billing. Those counters automatically skip numbers already
used by imported documents.

**Printed tax invoice.** Choose **Print** or **Download PDF**. The document is bilingual (English and
Arabic) and shows the particulars of a tax invoice (Executive Regulation of the VAT Decree-Law,
Article 59(1)):

| Particular | On the Fiscenvo invoice |
| ---------- | ----------------------- |
| The words "Tax Invoice" | Title "Tax Invoice / فاتورة ضريبية" |
| Supplier name, address and TRN | Seller block |
| Recipient name, address and TRN (if registered) | Bill to block |
| Sequential number | Number |
| Date of issue, and date of supply if different | Date, Date of supply |
| Description, quantity, unit price, VAT rate, discount | Line table |
| Amounts, VAT and total in AED, and the exchange rate | Totals; AED totals and Exchange rate for foreign currency |

Other titles are used where they apply: **Simplified Tax Invoice** for consumers, **Tax Credit Note**
for credit notes, and **Invoice** or **Credit Note** when no line carries VAT. Drafts are marked DRAFT.
For a reverse-charge line, the VAT breakdown says **Reverse charge**. Fiscenvo does not add a separate
sentence that the customer must account for the VAT. If you want that sentence on the invoice, put it
in the invoice notes.

**Sales → Invoices** filters the list by status and by issue date (**From**, **To**). Under it are the total and the
balance of what it shows, one line per currency; drafts are not counted, unless you list drafts only. For what is unpaid
of November, choose **Unpaid** and the dates of the month.

Leaving an invoice, quote, order, purchase order, tax return, supplier or custom report with changes not saved asks
first; closing the browser tab does too.

### 4.4 E-invoicing (PINT AE)

UAE e-invoicing is mandatory from 1 January 2027 for businesses with revenue of AED 50 million or more,
from 1 July 2027 for the others and from 1 October 2027 for government entities. Fiscenvo produces each
invoice and credit note as a PINT AE XML file and hands it to your Accredited Service Provider (ASP).

**Your date.** **Settings → E-invoicing → Your e-invoicing obligations** shows your phase and dates. It
reads your revenue from your books for the financial year that ended by 30 October 2026 (2025 for a calendar
year). If you moved to Fiscenvo later and the books here do not hold that year, enter the revenue from your
financial statements, the year end and where it comes from. Choose **A Government Entity** or **We sell only
to consumers** when that is you. Before selling to a business, review your phase and switch out of
**We sell only to consumers**. If you start early, voluntarily
or in the Ministry's pilot, enter the date: checks and deadlines start then, penalties only from your
mandatory date. Record the day you appointed your provider and the day you onboarded through EmaraTax: the
**Readiness checklist** below shows what is left, and lists customers without a TIN, licence or emirate and
goods without an HS code, which e-invoices need.

**Before your date.** Until your own date above, an invoice needs only what the VAT law asks for: goods can be invoiced without
an HS code, and a customer without its TIN or licence number (a customer registered for VAT still needs its TRN). The readiness
list reminds you of what is missing. From your date on it is required, and it always is for sending an e-invoice.

**Natural persons.** If you are neither VAT registered nor required to register, enter the first eligible
day under the Revenue option after confirming MD 269/2026 is in force. Enter the first day VAT registration
is required or effective as soon as you know it. The exclusion ends that day even if a TRN is pending.
Companies, including one-person LLCs, cannot claim this exclusion. If you also enter a voluntary start date, your
sales from that day are sent as e-invoices, without penalties.

Providers commit to 100 free exchanges and reports per customer per year from signing. Check the MoF
provider list at renewal. Accreditation lasts two years (MD 168/2026 Arts. 9 and 13).

**PINT AE version.** Fiscenvo writes e-invoices under the current PINT AE release (1.0.5) or, for a provider that
still validates the previous one, the legacy release (1.0.4). In **Settings → E-invoicing → PINT AE rules version**,
choose the version your service provider validates (ask it if unsure) and save. Invoices and credit notes you issue
from then on follow it; issued ones keep the version they were issued under, and their XML stays the same. Under the
legacy version:

- services, and goods sold with services, need a **Service accounting code**: enter it on the item (lines copy it) or
  on the invoice line. The readiness checklist lists the services without one;
- a buyer's licence or registration number needs its type even for a buyer abroad: for a company number abroad choose
  **Trade licence** and enter the registry as the authority;
- an exempt discount or charge on the whole document needs its reason code;
- metal scrap under the reverse charge and Taiwan Peppol IDs are not accepted, and a rare line whose amount the old
  validators round differently is refused before issue: change its quantity or price, or switch back to the current
  version.

If your provider refuses an e-invoice because it validates the other version, change the setting and choose
**Correct and resubmit**: the corrected e-invoice follows the version now set.

The dashboard and the bell remind you of the day to appoint your provider (for your phase: AED 50 million or more,
under AED 50 million, or a Government Entity) until you record it, and of your mandatory date. Owners and admins are
also emailed 90, 30 and 7 days before each date, once each, unless the email reminders in **Settings → Tax & filing** are off.

To connect your ASP (owner or admin):

1. Open **Settings → E-invoicing**.
2. Choose the provider: none (download the XML and upload it yourself), the built-in sandbox (for
   training: nothing is sent, and what it accepts still counts as not sent), A-Cube or Flick Network
   (accredited ASPs: enter their account details), or the HTTP bridge to your ASP (enter the address and key).
   Choose **Test connection** after saving.
3. Tick **Send e-invoices as soon as they are issued** to send each e-invoice the moment it is issued, recurring
   and point-of-sale invoices included.
4. Tick **Bring in the e-invoices the provider receives for you** so your suppliers' e-invoices arrive in
   **Purchases → Incoming e-invoices** (5.6).

**Status at once (optional, Flick and A-Cube, owner only).** Without it, the app checks each invoice's status
with the provider by itself while someone has it open. To have the provider's answer applied the moment it
changes, the owner turns on **Apply provider status at once** in **Settings → E-invoicing**. This lets the
server open the company on its own, with your company key sealed for this purpose only: when the provider says
an invoice changed, the server asks the provider about that invoice and records the answer, nothing else. It
needs the server's background key (otherwise the switch says it is not available). Then:

1. Copy the address shown and register it with your provider: in Flick, a webhook subscription for
   *document.completed* and *document.failed*; in A-Cube, an event destination for *invoice.outbound* and
   *credit_note.outbound* with *authType* `header`, *authKey* `X-Auth-Token` and a token you choose.
2. Paste Flick's signing secret (shown once when you create the subscription), or the same A-Cube token, and
   save. Requests without it are refused.

Invoices sent to the provider before you turned it on are covered at once. Turning it off, choosing another
provider or account, or the owner who turned it on leaving the company or no longer being an owner ends it (the
switch then shows it off, for another owner to turn on again); turning it off also replaces the company key. Admins
see the setting and the address but cannot turn it on.

**Registration at A-Cube.** With A-Cube, **Settings → E-invoicing → Check registration** shows how A-Cube has your
company registered: its onboarding status, the legal name and TRN it took from EmaraTax, and the document types it
publishes on Peppol for you. When those details differ from your company profile, it says so: after the FTA confirms
a change of your registered data, check that A-Cube has it too. **Publish on Peppol again** asks A-Cube to publish
your capabilities again.

To send an issued invoice yourself:

1. Open the invoice.
2. In **E-invoice (PINT AE)**, choose **Send e-invoice**. Several at once: in **Invoices**, choose the filter
   **E-invoices to send**, then **Send n e-invoices**.
3. The card shows the provider's answer (submitted, accepted, rejected or failed) and, separately, whether the
   invoice was **delivered to the buyer** and **reported to the FTA**. The app checks again by itself while the
   provider is not finished; **Refresh status** asks now. *Unconfirmed* means that two days after sending, the
   provider has not confirmed that the FTA has the tax data: check with your provider.

If the provider does not answer, the invoice is **queued** and sent again automatically (each attempt is listed
under **Attempts**); the bell shows how many are waiting. If the provider **refuses** an invoice (the bell and an
email to owners and admins tell you), fix the customer's or your company's details in their record, then choose
**Correct and resubmit** on the invoice: the same number, dates and amounts go out again with the corrected
details (you can also fix each line's item name, type, HS code and GTIN, and the references); a customer with a
virtual account is still asked to pay into it. A transmission
that **failed** while its delivery to the buyer or its report to the FTA is still under way waits until the
provider has finished with both: until then it can be neither corrected nor sent again. If the provider still
holds the number with the version sent before, the corrected invoice is marked refused and says so: then use
**Credit and re-issue**. If the buyer already has the e-invoice, choose **Credit and re-issue** instead: a
credit note cancels it and a copy opens as a new draft to correct and issue. The copy keeps the date of supply and its
exchange rate; if that day belongs to an earlier VAT return or the books are closed, the copy counts on its own date and says so
(a summary invoice then becomes an ordinary one that states its period). Issued with the same goods, the copy moves no stock: they left with the first
invoice. If you change an item, quantity, location, batch or serial number, the old goods come back and the new ones leave. If the first invoice was paid,
undo its match in **Bank** and match the same line to the new invoice: it counts on the day the money came, without a second
VAT. The copy of a sales order's invoice bills the order in its place, without moving stock. For invoices that sell a fixed
asset, handle the credit separately and check the asset register before invoicing again. Automatic reissue is unavailable for
those invoices.

**Deadlines.** Each e-invoice must be issued and sent within 14 days of its date of supply (a credit note:
within 14 days of the event it records, which you enter as **Date of the event**; if you are not VAT
registered, or the invoice has only exempt or out-of-scope lines, within 14 business days). The invoice shows its deadline; **Invoices → E-invoices late** and the
bell list those past it, and the e-invoice filters show what is left to do with the penalties at stake (AED 100
each, at most AED 5,000 a month for invoices and as much for credit notes, from your mandatory date; none for an
excluded transaction you sent voluntarily or its credit notes). The VAT return also warns about tax invoices and
credit notes issued more than 14 days late (AED 2,500 each).

**Excluded transactions.** MD 243/2025 Art. 4(1)(a)–(j) as replaced by MD 269/2026 covers board duties
performed personally and qualifying imports through a VAT-registered agent, including related fees.
Record the supporting evidence and confirm Gazette publication by the supply date. Use the goods'
customs value (up to AED 1,000) and clearance date (through 30 June 2027), even on a later fee invoice.
Sales to a member of your own VAT group (1 January 2027 to 31 December 2028, tick **Member of the
same VAT group as us** on the customer), exempt financial services, and the airline and government cases are not
e-invoices: Fiscenvo marks them when you issue them (or choose the reason under **More options → E-invoicing**)
and does not send them. The customer gets the PDF without an XML file. You can still choose **Send voluntarily** on the
invoice; if your TIN or IBAN was missing when you issued it, enter it in the company profile first, and a missing HS code
on the item. When the invoice lacks anything else an e-invoice needs, use **Credit and re-issue** and send the new one. If your company is a member of
a VAT group, tick **We are a member of a VAT group** in the company profile and enter your own Corporate Tax TRN:
your TIN comes from it, not from the group's TRN. Until the group is set up under **Group reports**, a sale to a
customer with the group's TRN is then issued out of scope as a sale inside the group. Resolve mismatched
TRNs before issue. If a rejected invoice's group treatment changes, credit and reissue it. Correcting a
reverse-charge buyer requires the declarations and verification for that buyer. Voluntary sending puts
the deadline on the invoice list and in late reminders after go-live, without penalty exposure.

**When your registered details change** (name, address, licence, TRN, VAT group), report the change to the FTA
in EmaraTax within 20 business days and tell your provider within 5 business days of the FTA confirming it.
**Settings → E-invoicing** lists each change: enter the day the FTA confirmed it and the day you told the
provider (not before the FTA confirmed it). Until then the bell reminds you. If you sell only to consumers you
have no provider to tell: the FTA reminder stays.

Open **E-invoice record** to download the exact XML of each live submission, even a version the provider
refused immediately. **Download XML** at the top gives you the current version. Invoices to consumers are not e-invoices: they have no XML and
are never sent to the ASP, but they are numbered in the same series and counted in the VAT return.
Details: [E-INVOICING.md](../E-INVOICING.md#transmission).

#### Profit margin scheme, disclosed agent and self-billing

- **Profit margin scheme** (second-hand goods, antiques, collectors' items). In the invoice editor tick
  **Profit margin scheme** and confirm the conditions after checking them. Record the goods you buy
  as purchases with the treatment **Goods for the margin scheme**. Link each line to the purchase of
  the goods and any eligible fees. If several lines share a lot, Fiscenvo divides its cost by the
  units sold and calculates VAT when you issue the sale. Record a separate purchase for each lot
  sold on a separate invoice. Without a linked purchase, enter **Purchase price per unit**.
  The buyer sees the total and the margin scheme notice. Fiscenvo books the VAT in box 1. When the
  return page says so, answer **Yes** to the return's profit margin scheme question.
  In **VAT registers**, choose the margin stock book and set the end date. A partial return puts
  the returned quantity back on hand and leaves the rest sold. Price credits reduce the reported
  price and VAT without bringing units back. Only the remaining positive margin can be taxed. After sale,
  keep the original purchases and record corrections as notes. A complete return makes the lot available
  for resale.
- **Disclosed agent.** When you sell in the name and on behalf of someone else (for example as an
  insurance broker), tick **Billing as a disclosed agent** and choose the principal (a customer with a
  TRN). The invoice carries your details and the principal's TRN. The sale is not your revenue and is
  not in your VAT return; the money collected is owed to the principal. Invoice your commission to the
  principal as a normal invoice.
- **Self-billing** (you, the buyer, issue your supplier's tax invoice). First open the supplier under
  **Customers** (or create it from the editor) and enter the **date of the written self-billing
  agreement**; the supplier must have a TRN. Then go to **Invoices → Self-billed → New self-billed
  invoice**. The issued invoice is titled *Tax Invoice raised by buyer*, numbered `SB-…`, and booked at
  once as a purchase with its input VAT. Record payments and allocate costs in **Open the purchase**.
  Its XML and invoice details stay linked. Correct the refused document or issue a self-billed credit note.
- **Self-billed credit notes** (you, the buyer, issue your supplier's tax credit note, under the same
  written agreement). Open the issued self-billed invoice and choose **Create self-billed credit note**.
  Change the lines to the amounts you are crediting, choose the reason as for any credit note (4.5) and
  issue it. It is titled *Tax Credit Note created by buyer*, numbered `SBCN-…`, and booked at once as a
  supplier credit note that lowers your costs and your input VAT (box 9) in the period of its date. If
  the invoice's purchase is still to be paid, the credit is set against it: pay the supplier only the rest
  (a payment batch with that purchase does this for you).
  If you already paid it, the supplier owes you the credit: when the money arrives, open the credit note's
  purchase (**Open the purchase**) and record the refund for the amount received.

- **Deemed supply** (goods or services given away, taken for private use, or held when your VAT registration is
  cancelled). Tick **Deemed supply** in the editor. For goods use cost. For services divide market value by
  (1 + last year's net profit margin, using the sector average if unavailable), then multiply by last year's
  proportion of costs bearing input VAT. Enter this value manually and keep the calculation in Files. Use **The company itself (private use)** when you are the recipient. The invoice is titled
  *Tax Invoice · Deemed Supply*, has no due date, and is only reported to the FTA. Nobody pays it: the app books
  only its VAT (as a cost, or as owner drawings for private use) and puts its value and VAT in box 1.
- **Deliver to.** Under **More options → Deliver to** choose the buyer's address, one of its delivery
  addresses or another address, the recipient and the delivery date. E-commerce sales and exports to a buyer
  with a UAE address cannot be issued without it.
- **Free zone.** When you tick **Free trade zone**, the buyer is the beneficiary by its TRN or TIN. If another
  company ultimately uses what you supply, enter its name and TRN, TIN or registration number as the
  **Free-zone beneficiary**.
- **Payment method.** Choose cheque, bank transfer, cash, card, online payment service, direct debit or banker's
  draft. A self-billed invoice paid by bank transfer uses the IBAN of the supplier's profile (**Purchases →
  Suppliers**, with the same TRN): add it there first.

Details: [E-INVOICING.md](../E-INVOICING.md#profit-margin-scheme).

**Asset classes and reporting.** In **Accounting → Fixed assets**, create a class, select its accounts,
life and depreciation method and choose it on a capital purchase or a new asset. Set the date available for
use. Record monthly units at month end, impairment losses as positive amounts and reversals as negatives.
For partial retirement enter original cost removed without proceeds. Run **Roll-forward** for the period
and compare closing value with cost less accumulated charges. After a full credit you can write off the
returned asset on a later date. A new capital purchase includes the unrecoverable share of residual VAT.

**Leases.** If you report under full IFRS, select it in **Accounting → Settings**. Under **Leases** enter
the term including expected renewals, payment excluding VAT, first payment incentive and annual discount
rate. Check monthly balances and maturities. Select the lease on each rent purchase and check invoice VAT.
Use **Remeasure** for revised terms starting at a later payment period. Keep expensing exempt leases.
A lease entered by mistake can be deleted while no rent purchase is linked to it and neither its start nor any of its
entries is in closed books.

#### Discounts and charges, attachments, several invoices on one credit note

- **A discount or a charge on the whole invoice.** Under the lines choose **Add discount** or **Add charge**:
  an amount or a percentage of the lines, the VAT category and what it is for (for example *Early payment
  discount*, *Freight*, *Municipality fee 7%*). VAT is worked out after it: 5% off AED 1,000 of standard-rated
  goods is 950 with VAT 47.50. Tick **Collected for someone else** on a fee you only collect and pay over, such as
  the Tourism Dirham: it is not your revenue (it waits in account 2050 until you pay it over).
- **Supporting documents.** Under **Supporting documents in the e-invoice** add up to five files you uploaded in
  **Files** (a delivery note, a timesheet, a signed copy: PDF, image, CSV or Excel, 5 MB in all), and tick **Embed
  this invoice's PDF too** if your buyer wants it. They travel inside the e-invoice as they were when you issued it.
- **One credit note for several invoices.** In a credit note, **Also credits** lists the customer's other issued
  invoices: tick those the credit note corrects too. The credit settles the original invoice first, then the others.
  Issue separate credits by establishment emirate and for online sales by delivery emirate. Keep online and other sales separate.
  Keep your sales separate from each principal's sales. Enter only the remaining amounts and quantities.
  A previous credit still counts if you undo its application.
  Bad-debt relief uses the VAT left after these credits.
- **The issue date.** Once e-invoicing is mandatory for you, an e-invoice is dated the day you issue it. If a draft
  carries another date, **Issue** offers **Date it today** (the old date becomes the date of supply, so the VAT
  period does not change) or, for an invoice you issued on paper while the system was down, keeping the date with
  the reason.
- **Batch numbers.** A line sold from one batch shows its batch number in the e-invoice. Tick **E-invoices: one
  line per batch** in **Settings → Company → Branding & invoicing** to split a line of several batches into one line
  per batch.
- **A sale paid at the till** to a business: the e-invoice says it is paid, with nothing left due.
- **Summary and continuous supplies.** A summary tax invoice covers one calendar month (its period cannot cross
  into the next month) and is due 14 days after that month. Enter the date of supply within the covered
  period so VAT falls in that month. Use separate invoices for different tax periods. A later credit or
  debit note retains the summary period for reference and adjusts revenue on the note's own posting date. On a continuous supply (rent, a retainer, a
  maintenance contract) you may state the period it bills, the **Billing frequency** and the **Contract reference**
  and value; a recurring invoice of a continuous supply fills in the period and frequency on each run, and an
  invoice linked to a customer contract in CRM takes its title and value when issued. With **Other** as the
  frequency, say how often in the notes.

#### When your customer issues your invoices (self-billing)

Some customers issue the tax invoices for what you sell them. Open the customer, tick **We have a self-billing
agreement with this customer** and enter the date (and the end, if the agreement has one). When its e-invoice
arrives in **Purchases → Incoming e-invoices** it is marked **Raised by buyer**: choose **Book as a sale**. It
becomes your invoice (or credit note) with the customer's number, in your sales, receivables and VAT return, and is
never sent from Fiscenvo (your customer sends it). Without a recorded agreement it is held for review. A
reverse-charge sale (for example mobile phones or gold to a registered buyer) is booked only once the customer's
declarations and verified registration are on its record, as when you issue one yourself (unless you chose to be
warned in the VAT return instead); metal scrap, declared supply by supply, is then recorded by hand with its
declaration date. Record by hand too a document whose amount due the customer rounded or reduced by a payment it
already made, and one from another member of your VAT group that charges VAT (a supply inside the group is not
subject to VAT; one without VAT is booked like the invoices you issue inside the group). Another member is known by
the group's TRN or its own on the document, also when its customer record has no TRN, and so is its credit note of
an invoice dated in the group, even one booked before the group was set up here. The
dashboard reminds you 30 days before any self-billing agreement ends; on the supplier's side you can also record
the agreement's last day and whether it covers credit notes (**Self-billing agreement**).

Details: [E-INVOICING.md](../E-INVOICING.md#discounts-and-charges-on-the-whole-document).

### 4.4.1 Selling a fixed asset

A sale of equipment, a vehicle or a building you used in the business is a supply with VAT, like any sale.

1. Open the asset in **Accounting → Fixed assets** and choose **Sell on an invoice**. A new invoice opens with one
   line for the asset.
2. Choose the customer, enter the price without VAT and the VAT category (5%, 0%, or exempt for a residential
   building or bare land), and issue it. If your company is not registered for VAT, the category is **Out of scope**.

The VAT is in box 1 (or 4, or 5) of the return. The register disposes of the asset on the invoice's date of supply,
with the price as its proceeds, and books the gain or loss on that date (a van delivered in December and invoiced in
January is December's); the price is not counted as sales. A credit note for the whole invoice brings the asset back
on its date, and its depreciation goes on. In the register itself you record only an asset scrapped or written off,
with no proceeds. A disposal that has a price keeps it.

Selling or returning an asset changes the asset register, so it needs full access to **Accounting**: a member
without it cannot save, issue or credit such an invoice, and the line says so.

### 4.5 Credit notes

To correct or cancel an issued invoice:

1. Open the issued invoice and choose **Create credit note**. Fiscenvo copies the invoice into a draft
   credit note.
2. Change the lines to the amounts you are crediting.
3. Choose the reason:

   | Reason | Meaning |
   | ------ | ------- |
   | A | Supply cancelled |
   | B | Tax treatment changed |
   | C | Consideration changed |
   | D | Goods or services returned |
   | E | Tax charged in error |
   | VD | Volume discount (no original invoice needed) |

4. Issue the credit note.

Fiscenvo takes the original number, date and previous value from the invoice. For a tax invoice
issued elsewhere, enter its value in AED after earlier credits, excluding VAT. The printed note shows
the previous value, the corrected value, the difference and the VAT on that difference.

When you credit an invoice in parts, the last credit note takes exactly the VAT that is left, so its VAT can differ
from 5% by a fils or two and the invoice ends at zero. The note prints it as *VAT rounding difference*. The note that takes
back the last units also takes the net that is left, a fils more or less than their price when the lines were rounded: it
prints the difference as *Rounding of the earlier credit notes*. An allowance you enter on the note yourself stays as it
is, and as much of the invoice is left to credit. A note for more than is left is refused, and the message
says what is left.

When issued, the credit note is applied at once to what is still due on the original invoice. Credit
left over can be used with **Apply to invoice** (another open invoice of the same customer, currency
and exchange rate) or paid back with **Record refund**. Credit notes reduce the VAT return in the
period of their own date, never in the period of the original supply (VAT Decree-Law Art. 63): a credit
note has no date of supply. A credit note for a supply in a period you already filed is therefore issued in
the current period and reduces the current return; the filed return does not change.

**Debit notes.** When the tax on an issued invoice goes up (the price rises, the tax treatment
changes, or too little VAT was charged), open the invoice and choose **Create debit note**. Fiscenvo
copies the invoice into a draft: keep only the increase on its lines, choose the reason (B, C or E
above) and explain it, then issue it. A debit note is the additional tax invoice of VAT Decree-Law
Art. 62(1): it is numbered in the invoice series, prints as **Tax Invoice · Debit Note** with the
original invoice and the reason. Enter the date you identified the increase if earlier than issue.
The increase goes in that period's VAT return.

**Importing from Salesforce** in CRM may ask for your organisation's currency. Check it in
Salesforce, choose it at **Match** and review the count of deals that will use it before importing.

**From a won deal** in CRM, save any changes and open the deal again before creating a quote
or draft invoice. Check the currency and the AED rate for one unit of that currency. The deal lists its quotes and
invoices, also the invoice its quote became; the app asks before it makes a second invoice for the same sale.

### 4.6 Payments

Record payments received before supply as [advances](../SALES-ORDERS.md#deposits-tax-invoices-for-advances)
on the day of receipt. Only the amount received is taxed then. Deduct the advance on the final invoice.
If that invoice has already been issued, correct it before matching an earlier receipt. When a payment
provider reports an earlier charge, the invoice shows the reason it could not be matched. Check the
charge date with the provider before recording the advance.

1. Open an issued invoice and choose **Record payment**.
2. Enter the date, amount, method and reference. The amount cannot be more than what is due: if a colleague has just
   recorded a payment, the form says what is left. A payment with the date, amount and reference of one already recorded is
   asked about first, here and on a bill.
3. Optionally choose **Received into**: a bank account, cash, or **Undeposited funds** for a cheque you have not
   taken to the bank yet. When the deposit appears on the bank statement, the reconciliation suggests the cheques
   together and moves them to the bank on the statement's date; nothing is recorded twice.
4. For an invoice in another currency, the **AED per 1 … when paid** field shows the day's rate. The difference from
   the invoice's rate is booked as an exchange gain or loss; the invoice's VAT does not change.

Accountants, admins and owners can remove a recorded payment. The removal is recorded in the audit log as
`invoice.payment_removed`. Online card payments (Stripe or a payment plugin) are recorded
automatically when the provider reports them paid. Foreign card payments and refunds use the company's
exchange rate provider for the day the money moved. If the rates cannot be reached at that moment, the payment is still
recorded and says that its rate is missing; it is filled in, with the exchange difference, once they answer. Checking a
pending refund cannot send it again.
If a day passes without an answer, an owner or admin can check the provider's dashboard and record the
outcome with a note. Replacing a plugin link can leave the old one payable at the provider. Cancel it
there too. The app keeps checking it for late payments until the provider confirms a final status.

A confirmed card refund can still come back later, for example when the customer's card was closed. The owners and
admins get an email, and the credit note (or the overpaid invoice) shows **Refund returned by the payment provider**.
Make sure the customer was not paid another way, press **Reverse the recorded refund**, then pay the customer.

**Prepare bank response** uses the last settlement on the invoice. Choose a particular payment to
explain that one instead. Check the balance and reference before sending the letter. It identifies
credits, cheques awaiting clearance and reversals separately from cash receipts and refunds.

**Card payments paid out later (Stripe, the till's card terminal).** An owner or admin adds a **Payment provider
balance** account in **Bank → Add account**, chooses the provider, how its fees are taxed (reverse charge for Stripe,
which charges no VAT once it has your TRN) and the date from which its payments are booked there. Payments received
earlier stay where they were. For Stripe, Fiscenvo reads Stripe's balance as that account's statement: each card
payment is matched with its invoice, each fee is booked as a purchase from Stripe, and the payout is offered as a
transfer when it arrives in your bank. Each side can be matched only once. Undo the match on either side
before changing the transfer. A chargeback reopens the invoice it took back (the customer owes it again; a
dispute you win pays it again); if the money never comes back, write the invoice off as a bad debt. To undo a
chargeback whose dispute you won, undo the line of the win first. A chargeback of a payment whose overpayment you
already refunded stays unmatched in the Stripe balance account for you to review.

**Receipt vouchers.** The receipt icon next to a payment downloads its receipt voucher (RV) in English and Arabic:
who paid, the amount in figures and words, how, and the invoices it settled with what is left of each. It gets its
number (RV-00001, RV-00002…) the first time it is printed and keeps it; a credit note's refund gives a payment voucher
(PV). A bill's payment or a purchase paid when bought gives a payment voucher from the purchase. One bank line or one
cheque that paid several invoices is one receipt. The customer portal lists the receipts issued. Only a member who
records payments prints a voucher the first time; viewers and auditors download vouchers already numbered. To correct
a numbered purchase voucher, reverse and replace the purchase or remove and record the payment again.
The corrected voucher receives its own number.

**Total in words.** Under **Settings → Company**, tick **Print the total in words** to print each invoice's, credit
note's, quote's and order's total in English and Arabic below its totals ("… Dirhams and … Fils Only", «فقط … لا
غير»).

### 4.6.1 Cheques and post-dated cheques

**Bank → Cheques** keeps every cheque received and issued, post-dated ones included.

1. Choose **Cheques received** or **Cheques issued**, then **Record a cheque**. Enter the number, the bank, who signed
   it (or who it pays), the amount, the day you received or handed it over and the **date written on it**.
2. Tick the invoices (or bills) it pays and how much of each. The invoice is settled at once; the money reaches the bank
   only when the cheque clears. For rent or instalments, tick **Several cheques**: give the first number, the first date
   and every how many months they fall; each cheque settles its share of the invoice.
   A cheque like one still open (the same number, bank, party and amount) is asked about first.
3. A **security cheque** (a guarantee) settles and posts nothing; choose **Return the cheque** at the end.
4. On or after its date, **Deposit** it. When the bank statement shows it, the reconciliation suggests the cheque by
   its number (a deposit with the number and exact amount is matched on import by itself). Without bank statements,
   **Mark as cleared**.
5. If it bounces (also after you marked it cleared by hand), choose **Bounced** with the bank's reason: the invoice is
   owed again from that day, the cheque keeps its history, and **Replace** records the new cheque, received on that day
   or later. If the bank paid
   only part, choose **Record collection**. After it clears, tick **Show cleared and closed cheques too**, open the
   cheque and record further collections up to the unpaid amount.
   To correct an additional collection, reset its bank line and choose **Undo latest collection**. Work backwards.

The bell reminds you of cheques to deposit or to fund within a week, stale cheques (more than six months after their
date) and bounced ones. Confirm late receipts when prompted. The bank may still honour them.
The summary separates bank balances and monthly maturities by cheque currency.

**Printing cheques.** Add the account's **Cheque book** (first and last leaf numbers). Use a separate range for each book on that bank account. Print a **calibration page** on
plain paper, hold it against a leaf and move each field by the millimetres it is off. An issued cheque recorded from
the book takes the next leaf; **Print** puts the date in its boxes, the payee, the amount in words (English or
Arabic) and figures, crossed "A/C Payee Only". Printing again asks for a reason. Void a spoilt leaf with its reason.
A **supplier payment batch** can pay by cheque: one cheque per supplier, issued when you mark the batch sent.

### 4.7 Recurring invoices

1. Open **Sales → Recurring** and create a schedule from an invoice template.
2. Choose the frequency (weekly, monthly, quarterly or yearly), the interval, the start date and,
   optionally, an end date or a maximum number of runs.
3. Choose whether each invoice is issued automatically, and whether it is emailed automatically.

Each run creates an invoice dated on its run date. Runs happen when a member opens the company (or a
program calls the automation); missed dates are caught up then, and no date is ever billed twice. If the server stopped
before an automatic invoice was issued, the next run issues it and emails it to the recipients the schedule had then, unless you
changed the draft, paused the schedule or switched off its automatic steps: then the schedule asks you to check the draft. If it
stopped after issuing, the schedule asks you to check whether the customer got the invoice.
When you save a schedule, or resume a paused one, that would make several documents for past dates at once, the app
first says how many, for which dates, and whether they are issued and emailed. Make them all, start with the next date,
or cancel (on a paused schedule: resume or cancel; to leave past dates out, move its first date).
Deleting a schedule keeps the invoices it created. When invoices need approval (5.4), an invoice a schedule
issues on its own waits for it too, as one issued by whoever last saved the schedule. Save an older schedule once to make it yours; until then it
waits as an accountant's. A schedule never repeats the customs details of one shipment: an import
invoice excluded from e-invoicing stays a draft until you enter its own clearance.

The **Bills** and **Journals** tabs of the same page repeat supplier bills (5.5) and journal entries: a journal
schedule posts its entry on each date (a monthly accrual: start on a month's last day) and, with **Reverse it on the
1st of the next month**, reverses it then. No journal is posted in closed books, and no bill is booked there or in a
filed VAT period: the schedule pauses and says why. An expected bill, which waits for the supplier's invoice (5.5), is
made in both.

A draft can be edited or moved to the trash. An issued invoice or credit note can never be edited or
deleted, by anyone: every correction is a new document (section 9.3).

### 4.7.1 Subscriptions

Tick **A subscription** on a recurring invoice and name its **Plan** to follow its monthly recurring revenue (MRR,
AED excluding VAT). On the schedule's page:

- **Change plan** sets new prices. Select **Bill or credit the rest of this period** to prorate by day and VAT
  category. An upgrade from AED 1,000 to AED 1,500 on 16 January makes January's scheduled invoice AED 1,258.06
  before VAT. If that invoice already exists, review the separate AED 258.06 draft instead. A downgrade credits
  the issued invoice for that period. If one line goes up and another, on its own account or project, goes down, you
  get an invoice and a credit note: check both drafts in the plan history. While a change waits for the next invoice, the schedule keeps its currency and start.
  Enter changes in date order, up to the next billing period. Without that tick the next invoice bills the new prices
  for its whole period, so the change starts on its day at the latest: enter a later one once that invoice is made. For a backdated change, review any
  later invoices separately.
- **Cancel subscription** stops invoices from the date you enter and keeps the reason. Reload the schedule
  if another editor changed it. Revenue and the customer portal reflect the last service period, including
  when a fixed number of runs ends.

**Recurring → Subscriptions** shows MRR and ARR at each month's end, the active subscriptions and what moved MRR
(new, upgrades, downgrades, churn), and downloads as CSV, Excel or PDF. Customers see their subscriptions in their
portal. Details: [SALES.md](../SALES.md#subscriptions).

> Screenshot: an issued tax invoice with the Record payment, Create credit note and Send e-invoice actions

### 4.8 Exchange rates

VAT law converts an amount in another currency to AED at the rate approved by the Central Bank of the UAE
on the date of supply (Federal Decree-Law 8/2017, Article 69), and the tax invoice shows the rate applied.

- On invoices, quotes, recurring templates, expenses and purchase orders, the exchange-rate field fills in
  the Central Bank's rate for the document's date (the supply date, else the issue date) and shows where it
  is from, for example "CBUAE, 11 Dec 2026". On a weekend, a public holiday or before the day's rates are
  published (around 18:00), it takes the latest earlier publication and says so.
- If the Central Bank's site does not answer, the field stays empty rather than take an older day's rate. Try again a
  few minutes later, or look the rate of that date up on the bank's site and type it: the invoice can be issued with it.
- An invoice or bill the app makes for you (from a quote, an order, a schedule, a purchase order or retention) in a currency
  the Central Bank does not publish keeps the rate you typed there and asks you to check it. A recurring invoice that
  issues automatically then waits as a draft, and a recurring bill as an expected bill; the schedule goes on.
- You can type another rate, for example the rate Customs applied to imported goods. The field then shows
  the Central Bank's rate with a **Use** button and a reminder that VAT needs the Central Bank's rate.
- An issued invoice shows the rate and, when it is the Central Bank's, its publication date. The invoice and
  the expense keep this source in their history.
- A line of a bank account in another currency that you categorise (income, a bank charge, a transfer) is converted
  at the Central Bank's rate of the line's date, like an invoice; the account's own rate is used only when the
  Central Bank published none in the week before.
- Bank accounts in another currency and project figures use the provider an owner or admin chose in
  **Settings → Services → Exchange rates**: the Central Bank (the default), the European Central Bank, or a
  service that needs your own API key (Open Exchange Rates, ExchangeRate-API, Fixer, currencylayer). Tax
  documents always use the Central Bank's rate.
- At the point of sale, **Use today's Central Bank rates** in the till settings fills in each currency's
  rate. Save them each day.
- A payment in another currency is worth the day's rate: the difference from the document's rate is a realised
  exchange gain or loss (account 7300). A credit note at one rate can be applied to an invoice at another; the
  difference is booked the same way.
- At a period end, **Accounting → Settings → Exchange revaluation** restates open invoices, bills, goods received and
  not billed yet, and foreign-currency account balances (with cheques you marked cleared by hand) at the closing rate (the Central Bank's unless you type one). The difference is booked to 7310 and
  reversed the next day. **Accounting → Reports → Exchange differences** shows realised and unrealised differences per
  currency, and the general ledger shows each line's amount in its own currency.
  The closing checklist counts currencies still missing a rate. If a backdated entry adds a
  currency after revaluation, undo the run and run it again before closing the period.

### 4.9 Online store orders (Shopify, WooCommerce)

Sales channel plugins turn paid orders into draft invoices once each and refunds into draft credit notes.
Online orders carry the e-commerce flag. Shopify and WooCommerce bring in the UAE delivery emirate where
available. If destination reporting applies and the emirate is missing (including Amazon orders), review the
draft, enter **Delivery emirate** or a full delivery address, then issue. For marketplace settlements map the
delivery emirate column. Each month’s sales and refunds are grouped by destination.

If a sync stops after creating a draft, run it again with the same installation. Fiscenvo recognizes
the order and refund IDs. Any outstanding review task is retried, even when the store has moved on
to a new page of orders. Keep the installation and its order history when updating the package.

WooCommerce: install the package, name your store's site in the permission dialog, then enter the store URL, a
read-only REST API key and the customer to bill in the plugin's settings
([woocommerce.md](../plugins/woocommerce.md)).

### 4.10 Sales orders, deliveries and deposits

1. Open **Sales → Sales orders** and create an order like an invoice (or convert a quote). Orders are
   numbered `SO-00001` and up. **Confirm** it: the goods not yet delivered are reserved, so items and
   inventory show them as *reserved* next to *available*.
2. **Request deposit** asks for an advance (a percentage, or an amount excluding VAT). Fiscenvo drafts a
   **tax invoice for the advance**: issuing it makes the VAT on the advance due in that period (Federal
   Decree-Law No. 8 of 2017, Art. 25(7)). All the advances of an order together cannot exceed it, and they are in its currency. The amount is held as a customer advance (account 2400) until it is
   deducted.
3. **Deliver** makes a delivery note (`DN-00001`) with what is still to deliver; adjust the quantities, name
   the batches, serial numbers or bins to take if you want (serial-numbered goods must name each unit;
   otherwise batches go first expiry first out, never an expired one) and **Mark delivered**: the goods leave
   stock at that location on that date, a kit as its components. The note shows and prints which batches and
   serial numbers left. Record the **proof of delivery**: who received the goods, when, and a photo or a
   signature drawn on the screen. A delivery note is not a tax invoice.
4. **Invoice delivered** drafts the invoice of the earliest delivery still to bill and the services, less
   the remaining advance. Check it and issue it, then repeat for each later delivery day. Its goods do not leave stock
   again; it names the batches and serial numbers that left, and a credit note for returned goods takes the
   same ones back. An issued invoice keeps the deliveries it billed, also when an earlier one is recorded afterwards.
5. **Credit notes.** What you credit of a service, and goods credited at their price that stay with the customer (a refused
   invoice, a wrong order number), can be billed again: the order shows it as still to invoice, with the deadline. Use
   **Invoice delivered**, **Bill progress** or **Credit and re-issue** on the invoice. Stock does not move, and the new
   invoice is taxed on its own day, as the credit note was. Goods that came back and a lower price you agreed leave the
   order as it is. A discount on the whole credit note counts like one on its lines. An advance the invoice deducted, or retention it left off, stays used or held until you credit it too. An
   invoice of delivered goods and of goods sold directly is credited in two notes (reason C for the delivered goods, A for
   the others) and billed again. Close the order if nothing more will be billed.
6. **Cancel order** ends an order with nothing delivered or invoiced. Its draft invoices are named and go to the trash
   with it: an advance of a cancelled order cannot be issued.

A delivery is a supply for VAT: the tax invoice is due within **14 days** (Art. 67(1); on the day itself for
a consumer's simplified tax invoice). Orders, delivery notes, the notification bell and the report
*Deliveries not invoiced* show the deadline and warn when it has passed. Delivery notes can also be made on
their own (**Sales → Deliveries → New**) and invoiced from there, at the customer's prices of the day the goods left. The reports under **Sales orders → Reports**
list open orders, the backlog and deliveries not invoiced, and download as CSV, Excel or PDF. Details:
[SALES-ORDERS.md](../SALES-ORDERS.md).

#### Progress billing and retention (contracting)

1. On the order (or the quote), tick **Retention**: the percent the customer holds back, an optional cap, the release
   schedule (for example 50% at completion, 50% when the defects-liability period ends) and how VAT is charged:
   **Charged now on the whole amount**, or **Invoiced with VAT when released**. **Advance recovery %** deducts that
   share of each invoice from the advance; left empty, an invoice deducts as much of the advance as it asks for after
   the retention.
2. Confirm the order. **Bill progress** asks how far each line is (cumulative percent) and drafts the invoice for
   what is new since the last certificate, less the advance recovered and the retention. Fill in only the lines
   that changed. Check the preview, which rounds the ordered quantity to four decimal places. The certificates add up
   to the contract to the fils: a later one can be a fils less than its quantity at the price. The invoice prints a
   progress certificate block (contract value, certified to date, previously certified, this certificate). Issuing holds no
   more than what is left of the retention's cap then, so check the amount to pay on the issued invoice.
3. **Add variation** adds an approved variation's lines to the confirmed order. Past the customer's credit limit it needs
   an owner's or admin's reason, as confirming the order does.
4. On the invoice, the **Retention** card shows what is withheld and held. **Release** makes retention charged with
   VAT due from that day (no VAT again; with a later date, the customer is asked for it from then, and a payment dated from then may settle it); for retention invoiced when released, **Invoice the release** drafts its tax
   invoice with VAT. **Write off** books what will never be paid as a bad debt.

Retention not invoiced must be invoiced with VAT when it falls due, is paid, or at the latest a year after the work
(Decree-Law Art. 26). After the last day of your VAT registration it is invoiced without VAT, and the VAT due on it belongs
to your final return: a check of that return lists retention still held. **Retention report** (on the order and the
invoice) lists what is held by age; retention whose release is still a draft stays in it, marked **Being invoiced**, until
you issue the release. The dashboard
reminds you of releases due and of VAT falling due within 30 days. A subcontractor's bill can hold retention back too:
**Retention → Hold back** on the bill, **Release** when the work is accepted (5.8). Statements and the aged
receivables show retention charged with VAT only once released (until then a *Retention* line takes it off the
balance). To credit such an invoice, release its retention first. Details:
[SALES-ORDERS.md](../SALES-ORDERS.md#retention).

### 4.11 Custom fields and automation rules

Practice templates add missing fields and keep the destination company's own definitions.
If someone else changes this list while you edit it, reload **Settings → Customize** and
apply your change to the new list.

Owners and admins tailor records and routine follow-ups in **Settings → Customize** (details:
[CUSTOMIZATION.md](../CUSTOMIZATION.md)).

- **Custom fields** add your own fields to customers, items, invoices/quotes/credit notes/sales orders,
  delivery notes, expenses/purchase orders, supplier profiles, projects, CRM deals, employees (shown in both
  Payroll and People) and files: text, number, date, yes/no, a choice list,
  multiple choice, a link to another record or a team member, an email or a web address. Each has an
  English and an Arabic label, may be required, may have a default and a help text, and on customers and sales
  documents may show as a column (and filter) in the list. The fields appear in the forms and on each record's page, in the CSV
  exports and imports (columns `cf_<key>`), in the report builder and to the API and the assistant. Their
  values are encrypted with the rest of the record and come back with a full backup.
- A sales or delivery field marked **Print on the document** appears with the document facts on the PDF (sales
  orders and delivery notes too); an item field
  so marked appears under the line of issued invoices and travels in the e-invoice as an item attribute.
  What an issued invoice printed is frozen; its other fields can still be changed on its page.
- **Automation rules** follow "when … and … then …": pick the record and the event (created, changed, a
  field changed, issued, paid, overdue by some days, quote accepted, sales order confirmed, goods delivered,
  a delivery's invoice deadline near, expense submitted or approved, purchase order acknowledged by the
  supplier, supplier payment batch approved or sent, deal or applicant stage changed, below reorder point, a
  batch expiring, an employee document expiring, leave requested or approved, timesheet approved, a document
  request fulfilled, every day or week), optional conditions on its fields, and up to ten
  actions: email the customer or team members, notify members in the bell, create a task, set a field,
  add a tag, assign an owner, call a webhook. **Try it on a record** shows what the rule would do without
  doing it, and the run log lists every run with its result.
- Rules run each time a member opens the company (or a scheduler calls the automation endpoint), with the
  access of the person who last saved them: if that person leaves or loses access, the rule stops. A rule
  never runs on a change it made itself, and a company runs at most 100 rules an hour. There is no
  scripting language. Emails, bell notices and tasks reach only members who may see the record (a delivery note
  also needs inventory, an employee People, a file its folder), and nobody else sees such a task in the lists.

### 4.12 Getting paid: statements, ageing, credit limits and reminders

Details: [STATEMENTS.md](../STATEMENTS.md) and [SALES.md](../SALES.md#payment-reminders).

- **Statement of account.** A customer's page has a **Statement of account** tab: the activity of a period (the
  balance brought forward, every invoice, credit note, payment, refund and write-off with a running balance, the
  closing balance) or the documents still open on a day, per currency, with their ageing. An invoice supplied before
  it was issued counts from its date of supply, as the books do, and shows the date printed on it. Download it as PDF (English
  and Arabic), Excel or CSV, or **Email statement** with the PDF attached. A supplier's page shows its statement too
  (bills, credit notes, advances and payments), to compare with the statement the supplier sends.
- **Sending many.** **Customers → Send statements** emails each chosen customer (with a balance, with overdue invoices,
  or every one with activity) its own statement; those without an email address are listed. Under **Settings →
  Payments → Monthly statements** (also on **Sales → Recurring invoices**) the last month's statement goes to the
  customers you choose on a day of each month, once each.
- **Ageing.** **Accounting → Reports → Aged receivables / Aged payables** shows what is open on any day by due date or
  document date, in the buckets you type (30,60,90), per customer or supplier and currency with AED totals. Click a
  figure to list its documents. The line under the table compares the total with the receivables (1100) or payables
  (2000) account, with goods received but not billed and an exchange revaluation of that day shown apart; a difference
  left points to opening balances or journals on the account itself.
- **Credit limits.** An owner or admin edits a customer to set a **credit limit** (AED) or put it **on credit hold**.
  Under **Settings → Payments → Credit control** choose **Warn** (the invoice is issued and keeps the warning) or
  **Refuse** (it is refused); confirmed sales orders not invoiced yet can count too. An invoice counts as soon as it is
issued, even dated ahead; credit notes and payments lower what is owed from their own dates. An owner or admin may still issue or
  confirm with a reason, which stays on the document. A sale paid at the till is never held back. A recurring invoice
  held back this way stays a draft and the owners are told.
- **Payment reminders.** Set up to six levels, before or after the due date (for example 3 days before, 7 and 30 days
  after), each with its own English and Arabic message; a level may attach the statement or put the customer on credit
  hold. A customer gets one email listing every invoice due. Pause reminders for a customer (edit it) or for one
  invoice (**Pause the reminders** on the invoice), for example during a dispute. Statements, reminders and WhatsApp
  sends appear on the customer's timeline.
- **WhatsApp.** **WhatsApp** next to **Send by email** (and on the portal card) opens WhatsApp with the customer's mobile
  number and a short English and Arabic message with the document's link and the amount due.
- **Direct debits.** Where your bank connection offers them, an owner or admin switches them on in **Settings → Payments
  → Direct debits** and picks the account collections go into ([DIRECT-DEBITS.md](../DIRECT-DEBITS.md)). With a
  customer's signed mandate, **Register a mandate** on its **Statement of account** tab sends it to the bank in three
  steps; the customer's bank approves it later (**Check status**). Only mandates registered with the bank of the
  collection account's connection (and in its mode, sandbox or live) and in that account's currency can collect;
  **Send to the bank** shows only when the instalment due can go: otherwise the collection says why (direct debits
  switched off, no connection for the collection account, the mandate expired or ended). On an issued invoice, **Collect by direct debit**
  offers one payment or instalments as often as the mandate allows (monthly, quarterly and so on) that cover the full
  balance within the mandate’s limits. If no split
  fits, choose another mandate or payment method. After your approval rule, an owner or admin presses
  **Send to the bank** and confirms the instalment amount and mode (**Sandbox** or **Live**). If someone else
  sent that instalment, review and confirm the next one separately. A paid debit is
  recorded on the invoice and its bank line matches it; a debit returned unpaid, or a send the bank refused before
  taking it, leaves the invoice open and its reminders go on once nothing of the collection is at the bank. Sending again never collects twice, and each send takes one
  instalment: the next debit under a mandate, of the same invoice or another, goes a full cycle of the mandate (a
  month for a monthly one) after the one before, as the customer's bank requires, also when several are due at once.
- **A virtual account per customer.** When your bank connection offers virtual accounts (Bank page → Bank feeds),
  an owner or admin opens one on the customer's **Statement of account** tab: choose the bank account the payments
  arrive in, check whether it says **Sandbox** (test data) or **Live**, and confirm. Once the bank has opened it, its
  IBAN is printed on that customer's invoices (also in the e-invoice) and statements, and payments into it are
  matched to the customer's invoices by themselves. **Bank statement** shows what the bank recorded in it and
  **Save to Files** keeps it as evidence. For more than 5,000 entries request shorter periods. The app refuses incomplete statements. **Close** stops new invoices from using the number. If the bank has yet to confirm closure, choose **Refresh**. Close test accounts before switching
  to a live bank. Disconnected test numbers stay off new invoices and statements. See
  [VIRTUAL-ACCOUNTS.md](../VIRTUAL-ACCOUNTS.md).
- **Moving from another app** fixes one cut-over date for the company. Use the same source and
  date on a retry. The opening is recorded once, even if it has no unpaid invoices or bills.
  The last day of a VAT period is the simplest date. If you move on another day, the VAT return of that
  period is filed from Fiscenvo and has a section **From your previous app**: enter the amount and VAT of
  each box from your old app's VAT report for the days before, or confirm that there were none. Until
  then the return cannot be approved ([The period you moved in](../TAX-FILING.md#the-period-you-moved-in)).
- **Moving from another app without a connector.** Under **Settings → Import / Export → Open invoices and bills at the
  cut-over**, bring in what was still open at your cut-over date from a spreadsheet, after posting the opening journal
  on that date (section 2 of [MIGRATION.md](../MIGRATION.md#open-items-from-a-spreadsheet)): they stay out of VAT
  returns and e-invoicing and later payments clear them. The opening journal is the only journal that may use the VAT
  accounts 1300 and 2100: enter it before your first document, with the VAT you still owe or recover from earlier
  periods. For an imported purchase you can change the
  notes or due date. A document brought over wrongly is deleted on its page (owner or admin, with a reason) while nothing was
  paid, credited or matched on it; then import the right row again. A wrong cut-over date is corrected by entering the right
  one in the import and choosing **Change the cut-over**, while no return is approved or filed and no books are closed since. If your company is registered for VAT, say what VAT the totals hold: choose the column
  with the VAT, or answer **These totals include 5% VAT** or **These totals include no VAT**. The VAT is not declared again,
  but a credit note, a bad debt or a bill unpaid for six months needs it. If your old app had already taken back input
  VAT on some unpaid bills, map the column **Input VAT already taken back**; without it Fiscenvo assumes it did when six
  months had passed since the due date. Bills without a due date fall due by the supplier's payment terms, or by your
  company's: the check tells you how many. For a document already brought over without it,
  enter it once under **VAT in the opening amount** on its page. Map a credit flag such as **IsCredit** or the type of document.
  **TRUE**, **Yes** and **1** mean credit. Check that the credit badge appears on those rows.

---

The credit check uses what the customer owes today in the UAE. A payment with a future date frees credit on
that day. When you reopen an order, its unbilled balance counts against the limit again.

### 4.13 AML and sanctions screening (optional)

Only for a dealer in precious metals and stones or a real-estate broker: an owner or admin turns the
profile on under **Compliance → AML**. From then on a cash receipt is refused until the customer has its
identification under **Due diligence** on the customer when it, or what the customer paid in cash within 30 days with it,
comes to AED 55,000 or more. Such payments (in whatever order you record them) open a case due in 14 days, which lists each
of them with its invoice, receipt and amount. So does the cash or virtual-asset part of a property deal for a broker, and for a dealer a bank
transfer with a company in another country. Purchases are recorded the same way but never refused.

A dealer does not report cheques, cards and transfers between two banks in the UAE. A transfer with a company in the UAE
from or to an account abroad, or through an exchange house, is reported, and the app cannot see that: **Bank transfers
inside the UAE** on the same page lists the large ones of the last three months. Choose **Account abroad or exchange
house** beside one, and it counts. The UAE FIU's
[frequently asked questions](https://uaefiu.gov.ae/en/policies-guidance/frequently-asked-questions/) say what has to be
reported; attach the invoice and the identification there, for a transfer from abroad the trade licence, the company's name
and the ID of its local representative.

A TRN, a trade licence or a legal form in the name tells the app that a supplier is a company; otherwise the supplier's
page asks **Company or individual**, and until you answer it is taken for a company. Mark a case filed with an evidence
note after you filed the report in goAML yourself: the app prepares a data pack and sends nothing. If a case does not have
to be reported, choose **Close as not reportable** and type why, for example a purchase that is no metal or stone, a
transfer inside one group, a letter of credit, gold for gold, or another instalment of an invoice already reported.

Under **Record retention**, leave the end date blank for an ongoing relationship. For a filed
case, record when the relationship ended or the one-off transaction was completed. Record the
latest account closure, completed inspection or investigation, or final judgment. Keep the case
for at least five calendar years after the latest applicable date. Mark **Legal hold** while a
matter is pending. Clear it only after confirming that the hold has been lifted.

**Sanctions screening** (Settings → Compliance) checks customers and suppliers against a list your
company loads (the UN Consolidated List XML, or a spreadsheet with `name` and `dob` columns). A customer is checked by its
display name, legal name and Arabic name, against every name and alias on the list and all dates of birth. A match with an
alias the list calls weak says so: look twice before you decide. When the page asks you to load the list again, do: the
one in use misses some of the names. Matching runs on the server; no name is sent anywhere. A possible match holds that customer's invoices and money
until an admin clears it as a false positive with a reason: no payment, cheque, direct debit, payment link, till sale or
refund goes through meanwhile. Money that arrives anyway (a link you sent earlier, a cheque the bank had taken) is recorded, and the
invoice says that the customer is on hold. A decision is about one listed person: when the contact is like a second one, that
match comes up next and the hold goes on. A confirmed match also blocks paying that
supplier in a payment batch. Imported contacts are screened like those you type in, and a screening that was
interrupted finishes on its own at your next visit. A company restored from a
backup keeps its matches, but asks you to load the list again before it screens anyone new. A new name or date of birth on a cleared contact asks the admin again; editing a
contact never lifts a hold.

### 4.14 Point of sale: loyalty points and card refunds

- **Loyalty points.** In **Point of sale → Sessions and settings → Loyalty points**, set the points a customer earns per AED, the value of a
  point and, optionally, how many months points last. A customer chosen at the till earns points and can pay with
  them (**Points**); a refund takes back the points the sale earned, or refunds the money **As points**. The value of
  points earned, as their share of the sale's price, waits as a liability (account 2400) until they are used or expire. Offline sales and the walk-in
  customer do not earn or spend points. Points apply to AED sales and refunds. Earlier awards keep their
  expiry terms. A pending refund can reserve points until you resolve it. Look for **Points** on the receipt and
  register report to see how much the customer paid or received in points.
- **Two cards on one sale.** A refund to card of a sale paid on two terminal cards asks each card's terminal in
  turn for its own share, never more than that card paid less its earlier refunds. If one card declines,
  retry the refund. The till keeps approvals on the other cards and retries the declined card.
- **A card refund not recorded yet** (approved on a terminal, or still waiting for its answer, at any register) holds
  its amount: the same sale cannot be refunded again in cash or by hand until that refund is recorded. A register
  closes only once its terminal answered every payment and refund (**Check status**); an admin can close anyway with
  a reason, and a card refund left that way keeps holding its sale.
- **Without the network** the till charges the same prices and keeps the exchange rate printed on the receipt; a
  difference to the rate entered for the day is listed with the sale. Closing the register empties the cart. A register
  opened as the connection dropped sells once it has read its prices; an item without a price in the sale's currency for
  the quantity typed cannot be sold.
- **Price lists** at the till are described in 4.1.1. Check the calculated total before charging a card.
  If the connection drops after payment, retry the same sale or refund. A queued receipt keeps its number and
  tax treatment. Check the sync log before closing. Offline selling requires working local storage.

Details: [POS.md](../POS.md#loyalty-points).

### 4.15 Marketplace settlements

If you registered for VAT after your first sales, the import asks for each refund whether its order was sold before the registration:
no VAT was charged then, so none is taken back. Refunds without an order number are asked about by day. Start a fresh import for each report. Check the currency, the marketplace’s fee invoice and any overlap
before booking. If the fee invoice is recorded already, the settlement pays it instead of booking it again; the preview
says so. A payment a settlement recorded stays with it: correct the document with a credit note. Select the original fee expense for a partial credit or when more than one matches. In orders
mode, use a unique reference such as `Amazon.ae order ABC-123` on the invoice. Refunds correct your earlier
summary invoices of the same emirate, up to what is left on them; anything more stays in the clearing account and the
preview warns you. After a retry, check the amount
still to book before reconciling the payout. After deregistering for VAT, keep **VAT registered** ticked in the company
profile until the reports of the final VAT period are booked. See [Marketplace settlements](../MARKETPLACES.md).

### 4.16 Projects and time

Time keeps the rates recorded when you entered it. Choose **Use current billing and cost rates** to reprice
an entry. Supply any missing rates before invoicing. Review the selected minutes and billable purchase lines
for each project. If someone edits a selection, reload and check it again. A draft restored from the trash
must still have the same work available. If you corrected a purchase line while the draft was
in the trash, create a fresh draft for that project. Billed work stays billed while an invoice holds it. To correct
billed time, credit the invoice in full: the time and costs are then unbilled again, or belong to the copy when you
credit and re-issue. A credit for a part of the invoice frees nothing.

**Costs and margin.** A project's costs are the purchases tagged to it, the cost of the time on it and the goods from stock on
its invoices and deliveries. Goods bought for the project and tagged to it count once. Goods that come back on a credit note
are taken off again. The cost of stock, and with it the margin, is shown to members who can see the inventory.
**Fee not invoiced yet** goes down by what you invoice of the fixed fee. Costs you pass on to the customer do not use it up,
and an advance counts when a later invoice deducts it. See [Projects and time tracking](../PROJECTS.md).

### 4.17 Moving CRM records

Identify the **Source account** for file imports and reuse that name for files from the same organisation.
Use a different name for each separate account. Link earlier unassigned imports only if they all came from
the selected account. See [CRM import](../CRM-IMPORT.md) for matching a connected account.

## 5. Purchases

### 5.1 Suppliers

The supplier's name, TRN and country are recorded on each expense and purchase order, and forms suggest
suppliers you used before. **Purchases → Suppliers** lists them; **New supplier** adds one by its name and TRN; open one to keep its email and **bank
details** (IBAN, BIC) for paying it by bank file. Replacing bank details already on file needs an admin, and so
does deleting a supplier that has them or changing its TRN or name. Each bill is tied to its supplier's profile
when it is saved and is always paid to that profile: editing or adding profiles never moves it, and a supplier
with unpaid bills cannot be deleted. When several profiles fit a bill (one by TRN, another by name), or its
profile was deleted, the bill shows "No bank details" under **Supplier payments**: an admin or the owner picks
the profile it is paid to there, or on the purchase itself, and saves (audited). Other members see a hint to ask
an admin.

On a supplier's page an owner, admin or accountant can create a **supplier portal** link (30 or 90 days, a
year or until revoked) and email it. The supplier sees the purchase orders you sent it and acknowledges or
rejects them, follows its invoices and their payment state (also of one paid in part), sees each payment you recorded
or reads its remittance advice, and can send you its invoice (PDF or PINT AE XML) against an order. An order that could
belong to several suppliers of one name shows in no portal until you say **Which supplier is it for?** on the order.
Once a supplier has answered an order, it stays with that supplier: make a new order for another one. The invoice lands in **Incoming e-invoices** (XML) or the
**Document inbox** (PDF) for you to review and convert; the supplier never writes your books. Details:
[SUPPLIERS.md](../SUPPLIERS.md).

A supplier's page also keeps its **address** (with its emirate in the UAE), the **offices you deal with**, its
**trade licence** and its **authorised representative**. On a purchase, pick the supplier's office it was dealt
with: the purchase keeps a copy of that address, so a later move of the supplier never changes past purchases.
Every change of a supplier's page is in its **History**; a change of its bank details also emails the owners and
admins.

**Checks before input tax (FTA Decision 13/2026).** Since 1 October 2026 the FTA expects you to check a supplier
when you first deal with it and every 12 months, and to check each supply, before deducting its input tax; a
supply under AED 10,000 excluding VAT needs no checks unless the supplier's supplies exceed AED 100,000 over 12
months, and above AED 375,000 the supplier check also needs a bank's confirmation and a review of public sources.
Replacing a supplier profile keeps turnover for the same TRN. Record fresh checks on the new profile.

A check stays with the supplier it was made of: when you change the TRN on a profile, record a new check.

1. On the supplier's page, under **Supplier checks**, choose **Record a check** and answer the five steps
   (identity, place of business, risks, bank and public sources, review). Then attach the documents you checked
   to the check. The card shows until when the check is valid and what the supplier's purchases need.
2. On a purchase that needs it, open **Checks before input tax** and record the supply's checks: why this
   supplier, the price, its licensed activity, the goods' origin, unusual payments or cash with their reason.
3. In **Settings → Tax & filing → Supplier verification policy**, an owner or admin names who implements, reviews and
   supervises the checks and describes their responsibilities.
4. When your bank is connected in **Bank → Bank feeds** and it offers IBAN verification, **Verify with your bank**
   on the Supplier checks card asks your bank whether the supplier's UAE IBAN has an account and whose it is. The
   answer is kept as evidence and printed in the register; another holder or no account shows a warning on the
   supplier and its purchases, which still go ahead. It supports the bank confirmation above AED 375,000 but does not
   tick it for you. Owners and admins can turn these checks off in **Settings → Tax & filing** (Supplier verification policy:
   **Verify IBANs with the bank**), since a bank may charge for each.

The VAT return warns about input tax from purchases that are not verified yet (**Input VAT from suppliers or
supplies not verified**) with the amount at risk; it never changes the boxes. **Purchases → Suppliers → Register of
checks** downloads every check with its evidence and the policy, sealed, for an FTA audit. Details:
[SUPPLIERS.md](../SUPPLIERS.md#verification-before-input-tax-is-deducted).

#### Supplier checks and advance bills

Owners and admins can open the supplier from the bell during the last 30 days of the check its purchases need
(above AED 375,000 the one with the bank's confirmation, even when a newer standard check runs longer). Automation
also emails them once per check. Record the new check on the supplier page. If the supplier bills in advance,
open the billed purchase order and select **Receive goods** as each delivery arrives.

When reviewing sales, filter invoice reports by **Written off**. Approving an invoice whose customer is past its
credit limit or on hold asks the approver why it goes ahead; the reason is kept on the invoice. For reverse-charge
sales, enter any missing buyer evidence with its actual dates. Before submitting a voluntary disclosure, remove any
duplicate correction from a later draft.

### 5.2 Expenses

To record a purchase:

1. Open **Purchases → Expenses** and add an expense, or upload the receipt in **Purchases →
   Documents** and choose **Save as expense**.
2. Enter the **date of the tax invoice** (it decides the VAT period), the supplier, the supplier's TRN,
   the document number, a description and a category.
3. Enter the net amount and the VAT.
4. Choose the **VAT treatment**:

   | Treatment | Use it for | VAT return box |
   | --------- | ---------- | -------------- |
   | Standard-rated (5%) | A UAE supplier's tax invoice with 5% VAT | 9 |
   | Zero-rated, Exempt, Out of scope / no VAT | Purchases without input VAT | – |
   | Reverse charge | Imported services, domestic reverse-charge goods (gold, electronics) | 3 and 10 |
   | Imported goods (customs) | Goods imported through customs | see 5.7 |

   For imported goods, enter the **Customs declaration number** (the import permit); it goes in the
   FAF.
5. Set **Recoverable VAT (%)**. It is 100 by default. A company not registered for VAT has none to set: the VAT is part
   of the cost. What counts is the registration on the day you received the bill, so you can still enter one of your last
   VAT period afterwards and recover its VAT.
   Entertainment, vehicle and **employee benefit** costs
   default to 0, because their input tax is blocked. For an employee benefit, choose the **exception** that
   allows recovery, if one applies (required by labour law; a contract or documented policy in a case of FTA
   Decision 17/2026, with its condition; health insurance for the employee, one spouse and three children; a
   deemed supply). Without one the recoverable share stays 0.
6. If your company also makes exempt supplies (6.8), choose what the purchase is **used for**.
7. Attach the receipt (JPEG, PNG, WebP or PDF, up to 5 MB) and save.

Standard-rated VAT can only be recovered with a valid tax invoice: enter the supplier's TRN. The VAT
return warns you when the TRN is missing.

**Several lines.** When one supplier invoice mixes VAT treatments or kinds of cost (a standard-rated item and an
exempt one, imported services and zero-rated samples), choose **Split into lines** and give each line its
description, category, VAT treatment, amounts and recoverable share, and, when your chart has your own expense
accounts, the account. Each line goes to its own VAT return box, its own FTA Audit File line and its own account;
the document is recorded once. You can set VAT use, Corporate Tax treatment and project separately on each
line. For example, two lines with AED 5 VAT each give AED 5 recoverable if one is fully taxable use and the
other fully exempt use. To repeat the first line's VAT use or Corporate Tax selection, choose its **Apply**
button. **Back to one line** adds up the amounts and keeps the first line's tax choices.

**Received later.** If the tax invoice reached you after its date, enter **Tax invoice received on**: its VAT is
recovered in the return of the day it arrived, even when its own date's return is already filed. A purchase under the
reverse charge (services or goods from abroad) is refused then, because the VAT you account for belongs to the filed
return: declare it there first (a correction of box 3 for services or box 7 for goods up to AED 10,000 of tax, else a
voluntary disclosure), then record the purchase as out of scope and enter the input VAT you may recover in the adjustment
column of box 9 for the day the invoice arrived. When only your books are closed on that date and its return is not filed,
set the closing date back before it, record the purchase and close the books again. To claim the VAT of a late invoice in
the following return instead, tick **Claim the VAT in a later return** and choose the day. A claim later than that
is flagged in the VAT return: correct it by voluntary disclosure.

**Bills to pay later.** Tick **Pay later (a bill)**: the purchase is owed to the supplier until you record its
payment, and shows as **overdue** after its due date (empty: the supplier's payment terms, else its date). Open
the purchase to see **Payments**: what is still to pay, each payment, **Record a payment** (a cheque or cash: the
date, amount and how) and **Apply a credit note or advance** of the same supplier. To correct an exchange
rate, supplier or document number on either side, remove the application first and apply it again after editing.
Bank reconciliation and payment
batches record payments themselves, also in parts. A payment recorded by a bank line or a payment batch is undone
there.

**Advances to suppliers.** Money paid to a supplier before its bill is recorded with the category **Advance to
a supplier**: it is held as an asset (no VAT, no cost) and applied to the supplier's bill when it comes, from the
bill's **Payments**. If you report on the cash basis, it is a cost of the day you pay it, under Other expenses; when you
apply it, it moves to the accounts and VAT of the bill. In a foreign currency, the part of the bill you paid ahead costs what
you paid for it: the goods, the asset or the expense take the rate of the advance. Only what you pay after the goods or the bill came
makes an exchange difference.

Photos of receipts can be read on your device to fill the form. Nothing is saved until you check the
fields and save.

**Every file is kept.** Replacing or removing a purchase's file keeps the old one: **Versions of the file**, under the
form, lists each version with its fingerprint (SHA-256), who added it and when, and who replaced or removed it, and
opens any of them as it was. With corrections by adjusting entries only on, a booked purchase can get a new file but
cannot lose its file.

In **Documents**, check the supplier’s file and the proposed purchase side by side. The preview and download
belong to the selected document and become available when its file has loaded. Fill in any required cost
centre or other dimension missing from the supplier’s defaults before saving. A failed check leaves the scan
available for correction.

**Documents of several pages.** In **Documents**, **Photograph pages** takes a photo of each page in order; move a
page up or down or remove it, then **Save as one document**. The pages are kept as one PDF with every page in its
place, as the FTA requires for electronic copies (FTA Decision 4/2026). The page count shows in the list and on the
purchase. If the document says it has more pages ("Page 1 of 3") than you photographed, the reading notes that pages
are missing.

**Duplicates.** If a purchase with the same document number from the same supplier (the same TRN, or
the same name when either has no TRN) is already recorded, Fiscenvo asks before saving: **Already
recorded?** Choose **Record anyway** only if it is a different document, for example when a supplier
restarted its numbering in a new year. You also see this warning when entering a bank purchase or
restoring an expense from Trash. When approving a claim, check each flagged receipt against purchases and
earlier receipts on the claim. Cancel and reject the claim if the employee included the same receipt twice.
The same check applies to receipts saved from **Documents**, to
received e-invoices and to purchases imported from a CSV file (**Settings → Import / Export**).
For imported goods, map the supplier's net and the import VAT base separately. Include the
customs treatment, permit, supply date and VAT. Where the VAT treatment is given and VAT is left empty, Fiscenvo works it
out as the purchase form does: enter zero explicitly if none is due. For purchases in another currency map the **Exchange
rate**; where the file has none, the Central Bank's rate of the day is taken and **Check rows** lists the rate used for
each line. Numbers, dates and TRNs may be written in Arabic, Persian or other digits; a cell that is filled but gives no number
is reported with its line. **Check rows** lists such rows under **Possible duplicates**, with the date of the purchase already recorded or the
earlier line of the file, and only the rows you tick are imported. Bills, credit notes and debit
notes have separate numbering. In a CSV map **Due date** and **Amount paid** or **Balance due**, so that unpaid bills stay
to pay; if some rows have none of them, Fiscenvo asks once whether they were paid already. Map **Document type or credit flag** to the kind or a
yes/no credit column. Enter amounts as positive values. Lines for the same document must agree
on header details such as currency. The credit reduces input VAT when received (Decree-Law
8 of 2017, Article 63(2)).

**Someone else changed it.** If another user saved a change to the same expense after you opened it, your save is
refused with **Changed by someone else** and what you typed stays in the form ([2.8](#28-theme-codes-and-suggestions)).

### 5.3 Supplier credit and debit notes

Record a supplier's credit note as an expense and choose **Document → Credit note**. Enter the amounts
as printed. Fiscenvo counts them as negative, so they reduce your costs and your input VAT. They reduce the
input VAT of the period in which you received the credit note (VAT Decree-Law Art. 63(2)): enter its date and,
when it arrived later, **received on**. A received e-credit note dated in a filed period is recorded on the day
it arrived. A credit note the supplier will settle later (tick **Pay later**) can be applied to one of its bills
from that bill's **Payments**, or set off in a payment batch.

A supplier's debit note (an extra invoice that raises an earlier one) is recorded the same way with
**Document → Debit note**: enter only the increase. It counts like any purchase. A received PINT AE e-invoice that
refers to an earlier invoice is booked as an ordinary purchase (its notes name the invoice it refers to): PINT AE
gives a debit note and a final invoice after an advance the same type code, so tick **Debit note** yourself when the
supplier meant one.

### 5.4 Expense approvals

Approvals are off by default. To switch them on, an admin opens **Purchases → Approvals**.

| Who records the expense | Needs approval |
| ----------------------- | -------------- |
| Accountant | Always |
| Admin | Only above the threshold you set (AED, VAT included) |
| Owner | Never |

When sales invoices need approval too, the app first tells whoever issues one what it still lacks, and only then sends it
for approval.

Admins and the owner decide. Nobody decides on their own expense, except the owner. Rejecting needs a
reason. Until an expense is approved, it stays out of the VAT return, the books, Corporate Tax and the
FAF. An edit that needs fresh approval returns the expense to pending. If you have already recorded a
payment, applied credit or matched a bank line, undo that settlement before resubmitting. To change how much was paid on a matched immediate purchase,
reset the bank match first. An expense
that counts in a filed VAT period or in closed books cannot be approved.

**Other documents.** On the **Documents** tab of **Purchases → Approvals**, an admin also switches approvals on for
sales invoices, credit notes, purchase orders and manual journals, each with its own amount (the same rule: accountants
always, admins above the amount, the owner never). Then:

- **Issue** on an invoice or credit note sends it for approval: it stays an unnumbered draft until an admin approves
  it, and the approval issues it with the next number;
- an order waits before it can be emailed or marked sent; once approved, send it as usual (editing it needs a new
  approval);
- a journal waits and is not in the books until approved.

The **Documents** tab lists what waits, with **Approve** and **Reject** (a reason is required), and the bills held by
their order's matching (5.5). If another admin changes the rules while you edit, reload before saving.
Changing a matched bill can require another decision before it can join a payment batch.

**Expense claims.** A receipt keeps its own date, and its cost and VAT count from the day the claim was submitted. If that
day is in a filed return or closed books by the time you approve, they count on the day of approval. Enter the amount paid to the supplier on each receipt. For standard-rated
services imported by a VAT-registered business and taxable in the UAE, choose **Reverse charge
on services**. The company accounts for 5% separately. Select recovery only if the company has
kept the required documents and the purchase qualifies. Check the treatment and the employee's
total before approving. If a claim changes, reopen it to check the resubmission. Approved one by mistake? **Take back the
approval** with a reason: its purchases leave the books and the claim goes back to its owner to be corrected. Once it is
reimbursed or in an approved pay run, undo that first.

### 5.5 Purchase orders

1. Open **Purchases → Purchase orders** and choose **New purchase order**. Orders are numbered
   `PO-00001` and up.
2. Send the order to the supplier by email (with a PDF), or mark it as sent. If someone edits it while it is being sent, it stays
   a draft and the app tells you: check it and send it again. Quotes and sales orders work the same way.
3. When goods arrive, confirm the quantities delivered. Leave any goods still to come blank or set their quantities to zero.
   **Receive goods** needs at least one quantity. Stock items go into stock. For excise goods from a supplier abroad,
   choose whether you import them (you owe the excise) or their excise is already paid.
   If you entered more than came, choose **Take back** at the receipt on the order, enter what did not arrive and why. It
   leaves stock and is outstanding again. Goods a bill covers stay until that bill is reversed or deleted, and so do goods a
   later stock count has counted: correct those with an adjustment.
4. When the supplier's bill arrives, bill the order. For an overseas supplier, check each taxable line.
   Catalogue goods default to a customs import, services and uncatalogued lines to box 3. Select the actual
   customs treatment, enter the permit and clearance date and check the import value (5.7). On a standard-rated
   service of AED 1,000 from a foreign supplier, the order and amount owed are AED 1,000. You account for AED 50
   VAT on the purchase.

Goods of an order in another currency enter stock at the Central Bank's rate of the day you receive them. If the rate has
moved when the bill comes, the difference is booked as an exchange difference, not as a price of the goods.
A purchase order does not affect VAT or Corporate Tax until it is billed. Only drafts can be edited.
When recording a partial delivery or bill, check the remaining quantities. The form accepts four decimal places.
The supplier portal shows the original bill total, the credit notes and advances not used yet, and what is still to be
paid, as on your statement of the supplier. Payment vouchers document money
paid. Withholding retention or applying an earlier advance creates no new payment voucher.

**Several bills.** A supplier may bill an order in parts. **Create purchase** shows each line with what was ordered,
received and billed, and what this bill charges (the supplier's quantities and prices; set a line to 0 when the bill
does not cover it). If 100 units arrive and the first bill covers 40, the other 60 remain owed as unbilled stock.
The order is **Partly billed** until every line is billed, and still takes deliveries. When the
rest will not come, **Close order**. An order billed in full before its goods arrive still takes them; if some never
come, **Close order** there too (ask the supplier for a credit note for them). Until the goods come or you close the order,
what the bill charged for them is an asset, 1250 Goods in transit, and no cost. Billed orders are final.
When the bill's price or exchange rate differs from the order's, the stock takes the bill's cost: units you still hold
change in value, and the part of units already sold goes to cost of sales. To correct a bill, **Reverse and re-enter** it:
the copy replaces it on the order and on its receipts, and a bill that was held is held again. A line you add to a bill or
take off changes nothing about its other lines.
A bill you delete, reverse without a copy or reject is no longer on the order: bill the order again with the right one, or
cancel the order if nothing arrived. Restoring the bill puts it back, unless another bill has taken its quantities.

**Matching.** Each bill is checked line by line. On the Documents tab of **Purchases → Approvals** an admin chooses
whether a bill may cover what was ordered (two-way) or only what was received (three-way), and how far above the
quantity and the order's price it may go (percent). A bill beyond that is booked as usual but **held**: it cannot be
put in a payment batch until an admin (not the one who recorded it) releases it on the Documents tab. The order's
**Bills** card shows each bill, what differed and who decided.

**Recurring bills.** **Purchases → Recurring bills** repeats rent, subscriptions and utilities: one bill a period,
covering it, due on the supplier's terms. Each one waits as an **expected bill** (out of the books) until you open it
under **Expenses** and **Record the supplier's invoice** (an invoice of another day takes that day's exchange rate; it
is due by the supplier's payment terms as they are now, unless you change the date), or until the supplier's e-invoice arrives and you convert it
in its place (5.6). Tick **Book each bill as it is made** for bills that need no invoice to wait for.

**Bills by email.** Under **Settings → Email server → Mailbox for bills**, connect a mailbox (or folder) where
suppliers send bills. Each time a member opens the app, PDFs and photos go to the document inbox and e-invoice XML to
the incoming e-invoices (marked **Email copy**), with the sender. You can accept mail only from listed senders. A PDF
with active content is refused. If the mailbox is busy, wait for the check to finish before changing
its settings. A new account or folder starts at its oldest message.

### 5.6 Incoming e-invoices

Check the supplier's order reference before booking. When it names none of your orders, choose one of that
supplier's open orders or book without an order. Freight that is on the order is matched to its line; extra freight
can place a bill on hold. Check blocked costs in the preview, including their share of discounts.
An earlier provider receipt governs an unbooked copy. After booking, review the VAT period if an earlier
receipt is flagged. Buyer-issued credits apply to the referenced sales in order. Ask the buyer to correct
inconsistent AED totals before booking.

Supplier e-invoices in UBL or PINT AE format arrive in **Purchases → Incoming e-invoices**: fetched from your
provider (4.4; **Check the provider** fetches now), uploaded, or delivered to your inbox address. Fiscenvo
checks the arithmetic, that you are the buyer, and looks for duplicates. You review each one and convert it to
an expense: each line becomes a purchase line with its own VAT treatment (standard, zero-rated, exempt, out of
scope, reverse charge, or goods for the margin scheme when the supplier sold under it), so a mixed invoice reports
each part in its own VAT box; on a reverse-charge line the app adds the VAT you account for. The expense keeps the
supplier's date and the day you received it, which decides the VAT period. An e-invoice whose totals do not add up,
or that names another buyer, is marked **Needs review**: convert it only with a reason, which is kept with the
expense. When it matches an open purchase order, Fiscenvo offers to bill that order, line by line. A line whose GTIN
is one of your items' barcodes, or whose supplier item code is one of your SKUs, shows that item and bills the order
line of that item. When it is the expected bill of a recurring bill, Fiscenvo offers to book it in its place and shows
what it takes over from it: the period the cost covers, account, project, tags. Change what does not fit. An invoice from
one member of a VAT group takes only that member's orders, expected bills and advances; when it could be from several of
your suppliers, you choose. For goods you
imported choose **Imported goods** and enter their value for customs when it is not the invoice's amount: the app adds the
VAT you account for, and the supplier is still owed what it invoiced. If the invoice does not say its currency, or its
amounts are in another one, you choose it first. A received e-invoice larger than 2 MB (a
supplier's attachments embedded) is listed as **Not brought in**, with your provider's reference: open it in your
provider's portal; the e-invoices after it still arrive. So is one your provider lists without its content or answers with an
error: Fiscenvo asks for it again at every check and shows it once it comes. When it is no longer asked for, the page and
the bell say so: open it and choose **Upload its XML**, or dismiss it. If you uploaded the wrong file, dismiss it: the
missing document is listed again. When a check fails or something did not come in, this page and the
bell say so.

Check the updated preview after changing the VAT treatment. If the lines disagree with the supplier's net or
gross total, check the selection; to book them as they are, give a reason (kept in the notes and the audit trail).
Unpaid self-billed invoices also appear as open bills. For a partially or fully prepaid invoice, select the matching supplier advance
when recording the bill; if none is recorded yet, **Record the supplier advance** opens a new purchase filled in for
it, and you come back to the invoice afterwards.
Record the remaining payment on the purchase when you pay the supplier. Apply a supplier credit note to an open bill or record the refund when it arrives.

### 5.7 Imported goods and customs

For a reverse-charge purchase, enter **Supply or customs clearance date** when it differs from the invoice date.
The return declares the VAT then, even if you receive the documents or claim the input tax in a later period.

For **Imported goods (customs)** enter the supplier price as the net. When the customs declaration shows
a different VAT base, enter **Import value for VAT** in the document currency. Include insurance, freight,
customs fees and Excise paid at import. Check the VAT amount against the declaration and record separate
charges only once. Choose how you pay the **Import VAT**.

| Choice | Use it when | VAT return |
| ------ | ----------- | ---------- |
| Declared in the VAT return (reverse charge) | You are registered and the customs declaration carries your customs code | Boxes 6 and 10 |
| Paid at customs | The VAT was paid before customs released the goods | Box 9 |
| Customs suspension or designated zone | Customs warehouse, temporary admission, transit, goods to be re-exported, or goods brought into a designated free zone | None; enter 0 VAT |

When goods under a suspension, or from a designated zone, enter the UAE, record the release declaration as a
new imported-goods purchase dated on the release and tick **Released from a customs suspension or a designated
zone**. Enter the value for VAT and the VAT: only the VAT is booked, because the goods were recorded when they
arrived. The VAT return lists suspended imports under its data checks as a reminder.

### 5.8 Paying suppliers

1. Open **Purchases → Supplier payments** and choose **New payment batch**.
2. Pick the bank account to pay from (it needs its IBAN), the payment date and "bills due by".
3. Tick the bills to pay (a bill can be paid by file when its supplier has an IBAN on file) and create the
   batch. A bill from 1 October 2026 that needs supplier verification, from a supplier whose IBAN is in another
   country than the supplier's own, is refused until its **Checks before input tax** explain that payment (FTA
   Decision 13/2026 Art. 4(2)(a)). Open credit notes of those suppliers (entered with **Pay later**) are set against their bills, oldest
   first, up to what they owe (a larger one in part, the rest stays to come back): the batch lists them as
   negative lines and pays the rest. A supplier whose credit notes cover its bills gets no transfer: they are
   applied to each other when you mark the batch sent (no money moves; cancelling the batch takes that back). When
   credit notes cover every bill of the batch, its page offers no bank file and no sending through the bank: only
   **Mark sent**, which sets the credit off.
4. If the owner set an amount under **Payment rules** and the batch is above it, another admin or the owner
   approves it first. The review step works the batch out as it would be made: the credit notes set off, the total
   left to pay, and whether that total needs the approval. It opens only once that is worked out for the bills you
   ticked; a bill refused there shows its reason on the bills step. If a bill or credit note changes before you
   create the batch, nothing is made and the review shows the new figures. Leave "bills due by" empty to see every
   bill.
5. Download the **ISO 20022 pain.001** file (company and supplier towns included where known) or the **CSV** (columns as set in Payment rules; each download is kept as
   it left in **Files → Tax archive → Bank files**), upload it in your online banking and choose **Mark sent**. The bills show "payment in progress". Shared IBANs have separate transfers and advice per supplier. **Email remittance advice**
   tells each supplier what you paid.
6. When the statement shows the payment, open **Bank**, and accept the **Payment batch** suggestion on that
   line: each bill becomes paid, and each credit note settled, on that date from that account.

Earlier partial payments reduce what you owe. Match only the balance paid by this batch. Use any remaining
supplier credit on a later batch or match it to a bank refund.

For cheque payments, select up to 50 bills per supplier in each batch. Clear the cheque on the account you
drew it on. If it bounces, record the bounce in **Bank → Cheques**, then select the outstanding bills again.

A batch the bank has not paid can be cancelled. If a bill or the supplier's bank details change after the batch
was made, the file is refused: cancel the batch and make a new one.

**Retention on subcontractors' bills.** On a bill to pay later, **Retention → Hold back** keeps a percent of its net
back until the work is accepted: it waits in 2010 Retention payable, and payment batches, statements and ageing ask
only for the rest. **Release** makes it payable again. Details: [PURCHASING.md](../PURCHASING.md#retention).

**Paying through your bank.** If your bank connection (Bank → Bank feeds) can make payments and the owner turned on
**Pay through the bank connection** in Payment rules, an approved batch shows **Send through your bank** to the owner
and admins, instead of the file:

1. Open the batch and choose **Send through your bank**. Check the purpose code and read the confirmation: it says
   whether the connection is a **sandbox** (the bank's test environment, no real money) or **live**. If the bank did
   not confirm a supplier's IBAN as theirs, the confirmation lists the supplier: check the IBAN with them, then tick
   **I checked these IBANs with the suppliers**. A batch whose bank file you already downloaded is not sent through
   the bank as well (it could be paid twice), nor is one restored from a backup before it went to the bank: mark it
   sent once you upload the file, or cancel it and make a new batch.
2. The batch is sent: each transfer shows the bank's answer. **Check status** asks again (it is also asked when
   someone opens the company). A **rejected** payment puts its bills back among the bills to pay; when the bank
   rejected every payment, bills a supplier's credit note covers are still settled by it. If the bank did not
   answer, the batch shows **Not confirmed**: check the status, or choose **Send again** (the bank never pays the
   same instruction twice). A retry checks the remaining bills and supplier bank details again. If a bill
   changed, check the batch and the bank's status before arranging a replacement payment.
3. When the statement shows the payment, accept the bank line's suggestion as for a file.

**Utility bills.** In **New payment batch**, choose **Utility bill through your bank**, pick the biller, enter your
account number there and choose **Check amount due**; then tick the bill(s) entered for it and create the batch.
It is approved and sent like any batch. Details: [BANK-PAYMENTS.md](../BANK-PAYMENTS.md).

**Payment terms.** On a supplier's page (and in a customer's details) set **Payment terms**: days to pay, counted
from the document's date or from the end of its month. A bill to pay later is then due on the supplier's terms, an
invoice on the customer's (else the company's). Details:
[SUPPLIERS.md](../SUPPLIERS.md#paying-suppliers).

For a foreign-currency purchase, enter the supply date to obtain its Central Bank rate. Check the AED tax against the supplier’s invoice and enter its rate if needed.

For a supplier credit correcting a mixed bill, enter the original document number and apply the credit to that bill so the remaining VAT follows the lines still owed.

For a price reduction under reverse charge, record the credit note’s receipt date. Both sides of the VAT adjustment follow receipt, even when you enter the original supply date.

**Bills left unpaid.** A bill still unpaid six months after its due date gives back its input VAT in the VAT return
holding the first day after those six months, and recovers it in the return of the day it is paid (Executive
Regulation Art. 54(2)). What a post-dated cheque in **Bank → Cheques** pays has six months from the date on the cheque: rent
paid with four quarterly cheques gives nothing back. The six months for a supplier’s bad-debt notice run from the date of supply. When a supplier tells you it wrote a bill off as a bad debt, open the bill and, under
**Payments → Input VAT**, choose **Record the supplier's bad-debt notice** with the notice's date and the amount
written off: its input VAT is taken back in that return and recovered when you pay (Decree-Law Art. 64(2)). The
bill lists these changes by date. For purchases used for both taxable and exempt supplies (residual VAT), they use
what the original period recovered. A bill to be paid in cash that you then pay by bank recovers its residual VAT at
that period's percentage in the return of the payment.
Fiscenvo calculates these changes from the bill's due date and payments, so keep them
up to date ([TAX-FILING.md](../TAX-FILING.md#unpaid-bills-and-cash-payments)).

**Cash payments.** From 1 January 2027 a supply of more than AED 100,000 (without VAT) paid, or to be paid, in cash
recovers no input VAT, and cash supplies are limited to AED 1,000,000 in twelve months (Ministerial Decision
256/2026). Choose **Cash** as the payment method, **How will it be paid? → Cash** on a bill you will pay in cash, or
**Paid in cash** on an employee's receipt; the purchase then says when its VAT is not recoverable. **Tax → Cash
payments** lists the purchases of any dates with how each was paid (bank lines, payment batches, cash), the twelve
months' cash total against AED 1,000,000, and downloads as CSV, XLSX or PDF for the FTA
([TAX-FILING.md](../TAX-FILING.md#cash-payments)). Use the supply date even if the supplier sent the bill
later. The report shows payments and VAT recovery through its end date. A cash advance keeps its payment
method when applied and an unpaid retention keeps the bill’s intended method. If you pay by bank instead,
the VAT released enters the return on the payment date.

**Suppliers on e-invoicing.** On a supplier's page, **Sends e-invoices from** is the day it issues e-invoices. The VAT
return then lists its purchases typed in instead of converted from the e-invoice received: input VAT needs the
e-invoice ([TAX-FILING.md](../TAX-FILING.md#evidence-of-input-tax)).

### 5.9 Credit cards

Under **Bank**, add an account and choose **Credit card**. A card is a liability: what you buy on it is owed
to the card company until you pay it. Import the card statement (CSV, OFX or QIF) and reconcile its lines like
bank lines: create the expense from a purchase line, or match an expense already entered (it is then paid from
the card). Money coming in on the card is categorised, not matched to invoices. When you pay the
card from the bank, categorise the bank line to the card's account and the card's payment line to the bank
account. Details: [BANK.md](../BANK.md#credit-cards).

### 5.9.1 Bank reconciliation, cash floats and bank facilities

- Search all pages of the selected account and status by reference, amount, description or counterparty.
  Import OFX and MT940 separately for each account and currency. OFX uses the transaction ID to detect repeats.
- The date order and the decimal sign (`1,234.50` or `1.234,50`) are read from the file when it proves them. Rows that
  cannot be read are left out and counted in the preview. A PDF, an Excel file or a picture is refused: download the
  statement as CSV, MT940, CAMT.053, OFX or QIF. Keep to one format for an account.
- After changing a CSV column, date format or decimal separator, choose **Update preview** and check the amounts.
  The app reuses your mapping only for the same headers in the same order. Map each column to one role.
  A debit column alone is sufficient for withdrawals. Correct rows with conflicting signs in the source file.
- Moving the Stripe opening date earlier brings in older transactions on the next sync. Resetting a fee
  match keeps the purchase. Sync again to reconnect it, then check any fee that remains unmatched.
- Sync Stripe at least an hour after the last sale on month end. Compare its balance in Bank and investigate
  differences before closing. For supported plugins download the payout CSV the day after a settlement, import it
  into clearing and match the payout to the bank.
- A signed statement blocks imports and removal of manual entries through its date. Ask the owner to reopen it first.
  Archive accounts with statement or ledger history, even if the balance is zero. This keeps the account code tied to its records.
- A payment you typed on an invoice or a bill is offered for the line that shows it: accept it, and nothing is booked
  twice. When its day is in closed books or in a signed-off statement, it stays on its own day.
- Lines dated before the account's opening balance date come in as ignored: the opening balance holds them already.
- An invoice or a bill in another currency than the account is chosen alone in **Find and match**, with its amount in its own
  currency. The amount of the line sets the rate.
- To remove a reconciled payment, undo its bank match first. On imported invoices, both the transfer and the bank line
  must be dated after the cutover. Loyalty points never appear as bank receipts.
- **Create expense** records a purchase already paid by the selected bank line. For a bill or a purchase requiring
  approval, enter it under Purchases first, then match the bank line when the purchase is approved.
- When the bank uses LC margin, match the full bill and credit the shortfall to Margin deposits.
- When one payment names several invoices, review the allocation even if only one appears in the five suggestions.
- **Find and match.** In a bank line's panel, **Find and match** searches every open invoice, bill, claim, batch and
  recorded payment; tick several and set what each takes. When they do not add up to the line (a customer's bank kept
  a fee), post the difference to an account such as 7100 Bank charges: no VAT moves. **Split across accounts** posts
  one line to several accounts (a loan's principal and interest), each income part with its own VAT treatment.
- **Rules** test the text, reference, counterparty or amount (e.g. between 99 and 101 and containing "DEWA"), for some
  accounts only, with a priority; they post, split (by percent, amount or the rest) or make a purchase. **Try on the
  last 90 days** shows what a rule would do before you save it.
- For transfers, categorise the first line to the other account. Match the reciprocal line within five days.
  When the bank deducts a fee in transit, check the shortfall shown against 7100 in Suggestions before accepting the same-currency transfer.
  For different currencies review the AED exchange difference in Suggestions before accepting a wide spread.
  The second side pairs also when the first is already in closed books or a signed statement.
- **Cash floats.** Add an account of type **Cash float** for petty cash with its keeper. Enter what it spends and
  receives (**New entry**), top it up from the bank (a transfer, posted once), pay purchases from it (**Paid from** in
  the purchase form) and **Count cash**: a shortage or surplus goes to 7350 Cash over and short.
  What a float pays or receives is cash, also a purchase or a receipt you match to its entry: the cash limit of input VAT and
  the identification of customers under your anti-money-laundering profile apply.
- **Reconciliation statement.** Select a bank account → **Reconciliation statement**: enter the statement's closing
  balance for a date. The ledger balance is reconciled to it through the entries not on the statement yet and the lines
  not in the books. If you edit the date or balance, or the statement changes, choose **Reconcile** and check it again.
  With no difference, choose **Sign off**. The lines up to that date are locked until the owner reopens it
  (the reopening is in the audit log). Download it as PDF or Excel for your auditor. If someone is matching or undoing
  one of those lines at that moment, the sign-off asks you to try again.
- **Connecting a bank again** (Bank → Bank feeds → **Reconnect**, when the consent has run out): map the same account.
  The feed looks back five days before the last line it brought, so what the bank booked late arrives and nothing comes
  twice. It never goes back into the days of a statement file you imported. Entries you typed by hand do not stop the feed: remove those it brings again.
- **Bank notifications.** When your bank connection offers them (Bank → Bank feeds), a credit or debit appears as soon
  as the bank announces it, marked **Notified**, and you can reconcile it at once (bank rules and automatic matching
  wait for the statement). When the statement brings the same posting (the bank's reference and the amount), the line
  takes the final amount and date while unmatched. Bank feeds links to changed lines. A reconciled date stays in the books when only the booking date differs. For a changed amount, reset and sync again while the books of that day are open. Other lines continue to arrive. On confirmation, nothing is added twice. A line the statement
  never brings stays marked **Notified**: undo its bank notification under **Imports** to remove it (lines the
  statement brought stay). The connection shows the time of the last notification; an owner or admin turns them off
  there.
- **Zero-rated income after your e-invoicing go-live** needs an e-invoice: post it with the reason there is none (a
  consumer, an excluded transaction) or use **Create invoice from this line**. If interrupted, retry with the same customer
  and description. When you undo the line, choose whether the invoice is cancelled with a credit note or stays for reuse.
- **Undo on a line that created a purchase or an invoice** asks whether that goes too. Choose **Undo and delete the
  purchase** (reversed instead, when your books are corrected by adjusting entries only; an invoice gets a credit note) or
  **Undo, keep it in the books**: it then stays as paid from this account and is suggested for the line again.
- **Bank facilities** (Bank → Bank facilities): loans with their schedules (interest accrued each month, instalments
  split from the bank, the part due within 12 months; tick **Variable rate** for an EIBOR-linked loan; when matching a
  repayment in **Find and match** of a variable-rate loan, or one that is not exactly the next scheduled instalment,
  type the **Interest in this repayment** from the bank statement. Interest rounded by the bank, up to AED 1.00 in all, stays in accrued interest and the next instalment is still
  suggested. A variable-rate instalment suggested on the line
  has the same field beside **Accept**, and **Accept clear matches** leaves it to you; when the bank charges less than the
  schedule, the interest accrued beyond it is taken back that day), letters of credit with their margin, documents and settlement by
  payment or a trust receipt, guarantees issued (margin, commission, extension, release, invocation) or received, and
  the credit lines they use. Expiries and maturities within 30 days are in the bell. The **Commitments report** lists
  guarantees, undrawn credits and loans for the notes to the accounts, as they stood on the date you choose.
- Matching a facility fee records a purchase with zero VAT recovery. In Purchases enter the receipt date
  and recoverable percentage when you have the tax invoice. If the VAT return of the payment's period is already
  filed, leave the purchase and enter the VAT in the adjustment column of box 9 in the return for the day you
  received the invoice. Undoing the line and keeping the purchase, then matching again, reuses it.
- For a guarantee claim, record the invocation and match only what the bank debited after using the margin.
  Undo those debits before taking back the invocation.
- When a loan pays a supplier directly, select the bill first. Enter what the supplier receives in the bill's currency.
  The loan balance shows the equivalent draw in AED.
- To finance a bill with a trust receipt, first present it under the letter of credit. Use a bill in the same currency
  and make sure its unpaid amount fits the documents presented by the financing date.
- Match loan repayments in date order. If you missed one, undo later repayments first and match them again in order.
  Fixed interest is paid down by amount, earliest first. A line that is exactly the next scheduled instalment of a fixed-rate loan is split by the schedule. For anything else
  (a prepayment, an early payoff, less than the instalment, or any repayment of a variable-rate loan), type the
  interest the bank statement shows; the rest repays principal. The loan is repaid when no more than AED 0.01 of
  principal is left, or when you tick **The bank's final settlement of the loan** with its interest. What a final
  settlement leaves of the principal the app shows is booked against interest: instalments matched at the schedule's
  split repaid less principal than the bank took. While an instalment is due more than 7 days later, a settlement
  leaving more than AED 1.00 is refused, as it is usually a prepayment or an ordinary instalment ticked by mistake:
  match it as one. If it really is the bank's early payoff, tick **Book the … of principal it leaves against
  interest**, which shows the amount it will book, and match again. Changing the loan, the interest or the tick asks
  again. If the loan had instalments in earlier Tax Periods, the app shows each period's share of that amount, in
  proportion to the interest its instalments booked, and whether the Corporate Tax return that deducts it (for a Tax
  Group period, the group's) is marked filed here. That is for information: a return may have been submitted outside
  the app. If that return has been submitted to the FTA: where correcting it raises its tax by more than AED 10,000,
  submit a voluntary disclosure within 20 business days; up to that, if you must submit a tax return, correct it in
  the return of an earlier Tax Period that is not yet due or in the return of the period you found it in, whichever is
  earlier, or by a voluntary disclosure if there is no such return. The AED 10,000 threshold applies to the combined
  Payable Tax impact of all errors affecting the same prior Tax Period (FTA Corporate Tax Returns Guide §9.5.1). To
  prepare a voluntary disclosure in the app, mark
  that return filed here first. If it has not been submitted yet, correct it before you submit it.
  The app changes no tax figure for this. Take a share out of the settlement period's taxable income with the
  adjustment **Less: other deductions** only where you add it back, so it is not taxed twice; a share you add back
  nowhere stays taxed in the settlement period. Where you add it back depends on which return covers each period:
  - A share of your own earlier Tax Period, settled in a period of your own: on the earlier return, by a disclosure, or
    under **Errors of earlier Tax Periods** on the settlement period's return or a later one.
  - A share of your own earlier Tax Period, settled in a Tax Group period: you file no return of your own for that
    period, so neither your return of it nor the group's takes the error. Unless a return of your own for an earlier
    Tax Period that is not due yet can take it, submit a voluntary disclosure of the share's return within 20 business
    days; to prepare it in the app, mark that return filed here first.
  - A share of a Tax Group period: the Parent corrects the group's returns as the rules above require, as members do
    not file returns of their own, and no return of your own takes the error. In the app that is a voluntary disclosure of the group's return,
    prepared on the group's page once that return is marked filed here, with the share taken out by **Less: other
    deductions** on your own return of the settlement period (a member's own return of a group period, which the
    group's return reads). Only if the settlement period is one of the same group's, correcting the group's return of
    the share's period raises its tax by AED 10,000 or less across all errors affecting that prior Tax Period (FTA
    Corporate Tax Returns Guide §9.5.1), and no group return of an earlier period is still not due
    (the law corrects such an error in "the Tax Return that has not become due for submission for a previous Tax
    Period or in the Tax Return for the Tax Period in which the error has been discovered, whichever is earlier"), the
    Parent enters the share under **Errors of earlier Tax Periods** in the group's return of that period in EmaraTax
    instead and takes it out there as a deduction too: the two cancel out, so enter neither here, and the group's
    figures here stay equal to the return filed. Above AED 10,000 it is a voluntary disclosure within 20 business
    days.

  If the settlement period's return is already approved or submitted here, reopen it for that if it has not been
  submitted to the FTA; if it has, mark it filed here and correct it by a voluntary disclosure. If it is marked filed
  (for a Tax Group, if the group's return is marked filed), take the amount out by a voluntary disclosure of that
  return instead. Where net interest expenditure exceeds AED 12 million, these adjustments do not go through the interest
  limitation: ask your tax adviser to adjust net interest expenditure instead. The settlement period's Corporate Tax
  return shows the same warning with each share, and a Tax Group's return names a member's true-ups too.
  To undo a drawdown or direct bill payment, undo repayments from the last to the first, then remove the draw.
- **Files on entries**: journals, fixed assets, bank lines, facilities, purchase orders, pay runs and payment batches
  keep their supporting documents.

Details: [BANK.md](../BANK.md), [FACILITIES.md](../FACILITIES.md).

The exchange differences report includes bank transfer spreads on arrival and employee card differences on
approval under accrual accounting or reimbursement under cash accounting. Under cash accounting it leaves out
retention releases and credit applied between your own documents, and counts a cheque when it clears.

### 5.9.2 Cash-flow forecast

Opening cash uses the same cash accounts as the cash-flow statement. A payroll payment recorded for a future
day reduces forecast cash on that date if you have access to payroll totals.

**Accounting → Cash-flow forecast** starts from today's cash and bank and adds, week by week for 13 weeks (or month by
month for 6), what is expected in and out: open invoices and bills by due date, recurring invoices and bills,
approved payroll and the months after it, VAT, excise and Corporate Tax due, loan instalments, cheques waiting to clear,
bank lines and journals you already entered for a coming day (in place of the instalment, tax or salary they pay)
and your own items. Ordinary AED cheques count even before allocation, in place of the open documents, then of the recurring invoices or
bills, of the same customer or supplier they cover; security cheques only once called.
With bank access, sent supplier transfers count net of credits on the execution date. Tick **Customers pay as late as they usually do** to move invoices by each customer's average
delay. **Add an item** for a what-if (a new loan, a large order) or name a **Scenario** to see it only when chosen;
move an invoice's or bill's expected date when you know better. Owners and admins set a **Low-balance alert**: the
dashboard warns of the week the forecast falls below it. Nothing in the forecast is booked. It downloads as CSV,
Excel or PDF and can go into a management pack. Details: [REPORTS.md](../REPORTS.md#cash-flow-forecast).

### 5.10 Stock: batches, serial numbers, bins, landed costs and assembly

- **Stock from your old app.** In the item's Stock tab choose **Opening stock** and enter the quantity and its cost. If the
  opening journal, the old app's trial balance, holds the value of your stock already, tick **Its value is already in the
  opening journal**: otherwise it counts twice. **Inventory → Valuation** shows the books beside the items.
- **Stock value.** In the item's Stock tab choose **Stock write-down or reversal**. Enter a reason and
  negative AED change for a loss. Reverse only the amount still carried on remaining units. A supplier's bill that comes
  later at another price changes that loss, not the value you wrote the units down to, also when its date is earlier. The
  close checklist shows write-downs whose value changed all the same.
- **An entry typed wrongly.** In the item's Stock tab choose **Take back** at the opening stock, receipt, adjustment or
  value change and say why, or **Correct it** there to enter the right figures in the same step. Stock, average cost, cost of sales
  and what you owe follow as if you had been right at once. The item keeps it under **Taken back** with your name and the
  reason. If units were sold in the meantime, stock may show less than zero until you enter the right figures. An entry stays
  once a VAT return is filed or the books are closed for its day or a later one, and so do units that a stock count approved since has counted: correct the stock with an adjustment dated
  today. The price of counted units can still be corrected.
- **The bill of a receipt.** Correct a bill, and a receipt that took a whole line of it takes the new cost, if that line is on the same account. If you delete or
  reverse the bill, the goods are owed again: choose **Link a purchase** at the receipt and pick the right one.
- **Planning purchases.** Enter lead and safety days on the item. **Inventory → Reorder** uses 90 days
  of demand and incoming orders to show when to order. Review quantities before creating draft orders.
- **Duty-paid purchases.** Save the supplier declaration in Files. Select it on the receipt (or on opening stock)
  and enter duty per unit. Keep invoice and batch proof. Check missing evidence warnings before claiming excise relief.
- **Batches and serial numbers.** On a stock item choose **Tracking**: by batch (each batch with its expiry date)
  or by serial number. Receipts then name the batches or serials that arrive; sales, transfers and write-offs name
  those that leave. For batches Fiscenvo suggests **first expiry first out** and never an expired batch. A serial
  can be in stock only once and must be in stock to be sold. **Inventory → Lots & expiry** shows where each
  batch or serial is and its history, and the batches that expire soon; the bell warns about them too.
- **Scanning.** Scan a GS1 DataMatrix code, a batch or a serial number in the invoice and receipt forms or at the
  point of sale: the item is added with that batch or serial.
- **Emirate of a location.** A shop or branch in another emirate than your address gets its **Emirate** under
  **Inventory → Locations**. Sales made from it then go in that emirate's VAT return box (6.2).
- **Bins.** Under **Inventory → Locations** list a location's bins. Receipts and transfers put units into a bin;
  **Move** on the item shifts them between bins of one location. Counts list each bin and batch.
- **Shared counts.** Save your own changes to see the other counters’ entries. If someone changed the
  same cell first, reopen the sheet, check the quantity together and enter the agreed count.
- **Landed costs.** Record the freight, duty, insurance or clearing bill as a purchase as usual. Then, under
  **Inventory → Landed costs**, choose the purchase, the receipts it relates to and how to share it (by quantity,
  value or weight), check the preview and save. The largest fractional shares of a fils receive any
  remaining fils, in line order for ties. On its date the cost moves from the purchase into the stock
  value of the received goods still held; the share of those already sold goes to cost of sales. Recoverable
  VAT, import VAT included, is never added. Manual receipts and landed costs share the available cost in the
  first line's account and dimensions. A bill received before delivery reserves the cost of goods still
  expected on the order. Close a short delivery to release the unused amount. An edit must still cover
  linked receipts, expected goods and landed costs. To delete the bill, cancel its landed cost first.
- **A price the supplier credits.** A volume rebate or a corrected price comes as a credit note: record it with the number of
  the bill it corrects, then choose it under **Inventory → Landed costs** like a freight bill. The receipts of that bill are ticked
  for you; if the supplier used that number for several bills, tick the right ones yourself. What is still in stock gets cheaper; what you have sold lowers the cost of sales.
- **Returns.** Goods that come back on a credit note or a refund return to stock at the cost they left at, not at
  today's average: a sale credited in full leaves no cost of sales. Goods written down before the sale come back at the
  value written down to, and you can reverse the loss as before. Name the batch or serial that came back: freight entered
  later for its receipt then counts as stock.
- **Kits and assembly.** Give an item **components**. Without stock tracking it is a kit: selling it takes its
  components out of stock. If you change the kit between deliveries, a return restores the components
  actually delivered, earliest delivery first. With stock tracking, an **assembly order** consumes the components
  and adds the finished goods at their cost plus any labour you enter; a disassembly does the reverse. If the
  supplier's bill or the freight of the components comes later, the finished goods take the difference.
- **Average cost per location.** An admin can choose, from a date, an average cost per location instead of one
  for the company (Inventory → Locations → Settings). The date must be after every filed VAT period and after the
  closed books. Record each
  transfer’s dispatch and arrival in the order they happen so the right cost follows the stock on the same day.

If you use the cash basis, each part payment of a supplier bill clears the same fraction of the stock
or landed cost. The unpaid share stays in payables. When several receipts share a payment, the first
receipt takes its rounded share and the next takes its share of what remains.

Stock movements, transfers, landed costs, assembly orders and their cancellation are refused up to the last day of a
filed VAT return or of closed books, also in an earlier period not filed yet: they change the cost of later sales.
To end a transfer sent before the period closed, receive it in the open period and send the goods back.

### 5.11 Branches, cost centres and income accounts

To see the profit of each shop, branch, cost centre or department, an owner or admin opens **Accounting → Settings →
Tracking dimensions** and adds a dimension (for example **Branch**) with its values (**Deira**, **Dubai Marina**). Up
to four dimensions can be in use; tick where a value is **required** (sales documents, purchases, journals, bank
lines). Values are never deleted: archive one you no longer use, and earlier records keep it.

- **On documents.** Invoice, purchase, journal and bank lines show a field per dimension. Choose a value, or
  **Share by percent…** to split one line between values (rent 60% Deira, 40% Dubai Marina; the shares must add up
  to 100%). Lines you leave empty take the defaults of the item, then the customer or supplier, then the stock
  location (so the till's sales take their shop's branch). Employees, fixed assets and leases have defaults too: a pay
  run keeps each employee's values of the day it is made.
- **Also carrying values.** A bank rule can name the values of the line it posts (each split its own; once a value is
  archived the rule posts nothing, and **Try on the last 90 days** says so, as it does for a line smaller than the
  rule's fixed amounts); an expense
  claim's receipt has its own values, which the purchase booked on approval keeps; goods leaving on a delivery note
  post their cost of sales in the order line's values, else the item's, customer's and location's. An e-invoice
  re-issued after its branch was archived takes the defaults instead. With **corrections by adjusting entries only**
  on, a posted purchase's or fixed asset's values can no longer be changed: reverse and re-enter it.
- **Reports.** In **Accounting → Reports** choose a **Dimension**, then a value, **Unassigned**, or **A column per
  value**: the profit and loss, trial balance or balance sheet with a column per value, the unassigned part and the
  total. The columns always add up to the whole company; balances and VAT are never changed by a dimension.
- **Budgets.** When creating a budget choose **Budget for** a value: its actual figures are that value's.
- **Custom reports.** Group ledger postings by a dimension.
- **Income accounts.** Add income accounts in **Accounting → Accounts** (for example 4010 Shop sales). Give an item
  its **Sales account**, or choose the **Income account** of an invoice line: its revenue posts there instead of 4000
  Sales. Invoices already issued keep their accounts, and a credit note takes revenue back where its invoice booked
  it. Details: [DIMENSIONS.md](../DIMENSIONS.md).

---

## 6. VAT return preparation and approval

The VAT return (VAT 201) is prepared from your issued invoices, credit notes and approved expenses. You
review it with your team, approve it, file it on EmaraTax and record the filing in Fiscenvo.

### 6.1 Open a return

1. Make sure the tax calendar is set (2.5).
2. Open **Tax**. The **Returns** tab lists **VAT returns** and **Corporate Tax** periods with their due
   dates and status.
3. Open the VAT period.

### 6.2 The boxes

The return follows the EmaraTax VAT 201 layout:

| Box | Source |
| --- | ------ |
| 1a–1g | Standard-rated sales minus credit notes, in the emirate of the establishment that made each sale |
| 2 | Tourist refunds. Prefilled by EmaraTax; a retailer in the Tax Refunds for Tourists Scheme enters them as the portal shows them (6.3), everyone else has 0 |
| 3 | Expenses with treatment Reverse charge (self-assessed VAT) |
| 4 | Zero-rated sales |
| 5 | Exempt sales |
| 6 | Imported goods declared in the return (5.7). EmaraTax prefills this from customs: enter its figure to see it against the imports you recorded (6.3) |
| 7 | Adjustments to imports: a net amount and its VAT, with the customs declaration and the reason (6.3) |
| 8 | Total of outputs |
| 9 | Standard-rated expenses and import VAT paid at customs, recoverable share; with exempt supplies also the shared costs' recovered part (6.8). A purchase that recovers only part of its VAT is in the amount column at its full net value |
| 10 | Recovery of the VAT in boxes 3 and 6, the amount at the full net value as in box 3 or 6 (half of the VAT on AED 1,000,000 recoverable: 1,000,000 and 25,000) |
| 11 | Total of inputs |
| 12–14 | Due tax, recoverable tax and payable tax. A negative box 14 is refundable; then choose whether to request a refund |

Out-of-scope sales are not reported. Domestic reverse-charge supplies you made are shown for
information only; ask your adviser how to report them.

**Sales in several emirates.** Each sale goes in the box of the emirate of the establishment that made it
(Executive Regulation Art. 72(2)). An invoice issued from a stock location with an emirate (5.10) takes that
emirate; otherwise it takes the emirate of your address. When your address and your locations are in more
than one emirate, the invoice editor shows **Place of supply (emirate)**, so you can choose it yourself. A
credit note takes its invoice's emirate. The emirate is fixed when the invoice is issued.

### 6.3 Adjustments

You can enter adjustments while the return is **Open** or **In review**:

- boxes 1a to 1g: negative amounts only (for example a real estate adjustment); bad debts you write off on their
  invoices are added by Fiscenvo (6.9), and the box shows what it includes;
- box 9: any sign. Fiscenvo adds what unpaid bills and cash payments change on top of yours (5.8), and shows it under
  the box. Box 10 has no adjustment column: EmaraTax's VAT 201 has one for the inputs, so every input tax adjustment
  goes in box 9, the reverse charge's too.

Totals are always calculated. Write the reason in **Notes for the team**.

**Figures EmaraTax fills in.** EmaraTax prefills box 2 from the tourist refund operator and box 6 from customs.
Under **Figures EmaraTax fills in**, enter them as the portal shows them, so the return you approve is the one you
file:

1. **Box 2** (only when **Settings → Tax & filing → We refund VAT to tourists under the Tax Refunds for Tourists
   Scheme** is ticked): the amount and VAT, zero or negative. They lower the VAT due.
2. **Box 6**: customs' figure. Leave it empty to use the imports you recorded. When it differs, the return shows
   the difference and the data checks list your imports with their customs declaration numbers.
3. **Box 7**: what completes or corrects box 6, as a net amount and its VAT (either can be negative), with the
   customs declaration and the reason. **Use this in box 7** fills in the difference between your imports and
   customs' figure.

**From your previous app.** Only in the period you moved to Fiscenvo in, when you did not move on its last day. One
return covers the whole period, so take your old app's VAT report from the first day of the period to the day you moved
and enter the amount and VAT of each box, or tick **There were no sales, purchases or imports in these days**. The
figures are added to the boxes, which show how much of them comes from your previous app, and to the tax you pay. The
return cannot be approved before. If you replace the opening by one on another day, enter the figures for the new days. A VAT group's return asks for each member that moved in the period.

**Reconciliation with the books.** Under the boxes, the return compares its VAT with your books: the output VAT
booked to 2100 against box 12 and the input VAT booked to 1300 against box 13. Figures you entered in the return
(adjustments, boxes 2 and 7, corrections) are shown apart, and so is timing: VAT of this return's documents booked
in another period (a date of supply in an earlier period; on the cash basis, sales and purchases not paid yet).
**Reconciled** means nothing is left unexplained; otherwise check the period's documents.

**Corrections of earlier returns.** An error in a return already filed that changes its payable tax by AED
10,000 or less, either way, is corrected in the first return not yet due when you find it. Under **Corrections of
earlier returns** choose **Add a correction** and enter the first day of the return corrected (another day of it is
refused: the corrections of one return are added up), the box, the day you found
the error (optional), the net amount and the VAT of the correction (both negative to reduce), and what was wrong.
The amounts go into the box's Amount and VAT columns, as the FTA's returns guide asks; the FTA Audit File codes them
`OA` (output figures) or `IA` (boxes 9 and 10). The data checks route each period's corrections as the law does:

- more than AED 10,000 of extra payable tax: a voluntary disclosure within 20 business days, not this return;
- more than AED 10,000 less payable tax: not this return either; a voluntary disclosure is the way to claim it;
- supplies moved between different emirate boxes (1a–1g, after adding up changes to each box), or zero-rated or exempt supplies corrected, with no tax difference: a voluntary
  disclosure too (FTA Decision 8/2024);
- a lower tax of AED 10,000 or less: this return takes it, a voluntary disclosure is optional (information);
- found while an earlier return was not due yet: it belongs in that return.

Errors that raise the tax of one return add up: what a filed return corrected already counts towards the AED 10,000, also
when you submit or mark filed a return approved before: take the corrections out then and disclose them.
Another error of the same box can always be corrected or disclosed; the disclosure shows what was corrected before. A VAT
group's errors are corrected by the group, your company's own by your company.

The return cannot be approved while a correction needs a voluntary disclosure: remove it and disclose it on
EmaraTax.

**Income outside invoices.** Income you post straight from a bank line to an income account (for example
interest on a loan you gave to 4100 Other income) has a VAT treatment: out of scope, in no box (the default: interest your
bank pays you, dividends, insurance payouts), exempt in box 5 (interest on loans you give) or zero-rated in box 4. Choose
it when you post the line. When the return says bank lines are exempt because no treatment was chosen, open each one, undo
it and post it again with the right one. A standard-rated sale needs a tax invoice: issue it and match the line. Journal entries cannot post to the
VAT accounts 1300 and 2100, because the return could not show that VAT.

### 6.4 Data checks

Fiscenvo checks the period's data and lists what it finds:

| Check | What to do |
| ----- | ---------- |
| Draft documents dated in this period | Issue them or delete them. Drafts are not in the return. |
| Standard-rated expenses without a supplier TRN | Add the TRN, or set recoverable VAT to 0. |
| Expenses whose VAT is not 5% of the net amount | Correct the amounts. |
| Input VAT claimed on blocked categories | Set recoverable VAT to 0 for entertainment and vehicles, unless your adviser agrees otherwise. |
| Invoices to business customers without a TRN | Add the customer's TRN if they are registered. |
| Issued invoices not yet sent as e-invoices | Send them to your ASP (from 1 January 2027). |
| Foreign-currency documents without an exchange rate | Add the rate. |
| Expenses pending approval in the period | Approve or reject them. |
| Purchases dated after today | Correct the date: a mistyped year leaves them out of every return. |
| Domestic reverse-charge supplies made | Nothing: they go in no box, the buyer accounts for the VAT (6.10). |
| Reverse-charge supplies without the buyer's declarations | They are standard rated: charge 5% with a debit note, or record the evidence if you have it (6.10). |
| Invoices unpaid more than six months after their supply | You can write them off and claim their VAT back (6.9). |
| Payments received on invoices written off | Nothing: their VAT is due again and already in box 1 (6.9). |
| Exports not shown to have left within 90 days | Record the export evidence, or charge 5% with a debit note (6.11). |
| Stock or fixed assets still owned when your VAT registration ends | What you own on the last day counts as supplied at its cost: issue a deemed supply invoice dated on that day. Not for goods whose purchase VAT you never recovered, exempt supplies or capital assets already adjusted; VAT of up to AED 2,000 on all deemed supplies of 12 months is not due. |
| Goods missing from a designated zone | They count as imported into the UAE: record the import if no VAT was paid on them yet (5.7). |
| Goods sold at 5% between designated zones | Check the category: such goods are outside the scope while under customs control (6.12). |
| Shared-cost VAT, but the percentage cannot be worked out | Choose what the period's purchases are used for (6.8). Nothing is recovered until the yearly correction. |
| Imports under customs suspension or in a designated zone | Record the release when the goods enter the UAE (5.7). |
| Income booked by manual journals | Each journal crediting an income account in the period is listed: a standard-rated sale needs a tax invoice. |
| Box 6 differs from customs | Check your imports against the customs declarations and enter the difference in box 7. |
| Corrections that need a voluntary disclosure, or found late | See **Corrections of earlier returns** (6.3). |
| Bills whose input VAT this return takes back or recovers | Information: unpaid six months after their due date, written off by the supplier, paid later or paid in cash above the limit (5.8). The amounts are in box 9's adjustment column (box 10 has none) and in **Unpaid bills and cash payments**. |
| Input VAT not recovered: paid in cash above AED 100,000 | Check how the purchase was paid; if it was paid by bank, record that payment (5.8). |
| Cash supplies of 12 months above AED 1,000,000, paid partly in cash, or cash purchases that look split | Ask your adviser: the law does not say how these count, so Fiscenvo recovers the VAT and warns. An earlier bill paid in cash can trigger review in the payment period. A late invoice can trigger review on receipt if its supply takes a prior twelve-month total over the limit. Above AED 1,000,000 the return can be approved only once **Cash supplies over AED 1,000,000 in 12 months reviewed** is confirmed in the team checklist, with the adviser's decision as the note. |
| Input VAT without the tax invoice on file, typed in instead of the e-invoice received, or a reverse charge or import without its documents | Attach the supplier's invoice (and the customs declaration number for imports), or convert the e-invoice received. |

### 6.5 Review and approval

1. **Request review** (accountant, admin or owner). The status becomes **In review**, and owners,
   admins and accountants are emailed.
2. **Confirm the Team checklist.** An accountant, admin or owner ticks each item, with an optional
   note:
   - all sales invoices and credit notes for the period are issued;
   - all purchase tax invoices and expenses are recorded with supplier TRNs;
   - imports and reverse-charge purchases are recorded;
   - bad debts and other adjustments are reviewed;
   - figures are reconciled with bank statements and the ledger.
3. **AI review** (optional). If AI is switched on, the assistant reads the figures and an anonymised
   list of documents and reports findings. It never approves or files anything. In a large period it sees at most
   300 sales documents and 300 purchases: those the data checks flagged first, then the largest. The review says so
   ("The AI saw 300 of 812 purchases… AED 48,211.75 of documents were not shown to it"); the return's figures and
   data checks always use every document.
4. **Approve** (owner or admin). Every checklist item must be confirmed first. Changes not saved yet are saved
   before you are asked, so the figures you approve are on screen. Approval freezes a snapshot of those figures and
   records who approved and when.

Each change names the return as your screen shows it. If another member saved, approved or reopened it meanwhile,
or the figures changed since your screen showed them (an invoice issued in the period), your change is not made:
the return is shown as it is now, with a message, so you check it and try again. The same holds for **Submit to tax integrator** and
**Mark as filed**: the approval your screen shows is the one filed.

If data changes after approval, the return shows "Figures changed after approval. Reopen and approve
again before filing." An owner or admin chooses **Reopen**, and the return goes back to **Open**.

**Excise goods.** Enter the physical delivery address on each sale, including a UAE collection by an
overseas customer. Set **Stock release date** to the day goods left the warehouse. If you leave it blank,
the invoice uses the delivery date, then the supply date, then the issue date for stock and Excise.
For goods sent abroad, mark the export and record its evidence on the invoice.
A sale from a designated zone counts as a release until the export is evidenced. Use stock transfers
between warehouses and record the actual batch on any goods return. The deduction follows the units
from their original receipt and is available only once. Select the supplier declaration when recording
duty paid on a purchase. Files keeps that version even when you upload a replacement.

### 6.6 Filing

The dashboard links to the earliest outstanding VAT, Corporate Tax or Excise deadline. In **Practice**, the deadline sort, overdue and review filters also include Excise.

There is no public FTA filing interface, so the default is manual filing:

1. Choose **Export JSON**, **Export CSV**, **XLSX** or **XML**. The figures are in EmaraTax box order;
   every file names your company and TRN, the tax period and the Fiscenvo version, and, once the
   vendor is certified, the vendor's name and FTA registration number.
2. File the return on EmaraTax: type the figures in, or upload EmaraTax's offline template filled by Fiscenvo
   (below).

Every return file carries a **seal** that only the Fiscenvo server can make: the VAT return, the Excise
return (EX200) and the Corporate Tax pack with its transfer pricing schedule, in every format. To see
whether a file was changed after it was exported, open **Tax → Check a return file** and choose the file:

| Answer | Meaning |
| ------ | ------- |
| Unchanged | Exactly as it was exported |
| Changed | Edited after export: export the return again |
| Sealed by another Fiscenvo server | Exported by another installation; check it there |
| No seal found | Not exported from Fiscenvo, exported before files were sealed, or saved again in another program |

Opening a file in a spreadsheet program and saving it rewrites it, so keep the file as downloaded. The
files are not encrypted: the FTA has not published an encryption scheme for return files
([TAX-FILING.md](../TAX-FILING.md#return-files)).

Every file is also **signed** with this installation's key, which anyone can check without Fiscenvo's server: give
your auditor the public key from **Settings → Preferences → Signing key for return files**, and they run
`fiscenvo verify-seal --key <key> <file>` (for an FTA Audit File, add its `.seal` file). Only files of the vendor's
hosted service also prove who made them; a signature of your own installation proves the file is unchanged since
it was exported.
3. In Fiscenvo, choose **Mark as filed** (owner or admin). Enter the **FTA reference number**, the
   date filed and, if paid, the date paid. You can prepare a return early. Submit it or mark it filed after the
   reporting period ends. The filing date must follow that period and be no later than today in the UAE.
   If the books changed after approval, Fiscenvo refuses unless you
   tick that the approved figures were filed on EmaraTax; the changes then go into a later return. While a
   return is being marked filed, nothing new can be recorded in its period.

**EmaraTax offline template.** Instead of typing each box, an accountant, admin or owner can let Fiscenvo fill the
template EmaraTax offers for the return:

1. In EmaraTax, open the VAT 201 return of the period and download the offline template.
2. On the approved return in Fiscenvo, under **Upload to EmaraTax with its offline template**, choose **Choose the
   template** and pick the downloaded file. Fiscenvo writes every box from the approved return, answers the refund and
   profit margin scheme questions and downloads the filled file (`VAT201-<TRN>-<start>-<end>.xlsx`). A copy is kept in
   **Files → Tax archive** with the return.
3. In EmaraTax, upload the completed template, check boxes 2 and 6 (EmaraTax fills them from the tourist refund
   operator and customs, so the template's totals leave them out until then) and submit.

Box 1a to 1g adjustments (bad debt relief) go into the template as positive numbers, as the template subtracts them.
Fiscenvo refuses a file that is not this template, or a template whose layout EmaraTax has changed, rather than fill
the wrong cells: download the template again or type the figures in.

If your company uses an FTA-approved tax integrator, an admin sets it in **Settings → Tax & filing** (an installed
filing plugin allowed to file is listed there too).
Then **Submit to tax integrator** sends the approved figures, and the integrator's answer updates the
status. A **filing plugin**'s answer is only shown: when it reports the return filed, an owner or admin chooses
**Confirm filed**, which opens **Mark as filed** with the plugin's reference, so the figures are checked as for any
filing before the period locks. When it reports the return rejected, reopen the return to correct it.

| Status | Meaning |
| ------ | ------- |
| Open | Being prepared |
| In review | The team was asked to confirm the checklist |
| Approved | A snapshot is frozen |
| Submitted | Sent to the integrator |
| Filed | Filed with the FTA; the period is closed for what the return reports |

### 6.7 After filing

- The dashboard's VAT estimate follows the current period. The deadline card shows the earliest
  unpaid return and the amount still outstanding after payments and credits.
- The VAT period is closed for what the return reports (section 10). Its bank lines, payments and salaries are still
  recorded until the books are closed.
- A return the FTA has is not reopened.
- Did you mistype the reference or the date? An owner or admin chooses **Correct reference or date** on the return and gives
  a reason. The figures stay as filed.
- Was it marked as filed by mistake, although it was never filed? An owner or admin chooses **Take back** and gives a
  reason. The return is approved again as before and its period opens (for a VAT group, for every member). Its assessment
  leaves the FTA account and its files stay in the tax archive, marked as taken back. Fiscenvo refuses while a later
  return of the tax is filed, a disclosure or correction of it exists, the books are closed over the period or your
  integrator confirmed the filing. Payments recorded against the return are listed: remove them first. This works for VAT,
  Excise and Corporate Tax.
- Corrections go into a later period: a net difference up to AED 10,000 in a later return, above that
  a voluntary disclosure (6.13).
- The return's **Payment** card shows what it owes the FTA, what came from your credits and what is still
  outstanding, with an estimate of the late-payment penalty (14% a year, charged monthly from the day after the due
  date; for VAT and Excise charges before 14 April 2026 the earlier 2%, then 4% a month). An owner or admin records the payment there, or categorises the bank line to **2100 VAT payable** (2150
  Excise, 2600 Corporate Tax) and picks the return it pays. Until it is paid, the return stays **overdue** on the Tax
  page and you get one reminder email.
- A VAT or Excise return's audit file with its seal, its return files, the filled EmaraTax template (if one was made)
  and the audit trail are kept in **Files → Tax archive** (Tax → Archive lists them; owners and admins only, like the
  audit trail). Look for the **Managed** label in Files. The archive keeps each file for at least seven
  years after the UAE calendar year of its latest version, and never less than seven years after the end of the
  Corporate Tax period that version falls in. You can extend that period in folder settings.
  For a large audit trail, download the first CSV and all its numbered parts. You can check the seal on each
  file separately. If you close more than five years at once, the folder holds consecutive FTA Audit Files and
  their seals covering all the newly closed days. After an upgrade, check the access and retention of any older
  unmarked archive in Files. Choose **Archive again** on a filed return to add a protected copy to the managed
  archive. If the files of a filed return or of closed books could not be saved, a notice names the period; they are
  saved when an owner or admin next opens the company.

**Tax → FTA account** lists every filed return and disclosure with what it owes, your **credits** (a return
with a negative payable, an overpayment, a credit from before Fiscenvo) and your **refund applications**. The FTA
uses a credit against tax and penalties, oldest first. If you request a refund in VAT201 Box 15,
the account reserves only the balance after these offsets. The usual limit is five years from the end of the period.
For a balance still held by the FTA that expired before or during 2026, apply for a refund or use the credit
by 31 December 2026. A credit arising in the last 90 days or later can have a longer refund deadline. For
a balance brought forward, enter the date the credit actually arose and indicate any FTA decision.
The account shows a separate refund date when it differs and emails you 90 and 30 days before expiry. Choose **Record** (owner or admin) for a
payment, a penalty the FTA charged, a credit from before Fiscenvo, a credit the FTA used elsewhere, or a refund
applied for, decided or received. For a refund application, **Largest input tax** on the return exports the
largest positive claims after allocation and bill adjustments. A group schedule identifies each member by company ID. Each offset or refund needs available credit on its own date. If an
entry is wrong, correct dependent refunds and offsets before removing their source.

Every step is in the audit log: `filing.updated`, `filing.review_requested`, `filing.checklist`,
`filing.approved`, `filing.reopened`, `filing.exported`, `filing.template_filled`, `filing.submitted` and
`filing.filed`.

> Screenshot: a VAT 201 return with the boxes, data checks, Team checklist and Approve button

### 6.8 Partial exemption (exempt supplies)

If you also make exempt supplies (residential rent, bare land, local passenger transport, some financial
services), only the VAT on costs for your taxable supplies is recoverable.

1. An owner or admin opens **Settings → Tax & filing → Input VAT recovery** and answers **Yes, exempt supplies
   too**. If the FTA approved another percentage for you, enter its reference, the percentage and the first day
   it applies. For a renewed approval enter its own first day: earlier periods keep the one they had, listed under
   **Earlier approvals**.
2. On each purchase, choose what it is **used for**: taxable supplies only (VAT recovered), exempt supplies only
   (VAT not recovered, part of the cost), or both (shared costs).
3. The VAT return recovers the shared costs' VAT at the period's percentage, rounded to a whole number, and shows
   the calculation in the **Partial exemption** card.
4. In the first return of each tax year, Fiscenvo recalculates the past year as a whole and puts the difference in
   **box 9, adjustment column**. Your own box 9 adjustment is added to it.

From tax years starting after 1 October 2027 the percentage divides taxable supplies by all supplies. A sale made
outside the UAE that would be taxable if made here counts as taxable: on its **Out of scope** invoice line, tick
**Supply made outside the UAE that would be taxable here** (Decree-Law Art. 54(1)(b)). Other out-of-scope sales count
for nothing.

**Tax years that end early.** Your tax year follows your VAT periods. If you deregister, join or leave a tax group,
transfer your business, or the FTA sets another year end, open the same settings, go to the step **Tax years** and
add the last day of the shortened year (the last day of a VAT period) with the reason. The yearly correction then
covers the shorter year and goes in the first return after it; after deregistration it goes in your final return.

**Actual use.** After a tax year, compare the standard result with a calculation that reflects the actual use of your
shared costs, using one of the FTA's special methods (outputs, transaction count, floor space or sectors). In the
step **Tax years**, add an actual use: the last day of the tax year, the method and the percentage it gives (for
outputs, leave the percentage empty and Fiscenvo divides the year's taxable supplies by all supplies). When the two
differ by more than AED 250,000 (less for a shorter year), Fiscenvo adds the difference to box 9's adjustment with
the yearly correction, and the **Partial exemption** card shows both.

**Capital assets scheme.** A business asset that costs AED 5,000,000 or more without VAT and lasts 5 years or more
(10 for a building) is a capital asset: its VAT recovery is corrected each tax year for 5 years (10 for a building)
when its use changes.

1. Record it as a capital purchase (or add it in **Accounting → Fixed assets**), then open it in the fixed asset
   register and tick **Under the VAT capital assets scheme**. The register suggests it when the cost and life
   qualify. Tick **A building** for 10 years. Year 1 normally follows acquisition. Choose first use for
   internally developed assets or those owned before VAT registration. Check the selected basis on existing assets.
2. Fiscenvo combines the VAT on all lines of the asset purchase and includes eligible bank payments
   made in its first year. A building used equally for taxable and exempt supplies by input VAT starts
   with 50% recovery. For an asset added by hand, enter both the input VAT and the first-year percentage.
3. When the asset's use changes (for example a commercial building let as housing from year 3), add a **change of
   use** from that year.
4. If you sell or dispose of it before the end, say how the sale is taxed: the remaining years count as that use,
   and their correction goes in the return of the sale. If a credit note later takes the whole sale back, that
   return stays as filed: the correction is reversed in the return of the credit note's period (rows marked
   *reversed*), and the asset's years are corrected again as they end.
5. If it goes with a transfer of your business (no VAT on it), record the sale and fill in **Went with the business
   on** instead of the treatment: you correct the year of the transfer in that return, and the buyer the years after.
   The buyer adds the asset by hand with **Received with a business: continues at year** and the seller's VAT on the
   asset and first-year percentage. Joining or leaving a VAT tax group needs no change on the assets: record the
   year end in the step **Tax years**, and the years while you are in the group are left to the group's return.

Each year's correction (a tenth or a fifth of the VAT, times the change in the recovery percentage) is added to box
9's adjustment in the first return of the next tax year and listed in the **Partial exemption** card; the ledger
books it on the same day. The rules and sources are in TAX-FILING.md, "Partial exemption" and "Capital assets
scheme".

---

### 6.9 Bad debts

When a customer does not pay, you can write the invoice off as a bad debt and take its VAT back (Federal Decree-Law
No. 8 of 2017, Art. 64). Open the issued invoice; the **Bad debt** card shows from when this is possible: more than six
months after the date of supply, once the return of that supply's period is filed and the FTA account shows
the liability settled. A pending submission does not qualify. For an invoice from the app you used before, Fiscenvo asks
you to confirm that the VAT return it was in was paid, unless that return was filed from Fiscenvo.

1. **Tell the customer.** Choose **1. Tell the customer**, check the amount and, if you like, **Email it**. Fiscenvo
   makes a notice in English and Arabic with the invoice number, date, amount written off and VAT in AED after credits, keeps it in
   **Files** with the invoice and emails it through your mail server.
2. **Write off.** Choose **2. Write off and claim the VAT**, give the date (also the date of the claim), the amount
   (all that is owed, or part of it), the day you told the customer (on or before the write-off) and a reason. What a
   credit note of the invoice credits cannot be written off: its VAT was already reduced; apply the credit note to the
   invoice first.

The VAT share of the amount goes into the adjustment column of the invoice's emirate box (1a to 1g) of the return for
that date, and your books move the amount out of receivables into **6950 Bad debts**. The customer no longer sees it
as owed, and no reminders go out. If the customer pays later, record the payment as usual: what the payment brings back
beyond any part still open makes its VAT due again in that period. After your last day of VAT registration a write-off
claims no VAT: the whole amount becomes a bad debt. **Cancel write-off** takes a mistake back while its
period is open. *Tax → VAT registers → Bad debts* lists every write-off and recovery.

### 6.10 Domestic reverse charge

Precious metals and stones, electronic devices, hydrocarbons and metal scrap sold to a registered buyer who resells
them or uses them in production are reverse charged: you show no VAT, report them in no box, and the buyer accounts for
the VAT. This only applies when, before the date of supply, the buyer gave you its written declarations and you checked
its TRN with the FTA's TRN verification tool. On the customer, under **VAT rules**, record **Tax registration number
verified on** and the **Reverse charge declarations received** (the goods, the date, until when); attach the signed
copies to the customer in Files. The dates must be earlier than the supply day. When you change a customer’s
TRN, save it and record fresh verification and declarations for that registration. Metal scrap is declared for each supply: the invoice asks for the date its declarations
were received. Without them Fiscenvo refuses to issue the line (charge 5% instead), unless **Settings → Tax & filing → Reverse
charge sales without declarations** is set to flag them in the VAT return. Metal scrap supplied before 14 January 2026 and
electronic devices before 30 October 2023 are always taxed at 5%. Record the declarations you give your own
suppliers on the supplier.

### 6.11 Exports

A zero-rated export of goods must leave the UAE within 90 days of the supply, and you keep the proof: the customs
declaration with the waybill or manifest, a shipping certificate with official evidence of exit, or the customs
declaration of a customs suspension. On the issued export invoice, the **Export evidence** card shows the deadline;
**Add evidence** records the date the goods left and the documents (attach the files to the invoice), and an extension
the FTA allowed; goods that left after the deadline are taxed all the same. The bell reminds you from day 60. Past the
deadline without evidence, the VAT return flags the export:
it is taxed at 5%: **Charge 5%** issues a credit note for the zero-rated goods and a debit note for the same price plus
the VAT, so the customer owes the VAT more and nothing twice. For excise goods the same evidence makes the export's excise
deductible. In the invoice editor, an export can also carry its customs declaration, its Incoterms rule and each good's
country of origin for the e-invoice.

### 6.12 Designated zones, margin scheme records and tax-free tags

- **Designated zones.** If your establishment is in a VAT designated zone, name it under **Settings → Company → Tax**;
  name a customer's under **VAT rules**. The invoice editor then suggests each line's category with the reason (goods
  between zones outside the scope, goods into a zone at 5%, services at 5%), which you can apply or ignore, and the
  e-invoice is marked as a free-zone transaction.
- **Profit margin scheme.** On a margin-scheme line, **Bought with** links the purchase of the goods and the costs of
  buying them whose VAT you did not recover; issuing sets the purchase price from them. *Tax → VAT registers → Margin
  scheme stock book* lists every good bought and sold or on hand. For goods bought from someone not registered, open the
  purchase and choose **Purchase invoice (margin scheme)** to print the invoice the seller signs.
- **Tax-free tags.** A retailer in the Tax Refunds for Tourists Scheme enters the tourist's **Tax-free tag** on the
  invoice (more options) or at the point of sale (when paying). A tagged sale needs at least AED 250 of goods excluding
  VAT; items marked **Outside the Tax Refunds for Tourists Scheme** do not count. *Tax → VAT registers → Tax-free sales*
  lists them for the operator's statement.

### 6.13 Voluntary disclosures

An error of a filed return that changes its tax by more than AED 10,000 (or moves supplies between emirates, or
misreports zero-rated or exempt supplies) goes to the FTA as a voluntary disclosure within 20 business days of
finding it. The five-year limit runs from the end of the period reported, including the days a VAT
group member reported separately. If the time has passed, check the original filing and any refund
application before proceeding. The exception for an overclaimed refund requires an eligible application
on which the FTA has yet to decide. Select the application on the saved draft and check the new deadline.
If you are recording a disclosure already submitted, use its actual submission date.
For reductions from 10 November 2026, confirm whether the FTA assessed the return and enter the assessed
Payable Tax if so. A disclosure cannot take the tax below that amount. Check whether to seek an assessment
review within 40 business days of notification (Tax Procedures Law Art. 28).

On the filed return choose **Prepare a voluntary disclosure**.

1. Add a row for each box, with what it changes by (the net amount and its VAT; Excise: value and tax; Corporate
   Tax: income before the interest limit and loss relief), say why the return was wrong and when you found the error.
   For a missed sale include **both** the change to income and a separate **Revenue** row. Check the revised
   interest carry and Small Business Relief. For a cost adjustment alone leave revenue unchanged. Correct an
   active Qualifying Free Zone Person’s return in EmaraTax after reviewing its income allocation and status.
2. Choose the account the extra tax is booked against (an expense account, or 1310 Input VAT suspended when
   it recovers deferred input tax), or *Nothing* when the books are already right.
3. Fiscenvo shows the figures previously declared and the corrected ones, the tax difference, the deadline and the
   penalty: 1% of the difference for each month or part since the return's due date, 15% more if the FTA had
   already notified a tax audit. A VAT or Excise disclosure submitted before 14 April 2026 shows the earlier rule:
   5% to 40% by the years since the due date, or 50% and 4% a month after an audit notice. The 4% a month runs to
   the day the FTA's tax assessment was received: enter it under **Tax assessment received on**; until then the
   penalty is marked *Estimate*.
4. An owner or admin approves it (changes not saved yet are saved first, then a confirmation), you file it on
   EmaraTax (export it as PDF, XLSX, CSV or JSON for the figures), then choose **Record as submitted** with the
   EmaraTax reference and the day it was submitted, which shows the penalty for that day before you confirm (an
   earlier day may fall under the earlier rule; a disclosure changed after approval is saved and approved again
   first; one another member changed, approved again or assessed meanwhile is shown again to review instead). When
   another disclosure of the same return is submitted first, the approved one starts from its figures: it says "The
   figures changed since this disclosure was approved" and is approved again before it is recorded. It is final from
   then on: its tax is due 20 business days later and appears in the FTA account under its reference, the penalty is
   booked on 7370 Tax penalties, and a later return cannot correct the same box again. An estimated penalty can still take the
   assessment's day once it arrives (**Record the assessment**): the rest of the penalty is booked that day.

A Corporate Tax disclosure that leaves less of a Tax Loss transferred to another company of the group names that
company with the amounts filed and corrected: its own return needs a disclosure too.

A Corporate Tax disclosure recalculates the foreign tax and R&D credits. If the corrected tax uses less R&D credit,
the unused amount carries forward. You can submit a change to the tax even when credits keep the payable at zero.
It also works out the tax losses again: a correction that turns income into a loss, or changes a loss or the losses
used, shows the corrected losses and carries them into the next open return, even when the tax does not change. If
a later return was already filed with the old losses, the next open return names it in a warning: it may need its
own disclosure, which then starts from the losses that reach it now. Losses given back keep the year they arose in,
and a year whose ownership changed by more than half passes none on.
A second disclosure starts from the last submitted figures. When the corrected tax uses more R&D credit than a later
filed return left, the disclosure lists that return: it needs a disclosure of its own. The same credits count when an
error of an earlier year is corrected in a later return: the tax difference is what the earlier year would really have
paid, plus what later filed returns lose of the credit they used, counting the credit the earlier year has now and what
a year never approved in between uses. When a company that gave you a tax loss corrects its return and can give less,
its disclosure names your company: in your own disclosure choose **Losses received from a group company**, pick
that company under **From** and enter the reduction as a negative amount, at most what is left of its transfer. The
disclosure shows each transfer received before and after. An error of an earlier year corrected in a later return is
not charged the R&D credit a later return already lacked because of an earlier disclosure.

Tax → **Disclosures** lists them all.

When recovery uses the ratio of taxable to total supplies, fixed asset sales are excluded. A disposal recorded
only in the register appears among the excluded amounts and leaves your other supplies unchanged.

### 6.14 VAT registration thresholds and deferred input VAT

The **Tax** page compares your taxable supplies of the last 12 months, including zero-rated bank income less refunds,
with the VAT thresholds: above AED 375,000 a
company not registered must apply within 30 days, above AED 187,500 it may register voluntarily, and a registered
company below AED 187,500 for 12 months checks deregistration within 20 business days. Supplies or taxable
expenses expected above AED 187,500 in the following 30 days qualify for voluntary registration and exclude
mandatory deregistration on low turnover. The forecast
counts sales recorded for the next 30 days, including draft invoices. If a commitment such as a signed contract
established the expectation earlier, record the date in the company's tax details. The registration deadline
runs from the first trigger, even once the sale date passes, and moves to the next business day from a weekend or holiday.
In a VAT group the representative's card counts all members together.

**Registered with effect from an earlier day?** The first return lists the sales you billed without VAT since that day.
For each choose what it was: taxable with the VAT inside the price, taxable with the VAT on top, zero-rated, exempt, or
outside the scope. **Declare them** issues a credit note and a debit note for the first four, dated today; the tax counts in
this return. You can approve it once every sale has an answer.

Supplier checks help show that you could not have known of tax evasion in the supply chain.
For an individual you can record a phone call before supply. A trade licence, online map and bank
IBAN letter can support the company, premises and account checks respectively (FTA VATP048).

**Settings → Tax & filing → Keep input VAT out of box 9 until the supplier and the supply are verified** (off by default)
makes the VAT return wait for the supplier and supply checks of FTA Decision 13/2026: the input VAT of a purchase
that needs them stays out of box 9 until they are complete, and comes back in the first open return due after that.
A filed return never changes. A bill to be paid in cash above AED 100,000 claims no input VAT until it is paid another
way; from that day it waits for the checks the same way. With partial exemption, a purchase's share of the annual
wash-up waits with it too: the return that reports the wash-up leaves it out while the purchase is not verified, and
the return in which the purchase is released claims it.

### 6.15 VAT groups, e-commerce by emirate and stockpiling

**A VAT group** files one VAT return for all its member companies, through the representative member.

1. Open **Group reports** in the account menu and pick (or create) a group that holds exactly the companies of the
   VAT group. You must be an owner of every one of them.
2. Open **VAT group**, choose the representative member and enter the group TRN from the certificate.
3. For each member enter its first day in the group (and, when it leaves, its last day), as the FTA approved them.
   Each member needs its tax calendar and its own TIN in its company profile. From its first day in the group it takes
   the representative's VAT periods. A company added later joins after the last group return filed, never into it.
4. From then on, invoices carry the group TRN. Sales to another member have no VAT and are not sent as e-invoices
   until the end of 2028; record purchases from another member as out of scope.
5. Prepare, approve and file the return, and export the FAF, from the representative member. Filing it closes the
   period in every member for what the return reports (10.1).

When the members have different owners, an owner of each other member can open **Settings → Tax & filing → VAT group return**
in that company and tick **Let the representative prepare the group return**: the representative's accountants (and
its API tokens) can then prepare and file the group return and FAF without that owner signed in. Untick it to end it
at any time.

Joining ends a member's own tax year for input VAT. The yearly correction of that year is in the group's first return
with that member, in the adjustment column of box 9, one row per member. If that return was filed without it, the checks
of the group's next returns name the amount to correct.

Input VAT used for both taxable and exempt supplies is recovered at the group's percentage. Once the representative
approves a group return, each member's own books and bills show what the group recovered of its purchases, and its
share of the group's yearly adjustments; a member that leaves keeps that for its purchases from its time in the group
and uses its own percentage after. The tax year that ends when it leaves belongs to the group: the member's own next
return does not wash it up again, and when the group's return washes that year up, the member that left keeps its
share of it (read with its owner's key or permission, like the other members) and its books post it. Each member's
books post only the group's figures for a year the group washes up, never their own as well. When the whole group
ends (the representative leaves), the group's last return washes its last year up on its last day.

A member that joins or leaves on a day the FTA set within a VAT period files its own return for its other days of
that period: its tax calendar, the return and its export show those days. Input VAT deferred until the supplier is
verified is released by whichever part of the next period is still open when the checks are done, whether the
group's or the member's own return is filed first.

For a VAT group joining date inside a period, the separate return through the day before joining is due 28 days after
that day, adjusted for weekends and holidays. Check any specific deadline given by the FTA.

A member's backup restored into a new company keeps its books as they were: what the group's approved returns gave it,
what the group's filed returns deferred until the supplier is verified, and the periods they closed. The restored company is not
in the group; register it again from the first period not filed yet. Its days in the group stay what they were, restored
or registered again: its tax years still end where its membership did, its own return of a period the group reported in
part holds only its other days (the periods the group reported in full stay the representative's), archiving its
returns again makes the audit file of the days they reported, and a filed capital asset year in the group keeps its use.
When the whole group has ended, an error found in one of its returns is corrected by a voluntary disclosure (the
group has no later return left), which names the group's TRN.

A supplier's e-invoice received after joining for a supply made before (its date of supply is earlier) stays taxable:
the purchase keeps that date and is recovered as a supply from outside the group.

The group is one taxable person for supplier checks too (FTA Decision 13/2026): what the members bought from a
supplier while in the group decides whether a purchase from it needs checks, in the group's return and, once that
return is approved, on each member's own screens. A member's purchases from before it joined count only for its own
days outside the group.

On the same page, **Intercompany reconciliation** compares what each company owes the other on the report date and
lists documents that only one side recorded; **Create purchase draft** puts a sale into the buyer's purchases inbox
to review and convert. When the buyer's stock receipt is linked to that purchase, the group report keeps the
seller's margin out of profit until the goods are resold outside the group.

**E-commerce above AED 100 million.** If your taxable e-commerce supplies passed AED 100 million in a calendar year,
open **Settings → Tax & filing → Input VAT recovery** and, in the first step, add that year: the date it was passed,
the amount and the Qualifying Registrant confirmation. For the next two years your e-commerce invoices are reported
in the emirate of the delivery address, and each emirate's box shows e-commerce and other supplies separately. Check
**E-commerce invoices without a UAE delivery emirate** before you approve. The VAT summary excludes sales between members from their effective group dates and lists any such documents with VAT for correction. It also uses the delivery
emirate for sales in these reporting periods. For a correction or voluntary disclosure in boxes 1a to 1g, tick
**E-commerce supply** for online sales. Enter in-store sales separately.

**Stockpiling (EX203D) and sugar reports.** When an excise rate rises, open that month's excise return, add each
product you held under **Stockpiling (EX203D)** with the excise tax already paid per unit, any units to exclude and
whether your stock records are audited, and save: box 5 is worked out. For a sweetened drink with less than 8 g of
sugar, upload the laboratory report to Files and pick it on the product with the day the FTA accepted it; until then
the highest rate applies. When you export those goods later, box 7 gives back the tax of the approved schedule too, shared
over all units you held. If you left units out and export only those, correct box 7 by hand. Once a later month that gave back
this tax is filed, the schedule cannot be reopened: correct it by a voluntary disclosure or in a later return.

## 7. Corporate Tax

Fiscenvo prepares a Corporate Tax computation for each financial year from the ledger. It is a
starting point for your tax adviser, not a filed return and not tax advice. The rules and their legal
sources are in [CORPORATE-TAX.md](../CORPORATE-TAX.md).

Confirm audited financial statements before approving or filing a positive R&D claim. In a Tax Group, confirm this for each claimant.

For a natural person, confirm turnover for earlier years flagged on the return. Until confirmed, their revenue and accounting basis still count, but they neither create nor use tax losses.

Enter the reversal of a UAE dividend as a negative dividend in the participation register. It increases income on line 8.

Enter only Corporate Tax losses from taxable periods in opening balances. Check dates flagged on the return. For a Tax Group, declare only a member's losses from its own Tax Periods. A loss from before its first one is left out when the member leaves. A carried loss may show 1 June 2023 for an unknown original date, or the day before joining for a pre-grouping balance. Keep the underlying loss schedules.

For Free Zone de minimis, classify asset sales on the invoice at their full proceeds excluding VAT.

For each error of an earlier period, enter its gross revenue increase separately from the taxable income increase. Enter zero for unchanged revenue. Even a sale in a year without relief can affect this or a later election. Enter the omitted amount only. If the error leaves the tax of its own year unchanged, the return adds only the tax losses the error uses up, and nothing if there are none. The earlier return itself still has to be corrected with the FTA. If relief falls away and tax becomes due, the return includes the whole positive corrected income once. If the year is a loss without the relief, the app says so: correct that year with a voluntary disclosure instead, because only that carries the loss forward. All errors of one year count together towards the AED 10,000 limit, including those in returns you have already filed. A disclosure then starts from the year with those errors. If the corrected revenue is above AED 3 million, the app also names the later filed years that took the relief: each needs its own disclosure, with a zero change if its figures were right. Check the relief decision and remove errors requiring voluntary disclosure before submitting that disclosure.

For years beginning from 2027, IFRS for SMEs means the third edition. Review revenue under the five steps
in Section 23 and prepare the financing liability reconciliation separately in the notes. The lease model continues.

From 2026 enter turnover at arm’s length. Record market income on related-party rows for the revenue thresholds.
Set the first Corporate Tax period in **Settings → Tax & filing** if it differs from a regular year.
For a period ending by 29 February 2024, confirm UAE formation on or after 1 June 2023 if applicable.
Check any earlier date on a filed return against the postponed filing and payment deadline of 31 December 2024.
Natural persons use January to December from 2024. Residents exceeding AED 1 million in annual business
turnover apply for registration by 31 March of the next year. Check any reminder against actual business
turnover and record your CT TRN. UAE companies formed from 1 March 2024 apply within three months of formation. Save business turnover even for an earlier year below the threshold when its result affects loss relief. If you change the year end after saving a return,
keep the first period and enter the FTA-approved transition dates. For a change from December to June
after filing 2025, an approved short period would run from 1 January to 30 June 2026.

1. Set the Corporate Tax profile in **Settings → Tax & filing** (residency, Qualifying Free Zone
   Person, Exempt Person and similar). For an **Exempt Person**, enter the exemption's category, the day you
   applied, the FTA's approval reference and the date it takes effect: from that date there is no tax to compute,
   and the return lists what you must still keep and file. Until the date is entered the tax is computed. Under
   **Interest**, tick **Bank or insurance provider** if that applies, and add any other account of yours that holds
   interest (4150 Interest income and 7150 Interest expense always count; where an account of yours already had
   one of these codes, the chart shows the interest account on the next free code, and only that one counts).
2. Open **Tax**, then the year under **Corporate Tax**.
3. Choose the accounting basis for the return: accrual, or cash when revenue on the cash basis is
   AED 3 million or less.
4. Review the add-backs that come from expense tags (for example 50% of client entertainment, fines,
   non-qualifying donations, private use) and enter other adjustments. A bank line or a journal has no tag: 6500
   Entertainment counts as client entertainment and 7370 Tax penalties as a fine, so put staff events on another account.
5. Decide on **Small Business Relief**. Fiscenvo offers it when revenue is AED 3 million or less in this
   and every earlier Tax Period, and the period ends by 31 December 2029. Earlier years in a Tax Group count with
   the group's revenue for its parent and the company's own for a subsidiary; for a natural person the turnover you
   declare counts when it is higher than the revenue here. It is not available to
   Qualifying Free Zone Persons or constituent companies of multinational groups meeting the AED 3.15 billion threshold. Multinational members enter the preceding fiscal year’s consolidated revenue in the return to check eligibility. The return shows the tax with and
   without the relief.
6. Follow the same review flow as the VAT return (6.5): request review, confirm the checklist (revenue
   complete, expenses complete, adjustments reviewed, Small Business Relief decision, financial
   statements ready), approve, file on EmaraTax and **Mark as filed**.

What the computation includes:

- tax losses carried forward: used oldest first, at most 75% of taxable income, lost when the
  ownership continuity test fails. An earlier year whose return is not approved in Fiscenvo is worked out as its own
  return would be (its transfer pricing adjustments, its corrections of earlier years, a Qualifying Free Zone Person's
  0%/9% tax) to find what it carries forward. When you keep the **Registers** (below), the return reads the test from
  them: the same persons, looked through any companies that hold shares, must have held at least 50% from
  the start of the year each loss was made (or each R&D credit arose) to the end of this year. Losses and credits of
  the years since which more than half changed hands are lost, newer ones are kept; one a disclosure of such a year
  gives back later is lost too. If more than 50% changed hands but
  the same or a similar business carried on (Art. 39(1)(b)), tick the continuity box: your answer wins. A company
  whose shares are listed on a recognised stock exchange ticks **Shares listed on a Recognised Stock Exchange** in the
  Corporate Tax profile: its losses and R&D credits carry forward whoever owns it, and the question is not asked
  (Art. 39(3)). Such a company, or one under the oversight of a UAE regulator (tick **Under the regulatory oversight
  of a competent authority**; a bank or insurer is), pays its connected persons without the market value limit:
  nothing is added back for them, though they are still disclosed (Art. 36(6));
- 0% on the first AED 375,000 and 9% above;
- for a Qualifying Free Zone Person: income classified as qualifying, non-qualifying, excluded or Qualifying IP
  income, the de minimis test (5% of revenue or AED 5 million, whichever is lower; within it all but the excluded
  revenue is taxed at 0%), the confirmations you answer for the year (adequate assets, employees and operating
  expenditure in a Free Zone, audited financial statements, no election, arm's length prices and transfer pricing
  documentation), and the loss of the status for the failing year and the next four: those years are taxed at the
  normal rates even if they meet the conditions. You can elect Small Business Relief in those years if eligible.
  - **Taxable operations**. Check the allocation before interest limits and losses. If costs differ from the
    revenue split, enter the taxable operation’s profit or loss (negative for a loss), interest expense after
    specific disallowances, interest income and depreciation. Leave fields blank to use the revenue split.
    Only the taxable operation can use or carry tax losses, and its taxable income limits each foreign credit.
  - **Qualifying IP**: list each patent or copyrighted software with its income and research spending; only the
    nexus fraction of its income is Qualifying Income (Ministerial Decision 229/2025 Art. 4);
  - the **Free Zone schedule** of the return: revenue from Free Zone Persons (tick *A Free Zone Person* and *the
    Beneficial Recipient* on the customer), the Qualifying Activities (ticked in the Corporate Tax profile),
    full-time employees in total and in a Free Zone (from each employee's **Work location** in People), the costs in
    deriving Qualifying Income, the outsourcing providers (mark the supplier, with its Corporate Tax TRN, employees
    and your supervision), and EBITDA and salaries per emirate;
  - for a distributor in or from a Designated Zone (from 2026): the date of the agreed-upon procedures report, 30
    days after the return, and an **Evidence** file of the period's sales from your Designated Zone locations with
    each buyer's reseller evidence and the imports with their customs declarations;
- interest (return section 9.2): interest expenditure and income from the interest accounts, an add-back for
  interest on related-party loans (Art. 31), and, when net interest with what was carried forward is above AED 12
  million (in proportion for a shorter or longer year), the limitation: deductible up to the higher of AED 12
  million and 30% of adjusted EBITDA, the rest carried forward ten years, the oldest used first (Schedule 19);
- **foreign tax credit**. The schedule shows applied and unused tax per source, sharing the overall limit proportionately. For each source, enter the net foreign income and tax paid. The credit is capped
  at the UAE tax on that income. If an old draft shows a single amount, enter the details before saving.
- **R&D tax credit** (Tax Periods from 1 January 2026; Cabinet Decision 215/2025, Ministerial Decision 24/2026): mark
  each project the Emirates Research and Development Council pre-approved (**Projects → Edit → Pre-approved by the
  Emirates Research and Development Council**, with the Council's reference and the approval date). The return then
  has an **R&D tax credit** section: per project, what the books hold for the year (time at the members' cost rates,
  purchases tagged to the project) and **Use the figures from the accounts**; enter the qualifying staff costs,
  consumables, subcontracting and cost contribution share, and the average number of R&D staff. A project needs AED
  500,000 of spend in the year; staff costs count at 130%; the credit is 15% of the first AED 1 million (2 R&D staff),
  35% of the next million (6 staff) and 50% up to AED 5 million (14 staff). It comes off the tax after the foreign tax
  credit; what is left is carried to later years and used first. There is none with Small Business Relief, and within
  five years of a claim, applying Small Business Relief, becoming a Qualifying Free Zone Person or stopping being
  taxable means repaying the credits used: the return shows the amount (credits not used yet are only lost). The claim
  goes with the return: a return prepared after its due date earns no credit unless the FTA accepted the late claim
  (tick **The FTA accepted this claim after the due date**), and such a return cannot be marked filed late, nor sent
  to your integrator after its due date, with the claim otherwise. A return approved but neither sent nor marked filed
  by its due date passes no credit to later years until then (or the FTA's acceptance); the same holds for a Tax
  Group's year not marked filed by its due date. A voluntary disclosure that leaves a later filed
  return less credit than it used names that return: its own disclosure then uses the credit it has now and shows the
  tax to pay. Credits lost to a change of ownership or a repayment stay lost, even when a disclosure of an earlier
  year gives some back;
- **change of accounting basis**. Check the opening adjustment against prepayments, deferred income,
  unpaid invoices and unpaid bills. When moving voluntarily from cash to accrual, confirm that the FTA
  approved the switch. The adjustment enters the first return on the new basis once.
- **participations** (**Settings → Tax & filing → Participations**): each holding with its share, date and the
  conditions of Art. 23. For a restricted exchange under Art. 23(9), enter the exchange date,
  using the first transfer for a qualifying continuous series. Leave blank for an ordinary purchase.
  Enter the same issuer registration reference and country in each member's register for interests in the
  same entity. This lets the Tax Group combine ownership and cost without matching names.
  For periods starting from 2025, the AED 4 million cost test also covers profit
  and liquidation rights. Confirm unrelated companies to skip the asset test. Date each dividend or gain
  within both the holding and the return. Record an impairment too, also in a year the holding does not qualify: once it
  does, its income stays taxed up to what was deducted before. Two holdings in one company that reach 5% or AED 4 million only
  together need twelve months together. Registered UAE dividends go to line 8. Enter them only once. On a foreign dividend enter any amount deductible by its issuer. Enter the costs as **Costs of earning exempt income**.
- **Fair-value investment buildings**. Check MD 173/2025 before your first applicable return from 2025,
  or the first return after Small Business Relief. A missed election is lost. Elect on EmaraTax and calculate
  depreciation separately. Enter the qualifying amount in **Less: other deductions**.
- **realisation basis** (in the Corporate Tax profile): the election to tax unrealised gains and losses only
  when realised. Choose in your first period on the accrual basis. Banks and insurers can elect only
  for capital items. Even a decision to make no election needs exceptional FTA approval to change.
  Enter the approval reference and the first day of the open period it covers.
- **Tax → Related parties**: transactions with related parties and payments to connected persons (a connected
  person counted together with the related parties you link to it), and whether the transfer pricing disclosure is
  required. After a period change, wait for the documents to load before editing. If loading fails, use
  **Try again**. If someone changed the return, check the refreshed list before saving.
  Per row, **Record** the transfer pricing method and the arm's length value with its evidence: an
  increase raises taxable income in the periods that deduct the cost or earn the income: over the months of a service, or as
  a bill is paid on the cash basis. An asset bought from a related party above market value deducts no depreciation until its
  book value is down to the market value; bought from a connected person who is no related party, each deduction loses the
  same share. For an asset bought below market value, confirm that the seller has taxed the difference: only then is it taken
  off when you sell the asset. Disclose every decrease and confirm the supporting evidence.
  A document is in the return of the period that first bears its cost or income: a service of December invoiced in January is
  in December's schedule, and its market value is recorded there. A return already approved keeps its documents.
  An advance and the bill that takes it up in the same year count once.
  If you enter an excess paid to connected persons in the return by hand (a salary, for example) and a purchase from one of
  them also has a tax tag or a private share, the return asks how much of the excess is about purchases. Until you answer,
  the purchase's own add-back stays whole.
  Corresponding adjustments under Art. 34(10)–(11) go through the FTA. Export the schedule,
  and the **local file** when the master and local files are required (revenue of AED 200 million, or a group of
  AED 3.15 billion); CSV, Excel or PDF. If one payment appears on both schedules, any excess above market
  value is added back once. Use each recipient's own market value, even when linked payments count together
  for the disclosure threshold. Check the amount added back in open returns with linked recipients.
  Approval saves the counterparties for both exports. If the file identifies current register details, check
  against your archive. A missing historical party requires the archived file. Tag a same-rate UAE permanent
  establishment separately from its foreign head office and select the permanent establishment box to exclude its
  transactions from the local file.
- **Tax → Tax group** (when you have several companies): a parent and its subsidiaries of 95% or more
  computed as one return, with trade between members removed and the transfer pricing values recorded in each
  member's return on its dealings outside the group added. Defining a group needs the owner role in
  every member. **Mark as filed** keeps a filed group return as it was, and later years start from what it carried
  forward. When switching years, wait for the filing reference and figures to load. After an error use **Try again**.
  Check the group name and dates in the confirmation before choosing **Take back**.
  On a filed year, **Prepare a voluntary disclosure**: say what each member's taxable income before losses
  changes by, why and when you found the error, and **Work it out**: the group's losses and each member's
  pre-grouping losses are worked out again, with the figures before and after, the tax difference, the deadline and
  the penalty. File it on EmaraTax, then **Record as submitted** with its reference: later years start from it. It
  books nothing, as the group return does not: book the tax and penalty in the parent's books. When a disclosure
  gives a member back pre-grouping losses that a later filed year had to use, the group page names that year for a
  disclosure of its own; a member taken out of the group later keeps its pre-grouping losses in the years filed with
  it. A Tax Group with years marked filed cannot be removed, nor its dates changed to leave such a year out: take the
  filed marks back first (a year with a disclosure stays filed). Once the group has ended and its last year is filed,
  any error is disclosed, whatever its amount. If the figures change between **Work it out** and **Record as
  submitted** (another disclosure recorded meanwhile, the group's dates or members changed, a changed amount or
  day), the disclosure is worked out again and shown to check before you record it. **Mark as filed**, a filed mark
  taken back and a change of the group's setup are made only on the group as your screen shows it: changed meanwhile
  (in another tab, or the books moved the year's figures), the group and the year are shown again to check first. If a member's own
  return from before it joined is corrected by a disclosure, the group page says what it now brings in: update its
  pre-grouping losses in the group's setup. If the group's first return with it is already filed, the page then asks for a
  disclosure of that return: a row of 0 is enough when nothing else changes.

  **When a company leaves the group.** Goods still in stock and fixed assets that members sold each other carry a profit
  the group has not paid tax on. If the seller or the buyer leaves within two years of the transfer, that profit counts
  in the group's year that starts with the leaving, or in its last year when the group ends. The group page
  lists each transfer with its invoice, day and amount. If the company is still at least 75% in the same hands as the
  group, tick it under the list and the gains on fixed assets stay out (goods in stock have no such relief). Receive goods
  bought from a member into stock, with their purchase, before you mark the year filed: only then does the app know what
  is still held. Mark the last year with the company filed before you hand it over: the group's return keeps the amounts,
  and a year that is not filed yet needs the company's books.

  Untick the company under **Group reports → Edit group**: the app asks for its first day outside the Tax Group, the
  first day of a tax year. Years that ended before that day stay the group's, filed or not. If the group ends with a year
  already filed, the page says what is due in that return: when your disclosure holds that amount, tick it in the form. If a
  margin comes back in a year after one you corrected by a disclosure, the page may ask you to check that it is not
  taxed twice.

  **When the books change after filing.** A filed year keeps its figures. If a member's books no longer give them (an invoice
  entered late, a corrected cost), the page names the member and the difference: check it, then **Prepare a voluntary
  disclosure** starts with those amounts. Enter a change of revenue too: it decides about Small Business Relief later. Where
  the change also moves interest above its limit, losses or credits, amounts alone cannot correct the return: the page
  shows what the books give now, and you work the return out anew with your adviser.

  **A member on the cash basis.** The group counts income when earned. What such a member had invoiced or owed but not been
  paid or paid itself before it joined counts in its first year in the group; its first return after leaving stays on that
  basis, as the law asks. If it goes back to the cash basis in a later year, what was already counted is taken out.

  **Kept by the companies.** The parent company keeps the Tax Group and its filed years, in its backups; every other
  member keeps only its own part of them (its dates and its own lines), so its admins never see the other companies'
  figures. A password reset or the person who set it up leaving loses nothing: any owner of every member sees it under
  the groups. A member's own Corporate Tax return of a group year cannot be approved (the parent files the group's
  return). After the group ends, or a subsidiary is taken out, its later returns start from only its own unused
  pre-grouping losses: its losses of the group years stay with the group, and the parent takes the group's remaining
  losses when the group ends. Mark the group's last year filed first: until then the members' returns say so. A
  company restored from a backup keeps its filed group years as a closed copy: the group stays with its live companies.

  **Adding a subsidiary.** In the Tax Group setup, choose a company you own, enter the qualifying ownership
  percentage and the first day of its FTA-approved membership. Include its unused pre-grouping losses.
  Save these changes together. The new subsidiary enters the calculation from that period onward. Its
  income cannot absorb the Tax Group’s earlier losses. Previously filed returns keep their original members.
  A company taken out earlier is admitted again the same way, and its unused losses on the first day of its new
  membership are required (0 if it has none): the losses it took with it when it left the group, less what its own
  returns have used since, plus any new losses. The app fills in the latest figure it has and says where it is from:
  its own last Corporate Tax return marked filed, as any voluntary disclosure left it, or the group's return of its
  earlier stay. While that stay's group return is not marked filed it offers nothing, and you enter the figure. When
  you change the joining day the figure is filled in again for the new day. Check it before saving.
  The group starts from that amount, not from what its earlier membership left, and so does a voluntary disclosure of
  a return of its new stay.

  Under **Losses moved between companies**, name the one person owning at least 75% of both companies or
  the company owning at least 75% of the other. Never combine holdings. Enter the date the test was first met
  continuously. Set a new transferor’s first period from incorporation. Only losses of the periods starting on or after
  that date can move, the oldest of them first; older losses stay with their company. Both returns must be open. The receiver uses its own losses first within the 75% income cap.

The Corporate Tax return is normally due nine months after the financial year ends. Marking a Corporate Tax
return as filed does not lock any period.

### 7.1 Registers of shareholders and beneficial owners

Record an ID or registration number for each holder and use it across dates and ownership chains.
The register follows the same ID through a name change. Without IDs, namesakes of the same type count as one.
Give the **country of issue** with the ID: the same number from two countries is two people, and the register asks for
it when two names share a number. If you type a person's ID once and leave it out elsewhere, both entries are that person;
if two IDs stand under one name, the register asks for the missing one.

Owners and admins keep the register of partners or shareholders under **Compliance → Registers**
(Cabinet Decision No. 109 of 2023). Enter each holder with their percentage; for a company that holds
shares, add the people who own it. The app works out the **beneficial owners**: natural persons who hold
25% or more through any chain, or who control the company by other means, or, when there is nobody, the
senior manager. When 25% or more ends in a company whose owners you have not entered, the page and the export name that
company: add the people behind it. Each save is a change on a date: the earlier register stays as history, an export
**as of** a date shows the register then (PDF or Excel, in English or Arabic), and a task reminds you to
file the change with the registrar within 15 days (not for DIFC, ADGM or other financial free zones, or a
company wholly owned by government). Leave **Dissolution or liquidation date** blank while the
company is active. The current register stays. Keep history for at least five calendar years after
the company dissolves or is liquidated, and longer if the company policy requires it.

Open **Owner details** for each individual, including those who own shares through another company. Enter their
nationality, birth date and place, residence or notice address, and the country of issue and issue and expiry dates of
the passport or ID whose number is beside their name. Enter each change from its actual effective date. Future transfers appear only from that day. Choose **As of**
to view the register on a different date. A Tax Group’s automatic holding uses its formation date. Check any missing or conflicting details and
confirm ownership dates against the supporting records before filing. The PDF summarises the register. Use the
spreadsheet for the full text and retain the evidence required by Cabinet Decision 109/2023, Articles 8 and 10.

### 7.2 Financial statements

**Accounting → Reports** shows the financial statements a Corporate Tax return starts from (Ministerial Decision
114/2023): **Profit and loss**, the **Balance sheet** classified current and non-current, **Cash flows** (indirect
method) and **Changes in equity**, with the trial balance and the general ledger. Under **Columns** choose one period,
by month, by quarter or by financial year, or the period beside the previous period or the previous year (up to twelve
of them) with the change and its percentage. The reports open with your current financial year. Click an account's amount to open its general ledger for those dates.
**PDF**, **XLSX** and **CSV** download what you see.

The profit and loss follows IFRS for SMEs, with finance costs on their own line. If you tick **Full IFRS** under
**Accounting → Settings**, financial years from 1 January 2027 follow IFRS 18: operating profit, income from
investments, profit before financing and income taxes, then finance costs. Where an account appears (current or not,
cash, finance costs, interest income, salaries and the other lines of the Corporate Tax return) is its classification
under **Accounting → Accounts**, column **In the statements**: the app sets it from the account's code; check the
accounts you added yourself. Bank borrowings are split in two lines of the balance sheet when a loan runs for more than a
year: what its schedule under **Bank → Bank facilities** repays within twelve months is current, the rest non-current. For a loan booked by
journals only, choose the classification of its account.

A statement of a closed year is worked out again each time you open it. Its totals, profit and cash stay as you closed them,
but an amount can stand on another line than in a copy you printed earlier. Keep the copy that was signed.

For years beginning on or after 1 January 2027 the SME label means the third edition of IFRS for SMEs.
Choose whether to apply Section 23 retrospectively or only to contracts starting after initial application
(Appendix A27). With the second choice keep the policy for contracts in progress. Prepare your own notes
on financing liabilities, supplier finance, ageing and impairment of financial assets and liability maturities
(7.19A–C and 11.43–43B). See [financial statements](../LEDGER.md#financial-statements) for full IFRS notes.

On the cash-flow statement, the money paid for a fixed asset is investing, its VAT included. An advance for it moves there when you apply it to the asset's bill. Receipts on a mixed sale include the asset share of actual cash under investing.
Lease principal goes to financing when paid, including instalments on linked rent bills. Only settled interest
counts as paid. Ageing uses posted AED settlement amounts. In the general ledger, foreign settlements of
imported open documents show their original currency. In group reports use the seller's invoice number on
the capital bill to match an internal asset sale and carry the group's cost forward. Without a match the buyer's
depreciation still counts, on the price it paid. When a member takes the asset back with a credit note for returned
goods, the buyer enters the supplier credit note, naming the bill it adjusts, and writes the asset off for nothing:
the group then shows no loss.

### 7.3 The return as EmaraTax shows it

Each Corporate Tax return shows the card **The return as EmaraTax shows it**: the accounting schedule (statement of
profit or loss, other comprehensive income and statement of financial position; on the cash basis the profit or loss
only), the average number of employees from People, EBITDA, your audit answers, and the tax summary, lines 1 to 26.
Every amount is shown exactly and in **whole dirhams**, as you type it into EmaraTax. **XLSX** and **PDF** download
the same, sealed like the other return files. If the return needs audited financial statements (revenue above AED 50
million, a Qualifying Free Zone Person, or a Tax Group) and you have not answered that they were audited, the return
says so. A Tax Group's page shows the group's aggregated schedule, with the trade between its members taken out.
Set the group's realisation election in the last step of Tax Group setup. It applies to all members. Check
that each account code has the same purpose in every member. The member rows show the income available for
pre-grouping losses after the interest limit. Confirm loss continuity in each member's own return. A company's own
return does not take **Errors of earlier Tax Periods** of a group period, nor any while its own period is one: the
Parent corrects the group's return (in the app, by a voluntary disclosure on the group's page once that return is
marked filed), and an error of the company's own earlier period goes in a return of its own that is not due yet, if
one can take it, or else in a voluntary disclosure of that period's return. A row saved before a group was recorded for
its period can only be reduced or removed, and is flagged until it is: a return of the company's own is not approved
with it. A company's years before its first stay in a group, between two stays and after its last one are its own. Where several members make R&D cost contributions,
give each arrangement the same reference and full staff count on each participating claim. Include the
shared staff in each member's total. The group counts them once.

---

## 8. The FTA Audit File (FAF)

The FTA can ask a VAT-registered business for an FTA Audit File (FAF) during a tax audit. The FAF is
one CSV file with the company details, the purchase and supply listings and the general ledger for a
period, in the format of Appendix 5 of the FTA *Requirements Document for Tax Accounting Software*
(version `FAFv1.0.0`).

### 8.1 Who can generate it

Owners, admins and accountants. Viewers cannot. An accountant's file leaves out payroll unless an owner
or admin gave them payroll **Totals only** (3, "Access per area"; see the warnings below); an owner or
admin gets a complete file.

### 8.2 How to generate it

1. Open **Tax → FTA Audit File (FAF)**.
2. Choose the period: **From** and **To**. The period can be up to five years long.
3. Choose **Check**. Fiscenvo builds the file and shows the validation summary. A VAT file spanning
   several returns uses each period’s recovery percentage. A partial period uses the percentage of its full
   return. Changing the file type or dates clears the previous result.
4. Read the summary and the warnings (8.4 and 8.5). Fix what needs fixing and check again.
5. Choose **Download FAF**. The file is named `<TRN>_FAF_<from>_<to>.csv`.
6. Choose **Download the seal (.seal)** and keep that small file with the FAF. The FAF stays exactly in the
   FTA's format; **Tax → Check a return file**, given both files, tells whether the FAF was changed.

For goods that need digital tax stamps, link a range to the receipt it covered. Record its actual
application day and track the batches through dispatch, receipt and sale. Selling the same released
units uses no additional stamps. Separate units need their own coverage. To correct stockpiled goods
on an approved Excise return, reopen the return and select the goods from the catalogue.

A company registered for excise also has an **Excise Tax** tab in the same card. It produces the
Excise FAF (Appendix 6 of the FTA document) the same way; see [FAF.md](../FAF.md#excise-tax-faf). The file is
read back against the FTA layout too, its stock file included. For goods moving in or out of a designated zone,
enter the FTA's transfer reference on the transfer (also after it was sent): the file shows it as TransferID, and
warns about zone transfers without one. Excise goods with a minimum price (cigarettes, tobacco, e-liquids) need
their content per unit (cigarettes, grams or ml) before they can move.

Each download is recorded in the audit log as `faf.exported`, with the period and whether the file
reconciled. A check without a download is not recorded.

### 8.3 What the file contains

| Table | Contents |
| ----- | -------- |
| 1. Company information | Legal name in English and Arabic, TRN, the tax agency (TAN) and tax agent (TAAN) from the company profile, the period, the date the file was made, `ProductVersion` and `FAFVersion` |
| 2. Purchase listing | One row per approved expense, supplier credit note or supplier debit note in the period: supplier, supplier TRN, date, invoice number, customs permit number (imported goods), description, value and VAT in AED, tax code, foreign currency amounts. A footer row holds the totals and the count. |
| 3. Supply listing | One row per invoice or credit note line in the period, by date of supply: customer, customer TRN, date, number, line, description, value and VAT in AED, tax code, country (for exports), foreign currency amounts. Footer row with totals and count. |
| 4. General ledger | One row per posting line in the period: date, account, description, customer or supplier, transaction and source document, source type, debit, credit and running balance. Footer row with total debits, total credits, count and currency (AED). |

Tax codes: `SR` standard rated, `ZR` zero rated, `EX` exempt, `RC` reverse charge (also imports of
goods), `OS` out of scope. Dates are DD-MM-YYYY, amounts have two decimals and credit notes are
negative. The full field list is in [FAF.md](../FAF.md).

**Master files and cross-reference** (beside the download) is a second, optional file for the auditor: the
suppliers, customers and products of the period with their IDs, locations and TRNs, and for each row of the
listings the document, party, product and general ledger transactions it comes from. It is sealed like the FAF;
the FAF itself does not change ([FAF.md](../FAF.md#master-files-and-cross-reference)).

**ProductVersion identifies the build.** It reads, for example,
`Fiscenvo 0.1.0 (official build 1a2b3c4d5e6f)` or `Fiscenvo 0.1.0 (community build …)`. Section 1
explains how to check it.

### 8.4 The validation summary

| Part | Reconciles when |
| ---- | --------------- |
| **Sales (supplies)** | The standard-rated, zero-rated and exempt values in the file equal VAT return boxes 1a–1g, 4 and 5, and the VAT equals the VAT in boxes 1a–1g. |
| **Purchases** | The recoverable VAT on the listed purchases equals boxes 9 and 10. |
| **General ledger** | Debits equal credits, and every account's closing balance equals the trial balance at the end of the period. |
| **File** | The file, read back, follows Appendix 5: start and end markers in order, the number of fields in every row, each value's data type and length, and footer totals and counts that add up. |

Each part shows **Reconciles** or **Differs**. When the file does not follow the format (for example
an amount too large for the FTA field), the page lists each problem in red with the file line and the
FTA field, and tells you not to send the file; the audit entry of a download records that the file was
not correct. The return figures are computed live for the period,
from the same documents as the VAT return, before any manual adjustments. If you entered adjustments
in a return, the filed figures differ from the file by exactly those adjustments.

### 8.5 Warnings

| Warning | Meaning | What to do |
| ------- | ------- | ---------- |
| There are draft invoices in this period | Drafts are not in the file. | Issue or delete them, then check again. |
| Some expenses in this period are awaiting approval | Pending expenses are not in the file. | Approve or reject them, then check again. |
| Payroll entries are left out | Payroll totals are not in your books (an accountant without payroll **Totals only**). | Ask an owner or admin to download the file, or to give you payroll **Totals only**, if the auditor needs payroll. |
| The company has no TRN yet | The TRN field is empty. | Add the TRN in **Settings → Company**. |

### 8.6 Points an auditor should know

These points were checked against the FTA document and other sources on 10 and 11 December 2026:

1. **No column header rows.** The FTA document defines only the start and end marker rows. Some vendors
   add a row of column names; Fiscenvo does not.
2. **No extra purchase columns.** The FTA purchase table has no supplier country or transaction ID, so
   Fiscenvo adds none.
3. **`OS` (out of scope)** is Fiscenvo's code. The FTA document gives tax codes only as examples.
4. **Domestic reverse charge** is reported as `RC`, like imports. The document does not separate them.
5. **PermitNo** is the customs declaration number entered on an expense for imported goods (5.2).
6. **Tax agency and tax agent** come from the company profile (**Settings → Company → Tax**); they are
   empty when the company files itself.
7. **General ledger order** is by transaction date, then account. The FTA text says "sorted by
   InvoiceDate", which appears to be copied from the other tables.
8. **Payroll** is left out of the file of an accountant without payroll **Totals only**; the ledger then
   matches the trial balance that accountant sees.
9. **Excise tax**: companies registered for excise get the Excise FAF (Appendix 6 of the FTA
   document) from the **Excise Tax** tab (8.2).

> Screenshot: the FTA Audit File (FAF) card after Check, with the three parts reconciled

---

## 9. Audit trail and history

### 9.1 What is recorded

Every important action writes an audit entry with:

- the action, for example `invoice.issued`;
- the person who did it (name and email), and the token name when a program did it;
- the company;
- the network (IP) address;
- the date and time;
- details such as document IDs, statuses and counts.

To protect business data, the details hold only IDs, statuses, counts and similar facts, never amounts
or document contents. The audit log records that a record was created, changed or deleted, and by whom. The old and new values of a
change are kept in the record's **History** (9.2), sealed with the company key.

Some of the recorded actions:

| Area | Actions |
| ---- | ------- |
| Sign-in and security | `user.login`, `user.login_failed`, `user.password_changed`, `user.totp_enabled`, `user.passkey_added`, `user.recovered`, `session.revoked_suspicious` |
| Team and keys | `member.invited`, `member.role_changed`, `member.until_changed`, `member.revoked`, `member.expired`, `member.regranted`, `member.password_change_required`, `company.key_rotated`, `company.recovery_key_replaced`, `audit.exported`, `audit.amendments_exported`, `integrity.checked`, `auditor.read` |
| Sales | `invoice.draft_created`, `invoice.issued`, `invoice.payment_removed`, `einvoice.submitted`, `einvoice.voluntary`, `customer.updated` |
| Purchases | `expense.created`, `expense.updated`, `expense.reversed`, `expense.attachment_updated` (with the old and new file's SHA-256), `expense.supply_checked`, `purchase_order.billed`, `supplier.updated`, `supplier.bank_details_changed`, `supplier.checked`, `supplier.check_updated`, `supplier.checks_exported`, `inbound.fetched`, `inbound.converted` (with the checks overridden) |
| E-invoicing | `einvoicing.settings_updated`, `einvoicing.profile_updated` (also the PINT AE version), `einvoicing.data_change_updated` |
| Trash | `<record>.trashed`, `<record>.restored`, for example `expense.trashed` |
| Books | `ledger.journal_created`, `ledger.asset_created`, `ledger.asset_reversed`, `ledger.settings_updated`, `ledger.adjusting_entries_only`, `ledger.books_closed`, `ledger.books_reopened` |
| Tax | `filing.approved`, `filing.filed`, `filing.reopened`, `faf.exported`, `faf.master_files_exported`, `tax.settings_updated`, `tax.holiday_updated`, `tax.holiday_removed`, `verification.policy_updated` |
| Data | `data.export_started`, `data.exported`, `data.imported`, `automation.resumed` |
| Access | `token.created`, `token.revoked`, `ai.enabled`, `ai.disabled` |

### 9.2 Where to see it

- **Team → Audit trail** (owners, admins and auditors): every event of the company, newest first. Filter by dates, member,
  action (for example `invoice.` for every invoice action) or record ID, and **Load older entries** to page back.
  **Export CSV** or **Export JSON** saves the entries the filters select as a sealed file for your auditor;
  **Tax → Check a return file** tells whether it was changed. The **Amendments** tab lists every change to recorded
  entries and tax master data in the period: the kind of record, who, when, and each field before and after, also
  as a sealed file. Issuing an invoice or credit note, posting or reversing a journal, reversing a purchase, and
  approving, submitting or filing a tax return write their audit entry in the same step as the action: if the entry
  cannot be written, the action does not happen.
- **Team → Integrity of the records** (owners, admins and auditors): **Check integrity** proves that nothing was
  deleted or changed outside Fiscenvo. The audit trail and every posted document (issued invoices and credit notes,
  journals, purchases, filed returns) are linked by SHA-256 hashes; the check recomputes the links and compares
  each record with its last entry, and **Intact** or **Broken** names the first entry that does not match (a
  deleted or edited audit entry, a deleted record, or a record put back from an older copy). Every exported return
  file also carries the chains' last entries (`audit_chain` and `postings_chain`), and so do the FAF summary and the
  backup: paste them under **Check against a file** to prove that the history was not rewritten after that file
  was made.
- **Settings → Security → Recent security activity** (every user): your own sign-ins and security
  changes.
- **History** on a record (expense, invoice, customer, item, bank line, fixed asset, supplier, supplier check,
  employee, bank rule, recurring invoice, purchase order, sales order, draft payroll run, company profile, tax
  settings, Corporate Tax profile, ledger settings, purchase and supplier payment approvals, supplier verification
  policy), for every member who may see the record (an employee's and a payroll run's only for owners and admins): each change with the person, the date and time,
  the API token or connector used, and each field's previous and new value.
- **The full history**: the application never deletes audit entries. For events older than the last
  100, ask the operator (the vendor for the hosted service). The operator also receives every event in
  the server's security log.

### 9.3 How corrections keep the history

Fiscenvo is built so that the record of what happened is not overwritten:

| Record | How to correct it |
| ------ | ----------------- |
| Issued invoice or credit note | Never edited or deleted. Issue a credit note, or a new invoice. |
| Manual journal entry | Choose **Reverse and re-enter** to cancel the entry and open a copy to correct and save, or **Reverse** alone, for example for an accrual. Each asks for the date of the reversal (today unless you change it, never before the entry). Select the supporting files for the new entry separately. If approval is required, wait for the reversal to post, then choose **Copy** on the original. If the reversal is rejected, the original stays in the books. Neither the reversal nor the new entry may be dated in closed books. |
| Filed VAT return | Never reopened. Correct in a later return or by voluntary disclosure. |
| Approved return | A snapshot is kept. Later changes are flagged as "changed since approval". |
| Expense | Can be edited until the VAT return it counts in is filed or the books are closed over it. Each change is kept in its History: who, when, and the previous and new values. With **Corrections by adjusting entries only** on (below), a posted expense is corrected by **Reverse and re-enter** or a supplier credit or debit note instead. |
| Fixed asset | Can be edited while the change moves no entry in closed books and no capital assets scheme adjustment of a filed VAT return. With **Corrections by adjusting entries only** on, only its notes, tag, location and custodian, and what happens next (a disposal, an impairment, a partial retirement, the units of a month); correct the rest with **Reverse and re-enter**. |
| Draft invoice | Can be edited until it is issued. |

The books (**Accounting**) are not typed separately. Fiscenvo builds the postings from the documents
each time you open a report. So the books always agree with the documents, and a correction to a
document corrects the books.

#### Corrections by adjusting entries only

For FTA-accredited use, switch on **Accounting → Settings → Corrections by adjusting entries only** (owner
or admin). A company created as VAT-registered starts with it on (the onboarding's *Corrections by adjusting entries*
step shows it, and you can turn it off there); otherwise it is off unless you switch it on. Each switch is kept in the
History below it and in the audit log. **Tax → Archive → Certification readiness** shows how your configuration stands
against the FTA's requirements. While it is on:

- A purchase in the books can no longer be deleted, nor changed in its date, supplier, document number,
  description, category, currency, amounts, VAT treatment, recoverable share, customs fields, service period
  or capitalisation. Fiscenvo shows these fields locked.
- You can still change its notes, project, custom fields, Corporate Tax tags, file and payment (paid date
  and method: recording when a bill is paid is not a correction). Purchases waiting for approval or
  rejected are not in the books: you can still edit and delete them.
- To correct a purchase, open it and choose **Reverse and re-enter**. A copy opens; correct it and choose
  **Reverse and save the copy**. Fiscenvo removes the original from the VAT return and the reports, keeps its
  entries in the books with a reversal dated as they were (so the VAT period stays right), and records the
  copy as a new purchase. Each links to the other (**Open the corrected copy**, **Open the reversed
  original**), and the original's History shows the reversal. When a bank line paid the purchase, Fiscenvo asks
  whether to move the bank match to the corrected copy in the same step (the copy must keep the amount and the
  supplier), so the line stays reconciled. **Reverse** alone removes a purchase that
  should not be there. A reversed purchase stays as it is, its file and supplier included.
- With expense approvals on, a copy that needs approval waits for it like any purchase, and the original stays
  in the books until an approver approves the copy; the approval reverses the original.
- A purchase matched to a bank line: reset the line first, then reverse and re-enter, then match the copy.
- A fixed asset keeps its acquisition and depreciation; you can record a disposal once and edit its notes.
  Correct a manual asset with **Reverse and re-enter**, a capitalised purchase by reversing the purchase.

### 9.4 The trash

Deleting a customer, a draft invoice, an expense, an uploaded document, a CRM record (deal, note,
task, contract) or a file or an empty folder in **Files** moves it to **Trash**. It stays there for 30 days and can be restored with **Restore**.
After 30 days it is deleted automatically. There is no "delete forever" button: the 30 days always
apply.

An expense that was ever in the books is not deleted: it is **voided**. It leaves the books and the
returns, keeps its history, stays in the trash marked as kept, and is never purged.

What cannot go to the trash:

- issued invoices and credit notes: they can never be deleted;
- expenses that count in a filed VAT period or in closed books: they cannot be deleted or restored.

---

## 10. Period lock

### 10.1 How a period is closed

A period is closed in either of two ways:

- its VAT return is **marked as filed** (6.6): the VAT period is closed for what the return reports;
- an owner or admin **closes the books** up to a date in **Accounting → Settings → Close the books**:
  every date up to and including it is closed for everything. Use it to close a month or a financial year, also inside
  a VAT quarter whose return is not filed yet, and also if the company is not registered for VAT. The
  date cannot be in the future. Closing further (a later date) needs an owner or admin, who confirms the date first.

Reports, budgets and the close follow your financial year: a first Tax Period of up to 18 months entered in the tax
settings is one year, and a change of the year end leaves the years you have closed as they were. A whole financial year is
compared with the whole year before it.

**Accounting → Close** is the checklist for it: pick the last day of the period and Fiscenvo checks bank lines not
reconciled, draft invoices, purchases waiting for approval and payroll runs not approved (these must be resolved),
and shows what to review (deliveries not invoiced, balances on clearing accounts, a payment provider's clearing account
on 1010 from before clearing accounts got their own codes, negative stock, foreign balances not revalued, VAT and
Excise returns not filed). The count includes registered periods ending in the interval even if nobody has opened the return yet. Add your own tasks with who they are for, tick them done, then **Close the
books** and confirm the date; tasks you have not saved yet are saved first. If a colleague changed
the checklist after you opened it, nothing is saved or closed: reload the page to see their tasks. **Open** beside a check leads to its records.
Bank lines left on an archived account count too: unarchive it to reconcile or ignore them. The app checks again at sign-off, including purchases saved while the checklist was open.
With something still open only an owner can close, giving the reason. Closed checklists keep their tasks as signed.
When the books are reopened, the sign-off ends (the checklist still shows who had signed) and those days are closed again
from the checklist, with a new sign-off. A filed Corporate Tax return offers to
close the books to the end of its year.

Post no closing entries. The books carry the result of each year to retained earnings by themselves, and a journal that
moves the year's income and costs to 3100 would leave the profit and loss report and the Corporate Tax return of that
year empty. The journal form warns, and the return names such journals. If you posted one, reverse it with its own date.

Check drafts that post into the period, or whose goods left in it, even if dated later. Signing keeps the period start and freezes the
VAT included in asset cost just as closing in Settings does. For a mainland LLC or joint stock company, review
the statutory reserve at year end. Debit 3100 and credit a custom equity account called **Statutory reserve**
for the remaining amount. When the allocation takes the reserve past half the capital, the checklist says so: the
partners or the general assembly may decide to stop it, and without that decision the full amount is still due. The checklist also
warns when accumulated losses reach half the capital. Neither review blocks closing or posts a journal.

### 10.2 What is blocked afterwards

For any date inside a filed VAT period, or on or before the date the books are closed up to, Fiscenvo
refuses:

- issuing an invoice or credit note whose date of supply (or issue date, when there is no date of
  supply) is in the period;
- delivering goods on a delivery note dated in the period or before it, or cancelling such a delivered note;
- creating, editing or deleting an expense that counts in the period (by its date, or by the day you received
  its invoice), or moving an expense into or out of it;
- changing an expense's attachment;
- approving an expense;
- restoring an expense from the trash;
- importing expenses, or invoices from a backup, into the period;
- stock movements, stock counts, landed costs, assembly orders and transfers dated in the period or before it;
- posting a bank line dated in the period as zero-rated or exempt income, or making a purchase or an invoice from it;
- posting or reversing a journal on a VAT account (1310, or 1300 and 2100 in the opening journal) with a date in the
  period;
- writing an invoice off as a bad debt on a day in the period, or cancelling that write-off;
- changing tax settings, input VAT recovery or an asset under the VAT capital assets scheme where that would move the
  figures of the period.

On or before the date the books are closed up to, it also refuses:

- posting a journal entry, or reversing one, dated in the period;
- recording or removing a payment, an applied credit note or a refund dated in the period;
- matching, categorising or resetting a bank line dated in the period;
- adding a fixed asset acquired in the period, and any change to an asset (cost, useful life, residual
  value, acquisition or disposal date) that would change its acquisition, depreciation or disposal
  entries in the period;
- creating, importing or approving a payroll run for a month that ends in the period, and marking a
  run paid on a date in the period;
- cheques, loans, leases and exchange revaluations, where their entries are dated in the period.

So a bank statement that arrives after the VAT return is still reconciled, and the year-end adjustments of December are
posted after the return of January. Close the books when that work is done. In a filed VAT period a payment is
refused only when it moves VAT the return reported (a bill unpaid for six months, the cash limit, a bad debt).

If you bill a sale after the return of its date of supply was filed, issuing asks whether the invoice should state that
date and its VAT go into the open return. That is how an error of AED 10,000 of tax or less is corrected. Above that,
counting the other errors of the same return, submit a voluntary disclosure first (6.13). The open return holds the
invoice all the same: take the sale off there under **Corrections of earlier returns**, for the return you disclosed and
the same box, with a minus before the amount and the VAT.

The message is "This date is in a closed period: its VAT or Excise return is filed, or the books are closed up
to it". Expenses that count in the period are shown as read-only. The payments of a bill among them are still recorded
until the books are closed.

### 10.3 What is not blocked

The lock does not block:

- importing bank statement lines;
- drafts (they are blocked only when you try to issue them);
- changes to an asset or a payroll run that only affect dates after the closed books (for example
  recording the disposal of an asset bought before the books were closed).

Marking a Corporate Tax return as filed does not lock anything.

### 10.4 Who can reopen

A filed VAT return: nobody, once the FTA has it. An owner or admin can take back a filed mark that was set by mistake
(section 6.7), with a reason, which opens the period again. Before filing, an owner or admin can **Reopen** an approved or submitted return.

Closed books: only the **owner**, by moving the date back or clearing it and giving a **reason**. The
reason is kept in the history under **Accounting → Settings**, and the audit log records
`ledger.books_reopened` (closing records `ledger.books_closed`). Periods whose VAT return is filed stay
closed whatever the date.

---

## 11. Backup and restore

### 11.1 Backups you make in the app

Open **Settings → Import / Export**.

**Full backup** (owner or admin):

1. Choose a **part size** (100 MB, 250 MB, 500 MB or 1 GB). The backup is split into parts of about
   that size; each part is a complete zip, so a lost part loses only its own files.
2. Keep the suggested **backup password** or type your own (at least 12 characters, not a common
   password). Choose **Create backup** and enter your account password to confirm.
3. **Save the backup password** shown on the screen (copy it to a password manager). It is shown once and
   is not kept anywhere: without it nobody can open or restore the backup.
4. When the backup is ready, download **every part**. Each part is deleted from the server once
   your browser has all of it; if a download breaks off, download that part again. Parts not downloaded are deleted
   after an hour.

The parts are named `<company>-<date>-part-01-of-03.zip` and open in 7-Zip, WinZip or Keka with the
backup password (AES-256). Inside are a `manifest.json` (contents, sizes, checksums), one JSON Lines
file per table (`data/…`) and the files (`files/…`). The format is described in
[BACKUP.md](../BACKUP.md).

The backup contains every module: the company profile and the settings of every module, customers,
items and stock, invoices and credit notes with their frozen details and XML, quotes, expenses, received
e-invoices, the ledger, fixed assets, budgets, tax returns, bank, payroll, expense claims, CRM, projects,
purchasing, point of sale, excise, marketplaces, reports, plugin data and the history of changes. It also
contains the files: the logo, receipts and attachments, inbox documents, contract files and claim receipts.

It does **not** contain the passwords and keys of connected services (e-invoicing provider, AI, payment
providers, mail server, bank feeds, phone, API tokens, webhooks, messenger bots, the e-invoice inbox
address), the members, public share and portal links, or the audit log, which stays on the server. Each
backup is recorded in the audit log: `data.export_started` when you ask for it, `data.exported` once every part
was downloaded.

If a till is still issuing a sale or refund, finish that transaction on the till and start a
fresh backup. The export stops while a register still has an unissued document.

**CSV exports** (accountant and above): customers, invoices and expenses, readable in Excel.

**Spreadsheet imports.** Check the preview before importing. A cell such as `1.2E+4` means
12,000.00. Use one number per amount cell. Correct any `#VALUE!` entries in the source file
and check the mapping again.

### 11.2 Restoring from a backup

A backup is restored into a **new, empty company**, never over a company in use.
Leave the main stock location unchanged and add no warehouses until the restore has finished.

1. Create a new company (it gets its own recovery key: keep it safe, 2.7).
2. In the new company open **Settings → Import / Export** and find **Restore a full backup** (owner).
3. Choose **all the parts** at once, in any order, and enter the backup password.
4. Choose **Check backup**. Fiscenvo uploads the parts and checks every one: the password, that no part
   is missing, and that no file was changed or damaged (each file's SHA-256 and the manifest's signature).
   It then shows what the backup holds per module and what is not in it.
5. Choose **Restore into this company**.

Settings reloads when the restore completes. If another tab still has the old profile open,
reload it before saving. An outdated profile cannot overwrite the restored one from Settings.

The restored company has every record and file of the backup, with the same document numbers, frozen
details and XML; the ledger and the VAT figures are the same as in the original. Numbering continues
after the restored documents. Afterwards enter the passwords of connected services again (Settings) and
invite the members.

**Automatic work starts paused** in the restored company: recurring invoices, payment reminders, statements,
rules, report packs, outreach campaigns (also with **Check replies now**, which then only reads the replies) and bank updates wait, and online payments and refunds are not checked, so that
your customers never hear from two copies of one company. If
this is now the company you work in, choose **Resume automatic work** in the notice at the top (owner or admin
with the settings area). If you restored only to check the backup, leave it paused. If you screen against a
sanctions list, load it again in **Settings → Compliance**; earlier matches keep holding meanwhile.

A returned cheque brings back both the receipt and its reversal. When restoring a full backup made
before the app tracked bill payments separately, check the open bills. Planned bank transfers still
due after the restore date remain open until you record payment.

A backup is refused, and nothing is restored, when the password is wrong, a part is missing, a file was
changed or damaged, or the company already has records. Each refusal is recorded in the audit log as
`data.import_refused`.

**Backup files from an earlier version** (a single `.json` file) are restored under **Backup file from an
earlier version**: customers, invoices and expenses are added, and records the company already has
(an invoice with the same number, a draft with the same source ID, a customer with the same TRN or name,
an expense with the same
supplier, document number and date, or without a document number the same amounts and description) are
skipped. Two purchases with the same supplier and document number on different dates can both
come back. Restoring the same file twice adds nothing. Expected purchases stay out of the books
until confirmed. Use a full backup for a supplier write-off notice, an applied advance or credit, a set-off,
a loan or a retention payment. The JSON merge reports these purchases as errors.
An issued invoice whose customer was deleted keeps the buyer printed on it.
If both documents have lost their customer link, they must have the same saved buyer ID and
matching tax registration details to apply a credit.
An online refund in progress against a credit note blocks the whole JSON merge. Resolve it at the
source and export again, or use a full company backup so the refund still reserves the credit.
Look in the trash for missing drafts. Check drafts from earlier imports by hand if they were restored before
Fiscenvo kept the source ID. Except drafts, nothing can be imported into a filed VAT
period or closed books, payments included.

### 11.3 Database backups (for the operator)

The operator (the vendor for the hosted service, or your IT team for your own server) is responsible
for database backups. The recommended set-up, described in [OPERATIONS.md](../OPERATIONS.md):

- continuous backup with point-in-time recovery: a full backup weekly, a differential backup daily,
  and the database log archived every minute;
- encrypted backups, stored in a second location inside the UAE;
- a database replica in another zone for automatic failover;
- monthly full backups kept for as long as your retention policy requires.

Business data in database backups is already encrypted with company keys. A backup cannot be read
without a member's password or the company recovery key. This is why the recovery key must be kept
safe (2.7).

### 11.4 How to verify a restore

The operator runs a **restore drill** every quarter and after major upgrades:

1. Restore the backup to a separate, isolated server, to a chosen point in time.
2. Start Fiscenvo against it with email switched off, so no reminders are sent.
3. Check `GET /api/health`, sign in with a drill account and open the drill company. The data must
   decrypt; this proves the keys and the data were restored together.
4. Compare the number of invoices, expenses and audit entries with production at that time.
5. Record the time it took and the newest restored audit entry. Destroy the restored copy.

After you restore a backup yourself, open the VAT return and run the FAF **Check** for a filed
period, and compare the figures with what was filed.

---

## 12. Data retention in the UAE

### 12.1 What the law requires

| Records | Minimum period | Legal source |
| ------- | -------------- | ------------ |
| Obligation to keep VAT records (supplies, imports, tax invoices, credit notes, adjustments, the tax record) | Periods set by the Executive Regulation | Federal Decree-Law No. 8 of 2017 on VAT, Article 78 |
| General VAT records | As in the Tax Procedures Law and its Executive Regulation | Executive Regulation of the VAT Decree-Law (Cabinet Decision No. 52 of 2017), Article 71(1) |
| Accounting records, books and tax information of a Taxable Person | 5 years following the Tax Period they relate to | Federal Decree-Law No. 28 of 2022 on Tax Procedures, Article 4; its Executive Regulation (Cabinet Decision No. 74 of 2023), Article 3(1)(a) |
| Records of persons who are not Taxable Persons | 5 years from the end of the calendar year the document was created | Cabinet Decision No. 74 of 2023, Article 3(1)(b) |
| Real estate records (general rule) | 7 years from the end of the calendar year the document was created | Cabinet Decision No. 74 of 2023, Article 3(1)(c) |
| Real estate records required for VAT | 15 years after the end of the Tax Period they relate to | Cabinet Decision No. 52 of 2017, Article 71(2) (as amended by Cabinet Decision No. 100 of 2024) |
| Capital asset records (VAT) | At least 10 years | Federal Decree-Law No. 8 of 2017, Article 60(2) |
| Corporate Tax records | 7 years following the end of the Tax Period they relate to | Federal Decree-Law No. 47 of 2022, Article 56(1) |
| Register of partners or shareholders and beneficial owners | Keep the current register up to date. Keep history through the fifth anniversary of dissolution or liquidation or the longer period set by an admin. | Cabinet Decision No. 109 of 2023, Articles 11(8) and 15(1) |
| AML cases and due diligence records | At least 5 years from the latest applicable event, including the end of the relationship, completion of a one-off transaction, account closure, completion of an inspection or investigation, or final judgment. Keep records longer if a hold applies. | Cabinet Resolution No. 134 of 2025, Article 25(1)–(2) |
| Electronic invoices, electronic credit notes and associated data | The Tax Procedures Law period | Ministerial Decision No. 243 of 2025, Article 11 (as described in the MoF Electronic Invoicing Guidelines, section 5.4) |

Longer periods apply in some cases (Cabinet Decision No. 74 of 2023, Article 3(2)):

- 4 more years, or until a dispute is settled, if you are in a dispute with the FTA;
- 4 more years during a tax audit, or if the FTA told you it intends to audit;
- 1 more year after a voluntary disclosure made in the fifth year.

The Ministry of Finance announced on 1 April 2026 a further 2 years for tax periods covered by a
refund claim the FTA has not yet decided.

The general rule for real estate (7 years) applies "unless the Tax Law states otherwise". The VAT
Executive Regulation states 15 years for real estate records. If you deal in real estate, keep those
records for 15 years.

In practice: keep everything for at least 7 years after the end of each financial year (Corporate
Tax), 10 years for capital assets, and 15 years for real estate. Keep records longer while an audit,
dispute or refund claim is open.

### 12.2 What Fiscenvo does

- Fiscenvo never deletes issued invoices, credit notes, filed returns, journal entries or the audit log
  automatically. There is no function to delete a company.
- The trash deletes records 30 days after a person deleted them (9.4). This can include an expense or
  an uploaded document that was deleted before its VAT period was filed. Issued invoices, credit notes
  and expenses in filed periods can never be deleted.
- Assistant chats are deleted 90 days after the last message. They are not accounting records.
- Rejected job applicants and their CVs are deleted after the period set under **Recruitment → Careers
  page and privacy** (180 days by default; UAE PDPL, Federal Decree-Law No. 45 of 2021, Article 5(7)).
  Employee profiles and documents are never deleted automatically: the employer keeps each worker's file
  for at least two years after the end of service (Federal Decree-Law No. 33 of 2021, Article 13(1)).
- Receipt files stay attached to their expenses for as long as the expense exists.
- In **Files**, a folder can keep its files for a number of years (12.5): until then they cannot be
  deleted.

### 12.3 What you must do

- Keep your subscription or your server running for the whole retention period, or keep database
  backups and the company recovery key for that period. Without the recovery key or a member's
  password, nobody can read the data.
- Before you close an account or stop using Fiscenvo, download:
  - the **Full backup** (all parts) and its password: it includes the receipt and document files;
  - the FAF for each year;
  - the VAT return exports for each period.
- The FTA may ask for records in Arabic (Federal Decree-Law No. 28 of 2022, Article 5). Fiscenvo prints
  invoices in English and Arabic; other records may need a translation.

### 12.4 Sources

All read on 11 December 2026:

| Source | Address |
| ------ | ------- |
| Federal Decree-Law No. 8 of 2017 on VAT and its amendments (FTA, unofficial translation) | https://tax.gov.ae/DataFolder/Files/Legislation/Federal%20Decree-Law%20No.%208%20of%202017%20and%20amendments%20-%20For%20Publishing.pdf |
| Cabinet Decision No. 52 of 2017, Executive Regulation of the VAT Decree-Law, and its amendments (MoF) | https://mof.gov.ae/wp-content/uploads/2026/10/Cabinet-Decision-No.-52-of-2017-of-the-Executive-Regulation-of-Federal-Decree-Law-No-8-of-2017-and-its-amendments_En.pdf |
| Federal Decree-Law No. 28 of 2022 on Tax Procedures and its amendments (FTA) | https://tax.gov.ae/Datafolder/Files/Legislation/2025/Federal%20Decree-Law%20No.%2028%20of%202022%20-%20publishing%2003%2012%202025.pdf |
| Cabinet Decision No. 74 of 2023, Executive Regulation of the Tax Procedures Law (FTA) | https://tax.gov.ae/Datafolder/Files/Legislation/Cabinet%20Decision%20No.%2074%20of%202023%20on%20Executive%20Regulation%20of%20Federal%20Decree-Law%20No.%2028%20of%202022%20on%20Tax%20Procedures%20-%20For%20Publishing.pdf |
| MoF announcement of the 2026 amendments to Cabinet Decision No. 74 of 2023 | https://mof.gov.ae/en/news/ministry-of-finance-announces-amendments-to-tax-procedures-executive-regulations-effective-april-2026/ |
| Federal Decree-Law No. 47 of 2022 on Corporate Tax and its amendments (MoF) | https://mof.gov.ae/wp-content/uploads/2026/01/Federal-Decree-Law-No.-47-of-2022-and-its-amendments-en-v13.1.26.pdf |
| UAE Electronic Invoicing Guidelines, version 2.1, 25 November 2026 (MoF) | https://mof.gov.ae/wp-content/uploads/2026/10/UAE-Electronic-Invoicing-Guidelines_En.pdf |

The English texts are unofficial translations; the Arabic text is authoritative. Laws change: check
the current text before you rely on these periods.

### 12.5 Keeping documents in Files

Review the file before requesting a signature. If a replacement arrives, open the new version and check it
before creating another request. A file request remains open for reminders when every submitted file fails
its checks. Only accepted documents count as received.

**Files** (top menu) keeps the company's documents: folders, uploads (PDF, images, Word, Excel,
PowerPoint, CSV, text; 5 MB each), versions, tags, and links to customers and suppliers, invoices,
expenses, employees, projects, deals and contracts, which show the file on that record. Details:
[FILES.md](../FILES.md).

- **Who sees a folder**: an owner or admin can limit a folder to members who reach one area (for example
  payroll) or to named members. Owners and admins always see every folder unless an area closes it to them.
- **Keep files for**: an owner or admin sets 5, 7, 10 or 15 years (12.1). A file cannot be deleted, or
  moved to a folder that keeps it for less time, through the end of the UAE calendar year of its
  newest version plus those years. A signed copy also counts. The law counts from the end of the tax
  period. If your period ends later, choose a longer retention. The tax archive keeps its files at least seven years
  after their Corporate Tax period ends, whatever month that is. Only an owner can shorten the period.
- **Share by link**: with an expiry, an optional password and a download count; revoke it any time. Only
  members who can change the file or folder see and copy its links. Moving a file or folder to the trash
  revokes its links. A folder link leaves out files linked to an employee or an applicant: share those one by one.
- **Request a signature**: the other person reads the PDF or image, types their name and accepts. A signed
  copy with an audit trail (time, IP address, the document's fingerprint) is added to the file's versions under the
  signer's name. If you replaced the document meanwhile, the signed copy is kept under your new version, which stays the
  current file. Uploading a new version asks whether to end the signature requests that are still open.
  This is a simple electronic signature (Federal Decree-Law No. 46 of 2021). It suits quotes, NDAs,
  engagement letters, acceptances and contracts between companies; it is not a qualified signature, so do
  not use it for real estate, personal status matters, cheques, or documents that need a notary or a
  government registration.
- **Sign with UAE PASS** (PDFs only): set up your UAE PASS client first (**Settings → Services → UAE PASS**,
  production or staging), then choose **UAE PASS** under **How to sign**. The signer opens the link, chooses **Sign
  with UAE PASS**, signs in the UAE PASS app and comes back to the link. The next time someone of your company opens
  the files, the signed PDF is added to the file's versions in the same way: a qualified electronic signature, equal to a handwritten
  one. The file's history shows the name on the signer's UAE PASS certificate and the time UAE PASS stamped. A document UAE PASS returns that is not the one you sent is not kept, and the link can be signed again.
  Changing the environment or the client id needs the client secret again: the saved one stays with the client it
  was given for.
- **Expiry date**: give a file an expiry date (an establishment card, a permit, a certificate). Owners and
  admins are emailed 60, 30 and 7 days before (the email gives a count, never the file), the bell shows how
  many expire within 60 days, **Files → Expiring** lists them, and automation rules can act on
  "file expiring". Archiving or deleting the file stops the reminders.
- **Request a document**: ask a member, a customer or supplier, or anyone with an email address, to upload a
  document by a deadline. They get an upload link and a reminder two days before; the files arrive in the
  folder you chose. Requests addressed to you appear in the notification bell.
  If a folder with restricted access or retention went to Trash before an upload appeared,
  restore it to collect the file. The same applies to a file awaiting a signed copy.

---

## 13. Security

### 13.1 Two-step sign-in

Every account has a second step: a passkey, or a password plus a code from an authenticator app. A
password alone never opens company data. You manage your methods in **Settings → Security**:
**Change password**, **Two-factor authentication**, **Passkeys** and **Active sessions**.

### 13.2 Passkeys

A passkey signs you in with Face ID, Touch ID, Windows Hello, your phone or a security key. It also
unlocks your encrypted data, so it replaces both the password and the code. Fiscenvo accepts only
passkeys that can do this (the WebAuthn PRF extension); if your browser cannot, it tells you to use an
authenticator app instead. Adding a passkey needs your password. Details:
[PASSKEYS.md](../PASSKEYS.md).

### 13.3 Sessions

- Each session is bound to one browser and one network. A copied session cookie does not work on
  another device: Fiscenvo ends the session and records the attempt.
- In Chrome on Windows (and other browsers as they add Device Bound Session Credentials), the session is also bound
  to a key in the computer's security chip: a short-lived cookie renewed with that key is needed on every request, so
  even malware that copies the browser's files cannot use your session elsewhere. Nothing to set up.
- Passwords that appear in known data breaches (such as `Summer2024!!`) are refused when you choose one.
- A session ends after 12 hours, or after 60 minutes without activity (the operator can change these).
- **Settings → Security → Active sessions** lists your sessions. Choose **Sign out** on any you do not
  recognise.

### 13.4 Encryption per company

- Each company has its own random encryption key. It encrypts customers, invoices, expenses,
  documents, the books, bank, payroll, returns, the company profile and every stored password.
- The company key is locked separately for each member, with that member's own key. There is no
  master key on the server: a stolen database, even with the server's settings, reveals no business
  data.
- When a member is removed, the company key is replaced and all data is re-encrypted.
- Some information is not encrypted, because the service needs it: users' names and emails, document
  numbers, statuses and dates, the tax calendar and network addresses for the security log. The
  operator protects it with disk encryption.

### 13.5 Data residency in the UAE

The operator decides where data is stored: the server, the database and the backups should be in a UAE
region. With the server setting `DATA_RESIDENCY=ae`, Fiscenvo also sends company data only to services
the operator has approved as in-country. Other services (for example an AI provider abroad) are
switched off, and the app shows the badge **Data stays in the UAE**. `GET /api/health` reports the
mode.

AI is off by default in every company. Only an owner or admin can switch it on, in **Settings → AI
assistant**, and their decision is recorded.

### 13.6 Security alerts

Fiscenvo emails you, in English and Arabic, about a sign-in from a new device or network, 5 failed
sign-ins within 15 minutes, a password change or reset, a change to your passkeys or authenticator
app, an account recovery, a session ended for use from another device, a new API token, and a reused
connected-app token. Owners and admins are also emailed when a member is invited, joins or is removed,
when the company key is rotated or the recovery key is replaced, and when the AI provider refuses the
company's key.

### 13.7 If you suspect misuse

1. Open **Settings → Security**. Check **Recent security activity** and **Active sessions**.
2. Choose **Sign out** for every session you do not recognise.
3. Change your password.
4. In **Settings → Integrations**, revoke any token you do not recognise.
5. Tell an owner or admin. They can check **Team → Audit log**, make a member change their password at
   the next sign-in with **Require password change**, and remove a member with **Revoke access**, which
   also replaces the company key.
6. If you think the recovery key was exposed, an owner creates a new one in **Team → New recovery
   key**.
7. Report it to the operator, who can review the server's security log.

---

## 14. For auditors

### 14.1 Get access

1. Ask an owner or admin to invite you as **Auditor (read-only)** with the last day of your work (2.6).
2. Create your account, confirm your email and set up two-step sign-in.

An auditor reads what a viewer reads, everything except payroll, and cannot change anything. If the audit needs the salary
totals in the books, ask the owner or an admin for payroll **Totals only** (3, "Access per area"). You
cannot download the FAF, open the audit log, or make the CSV exports and the full backup. Ask the
company for those.

### 14.2 What to request

| Item | Who can produce it | Where |
| ---- | ------------------ | ----- |
| FTA Audit File (FAF) for the audit period | Owner or admin (complete); accountant (without payroll unless given payroll totals) | **Tax → FTA Audit File (FAF)** |
| VAT returns with filing references | Any member | **Tax → Returns**; **Export JSON**, **Export CSV**, **XLSX** or **XML** |
| VAT summary report | Any member | **Tax → VAT summary report** |
| Trial balance, general ledger, profit and loss, balance sheet | Any member (payroll for owner, admin and members given payroll totals) | **Accounting → Reports** |
| Audit log | Owner or admin; the operator | **Team → Audit log** (**Load older entries** goes further back) |
| Invoices, credit notes and expenses | Accountant and above | **Settings → Import / Export** (CSV) |

### 14.3 Confirm the build

1. Open **Settings → Preferences → About**, or `GET /api/health`.
2. Check that it says **Official build**.
3. Compare the SHA-256 checksum of the running server program with the signed checksum list of that
   release, as described in [RELEASES.md](../RELEASES.md).
4. Check that the `ProductVersion` field in the FAF names the same version and commit.

A community build is not the accredited product (section 1).

### 14.4 Checks you can perform

- **Numbering:** invoice and credit note numbers run without gaps in each series.
- **Immutability:** an issued invoice has no edit or delete action.
- **Period lock:** issuing an invoice dated in a filed VAT period is refused.
- **Reconciliation:** the FAF check shows **Reconciles** for sales, purchases and the ledger, and any
  difference between the file and the filed return equals the adjustments entered in that return.
- **Return files:** a VAT, Excise or Corporate Tax file the company gives you shows **Unchanged** in
  **Tax → Check a return file** (6.6); edit one figure in a copy and it shows **Changed**.
- **Approval trail:** each filed return shows who approved it and when, and the FTA reference; the
  audit log has the matching `filing.approved` and `filing.filed` entries.
- **Exports:** each FAF download appears as `faf.exported`.

### 14.5 Where the evidence is

| Topic | Evidence |
| ----- | -------- |
| Security requirements (MFA, encryption, monitoring, residency, continuity) | [COMPLIANCE.md](../COMPLIANCE.md) and its tests: `backend/tests/mfa.rs`, `passkeys.rs`, `smtp.rs`, `ai_scope.rs`, `residency.rs`, `shared_state.rs`, `integrations.rs`, `api_flow.rs` |
| Audit file | [FAF.md](../FAF.md), `backend/tests/faf.rs`, `backend/tests/fta_faf.rs` |
| FTA certification checklist and test cases | [fta/checklist.md](../fta/checklist.md), [fta/test-cases.md](../fta/test-cases.md) |
| Filing workflow and period lock | [TAX-FILING.md](../TAX-FILING.md), `backend/tests/phase2.rs` |
| Corporate Tax rules and sources | [CORPORATE-TAX.md](../CORPORATE-TAX.md) |
| E-invoices | [E-INVOICING.md](../E-INVOICING.md); every scenario checked against the official schema and rules in CI |
| Encryption, sessions, backups, incidents | [SECURITY-MODEL.md](../SECURITY-MODEL.md), [OPERATIONS.md](../OPERATIONS.md) |
| Release integrity | [RELEASES.md](../RELEASES.md); the CI history on GitHub |

---

## Appendix: glossary

| Term | Meaning |
| ---- | ------- |
| **ASP** | Accredited Service Provider. The company that exchanges your e-invoices over the Peppol network and reports them to the FTA. |
| **Audit log** | The list of recorded actions in a company: who, what, when and from which network address. |
| **B2C** | A sale to a consumer: an individual without a TRN. It gets a simplified tax invoice and is not an e-invoice. |
| **Community build** | A copy of Fiscenvo built from the source code by anyone other than the vendor's release workflow, or changed. Not the accredited product. |
| **Company key** | The random key that encrypts one company's data. Each member holds a locked copy of it. |
| **Credit note** | A document that reduces or cancels an issued invoice. In VAT terms, a tax credit note. |
| **Date of supply** | The date the goods or services were supplied. It decides the VAT period when it differs from the issue date. |
| **EmaraTax** | The FTA's online portal, where returns are filed. |
| **FAF** | FTA Audit File: a CSV file with company details, purchases, supplies and the general ledger for a period, in the FTA's format. |
| **FTA** | Federal Tax Authority of the UAE. |
| **Official build** | The vendor's signed release, built by the release workflow. Its checksum matches the signed checksum list. |
| **Passkey** | A sign-in method that uses your device's biometrics, PIN or a security key instead of a password and code. |
| **Peppol** | The international network over which e-invoices are exchanged. |
| **Period lock** | After a VAT return is marked as filed, the invoices, credit notes and purchases of that period cannot be issued, changed or deleted. Closed books lock everything up to their date (section 10). |
| **PINT AE** | The UAE e-invoice format, based on Peppol PINT and UBL 2.1. |
| **QFZP** | Qualifying Free Zone Person: a free zone company that can pay 0% Corporate Tax on qualifying income. |
| **Recovery key** | The key shown once when a company is created. It restores owner access to the company's encrypted data after a lost password. |
| **Reverse charge** | The buyer, not the seller, accounts for the VAT. Used for imported services and for some domestic goods (gold, electronic devices, hydrocarbons). |
| **Scope (API token)** | What a token may do: Read only, Read and write, or Full control. |
| **Simplified tax invoice** | A shorter tax invoice allowed when the buyer is not VAT-registered. |
| **Small Business Relief (SBR)** | A Corporate Tax relief that treats taxable income as nil when revenue is AED 3 million or less, for periods ending by 31 December 2029. |
| **Stagger** | Which months your VAT periods start in, set by the FTA on your registration certificate. |
| **Tax Group** | A parent company and its subsidiaries of 95% or more that file one Corporate Tax return. |
| **TIN** | Tax Identification Number: the first 10 digits of the TRN. Used as the e-invoicing address. |
| **TOTP** | Time-based one-time password: the 6-digit code from an authenticator app. |
| **TRN** | Tax Registration Number: the 15-digit number the FTA gives a registered business. |
| **VAT 201** | The UAE VAT return form. |
| **Voluntary disclosure** | The FTA form to correct a return that was already filed, when the error is larger than a later return may correct. |
