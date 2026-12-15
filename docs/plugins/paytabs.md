# PayTabs payments

Card payments through **PayTabs** (UAE region). *Pay online* on an issued invoice creates a PayTabs invoice
for the amount due; its link goes on the invoice, its PDF and its share page and stays payable until it is
paid or cancelled. Once PayTabs reports it paid, the payment is recorded on the invoice (method 54, online).
A credit note can refund the payment to the card it came from.

Plugin id `ae.fiscenvo.paytabs`, source in [`plugins/paytabs`](../../plugins/paytabs). Currencies: AED,
USD, EUR, GBP and SAR (your profile must accept the invoice's currency).

**Why a PayTabs invoice.** PayTabs' [Invoices API](https://docs.paytabs.com/manuals/PT-API-Endpoints/Integration-Types-Manuals/Invoices-APIs/Invoices-Step-3-Initiating-Payment/Invoices-Initiating-Payment/)
makes a link meant to be sent to the customer, and an invoice
[expires only when an expiry date was set](https://docs.paytabs.com/manuals/PT-API-Endpoints/Integration-Types-Manuals/Invoices-APIs/Invoices-Step-7-Manage-Transactions/Invoices-Step-7-Invoice-status/).
The plugin sets none, and the invoice status API tells when it is paid.

## Setting up

1. **PayTabs account in the UAE region.** Registering creates a **test profile** (it accepts only PayTabs'
   test cards); the **live profile** comes after PayTabs approves your onboarding and has another profile
   ID. The plugin only talks to the UAE endpoint `secure.paytabs.com`: a profile of another region does not
   authenticate there.
2. **Profile ID.** In the PayTabs merchant dashboard, the number of the profile (test or live) you use.
3. **Server key.** Dashboard → *Developers → API Keys → Key management*: a **server key** of that profile
   (not a client or SDK key). If you limit the key to IP addresses, add your Fiscenvo server's.
4. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `paytabs.fpk`, tick the
   permissions below.
5. **Settings.** On the plugin page: the profile ID (digits) and the server key. Test or live is the profile
   you enter, so there is no environment setting: a test profile's links take only test cards.
6. **Use it.** On an issued invoice: *Pay online* → *PayTabs payments*. With a test profile, pay with a card
   from the dashboard's *Developers → Testing → Test cards*.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `payments.provider` | yes | Creates the invoice link for an invoice's amount due and reports when it is paid |
| `payments.refund` | no | Refunds a payment to the card when a member refunds a credit note to it (critical: an owner grants it) |
| `secrets.store` | yes | Keeps the server key; only this plugin can read it |
| `net:secure.paytabs.com` | yes | PayTabs' UAE gateway: creates the invoice, checks it, refunds it, and hosts the page your customers open |

## How a payment is recorded

- *Pay online* posts `/payment/invoice/new` with the server key in `authorization`: `tran_type: sale`
  (charged at once), `tran_class: ecom`, the invoice number as `cart_id` (64 characters at most), the
  title "Invoice ‹number›" as `cart_description` and as the one line item, the amount due in major units
  as PayTabs' examples send it (AED 1,050.50 → `1050.5`), the currency, and the customer's name and email
  as frozen on the invoice to prefill the payment page. No expiry date, no callback.
- Whenever a member opens the invoice, the invoice list or the dashboard (at most once a minute per
  invoice), Fiscenvo asks the plugin, which reads `/payment/invoice/{id}/status`. Once it is `paid`, the
  plugin queries its transaction (`/payment/query` with the `tran_ref`): an authorised transaction
  (`response_status` `A`) is recorded once per transaction reference, at PayTabs' `cart_amount`, in its
  `cart_currency` (Fiscenvo refuses another currency), never above the amount due, dated by its
  `transaction_time` in UAE time. `pending`, `overdue`, `canceled` and `expired` record nothing.

**No webhook.** PayTabs can post a server-to-server callback, but it would need three more permissions
(`webhooks.receive`, `jobs.background` and the critical `payments.record`) only to record a payment sooner
while nobody is signed in. Polling is the source of truth.

## Refunds

On a credit note for an invoice paid through PayTabs: *Record refund* → *Refund to* → the PayTabs payment
(see [Refunds to the original payment](../PLUGINS.md#refunds-to-the-original-payment)). Needs
`payments.refund`.

- The plugin queries the paid transaction (it must be in the credit note's currency), then posts a follow-up
  `refund` to `/payment/request`
  ([Refund Transaction](https://docs.paytabs.com/manuals/PT-API-Endpoints/Integration-Types-Manuals/Invoices-APIs/Invoices-Step-7-Manage-Transactions/Invoices-Step-7-Refund-Transaction/)):
  `tran_ref` of the sale, `tran_class: ecom`, the amount in major units as for payments (`250`, `99.99`),
  the currency, the credit note's reason as `cart_description` (`Refund` without one) and Fiscenvo's refund id
  as `cart_id`. PayTabs refunds a part of a sale where the payment method supports it, never more than the
  sale took (it refuses the request otherwise).
- The refund transaction's `response_status`: `A` is refunded and recorded on the credit note with its
  `tran_ref`; `P` (pending) and `H` (on hold) are asked again; `D`, `E` and other statuses refunded nothing
  and show PayTabs' message. A refusal of the request (4xx) refunds nothing.
- **Never twice.** The refund's `cart_id` is Fiscenvo's refund id. Before sending, the plugin notes the
  refund in its storage; asked again without PayTabs' `tran_ref` (an answer lost on the way), it first
  queries PayTabs by that cart
  ([Query Transaction](https://docs.paytabs.com/manuals/PT-API-Endpoints/Integration-Types-Manuals/Managed-Form/Managed-Form-Step-7-Manage-Transactions/Managed-Form-Step-7-Query-Transaction/))
  and only sends the refund again when PayTabs has none.

## Limitations

- **Not tested against PayTabs** (no account): the tests use the request and response examples of
  PayTabs' docs.
- PayTabs' docs list `cart_amount` as "int, float or string" without saying how many decimals; the plugin
  sends a number with at most two, as the invoice examples do, so only two-decimal currencies are offered.
- When the invoice has no customer email, PayTabs asks the payer for the billing details it misses.
- A link that Fiscenvo replaces (new link, or the amount due changed) is not cancelled at PayTabs; Fiscenvo
  keeps checking it until the provider reports a final status. Cancel it in the PayTabs dashboard if needed.
- A paid invoice whose transaction has no readable amount or time is not recorded (the server log says so).
- Refunds are not tested against PayTabs either. Its docs do not say what a query by a cart with no
  transactions answers; if it is an error, a refund whose first answer was lost stays pending until PayTabs
  answers the query. PayTabs limits queries by cart to 20 a minute.
