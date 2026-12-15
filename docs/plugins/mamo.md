# Mamo Pay payments

Card, Apple Pay and Google Pay payments through **Mamo Pay**. *Pay online* on an issued invoice creates a
Mamo payment link for the amount due that takes one payment and has no expiry date, so it stays valid until
it is paid; the link goes on the invoice, its PDF and its share page. Once Mamo reports the payment
captured, it is recorded on the invoice (method 54, online). A credit note can refund the payment back
through Mamo, in full or in part.

Plugin id `ae.fiscenvo.mamo`, source in [`plugins/mamo`](../../plugins/mamo). Currencies: the ones Mamo
lists as supported (AED, USD, EUR, GBP, SAR, the other GCC currencies and more; see
[Mamo's list](https://help.mamopay.com/en/articles/8225989-supported-currencies)). American Express pays
in AED or USD only.

## Setting up

1. **Mamo business account**, verified.
2. **Sandbox (to test).** A verified business: Mamo dashboard → *Developer* → *Get sandbox access*; the
   sandbox dashboard is at `sandbox.dev.business.mamopay.com`. Not yet verified: ask Mamo for sandbox access
   (live chat or api@mamopay.com).
3. **API key.** Mamo dashboard → *Developer* → *API Keys*: copy the key. Sandbox and live keys differ.
4. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `mamo.fpk`, tick the
   permissions below (the sandbox site only if you test with a sandbox key).
5. **Settings.** On the plugin page: the API key and the environment (`sandbox` or `live`; there is no
   default, so a live account is never used by accident).
6. **Use it.** On an issued invoice: *Pay online* → *Mamo Pay payments*. In the sandbox, pay with the
   card 4242 4242 4242 4242, CVV 123, expiry 01/28 (3-D Secure password `Checkout1!`).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a Mamo payment when a member refunds a credit note to it (critical: granted by an owner; each refund is the member's own request) |
| `secrets.store` | yes | Keeps the API key; only this plugin can read it |
| `net:business.mamopay.com` | yes | Mamo's live API (links, payments, refunds), and the live payment pages your customers open (Fiscenvo only accepts a payment link on a site the plugin was granted) |
| `net:sandbox.dev.business.mamopay.com` | no | Mamo's sandbox API and payment pages, for testing |

## How a payment is recorded

- *Pay online* creates a link (`POST /links`): the title "Invoice ‹number›" (cut to Mamo's 50 characters),
  the amount due as a decimal number in major units (AED 1,050.50 → `1050.5`; Mamo's minimum is 2.00),
  the invoice's currency, `capacity: 1` (one payment), the invoice number as `external_id` and the
  customer's email when the invoice has one. No expiry date is sent, so the link is payable until it is
  paid. Everything else keeps Mamo's defaults: card and wallets, no customer fee, no tips, no pay-later
  options, a receipt emailed to the customer.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads the link back (`GET /links/{id}`). A payment on it in
  state `captured` is paid: Fiscenvo records it once per link, at the payment's amount, in the invoice's
  currency, never above the amount due, dated by the payment's creation date. Other states
  (`processing`, `failed`, `voided`…) record nothing. A refund leaves a payment `captured`, so it does not
  undo the recorded payment; refund it from a credit note (below) or record the refund in Fiscenvo.
- The payment's settlement goes to the clearing account's payout
  ([Clearing account payouts](../PLUGINS.md#clearing-account-payouts)) as Mamo's [charge object](https://docs.mamopay.com/reference/charge-object) gives it: `settlement_amount`, a
  string with thousands separators (`"1,356.42"`; `"0.00"` until settled), `settlement_currency` and
  `settlement_date`, an expected date (`"-"` until scheduled). Fiscenvo keeps it only once the amount and the
  date can be read. Mamo has no settlements API: this is the only settlement data it offers. (Changed in 1.1.2:
  1.1.1 passed the separators on, so a settlement of 1,000 or more was dropped. Field names checked against
  Mamo's API reference on 15 December 2026.)

**No webhook.** Mamo signs its webhooks, but polling is needed anyway (a webhook can be missed), and a
webhook would only record a payment sooner while nobody is signed in, at the price of three more
permissions (`webhooks.receive`, `jobs.background` and the critical `payments.record`).

## Refunds

With `payments.refund` granted, *Record refund* → *Refund to* on a credit note of an invoice paid through
Mamo refunds that payment ([Refunds](../PLUGINS.md#refunds-to-the-original-payment)):

- The plugin reads the link for its captured payment and that payment
  ([Fetch payment info](https://docs.mamopay.com/reference/get_payments-paymentid)): it must be
  `captured`, in the credit note's currency, with at least the refund amount left (`max_refund_amount`);
  otherwise the refund fails and nothing is sent.
- It calls [Refund payment](https://docs.mamopay.com/reference/post_payments-paymentid-refunds)
  (`POST /payments/{id}/refunds`) with the amount of this refund as a decimal number in major units
  (AED 10.50 → `10.5`). Mamo takes several partial refunds, up to what was captured.
- **Never twice.** The plugin sends Fiscenvo's refund id as the
  [`Idempotency-Key`](https://docs.mamopay.com/reference/idempotency), marks it in its own storage before
  the call and keeps Mamo's answer there: Mamo's answer names no refund, so right after the call the plugin
  reads the payment and takes the new refund of this amount as ours (Fiscenvo makes one refund of an invoice
  at a time); asked again, it reads that refund by its id and sends nothing. A refund whose answer never
  came stays pending with a message to check it in the Mamo dashboard: there is no way to tell it from
  another refund of the same payment (another credit note's, or one made by hand), so it is never guessed
  and never sent again. Fiscenvo keeps its amount held meanwhile. The same goes for a refund Mamo
  accepted that the payment did not list yet, and for a `409`. Mamo keeps an idempotency key only about 7
  days, so the call is never repeated. (Changed in 1.1.1: 1.1.0 took a new refund of the same amount for
  this one later, or repeated the call.)
- Status: Mamo's `success` is refunded (recorded on the credit note); `pending` (Mamo waits until your Mamo
  balance covers the refund) and `initiated` are asked again when someone opens the credit note; `failed`
  and `empty` (the payment was not captured) record nothing. Other refusals of the call (`400`, `403`,
  `404`, `422`, which Mamo documents as "nothing was processed") fail it with Mamo's reason; any other error
  leaves it pending.

## Limitations

- **Not tested against Mamo** (no account): the tests use the request and response examples of Mamo's API
  reference.
- Mamo warns that its payment page address "is not guaranteed to remain static". Its examples use
  `business.mamopay.com/pay/…` (live) and `sandbox.dev.business.mamopay.com/pay/…` (sandbox), the hosts
  this plugin asks for. If Mamo moves the pages, Fiscenvo refuses the link ("returned no valid link") and
  the manifest needs the new site.
- Mamo gives a payment's time without a time zone; the plugin takes its date as the UAE date, as Mamo
  documents for the same timestamp in its redirect.
- The link has no expiry date, so it stays payable until paid; the invoice's due date is not sent.
- If creating a link times out after Mamo made it, that link stays unused at Mamo (it carries the invoice
  number). Mamo's `Idempotency-Key` answers a repeat with `409` instead of the first link, so it would not
  help here and is not sent.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not deleted at Mamo; Fiscenvo
  keeps checking it until the provider reports a final status. Delete it in the Mamo dashboard if needed.
- Refunds are not tested against Mamo either. Mamo reports one refund status per payment, not per
  refund: with several refunds on a payment, the plugin records ours on `success`, fails it only when it
  is the payment's one refund, and otherwise leaves it pending (check it in the Mamo dashboard). Mamo
  shows a refund waiting for your balance as `No refund`.
