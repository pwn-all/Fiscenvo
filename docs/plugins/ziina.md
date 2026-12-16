# Ziina payments

Card, Apple Pay and Google Pay payments through **Ziina**. *Pay online* on an issued invoice creates a Ziina
payment page for the amount due; its link goes on the invoice, its PDF and its share page. Once Ziina
reports the payment complete, it is recorded on the invoice (method 54, online). A credit note can refund
the payment back through Ziina, in full or in part.

Plugin id `ae.fiscenvo.ziina`, source in [`plugins/ziina`](../../plugins/ziina). Currencies: AED, USD, EUR,
GBP, SAR, QAR and INR ([Ziina converts](https://docs.ziina.com/supported-currencies) other currencies to AED
when it settles). The three-decimal currencies Ziina takes (BHD, KWD, OMR) are not offered: Ziina wants
them rounded to ten fils, which an amount due may not be.

## Setting up

1. **Ziina business account**, verified (Ziina app, Emirates ID).
2. **API key.** On [ziina.com/business/connect](https://ziina.com/business/connect) choose *Other builder or
   custom*, confirm your phone number and email: the key is shown **once**, keep it until step 4.
3. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `ziina.fpk`, tick the
   permissions below.
4. **Settings.** On the plugin page: the API key and the mode, `sandbox` or `live` (no default, so real
   money is never asked for by accident). Ziina has no separate sandbox: `sandbox` makes test payment
   pages on your account (`test: true`), which only Ziina's test cards pay, for example
   4242 4242 4242 4242 with any CVV and a future expiry. A test payment is recorded on the invoice like a
   real one, so test on a test company.
5. **Use it.** On an issued invoice: *Pay online* → *Ziina payments*.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment page for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a Ziina payment when a member refunds a credit note to it (critical: granted by an owner; each refund is the member's own request) |
| `secrets.store` | yes | Keeps the API key; only this plugin can read it |
| `net:api-v2.ziina.com` | yes | Ziina's API: creates payment intents, reads their status and makes refunds |
| `net:pay.ziina.com` | yes | Ziina's payment page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |

## How a payment is recorded

- *Pay online* creates a [payment intent](https://docs.ziina.com/api-reference/payment-intent/create)
  (`POST /api/payment_intent`, bearer API key): the amount due in base units (AED 1,050.50 → `105050`),
  the currency, the title "Invoice ‹number›" as the message on the page, and `test` from the mode. No
  `expiry`, so the page stays open; no return addresses, so the customer stays on Ziina's confirmation.
  Ziina's minimum is AED 2.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads the intent back. `completed` is paid: Fiscenvo records it
  once per intent, at Ziina's amount, in the intent's currency (Fiscenvo refuses another), never above the
  amount due. `requires_payment_instrument`, `requires_user_action`, `pending`, `failed` and `canceled`
  record nothing.
- **Date.** Ziina's intent carries only its creation time, so a payment is dated on the UAE date Fiscenvo
  first sees it complete (from the `Date` of Ziina's answer). Someone opening Fiscenvo the same day keeps
  it exact; otherwise correct the date on the payment.

**No webhook.** Ziina signs its webhook (`X-Hmac-Signature`), but an account has a single webhook address
(setting one replaces any other, such as a shop's), and it would need three more permissions (`webhooks.receive`,
`jobs.background` and the critical `payments.record`) only to record a payment sooner while nobody is
signed in. Polling is the source of truth.

## Refunds

With `payments.refund` granted, *Record refund* → *Refund to* on a credit note of an invoice paid through
Ziina refunds that payment ([Refunds](../PLUGINS.md#refunds-to-the-original-payment)):

- The plugin reads the payment intent first: it must be `completed`, in the credit note's currency and for
  at least the refund amount; otherwise the refund fails and nothing is sent. The amount is always sent,
  so a refund may be part of the payment (Fiscenvo never asks for more than is left of it).
- It then calls [Create refund](https://docs.ziina.com/api-reference/refund/create) (`POST /api/refund`)
  with the amount in base units (AED 10.50 → `1050`), the currency, `test` from the mode, and Fiscenvo's
  refund id as the refund's `id` (Ziina takes a "client generated UUID").
- **Never twice.** Ziina's refund carries Fiscenvo's id, so before creating one the plugin reads
  [`GET /api/refund/{id}`](https://docs.ziina.com/api-reference/refund/get) with it: a refund made by an
  earlier ask whose answer was lost is reported, not made again; only one Ziina does not know (`404`) is
  created.
- Status: `completed` is refunded (recorded on the credit note), `pending` is asked again when someone opens
  the credit note, `failed` records nothing and shows Ziina's reason. A refusal of the call (`4xx`) fails
  it; any other error leaves it pending and it is asked again.
- The API key must allow refunds (Ziina's `write_refunds` scope).

## Limitations

- **Not tested against Ziina** (no account): the tests use the examples of Ziina's docs.
- The payment page host `pay.ziina.com` is inferred: Ziina's docs show no `redirect_url` example, only that
  its embedded checkout comes from `https://pay.ziina.com`. If your links point elsewhere, Fiscenvo refuses
  them ("returned no valid link") and the manifest needs that site.
- How long an intent without `expiry` stays payable is not documented for the API (Ziina's help centre says
  payment links made in the app do not expire), nor whether a `failed` intent can be paid again: press
  *Pay online* again for a new link.
- A link that Fiscenvo replaces is not cancelled at Ziina (its API has no cancel call); Fiscenvo keeps
  checking it until the provider reports a final status.
- Refunds are not tested against Ziina either. Ziina's docs do not say what reading an unknown refund id
  answers (the plugin takes `404` as "not made"; any other answer keeps the refund pending), whether a
  repeated refund id is refused, nor how many partial refunds a payment takes.
