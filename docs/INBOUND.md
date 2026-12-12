# Incoming supplier e-invoices

Supplier e-invoices in UBL 2.1 XML (PINT AE, or any UBL invoice or credit note) arrive in two ways:

- **Upload.** A member uploads the XML file.
- **Company inbox.** The e-invoicing provider (ASP) or an integrator posts the XML to a private
  address. No user needs to be logged in.

Each document is parsed and checked, and possible duplicates are flagged. A member then turns it
into an expense with the original XML attached.

## Parsing and checks

- **Fields read:**
  - invoice number, issue date, due date, type code and currency;
  - supplier and buyer: name, TRN (the `VAT` `PartyTaxScheme`), country and endpoint;
  - lines: name, quantity, unit, price, net amount, VAT category and rate;
  - the VAT breakdown and the monetary totals.
- **Foreign-currency invoices** also carry VAT in AED, as PINT AE requires. The exchange rate comes
  from `TaxExchangeRate`, or else from the AED VAT divided by the document-currency VAT.
- **Checks** (a difference of more than 0.01 fails):
  - the lines add up to the line total;
  - the total excluding VAT equals the lines, minus allowances, plus charges;
  - the VAT breakdown adds up to the VAT total;
  - each VAT amount matches its rate;
  - the total including VAT equals the net total plus VAT;
  - the amount due equals the total minus prepaid amounts, plus rounding;
  - the supplier TRN is a valid UAE TRN, and is present when VAT is charged;
  - foreign currency has an AED exchange rate.
- **Safety.** The XML parser (`roxmltree`) refuses DTDs, so external entities are never resolved.
  Documents are limited to 2 MB.

## Converting to an expense

- **Amounts.** Net is the total excluding VAT, and VAT is the VAT total. The supplier, TRN, country,
  number, date and currency are taken from the document.
- **VAT treatment.**
  - `reverse_charge` when a VAT category is `AE`;
  - otherwise `standard` when VAT is charged;
  - otherwise `zero`, `exempt` or `out_of_scope` from the categories.
- **Category.** Suggested from keywords in the line descriptions (rent, utilities, software,
  professional fees, and so on). It falls back to `other`. Entertainment and vehicles default to
  0% recoverable VAT.
- **Attachment.** The original XML is attached to the expense (`application/xml`).
- **Duplicates.**
  - A document is a duplicate when an expense, or an earlier non-dismissed incoming document, has
    the same invoice number from the same supplier. The supplier is matched by TRN when both have
    one, otherwise by name.
  - Converting a duplicate needs `allow_duplicate: true`.
- **Credit notes.** A supplier credit note converts into an expense marked `credit_note`: the
  amounts stay as printed and every total counts negative, so costs, input VAT and Corporate Tax
  figures fall (see docs/LEDGER.md).
- **Debit notes.** PINT AE has no debit-note type: a supplier invoice that references an earlier
  invoice (`BillingReference`) converts into an expense marked `debit_note`, with that invoice in
  `original_document`; a credit note's reference is kept there too.

## The sealed company inbox

An admin creates the inbox address (`POST /api/companies/:cid/inbox`). The address contains a random
32-byte token. It is shown once, and only its SHA-256 hash is stored.

When a document is delivered to `POST /api/inbound/:token`:

1. The token is looked up by its hash. Wrong tokens get `404`. Rate limits apply: 120 deliveries per
   hour per IP address, and 1,000 per day per company.
2. The body must be a UBL invoice or credit note of at most 2 MB. Anything else gets `422` and is
   not stored.
3. The document is sealed (X25519 + XChaCha20-Poly1305, `crypto::seal`) to the company's inbox public
   key. It is stored in `inbound_invoices.sealed`. The answer is `202 { id, status: "received" }`.

The inbox **private** key is encrypted with the company key and re-encrypted on key rotation. The
server therefore cannot read stored deliveries on its own. The next request from a member (listing
the page, or the assistant tool) opens them, re-encrypts them with the company key
(`inbound_invoices.data`) and deletes the sealed copy.

- **Replacing the address.** It invalidates the old one at once. The key pair is kept, so pending
  deliveries stay readable.
- **Turning the inbox off.** Pending deliveries are opened first, then the inbox is deleted.

## API

| Method | Path | Notes |
| ------ | ---- | ----- |
| GET | `/api/companies/:cid/inbound` | All members. Opens pending deliveries, returns summaries with `checks` and `duplicate_of`. |
| POST | `/api/companies/:cid/inbound` | Accountant+. `{ xml, filename? }` → detail (`status: ready \| invalid`). |
| GET | `/api/companies/:cid/inbound/:id` | Detail, with `parsed` (lines, taxes, totals) and `suggestion` (treatment, category). |
| GET | `/api/companies/:cid/inbound/:id/xml` | The original XML. |
| POST | `/api/companies/:cid/inbound/:id/convert` | Accountant+. `{ category?, treatment?, exchange_rate?, recoverable_percent?, allow_duplicate? }` → `{ inbound, expense }`. Errors: `409 not_ready` (also for a second conversion at the same time: the expense and the converted mark commit together), `409 duplicate`, `409 credit_note`. |
| POST | `/api/companies/:cid/inbound/:id/dismiss` | Accountant+. |
| GET, POST, DELETE | `/api/companies/:cid/inbox` | Admin+. Status; create or replace the address (returns `{ url }` once); turn off (`409 conflict` if a delivery arrived meanwhile: retry, it is opened first). |
| POST | `/api/inbound/:token` | Public delivery endpoint. Raw XML body. |

Assistant and MCP tools:
- `list_inbound_invoices` (read, all members);
- `import_inbound_invoice` (write, accountant+; by id or supplier invoice number).
