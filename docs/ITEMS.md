# Products, services and inventory

The catalogue holds what a company sells. Invoice lines can pick an item, which fills the
description, unit, price, VAT category, item type and HS code. Goods can track stock: issued
invoices take units out at weighted average cost and post cost of goods sold to the ledger.
Stock is kept per location (warehouses, shops) and optionally per bin inside a location, moves between
them with transfers, is checked with stock counts, and is reordered from reorder points through purchase
orders. Items can be tracked by batch (with expiry dates, first expiry first out) or by serial number,
sold as kits, assembled from a bill of materials, and carry landed costs (freight, duty, insurance,
clearing). Average costs are kept for the whole company or, from a chosen date, per location.

An item can name its **sales account** (the income account its invoice lines post to, else 4000 Sales), its
**purchase account** (the expense account of purchase-order bills for it when it is not stock-tracked) and default
**tracking dimension** values; a stock location can name default values too, which the till's sales and the location's
stock adjustments take, and each line's cost of sales posts in its line's values ([DIMENSIONS.md](DIMENSIONS.md)).

Code: `backend/src/items.rs` (catalogue, movements, valuation), `backend/src/inventory.rs`
(locations, bins, transfers, counts, reorder, valuation report, options), `backend/src/lots.rs` (batches,
serials, bins, first expiry first out, expiry alerts, traces, scanning), `backend/src/assembly.rs` (kits,
assembly orders, landed costs), migrations `0006_items.sql`, `0057_inventory.sql` and `0083_stock_depth.sql`,
UI `web/src/routes/c/[cid]/items`, `web/src/routes/c/[cid]/inventory`,
`web/src/lib/components/Item*.svelte` and `Stock*.svelte`, pickers in `InvoiceEditor.svelte` and `PoForm.svelte`.

## Data and encryption

| Table | Plaintext | Encrypted (`data`, company key, AAD `table:id`) |
| ----- | --------- | ----------------------------------------------- |
| `items` | id, company, timestamps | name, description, SKU, type, unit, price, currency, VAT category, exemption reason, HS code, cost, stock flags, reorder points, preferred supplier, excise data, archived, category, barcode, tracking, components, weight |
| `stock_movements` | id, company, item id, timestamp | kind, date, quantity, unit cost, linked expense, reason, location, lots (batch or serial, bin, quantity, expiry), destination bin |
| `stock_locations` | id, company, `main` flag, timestamps | name, code, address, archived, bins |
| `stock_transfers` | id, company, number (`TR-00001`), status, timestamps | locations, lines, dates, notes, creator |
| `stock_counts` | id, company, number (`SC-00001`), status, timestamps | location, date, lines (book and counted quantities), notes, who submitted and approved, adjustments |
| `inventory_settings` | company | default location of the company and per member, per-location costing date, expiry warning days |
| `stock_assemblies` | id, company, number (`AS-00001`), status, timestamps | kind, finished item, quantity, date, location, lots, components with their frozen value, labour, total cost, notes, creator |
| `stock_landed_costs` | id, company, number (`LC-00001`), status, timestamps | purchase, charge, method, amount, date, lines (receipt, item, location, quantity, value, amount), notes, creator |

All `data` columns are re-encrypted on key rotation (`items::ROTATED`, `inventory::ROTATED`, `assembly::ROTATED`)
and are part of the full backup. Items and
locations are archived, never deleted, so past invoices and stock history stay explainable.

Invoice lines gained an optional `item_id`. Free-text lines keep working; an unknown or
untracked `item_id` is ignored by inventory. Invoices and credit notes carry an optional `location_id`
(encrypted in the document; see [Locations](#locations)).

## API

All routes are under `/api/companies/:cid`. Reading needs any role; changes need accountant or above.

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/items?q=&archived=true` | – | `Item[]` (active by default; `q` searches name, SKU, description, barcode) |
| POST | `/items` | `ItemData` | `201 Item` |
| POST | `/items/bulk` | `{ items: ItemData[] }` (1–200) | `Item[]`; errors as `items.<i>.<field>` |
| POST | `/items/suggest` | `{ text?, file? }` | `{ suggestions: Suggestion[], notes }` |
| GET | `/items/:id` | – | `Item & { movements: Movement[], entries, taken_back }` (newest first; [Taking an entry back](#taking-an-entry-back)) |
| PUT | `/items/:id` | `ItemData` | the item with movements |
| POST | `/items/:id/movements` | `MovementData` | `201`, the item with movements |
| DELETE | `/items/:id/movements/:movement` | `{ reason, replacement?: MovementData }` | the item: the entry is taken back, `replacement` recorded in its place ([Taking an entry back](#taking-an-entry-back)) |
| POST | `/items/:id/movements/:movement/bill` | `{ expense_id }` | the item: the purchase pays this receipt ([Linking a purchase later](#linking-a-purchase-later)) |
| GET | `/items/:id/movements?location=&format=` | – | `Movement[]` newest first, at one location when given; `format=csv\|xlsx\|pdf` downloads it |
| GET | `/stock` | – | `{ items, low_stock, total_value }` for stock-tracked items (each with `locations` and `in_transit`) |

```ts
type ItemData = {
  name: string;                 // 1–200
  description?: string;         // invoice line text; the name when empty
  sku?: string;                 // ≤ 64
  tourist_refund_excluded?: boolean; // goods outside the Tax Refunds for Tourists Scheme: a tax-free tag does not count
                                // them (TAX-FILING.md "Tax-free tags")
  item_type: 'G' | 'S' | 'B';   // goods, services, both
  unit_code: string;            // UN/ECE Rec 20, e.g. H87, C62, HUR
  price: string;                // per unit, excluding VAT, ≥ 0, ≤ 4 decimals
  currency: string;             // ISO 4217, default AED
  tax_category: 'S' | 'Z' | 'E' | 'O' | 'AE';
  exemption_code?: string;      // required for E: DL8.46.1–.4 (Decree-Law Art. 46), copied to invoice lines
  hs_code?: string;             // 4–12 digits (dots and spaces are stripped)
  service_code?: string;        // service accounting code (PINT AE BTAE-17, up to 50) of S and B items, copied to invoice
                                // lines; needed only under the legacy PINT AE release (E-INVOICING.md "PINT AE versions")
  cost?: string;                // AED per unit: default for receipts, average before the first receipt
  track_stock: boolean;         // goods only
  lead_time_days?: number;     // falls back to the preferred supplier
  safety_days?: number;        // additional days, same fallback
  reorder_level?: string;       // overall reorder point on all stock
  reorder_quantity?: string;    // what to order there (default: the level)
  reorder?: { location_id: string; level: string; quantity?: string }[]; // per location; replace the overall point
  supplier?: Supplier;          // preferred supplier { name, trn?, email?, country, address? } (PURCHASING.md)
  excise?: ExciseItem;          // excise goods: category, designated retail price… (EXCISE.md); needs track_stock
  archived: boolean;
  category?: string;            // ≤ 60, groups items into tiles at the point of sale
  barcode?: string;             // ≤ 64 printable characters: EAN/UPC or a shop code (POS scanning)
  tracking?: 'none' | 'batch' | 'serial'; // stock items: units told apart by batch (with expiry) or serial number
  components?: { item_id: string; quantity: string }[]; // ≤ 50 stock items per unit: a kit when track_stock is
                                // false (its sale issues them), else the bill of materials assembly orders use
  weight?: string;              // kg per unit (landed costs shared by weight)
};
type LotLine = { lot?: string;  // batch or serial number, ≤ 40 characters
  bin?: string;                 // a bin of the location, ≤ 20
  quantity: string;             // > 0; the document says in or out
  expiry?: string };            // YYYY-MM-DD, a batch's expiry date when it comes in
type Item = ItemData & { id; created_at; updated_at;
  stock: { on_hand: string; average: string; value: string; low: boolean;
           locations: Record<string, string>; in_transit: string;          // units per location id
           reserved: string; available: string;                            // held by confirmed sales orders
           lots: { location_id; bin: string | null; lot: string | null; quantity; expiry: string | null }[] } | null };
type MovementData = { kind: 'opening' | 'receipt' | 'adjustment' | 'move' | 'value'; date: 'YYYY-MM-DD'; quantity: string;
  unit_cost?: string;           // AED, required for opening and receipts
  in_journal?: boolean;         // opening only: the opening journal has its value on 1200 already
  expense_id?: string;          // receipt only (never production), limited to the remaining purchase cost
  reason?: string;              // required for adjustments and value changes
  value?: string;               // signed AED change with kind value and quantity 0
  supplier_excise_declaration?: { per_unit: string; file: string; version_id?: string }; // duty-paid receipts and opening stock
  location_id?: string;         // default: the member's default location
  excise?: string;              // excise goods: 'import' | 'production' (receipts); 'input' | 'consumed' |
                                // 'lost' | 'destroyed' (negative adjustments) — EXCISE.md "Taxable events"
  permit_no?: string;           // customs declaration of an import (≤ 20)
  lots?: LotLine[];             // batches, serials and bins (see "Batches, serials and bins")
  to_bin?: string };            // a move: the bin of the same location the units go to
type Movement = { date; kind: 'value' | 'opening' | 'receipt' | 'transfer' | 'move' | 'assembly' | 'excise' | 'stamps' | 'landed' |
  'adjustment' | 'return' | 'sale' | 'delivery'; quantity /* signed */; unit_cost; value /* signed AED change of stock */; on_hand;
  average /* the company's, or the location's with per-location costing */; location_id;
  location_on_hand /* units at that location after it */; source_id; reference; lots?: LotLine[] };
```

`409 stock_not_tracked` when recording a movement for an item without stock tracking. A movement
changes the average cost of every later sale, so it may not be dated in or before the end of the last
closed period (a filed VAT period or closed books), even in an earlier period that is still open
(`409 period_locked`). The same holds for the price a supplier's bill gives its receipts
([PURCHASING.md](PURCHASING.md)).

Stock tracking and the catalogue cost shape an item's stock postings back to its first movement:
tracking cannot be turned off once the item has stock history (`409 stock_history`; archive it
instead), and turning it on or changing the cost is refused when it would change postings in a closed
period (`409 period_locked`; e.g. cost of sales for units sold there before the first receipt).
A bill can put goods in transit before the first movement. Switching tracking on or off is refused
if adding or removing those entries would change a closed day (`409 period_locked`).

Catalogue cost is always in AED. A purchase order or deemed supply in another currency divides that cost
by the document's AED exchange rate, to four decimal places per unit (VAT Decree-Law Arts. 37 and 69).
The suggested cost follows rate changes until you type a price. Without a cost or a usable rate, enter
the unit price in the document currency.

## Price lists

Named **price lists** (*Items → Price lists*, `pricing.rs`, sealed like the catalogue) give trade, wholesale,
branch or negotiated prices: a markup or markdown of the catalogue price in percent (for items priced in the list's
currency: -10 is 10% off, rounded to the four decimals of a unit price) and prices of single items from a quantity
(the largest quantity break reached wins over the percent), valid between dates (from and to included) and
archivable. A **customer** is assigned a list (`price_list_id`; `422 price_list_id: invalid` for an unknown one);
the quote, order, invoice and recurring editors take its price when an item is picked or its quantity changes
(`GET /items/:id/price?customer&quantity&date`), and the point of sale prices at the customer's list, else its
register's ([POS.md](POS.md#price-lists-at-the-till)). A list prices documents in its own currency only; the VAT is
on the price charged; issued documents keep their prices, and an expired or archived list falls back to the
catalogue. Reducing the quantity below a tier restores the applicable lower tier or catalogue price.
Typing a unit price overrides suggestions for that line until you pick an item again. When the customer's price could not
be read, the line says so with **Try again**, and saving asks first. Picking another item on a line replaces all the item
before it brought: income account, tags, codes, VAT category, unit and price.
A list a customer or register uses cannot be deleted (`409 in_use`): archive it.

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET / POST | `/price-lists` | `{ name, currency, percent?, items: [{ item_id, min_quantity, price }], valid_from?, valid_to?, archived }` | lists / `201 PriceList` |
| GET / PUT / DELETE | `/price-lists/:id` | as POST | `PriceList` / `204`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| GET | `/items/:id/price?customer&quantity&date` | – | `{ price, currency, list: { id, name } \| null }` |

## Valuation

[IAS 2](https://www.ifrs.org/issued-standards/list-of-standards/ias-2-inventories/) paragraphs 9 and 28–33
require the lower of cost and net realisable value. Estimate selling price less completion and selling costs.
Post the difference via `POST /items/:id/movements` with `kind: "value"`, `quantity: "0"`, date, reason
and signed AED `value`. A negative amount debits 5100 and credits 1200, reducing average cost without
moving units. Ten units at 50 written down by 120 now cost 38 each. A positive reversal cannot exceed
the write-down still attached to stock (`422 value: exceeds_writedown`). Sales consume it proportionally, and goods that
come back on a credit note bring back the part they left with. A sale
dated back before a reversal can cut what that reversal restores; it never blocks a later entry (IAS 2.33 asks for a
new assessment in each period). When the supplier's bill changes the price of units written down, they stay at the value
written down to, and 5100 takes the change of the loss (IAS 2.9): ten units at 10 written down to 20 and then billed at 5
keep 20, and 30 can still be reversed. Units mix at one average, so a bill for one of several receipts changes the loss of
all units written down together. Only a cost below that value lowers it further. A write-down keeps the value **per
unit** it reached: a bill, receipt or sale entered later but dated on or before it changes the amount written off, not
that value. Write-downs recorded by earlier versions keep their amount, as far as the cost goes. The close checklist counts
the write-downs and reversals that no longer give the value recorded ([LEDGER.md](LEDGER.md#closing-a-period)).
With location costing, select the location whose units lost value. Earlier valuations stay intact. A value
change comes after the other movements of its day, so it values the units left at the end of that day.

Weighted moving average, in AED, per item: one average for the whole company, or one per location from the
date set under [Costing per location](#costing-per-location) (IAS 2.25 and 2.27 allow a weighted average cost
formula; the stock entries on the Inventory account always equal the valuation):

- Stored movements: opening stock and receipts (in, at their unit cost) and adjustments (signed,
  at the current average).
- Delivery notes ([SALES-ORDERS.md](SALES-ORDERS.md)): a delivered note takes its units out at its location
  on its date (`delivery`, valued like a sale); an invoice line that bills an order or note line
  (`order_line`) moves nothing, so goods never leave twice. Confirmed orders **reserve** what they have not
  delivered: items and `/stock` show `reserved` and `available` (on hand − reserved, company-wide).
- Derived movements: every **issued** invoice line with the item takes units out on the issue
  date. Credit notes bring them back only for a cancelled supply or returned goods (reasons
  `DL8.61.1.A` and `DL8.61.1.D`, VAT law Art. 61(1)(a) and (d)). Debit notes and credit notes that
  only change the price or the tax (`B`, `C`, `E`, volume discount) move no goods and post no cost of
  sales. The answer is decided once when the document is issued and kept on it (`moves_goods`, shared
  with excise); credit notes issued before it was recorded keep restocking as they did, so past
  periods never change. An invoice [credited and re-issued](E-INVOICING.md#credit-and-re-issue) with the same goods took them out once. The credit note form says so when a stock item's credit note has another
  reason. Drafts never move stock.
- Transfers move units between locations and change neither the company's stock nor its value.
- Excise on goods that stay in stock and the cost of digital tax stamps are added to the value of the
  units on hand (value-only `excise` and `stamps` movements, IAS 2.10–11; [EXCISE.md](EXCISE.md#ledger)).
  With no units on hand they stay an expense. The excise of an import or of production belongs to its own units:
  the share of those already sold before they arrived stays an expense (IAS 2.34).
- Same-day order: opening, receipts, transfers, bin moves, assemblies, value-only costs (excise, stamps,
  landed costs, the supplier's price), adjustments, returns, sales; events of one kind in the order they were recorded.
  Goods returned on the day they were sold come back after the sale.
- A cancelled sale or returned goods come back **at the cost they left at**, with what corrected it since (the
  supplier's price, freight, the receipt that covered units sold short): a sale credited in full leaves no cost of sales, a
  part its proportion. They bring the write-down they left with, so it can be reversed and a dearer bill raises the loss
  first: ten at 10 written down to 4, sold, returned and then billed at 12 are worth 40, with a loss of 80. Units sold short
  were never written down: of twenty sold with those ten there, the ten short come back first, without a loss, and the ten
  that were there bring all 60. One bought at 100 and sold, another bought at 300: the first comes back at 100, not at 300. Goods an
  order delivered come back at the cost of the delivery notes the credited invoice billed; a credit note for several
  invoices takes from them in proportion to the units on each. Units without their sale (an invoice from another app, more
  units than it sold) come back at the average.
- What stays in stock is worth its units at the average, rounded once, and what leaves is the difference. Of 100 units at
  0.015, each sold on its own, 90 cost 1.35, the 10 left are worth 0.15 and the last leaves nothing.
- A bill's price or a landed cost is rounded once over all that hold its receipt's units: the stock first, then the sales
  and then the assembly orders, each in the order they were recorded; each takes the rounded running total less what those
  before it took. 1.01 for two units is 0.51 and 0.50, whether the second was sold or is in a finished item, and a
  document entered later never changes the share of an earlier one.
- The rules for returns and rounding, and finished goods that carry their components' later cost
  ([Kits and assembly](#kits-and-assembly)), hold for what is dated after the days a company had closed or filed when it was
  upgraded to them (`companies.ledger_rules2_from`); those days keep the figures they had.
- Kits issue their components and assembly orders consume and produce units ([Kits and assembly](#kits-and-assembly));
  a landed cost adds value once, on its date, to the units of its receipt still held ([Landed costs](#landed-costs)).
- The supplier's price reaches the average its receipt went into: a bill 200 dearer for 100 of 200 like units, 100 of
  them sold since, adds 100 to the stock and 100 to cost of sales, as if the goods had come in at the bill's price. A
  transfer takes its share along, and so do the finished goods of an assembly order. Units sold short after a write-down
  stay owed at the value written down to: the difference is cost of sales, the loss in 5100 stays as it was (on days closed
  before `ledger_rules2_from` they are owed at the average the bill gives, as they were then).
- A receipt of an order in another currency is worth the line's amount in that currency at the rate of its day, rounded
  once: a million units at USD 0.01 and 3.6725 are AED 36,725.00, and USD 10,000 are owed and revalued until billed.
- Before the first receipt, sales are valued at the catalogue `cost` (zero when absent).
- Negative stock is allowed (invoices can precede receipts). Units sold before they arrived were
  costed at the average of the day; the receipt that covers them settles them at its own cost and
  posts the difference to cost of sales (IAS 2.34), so the value always stays quantity × average
  (nothing left on hand, nothing left in 1200). Units still short keep the average they were sold at.

## Taking an entry back

Opening stock, a receipt, an adjustment, a value change or a move between bins entered by mistake is taken back with
`DELETE /items/:id/movements/:movement` and a `reason` (1–500 characters, accountant or above). Stock, its average cost,
cost of sales and payables are then those of a company that never entered it, also for the sales, transfers, counts and
assemblies after it: they are worked out from the movements that remain. Opening stock can be entered again.

- **The right entry in one step.** With `replacement` the old entry goes and the new one comes in the same transaction,
  checked like any movement (its field errors are those of `POST /items/:id/movements`).
- **Later sales** may then stand at less than zero until the right entry is in, and take its cost, as when a receipt is
  entered late. A batch or serial number is never short: when units the entry names were sold or moved since, taking it back
  is refused (`409 stock_lot_used`), and a replacement names the same ones.
- **A stock count** approved since the entry was made, for a later day or the same one, has counted its units and booked the
  difference: their quantity, place, batch and serial number stay, and so does a date on or before the count's (`409
  stock_counted`, the message ends with the count's number), here and for goods received on an order. A replacement that changes only the price is taken.
- **The purchase of a receipt** goes on paying a replacement that names the same purchase and unit cost and no more units: they
  cost what that purchase charges for them, also after it was corrected.
- **What stays visible.** The item lists it under `taken_back: (Movement & { taken_back: { at, by, reason } })[]`, the
  audit log has `stock.movement_taken_back` (ids and kind only). It is in no figure, list of movements or export.
- **The books.** The entry leaves them. With [corrections by adjusting entries only](LEDGER.md#corrections-by-adjusting-entries)
  on when it is taken back, they keep it with its reversal, both on its day.
- **Refused** with the reason (`409`): `period_locked` (the entry or its replacement is dated in or before a closed VAT or
  excise period or closed books: adjust the stock today), `ct_return_approved` (a Corporate Tax return with a day from either on
  is approved or filed), `stock_landed` (cancel the landed cost first), `stock_written_down` (a later
  write-down or its reversal was worked out on it: take that back first), `stock_stamps` (digital tax stamps are recorded for
  the batch), `already_taken_back`, and `stock_document` for what belongs to a document, whose number the message ends with:
  goods received on a purchase order are taken back there
  ([PURCHASING.md](PURCHASING.md#taking-a-receipt-back)); sales, returns, deliveries, transfers, counts, assemblies and landed
  costs are changed on their own documents.

`entries` on the item gives, per stored movement id, `{ document: { kind: 'purchase_order' | 'stock_count', id, number } |
null, bill: string | null, excise, permit_no, supplier_excise_declaration, dims }`: `bill` is the purchase that pays the
receipt.

### Linking a purchase later

`POST /items/:id/movements/:movement/bill` links a purchase in the books to a receipt none pays: it was recorded without one, or
its purchase was deleted, reversed or rejected, which leaves the goods owed. The receipt takes its own cost from it; a purchase of a single line that costs less, with
nothing taken yet, gives the goods its cost (as a bill's price below). `422 expense_id: out_of_range` when the purchase
has less cost left otherwise, `409 receipt_billed` when a purchase pays the receipt already, `409 period_locked` when an
entry would land in a closed period, `409 ct_return_approved` when an approved Corporate Tax return counted such a day.

## Ledger postings (`items::postings`)

| Event | Debit | Credit |
| ----- | ----- | ------ |
| Opening stock (nothing with `in_journal`: the opening journal, the old app's trial balance, brought its value) | 1200 Inventory | 3100 Retained earnings |
| Receipt (owed to the supplier until billed) | 1200 Inventory | 2000 Payables |
| Receipt of goods produced (excise event `production`): owed to nobody | 1200 Inventory | 5180 Production costs absorbed |
| Ordered stock billed before arrival, on the bill's booking day (accrual) | 1250 Goods in transit | the bill line's account and dimensions |
| Advance at a lower rate applied while units are in transit (accrual, reversed at a higher rate) | the bill line's account and dimensions | 1250 Goods in transit |
| Those units arrive, at their adjusted cost on the receipt date (accrual) | 2000 Payables | 1250 Goods in transit |
| Delivery closed short, for the units still outstanding (accrual) | the bill line's account and dimensions | 1250 Goods in transit |
| Other linked receipts, when both the receipt and purchase have posted (on payment for the cash basis) | 2000 Payables | the matching line's account and dimensions (5000 for cost of sales) |
| Goods of an order in another currency billed after they came in: what the rate rose by between the two days (the other way round when it fell), on the bill's posting date ([PURCHASING.md](PURCHASING.md)) | 7300 Exchange differences | 2000 Payables |
| The bill charges more than the price the goods came in at (`price`, on the later of the receipt and the bill's posting date): the share still in the average cost of the stock / the rest | 1200 Inventory / 5000 Cost of sales | 2000 Payables |
| The bill charges less: the same shares | 2000 Payables | 1200 Inventory / 5000 Cost of sales |
| The bill changes the price of units written down: the share still in stock, up to their loss when it charges less | 5100 Stock adjustments / 2000 | 2000 Payables / 5100 |
| On units already received, an advance paid before the bill at a lower rate (the other way round at a higher one), from the day it is applied: as a bill that charges less; its clearing, on both bases | 2000 / the line's account | 1200, 5000 or 5100 / 2000 |
| The same on goods that came in after the advance and before their bill: the exchange difference of the part paid ahead goes, as nothing was owed for it (the other way round when the rate fell) | 1200, 5000 or 5100 | 7300 Exchange differences |
| An advance paid once the goods were in, and before their bill: it settles what is owed for them, so what it was paid at above or below the bill's rate is an exchange difference (IAS 21.28); its clearing as above | 2000 | 7300 Exchange differences |
| Receipt covering units sold before they arrived (difference to the cost they were sold at) | 1200 / 5000 | 5000 / 1200 |
| Sale (one posting per invoice and item) | 5000 Cost of sales | 1200 Inventory |
| Delivery on a delivery note (one posting per note and item, source `delivery`) | 5000 Cost of sales | 1200 Inventory |
| Credit note return (reasons A, D), at the cost of its sale | 1200 Inventory | 5000 Cost of sales |
| Adjustment up / down (also stock count differences) | 1200 / 5100 Stock adjustments | 5100 / 1200 |
| Landed cost (freight, duty, insurance, clearing): the share of its receipt's units still held | 1200 Inventory | 2000 Payables |
| Landed cost: the share of its receipt's units already sold or used | 5000 Cost of sales | 2000 Payables |
| The purchase that charged it posts (its posting date, never before the landed cost's date) | 2000 Payables | the purchase's account |
| A supplier's credit note for a price, taken off its receipts: the share still held (its write-down first, never below zero) / the share gone; its clearing | 2000 / the credit note's account | 1200 or 5100 / 5000; 2000 |
| Assembly order (one posting): finished units in, components out at their average | 1200 Inventory (net) | 5180 Production costs absorbed (labour and overhead) |
| A component's later price or landed cost: the share its finished units still in stock carry (the component's own entry books it as sold) | 1200 Inventory | 5000 Cost of sales |
| Disassembly: what back-dated movements later changed in the finished units' cost | 1200 / 5000 | 5000 / 1200 |
| Transfer with per-location costing reaching a location that sold units short (difference to their cost) | 1200 / 5000 | 5000 / 1200 |
| Excise capitalised (import, production, release from a designated zone to an own location) | 1200 Inventory | 5150 Excise tax |
| Excise deducted on duty-paid goods brought into a designated zone; of goods written down, their write-down first (5100) and the value never below zero | 5150 Excise tax | 1200 Inventory / 5100 |
| Digital tax stamps capitalised | 1200 Inventory | 5160 Digital tax stamps |
| Transfer, bin move | – | – |

Every posting balances and takes its side of 1200 from the sign of the change; the 1200 balance equals
the stock valuation (unit-tested). A receipt's own posting never changes when it is billed later, so a
receipt in one period and its bill in the next leave no negative cost of sales behind: the goods are
owed in between. A bill covering 40 of 100 received units clears the cost of 40 units. Later bills can clear the
rest. Each receipt's last share takes its remaining fils (IAS 2 paragraphs 10–11 and 34, Cabinet Decision 74/2023
Art. 2 on inventory and transaction records). A pending, rejected or deleted purchase leaves the receipt owed.

On accrual books, 1250 holds the cost of ordered units outstanding on the bill's booking day (IAS 2.34).
Each line has one entry for the units received later and those still awaited together. Later deliveries leave
that entry intact, including in a closed month. Only receipts add to 1200 and stock on hand. The transit
entries apply from the company's `ledger_rules2_from` date by booking day. Earlier bills clear directly
against the line's account on delivery. Landed costs and bills brought over at cut-over bypass 1250.
Linking a receipt to a purchase is refused
(`409 period_locked`) when that settlement would still fall in a closed period (a receipt dated before
a purchase in a closed period).

On the cash basis, a payment covering 10% of a supplier bill clears 10% of the linked stock and freight.
Each payment takes the change in the cumulative share, rounded to fils. The final payment clears the remainder.
Receipts and landed charges share the amount posted to each purchase account and set of dimensions.
Earlier stock dates take their shares first. For two equal receipts, a payment of AED 1.01 clears
AED 0.51 on the first and AED 0.50 on the second. A later receipt cannot change an earlier period's split.
A cheque counts on bank clearance and undoing a payment removes its share. Existing links already cleared
in full under the earlier cash method keep that posting. See [Ministerial Decision 114/2023 Arts. 1–2](https://www.mof.gov.ae/wp-content/uploads/2023/05/Ministerial-Decision-No.-114-of-2023-on-the-Accounting-Standards-and-Methods-for-Corporate-Tax-Purposes.pdf#page=1) on
cash accounting and eligibility. A supplier credit note applied to the bill settles its part of the goods: once nothing is
left to pay, the whole receipt is cleared.

**Goods paid ahead in another currency** cost what was paid for the part paid before they and their bill came, and for the rest the rate of the day
they were first in the books: the receipt's, or the bill's when it came first (IAS 21.21-22, IFRIC 22.8). EUR 10,000 with 4,000 paid
at 3.90, received at 4.00 and billed at 4.10:

| First to last | Goods | 7300 |
| ------------- | ----- | ---- |
| Advance, receipt, bill | 15,600 + 24,000 = 39,600 | 600 |
| Receipt, advance, bill | 40,000 | 600 - 400 = 200 |
| Advance, bill, receipt | 15,600 + 24,600 = 40,200 | – |
| Receipt, bill, advance | 40,000 | 1,000 - 800 = 200 |
| Bill, then the advance and the receipt in either order | 41,000 | -800 |

For the advance followed by the bill, 1250 holds AED 41,000 from 1 December, the bill date.
Applying the advance on 10 December reduces 1250 by AED 800 to AED 40,200 if all units are still
on their way. Neither 5000 nor 7300 has a balance from the purchase. Each delivery takes its share
of the adjustment into stock. Rounding the cost and adjustment on cumulative quantities to fils
lets the final receipt or a short close clear 1250 in full.

Goods and exchange differences come to the 15,600 paid and the 24,600 owed each time (test
`goods_cost_what_was_paid_ahead_in_any_order`). A receipt that keeps its own price (entered on the item, `expense_id`) takes the part of
the bill's difference that it is of the bill's cost. An advance whose application or removal would change goods sold, or an asset
depreciated, in a closed period is refused (`409 period_locked`), as a change of the bill is.

A manual receipt linked with `expense_id` and a landed cost share one limit. Both draw on the posted cost
in the first purchase line's account and dimensions. The server checks availability under a purchase lock.
A supplier bill for goods still due on an open purchase order reserves their cost.
For example, after receiving 40 of 100 billed units at AED 10, AED 400 covers the receipt and AED 600
stays reserved. Closing the short delivery releases the AED 600. Only actual receipts post to inventory.
A receipt over that limit returns `422 expense_id: out_of_range`.

A correction of the purchase (an edit, or a corrected copy) changes the cost of the receipts linked to it, up or down, as it does for an order's
bill (the `price` rows above), when a receipt took the whole of the line that changes: 10 received at 60 and billed 600, the bill
corrected to 500, are worth 500. Several receipts of one item at one price share their line by units. When the lines do not
say which receipt a change is for (no line of the receipt's cost account and dimensions costs what it does; one line paid for two items; the line covers other costs too; two lines cost the same), the receipts keep their
price. A correction that would then leave them uncovered returns `409 landed_cost`: take the receipt back and enter it again at the
right cost. A bill that is already below what its receipts took can still be edited while the gap does not grow.

## Locations

Every company has a **main location**, created on first use. Everything recorded before locations
existed (opening stock, receipts, adjustments, issued invoices without a location) belongs to it, so
existing data stays valid. It can be renamed (unnamed, the app shows "Main location") but not archived.
Admins add more locations (name, short code, address) and archive ones no longer used; archived
locations keep their stock and history but are not offered for new documents.

Units are kept per location. With one average for the company a location's value is its quantity × the
item's average, and the valuation report gives the rounding rest to the largest part so the parts add up
exactly; with [per-location costing](#costing-per-location) each location's value is its own.

**Bins.** A location can list bins (shelves, racks: `bins`, up to 500 codes of ≤ 20 characters). Receipts,
returns, counts and transfers can put units into a bin (put-away), sales, adjustments and transfers take them
from one (picking: when none is named, from the bins that hold them, batches first expiry first out), and a
**move** (`kind: 'move'`, `to_bin`) shifts units between bins of one location with no value and no ledger
effect. A bin must be one of the location's (`422 lots.<i>.bin`, `to_bin: invalid`). Bins are optional: units
recorded without one are "no bin".

**Default location.** A document that names no location uses, in order: the member's own default,
the company default, the main location (archived defaults are skipped). Admins set them under
Inventory → Locations. Where each document takes its location:

| Document | Location |
| -------- | -------- |
| Delivery note | `location_id` on the note (an order's: its "ships from"), else the deliverer's default; fixed when delivered |
| Invoice, credit note | `location_id` on the document ("Ships from" / "Returned to" in the editor when there are several locations and a stock item); set on issue when a line has an item: the given one if active (else `422 location_id`), otherwise the issuer's default. A credit note made from an invoice starts with the invoice's location. |
| Receipt, opening, adjustment | `location_id` on the movement, else the member's default |
| Purchase order | `location_id` ("Deliver to"); receiving may override it, else the receiver's default |
| Stock count | its location |

**For other modules (POS).** `inventory::location_for(st, ctx, explicit)` resolves the location of a
sale or receipt for the signed-in member: a register passes its own location as `explicit` (it must be
active), or `None` for the member's default. A POS session fixes its register's location when it opens
([POS.md](POS.md) "Registers and stock locations"). An invoice issued with `location_id` set takes stock from
there.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/stock/locations` | viewer | `{ locations: Location[], default_location_id }` (this member's default), main first |
| POST | `/stock/locations` | admin | `{ name, code?, address?, emirate?, designated_zone?, zone_customs? }` → `201 Location` |
| PUT | `/stock/locations/:id` | admin | `{ name, code?, address?, emirate?, designated_zone?, zone_customs?, archived }`; `422 archived` for the main location; `409 excise_filed` when the designated-zone status would change after an excise return was filed. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |

`emirate` (`AUH`, `DXB`, …; `422 emirate: invalid`) is the emirate of the establishment: invoices issued with
the location and no `emirate` of their own take it, so their standard-rated sales go in its VAT 201 box 1a–1g
([TAX-FILING.md](TAX-FILING.md#emirate-of-each-sale)); none means the company's emirate.

A location with `designated_zone` (the FTA zone number, ≤ 20) is a designated zone for excise: goods held
there are duty suspended ([EXCISE.md](EXCISE.md)). `zone_customs`: releases from it go through customs.
| GET / PUT | `/stock/settings` | viewer / admin | `{ default_location_id?, member_locations: { [user_id]: location_id } }` |

## Transfers

Draft → sent → received, or cancelled (from draft or sent). Only drafts are edited. Sending takes the
units out of the source on the sent date; receiving puts them into the destination on the received
date (not before the sent date). In between they are **in transit**: still the company's stock and
value, at no location. Transfers have no ledger effect. Negative stock is allowed, as for invoices.
Lines may name batches, serials and source bins (`lots`) and a destination bin (`to_bin`); sending resolves
and freezes them (named ones must be at the source, `422 lines.<i>.lots.<j>.lot: short | not_in_stock`) and
the same units arrive. For movements on one date, each send and receipt is valued in the order it was recorded,
independently of when the draft was made. Existing legs retain their previous order. With per-location costing
they carry the cost they left with (IAS 2.25, 2.27). Sending or receiving on a day in or before a closed period, and
cancelling a transfer sent on one, is refused (`409 period_locked`) whatever the costing: a transfer also decides which
units a landed cost finds in stock.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET / POST | `/stock/transfers` | viewer / accountant | List (newest first); create a draft `{ from_location_id, to_location_id, lines: [{ item_id, quantity, lots?, to_bin? }], notes?, fta_reference? }` (1–200 lines, stock items, two different active locations; `fta_reference` ≤ 50: the FTA's reference of a movement in or out of a designated zone, [EXCISE.md](EXCISE.md#transfers-and-the-ftas-reference)) |
| GET / PUT | `/stock/transfers/:id` | viewer / accountant | Read; edit a draft; on a sent or received transfer only `fta_reference` can change (anything else: `409 status`). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| POST | `/stock/transfers/:id/send` · `/receive` · `/cancel` | accountant | `{ date?, updated_at? }` (date: default today); `409 status` when not possible, `409 record_changed` when the transfer changed since `updated_at` |

## Stock counts

A count sheet for one location, full (every active stock item plus anything still held there) or for
chosen items. Book quantities are as at the end of the count date and refresh until approval, so
sales issued meanwhile are taken into account. Counters enter what they found (empty = not counted,
no change), submit, and an **admin or the owner approves**: each difference becomes a stock
adjustment at the location on the count date, valued at the average cost and posted Dr/Cr 1200
Inventory against 5100 Stock adjustments. Approval is refused for a date in or before a closed period
(`409 period_locked`) and happens once (`409 status`). It checks batches and serials like any document, under
the same lock: units found need their batch or serial, a serial once in a unit of one that is held nowhere else
(`422 lines.<i>.lots…: required | duplicate | invalid`; one the same count finds missing in another bin moves), and a batch or serial counted short must still be there
afterwards (`422 lines.<i>.lots.0.lot: short | not_in_stock`); units without one stay at their place. Edits of one sheet are saved one at a time, so two
people counting different shelves never overwrite each other. Save only changed lines. Send the original count
as `previous_counted` (blank by default) when changing or clearing a quantity. A stale change receives
`409 count_changed`. Each status action also accepts the `updated_at` of the sheet reviewed and refuses a
changed sheet. Unsent notes stay in place. Admins can send a submitted count back. A count difference is not a supply and carries no VAT, except in a designated
zone: goods short there on which no VAT was paid are treated as imported into the State (Executive Regulation Art. 51(9)(b)), so record their
import ([TAX-FILING.md](TAX-FILING.md#imported-goods)). The count sheet of a zone and the VAT return
(`designated_zone_shortage`) say so. In a zone, units of an item found under another batch or bin make up for those missing under
theirs: the adjustments say "found under another batch or bin", and only the rest is a shortage, for Excise Tax a release
([EXCISE.md](EXCISE.md#taxable-events-and-deductions)). Goods
given away rather than lost can be a deemed supply (Federal Decree-Law No. 8 of 2017, Art. 11): issue a deemed-supply
invoice for them, at cost (Art. 37), instead of writing them off; only its VAT is booked
([E-INVOICING.md](E-INVOICING.md#deemed-supplies)).

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET / POST | `/stock/counts` | viewer / accountant | Summaries; create `{ location_id, date? (≤ today), item_ids?: [] (empty: full count), notes? }` |
| GET / PUT | `/stock/counts/:id` | viewer / accountant | The count with `lines[]: { item_id, lot, bin, name, sku, unit_code, tracking, expected, counted, variance, variance_value }` (one line per item, bin and batch or serial) and `variance_value`; a draft takes `{ lines: [{ item_id, lot?, bin?, counted, previous_counted? }], notes? }`: a line not on the sheet is added (a batch the counters found; batch and serial items need its `lot`) |
| POST | `/stock/counts/:id/submit` · `/cancel` | accountant | Draft → submitted (something counted); draft or submitted → cancelled |
| POST | `/stock/counts/:id/approve` · `/reject` | admin | Submitted → approved (adjustments recorded) or back to draft |
| GET | `/stock/counts/:id/sheet?format=csv\|xlsx\|pdf` | viewer | The count sheet: item, SKU, unit, book quantity, counted, difference |

## Reorder points

With a lead time on the item or its preferred supplier, suggestions also consider units issued over the
90 days through today divided by 90. This includes sales, POS, deliveries and negative adjustments and
excludes transfers. Item settings override supplier days. At each point compare available stock plus on order
with daily demand times lead plus safety days. Below that amount, round the target up to whole units,
subtract available and incoming stock and take the greater of this shortage and the ordinary suggestion.
Order by the projected stock-out day less lead and safety days. Fractional days of cover round down.
Zero issues give no forecast trigger. Leaving lead time unset retains the ordinary rule. The page and
`get_reorder_suggestions` use the same calculation and draft order action.

An item has an overall reorder point (`reorder_level`, on all its stock including transit) or points per
location (`reorder`), which replace the overall one. An item is **low** when its available stock at the point's
scope is at or below the level: on hand less what confirmed sales orders still have to deliver from there (an order
that names no location ships from the main one). `stock.low`, `low_stock` and the suggestions all use it. The quantity to suggest is the point's quantity (default: the level
itself), and at least what brings available stock plus open orders back to the level; nothing when open purchase orders (drafts,
sent, partly received, partly billed: what is still to arrive, at their delivery location) already do. Low items show in the
notification bell and under Inventory → Reorder, grouped by preferred supplier.

"Create purchase orders" makes **draft** purchase orders through the purchasing module: one per supplier
and delivery location, in AED at the catalogue cost (else the average), VAT category S unless the item is
Z, E or O. Every order is validated before any is saved. They are then reviewed, sent and received as
usual ([PURCHASING.md](PURCHASING.md)).

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/stock/reorder` | viewer | `{ suggestions: [{ item_id, name, sku, unit_code, location_id (null: overall), on_hand, reserved, on_order, level, quantity, unit_cost, supplier, daily_demand?, order_by?, stock_out? }] }` |
| POST | `/stock/reorder/orders` | accountant | `{ lines: [{ item_id, location_id?, quantity, supplier? }] }` (supplier default: the item's preferred one, else `422 lines.<i>.supplier`) → `201 { purchase_orders: PoSummary[] }` |

## Valuation report

`GET /stock/valuation?date=&location=&format=` (viewer): every stock item's quantity, average cost and
value per location **as at the end of a date** (default today), units in transit as their own rows (with costs per
location, at the average they left with),
totals per location and overall. With `format=csv|xlsx|pdf` it downloads the same table (with a total
row) through the shared report export. The movement history of one item downloads the same way from
`/items/:id/movements`.

```ts
{ date; location_id: string | null;
  rows: { item_id; name; sku; unit_code; location_id: string | null /* null: in transit */; quantity; average; value }[];
  locations: { id; name; value }[]; in_transit: string; total_value: string;
  ledger?: string /* the balance of 1200 that day: all locations, for members who read the books */ }
```

## Batches, serials and bins

An item's `tracking` says how its units are told apart (stock items only; default `none`):

| Tracking | In (opening, receipt, positive adjustment, return, transfer received, assembly output) | Out (sale, negative adjustment, transfer sent, assembly input, move) |
| -------- | ------- | ------- |
| `none` | Optional bin | Optional bin; unnamed units are picked from the bins that hold them |
| `batch` | Every unit in a named batch (`lots` adding up to the quantity, `422 lots: required \| mismatch`), with its expiry date; one batch has one expiry (`422 lots.<i>.expiry: invalid`) | Named batches must be at the location (and bin) on the date and stay there afterwards (`422 …lot: short`); the rest is taken **first expiry first out**: the earliest expiry first, then the oldest receipt, units without a batch last, never an expired batch; what no stock covers stays without a batch (stock may go negative, as for untracked items) |
| `serial` | One serial per unit (`quantity` 1) that the company does not hold anywhere, transit included, then or later (`422 …lot: duplicate`) | Every unit named (`422 lots: required`), each in stock at that location (`422 …lot: not_in_stock`) |

Lots are read from the documents like stock itself: movements, invoice and credit note lines, delivery note
lines ([SALES-ORDERS.md](SALES-ORDERS.md)), transfer lines, purchase order receipts, count lines and assembly
orders carry `lots: LotLine[]`, and the valuation keeps the
units per location, bin and lot with each batch's expiry date. An issued invoice or credit note, a delivered
note, a sent transfer and an assembly order freeze the lots they resolved, so the trace of a batch never
changes. An invoice of goods already delivered names the delivery's lots and moves nothing.
Documents naming batches or serials are checked one at a time per company (a lock held until the document is
saved), so two tills never sell the same serial. A sale the till made **offline** keeps the batches and serials
it named where they are still in stock and leaves the rest unassigned instead of refusing a sale that already
happened ([POS.md](POS.md)).

A credit note that takes goods back names the batches and serials that come back (a credit note made from an
invoice starts with the invoice line's); units it does not name come back without one (sold before tracking, or
offline), but a serial still in stock never comes back twice, and one named on a credit note is one its invoice sold and that did
not come back since (`422 …lot: not_sold`; not asked of an invoice that sold units without a number). A serial comes in once and a batch has one expiry
date across all lines of one document (a purchase order receipt, a credit note), as in stock already. A partial
refund at the till brings back by default the sold line's batches and serials that earlier refunds did not.

Tracking can start any time from `none` to `batch` (units already in stock have no batch and are taken last);
any other change needs the item to hold no units (`409 stock_on_hand`). An item a kit uses keeps no tracking
(`422 tracking: in_kit`).

**Expiry.** Batches expired or expiring within the warning window (`expiry_warning_days`, default 30, at most 3,650) with
units on hand show in the notification bell (`expiring` in `GET /notifications?notices=true`) and in the expiry
report. First expiry first out never suggests an expired batch; one can still be named, e.g. to write it off.

**Scanning.** `GET /stock/lookup?code=` (and `GET /pos/scan?code=` for the till) says what a scanned or typed code
is: a GS1 element string (DataMatrix or GS1-128, `(01)…(17)…(10)…(21)…` or the raw form with GS separators:
GTIN, expiry, batch, serial; GS1 General Specifications 3.4), an item's barcode or SKU, or a batch or serial
number. The invoice and receipt forms and the point of sale add the item with that batch or serial.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/stock/lots?item_id=&q=` | viewer | `{ lots: [{ item_id, name, sku, unit_code, tracking, lot, expiry, received, on_hand, in_transit, places: [{ location_id, bin, quantity }] }] }` |
| GET | `/stock/lots/trace?item_id=&lot=` | viewer | `{ item_id, name, tracking, lot, expiry, on_hand, places, movements: [{ date, kind, quantity, location_id, bin, source_id, reference }] }` newest first, a row for each bin the lot moved in: where a batch or serial is and its history |
| GET | `/stock/fefo?item_id=&location_id=&quantity=&date=` | viewer | `{ lots: LotLine[], unallocated }`: the first-expiry-first-out suggestion for an outbound line |
| GET | `/stock/lookup?code=` | viewer | `{ matches: [{ item_id, name, sku, tracking, lot, expiry }] }` |
| GET | `/stock/expiry?days=&location=&format=csv\|xlsx\|pdf` | viewer | `{ days, today, rows: [{ item_id, name, sku, unit_code, lot, expiry, days_left, location_id, bin, quantity, value }] }` |
| GET / PUT | `/stock/options` | viewer / admin | `{ location_costing_from: date \| null, expiry_warning_days }` (API tokens need `full` to change it) |

## Costing per location

By default an item has one weighted average cost for the whole company. An admin can choose
**per-location costing from a date** (Inventory → Locations → Settings, `location_costing_from`): from that day
each location keeps its own average, a transfer carries the cost the units left with (through transit, which
holds that value), and sales, adjustments and counts at a location use that location's average. On the
switch the company's stock value is split over the locations (and transfers in transit) by quantity at the
average of the day, the rounding rest to the largest part, so the stock value does not move. The date can
be set, moved or cleared only after every closed period (`409 period_locked`), because it changes cost of sales
from then on.

How it meets IAS 2: the cost formula stays the weighted average (IAS 2.25, 2.27); the pool over which it is
averaged is the location, which keeps freight and duty paid to bring goods to one location (IAS 2.10–11, the
costs of bringing them to their *present location*) in the cost of those goods instead of spreading them over
stock elsewhere. IAS 2.26 says a difference in location alone does not justify a different *formula*; the
formula here is the same for all locations, so the choice is a costing pool, not a second formula. It is a
judgement the company makes (consistently, IAS 8.13), which is why the app asks instead of deciding. It also
lifts the excise limit: excise capitalised on duty-paid units stays with them and is not shared with units in
a designated zone ([EXCISE.md](EXCISE.md#ledger)). Batches and serials do not get their own cost: serial-numbered
goods that are ordinarily interchangeable are measured with the same formula (specific identification,
IAS 2.23, is for items that are not interchangeable). IFRS for SMEs Section 13 (13.6, 13.8, 13.17–13.18) says the
same for companies that report under it.

## Landed costs

A landed cost adds freight, duty, insurance, clearing or other charges from a **purchase** (an expense,
including a purchase order's bill) to the cost of received goods, shared over chosen receipts by quantity,
value or weight (`weight` on the item, kg per unit; `422 movement_ids.<i>: no_weight` without one). IAS 2.10–11:
the costs of purchase include import duties, transport, handling and other costs directly attributable to
bringing the goods to their present location; taxes the entity recovers are not part of them.

New allocations of freight and disassembly costs give each receipt or component its whole fils first.
The largest fractional remainders receive one more fils each until the full cost is allocated. Ties
follow line order. New switches to per-location averages use the same rule to split stock value
when no location is short. Earlier documents and existing switches to per-location averages keep their original
rounding when stock history is replayed.

- Only what the purchase booked **as cost** can be added: its expense account's debits (the net, plus VAT that
  cannot be recovered under partial exemption). Recoverable VAT, import VAT paid at customs or reverse charged
  included, is in 1300 Input VAT and never part of it. What other landed costs and the stock receipts the purchase
  bills already took is not available again (`422 amount: out_of_range`). Pending, rejected and capitalised
  purchases cannot be used (`422 expense_id`).
- **A supplier's credit note for a price** (a volume rebate, a wrong price) is taken off receipts the same way, with a negative
  amount: rebates are deducted from the cost of purchase (IAS 2.11). What is still in stock gets cheaper, what was sold lowers the
  cost of sales. Of 100 units billed at 10, half sold, a credit note of 200 leaves 400 in stock and 400 in cost of sales (test
  `a_price_the_supplier_credits_comes_off_the_goods`). No receipt goes below zero (`422 amount: out_of_range`); on the cash
  basis it counts as the supplier pays the credit note; applied to a bill it is no expense, it goes with that bill's payments. Until it
  is allocated, the credit note stays in its own account. It is for the bill of its own supplier (`supplier_id` where both have
  one); when several bills have its number, the form proposes no receipts and the user chooses. What was sold written down gets
  less of a loss first, so goods that come back are held at the same value whether the credit came before or after them.
- Dated by default on the latest receipt's date, never before a receipt (`422 date: out_of_range`). It is split
  **once, on its date**, the way mainstream systems value it (Odoo applies a landed cost to the receipt's remaining
  valuation layers): the share of the receipt's units still in stock is capitalised into the stock value where they
  are (IAS 2.10–11) and from then on moves with the average cost like any other part of it; the share of units
  already gone (sold, delivered, written off) is cost of sales (IAS 2.34); units an assembly order used are in what it
  made, and count there. Later sales, returns, transfers and counts never split it again: goods sold when it was dated and
  returned later bring their share of it back into stock with their cost.
- Which units are still in stock: first in, first out per location. A location gives out (sells, writes off,
  sends) the units of the batches and serials named, else its oldest units (a batch that came in twice: as many of each
  receipt as it brought, the oldest first); a transfer carries the units it takes; units given out before any were there (a
  backorder) are the units of the receipt that later covers them, wherever they went. A customer return brings
  back from its own sale the batches and serials it names, else the units sold first (without its sale, those sold last),
  after the day's sales: with serials X and Y sold together and X returned, freight that comes later for X's receipt is stock;
  write-offs, assemblies and transfers never come back. So freight on 10 units of which 9 were sold, with 100
  received since, adds 10% to stock and 90% to cost of sales; on 10 units oversold by 5 and 10 returned, 50%
  each; on 10 units sold before they were received and all returned before the freight's date, all of it is
  stock.
- The split is not stored: it is worked out again from the stock history whenever the stock is valued, and so
  stays the same only while the rule above does. A later change of the rule must keep the split of landed costs
  dated in closed periods (store it, or apply the new rule from a date on), or filed figures would move.
- A purchase with posted landed costs keeps at least the cost they and the receipts that keep their price took: an edit that
  lowers it further, or makes it a capital purchase or a supplier credit note, is refused (`409 landed_cost`), and so is
  deleting or reversing it, also by undoing the bank line that created it; cancel the landed costs first.
- Ledger: Dr 1200 Inventory / Cr 2000 Payables on its date, cleared Dr 2000 / Cr the purchase's account when the
  purchase posts (its date, or its payment date on the cash basis, never before the landed cost), like receipts a
  purchase bills; so no period shows the purchase's cost twice or negative. It may not be dated, nor its
  clearing fall, in a closed period (`409 period_locked`); cancelling it (`/cancel`) follows the same rule and
  removes exactly what it posted (its split depends on quantities only, never on other landed costs).

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET / POST | `/stock/landed-costs` | viewer / accountant | List; create `{ expense_id, charge: freight\|duty\|insurance\|clearing\|other, method: quantity\|value\|weight, amount? (default all available; negative for a supplier credit note), date?, movement_ids: [] (1–200 receipts), notes?, preview? }` → `201 LandedCost` (`200`, nothing saved, with `preview`) |
| GET | `/stock/landed-costs/:id` · POST `/stock/landed-costs/:id/cancel` | viewer · accountant | `LandedCost = { id, number, status: posted\|cancelled, expense_id, charge, method, amount, date, lines: [{ movement_id, item_id, location_id, quantity, value, amount }], notes, created_by }` |
| GET | `/stock/landed-costs/expenses` | viewer | Every purchase with a cost for stock, newest first (a manual receipt links to one of them too): `{ expenses: [{ id, date, supplier_name, document_number, description, cost, allocated, available }] }`. Also each supplier credit note for a bill with received goods (`original_document`), with negative amounts, `credit_note: true` and `movement_ids`, the receipts of that bill (none when several bills have its number) |
| GET | `/stock/receipts?q=` | viewer | Stock receipts to choose from, newest first: `{ receipts: [{ movement_id, item_id, name, sku, date, quantity, unit_cost, value, location_id, reference }] }` |

An advance in another currency that paid part of a freight bill ahead changes that bill's own account, not the landed cost
([LEDGER.md](LEDGER.md#exchange-differences)).

## Kits and assembly

An item's `components` are, per unit of the item, stock items of this company (not itself, not excise goods:
their production and use are excise events, `422 components.<i>.item_id: invalid`):

- **Kit** (`track_stock` off): sold as one invoice or POS line, or delivered on a delivery note, it issues its
  components from the line's (or note's) location at their average cost; the cost of sales is theirs. A
  confirmed sales order of kits reserves their components. The components are frozen on the line when the document is
  issued. For a cancellation or goods return (VAT Decree-Law Art. 61(1)(a), (d)), the credit note uses
  the original invoice's components even if the kit was later edited or its definition removed. A credit note for several
  invoices takes the kits back from whichever of them sold them, the first it names first.
  Kit components carry no batch or serial tracking (their sale names none).
- **Bill of materials** (`track_stock` on): what an **assembly order** consumes per unit. The order (`AS-00001`)
  takes the components (with their batches or serials) and produces the finished item at the components'
  average cost at the location on its date plus optional labour and overhead (IAS 2.10, 2.12: conversion costs). The
  finished goods carry what their components cost: the price on a bill or a landed cost that comes after the order reaches
  the units still in stock and those sold, through any number of orders. 100 boards at 10 made into 100 desks, 50 of them
  sold, then billed at 12 with 150 of freight: 675 in stock and 675 in cost of sales. `total_cost` on the order is what it
  was when recorded. Three cases stay in cost of sales: components used before they were received, a later cost of
  components written down before they were used, and an order that makes an item out of something that item is in.
  A **disassembly** takes finished units at their average and shares that value over
  the components by what they are worth (else their catalogue cost, else quantity); what the finished units cost more or
  less later is cost of sales. No scheduling or work centres (no MRP).
- Ledger: one entry per order: the net change of 1200 Inventory, Cr **5180 Production costs absorbed** for the
  labour and overhead (the costs stay where they were booked, e.g. salaries; 5180 takes them out of the period's
  costs while the goods are in stock), and to 5000 Cost of sales what the units made do not carry.
- An order dated in a closed period is refused, and so is cancelling one (`409 period_locked`); cancelling needs
  the batches and serials it made to still be there and those it used not to be back in stock (`422 lots…`).

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET / POST | `/stock/assemblies` | viewer / accountant | List; create `{ kind: assembly\|disassembly, item_id, quantity, date?, location_id?, lots?, components?: [{ item_id, quantity, lots? }] (default: the bill of materials × quantity), labour? (AED), notes? }` → `201 Assembly` |
| GET | `/stock/assemblies/:id` · POST `/stock/assemblies/:id/cancel` | viewer · accountant | `Assembly = { id, number, status: done\|cancelled, kind, item_id, quantity, date, location_id, lots, components: [{ item_id, quantity, lots, value }], labour, total_cost, unit_cost, notes, created_by }` |

## AI-assisted entry

`POST /items/suggest` sends the text and, optionally, a photo or PDF (data URL, ≤ 5 MB) to the
company's AI provider with a strict JSON schema. CSV and text files are read in the browser and
sent as text. Like receipt reading it needs the AI consent in Settings, counts against the AI
rate limit and is audited (`ai.request`, feature `items_suggest`).

Suggestions are never trusted: every field is normalised and validated like manual input, unusable
HS codes are dropped, unregistered businesses get VAT category `O`, and each suggestion comes back
with its field errors and a confidence. Nothing is saved until the user selects rows in the review
table and saves them (`/items/bulk`).

## Agent and MCP tools

| Tool | Access | Role |
| ---- | ------ | ---- |
| `search_items` | read | viewer |
| `get_stock` | read | viewer |
| `create_item` | write | accountant |
| `suggest_items` (no save) | write | accountant |
| `record_stock_receipt` (optional `location`) | write | accountant |
| `adjust_stock` (optional `location`) | write | accountant |
| `get_stock_valuation` (date, location) | read | viewer |
| `get_reorder_suggestions` | read | viewer |
| `create_stock_transfer` (a draft; sending and receiving stay in the app) | write | accountant |
| `trace_stock_lot` (a batch or serial number, or a scanned code: where it is and its history) | read | viewer |
| `get_expiring_stock` (days, location) | read | viewer |

`record_stock_receipt` takes `lot` and `expiry` (batch items) or `serials`; `adjust_stock` takes `lot` or `serials`.

Stock counts are approved by people in the app only.

Items can be referred to by id, exact name or SKU. Action cards link to `/c/:cid/items?open=:id`.

The [point of sale](POS.md) sells catalogue items: its sales and refunds are invoices and credit notes,
so they move stock and cost of sales exactly as above, with the batches and serials the till scanned.
[Marketplace](MARKETPLACES.md) settlements post summary invoices without catalogue items and move no stock,
batches or serials (unchanged by this module).

## Limits

- Stock is valued in AED only; a receipt recorded by hand is entered in AED (one of an order in another currency is
  converted).
- What a cheaper bill takes off units sold at a written-down value stays in cost of sales when that sale is credited, and
  excise added to units already sold stays in 5150: neither is part of the cost they left at.
- When an order line was delivered in parts and invoiced on several invoices, a credit note takes the cost of the
  deliveries its invoice billed: earliest delivered, first invoiced. A note cancelled or added later can change which they are.
- Weighted average only (per company or per location); no FIFO or standard cost, and batches and serials share
  their item's average.
- Kit components have no batch or serial tracking; assemble the kit as a stock item to trace them. Excise goods are
  neither kit components nor assembled.
- No MRP: no production scheduling, routings or work centres.
- Stock does not post from purchase lines automatically: record a receipt and link the expense.
