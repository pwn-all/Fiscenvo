# Shopify plugin

Brings a Shopify shop's paid orders into the books: each paid order becomes one **draft invoice**, with
the 5% UAE VAT worked out from the shop's prices. Refunds become tasks to issue a credit note. With the
*Issue invoices* setting on (and the permission granted) it also issues the drafts.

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
| Refund of a booked order | A task *Credit note: Shopify order #1001, refund of AED 52.50 on 2026-12-07*, once per refund |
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
not issue stays a draft and the reason is shown in the last-run status. **Today that is every sale to a
consumer:** every document Fiscenvo issues is a PINT AE e-invoice, which needs the buyer's TIN, and B2C
supplies (out of scope of e-invoicing) have no simplified tax invoice in Fiscenvo yet. Drafts are not in
the VAT return; the return lists them under `drafts_in_period`.

**Refunds and returns.** Fiscenvo has no operation that lets a plugin create a credit note, so each refund
of a booked order becomes a task linked to the customer, with the draft's id. Issue the credit note from
that invoice (or correct the draft if it was never issued).

**Fees.** Not booked. Shopify bills its subscription, app and transaction fees on its own invoices (from
outside the UAE: reverse charge) and Shopify Payments deducts processing fees from payouts. Book those
from the bills and payout statements as expenses; booking them per order would count them twice and the
VAT treatment depends on the bill.

**Once and only once.** The plugin keeps a map of Shopify order ids in its storage. Every step (draft,
issue, each task) is saved before the next, so a run stopped anywhere continues where it was; a second
run at the same time (the button during a background run) merges its map with the stored one and
re-checks it before creating a draft. Each run asks Shopify for orders updated since the last one it
handled (`updated_at`, sorted by update time), so refunds of booked orders are seen when they happen.

## Setup

1. **Customer.** In Fiscenvo, create the customer the shop's sales are billed to, with a distinctive
   name (for example *Shopify customers*, kind *individual*, your shop's address).
2. **Shopify app.** Apps made in the Shopify admin can no longer be created; existing ones keep working.
   - New: in the [Dev Dashboard](https://dev.shopify.com/dashboard) create an app in the organisation
     that owns the shop. In its version select the scopes `read_orders` and `read_products` (for HS
     codes). Under *Settings → Access requests → Protected customer data access* request access to
     protected customer data (orders are customer data; the plugin reads no names, emails, phones or
     addresses, only the delivery country). Release the version and install the app on the shop. Copy
     the **Client ID** and **Client secret** from the app's settings. The plugin exchanges them for a
     24-hour token on each run (client credentials grant, which works only for a shop in the app's own
     organisation) and stores no token.
   - Existing admin-made app: copy its **Admin API access token** and its **API secret key** (the
     secret is only needed for the webhook).
3. **A package for your shop.** A plugin may only call the hosts its signed manifest lists, by exact
   name, and every shop has its own (`your-store.myshopify.com`). In
   [`plugins/shopify/manifest.json`](../../plugins/shopify/manifest.json) replace
   `net:your-store.myshopify.com` with your shop's domain, then build and pack it:

   ```sh
   cd plugins/shopify && cargo build --release --target wasm32-unknown-unknown
   fiscenvo-plugin pack manifest.json target/wasm32-unknown-unknown/release/shopify.wasm publisher.key > shopify.fpk
   fiscenvo-plugin verify shopify.fpk
   ```

   Signed with your own key the package is from an *unverified publisher* unless the server's operator
   adds your public key to `PLUGIN_TRUSTED_KEYS`; only an owner can install it. The *Shop domain* setting
   must be the same host: a call to any other is refused by Fiscenvo.
4. **Install** it (Settings → Plugins → *Add plugin*) and tick the permissions below. Background sync
   needs `PLUGIN_KEY` on the server; without it, use the Sync button.
5. **Settings:** shop domain, client ID and client secret (or the access token), the customer's exact
   name, *Import orders from* (`YYYY-MM-DD`, Dubai date; earlier orders are left alone), *Default HS code*,
   *Not registered for VAT* if that is the case, *Issue invoices* if wanted.
6. **Optional webhook.** The plugin page shows the address of its `orders_paid` webhook. Subscribe the
   topic `orders/paid` to it in the app's configuration (`shopify.app.toml`:
   `[[webhooks.subscriptions]]`, `topics = ["orders/paid"]`, `uri = "<address>"`, then
   `shopify app deploy`). Each call is checked against `X-Shopify-Hmac-Sha256` (HMAC-SHA256 of the raw
   body with the client secret, compared in constant time); a valid one starts a sync at once. The body
   itself is not used, so nothing in it is trusted.
7. Press **Sync Shopify orders** on the dashboard. The message, and the dashboard widget, show what the
   run did and why it stopped, if it did.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `net:<your shop>.myshopify.com` | yes | The shop's Admin API: the token and the orders (GraphQL `2026-10`) |
| `customers.read` | yes | Finds the customer named in the settings |
| `sales.write` | yes | Creates the draft invoices |
| `crm.write` | yes | A task per refund and per order to book by hand |
| `secrets.store` | yes | The client secret or access token |
| `ui.extend` | yes | The Sync button and the widget |
| `jobs.background` | no | Sync every 30 minutes |
| `webhooks.receive` | no | Sync when Shopify reports a paid order |
| `sales.issue` (critical) | no | Issue the drafts when *Issue invoices* is on |

## Limitations

- One shop per package and install (the host is fixed in the signed manifest).
- Shops in AED only; amounts are the shop's, not the buyer's presentment currency.
- Orders with more than 20 product lines, more than 5 shipping lines or more than 10 refunds: the extra
  ones are not read (the first case becomes a *book by hand* task). This keeps each request under
  Shopify's query cost limit of 1,000 points; a throttled run stops and the next one continues.
- `read_orders` sees the last 60 days only: set *Import orders from* within them.
- The plugin remembers 1,000 orders. Older ones are forgotten and their later refunds are not followed
  up; it never books a forgotten order again.
- Up to 60 changes (drafts, issues, tasks) per run; the rest follows in the next run.
- Duties and Shopify Markets' cross-border fields are not handled.
- Not checked against a live shop: there are no Shopify credentials in this project's tests; the request,
  the parsing and the signature check are tested against the documented shapes.
