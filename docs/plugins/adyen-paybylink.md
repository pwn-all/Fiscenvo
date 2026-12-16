# Adyen Pay by Link

Payments through **Adyen Pay by Link**. *Pay online* on an issued invoice creates a single-use Adyen
payment link for the amount due; the link goes on the invoice, its PDF and its share page. Once Adyen
reports the link completed, the payment is recorded on the invoice (method 54, online). With Adyen's signed
webhook set up, a credit note can refund the payment to the card or wallet that paid
([Refunds](../PLUGINS.md#refunds-to-the-original-payment)).

Plugin id `ae.fiscenvo.adyen-paybylink`, source in [`plugins/adyen-paybylink`](../../plugins/adyen-paybylink).
Currencies: AED, USD, EUR, GBP and SAR (your merchant account must accept the invoice's currency and have
the payment methods you want to offer switched on). For card terminals at the till see
[Adyen card terminals](adyen-terminal.md), a separate plugin.

## Setting up

1. **Adyen account.** A test account comes from Adyen's sign-up; the live account after Adyen's
   onboarding. In the Customer Area add the payment methods (*Settings → Payment methods*) and your terms
   and conditions for the Pay by Link page, as Adyen's
   [Pay by Link requirements](https://docs.adyen.com/unified-commerce/pay-by-link/create-payment-links/api)
   ask. Keep the account's capture on *immediate* (the default): the plugin records a completed link as
   paid and does not capture.
2. **API key.** *Developers → API credentials* → a web service credential (or the default
   `ws@Company.<company>`) → generate an API key. It needs the **Checkout webservice role**, which Adyen
   assigns by default ([roles](https://docs.adyen.com/development-resources/api-credentials/roles)).
   Allowed origins (client key) are not needed: the plugin only calls Adyen server to server.
3. **Merchant account.** The name of the merchant account the links are for (top left of the Customer
   Area).
4. **Live URL prefix** (live only). In the **live** Customer Area: *Developers → API URLs → Prefix*, for
   example `1797a841fbb37ca7-AdyenDemo`. Your live Checkout API is then
   `1797a841fbb37ca7-adyendemo-checkout-live.adyenpayments.com`
   ([live endpoints](https://docs.adyen.com/development-resources/live-endpoints)).
5. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `adyen-paybylink.fpk`.
   Tick the live sites for a live account: `net:*.adyenpayments.com` is a host template, so the dialog asks
   for your site's name; enter `<prefix>-checkout-live` in lower case (`1797a841fbb37ca7-adyendemo-checkout-live`)
   and only that site is granted. Tick the test sites only to test. Tick `payments.refund` (owner) and
   `webhooks.receive` to refund through Adyen.
6. **Settings.** On the plugin page: the API key, the merchant account, the environment (`test` or
   `live`; there is no default, so a live account is never used by accident) and, for live, the live URL
   prefix (the same one you granted).
7. **Webhook (for refunds).** *Developers → Webhooks → + Webhook → Standard webhook*: URL = the plugin's
   webhook address shown on its Fiscenvo plugin page, the merchant account above, the default events (they
   include *AUTHORISATION*, *REFUND* and *REFUND_FAILED*); under *Security → HMAC key* generate a key and
   enter it as the plugin's *Webhook HMAC key* (hex). Payments work without the webhook; refunds do not.
8. **Use it.** On an issued invoice: *Pay online* → *Adyen Pay by Link*. In the test environment pay with
   Adyen's [test cards](https://docs.adyen.com/development-resources/test-cards-and-credentials/test-card-numbers).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `secrets.store` | yes | Keeps the API key and the webhook HMAC key; only this plugin can read them |
| `payments.refund` | no | Refunds a link's payment when a member refunds a credit note to the original payment |
| `webhooks.receive` | no | Adyen's signed notifications: which payment a link took (a refund needs its PSP reference) and how each refund ended. Nothing is recorded in the books from them |
| `net:*.adyenpayments.com` | no | Your live Checkout API (`<prefix>-checkout-live.adyenpayments.com`), granted as that one site: creates and reads links, starts refunds |
| `net:eu.adyen.link` | no | Adyen's live payment link page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:checkout-test.adyen.com` | no | The test Checkout API, for testing |
| `net:test.adyen.link` | no | The test payment link page, for testing |

The sites are optional because one install uses either the test or the live ones; tick those of your
environment.

## How a payment is recorded

- *Pay online* posts `/v72/paymentLinks` ([API](https://docs.adyen.com/api-explorer/Checkout/latest/post/paymentLinks))
  with the API key in `x-api-key`: the merchant account, the invoice number as `reference`, the amount due
  in minor units (AED 1,050.50 → `105050`), the currency, the description "Invoice ‹number›", the
  customer's email when the invoice has one (`shopperEmail`), `reusable: false` (one payment) and
  `applicationInfo` naming Fiscenvo, as Adyen asks of integrations
  ([application information](https://docs.adyen.com/partners/application-information)). The shopper's name
  is not sent: it is a person's first and last name at Adyen, and an invoice's customer is usually a
  company.
- **Expiry.** Adyen's default is 24 hours and its maximum 70 days from creation. The link expires at the
  end of the invoice's due date (UAE time), but never sooner than 30 days and never later than 68 days from
  today (a day short of Adyen's maximum, for clock differences). A link that expired unpaid needs a new
  one (*Pay online* again).
- **No duplicate links.** The request carries an `Idempotency-Key` made of the invoice id, the amount and
  the date: if the answer is lost and the member presses again the same day, Adyen returns the same link
  ([idempotency](https://docs.adyen.com/development-resources/api-idempotency)).
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads `GET /paymentLinks/{linkId}`. Status `completed` is paid:
  Fiscenvo records it once per link id, at the link's amount, in its currency (it refuses another one),
  never above the amount due, dated by the link's `updatedAt` in UAE time, or, when Adyen gives none, by the
  day of the check that sees it paid. `active` and `paymentPending` are still open; `expired` records
  nothing.

## Refunds

A refund needs the PSP reference of the payment, which Adyen's payment link does not show
(`GET /paymentLinks` has no payment reference) and Adyen has no API to look up a payment or a refund: they
are told only by webhook. So:

1. The webhook verifies each notification's HMAC signature (`additionalData.hmacSignature`, HMAC-SHA256
   with your hex key, compared in constant time,
   [Verify HMAC signatures](https://docs.adyen.com/development-resources/webhooks/secure-webhooks/verify-hmac-signatures));
   a body with one bad signature is ignored whole, other merchant accounts are skipped.
2. A successful *AUTHORISATION* names the link (`additionalData.paymentLinkId`). The link id is not part of
   Adyen's signature, so the plugin reads the link and keeps the payment's PSP reference only when the
   link's amount, currency and reference are the signed ones (`merchantReference`), and never replaces one
   already kept for the link. Notifications are signed over the raw values joined with `:` (Adyen escapes
   `\` and `:` only in the key-value HPP signature).
3. *Refund* on a credit note posts `/v72/payments/{pspReference}/refunds`
   ([refund](https://docs.adyen.com/online-payments/refund)) with the amount in minor units, Fiscenvo's
   refund id as `reference` and as the `Idempotency-Key`. Adyen answers `received`: the refund is
   **pending** under the refund's PSP reference. Asked again, the plugin never sends it twice: once Adyen
   named the refund it only reads what the webhook stored; if the first answer was lost, the same
   idempotency key makes Adyen answer the first request again.
4. The *REFUND* notification ends it: `success: true` is recorded as refunded, `false` fails it with
   Adyen's reason and frees the amount. *REFUND_FAILED* (the card scheme refused it later, rare) fails it
   while it is still pending. Only refunds of payments taken through this plugin's links are kept.

A refusal when asking (amount too high, payment method without partial refunds, missing permission) fails
at once with Adyen's message; an unknown outcome (a timeout, a 5xx, a duplicate still in progress) stays
pending and is asked again.

## Terms check

Checked on 11 December 2026: Adyen's [terms and conditions](https://www.adyen.com/legal/adyen-terms-and-conditions)
make the merchant responsible for its integration "in accordance with the Technical Guidelines", name
system integrators and other partners integrated with Adyen as possible users, and grant the merchant a
licence to use Adyen's software; nothing there or in the API docs forbids a public, open-source
integration or requires its publisher to be an onboarded partner (the partner onboarding rule in the
[payment device terms](https://www.adyen.com/legal/payment-device-terms-of-service) is for in-person
partners). Technology partners must send `applicationInfo`, which the plugin does. The merchant uses its own
Adyen account and credentials.

## Limitations

- **Not tested against Adyen** (no account): the tests use the examples of Adyen's docs (the HMAC example
  of *Verify HMAC signatures* included) and requests built from its API reference.
- Live links are expected on `eu.adyen.link`, the only live link domain Adyen documents (for Google Pay
  and Apple Pay). An account in another Adyen region whose links use another domain is refused ("returned
  no valid link"); the manifest would need that site.
- Payments made before the webhook was set up, and refunds whose *REFUND* notification never arrives,
  cannot be refunded or finished through the plugin: refund (or check) them in the Customer Area and
  record the refund.
- The plugin keeps two short entries per paid link in its 256 KiB storage (about 4,000 links); past that,
  newer payments cannot be refunded through it.
- Adyen keeps idempotency keys 7 to 14 days: a refund whose first answer was lost and that nobody reopens
  for that long could be sent again. A link request the same day for the same amount returns the first
  link even if it was expired by hand meanwhile.
- A *REFUND_FAILED* after the refund was recorded is not reversed in Fiscenvo; Adyen keeps payment link
  details for three months.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not expired at Adyen; Fiscenvo
  keeps checking it until the provider reports a final status. Expire it in the Customer Area if needed.
