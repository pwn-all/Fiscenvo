# Fiscenvo Sync for WooCommerce

Brings a WooCommerce store's paid orders into the books: each paid order becomes one **draft invoice**,
with the 5% UAE VAT worked out from what the buyer paid. Each refund becomes a **draft credit note**. With
the *Issue invoices* setting on (and the permission granted) it also issues the invoice drafts. The
booking is the same as the [Shopify plugin](shopify.md)'s: both use the shared logic in
[`plugins/sales-core`](../../plugins/sales-core).

Source: [`plugins/woocommerce`](../../plugins/woocommerce) (id `ae.fiscenvo.woocommerce`, MIT). Contract:
[PLUGINS.md](../PLUGINS.md).

## What it books

| WooCommerce | Fiscenvo |
| --- | --- |
| Order *Processing* or *Completed* | One draft invoice, in AED, billed to the customer named in the settings. Date: the day it was paid (`date_paid_gmt`, else created) in Dubai (UTC+4), so an order paid at 22:00 GMT on 31 December falls in January. Notes: the order number and WooCommerce id |
| Product line | One line: quantity and the line total after coupons, plus its tax. Goods (`G`) when the order has a shipping line, a service (`S`) when it has none (downloads, bookings) |
| Shipping line | One service line `Delivery: <method>` at its total plus tax (free delivery and pickup are left out) |
| Fee line | One service line `Fee: <name>` (gift wrap, a payment surcharge) |
| Refund of a booked order | A draft credit note for that invoice, once per refund, reason *WooCommerce order #1001, refund #1101 of AED 52.50* |
| Order *Refunded* before it was booked | Remembered, nothing booked |
| *Pending payment*, *On hold*, *Failed*, *Cancelled*, drafts | Not read |
| Order in another currency (a multi-currency extension), VAT rate other than 5%, a tax line without its rate (orders from before WooCommerce 3.7), a negative fee | Not booked: a task *Book WooCommerce order #… by hand* |

**VAT.** WooCommerce keeps every line's total without tax (`total`) and its tax (`total_tax`) apart,
whether the store's prices include tax or not, so what the buyer paid for a line is the sum of the two.
The order's tax lines give each rate (`rate_percent`): only 5% is booked automatically. For a
VAT-registered company:

| Line | Category | Net amount sent to Fiscenvo |
| --- | --- | --- |
| Tax charged by WooCommerce | `S` 5% | VAT-inclusive split (below) |
| No tax charged, delivered in the UAE (or no delivery address) | `S` 5% | VAT-inclusive split: a registered supplier's price is deemed to include VAT |
| No tax charged, delivered outside the UAE | `Z` (export) | what was paid |

With *Not registered for VAT* ticked, every line is `O` at what was paid.

The VAT-inclusive split is the one described for [Shopify](shopify.md#what-it-books): the VAT is taken once
from the standard-rated total (round(paid × 5 / 105)), the net shared over the lines in proportion, so the
draft totals what was paid (one fil above for the totals no net amount can reach). A draft that differs by
more than one fil from the order's total is never issued and gets a task *Check the draft for …*.

**HS codes.** PINT AE needs a customs tariff (HS) code on every goods line. WooCommerce has no HS code
field of its own, so goods lines take the *Default HS code* setting; without it the run stops with a
message until it is filled in.

**Issuing, refunds, fees and once-only booking** work as for [Shopify](shopify.md): issuing is off by
default and needs the critical permission `sales.issue`; a sale to a consumer customer is issued as a
simplified tax invoice ([E-INVOICING.md](../E-INVOICING.md#sales-to-consumers-b2c)). A refund of the whole
order credits all the invoice's lines, a partial one is one line for the amount, VAT split out, reason
*consideration altered* (`DL8.61.1.C`, Federal Decree-Law 8/2017 Art. 61); you review and issue credit notes
yourself. A task replaces the credit note when the invoice is still a draft or the order's lines differ in
VAT category. Payment-gateway fees are not booked: book them from the gateway's statements.

**Once and only once.** The plugin keeps a map of WooCommerce order ids in its storage and saves each step
before the next. Each request asks for orders modified since the last one it handled
(`modified_after`, `orderby=modified`, oldest first), starting one second earlier because WooCommerce's
filter is exclusive and a bulk action gives many orders the same second; orders already handled are
skipped. A refund changes its order's modified date, so refunds of booked orders are seen when they happen.
After an interruption the host recognizes existing drafts by the order and refund IDs.
The plugin retries outstanding review tasks on the next sync.
The plugin asks only for the fields it books (`_fields`): no buyer names, emails, phones or addresses
besides the delivery country and state.

## Setup

1. **Customer.** In Fiscenvo, create the customer the store's sales are billed to, with a distinctive
   name (for example *Online store customers*, kind *individual*, your address).
2. **REST API key.** In WordPress: *WooCommerce → Settings → Advanced → REST API → Add key*, a description
   (*Fiscenvo*), a user who can manage WooCommerce, **Permissions: Read**. Copy the **Consumer key**
   (`ck_…`) and **Consumer secret** (`cs_…`); the secret is shown once. The store needs WooCommerce 5.8 or
   later (`modified_after`), HTTPS, and permalinks other than *Plain* (*Settings → Permalinks*): the plugin
   calls `https://<store>/wp-json/wc/v3/orders` with HTTP Basic auth, as WooCommerce documents for HTTPS.
3. **Install** the package (Settings → Plugins → *Add plugin*) and tick the permissions below. Its
   manifest asks for `net:*`, the site template: the dialog asks for your store's site (`shop.example.com`)
   and grants that one host only; Fiscenvo refuses a call to any other site, an IP address or a local
   name. For another store, change the site under the same consent rules (the plugin's memory of booked
   orders belongs to the old store, so uninstalling and installing again is cleaner). Background sync
   needs `PLUGIN_KEY` on the server; without it, use the Sync button.
4. **Settings:** store URL (`https://shop.example.com`, or `https://example.com/shop` for WordPress in a
   folder; the site you allowed at install), consumer key and secret, the customer's exact name, *Import
   orders from* (`YYYY-MM-DD`, Dubai date of payment; earlier orders are left alone), *Default HS code*,
   *Not registered for VAT* if that is the case, *Issue invoices* if wanted. Secrets are write-only: the
   page shows only whether each is set.
5. **Optional webhook.** The plugin page shows the address of its `order_updated` webhook. In WordPress:
   *WooCommerce → Settings → Advanced → Webhooks → Add webhook*, status *Active*, topic **Order updated**,
   delivery URL that address, a **Secret** of your own (copy it into the plugin's *Webhook secret*), API
   version *WP REST API Integration v3*. WooCommerce signs each delivery with `X-WC-Webhook-Signature`
   (base64 of HMAC-SHA256 over the raw body with the secret); the plugin checks it in constant time and a
   valid one starts a sync at once. The body itself is not used, so nothing in it is trusted. A sync that
   fails (the store does not answer) fails the webhook's job, which Fiscenvo tries three times.
   WooCommerce's unsigned ping when the webhook is saved is answered and ignored.
6. Press **Sync WooCommerce orders** on the dashboard. The message, and the dashboard widget, show what
   the run did and why it stopped, if it did.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `net:*` | yes | The store's REST API (the orders). Granted as your store's site only |
| `customers.read` | yes | Finds the customer named in the settings |
| `sales.write` | yes | Creates the draft invoices and the draft credit notes |
| `crm.write` | yes | A task per order to book by hand and per refund it cannot credit itself |
| `secrets.store` | yes | The consumer key and secret and the webhook secret |
| `ui.extend` | yes | The Sync button and the widget |
| `jobs.background` | no | Sync every 30 minutes |
| `webhooks.receive` | no | Sync when WooCommerce reports a changed order |
| `sales.issue` (critical) | no | Issue the drafts when *Issue invoices* is on |

## Terms and licence

WooCommerce is open-source software under the GPL
([licence](https://github.com/woocommerce/woocommerce/blob/trunk/license.txt)), installed on the merchant's
own site; its REST API is part of it and documented for third-party clients
([REST API docs](https://woocommerce.github.io/woocommerce-rest-api-docs/),
[developer docs](https://developer.woocommerce.com/docs/apis/rest-api/)), with keys the store owner creates
and can revoke. There are no separate API terms. This plugin talks to the store over HTTP and contains no
WooCommerce code, so it is not a derivative work and stays MIT like the other plugins. Woo's
[trademark guidelines](https://woocommerce.com/trademark-guidelines/) let a product describe its
compatibility as *<name> for WooCommerce* but not carry the mark in its own name, hence the name
*Fiscenvo Sync for WooCommerce*.

## Limitations

- One store per install (the site named at install), WooCommerce 5.8 or later, pretty permalinks.
- Orders in AED only; another currency becomes a task.
- Goods and services are told apart per order (a shipping line or not): a virtual product bought together
  with goods is booked as goods. Gift cards sold through an extension are booked as ordinary lines: move
  them to *out of scope* on the draft.
- The plugin remembers 1,000 orders. Older ones are forgotten and their later refunds are not followed up;
  it never books a forgotten order again.
- An order cancelled after it was booked is not credited unless it is refunded in WooCommerce.
- Up to 60 changes (drafts, issues, credit notes, tasks) per run and 15 requests of 50 orders; the rest
  follows in the next run.
- Not checked against a live store: there are no store credentials in this project's tests; the request,
  the parsing, the paging and the signature check are tested against the documented shapes
  (`plugins/woocommerce/fixtures`).
