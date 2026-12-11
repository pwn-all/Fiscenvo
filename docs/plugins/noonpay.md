# noon payments

Card payments through **noon payments** (the payment gateway, not the noon marketplace). *Pay online* on an
issued invoice creates a noon payments link for the amount due, valid for 7 days; the link goes on the
invoice, its PDF and its share page. Once noon payments reports the order captured, the payment is recorded
on the invoice (method 54, online).

Plugin id `ae.fiscenvo.noonpay`, source in [`plugins/noonpay`](../../plugins/noonpay). Currencies: AED,
USD, EUR, GBP and SAR (your order category must route the invoice's currency). The plugin uses noon's
global endpoint, the one for UAE merchants (noon's KSA and Egypt endpoints are not used).

## Setting up

1. **noon payments account.** A test account first; the live one after noon's onboarding. Keys differ per
   environment.
2. **Business identifier and order category.** Both are in noon's welcome email (the business identifier
   also under *Account Settings → Applications* in the Merchant Portal). The category (for example `pay`)
   must route the currencies you invoice in and the `web` channel.
3. **Application.** Merchant Portal: *Account Settings → Applications → + Application*; give it only the
   roles to create and read orders. Copy the application identifier and, from the key details, the
   application key.
4. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `noonpay.fpk`, tick the
   permissions below (the test sites only if you test with a test account).
5. **Settings.** On the plugin page: business identifier, application identifier, application key, order
   category and the environment (`test` or `live`; there is no default, so a live account is never used by
   accident).
6. **Use it.** On an issued invoice: *Pay online* → *noon payments*. In test, pay with noon's test cards
   ([noon docs: test cards](https://docs.noonpayments.com/test/cards)).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `secrets.store` | yes | Keeps the application key; only this plugin can read it |
| `net:api.noonpayments.com` | yes | The live API: creates orders and reads their status |
| `net:pay.noonpayments.com` | yes | The live checkout page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:api-test.noonpayments.com` | no | The test API, for testing |
| `net:pay-test.noonpayments.com` | no | The test checkout page, for testing (never called by the plugin) |

## How a payment is recorded

- *Pay online* sends `INITIATE` (`POST /payment/v1/order`) with the header
  `Authorization: Key Base64(BusinessIdentifier.ApplicationIdentifier:ApplicationKey)`: the amount due as a
  decimal (`1050.5`), the currency, the order name "Invoice ‹number›" (50 characters), your category,
  channel `web`, context `PayLink` (so the link shows under *Payment Links* in noon's portal),
  `paymentAction: SALE` (charged at once) and four retries for a declined card. No delivery configuration
  is sent: noon emails nobody, Fiscenvo already sends the invoice with the link. The link is noon's
  `checkoutData.postUrl`.
- Each link gets its own merchant reference: the invoice number in letters, digits and hyphens plus the
  link's sequence number (`INV/2026/7` → `INV-2026-7-3`). A retry after a declined card is a new noon
  order with the same reference, so the plugin checks the reference
  (`GET /payment/v1/order/getbyreference/…`, which answers with the newest order of that reference), not
  the first order id.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin. An order in status `CAPTURED` (or `PARTIALLY_REFUNDED`: it was
  captured) is paid: Fiscenvo records it once per noon order id, at `totalCapturedAmount`, in the invoice's
  currency, never above the amount due, dated by the successful `SALE` or `CAPTURE` transaction in UAE
  time. Other statuses (`INITIATED`, `AUTHORIZED`, `FAILED`, `EXPIRED`, …) record nothing.

**No webhook.** noon's webhooks would need three more permissions (`webhooks.receive`, `jobs.background`
and the critical `payments.record`) only to record a payment sooner while nobody is signed in. Polling is
the source of truth.

## Limitations

- **Not tested against noon payments** (no account): the tests use the request and response examples of
  noon's docs.
- **Links last 7 days**, noon's default for an initiated order. A longer life needs `initiationValidity`,
  an absolute UTC date, which the plugin cannot compute: the sandbox has no clock. After 7 days, press
  *Pay online* again for a new link.
- The test checkout host `pay-test.noonpayments.com` is not named in noon's docs (only the live
  `pay.noonpayments.com` is); it is the test counterpart that exists. If test orders link elsewhere,
  Fiscenvo refuses the link and the manifest needs that site.
- With *unique merchant order reference* switched on at noon, a link whose reference was already used
  (possible only after reinstalling the plugin, which restarts the sequence) is refused with result code
  19012; press *Pay online* again.
- An order the merchant captures manually (`AUTHORIZED`) is not recorded until it is captured.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at noon; Fiscenvo
  keeps checking it for a day.
- No refunds through the plugin.
