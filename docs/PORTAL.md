# Customer portal

One private link per customer. The customer opens it without an account and sees, in English or Arabic
(right to left), on a phone or a desktop:

- every **issued invoice and credit note** with its status (paid, partly paid, unpaid, overdue, credit
  left), due date and balance, a **PDF** of each, and **Pay online** where the invoice has an active
  payment link (Stripe or a payment plugin, see [SALES.md](SALES.md));
- the **quotes** they were sent, with **Accept** and **Decline** while a quote is open and still valid;
- their confirmed **sales orders** (how far delivered and invoiced) and **delivery notes** (with who received
  the goods), each with a PDF ([SALES-ORDERS.md](SALES-ORDERS.md)); deposit invoices are labelled
  *Advance payment*;
- a **statement of account** for any period: opening balance, each invoice, credit note, payment and
  refund (a cheque received, and a cheque returned unpaid, are named so) with a running balance, and the closing
  balance, per currency; printable;
- the **receipt vouchers** issued for their payments, each with its PDF ([SALES.md](SALES.md#vouchers));
- the company's name, logo and brand colour, the time the page was last updated and how to contact the
  company.

Drafts, other customers' documents and anything else in the books never enter a customer's page.

Suppliers get the same kind of link to their purchase orders, bills and payments: see
[SUPPLIERS.md](SUPPLIERS.md#supplier-portal).

## For the team

Customer → **Portal** tab (owners, admins and accountants):

1. Pick how long the link lives: 30 days, 90 days (default), 1 year or until revoked.
2. **Create portal link**. Then **Email link** (bilingual by default, to the customer's email unless
   other recipients are given; needs SMTP like document emails) or **Copy link**.
3. **Update** rebuilds the page now; **Revoke** ends the link at once. A customer has at most one live
   link; after revoking or expiry, a new link has a new address and the old one stays refused. The next
   automation run deletes the PDFs of revoked and expired links.

The card shows views, the last update and the expiry. A customer's answer to a quote changes the quote's
status at once (the quotes list shows it); the time of the answer is written into the quote, and so into
the customer's timeline, by the next automation run.

## How it stays zero-knowledge

Company data is encrypted with the company key and the server holds no key on its own
([SECURITY-MODEL.md](SECURITY-MODEL.md)). The portal uses the share-link design ([SALES.md](SALES.md)),
extended to the customer's whole account:

- **Link key.** A random 256-bit key per link. In plain form it exists only in the URL fragment
  (`PUBLIC_URL/p/{id}#{key}`), which browsers never send to servers. It is stored sealed with the company
  key (`portals.key_enc`, re-encrypted by key rotation) so members and automation can refresh the page and
  copy the same link again.
- **Snapshot.** The page (documents, quotes, statement lines, seller name and logo) is one JSON document
  encrypted with AES-256-GCM under the link key, AAD `portal:{id}`. Each PDF is encrypted the same way, AAD
  `portal-file:{id}:{doc}`, and re-rendered only when the document's printable content changes (an HMAC
  under the link key, so the stored fingerprint confirms nothing about the content).
- **Proof of the key.** Every public request carries `X-Portal-Proof: b64u(SHA-256("fiscenvo-portal:" ‖
  key))`; the server keeps only SHA-256 of that value. The id alone (which can reach access logs) gets
  `404`, exactly like an unknown id, so ids cannot be probed and nobody without the full link can read
  ciphertext, count a view or answer a quote. The header also makes the quote answer immune to cross-site
  requests (a custom header needs a CORS preflight, which the server never grants).
- **No enumeration.** A snapshot is built only from documents whose buyer is that customer. PDFs are
  fetched by `(link, document)`; a quote can be answered only if it was an open quote of that customer at
  the last update, is still valid (its date, in Gulf time) and is still `sent` (`409 quote_closed`
  otherwise, answered once). Saving a quote for another customer takes it off every other customer's
  open quotes in the same transaction, and the answer reads that list under a row lock, so a customer
  can never answer a quote that has moved to someone else.
- **The customer answers what they see.** Each quote on the page carries a `version` (the quote's last
  save) that the page sends back with the answer. If the quote was saved since (new price, lines or
  buyer, or sent again), the answer is refused with `409 quote_changed`; the page then reloads and shows
  the new version to answer again.
- **Public endpoints** are rate-limited (300 requests per hour per IP), answer `Cache-Control: no-store`
  and `X-Robots-Tag: noindex`; the page sets `noindex, nofollow` and `no-referrer` and loads nothing from
  third parties (the logo is inside the snapshot, fonts and code come from the app's own origin under its
  Content-Security-Policy). "Pay online" is a plain link to the payment provider.
- **Audit** (identifiers only, never amounts, names or files): `portal.created`, `portal.emailed`,
  `portal.revoked` with the member; `portal.viewed` (at most once an hour per link) and
  `portal.quote_answered` with the visitor's IP.

### When the page is updated (the trade-off)

The server can rebuild a page only while a request holds the company key:

- right away when one of the customer's documents is issued, paid, credited, refunded or gets a payment
  link, and when one of their quotes is sent, edited, answered or converted, in the member's (or API
  token's, or assistant's) own request;
- for every live link of the company in `POST /automation/run`, which the app calls whenever an
  accountant, admin or owner opens the company (and which a scheduler can call with an API token): this
  catches up payments synced from Stripe or bank feeds, plugin jobs, company profile and logo changes;
- with **Update** on the Portal tab, and before the link is emailed.

A rebuild never overwrites one made from newer books (`refreshed_at` is the time its books were read, and
the page and its PDFs are written together only over an older one), so a slow automation run cannot bring
back a quote moved to another customer or cancelled meanwhile.

If something changes and **no member has been online since** (for example the customer paid through
Stripe at night), the page keeps showing the last snapshot: the invoice still reads unpaid until someone
opens the company. The page always shows "Last updated …" with that time, so the customer can tell.
Payment links accept one payment each, so a stale "Pay online" button cannot be paid twice. Quote answers
do not wait: they are recorded and shown on the page immediately.

## Statement of account

Built on the server from the customer's issued documents, in each document's currency, exactly as the
ledger books receivables ([LEDGER.md](LEDGER.md)):

| Line | Amount |
| ---- | ------ |
| Invoice (issue date) | + total incl. VAT |
| Credit note (issue date) | − total incl. VAT |
| Payment received (payment date) | − amount |
| Refund of credit (payment date) | + amount |

The balance at the top uses the entire statement per currency. An overpayment remains a credit until
refunded. A payment link is shown only when its invoice amount due fits within the remaining balance.

Credit applied between an invoice and a credit note moves no money and is not a line: both documents
already count in full, as in the ledger. On the same day invoices come first, then credit notes, then
money. The page adds up the lines before the chosen period (opening balance) and within it (running and
closing balance); a negative balance is credit in the customer's favour. For documents in AED the
balances of all customers add up to account 1100 Receivables (accrual basis) for the same dates; foreign
currency documents are shown in their own currency (the ledger holds their AED value at the document
rate).

## API

Member endpoints (owner, admin, accountant; API tokens need the `read` scope to read, `write` to
create or update and `full` to revoke or email):

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/api/companies/:cid/customers/:id/portal` | – | `{ portal: Portal \| null, email_enabled }` |
| POST | `/api/companies/:cid/customers/:id/portal` | `{ expires_days?: number }` (1–365, `0` never; absent: 90 for a new link, unchanged for the live one) | `Portal`: creates the link or rebuilds the live one |
| DELETE | `/api/companies/:cid/customers/:id/portal` | – | 204; 404 when there is no link |
| POST | `/api/companies/:cid/customers/:id/portal/email` | `{ to?, cc?, subject?, message?, language?: "both"\|"en"\|"ar" }` | `{ ok, to, portal }`; `409 email_disabled`, `424 email_failed` \| `email_try_later` \| `email_unconfirmed` ([SALES.md](SALES.md)), `422` field errors as for document emails |

```ts
type Portal = { id: string; url: string; expires_at: string | null; views: number;
  last_viewed_at: string | null; refreshed_at: string; created_at: string };
```

Public endpoints (no session; header `X-Portal-Proof` required; `404` for an unknown id or a wrong
proof, `410 portal_gone` when revoked or expired):

| Method | Path | Returns |
| ------ | ---- | ------- |
| GET | `/api/portal/:id` | `{ nonce, data, expires_at, refreshed_at, answers: { quote_id, decision, at }[] }` |
| GET | `/api/portal/:id/files/:doc` | `{ nonce, data }`: the encrypted PDF |
| POST | `/api/portal/:id/quotes/:quote` | body `{ decision: "accepted" \| "declined", version }` (the quote's `version` from the snapshot) → `{ quote_id, decision }`; `409 quote_closed`, `409 quote_changed` (reload) |

The decrypted snapshot:

```ts
{ v: 1; generated_at: string; logo: string | null; customer: { name: string };
  seller: { name; legal_name_ar; trn; email; phone; website; brand_color };
  documents: { id; kind: "invoice" | "credit_note"; number; issue_date; due_date; currency; total; paid; due;
               status: "paid" | "partial" | "unpaid"; overdue: boolean; pay_url: string | null }[];
  quotes: { id; number; status: "sent" | "accepted" | "declined" | "expired" | "converted"; issue_date;
            valid_until; currency; total; version }[];
  statement: { date; kind: "invoice" | "credit_note" | "payment" | "refund" | "write_off" | "cheque" | "cheque_returned" | "retention";
               number; currency; amount }[];
  receipts: { id; number; kind: "receipt"; date; currency; amount; documents }[];
  subscriptions: { plan; currency; amount; frequency; interval; next_run: string | null; ends: string | null }[] }
  // subscriptions: the customer's live ones (docs/SALES.md "Subscriptions"), amount with VAT
```

`POST /api/companies/:cid/automation/run` reports `portal: { answers, refreshed }`.

## Limitations

- The page is a snapshot: see "When the page is updated" above.
- Every refresh decrypts the company's invoices once (like the dashboard) and a new link renders one PDF
  per document of the customer; a customer with thousands of documents makes the first link slow to
  create.
- The customer cannot change an answer to a quote in the portal; the team can change the quote's status.
- The statement covers documents issued in the app (and documents brought over at a migration or from a spreadsheet of
  open items, [MIGRATION.md](MIGRATION.md#open-items-from-a-spreadsheet), in full); opening balances entered only as a
  journal are not part of it. Staff statements, ageing and their PDFs use the same lines
  ([STATEMENTS.md](STATEMENTS.md)); an overpayment given back to the original payment is a refund line on both.
