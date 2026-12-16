# N-Genius payments

Card payments through Network International's **N-Genius Online**. *Pay online* on an issued invoice opens
an N-Genius hosted payment page for the amount due; the link goes on the invoice, its PDF and its share
page. Once N-Genius reports the order paid, the payment is recorded on the invoice (method 54, online). A
credit note can refund the payment to the card it came from.

Plugin id `ae.fiscenvo.ngenius`, source in [`plugins/ngenius`](../../plugins/ngenius). Currencies: AED,
USD and EUR (your outlet must accept the invoice's currency).

## Setting up

1. **Get an N-Genius account.** For testing, create a sandbox account yourself ("Create a test account" on
   network.ae; portal `portal.sandbox.ngenius-payments.com`). Live accounts come from Network International.
2. **API key.** In the N-Genius portal: *Settings → Integration → Service Accounts* → create a service
   account and copy its API key.
3. **Outlet reference.** *Settings → Organizational Hierarchy* → select the outlet and copy its reference
   (a UUID).
4. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `ngenius.fpk`, tick the
   permissions below (the sandbox sites only if you test with a sandbox account).
5. **Settings.** On the plugin page: the API key, the outlet reference and the environment (`sandbox` or
   `live`; there is no default, so a live account is never used by accident).
6. **Use it.** On an issued invoice: *Pay online* → *N-Genius payments*. In the sandbox, pay with the test
   Visa card 4012 0010 3714 1112.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment page for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a payment to the card when a member refunds a credit note to it (critical: an owner grants it) |
| `secrets.store` | yes | Keeps the API key; only this plugin can read it |
| `net:api-gateway.ngenius-payments.com` | yes | The live API: creates orders, reads their status and refunds them |
| `net:paypage.ngenius-payments.com` | yes | The live payment page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:api-gateway.sandbox.ngenius-payments.com` | no | The sandbox API, for testing |
| `net:paypage.sandbox.ngenius-payments.com` | no | The sandbox payment page, for testing |

## How a payment is recorded

- *Pay online* asks N-Genius for an access token and creates an order: `action: PURCHASE` (charged at
  once), the amount due in minor units (AED 1,050.50 → `105050`), the invoice number as
  `merchantOrderReference` (letters, digits and hyphens: `INV/2026/7` → `INV-2026-7`), the customer's email
  when the invoice has one, and up to five card attempts so a declined card does not spoil the link.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads the order back. A payment in state `PURCHASED` or
  `CAPTURED` is paid: Fiscenvo records it once per order reference, in the invoice's currency, never above
  the amount due, dated in UAE time.
- Access tokens last five minutes; the plugin keeps the last one in its own (encrypted) storage and gets a
  new one when N-Genius refuses it.

**No webhook.** N-Genius webhooks are not signed (only an optional custom header) and are sent once without
retries, so polling is needed anyway. A webhook would only record a payment sooner while nobody is signed
in, at the price of three more permissions (`webhooks.receive`, `jobs.background` and the critical
`payments.record`), so the plugin does without.

## Refunds

On a credit note for an invoice paid through N-Genius: *Record refund* → *Refund to* → the N-Genius payment
(see [Refunds to the original payment](../PLUGINS.md#refunds-to-the-original-payment)). Needs
`payments.refund`.

- The plugin reads the order, takes its purchased (or captured) payment, checks that it is in the credit
  note's currency, and posts the amount in minor units (AED 250.00 → `25000`) to the payment's own
  `cnp:refund` link (or its capture's), only on the same API host, outlet and order
  ([Refund a capture](https://docs.ngenius-payments.com/reference/refund-a-capture-1)). Partial refunds and
  several refunds of one payment are allowed, up to what it took; a multi-currency-pricing payment can only be
  refunded in full, and a DCC payment is refunded in AED (N-Genius refuses otherwise:
  [DCC refunds](https://docs.ngenius-payments.com/reference/global-blue-dcc-after-payment)).
- The refund's state: `SUCCESS` is refunded and recorded on the credit note with N-Genius' refund id;
  `VOID` (a refund cancelled before the night's settlement:
  [Cancel a refund request](https://docs.ngenius-payments.com/reference/cancel-a-refund-request)) or `FAILED`
  refunded nothing; anything else is asked again. A refusal of the request (4xx) refunds nothing and shows
  N-Genius' reason.
- **Never twice.** N-Genius takes no idempotency key and a refund carries no reference of ours. Before the
  request the plugin marks the refund id in its storage; N-Genius' answer names the new refund (the one of
  this amount the payment did not have just before: Fiscenvo makes one refund of an invoice at a time), and
  the plugin keeps that answer, so asked again it reads that refund by its id and sends nothing. A refund
  whose answer never came stays pending with a message to check it in the N-Genius portal: there is no way
  to tell it from another refund of the same payment (another credit note's, or one made by hand), so it is
  never guessed and never sent again. Fiscenvo keeps its amount held meanwhile. An answer that accepts
  the refund without listing it is treated the same way. (Changed in 1.1.1: 1.1.0 took a new refund of the
  same amount for this one, or sent the request again.)

## Limitations

- **Not tested against N-Genius** (no account): the tests use the request and response examples of the
  N-Genius docs.
- The live payment page host `paypage.ngenius-payments.com` is inferred from the sandbox one; N-Genius'
  docs show only sandbox payment pages. If your live orders link to another site, Fiscenvo refuses the
  link ("returned no valid link") and the manifest needs that site.
- N-Genius lists `emailAddress` and the billing name as mandatory, but its own example creates an order
  without them. The plugin sends the email when the invoice's customer has one and no billing address.
- How long an unpaid order stays payable is not documented by N-Genius.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at N-Genius; Fiscenvo
  keeps checking it until the provider reports a final status.
- Refunds are not tested against N-Genius either. The docs show the refund on a payment's answer, not on
  the order's; the plugin reads them from the order's payment the same way. Refund states other than
  `SUCCESS` and `VOID` are not documented (`FAILED` is assumed; unknown ones keep the refund pending).
- The plugin's refund notes stay in its storage (a few dozen bytes each).
