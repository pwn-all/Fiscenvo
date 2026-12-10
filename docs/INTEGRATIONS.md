# Integrations: API tokens, OAuth 2.1 and the MCP server

Fiscenvo can be driven by AI assistants (Claude, ChatGPT, Grok, Gemini CLI) and by your own programs.
Everything they do goes through the same functions, validation, roles and audit trail as the app.

## Security model

- **A token is a headless session.** On creation the user's X25519 private key is wrapped under a
  key derived (HKDF) from a 256-bit token secret. The server stores only a hash of the secret and the
  wrapped key. Presenting the token unlocks the user's key for that request; the company key is then
  unwrapped from the membership exactly as for a browser session. Consequences:
  - the server still cannot read company data without a secret a user holds;
  - key rotation keeps tokens working (they wrap the user's key, not the company key);
  - removing a member cuts off all their tokens (no membership, no company key).
- **One company per token.** Any other company returns 404.
- **Scopes** (`read`, `write`, `full`) limit both the HTTP API and MCP tools, on top of the role:

  | Scope | HTTP API | MCP tools |
  | ----- | -------- | --------- |
  | `read` | `GET` only | read tools |
  | `write` | no `DELETE`, no POST to `…/issue`, `…/submit`, `…/send`, `…/approve`, `…/reopen`, `…/mark-filed`, `…/file`, `…/finalize`, `…/pay`, no settings `PUT` | read and write tools |
  | `full` | everything the role allows | all tools, including critical ones |

- **Never reachable with a token:** account endpoints (`/api/auth/*`), company creation, team and
  key management (`members`, `invitations`, `rotate-key`, `recovery-key`), token management itself
  (`tokens`), backup export/import, and the in-app chat (`chats`, whose confirmations are for people).
- Tokens are shown once (`einv_<id>_<secret>`), can expire after 30, 90 or 365 days or never, record
  last use (time and IP), and can be revoked by their owner; owners and admins see and can revoke every
  token in the company. Every action through a token is audited with `via_token: <token name>`.
- Per-token rate limits: 600 requests per minute on the API, 120 MCP tool calls per minute.

## OAuth 2.1 (for AI connectors)

AI apps sign in without copying tokens:

1. Discovery: `GET /.well-known/oauth-protected-resource/mcp` (RFC 9728, also referenced in the
   `WWW-Authenticate` header of a 401 from `/mcp`) and `GET /.well-known/oauth-authorization-server`
   (RFC 8414; the same document is served at `/.well-known/openid-configuration`).
2. Dynamic client registration: `POST /oauth/register` (RFC 7591). Public clients only (no secret);
   redirect URIs must be `https`, or `http` on `localhost` / `127.0.0.1` / `[::1]`.
3. Authorization code + PKCE `S256` only. `/oauth/authorize` is a page in the app: the user signs in
   if needed, chooses the company and scope, and approves or denies. Redirect URIs must match exactly,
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

Like access tokens, a refresh token wraps the user's key under a key derived from its own secret; the
server stores only hashes, so a database copy cannot use or renew a connection. The token list shows an
OAuth connection's expiry as its refresh token's.

## MCP server

`POST /mcp` — Streamable HTTP, stateless, JSON responses (no SSE stream; `GET /mcp` returns 405).
Authentication: `Authorization: Bearer <token>` (an API token or an OAuth access token; a bare
`einv_…` value is accepted too). Supported protocol versions: `2025-11-25`, `2025-06-18`,
`2025-03-26` (unknown versions get the latest).

Methods: `initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`.

- `tools/list` returns the tools the member's role and the token's scope allow, from the shared tool
  registry (every module contributes its tools). Annotations: `readOnlyHint` for read tools,
  `destructiveHint: true` for critical tools (issue, submit, delete, approve), `idempotentHint` for reads.
- `tools/call` returns the result as text JSON plus `structuredContent`; failures come back as
  `isError: true` results. Write and critical calls are audited as `mcp.tool`.

## In-app assistant: critical actions

Settings → AI assistant → *Critical actions* (admins):

- **Prepare only** — critical tools are not offered; the assistant drafts and tells you where to finish.
- **Ask before critical actions** (default) — the assistant prepares the action; the chat shows a card
  with *Confirm* / *Cancel*. Confirming runs it with your current permissions (`POST
  /api/companies/:cid/chats/:id/actions/:action` with `{ "confirm": true|false }`, once only).
- **Act without asking** — critical actions run as soon as you ask.

Core tools added for full control: `issue_invoice`, `submit_einvoice`, `delete_invoice_draft`,
`delete_customer`, `delete_expense` and `approve_tax_return` (critical); `update_invoice_draft`,
`update_customer`, `update_expense`, `restore_from_trash`, `request_tax_review` (write); `list_trash`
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

## API reference

| Method | Path | Auth | Notes |
| ------ | ---- | ---- | ----- |
| GET / POST | `/api/companies/:cid/tokens` | session | list (own; all for admins) / create `{ name, scope, expires_days: 30\|90\|365\|null }` → `{ token }` once |
| DELETE | `/api/companies/:cid/tokens/:id` | session | revoke (own; any for admins) |
| GET / PUT | `/api/companies/:cid/ai/autonomy` | session | `{ autonomy: "prepare"\|"ask"\|"auto" }`; PUT needs admin |
| POST | `/api/companies/:cid/chats/:id/actions/:action` | session | `{ confirm }` for a prepared critical action |
| GET | `/api/oauth/client?client_id&redirect_uri[&resource]` | public | consent screen: `{ client_name, redirect_ok, resource_ok, issuer }` |
| POST | `/api/oauth/authorize` | session | `{ client_id, company_id, redirect_uri, code_challenge, code_challenge_method: "S256", scope, state, resource? }` → `{ redirect_to }` |
| POST | `/oauth/register` | public | RFC 7591 |
| POST | `/oauth/token` | public | form-encoded `authorization_code` + PKCE, or `refresh_token` |
| POST | `/oauth/revoke` | public | RFC 7009, form `token=`; always 200 |
| GET | `/.well-known/oauth-authorization-server`, `/.well-known/openid-configuration` | public | RFC 8414 |
| GET | `/.well-known/oauth-protected-resource[/mcp]` | public | RFC 9728 |
| POST | `/mcp` | bearer | MCP Streamable HTTP (JSON-RPC 2.0) |

Known limits: no Client ID Metadata Documents (clients fall back to dynamic registration); no CORS on the OAuth/MCP endpoints (browser-based MCP clients such as
the MCP Inspector need a proxy); the MCP server does not push notifications.
