# Plugins

Plugins add integrations and features to Fiscenvo without changing its core: an online-payment provider
(Telr, N-Genius…), a sales channel (Shopify, Amazon.ae…), a tax-filing integrator (EmaraTax), a report, a
button on an invoice, a tool for the AI assistant. A plugin is a WebAssembly module that runs **inside the
server in a sandbox**: it has no file system, no network and no access to company data except through the
functions the host gives it, and each of those functions is behind a **permission** the company's owner or
admin ticks when installing it.

> [!WARNING]
> A plugin can only do what you allow, but what you allow it does with your data. Install plugins from
> publishers you trust. A plugin from an unverified publisher shows a red warning and only an owner can
> install it; an operator can forbid them entirely.

## Published plugins

- [N-Genius payments](plugins/ngenius.md) (`ae.fiscenvo.ngenius`): card payments through Network
  International's N-Genius Online hosted payment page.
- [Telr payments](plugins/telr.md) (`ae.fiscenvo.telr`): card payments through a Telr payment link that
  stays valid until it is paid.
- [Adyen card terminals](plugins/adyen-terminal.md) (`ae.fiscenvo.adyen-terminal`): card payments and
  refunds on Adyen payment terminals at the till ([POS.md](POS.md)), through Adyen's cloud Terminal API.
- [PayTabs payments](plugins/paytabs.md) (`ae.fiscenvo.paytabs`): card payments through a PayTabs (UAE)
  invoice link that stays valid until it is paid or cancelled.
- [Ziina payments](plugins/ziina.md) (`ae.fiscenvo.ziina`): card, Apple Pay and Google Pay payments through
  a Ziina payment page.
- [PayPal payments](plugins/paypal.md) (`ae.fiscenvo.paypal`): PayPal and card payments through a PayPal
  invoice link, for invoices in a currency PayPal takes (not AED).
- [Mamo Pay payments](plugins/mamo.md) (`ae.fiscenvo.mamo`): card and wallet payments through a Mamo
  payment link that takes one payment and stays valid until it is paid.
- [MyFatoorah payments](plugins/myfatoorah.md) (`ae.fiscenvo.myfatoorah`): payments in AED through a
  MyFatoorah payment link (UAE accounts), valid until the invoice's due date and at least 30 days (without
  a due date: the expiry set in the MyFatoorah profile).
- [Paymob payments](plugins/paymob.md) (`ae.fiscenvo.paymob`): card payments in AED through a Paymob UAE
  payment link (QuickLink) that stays valid until it is paid.
- [noon payments](plugins/noonpay.md) (`ae.fiscenvo.noonpay`): card payments through a noon payments link,
  valid until the invoice's due date and at least 7 days.
- [Paymennt payments](plugins/paymennt.md) (`ae.fiscenvo.paymennt`): card payments through a Paymennt
  payment link, valid for 7 days (Paymennt's maximum).
- [Tap payments](plugins/tap.md) (`ae.fiscenvo.tap`): card and wallet payments through a Tap Payments
  invoice link, payable until 30 days after the due date, with refunds to the card that paid.
- [Adyen Pay by Link](plugins/adyen-paybylink.md) (`ae.fiscenvo.adyen-paybylink`): payments through a
  single-use Adyen payment link valid until the due date (30 to 68 days); with Adyen's signed webhook,
  credit notes refund to the original payment. The live API is the merchant's own
  `<prefix>-checkout-live.adyenpayments.com`, named at install.
- [Checkout.com payments](plugins/checkoutcom.md) (`ae.fiscenvo.checkoutcom`): card, Apple Pay and Google
  Pay payments through a Checkout.com Payment Link valid for 60 days, with refunds to the card. Payment
  Links must be enabled on the account; the API is the merchant's own `<prefix>.api.checkout.com`, named
  at install.
- [Amazon Payment Services payments](plugins/aps.md) (`ae.fiscenvo.aps`): card payments through an Amazon
  Payment Services payment link, valid until 30 days after the due date, with refunds to the card.
- [Tabby](plugins/tabby.md) (`ae.fiscenvo.tabby`) and [Tamara](plugins/tamara.md) (`ae.fiscenvo.tamara`):
  buy now, pay later in instalments (UAE, AED). Their checkout sessions expire within minutes, so they are
  **on demand**: the invoice carries a lasting Fiscenvo link and each click opens a fresh session for the
  amount due; the payment is recorded once Fiscenvo has captured it. See
  [On-demand payment providers](#on-demand-payment-providers).

Each of these online-payment plugins (from version 1.1.0) also gives a payment back to where it came from
when a credit note is refunded to it, once an owner grants the optional `payments.refund`
([Refunds](#refunds-to-the-original-payment)); each plugin's page tells how its provider makes refunds
and how a refund asked again is never made twice. Telr and Paymob refunds need one more key on the plugin
page (Telr's Remote API key, Paymob's secret key).

There is no Nomod plugin: Nomod documents no sandbox or test mode.

Sales channels:

- [Shopify](plugins/shopify.md): paid orders of a shop become draft invoices with the 5% VAT split from VAT-inclusive prices, once each; refunds become draft credit notes; optional issuing. One package for every shop: the shop is named at install.
- [Fiscenvo Sync for WooCommerce](plugins/woocommerce.md) (`ae.fiscenvo.woocommerce`): paid orders of a WooCommerce store become draft invoices the same way, refunds draft credit notes, through the store's REST API with a read-only API key; optional issuing and signed webhook. The store is on its own domain: its site is named at install (the site template `net:*`).
- [Amazon.ae](plugins/amazon.md): shipped Amazon.ae orders (SP-API, the seller's private app) become draft invoices the same way; cancellations become draft credit notes; optional issuing.

There is no noon plugin: noon's public API cannot list a seller's orders. It only pushes the number of
each order the partner ships itself (FBPI, not orders fulfilled by noon) to one webhook with no documented
signature, and an order not acknowledged there is marked *Killed*; its login also needs an RS256 token
dated within five minutes of noon's clock, which the sandbox (no clock) cannot make. noon sales are booked from its settlement reports instead ([MARKETPLACES.md](MARKETPLACES.md)).

## Official packages and licence

The plugins in `plugins/` are published by Fiscenvo and signed with the Fiscenvo publisher key, whose public
half is built into the server (`FISCENVO_KEY` in `backend/src/plugins/mod.rs`), so they install as
**verified** on every instance. The private key is kept only on the vendor's signing host, outside the
repository; `scripts/sign-plugins.sh` builds every plugin, signs it and writes `dist/plugins/*.fpk` with a
`SHA256SUMS` file for the release.

The plugin SDK (`plugins/sdk`), the example and the published plugins are licensed under the
[MIT License](../plugins/LICENSE) (the rest of Fiscenvo is AGPL-3.0): a plugin built with the SDK may use any
licence, including a proprietary one.

## Installing

Settings → **Plugins** → *Add plugin* → upload the package (`.fpk`). The server checks the package before
anything is shown:

1. **Signature.** Every package is signed with its publisher's Ed25519 key over the exact manifest bytes and
   the SHA-256 of the module. A broken signature is refused.
2. **Publisher.** The publisher is **verified** when its public key is on the instance's trusted list (the
   Fiscenvo key is built in; operators add their own with `PLUGIN_TRUSTED_KEYS`). Anyone else is
   **unverified**: the dialog shows the (!) warning below, only an owner can continue, and an extra box
   "I understand the risks" must be ticked. Its publisher name is the manifest's own word, so it is shown
   as a claim everywhere ("Claims to be: <name> (not verified)"). `PLUGINS=verified` forbids unverified plugins, `PLUGINS=off`
   disables plugins. A key or package on `PLUGIN_REVOKED` cannot be installed and is switched off.
3. **Permissions.** One checkbox per permission, unticked by default, each with its risk level, a plain
   description and the publisher's reason (from the manifest). Permissions the plugin cannot work without are
   marked *required*: it cannot be installed with them unticked; optional ones can stay off. Critical
   permissions can be granted by an owner only. Dangerous combinations are pointed out (for example payroll
   data together with internet access: "this plugin could send salaries to the listed sites").
4. **Internet.** Each site the plugin may call is listed as its own checkbox (exact host names, no wildcards,
   no IP addresses, never private networks). In data-residency mode only hosts on `RESIDENCY_ALLOWED_HOSTS`
   can be ticked. **Host templates:** a manifest may ask for `net:*.<suffix>` only for a suffix on the
   host's list, where every subdomain belongs to one customer of one platform (`HOST_TEMPLATES` in
   `backend/src/plugins/manifest.rs`): `myshopify.com` (a Shopify shop), `adyenpayments.com` (Adyen's live
   API prefix, `<prefix>-checkout-live`), `api.checkout.com` and `api.sandbox.checkout.com` (Checkout.com's
   per-merchant API, the first 8 characters of the client id). The dialog then asks for the exact site (one
   name in front of the suffix, `your-store.myshopify.com`), shows it, and the grant stores that host
   only (`net:your-store.myshopify.com`); one host per template. The plugin can call no other
   subdomain. Changing the site is a new grant, under the same consent rules. **Site template:** for a
   service that lives on the customer's own domain (a WooCommerce store), a manifest may ask for `net:*`,
   and then for no other site. The dialog asks for the exact site (`shop.example.com`) and says the plugin
   can talk to the site you name; the grant stores that one host (`net:shop.example.com`), checked like any
   exact host: lowercase public name, no wildcard, port, IP address or local name (`localhost`, `.local`,
   `.internal`…), residency allow-list, private addresses refused when dialling.

The unverified warning reads:

> (!) **Unverified publisher.** Fiscenvo does not know who made this plugin and nobody has reviewed its code.
> With the boxes you tick it could read or change your company's data, move money, file tax returns, message
> people in your name and keep running while nobody is signed in — and send what it can read to the sites you
> allow. Continue only if you got this publisher's key through a channel you already trust. Only an owner can
> install it.

**Updates** are signed by the same publisher key (another key is a different plugin) and must be a newer
version (semver): an older or the same version is refused (`409 not_newer`), since it would run with the
grants given to the newer one; to go back, uninstall first. An update that finds the plugin updated or its
permissions changed since it was checked is refused (`409 conflict`): try again. A new version that asks for more permissions
or sites installs with the new ones **off** (`pending`) until an owner or admin accepts the difference;
removed permissions apply at once. **Uninstalling** deletes the plugin's settings, secrets, storage, queued
work and background grant. A **kill switch** on the plugin page stops its
background work (events, schedules, webhooks) at once: the three background permissions are revoked,
queued work and webhook addresses are dropped, the grant is deleted and the company key rotated.

Every install, update, consent, run of an action and background job is written to the audit log with the
plugin's id; installs, updates and new permissions are emailed to owners and admins.

## Permissions

| Permission | Group | Risk | What it allows |
| --- | --- | --- | --- |
| `customers.read` | Customers and suppliers | medium | See customers, suppliers and their contact details |
| `customers.write` | Customers and suppliers | medium | Create and edit customers and suppliers |
| `sales.read` | Sales | medium | See invoices, credit notes, quotes and recurring invoices |
| `sales.write` | Sales | medium | Create and edit drafts (never issue) |
| `sales.issue` | Sales | critical | Issue tax invoices and credit notes (numbered, final) |
| `purchases.read` | Purchases | medium | See expenses, bills and purchase orders |
| `purchases.write` | Purchases | medium | Create and edit expenses and purchase orders |
| `payments.read` | Money | high | See payments received and paid, and balances due |
| `payments.record` | Money | critical | Record payments against invoices |
| `payments.provider` | Money | critical | Act as an online-payment provider: create payment links, report payments |
| `payments.refund` | Money | critical | Start refunds through the provider |
| `pos.terminal` | Money | critical | Drive card terminals at the till: take card payments and refunds, report how they ended |
| `bank.read` | Bank | high | See bank accounts, balances and transactions |
| `bank.reconcile` | Bank | high | Match and categorise bank transactions |
| `ledger.read` | Accounting | medium | See the ledger, reports and budgets |
| `ledger.write` | Accounting | high | Post manual journals |
| `tax.read` | Tax | high | See VAT and Corporate Tax returns and figures |
| `tax.file` | Tax | critical | Act as a tax-filing integrator: submit returns to the FTA |
| `payroll.read` | Payroll | critical | See employees, salaries, IBANs and WPS files |
| `payroll.write` | Payroll | high | Edit payroll runs (not pay them) |
| `files.read` | Files | high | Open uploaded documents, receipts and contracts |
| `files.write` | Files | medium | Upload and attach files |
| `crm.read` | CRM | medium | See deals, notes, tasks, calls and campaigns |
| `crm.write` | CRM | medium | Create and edit deals, notes and tasks |
| `email.send` | Messages | high | Send email in the company's name |
| `ai.use` | AI | high | Send company data to the company's AI provider (spends its credit) |
| `ai.tools` | AI | high | Offer tools to the in-app assistant |
| `events.receive` | Automation | medium | Be told when records change (only those it may read) |
| `jobs.background` | Automation | high | Run on a schedule and on events while nobody is signed in |
| `webhooks.receive` | Automation | high | Receive calls from the internet at its own address |
| `export.bulk` | Data | high | Read whole lists at once (exports) |
| `net:<host>` | Internet | high | Send HTTPS requests to that exact site |
| `net:*.<suffix>` | Internet | high | A host template: send HTTPS requests to the one site under `<suffix>` named at install |
| `net:*` | Internet | high | The site template: send HTTPS requests to the one public site named at install (asked alone, with no other site) |
| `ui.extend` | Interface | low | Add buttons, a settings page and dashboard widgets |
| `secrets.store` | Secrets | medium | Keep its own API keys (encrypted, only it can read them) |

`export.bulk` and `files.write` are part of the catalogue so manifests can ask for them, but no host function
uses them yet: granting them gives nothing today. `payments.refund` lets a payment provider refund its own
payments through `payment_refund` when a member refunds a credit note to the original payment
([Refunds](#refunds-to-the-original-payment)).

**Never grantable:** the company key or any member's key, passwords, sessions or tokens, the company's own
bank, Stripe, SMTP, AI or ASP credentials (the host uses them on the plugin's behalf), the audit log, other
companies, users and roles, other plugins and the trust list, SQL, files, raw sockets, wildcard (a host
template grants one named site) or private network access, and acting as a member while nobody is signed in.

## How permissions are enforced

- **Inside the host.** Every host function is linked, but each refuses (`permission_denied`) unless its
  permission is granted; every call is checked again against the grant as it is now, the company and — for
  a button a member pressed — that member's role
  (the effective right is the intersection). A background job acts with the plugin's grant only, capped at
  the accountant role. `http`, `secret`, `ai` and `notify` need at least the accountant role of whoever the
  call acts for: for a viewer the plugin may only read. The one exception is the till: the card-terminal
  exports (`terminal_*`) may use `http` and `secret` for any member, a cashier included, while
  `pos.terminal` is granted; `write` and `notify` keep their role rules there.
- **Showing is read-only.** `widget` (on every dashboard load), `payment_status`, `payment_capture`,
  `payment_refund` when asked again about a pending refund, `filing_status`, `terminal_list` and
  `terminal_status` run with `write` and `notify` refused
  (`permission_denied`); they may read, keep their own storage and call their sites. A payment
  `payment_status` reports is recorded by Fiscenvo itself, after its checks. So does a customer's click on
  an on-demand provider's pay link (`payment_create`), which runs on the plugin's background grant.
- **Critical actions** (`sales.issue`, `payments.record`, `payments.refund`, `tax.file`, bulk email) from a
  button ask the member to confirm each one; from background work they need the critical permission and are
  logged as such (`plugin.critical`). An action the manifest marks `critical` asks before it runs. Any action that
  reaches a critical change the member did not confirm stops there (the module is
  stopped at once: nothing after that step runs) with `409 confirmation_required`, a summary the host writes from
  the records (document, amount, customer, date), the same facts by name (`step`) and a sealed `confirmation`. The app
  asks in the member's language, worded from `step`, and sends that back: the
  action runs again from its start, `write` and `notify` calls it made before answer as they did without being made
  again, the confirmed change is made if it is still exactly what was shown (a draft edited since is shown again), and
  the next critical change stops the run with its own summary. So a button that issues ten invoices asks ten times. A
  confirmation works once, for 15 minutes, for the same member, action, record and plugin version (`409
  confirmation_expired`). `http` requests and storage are not replayed: let them bear repeating. Reading
  (even payroll, a critical permission) never needs a confirmation. A plugin tool called by the AI
  assistant cannot make critical changes at all.
- **Internet** requests go through the host: HTTPS on port 443 only, the exact host must be granted (for a
  host template, the site named at install), data
  residency applies, redirects are handed back to the plugin and never followed, private, loopback and
  metadata addresses are refused when dialling, at most 20 requests per call, 1 MiB out, 2 MiB in and
  15 seconds each. Every request is logged (host and status) to the `security` log target.
- **Data the plugin returns** to the AI assistant or the screen is treated as data, never as instructions,
  and shown under the plugin's name.
- **Limits** per call: 32 MiB of memory, 20 seconds (host calls included: none starts after them, and
  `http` and `ai` end at them, so a background job's 2-minute lease outlives every call), 1 MiB of output; a fresh
  sandbox (Extism on Wasmtime, no WASI: no files, clock, environment or sockets) per call and company. At most four calls
  of one company's plugins run at a time on a server; the others wait their turn up to 20 seconds (`409 plugin_busy`).
  A **widget** has 2 seconds and 10^10 instructions, one at a time per plugin, and all widgets of the server share a
  quarter of its cores; one that fails or finds the plugin busy shows nothing on that load, nor do the plugin's others,
  and after three that ran out of time, none ten minutes after the last, the plugin's widgets rest for ten minutes.
  Start-up code may run 10^8 WebAssembly instructions and a call 5×10^10 (a backstop: the 20 seconds end it
  first). A module is refused before it loads ("The plugin module does not load") when it has a start
  function, exports `_initialize`, declares types other than functions (garbage-collected structs or
  arrays), more than one memory or one above 32 MiB, tables without a maximum or above 100,000
  elements in all, a function above 256 KiB or more than 50,000 functions: such code would run, allocate or take the
  compiler long before these limits apply. Modules are compiled one at a time, and at most 120 times an hour for one
  company. A plugin built with the SDK
  for `wasm32-unknown-unknown` has none of them.
  The plugin's own storage holds 256 KiB.
- **Background work** needs `PLUGIN_KEY` on the server: the company key is sealed for the plugin when an
  owner or admin grants `jobs.background`, `events.receive` or `webhooks.receive`, as for the autonomous
  assistant ([OUTREACH.md](OUTREACH.md)): a token of kind `plugin` whose secret is wrapped under
  HKDF(`PLUGIN_KEY`, token id). Unlike AI connectors it does not need AI switched on (it is its own
  consent; switching AI off leaves it), it acts with the granting member's role capped at accountant (and
  their access per area, as of each run) and
  ends when that member leaves the company. Revoking all three, the kill switch or uninstalling deletes
  that grant and rotates the company key; a replaced `PLUGIN_KEY` revokes every grant at start-up (the key
  rotates at the next owner or admin visit). Jobs run every few seconds on every instance and during
  `automation/run`, and wait while a restored company's automatic work is paused ([BACKUP.md](BACKUP.md)); an event or
  webhook job is tried three times. The latest failure within a week is on the plugin's page with its time (`last_error` of
  `Install`: `{ kind, name, error, given_up, at }`, `error` a code), and the bell tells owners and admins once when an event or webhook is
  given up (`plugin_failed`); a schedule runs again at its next time. Events carry identifiers only (the thin
  webhook payload), and only for records the plugin may read; a received webhook body is stored encrypted
  under `PLUGIN_KEY` and deleted once handled.

The worker commits a scheduled job's result and its next run together. On startup, daily and
during a company automation run it restores missing schedules from current grants and manifests.
An already queued run keeps its due time.

## Writing a plugin

A plugin is a WebAssembly module built with the [Extism PDK](https://extism.org/docs/concepts/pdk) for
Rust, JavaScript, Go, Python or another supported language, plus a manifest. Fiscenvo's host functions are in
`plugins/sdk` (Rust) with an example in `plugins/examples/hello`. Build, then pack and sign with the `fiscenvo-plugin` tool (`cargo build --release --bin fiscenvo-plugin`
in `backend/`):

```sh
cargo build --release --target wasm32-unknown-unknown
fiscenvo-plugin keygen > publisher.key            # once; keep it secret (the public key goes to stderr)
fiscenvo-plugin pack manifest.json target/wasm32-unknown-unknown/release/plugin.wasm publisher.key > plugin.fpk
fiscenvo-plugin verify plugin.fpk                 # signature, id, version, permissions
```

`pack` writes the key's public half into the manifest's `publisher.key`, checks the manifest as the server
does and signs the exact bytes it packs. With the Rust SDK, bring its PDK into scope for `#[plugin_fn]`:
`use fiscenvo_plugin_sdk::{self as fiscenvo, extism_pdk, plugin_fn, FnResult, Json};`. The SDK also types
the payment exports' input and answer (`PaymentCreate`, `PaymentRefund`, `RefundAnswer`).

### Manifest

```json
{
  "id": "ae.example.telr",
  "name": "Telr payments",
  "version": "1.0.0",
  "publisher": { "name": "Example LLC", "key": "<Ed25519 public key, base64>" },
  "description": { "en": "…", "ar": "…" },
  "permissions": [
    { "id": "payments.provider", "required": true, "reason": "Creates a Telr payment link for an invoice" },
    { "id": "net:secure.telr.com", "required": true, "reason": "Telr's payment API" },
    { "id": "secrets.store", "required": true, "reason": "Your Telr store id and key" }
  ],
  "settings": [
    { "key": "store_id", "type": "string", "label": { "en": "Store ID", "ar": "…" } },
    { "key": "auth_key", "type": "secret", "label": { "en": "Authentication key", "ar": "…" } }
  ],
  "provides": { "payment": { "currencies": ["AED", "USD"] } },
  "actions": [{ "id": "sync", "context": "invoice", "label": { "en": "Check payment", "ar": "…" }, "critical": false }],
  "events": ["invoice.issued"],
  "schedules": [{ "id": "poll", "every_minutes": 60 }],
  "webhooks": ["notify"],
  "ai_tools": [],
  "widgets": []
}
```

### Extension points

| Point | The plugin exports | When it runs |
| --- | --- | --- |
| Actions | `action` | A member presses its button on an invoice, customer, expense, bank line, return or the dashboard |
| Settings | (manifest only) | The plugin page shows a form from `settings`; secrets are write-only |
| Events | `on_event` | After a matching event (the webhook catalogue in [WEBHOOKS.md](WEBHOOKS.md)) |
| Schedules | `on_schedule` | When due, during the automation run |
| Webhooks | `on_webhook` | A call to `/api/plugin-hooks/:install/:name/:secret` (the plugin verifies the sender's signature) |
| Payment provider | `payment_create`, `payment_status`, `payment_capture` (optional), `payment_refund` (optional, with `payments.refund`) | *Pay online* on an invoice; payments found are recorded on it (authorised ones once captured); a credit note refunds them to where they came from |
| Filing integrator | `filing_submit`, `filing_status` | *Submit* on an approved return |
| Card terminals | `terminal_list`, `terminal_sale`, `terminal_status`, `terminal_cancel`, `terminal_refund` | The till charges a card on a terminal, follows the payment, cancels it or refunds it ([Card terminals](#card-terminals)) |
| AI tools | `ai_tool` | The in-app assistant calls a tool the plugin declares |
| Widgets | `widget` | The dashboard shows a number, a short list or a small table |

Manifest rules: `id` is reverse-domain (`ae.example.telr`), `version` is semver, setting keys, action,
schedule, webhook, tool and widget ids are `snake_case` (40 characters); `type: "select"` needs
`options`, a `secret` setting needs `secrets.store`; actions and widgets need `ui.extend`, `events` (names
from [WEBHOOKS.md](WEBHOOKS.md)) `events.receive`, `schedules` (5 minutes to a week) `jobs.background`,
`webhooks` `webhooks.receive`, `provides.payment` `payments.provider`, `provides.filing` `tax.file`,
`provides.terminal` (`{ "currencies": ["AED", …], "refunds": true }`) `pos.terminal`,
`ai_tools` (`{ name, description, input_schema }`, an object schema) `ai.tools`, `provides.payment.on_demand`
`jobs.background`. A `net:` permission is an
exact host or a host template `net:*.<suffix>` for a suffix on `HOST_TEMPLATES` (`myshopify.com`,
`adyenpayments.com`, `api.checkout.com`, `api.sandbox.checkout.com`), or the site template `net:*` as its only
`net:` permission.

### Exports

All exports take and return JSON.

| Export | Input | Output |
| --- | --- | --- |
| `action` | `{ action, context, record_id?, role }`; `record_id` is the record's UUID, or `"<kind>/<period_start>"` for a tax return (e.g. `vat/2026-01-01`), absent on the dashboard | `{ message?, link?, table?: { columns, rows } }`: text up to 2,000 characters, an https link, up to 200 rows of scalars |
| `widget` | `{ widget }` | a number or string, or `{ value, caption? }` (a big number); an array of strings or flat objects (a list, 20 items); `{ columns, rows }` (a table, 20 rows). Anything else shows nothing |
| `payment_create` | `{ invoice_id, number, amount, currency, description, buyer, due_date, today, now }` (`amount`: the amount due, a decimal string; `buyer`: `{ name, email, phone, address, since }` as frozen on the invoice (`address`: the customer's address object, `since`: when the customer was added to the books), or `null`; `due_date`: the invoice's, `YYYY-MM-DD` or `null`; `today`: the UAE date, `YYYY-MM-DD`; `now`: RFC 3339 UTC, as the sandbox has no clock: for a link expiry); for an on-demand provider also `return_url` (the pay page to send the customer back to; add `?result=success`, `cancel` or `failure`) and `lang` (`en` or `ar`) | `{ reference, url }`: the provider's reference and an https link on one of its granted hosts |
| `payment_status` | `{ reference }` | `{ status: "paid" \| "authorized" \| …, amount, currency, date?: "YYYY-MM-DD", reference }`: a `paid` answer in the invoice's currency is recorded once per plugin and `reference` (method 54); without `date` (the provider gives none) Fiscenvo dates it with the UAE date of the check that sees it paid and records it; a `paid` or `authorized` answer without a valid amount, currency, date (when given) and reference counts as a link that could not be checked (a new link waits for it), never as unpaid. It is recorded as a manual payment, never above the amount due and only when dated from the invoice's issue date to today (UAE time) and after any import cut-over; others are written to the audit log and emailed to owners and admins (`payments.overpayment_skipped`, `payments.misdated_skipped`). `authorized` (the customer paid, the provider waits for the merchant's capture) passes the same checks, then Fiscenvo calls `payment_capture` and records the payment only once that answers `paid`; until then the amount stays due and no new link or session is made. Each link is checked with the provider that made it, also after the invoice moved to another one; a provider switched off or uninstalled does not block a new link |
| `payment_capture` | `{ reference, amount, currency, now }` (`now`: RFC 3339, plugins have no clock) | as `payment_status`, `paid` once captured (the same `reference`). Asked only for an `authorized` payment that would be recorded: never for more than is due |
| `payment_refund` | `{ reference, amount, currency, reason, refund_id, refund_reference }` (`reference`: the payment's, as `payment_status` reported it; `amount`: a decimal string, never more than the payment took less its other refunds; `reason`: the credit note's, or `null`; `refund_id`: Fiscenvo's UUID for this refund; `refund_reference`: what an earlier answer about it gave, or `null`) | `{ status: "refunded" \| "pending" \| "failed", refund_reference?, message? }`. Asked again with the same `refund_id` while `pending`: **one `refund_id` must never refund twice** (use it as the provider's idempotency key, or look the refund up by `refund_reference`). See [Refunds](#refunds-to-the-original-payment) |
| `filing_submit` | the return's export JSON (`GET …/export?format=json`) plus `idempotency_key`. Use this stable key to submit an approval once and return the same answer on retries. | `{ status: "submitted" \| "filed" \| "rejected", id?, reference?, message? }` |
| `filing_status` | `{ id }` (the `id` `filing_submit` returned, or its `reference` when it gave no `id`) | as `filing_submit`; asked when someone opens a submitted return. The answer is shown, never applied on its own: a `filed` (here or from `filing_submit`) waits for an owner or admin to confirm it with *Mark as filed*, which checks the figures ([TAX-FILING.md](TAX-FILING.md#review-workflow)) |
| `terminal_list` | `{}` | `[{ id, name }]`: the terminals this company can use (50 at most; ids up to 64 characters) |
| `terminal_sale` | `{ terminal, amount, currency, reference, now }` (`amount`: major units, a decimal string; `reference`: ours, unique, up to 64 characters, the same again must not charge twice; `now`: the time, RFC 3339 UTC, as the sandbox has no clock) | a transaction answer, usually `pending` |
| `terminal_status` | `{ terminal, transaction_id, now }` | a transaction answer |
| `terminal_cancel` | `{ terminal, transaction_id, now }` | a transaction answer: `cancelled`, or `approved` when it was too late |
| `terminal_refund` | `{ terminal, transaction_id, amount, currency, reference, now }`: refunds an `approved` sale, in full or in part (only with `refunds: true`) | a transaction answer about the refund |
| `on_event` | `{ event, data }` (the thin event: `object`, `id`, `number`, `status`) | ignored |
| `on_schedule` | `{ schedule }` | ignored |
| `on_webhook` | `{ webhook, headers, body }` (the body as text) | ignored |
| `ai_tool` | `{ tool, input }` | any JSON: the assistant receives it as untrusted data under the plugin's name |

For `payment_status` and `payment_capture`, report a positive amount in whole fils.
`105.000` is recorded as `105.00`. A value such as `105.001` fails validation.

### Clearing account payouts

A paid `payment_status` may include `payout: { date, currency, net, reference? }` as in the
[Mamo charge fields](https://docs.mamopay.com/reference/charge-object). Provide the settlement day
(ISO date on or after payment), payment currency and net after fees (positive, at most gross, up to two
decimals). An optional batch reference uses 1–100 printable ASCII characters without spaces. Bank exports
charges, fees and a transfer per batch and day, grouping by day alone without a reference; a settlement's fee and
payout rows wait until the day after its date (its batch may still grow on the day). Only data available when
recording payment is included. For later reports or unsupported plugins use a provider statement.

### Refunds to the original payment

A credit note for an invoice paid online can give the money back to where it came from (the card, the
wallet): on the credit note, *Record refund* → *Refund to* picks one of the invoice's online payments
(`POST …/invoices/:credit_note/refunds`, [API.md](API.md#online-payments-stripe)); an invoice paid beyond its
total refunds the excess the same way, without a credit note (*Refund overpayment*, `reason` is `null`). Stripe payments are
refunded with Stripe's Refunds API, a plugin's through its `payment_refund` export, which needs
`payments.refund` (critical, granted by an owner) besides `payments.provider`; the member's request is the
confirmation. Fiscenvo checks the amount first (more than zero, two decimals, never more than that payment
took less its other refunds, nor than the credit left on the credit note less refunds still pending),
stores the refund as `pending` and only then asks the provider, so no refund exists that the books do not
know of. `refunded` is recorded on the credit note as a refund (method 54, the provider's
`refund_reference`, the UAE date of that answer, or the day after the filed VAT periods when a return
covering that date was already filed). A `pending` refund with a `refund_reference` is checked when someone opens
the credit note, its invoice or the list, at most once a minute. A plugin receiving this reference must only
check the existing refund. Without a reference the amount stays held for manual resolution. A `failed`
refund records nothing and frees the amount. An error that leaves it unknown whether the provider refunded keeps it `pending`; one that proves
the plugin never ran (no `payment_refund` export, switched off, `payments.refund` revoked) fails it.
Each refund is written to the audit log with identifiers only (`payments.refund_started`,
`payments.refund_recorded`, `payments.refund_failed`). One refund of an invoice is made or checked at a
time.

A refund still `pending` a day after it was asked for (the provider's answer was lost and it cannot tell
whether the refund happened, so the plugin keeps answering `pending`) is shown on the credit note with a
warning. An owner or admin checks it in the provider's dashboard and closes it with a required note
(`POST …/refunds/:refund/resolve`, [API.md](API.md#online-payments-stripe)): *It was refunded* records it
like a confirmed refund, with the provider's refund reference and date (not in a VAT period already
filed: `409 period_locked`); *It was not refunded* fails it and
frees the credit it held. Either way the plugin is never asked about that `refund_id` again (asking with it
again changes nothing): a plugin must not refund a `refund_id` it was last asked about long ago without
checking the provider first. Audited as `payments.refund_resolved` (identifiers and the outcome).

### Card terminals

The point of sale ([POS.md](POS.md)) takes card payments on terminals through plugins that declare
`provides.terminal` and hold `pos.terminal` (`backend/src/plugins/terminal.rs`). The member at the till,
usually a cashier, starts a sale; the plugin sends it to the terminal and answers at once, and the till
asks `terminal_status` every few seconds until the transaction is no longer `pending`. A call lasts at
most 20 seconds and each request 15, while a shopper may take minutes: a plugin must not wait for the
card, it answers `pending` and lets the till poll. `terminal_list` and `terminal_status` run as showing
(read-only), `terminal_sale`, `terminal_cancel` and `terminal_refund` as the member's action without a
confirmation: a terminal plugin that reaches a critical change to the books fails there. Sales, cancels
and refunds are audited as `plugin.terminal` (install, export and status only).

A **transaction answer** is `{ status, transaction_id, amount?, currency?, reference?, card?, message? }`:
`status` is `pending`, `approved`, `declined`, `cancelled` or `failed`; `transaction_id` (up to 200
characters) is what `terminal_status`, `terminal_cancel` and `terminal_refund` take, and an answer may name
the transaction anew (Adyen names a payment only once it is approved), so Fiscenvo keeps the id of the
latest answer. Fiscenvo itself calls the plugin and keeps its answers (the till never hands it a
transaction id), but a plugin must still approve only on the provider's word, never on what a
`transaction_id` says. `amount` is what was charged or refunded (a decimal, at most two places; less than
asked for a partial approval); `reference` is the
provider's own (a PSP reference, up to 100 characters); `card` is masked, at most 40 characters, and is
dropped when it holds seven or more digits in a row (spaces, dots and dashes between them do not count);
`message` is cut at 300 characters. An answer without a known `status` or a `transaction_id` is a
`502 plugin_failed`; other fields that fail their check are dropped. The till sees each terminal with its
plugin's `currencies` and `refunds`. A plugin switched off, uninstalled, not granted `pos.terminal` or an
unknown install is `409 provider_unavailable`, a currency it does not take `409 conflict`, a refund
through a plugin with `refunds: false` `409 terminal_refund_unsupported`. Several tills may use one
install at the same time (no `plugin_busy` here).

### Host functions

Each takes one JSON string and answers `{ "ok": value }` or `{ "error": code, "message", "fields"? }`
(`permission_denied`, `validation_failed`, `confirmation_required`, `http_failed`, …); the SDK turns the
latter into `Err`.

| Function | Permission | Argument → `ok` |
| --- | --- | --- |
| `log` | – | `{ level, message }` → `null` (server log only) |
| `setting` | – | `{ key }` → the value or `null` |
| `secret` | `secrets.store` | `{ key }` → the secret or `null` |
| `storage_get`, `storage_set` | – | `{ key }` → the value; `{ key, value }` stores it (`null` deletes) |
| `http` | `net:<host>` | `{ method?, url, headers?, body? }` → `{ status, headers, body }`; `http_failed` when there was no whole answer, or a web page (`text/html`) came for a request that sends or accepts JSON: that is a gateway's page, not the service's refusal |
| `read` | per operation | `{ op, input }` → the operation's answer |
| `write` | per operation | `{ op, input }` → the operation's answer |
| `ai` | `ai.use` (AI switched on) | `{ system?, prompt, schema }` → JSON matching `schema` |
| `notify` | `email.send` | `{ subject, message }` → `null`: emails the company's owners and admins under the plugin's name (10 an hour) |

`read` and `write` call the same functions as the app and the assistant (their input is the assistant
tool's input, as MCP `tools/list` describes it), so validation, roles and the audit apply. A payment, customer or cheque like
one already recorded is refused with `duplicate`: a call repeated after a timeout records nothing twice. Pass
`allow_duplicate: true` only for a record known to be another one:

| Permission | Operations |
| --- | --- |
| `customers.read` | `search_customers` |
| `customers.write` | `create_customer`, `update_customer` |
| `sales.read` | `list_invoices`, `get_invoice`, `list_quotes`, `list_recurring` |
| `sales.write` | `create_invoice_draft`, `update_invoice_draft`, `create_credit_note_draft` (`{ invoice, lines?, reason_code?, reason? }`: a draft credit note for an issued invoice, all its lines without `lines`), `create_quote` |
| `sales.issue` | `issue_invoice` (critical) |
| `purchases.read` | `list_expenses`, `list_purchase_orders`, `list_inbound_invoices` |
| `purchases.write` | `create_expense`, `update_expense`, `create_purchase_order` |
| `payments.read` | `list_payments` |
| `payments.record` | `record_payment` (critical) |
| `bank.read` | `list_bank_accounts`, `list_bank_transactions` |
| `bank.reconcile` | `categorise_bank_transaction`, `reconcile_bank_transaction` |
| `ledger.read` | `get_profit_and_loss`, `get_balance_sheet`, `get_trial_balance`, `get_account_ledger`, `list_budgets`, `get_budget_vs_actual`, `list_fixed_assets` |
| `ledger.write` | `create_journal_entry` |
| `tax.read` | `get_vat_return`, `get_tax_deadlines` |
| `payroll.read` | `list_employees`, `get_payroll_summary` (owners and admins only) |
| `payroll.write` | `create_payroll_run` |
| `files.read` | `list_files`, `get_file` (`{ id }` → `{ file, data_base64 }`, up to 5 MiB) |
| `crm.read` | `list_customer_timeline`, `list_deals`, `list_my_tasks` (without the tasks automation rules made about payroll, people or attendance) |
| `crm.write` | `add_customer_note`, `create_task`, `create_deal`, `move_deal_stage` |

`create_invoice_draft`, `create_credit_note_draft` and `create_task` accept an optional
`input.external_id` (1–512 characters). Use a stable order ID, or an order and refund ID together.
The host saves a salted digest with the new record, scoped to the installation and operation.
A replay returns the existing ID. An unchanged draft includes the original totals. Edited, issued
and trashed documents return only the ID and `existing: true`, so the channel leaves them alone.
Access checks still apply. A draft in the trash reserves its ID.
Permanent deletion removes the record's protection. A new installation starts its own history.
Use the updated host and channel package together. Older records lack this identifier, so keep
the plugin's order map when updating. Check earlier interrupted runs against the store manually.

## API

Plugin endpoints are for people only: API tokens and chat links get `403`. Package problems are
`422` with field `package`: `invalid` (not base64), `too_large` (manifest 64 KiB, module 5 MiB),
`not_wasm`, `manifest_invalid` (with the manifest's own field errors as `manifest.<path>`) or
`bad_signature`.

A package travels as JSON: `{ "manifest": "<base64 of the exact manifest.json bytes>", "wasm": "<base64>",
"signature": "<base64, 64 bytes: Ed25519 over SHA-256(manifest bytes) ‖ SHA-256(wasm)>" }` (`.fpk` files are
this JSON).

| Method | Path | Role | Body → Response |
| --- | --- | --- | --- |
| GET | `/api/plugins/policy` | signed in | `{ policy: "off" \| "verified" \| "any", background: bool, catalog: [{ id, group, risk, critical }] }` |
| POST | `/api/companies/:cid/plugins/inspect` | admin | `{ package }` (`409 other_publisher \| not_newer` as installing) → `{ manifest, verified, publisher, package_hash, permissions: [{ id, required, reason, group, risk, critical }], hosts: [string], combos: [{ code, permissions: [id] }], installed: null \| { id, version, granted }, added: [id], removed: [id] }`; nothing is stored |
| POST | `/api/companies/:cid/plugins` | admin (owner for critical or unverified) | `{ package, granted: [id], accept_risks?: bool }` → `201 Install` (a host template is granted as `net:<name>.<suffix>`, one name, the site template `net:*` as `net:<exact host>`; an update of the installed plugin of that id keeps the grants it still asks for, new ones go to `pending`, `granted` is ignored); `422 granted: required_missing \| invalid \| residency_blocked`, `422 accept_risks: required`, `403 owner_required`, `409 unverified_forbidden \| plugins_off \| revoked \| other_publisher \| not_newer` (an update that is not a newer version) `\| background_unavailable` (a background permission without `PLUGIN_KEY`) |
| GET | `/api/companies/:cid/plugins` | admin | `[Install]` |
| GET | `/api/companies/:cid/plugins/:id` | admin | `Install` |
| PUT | `/api/companies/:cid/plugins/:id/permissions` | admin (owner for critical, or any new grant of an unverified plugin) | `{ granted: [id] }` → `Install`: pending ones in `granted` are accepted (the others stay pending), granted ones left out are revoked; the same `422`/`403` as installing |
| PUT | `/api/companies/:cid/plugins/:id/settings` | admin | `{ values: {…}, secrets: {…} }` → `Install`: `values` replace the settings, the `secrets` given are set (write-only; needs `secrets.store`); `422 values.<key> \| secrets.<key>: invalid \| permission_missing` |
| PUT | `/api/companies/:cid/plugins/:id/enabled` | admin | `{ enabled }` → `Install` |
| POST | `/api/companies/:cid/plugins/:id/kill` | admin | stops background work: revokes the background permissions, drops queued work and webhook addresses, deletes the grant, rotates the key → `Install` |
| DELETE | `/api/companies/:cid/plugins/:id` | admin | `204` |
| GET | `/api/companies/:cid/plugins/actions?context=invoice` | accountant | `[{ install, plugin, name, action, context, label, critical }]` for that context (`invoice`, `customer`, `expense`, `bank_line`, `filing`, `dashboard`), from runnable plugins granted `ui.extend` |
| POST | `/api/companies/:cid/plugins/:id/actions/:action` | accountant | `{ record_id?, confirm?: bool, confirmation?: string }` → `{ message?, link?, table?: { columns, rows } }`; `409 { error: "confirmation_required", message, summary }` for an action the manifest marks critical without `confirm`; the same with `step` and `confirmation` for a critical change: `step` is `{ op, plugin, … }` with, for `issue_invoice` and `record_payment`, `document: { number, date }`, `currency`, `total`, `party` (a payment also `amount`, `date`, `reference`), for `reconcile_bank_transaction` `line: { date, amount }` and `loans: { name, amount }[]`, or `null`: then show `summary`, which is always there in English; send `confirmation` back to confirm exactly this change; `409 confirmation_expired` when it was used, is older than 15 minutes or belongs to another member, action, record or version; `409 plugin_disabled` (off, revoked or not allowed by the policy), `409 plugin_busy` (another action or background job of this install is running: one at a time per install, until its module has stopped, even if the request that started it was cancelled; a due job waits its turn), `502 plugin_failed` |
| GET | `/api/companies/:cid/plugins/widgets` | viewer | `[{ install, plugin, name, widget, title, data }]` (`data` as the `widget` export above, `null` when it failed, ran out of its 2 seconds or found the plugin busy) |
| GET | `/api/companies/:cid/plugins/providers?kind=payment` | accountant | `[{ install, plugin, name, currencies }]`; `kind=filing` → `[{ install, plugin, name }]` |
| POST | `/api/plugin-hooks/:install/:name/:secret` | public | queued for the plugin's `on_webhook`; `202`; `404` for an unknown address or a plugin without background work; 256 KiB, 120 a minute |
| GET, POST | `/api/pay/:install/:invoice/:token` | public | an on-demand provider's pay page: what is due, and a fresh session ([API.md](API.md#online-payments-stripe)) |

### On-demand payment providers

A provider whose checkout sessions expire within minutes declares `"provides": { "payment": { "currencies":
[…], "on_demand": true } }` and asks for `jobs.background`. *Pay online* then makes no session: the invoice
gets a lasting link of Fiscenvo's, `<public url>/pay/<install>/<invoice>/<token>` (a random 128-bit token kept
in the encrypted invoice), printed on the PDF, sent in emails and shown behind the share page's *Pay* button.
Stripe works the same way where `PLUGIN_KEY` is set, under the company's id instead of an install
([API.md](API.md#online-payments-stripe)).

- **The click.** The customer opens the link and presses *Pay*. The server opens the company with the
  plugin's **background grant** (the page has no member session and the server holds no company key of its
  own; see "Background work" above), checks the link is the invoice's active on-demand link, records what
  was paid (capturing authorised payments), computes the amount **due now** and calls `payment_create`
  with it (never an amount from the request), then sends the customer to the provider's page. Nothing is
  due: `409 nothing_due`. The provider sends the customer back to the same page (`return_url`), which
  checks again and shows the invoice paid once the payment is captured and recorded.
- **Concurrent clicks** are handled one at a time per invoice (a second one meanwhile gets `409 busy` and,
  when retried, the first one's session); a click within 10 minutes of the last session, for the same
  amount, gets that session again, so a double click or a second tab never opens two payable sessions
  (Stripe instead expires its last session and opens a new one on every click).
  A rejected, expired or cancelled session allows a new one. A `partially_captured` answer blocks
  replacement until the provider closes the transaction and reports the amount actually captured.
  A session made for an amount that is no longer due (a manual payment, a credit note) ends: it is still
  checked until the provider reports a final status, and an authorisation above the amount due is never captured (audit
  `payments.overpayment_skipped`).
- **Limits.** 60 requests an hour per address to the pay page, 10 new sessions an hour per invoice, 30
  forced provider checks an hour per invoice from the page.
- **The trade-off.** A customer's click makes the plugin run while nobody from the company is signed in,
  with its background grant (the granting member's role, capped at accountant). It runs like showing
  (`write` and `notify` refused): it may only call its sites, read and keep its own storage. The consent
  dialog says so (`payment_on_demand`) next to `jobs.background`; without `PLUGIN_KEY` such a plugin cannot
  be installed. Revoking `jobs.background`, the kill switch or uninstalling makes every link of the plugin
  answer `404`, and creating one is refused (`409 background_required`). Each session is written to the
  audit log (`payments.session_created`, identifiers only).
- **Captures.** A provider that authorises first and settles only after the merchant's capture reports
  `authorized`; Fiscenvo captures it through `payment_capture` when a member opens the invoice, the list
  or the dashboard, or when the customer comes back to the pay page.

*Pay online* on an invoice takes the provider: `POST …/invoices/:id/payment-link` with
`{ "provider": "<install id>" }` (empty body or `{}`: Stripe), see [API.md](API.md#online-payments-stripe).
A filing plugin is chosen in the filing provider setting as `provider: "plugin:<install id>"`.

```ts
type Install = { id: string; plugin_id: string; name: string; version: string; description: { en: string; ar?: string };
  publisher: { name: string; key: string }; verified: boolean; enabled: boolean; background: boolean;
  granted: string[]; pending: string[] /* asked by an update, not yet accepted */;
  settings: { key: string; type: "string" | "secret" | "number" | "boolean" | "select"; label: { en: string; ar?: string };
              options?: string[]; value?: unknown; set?: boolean /* secrets */ }[];
  actions: { id: string; context: string; label: { en: string; ar?: string } }[];
  provides: { payment?: { currencies: string[]; on_demand?: boolean }; filing?: object; terminal?: { currencies: string[]; refunds: boolean } };
  webhooks: { name: string; url: string | null /* shown to admins; null without PLUGIN_KEY */ }[];
  installed_by: string | null; installed_at: string; updated_at: string;
  // Also: permissions (as in inspect), revoked, runnable, widgets, events, schedules, ai_tools.
};
```

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `PLUGINS` | `any` | `off` (no plugin installs or runs), `verified` (trusted publishers only) or `any` |
| `PLUGIN_TRUSTED_KEYS` | – | Publisher keys (base64 Ed25519, comma-separated) the operator trusts, on top of the built-in Fiscenvo key |
| `PLUGIN_REVOKED` | – | Publisher keys (base64) or package hashes (hex, as `fiscenvo-plugin verify` prints) that may not install or run |
| `PLUGIN_KEY` | – (no background work) | 64 hex characters (`openssl rand -hex 32`): wraps background grants, received webhook bodies and webhook secrets. Keep it out of database backups; replacing it revokes every grant |

Limitations: compiled modules are cached per package (32 at most per instance), instances are not; a
plugin's payment link (or an on-demand session) is not cancelled at its provider when a newer one replaces
it. Fiscenvo keeps checking until the provider reports a final status. Cancel old links at the provider
to prevent further payments. An authorised payment above the amount due is left
uncaptured for the admin to cancel at the provider; an action that stopped for a confirmation runs again from the start
once confirmed, so its earlier, non-critical steps run twice; a refund stays `pending` (holding its amount)
while its provider cannot be asked (switched off, uninstalled): after a day an owner or admin closes it by
hand once they checked the provider's dashboard ([Refunds](#refunds-to-the-original-payment)).
