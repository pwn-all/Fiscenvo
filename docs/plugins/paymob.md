# Paymob payments

Card payments through **Paymob UAE**. *Pay online* on an issued invoice creates a Paymob payment link
(QuickLink) for the amount due that stays valid until it is paid; the link goes on the invoice, its PDF and
its share page. Once Paymob reports it paid, the payment is recorded on the invoice (method 54, online). A
credit note for the invoice can refund the payment to the card it came from ([Refunds](#refunds)).

Plugin id `ae.fiscenvo.paymob`, source in [`plugins/paymob`](../../plugins/paymob). Currency: AED only
(Paymob's link takes no currency: it charges in the currency of the integration, and UAE card
integrations are AED).

## Setting up

1. **Paymob UAE account** (dashboard at `uae.paymob.com`). Test and live use the same site; the mode
   follows the integration and a switch at the top of the dashboard.
2. **API key.** In the dashboard: *Settings → Account Info* (or *API Keys*) → copy the API key. It is the
   same key for test and live.
3. **Secret key (only to refund).** Paymob's refund API takes the secret key, not the API key: in the
   dashboard's API keys page, copy the secret key of the mode you use (`sk_test_…` or `sk_live_…`). Skip it
   if you do not refund through Fiscenvo.
4. **Integration ID.** *Developers → Payment Integrations* → with *Test Mode* or *Live Mode* switched on,
   copy the ID of your AED card integration.
5. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `paymob.fpk`, tick the
   permissions below (`payments.refund` only if you want refunds through Paymob; an owner grants it).
6. **Settings.** On the plugin page: the API key, the secret key (for refunds), the integration ID and the
   environment (`test` or `live`, the mode of that integration ID; there is no default, so a live account is
   never used by accident).
7. **Use it.** On an issued invoice in AED: *Pay online* → *Paymob payments*. In test mode, pay with one of
   Paymob's test cards ([Paymob docs: test credentials](https://developers.paymob.com/paymob-docs/need-help/setup-guides/test-credentials)).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a Paymob payment to the card it came from when a member refunds a credit note to it ([Refunds](#refunds)) |
| `secrets.store` | yes | Keeps the API key and the secret key; only this plugin can read them |
| `net:uae.paymob.com` | yes | Paymob's UAE region, test and live: auth token, payment link, transaction inquiry, refunds, and the page your customers open |

## How a payment is recorded

- *Pay online* gets an auth token for the API key (`POST /api/auth/tokens`) and creates a QuickLink
  (`POST /api/ecommerce/payment-links`, form data): the amount due in fils (`amount_cents`, AED 1,050.50 →
  `105050`), the integration ID, `is_live` from the environment, the description "Invoice ‹number›" and the
  customer's name as frozen on the invoice. No expiry date, email or phone is sent: Paymob would email or
  text the customer, and Fiscenvo already sends the invoice with the link. The link's Paymob **order id**
  is the reference; `client_url` is the link.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which asks Paymob's transaction inquiry for the order's last
  transaction. It is paid when `success` is true and it is neither pending, an authorisation still to
  capture, voided nor refunded; in the `live` environment a test transaction (`is_live: false`) never
  counts. Fiscenvo records it once per order, at Paymob's `amount_cents`, in the invoice's currency, never
  above the amount due, dated by `paid_at`.

## Refunds

On a credit note for an invoice paid through Paymob: *Record refund* → *Refund to* → the Paymob payment
([PLUGINS.md](../PLUGINS.md#refunds-to-the-original-payment)). Needs `payments.refund` and the secret key.

- The plugin asks the transaction inquiry for the order's last transaction; after an earlier refund that
  is the refund, whose `parent_transaction` is the payment (read with
  [Retrieve transaction](https://developers.paymob.com/paymob-docs/transaction-inquiry-apis/transaction-inquiry/by-transaction-id)).
  It refunds only a settled payment (successful, not pending, not an authorisation, not voided) in the
  credit note's currency; in the `live` environment never a test payment.
- [Refund](https://developers.paymob.com/paymob-docs/manage-payment-apis/refund):
  `POST /api/acceptance/void_refund/refund` with `Authorization: Token <secret key>`, the payment's
  `transaction_id` and `amount_cents` in fils (AED 250.50 → `25050`). Partial refunds are allowed, several
  per payment; Paymob refuses more than is left (`400`), which the plugin reports as failed.
- **Status.** The answer is the refund transaction: `success` is refunded (recorded on the credit note
  with the refund's transaction id), `pending` is asked again later
  (`GET /api/acceptance/transactions/{id}`), otherwise failed with Paymob's message.
- **Never twice.** Paymob has no idempotency key and no merchant reference on refunds. Before the request
  the plugin marks the refund id in its own storage and keeps Paymob's answer (the refund transaction) there
  once it has one: asked again, it reads that transaction by its id and sends nothing. A refund whose answer
  never came stays pending with a message to check it in the Paymob dashboard: there is no way to tell it
  from another refund of the same payment (another credit note's, or one made by hand), so it is never
  guessed and never sent again. Fiscenvo keeps its amount held meanwhile. (Changed in 1.1.1: 1.1.0 took
  a new refund transaction or a grown `refunded_amount_cents` for this one.)

**No webhook.** Paymob's transaction callback is signed (HMAC-SHA512 over a list of fields), but using it
would need three more permissions (`webhooks.receive`, `jobs.background` and the critical
`payments.record`) only to record a payment sooner while nobody is signed in. Polling is the source of
truth.

## Limitations

- **Not tested against Paymob** (no account): the tests use the request and response examples of Paymob's
  docs and Postman collections.
- What the transaction inquiry answers for an order nobody has tried to pay yet is not documented; the
  plugin takes a `404` as "not paid yet" and any other error as a failed check.
- Paymob's timestamps carry no time zone in its newer examples (they are the region's local time); the
  plugin takes them as UAE time. Timestamps with an offset are converted to UAE time.
- The docs' example links are on `accept.paymob.com` (Egypt). If your UAE account returns links on another
  site than `uae.paymob.com`, Fiscenvo refuses the link ("returned no valid link") and the manifest needs
  that site.
- Use a sale (not authorisation-only) integration: an authorisation is not recorded. After a capture in
  Paymob's dashboard the inquiry's last transaction should be the capture and count as paid (untested).
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at Paymob; Fiscenvo
  keeps checking it until the provider reports a final status. Cancel it in Paymob's dashboard if needed.
- **Refunds not tested against Paymob**: the tests use the examples of Paymob's refund docs. That the
  transaction inquiry's last transaction is the refund after one, and that a pending refund counts in
  `refunded_amount_cents`, are not documented.
- The marks the plugin keeps in its storage for refunds are never deleted (about 80 bytes each).
