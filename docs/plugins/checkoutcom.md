# Checkout.com payments

Card, Apple Pay and Google Pay payments through a **Checkout.com Payment Link**. *Pay online* on an issued
invoice creates a link for the amount due, valid for 60 days; the link goes on the invoice, its PDF and its
share page. Once Checkout.com has captured the payment, it is recorded on the invoice (method 54, online).
A credit note can refund it to the card that paid.

Plugin id `ae.fiscenvo.checkoutcom`, source in [`plugins/checkoutcom`](../../plugins/checkoutcom).
Currencies: AED, USD, EUR, GBP and SAR (your account must accept the invoice's currency).

> [!IMPORTANT]
> **Payment Links must be enabled on your Checkout.com account.** Checkout.com switches them on: ask your
> account manager or [request support](https://dashboard.checkout.com/support/new)
> ([Create a Payment Link](https://www.checkout.com/docs/payments/accept-payments/create-a-payment-link)).
> Until then, *Pay online* fails with Checkout.com's refusal.

## Setting up

1. **Checkout.com account** with Payment Links enabled (above). A sandbox account is enough to test; its
   client id and keys differ from the live ones.
2. **API prefix.** Dashboard → *Settings* → *Account structure*: the client id is in the top right corner
   (Account owner or Admin role). The prefix is the first 8 characters after `cli_`: the client id
   `cli_vkuhvk4vjn2edkps7dfsq6emqm` gives `vkuhvk4v`, so the live API is `vkuhvk4v.api.checkout.com`
   ([API endpoints](https://www.checkout.com/docs/developer-resources/api/api-endpoints)).
3. **Secret API key.** Dashboard → *Developers* → *Keys* → *Create a new key*: a secret key (`sk_…`).
   Secret keys get every scope by default; if you customise them, keep payment links, payment details and
   refunds. Assign the key to the **one processing channel** you want these payments on, as Checkout.com
   advises for platforms ([Developers](https://www.checkout.com/docs/business-operations/use-the-dashboard/developers),
   [API keys](https://www.checkout.com/docs/developer-resources/api/manage-api-keys/api-keys)).
4. **Processing channel.** Only when the key allows more than one processing channel: the id (`pc_…`) of
   the channel to use, which Checkout.com then requires on every link.
5. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `checkoutcom.fpk` and tick the
   permissions below. The live API is a host template: the dialog asks for the site, enter
   `<prefix>.api.checkout.com` (for testing, the sandbox one `<prefix>.api.sandbox.checkout.com` and the
   sandbox payment page as well).
6. **Settings.** On the plugin page: the secret key, the prefix (the same as the site allowed at install, or
   paste the client id), the environment (`sandbox` or `live`; there is no default, so a live account is
   never used by accident) and, if needed, the processing channel id.
7. **Use it.** On an issued invoice: *Pay online* → *Checkout.com payments*. In the sandbox, pay with the
   test card 4242 4242 4242 4242, any future expiry date, CVV 100.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a payment to the card when a member refunds a credit note to it |
| `secrets.store` | yes | Keeps the secret API key; only this plugin can read it |
| `net:*.api.checkout.com` | yes | Your live API, `<prefix>.api.checkout.com`: the one site named at install, nothing else under it |
| `net:pay.checkout.com` | yes | The live payment page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:*.api.sandbox.checkout.com` | no | Your sandbox API, for testing |
| `net:pay.sandbox.checkout.com` | no | The sandbox payment page, for testing |

## How a payment is recorded

- *Pay online* posts `/payment-links` with `Authorization: Bearer <secret key>`
  ([Manage Payment Links](https://www.checkout.com/docs/payments/accept-payments/create-a-payment-link/manage-payment-links)):
  the amount due in minor units (AED 1,050.50 → `105050`,
  [amount format](https://www.checkout.com/docs/resources/calculating-the-amount)), the currency,
  `capture: true` (charged at once), `expires_in` 5,184,000 seconds (60 days, the most the API allows; the
  default would be 24 hours), the title "Invoice ‹number›" as description, the invoice number as
  `reference` (30 characters at most, the American Express limit), the customer's name and email as frozen
  on the invoice, and the billing country Checkout.com requires: the customer's address country, or `AE`
  when the invoice has none (with the currency it decides which payment methods the page offers).
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads `/payment-links/{id}`. `Active` (also after a declined
  try) and `Expired` record nothing. `Payment Received` names the payment (`payment_id`); the plugin reads
  it (`/payments/{id}`) and reports it paid once its status is `Captured` (or since refunded, or `Paid` for
  an alternative payment method): at the amount captured, in its currency (Fiscenvo refuses another
  currency than the invoice's), dated by `requested_on` in UAE time, once per payment id, never above the
  amount due. An authorised payment waits for Checkout.com's capture.

**No webhook.** Checkout.com signs its webhooks, but a webhook would need three more permissions
(`webhooks.receive`, `jobs.background` and the critical `payments.record`) only to record a payment sooner
while nobody is signed in. Polling is the source of truth.

## Refunds

On a credit note for an invoice paid through this plugin, *Record refund* → *Refund to* the Checkout.com
payment (needs `payments.refund`, granted by an owner). The plugin reads the payment first and refuses a
refund in another currency than the payment's; then it posts `/payments/{id}/refunds` with the amount in
minor units, Fiscenvo's refund id as `reference` and as the `Cko-Idempotency-Key`
([Idempotency](https://www.checkout.com/docs/developer-resources/api/idempotency), kept 72 hours). Before
sending it, the plugin looks in the payment's actions for a refund with that reference, so asking again
never refunds twice, even after the key has expired. Checkout.com accepts it (`202`) with an action id: the refund is *pending* until that action
shows in the payment's actions (`/payments/{id}/actions`) as an approved refund of that amount
(*refunded*) or declined (*failed*). A refusal (`4xx`, e.g. more than can be refunded) fails it at once;
Checkout.com's own errors leave it pending and it is asked again.

## Limitations

- **Not tested against Checkout.com** (no account): the tests use the request and response examples of
  Checkout.com's docs and API reference.
- The live payment page host `pay.checkout.com` is not in Checkout.com's docs, which show only the sandbox
  page (`pay.sandbox.checkout.com`); live links seen on the web use it. If your live links point elsewhere,
  Fiscenvo refuses them ("returned no valid link") and the manifest needs that site.
- Payment methods with extra required fields (Tabby, Tamara, Klarna, PayPal and others: products, shipping
  address) are not filled in; the link targets cards, Apple Pay and Google Pay.
- Creating a link is not idempotent at Checkout.com: if the answer is lost, the retry makes a second link
  that nobody receives and that expires unpaid.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at Checkout.com;
  Fiscenvo keeps checking it until the provider reports a final status. It expires on its own after 60 days.
- A link that expires unpaid stays on the invoice: press *Pay online* again for a new one.

## Terms check

Checked on 11 December 2026: Checkout.com's [Terms & Policies](https://www.checkout.com/legal/terms-and-policies)
and [Service Terms](https://www.checkout.com/legal/service-terms) have no developer or API terms and nothing
against software that calls the API with the merchant's own keys or against publishing such code;
Checkout.com publishes its own back-end SDKs as open source
([SDKs](https://www.checkout.com/docs/developer-resources/sdks)). The Service Terms bind the merchant: use
the services for the purposes agreed with Checkout.com and do "not allow any other third party to access or
use" its Payment Gateway Service without its authorisation (section K 1.1). A company running its own
Fiscenvo with its own key is the merchant itself; an operator hosting Fiscenvo for other companies should
confirm with Checkout.com that holding their keys is authorised. Not legal advice.
