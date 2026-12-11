# PayPal payments

PayPal and card payments through a **PayPal invoice**. *Pay online* on an issued invoice creates a PayPal
invoice for the amount due and shares it as a link (PayPal emails nobody); the link goes on the invoice,
its PDF and its share page and stays payable until it is paid or cancelled. Once PayPal reports it paid,
the payment is recorded on the invoice (method 54, online).

Plugin id `ae.fiscenvo.paypal`, source in [`plugins/paypal`](../../plugins/paypal). Currencies: USD, EUR,
GBP, AUD, CAD, CHF, CZK, DKK, HKD, ILS, MXN, NOK, NZD, PHP, PLN, SEK, SGD and THB. **PayPal does not take
AED** ([currency codes](https://developer.paypal.com/api/rest/reference/currency-codes/)), so the plugin is
offered only on invoices in one of these currencies, typically to customers abroad.

**Why an invoice.** A [PayPal invoice](https://developer.paypal.com/invoicing/lifecycle) is PayPal's own
payment request for a named customer: it is due until it is paid or cancelled, it can be shared as a link,
and its status is read by its id.

## Setting up

1. **PayPal business account** with Invoicing.
2. **REST app.** On [developer.paypal.com/dashboard](https://developer.paypal.com/dashboard/), *Apps &
   Credentials*: create an app (sandbox for testing, live for real payments; sandbox apps are self-serve) and copy its **client ID** and **secret**.
3. **Receiving preferences.** If your account does not hold the invoice's currency, let PayPal accept and
   convert it (*Payment receiving preferences*); otherwise each payment waits for your manual acceptance and
   the invoice stays *Payment pending* until then.
4. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `paypal.fpk`, tick the
   permissions below (the sandbox sites only if you test with a sandbox app).
5. **Settings.** On the plugin page: the client ID, the secret and the environment (`sandbox` or `live`;
   no default, so a live account is never used by accident).
6. **Use it.** On an issued invoice: *Pay online* → *PayPal payments*. In the sandbox, pay with a sandbox
   personal account.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the invoice link for an invoice's amount due and reports when it is paid |
| `secrets.store` | yes | Keeps the app's secret; only this plugin can read it |
| `net:api-m.paypal.com` | yes | The live API: token, creating and sharing invoices, reading their status |
| `net:www.paypal.com` | yes | The live invoice page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:api-m.sandbox.paypal.com` | no | The sandbox API, for testing |
| `net:www.sandbox.paypal.com` | no | The sandbox invoice page, for testing |

## How a payment is recorded

- *Pay online* gets an access token (client credentials; kept in the plugin's encrypted storage and renewed
  when PayPal refuses it), creates a draft invoice (`POST /v2/invoicing/invoices`) with one item, "Invoice
  ‹number›", quantity 1, for the amount due as a decimal string (`"1050.50"`) in the invoice's currency,
  and the invoice number as PayPal's `reference` (PayPal numbers its invoices itself), then sends it with
  `send_to_recipient: false` and `send_to_invoicer: false`: PayPal emails nobody and the invoice becomes
  *Unpaid*. The `payer-view` link of the answer goes on the invoice.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads the invoice back. `PAID` is paid: Fiscenvo records it once
  per PayPal invoice, at the sum of its PayPal payments (not the cash or cheque payments recorded at
  PayPal), in the invoice's currency, never above the amount due, dated by the last payment in UAE time.
- Other statuses record nothing: `UNPAID`, `PAYMENT_PENDING`, `CANCELLED`, and the ones you set at PayPal
  (`MARKED_AS_PAID`, `PAID_EXTERNAL`: record that payment in Fiscenvo yourself). An invoice already
  refunded (even in part) before Fiscenvo saw it paid is not recorded either.

**No webhook.** A PayPal webhook is verified by asking PayPal (or checking its certificate chain), and it
would need three more permissions (`webhooks.receive`, `jobs.background` and the critical
`payments.record`) only to record a payment sooner while nobody is signed in. Polling is the source of
truth.

## Limitations

- **Not tested against PayPal** (no credentials): the tests use the examples of PayPal's Invoicing v2
  schema.
- PayPal's schema shows the invoice page on `www.paypal.com`, its send example on `api-m.paypal.com`; both
  are granted. The sandbox page host `www.sandbox.paypal.com` is inferred.
- PayPal's docs do not say whether Invoicing is available to every UAE business account.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at PayPal; Fiscenvo
  keeps checking it for a day. Cancel that invoice at PayPal if needed.
- No refunds through the plugin.
