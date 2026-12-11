# Telr payments

Card payments through **Telr**. *Pay online* on an issued invoice creates a Telr payment link for the
amount due that stays valid until it is paid; the link goes on the invoice, its PDF and its share page.
Once Telr reports it paid, the payment is recorded on the invoice (method 54, online).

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
   *Test mode* while you test (no real charges).
6. **Use it.** On an issued invoice: *Pay online* → *Telr payments*. In test mode, pay with the test card
   4000 0000 0000 0002, CVV 123.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `secrets.store` | yes | Keeps the authentication key and the remote invoice password; only this plugin can read them |
| `net:secure.telr.com` | yes | Telr's gateway: creates the link, checks it, and hosts the page your customers open |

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

## Limitations

- **Not tested against Telr** (no account): the tests use the examples of Telr's docs. The docs show the
  XML request and answer of the remote e-invoice but not its content type (the plugin sends `text/xml`)
  nor which recipient fields are mandatory.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at Telr; Fiscenvo
  keeps checking it for a day. Cancel it in Telr's administration if needed.
- A paid answer without a readable transaction date is not recorded (the server log says so).
- No refunds through the plugin.
