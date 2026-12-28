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

1. **Open the register.** Count the float in the drawer and give the register a name (optional), or pick
   one of the registers an admin set up. The till header shows the register and the stock location it
   sells from.
2. **Ring up items.** Tap a tile, choose a category, type a search, or scan. A keyboard-wedge scanner works
   anywhere on the screen. The camera button reads barcodes with the browser's own `BarcodeDetector` (no
   extra library). Where the browser has no detector or the camera is refused, the code is typed. Codes match
   an item's **barcode**, then its **SKU**; a code that is neither goes to `GET /pos/scan?code=`, which also
   reads GS1 DataMatrix codes (GTIN, batch, expiry, serial) and batch or serial numbers, and adds the item with
   that batch or serial. A serial-tracked item asks for its serial; batches not scanned are taken first expiry
   first out ([ITEMS.md](ITEMS.md#batches-serials-and-bins)). Sale lines carry `lots`; a refund line can say
   which serials or batches come back (`lots`, default: the first ones sold on that line).
3. **Adjust.** Change quantities with − / + or type them (decimals for weighed goods). Add a line discount
   or an order discount (both in percent, within your limit). Choose a customer instead of the walk-in
   customer.
4. **Take payment.** Enter cash received, a card amount, or both (split). The screen shows what is still
   due or the change. With a terminal plugin the card amount goes to the terminal and only its approval is
   recorded ([Card terminals](#card-terminals)); without one the card is recorded by hand. Amounts may be typed
   with a decimal point or a decimal comma ([Amounts](#amounts)).
5. **Print the receipt** (80 mm, English and Arabic) or start the next sale.
6. **Refund** from a receipt number or from the session's recent receipts. Choose quantities per line and
   pay back in cash or by card. Each line says how much is left to return, and its field stops there. The lookup and the refund amount show the original receipt currency.
   This issues a credit note and a refund receipt.
7. **Cash in / out** for change from the safe or a bank deposit.
8. **Close the register** with the counted cash. The difference is booked and the session's Z report is
   kept as a PDF. **Sessions and settings** lists every session with its X/Z report.

## Roles: a cashier role (decision)

A new **cashier** role sits below viewer (`employee < cashier < viewer < accountant < admin < owner`; the
employee role of [EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md) only submits its own expense claims). A cashier sees
**no books**: `CompanyCtx` closes every company route to it except the app shell (`GET /api/companies/:cid`,
its logo) and `/pos/*` (`pos::cashier_route`), so every existing read and `require(Role::Viewer)` excludes
it. At the till it gets exactly what selling needs:

- the till catalogue (`GET /pos/items`): name, description, SKU, barcode, category, price, VAT category and
  quantity on hand; never cost, average or stock value;
- a customer search for sales to a named buyer (`GET /pos/customers?q=`, at least two characters, at most
  20 results): id, name, TRN and whether the buyer is a consumer; no contact details or balances;
- its own register sessions and their receipts (to print again), X/Z reports of its own sessions;
- any POS sale by number (`GET /pos/sales?number=`) only when it may refund.

It gets no API tokens or AI connectors, no assistant, no management packs and no practice-view figures. The
app sends a cashier straight to the till and shows no other navigation. A viewer reads the books but cannot
sell. Using the accountant role for shop staff would have let them edit the books. Owners and admins invite
cashiers from **Team**; admins can invite and revoke them.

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
- **Checkout prices.** Before taking payment online, the till sends the selected customer, currency,
  quantities, lots and discounts to `POST /pos/sales` with `preview: true` and a `client_id`. It shows the
  priced total including quantity breaks, and sends the returned `quote` with that sale. The quote holds
  the prices, VAT and exchange rate for that cart on that Gulf calendar day, even if a price list changes
  during a terminal payment. A different cart must be priced again. Without the network the till works
  out the same prices from its own copy: the price list of its register with its quantity breaks and dates, else the
  catalogue.
- **Tax-free tags.** A retailer in the Tax Refunds for Tourists Scheme enters the tourist's tag when the sale is
  paid (`tax_free_tag` on `POST /pos/sales`): at least AED 250 of standard-rated goods excluding VAT, items outside
  the scheme left out ([TAX-FILING.md](TAX-FILING.md#tax-free-tags)). The till checks this before payment, and clears
  the tag with the cart.
- **Discounts** reduce the value of the supply (Decree-Law Art. 39). The till applies an order discount to each line.
- **Walk-in customer (default).** An individual with no TRN, TIN or Peppol endpoint, at the shop's
  address, created on first use. A taxable sale to it is a **simplified tax invoice** (Executive Regulation
  Art. 59(2), see [E-INVOICING.md](E-INVOICING.md#sales-to-consumers-b2c)). It is not an e-invoice and is
  never sent to the ASP.
- **Commercial receipts.** Sales consisting only of exempt or out-of-scope items, including those by
  nonregistered sellers, print as **Invoice**. Their refunds print as **Credit Note**. This applies to
  the till, offline sales and thermal printing (VAT Decree-Law Arts. 65 and 70, Executive Regulation Arts. 59 and 60).
- **A chosen customer.** On a taxable sale a business buyer, or an individual with a TRN, gets a full **tax invoice**, which
  is an e-invoice. The usual buyer checks apply (`422 customer.*`). Submit it to the ASP from the invoice
  page, like any other invoice.
- **Numbering (decision): a series per register.** Each register session numbers its receipts in its own
  series, fixed when it opens: the prefix from the settings (default `POS-`), the session number and a
  4-digit counter, e.g. `POS-12-0001`, `POS-12-0002`. The law asks for a sequential or unique number that
  identifies the invoice "in any sequence of invoices" (Executive Regulation Art. 59(1)(d)), so a shop may
  keep several sequences. A series of its own per register is what lets a till keep numbering **without the
  network** (below) and still have no gaps: a block of numbers reserved from one shared counter would leave
  the unused rest of a block as a gap when the register closes. The number is taken under a lock on the
  session and the engine issues the document with it (`invoices::issue_in_series`); a sale that then fails
  gives its number back, and in the rare case a later number was taken meanwhile, the number is listed as
  void in the Z report, so the gap is explained. Refunds are tax credit notes in the ordinary credit note
  series (they need the network). The prefix must differ from the invoice and credit note prefixes.
  (`companies.pos_seq` from migration 0056 is no longer used.)
- **Goods without an HS code (decision).** PINT AE asks every goods line of an e-invoice for its customs
  tariff (HS) code (ibr-184/186-ae). A consumer's simplified tax invoice is not an e-invoice: it needs a
  description of the goods (Executive Regulation Art. 59(2)), not an HS code. So the invoice engine asks for
  the HS code when it issues a document **to a business** from the company's go-live on (`pint_ae::check_issue`,
  [E-INVOICING.md](E-INVOICING.md#before-the-go-live)), not when it is saved, and the
  till sells goods without one to walk-in customers. A sale to a business buyer then needs it
  (`422 lines.N.hs_code`).
- **Exempt items** carry their exemption reason in the catalogue (`exemption_code`, Decree-Law Art. 46:
  `DL8.46.1` financial services, `.2` residential property, `.3` bare land, `.4` local passenger
  transport), which the till copies to the line, so exempt items sell like any other.
- **Dates.** Issue date and due date are the day of sale (Gulf time). A sale cannot be issued into a VAT
  period that has already been filed.
- **Tenders.** Cash is payment means `10` and posts to **1000 Cash**. Card is `48` and posts to **1010
  Bank**. A card can never be charged more than is due. Cash beyond the total is change: it is not a payment
  and stays in the till record. A refund can go back in cash, to the card or as loyalty points.
- **Refunds** are credit notes for the returned quantities, at the sale's prices and discounts. Reason
  `DL8.61.1.D` means goods returned (Decree-Law Art. 61(1)). A returned quantity can never exceed what was
  sold less earlier refunds. This is checked under a lock on the sale. Stock comes back and cost of sales
  reverses, as with any credit note ([ITEMS.md](ITEMS.md)).
- **Discounts come back with the goods.** A refund takes back the share of each line's discount its goods carried, apart
  from rounding: once everything is returned, in any number of parts, the session's discounts of the sale are zero (AED
  101 off two units comes back as 50.50 twice). Goods given free (a 100% discount) come back for nothing, before or
  after what was paid for.
- **Refunds add up to the sale (rounding).** VAT is worked out per document and category, so returning a
  sale's units one by one would round each time: two units of AED 0.10 sold for 0.21 (0.20 + 0.01 VAT) would
  pay back 0.11 twice. So, per VAT category, a refund that returns the rest of the category takes exactly the
  net that is left, and with it the VAT that is left; a partial refund moves its net by a few fils at most,
  toward less, so that what is left still carries the VAT that is left (here 0.09, then 0.12). The fils go on
  the category's line with the largest net, stated as its net unit price. When a four-decimal unit price
  cannot express that amount, or the line was sold at a discount (which it keeps), the receipt shows a separate rounding charge or allowance in the same VAT
  category. If no split can preserve both the sale's net and its rounded VAT, the till stops before payment
  (`422 lines: refund_together`). For example, AED 0.10 at 5% carries one fil of VAT, but two credits of
  AED 0.05 would carry none (VAT Executive Regulation Art. 61). Return the remaining items in that VAT
  category together. The till asks for the amount first
  (`preview: true` in `RefundIn`) and pays back exactly that, by hand or on a terminal: the refund button waits for the
  answer for the quantities chosen, and offers to ask again when none came. A preview has no side
  effects: it ignores `client_id`, never replays or issues an interrupted refund, and keeps nothing.

## Register sessions

- Each member has at most one open session (`409 session_open`). Sessions are numbered `Z-00001`, `Z-00002`
  and so on per company.
- **Registers and stock locations.** An admin lists the shop's registers in the POS settings, each with the
  active stock location it sells from ([ITEMS.md](ITEMS.md) "Locations"; none: the default location). Once
  there are registers, a session opens on one of them (`422 register: required | invalid`); without any,
  the register name is free text. The location is fixed when the session opens (`inventory::location_for`:
  the register's, else the member's default, else the company's), and every sale of the session, offline
  ones included, takes stock from there. A refund puts the goods back where the sale took them from
  (`invoices::note_input`), whichever register refunds it; once that location is archived, at the refunding
  register's. Excise rules follow the location as for any
  invoice: a register in a designated zone releases the goods it sells and needs their tax stamps
  ([EXCISE.md](EXCISE.md)).
- **Cash in / out** moves cash between the drawer and places the books already count as 1000 Cash (the
  safe), or toward a deposit that the bank side records. So it **posts nothing**. It only changes the
  expected cash. Every move needs a reason.
- **Expected cash** is float + cash in − cash out + cash taken on sales (net of change) − cash refunded, per
  currency: the drawer has one AED compartment and one for each other currency it took (the float and cash
  in/out are AED). Closing asks for the count of each (`422 counted_foreign.USD: required`).
- **Closing** records the counted cash. The figures are frozen in the session, so its Z report never
  changes. The difference (counted − expected, each currency valued at its rate) posts on the closing day
  (Gulf time) to **7350 Cash over and short**:
  - short: debit 7350, credit 1000;
  - over: debit 1000, credit 7350.

  The posting is derived from the closed session, like stock and payroll postings
  (`registry::module_postings`, source `pos_session`, reference `Z-00001`).
- Closing locks the session. Any sale that is still being issued in that session is dropped (the sale
  fails), so every document lands in exactly one session's figures.
- The **X report** (session open) and the **Z report** (session closed) are A4 PDFs in English and Arabic.
  They show counts and amounts of sales and refunds, net sales and discounts (AED), sales per receipt
  currency, totals by tender and currency, taxable amount and VAT per rate in AED net of refunds, each
  drawer (float, cash in, cash out, cash from sales, refunds, expected, counted, over/short), the over/short
  posted, the offline sales (and how many arrived with differences) and any void numbers.

## Amounts

Every amount, quantity and percentage field of the app reads what people type and paste the same way
(`web/src/lib/calc.ts` `decimalInput`), and so do the spreadsheet imports read in the browser. After leaving the field
the value is shown as it was understood.

- Arabic and Persian digits count as Latin ones, `٫` as the decimal point and `٬` as a comma.
- With a point and a comma the last one starts the decimals: `1,500.50` and `1.500,50` are 1500.50.
- Thousands are grouped by point, comma or space, in threes (`1,234,567`, `1 500,50`) or the Indian way (`12,34,567`).
- One comma that cannot group thousands starts the decimals: `10,5` is 10.5, `1500,50` is 1500.50, `0,500` is 0.5.
- `1,500` is 1500, except in Russian and Spanish, where the app itself prints a decimal comma: there it could be 1500 or
  1.5, so it is refused with a message that says how to write both.
- One point alone is the decimal point: `1.500` is 1.5. Several group thousands. In Russian and Spanish one point with
  exactly three digits after one to three (`15.000`; not `0.500`) could mean either too, and is refused the same way when a
  person typed it or a file brought it. A value the app put into the field and nobody changed is never refused, nor is a
  number cell of an XLSX file.
- Anything else (`1 5`, `1500,500`) stays as typed and is refused.

## Other currencies

The admin lists the currencies the till takes in the settings, each with its rate (AED per unit) and the
day it was published. UAE law fixes the rate: amounts in another currency are converted to AED at the
**Central Bank of the UAE's rate on the date of supply** (Decree-Law Art. 69), the rate as published, with
its decimals (FTA public clarification VATP004; the previous day's rate until the day's is out). **Use
today's Central Bank rates** in the settings fills every currency's rate and publication day from the Central
Bank's own publication ([FX-RATES.md](FX-RATES.md)); the admin saves them each day (or types a rate). A sale
in a currency, or foreign cash on an AED sale, is refused once the rate is older than the day before the
sale (`409 rate_outdated`). The rates replaced are
kept (the last 100), so a sale is priced at the rate of **its own day**: an offline sale sent the next day
takes the rate entered for the day it was made, not the one entered since. The till sends the rates it used (`rates`).
Online, a rate that is not the one booked refuses the sale before it is made (`409 quote_changed`). A sale made without
the network keeps the rate its receipt was printed with, for the change given on foreign cash and for a receipt in that
currency, so the drawer agrees with the books; the difference to the day's rate is listed with the sale's other
differences. Only a rate the till can have had is kept (entered since the last one before the session opened, and dated
the sale's day or earlier; for a receipt in that currency, the sale's day or the day before): any other is replaced by the
day's. The chosen currency always sells at the rate the settings have now: a new one reprices the cart.

- **A sale in another currency** is an invoice in that currency at that rate, as the engine already allows
  (`currency`, `exchange_rate`). AED catalogue prices are converted to 4 decimals (`40 / 3.6725 = 10.8918`);
  items priced in that currency keep their price; others cannot be sold in it. VAT is computed in the
  currency and **shown in AED with the rate** on the receipt and the invoice (Executive Regulation Art. 59(1)
  asks for the tax in AED; PINT AE carries `TaxCurrencyCode AED`). Its tenders and change are in that
  currency.
- **Foreign cash on an AED sale**: the customer pays (part of) an AED receipt in, say, dollars. The cash is
  valued at the configured rate to the fils (`USD 50 × 3.6725 = AED 183.63`), change is given in AED, the
  payment on the invoice is the AED amount (its reference notes `USD 50.00 at 3.6725`), and the dollars go to
  the drawer's USD compartment. Only cash; a card is charged in the receipt's currency. The change always
  leaves the AED compartment, also when a card paid the whole sale and the dollars were only exchanged.
- A drawer compartment exists for a currency only once cash in it passed through the drawer: a sale in
  dollars paid by card only leaves nothing to count in dollars at closing.
- The Z report shows sales per receipt currency and takings per tender and currency; VAT totals are in AED.
  The books hold foreign cash at the AED value of the day it was taken; a later exchange difference when it
  is banked is not computed (see Limits).

## Offline sales

The till keeps selling when the network drops: to walk-in customers, for cash (AED or foreign) or a card
recorded manually. A card terminal, a business buyer, refunds and closing need the network. It opens
offline only in a browser still signed in: signing out drops the device key and the till's start-up copy,
so nobody sells offline on a signed-out device (sales still queued stay sealed for the next sign-in).
Offline checkout waits for the IndexedDB transaction to complete and requests strict durability on
writes. This asks the browser to flush the data to storage first. Without IndexedDB the till must
receive a server receipt before showing a completed sale. Clearing browser data can still erase unsent
sales. Sync the register before clearing any data.

- **Numbers.** The register's series makes this possible: the till knows its next number (`next_receipt`
  in the session) and keeps numbering in order. A register session belongs to the device that opened it
  (a random id the till keeps; a sale from any other device, or one that does not say which it is, gets
  `409 other_device`), so two tills never use the same number. Every sale reserves its number on the device before sending or printing.
  Online requests include `receipt_seq`, checked against the same series. The number and
  the encrypted sale are written in one IndexedDB transaction (a counter per session, never behind the
  server's next number): a number is never taken without its sale (a closed browser, a full disk), two tabs
  never take the same one, a dropped sale's number is never taken again, and a queued sale is never replaced.
  A write counts only once its transaction has committed, so a receipt is printed only for a sale that is
  stored. Two tabs opening a session at once use the same key and device id (created if absent, in one
  transaction). A lost reply can be retried from that reservation. A definite refusal releases an
  unprinted number only if no later sale has taken a number. Otherwise the earlier number waits for
  the manager to void it, and the later receipt keeps its number.
- **The same limits as online**, before any money is taken, since a receipt the server refuses would hold up every later
  one: quantities of at most 4 decimals, 200 lines, a rate published on the day or the day before, the tax-free tag's
  scheme and minimum, and AED 55,000 of cash from nobody named where the company's AML profile looks at cash
  ([COMPLIANCE.md](COMPLIANCE.md)).
- **Prices of this register only.** The till sells from the catalogue it read for the open session, and shows no item before it is there. When it could not be
  read as the register opened, there is nothing to sell until the network is back; the till asks again by itself.
- **Always a price.** A quantity can reach a price of the price list in another currency than the sale's. The line then says
  that the item has no price in the sale's currency, and the sale cannot be paid until the quantity changes.
- **Stock.** The number on a tile is the server's stock less the sales waiting on the device, also after a reload; once
  they are sent the till reads the stock again.
- **Another session starts empty**: closing the register clears the cart, its price, customer and tag.
- **The sale** is priced from the till's copy of the catalogue, computed as the engine will compute it,
  printed at once with its number and time, and queued. The till's copy of the session, catalogue and
  company and the queue are kept in IndexedDB, **encrypted** (below).
- **Sending.** When the network is back (and every 30 seconds while something waits) the till sends the
  queue in number order to `POST /pos/sales` with `offline: { seq, sold_at }` and the unit prices,
  VAT categories and exemption codes on the receipt.
  The server accepts a number only if it is exactly the register's next (`409 out_of_order`; `409
  number_taken` for one already used or void), so the series stays gapless. Every sale carries the till's
  own id for it (`client_id`, required offline), from which the server derives its document id: the same
  sale sent again (a lost answer, two tabs syncing at once) answers with its receipt, while another sale
  under a used number is refused (`409 number_taken`; `409 sale_conflict` for the same sale under another
  number), so it is never taken for synced. New sales wait until the queue is through. The invoice is issued then, dated the day of the sale (Gulf time): stock, the
  ledger and the VAT return follow from it as from any sale.
- **VAT registration.** A cart with VAT is refused on a day outside the company's VAT registration before any money is
  taken, offline too (the till keeps the registration's days), and again by the server (`422 lines.N.tax_category:
  requires_vat_registration`).
- **Conflicts.** The receipt the customer holds is a legal document, so an offline sale is recorded at the
  price and VAT treatment the till charged. The server checks the VAT category and exemption code against
  the item and its revisions since opening. An older receipt without a classification stops for resolution
  if that treatment has changed. A change of price or classification, or archiving the item, is reported. Each
  difference is kept on the sale (`conflicts`), shown in the sync log and counted in the Z report for the
  manager. Discount limits still apply, to the price too: the offline flag is the till's word, so a cashier's
  offline price must be within the discount limit of a price the item had since the session opened (the
  till copies the catalogue when it opens the session; item revisions keep the earlier prices, each also priced at
  the sale's price list for its quantity and day; an item now priced in a currency the till has no rate of counts at its
  earlier prices) and of an
  item that was not archived before then (`422 lines.N.unit_price: discount_limit`). A sale the server refuses (the session was closed elsewhere, a VAT
  period was filed, …) stops the queue, since later numbers depend on it; it is shown in the sync log and an
  accountant, admin or owner may drop it (it stays in the log). Dropping first voids its number on the
  server (`POST /pos/sessions/:id/void`, the register's next number only, listed in the Z report), so the
  sales numbered after it still go through. The drop applies only to the refused sale the manager saw.
  A different sale that later took the same unprinted number stays queued.
  The register cannot close while sales wait in any tab: closing
  checks the device's queue and marks the register closing in the same transaction, and no tab queues a
  sale until the close is refused. If the reply is lost, retry the close online. After a tab disappears
  during closing, another tab can retry the close after two minutes. Neither a lost reply nor a
  timeout reopens the register for sales. Once the server
  has closed the register the mark becomes permanent (it survives the shredding of the session's records), so
  a stale close attempt cannot clear it. A tab still open on the register, or opened later, queues and
  prints nothing more for it.
- A [full backup](BACKUP.md) that sees a register draft stops with `pos_pending`. Complete or
  retry the sale or refund on that register, keeping the same `client_id`, then export again.
- **A sale interrupted after it took its number** (the server restarted, the connection broke) keeps its
  number, its card approvals and its draft together; sent again under its `client_id` it is issued under that
  number. The till sends the original `session_id` with sales and refunds. After closing, a retry can
  retrieve its receipt from that session and cannot post it in the new session. A refund carries a
  `client_id` the same way. The till keeps these ids (and a terminal operation's)
  after any answer that does not say the request was refused (a network error, a 5xx, a gateway's or guest
  network's page, a session that ended), so
  its retry replays the same sale or refund; only a 4xx with the server's error code starts a new one, and so
  does any change to the cart (items, quantities, discounts, customer, currency): another cart is another sale.
  Card approvals taken for a cart that is cleared are listed as unused, to use or pay back. A
  refund whose recording got no sure answer is sent again exactly as it was (same `client_id`, same terminal
  approval) before anything else, also after the refund window is reopened. The receipt lookup and refund
  fields stay locked while the outcome is uncertain. Reusing the id for another receipt, quantity or
  tender returns `409 sale_conflict`. A terminal reply of `declined`, `cancelled` or `failed` ends only that card's
  attempt. Retrying creates a new operation for that card and keeps any approval on the other cards. A new preview
  of an uncertain recording would count
  against the quantities the first one may already have taken. One never sent again is dropped at closing and its number is reused (the last one) or listed as
  void. A sale that fails to issue gives its number and approvals back at once.
- **Encryption at rest and the threat model.** Everything the till keeps for offline work is AES-256-GCM
  ciphertext, each record bound to its name, under a key made for the register session in WebCrypto as
  **non-extractable**: scripts can use it but never read it; it is deleted when the session closes, which
  shreds what is left. Like the request-signing device key, the browser keeps that key in this profile. So
  the encryption keeps business data out of plain IndexedDB dumps, backups and other sites; it does not
  protect against malware running as the user or a script injected into the app, which could use the key
  while the till is open. Use device encryption and screen locks on till devices. The server repeats every
  check when a sale arrives; an offline sale cannot give a discount above the cashier's limit or skip a
  number.


The receipt is printable HTML on an 80 mm page (the system print dialog), or an image sent straight to an
ESC/POS thermal printer (see Printing receipts). It contains the words **Simplified Tax Invoice / فاتورة ضريبية مبسطة** (consumer), **Tax
Invoice** (business buyer) or **Tax Credit Note** (refund). It also shows:

- the supplier's name, address and TRN, the number, and the date and time of issue;
- each item with its quantity, unit price (up to four decimals), discount and VAT rate
- the total excluding VAT, the VAT per rate, and the total in the receipt's currency, with the VAT in AED and
  the exchange rate when it is another currency;
- the tenders (foreign cash with its rate) and change.

These cover Executive Regulation Art. 59(2) for a simplified tax invoice. A business buyer's receipt adds
the buyer's name, address and TRN (Art. 59(1)). A refund receipt adds the original number and date and the
reason. The A4 PDF of the same document stays available from the invoice page.

A sale made offline keeps the batches and serials the till named where they are still in stock when it is sent,
and leaves the rest unassigned instead of refusing it (`offline` on the document); an online sale must name
serials that are in stock.

## Card terminals

A card terminal comes from a **terminal plugin** (`provides.terminal`, permission `pos.terminal`, which only an
owner can grant; [PLUGINS.md](PLUGINS.md)), the first being [Adyen's cloud Terminal API](plugins/adyen-terminal.md).
With one installed, the payment window offers its terminals, and **Card recorded by hand** stays available
(a terminal not connected to the app, or none at all).

- **Operations.** Every charge or refund is an **operation** the till names with its own id (`operation`,
  the same on every retry). The server stores it in the register session before anything reaches the
  provider, uses the id as the provider reference, and keeps the plugin's answers to the server's own
  calls. A retry of an operation the plugin never answered is sent again under the same reference (the
  provider finds it, so it never charges or refunds twice); one it answered is polled; a final answer never
  changes. The same id for something else is `409 operation_mismatch`.
- **Sale.** The till sends the card amount to the chosen terminal (`POST /pos/terminal/sale`), polls it
  every 5 seconds (`POST /pos/terminal/status`) and can cancel it (`POST /pos/terminal/cancel`). Only an
  approved payment is recorded: the card tender names its operation (`terminal: { operation }`), and the
  server takes the approval from its own record, never from the till: approved, in the sale's currency, for
  exactly the tender's amount (`409 terminal_not_approved`), by this register session, once, also within a
  split tender (`409 terminal_used`). An approval is used under the same lock as the receipt number, and given
  back if the sale fails to issue. A partial approval (less than asked) stays the sale's card payment: the
  till charges only the balance, or the rest is taken another way. The payment keeps the provider's
  reference and the masked card, which the receipt prints.
- **Refund.** When the plugin refunds, a card refund of a sale paid on a terminal goes back to that card
  (`POST /pos/terminal/refund` with the operation, the sale and amount, at most what the card paid less the
  card refunds recorded, polled the same way); the credit note is then issued naming the operation
  (`terminal` in `RefundIn`). Until it is recorded, asking again for a refund of that sale and amount answers
  that refund (it is paid back once); another amount is `409 terminal_refund_open`. Otherwise the cashier
  refunds on the terminal by hand and the refund is recorded as a card refund. Every refund of a sale, whatever
  pays it back and at whichever register, runs under one lock of that sale, and a refund in cash, by hand or in
  points pays only what the sale has left after the card refunds a terminal approved (or has not answered yet) that
  no credit note records, at this register or any other, its own named operations apart (`409
  terminal_refund_open`: record that card refund first). The same lock covers what undoes a refund: a refund
  document that could not be issued is dropped, and its card refund counted as open again, only under it, so a
  refund being decided elsewhere never sees that card refund in neither place. A register closing over such a
  document only tries the lock (`409 conflict` while a refund of that sale is being decided: close again).
- **Approvals no sale recorded.** A card the terminal approved but no receipt recorded (the till page was
  reloaded, the sale failed, the customer left) is never silent: the session lists it
  (`report.unused_approvals`: amount, time, terminal, reference), and the till shows it on load and at
  closing with two actions. **Use for the current sale** adds it to the sale on the till as its card payment
  (when it fits; the usual single-use rule applies). **Refund to card** pays it back in full through the
  terminal (`POST /pos/terminal/refund` with `approval` and the till's operation id, asked again it answers
  the same refund); no document follows, as nothing was sold, and any member who sells may do it. While such a
  refund runs, the approval pays nothing else. Closing is refused while an approval is unrecorded, or while the
  terminal has not answered an operation (a closed session keeps no answer: **Check status** first) (`409
  unused_approvals`); an admin may close anyway with a reason (`override_reason`), which the audit log keeps
  with the operation ids (`pos.closed_with_unused_approvals`), and the Z report lists the approved ones. A card
  refund left so still counts against its sale at every register: the money may have gone back.
- **A sale paid on several cards** refunds each card its own share. The sale's receipt lists its terminal
  cards (`cards`: transaction, card, amount and what is `left` to pay back after the card refunds recorded against
  it). A terminal refund names the card (`card`: the sale card's `transaction_id`; without it, the card a refund of
  the sale is open on, else the first with something left) and is refused above what that card has left
  (`422 amount: out_of_range`), and above what the sale has left after its other refunds, approved ones not yet
  recorded included. Refunds of different cards of one sale may be open at once; one card has one open refund at a
  time (`409 terminal_refund_open` for another amount). The credit note then names every card refund
  (`terminals: [{ operation }…]`): each pays back its approved amount and the rest goes back as `method` says (cash
  from the drawer, a card by hand, or points). Refunds recorded before a refund named its card count against the
  first card. The till does this by itself: a refund to card asks each terminal card in turn for its share.
- A terminal needs the network: offline, only a card recorded by hand is taken.

## Loyalty points

Shops can run loyalty points (*POS settings → Loyalty points*: `loyalty: { earn, value, expiry_months? }`).
Points apply to AED sales and refunds only. A foreign-currency return is paid back in its own currency
by cash or card. A customer chosen at the till earns `earn` points per AED it paid otherwise than with points (whole points, rounded
down) and pays with them as a tender (`{ method: "loyalty", amount }`, AED), each point worth `value` AED. The walk-in
customer neither earns nor pays with points, nor does an offline sale (points are checked online, `422 payments:
invalid`); spending more than the customer has is `422 payments: loyalty_balance`, checked under a lock of the
customer shared with returns. A pending redemption or return reserves the points it withdraws. New points,
including a refund paid back as points, become available only when the document is issued.

- **Points on the receipt.** Sales and refunds show each tender separately on printed receipts, vouchers and
  the register report. A loyalty payment uses `method: "loyalty"` and releases the points liability. The
  invoice or credit note identifies points in `payment_means_text`. Under [PINT AE IBT-082](https://docs.peppol.eu/poac/ae/v1.0.5/pint-ae/trn-invoice/semantic-model/ibt-082/)
  that text travels in `PaymentMeansCode/@name`. The UAE list has no loyalty code, so points alone use
  `payment_means: "1"`. Mixed tenders keep the cash code (`10`) or, without cash, the card code (`54`)
  and name all the methods. Previously issued documents keep their original code.
- **Derived, never stored twice.** Points are frozen on the sale's till record (earned, redeemed, the value of a
  point then) and a customer's balance is worked out from its issued POS documents: sending the same sale again
  finds its receipt (as every sale's `client_id`), so it never earns twice. Points are used oldest first and expire
  `expiry_months` after they were earned. Each award keeps its own expiry, including no expiry.
  For older awards without stored terms, the first settings change preserves the preceding expiry
  policy. Removing or changing the policy affects only future awards. The request `GET /pos/loyalty?customer=` gives the balance and its
  worth for the till, rounded down to the fils so that a tender of it always passes. A balance opens only the POS documents written since the last one counted: what the issued
  ones hold for loyalty is kept with the company's data, sealed with the company key (`pos_loyalty`, one checkpoint
  per company), moved on by the read that counts them (the sale's own transaction when a till redeems points) and
  re-sealed by a key rotation; nothing decrypted stays in the server's memory between requests. An issued sale or
  refund never changes, so the checkpoint holds; when it is missing, unreadable or out of step with the documents (one
  gone), every document is counted again. It is left out of backups and counted again after a restore. Writing it
  never waits: not for another writer, nor for a sign-off or a filing holding the company exclusively while it reads
  the ledger (the checkpoint then moves on at the next read).
- **Refunds.** A refund takes back the points earned on the cumulative share returned, rounded to
  whole points, less earlier withdrawals. It never takes more than the sale earned less
  earlier refunds, nor more than the customer has left (points spent already stay spent). A sale to a named customer
  can be refunded **as points** (`method: "loyalty"`): the amount comes back as points at the current redemption value.
- **Books** (both bases; IFRS 15.B39-B43): points earned take their share of the sale's net price, by the selling
  prices of the goods and of the points (IFRS 15.74): `net × points value ÷ (net + points value)`. A sale of AED 100 net
  that earns points worth AED 10 defers AED 9.09. The share is frozen on the sale; sales recorded without it defer
  the points' full value. Points expected to lapse are not estimated: they become revenue when they expire. The share is a
  liability, deferred revenue in **2400** (Dr 4000 Sales / Cr 2400 on the sale's day); a points tender pays the invoice out of 2400 (`ledger::payment_account`
  `loyalty`). The ledger releases the carrying amount of the oldest points used, rounding the balance on
  each lot to fils. When the tender differs from that amount (it is worth the points' full value), a separate entry on
  the redemption date adjusts sales and deferred revenue for the difference. A refund withdrawing earned
  points releases their carrying amount. Points that expire unused become revenue on
  the day they expire (breakage, IFRS 15.B46). The tax invoice shows the full price paid partly with points: VAT is on
  the full price (points are a means of payment the shop issued); a shop whose adviser treats redemption as a discount
  should not use the points tender. The Z report lists points as a tender of their own; expected cash is unchanged.

## Price lists at the till

A register (or the till as a whole, `price_list_id` in the settings) can sell at a **price list**
([ITEMS.md](ITEMS.md#price-lists)): the till shows its prices, and a sale is priced on the server at the list of the
customer chosen at the till, else the register's, else the catalogue, for the quantity sold on the day of the sale.
An offline sale at a list price is not a cashier's discount.

## Printing receipts

Each till device chooses how it prints, in **Receipt printer** (`PrinterSettings.svelte`). The choice is kept in
this browser only (`localStorage`, per company); nothing about printers is stored on or sent to the server, and the
server never prints.

- **System print dialog** (default). The 80 mm HTML receipt opens in the browser's print window. It works with any
  printer the computer knows, in any browser. With Chrome started with `--kiosk-printing` the window is skipped and
  the default printer prints at once.
- **USB printer** (WebUSB) or **Serial port** (Web Serial: COM ports, USB-serial and Bluetooth serial printers). The
  receipt goes straight to an ESC/POS thermal printer, with no print window.

Direct printing needs **Chrome or Edge on a computer, or Chrome on Android**. Other browsers show only the print
dialog.

### Connecting a printer

1. Plug in the printer and switch it on.
2. In **Receipt printer**, choose **USB printer** or **Serial port**. Only the connections this browser supports are
   listed.
3. Press **Connect** and choose the printer in the browser's list. The browser remembers this permission, so the
   till finds the printer again after a reload or a reconnect without asking.
4. Choose the **paper width**: 80 mm (576 dots per line) or 58 mm (384 dots). For a serial printer, also set the
   **speed** that is set on the printer (default 9600 baud; USB-serial printers ignore it).
5. Press **Print test**. The test page shows the title in English and Arabic, the width, a bar across the full width
   (nothing should be cut off at the edges) and a grey ramp.

USB notes: on **Windows** the system printer driver holds a USB printer, so WebUSB cannot open it. Either use the
maker's virtual COM port driver and choose **Serial port**, or give the printer the WinUSB driver (for example with
Zadig). On **Android**, Chrome opens USB printers directly through an OTG cable. On Linux and macOS USB printers
usually work as they are.

### Options

- **Print the receipt after each sale.** The till prints without being asked. With the print dialog, the dialog
  opens by itself.
- **Open the cash drawer on cash sales and refunds.** The drawer must be plugged into the printer's drawer port. The
  till sends the standard pulse `ESC p 0 25 250` (connector pin 2, 50 ms on). It does not open the drawer for card
  payments or reprints.

If the printer is not connected, is busy in another tab, or does not answer within 20 seconds (paper out, cover
open), the till falls back to the print dialog. The cashier always gets a receipt.

### Why the receipt is printed as an image

Most thermal printers have no Arabic code page, or one that cannot join Arabic letters. The till therefore draws the
receipt itself on a canvas at the printer's exact dot width, using the browser's own text shaping. Arabic is joined
and laid out right to left, and numbers stay left to right. The canvas is converted to black and white and sent as
ESC/POS raster images (`GS v 0`, in blocks of 255 rows). So any ESC/POS printer prints the same bilingual receipt,
with the same legal content as the HTML receipt (see Receipt above).

Images are heavier than text: about 70 bytes per dot row at 80 mm, so a typical receipt is 60–120 KB. Over USB this
takes a moment. Over a real RS-232 line at 9600 baud it takes more than a minute, so set such a printer to its
highest speed (115200).

The browser asks the user before the site may use a port or USB device. `Permissions-Policy` allows `usb` and
`serial` for the app's own origin only.

Code: `web/src/lib/escpos.ts` (pure encoder, self-checked in `npm test`), `web/src/lib/printer.ts` (connections,
settings, drawing), `web/src/lib/components/PrinterSettings.svelte`.

## Data and encryption

| Table | Plaintext | Encrypted (company key, AAD `table:id`) |
| ----- | --------- | --------------------------------------- |
| `pos_settings` | company id, timestamp | prefix, cashier discount limit, cashier refunds, walk-in customer id, currencies, registers and their locations |
| `pos_sessions` | id, company, cashier (user id), number, status, opened/closed times | register name, stock location, float, cash moves, counted cash per currency, device id, receipt series and count, void numbers, note, frozen report |
| `pos_sales` | invoice id, company, session id, refunded sale id, time | tenders, change, foreign cash, returned lines, sale time, offline flag and conflicts |

All three are re-encrypted on key rotation (`pos::ROTATED`). The documents themselves are invoices. Items
gained `category` and `barcode`, both encrypted ([ITEMS.md](ITEMS.md)). The audit log records only
identifiers: `pos.session_opened`, `pos.cash_moved` (with `kind`), `pos.session_closed`, `pos.sale`,
`pos.refund`, `pos.settings_updated`, plus the engine's `invoice.issued` and `customer.created`. Webhooks fire
as for any invoice (`invoice.issued`, `credit_note.issued`, `payment.recorded`, `invoice.paid`).

The camera is allowed for the app's own origin only (`Permissions-Policy: camera=(self)`). Frames are read
in the browser and never uploaded.

## API

All routes are under `/api/companies/:cid`. Reading needs any role (a cashier is kept to its own sessions
and receipts, see above); selling needs a cashier, accountant or above (not a viewer). Through an API token, every POS `POST`
needs the `full` scope (it issues documents or moves the cash drawer), as does `PUT /pos/settings`
([INTEGRATIONS.md](INTEGRATIONS.md)).

| Method | Path | Role | Body | Returns |
| ------ | ---- | ---- | ---- | ------- |
| GET | `/pos` | any | – | `PosState`: settings (as `PUT /pos/settings` takes them, with `walk_in_customer_id`), this member's limits and open session (with running X figures), `vat`: the days the company is registered for VAT, `tourist_refunds`: whether it is in the Tax Refunds for Tourists Scheme, and `cash_limit`: the cash (AED) refused from a walk-in customer (`null`: none) |
| PUT | `/pos/settings` | admin | `{ prefix, cashier_max_discount, cashier_refunds, currencies, registers: [{ name, location_id?, price_list_id? }], price_list_id?, loyalty?: { earn, value, expiry_months? } }` | `PosState` without `session`; `422 prefix: invalid \| taken`, `currencies.N.*`, `registers.N.name: required \| too_long \| duplicate`, `registers.N.location_id: invalid` (not an active location). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| GET | `/pos/items` | any | – | the till catalogue: active AED items with `id, name, description, sku, barcode, category, item_type, unit_code, price, currency, tax_category, exemption_code, on_hand, tracking` (no cost), `price` being that of one unit today; and to price a cart without the network `catalogue_price`, `list: { currency, valid_from, valid_to, prices: [{ min_quantity, price }] } \| null` (the register's price list, each price from its quantity) and `tourist_refund_excluded` |
| GET | `/pos/scan?code=` | cashier, accountant+ | – | `{ matches: [{ item_id, name, sku, tracking, lot, expiry }] }`: what a scanned code is (active AED items) |
| GET | `/pos/customers?q=` | any | – | up to 20 `{ id, name, trn, consumer }` matching name, legal name or TRN (`q` of 2+ characters, else `[]`) |
| GET | `/pos/loyalty?customer=` | cashier, accountant+ | – | `{ enabled, points, value, worth }`: a customer's loyalty points |
| GET | `/pos/sessions` | any | – | `SessionSummary[]`, newest first (200); a cashier gets its own only |
| POST | `/pos/sessions` | cashier | `{ float, register?, device? }` | `201 Session`; `409 session_open`; `422 register: required \| invalid` once registers are set up |
| GET | `/pos/sessions/:id` | any (a cashier: its own) | – | `Session` |
| POST | `/pos/sessions/:id/cash` | its cashier, accountant+ | `{ kind: "in" \| "out", amount, reason }` | `Session`; `409 session_closed` |
| POST | `/pos/sessions/:id/close` | its cashier, accountant+ | `{ counted, counted_foreign?: { currency, amount }[], note?, override_reason? }` | `Session` with the frozen `report`; `422 counted_foreign.<CUR>: required`; `409 unused_approvals` while a terminal approval is unrecorded or an operation unanswered (an admin closes anyway with `override_reason`) |
| GET | `/pos/sessions/:id/report` | any (a cashier: its own) | – | `application/pdf`: X report while open, Z report once closed |
| POST | `/pos/sales` | cashier | `SaleIn` | `201 Receipt`; `409 no_open_session` |
| GET | `/pos/sales/:id` | any (a cashier: its sessions' receipts, any sale when it may refund) | – | `Receipt` (`:id` is the invoice or credit note id) |
| GET | `/pos/sales?number=` | as above | – | `Receipt` of the POS document with that number (any case) |
| GET | `/pos/terminals` | cashier, accountant+ | – | `{ install, id, name, refunds, currencies }[]` from terminal plugins |
| POST | `/pos/terminal/sale` | cashier, accountant+ (open session) | `{ operation, install, terminal, amount, currency? }` | `TerminalTx` (`operation`, `status: pending \| approved \| declined \| cancelled \| failed`, `transaction_id`, `amount?` (approved; a partial approval is less), `reference?`, `card?`, `message?`); `409 operation_mismatch` |
| POST | `/pos/terminal/status`, `/pos/terminal/cancel` | cashier, accountant+ (its open session) | `{ operation }` | `TerminalTx`; `404` for an operation of another session |
| POST | `/pos/terminal/refund` | who may refund (open session) | `{ operation, sale_id, amount }` | `TerminalTx` of the refund to the sale's (first) terminal card; `422 amount: out_of_range` (above what is left of that card's payment, or of the sale once every refund, cash and keyed-in card too, is taken off), `409 terminal_refund_open`, `409 not_refundable` (not an issued POS sale) |
| POST | `/pos/terminal/refund` | cashier, accountant+ (open session) | `{ operation, approval }` | `TerminalTx`: an approval of this session no sale recorded, paid back in full; `409 not_refundable` |
| POST | `/pos/sessions/:id/void` | accountant+ | `{ seq, reason }` | `{ number, next_receipt }`: the register's next number given up (a dropped offline sale); `409 number_taken \| out_of_order` |
| POST | `/pos/sales/:id/refund` | cashier if allowed, accountant+ | `RefundIn` | `201 Receipt` of the credit note; `409 not_refundable` for anything but an issued POS sale; `409 terminal_refund_open` when card refunds of the sale a terminal approved and no credit note records already took what this one pays |

```ts
type Tender = { method: 'cash' | 'card'; amount: string; currency?: string;   // currency: foreign cash on an AED sale
  terminal?: { operation: string } };   // a card approved on a terminal; receipts add install, terminal, transaction_id, reference, card
type SaleIn = {
  customer_id?: string;   // default: the walk-in customer
  preview?: boolean;      // with client_id: price the cart, returning { quote, total, lines, exchange_rate }
  quote?: string;         // with that client_id and cart: settle at the quoted price
  lines: { item_id: string; quantity: string; discount_percent?: string;
           unit_price?: string; tax_category?: string; exemption_code?: string }[]; // the offline price and VAT snapshot
  payments: Tender[];     // what the customer hands over
  currency?: string;      // AED (default) or a configured currency
  device?: string;        // the till's id; a session opened with one takes sales from that device only
  session_id?: string;    // the session in which the till priced this sale
  client_id?: string;     // the till's id for this sale (UUID), the same on every retry; required offline
  receipt_seq?: number;   // number reserved on this device before an online request, requires client_id
  offline?: { seq: number; sold_at: string };  // a sale made without the network: its number in the series, its time
  rates?: Record<string, string>;  // AED per unit the till valued other currencies at, by code (see Other currencies)
  notes?: string;
};
type RefundIn = { lines: { line: number; quantity: string }[]; method: 'cash' | 'card' | 'loyalty'; reason?: string;
  terminal?: { operation: string };   // a card refund approved on a terminal (`/pos/terminal/refund`)
  session_id?: string;                // original refund session
  client_id?: string;                 // the till's id for this refund, the same on every retry
  preview?: boolean };                // only the refund calculation (`{ total, lines, adjustments }`); nothing kept
type Receipt = {
  document: Invoice & { seller: CompanyProfile };   // the issued document, seller as issued
  session_id: string; refund_of: string | null;
  tenders: Tender[];        // as applied, in the receipt's currency: card as given, cash net of change
  change: string;           // in the receipt's currency
  foreign: { currency: string; amount: string; rate: string; value: string }[];  // foreign cash, value in AED
  sold_at: string | null; offline: boolean; conflicts: string[];
  returned: string[];       // quantity already returned, per line of a sale
  refunds: { id: string; number: string }[];
};
type Drawer = { currency: string; rate: string; float: string; cash_in: string; cash_out: string; cash_sales: string;
  cash_refunds: string; expected: string; counted: string | null; difference: string | null };
type Report = { sales: number; refunds: number; gross_sales: string; refunded: string; net_sales: string; discounts: string;  // AED
  by_currency: { currency: string; gross_sales: string; refunded: string }[];
  tenders: { method: 'cash' | 'card'; currency: string; sales: string; refunds: string }[];
  vat: { category: string; rate: string | null; taxable: string; tax: string }[];   // AED
  drawers: Drawer[]; offline: number; conflicts: number; voided: string[];
  unused_approvals: { id: string; kind: 'sale' | 'refund'; install: string; terminal: string; amount: string; currency: string;
    at: string | null; tx: TerminalTx | null }[];   // approved on a terminal, in no document
  float: string; cash_in: string; cash_out: string; expected_cash: string; counted: string | null;  // the AED drawer
  difference: string | null };  // all drawers, in AED: what posts to 7350
type Session = { id: string; number: number; status: 'open' | 'closed'; user_id: string | null; cashier: string; register: string | null;
  float: string; moves: { kind: 'in' | 'out'; amount: string; reason: string; at: string }[]; note: string | null;
  opened_at: string; closed_at: string | null; report: Report; series: string; next_receipt: number;
  location_id: string | null; location?: string | null;   // where its sales take stock from; location: its name ("" = the main one)
  documents: { id: string; kind: 'invoice' | 'credit_note'; number: string; total: string; issued_at: string; tenders: Tender[] }[] };
type PosSettings = { prefix: string; cashier_max_discount: string; cashier_refunds: boolean; walk_in_customer_id: string | null;
  currencies: { code: string; rate: string; date: string }[];  // rate: AED per unit, ≤ 6 decimals
  registers: { name: string; location_id: string | null }[] };  // ≤ 50; location_id null: the default location
```

Sale errors besides the invoice's own (`422 lines.N.*`, `customer.*`):

- `lines.N.item_id: invalid`: unknown or archived item, or one without a price in the sale's currency;
- `lines.N.discount_percent: discount_limit`; `lines.N.unit_price: discount_limit` (a cashier's offline price, see Conflicts);
- `payments: insufficient`: less than the total; `payments: out_of_range`: card above the total;
- `payments.N.method: invalid`; `payments.N.currency: invalid` (not configured, not cash, or not an AED sale);
- `409 quote_changed` (the quote no longer matches the sale or its date).
- `currency: invalid`; `409 rate_outdated` (the rate is older than yesterday);
- `409 other_device` (the session belongs to another till, or the request names no device), `409 out_of_order`
  (an offline sale after the register's next), `409 number_taken` (its number is already used or void),
  `409 sale_conflict` (the same `client_id` under another number, payload or original receipt), `422 client_id: required` (offline),
  `422 offline.sold_at: out_of_range`, `422 customer_id: invalid` (offline: walk-in only);
- `409 terminal_not_approved` (no approval of this session under that operation, or not for this amount and
  currency), `409 terminal_used`.

## Limits

- Prices always come from the catalogue: there is no open-price line (offline, the till's copy of it).
- Foreign cash is booked at the AED value of the day it was taken; the exchange difference when it is banked
  is not computed (as for foreign-currency payments, [LEDGER.md](LEDGER.md)). The float and cash in/out are
  AED only. The day's Central Bank rates are filled in by a button in the settings and saved by an admin, not
  refreshed on their own ([FX-RATES.md](FX-RATES.md)).
- Offline: one device per register session; refunds, a card terminal, business buyers and closing need the
  network; a refused offline sale stops the queue until a manager drops it.
- A business buyer's e-invoice is not submitted to the ASP automatically. Submit it from the invoice page.
- No assistant or MCP tools for the till yet. Over/short shows in the ledger tools (account 7350).
- Shortcut: two first sessions opened at the same instant may each create a walk-in customer. One is used
  and the other is harmless.
