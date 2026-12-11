# Fiscenvo for Make

A Make custom app as source files: an API-token connection, an instant trigger on Fiscenvo events
(REST hooks), three actions and a search. How to use it once imported: [docs/ZAPIER-MAKE.md](../../docs/ZAPIER-MAKE.md).

| Component | Files | What it does |
| --------- | ----- | ------------ |
| Base | `general/base.iml.json` | `{{server}}/api/companies/{{companyId}}`, `Authorization: Bearer <token>` (sanitized in logs), Fiscenvo error messages |
| Connection `fiscenvo` (basic) | `connections/fiscenvo/` | Server URL (https only), company ID, API token; checked with `GET /api/companies/:id` |
| Webhook `fiscenvoEvent` (dedicated, attached) | `webhooks/fiscenvo-event/` | Attach: `POST /hooks {target_url: webhook.url, event}`, keeps the returned id; detach: `DELETE /hooks/:id` |
| Instant trigger `watchEvents` | `modules/watch-events/` | Invoice issued, invoice paid, customer created, expense created: reads the record the event is about |
| Action `createCustomer` | `modules/create-customer/` | `POST /customers` |
| Action `createInvoice` | `modules/create-invoice/` | `POST /invoices` (a draft; issuing stays in Fiscenvo) |
| Action `createExpense` | `modules/create-expense/` | `POST /expenses` |
| Search `searchCustomers` | `modules/search-customers/` | Customers whose name contains the query, or whose email or TRN equals it |
| RPC `listCustomers` | `rpcs/list-customers/` | The customer dropdown of `createInvoice` |

`makecomapp.json` lists every component and file in the layout of Make's local development tooling.

## Import into your Make account

The app stays **private** to the account that creates it. Do not publish it: publishing is irreversible.

1. In Make, **Custom apps → Create a new app** (name `fiscenvo`). Note its app id (for example
   `fiscenvo-a1b2c3`) and your zone (`eu1`, `eu2`, `us1`, `us2`).
2. Create a Make API token with the `sdk-apps:read` and `sdk-apps:write` scopes and save it in
   `integrations/make/.secrets/apikey` (ignored by git).
3. In `makecomapp.json`, set `origins[0].appId` to your app id and `origins[0].baseUrl` to
   `https://<zone>.make.com/api`.
4. Deploy with one of:
   - **Make Apps Editor for VS Code** (`Integromat.apps-sdk`). Make marks the extension deprecated
     (kept for existing apps), but its local development mode is still the documented way to deploy a
     folder: open this folder, right-click `makecomapp.json`, **Deploy to Make**. The extension
     creates the components and uploads each file into its section.
   - **By hand** in Make's web editor: create the same components with the same names, then paste each
     file into the tab of the same name (`communication` → Communication, `params` → Parameters,
     `mappable-params` → Mappable parameters, `interface`, `samples`, `attach`, `detach`), and link the
     instant trigger to the `fiscenvoEvent` webhook and every component to the `fiscenvo` connection.
   - **GitHub binding** (Custom app → GitHub): Make does not document the layout it writes, so push
     once from a hand-made app and copy these files over its layout before pulling.
   - Make's SDK (`@makehq/sdk`, used by its AI coding agent) can upload the same sections
     (`apps.setSection`, `modules.setSection`, ...) from a script of your own.

## Checks

Every `.iml.json` file and `makecomapp.json` validates against the JSON schemas shipped with Make's
extension (`syntaxes/imljson/schemas/*.json` and `syntaxes/local-development/schemas/makecomapp.schema.json`
in `integromat/vscode-apps-sdk`); VS Code shows the same checks when the extension is installed.
Schemas do not run IML: after the first deploy, try each module once in a scenario (Run once) with a
test company.

## Limits

- **No signature check.** Make's custom webhooks do not give the raw body, so Fiscenvo's
  `Fiscenvo-Signature` cannot be verified here. The trigger uses a delivery only as a pointer and reads
  the record from the API with your token, so a forged call cannot inject data; it can only replay a
  real record. It reads only an invoice, customer or expense with a UUID id for one of the four events,
  and ignores any other call (including Fiscenvo's `webhook.test`). Keep the webhook address private,
  and in scenarios that move money filter on the record (for example `payment_status` = `paid`).
- **Search reads the whole customer list.** Names are encrypted on the server, which therefore cannot
  search them; fine for a business's customer book.
