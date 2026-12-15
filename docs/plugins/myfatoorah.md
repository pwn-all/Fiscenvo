# MyFatoorah payments

Online payments through **MyFatoorah** (UAE accounts). *Pay online* on an issued invoice creates a
MyFatoorah payment link for the amount due; the link goes on the invoice, its PDF and its share page and
stays valid until the invoice's due date, and at least 30 days (an invoice without a due date gets the
expiry set in your MyFatoorah profile). Once MyFatoorah reports the invoice paid, the payment is recorded on
the invoice (method 54, online). The customer sees the payment methods enabled on your MyFatoorah account.
A credit note for the invoice can give the money back through MyFatoorah ([Refunds](#refunds)).

Plugin id `ae.fiscenvo.myfatoorah`, source in [`plugins/myfatoorah`](../../plugins/myfatoorah). Currency:
AED only (see Limitations).

## Setting up

1. **MyFatoorah UAE account** (portal `ae.myfatoorah.com`).
2. **Link expiry.** For an invoice without a due date MyFatoorah uses the invoice expiry of your account
   profile: set it in the portal to cover your payment terms.
3. **API token.** Log in with the *Super Master Account* → *Integration Settings → API Key* → *Add*: a name,
   an expiry date, active, and the permissions to create payments and read invoices (and to create and read
   refunds, to refund through the plugin). Copy the token.
4. **Testing.** Either MyFatoorah's public test token (on its [API Key](https://docs.myfatoorah.com/docs/api-key)
   page) or your own demo account: register at `registertest.myfatoorah.com` (country Kuwait, skip the bank
   details) and email tech@myfatoorah.com to activate it. The test portal is `demo.myfatoorah.com`.
5. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `myfatoorah.fpk`, tick the
   permissions below (the test sites only if you test; `payments.refund` only if you want refunds through
   MyFatoorah, an owner grants it).
6. **Settings.** On the plugin page: the API token and the environment (`test` or `live`; there is no
   default, so a live account is never used by accident).
7. **Use it.** On an issued invoice: *Pay online* → *MyFatoorah payments*. In the test environment, pay
   with a card from MyFatoorah's [test cards](https://docs.myfatoorah.com/docs/test-cards).

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the payment link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Asks MyFatoorah to refund a payment when a member refunds a credit note to it, and follows the refund until MyFatoorah has made it ([Refunds](#refunds)) |
| `secrets.store` | yes | Keeps the API token; only this plugin can read it |
| `net:api-ae.myfatoorah.com` | yes | MyFatoorah's UAE API: creates the link, checks it, asks for and follows refunds |
| `net:ae.myfatoorah.com` | yes | MyFatoorah's UAE payment page your customers open. The plugin never calls it; Fiscenvo only accepts a payment link on a site the plugin was granted |
| `net:apitest.myfatoorah.com` | no | MyFatoorah's test API, for testing |
| `net:demo.myfatoorah.com` | no | MyFatoorah's test payment page, for testing |

## How a payment is recorded

- *Pay online* creates a MyFatoorah invoice (`POST /v3/payments`) with `NotificationOption: LINK`, so
  MyFatoorah emails and texts nobody and only returns the link: the amount due as a decimal number in major
  units (AED 1,050.50 → `1050.5`), the currency, `OperationType: PAY` (charged at once, no capture step),
  the invoice number as the order's `ExternalIdentifier` and the customer's `Reference`, and the customer's
  name and email when the invoice has them. With a due date it also sends `PaymentExpiry`: the end of the
  due date in UAE time (23:59:59, sent as 19:59:59 UTC), and never sooner than 30 days after the link is
  made, so an overdue invoice still gets a usable link.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads the invoice back (`GET /v3/invoices/{id}`). Status `PAID`
  (it has a successful transaction) is paid: Fiscenvo records it once per MyFatoorah invoice, at the amount
  shown to the customer, in the invoice's currency, never above the amount due, dated by the successful
  transaction (UTC, turned into the UAE date). MyFatoorah's service charge is deducted from what it pays
  you; record it as a bank fee when the payout arrives.

## Refunds

On a credit note for an invoice paid through MyFatoorah: *Record refund* → *Refund to* → the MyFatoorah
payment ([PLUGINS.md](../PLUGINS.md#refunds-to-the-original-payment)). Needs `payments.refund`.

- The plugin reads the invoice (`GET /v3/invoices/{id}`) for the `PaymentId` of its successful transaction
  and asks for the refund with [Create Refund](https://docs.myfatoorah.com/reference/create-refund)
  (`POST /v3/refunds`): the `PaymentId`, the amount as a decimal number (AED 250.50 → `250.5`), the credit
  note's reason as `Comment` (200 characters) and Fiscenvo's refund id as `ExternalIdentifier`.
- **Amounts.** MyFatoorah refunds in the account's base currency, so the plugin refuses a refund when the
  invoice's base currency is not the credit note's (AED). Partial refunds are allowed, several per payment,
  until the payment is refunded in full; MyFatoorah refuses more than what is left, and the refund also
  needs enough *available refund balance* on your MyFatoorah account
  ([Refunds](https://docs.myfatoorah.com/docs/refunds)).
- **Status.** A new refund is `Pending`: MyFatoorah's finance team (or *Auto Refund*, when switched on for
  your account) carries it out. Fiscenvo keeps it pending and asks again when the credit note, its invoice
  or the list is opened; the plugin reads it with
  [Get Refund Details](https://docs.myfatoorah.com/reference/get-refund-details)
  (`GET /v3/refunds/{id}`). `Refunded` is recorded on the credit note (MyFatoorah's refund id as its
  reference); `Canceled` records nothing and frees the amount.
- **Never twice.** MyFatoorah has no idempotency key, and it warns that preventing duplicate refunds is the
  merchant's job. Before its first request for a refund the plugin notes the refund id in its own storage;
  asked again without MyFatoorah's refund id (an answer lost on the way), it lists the invoice's refunds
  ([GetRefundStatus](https://docs.myfatoorah.com/reference/get-refund-status) by `InvoiceId`) and takes the
  one whose `ExternalIdentifier` is Fiscenvo's refund id; only when there is none does it ask again. A
  refused MyFatoorah answer of the invoice or the list leaves the refund pending.

**No webhook.** MyFatoorah can sign its webhooks, but polling is needed anyway (a webhook can be missed),
and a webhook would only record a payment sooner while nobody is signed in, at the price of three more
permissions (`webhooks.receive`, `jobs.background` and the critical `payments.record`).

## Limitations

- **Not tested against MyFatoorah** (no account): the tests use the examples of MyFatoorah's v3 API docs.
- **UAE accounts only.** MyFatoorah has one API host per country; the plugin asks for the UAE's.
- **AED only.** MyFatoorah's `Currency` is the currency *shown* to the customer; anything other than the
  account's base currency is converted by MyFatoorah. The plugin offers only AED, the UAE base currency,
  so the customer pays exactly the invoice's amount.
- The live payment page host `ae.myfatoorah.com` is inferred: MyFatoorah's docs show only test links, on
  its test portal `demo.myfatoorah.com`, and `ae.myfatoorah.com` is the UAE portal. If your live links use
  another site, Fiscenvo refuses the link ("returned no valid link") and the manifest needs that site.
- MyFatoorah answers "No invoices match this InvoiceId" for an invoice nobody has tried to pay yet; the
  plugin reads that as unpaid.
- An invoice without a due date gets the link expiry of your MyFatoorah profile; with one, the link lasts
  until the due date and at least 30 days, even if your profile's expiry is longer.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at MyFatoorah;
  Fiscenvo keeps checking it until the provider reports a final status.
- **Refunds not tested against MyFatoorah**: the tests use the examples of MyFatoorah's refund docs.
  What `GetRefundStatus` answers for an invoice without refunds is not documented; the plugin reads a `400`
  as "none". It is only asked after a first request whose answer was lost.
- The refund ids the plugin notes in its storage are never deleted (about 60 bytes each).
