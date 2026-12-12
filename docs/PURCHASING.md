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
- **Billing** creates the purchase (an expense):
  - it covers what was received, or the whole order when nothing was received;
  - it uses category `cost_of_sales` when stock-tracked items are on the order;
  - VAT is rounded once per category, as on the order's PDF and in its totals;
  - a foreign supplier is booked as reverse charge, with VAT self-assessed at 5% of the lines that would
    be standard rated here (S, AE); zero-rated, exempt and out-of-scope lines add none. One purchase has
    one treatment: an order mixing categories reports its whole net in that treatment's box (the VAT is
    right); record such a bill as one expense per category when the return needs the amounts split;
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
| POST | `/api/companies/:cid/purchase-orders/:id/bill` | accountant | `{ date?, document_number?, category? }` → `{ purchase_order, expense }` |
| POST | `/api/companies/:cid/purchase-orders/:id/cancel` | accountant | Only while nothing was received |

`PoInput`: `{ supplier: { name, trn?, email?, country, address? }, issue_date, expected_date?, currency,
exchange_rate?, lines: [{ item_id?, description, quantity, unit_code, unit_price, tax_category }], notes?,
location_id? }`. Reorder suggestions create draft orders from low stock ([ITEMS.md](ITEMS.md#reorder-points)).

An order the supplier answered in its portal carries `supplier_ack: { decision: "accepted" | "rejected", at,
note }` (summaries: `supplier_ack: decision`), written in by the next member request.

`POST /api/companies/:cid/inbound/:id/convert` accepts `purchase_order_id`. `GET /inbound/:id` returns a
suggested `purchase_order` (`{ id, number, total, status }`) for invoices that are ready to convert.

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
