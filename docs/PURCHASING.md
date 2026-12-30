# Purchase orders, matching, approvals, recurring bills and bills by email

## Purchase orders

A purchase order is a commitment to a supplier. Nothing reaches the VAT return or Corporate Tax until
the order is billed (turned into a purchase).

- **Statuses:** draft → sent → partially received → received → partially billed → billed, or cancelled.
  - Only drafts can be edited.
  - Drafts and cancelled orders can be deleted.
  - An order can be cancelled while nothing has been received, also once its receipts were [taken back](#taking-a-receipt-back).
  - An order is partly billed while some of it is billed and billed once every line is billed in full; a partly billed
    order still receives goods and takes more bills. **Close** (`POST …/close`) ends a partly billed order whose rest
    will not come (a short delivery): it becomes billed.
  - When the supplier bills every line before delivery, **Receive** stays available until every quantity arrives.
    Outstanding units still count as on order. When the rest will never come, **Close** ends it too: nothing more is
    received and it leaves "on order"; what was billed and never arrived stays the bill's cost until the supplier's
    credit note takes it back. A closed order stays closed. Neither can be billed again.
- **Numbering:** `PO-00001`, per company. Numbers are never reused.
- **Supplier:** name, TRN, email, country and address are kept on the order. The form suggests suppliers
  from earlier orders and purchases; a supplier's profile (bank details, portal link) lives under Purchases →
  Suppliers ([SUPPLIERS.md](SUPPLIERS.md)). A supplier with a portal link sees the order once it is sent and
  can acknowledge or reject it, or send its invoice against it.
- **Lines:** optional catalogue item, description, quantity, unit, unit price excluding VAT, and the VAT
  category the supplier charges (S 5%, Z, E, O). Foreign currency needs an exchange rate to AED.
  The editor converts an item's AED catalogue cost into the order currency at that rate. A price
  you enter yourself stays in the order currency when you change the rate.
  The order, supplier portal, email and PDF show up to four decimal places for a unit price.
  A price of AED 0.004 for 10,000 labels gives a line amount of AED 40.00.
- **Email:** the order goes to the supplier as a bilingual plain-text email with the order attached as a
  PDF (`{number}.pdf`, the same renderer as invoices, without our bank details), the company as sender name
  and its email as reply-to. Orders can also be marked as sent when they went out another way. A draft edited while its
  letter is on the way stays a draft, because the supplier has the version before the edit: `409 edited_while_sending`,
  send it again.
- **Receiving goods** (full or partial; a quantity can never exceed what is outstanding):
  - enter at least one nonzero quantity, or explicitly request all outstanding goods with `receive_all: true`.
    A cleared form records nothing. Tracked lots and serials still need individual lines.
  - stock-tracked catalogue items get a stock receipt at the order price in AED, at the order's
    delivery location (`location_id`, "Deliver to"), unless the receipt names another; without one,
    at the receiver's default location ([ITEMS.md](ITEMS.md#locations)); each received line can name
    batches with expiry dates, serials and bins (`lines: [{ line, quantity, lots }]`, required for batch and
    serial items, [ITEMS.md](ITEMS.md#batches-serials-and-bins));
  - until the order is billed, the receipt is owed to the supplier (Dr Inventory, Cr Accounts payable);
  - excise goods from a supplier abroad, for a company registered for Excise on that day, need to say who pays their
    excise (`lines.N.excise`: `import` or `duty_paid`; else `422 lines.N.excise: required`). An `import` is in box 1 of
    the Excise return, with its customs declaration number (`permit_no`); duty-paid goods can name the supplier's proof
    (`supplier_excise_declaration`, [EXCISE.md](EXCISE.md#taxable-events-and-deductions)). Both are optional for a
    supplier in the UAE;
  - the stock receipts and the order are saved together: a second receipt of the same units at the same
    moment (another tab, a retry) gets `409 purchase_order_changed` and books nothing.
- **Billing** creates the purchase (an expense), a bill to pay later due on the supplier's payment terms
  ([SUPPLIERS.md](SUPPLIERS.md#payment-terms); none: on its date). An order takes several bills
  ([Several bills and matching](#several-bills-and-matching)):
  - it covers what the request names (`lines: [{ line, quantity, unit_price? }]`, the supplier's quantities and prices),
    else what was received and is not billed yet, or, when nothing was received at all, what was ordered and is not
    billed yet; nothing left to bill answers `409 nothing_to_bill`;
  - default receipt and bill quantities subtract what was already received or billed at the order's
    four-decimal precision.
  - it has a line per order line with that line's VAT category (see [Lines](#lines)): an order mixing S, Z
    and E lines bills into one purchase whose lines land in their own boxes; one line is the purchase itself;
  - lines of stock-tracked items get category `cost_of_sales`, the others `other` (`category` in the request
    sets every line);
  - VAT is rounded per category, as on the order's PDF and in its totals. Each line receives the increase
    in the rounded category tax so even a one-fils line cannot be assigned negative tax (Executive
    Regulation Art. 61). For foreign-currency reverse charge, Fiscenvo keeps 5% of the net to
    four decimals until conversion and rounds the AED tax per line, including purchases from a
    bank statement and [expense claims](EXPENSE-CLAIMS.md#imported-services-and-goods).
  - a foreign supplier's standard-rated line (`S`) is shown as reverse charge (`AE`). The editor, approval
    threshold, PDF, email and portal use only VAT owed to the supplier. The buyer self-assesses 5% on the
    purchase (VAT Decree-Law Art. 48(1)).
  - for a foreign supplier's S and AE lines, catalogue goods default to imports declared to UAE Customs (box 6).
    Services and non-catalogue lines default to box 3. Confirm each taxable line's customs treatment on conversion.
    Use `not_declared` for goods outside the declaration. Declared goods accept the [import value](TAX-FILING.md#imported-goods)
    and can instead be paid at customs or suspended. The FTA VAT Returns User Guide explains boxes 3, 6 and 10.
    A domestic AE line uses reverse charge. Zero-rated, exempt and out-of-scope lines carry no VAT.
  - the duplicate check of manual entry applies (FTA checklist 2.17): a supplier invoice number already
    recorded for the supplier answers `409 duplicate` (the message names the purchase) unless the request says
    `allow_duplicate: true` after the user confirmed it;
  - the purchase and the billed mark are saved together (also when a supplier e-invoice bills the order):
    a second bill at the same moment gets `409 purchase_order_changed` and records nothing;
  - on each order line, delivery and bill quantities match in recording order. The stock links are saved in
    the same transaction as the bill or receipt, including a bill received before delivery. Only the matched
    units clear the receipt liability, once both documents have reached the books. An invoice awaiting approval
    reserves its units and leaves the goods owed until approval ([ITEMS.md](ITEMS.md#ledger-postings-itemspostings)).
    Each stock allocation credits the matching purchase line's account and dimensions. For a service of AED 100
    followed by goods of AED 1,000, receiving and billing all the goods leaves AED 100 in service expense.
    On the accrual basis, ordered stock billed before delivery goes to 1250 Goods in transit on the bill's
    booking day (IAS 2.34). This applies to bills booked from the company's `ledger_rules2_from` date, including
    received e-invoices. Each delivery takes its share into 1200. Of 100 units billed at AED 10 on 28 September,
    all AED 1,000 are an asset at 30 September. Receiving 60 on 3 October leaves AED 400 in transit and no cost
    of sales. Closing the delivery short charges that AED 400 to the bill line's account and dimensions on the
    closing day and releases it for other receipts or landed costs. An advance paid before the bill in another
    currency changes the cost of the units still in transit on the day it is applied. Delivery or a short close
    clears their adjusted cost. The cash basis follows payments and receipts.
  - goods of an order in another currency come in at the order's price and the Central Bank's rate of the day they are
    received (IAS 21.21-22; the order's rate on its own day, and when none can be had), kept on the receipt
    (`exchange_rate`) with the line's amount in that currency (`foreign`), which is converted and rounded once. When their bill comes later, what the rate moved in between is an exchange difference on 7300 on the
    bill's day (IAS 21.28). At the order price the receipt keeps its own rounded value. EUR 1,000 received at 4.115714
    and billed at 4.091429 stays AED 4,115.71 in stock and credits AED 24.28 to 7300. Goods billed before they arrive cost what the bill booked. Receipts recorded without a
    rate keep the bill's whole difference as price;
  - stock costs what the supplier charges (IAS 2.10-11). When the bill's price or VAT that cannot be
    recovered makes the goods cost more or less than the order's price they came in at, the difference moves to the goods
    on the day both the receipt and the bill are in the books: the share still in the average cost of the stock goes to
    Inventory, the rest to Cost of sales ([ITEMS.md](ITEMS.md#ledger-postings-itemspostings)). 100 units received at AED 10 and billed at
    AED 9.50 are worth AED 950. Editing the bill's price moves the difference with it. Bills linked to their receipts by
    earlier versions keep the order's price in stock and the difference in the bill's account.
    An edit or a corrected copy is compared with the bill line by line: a line is the same one when it has the same
    description and net amount, else the same description at another price, else the same net amount in other words, first in
    its own place, then in another when only one line fits. So a line added, taken off or moved changes nothing about the
    others. A line that is gone, that changed both its description and its net amount, or that took another line's
    description no longer says what its goods cost (`regrouped` on the bill's line): they are at the order's price, also
    those that arrive after it. Bills an earlier version regrouped as a whole (`regrouped` on the bill) stay so;
  - a filed or closed period never changes: a bill whose price differs from the order's is refused (`409 period_locked`)
    when the later of its date of supply and the receipt's date is on or before the last closed day, also in an earlier
    period still open, and any bill when it would clear a receipt on a closed day. This holds for a new, edited, approved,
    reversed, replaced, deleted or restored bill: date the supplier's correction after the closed period.
- **Incoming e-invoices:** when a supplier e-invoice matches an open order, the conversion offers to bill
  that order (an invoice only: a supplier credit note bills no order, `422 purchase_order_id: invalid`). A match needs the same supplier (TRN, else name) and currency. An explicit order number
  (IBT-013, however its case, spaces and punctuation are written) takes precedence. A reference that names none of your
  orders suggests none, and you can choose one of the supplier's open orders. An invoice with no reference (or `NA`)
  matches a net amount within
  1% (at least 1.00) of what is still billable on it (received and not billed, or ordered and not billed when
  nothing was received). The e-invoice's lines are matched to the order's: by the order line they name
  (`OrderLineReference/LineID`, BT-132, numbered from 1 as on the order), else the order line of the same item, else
  the same description, else the same position when both have as many lines; a line on no order line is a difference
  (`unordered`), as is a positive header charge, unless exactly one unbilled order line has its description and
  amount. A line is one of your items when its GTIN (BT-157, `StandardItemIdentification`, scheme 0160) is that
  item's barcode, else when the seller's item identifier (BT-155, `SellersItemIdentification`) is its SKU (case aside),
  and only one item matches; the e-invoice's detail names it under the line (`line_items`). The purchase is the
  e-invoice as the supplier issued it.

## Taking a receipt back

Goods entered as received that did not come are taken back on the order, whole or in part (`POST …/receipts/take-back`, with a
reason), as far as no bill covers them: of 100 received and 10 billed, 90. The units leave stock and payables as if they had
never been entered ([ITEMS.md](ITEMS.md#taking-an-entry-back) says what is refused and what the books show), the order counts
them as outstanding again and returns to its earlier status (sent, partially received); one that was closed stays closed. The
order lists them under `taken_back: { date, lines, reason, by, at }[]`; the audit log has
`purchase_order.receipt_taken_back`. The units of a serial-numbered item go whole. Goods a bill covers stay (`409 receipt_billed`, `422 lines.N.quantity: out_of_range`): reverse
or delete that bill first.

## Several bills and matching

An order is billed in as many bills as the supplier sends. Each order line keeps what arrived (`received`) and
what was billed (`billed`, by every bill); each bill is kept on the order (`bills: [{ expense_id, date,
document_number, lines: [{ line, quantity, unit_price, net }], variances, by, at, out? }]`), so no quantity is billed twice
without it being seen.

**A bill that leaves the books leaves its order.** A bill reversed without a corrected copy, deleted or rejected stays in the
list, marked `out`, and bills nothing: its quantities are free again, the order has the status and the actions it would
have without it (bill it again, or cancel it when nothing arrived), and the goods it covered meet the order's other bills
in recording order. If linking them would change a closed day, they stay unbilled where that preserves the
other bills' entries, including goods in transit. If neither allocation preserves those entries, the removal
is refused (`409 period_locked`). All of it is one transaction. Restoring a deleted bill, approving a rejected one or submitting it again claims the
same quantities, behind the bills that are there by then; `409 order_billed` when they leave no room for them. On an order
cancelled meanwhile the bill stands on its own. An order with bills recorded against it is not deleted (`409 has_bills`).
Orders that a deleted, reversed or rejected bill still holds are put right by the next `POST /automation/run`
(`repaired.purchase_orders`: how many bills left).

Every bill is checked line by line against the company's matching rules (Purchases → Approvals → Documents, admins;
`matching` in the approval settings):

- **A bill may cover** (`bill_on`): what was ordered (`ordered`, two-way matching, the default)
  or what was received (`received`, three-way matching: goods must arrive before they are billed);
- **Quantity tolerance** (`quantity_tolerance_pct`): a line's billed quantity, with every earlier bill, may exceed the
  ordered (or received) quantity by this share;
- **Price tolerance** (`price_tolerance_pct`): a line's billed amount may exceed its quantity at the order's price by
  this share (compared on the rounded line amounts).

A difference beyond them (`variances: [{ line, kind: quantity | price | unordered, expected, actual }]`: a quantity
billed in all against the one allowed, a line amount against its amount at the order's price) **holds the bill from
payment batches**: it is booked like any bill (its VAT and cost count), it is listed with `state: "on_hold"` among the
bills to pay and a batch refuses it (`422 expense_ids.N: on_hold`), until an admin or the owner other than the member
who recorded it approves it (Approvals → Documents, or `POST …/purchase-orders/:id/bills/:bill/approve`). Rejecting it
keeps it held (a disputed bill: the supplier sends a credit note) and it can still be approved later. The decision
stays on the order (`bills[].hold`, `bills[].hold_request.decision`). A payment recorded by hand or matched from the
bank is a person's decision and is not held. A corrected copy of the bill is held from the member who entered the copy,
also when another member's approval of the copy brings it to the order; the notice goes to the other approvers and names
that member.

Editing the supplier's bill recalculates the variance using its original order quantities, current
amounts and current matching tolerances. An edit that changes the supplier, currency or bill type
requires a separate purchase (`409 linked_bill`). A line that is new, or that nothing identifies as one of the lines
before, is listed as unordered for review; the others are compared with the order as before. A prior exception or dispute needs a fresh decision after the bill's details
change, even when the revised prices are now within tolerance. The latest request controls availability
for batches. Notes and part-payments leave the match intact. Both decisions must include the request's
`updated_at` from the approvals queue. Reload on `409 changed`. For an older pending request whose
purchase has already changed, save the current bill again to submit it for review.

**Reverse and re-enter** ([LEDGER.md](LEDGER.md#corrections-by-adjusting-entries)) puts the corrected copy in the bill's
place, in the transaction that reverses it: the copy covers the same receipts and the same quantities of the order, so
stock and payables stay as they were, and it is matched again. A bill that was ever held is held again under the copy
until an admin decides, and so is a copy that names another supplier. The copy must keep the currency and stay a bill to pay
later (`409 linked_bill`), and must cover the landed costs and receipts already taken from the purchase
(`409 landed_cost`).

Orders billed by earlier versions, which allowed one bill per order, show on their lines what that bill
covered.

## Approvals

Approvals are off by default; owners and admins set them per kind of document under **Purchases → Approvals** (`PUT
/approvals/settings`). The rule is the expenses' ([Expense approvals](#expense-approvals)): accountants always wait,
admins above the kind's threshold (AED, VAT included), the owner never; nobody decides on their own document but the
owner. The decider sends the `updated_at` of the request they reviewed; a document changed after it was submitted is
refused (`409 changed`, or `409 invoice_changed` for an edit saved while the approval issues it) until it is submitted
again: an approved invoice is issued only as it was approved. Rejecting needs a reason.

- **Sales invoices and credit notes:** issuing (`POST /invoices/:id/issue`, also the assistant's tool and a recurring
  schedule that issues on its own) answers `202` with the draft and its `approval` instead; the draft keeps no number
  until an admin approves it. What the document lacks to be issued (an IBAN for a transfer, a batch to choose) is refused
  first, to the member who issues it (`422` as for issuing, nothing submitted); only the customer's credit is left to the
  approver. The decision, issue and next number of the series commit together. The threshold is
  compared with the total issuing gives the document (a credit note's VAT settled against its invoice, a percentage
  worked out as for a new document). When it comes to more than was submitted, because another credit note was issued
  meanwhile, approving answers `409 amount_changed`: issuing again submits the new amount.
  A resubmission that changes the request during approval leaves the draft unnumbered for review. A rejected
  draft shows why; issuing it again submits it again. Credit and re-issue (`POST /invoices/:id/reissue`), whose credit
  note is issued at once, is refused while the member's credit notes wait (`409 approval_required`). Till receipts
  (point of sale) and marketplace settlement invoices issue immediately because they record completed sales.
  Approving checks the customer's credit again ([STATEMENTS.md](STATEMENTS.md#credit-control)): past its limit or
  on hold, the approver gives the reason to go ahead (`credit_override_reason` on `…/approve`; the app asks for it),
  else the reason an owner or admin gave when submitting (`POST …/issue` with `credit_override_reason`: kept, sealed,
  with the request and shown in the queue; submitting again replaces it) is used.
- **Purchase orders:** emailing or marking sent answers `202` with the order and its `approval`; once approved as it
  is (an edit needs a new approval), it can be emailed or marked sent. Choosing which of several suppliers of its name it
  is for is no edit of what was approved.
- **Manual journals** (and their reversals, recurring journals): a journal that waits (`202 { id, approval: "pending"
  }`) is not in the books, the reports or the trial balance until approved (`posted: false` in the list); approving it
  posts it (refused when its date is in closed books or, for a journal on a VAT account, in a filed VAT period, `409
  period_locked`); a rejected one never posts and cannot be
  reversed (`409 not_posted`).
- **Bills held by matching:** see [Several bills and matching](#several-bills-and-matching).
- **Direct-debit collections** (rule `direct_debits`, kind `dd_collection`): a collection an accountant (or an admin
  above the amount) asks for waits before an owner or admin can send it to the bank; it is decided on
  `POST /direct-debits/collections/:id/{approve,reject}` and its queue entry links its invoice
  ([DIRECT-DEBITS.md](DIRECT-DEBITS.md)).

What a **schedule** makes (recurring invoices issued on their own, booked bills, journals) waits as a document of the member
who last saved the schedule would, by the role they have now, whoever opens the company when it is due, and is submitted in
their name. A schedule that does not say who set it up, or whose maker left the company, counts as an accountant's: saving
it again makes it yours.

Approvers get an email when something is submitted, the maker when it is decided. Automation rules hear `submitted`
(invoices, orders) and `approved` (orders) ([CUSTOMIZATION.md](CUSTOMIZATION.md)). The requests are rows of
`approval_requests` (kind, record, state and submitter in plaintext; what was submitted and the decision sealed with
the company key); each request stays with its decision for the history. The assistant and MCP clients list the queue
(`list_expense_approvals`, `requests`) and never decide: there is no tool for it.

## Recurring bills

Rent, subscriptions and utilities repeat (Purchases → Recurring bills, `/recurring-bills`). A schedule holds the
purchase (supplier, description, category, amounts, VAT treatment, currency) and its cadence as recurring invoices do
([SALES.md](SALES.md): weekly, monthly, quarterly or yearly, every N, first and last date, at most N times). Each run
of the automation (`POST /automation/run`, when a member opens the app) makes the due bills, each dated on its run,
covering its period (from that date to the day before the next one: the cost is spread over it on the accrual basis),
due on the supplier's payment terms; VAT and recovery left out are worked out as for any purchase
([API.md](API.md#expenses-purchases-input-vat)); missed runs are caught up (at most 36 per schedule and call), each date once even
when two runs meet (`recurring_runs`). `PUT /recurring-bills/:id` replaces the schedule: the page sends back what its form does
not show (recovery, project, dimensions, custom fields, the lines of a bill that has several, whose amounts it leaves alone).

- **Expected bills** (default): each run makes an *expected bill* (`approval: "expected"`), out of the books like one
  waiting for approval: no cost, no input VAT, nothing owed. The supplier's invoice confirms it (`POST
  /expenses/:id/confirm { document_number, date?, due_date?, received_on?, updated_at? }`: booked, or waiting for approval
  as any purchase of that member. It is due by the supplier's payment terms as they are then, from the invoice's date, and
  with another date it takes the Central Bank's rate of that date, unless a person typed them) or its e-invoice replaces it: an incoming e-invoice suggests the expected bill it most likely
  is (`expected_bill`: same supplier, currency, net within 1%), and converting it with `replaces` moves the expected
  bill to the trash in the same transaction, so cost and VAT are there once (Decree-Law Art. 55(1): input tax needs the
  tax invoice).
- **Booked bills** (`book: true`): each run books the purchase at once (expense approvals apply as to a purchase of the member
  who set the schedule up, see [Approvals](#approvals)); a run into a closed period (a filed VAT period or closed books) is not made: the schedule
  pauses with the reason and that date is skipped, so resuming it goes on with the next one.

## Bills by email

A mailbox for bills (Settings → Email server → **Mailbox for bills**, owners and admins, browser sessions only):
suppliers email their bills to it and each automation run (and **Check now**, `POST /inbound/mailbox/fetch`, accountants)
reads up to 20 new messages:

- PDF and image attachments land in the document inbox (`uploaded_by: "Email: <sender>"`), e-invoice XML (UBL, PINT AE)
  among the incoming e-invoices with `source: "email"` and the `sender`: a copy received by email, not a delivery
  through the e-invoicing network (MD 243/2025), checked and converted like any other;
- what an attachment is comes from its content, not its name; a PDF with active content (JavaScript, launch actions,
  embedded files) is refused, an attachment above its limit (5 MB, XML 2 MB) or a message above 2 MB is skipped, and
  at most 10 attachments of a message are taken (the rest count as ignored); each
  refusal is in the run's result (`refused: ["active_content" | "too_large" | "malware"]`: `malware` when the
  operator's malware scanner flags an attachment), the settings card and the audit trail
  (`bills_mailbox.refused`, reason only);
- **Only from these senders** (`senders`: addresses or `@domains`): other senders are ignored (empty: everyone). The
  sender address can be forged: the allow-list filters, it does not authenticate;
- each message is read once: a UID checkpoint per folder and its Message-ID (hashed with the company id) claimed in the
  transaction that stores what it brought, so a copy of the same message adds nothing.

Use a mailbox or folder for bills only: it is read from its oldest message. The sign-in is sealed with the company key
(`companies.bills_imap_enc`, re-encrypted on key rotation, not in backups); IMAP over TLS only. The mailbox is read
only while a member's request holds the company key. While a fetch is running, saving or deleting the
settings returns `409 mailbox_busy`. Retry after the check finishes. Changing the server, port, account
or folder resets the read position. Each message and its read position are saved together.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/api/companies/:cid/purchase-orders` | viewer | Summaries, newest first |
| POST | `/api/companies/:cid/purchase-orders` | accountant | Create a draft (`PoInput`) |
| GET | `/api/companies/:cid/purchase-orders/suppliers` | viewer | Suppliers seen on orders and purchases |
| GET / PUT / DELETE | `/api/companies/:cid/purchase-orders/:id` | viewer / accountant | Read, edit a draft, delete a draft or cancelled order (`DELETE ?updated_at=`: `409 purchase_order_changed` when it changed since that version). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| PUT | `/api/companies/:cid/purchase-orders/:id/supplier` | accountant | `{ supplier_id }`: which supplier profile an order in any status belongs to, when several fit it (`422 supplier_id: invalid` for one that does not); only that supplier's portal shows it. `409 order_answered` once a supplier has answered it: make a new order for another supplier. `supplier_id` in `PoInput` says the same on a draft |
| POST | `/api/companies/:cid/purchase-orders/:id/email` | accountant | `{ to?, cc?, message? }`; draft → sent |
| GET | `/api/companies/:cid/purchase-orders/:id/pdf` | viewer | `application/pdf` copy of the order |
| POST | `/api/companies/:cid/purchase-orders/:id/mark-sent` | accountant | Draft → sent without email |
| POST | `/api/companies/:cid/purchase-orders/:id/receive` | accountant | `{ date?, lines?: [{ line, quantity, lots? }], receive_all?, location_id? }`. Send positive lines or `receive_all: true` alone. Empty or all-zero quantities return `422 lines: required`. Order detail exposes `can_receive`, including for fully billed orders awaiting delivery |
| POST | `/api/companies/:cid/purchase-orders/:id/receipts/take-back` | accountant | `{ updated_at, receipt, at, reason, lines?: [{ line, quantity, lots? }] }` → the order. `updated_at` is the order's as it was read, always asked for (`422 updated_at: required`, `409 record_changed` when the order changed since). `receipt` is the place in `receipts` and `at` its `at` (`409 purchase_order_changed` when they no longer agree); without `lines`, everything of it that is not billed. `lots` names the batches or serial numbers when only some of several go (`422 lines.N.lots: required \| mismatch`; `invalid` for a part of a serial number) |
| POST | `/api/companies/:cid/purchase-orders/:id/bill` | accountant | `{ date?, supply_date?, permit_no?, customs?, document_number?, category?, allow_duplicate?, lines?: [{ line, quantity, unit_price?, customs?, import_value? }] }` → `{ purchase_order, expense }` |
| POST | `/api/companies/:cid/purchase-orders/:id/close` | accountant | An order whose rest will not come (partly billed, or billed in full with goods still to arrive): billed, `closed_at` set, receives no more |
| POST | `/api/companies/:cid/purchase-orders/:id/bills/:bill/approve` | admin | `{ comment?, updated_at }`: releases a bill held by matching |
| POST | `/api/companies/:cid/purchase-orders/:id/bills/:bill/reject` | admin | `{ comment, updated_at }`: keeps it held |
| POST | `/api/companies/:cid/purchase-orders/:id/approve`, `…/reject` | admin | An order waiting for approval before it goes out |
| POST | `/api/companies/:cid/purchase-orders/:id/cancel` | accountant | Only while nothing was received |

`PoInput`: `{ supplier: { name, trn?, email?, country, address? }, issue_date, expected_date?, currency,
exchange_rate?, lines: [{ item_id?, description, quantity, unit_code, unit_price, tax_category }], notes?,
location_id? }`. Reorder suggestions create draft orders from low stock ([ITEMS.md](ITEMS.md#reorder-points)).

An order the supplier answered in its portal carries `supplier_ack: { decision: "accepted" | "rejected", at,
note }` (summaries: `supplier_ack: decision`), written in by the next member request.

`POST /api/companies/:cid/inbound/:id/convert` accepts `purchase_order_id`. `GET /inbound/:id` returns a
suggested `purchase_order` (`{ id, number, supplier_name, total, status }`) for invoices that are ready to convert, and
`order_choices` (the same fields) when the supplier's reference names none of your orders or several supplier profiles fit.

## Lines

A supplier invoice often mixes VAT treatments (a standard-rated item and an exempt one, imported services and
zero-rated goods) or kinds of cost. A purchase can have **lines** (`lines`, at most 200), each with its own
description, category, ledger account (`account`: an expense account of the chart, the category's when empty),
net and VAT amounts, VAT treatment, customs status, recoverable share, attribution, project, Corporate Tax tag
and employee-benefit record. The document's net and VAT are their totals; its treatment and category those of
the first line. A purchase without lines (such as every purchase recorded by earlier versions) is one line, its header, and a
single line sent is stored as the header: one-line purchases post and report the same as purchases without lines.

- **Receipt scans.** For reverse charge, the suggested purchase keeps the full price paid to the
  supplier and calculates 5% separately. Confirm the treatment and, for goods, the customs status.
  The recoverable VAT preview rounds the tax on each line in AED before applying the recovery share.
- **Edits.** Editing the document preserves each line's VAT use, customs treatment, project, employee-benefit
  evidence and Corporate Tax selection. To repeat a decision explicitly, apply the first line's VAT use or Corporate
  Tax selection to all lines. VAT Decree-Law 8/2017 Art. 54 and Executive Regulation Arts. 53 and 55 distinguish
  recoverable uses and blocked input tax. Corporate Tax Decree-Law 47/2022 Arts. 32–33 cover restricted
  entertainment and non-deductible amounts.

- **Not registered for VAT.** A company that is not registered recovers no input tax (Decree-Law Arts. 54 and 55(1)):
  a new purchase, however it is recorded (by hand, from a file, an order, a claim, a bank line or an e-invoice), takes
  the VAT the supplier or Customs charged as cost (`recoverable_percent` 0). Self-assessed VAT keeps its two equal sides.
  The day the purchase counts in the return decides (the later of its date, supply and receipt, or its `vat_date`). With
  a last day of registration in the tax settings, that day against the registration, so a late bill of the final period
  is still recovered; without one, the company must be registered now, and with an assigned first VAT period the day must
  not be before it. To claim input tax paid before registering (Art. 56), set the purchase's `vat_date` in the first
  return and its recoverable share. Until its day falls in the registration, an edit that asks for a larger share than the
  purchase has is refused (`422 recoverable_percent: vat_date_needed`, or `lines.N.recoverable_percent`), and a corrected
  copy recovers none. Purchases recorded with a share stay as they are; **Accounting → Close** counts those of a day without registration
  (`input_vat_not_registered`).
- **VAT return:** each line in its own box (9, 3 and 10, 6, margin goods), the boxes computed line by line
  (RD Appendix 8; Decree-Law Art. 55); checks such as `expense_vat_mismatch` look at each line.
- **Ledger:** each line's cost on its account, input VAT (1300) and self-assessed VAT (2100) of every line;
  lines sharing both an account and a Corporate Tax tag post as one.
- **FAF:** one purchase listing row per line, `LineNo` 1..n under the same `InvoiceNo` (RD Appendix 5).
- **Corporate Tax:** each line's tag (`deductibility`, default by its category) applies to its own cost, also when
  lines of different tags share an account ([LEDGER.md](LEDGER.md#corporate-tax-tags-on-expenses)).
- **Projects:** a line's project (else the document's) takes its net.
- **Deductions:** a line may be negative (an advance invoiced earlier and deducted on the final bill), with VAT of
  the same sign; the document never goes below zero.
- **Imports and reading documents:** rows with the same supplier, document kind, number and date become one
  purchase with a line per row. The header details must agree across all lines. In `POST /import/expenses`
  a repeated row prompts a duplicate warning. Both imports and restores check accounts against the chart.
  A file's rows take what the form takes: what only Fiscenvo writes (supplier and supply checks, a recovery marked handled,
  voucher numbers, links, the source of a rate) is dropped, and a payment in a row is checked and valued as one typed on
  the bill. Restoring a backup keeps them.
  The document reader proposes lines when a document mixes treatments.
  What a file says was paid (`paid`) or is still owed (`open`) counts against the whole document, with all its lines and the
  VAT the file left out: net 1,000 without VAT and 450 open is 600 paid. A purchase not paid in full is a bill, due on its own
  date when the file names no other day.
- **Out to a file and in again.** Settings → Import / Export writes one row per purchase. `paid` is only the money that moved,
  with its last day, its means and, in another currency, its rate; what an advance, a credit note, a loan or a cheque not cashed yet
  settled is in `applied`. Read into another company, the bill owes that part again and the import names it: apply the advance
  there. The day the tax invoice was received and the VAT return date go with it, so its VAT stays in its return. Several payments
  become one, of the last day, from the company's main bank account (or cash); the lines become one. A purchase whose lines have
  different VAT, payments by different means and a release from customs suspension cannot be said in one row: they are written as
  `mixed` or `released` and refused on the way in. Enter them by hand, or move the company with a full backup.
- **Import amounts.** On an import, put supplier cost in `net_amount` and the Art. 35 VAT base in `import_value` for
  each line. Map `supplier_country`, `treatment` (`import_goods`), `customs`, `permit_no` and
  `supply_date` for the declaration. Give reverse-charge VAT in its own `vat_amount` column even
  if zero. A supplier total does not include that tax.
- **Limits:** capitalisation is per document (one fixed asset per purchase: a bill with an asset and running costs
  is entered as two purchases); a customs release is one line; employee-benefit exceptions are set on a one-line
  purchase in the form (the API takes them per line); landed costs and stock clearing take the first line's account.

## When input tax is recovered

A tax invoice that arrives late is recorded with its own date and `received_on` (the day it was received; for a
supplier credit note, the day the credit note was received). Its **tax point**, `max(date, received_on)`, decides
the VAT return, the period lock and the day it is booked (`tax_point` on output); the FAF keeps the supplier's
date. Under the reverse charge the output VAT stays on the date of supply: with that day's return filed the entry
answers `409 reverse_charge_filed`, and with only the books closed `409 reverse_charge_books_closed` ([what to
do](TAX-FILING.md#when-input-tax-is-recovered)). `vat_date` claims it in a later return. Decree-Law Art. 55(1), Executive Regulation Art. 54(2) and FTA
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
  by?, cheque?, cheque_date? }` in the bill's currency, posted at its rate (the payment that settles it takes the exchange rounding).
  Recorded by bank matches (part payments: a line pays what it allocates, up to the open balance), payment
  batches, by hand (`POST /expenses/:id/payments`: a cheque, cash) or by credit applied. Accrual: Dr 2000 / Cr
  the account (a bank account's code, 1000 cash), per payment. Cash basis: each payment recognises the same
  share of every line's cost, of its input VAT and of its self-assessed VAT, rounded on the running total so the
  shares add up and the last payment takes the rest (MD 114/2023 cash basis); a credit note applied takes its own lines
  and VAT off first ([LEDGER.md](LEDGER.md#credit-applied-on-the-cash-basis)).
- **Issued cheques** carry the instalment date on each payment (`cheque_date`). The
  [six months for input tax](TAX-FILING.md#unpaid-bills-and-cash-payments) depend on when the cheque
  is handed over, its date and any return. Payment for input tax counts on bank clearance.
- **Open balance** (`open_balance`): what is left; a part-paid bill stays in the payables lists for the rest.
- **Applying credit:** `POST /expenses/:id/apply-credit { credit_note_id, amount? }` applies an open supplier
  credit note (one entered to pay later) or an advance of the same supplier and currency to the bill, today: the
  same record on both documents (no money moves for a credit note: its own entry already reduced 2000; an
  advance's share moves from 1450 to 2000). The rest of a larger credit stays available. Removing either record
  (`DELETE /expenses/:id/payments/:pid`) takes back both; payments a bank line or a batch recorded (`by`) are undone
  there. While linked, both documents keep their supplier, document numbers and exchange rates. To correct
  a rate, remove and reapply the credit so both records and the realised exchange difference agree
  (IAS 21.28). An advance applied keeps its date too (`422 date: has_payments`): whether it was paid before the goods and the bill decides
  what they cost. Matching its bank line may date it earlier: its bills follow, unless that changes closed books, or input
  tax, the cost of goods sold or the cost of an asset in a filed VAT period (`409 period_locked`, also for applying or
  removing an advance that does so).
- **Self-billed credit notes** (Executive Regulation Art. 59(9)): one raised for a bill still owed is applied to it
  in the same transaction, so only the rest is paid, whenever and however the bill is paid.
- A bill with payments or credit applied (an advance once applied) is neither reversed nor deleted
  (`409 bill_has_payments`), nor turned into a purchase paid when bought, given another currency or made another
  kind of document (`422 due_date | currency | category: has_payments`), nor cut below what was paid
  (`422 net_amount: below_paid`). Deletion checks the current version and payments under the bill's row
  lock so a payment recorded during deletion remains in the books (FTA checklist 2.20).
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
(`apply-credit`); `open_balance` is what is left to apply. On the cash basis it is a cost of the day it is paid (Ministerial
Decision 114/2023 Art. 1), like a prepaid rent: Dr 7900 Other expenses / Cr the bank. Applied to a bill, that cost comes back
(Dr 1450 / Cr 7900) and the bill's own accounts and input VAT take its share (Cr 1450), so 40,000 paid in December is a cost
of that year and the January bill of 50,000 adds 10,000. In another currency, the part of a bill paid ahead costs what was paid
for it, at the advance's rate ([LEDGER.md](LEDGER.md#exchange-differences)). A bank line booked straight to 1450 is a cost, and money a
supplier gives back less cost, the same way; a journal posts as written. An advance paid before `ledger_rules2_from` stays in
1450 until it is applied. An advance that is itself a supply (the supplier's
tax invoice for it, imported services paid ahead) is entered as a purchase, and the final bill deducts it on a
negative line.

## Retention

A contractor holds back a share of a subcontractor's bill until the work is accepted. **Hold back** on a bill
(`POST /expenses/:id/retention { percent | amount, date? }`, a percent of its net) moves that much of what is
payable into **2010 Retention payable** (Dr 2000 / Cr 2010): it is kept among the bill's settlements as a
`retention` entry (no money moves), so the bill's open balance, payment batches, statements and ageing ask only for
the rest. **Release** (`POST /expenses/:id/retention/release { amount?, date? }`, default all of it) makes it
payable again (Dr 2010 / Cr 2000) to pay as usual; removing the entry undoes a hold made by mistake, but not one a
release draws on: on no day may the bill have released more than it held, checked under the bill's lock with every
change of its payments, so two releases at once never release it twice (`409 retention_released`). On the cash
basis nothing moves until the money does. The input tax of the bill is not taken back for the retention held (its
agreed payment date is its release, Executive Regulation Art. 54(2)); released, the six months of the rule run from
the release, so retention still unpaid six months after it is released has its input tax taken back the next day and
recovered when paid. A supplier's bad-debt notice (Decree-Law Art. 64(2)) counts released retention as owed from the
day it is released: a notice for the whole bill dated within those six months takes back all of its input tax on its
day. The supplier's own retention invoice (when it invoices retention when released) is simply a
later bill.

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
  approval. A rejected expense is resubmitted this way. An edit requiring fresh approval leaves a settled
  purchase in the books and returns `409 bill_has_payments` or `409 reconciled`. Undo the settlement or
  reset the match before resubmitting. A bank line cannot pay a purchase awaiting approval.
- **Locked periods:** an expense that counts in a filed VAT period or in closed books can be neither approved nor changed,
  so decide on it before the return is filed. An invoice that arrives after that counts on the day it is received
  ([TAX-FILING.md](TAX-FILING.md#when-input-tax-is-recovered)).
- **Emails:** approvers get an email when an expense is submitted. The submitter gets one when it is
  approved or rejected, with the reason.
- **Employee expense claims** use the same approvers (admins and the owner, never on their own claim
  except the owner) but always need a decision: see [EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md).
- **AI:** the in-app agent and MCP clients can list the queue (`list_expense_approvals`) but never approve
  or reject. That stays a human decision in the app.
- **Storage:** the state (`expenses.approval`) and the submitter (`expenses.submitted_by`) are plaintext,
  so queries can filter on them. The decision (who, when, comment) is encrypted (`expenses.approval_enc`),
  and so are the rules (`purchasing_settings`). Both settings forms share one version. On either PUT, include the
  `settings.updated_at` returned by the latest GET or save. Omit it only for the first save. A competing edit
  returns `409 approvals_changed`. Reload both forms before retrying.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/api/companies/:cid/expense-approvals` | viewer | `{ settings, pending, rejected }` with `submitted_by_name` and `can_decide` |
| GET | `/api/companies/:cid/expense-approvals/count` | viewer | `{ pending, rejected }`: expenses this member can decide, and their own rejected ones |
| PUT | `/api/companies/:cid/expense-approvals/settings` | admin | `{ enabled, threshold_aed?, updated_at? }` (the expenses' rule only) |
| GET | `/api/companies/:cid/approvals` | viewer | `{ settings, requests }`: pending requests of the kinds whose area the member sees, and those rejected in the last 30 days (`kind`, `record_id`, `parent_id`, `label`, `amount_aed`, `variances`, `submitted_by_name`, `can_decide`, `decision`) |
| PUT | `/api/companies/:cid/approvals/settings` | admin | `{ updated_at?, enabled, threshold_aed?, invoices, credit_notes, purchase_orders, journals: { enabled, threshold_aed? }, matching: { bill_on, quantity_tolerance_pct, price_tolerance_pct } }` |
| POST | `/api/companies/:cid/invoices/:id/approve`, `…/reject` | admin | `{ comment?, updated_at?, credit_override_reason? }`: a sales invoice or credit note waiting for approval: approving issues it (`409 credit_limit_exceeded \| credit_hold` without a reason, as issuing) |
| POST | `/api/companies/:cid/ledger/journals/:id/approve`, `…/reject` | admin | A manual journal waiting for approval: approving posts it |
| GET / POST | `/api/companies/:cid/recurring-bills` | viewer / accountant | Schedules; `{ name?, frequency, interval, start_date, end_date?, max_runs?, book, bill: ExpenseInput }` |
| GET / PUT / DELETE | `/api/companies/:cid/recurring-bills/:id` | viewer / accountant | With `upcoming` dates and `history` (`run_date`, `document_id`, `status`: expected, pending, booked, rejected, deleted). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/api/companies/:cid/recurring-bills/:id/pause` | accountant | `{ paused }` |
| POST | `/api/companies/:cid/expenses/:id/confirm` | accountant | An expected bill confirmed by the supplier's invoice |
| GET / PUT / DELETE | `/api/companies/:cid/smtp/bills-mailbox` | admin (session) | `{ host, port, username, password?, folder, senders }`; GET adds `state: { checked_at, last_result }` |
| POST | `/api/companies/:cid/smtp/bills-mailbox/test` | admin (session) | Signs in and opens the folder |
| POST | `/api/companies/:cid/inbound/mailbox/fetch` | accountant | Reads the mailbox for bills now: `{ messages, documents, einvoices, ignored, refused, error? }` |
| POST | `/api/companies/:cid/expenses/:id/approve` | admin | `{ comment?, updated_at? }` → the expense with its new `updated_at`; `409 period_locked` when an entry it books (its date, payment or spread months) is in a closed period |
| POST | `/api/companies/:cid/expenses/:id/reject` | admin | `{ comment, updated_at? }` (comment required) |

## AI tools

| Tool | Access | |
| ---- | ------ | - |
| `list_purchase_orders` | read | Summaries, or one order with lines and receipts |
| `create_purchase_order` | write | A draft |
| `send_purchase_order` | critical | Email to the supplier (needs a human confirmation in the chat, on a card with the order, every address and the text) |
| `list_expense_approvals` | read | The queue (expenses, and `requests` of the other kinds); deciding is human-only |
| `create_recurring_bill` | write | A recurring bill schedule (expected bills unless `book`) |
| `list_bills_to_pay`, `list_payment_batches`, `create_payment_batch` | read / write | Supplier payments ([SUPPLIERS.md](SUPPLIERS.md#paying-suppliers)); approving and sending stay human |
