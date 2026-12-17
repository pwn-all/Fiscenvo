# Architecture

A Rust server (axum, sqlx, RustCrypto) with PostgreSQL, and a SvelteKit PWA. Company data is encrypted in the
server process with keys that only members hold ([SECURITY-MODEL.md](SECURITY-MODEL.md)).

```mermaid
flowchart LR
    subgraph Browser["Browser · SvelteKit PWA"]
        UI[UI · EN/AR · RTL] --> DK[Device key<br/>non-extractable P-256]
        SW[Service worker<br/>app shell only]
    end
    subgraph Server["Rust · axum"]
        MW[Session middleware<br/>signature · binding · replay] --> H[Handlers]
        H --> CR[Crypto<br/>Argon2id · X25519 · XChaCha20]
        H --> PA[PINT AE generator]
        PA --> ASP[ASP connector<br/>SSRF-safe]
    end
    Browser -- "signed JSON over HTTPS" --> MW
    H --> DB[(PostgreSQL<br/>ciphertext + metadata)]
    ASP --> C2[Accredited Service Provider] --> FTA[(FTA)]
```

## Source layout

```
backend/          Rust server (axum, sqlx, RustCrypto)
  src/auth.rs, passkeys.rs            accounts, sessions, device signatures, TOTP, passkeys
  src/crypto.rs                       key hierarchy and primitives
  src/company.rs                      company profile, validation, per-request key context
  src/team.rs                         invitations, revocation, key rotation, recovery, audit
  src/registry.rs                     extension points: agent/MCP tools, key rotation, ledger postings, routes
  src/invoices.rs                     drafts, issuing, payments, credit notes and refunds, dashboard
  src/sales.rs                        quotes, recurring invoices, email with PDF, share links, reminders
  src/orders.rs                       sales orders, delivery notes, deposits, invoice deadlines, reservations
  src/portal.rs                       customer portal: encrypted per-customer page, statement, quote answers
  src/pdf.rs                          bilingual PDF documents
  src/expenses.rs                     purchases, input VAT, receipt attachments, approvals
  src/purchasing.rs                   purchase orders and receipts into stock
  src/claims.rs                       employee expense claims: receipts, approval, reimbursement
  src/inbound.rs                      incoming supplier e-invoices, sealed provider inbox
  src/documents.rs                    document inbox (photos/PDF → expenses)
  src/files/                          Files: folders, versions, links to records, shares, signatures, requests
  src/items.rs                        catalogue, stock, moving-average cost
  src/inventory.rs                    locations, transfers, stock counts, reorder points, valuation report
  src/pos.rs                          point of sale: register sessions, sales, refunds, X/Z reports
  src/ledger.rs                       double-entry books, accruals, fixed assets, reports
  src/bank.rs                         statement import, reconciliation, rules
  src/payroll.rs                      payroll runs, WPS files, gratuity
  src/attendance.rs                   schedules, clocking, leave, timesheets, overtime
  src/people.rs, recruit.rs           HR profiles, documents, self-service; recruitment, careers page
  src/projects.rs                     projects, time tracking, timesheets
  src/budgets.rs, consolidation.rs    budgets, group consolidation
  src/dimensions.rs                   tracking dimensions (branch, cost centre) and reports by them
  src/filings.rs                      tax calendar, VAT 201 prefill, review workflow, reminders
  src/corporate_tax.rs                Corporate Tax computation
  src/tax_group.rs, transfer_pricing.rs, qfzp.rs   Tax Groups, TP disclosure, Free Zone Persons
  src/ai.rs, agent.rs, voice.rs       AI providers, chat agent, voice
  src/integrations.rs                 MCP server, OAuth 2.1, API tokens
  src/payments.rs                     Stripe and plugin payment links, on-demand pay page, payment sync
  src/pint_ae.rs                      PINT AE / UBL 2.1 generation and compliance check
  src/asp.rs                          e-invoicing provider connectors
  src/mail.rs, trash.rs, io.rs        email, 30-day trash, imports and exports
  src/backup/                         full backup and restore (encrypted zip parts)
  src/crm.rs, contracts.rs            CRM timeline, deals, tasks; contracts and bank response packs
  src/outreach.rs, calls.rs           AI campaigns (email, replies); AI phone calls and the audio bridge
  src/plugins/, bin/fiscenvo-plugin.rs  plugin packages, consent, sandbox and jobs; the packaging tool
  src/migrate.rs                      moving from Zoho Books, QuickBooks Online, Xero and Tally
  src/crm_import/                     importing a CRM: export files and API connections
  src/bankfeeds.rs, webhooks.rs       bank bridge client; signed outbound webhooks
  src/messengers.rs, practice.rs      Telegram and WhatsApp; the accountant's practice view
  src/faf.rs, payroll/import.rs       FTA Audit File (VAT and Excise); payroll register import
  src/excise.rs                       Excise Tax: goods, events, EX200 return, digital tax stamps
  migrations/                         PostgreSQL schema
  tests/                              end-to-end API tests (real database)
web/              SvelteKit PWA (Svelte 5, TypeScript, no UI framework)
integrations/     Zapier app (Node.js) and Make custom app (JSON)
docs/             API, security model, e-invoicing, tax, module guides, market research
scripts/          validation tooling
```

The HTTP API is in [API.md](API.md); the development setup and the tests are in
[CONTRIBUTING.md](../CONTRIBUTING.md).
