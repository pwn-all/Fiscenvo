# Paymennt payments

Card payments through **Paymennt**. *Pay online* on an issued invoice creates a Paymennt payment link for
the amount due, valid for 30 days; the link goes on the invoice, its PDF and its share page. Once Paymennt
reports it paid, the payment is recorded on the invoice (method 54, online).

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
| `secrets.store` | yes | Keeps the API key and secret; only this plugin can read them |
| `net:api.paymennt.com` | yes | The live API: creates link checkouts and reads their status |
| `net:pay.paymennt.com` | yes | The live payment page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:api.test.paymennt.com` | no | The test API, for testing |
| `net:pay.test.paymennt.com` | no | The test payment page, for testing (never called by the plugin) |

## How a payment is recorded

- *Pay online* creates a payment link checkout (`POST /mer/v2.0/checkout/link`, headers
  `X-Paymennt-Api-Key` and `X-Paymennt-Api-Secret`): the amount due as a decimal (`1050.5`), the currency,
  the invoice number as `orderId` (letters, digits and hyphens), its own `requestId` (the number plus the
  link's sequence number), the description "Invoice ‹number›", `expiresIn` 43,200 minutes (30 days),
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

**No webhook.** Paymennt's webhooks are signed (HMAC-SHA256) and carry `paidOn`, but using them would
need three more permissions (`webhooks.receive`, `jobs.background` and the critical `payments.record`) only
to record a payment sooner while nobody is signed in. Polling is the source of truth.

## Limitations

- **Not tested against Paymennt** (no account): the tests use the examples of Paymennt's API reference.
- The live payment page host `pay.paymennt.com` is inferred from the test one (`pay.test.paymennt.com`,
  documented); if live links go elsewhere, Fiscenvo refuses the link and the manifest needs that site.
- The maximum `expiresIn` is not documented; if Paymennt refuses 30 days, the error is shown on *Pay
  online*.
- Whether a second checkout with the same `orderId` (a new link for the same invoice) is accepted is not
  documented; the `requestId` is unique per link.
- A declined card may end the checkout (`FAILED`); press *Pay online* again for a new link.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at Paymennt;
  Fiscenvo keeps checking it for a day.
- No refunds through the plugin.
