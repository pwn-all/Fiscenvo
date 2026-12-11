# Tamara payments

Customers pay an invoice in instalments with Tamara (UAE, AED). A Tamara checkout lasts 30 minutes, so the
plugin is an **on-demand** payment provider: *Pay online* on the invoice gives a lasting Fiscenvo pay link
(printed on the PDF, sent by email, behind the share page's *Pay* button). Each click on *Pay with Tamara
payments* there opens a fresh Tamara checkout for the amount due at that moment.

## How it works

1. `payment_create` (`POST /checkout`): `total_amount` = amount due (AED, a JSON number), zero shipping
   and tax (the amount includes VAT), one item for the whole amount (`sku` and `reference_id` = invoice
   number), `order_reference_id` and `order_number` = invoice number, consumer first and last name (the
   name split at its last space), email and mobile number from the customer frozen on the invoice,
   shipping and billing address from the customer's address (`region` = the emirate; default city when
   missing), `country_code AE`, `locale` from the pay page (`en_US` / `ar_SA`), `platform: Fiscenvo`,
   `risk_assessment` with `account_creation_date` = when the customer was added to the books and no order
   history, and success / failure / cancel URLs = the Fiscenvo pay page with `?result=…`. No
   `payment_type`: the account's single checkout lets the customer choose.
2. `payment_status` (`GET /orders/{order_id}`): `approved` and `authorised` → `authorized`;
   `fully_captured` (also refunded later) → `paid` with `captured_amount`, dated on the capture's
   `shipped_at` (UAE time); `new` → `pending`; `declined`, `expired`, `canceled`, `updated`,
   `partially_captured` → themselves (not recorded).
3. Fiscenvo checks an `authorized` order like any payment (currency, date, never above the amount due)
   and only then calls `payment_capture`: authorise an `approved` order (`POST /orders/{id}/authorise`),
   capture an `authorised` one (`POST /payments/capture`, the full amount, `shipped_at` = the time
   Fiscenvo gives, `shipping_company` "Invoice (no shipment)"), then read the order: recorded once
   `fully_captured`.
4. Optional webhook (`on_webhook`): on `order_approved`, verified with the notification token (the
   `Authorization: Bearer` HS256 JWT, compared in constant time), the plugin authorises the order at once
   if Tamara's API still says `approved`. Nothing is recorded there.

**Tamara cancels an approved order that is not authorised within 72 hours.** Without the webhook the order
is authorised when the customer comes back to the pay page or a member opens the invoice, the invoice list
or the dashboard. Configure the webhook, or ask Tamara to enable auto-authorisation, so a customer who
closes the browser before coming back never loses their order. Tamara auto-captures an authorised order
after 21 days; Fiscenvo then records it.

## Setup

1. Tamara issues a sandbox account with an **API token**, a **notification token** and a public key
   (unused here); live tokens come after Tamara verifies the integration (their go-live checklist).
2. Fiscenvo needs `PLUGIN_KEY` (background work) and the right public URL: the pay link and Tamara's return
   URLs are built from it.
3. Build, sign and upload (see below). Tick the permissions: for sandbox tests the two sandbox sites, and
   `webhooks.receive` for the webhook. On the plugin page set the API token, the notification token, the
   environment (`sandbox` or `live`) and optionally the default city (default `Dubai`).
4. Webhook: in the Tamara Partners Portal → Settings → General Settings → Webhooks → *Add webhooks*: type
   *Order*, events at least *Approved*, URL = the plugin's webhook address shown on its Fiscenvo plugin page
   (`…/api/plugin-hooks/<install>/notify/<secret>`).
5. Customers need a name, an email and a **mobile number** (at most 13 characters once spaces are
   removed) on their record.
6. On an issued AED invoice: *Pay online* → provider *Tamara payments* → *Create*. Sandbox: any well-formed
   UAE mobile number succeeds, `526422337` is declined, the OTP is shown on screen.

## Permissions

| Permission | Why |
| --- | --- |
| `payments.provider` | Open checkouts, authorise and capture orders, report them so Fiscenvo records them |
| `jobs.background` | The customer clicks Pay while nobody from the company is signed in |
| `secrets.store` | The API token and the notification token, readable by this plugin only |
| `net:api.tamara.co` | Tamara's live API |
| `net:checkout.tamara.co` | Tamara's live checkout page (never called; Fiscenvo only allows links to granted hosts) |
| `net:api-sandbox.tamara.co` (optional) | Tamara's sandbox API |
| `net:checkout-sandbox.tamara.co` (optional) | Tamara's sandbox checkout page (never called) |
| `webhooks.receive` (optional) | Tamara's `order_approved` notification, to authorise within 72 hours |

## Limitations

- UAE and AED only; other GCC countries and currencies are not offered.
- One line per checkout ("Invoice <number>"), not the invoice's items; every session of an invoice uses
  the invoice number as `order_reference_id`.
- Refunds, cancellations and disputes: in the Tamara Partners Portal; Fiscenvo does not book them.
- An authorised order above the amount due is not captured: Fiscenvo writes
  `payments.overpayment_skipped` to the audit log; cancel it in the portal.
- A partial capture or partial cancellation made in the portal is not recorded.

## Not verified without a Tamara account

Everything that talks to Tamara was tested only against the examples in Tamara's documentation. In
particular: the sandbox checkout host (`checkout-sandbox.tamara.co` is not in the documentation: if the
sandbox `checkout_url` is on another host, Fiscenvo refuses the link and the manifest must name that host),
whether Tamara accepts an empty `line2`, the same `order_reference_id` for several checkouts, a checkout
without `payment_type`, the risk fields as sent, amounts as JSON numbers, the capture's `shipping_company`
text, what Tamara appends to the return URLs, and the exact form of the notification token (verified here
against the standard HS256 example only; claims such as expiry are not checked: the plugin has no clock,
and a replayed notification can only authorise an order Tamara still reports `approved`).

## Build, sign, verify


```sh
cargo test
cargo build --release --target wasm32-unknown-unknown
fiscenvo-plugin keygen > /secure/place/publisher.key   # once; never commit it
fiscenvo-plugin pack manifest.json target/wasm32-unknown-unknown/release/tamara.wasm /secure/place/publisher.key > tamara.fpk
fiscenvo-plugin verify tamara.fpk
```
