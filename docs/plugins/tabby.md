# Tabby payments

Customers pay an invoice in instalments with Tabby (UAE, AED). Tabby's checkout session expires 20 minutes
after it is made, so the plugin is an **on-demand** payment provider: *Pay online* on the invoice gives a
lasting Fiscenvo pay link (printed on the PDF, sent by email, behind the share page's *Pay* button). Each
click on *Pay with Tabby* there opens a fresh Tabby checkout for the amount due at that moment.

## How it works

1. `payment_create` (`POST https://api.tabby.ai/api/v2/checkout`): amount due (decimal string, AED), one
   item for the whole amount (VAT included, so the lines add up), `order.reference_id` = invoice number,
   buyer name, email and mobile number from the customer frozen on the invoice, shipping address from the
   customer's address (default city and zip `00000` when missing), `buyer_history.registered_since` = when
   the customer was added to the books, `lang` = the pay page's language, and success / cancel / failure
   URLs = the Fiscenvo pay page with `?result=…`. A `rejected` session shows the customer that Tabby cannot
   approve it.
2. `payment_status` (`GET /api/v2/payments/{id}`): `AUTHORIZED` (no capture yet) → `authorized`;
   `CLOSED` with captures → `paid` (the captured sum, dated on the capture in UAE time); `CLOSED` without a
   capture → `closed` (cancelled); `REJECTED`, `EXPIRED` → themselves; `CREATED` → `pending`; `AUTHORIZED`
   with a partial capture made in the dashboard → `partially_captured`. New sessions wait for Tabby
   to close the payment. The amount captured then reduces the balance for the next session.
3. Fiscenvo checks an `authorized` payment like any payment (currency, date, never above the amount due)
   and only then calls `payment_capture` (`POST /api/v2/payments/{id}/captures`, the full amount,
   `reference_id = capture-<payment id>` so a retry never captures twice; a refused capture falls back to
   reading the payment). The payment is recorded once Tabby reports it `CLOSED`.

Captures happen when the customer comes back to the pay page, or when a member opens the invoice, the
invoice list or the dashboard. Tabby leaves an authorised payment untouched for 21 days (then may capture
it itself, which Fiscenvo then records), so no webhook is used.

## Refunds

With `payments.refund` granted, *Record refund* → *Refund to* on a credit note for an invoice paid through
Tabby refunds that payment ([Refunds to the original payment](../PLUGINS.md#refunds-to-the-original-payment)):

- The plugin reads the payment (`GET /api/v2/payments/{id}`) and, unless a refund carrying Fiscenvo's
  refund id is already listed there, asks Tabby's
  [refund API](https://docs.tabby.ai/api-reference/payments/refund-a-payment): `POST
  /api/v2/payments/{id}/refunds` with the amount as a decimal string (`"250.00"`), `reference_id` =
  Fiscenvo's refund id and the credit note's reason when it has one.
- `reference_id` is Tabby's idempotency key ("a retry with the same `reference_id` will not create a
  second capture or refund", [payment processing](https://docs.tabby.ai/pay-in-4-custom-integration/payment-processing)),
  and the plugin looks it up on the payment before asking, so asking again never refunds twice.
- Tabby refunds at once: a refund listed on the payment is `refunded`, with Tabby's refund id as its
  reference. Full and partial refunds, several per payment up to what was captured, only for a `CLOSED`
  (captured) payment and within 180 days of it. A refusal (400, 401, 403, 404, or 409 such as "payment is
  disputed" when the refund is not on the payment) fails it with Tabby's reason; any other answer leaves
  it pending and Fiscenvo asks again.
- The payment must be in the credit note's currency (AED).

## Setup

1. In the Tabby Merchant Dashboard (merchant.tabby.ai) or from your Tabby account manager: your **test
   secret key** (`sk_test_…`) and **merchant code**. Live keys (`sk_…`) come after Tabby's QA review of the
   integration (their full testing checklist).
2. Fiscenvo needs `PLUGIN_KEY` (background work) and the right public URL: the pay link and Tabby's return
   URLs are built from it.
3. Build, sign and upload (see below), tick the permissions, then on the plugin page set the secret key,
   the merchant code, the environment (`test` or `live`, must match the key: a test key never runs as
   live), optionally the item category (default `Services`) and the default city (default `Dubai`).
4. Customers need a name, an email and a **mobile number** on their record: Tabby asks for all three.
5. On an issued AED invoice: *Pay online* → provider *Tabby payments* → *Create*. Test with
   `otp.success@tabby.ai`, phone `+971500000001`, OTP `8888` (Tabby's testing credentials).

## Permissions

| Permission | Why |
| --- | --- |
| `payments.provider` | Open checkouts, capture authorised payments, report them so Fiscenvo records them |
| `payments.refund` (optional) | Refund a Tabby payment when a member refunds a credit note to it (critical: an owner grants it) |
| `jobs.background` | The customer clicks Pay while nobody from the company is signed in; the plugin has no schedules or events |
| `secrets.store` | The Tabby secret key, readable by this plugin only |
| `net:api.tabby.ai` | Tabby's UAE API |
| `net:checkout.tabby.ai` | Tabby's checkout page the customer is sent to (never called; Fiscenvo only allows links to granted hosts) |

## Limitations

- UAE and AED only (`api.tabby.ai`); KSA (`api.tabby.sa`, SAR) is not offered.
- One line per checkout ("Invoice <number>"), not the invoice's items.
- Cancellations and disputes: in the Tabby dashboard; Fiscenvo does not book them. A refund made in the
  dashboard is not booked either: record it on the credit note by hand.
- An authorised payment above the amount due (a second session paid after a manual payment) is not
  captured: Fiscenvo writes `payments.overpayment_skipped` to the audit log; close it in the dashboard.
- Every session of an invoice uses the invoice number as `order.reference_id`.
- No promo snippets or eligibility pre-check: a customer Tabby rejects learns it on the pay page.

## Not verified without a Tabby account

Everything that talks to Tabby was tested only against the examples in Tabby's documentation: whether
Tabby accepts this exact payload (phone formats, `registered_since` as Fiscenvo's timestamp, zip `00000`,
`meta`), the query string Tabby appends to the return URLs, the capture response and its error bodies,
live versus test key behaviour, and rate limits (10 sessions per 10 seconds on test keys). For refunds:
Tabby's refund response has no published example (the plugin reads the documented payment schema with
its `refunds`), and what Tabby answers to a `reference_id` it has seen before is not documented (the
plugin looks it up first, and after a 409).

## Build, sign, verify


```sh
cargo test
cargo build --release --target wasm32-unknown-unknown
fiscenvo-plugin keygen > /secure/place/publisher.key   # once; never commit it
fiscenvo-plugin pack manifest.json target/wasm32-unknown-unknown/release/tabby.wasm /secure/place/publisher.key > tabby.fpk
fiscenvo-plugin verify tabby.fpk
```
