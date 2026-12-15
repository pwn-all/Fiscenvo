# noon payments

Card payments through **noon payments** (the payment gateway, not the noon marketplace). *Pay online* on an
issued invoice creates a noon payments link for the amount due, valid until the invoice's due date and at
least 7 days; the link goes on the invoice, its PDF and its share page. Once noon payments reports the order
captured, the payment is recorded on the invoice (method 54, online). A credit note for the invoice can
refund the payment to the card it came from ([Refunds](#refunds)).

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
   roles to create and read orders (and *Refund Manager*, to refund through the plugin). Copy the
   application identifier and, from the key details, the application key.
4. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `noonpay.fpk`, tick the
   permissions below (the test sites only if you test with a test account; `payments.refund` only if you
   want refunds through noon payments, an owner grants it).
5. **Settings.** On the plugin page: business identifier, application identifier, application key, order
   category and the environment (`test` or `live`; there is no default, so a live account is never used by
   accident).
6. **Use it.** On an issued invoice: *Pay online* → *noon payments*. In test, pay with noon's test cards
   ([noon docs: test cards](https://docs.noonpayments.com/test/cards)).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a noon payments payment to the card it came from when a member refunds a credit note to it ([Refunds](#refunds)) |
| `secrets.store` | yes | Keeps the application key; only this plugin can read it |
| `net:api.noonpayments.com` | yes | The live API: creates orders, reads their status and refunds them |
| `net:pay.noonpayments.com` | yes | The live checkout page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:api-test.noonpayments.com` | no | The test API, for testing |
| `net:pay-test.noonpayments.com` | no | The test checkout page, for testing (never called by the plugin) |

## How a payment is recorded

- *Pay online* sends `INITIATE` (`POST /payment/v1/order`) with the header
  `Authorization: Key Base64(BusinessIdentifier.ApplicationIdentifier:ApplicationKey)`: the amount due as a
  decimal (`1050.5`), the currency, the order name "Invoice ‹number›" (50 characters), your category,
  channel `web`, context `PayLink` (so the link shows under *Payment Links* in noon's portal),
  `paymentAction: SALE` (charged at once), four retries for a declined card and `initiationValidity`: the
  end of the invoice's due date in UAE time (23:59:59, sent as 19:59:59 UTC), and never sooner than 7 days
  (noon's default) after the link is made. No delivery configuration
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

## Refunds

On a credit note for an invoice paid through noon payments: *Record refund* → *Refund to* → the noon
payment ([PLUGINS.md](../PLUGINS.md#refunds-to-the-original-payment)). Needs `payments.refund` and the
*Refund Manager* role on the application.

- The plugin reads the order (`GET /payment/v1/order/{id}`, [Get Order](https://docs.noonpayments.com/payment-api/reference/get-order))
  and sends a [REFUND](https://docs.noonpayments.com/payment-api/reference/refund) (`POST /payment/v1/order`):
  noon's order id, the amount as a decimal in the order's currency (`250.5`), which must be the credit
  note's, `targetTransactionIdentifier` (the captured `SALE` or `CAPTURE` transaction with enough left to
  refund), the credit note's reason as `description` (200 characters) and Fiscenvo's refund id as
  `transactionReference`.
- **Never twice.** noon keeps `transactionReference` unique per order: a repeated refund with the same
  reference is refused with result code 19069. Before asking, the plugin looks for a `REFUND` transaction
  carrying Fiscenvo's refund id on the order, and after a 19069 reads the order again for it.
- **Amounts and partial refunds.** Partial refunds are allowed where the card scheme and acquirer allow
  them (noon: Visa, Mastercard and Amex up to 180 days); noon refuses more than was captured on the
  transaction. An order takes at most 100 operations.
- **Status.** `SUCCESS` is refunded (recorded on the credit note with noon's transaction identifier);
  `PENDING` or `MARKED_FOR_REVIEW` is asked again later; `FAILURE`, `REJECTED` and refusals (for example
  19019, the order is already refunded) record nothing. A refusal that noon marks to retry or a system
  error leaves the refund pending, so it is asked again with the same reference.

**No webhook.** noon's webhooks would need three more permissions (`webhooks.receive`, `jobs.background`
and the critical `payments.record`) only to record a payment sooner while nobody is signed in. Polling is
the source of truth.

## Limitations

- **Not tested against noon payments** (no account): the tests use the request and response examples of
  noon's docs.
- **Link life.** noon documents no maximum for `initiationValidity`; a far due date is sent as is. Once
  the customer has started paying (card details added), noon expires an unfinished order after 7 days
  whatever the validity; press *Pay online* again for a new link.
- The test checkout host `pay-test.noonpayments.com` is not named in noon's docs (only the live
  `pay.noonpayments.com` is); it is the test counterpart that exists. If test orders link elsewhere,
  Fiscenvo refuses the link and the manifest needs that site.
- With *unique merchant order reference* switched on at noon, a link whose reference was already used
  (possible only after reinstalling the plugin, which restarts the sequence) is refused with result code
  19012; press *Pay online* again.
- An order the merchant captures manually (`AUTHORIZED`) is not recorded until it is captured.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at noon; Fiscenvo
  keeps checking it until the provider reports a final status.
- **Refunds not tested against noon payments**: the tests use the examples of noon's refund and order
  docs.
