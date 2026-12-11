# Adyen card terminals

Card payments on **Adyen payment terminals** at the till ([POS.md](../POS.md)), through Adyen's cloud
**Terminal API**. The cashier picks a terminal, the amount appears on it, and the till follows the payment
until the card is approved, declined or cancelled. Approved payments can be refunded, in full or in part,
to the card that paid.

Plugin id `ae.fiscenvo.adyen-terminal`, source in [`plugins/adyen-terminal`](../../plugins/adyen-terminal).
Currencies: AED, USD and EUR (your merchant account must accept the till's currency). It implements the
[card-terminal extension point](../PLUGINS.md#card-terminals).

## Setting up

1. **Adyen account and Terminal API.** In the Customer Area (test: `ca-test.adyen.com`, live:
   `ca-live.adyen.com`): *Devices → Device settings → Integrations* → turn on **Enable terminal API**.
2. **API key.** *Developers → API credentials* → *Payments* tab → create or open a credential →
   *Server settings → Authentication → API key* → **Generate API key**; under *Permissions → Roles → POS*
   tick **Cloud Device API** and save. The key needs no other role.
3. **Merchant account.** The name of the merchant account your terminals are assigned to (as shown at the
   top of the Customer Area).
4. **Terminal ids (POIID).** *Devices → Device list → Terminals*: the terminal id is the device model, a
   dash and the serial number without dashes, for example `V400m-324688179`. The model is printed on the
   terminal.
5. **Install the plugin.** Fiscenvo: *Settings → Plugins → Add plugin* → upload `adyen-terminal.fpk`, tick
   the permissions below (the test site only to test). `pos.terminal` is critical: only an owner can
   grant it.
6. **Settings.** On the plugin page: the API key, the merchant account, the environment (`test` or `live`;
   there is no default, so a live account is never used by accident) and the terminals, as
   `POIID=name` separated by commas: `V400m-324688179=Front counter, P400Plus-275039202=Back office`. The
   till offers these terminals only; the plugin refuses any other.
7. **Test.** A test terminal needs an Adyen test card (order it from the test Customer Area); real cards
   and phone wallets work only live. Test payments appear under *Payments → Payment list*.

**Why a list in the settings** and not Adyen's `connectedDevices` call: that call returns only the ids of
terminals online at that moment, without names, and would cost a request each time a till opens. The list
names each terminal for the cashier, includes a terminal that is briefly offline, and lets the admin choose
which terminals of the merchant account the till may charge on. The Management API would need a second
API role and another site.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `pos.terminal` | yes | Sends payments, cancellations and refunds from the till to the terminals and reports how each ended |
| `secrets.store` | yes | Keeps the API key; only this plugin can read it |
| `net:device-api-live.adyen.com` | yes | Adyen's live Cloud Device API. The United Arab Emirates are in Adyen's EU region, whose host has no region suffix |
| `net:device-api-test.adyen.com` | no | Adyen's test Cloud Device API, for testing |

The plugin reads nothing from the books and keeps nothing in its storage: everything it needs to follow or
refund a payment is in the transaction id it gives the till.

## How a card payment works

Every request is a nexo `SaleToPOIRequest` (protocol 3.0) with a `MessageHeader` (`MessageClass`
`Service`, `MessageType` `Request`, `SaleID` `Fiscenvo`, the terminal's `POIID` and a `ServiceID` of 10
letters and digits, unique per terminal) and is sent with the API key in `X-API-Key` to
`https://<host>/v1/merchants/<merchant account>/devices/<POIID>/sync` or `/async`.

- **Sale.** The till sends the amount (major units, `RequestedAmount: 105.0`), the currency and its own
  unique reference (`SaleTransactionID.TransactionID`, with the time stamp from the server's clock: the
  sandbox has none). The payment's `ServiceID` is derived from that reference, so the plugin first asks
  the terminal about it (`TransactionStatusRequest`): if the same sale was already sent, it answers how
  that one stands instead of charging twice. Then the `PaymentRequest` goes to `/async`: Adyen answers
  `ok` once the terminal has it, and the till shows *pending*. A synchronous call would hold the
  connection until the shopper finishes (Adyen times payments out after 150 seconds), far beyond the 15
  seconds a plugin request may last.
- **Following it.** The till asks every few seconds (Adyen suggests five); each time the plugin sends a
  `TransactionStatusRequest` to `/sync` naming the payment's `SaleID` and `ServiceID`. Adyen answers
  `InProgress` while the shopper is busy, or the payment's own `PaymentResponse` once it ended. Only Adyen's
  answer approves, with its authorised amount and currency: a transaction id that already names an approved
  payment is asked about again and approved only if Adyen reports that same payment (`failed` when Adyen no
  longer knows it). Fiscenvo keeps the approval it received itself and never asks again.
- **Cancel.** An `AbortRequest` (`MerchantAbort`) naming the payment, then a status request: `cancelled`
  (Adyen reports `Aborted`), or `approved` when the shopper was faster.
- **Refund.** A referenced refund: a `ReversalRequest` to `/sync` naming the payment's `POITransactionID`
  (`tenderReference.pspReference` and its time stamp, kept in the transaction id), `ReversalReason`
  `MerchantCancel`, the amount as `ReversedAmount` and `currency=<code>` in `SaleToAcquirerData` (needed
  for a partial refund, harmless for a full one), and the till's refund reference. No card is needed. A
  refund sent again with the same reference is answered as it stands.

| Adyen answers | The till sees |
| --- | --- |
| `Result` `Success` (or `Partial`: a partial approval, which the plugin never asks for; the amount is what was charged) | `approved`, with the amount, the card as `MC •••• 1111` (brand and last four digits only) and the PSP reference |
| `ErrorCondition` `InProgress`; a status request without an answer yet (time-out, `5xx`, the terminal not answering in time) | `pending` |
| `Aborted` (cancelled from the till), `Cancel` (on the terminal, or a terminal time-out) | `cancelled` |
| `Refusal`, `WrongPIN`, `InvalidCard`, `PaymentRestriction` | `declined`, with Adyen's `refusalReason` or `message` |
| `Busy`, `DeviceOut`, `NotAllowed`, `MessageFormat`, `UnavailableDevice`, `UnavailableService`, `UnreachableHost`, `LoggedOut`, `InsertedCard` or anything else in the payment's or refund's own response; a sale or refund Adyen rejected (`EventNotification` `Reject`, `401`/`403`, another region `308`, `4xx`) | `failed`, with the reason (a status request rejected that way is an error the till can retry) |
| `NotFound` | `pending` for three minutes after the sale was sent, then `failed` (the terminal never took it); `failed` at once for an id that names an approved payment |

A refund answered `Success` is `approved`: Adyen has accepted it (its docs: "Success means we received your
request"); the final word comes later in Adyen's `CANCEL_OR_REFUND` webhook, which this plugin does not
receive. Check refunds in the Customer Area if one matters.

## Limitations

- **Not tested against Adyen** (no account or terminal): the tests use Adyen's own example messages from
  its API libraries (`payment-sync-success.json` and `payment-sync-error-empty.json` of
  adyen-java-api-library, `pospayment-transaction-status-response.json` and
  `pospayment-reversal-response-success.json` of adyen-dotnet-api-library) and the fields its docs list.
  Unverified: how long a status request waits while a payment is in progress (a request that takes over
  15 seconds counts as `pending`); whether status requests still find a payment days later (Fiscenvo keeps
  the approval it received and never asks again); and whether Adyen refuses a `ServiceID` sent
  twice (the status check before each sale avoids it).
- **Live terminals in Adyen's EU region only**, which includes the UAE. A terminal of another region
  makes Adyen answer `308`; the plugin reports it and the manifest would need that region's site.
- **Refund outcome**: see above. No unreferenced refunds (Adyen enables those per account).
- **No terminal receipts**: the till prints its own. No tips, no gift cards, no stored-value or loyalty
  requests, no offline (store-and-forward) payments, no Mobile (Tap to Pay) solutions (Adyen wants those
  requests from the app on the device).
- **`AdditionalResponse`** must stay in Adyen's default format (URL-encoded). In the Base64 JSON format a
  decline shows only its `ErrorCondition`, without Adyen's reason.
- A cancel pressed in the instant between the terminal receiving a sale and starting it may report
  `cancelled` for a payment that then starts; the terminal shows it, and a later status check finds it.
- Each `ServiceID` of a status or abort request is the time to the millisecond plus two characters; a
  payment's or refund's is a 10-character hash of the till's reference. A clash within 48 hours on one
  terminal is unlikely but not impossible.

## Sources (checked 11 December 2026)

- Terminal API overview, message header and `POITransactionID`:
  <https://docs.adyen.com/point-of-sale/design-your-integration/terminal-api/>
- Cloud communications: endpoints per region (UAE in EU), `X-API-Key`, the Cloud Device API role, sync and
  async, the 150-second time-out:
  <https://docs.adyen.com/point-of-sale/design-your-integration/choose-your-architecture/cloud/>
- Cloud Device API reference (async `200` and `308` for another region):
  <https://docs.adyen.com/api-explorer/cloud-device-api/1/overview>
- Terminal id: <https://docs.adyen.com/point-of-sale/design-your-integration/terminal-api/get-the-terminal-id>
- Payment request and response:
  <https://docs.adyen.com/point-of-sale/basic-tapi-integration/make-a-payment/>
- Transaction status (`InProgress`, `NotFound`, `RepeatedResponseMessageBody`):
  <https://docs.adyen.com/point-of-sale/basic-tapi-integration/verify-transaction-status/>
- Cancel (`AbortRequest`, `MerchantAbort`, `Aborted`):
  <https://docs.adyen.com/point-of-sale/basic-tapi-integration/cancel-a-transaction/>
- Referenced refunds: <https://docs.adyen.com/point-of-sale/basic-tapi-integration/refund-payment/referenced/>,
  <https://docs.adyen.com/unified-commerce/referenced-refunds>, the `ReversalRequest` fields:
  <https://docs.adyen.com/api-explorer/terminal-api/latest/post/reversal> and
  <https://docs.adyen.com/platforms/in-person-payments/split-transactions/split-refunds/refund-split-instructions>
- Error conditions and rejected requests: <https://docs.adyen.com/point-of-sale/error-scenarios>
- Testing: <https://docs.adyen.com/point-of-sale/testing-pos-payments/>
