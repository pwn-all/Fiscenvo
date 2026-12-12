# Products, services and inventory

The catalogue holds what a company sells. Invoice lines can pick an item, which fills the
description, unit, price, VAT category, item type and HS code. Goods can track stock: issued
invoices take units out at weighted average cost and post cost of goods sold to the ledger.
Stock is kept per location (warehouses, shops), moves between them with transfers, is checked
with stock counts, and is reordered from reorder points through purchase orders.

Code: `backend/src/items.rs` (catalogue, movements, valuation), `backend/src/inventory.rs`
(locations, transfers, counts, reorder, valuation report), migrations `0006_items.sql` and
`0057_inventory.sql`, UI `web/src/routes/c/[cid]/items`, `web/src/routes/c/[cid]/inventory`,
`web/src/lib/components/Item*.svelte` and `Stock*.svelte`, pickers in `InvoiceEditor.svelte` and `PoForm.svelte`.

## Data and encryption

| Table | Plaintext | Encrypted (`data`, company key, AAD `table:id`) |
| ----- | --------- | ----------------------------------------------- |
| `items` | id, company, timestamps | name, description, SKU, type, unit, price, currency, VAT category, exemption reason, HS code, cost, stock flags, reorder points, preferred supplier, excise data, archived, category, barcode |
| `stock_movements` | id, company, item id, timestamp | kind, date, quantity, unit cost, linked expense, reason, location |
| `stock_locations` | id, company, `main` flag, timestamps | name, code, address, archived |
| `stock_transfers` | id, company, number (`TR-00001`), status, timestamps | locations, lines, dates, notes, creator |
| `stock_counts` | id, company, number (`SC-00001`), status, timestamps | location, date, lines (book and counted quantities), notes, who submitted and approved, adjustments |
| `inventory_settings` | company | default location of the company and per member |

All `data` columns are re-encrypted on key rotation (`items::ROTATED`, `inventory::ROTATED`). Items and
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
| GET | `/items/:id` | – | `Item & { movements: Movement[] }` (newest first) |
| PUT | `/items/:id` | `ItemData` | the item with movements |
| POST | `/items/:id/movements` | `MovementData` | `201`, the item with movements |
| GET | `/items/:id/movements?location=&format=` | – | `Movement[]` newest first, at one location when given; `format=csv\|xlsx\|pdf` downloads it |
| GET | `/stock` | – | `{ items, low_stock, total_value }` for stock-tracked items (each with `locations` and `in_transit`) |

```ts
type ItemData = {
  name: string;                 // 1–200
  description?: string;         // invoice line text; the name when empty
  sku?: string;                 // ≤ 64
  item_type: 'G' | 'S' | 'B';   // goods, services, both
  unit_code: string;            // UN/ECE Rec 20, e.g. H87, C62, HUR
  price: string;                // per unit, excluding VAT, ≥ 0, ≤ 4 decimals
  currency: string;             // ISO 4217, default AED
  tax_category: 'S' | 'Z' | 'E' | 'O' | 'AE';
  exemption_code?: string;      // required for E: DL8.46.1–.4 (Decree-Law Art. 46), copied to invoice lines
  hs_code?: string;             // 4–12 digits (dots and spaces are stripped)
  cost?: string;                // AED per unit: default for receipts, average before the first receipt
  track_stock: boolean;         // goods only
  reorder_level?: string;       // overall reorder point on all stock
  reorder_quantity?: string;    // what to order there (default: the level)
  reorder?: { location_id: string; level: string; quantity?: string }[]; // per location; replace the overall point
  supplier?: Supplier;          // preferred supplier { name, trn?, email?, country, address? } (PURCHASING.md)
  excise?: ExciseItem;          // excise goods: category, designated retail price… (EXCISE.md); needs track_stock
  archived: boolean;
  category?: string;            // ≤ 60, groups items into tiles at the point of sale
  barcode?: string;             // ≤ 64 printable characters: EAN/UPC or a shop code (POS scanning)
};
type Item = ItemData & { id; created_at; updated_at;
  stock: { on_hand: string; average: string; value: string; low: boolean;
           locations: Record<string, string>; in_transit: string;              // units per location id
           reserved: string; available: string } | null };                    // held by confirmed sales orders
type MovementData = { kind: 'opening' | 'receipt' | 'adjustment'; date: 'YYYY-MM-DD'; quantity: string;
  unit_cost?: string;           // AED, required for opening and receipts
  expense_id?: string;          // receipts: the purchase it came with
  reason?: string;              // required for adjustments
  location_id?: string;         // default: the member's default location
  excise?: string;              // excise goods: 'import' | 'production' (receipts); 'input' | 'consumed' |
                                // 'lost' | 'destroyed' (negative adjustments) — EXCISE.md "Taxable events"
  permit_no?: string };         // customs declaration of an import (≤ 20)
type Movement = { date; kind: 'opening' | 'receipt' | 'transfer' | 'excise' | 'stamps' | 'adjustment' | 'return' | 'sale' | 'delivery';
  quantity /* signed */; unit_cost; value /* signed AED change of stock */; on_hand; average;
  location_id; location_on_hand /* units at that location after it */; source_id; reference };
```

`409 stock_not_tracked` when recording a movement for an item without stock tracking. A movement
changes the average cost of every later sale, so it may not be dated in or before the end of the last
closed period (a filed VAT period or closed books), even in an earlier period that is still open
(`409 period_locked`).

Stock tracking and the catalogue cost shape an item's stock postings back to its first movement:
tracking cannot be turned off once the item has stock history (`409 stock_history`; archive it
instead), and turning it on or changing the cost is refused when it would change postings in a closed
period (`409 period_locked`; e.g. cost of sales for units sold there before the first receipt).

## Valuation

Weighted moving average, in AED, per item, for the whole company (IAS 2.25 allows a weighted average
cost formula; one average per item keeps the Inventory account equal to the valuation):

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
  periods never change. The credit note form says so when a stock item's credit note has another
  reason. Drafts never move stock.
- Transfers move units between locations and change neither the company's stock nor its value.
- Excise on goods that stay in stock and the cost of digital tax stamps are added to the value of the
  units on hand (value-only `excise` and `stamps` movements, IAS 2.10–11; [EXCISE.md](EXCISE.md#ledger)).
  With no units on hand they stay an expense.
- Same-day order: opening, receipts, transfers, adjustments, returns, sales; events of one kind in the
  order they were recorded.
- Selling or writing off the last units clears the value exactly, so no cents linger.
- Before the first receipt, sales are valued at the catalogue `cost` (zero when absent).
- Negative stock is allowed (invoices can precede receipts). Units sold before they arrived were
  costed at the average of the day; the receipt that covers them settles them at its own cost and
  posts the difference to cost of sales (IAS 2.34), so the value always stays quantity × average
  (nothing left on hand, nothing left in 1200). Units still short keep the average they were sold at.

## Ledger postings (`items::postings`)

| Event | Debit | Credit |
| ----- | ----- | ------ |
| Opening stock | 1200 Inventory | 3100 Retained earnings |
| Receipt (owed to the supplier until billed) | 1200 Inventory | 2000 Payables |
| Its purchase posts (receipt linked to an approved expense; on the expense's posting date: its date, or the payment date on the cash basis, but never before the receipt) | 2000 Payables | the expense's account (5000 for cost of sales) |
| Receipt covering units sold before they arrived (difference to the cost they were sold at) | 1200 / 5000 | 5000 / 1200 |
| Sale (one posting per invoice and item) | 5000 Cost of sales | 1200 Inventory |
| Delivery on a delivery note (one posting per note and item, source `delivery`) | 5000 Cost of sales | 1200 Inventory |
| Credit note return (reasons A, D) | 1200 Inventory | 5000 Cost of sales |
| Adjustment up / down (also stock count differences) | 1200 / 5100 Stock adjustments | 5100 / 1200 |
| Excise capitalised (import, production, release from a designated zone to an own location) | 1200 Inventory | 5150 Excise tax |
| Excise deducted on duty-paid goods brought into a designated zone | 5150 Excise tax | 1200 Inventory |
| Digital tax stamps capitalised | 1200 Inventory | 5160 Digital tax stamps |
| Transfer | – | – |

Every posting balances and takes its side of 1200 from the sign of the change; the 1200 balance equals
the stock valuation (unit-tested). A receipt's own posting never changes when it is billed later, so a
receipt in one period and its bill in the next leave no negative cost of sales behind: the goods are
owed in between. A pending, rejected or deleted purchase leaves the receipt owed. Goods paid for before
they arrive are reclassified on arrival: a purchase booked in a filed VAT period is settled in the
receipt's open period, and the filed period never changes. Linking a receipt to a purchase is refused
(`409 period_locked`) when that settlement would still fall in a filed period (a receipt dated before
a purchase in a filed period).

## Locations

Every company has a **main location**, created on first use. Everything recorded before locations
existed (opening stock, receipts, adjustments, issued invoices without a location) belongs to it, so
existing data stays valid. It can be renamed (unnamed, the app shows "Main location") but not archived.
Admins add more locations (name, short code, address) and archive ones no longer used; archived
locations keep their stock and history but are not offered for new documents.

Units are kept per location; cost is not: a location's value is its quantity × the item's average,
and the valuation report gives the rounding rest to the largest part so the parts add up exactly.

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
| POST | `/stock/locations` | admin | `{ name, code?, address?, designated_zone?, zone_customs? }` → `201 Location` |
| PUT | `/stock/locations/:id` | admin | `{ name, code?, address?, designated_zone?, zone_customs?, archived }`; `422 archived` for the main location; `409 excise_filed` when the designated-zone status would change after an excise return was filed |

A location with `designated_zone` (the FTA zone number, ≤ 20) is a designated zone for excise: goods held
there are duty suspended ([EXCISE.md](EXCISE.md)). `zone_customs`: releases from it go through customs.
| GET / PUT | `/stock/settings` | viewer / admin | `{ default_location_id?, member_locations: { [user_id]: location_id } }` |

## Transfers

Draft → sent → received, or cancelled (from draft or sent). Only drafts are edited. Sending takes the
units out of the source on the sent date; receiving puts them into the destination on the received
date (not before the sent date). In between they are **in transit**: still the company's stock and
value, at no location. Transfers have no ledger effect. Negative stock is allowed, as for invoices.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET / POST | `/stock/transfers` | viewer / accountant | List (newest first); create a draft `{ from_location_id, to_location_id, lines: [{ item_id, quantity }], notes? }` (1–200 lines, stock items, two different active locations) |
| GET / PUT | `/stock/transfers/:id` | viewer / accountant | Read; edit a draft |
| POST | `/stock/transfers/:id/send` · `/receive` · `/cancel` | accountant | `{ date? }` (default today); `409 status` when not possible |

## Stock counts

A count sheet for one location, full (every active stock item plus anything still held there) or for
chosen items. Book quantities are as at the end of the count date and refresh until approval, so
sales issued meanwhile are taken into account. Counters enter what they found (empty = not counted,
no change), submit, and an **admin or the owner approves**: each difference becomes a stock
adjustment at the location on the count date, valued at the average cost and posted Dr/Cr 1200
Inventory against 5100 Stock adjustments. Approval is refused for a date in or before a closed period
(`409 period_locked`) and happens once (`409 status`). Edits of one sheet are saved one at a time, so two
people counting different shelves never overwrite each other. Admins can send a submitted count back. A count difference is not a supply and carries no VAT; goods
given away rather than lost can be a deemed supply (Federal Decree-Law No. 8 of 2017, Art. 11), so invoice
those instead of writing them off.

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET / POST | `/stock/counts` | viewer / accountant | Summaries; create `{ location_id, date? (≤ today), item_ids?: [] (empty: full count), notes? }` |
| GET / PUT | `/stock/counts/:id` | viewer / accountant | The count with `lines[]: { item_id, name, sku, unit_code, expected, counted, variance, variance_value }` and `variance_value`; a draft takes `{ lines: [{ item_id, counted }], notes? }` |
| POST | `/stock/counts/:id/submit` · `/cancel` | accountant | Draft → submitted (something counted); draft or submitted → cancelled |
| POST | `/stock/counts/:id/approve` · `/reject` | admin | Submitted → approved (adjustments recorded) or back to draft |
| GET | `/stock/counts/:id/sheet?format=csv\|xlsx\|pdf` | viewer | The count sheet: item, SKU, unit, book quantity, counted, difference |

## Reorder points

An item has an overall reorder point (`reorder_level`, on all its stock including transit) or points per
location (`reorder`), which replace the overall one. An item is **low** when stock at the point's scope is
at or below the level. The quantity to suggest is the point's quantity (default: the level itself), and at
least what brings stock plus open orders back to the level; nothing when open purchase orders (drafts,
sent, partly received: what is still to arrive, at their delivery location) already do. Low items show in the
notification bell and under Inventory → Reorder, grouped by preferred supplier.

"Create purchase orders" makes **draft** purchase orders through the purchasing module: one per supplier
and delivery location, in AED at the catalogue cost (else the average), VAT category S unless the item is
Z, E or O. Every order is validated before any is saved. They are then reviewed, sent and received as
usual ([PURCHASING.md](PURCHASING.md)).

| Method | Path | Role | |
| ------ | ---- | ---- | - |
| GET | `/stock/reorder` | viewer | `{ suggestions: [{ item_id, name, sku, unit_code, location_id (null: overall), on_hand, on_order, level, quantity, unit_cost, supplier }] }` |
| POST | `/stock/reorder/orders` | accountant | `{ lines: [{ item_id, location_id?, quantity, supplier? }] }` (supplier default: the item's preferred one, else `422 lines.<i>.supplier`) → `201 { purchase_orders: PoSummary[] }` |

## Valuation report

`GET /stock/valuation?date=&location=&format=` (viewer): every stock item's quantity, average cost and
value per location **as at the end of a date** (default today), units in transit as their own rows,
totals per location and overall. With `format=csv|xlsx|pdf` it downloads the same table (with a total
row) through the shared report export. The movement history of one item downloads the same way from
`/items/:id/movements`.

```ts
{ date; location_id: string | null;
  rows: { item_id; name; sku; unit_code; location_id: string | null /* null: in transit */; quantity; average; value }[];
  locations: { id; name; value }[]; in_transit: string; total_value: string }
```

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

Stock counts are approved by people in the app only.

Items can be referred to by id, exact name or SKU. Action cards link to `/c/:cid/items?open=:id`.

The [point of sale](POS.md) sells catalogue items: its sales and refunds are invoices and credit notes,
so they move stock and cost of sales exactly as above.

## Limits

- Stock is valued in AED only; receipts in foreign currency must be converted by the user.
- One average cost per item for the whole company, not per location (landed cost differences between
  locations are not tracked).
- No batches, expiry dates or serial numbers; no bins inside a location.
- Stock does not post from purchase lines automatically: record a receipt and link the expense.
