# Webhooks

Fiscenvo tells other systems when something happens: an invoice is paid, a quote becomes an invoice, an
expense is approved. Point an endpoint at Zapier, Make, n8n, your ERP or your CRM, and react there.

Owners and admins manage endpoints in **Settings → Integrations → Webhooks**. The server operator turns
the feature on with `WEBHOOK_KEY` (see [Configuration](#configuration)).

## Thin events: what a delivery contains, and why

Company data in Fiscenvo is encrypted with keys held by the company's members; the server cannot read it
on its own. Deliveries are sent by a background worker, when nobody may be signed in, so they carry only
metadata that is not encrypted: what happened, which document (id and number) and its new status. Never
names, amounts, addresses or line items.

To get the details, the receiver calls the [HTTP API](API.md) with an [API token](INTEGRATIONS.md)
(read scope is enough): the familiar "event, then fetch" pattern.

```json
{
  "id": "01a2627c-5d1e-7c41-9a52-6d1f0f4a8e21",
  "type": "invoice.paid",
  "created_at": "2026-12-11T09:14:03.120Z",
  "company_id": "01a25d2a-4b7b-7569-98c5-a3de4fb1acc3",
  "data": { "object": "invoice", "id": "01a26279-…", "number": "INV-00042", "status": "paid", "payment_id": "01a2627b-…" }
}
```

| Event | `data` |
| ----- | ------ |
| `invoice.issued`, `credit_note.issued` | `object`, `id`, `number`, `status: "issued"` |
| `payment.recorded`, `payment.deleted` | `object` (`invoice` or `credit_note`), `id`, `number`, `status` (`paid`, `partial`, `unpaid`), `payment_id` |
| `cheque.bounced` | `id` (the cheque), `direction` (`in` received, `out` issued), `status` ([BANK.md](BANK.md#cheques)) |
| `invoice.paid`, `invoice.partially_paid` | as `payment.recorded`, with the last payment ID of the batch |
| `quote.created` | `object: "quote"`, `id`, `number`, `status: "draft"` |
| `quote.converted` | `object: "quote"`, `id`, `number`, `status: "converted"`, `invoice_id` (or `sales_order_id`) |
| `sales_order.created`, `sales_order.confirmed` | `object: "sales_order"`, `id`, `number`, `status` |
| `delivery_note.delivered` | `object: "delivery_note"`, `id`, `number`, `status: "delivered"`, `sales_order_id`, `date` |
| `expense.created` | `object: "expense"`, `id`, `status` (`recorded`, or `pending` when it waits for approval) |
| `expense.approved` | `object: "expense"`, `id`, `status: "approved"` |
| `customer.created` | `object: "customer"`, `id` |
| `automation.rule` | sent by an automation rule's "call a webhook" action to the endpoint it names, whatever the endpoint subscribes to: `object`, `id`, `number`, `status`, `rule_id` ([CUSTOMIZATION.md](CUSTOMIZATION.md)) |
| `purchase_order.sent` | `object: "purchase_order"`, `id`, `number`, `status` |
| `filing.approved`, `filing.filed` | `object: "filing"`, `kind` (`vat`, `excise`, `ct`), `period_start`, `status` |
| `bank.lines_imported` | `object: "bank_import"`, `id`, `account_id`, `count` |
| `call.ended` | `object: "call"`, `id`, `status`, `outcome` ([CALLS.md](CALLS.md)): nothing of what was said |
| `webhook.test` | sent by **Send test event** only |

Each tender or receipt has its own `payment.recorded`. A credit applied to an invoice also produces
one entry, even though no cash moves. A split payment produces one invoice event for the resulting
balance. Only a change to paid sends `invoice.paid`, including settlement by cheque. Clearing the
cheque or receiving excess money leaves it paid. If a bounce or chargeback reopens the balance,
settling it again sends another event.

`filing.filed` is sent when an admin marks the return filed or an HTTP integrator confirms filing.
A submission or a plugin answer awaiting confirmation stays silent until the return is filed.

Then fetch what you need, for example `GET /api/companies/{company_id}/invoices/{id}`.

## Verifying the signature

Every delivery is a `POST` with `Content-Type: application/json` and these headers:

- `Fiscenvo-Signature: t=<unix seconds>,v1=<hex>`, where `<hex>` is HMAC-SHA256 with the endpoint's
  signing secret (the whole `whsec_…` string as the key) over `"<t>.<raw body>"`;
- `Fiscenvo-Event-Id`: the event id, the same on every retry: use it to ignore duplicates.

Reject a delivery whose signature does not match or whose `t` is more than 5 minutes old. Always verify
the **raw** body, before parsing it.

**Node.js**

```js
import crypto from 'node:crypto';

export function verify(secret, header, rawBody, toleranceSec = 300) {
  const parts = Object.fromEntries(header.split(',').map((p) => p.split('=')));
  const expected = crypto.createHmac('sha256', secret).update(`${parts.t}.${rawBody}`).digest('hex');
  const fresh = Math.abs(Date.now() / 1000 - Number(parts.t)) <= toleranceSec;
  return fresh && crypto.timingSafeEqual(Buffer.from(expected), Buffer.from(parts.v1 ?? ''));
}
```

**Python**

```python
import hashlib, hmac, time

def verify(secret: str, header: str, raw_body: bytes, tolerance: int = 300) -> bool:
    parts = dict(p.split("=", 1) for p in header.split(","))
    expected = hmac.new(secret.encode(), f"{parts['t']}.".encode() + raw_body, hashlib.sha256).hexdigest()
    fresh = abs(time.time() - int(parts["t"])) <= tolerance
    return fresh and hmac.compare_digest(expected, parts.get("v1", ""))
```

**Rust** (crates `hmac`, `sha2`, `hex`)

```rust
use hmac::{Hmac, Mac};

fn verify(secret: &str, header: &str, raw_body: &[u8], now: i64) -> bool {
    let mut t = 0i64;
    let mut v1 = "";
    for part in header.split(',') {
        match part.split_once('=') {
            Some(("t", v)) => t = v.parse().unwrap_or(0),
            Some(("v1", v)) => v1 = v,
            _ => {}
        }
    }
    let Ok(sig) = hex::decode(v1) else { return false };
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("{t}.").as_bytes());
    mac.update(raw_body);
    (now - t).abs() <= 300 && mac.verify_slice(&sig).is_ok()
}
```

## Delivery, retries and pausing

- Issuing a sale or credit note queues its deliveries in the same transaction, including payments
  taken at the till. A restart after issue leaves those deliveries ready for the worker.
- Respond with any `2xx` within 10 seconds. Anything else, a timeout or a connection error is a failure.
- Failures are retried after 1 minute, 5 minutes, 30 minutes, 2 hours, 5 hours, 10 hours, then every
  12 hours: 11 attempts over about 2.7 days, after which the delivery is marked failed.
- An endpoint gets **one delivery at a time**. When the receiver is away (no connection, a timeout, a `5xx`, `408`, `425` or
  `429`), its other deliveries wait as well: a minute the first time, five minutes after each further failure. Then one
  that is due finds out whether the receiver is back, and the rest follow at once when it is. A burst of events during a
  short outage is therefore one failed attempt, not one each, and events after a long one arrive within minutes of its end.
- Any other `4xx` is the answer of a receiver that is up: only the refused delivery waits for its own retry, and the events
  after it go out at once. To refuse a kind of event for good, unsubscribe the endpoint from it.
- An endpoint is **paused** when an attempt fails more than 60 hours after its first failure since the last success,
  however few or many attempts there were, and the company's owners and admins get an email. A refused event (`400`, `409`, `422`…)
  does not count as a failure of the endpoint; an address or key that is refused (`401`, `403`, `404`, `410`) does. Resume it in Settings:
  what waited is then delivered at once. Events that happen while it is paused are not recorded for it.
- Each server instance serves up to eight endpoints side by side, at most four of one company over all instances, and the company with
  the fewest under way goes first, so slow receivers of one company do not hold up another's.
- Delivery is **at least once**: a retry or a restart can repeat an event. Deduplicate on
  `Fiscenvo-Event-Id`. An endpoint, and each delivery just before it is sent, is claimed for two minutes, and only
  the claim that sent a delivery records its outcome, so no other server instance sends it again meanwhile.
- Order is not guaranteed, especially after retries. Use `created_at`, and fetch the current state from
  the API rather than relying on the event's `status` alone.
- Settings → Webhooks shows the latest 50 deliveries per endpoint (status, HTTP code, duration; response
  bodies are not stored). **Redeliver** queues one again, without waiting for the endpoint's next try; **Send test event** sends a `webhook.test` now.

## Recipes

For Zapier and Make, the Fiscenvo apps in this repository subscribe and check everything for you:
see [ZAPIER-MAKE.md](ZAPIER-MAKE.md). The recipes below use each tool's generic webhook instead.

In each tool, create an API token in **Settings → Integrations → API tokens** (read scope, or write if
the workflow writes back) and store it in the tool's credentials as a header
`Authorization: Bearer <token>`.

### Zapier

1. Trigger: **Webhooks by Zapier → Catch Raw Hook** (raw, so the signature can be checked). Copy its
   URL into a new Fiscenvo endpoint and pick the events.
2. Optional: a **Code by Zapier** step with the Node.js `verify` above, using the secret Fiscenvo showed.
3. Action: **Webhooks by Zapier → GET** `https://<your server>/api/companies/{{company_id}}/invoices/{{data__id}}`
   with the Authorization header. The response has the customer, totals and lines.
4. Continue with any Zapier app (Google Sheets, HubSpot, Slack…).

### Make

1. Module **Webhooks → Custom webhook**; copy its address into a Fiscenvo endpoint.
2. Module **HTTP → Make a request** to the Fiscenvo API with the Authorization header, using
   `data.id` from the webhook.
3. Map the fetched fields into the next modules. Make's custom webhooks do not expose the raw body for
   HMAC checks; keep the URL secret, or put a small verifying proxy in front (n8n or a function).

### n8n

Self-hosted n8n next to Fiscenvo works with `ALLOW_PRIVATE_WEBHOOKS=true` (http and private addresses).
This workflow creates a deal in a CRM when an invoice is paid. Import it, set the CRM node to your CRM,
and put the endpoint URL (`…/webhook/fiscenvo`) into Fiscenvo with the event `invoice.paid`.

```json
{
  "name": "Fiscenvo: invoice paid → CRM deal",
  "nodes": [
    {
      "name": "Fiscenvo event",
      "type": "n8n-nodes-base.webhook",
      "typeVersion": 2,
      "position": [0, 0],
      "parameters": { "httpMethod": "POST", "path": "fiscenvo", "options": { "rawBody": true } }
    },
    {
      "name": "Verify signature",
      "type": "n8n-nodes-base.code",
      "typeVersion": 2,
      "position": [220, 0],
      "parameters": {
        "jsCode": "const crypto = require('crypto');\nconst secret = $env.FISCENVO_WEBHOOK_SECRET;\nconst item = $input.first();\nconst raw = Buffer.from(item.binary.data.data, 'base64').toString('utf8');\nconst parts = Object.fromEntries(item.json.headers['fiscenvo-signature'].split(',').map(p => p.split('=')));\nconst expected = crypto.createHmac('sha256', secret).update(`${parts.t}.${raw}`).digest('hex');\nif (expected !== parts.v1 || Math.abs(Date.now() / 1000 - Number(parts.t)) > 300) throw new Error('bad signature');\nreturn [{ json: JSON.parse(raw) }];"
      }
    },
    {
      "name": "Only paid invoices",
      "type": "n8n-nodes-base.if",
      "typeVersion": 2,
      "position": [440, 0],
      "parameters": {
        "conditions": { "conditions": [{ "leftValue": "={{ $json.type }}", "rightValue": "invoice.paid", "operator": { "type": "string", "operation": "equals" } }] }
      }
    },
    {
      "name": "Fetch invoice",
      "type": "n8n-nodes-base.httpRequest",
      "typeVersion": 4,
      "position": [660, 0],
      "parameters": {
        "url": "={{ 'https://books.example.ae/api/companies/' + $json.company_id + '/invoices/' + $json.data.id }}",
        "authentication": "genericCredentialType",
        "genericAuthType": "httpHeaderAuth"
      }
    },
    {
      "name": "Create CRM deal",
      "type": "n8n-nodes-base.hubspot",
      "typeVersion": 2,
      "position": [880, 0],
      "parameters": {
        "resource": "deal",
        "operation": "create",
        "stage": "closedwon",
        "additionalFields": {
          "dealName": "={{ $json.number + ' · ' + $json.customer.data.name }}",
          "amount": "={{ $json.totals.tax_inclusive }}"
        }
      }
    }
  ],
  "connections": {
    "Fiscenvo event": { "main": [[{ "node": "Verify signature", "type": "main", "index": 0 }]] },
    "Verify signature": { "main": [[{ "node": "Only paid invoices", "type": "main", "index": 0 }]] },
    "Only paid invoices": { "main": [[{ "node": "Fetch invoice", "type": "main", "index": 0 }]] },
    "Fetch invoice": { "main": [[{ "node": "Create CRM deal", "type": "main", "index": 0 }]] }
  }
}
```

Set `FISCENVO_WEBHOOK_SECRET` in n8n's environment and a **Header Auth** credential
(`Authorization: Bearer <token>`) on the **Fetch invoice** node. Node versions and HubSpot field names
follow n8n's current releases; adjust them if your n8n differs.

## Security

- **Targets.** https only, public addresses only (checked when saved and again when dialled, so DNS
  rebinding cannot point it inside your network), redirects not followed, and the
  [data residency](SECURITY-MODEL.md#data-residency) allow-list applies.
  `ALLOW_PRIVATE_WEBHOOKS=true` relaxes the first two for a tool on the same network.
- **Secrets.** Each endpoint's signing secret is shown once. The server stores it, and the endpoint's address (the
  only credential of a Zapier, Make or Slack address), encrypted under a key derived from the operator's
  `WEBHOOK_KEY` and the endpoint id, so the worker can sign and deliver without a company
  key. A leaked `WEBHOOK_KEY` (with the database) lets someone forge deliveries to these endpoints; it
  opens no company data. Changing `WEBHOOK_KEY` makes existing endpoints undeliverable: delete and recreate
  them.
- **Metadata at rest.** Endpoint descriptions, chosen events and the thin event data (ids, numbers, statuses) are
  stored in plaintext, like other metadata (see [SECURITY-MODEL.md](SECURITY-MODEL.md)). Events are
  deleted after 30 days.
- **Who.** Owners and admins, in a browser session; API tokens and messengers cannot manage webhooks.
  The one exception is a REST hook: an owner's or admin's **full-scope** token may subscribe a URL to
  one event (`POST /hooks`) and remove its own subscriptions; they show up here and die with the token
  ([ZAPIER-MAKE.md](ZAPIER-MAKE.md)). Creating, changing, pausing and deleting endpoints is audited.

## Configuration

| Variable | Default | |
| -------- | ------- | - |
| `WEBHOOK_KEY` | – (off) | 64 hex characters (`openssl rand -hex 32`); turns webhooks on and encrypts signing secrets and addresses |
| `ALLOW_PRIVATE_WEBHOOKS` | `false` | Allow http and private addresses, e.g. n8n on the same host |
