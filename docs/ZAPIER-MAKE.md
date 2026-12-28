# Zapier and Make

Connect a Fiscenvo company to Zapier or Make with an API token: react instantly when an invoice is
issued or paid, or a customer or expense is created, and create customers, invoice drafts and expenses
from other apps.

The apps live in this repository and are installed **privately** into your own Zapier or Make account:

- [`integrations/zapier/`](../integrations/zapier): a Zapier Platform CLI app (Node.js 22, `zapier-platform-core`);
- [`integrations/make/`](../integrations/make): a Make custom app as JSON files ([import steps](../integrations/make/README.md)).

Both use the same [REST hooks](#rest-hooks-api) for their instant triggers and the ordinary
[HTTP API](API.md) for everything else.

## What you can do

| | Zapier | Make |
| - | ------ | ---- |
| **Triggers** (instant) | Invoice Issued, Invoice Paid, New Customer, New Expense | Watch Events (choose one of the same four when adding the webhook) |
| **Actions** | Create Customer, Create Invoice Draft, Create Expense | Create a Customer, Create an Invoice Draft, Create an Expense |
| **Search** | Find Customer (name, email or TRN) | Search Customers |

A trigger gives the whole record (the invoice with its customer, lines and totals; the customer; the
expense), read from the API when the event arrives. Invoices are created as **drafts**: issuing them, and
so numbering, e-invoicing and VAT, stays a decision made in Fiscenvo.

## Before you start

1. The server operator has set `WEBHOOK_KEY` ([WEBHOOKS.md](WEBHOOKS.md#configuration)); without it
   triggers cannot subscribe (`409 webhooks_disabled`). Actions and searches work anyway.
2. **AI is on** in the company (Settings → AI assistant): API tokens can only be granted companies where
   an owner or admin switched it on ([INTEGRATIONS.md](INTEGRATIONS.md#ai-is-switched-on-per-company)).
3. An **owner or admin** creates a token in **Settings → Integrations → API tokens** with the **full**
   scope, granted to this company only, named after the tool ("Zapier", "Make").
4. Note the **company ID**: the part after `/c/` in the app's address.

## Security

- **A full-scope token can do everything its creator's role allows**: issue and email invoices, delete
  drafts, change settings. Subscribing to events needs it, because a subscription sends data out of
  Fiscenvo. Give each tool a token of its own, keep it in that tool only, set an expiry, and revoke it
  when you stop using the tool. Every action through it is audited with `via_token: <token name>`.
- **Subscriptions belong to the token that made them.** Revoking the token, cutting it off the company,
  removing its member or switching AI off deletes them. An expired token's subscriptions (an OAuth
  grant: once its last refresh token expired) stop receiving events, including ones queued before.
  Another token cannot remove them.
- Owners and admins see every subscription in **Settings → Integrations → Webhooks** as
  "REST hook (token: …)", with its deliveries, and can pause or delete it there.
- **Thin, signed deliveries.** Events carry ids, numbers and statuses only, signed with a secret made for
  each subscription ([WEBHOOKS.md](WEBHOOKS.md)). The Zapier app checks the signature (and that it is at
  most an hour old) before reading the record. Make cannot check it (its custom webhooks do not expose
  the raw body), so the Make trigger only uses the delivery as a pointer and reads the record with your
  token: a forged call cannot inject data. It reads only an invoice, customer or expense with a UUID id
  and ignores anything else. Keep Make's webhook address private.
- **Safe targets.** Subscription URLs must be https and resolve to public addresses (checked when
  subscribing and again on every delivery), and the
  [data residency](SECURITY-MODEL.md#data-residency) allow-list applies: an operator who restricts
  outbound hosts must allow `hooks.zapier.com` or `hook.<zone>.make.com`.
- The apps refuse a server address without `https://`, so the token never travels in clear text.

## Zapier

Invoice drafts default to today's date in the UAE. Zapier converts timestamps with an offset or
`Z` to Dubai time for invoice, due and expense dates. Dates and local times keep the day entered.

Build and deploy the private integration from your machine (a Zapier account, Node.js 22):

```bash
cd integrations/zapier
npm install
npm test                         # offline: Zapier's test harness with mocked HTTP
npx -p zapier-platform-cli zapier-platform login
npx -p zapier-platform-cli zapier-platform register "Fiscenvo"
npx -p zapier-platform-cli zapier-platform push
```

Then, in a Zap, choose **Fiscenvo**, connect an account with the server URL, company ID and token
(Zapier checks them with `GET /api/companies/:id` and names the connection after the company), and pick
a trigger or action. Share the integration with colleagues by invitation from Zapier's developer
platform. Keep it private: a public listing needs Zapier's review.

When you turn a Zap on, Zapier subscribes (`POST /hooks`); turning it off unsubscribes
(`DELETE /hooks/:id`). While you set a trigger up, Zapier shows up to three existing matching records as
samples.

## Make

Import the app as described in [integrations/make/README.md](../integrations/make/README.md), then add a
**Fiscenvo** module to a scenario and create a connection with the same three values. For **Watch
Events**, add a webhook and choose its event: Make subscribes it (`POST /hooks`) and unsubscribes it when
the webhook is deleted.

## REST hooks API

| Method | Path | Body | Response |
| ------ | ---- | ---- | -------- |
| POST | `/api/companies/:cid/hooks` | `{target_url, event}` | `201 {id, target_url, event, secret}` |
| DELETE | `/api/companies/:cid/hooks/:id` | – | `204` |

- Who: an API token with the **full** scope (`403 insufficient_scope` for `read` and `write`), or a
  browser session; in both cases an **owner or admin** of the company (`403 forbidden` otherwise).
- `event`: one event of the [webhook catalogue](WEBHOOKS.md#thin-events-what-a-delivery-contains-and-why).
  The apps offer `invoice.issued`, `invoice.paid`, `customer.created` and `expense.created`.
- The subscription is an ordinary webhook endpoint: same thin payload, `Fiscenvo-Signature` with the
  returned `secret`, retries for about 2.7 days, pausing after 60 hours without a success, and the limit of 20
  endpoints per company (shared with Settings). A target that answers `410 Gone` has dropped the
  subscription: it is deleted (unless its URL was changed while that delivery was under way: then it
  counts as an ordinary failure and the retry goes to the new URL).
- A token deletes only its own subscriptions (`404` for others); a session deletes any endpoint of the
  company.
- Errors: `409 webhooks_disabled`; `422` with `target_url`: `invalid_url`, `https_required`,
  `private_address`, `unresolved`, `residency_blocked`, `too_many`; with `event`: `required`, `invalid`.

The apps read records with `GET /customers`, `/customers/:id`, `/invoices?kind=invoice`,
`/invoices/:id`, `/expenses` and `/expenses/:id`, and write with `POST /customers`, `/invoices` and
`/expenses` ([API.md](API.md)).

## Limits

- **Find Customer reads the whole customer list** and filters it in Zapier or Make: names are encrypted,
  so the server cannot search them. Fine for a business's customer book.
- Invoice lines from the apps cover the standard, zero-rated, exempt and out-of-scope categories;
  reverse-charge lines (with their GTIN and goods type) are entered in Fiscenvo.
- More events (credit notes, quotes, filings, bank imports) are in the catalogue and can be subscribed
  through the API, but the apps do not offer them yet.
