# Contributing

Thank you for helping build open accounting infrastructure for the UAE! Bug reports, translations,
ASP adapters, documentation and code are all welcome.

## Ground rules

- Be kind; see the [Code of Conduct](CODE_OF_CONDUCT.md).
- Security issues go through [SECURITY.md](SECURITY.md), never public issues.
- By contributing you agree that your work is licensed under the project licence (AGPL-3.0-or-later).
- Code, comments, commit messages and documentation are in English. UI strings must be added in
  **both English and Arabic** (`web/src/lib/i18n/`).
- The README is also kept in Russian (`README.ru.md`) and Arabic (`README.ar.md`). When you change
  `README.md`, update them too or say in the pull request that they need updating.

## Development setup

Prerequisites: Rust (stable), Node.js 22+, PostgreSQL 15+. Optional: Java 17+ and `xmllint` for the
PINT AE validation script.

```bash
# Database
createdb einv && createdb einv_test

# Server (http://localhost:8080)
cd backend
DATABASE_URL=postgres://localhost/einv COOKIE_SECURE=false cargo run

# Web app with hot reload (http://localhost:5173, proxies /api to :8080)
cd web
npm install
npm run dev
```

## Before you open a pull request

```bash
cd backend
cargo fmt --check
cargo clippy --all-targets -- -D warnings
DATABASE_URL_TEST=postgres://localhost/einv_test cargo test

cd ../web
npm run check
npm run coverage # npm test with a table per file of src/lib; fails under 90% of its lines
npm run build

# If you touched invoice generation:
./scripts/validate-pint-ae.sh
```

Checklist:

- [ ] Tests cover new logic (calculations, validation, crypto, PINT AE output).
- [ ] New UI text exists in English **and** Arabic, and the layout works in RTL and on a phone.
- [ ] New stored business data is encrypted with the company key (`seal_doc`), never as a plaintext column.
- [ ] Docs updated (`docs/API.md` for API changes, a line in `docs/FEATURES.md` for a new feature).

The end-to-end tests drive the real API with signed requests through the whole lifecycle: register, create a
company, issue, credit and pay; invite, revoke with key rotation; a stolen cookie, a copied fingerprint, replay,
brute force; recovery, TOTP.

`cargo test --test scenarios` runs whole business scenarios (a trading month, a services company, a shop,
HR and payroll, special VAT schemes, a backup round trip, concurrent edits) and checks the accounting
invariants after every phase: the trial balance balances, stock equals 1200, open invoices and bills equal
1100 and 2000, advances equal 2400, the VAT return agrees with the ledger and the FAF, the bank with its
statement, and nothing answers 5xx. A change that breaks one of them breaks the books somewhere.

## Live checks (optional, they cost money)

Normal tests never call outside services. Two ignored tests run against real ones; credentials come
from the environment only:

```bash
cd backend
# The chat agent: one prompt per scenario, checked against the data, plus company isolation.
LIVE_PROVIDER=anthropic LIVE_KEY=… DATABASE_URL_TEST=… cargo test --test live_ai -- --ignored --nocapture
# A company SMTP server through the production path (TLS with certificate checks).
LIVE_SMTP_HOST=… LIVE_SMTP_USER=… LIVE_SMTP_PASS=… DATABASE_URL_TEST=… cargo test --test live_smtp -- --ignored --nocapture
```

`LIVE_PROVIDER` is `anthropic`, `openai`, `google` or `xai`; `LIVE_MODEL` picks another model.

## Commit messages

We use [Conventional Commits](https://www.conventionalcommits.org/): `feat:`, `fix:`, `docs:`,
`refactor:`, `test:`, `chore:`. Keep the subject under 72 characters, in the imperative mood.

## Good first contributions

- An adapter for your ASP in `backend/src/asp.rs` (see [docs/E-INVOICING.md](docs/E-INVOICING.md#connecting-an-asp)).
- Better Arabic wording in `web/src/lib/i18n/ar.ts`.
- Items from the [roadmap](docs/ROADMAP.md).
