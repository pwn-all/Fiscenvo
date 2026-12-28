# Paymennt payments

Card payments through **Paymennt**. *Pay online* on an issued invoice creates a Paymennt payment link for
the amount due, valid for 7 days; the link goes on the invoice, its PDF and its share page. Once Paymennt
reports it paid, the payment is recorded on the invoice (method 54, online). A credit note can refund the
payment to the card it came from ([Refunds](#refunds)).

Plugin id `ae.fiscenvo.paymennt`, source in [`plugins/paymennt`](../../plugins/paymennt). Currencies: AED,
USD, EUR, GBP and SAR (currencies other than your settlement currency need Paymennt's multi-currency
processing on your plan).

## Setting up

1. **Paymennt account.** Paymennt has a test environment (`api.test.paymennt.com`) and a live one.
2. **API key and secret.** Paymennt's account manager gives you the API key and API secret (one pair per
   environment).
3. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `paymennt.fpk`, tick the
   permissions below (the test sites only if you test with a test account).
4. **Settings.** On the plugin page: API key, API secret and the environment (`test` or `live`; there is no
   default, so a live account is never used by accident).
5. **Use it.** On an issued invoice: *Pay online* → *Paymennt payments*. In test, pay with Paymennt's test
   card 4242 4242 4242 4242, expiry 12/25, CVV 100, name TEST USER (Paymennt's docs).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a Paymennt payment to the card when a member refunds a credit note to it (critical: an owner grants it) |
| `secrets.store` | yes | Keeps the API key and secret; only this plugin can read them |
| `net:api.paymennt.com` | yes | The live API: creates link checkouts, reads their status and refunds them |
| `net:pay.paymennt.com` | yes | The live payment page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:api.test.paymennt.com` | no | The test API, for testing |
| `net:pay.test.paymennt.com` | no | The test payment page, for testing (never called by the plugin) |

## How a payment is recorded

- *Pay online* creates a payment link checkout (`POST /mer/v2.0/checkout/link`, headers
  `X-Paymennt-Api-Key` and `X-Paymennt-Api-Secret`): the amount due as a decimal (`1050.5`), the currency,
  the invoice number as `orderId` (letters, digits and hyphens), its own `requestId` (the number plus the
  link's sequence number), the description "Invoice ‹number›", `expiresIn` 10,080 minutes (7 days, the
most Paymennt's API reference allows, so the invoice's due date cannot lengthen it),
  `sendSms` and `sendEmail` off (Fiscenvo already sends the invoice with the link) and, when the invoice's
  customer has an email, that customer (the last word of the name as surname). The checkout **id** is the
  reference; `redirectUrl` is the link.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads the checkout (`GET /mer/v2.0/checkout/{id}`). Status
  `PAID` (or `PARTIALLY_REFUNDED`: it was paid) is paid: Fiscenvo records it once per checkout, at the
  checkout's amount, in the invoice's currency, never above the amount due. Other statuses (`PENDING`,
  `AUTHORIZED`, `FAILED`, `EXPIRED`, …) record nothing.
- **The payment date.** Paymennt's checkout API documents no payment time, only the creation time. The
  plugin uses the checkout's `paidOn` when Paymennt sends it (it is in Paymennt's checkout payload), else
  the UAE date of Paymennt's answer (its `Date` header): the day Fiscenvo first saw the payment, which can
  be later than the day it was made if nobody opened the invoice in between.

## Refunds

With `payments.refund` granted, *Record refund* → *Refund to* on a credit note for an invoice paid through
Paymennt refunds that payment ([Refunds to the original payment](../PLUGINS.md#refunds-to-the-original-payment)):

- The plugin reads the checkout (`GET /mer/v2.0/checkout/{id}`): it must be `PAID` or `PARTIALLY_REFUNDED`
  and in the credit note's currency, otherwise the refund fails and nothing is sent. Then it asks
  Paymennt's [refund API](https://github.com/paymennt/docs/blob/master/static/openapi/paymennt.yaml)
  (`POST /mer/v2.0/checkout/{id}/refund`, operation `refund-checkout`) with the amount as a decimal
  (`1500.50`), the currency, the credit note's reason as the required `note` ("Refund" without one) and
  Fiscenvo's refund id as `referenceId`. Full and partial refunds, several per checkout, within 90 days of
  the payment and while your Paymennt balance covers them
  ([Paymennt: refunds](https://github.com/paymennt/docs/blob/master/guides/10-funds-and-payments/9-refunds.mdx)).
- A success is `refunded` at once (Paymennt sends it to the card network immediately; it reaches the card
  in 1–5 working days); Fiscenvo's refund id is the refund's reference, as Paymennt gives a refund no id of
  its own. A refusal (400, 401, 403, 404: insufficient balance, too old, more than is left) fails it with
  Paymennt's reason; any other answer leaves it pending (see below).
- **Never twice.** Paymennt documents no idempotency key and its checkout lists no refunds, only
  `totalRefunded`. Before asking, the plugin marks the refund id in its own storage, and keeps Paymennt's
  answer there once it has one: asked again, it repeats that answer and sends nothing. A grown
  `totalRefunded` proves nothing (another refund of the checkout grows it too). A refund whose answer never
  came stays pending with a message to check it in the Paymennt dashboard (the checkout's refunds): there is
  no way to tell it from another refund of the same payment (another credit note's, or one made by hand), so
  it is never guessed and never sent again. Fiscenvo keeps its amount held meanwhile. (Changed in 1.1.1:
  1.1.0 took a grown total for this refund.)

**No webhook.** Paymennt's webhooks are signed (HMAC-SHA256) and carry `paidOn`, but using them would
need three more permissions (`webhooks.receive`, `jobs.background` and the critical `payments.record`) only
to record a payment sooner while nobody is signed in. Polling is the source of truth.

## Limitations

- **Not tested against Paymennt** (no account): the tests use the examples of Paymennt's API reference.
- The live payment page host `pay.paymennt.com` is inferred from the test one (`pay.test.paymennt.com`,
  documented); if live links go elsewhere, Fiscenvo refuses the link and the manifest needs that site.
- A link lasts at most 7 days (Paymennt's limit for `expiresIn`): after that, press *Pay online* again for a
  new one.
- Whether a second checkout with the same `orderId` (a new link for the same invoice) is accepted is not
  documented; the `requestId` is unique per link.
- A declined card may end the checkout (`FAILED`); press *Pay online* again for a new link.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at Paymennt;
  Fiscenvo keeps checking it until the provider reports a final status.
- Refunds were checked only against Paymennt's API reference: whether its server reads the query
  parameters or the JSON body (the plugin sends both), the errors it gives, and `referenceId` are not
  verified. Paymennt's checkout `REFUNDED` status is reported as not paid, so a payment refunded in full
  before Fiscenvo first saw it paid is not recorded.
