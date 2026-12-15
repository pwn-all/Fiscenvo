# Tap payments

Card and wallet payments through **Tap Payments**. *Pay online* on an issued invoice creates a Tap invoice
for the amount due; its link goes on the invoice, its PDF and its share page and stays payable until 30 days
after the invoice's due date. Once Tap reports it paid, the payment is recorded on the invoice (method 54,
online). A credit note can refund it to the card that paid.

Plugin id `ae.fiscenvo.tap`, source in [`plugins/tap`](../../plugins/tap). Currencies: AED, USD, EUR, GBP
and SAR (your Tap account must accept the invoice's currency). Tap's three-decimal currencies (KWD, BHD,
OMR) are not offered: Fiscenvo records amounts with two decimals.

**Why a Tap invoice.** Tap's [Invoices API](https://developers.tap.company/reference/invoices) makes a link
meant to be sent to the customer, with a due date and an expiry the merchant sets, and
[retrieving the invoice](https://developers.tap.company/reference/retrieve-an-invoice) tells when it is
`PAID` and which charge paid it, which the [Refunds API](https://developers.tap.company/reference/refunds)
needs.

## Setting up

1. **Tap account.** Sign up with Tap Payments; test keys are available at once, live keys once Tap has
   activated your account.
2. **Secret key.** In [Tap's dashboard](https://os.tap.company/): *Accounts* → the ID under *Operators* →
   *MERCHANT*: the **Test - Secret Key** (`sk_test_…`) or the **Live - Secret Key** (`sk_live_…`). Not a
   public key (`pk_…`).
3. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `tap.fpk`, tick the
   permissions below (the sandbox invoice page only if you test; `payments.refund` only if refunds should
   go through Tap, granted by an owner).
4. **Settings.** On the plugin page: the secret key and the environment (`test` or `live`; there is no
   default, so a live account is never used by accident). The key must match it: a `sk_live_` key is
   refused in `test` and a `sk_test_` key in `live`.
5. **Use it.** On an issued invoice: *Pay online* → *Tap payments*. In test, pay with a card from Tap's
   [test cards](https://developers.tap.company/reference/testing-cards) (VISA 4508 7500 1574 1019).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the invoice link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a payment to the card that paid when a credit note is refunded to it (critical: an owner grants it) |
| `secrets.store` | yes | Keeps the secret key; only this plugin can read it |
| `net:api.tap.company` | yes | Tap's API (test and live): creates invoices, reads them and makes refunds |
| `net:invoices.tap.company` | yes | Tap's live invoice page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:invoices.sandbox.tap.company` | no | Tap's test invoice page, for testing |

## How a payment is recorded

- *Pay online* posts `POST https://api.tap.company/v2/invoices/` with the secret key as a bearer token:
  the amount due in major units as Tap's examples send it (AED 1,050.50 → `1050.5`) as the order amount and
  its one line, the currency, `currencies: [<the invoice's currency>]` (so the payer cannot switch to
  another currency of your account), the customer's name (the last word as last name) and email as frozen
  on the invoice, the invoice number and id as `reference.invoice` and `reference.order`, and
  `notifications.dispatch: false`: Tap sends no email or SMS, Fiscenvo shares the link.
- **Due date and expiry.** Tap requires both, as epoch milliseconds (its examples and responses; the field
  description says seconds). `due` is the end of the invoice's due date in UAE time, or of today when it
  has none or is already overdue; `expiry` is 30 days later. Fiscenvo gives the plugin today's UAE date, as
  plugins have no clock. Tap documents no maximum.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads `GET /v2/invoices/{id}`. `PAID` is paid: the captured
  charge among the invoice's `transactions` gives the amount, the currency (Fiscenvo refuses another one)
  and the date (its completion or creation time, in UAE time). When Tap lists no captured charge, the
  invoice's own amount and currency are used and Fiscenvo dates the payment with the day it sees it paid.
  The payment is recorded once per Tap invoice id, never above the amount due. `CREATED` waits; `EXPIRED`
  and `CANCELLED` record nothing.

**No webhook.** Tap can post the paid invoice to a URL with an HMAC-SHA256 `hashstring` header, but it
would need three more permissions (`webhooks.receive`, `jobs.background` and the critical
`payments.record`) only to record a payment sooner while nobody is signed in. Polling is the source of truth.

## Refunds

On a credit note for an invoice paid through Tap, *Record refund* → *Refund to* the Tap payment (needs
`payments.refund`). The plugin reads the invoice again to find its captured charge (refused, nothing sent,
when the charge is in another currency than the refund), then:

1. looks for a refund of that charge that carries Fiscenvo's refund id (`POST /v2/refunds/list`), in
   case an earlier answer was lost on the way;
2. otherwise posts `POST /v2/refunds/` with the charge id, the amount in major units, the currency,
   `reason: requested_by_customer`, the credit note's reason as `description`, and Fiscenvo's refund id as
   both `reference.merchant` and `reference.idempotent` ([idempotency](https://developers.tap.company/docs/idempotency):
   the same string within 24 hours returns the first refund instead of making another).

`REFUNDED` is recorded on the credit note; `PENDING`, `ACCEPTED` (Tap's refund logic v2), `UNKNOWN` and
`TIMED_OUT` stay pending and are asked again by the refund id (`GET /v2/refunds/{id}`) when someone opens
the credit note; `DECLINED`, `FAILED`, `RESTRICTED` and `REJECTED`, or a request Tap refuses (4xx), record
nothing. Tap refunds from your Tap wallet balance: a refund stays `PENDING` until the balance covers it.

## Terms check

Checked on 11 December 2026: Tap's [terms and conditions](https://www.tap.company/en-us/terms-and-conditions)
name a "Developers' Community" (freelancers or firms that build software for merchants) and do not forbid
integrations built by others or publishing integration code; they restrict copying, modifying or
reverse-engineering Tap's service (§2.10–2.11) and using Tap's names and designs without approval
(§4.2–4.3). This plugin only calls Tap's public API with the merchant's own key and uses the name to say
what it connects to, with no Tap logo. Tap publishes its own WooCommerce and Magento plugins on the same API.

## Limitations

- **Not tested against Tap** (no account): the tests use the request and response examples of Tap's docs.
- The live invoice page host `invoices.tap.company` is inferred from the sandbox one
  (`invoices.sandbox.tap.company`); Tap's docs show only sandbox links. If your live invoices link to another
  site, Fiscenvo refuses the link ("returned no valid link") and the manifest needs that site.
- Tap's docs do not say which customer fields are mandatory besides "an ID or the customer's details"; the
  plugin sends the name and, when the invoice has one, the email (no phone: Tap wants its country code
  apart). An invoice without a customer goes out as "Customer".
- After the expiry (30 days past the due date) the link answers `expired`: press *Pay online* again for a
  new one.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at Tap; Fiscenvo
  keeps checking it until the provider reports a final status. Cancel it in Tap's dashboard if needed.
- A refund stays pending while Tap reports it `UNKNOWN` or `TIMED_OUT`; check it in Tap's dashboard.
