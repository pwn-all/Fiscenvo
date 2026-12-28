# Group consolidation

A user who works in several companies can combine them into a group and see a consolidated profit
and loss, balance sheet and trial balance in AED. The report has one column per company, an
eliminations column and the group total. The trade between members is removed.

Code: `backend/src/consolidation.rs`, migration `0017_reporting.sql`, UI `/c/:cid/group` (the
"Group reports" item of the account menu, shown with two or more companies where the user is an
accountant or above).

## Who can see what

- A group belongs to one user. Other members of the companies do not see it.
- Every company of a group must be one where the user is an **accountant, admin or owner**. This is
  checked when the group is saved and again for every report. Losing the role or access makes the
  report fail with `403 company_access`.
- The report opens each company with **this user's own membership key**, like opening the company
  itself. A group therefore never reaches data the user cannot already read.
- Each report writes a `consolidation.report` entry to the audit log of every member company.
- Groups need a browser session. API tokens reach one company only, so they get `403`.

## Encryption

| Table | Plaintext | Encrypted (`sealed`) |
| ----- | --------- | -------------------- |
| `consolidation_groups` | id, user, timestamps | name, member company ids, year-end month |

`sealed` is encrypted with a key derived from the user's own X25519 secret:
HKDF-SHA256, info `consolidation-groups:<user id>`, AAD `consolidation_groups:<id>`. No company key
is involved, so company key rotation does not touch it.

The server cannot read groups without the user's unlocked session. After a password reset the user has
a new secret, so old groups can no longer be decrypted. They are skipped and can be created again.

A group with a **Tax Group** is the exception: its returns marked filed and their voluntary disclosures are tax records
kept 7 years (CT Law Art. 56), and each member's own Corporate Tax returns must know its group periods. Such a group
lives with its companies instead of the user's copy:

| Table | Plaintext | Encrypted (`data`, company key) |
| ----- | --------- | ------------------------------- |
| `tax_group_records` | id, company, group id, timestamp | the Parent's: the whole group (name, members, year-end month, Tax Group with its filed returns and disclosures); another company's: its own part (the group's dates, whether it is still a member, its own ownership, joining day (kept as `left` once taken out) and pre-grouping losses, and of each return filed with it its own line, pre-grouping balance and disclosure rows; of a disclosure correcting only others, its own line alone) |

The Parent files the group's returns (CT Law Art. 40(5)), so it keeps them whole; every other company keeps only what
its own returns read, so a Subsidiary's admin, who reads its backups, never sees the Parent's or another member's
figures (test `a_subsidiary_keeps_only_its_own_part_of_the_tax_group`), while the Parent's admins see every member's
filed figures in the Parent's ([SECURITY-MODEL.md](SECURITY-MODEL.md)). Each record is sealed with its company's key
(AAD `tax_group_records:<id>`), rotated with the company key and in the company's backups (restored with the company as
its own closed copy under a new group id, the new company taken out of it: its returns keep its years in the group,
from its first day to the last return filed with it, as the group's). Any user who owns every member sees and works with the group, read from the Parent's
record when every member keeps its record of it (`GET /api/groups` lists it; a restored copy never is), so a
password reset, the creator leaving or another owner taking over loses nothing (test
`a_tax_group_outlives_its_creators_key`). Every change writes every company's record in one transaction under their
row locks (a member whose company key was rotated meanwhile: `409 key_rotated`); a company taken out of the group keeps
its part while a return marked filed names it, still updated by an owner of it. Removing the Tax Group (no returns marked filed) moves the group back to the user's own copy. A Tax
Group defined before (migration `0670_tax_group_records`) moves from its user's copy to its members the next time that
user lists the groups: the server holds neither key. One whose user no longer owns every member stays until then. A
company taken out of it before then that a return marked filed names gets its record in the same move (test
`a_subsidiary_taken_out_before_the_move_keeps_its_group_years`).

## Elimination

**Finding intercompany documents.** Documents are matched by TRN:

- an issued invoice or credit note of member A whose customer TRN is member B's TRN is a sale to B;
- an expense of member B whose supplier TRN is member A's TRN is a purchase from A.

Members of a VAT group can carry one TRN on their profiles. Of several members with a document's TRN, the one with the
customer's TIN is meant, else the one of its name (legal or trade name). A document that tells neither is removed all the
same, as trade with the first of them.

A member without a TRN cannot be matched. The report lists it (`no_trn`), and its trade is not
removed.

**What is removed.** All ledger postings of those documents on these accounts:

- income and expense accounts: the intercompany sale and the matching cost;
- receivables, accrued income, prepayments, payables, deferred revenue and accrued expenses: the
  amounts the members owe each other, including customer and supplier retentions in their designated accounts,
  and the cheques between them the bank has not paid yet (1120 and 2060), until they clear or come back.
  Closing-rate runs and their reversals follow the underlying documents, whatever each member's ledger rules
  date, so unrelated balances remain. The
  reconciliation lists sales from their ledger booking date and imported items from cutover.

**What stays.**

- The exchange result of settling a balance between members (IAS 21.45): the realised differences (7300) of their payments
  and refunds, since money left one member and reached the other at different rates. When a document in a foreign
  currency is recorded by both for the same net and VAT and settled, what their two booking rates still leave between the sale
  and the cost is an exchange difference of the day it was settled too, so nothing is left to reconcile. Example (test
  `settling_between_members_leaves_its_exchange_result`): USD 10,000 plus VAT booked at 3.6725 and 3.68, received at
  3.66 and paid at 3.69: the group's bank falls by 315.00, 3.75 of it VAT, and its profit by 311.25. Until then the
  difference between the two rates is among those to reconcile, and closing-rate runs on balances between members are
  removed on both sides. A **Tax Group** removes these results with the transaction, as the guide asks for income,
  expenses and unrealised gains and losses between members (CTGTGR1 §8.2.2; Ministerial Decision 301/2024 Art. 6).
- VAT, which is owed to or reclaimed from the FTA, not between members.
- Cash and bank movements.
- The group's cost of fixed assets and stock bought from another member without a linked receipt (below).
- Depreciation, impairment and disposal of an asset bought from another member, whether or not its bill is matched
  to the sale and also when it was bought before both were in the group. They are the asset's use, not the purchase.

**Transfers of registered assets (accrual basis).** Eliminate the disposal result with the internal invoice.
A unique capital bill between those members with the same document number and net equal to the asset proceeds
carries the seller's book value into the buyer's register for group reporting. Depreciation then follows the
buyer's terms on that adjusted basis. At AED 100,000 proceeds and AED 80,000 carrying value, remove AED 20,000
from the buyer's cost. Unmatched amounts stay in intercompany differences for review. The Tax Group uses the
same adjustments in its computation and accounting schedule for transfers while both are members, whatever each
member's own ledger rules date (CT Law Art. 42(1), MD 301/2024 Art. 6(2), IFRS 10.B86(c)). The private-use share
of an eliminated disposal loss or depreciation is not added back. A group return marked filed keeps its figures:
where it deducted the seller's disposal, correct it with a voluntary disclosure.

**An asset taken back.** When the seller's credit note for returned goods puts the asset back in its register, the
buyer records the supplier credit note and writes the asset off for nothing. The group reverses that write-off and
the depreciation the buyer charged, because the seller's register resumes at the value the asset left with. If the
capital bill was not matched, this needs a supplier credit note naming the bill as the invoice it adjusts, for
the bill's whole net; otherwise the write-off stays in the group's costs and in intercompany differences.

**Unrealised profit on stock (accrual basis).** Goods one member sells to another stay inside the group until the
buyer sells them on. When the buyer receives them into stock with a receipt linked to its purchase of the seller's
invoice (same document number, receipts up to the purchase's net amount), the report puts the seller's cost of sales
back and takes the margin still held in the buyer's stock out of inventory and profit; a purchase received in part
traces each receipt's share of the seller's cost. A receipt split between invoices contributes only its share to
each invoice's elimination (IFRS 10 B86). What is not received yet stays out of the group's profit and
stock (goods on their way, among the elimination differences) until its receipt. The seller's cost comes from the
goods issued on the invoice or the deliveries it bills, earliest delivery first. For several products, the
companies need matching SKUs or unique matching product names and units. A bill received later clears the cost
on its posting date. Each sale or delivery outside the group releases its weighted-average share of that product's
margin against cost of sales, of each receipt and seller alike, also where a profit and a loss cancel out (test
`margins_that_cancel_go_out_with_the_goods`). Goods resold before their receipt is recorded hold no margin: the receipt
releases the part of the units it settles (test `goods_resold_before_their_receipt_hold_no_margin`). Where the buyer keeps
its costs per location, the margin stays with the goods of the location that received them and moves with their transfers
(test `margins_stay_with_the_location_of_their_goods`). A write-off releases the same share against stock adjustments. A write-down
to net realisable value first absorbs the deferred profit. A reversal restores only the group's loss on
units still held (IAS 2.9, 33–34), and the deferred profit to the receipts it was taken from, on their own dates (test
`a_write_down_taken_back_returns_to_its_receipts`). What the seller's bill charges above or below the receipt's price
changes the margin still held, not the group's cost: goods that cost the group AED 80,000, received at 100,000, written
down to 90,000 and billed at 120,000, stay at 80,000 (test `a_dearer_bill_between_members_leaves_the_group_cost`). For example, writing a purchase of AED 100 down to zero when it cost
the group AED 80 records a group loss of AED 80. The Tax Group's
computation and accounting schedule use the same eliminations for income, cost of revenue and closing stock (CT Law
Art. 42(1), MD 301/2024 Art. 6(2), IFRS 10.B86(c), IAS 2.34); there the released margin counts for the member that
sold the goods inside the group, and goods sold before both were members (before the Tax Group formed, or before a
later subsidiary's `joined_on`) defer nothing. Example (scenario test
`intercompany_margin_follows_the_billed_receipt_until_resale`): goods costing AED 80 sold to the other member for
AED 100 carry at AED 80 in the group's stock and no profit; when the buyer resells them outside the group, the group's
profit includes the AED 20 in that period.

**Goods made into others, and goods that come back.** An assembly order takes the margin of its components into what it makes
(taken apart, shared by value), and it is released as those goods are sold: a scanner that cost the group 80, bought inside it
for 100 and sold in a desk at 150, earns it 70 (scenario `intercompany_goods_made_into_others_release_their_margin`). Goods a
customer returns bring back the part of the margin their sale released, also when they were sold before their receipt was recorded.
Goods sent back to the member that sold them are no loss
of the group: when its credit note takes units back, the buyer's stock adjustment of as many units of that item, the nearest within
31 days, is taken out with the credit notes (scenario `intercompany_goods_that_come_back_leave_no_profit`), whichever of the invoices on
the note sold them. Written off before the seller's credit note, they are a loss until its day and come back on it, so the periods
add up (scenario `intercompany_goods_sent_back_over_a_quarter_end_add_up`). Goods averaged with others leave with the margin of their
own: the others stay at what they cost the group (test `goods_sent_back_from_mixed_stock_leave_the_others_at_their_cost`). An adjustment of
another quantity or later stays a loss, with the difference among the intercompany differences to reconcile. A seller's credit note
for a price that the buyer takes off its receipts ([ITEMS.md](ITEMS.md#landed-costs)) lowers the margin held, not the group's cost. Duty
or freight given back on goods written down reverses the write-down first, in the group only as far as its own loss (test
`duty_taken_back_brings_back_the_margin_a_write_down_absorbed`).

Not traced: receipts beyond the purchase's net amount, goods sold on to a third member (their margin stays deferred), returns
that name no sale, returns on days before a member's `ledger_rules2_from`, and what a bill that came between a sale and its
return changed of the goods' price.

**Intercompany reconciliation.** On the group page, **Intercompany reconciliation** (as at the report's end date)
shows, for each seller and buyer, the receivable in the seller's books on its intercompany sales (payments included)
against the payable in the buyer's books on its purchases from the seller, and every intercompany document with
the side that recorded it, matched by document number and kind (invoice or credit note). For a sale the buyer has
not recorded and that was not sent as an e-invoice, **Create purchase draft** puts it into the buyer's purchases
inbox, as a received e-invoice with the seller's number, lines and VAT, to review and convert there; a second
request, or one for a document the buyer already holds, is refused (`409 already_mirrored`), and the provider's
copy arriving later with the same invoice UUID joins the draft instead of adding one. It needs the accountant role
(and access to accounting, sales and purchases) in every company, and write access to purchases in the buyer.
Members that share a VAT group TRN are told apart by TIN, else by name; `422 buyer: ambiguous` when neither says which
([TAX-FILING.md → VAT groups](TAX-FILING.md#vat-groups)).

**When the two sides differ.**

- Each side is removed as booked. Examples: B has not booked A's invoice yet; amounts or periods
  differ or the capital bill cannot be matched.
- The difference goes to the line "Intercompany differences (to reconcile)", so the consolidated trial
  balance still balances.
- Each pair of members whose sales and purchases differ in the period is listed under `mismatches`.

**Periods and basis.**

- The profit and loss covers `from`–`to`.
- The balance sheet and trial balance cover everything up to `to`.
- Current-year earnings start at the group's year end (`year_end_month`, default December).
- The basis (accrual by default, or cash) applies to every member.

## API

Account-level routes (no company in the path).

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/api/groups` | – | `Group[]` |
| POST | `/api/groups` | `GroupIn` | `201 Group` |
| PUT | `/api/groups/:id` | `GroupIn` | `Group` |
| DELETE | `/api/groups/:id` | – | `204` |
| GET | `/api/groups/:id/report?kind=pl\|bs\|tb&from=&to=&basis=` | – | `GroupReport` |
| GET | `/api/groups/:id/intercompany?as_of=YYYY-MM-DD` | – | `Intercompany` |
| POST | `/api/groups/:id/intercompany/:invoice_id/mirror` | – | the buyer's inbox document (as `GET /inbound/:id`) |

A group can also be a Corporate Tax **Tax Group** (`tax_group`, set with `PUT /api/groups/:id/tax-group`
by an owner of every member; see [CORPORATE-TAX.md](CORPORATE-TAX.md#tax-groups)). Editing the group
keeps it, and a change of members must leave it valid (else 422 on `companies.<i>` / `tax_group.*`). A group
carries `revision`, the version stored: `PUT` with it is refused (`409 group_changed`) once the group changed since
(a Tax Group return marked filed in another tab); without it, only one changed while the request ran is
([API.md](API.md#revisions)).
A company taken out of a Tax Group has its first day outside it in `left_on`: the start of a Tax Period, from the day after
its last group return marked filed (its first day in the group without one) to the end of the current period; else `422` on
`left_on.<id>` (`invalid_date`, `not_period_start`, `out_of_range`). It is `required` while a period with the company has
ended and its group return is not marked filed: that return keeps the company up to the day before. Otherwise it may be
left out, and the company's years in the group end with the last return marked filed. `GET /api/groups` proposes a day for each
Subsidiary (`left_on`): the day after the last of the group's own Tax Periods that has ended, short first periods included (test
`the_day_proposed_for_leaving_is_a_start_of_the_groups_periods`).
Add a later subsidiary through the Tax Group update. Include the company ID in both `joined_on`
and `ownership`. The date governs Corporate Tax membership. Consolidation reports continue to use
the current list of companies.

```ts
type GroupIn = {
  name: string; companies: string[]; year_end_month?: number; revision?: string; // 2–20 companies
  left_on?: Record<string, string>; // PUT: company taken out of a Tax Group -> its first day outside it; GET list: the day proposed
};
type Group = GroupIn & { id: string; year_end_month: number; year_start: string; // of the group's financial year today is in
  tax_group: TaxGroup | null; revision: string };
type Cells = { amounts: string[]; elimination: string; total: string }; // amounts per member column
type GroupReport = {
  group: Group; kind: 'pl' | 'bs' | 'tb'; basis: 'accrual' | 'cash';
  from: string | null; to: string; year_start: string;
  columns: { id: string; name: string }[];
  // pl: revenue, cost_of_sales, operating_expenses, other_income, tax (positive amounts)
  // bs: assets, liabilities, equity (equity ends with prior_years and current_year earnings)
  // tb: accounts (balances, debit positive)
  sections: { key: string; lines: ({ code: string; name: string } & Cells)[]; subtotal: Cells }[];
  // pl: gross_profit, profit_before_tax, net_profit; bs: total_assets, liabilities_and_equity; tb: balance
  totals: ({ key: string } & Cells)[];
  mismatches: { seller: number; buyer: number; sales: string; purchases: string; difference: string }[];
  no_trn: string[]; // member company ids without a TRN
};
```

```ts
type Intercompany = {                 // seller and buyer: indexes into the group's companies
  balances: { seller: number; buyer: number; receivable: string; payable: string; difference: string }[];
  documents: { seller: number; buyer: number; number: string; credit: boolean; sale?: string; sales_aed?: string;
               sent?: boolean; draft?: string /* the buyer's inbox document */; purchase?: string;
               purchases_aed?: string }[];
};
```

`intercompany` and `mirror` need the accountant role and read access to accounting, sales and purchases in every
company (`403`), `mirror` write access to purchases in the buyer; `422 as_of: invalid_date`; `mirror`: `404` (no such
issued sale, or no member with the customer's TRN), `422 invoice: invalid` (not issued, sent as an e-invoice, or billed
as an agent), `422 buyer: ambiguous` (two members with that TRN), `409 already_mirrored`, `409 inbox_busy`. Audited
`intercompany.mirrored` in the seller (invoice and buyer ids) and `inbound.uploaded` in the buyer. A group that holds
a VAT group's registration cannot change its companies or be deleted (`409 vat_group_history`; see
[API.md → VAT groups](API.md#vat-groups)).

Errors (422 `fields`):

- `companies: two_to_twenty`;
- `companies.<i>: accountant_required`, for a company the user is not a member of, or only a viewer;
- `year_end_month: out_of_range`.

The web app exports each report as CSV.

## Limits

- **By TRN.** Only a document with a member's TRN is matched. Purchases carry no supplier TIN: between members that
  share a TRN the supplier's name decides.
- **Full consolidation only.** There are no minority interests, equity method or ownership
  percentages: every member counts 100%.
- **Share capital and investments in subsidiaries are not eliminated.** If the parent records its
  investment as an asset, eliminate it with a journal in the parent.
