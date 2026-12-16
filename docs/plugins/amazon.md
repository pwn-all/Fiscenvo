# Amazon.ae plugin

Brings a seller's Amazon.ae orders into the books: each shipped order becomes one **draft invoice**, with
the 5% UAE VAT worked out from Amazon's VAT-inclusive amounts. An order cancelled after it was booked
becomes a **draft credit note**. With the *Issue invoices* setting on (and the permission granted) it also
issues the invoice drafts.

It uses the Selling Partner API (SP-API) with the seller's own **private** app, authorised by the seller
for their account: no Fiscenvo app sits in between. Source: [`plugins/amazon`](../../plugins/amazon), with
the shared booking logic in [`plugins/sales-core`](../../plugins/sales-core). Contract:
[PLUGINS.md](../PLUGINS.md).

## What it books

Every hour (and on the Sync button) the plugin asks the Orders API v2026-01-01 (`searchOrders`, EU
endpoint `sellingpartnerapi-eu.amazon.com`, marketplace `A2VIGQ35RCS4UG`) for orders updated since the
last run whose status is `SHIPPED` or `CANCELLED`, with their proceeds (`includedData=PROCEEDS,FULFILLMENT`).
Orders fulfilled by Amazon (FBA) and by the seller are both booked: the seller is the supplier either way.

| Amazon | Fiscenvo |
| --- | --- |
| Order `SHIPPED` | One draft invoice, in AED, billed to the customer named in the settings. Date: the order's placing date in Dubai (UTC+4). Notes: the Amazon order id |
| Order item | One goods line (`G`): quantity, and the item's `proceedsTotal`, which is what the buyer paid for it: its price, delivery, gift wrap and cash-on-delivery fee, after promotions, VAT included. HS code: the *HS code of your goods* setting |
| Order `CANCELLED` after it was booked | A draft credit note of the whole invoice, reason *supply cancelled* (`DL8.61.1.A`), once |
| Order `CANCELLED` before it was booked | Remembered, nothing booked |
| An item without an amount, in another currency or negative | Not booked: a task *Book Amazon.ae order … by hand* |

**VAT.** Amazon.ae prices include VAT. Amazon shows an item's tax either inside the `ITEM` amount or as a
separate `TAX` amount; `proceedsTotal` includes it in both cases. For a VAT-registered company every line
is standard-rated (`S`) and its net is the VAT-inclusive split below; with *Not registered for VAT* ticked
every line is out of scope (`O`) at what was paid.

The split matches the way Fiscenvo computes an invoice: Fiscenvo charges round(5% × Σ net) on the whole
document, so the plugin takes the VAT once from the order's total (round(paid × 5 / 105)) and shares the
net out over the lines in proportion (largest remainder), with unit prices to four decimals that multiply
back to each line's net. The draft then totals exactly what the buyer paid, except for totals that no net
amount can reach (one in 21), which end one fil above. A draft that differs by more is never issued and
gets a task *Check the draft for …*.

**HS codes.** PINT AE needs a customs tariff (HS) code on every goods line, and Fiscenvo refuses a draft
without one. The Orders API has no HS codes, so every item takes the *HS code of your goods* setting;
without it the run stops with a message. A seller of goods with different codes corrects them on the
drafts (or books those orders by hand).

**Issuing.** Off by default. Issuing gives the invoice its legal number and cannot be undone, so it needs
the critical permission `sales.issue` and the *Issue invoices* setting. From the Sync button the member is
asked to confirm; in the background it is logged as a critical plugin action. A draft that Fiscenvo will
not issue stays a draft and the reason is shown in the last-run status. Sales billed to a **consumer**
customer (kind *individual*, no TRN or TIN, as in the setup below) are issued as simplified tax invoices:
numbered and in the VAT return, but not e-invoices, so they are never sent to your e-invoicing provider
([E-INVOICING.md](../E-INVOICING.md#sales-to-consumers-b2c)). Drafts are not in the VAT return; the
return lists them under `drafts_in_period`.

**Refunds and returns.** A cancellation of a booked order becomes a **draft credit note** crediting the
whole invoice (`create_credit_note_draft`), once; you review and issue it, the plugin never does. When the
invoice is still a draft (or Fiscenvo refuses the note) a task asks you to correct the draft instead.
Refunds after delivery (returns) are **not in the Orders API** (they are in the Finances API, behind the
Finance and Accounting role): issue their credit notes from Seller Central's refund reports.

**Fees.** Not booked by the plugin. Amazon bills its selling and fulfilment fees on its own documents.
Import the settlement report in **Marketplace settlements** ([MARKETPLACES.md](../MARKETPLACES.md)):
with this plugin installed it books only the fees (input VAT with Amazon's tax invoice) and the payout,
and pays the plugin's invoices with each order's money, so no sale is booked twice.

**Once and only once.** The plugin keeps a map of Amazon order ids in its storage. Every step (draft,
issue, each credit note or task) is saved before the next, so a run stopped anywhere continues where it was, on the same
page of results. Runs never overlap: Fiscenvo runs one at a time per install (the button answers "already
running" during a background run, which waits its turn), and the plugin still re-reads its map before
each change. The next search starts at the `lastUpdatedBefore` Amazon returned (or the latest update
seen), so nothing falls between two runs.
After an interruption the host recognizes existing drafts by the order and cancellation IDs.
The plugin retries outstanding review tasks on the next sync.

**Rate limits.** `searchOrders` allows a burst of 20 requests and then about one every three minutes. A
run reads at most 5 pages of 100 orders; an answer `429` ends the run and the next one continues from the
same page. An expired page token (24 hours) starts the same search again; booked orders are skipped.

## Setup

1. **Customer.** In Fiscenvo, create the customer the Amazon.ae sales are billed to, with a distinctive
   name (for example *Amazon.ae customers*, kind *individual*).
2. **Private SP-API app.** As the primary user of your Seller Central account (amazon.ae):
   - Apps and Services → **Develop Apps**: complete the developer profile as a **private developer**
     (your own company only) and request the role **Inventory and Order Tracking** (no restricted role:
     the plugin reads no buyer names or addresses).
   - **Add new app client** (API type *SP API*) with that role. Its **LWA credentials** show the
     **client ID** and **client secret**.
   - **Authorize app** next to the app: this gives the **refresh token** for your account (self
     authorisation).
3. **Install** the plugin (Settings → Plugins → *Add plugin*) and tick the permissions below. Background
   sync needs `PLUGIN_KEY` on the server; without it, use the Sync button.
4. **Settings:** LWA client ID, client secret and refresh token (kept as secrets), the customer's exact
   name, *Import orders from* (`YYYY-MM-DD`, Dubai date; earlier orders are left alone), *HS code of your
   goods*, *Not registered for VAT* if that is the case, *Issue invoices* if wanted.
5. Press **Sync Amazon.ae orders** on the dashboard. The message, and the dashboard widget, show what the
   run did and why it stopped, if it did.

The plugin exchanges the refresh token for an hour's access token on every run (`api.amazon.com`,
`grant_type=refresh_token`) and stores none. SP-API calls carry it as `x-amz-access-token`; no AWS
signature is needed.

## Permissions

| Permission | Required | Why |
| --- | --- | --- |
| `net:api.amazon.com` | yes | Login with Amazon: the access token |
| `net:sellingpartnerapi-eu.amazon.com` | yes | SP-API EU endpoint (serves Amazon.ae): the orders |
| `customers.read` | yes | Finds the customer named in the settings |
| `sales.write` | yes | Creates the draft invoices and the draft credit notes |
| `crm.write` | yes | A task per order to book by hand and per cancellation it cannot credit itself |
| `secrets.store` | yes | The LWA client ID, client secret and refresh token |
| `ui.extend` | yes | The Sync button and the widget |
| `jobs.background` | no | Sync every hour |
| `sales.issue` (critical) | no | Issue the drafts when *Issue invoices* is on |

## Limitations

- Amazon.ae (`A2VIGQ35RCS4UG`) only, in AED; one seller account per install.
- Returns and refunds after delivery are not followed up (see above).
- Amazon orders carry the e-commerce flag. The plugin cannot see the delivery emirate. When destination
  reporting applies, automatic issue leaves a domestic standard-rated order in draft for you to enter it.
- Every item is goods with one HS code; exports are not told apart (that needs the buyer's address, a
  restricted role).
- The invoice date is the order's placing date, not its shipping date.
- The plugin remembers 1,000 orders. Older ones are forgotten and their later cancellations are not
  followed up; it never books a forgotten order again.
- Up to 60 changes (drafts, issues, credit notes, tasks) per run; the rest follows in the next run.
- Not checked against Amazon: there are no SP-API credentials in this project's tests; the requests and
  the parsing are tested against the official Orders API v2026-01-01 model and its examples. Unconfirmed
  there: which role the 2026-01-01 `searchOrders` needs (the role table names only v0 operations), and the
  exact components of `proceedsTotal` beyond the documented example (item plus tax).
