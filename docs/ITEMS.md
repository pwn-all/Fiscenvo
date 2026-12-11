# Products, services and inventory

The catalogue holds what a company sells. Invoice lines can pick an item, which fills the
description, unit, price, VAT category, item type and HS code. Goods can track stock: issued
invoices take units out at weighted average cost and post cost of goods sold to the ledger.

Code: `backend/src/items.rs`, migration `0006_items.sql`, UI `web/src/routes/c/[cid]/items`,
`web/src/lib/components/Item*.svelte`, picker in `InvoiceEditor.svelte`.

## Data and encryption

| Table | Plaintext | Encrypted (`data`, company key, AAD `table:id`) |
| ----- | --------- | ----------------------------------------------- |
| `items` | id, company, timestamps | name, description, SKU, type, unit, price, currency, VAT category, exemption reason, HS code, cost, stock flags, archived, category, barcode |
| `stock_movements` | id, company, item id, timestamp | kind, date, quantity, unit cost, linked expense, reason |

Both columns are re-encrypted on key rotation (`items::ROTATED`). Items are archived, never
deleted, so past invoices and stock history stay explainable.

Invoice lines gained an optional `item_id`. Free-text lines keep working; an unknown or
untracked `item_id` is ignored by inventory.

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
| GET | `/stock` | – | `{ items, low_stock, total_value }` for stock-tracked items |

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
  reorder_level?: string;
  archived: boolean;
  category?: string;            // ≤ 60, groups items into tiles at the point of sale
  barcode?: string;             // ≤ 64 printable characters: EAN/UPC or a shop code (POS scanning)
};
type Item = ItemData & { id; created_at; updated_at;
  stock: { on_hand: string; average: string; value: string; low: boolean } | null };
type MovementData = { kind: 'opening' | 'receipt' | 'adjustment'; date: 'YYYY-MM-DD'; quantity: string;
  unit_cost?: string;           // AED, required for opening and receipts
  expense_id?: string;          // receipts: the purchase it came with
  reason?: string };            // required for adjustments
type Movement = { date; kind: 'opening' | 'receipt' | 'adjustment' | 'return' | 'sale'; quantity /* signed */;
  unit_cost; value /* signed AED change of stock */; on_hand; average; source_id; reference };
```

`409 stock_not_tracked` when recording a movement for an item without stock tracking.

## Valuation

Weighted moving average, in AED, per item:

- Stored movements: opening stock and receipts (in, at their unit cost) and adjustments (signed,
  at the current average).
- Derived movements: every **issued** invoice line with the item takes units out on the issue
  date; credit notes bring them back. Drafts never move stock.
- Same-day order: opening, receipts, adjustments, returns, sales.
- Selling or writing off the last units clears the value exactly, so no cents linger.
- Before the first receipt, sales are valued at the catalogue `cost` (zero when absent).
- Negative stock is allowed (invoices can precede receipts); the next receipt resets the average.

## Ledger postings (`items::postings`)

| Event | Debit | Credit |
| ----- | ----- | ------ |
| Opening stock | 1200 Inventory | 3100 Retained earnings |
| Receipt linked to an expense (booked to cost of sales) | 1200 Inventory | 5000 Cost of sales |
| Receipt without an expense | 1200 Inventory | 2000 Payables |
| Sale (one posting per invoice and item) | 5000 Cost of sales | 1200 Inventory |
| Credit note return | 1200 Inventory | 5000 Cost of sales |
| Adjustment up / down | 1200 / 5100 Stock adjustments | 5100 / 1200 |

Every posting balances; the 1200 balance equals the stock valuation (unit-tested).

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
| `record_stock_receipt` | write | accountant |
| `adjust_stock` | write | accountant |

Items can be referred to by id, exact name or SKU. Action cards link to `/c/:cid/items?open=:id`.

The [point of sale](POS.md) sells catalogue items: its sales and refunds are invoices and credit notes,
so they move stock and cost of sales exactly as above.

## Limits

- Stock is valued in AED only; receipts in foreign currency must be converted by the user.
- No per-warehouse locations, batches or serial numbers.
- Stock does not post from purchase lines automatically: record a receipt and link the expense.
