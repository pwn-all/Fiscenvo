# N-Genius payments

Card payments through Network International's **N-Genius Online**. *Pay online* on an issued invoice opens
an N-Genius hosted payment page for the amount due; the link goes on the invoice, its PDF and its share
page. Once N-Genius reports the order paid, the payment is recorded on the invoice (method 54, online).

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
| `secrets.store` | yes | Keeps the API key; only this plugin can read it |
| `net:api-gateway.ngenius-payments.com` | yes | The live API: creates orders and reads their status |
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
  keeps checking it for a day.
- No refunds through the plugin.
