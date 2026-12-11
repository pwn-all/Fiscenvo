# Point of sale

A till for shops and counters. It runs full screen in the browser or the installed app on a tablet, a phone
or a desktop with a barcode scanner. Every sale is an ordinary invoice that the invoice engine numbers and
issues, with its payments already recorded. Every refund is a credit note against the sale. So the ledger,
the VAT return, stock and cost of sales come from these documents through the same code as any other
invoice; the point of sale keeps no separate accounts.

Code: `backend/src/pos.rs`, migration `0056_pos.sql`. UI: `web/src/routes/c/[cid]/pos` (the till) and
`pos/sessions` (sessions and settings), `web/src/lib/pos.ts`, `PosReceipt.svelte`, `BarcodeScanner.svelte`.

> Not tax advice. The rules below were checked against the FTA's consolidated texts of Federal Decree-Law
> 8/2017 and Cabinet Decision 52/2017 on 11 December 2026.

## How it works for the user

1. **Open the register.** Count the float in the drawer and give the register a name (optional).
2. **Ring up items.** Tap a tile, choose a category, type a search, or scan. A keyboard-wedge scanner works
   anywhere on the screen. The camera button reads barcodes with the browser's own `BarcodeDetector` (no
   extra library). Where the browser has no detector or the camera is refused, the code is typed. Codes match
   an item's **barcode**, then its **SKU**.
3. **Adjust.** Change quantities with − / + or type them (decimals for weighed goods). Add a line discount
   or an order discount (both in percent, within your limit). Choose a customer instead of the walk-in
   customer.
4. **Take payment.** Enter cash received, a card amount, or both (split). The screen shows what is still
   due or the change. Card is recorded as card; there is no payment terminal integration.
5. **Print the receipt** (80 mm, English and Arabic) or start the next sale.
6. **Refund** from a receipt number or from the session's recent receipts. Choose quantities per line and
   pay back in cash or by card. This issues a credit note and a refund receipt.
7. **Cash in / out** for change from the safe or a bank deposit.
8. **Close the register** with the counted cash. The difference is booked and the session's Z report is
   kept as a PDF. **Sessions and settings** lists every session with its X/Z report.

## Roles: a cashier role (decision)

A new **cashier** role sits between viewer and accountant (`viewer < cashier < accountant < admin < owner`).
A cashier can read everything a viewer can and can use the point of sale. Nothing else: no invoices,
customers, payments or settings. Using the accountant role for shop staff would have let them edit the
books. Owners and admins invite cashiers from **Team**; admins can invite and revoke them.

The point of sale builds each document itself from catalogue prices and its own limits. It then runs the
invoice engine at accountant level for that one document. Audit entries still name the member.

| Who | Sell | Discount | Refund | Close another member's session | Settings |
| --- | :--: | -------- | :----: | :----------------------------: | :------: |
| cashier | ✓ | up to the POS limit (default 0%) | only when the setting allows | | |
| accountant | ✓ | up to 100% | ✓ | ✓ | |
| admin, owner | ✓ | up to 100% | ✓ | ✓ | ✓ |

The limit applies to the **combined discount of each line**. Line and order discounts compound:
`100 − (100 − line)(100 − order) / 100`, rounded to 2 decimals. The server checks every line
(`422 lines.N.discount_percent: discount_limit`).

## Money and tax

- **Prices on screen include VAT.** In the UAE, advertised prices of taxable supplies must include the tax
  (Decree-Law Art. 38; Executive Regulation Art. 27(1)). Catalogue prices are stored excluding VAT, as on
  invoices. The shelf price is what one unit costs once the engine adds VAT.
- **Totals are the invoice's.** The cart is computed with the same algorithm as the server (`calc.ts`
  mirrors `calc.rs`): line net rounded per line, VAT per category on the category's total, half away from
  zero. So the screen, the receipt and the books always agree. A line's amount "incl. VAT" is its net plus
  its own VAT. The legal figures are the totals and the VAT per rate.
- **Discounts** reduce the value of the supply (Decree-Law Art. 39). The engine has no document-level
  allowance, so an order discount is applied to each line.
- **Walk-in customer (default).** An individual with no TRN, TIN or Peppol endpoint, at the shop's
  address, created on first use. A sale to it is a **simplified tax invoice** (Executive Regulation
  Art. 59(2), see [E-INVOICING.md](E-INVOICING.md#sales-to-consumers-b2c)). It is not an e-invoice and is
  never sent to the ASP.
- **A chosen customer.** A business buyer, or an individual with a TRN, gets a full **tax invoice**, which
  is an e-invoice. The usual buyer checks apply (`422 customer.*`). Submit it to the ASP from the invoice
  page, like any other invoice.
- **Numbering (decision).** POS receipts use **their own gapless series** (prefix in settings, default
  `POS-`, counter `companies.pos_seq`). The engine allows this: the number is assigned in the same
  transaction as the issue. The law asks for a sequential or unique number that identifies the invoice
  "in any sequence of invoices" (Executive Regulation Art. 59(1)(d)). A shop may therefore keep the till
  separate from office invoicing. The prefix must differ from the invoice and credit note prefixes. Refunds
  are tax credit notes in the ordinary credit note series.
- **Dates.** Issue date and due date are the day of sale (Gulf time). A sale cannot be issued into a VAT
  period that has already been filed.
- **Tenders.** Cash is payment means `10` and posts to **1000 Cash**. Card is `48` and posts to **1010
  Bank**. A card can never be charged more than is due. Cash beyond the total is change: it is not a payment
  and stays in the till record. A refund is paid back from the cash drawer or to the card.
- **Refunds** are credit notes for the returned quantities, at the sale's prices and discounts. Reason
  `DL8.61.1.D` means goods returned (Decree-Law Art. 61(1)). A returned quantity can never exceed what was
  sold less earlier refunds. This is checked under a lock on the sale. Stock comes back and cost of sales
  reverses, as with any credit note ([ITEMS.md](ITEMS.md)).

## Register sessions

- Each member has at most one open session (`409 session_open`). Sessions are numbered `Z-00001`, `Z-00002`
  and so on per company.
- **Cash in / out** moves cash between the drawer and places the books already count as 1000 Cash (the
  safe), or toward a deposit that the bank side records. So it **posts nothing**. It only changes the
  expected cash. Every move needs a reason.
- **Expected cash** is float + cash in − cash out + cash taken on sales − cash refunded.
- **Closing** records the counted cash. The figures are frozen in the session, so its Z report never
  changes. The difference (counted − expected) posts on the closing day (Gulf time) to **7350 Cash over and
  short**:
  - short: debit 7350, credit 1000;
  - over: debit 1000, credit 7350.

  The posting is derived from the closed session, like stock and payroll postings
  (`registry::module_postings`, source `pos_session`, reference `Z-00001`).
- Closing locks the session. Any sale that is still being issued in that session is dropped (the sale
  fails), so every document lands in exactly one session's figures.
- The **X report** (session open) and the **Z report** (session closed) are A4 PDFs in English and Arabic.
  They show counts and amounts of sales and refunds, net sales, discounts, totals by tender, taxable
  amount and VAT per rate net of refunds, and the drawer (float, cash in, cash out, expected, counted,
  over/short).

## Receipt

The receipt is printable HTML on an 80 mm page, printed through the system print dialog (thermal printers
included). It contains the words **Simplified Tax Invoice / فاتورة ضريبية مبسطة** (consumer), **Tax
Invoice** (business buyer) or **Tax Credit Note** (refund). It also shows:

- the supplier's name, address and TRN, the number, and the date and time of issue;
- each item with its quantity, unit price, discount and VAT rate;
- the total excluding VAT, the VAT per rate, and the total in AED;
- the tenders and change.

These cover Executive Regulation Art. 59(2) for a simplified tax invoice. A business buyer's receipt adds
the buyer's name, address and TRN (Art. 59(1)). A refund receipt adds the original number and date and the
reason. The A4 PDF of the same document stays available from the invoice page.

## Data and encryption

| Table | Plaintext | Encrypted (company key, AAD `table:id`) |
| ----- | --------- | --------------------------------------- |
| `pos_settings` | company id, timestamp | prefix, cashier discount limit, cashier refunds, walk-in customer id |
| `pos_sessions` | id, company, cashier (user id), number, status, opened/closed times | register name, float, cash moves, counted cash, note, frozen report |
| `pos_sales` | invoice id, company, session id, refunded sale id, time | tenders, change, returned lines |

All three are re-encrypted on key rotation (`pos::ROTATED`). The documents themselves are invoices. Items
gained `category` and `barcode`, both encrypted ([ITEMS.md](ITEMS.md)). The audit log records only
identifiers: `pos.session_opened`, `pos.cash_moved` (with `kind`), `pos.session_closed`, `pos.sale`,
`pos.refund`, `pos.settings_updated`, plus the engine's `invoice.issued` and `customer.created`. Webhooks fire
as for any invoice (`invoice.issued`, `credit_note.issued`, `payment.recorded`, `invoice.paid`).

The camera is allowed for the app's own origin only (`Permissions-Policy: camera=(self)`). Frames are read
in the browser and never uploaded.

## API

All routes are under `/api/companies/:cid`. Reading needs any role. Through an API token, every POS `POST`
needs the `full` scope (it issues documents or moves the cash drawer), as does `PUT /pos/settings`
([INTEGRATIONS.md](INTEGRATIONS.md)).

| Method | Path | Role | Body | Returns |
| ------ | ---- | ---- | ---- | ------- |
| GET | `/pos` | any | – | `PosState`: settings, this member's limits and open session (with running X figures) |
| PUT | `/pos/settings` | admin | `{ prefix, cashier_max_discount, cashier_refunds }` | `PosState` without `session`; `422 prefix: invalid \| taken` |
| GET | `/pos/sessions` | any | – | `SessionSummary[]`, newest first (200) |
| POST | `/pos/sessions` | cashier | `{ float, register? }` | `201 Session`; `409 session_open` |
| GET | `/pos/sessions/:id` | any | – | `Session` |
| POST | `/pos/sessions/:id/cash` | its cashier, accountant+ | `{ kind: "in" \| "out", amount, reason }` | `Session`; `409 session_closed` |
| POST | `/pos/sessions/:id/close` | its cashier, accountant+ | `{ counted, note? }` | `Session` with the frozen `report` |
| GET | `/pos/sessions/:id/report` | any | – | `application/pdf`: X report while open, Z report once closed |
| POST | `/pos/sales` | cashier | `SaleIn` | `201 Receipt`; `409 no_open_session` |
| GET | `/pos/sales/:id` | any | – | `Receipt` (`:id` is the invoice or credit note id) |
| POST | `/pos/sales/:id/refund` | cashier if allowed, accountant+ | `RefundIn` | `201 Receipt` of the credit note; `409 not_refundable` for anything but an issued POS sale |

```ts
type SaleIn = {
  customer_id?: string;   // default: the walk-in customer
  lines: { item_id: string; quantity: string; discount_percent?: string }[];  // 1–200; AED catalogue items, not archived
  payments: { method: 'cash' | 'card'; amount: string }[];                    // what the customer hands over
  notes?: string;
};
type RefundIn = { lines: { line: number; quantity: string }[]; method: 'cash' | 'card'; reason?: string };
type Receipt = {
  document: Invoice & { seller: CompanyProfile };   // the issued document, seller as issued
  session_id: string; refund_of: string | null;
  tenders: { method: 'cash' | 'card'; amount: string }[];  // as applied: card as given, cash net of change
  change: string;
  returned: string[];                               // quantity already returned, per line of a sale
  refunds: { id: string; number: string }[];
};
type Report = { sales: number; refunds: number; gross_sales: string; refunded: string; net_sales: string; discounts: string;
  tenders: { method: 'cash' | 'card'; sales: string; refunds: string }[];
  vat: { category: string; rate: string | null; taxable: string; tax: string }[];
  float: string; cash_in: string; cash_out: string; expected_cash: string; counted: string | null; difference: string | null };
type Session = { id: string; number: number; status: 'open' | 'closed'; user_id: string | null; cashier: string; register: string | null;
  float: string; moves: { kind: 'in' | 'out'; amount: string; reason: string; at: string }[]; note: string | null;
  opened_at: string; closed_at: string | null; report: Report;
  documents: { id: string; kind: 'invoice' | 'credit_note'; number: string; total: string; issued_at: string; tenders: Tender[] }[] };
```

Sale errors besides the invoice's own (`422 lines.N.*`, `customer.*`):

- `lines.N.item_id: invalid`: unknown, archived or non-AED item;
- `lines.N.discount_percent: discount_limit`;
- `payments: insufficient`: less than the total;
- `payments: out_of_range`: card above the total;
- `payments.N.method: invalid`.

## Limits

- Sales are in AED only. Prices always come from the catalogue: there is no open-price line.
- The invoice rules apply to every line. Goods need an HS code. Exempt items need an exemption code, which
  catalogue items do not carry, so exempt items cannot be sold at the till.
- No payment terminal, cash drawer kick or ESC/POS printing. The receipt prints through the system print
  dialog. There are no offline sales: the till needs the server for each sale.
- A business buyer's e-invoice is not submitted to the ASP automatically. Submit it from the invoice page.
- No assistant or MCP tools for the till yet. Over/short shows in the ledger tools (account 7350).
- Shortcut: two first sessions opened at the same instant may each create a walk-in customer. One is used
  and the other is harmless.
