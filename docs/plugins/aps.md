# Amazon Payment Services payments

Card payments through **Amazon Payment Services** (APS, formerly PAYFORT). *Pay online* on an issued invoice
creates an APS payment link for the amount due; the link goes on the invoice, its PDF and its share page
and stays payable until 30 days after the invoice's due date. Once APS reports the link paid, the payment
is recorded on the invoice (method 54, online). A credit note can refund it to the card that paid.

Plugin id `ae.fiscenvo.aps`, source in [`plugins/aps`](../../plugins/aps). Currencies: AED, USD, EUR, GBP
and SAR (your APS account must accept the invoice's currency). Not to be confused with the
[Amazon.ae](amazon.md) sales-channel plugin.

**Why a payment link.** APS' [Payment Links API](https://paymentservices.amazon.com/docs/api/accepting-payments/payment-link/generate)
makes a link meant to be sent to the customer, with an absolute expiry date, and the
[Check Payment Link Status API](https://paymentservices.amazon.com/docs/api/accepting-payments/payment-link/check-payment-link-status)
tells whether it is paid, for how much and in which currency.

## Setting up

1. **APS account.** A test (sandbox) account comes with the sign-up; the live account after APS approves
   your onboarding. Each has its own credentials. Payment links must be available on the account.
2. **Payment link settings.** In the APS dashboard: *General Information* → the English and Arabic terms
   and conditions URLs; *Technical Settings → Redirection* → a URL in the required fields (your website or
   terms URL: the plugin uses no webhook). APS asks for both before it creates links
   ([create a payment link](https://paymentservices.amazon.com/docs/accepting-payments/no-code/payment-links/create_payment-link)).
3. **Credentials.** *Merchant Management → Integration Settings → Security Settings*: the merchant
   identifier, the access code, the SHA type, the SHA request phrase and the SHA response phrase. Set the SHA
   type to SHA-256 (recommended) or SHA-512; the HMAC types are not supported.
4. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `aps.fpk`, tick the
   permissions below (the sandbox sites only if you test with a test account; `payments.refund` only if you
   want refunds through APS).
5. **Settings.** On the plugin page: the merchant identifier, the access code, both SHA phrases, the SHA type
   and the environment (`test` or `live`; there is no default, so a live account is never used by accident).
6. **Use it.** On an issued invoice whose customer has an email address: *Pay online* → *Amazon Payment
   Services payments*. On a test account, pay with one of APS'
   [test cards](https://paymentservices.amazon.com/docs/developer-resources/test-cards).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a credit note to the card that paid, when a member asks for it (critical: an owner grants it) |
| `secrets.store` | yes | Keeps the access code and both SHA phrases; only this plugin can read them |
| `net:paymentservices.payfort.com` | yes | The live API: creates links, reads their status, refunds |
| `net:checkout.payfort.com` | yes | The live payment page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:sbpaymentservices.payfort.com` | no | The sandbox API, for testing |
| `net:sbcheckout.payfort.com` | no | The sandbox payment page, for testing |

## How a payment is recorded

- *Pay online* posts `PAYMENT_LINK` to `/FortAPI/paymentApi`: the amount due in minor units (AED 1,250.00
  → `125000`), the currency, `link_command: PURCHASE` (charged at once), `notification_type: NONE` (APS
  sends nothing; Fiscenvo shows the link), the customer's email (mandatory at APS; an invoice whose customer
  has none gets a clear error) and name (when it is in Latin letters), the title "Invoice ‹number›", and
  `request_expiry_date`: the end of the 30th day after the due date in UAE time (after today when the
  invoice is overdue or has no due date), e.g. `2027-01-30T23:59:59+04:00`.
- Each link gets its own `merchant_reference`, as APS requires: the invoice number (letters, digits, `-`,
  `_`, `.`) and the time, `INV/2026/7` → `INV-2026-7-20261211093015` (40 characters at most).
- Every request is signed as APS documents ([signature](https://paymentservices.amazon.com/docs/developer-resources/signature)):
  the parameters sorted by name, `name=value` with nothing between them, wrapped in the SHA request phrase,
  hashed with the SHA type. Every answer's signature is checked the same way with the SHA response phrase
  (constant-time compare) before anything in it is used; an answer that fails it is an error, never a
  status.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which sends `CHECK_PAYMENT_LINK_STATUS` with the link's
  `merchant_reference`. `Paid` is paid: Fiscenvo records it once per reference, at APS' amount, in APS'
  currency (Fiscenvo refuses another one), never above the amount due. APS gives no payment date, so
  Fiscenvo dates it with the UAE date of the check that sees it paid. `Open` is pending, `Closed` and
  `Expired` record nothing.

**No webhook.** APS posts the payment result to the merchant's notification URL, signed like the API
answers, but a webhook would need three more permissions (`webhooks.receive`, `jobs.background` and the
critical `payments.record`) only to record a payment sooner while nobody is signed in. Polling is the source
of truth.

## Refunds

*Record refund → Refund to* on a credit note sends `REFUND` ([refund](https://paymentservices.amazon.com/docs/api/managing-payments/refund))
with the link's `merchant_reference`, the amount in minor units, the invoice's currency, the credit note's
reason as `order_description` (its letters, digits and `' / . _ - # : $`) and Fiscenvo's refund id as
`maintenance_reference`. Status `06` is refunded, `07` (refund failed) and `00` (invalid request) failed,
`15`, `19`, `20` and `40` pending.

APS has no idempotency key, so the plugin notes in its own storage that a refund is about to be sent; when
the same refund is asked again (an answer lost, or a pending one), it first looks it up by its
`maintenance_reference` (`CHECK_STATUS`, which then answers about that one refund) and sends it again only
when APS answers "Order not found". An answer it cannot read keeps the refund pending, never sends it twice.

## Terms

Checked on 11 December 2026: APS' [Conditions of Use](https://paymentservices.amazon.com/conditions-of-use)
license the APS website and services for the user's own use and forbid incorporating, redistributing or
reverse engineering APS software (its SDKs and plugins). This plugin contains no APS software or
documentation text: it calls the documented API with the merchant's own credentials, as APS' developer
documentation describes for merchants' own systems. No published APS term forbids an independent
integration; the merchant's use of the API is governed by its merchant agreement with APS.

## Limitations

- **Not tested against APS** (no account): the tests use the request and answer examples of APS' docs. The
  signature page shows a placeholder digest, so the tests check the documented string to sign and digests
  computed from it independently.
- APS' docs do not say how far ahead a link's expiry may be; the plugin asks for at most 30 days after the
  due date. They give no payment date for a link, so the payment is dated when Fiscenvo sees it paid.
- The refund lookup's "not found" answer is not shown in APS' docs; the plugin takes message `036`
  ("Order not found"). Another answer keeps a refund pending (check it in the APS dashboard, *Order
  Transaction Management*) instead of risking a second refund.
- The refund is sent by the link's `merchant_reference`; APS' docs show `CHECK_STATUS` and `REFUND` by the
  original transaction's `merchant_reference` but do not spell out that a link's payment carries the link's.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not closed at APS; Fiscenvo keeps
  checking it until the provider reports a final status. Close it in the APS dashboard (*Invoice Management*) if needed.
- Invoices without a customer email cannot get a link (APS requires one and blocks made-up addresses).
