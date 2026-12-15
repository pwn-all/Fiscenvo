# Telr payments

Card payments through **Telr**. *Pay online* on an issued invoice creates a Telr payment link for the
amount due that stays valid until it is paid; the link goes on the invoice, its PDF and its share page.
Once Telr reports it paid, the payment is recorded on the invoice (method 54, online). A credit note can
refund the payment to the card it came from.

Plugin id `ae.fiscenvo.telr`, source in [`plugins/telr`](../../plugins/telr). Currencies: AED, USD, EUR,
GBP and SAR (your store must accept the invoice's currency).

**Why a Telr e-invoice and not a payment page order.** Telr's hosted payment page order is "only valid for
a short time", too short for a link that sits on an invoice for weeks, and QuickLinks cannot be checked.
So the plugin creates a Telr e-invoice through Telr's remote interface *without* its details section: Telr
then emails nobody and only returns the payment link, and the order API's `check` call tells whether that
invoice is paid.

## Setting up

1. **Telr account** with the Hosted Payment Page and **E-Invoicing** services (ask Telr to enable
   e-invoicing if its menu is missing).
2. **Store ID and authentication key.** In Telr's merchant administration: the store ID and the
   authentication key of the Hosted Payment Page integration (used to check payments).
3. **Remote invoice password.** In the e-invoicing configuration, *Remote* section: create the password
   for remote requests (used to create links).
4. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `telr.fpk`, tick the
   permissions below.
5. **Settings.** On the plugin page: store ID (digits), authentication key, remote invoice password, and
   *Test mode* while you test (no real charges). For refunds also the **Remote API authentication key**: ask
   Telr to enable the Remote API integration for your store, then copy its authentication key from Telr's
   merchant administration.
6. **Use it.** On an issued invoice: *Pay online* → *Telr payments*. In test mode, pay with the test card
   4000 0000 0000 0002, CVV 123.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a payment to the card when a member refunds a credit note to it (critical: an owner grants it) |
| `secrets.store` | yes | Keeps the authentication keys and the remote invoice password; only this plugin can read them |
| `net:secure.telr.com` | yes | Telr's gateway: creates the link, checks it, refunds it, and hosts the page your customers open |

## How a payment is recorded

- *Pay online* posts the remote e-invoice request (`invoice_create.xml`): the amount due in major units
  with two decimals (`1050.50`), the currency, the title "Invoice ‹number›", the test flag, and the
  customer's name (the last word as surname) and email as frozen on the invoice. Telr accepts only Latin
  text, so other characters are dropped (an Arabic-only name becomes "Customer").
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which sends Telr's `check` with the invoice reference. Status 4
  (*Paid*) is paid: Fiscenvo records it once per Telr invoice reference, at Telr's amount, in the invoice's
  currency, never above the amount due, dated by the transaction date (Telr gives it in Gulf time).
  2 (*Not paid*), 6 (*Cancelled*) and 7 (*Expired*) record nothing.

**No webhook.** Telr's transaction advice is checked with a plain SHA-1 of a shared secret and the fields,
not an HMAC, and would need three more permissions (`webhooks.receive`, `jobs.background` and the critical
`payments.record`) only to record a payment sooner while nobody is signed in. Polling is the source of
truth.

## Refunds

On a credit note for an invoice paid through Telr: *Record refund* → *Refund to* → the Telr payment (see
[Refunds to the original payment](../PLUGINS.md#refunds-to-the-original-payment)). Needs `payments.refund`
and the Remote API authentication key.

- The plugin asks Telr's `check` about the e-invoice for its sale transaction (the invoice must be paid, in
  the credit note's currency), then sends a Remote API `refund` of that transaction
  ([Request methods](https://telr-api.readme.io/reference/request-methods)): class `ecom`, the amount in
  major units with two decimals (`250.00`), the currency, the test flag, and Fiscenvo's refund id as the cart
  ID. Telr allows a refund of a sale up to its amount, so partial refunds work; several partial refunds of one
  sale are not documented.
- Telr answers at once ([Response](https://telr-api.readme.io/reference/authorisation-response-1)): status
  `A` is refunded and recorded on the credit note with Telr's transaction reference; any other status or an
  error refunded nothing and shows Telr's message.
- **Never twice.** Telr takes no idempotency key and has no call to look a refund up, so the plugin stores a
  note before sending. If the answer is lost (a network error, a Telr outage), asking again cannot tell
  whether Telr refunded: the refund stays **pending** with a message to look for its cart ID (the refund id)
  in Telr's administration. It is never sent a second time; check it there and, if it did not go through,
  refund by hand.

## Limitations

- **Not tested against Telr** (no account): the tests use the examples of Telr's docs. The docs show the
  XML request and answer of the remote e-invoice but not its content type (the plugin sends `text/xml`)
  nor which recipient fields are mandatory.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at Telr; Fiscenvo
  keeps checking it until the provider reports a final status. Cancel it in Telr's administration if needed.
- A paid answer without a readable transaction date is not recorded (the server log says so).
- Refunds are not tested against Telr either: the Remote API documents a refund request but no refund
  answer (the plugin reads it like the documented payment answer), and whether it takes several partial
  refunds of one sale is not documented. The Remote API needs its own authentication key, which Telr
  issues once it enables that integration.
- A refund whose answer was lost stays pending in Fiscenvo (see above).
