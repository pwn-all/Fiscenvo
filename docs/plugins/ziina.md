# Ziina payments

Card, Apple Pay and Google Pay payments through **Ziina**. *Pay online* on an issued invoice creates a Ziina
payment page for the amount due; its link goes on the invoice, its PDF and its share page. Once Ziina
reports the payment complete, it is recorded on the invoice (method 54, online).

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
| `secrets.store` | yes | Keeps the API key; only this plugin can read it |
| `net:api-v2.ziina.com` | yes | Ziina's API: creates payment intents and reads their status |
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

## Limitations

- **Not tested against Ziina** (no account): the tests use the examples of Ziina's docs.
- The payment page host `pay.ziina.com` is inferred: Ziina's docs show no `redirect_url` example, only that
  its embedded checkout comes from `https://pay.ziina.com`. If your links point elsewhere, Fiscenvo refuses
  them ("returned no valid link") and the manifest needs that site.
- How long an intent without `expiry` stays payable is not documented for the API (Ziina's help centre says
  payment links made in the app do not expire), nor whether a `failed` intent can be paid again: press
  *Pay online* again for a new link.
- A link that Fiscenvo replaces is not cancelled at Ziina (its API has no cancel call); Fiscenvo keeps
  checking it for a day.
- No refunds through the plugin.
