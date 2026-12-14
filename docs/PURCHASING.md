# Purchase orders and expense approvals

## Purchase orders

A purchase order is a commitment to a supplier. Nothing reaches the VAT return or Corporate Tax until
the order is billed (turned into a purchase).

- **Statuses:** draft → sent → partially received → received → billed, or cancelled.
  - Only drafts can be edited.
  - Drafts and cancelled orders can be deleted.
  - An order can be cancelled while nothing has been received.
  - Billed orders are final.
- **Numbering:** `PO-00001`, per company. Numbers are never reused.
- **Supplier:** name, TRN, email, country and address are kept on the order. The form suggests suppliers
  from earlier orders and purchases; a supplier's profile (bank details, portal link) lives under Purchases →
  Suppliers ([SUPPLIERS.md](SUPPLIERS.md)). A supplier with a portal link sees the order once it is sent and
  can acknowledge or reject it, or send its invoice against it.
- **Lines:** optional catalogue item, description, quantity, unit, unit price excluding VAT, and the VAT
  category the supplier charges (S 5%, Z, E, O). Foreign currency needs an exchange rate to AED.
- **Email:** the order goes to the supplier as a bilingual plain-text email with the order attached as a
  PDF (`{number}.pdf`, the same renderer as invoices, without our bank details), the company as sender name
  and its email as reply-to. Orders can also be marked as sent when they went out another way.
- **Receiving goods** (full or partial; a quantity can never exceed what is outstanding):
  - stock-tracked catalogue items get a stock receipt at the order price in AED, at the order's
    delivery location (`location_id`, "Deliver to"), unless the receipt names another; without one,
    at the receiver's default location ([ITEMS.md](ITEMS.md#locations)); each received line can name
    batches with expiry dates, serials and bins (`lines: [{ line, quantity, lots }]`, required for batch and
    serial items, [ITEMS.md](ITEMS.md#batches-serials-and-bins));
  - until the order is billed, the receipt is owed to the supplier (Dr Inventory, Cr Accounts payable);
  - the stock receipts and the order are saved together: a second receipt of the same units at the same
    moment (another tab, a retry) gets `409 purchase_order_changed` and books nothing.
- **Billing** creates the purchase (an expense), a bill to pay later due on the supplier's payment terms
  ([SUPPLIERS.md](SUPPLIERS.md#payment-terms); none: on its date):
  - it covers what was received, or the whole order when nothing was received;
  - it has a line per order line with that line's VAT category (see [Lines](#lines)): an order mixing S, Z
    and E lines bills into one purchase whose lines land in their own boxes; one line is the purchase itself;
  - lines of stock-tracked items get category `cost_of_sales`, the others `other` (`category` in the request
    sets every line);
  - VAT is rounded once per category, as on the order's PDF and in its totals; the category's last line takes
    the rounding;
  - a foreign supplier's S and AE lines are reverse charge, with VAT self-assessed at 5%; its zero-rated, exempt
    and out-of-scope lines carry none. A domestic AE line is reverse charge too;
  - the duplicate check of manual entry applies (FTA checklist 2.17): a supplier invoice number already
    recorded for the supplier answers `409 duplicate` (the message names the purchase) unless the request says
    `allow_duplicate: true` after the user confirmed it;
  - the purchase and the billed mark are saved together (also when a supplier e-invoice bills the order):
    a second bill at the same moment gets `409 purchase_order_changed` and records nothing;
  - the stock receipts are linked to the purchase: on the purchase's date its cost of the received goods
    clears what the receipts left owed (Dr 2000 / Cr 5000), so stock is not paid for twice and the
    receipts' own period never changes ([ITEMS.md](ITEMS.md#ledger-postings-itemspostings));
  - when the purchase waits for approval, the receipts are linked once it is approved.
  - Limitation: one purchase per order. A second supplier invoice for the rest of a partly billed order
    is recorded as a separate expense.
- **Incoming e-invoices:** when a supplier e-invoice matches an open order, the conversion offers to bill
  that order. A match needs the same supplier (TRN, else name), the same currency, and a net amount within
  1% (at least 1.00) of the received value, or of the ordered value when nothing was received.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/api/companies/:cid/purchase-orders` | viewer | Summaries, newest first |
| POST | `/api/companies/:cid/purchase-orders` | accountant | Create a draft (`PoInput`) |
| GET | `/api/companies/:cid/purchase-orders/suppliers` | viewer | Suppliers seen on orders and purchases |
| GET / PUT / DELETE | `/api/companies/:cid/purchase-orders/:id` | viewer / accountant | Read, edit a draft, delete a draft or cancelled order |
| POST | `/api/companies/:cid/purchase-orders/:id/email` | accountant | `{ to?, cc?, message? }`; draft → sent |
| GET | `/api/companies/:cid/purchase-orders/:id/pdf` | viewer | `application/pdf` copy of the order |
| POST | `/api/companies/:cid/purchase-orders/:id/mark-sent` | accountant | Draft → sent without email |
| POST | `/api/companies/:cid/purchase-orders/:id/receive` | accountant | `{ date?, lines?: [{ line, quantity }], location_id? }`; empty lines = everything outstanding |
| POST | `/api/companies/:cid/purchase-orders/:id/bill` | accountant | `{ date?, document_number?, category?, allow_duplicate? }` → `{ purchase_order, expense }` |
| POST | `/api/companies/:cid/purchase-orders/:id/cancel` | accountant | Only while nothing was received |

`PoInput`: `{ supplier: { name, trn?, email?, country, address? }, issue_date, expected_date?, currency,
exchange_rate?, lines: [{ item_id?, description, quantity, unit_code, unit_price, tax_category }], notes?,
location_id? }`. Reorder suggestions create draft orders from low stock ([ITEMS.md](ITEMS.md#reorder-points)).

An order the supplier answered in its portal carries `supplier_ack: { decision: "accepted" | "rejected", at,
note }` (summaries: `supplier_ack: decision`), written in by the next member request.

`POST /api/companies/:cid/inbound/:id/convert` accepts `purchase_order_id`. `GET /inbound/:id` returns a
suggested `purchase_order` (`{ id, number, total, status }`) for invoices that are ready to convert.

## Lines

A supplier invoice often mixes VAT treatments (a standard-rated item and an exempt one, imported services and
zero-rated goods) or kinds of cost. A purchase can have **lines** (`lines`, at most 200), each with its own
description, category, ledger account (`account`: an expense account of the chart, the category's when empty),
net and VAT amounts, VAT treatment, customs status, recoverable share, attribution, project, Corporate Tax tag
and employee-benefit record. The document's net and VAT are their totals; its treatment and category those of
the first line. A purchase without lines (every one recorded before lines existed) is one line, its header, and a
single line sent is stored as the header: one-line purchases post and report exactly as before.

- **VAT return:** each line in its own box (9, 3 and 10, 6, margin goods), the boxes computed line by line
  (RD Appendix 8; Decree-Law Art. 55); checks such as `expense_vat_mismatch` look at each line.
- **Ledger:** each line's cost on its account, input VAT (1300) and self-assessed VAT (2100) of every line;
  lines sharing an account post as one.
- **FAF:** one purchase listing row per line, `LineNo` 1..n under the same `InvoiceNo` (RD Appendix 5).
- **Corporate Tax:** each line's tag (`deductibility`, default by its category) applies to its account.
- **Projects:** a line's project (else the document's) takes its net.
- **Deductions:** a line may be negative (an advance invoiced earlier and deducted on the final bill), with VAT of
  the same sign; the document never goes below zero.
- **Imports and reading documents:** rows of a purchase file with the same supplier, number and date become one
  purchase with a line per row (`POST /import/expenses`, as other apps export bills; a row repeated as it was is
  the document twice, which the duplicate rule flags), its accounts checked against the chart as in the form (a
  restored backup too); the AI reader proposes lines when a document mixes treatments.
- **Limits:** capitalisation is per document (one fixed asset per purchase: a bill with an asset and running costs
  is entered as two purchases); a customs release is one line; employee-benefit exceptions are set on a one-line
  purchase in the form (the API takes them per line); landed costs and stock clearing take the first line's account.

## When input tax is recovered

A tax invoice that arrives late is recorded with its own date and `received_on` (the day it was received; for a
supplier credit note, the day the credit note was received). Its **tax point**, `max(date, received_on)`, decides
the VAT return, the period lock and the day it is booked (`tax_point` on output); the FAF keeps the supplier's
date. `vat_date` claims it in a later return. Decree-Law Art. 55(1), Executive Regulation Art. 54(2) and FTA
VATP017: input tax is recovered in the first period the tax invoice is held and payment intended, or the next;
a claim later than that raises `input_tax_recovered_late` (correct it by voluntary disclosure). A credit note
reduces input tax in the period it is received (Art. 63(2)), whether the earlier period is open or filed, and
takes no `vat_date`. Purchases without `received_on` keep their date: no figure moves. A purchase paid when
bought is paid on its tax point unless `paid_at` says otherwise.

What a bill recovers changes later ([TAX-FILING.md](TAX-FILING.md#unpaid-bills-and-cash-payments)): its input tax is
taken back in the return holding the first day after six months past its due date while it is unpaid (Executive
Regulation Art. 54(2)), or from the day of its supplier's bad-debt notice (Decree-Law Art. 64(2); *Record the
supplier's bad-debt notice* under the bill's payments), and recovered again as it is paid. A supply of more than AED
100,000 (without VAT) paid, or to be paid, in cash from 1 January 2027 recovers none ([Cash
payments](TAX-FILING.md#cash-payments)): payment method *Cash*, a bill's payments in cash, or *How will it be paid?*
(`intended_payment_method`) *Cash* on a bill. The bill's payments list these changes with their days (`input_vat_changes`).

## Bills and payments

A purchase is either **paid when bought** (cash, card, an employee or a marketplace paid it; or by bank on its
date or `paid_at`) or a **bill to pay later** (`due_date` set, or `pay_later: true`, which takes the supplier's
payment terms, else its date). A bill is owed (2000 Accounts payable) from its tax point until the payments
recorded on it settle it, past its due date too (`overdue` on output); a date passing never pays it.

- **Payments** (`payments`, set by the server): `{ id, date, amount, method, reference?, account?, applied_with?,
  by? }` in the bill's currency, posted at its rate (the payment that settles it takes the exchange rounding).
  Recorded by bank matches (part payments: a line pays what it allocates, up to the open balance), payment
  batches, by hand (`POST /expenses/:id/payments`: a cheque, cash) or by credit applied. Accrual: Dr 2000 / Cr
  the account (a bank account's code, 1000 cash), per payment. Cash basis: each payment recognises the same
  share of every line's cost, of its input VAT and of its self-assessed VAT, rounded on the running total so the
  shares add up and the last payment takes the rest (MD 114/2023 cash basis).
- **Open balance** (`open_balance`): what is left; a part-paid bill stays in the payables lists for the rest.
- **Applying credit:** `POST /expenses/:id/apply-credit { credit_note_id, amount? }` applies an open supplier
  credit note (one entered to pay later) or an advance of the same supplier and currency to the bill, today: the
  same record on both documents (no money moves for a credit note: its own entry already reduced 2000; an
  advance's share moves from 1450 to 2000). The rest of a larger credit stays available. Removing either record
  (`DELETE /expenses/:id/payments/:pid`) takes back both; payments a bank line or a batch recorded (`by`) are undone
  there.
- **Self-billed credit notes** (Executive Regulation Art. 59(9)): one raised for a bill still owed is applied to it
  in the same transaction, so only the rest is paid, whenever and however the bill is paid.
- A bill with payments or credit applied (an advance once applied) is neither reversed nor deleted
  (`409 bill_has_payments`), nor turned into a purchase paid when bought, given another currency or made another
  kind of document (`422 due_date | currency | category: has_payments`), nor cut below what was paid
  (`422 net_amount: below_paid`).
- A bill or credit note a payment batch not paid yet holds takes no payment or credit beside it
  (`409 in_payment_batch`): the batch pays what it froze. A self-billed credit note for such a bill stays open.
- A bank line matched to several bills without amounts pays each what is left of it (the line must equal their
  total); matched to one bill, what the line paid (a part payment when less).
- **Purchases from before payments** (migration 0100, `companies.bills_open_from`): read as they were booked. A
  payment date still to come that day is the bill's due date and it stays owed until a payment is recorded; one
  already passed stays paid on that date, so filed periods and closed books never move, and so does one of that
  very day a bank line or a payment batch recorded (its bank line stays matched to it). An open bill brought over
  from another app that a bank line (or cash) paid keeps that payment.

## Supplier advances

Category `supplier_advance`: money paid to a supplier before its bill and before any tax invoice (a deposit on
imported goods, an advance the supplier has not invoiced yet). It posts Dr 1450 Advances to suppliers / Cr the
bank, carries no VAT (treatment out of scope) and no cost, and is applied to the supplier's later bills
(`apply-credit`); `open_balance` is what is left to apply. An advance that is itself a supply (the supplier's
tax invoice for it, imported services paid ahead) is entered as a purchase, and the final bill deducts it on a
negative line.

## Employee benefits

Category `employee_benefits` (6320 Staff benefits): goods and services employees use free of charge for their
own benefit. Their input tax is blocked (Executive Regulation Art. 53(1)(c) as amended by Cabinet Decision
149/2026 from 1 October 2026) unless `employee_benefit.exception` is one of: `labour_law` (accommodation only
where MOHRE requires it), `contract_or_policy` (from 1 October 2026 only in a case of FTA Decision 17/2026,
`policy_case`, with its condition: transport, remote food and work accommodation with `no_cash_alternative`;
new-hire accommodation up to 30 days of its service period; phones and internet, and parking, with a
`policy_file`), `health_insurance` (the employee, one spouse and three children under 18: `spouses`, `children`),
`deemed_supply`. Without a valid exception the recoverable share is set to 0. The VAT return check
`employee_benefit_input_claimed` lists purchases dated from 1 October 2026 that claim input tax although their
exception holds only in part (a larger family, a new hire housed over 30 days). Expense-claim receipts carry the
same record. 6320 and 1450 are [accounts reserved for a role](LEDGER.md#accounts-reserved-for-a-role): a company
whose own account already held the code books these purchases at the role account's code the chart shows, never on
its unrelated account.

## Expense approvals

Approvals are off by default. An admin turns them on under **Purchases → Approvals**.

- **Who needs approval:**
  - accountants: always;
  - admins: only above an optional threshold (AED, VAT included);
  - the owner: never;
  - fees a marketplace kept from a payout ([MARKETPLACES.md](MARKETPLACES.md)): never, they are booked from
    the settlement.
- **Who decides:** admins and the owner. Nobody decides on their own expense, except the owner.
  Rejecting needs a reason; approving takes an optional comment. The decision sends the `updated_at` of
  the version that was reviewed: an expense edited since (or trashed) gets `409 expense_changed`.
- **Effect:** pending and rejected expenses stay out of the VAT return, the ledger, Corporate Tax, the
  dashboard and the CSV export. `expenses::load_range` returns approved expenses only.
  - Lists and backups still include them, marked `approval: "pending" | "rejected"`. Restoring a
    backup keeps that state (the restored ones have no known submitter, so any admin decides).
  - Imported expense rows follow the same rule as one entered by hand (no email per row).
  - A VAT or CT return warns with `expense_pending_approval` when pending expenses are dated in its period.
- **Re-review:** an expense goes back to pending when it is edited by someone whose change would need
  approval. A rejected expense is resubmitted this way.
- **Locked periods:** approval is refused for an expense dated in a filed (locked) period. Change its date
  first.
- **Emails:** approvers get an email when an expense is submitted. The submitter gets one when it is
  approved or rejected, with the reason.
- **Employee expense claims** use the same approvers (admins and the owner, never on their own claim
  except the owner) but always need a decision: see [EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md).
- **AI:** the in-app agent and MCP clients can list the queue (`list_expense_approvals`) but never approve
  or reject. That stays a human decision in the app.
- **Storage:** the state (`expenses.approval`) and the submitter (`expenses.submitted_by`) are plaintext,
  so queries can filter on them. The decision (who, when, comment) is encrypted (`expenses.approval_enc`),
  and so are the rules (`purchasing_settings`).

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/api/companies/:cid/expense-approvals` | viewer | `{ settings, pending, rejected }` with `submitted_by_name` and `can_decide` |
| GET | `/api/companies/:cid/expense-approvals/count` | viewer | `{ pending, rejected }`: expenses this member can decide, and their own rejected ones |
| PUT | `/api/companies/:cid/expense-approvals/settings` | admin | `{ enabled, threshold_aed? }` |
| POST | `/api/companies/:cid/expenses/:id/approve` | admin | `{ comment?, updated_at? }` → the expense with its new `updated_at`; `409 period_locked` when an entry it books (its date, payment or spread months) is in a closed period |
| POST | `/api/companies/:cid/expenses/:id/reject` | admin | `{ comment, updated_at? }` (comment required) |

## AI tools

| Tool | Access | |
| ---- | ------ | - |
| `list_purchase_orders` | read | Summaries, or one order with lines and receipts |
| `create_purchase_order` | write | A draft |
| `send_purchase_order` | critical | Email to the supplier (needs a human confirmation in the chat) |
| `list_expense_approvals` | read | The queue; deciding is human-only |
| `list_bills_to_pay`, `list_payment_batches`, `create_payment_batch` | read / write | Supplier payments ([SUPPLIERS.md](SUPPLIERS.md#paying-suppliers)); approving and sending stay human |
