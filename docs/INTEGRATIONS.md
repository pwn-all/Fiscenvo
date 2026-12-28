# Integrations: API tokens, OAuth 2.1 and the MCP server

Fiscenvo can be driven by AI assistants (Claude, ChatGPT, Grok, Gemini CLI) and by your own programs.
Everything they do goes through the same functions, validation, roles and audit trail as the app.

## AI is switched on per company

AI is optional and **off by default in every company**. Only an owner or admin can switch it on, in
Settings → AI assistant, after confirming that they decide this and take responsibility for it
(`PUT /api/companies/:cid/ai/enabled` with `{ "enabled": true, "consent": true }`; who and when is
stored and shown, and audited as `ai.enabled`). There is no account-wide switch: each company is a
separate decision. While AI is off in a company:

- no AI feature runs there: the chat assistant, AI receipt and document reading, item suggestions,
  bank categorisation, return reviews and cloud voice all answer `403 ai_disabled`, and no AI provider
  can be chosen;
- no API token or AI connector can reach it, and none can be created or approved for it.

Receipt reading on the device (Tesseract.js, or Chrome's built-in model) sends nothing out and keeps
working. Browser speech input is the browser's own feature and is not covered by this switch.

Switching AI off (`{ "enabled": false }`, owner or admin, never a token) deletes every token's and
connector's grant for the company, deletes tokens left with no company, and **rotates the company
key**, so a token secret copied earlier plus an old database copy cannot read anything written
afterwards. Audited as `ai.disabled`.

## Security model

- **A token has its own key pair.** On creation the server generates an X25519 key pair for the
  token and wraps its private key under a key derived (HKDF) from a 256-bit token secret. The server
  stores only a hash of the secret, the wrapped private key and the public key.
- **It holds only the companies it was granted.** The member picks the companies (only those where AI
  is on); each company key is sealed to the token's public key (`token_company_keys`). The token
  never holds the member's own key, so it **cannot** open any other company of the member: there is
  no key to open it with, whatever the code or the server does. A company not granted returns 404.
  Consequences:
  - the server still cannot read company data without a secret a user holds;
  - key rotation re-seals the new company key to every granted token, as to members;
  - removing a member deletes their tokens' grants for that company; a token left with no company is
    deleted; a password reset or account recovery deletes all the user's tokens;
  - every request also needs the person to still be a member, with their current role.
- **Scopes** (`read`, `write`, `full`) limit both the HTTP API and MCP tools, on top of the role:

  | Scope | HTTP API | MCP tools |
  | ----- | -------- | --------- |
  | `read` | `GET` only | read tools |
  | `write` | no `DELETE`, no POST to `…/issue`, `…/submit`, `…/email`, `…/approve`, `…/reopen`, `…/mark-filed` (nor its `PUT`), `…/take-back`, `…/paid`, `…/override` (letting excise goods out without tax stamps), `…/einvoice/correct` (sends a corrected e-invoice) and `…/reissue` (issues a credit note), no settings `PUT` (company settings, the Corporate Tax profile and any `…/settings`), no `POST …/automation/…`, no point of sale `POST` (sales, refunds, sessions and the cash drawer, [POS.md](POS.md)), new inbox URL (`POST …/inbox`) or event subscription (`POST …/hooks`, [ZAPIER-MAKE.md](ZAPIER-MAKE.md)), no recurring schedule with `auto_issue` or `auto_send` (create, update or resume), no management pack with outside recipients (create or update, [REPORTS.md](REPORTS.md)) | read and write tools |
  | `full` | everything the role allows | all tools, including critical ones |

- **Never reachable with a token:** account endpoints (`/api/auth/*`), company creation, team and
  key management (`members`, `invitations`, `rotate-key`, `recovery-key`), token management itself
  (`tokens`), the AI switch (`ai/enabled`), backup export/import, and the in-app chat (`chats`, whose
  confirmations are for people). A path with a `%` escape is refused too (`403 token_not_allowed`): the
  scope rules above read the path as sent.
- Tokens are shown once (`einv_<id>_<secret>`), can expire after 30, 90 or 365 days or never, record
  last use (time and IP), and can be revoked by their owner everywhere. Owners and admins see every
  token that reaches their company and can cut it off from that company. Every action through a token
  is audited with `via_token: <token name>`; creating or approving one is audited in each granted company.
- **Upgrading:** tokens and connectors created before this model wrapped the member's own key, so the
  upgrade (migration 0020) deletes them; AI must be switched on per company and AI apps connected again.
- Per-token rate limits: 600 requests per minute on the API, 120 MCP tool calls per minute.

## OAuth 2.1 (for AI connectors)

AI apps sign in without copying tokens:

1. Discovery: `GET /.well-known/oauth-protected-resource/mcp` (RFC 9728, also referenced in the
   `WWW-Authenticate` header of a 401 from `/mcp`) and `GET /.well-known/oauth-authorization-server`
   (RFC 8414; the same document is served at `/.well-known/openid-configuration`).
2. Dynamic client registration: `POST /oauth/register` (RFC 7591). Public clients only (no secret);
   redirect URIs must be `https`, or `http` on `localhost` / `127.0.0.1` / `[::1]`.
3. Authorization code + PKCE `S256` only. `/oauth/authorize` is a page in the app: the user signs in
   if needed, chooses the companies (only those where AI is on are offered) and the scope, and approves
   or denies. Redirect URIs must match exactly,
   except the port of a loopback (`http`) redirect, which desktop apps and CLIs choose at run time
   (OAuth 2.1 §8.4.2). Every redirect, including errors, carries `iss` (RFC 9207).
4. Resource indicators (RFC 8707): a `resource` other than `<PUBLIC_URL>/mcp` or `<PUBLIC_URL>` is
   refused (`invalid_target`), on the consent page and at the token endpoint.
5. On approval the server creates an inactive token and keeps its secret only encrypted under a key
   derived from the one-time code (valid 10 minutes). `POST /oauth/token` (form-encoded,
   `grant_type=authorization_code`) checks the client, redirect URI and PKCE verifier, activates the
   grant and returns an access token (`expires_in` 3600) and a refresh token (`einvr_…`). A second use
   of a code revokes the grant it issued.
6. Refresh (`grant_type=refresh_token`, with `client_id`): returns a new access token and a new refresh
   token; the old refresh token stops working. Presenting a used refresh token again revokes the grant
   (RFC 9700 §4.14), except a retry by the same client within 60 seconds of its use (a concurrent
   refresh or a lost response), which is refused without revoking. A refresh token lasts 90 days, so a connector used at least every 90 days stays
   connected, up to a year after approval; then the user approves it again.
7. Revocation: `POST /oauth/revoke` (RFC 7009, form `token=`) with either token ends the grant;
   revoking it in Settings → Integrations does the same.

Like access tokens, a refresh token wraps the grant's private key under a key derived from its own
secret, and each refresh re-wraps it under the new secrets; the server stores only hashes, so a database
copy cannot use or renew a connection. The token list shows an OAuth connection's expiry as its refresh
token's.

## MCP server

`POST /mcp` — Streamable HTTP, stateless, JSON responses (no SSE stream; `GET /mcp` returns 405).
Authentication: `Authorization: Bearer <token>` (an API token or an OAuth access token; a bare
`einv_…` value is accepted too). Supported protocol versions: `2025-11-25`, `2025-06-18`,
`2025-03-26` (unknown versions get the latest).

Methods: `initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`.

- `tools/list` returns `list_companies` and the tools the token's scope allows for the member's
  highest role among the granted companies, from the shared tool registry (every module contributes
  its tools). Every tool takes a `company_id` argument, required when the connection has several
  companies (one company is the default otherwise). Annotations: `readOnlyHint` for read tools,
  `destructiveHint: true` for critical tools (issue, submit, delete, approve), `idempotentHint` for reads.
- `list_companies` returns the granted companies (id, name, role); nothing else is visible.
- `tools/call` opens the named company with the token's own key and checks the member's role and access
  per area there ([SECURITY-MODEL.md → Access per area](SECURITY-MODEL.md#access-per-area));
  a company that was not granted is refused. It returns the result as text JSON plus
  `structuredContent`; failures come back as `isError: true` results. Write and critical calls are
  audited as `mcp.tool`.
- A client that lost the answer of a call sends the same message again with the same `Idempotency-Key` header: the tool
  runs once ([API.md](API.md#repeating-a-request-safely)).
- The in-app assistant and MCP tools act in one company per call; no tool reads across companies
  (group consolidation is not offered to AI).
- For `apply_credit_note`, omit `amount` to apply the available credit up to the open balance.
  Supply a decimal such as `"100.00"` for a partial application. Both this and `record_payment`
  reject null, blank or malformed amounts, currency labels and fractions smaller than one fil.
  A comma can group thousands, as in `"1,000.50"`.
- `record_payment`, `create_customer`, `update_customer`, `record_cheque` and `restore_from_trash` answer the error
  `duplicate` for a record like one already there; ask the user, then repeat the call with `allow_duplicate: true`
  ([API.md](API.md#repeated-records)).
- Document lines (`create_invoice_draft`, `update_invoice_draft`, `create_credit_note_draft`, `create_quote`,
  `create_recurring_invoice`, `create_sales_order`) take `quantity`, `unit_price`, `discount_percent`,
  `purchase_price` and the document's `exchange_rate` as plain numbers (commas only group thousands). A value
  left out takes its default (one unit, no discount); any other text, such as `"3 seats"`, `"AED 1,200"` or
  `"10%"`, is refused with `validation_failed` and `lines.N.<field>: invalid_decimal`, and nothing is made.
- A JSON-RPC batch holds at most 20 messages (more: `-32600`), and every `tools/call`, `list_companies`
  included, counts against the connection's 120 calls a minute.

## In-app assistant: critical actions

Within one chat turn, an identical successful write reuses its first result. Repetition never
creates another action card or confirmation. Built-in reads run again. Plugin calls can change
records, so identical successful plugin calls also reuse their first result. To record a second
identical payment, request it in another message. Independent MCP calls remain separate requests.

Settings → AI assistant → *Critical actions* (admins):

- **Prepare only** — critical tools are not offered; the assistant drafts and tells you where to finish.
- **Ask before critical actions** (default) — the assistant prepares the action; the chat shows a card
  with *Confirm* / *Cancel*. Confirming runs it with your current permissions (`POST
  /api/companies/:cid/chats/:id/actions/:action` with `{ "confirm": true|false }`, once only). A
  record named on the card (a draft, a purchase, a customer, a quote, a purchase order, a schedule) that was edited since the
  card was made is left alone and the card says so: ask again.
- **Act without asking** — critical actions run as soon as you ask.

Core tools added for full control: `issue_invoice`, `submit_einvoice`, `delete_invoice_draft`,
`delete_customer`, `delete_expense` and `approve_tax_return` (critical); `update_invoice_draft`,
`create_credit_note_draft`, `update_customer`, `update_expense`, `restore_from_trash`, `request_tax_review` (write); `list_trash`
(read). Filing on EmaraTax stays with a person.

## Connecting assistants

The MCP server URL is `<PUBLIC_URL>/mcp` (Settings → Integrations shows it with copy buttons).
Checked against official documentation on 10 December 2026 unless marked otherwise.

- **Claude (claude.ai, Claude Desktop)** — Customize → Connectors → “+ Add” → “Add custom connector”,
  paste the URL, Add, then Connect and approve here. On Team/Enterprise an owner adds it under
  Organization settings → Connectors first.
  ([Claude Help Center](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp))
- **Claude Code** — `claude mcp add --transport http fiscenvo <URL>`, then `/mcp` to sign in; or add
  `--header "Authorization: Bearer <TOKEN>"`. ([docs](https://code.claude.com/docs/en/mcp))
- **Gemini CLI** — `gemini mcp add --transport http fiscenvo <URL>`, then `/mcp auth fiscenvo` to sign
  in (OAuth discovery, dynamic client registration and a `localhost` callback; `iss` is checked per
  RFC 9207); or add `--header "Authorization: Bearer <TOKEN>"`.
  ([docs](https://github.com/google-gemini/gemini-cli/blob/main/docs/tools/mcp-server.md))
- **ChatGPT** — *unverified menu names* (they changed several times in 2026): enable Developer mode in
  settings, create a custom app/connector with the MCP URL and OAuth, approve here, then enable it in a
  chat from the + menu. Plan and workspace-admin requirements apply.
- **Grok (xAI API)** — `POST https://api.x.ai/v1/responses` with a tool
  `{ "type": "mcp", "server_label": "fiscenvo", "server_url": "<URL>", "authorization": "<TOKEN>" }`.
  Grok does not use OAuth and does not ask before calling tools (`require_approval` is unsupported),
  so prefer a `read` or `write` token. ([docs](https://docs.grok.com/developers/tools/remote-mcp))
- **OpenAI Responses API** — tool `{ "type": "mcp", "server_label": "fiscenvo", "server_url": "<URL>",
  "authorization": "<TOKEN>", "require_approval": "always" }`.
  ([docs](https://developers.openai.com/api/docs/guides/tools-connectors-mcp))
- **Anthropic Messages API** — header `anthropic-beta: mcp-client-2025-11-20`;
  `"mcp_servers": [{ "type": "url", "url": "<URL>", "name": "fiscenvo", "authorization_token": "<TOKEN>" }]`
  and `"tools": [{ "type": "mcp_toolset", "mcp_server_name": "fiscenvo" }]`.
  ([docs](https://platform.claude.com/docs/en/agents-and-tools/mcp-connector))

## What a tool changes

- **A field it does not take is refused.** What a chat or MCP call sends a writing tool is read by the tool's schema before
  anything is saved: `{ "error": "validation_failed", "fields": { "changes.due": "unknown_field" } }`. `not_taken` names a
  field the record's rules would drop (an exchange rate on an AED document, an exemption code on a taxed line), `invalid` or
  `invalid_decimal` a value that cannot be read. Nothing is saved then, and no tool answers that it changed what it did not.
- **A change is laid over the record.** `update_expense`, `update_customer` and `update_invoice_draft` take `changes` with
  the fields to change. The `lines` of a draft, of a credit note and of a purchase are each laid over the line they mean (the
  same `item_id`, else the same description, else, on a draft or purchase, the same place among as many lines) and keep
  what they do not name: the stock item, project, order line, service dates, GTIN. `new: true` adds a line; a line that
  could be any is refused with `matches_no_line`. Lines of the same item are told apart by their description; when several
  still fit and differ in something the change does not name, it is refused with `matches_several_lines`. Without `lines`
  they stay as they are, and an empty list is refused (`lines: required`). `removed_lines` in the answer names the lines
  that are gone.
- **VAT and recovery left out** are worked out as the purchase form does ([API.md](API.md#expenses-purchases-input-vat)), by
  `create_expense`, `create_recurring_bill` and `update_expense`. When only the amount changes and the recorded VAT is not
  the usual 5%, the VAT is asked for (`vat_amount: required`).
- What no tool offers (delivery and retention of a draft, a customer's payment terms, payments of a purchase) is changed on
  the record's page.

Plugins call the same operations and get `not_taken` and `invalid_decimal` too; a field an operation does not know is
ignored there, and a credited line is taken as the plugin gives it.

## API reference

| Method | Path | Auth | Notes |
| ------ | ---- | ---- | ----- |
| PUT | `/api/companies/:cid/ai/enabled` | session, owner/admin | `{ enabled, consent }` (consent required to switch on) → `{ ai_enabled, ai_enabled_by, ai_enabled_at, ai_consent_version }`; switching off revokes grants and rotates the key |
| GET / POST | `/api/companies/:cid/tokens` | session | list tokens reaching this company (own; all for admins), each with `companies` / create `{ name, scope, expires_days: 30\|90\|365\|null, company_ids? }` (default: this company; AI must be on in each, else 422 `company_ids: ai_disabled`) → `{ token, companies }` once |
| DELETE | `/api/companies/:cid/tokens/:id` | session | own token: revoke everywhere; admins: cut another member's token off this company |
| GET / PUT | `/api/companies/:cid/ai/autonomy` | session | `{ autonomy: "prepare"\|"ask"\|"auto" }`; PUT needs admin |
| POST | `/api/companies/:cid/chats/:id/actions/:action` | session | `{ confirm }` for a prepared critical action |
| GET | `/api/oauth/client?client_id&redirect_uri[&resource]` | public | consent screen: `{ client_name, redirect_ok, resource_ok, issuer }` |
| POST | `/api/oauth/authorize` | session | `{ client_id, company_ids, redirect_uri, code_challenge, code_challenge_method: "S256", scope, state, resource? }` (AI must be on in each company) → `{ redirect_to }` |
| POST | `/oauth/register` | public | RFC 7591 |
| POST | `/oauth/token` | public | form-encoded `authorization_code` + PKCE, or `refresh_token` |
| POST | `/oauth/revoke` | public | RFC 7009, form `token=`; always 200 |
| GET | `/.well-known/oauth-authorization-server`, `/.well-known/openid-configuration` | public | RFC 8414 |
| GET | `/.well-known/oauth-protected-resource[/mcp]` | public | RFC 9728 |
| POST | `/mcp` | bearer | MCP Streamable HTTP (JSON-RPC 2.0) |

Known limits: no Client ID Metadata Documents (clients fall back to dynamic registration); no CORS on the OAuth/MCP endpoints (browser-based MCP clients such as
the MCP Inspector need a proxy); the MCP server does not push notifications.
