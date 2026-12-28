# Tracking dimensions and income accounts per line

A company with two shops, two partners' practices or several departments wants the profit of each without a second
company. Tracking dimensions cut the books that way: the company names its own dimensions (Branch, Cost
centre, Department…) and their values (Deira, Dubai Marina…), document lines name a value of each, and the reports,
budgets and custom reports show each value and what is left unassigned. Each invoice line can also post its revenue
to an income account of its own, so goods, services and rentals are separate lines of the P&L (IFRS 15.114,
disaggregation of revenue).

Neither changes a balance, the VAT return or the FTA Audit File: a dimension only labels the income and expense lines
of what is posted, and an income account only says which revenue account a line credits.

Code: `backend/src/dimensions.rs` (definitions, checks, the report filter), the posting builders in
`backend/src/ledger.rs` (`revenue_groups`, `apportion`, `part_costs`), `payroll.rs` (`by_dimensions`), `items.rs`
(cost of sales), `bank.rs`; UI `Accounting → Settings → Tracking dimensions`
(`web/src/lib/components/ledger/Dimensions.svelte`) and the picker on every form (`DimsPicker.svelte`).

## Dimensions and values

- Owners and admins define them in `Accounting → Settings`: a name, values, and where a value is required.
- At most **four dimensions in use** at once. A dimension or a value is never deleted: it is **archived**. An
  archived value stays on the records and postings that have it and in every report, and is refused on anything
  saved from then on (`422 …dims: archived`), except on the lines a credit or debit note takes from its invoice and on an
  edit of a customer, supplier, item, employee, location, asset, bank rule or purchase that names it already. The
  copy that re-issues a corrected e-invoice is a new invoice dated today: a dimension whose value was archived since
  (a branch closed) takes the defaults instead (`dimensions::without_archived`), the others stay.
- **Required** on lines of `sales` (invoice and credit note lines), `purchases` (purchase and bill lines),
  `journals` (journal lines on income and expense accounts) or `bank` (bank lines categorised to income or expense
  accounts): a member entering such a line must name a value (`422 lines.N.dims: required`, `dims` for a one-line
  purchase). This includes purchases saved from **Documents**. The supplier’s defaults apply first and the member
  must fill any missing required dimensions. Documents the app makes itself (the till, recurring documents, e-invoices received, bills of purchase
  orders, imports, an invoice drafted from a CRM deal or issued from a bank line, the copy that re-issues a corrected
  e-invoice) and bank lines it posts (rules, facility instalments, card disputes) take the defaults and are never
  refused for a missing value.
- Dimensions are kept with the ledger settings (sealed with the company key, re-encrypted on key rotation, in the
  full backup with them).

## On lines

A line's `dims` is an object of value id → its share in percent, as a string: `{ "<Deira>": "100" }` for one value.
A line can be **shared between values of one dimension** (rent 60/40 between two branches:
`{ "<Deira>": "60", "<Dubai Marina>": "40" }`); the shares of a dimension add up to exactly 100, each above 0 and
with two decimals at most (`422 …dims: percent`), and a line is shared in one dimension at most
(`422 …dims: one_split`: a row of a report can then always be cut by any dimension and still add up).

| Where | Field | Default when the line names none |
| ----- | ----- | -------------------------------- |
| Invoice and credit note lines (also quotes, orders, recurring templates) | `lines.N.dims` | the item's, then the customer's, then the stock location's (the till's register sells from its location) |
| Purchase and bill lines | `lines.N.dims`, or the purchase's `dims` for all its lines | the supplier profile's |
| Bills of a purchase order | each line | the item's |
| Journal lines (also recurring journals) | `lines.N.dims` | none |
| Bank lines categorised to an account, or split | `dims`, `lines.N.dims` | none; a bank rule's `dims` (or each split's) |
| Delivery notes (cost of sales of the goods) | each line, frozen when the goods leave | the order line's, then the item's, the customer's and the location's |
| Expense claim receipts | the receipt's `dims` (carried to the purchase booked on approval) | none (none required of the claimant) |
| Payroll | each run line | the employee's, frozen on the run when it is made |
| Stock adjustments and write-downs | the movement's `dims` | the stock location's |
| Fixed assets (depreciation, impairment, the result of a disposal) | the asset's `dims` | a capitalised purchase's first line |
| Leases (IFRS 16 depreciation and interest) | the lease's `dims` | none |

Defaults are copied onto the line when the document is saved, and again when it is issued, so the issued document
keeps what it posted: changing an item's or a customer's default later never moves earlier documents. A sales line
keeps any dimension it names; only the dimensions it leaves out are filled. A **credit or debit note** of one of our
invoices posts the lines it takes from that invoice (same item and description, as the note and the till's returns
copy them) where the invoice did: no defaults of today (a line without an account stays on 4000, one without values
stays unassigned), no value required, and values archived since allowed. A new line on a note is like any other.

## Postings

`PostLine::dims` carries the values on income and expense lines; balance-sheet lines stay unassigned.

- **Revenue.** An invoice's revenue is credited per income account and dimension set of its lines: each group's share
  of the document's revenue in proportion to its lines' net in AED, the largest group taking the rounding, so a
  document-level discount or charge falls on every line in proportion (IFRS 15.81) and the groups add up to the
  document's revenue exactly. A service period spreads each group over the same months; on the cash basis each receipt
  books what its running total adds to each group, so the receipts end as the accrual basis has it. A credit note
  posts the same groups reversed. A deposit invoice's advance, an agent's billing and lines that book no revenue
  (a deposit deducted, an asset sold, retention) post as they would without dimensions.
- **Cost of sales** of a stock line lands in its line's dimensions (a kit's components too); goods delivered on a
  delivery note post their cost in the note line's values, set when the goods leave (notes delivered before keep
  posting unassigned).
- **Purchases.** Each line's cost (lines of one account and the same values added up), its spread over a service
  period, its cash-basis shares and the input VAT moved by the six-month rule or the cash limit carry the line's
  values.
- **Payroll.** A run whose employees are in different dimension sets is posted in parts, one per set (each part's
  income and expense lines in its values), and put together again: one entry per day and memo, with a
  salary line per set and one line owed to the employees. Debits and credits of an account are added up on their own
  side, never netted: a set's deductions stay a line beside its salaries, as on the payslips.
- **Corrections by adjusting entries only** (docs/LEDGER.md): a posted purchase's or fixed asset's values post, so
  changing them is refused (`409 adjusting_entries_only`) like its amounts; a purchase saved as posted keeps its values
  as sent (not filled again from today's defaults).
- Unassigned by design: exchange differences, the partial-exemption adjustment, bad debts, loan interest, deemed
  supplies, Corporate Tax and other company-level entries.

## Reports

Every ledger report takes `dimension=<id>&value=<value id|none>`: the report as far as it is that value's (`none`:
what no value of that dimension takes). Each line counts with its share of the value (`dimensions::split`: the running
total of the shares rounded, so no share takes the other sign of the line, the last value taking what is left). `GET /ledger/reports/by-dimension?dimension=<id>&report=pl|tb|bs`
returns a column per value (an archived one when it has postings), one for the unassigned part and the company's
total: the columns add up to the total account by account, to the fils, on either basis. A filtered trial balance
need not balance: balance-sheet lines are usually unassigned. Select an account amount to open its general ledger
for that column, including the unassigned share. The account name and total open the whole company’s ledger.
A balance sheet or trial balance is as of `to` (`from` is the profit and loss's only; the screen leaves it out). The
columns have no PDF, XLSX or CSV download yet: those buttons are off while the columns show.

- **Budgets** can be for one value (`value_id`): their actuals are that value's share ([BUDGETS.md](BUDGETS.md)).
- **Custom reports**: the ledger postings source has a field per dimension (`dim.<id>`, by value name) to group or
  list by; a line shared between values is a row per value with its share ([REPORTS.md](REPORTS.md)).
- The assistant's `get_profit_and_loss` takes `dimension` and `value`; `list_dimensions` lists the ids.

## Income accounts per line

- An invoice line's `account` is an income account of the chart (`422 lines.N.account: invalid` otherwise; the VAT
  accounts are never income accounts). Left out, it is the item's `sales_account`, else 4000 Sales. Choose **No override**
  for this default or select **4000** explicitly to override another sales account on the item. Lines that book no
  revenue (a deposit deducted, an asset sold, retention) carry none.
- An item's `purchase_account` (an expense account) is the account of the lines of purchase-order bills for it when it
  is not stock-tracked; stock stays on cost of sales until its receipt moves it to inventory.
- **Earlier documents keep their postings.** The ledger is derived from the documents, so the account is stored on
  the line when it is saved or issued; an issued invoice without one keeps posting to 4000 whatever its item says
  later (`tests/dimensions.rs`, `earlier_documents_keep_their_postings`).
- Qualifying Free Zone Person rules by account classify each line's revenue under its own account
  ([CORPORATE-TAX.md](CORPORATE-TAX.md)).
- Purchases already have lines with their own accounts and VAT treatments ([PURCHASING.md](PURCHASING.md#lines)); a
  received e-invoice becomes a purchase line by line, and the FAF purchase listing has a row per line.

## API

All under `/api/companies/:cid`.

| Method | Path | Role | Body / query → result |
|---|---|---|---|
| GET | `/dimensions` | any member | `Dimension[]`: `{ id, name, values: [{ id, name, archived? }], required_on?, archived? }` |
| POST | `/dimensions` | admin | `{ name, values: [{ name }], required_on?: ["sales" \| "purchases" \| "journals" \| "bank"] }` → `201 Dimension`; `422 name: taken` (any case), `name: too_many` (four in use) |
| PUT | `/dimensions/:id` | admin | `{ name, values: [{ id?, name, archived? }], required_on?, archived? }` (values without `id` are new; values left out are kept) → `Dimension`; `404` for another company's id. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| GET | `/ledger/reports/by-dimension?dimension&report&from&to&as_of&basis` | viewer | `{ dimension, report, from, to, basis, columns: [{ value_id, name, archived, report }], total }` |

`dimension` and `value` on `/ledger/reports/profit-and-loss`, `/balance-sheet`, `/trial-balance`, `/general-ledger` and
`/ledger/postings`: `404` for a dimension or value not the company's, `422 value: required` without a value. Dimension
changes need an API token with the `full` scope. Changes are audited (`dimension.created`, `dimension.updated`, ids
only) and kept in the ledger settings' history.

## Known limits

- A line is shared by percentages in one dimension at most.
- A delivery note's values are set by the app when the goods leave (not entered on the note).
