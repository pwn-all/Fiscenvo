# Shopify plugin

Brings a Shopify shop's paid orders into the books: each paid order becomes one **draft invoice**, with
the 5% UAE VAT worked out from the shop's prices. Each refund becomes a **draft credit note**. With the
*Issue invoices* setting on (and the permission granted) it also issues the invoice drafts.

Source: [`plugins/shopify`](../../plugins/shopify), with the shared booking logic in
[`plugins/sales-core`](../../plugins/sales-core). Contract: [PLUGINS.md](../PLUGINS.md).

## What it books

| Shopify | Fiscenvo |
| --- | --- |
| Order paid (`PAID` or `PARTIALLY_REFUNDED`) | One draft invoice, in AED, billed to the customer named in the settings. Date: the order's processed date in Dubai (UTC+4), so an order at 22:00 UTC on 31 December falls in January. Notes: the order number and Shopify id |
| Product line | One line: quantity, unit price after every discount allocated to it (line and order discounts), goods (`G`) when it ships, service (`S`) when it does not |
| Shipping line | One service line `Delivery: <title>` at the price after shipping discounts (free delivery is left out) |
| Gift card sold | An out-of-scope line (`O`): a voucher is taxed when it is redeemed, not when it is sold |
| Tip | Left out: not a sale of the shop's goods |
| Refund of a booked order | A draft credit note for that invoice, once per refund, reason *Shopify order #1001, refund of AED 52.50 on 2026-12-07* (see below) |
| Order refunded in full or cancelled before it was booked, test order | Remembered, nothing booked |
| VAT rate other than 5%, more than 20 lines, a discount above its line's price | Not booked: a task *Book Shopify order #… by hand* |

**VAT.** Shopify's amounts are taken in the shop's currency (`shopMoney`), which must be AED. For each
line the plugin first works out what the buyer paid: the price after discounts, plus Shopify's tax lines
when the shop's prices exclude tax. Then, for a VAT-registered company:

| Line | Category | Net amount sent to Fiscenvo |
| --- | --- | --- |
| VAT charged by Shopify | `S` 5% | VAT-inclusive split (below) |
| No VAT charged, delivered in the UAE | `S` 5% | VAT-inclusive split: a registered supplier's price is deemed to include VAT |
| No VAT charged, delivered outside the UAE | `Z` (export) | what was paid |
| Gift card | `O` | what was paid |

With *Not registered for VAT* ticked, every line is `O` at what was paid.

The VAT-inclusive split matches the way Fiscenvo computes an invoice: Fiscenvo charges
round(5% × Σ net) on the whole document, so the plugin takes the VAT once from the standard-rated total
(round(paid × 5 / 105)) and shares the net out over the lines in proportion (largest remainder), with unit
prices to four decimals that multiply back to each line's net. The draft then totals exactly what was
paid, except for totals that no net amount can reach (one in 21: for example AED 0.10), which end one fil
above. A draft that differs by more than one fil from the order's total (minus tips) is never issued and
gets a task *Check the draft for …*.

**HS codes.** PINT AE needs a customs tariff (HS) code on every goods line, and Fiscenvo refuses a draft
without one. The plugin uses the product's own code (Shopify: product → variant → *Customs information*,
`harmonizedSystemCode`, needs the `read_products` scope) and otherwise the *Default HS code* setting.
When a goods line has neither, the run stops with a message until the setting is filled in.

**Issuing.** Off by default. Issuing gives the invoice its legal number and cannot be undone, so it needs
the critical permission `sales.issue` and the *Issue invoices* setting. From the Sync button the member is
asked to confirm; in the background it is logged as a critical plugin action. A draft that Fiscenvo will
not issue stays a draft and the reason is shown in the last-run status. Sales billed to a **consumer**
customer (kind *individual*, no TRN or TIN, as in the setup below) are issued as simplified tax invoices:
numbered and in the VAT return, but not e-invoices, so they are never sent to your e-invoicing provider
([E-INVOICING.md](../E-INVOICING.md#sales-to-consumers-b2c)). Drafts are not in the VAT return; the
return lists them under `drafts_in_period`.

**Refunds and returns.** Each refund of a booked order becomes a **draft credit note** of its invoice
(`create_credit_note_draft`), once. A refund of the whole order credits all the invoice's lines; a partial
refund is one line for the amount refunded, VAT split out as above, in the VAT category all the order's
lines share (as goods with their HS code, services, or both). Reason: *consideration altered*
(`DL8.61.1.C`); change it on the draft if the goods came back. You review and issue credit notes
yourself: the plugin never issues them. A task replaces the credit note when the invoice is still a draft
(correct or delete it instead), when the order's lines differ in VAT category or HS code (a gift card
with goods: which part was refunded is unknown), or when Fiscenvo refuses the note.

**Fees.** Not booked. Shopify bills its subscription, app and transaction fees on its own invoices (from
outside the UAE: reverse charge) and Shopify Payments deducts processing fees from payouts. Book those
from the bills and payout statements as expenses; booking them per order would count them twice and the
VAT treatment depends on the bill.

**Once and only once.** The plugin keeps a map of Shopify order ids in its storage. Every step (draft,
issue, each credit note or task) is saved before the next, so a run stopped anywhere continues where it was.
Runs never overlap: Fiscenvo runs one at a time per install (the button answers "already running" during a
background run, which waits its turn), and the plugin still re-reads its map before each change. Each run
asks Shopify for orders updated since the last one it handled (`updated_at`, sorted by update time), so
refunds of booked orders are seen when they happen. A search a run cannot finish (it reads 15 pages of 3
orders) continues at Shopify's page cursor in the next run, so a bulk change of many orders in the same
second is read to the end.

## Setup

1. **Customer.** In Fiscenvo, create the customer the shop's sales are billed to, with a distinctive
   name (for example *Shopify customers*, kind *individual*, your shop's address).
2. **Shopify app.** Apps made in the Shopify admin can no longer be created; existing ones keep working.
   - New: in the [Dev Dashboard](https://dev.shopify.com/dashboard) create an app in the organisation
     that owns the shop. In its version select the scopes `read_orders` and `read_products` (for HS
     codes). Under *Settings → Access requests → Protected customer data access* request access to
     protected customer data (orders are customer data; the plugin reads no names, emails, phones or
     street addresses, only the delivery country and province). Release the version and install the app on the shop. Copy
     the **Client ID** and **Client secret** from the app's settings. The plugin exchanges them for a
     24-hour token on each run (client credentials grant, which works only for a shop in the app's own
     organisation) and stores no token.
   - Existing admin-made app: copy its **Admin API access token** and its **API secret key** (the
     secret is only needed for the webhook).
3. **Install** the package (Settings → Plugins → *Add plugin*) and tick the permissions below. The same
   package serves every shop: its manifest asks for `net:*.myshopify.com`, a host template, so the
   dialog asks for your shop's name (`your-store` in `your-store.myshopify.com`) and grants that one site
   only; a call to any other shop is refused by Fiscenvo. For another shop, uninstall and install it again
   (the plugin's memory of booked orders belongs to the old shop). Background sync needs `PLUGIN_KEY` on
   the server; without it, use the Sync button.
4. **Settings:** shop domain (the shop you allowed at install), client ID and client secret (or the access
   token), the customer's exact
   name, *Import orders from* (`YYYY-MM-DD`, Dubai date; earlier orders are left alone), *Default HS code*,
   *Not registered for VAT* if that is the case, *Issue invoices* if wanted.
5. **Optional webhook.** The plugin page shows the address of its `orders_paid` webhook. Subscribe the
   topic `orders/paid` to it in the app's configuration (`shopify.app.toml`:
   `[[webhooks.subscriptions]]`, `topics = ["orders/paid"]`, `uri = "<address>"`, then
   `shopify app deploy`). Each call is checked against `X-Shopify-Hmac-Sha256` (HMAC-SHA256 of the raw
   body with the client secret, compared in constant time); a valid one starts a sync at once. The body
   itself is not used, so nothing in it is trusted. A sync that fails (Shopify does not answer) fails the
   webhook's job, which Fiscenvo tries three times.
6. Press **Sync Shopify orders** on the dashboard. The message, and the dashboard widget, show what the
   run did and why it stopped, if it did.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `net:*.myshopify.com` | yes | The shop's Admin API: the token and the orders (GraphQL `2026-10`). Granted as your shop's site only |
| `customers.read` | yes | Finds the customer named in the settings |
| `sales.write` | yes | Creates the draft invoices and the draft credit notes |
| `crm.write` | yes | A task per order to book by hand and per refund it cannot credit itself |
| `secrets.store` | yes | The client secret or access token |
| `ui.extend` | yes | The Sync button and the widget |
| `jobs.background` | no | Sync every 30 minutes |
| `webhooks.receive` | no | Sync when Shopify reports a paid order |
| `sales.issue` (critical) | no | Issue the drafts when *Issue invoices* is on |

## Limitations

- One shop per install (the site named at install).
- Shops in AED only; amounts are the shop's, not the buyer's presentment currency.
- Orders with more than 20 product lines, more than 5 shipping lines or more than 10 refunds: the extra
  ones are not read (the first case becomes a *book by hand* task). This keeps each request under
  Shopify's query cost limit of 1,000 points; a throttled run stops and the next one continues.
- `read_orders` sees the last 60 days only: set *Import orders from* within them.
- The plugin remembers 1,000 orders. Older ones are forgotten and their later refunds are not followed
  up; it never books a forgotten order again.
- Up to 60 changes (drafts, issues, credit notes, tasks) per run; the rest follows in the next run.
- After an interruption the host recognizes existing drafts by the order and refund IDs.
  The plugin retries outstanding review tasks on the next sync.
- Duties and Shopify Markets' cross-border fields are not handled.
- Not checked against a live shop: there are no Shopify credentials in this project's tests; the request,
  the parsing and the signature check are tested against the documented shapes.
