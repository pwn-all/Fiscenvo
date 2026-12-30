# Employee expense claims

Staff who pay for something for the company out of their own pocket (a taxi, a client lunch, office
supplies) claim the money back. They photograph each receipt on their phone, check the fields, and
submit the claim. An approver approves or rejects it. An approved claim is booked as expenses owed to
the employee and is then reimbursed by bank transfer or with the next payroll run.

UI: **Purchases → Expense claims** (`/c/:cid/claims`). Code: `backend/src/claims.rs`.

## Who does what

| | Claimant | Approver |
| - | - | - |
| Role | Any member, down to the **employee** role | Admins and the owner |
| Sees | Their own claims only | Every claim |
| Can | Create, fill, submit and delete their drafts; change and resubmit a rejected claim | Approve or reject (a reason is required to reject); take an approval back; pay a claim with a payroll run |

- **The employee role** is for staff who only claim expenses. Owners and admins invite with it.
  - An employee reaches the company's name, their own claims, their own time and leave when linked to an
    employee record ([ATTENDANCE.md](ATTENDANCE.md)), and their own account security settings. Nothing
    else: no customers, invoices, books, reports, payroll, bank, documents, exports, members, AI, API tokens
    or messenger links.
  - The app opens Claims for them; receipts are read on the device only (no cloud AI) and no project
    is offered.
  - Enforcement is described in [SECURITY-MODEL.md](SECURITY-MODEL.md#roles).
  - Viewers and above can also claim; they still read the rest of the company as their role allows.
- **Hidden from other members.** Another member's claim answers `404`, its receipts and photos
  included.
  - Accountants still see an approved claim in bank suggestions (number, claimant name, amount), because
    they reconcile the payment.
  - Accountants and viewers also see the booked expenses, like any other expense.
- **Approvers.** The same roles as expense approvals ([PURCHASING.md](PURCHASING.md)): admins and the
  owner decide, and nobody decides on their own claim except the owner.
  - The approvals on/off switch and the AED threshold do not apply to claims: a claim always needs a
    decision, because it asks for money.

## Statuses

draft → submitted → approved → reimbursed, or submitted → rejected → (changed) → submitted. An approval taken back makes the
claim rejected again.

- Only the claimant changes a claim, and only a draft or a rejected one (`409 not_editable` otherwise).
- Submitting needs at least one receipt (`422 receipts: required`).
- Approve or reject with the exact `updated_at` on the submitted claim you reviewed. If someone
  resubmitted it, reopen it to check the receipts and amount before deciding (`409 claim_changed`).
- A claim holds at most 50 receipts.
- Numbers are `EC-00001`, per company, and are never reused.

## Receipts

Each receipt has the fields below. A receipt photo or PDF (PNG, JPEG, WebP or PDF, 5 MiB) is kept,
encrypted, with the receipt.

| Field | Notes |
| ----- | ----- |
| Merchant, date | Required |
| Total paid | VAT included, in the receipt's currency |
| VAT | As printed on the receipt; 0 if none |
| Kind of receipt (`vat_document`) | `full`, `simplified` or `none`; see [Input VAT](#input-vat) |
| Category, project, notes ("what was it for?") | Optional, except the category |
| Merchant TRN, receipt number, country, currency and exchange rate | Optional. Foreign currency needs the rate the card was charged at (`exchange_rate`): the employee is reimbursed at it |
| Exchange rate for VAT (`tax_exchange_rate`) | For a full tax invoice in another currency, enter the rate used for AED tax. For foreign-currency reverse charge, supply the UAE Central Bank rate on the supply date |
| Paid in cash (`paid_in_cash`) | Banknotes, coins or any payment no bank can trace. The booked expense carries it: a supply of more than AED 100,000 paid in cash recovers no input VAT, and cash supplies count towards AED 1,000,000 in 12 months (MD 256/2026; [TAX-FILING.md](TAX-FILING.md#cash-payments)) |

**Reading the receipt.** The receipt reader of the expense form and the document inbox does this:

- **Scan receipt** reads the photo on the phone: OCR, plus Chrome's built-in model when the phone has
  it. Nothing is uploaded until the receipt is saved.
- **Read with cloud AI** sends the file to the company's AI provider. It is only offered when an admin
  switched AI on (`POST /claims/extract`).

The values read are suggestions, highlighted for the claimant to check. A receipt that shows the
seller's TRN and VAT is assumed to be a simplified tax invoice. A scan marked for reverse charge carries that choice over for confirmation. The employee receives only the amount paid to the supplier.

## Imported services and goods

A UAE VAT registrant buying a taxable service from abroad for its business may have to account
for VAT itself (VAT Decree-Law Arts. 30 and 48). Choose **Reverse charge on services** when the
place of supply is the UAE and the standard rate applies. Check the place of supply first. A hotel
stay abroad, for example, is an ordinary foreign receipt. For imported goods, use **Goods imported
under reverse charge** only if VAT is deferred and the customs taxable amount equals what the
employee paid. Use Purchases for separate customs adjustments or VAT paid at customs.

A reverse-charge notice on a foreign receipt does not mean that VAT is included in the price.
A scanned USD 100.10 service with that notice suggests a reimbursement of USD 100.10. Check the
supplier, treatment and total before you submit the receipt.

For a foreign-currency service, use the UAE Central Bank rate for the supply date
([VATP004](https://tax.gov.ae/DataFolder/Files/Pdf/2022/AR/04-use-of-exchange-rates.pdf#page=4)).
The company rounds the self-assessed tax to the nearest fil after conversion. For example, USD 100.10
at 3.6725 gives AED 18.38 of tax. Rounding the USD tax first would give AED 18.40.

The company accounts for 5% separately. For AED 1,000 in services the employee is owed AED 1,000
and Box 3 includes AED 50 of output tax. Confirm that the company retains the supplier's invoice
(and import documents for goods) and that the purchase qualifies in full to recover the tax in
Box 10 (Arts. 54 and 55(1)(a)(2)–(3)). Otherwise the output tax still applies, with no automatic
recovery. Category restrictions below still apply. An accountant can adjust partial recovery on
the booked expense.

## Input VAT

An approved receipt becomes an expense. VAT charged by the seller is recoverable only when **all** of these hold.
Otherwise the VAT is part of the cost.

1. The company is VAT registered (company profile).
2. The receipt is a **tax invoice**. Federal Decree-Law No. 8 of 2017 on VAT, Art. 55(1), makes recovery
   depend on receiving and keeping the tax invoice. Under the Executive Regulation (Cabinet Decision
   No. 52 of 2017, as amended by Cabinet Decision No. 100 of 2024) this is either:
   - a **full tax invoice** (Art. 59(1)), which names the recipient, the company, with its TRN when it is
     a Registrant. Staff ask for one at the counter. Recoverable at any amount;
     - In another currency, the invoice must state the tax in AED and the rate applied (Art. 59(1)(k)).
       That rate is the Central Bank rate on the supply date (Decree-Law Art. 69). The claimant enters
       it as `tax_exchange_rate`; without it the VAT is not recovered;
   - a **simplified tax invoice** (Art. 59(2)): the words "Tax Invoice", the supplier's name, address and
     TRN, the date, a description, and the total and the tax in AED. Under Art. 59(5) a supplier may issue
     one to a Registrant only when the supply is at most **AED 10,000**. Above that, a simplified invoice
     does not support recovery.
     - The app compares the total paid, VAT included, in AED. This is the conservative reading: a supply
       of exactly AED 10,000 before VAT counts as over the limit.
     - It states the total and the tax **in AED** (Art. 59(2) as amended by Cabinet Decision No. 100 of
       2024). A simplified receipt in another currency does not support recovery.
3. The seller is in the UAE and the receipt shows its **TRN**. A foreign seller's VAT is never UAE input
   tax, so the whole amount is booked as the cost, out of scope.
4. The category is not **entertainment** or **motor vehicles**. These are blocked by Executive Regulation
   Art. 53(1)(a)–(b), as for every expense. Where an exception applies (for example staff entertainment
   under a documented policy), an accountant can change the recoverable share on the booked expense.

How each receipt is booked:

| Receipt | Treatment | Recoverable |
| ------- | --------- | ----------- |
| UAE seller, VAT shown, rules above met | standard: net = total − VAT | 100% (VAT 201 box 9) |
| UAE seller, VAT shown, a rule not met | standard | 0%: the VAT is part of the cost |
| Imported service or goods marked for self-assessment | reverse charge on the amount paid | Box 10 when supported and eligible |
| Other receipts with no UAE VAT | out of scope: net = total | none |

The claim shows, per receipt, whether its VAT is recoverable before it is submitted.

- A standard-rated domestic receipt needs the seller's TRN for recovery. A foreign service invoice
  supporting self-assessment can qualify without a UAE TRN.
- Receipts are booked as used for taxable supplies. For a company with exempt supplies, change the booked
  expense's *used for* ([TAX-FILING.md](TAX-FILING.md#partial-exemption)). Not modelled: the 6-month payment
  condition of Art. 55; change the booked expense when it applies.

## Approval and booking

Approving books, in one transaction, every receipt as an approved expense:

- `payment_method: "employee"`, so it is owed to the claimant, not paid by the company;
- the receipt photo moves to the expense attachment;
- a description of `EC-00001: <notes or merchant>`, and a note naming the claimant.

The claim's total is frozen at approval: the expenses' totals in AED. Reimbursement pays that total out of
2210, so the booked expenses must keep adding up to it:

- an edit that changes a booked expense's total in AED, or its payment method (`employee`), is refused
  with `409 claim_expense`;
- deleting a booked expense is refused with `409 claim_expense`;
- its paid date always stays the reimbursement's;
- an edit never sends it back to the expense approvers: the claim's approval stands, and a pending
  expense would leave the books while 2210 still has to be paid;
- everything else stays editable: category, VAT split and recoverable share, project, Corporate Tax tags,
  service period, notes.

### Taking an approval back

An admin or the owner takes back an approval given by mistake with a reason (**Take back the approval**, `POST
/claims/:id/reopen`), under the same rules as a decision: not on their own claim, except the owner. In one transaction:

- the purchases it booked leave the books: they go to the trash, or are reversed with **corrections by adjusting entries
  only**. An accountant's later changes to them (category, VAT split) go with them. They cannot be restored from the trash
  (`409 claim_expense`): the next approval books the claim again;
- the photos return to the receipts;
- the claim leaves the draft pay run it was in;
- it is `rejected` with the reason, the claimant is emailed, corrects it and submits it again.

Every day the purchases post on must be open (`409 period_locked`), and no approved or filed Corporate Tax return may have
counted one of those days (`409 ct_return_approved`), the months a cost is spread over included. A claim already reimbursed stays: undo the bank match first (`409
claim_paid_by_bank`, with the day) or the payment and the approval of the pay run (`409 claim_paid_by_run`). So does one in an
approved pay run (`409 claim_in_run`, with the month): take that approval back first. A purchase linked to something else, such
as a landed cost, is refused as its deletion would be.

### Days and decisions

- A receipt keeps its date and counts from the day the claim was submitted, whatever is closed: the purchase gets that day
  as `received_on` (the company holds the tax invoice from then, Decree-Law Art. 55(1)), so its cost and input tax are in
  the period of that day, and the audit file shows the date on the receipt. When the day it counts on is in a filed VAT
  period or closed books, because the claim waited for approval, the input tax is claimed on the day of approval
  (`vat_date`): in the next return at the latest it is in time (Art. 55(2)), later the return's check
  `input_tax_recovered_late` lists it.
- Its recovery follows the VAT registration on the day it counts, as any purchase's: handed in after the last day of the
  registration, its VAT is part of the cost.
- A receipt under the reverse charge owes its VAT on its own date. In a filed period approval answers `409
  reverse_charge_filed` (with only the books closed `reverse_charge_books_closed`;
  [TAX-FILING.md](TAX-FILING.md#when-input-tax-is-recovered)): reject the claim, and once the VAT
  is declared there have the receipt entered without the self-assessment.
- The approver's comment is optional. Rejecting needs a reason (`422 comment`).
- Both decisions email the claimant. Submitting emails the approvers.
- All emails go through the company's mail server or the instance one, in English and Arabic.

### Ledger

New account **2210 Employee reimbursements payable** (liability).

| Event | Accrual basis | Cash basis |
| ----- | ------------- | ---------- |
| Claim approved (the day its receipts count) | Dr cost (+ Dr 1300 recoverable VAT), Cr 2210 | — |
| Reimbursed (payment date) | Dr 2210, Cr the bank account the money left | Dr cost (+ 1300), Cr 2210, and Dr 2210, Cr bank |

- **Foreign-currency receipts.** The employee is reimbursed at the card's rate. An expense from a full
  tax invoice in another currency is booked at the rate the invoice states, so its VAT matches the
  invoice and the return. The difference is an exchange difference owed to the claimant too: Dr
  **7300 Exchange differences**, Cr 2210, or the other way round when the card's rate was lower.
  - On the accrual basis, the difference posts on the UAE approval date (UTC+4), which must be open.
    Earlier approvals keep their original posting date. On the cash basis, it posts on the reimbursement date.
  - It is fixed at approval (`fx_aed`), together with the claim's total; rounding goes there as well.
- **Cash basis** (Ministerial Decision No. 114 of 2023): a cost counts when the company pays. That is
  when the employee is reimbursed, not when they paid the merchant. Reimbursement and undo keep any corrections already saved on each receipt expense. Reimbursing sets the expenses'
  `paid_at` to the payment date.
- **Corporate Tax tags** (deductibility, private use) work as for any expense. Entertainment defaults
  to client entertainment, which is 50% non-deductible; set staff entertainment on the expense where it
  applies.

## Reimbursement

### By bank transfer

Pay the claim's total, then match the bank line to the claim in **Bank → Reconcile**:

- The reconcile panel suggests approved claims for money going out, scored by amount, the claimant's
  name and the claim number in the bank text.
- The match is a link of kind `claim`. It needs:
  - the line, converted to AED at the account's rate, to equal the total of the claims it pays
    (`422 links: allocations_must_equal_amount`);
  - only claims, never claims mixed with invoices or expenses (`422 links: claims_only`).
- The claim must be approved, not reimbursed yet, and outside any draft payroll run
  (`422 links: claim_not_payable`).
- One transfer can pay several claims.
- Undoing the match makes the claims owed again (approved).
- The expenses of a claim are never suggested on their own: the claim is what the bank pays.

### With a payroll run

An approver picks a **draft** payroll run and the employee on it, in the claim's **Reimburse** box:
`PUT /claims/:id/payroll`.

- **Outside the WPS file.** Under the Wage Protection System the salary information file (SIF) carries
  wages. A reimbursement is not wages, so the SIF and the run's net pay leave it out
  ([PAYROLL.md](PAYROLL.md)).
  - The run page lists the claims under "Expense claims linked to this run", with their total.
  - Transfer them separately, with the salary batch.
- **Matching the salary debit** leaves claims outstanding. After run approval, match the separate claim
  transfers in Bank. Undoing a salary match leaves these transfers in place.
- **Marking the run paid** manually marks its outstanding claims reimbursed in the same transaction. The payment date is
  the run's, and the account is the payroll payment account (default 1010 Bank).
- **Taking a claim out of a run** works while the run is a draft. Deleting a draft run, or replacing it
  with an import, gives its claims back as approved.
- The employee is chosen by hand. The claimant's member account and the payroll employee record are
  not linked; the form pre-selects the employee with the same name.

## API

All under `/api/companies/:cid/claims`. A claim not visible to the member answers `404`.

| Method | Path | Role | Body / result |
| ------ | ---- | ---- | ------------- |
| GET | `/claims` | any | `Claim[]`, newest first (own claims; every claim for approvers) |
| GET | `/claims/count` | any | `{ to_decide, rejected }` for the navigation badge |
| POST | `/claims` | any | `{ title? }` → `201 Claim` (draft) |
| GET / PUT / DELETE | `/claims/:id` | any / claimant | `PUT { title }`; `DELETE ?updated_at=` a draft or rejected claim → `204` (`409 claim_changed` when it changed since that version) |
| POST | `/claims/:id/receipts` | claimant | `ReceiptInput & { file?: dataUrl }` → `201 Claim` |
| PUT / DELETE | `/claims/:id/receipts/:rid` | claimant | `ReceiptInput & { file? }` (without `file` the photo stays) → `Claim` |
| GET | `/claims/:id/receipts/:rid/file` | any | The receipt photo or PDF (after approval, the expense's attachment) |
| POST | `/claims/extract` | viewer | `{ file }` → the expense reader's `{ suggestion, confidence, notes }` (AI on) |
| POST | `/claims/:id/submit` | claimant | draft or rejected → submitted |
| POST | `/claims/:id/approve` | admin | `{ updated_at, comment?, allow_duplicates?: uuid[] }` books all receipts together. On `409 duplicate`, `duplicates` lists receipt IDs matching a recorded purchase or a preceding receipt. Include only IDs the approver confirms as separate documents (FTA checklist 2.17, VAT Decree-Law Art. 55). |
| POST | `/claims/:id/reject` | admin | `{ updated_at, comment }` (both required) |
| POST | `/claims/:id/reopen` | admin | `{ updated_at, comment }` (both required): takes the approval back → `Claim` (`rejected`) |
| PUT | `/claims/:id/payroll` | admin | `{ run_id, employee_id }`, or `{ run_id: null }` to take it out |

```ts
type ReceiptInput = {
  date: string; supplier_name: string; supplier_trn?: string; supplier_country: string; // default "AE"
  document_number?: string; category: ExpenseCategory; currency: string; exchange_rate?: string; tax_exchange_rate?: string;
  treatment?: "reverse_charge" | "import_goods" | null; // self-assessed, otherwise omit
  // Self-assessment requires vat_amount = "0" and vat_document = "full" (evidence retained) or "none".
  amount: string;        // total paid, VAT included, > 0
  vat_amount: string;    // 0..amount
  vat_document: "full" | "simplified" | "none";
  project_id?: string; notes?: string;
  dims?: Record<string, string>; // tracking dimensions of its cost (DIMENSIONS.md), carried to the booked purchase; 422 dims
  paid_in_cash?: boolean; // the employee paid in cash: the booked expense's `paid_in_cash` (the cash limit of input tax)
};
type Claim = {
  id: string; number: string; title: string; status: "draft" | "submitted" | "rejected" | "approved" | "reimbursed";
  claimant: string | null; claimant_name: string | null; mine: boolean; can_decide: boolean; total_aed: string;
  receipts: (ReceiptInput & { id: string; has_file: boolean; file_type?: string; expense_id?: string;
                               total_aed: string; vat_recoverable: boolean })[];
  submitted_at?: string; decision?: { status: string; by: string; by_name: string; at: string; comment?: string };
  payroll_run_id?: string; employee_id?: string;
  reimbursement?: { via: "bank" | "payroll"; date: string; account: string; source_id: string };
};
```

**Errors:**

| Code | Meaning |
| ---- | ------- |
| `409 not_editable` | The claim is no longer a draft or rejected |
| `409 not_submitted` | The claim is not waiting for a decision |
| `409 own_claim` | An admin tried to decide on their own claim |
| `409 not_payable` | The claim is not approved, or already reimbursed |
| `409 not_draft` | The payroll run is no longer a draft |
| `409 claim_changed` | Someone else changed the claim at the same moment |
| `409 claim_expense` | An expense booked from an approved claim: its total, payment and existence follow the claim |
| `409 claim_not_approved` | Only an approved claim can be taken back |
| `409 claim_paid_by_bank`, `claim_paid_by_run`, `claim_in_run` | The approval stays: the bank payment, the paid pay run or the approved pay run named in the message counts on it |
| `409 period_locked` | A day the purchases post on is in a filed VAT period or closed books: the day of approval, or, taking an approval back, the days they were booked on |
| `409 reverse_charge_filed` | A reverse-charge receipt is dated in a filed VAT period |
| `409 reverse_charge_books_closed` | A reverse-charge receipt is dated in closed books whose VAT return is not filed |
| `422 employee_id: not_in_run` | The employee is not on the run |

**Related endpoints:**

- `GET /payroll/runs/:id` returns `reimbursements: [{ claim_id, number, claimant_name, employee_id,
  amount, status }]` and `totals.reimbursements`.
- Bank `POST /transactions/:id/match` accepts `{ kind: "claim", id }` links.

**API tokens:**

- `submit`, `approve` and `reopen` need the `full` scope, like every critical verb.
- Reading needs `read`. Other writes need `write`.

**Assistant and MCP:** `list_expense_claims` (read; an optional `status` filter) lists what the member
may see. Deciding stays a human action in the app.

## Storage and security

- **Encrypted** with the company key and re-encrypted on key rotation:
  - claims (`expense_claims.data`: title, decision, frozen total, payroll employee, reimbursement);
  - receipts (`expense_claim_receipts.data`);
  - receipt photos (`expense_claim_receipts.file_enc`, until approval moves them to the expense).
- **Plaintext metadata:** the claim number, status, claimant, payroll run link and timestamps.
- **Audit log** (identifiers only): `claim.created`, `claim.submitted`, `claim.approved`,
  `claim.rejected`, `claim.reopened`, `claim.deleted`, `claim.payroll_set`, `claim.reimbursed`, plus `expense.created` per
  booked receipt.
- **Migration:** `0055_expense_claims.sql` adds the two tables and `companies.claim_seq`, and allows the
  `employee` role in `memberships` and `invitations`. It is safe on existing data.

## Not included

- Mileage and per-diem allowances.
- Advances to employees.
- Part reimbursements.
- Approval chains with more than one level.
- An email when a claim is reimbursed: the claimant sees the status in the app.
