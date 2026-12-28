# Incoming supplier e-invoices

Supplier e-invoices in UBL 2.1 XML (PINT AE, or any UBL invoice or credit note) arrive in three ways:

- **From the provider.** The company's ASP received them on Peppol; Fiscenvo fetches them (below).
- **Upload.** A member uploads the XML file.
- **Company inbox.** The e-invoicing provider (ASP) or an integrator posts the XML to a private
  address. No user needs to be logged in.

The recipient processes e-invoices through the e-invoicing system (MD 243/2025 Art. 6(3)), with one ASP for
sending and receiving (MoF E-invoicing Guidelines §6.1). Each document is parsed and checked, and possible
duplicates are flagged. A member then turns it into an expense with the original XML attached.

## From the provider

With **Settings → E-invoicing → Bring in the e-invoices the provider receives for you** on (owner/admin;
`fetch_inbound`, not for the sandbox), every automation run asks the provider for documents received since the
last time and stores them (`source: asp`): A-Cube's incoming lists, Flick's incoming event feed, or the bridge's
`GET /inbox` ([E-INVOICING.md](E-INVOICING.md#connecting-an-asp)). **Check the provider** on Purchases →
Incoming e-invoices (`POST /api/companies/:cid/inbound/fetch`, accountant+) does it at once. The server holds no
company key, so nothing is fetched while nobody opens the app (as for sending: [E-INVOICING.md →
Transmission](E-INVOICING.md#transmission)).

- Each document is stored once, by the provider's reference (`inbound_invoices.asp_ref`, unique per company and feed).
  The provider, URL and account scope both the reference and its aliases. Legacy references without a feed
  are matched to the stored documents again on the next delivery.
  A new reference for the same UUID (BTAE-07) and sender endpoint joins the existing copy, including an
  upload or inbox delivery. If either identifier is missing, the XML must match byte for byte. Later fetches skip
  all known references before downloading XML.
- Where the provider gives a feed position (Flick, the bridge), it is kept (`companies.einvoice_inbound_cursor`,
  plaintext: a provider token) and acknowledged on the next fetch, after what it gave was stored. Another
  provider, URL or account starts from the beginning; documents already here are skipped. A position the
  provider no longer knows starts over too.
- **Not brought in yet.** A document the provider lists without its XML, or answers an HTTP error for, is listed by its
  reference as "Not brought in" (`error_code: no_xml`, or `http_error` with the status in `error`); the others of its page and the pages after it come in. It is asked for again at every fetch, and
  the document takes the place of the notice once it comes, received when the notice was, or earlier where the provider
  says so. One without a usable reference (none, or over 1,024 bytes) can only be counted. For Flick and the bridge the feed position stays before the first such document. Once a fetch that
  started there has read ten pages from it on, the position moves on: the notice then says that the document is no longer
  asked for (`error_code: left`), and the bell keeps it (`einvoice_in_left`) until its XML is uploaded or it is dismissed.
  A notice says the same once the provider's list was read to its end, over several fetches if it is long, without naming the
  document; each document counts by itself, whatever others are still missing. So does a notice of another provider's document
  after the first fetch from the new one.
- **Uploading a missing one.** An upload that names the notice (`notice`) is shown in its place, received when the notice was.
  The provider goes on being asked. When it gives the same document, the two are one; when it gives another one, that one comes in
  with the day of the notice, and the upload stays as a document received the day it was uploaded (unless it is booked).
  Dismissing the upload brings the notice back. An answer of 401 or 429, or no
  connection, fails the fetch: the whole of it is tried again.
- **What the last fetch could not bring in** is kept for the company (`companies.einvoice_inbound_problem`: the error's
  code, or how many documents came incomplete, and when) and shown on Purchases → Incoming e-invoices and in the bell
  until a fetch brings in everything.
- The received time is the provider's when supplied (Flick or bridge), else the time it was stored.
  Matching a new reference to an upload keeps the earliest known receipt. Conversion retries if that date
  changes while booking. Earlier evidence after booking raises `earlier_receipt` for VAT review and leaves
  the purchase and any filed return intact.
- Each fetch takes up to 100 new documents, 64 MB of XML and ten pages. For A-Cube the next fetch
  resumes the invoice or credit-note list where it stopped, including partway through a page. After
  scanning both lists it starts again at the front. Known references are skipped throughout.
- A document larger than 10 MB (as an upload may be: room for the 5 MB of files an e-invoice may embed, base64 in
  its XML) or not UTF-8 text is not brought in: it is listed as invalid,
  "Not brought in", with the provider's reference to open it at the provider, so it is known and never holds up
  the documents after it (Flick's feed moves on past it). A download that breaks off is read again next time.
- A provider that does not answer leaves the automation run going; the documents come next time.

## Parsing and checks

- **Not readable.** A document that is not well-formed XML, not a UBL invoice or credit note, or lacks its number, issue
  date or supplier name is listed as invalid with the reason in English (`error`) and as a code the web shows in the
  user's language (`error_code`: `not_xml`, `not_ubl`, `no_number`, `no_issue_date`, `no_supplier`, `no_xml`, `http_error`, `left`,
  `too_large`).
- **Read again once.** A ready document read by an earlier version of the reader (one that kept fewer fields: allowance
  details, item identifiers, goods types, rounding, every item classification) is read again from its XML the next
  time the inbox is listed and kept so; a booked or dismissed one stays as it was.
- **Fields read:**
  - invoice number, issue date, due date, type code and currency;
  - supplier and buyer: name, TRN (the `VAT` `PartyTaxScheme`), TIN, country and endpoint; an identifier under the
    `TIN` scheme (IBT-032 of a party not registered for VAT) is its TIN, never a TRN. For a UAE buyer,
    IBT-046 can also give a valid 10-digit TIN without a scheme. An explicit 0235 identifier takes precedence.
  - lines: name, quantity, unit, price, net amount, VAT category and rate;
  - the VAT breakdown and the monetary totals.
- **Unreadable figures.** An amount beyond 10^13, a VAT rate outside 0–100% and an exchange rate outside
  0.000001–100,000 (zero or negative too) count as not given: no document can overflow the arithmetic.
- **Foreign-currency invoices** also carry VAT in AED, as PINT AE requires. The exchange rate comes
  from `TaxExchangeRate`, or else from the AED VAT divided by the document-currency VAT.
- **A currency left open.** When the document names no currency (`currency_missing`), or its totals, lines, prices or
  allowances state another (`currencyID`; `currency_conflict`), a person says which it is (`currency`) before it is
  converted: `422 currency: required`, whatever reason is given. It is then read again in that currency and kept so. Until then it is
  shown in the currency its amounts agree on.
- **Checks** (a difference of more than 0.01 fails):
  - the lines add up to the line total;
  - the total excluding VAT equals the lines, minus allowances, plus charges;
  - the VAT breakdown adds up to the VAT total;
  - each VAT amount matches its rate;
  - the total including VAT equals the net total plus VAT;
  - the amount due equals the total minus prepaid amounts, plus rounding;
  - the supplier TRN is a valid UAE TRN, and is present when VAT is charged;
  - foreign currency has an AED exchange rate;
  - the buyer is this company (`buyer_not_us`): its TRN and TIN (IBT-046, else its `0235` electronic address
    but a predefined one) are compared with the company's, each only when both sides have one; a member of a VAT
    group is addressed by the group's TRN too, on documents whose date of supply (`TaxPointDate` of an invoice,
    else its issue date) falls while it is a member (Decree-Law Art. 14);
  - a PINT AE document (CustomizationID `…@ae-1`) has a UAE type code: 380, 389 or 480 for an invoice, 381,
    261 or 81 for a credit note (`type_unknown`); any other UBL is read for review (`not_pint_ae`);
  - a tax invoice (389) or credit note (261) naming the company as its **seller** is one a customer raised for
    it under self-billing (`raised_by_buyer`), as is a commercial invoice (480) or its credit note (81) under the
    self-billing specification (`urn:peppol:pint:selfbilling-1@ae-1`), which the buyer may issue on the supplier's
    behalf by agreement (MoF e-invoicing guidelines §10.3): the buyer is then the customer, not checked against the company,
    and that customer's agreement must cover it (`self_billing_agreement_missing`; [E-INVOICING.md](E-INVOICING.md#self-billed-by-your-customers)).
- **Blocking checks.** Totals that do not add up (`lines_total`, `tax_exclusive`, `tax_subtotals`, `tax_rate`,
  `tax_inclusive`, `payable`), a currency left open (above), a taxable amount of the VAT breakdown that is not what the
  lines, charges and allowances of its category and rate come to (`tax_base`: both figures are in the message and in
  `tax_base_gaps`; a line without its category or rate takes that of the only row of the breakdown it can belong to, and
  with several it is a gap of its own), another buyer (`buyer_not_us`), `type_unknown` and `self_billing_agreement_missing`
  stop the conversion: it needs a
  person's reason (`confirm`), kept in the expense's notes, and the audit entry names the checks overridden
  (`409 blocking_checks` without one). The supplier TRN, exchange rate and `not_pint_ae` checks are for review
  only. A reverse-charge (`AE`) subtotal states the recipient's rate with no supplier VAT, and a profit margin scheme
  (`N`) one the rate on the supplier's margin with no VAT shown (Executive Regulation Art. 29(7)): neither is a rate
  mismatch. Purchase lines that do not add up to the supplier's totals (a treatment chosen here, a rounding of the
  supplier's) answer `409 totals_mismatch`; with an accountant's reason they are booked as the lines say, the reason in
  the notes and `totals_mismatch` among the checks overridden in the audit entry, and the received document stays
  linked to the purchase.
- **Envelopes.** A Peppol delivery in its Standard Business Document (as Flick serves received documents) is
  opened to the invoice or credit note inside.
- **Safety.** The XML parser (`roxmltree`) refuses DTDs, so external entities are never resolved.
  Documents are limited to 10 MB (a JSON upload also to the 8 MB request limit).

## Converting to an expense

- **Line by line.** Each line of the document, and each document-level allowance (a negative line) or charge,
  becomes a purchase line ([PURCHASING.md](PURCHASING.md)) in the treatment of its VAT category: `S` standard,
  `Z` zero, `E` exempt, `O` out of scope, `AE` reverse charge, `N` goods bought for the profit margin scheme
  (`margin_goods`: no input tax, Executive Regulation Art. 29(1)(a)(2)); so a document mixing them reports each part
  in its own box of the VAT return and its own row of the FTA Audit File. The supplier's VAT of each category and
  rate (its `TaxSubtotal`) is shared out over that category's lines by net, rounded on the running total: the shares
  add up to it and none has the opposite sign of its line (a purchase refuses that). A
  document of one line is stored as a one-line purchase. Adjustments share the purchase categories
  of their VAT category and rate in proportion to positive net amounts. A discount on a blocked vehicle
  also has zero recovery. Past 200 lines, sums keep purchase category, VAT category and rate separate. The preview follows all that the form says: category, treatment, exchange rate, import value and currency.
  Ready invoices stored without allowance details recover them from their original XML. A payable the supplier
  rounded (`PayableRoundingAmount`, IBT-114; MoF e-invoicing guidelines §12.2(21)) adds a *Rounding* line, out of
  scope whatever treatment is chosen, so the bill owes exactly the supplier's amount payable (a ready document stored
  before this is read again from its XML). Before booking, the lines must match the net and gross totals
  (with that rounding) in document currency, excluding recipient VAT from the gross.
- **Reverse charge.** On an `AE` line the supplier shows no VAT: the line carries the VAT the company accounts
  for as the recipient, at 5% on its net, retaining the precision needed for AED conversion.
  An unexpected nonzero rate on an AE line is flagged for review (`tax_rate`). Even with confirmation
  the UAE calculation uses 5% (Decree-Law Art. 48(1)). An AED 10,000
  reverse-charge invoice showing VAT 0 puts 10,000 and 500.00 in box 3, recovers 500.00 in box 10 (300.00 at 60%
  recovery), and leaves 10,000 to pay. Purchases converted before this release kept the supplier's 0: the VAT
  return lists them (`expense_reverse_charge_no_vat`) so open periods can be corrected.
- **Imported goods.** Goods booked as imported (`treatment: import_goods`) carry the VAT the company accounts for itself, 5% of
  their value for customs (`import_value`, in the document's currency, shared over the lines by what they cost; without
  one, the invoice's amounts: Decree-Law Art. 35, 48), in boxes 6 and 10. An invoice of AED 10,000 in category `O` puts
  500.00 in box 6 and, at 60% recovery, 300.00 in box 10, and leaves 10,000 to pay. Goods customs still holds
  (`customs: suspended`) carry none. VAT paid at customs is not the supplier's: book the invoice as *suspended* and enter
  the payment to customs as a release ([TAX-FILING.md](TAX-FILING.md)).
- **In place of an expected bill** (`replaces`, [PURCHASING.md](PURCHASING.md)). The purchase takes over what a person had
  confirmed about that bill and the document does not say: the period the cost covers, account, category, project,
  dimensions, Corporate Tax tag, private share, use for VAT and recoverable share, custom fields. They are shown
  (`expected_bill.kept`) and can be changed before booking (`kept`). Tags of lines pass line by line when both documents
  have as many, else what all lines of the bill agree on. A category or share chosen for the whole document stands.
  For an annual subscription of AED 36,500 invoiced on 1 January, January bears 3,100. `kept` needs the version it was read
  from (`replaces_updated_at`, from `expected_bill.updated_at`): a bill changed since is `409 expense_changed`, and the page shows
  it again.
- **Choices.** A VAT treatment or category given for the conversion applies to every line (*As on the
  document*: line by line); entertainment and vehicles default to 0% recoverable VAT.
- **Amounts.** The supplier, TRN, country, number, date and currency are taken from the document; the header
  holds the lines' totals. The preview shows unit prices to four decimal places. For foreign-currency
  PINT AE documents it also shows the supplier's AED tax and gross totals alongside the invoice currency.
  Both are checked against the exchange rate (IBR-175-AE, VAT in IBT-111 and gross in BTAE-20).
  Missing or inconsistent totals need a reason before
  booking. Conversion rounds the running gross and supplier VAT so the last fils is included once across the
  purchase, VAT return and audit file. Earlier purchases keep the amounts already booked.
- **Category.** Suggested per line from keywords in its description (rent, utilities, software,
  professional fees, and so on). It falls back to `other`.
- **Received date.** The day the document reached the company (its `received_at`, in UAE time) is the
  purchase's received date when later than the document's own date: input tax is recovered from then (Decree-Law
  Art. 55(1); [TAX-FILING.md](TAX-FILING.md)) and the period lock reads it, so an invoice dated 20 January and
  received 5 March is recovered in March, never in January.
- **Supplier credit notes.** A credit reduces input VAT when received (Decree-Law Art. 63(2)). It stays
  open until applied to a bill or settled by recording the supplier's refund. Receiving a credit note
  alone does not move cash.
- **Payment terms.** A positive amount due creates an open bill, payable on the stated due date or, if
  missing, the invoice date. For a partially or fully prepaid invoice, select an existing advance from the same
  supplier in the same currency covering the prepayment (the currency chosen, when the document leaves it open). Conversion applies it in the same transaction.
  Without one, the page offers **Record the supplier advance**: a new purchase in category *Supplier advance*
  with the supplier, currency and prepaid amount filled in; back in the inbox it can be selected.
  Where several advances or prior approval are needed, record the bill and apply the advances manually.
- **Attachment.** The original XML is attached to the expense (`application/xml`).
- **Duplicates.**
  - A document is a duplicate when an expense, or an earlier non-dismissed incoming document, has
    the same invoice number from the same supplier. The supplier is matched by TRN when both have
    one, otherwise by name. A sale a customer raised for the company is numbered in that customer's series: it is
    compared with that customer's documents (its buyer), never with purchases. Of copies stored by one fetch (the
    same time), the first stored is the original.
  - Converting a duplicate needs `allow_duplicate: true`.
- **Credit notes.** A supplier credit note converts into an expense marked `credit_note`: the
  amounts stay as printed and every total counts negative, so costs, input VAT and Corporate Tax
  figures fall (see docs/LEDGER.md). It keeps the supplier's date and reduces input tax in the period it was
  received (Decree-Law Art. 63(2)): one dated 31 March and received 2 April counts in April, whether March is
  open, approved or filed.
- **Debit notes.** A document is classified by its type code, not by a `BillingReference`: a debit note's
  type code (383, UBL profiles other than PINT AE) converts into an expense marked `debit_note`, with the invoice it
  adds to in `original_document`; a credit note's reference is kept there too. PINT AE has only 380 and 480 for
  invoices (its UNCL1001 subset), so a supplier's further tax invoice for an increase (Decree-Law Art. 62(1)) and a
  final invoice naming the tax invoice of its advance (MoF e-invoicing guidelines §12.2(9)-(10), App. 5 §17.1) look
  the same: both convert into a purchase like any other, the invoice they refer to in its notes ("referring to …").
  Tick **Debit note** on the purchase when the supplier meant one (it matters for a VAT group member's purchase from
  another member: a debit note charging VAT is for a supply made before the membership).

## Booking a sale a customer raised

A document raised for the company by its customer (`raised_by_buyer`, above) is booked as the company's **sale**, not
a purchase: *Book as a sale* (the same `convert` call) makes an issued invoice or credit note of that customer with
the buyer's lines, discounts and charges, dates, rate and number (scoped to the customer), checked to the cent
against the buyer's totals, and marks the received document converted (`invoice_id`) in one commit. Details,
refusals and what it books: [E-INVOICING.md](E-INVOICING.md#self-billed-by-your-customers). A document in another
currency that states no rate (no `TaxExchangeRate` and no VAT in AED to derive it from) takes the `exchange_rate`
given (*Book as a sale* then asks for it). Stated AED tax and gross must agree with the rate to the fils. The gross
may also be the sum of the net and the tax, each rounded to AED (USD 10.03 + 0.50 at 3.6725: 36.84 + 1.84 = 38.68, not 38.67).
  For PINT AE with a rate, both are required (`409 totals_differ`). A credit naming several sales links
  the buyer's numbers in order, and applies the credit against the outstanding balances in that order.
  An unresolved additional reference blocks booking, and so does a date that is not the referenced sale's, of the first
  reference (`422 credit_note.original_issue_date: invalid`) or a further one. A linked credit in the same currency must use the sale's original
rate so it reverses the same AED VAT (`409 exchange_rate_mismatch`). The reason given for a blocking check is kept on the received document (`confirmed` in its summary), not in the sale's
notes, which are printed. The assistant's
`import_inbound_invoice` tool refuses such a document (`409 self_billed_by_buyer`): it is booked from Incoming
e-invoices.

## Matching purchase orders

A supplier invoice's `OrderReference/ID` (IBT-013, `parsed.order_reference`) selects an open order with the
same supplier and currency. Letter case, spaces and punctuation do not matter (`po 00007` is `PO-00007`), and `NA`
is no reference. A reference that names one of your orders decides: conversion refuses any other order, and the
suggestion is empty when that order cannot be billed. A reference that names none of your orders suggests nothing
(unless the supplier chose the order in its portal). The detail then lists the supplier's open orders
(`order_choices`), and one can be chosen on purpose. Only invoices without a reference use the nearest amount.

Orders, expected bills and advances are matched by the supplier profile the invoice belongs to ([SUPPLIERS.md](SUPPLIERS.md)):
members of a VAT group share a TRN, and an invoice of one never takes what is another's. Where no profile fits, or one
alone, the TRN decides, else the name. When several fit, nothing is chosen by itself: the orders are listed in
`order_choices`, and `expected_bill` comes with `unsure: true`, not ticked.

A positive document charge such as freight bills the one unbilled order line with the same description and exactly
the same outstanding amount. Any other is an unordered amount. See [Purchasing](PURCHASING.md).

## The sealed company inbox

An admin creates the inbox address (`POST /api/companies/:cid/inbox`). The address contains a random
32-byte token. It is shown once, and only its SHA-256 hash is stored.

When a document is delivered to `POST /api/inbound/:token`:

1. The token is looked up by its hash. Wrong tokens get `404`. Rate limits apply: 120 deliveries per
   hour per IP address, and 1,000 per day per company.
2. The body must be a UBL invoice or credit note of at most 10 MB (`413` above). Anything else gets `422` and is
   not stored.
3. The document is sealed (X25519 + XChaCha20-Poly1305, `crypto::seal`) to the company's inbox public
   key. It is stored in `inbound_invoices.sealed`. The answer is `202 { id, status: "received" }`.

The inbox **private** key is encrypted with the company key and re-encrypted on key rotation. The
server therefore cannot read stored deliveries on its own. The next request from a member (listing
the page, or the assistant tool) opens them, re-encrypts them with the company key
(`inbound_invoices.data`) and deletes the sealed copy.

- **Replacing the address.** It invalidates the old one at once. The key pair is kept, so pending
  deliveries stay readable.
- **A deleted purchase.** Once the purchase booked from a document is in the trash, or purged from it, the document is
  `ready` again: it can be booked anew, or dismissed. Restoring the purchase makes it `converted` again; while another
  purchase booked from it lives, the restore answers `409 document_used` with that one's name.
- **Turning the inbox off.** Pending deliveries are opened first, then the inbox is deleted.

## API

| Method | Path | Notes |
| ------ | ---- | ----- |
| GET | `/api/companies/:cid/inbound` | All members. Opens pending deliveries, returns summaries with `checks`, `blocking`, `duplicate_of`, `raised_by_buyer` and `invoice_id`; `source` is `upload`, `inbox`, `supplier`, `asp` or `email` (a copy emailed to the mailbox for bills, with its `sender`: [PURCHASING.md](PURCHASING.md#bills-by-email)). The detail suggests the open `purchase_order` it bills and the `expected_bill` of a recurring schedule it is; `POST …/convert` takes `purchase_order_id` (its lines are matched to the order's) and `replaces` (that expected bill, of the same supplier, goes to the trash as it is booked, and `expected_bill.kept` passes to the purchase). |
| POST | `/api/companies/:cid/inbound` | Accountant+. `{ xml, filename?, notice? }` → detail (`status: ready \| invalid`). `notice`: the id of a "Not brought in" document this is the XML of; a readable one takes its place (`422 notice: invalid` when it is no such document). |
| GET | `/api/companies/:cid/inbound/:id` | Accepts optional `category`, `treatment`, `exchange_rate`, `recoverable_percent`, `customs`, `import_value` and `currency` query parameters for the preview (`422` for one out of range). `currency_unsure`: the document leaves its currency open. `advances`, `purchase_order`, `order_choices` and `expected_bill` follow that `currency`. Returns eligible `advances` for invoices with a prepayment, `totals_match` on purchases and `parsed` (lines, taxes, totals, UUID, profile, flags), `suggestion` (treatment, category), `preview` (the purchase lines a conversion makes) and, while ready, `line_items` (per parsed line, the company's item it is: `{id, name}` or `null`; by GTIN, BT-157, as an item's barcode, else the seller's item id, BT-155, as its SKU; archived items are not matched; [PURCHASING.md](PURCHASING.md)). |
| GET | `/api/companies/:cid/inbound/:id/xml` | The original XML. |
| POST | `/api/companies/:cid/inbound/:id/convert` | Accountant+. `{ category?, treatment?, exchange_rate?, recoverable_percent?, customs? (reverse_charge \| suspended), import_value?, currency?, replaces?, replaces_updated_at? (required with `kept`), kept?, advance_id? (required for any prepayment), allow_duplicate?, confirm? }` → `{ inbound, expense }`. Errors: `422 currency: required` (the document leaves it open), `409 expense_changed` (the expected bill changed since `replaces_updated_at`), `409 totals_mismatch` (check the treatment, or give `confirm`: booked as the lines say), `409 not_ready` (also for a second conversion at the same time: the expense and the converted mark commit together), `409 duplicate`, `409 blocking_checks` (give `confirm`, a reason of up to 500 characters; a blank one is none). A document a customer raised for the company (`raised_by_buyer`) is booked as a sale instead (sales area, full): `{ exchange_rate?, currency?, allow_duplicate?, confirm? }` → `{ inbound, invoice: { id, number, kind } }`; `409 written_off` (reverse any remaining write-off on the original sale before crediting it), `409 customer_missing` (missing or ambiguous buyer by TIN or TRN), `409 totals_differ`, `409 unsupported` (a negative line, or a payable rounded or reduced by a prepaid amount), `409 vat_group_internal` (a supply to another member of the company's VAT group that is not all in category `O`), `409 duplicate` (booked already), `422` field errors of the draft rules. |
| POST | `/api/companies/:cid/inbound/fetch` | Accountant+ (an API token needs the `full` scope). Fetches what the provider received → `{ fetched, incomplete }` (`incomplete`: documents without their XML or reference, or answered with an error, that are asked for again). `409 conflict` without a provider that receives, `409 busy` while another fetch runs, `424 asp_error` when the provider does not answer. |
| GET | `/api/companies/:cid/inbound/fetch` | All members. What the last fetch could not bring in: `{ problem: { error, at } \| { incomplete, at } \| null }`; also `einvoices_in` of `GET /notifications?notices=true` for members who see Purchases. |
| POST | `/api/companies/:cid/inbound/:id/dismiss` | Accountant+. |
| GET, POST, DELETE | `/api/companies/:cid/inbox` | Admin+. Status; create or replace the address (returns `{ url }` once); turn off (`409 conflict` if a delivery arrived meanwhile: retry, it is opened first). |
| POST | `/api/inbound/:token` | Public delivery endpoint. Raw XML body. |

Assistant and MCP tools:
- `list_inbound_invoices` (read, all members);
- `import_inbound_invoice` (write, accountant+; by id or supplier invoice number). Suppliers' numbers overlap: when several
  received documents have the number, nothing is booked and `matches` lists them, for the user to say which. It bills the order the invoice
  names or the supplier chose in its portal (`purchase_order`: its number). `purchase_order_not_matched: true` says that
  order could not be matched and the invoice was booked without one.
