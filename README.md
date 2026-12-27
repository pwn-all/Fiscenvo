<div align="center">

**English** · [Русский](README.ru.md) · [العربية](README.ar.md)

<img src="web/static/icon.svg" width="88" height="88" alt="Fiscenvo logo">

# Fiscenvo

**Open-source accounting, tax compliance and CRM for UAE businesses, ready for the e-invoicing mandate.**

PINT AE e-invoices validated against the official rules · per-company encryption with member-held keys ·
English & Arabic (interface also in Russian, Chinese, Hindi, Spanish) · installable on phone, tablet and desktop

[![CI](https://github.com/pwn-all/Fiscenvo/actions/workflows/ci.yml/badge.svg)](https://github.com/pwn-all/Fiscenvo/actions/workflows/ci.yml)
[![License: AGPL v3](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)
[![PINT AE 1.0.5](https://img.shields.io/badge/PINT%20AE-1.0.5-0e7c66.svg)](docs/E-INVOICING.md)
[![Rust](https://img.shields.io/badge/server-Rust-orange.svg)](backend)
[![SvelteKit](https://img.shields.io/badge/web-SvelteKit%20PWA-ff3e00.svg)](web)

[Highlights](#highlights) · [Screenshots](#screenshots) · [Quick start](#quick-start) ·
[Documentation](#documentation) · [Security](#security) · [Contributing](#contributing) · [Disclaimer](#disclaimer)

</div>

---

> [!IMPORTANT]
> UAE e-invoicing becomes mandatory on **1 January 2027** for businesses with revenue of AED 50 M or
> more, and on **1 July 2027** for everyone else, who must appoint an Accredited Service Provider by
> 31 March 2027. Fiscenvo generates the required PINT AE documents and connects to an ASP of
> your choice. [Details →](docs/E-INVOICING.md)

## What it is

Fiscenvo is accounting software for small and medium businesses in the UAE: invoicing and e-invoicing, VAT,
Corporate Tax and Excise returns, the books, bank, payroll, inventory, a point of sale and a CRM, in English and
Arabic. It runs on your own computer, on your server or with a UAE hosting provider, and encrypts each
company's data with keys that only its members hold. Users, companies and currencies are unlimited, and the
code is open under the AGPL. It is not an ERP: there is no manufacturing.

How it compares with Zoho Books, QuickBooks, Xero, Odoo and Wafeq, row by row with sources:
[docs/COMPARISON.md](docs/COMPARISON.md).

## Highlights

- **E-invoicing (PINT AE 1.0.5).** UBL 2.1 XML checked against the official Schematron in CI, sent through the
  accredited provider you choose, with native A-Cube and Flick adapters. [E-INVOICING.md](docs/E-INVOICING.md)
- **VAT returns.** VAT 201 prefilled in EmaraTax box order, reviewed and approved, the EmaraTax offline template
  filled in; VAT groups and partial exemption. [TAX-FILING.md](docs/TAX-FILING.md)
- **Corporate Tax.** Computed from the ledger: Small Business Relief, Tax Groups, Free Zone Persons, transfer
  pricing and the R&D tax credit. [CORPORATE-TAX.md](docs/CORPORATE-TAX.md)
- **Excise Tax and the FTA Audit File.** The EX200 return and designated zones; the VAT and Excise FAF read back
  against the FTA format. [EXCISE.md](docs/EXCISE.md) · [FAF.md](docs/FAF.md)
- **Double-entry books.** Derived from your documents: IFRS statements, fixed assets, budgets, tracking
  dimensions and group consolidation. [LEDGER.md](docs/LEDGER.md)
- **Sales.** Quotes, sales orders, deliveries and deposits, recurring invoices, a customer portal, statements
  and payment reminders. [SALES.md](docs/SALES.md)
- **Purchasing.** Purchase orders with two- and three-way matching, approvals, a supplier portal and ISO 20022
  payment files. [PURCHASING.md](docs/PURCHASING.md)
- **Inventory and point of sale.** Locations, batches, serials and landed costs; a till that sells offline and
  prints 80 mm receipts. [ITEMS.md](docs/ITEMS.md) · [POS.md](docs/POS.md)
- **Bank.** Every account's balance and the total on the dashboard, statement import (CSV, MT940, CAMT.053, OFX,
  QIF), reconciliation rules, post-dated cheques, loans and letters of credit. [BANK.md](docs/BANK.md)
- **Payroll, attendance and HR.** WPS salary files, gratuity, GPSSA pensions, clock-in, leave and employee
  documents with expiry reminders. [PAYROLL.md](docs/PAYROLL.md)
- **AI and integrations.** An optional assistant on your own API key, an MCP server, 20 plugins (17 payment
  providers, Shopify, Amazon.ae, WooCommerce), webhooks, Zapier and Make. [PLUGINS.md](docs/PLUGINS.md)
- **Records you can prove.** An audit trail, hash-chained documents, signed return files and a 30-day trash;
  full encrypted backups. [SECURITY-MODEL.md](docs/SECURITY-MODEL.md)

Every feature, by area: [docs/FEATURES.md](docs/FEATURES.md).

## Screenshots

<p align="center">
  <img src="docs/screenshots/dashboard.png" width="64%" alt="Dashboard on desktop">
  <img src="docs/screenshots/mobile-invoice.png" width="24%" alt="Invoice on a phone (Arabic)">
</p>
<p align="center">
  <img src="docs/screenshots/vat201.png" width="64%" alt="VAT 201 return prefilled, with checklist and approval">
  <img src="docs/screenshots/mobile-documents-ar.png" width="24%" alt="Document inbox on a phone (Arabic)">
</p>
<p align="center">
  <img src="docs/screenshots/wizard.png" width="44%" alt="Company setup wizard">
  <img src="docs/screenshots/invoice-print.png" width="44%" alt="Bilingual tax invoice">
</p>
<p align="center">
  <img src="docs/screenshots/import-mapping.png" width="64%" alt="Import from Zoho Books CSV with column mapping">
</p>

## Quick start

**On your computer (Windows, macOS, Linux), without Docker.** Download the file for your system from the
[releases](https://github.com/pwn-all/Fiscenvo/releases), unpack it and double-click `fiscenvo`. It opens in
your browser. ([Details](docs/GETTING-STARTED.md#download-and-run))

**On a server, with Docker Compose:**

```bash
mkdir fiscenvo && cd fiscenvo && curl -fsSLO https://raw.githubusercontent.com/pwn-all/Fiscenvo/main/docker-compose.yml
echo "POSTGRES_PASSWORD=$(openssl rand -hex 24)" > .env
docker compose up -d
```

Open **http://localhost:8080**, create your account and follow the company wizard. The signed image
`ghcr.io/pwn-all/fiscenvo` is published from release v1.0.1-beta on; to build from source instead, see
[docs/GETTING-STARTED.md](docs/GETTING-STARTED.md#build-from-source).

> [!WARNING]
> At the end of the wizard you get a **recovery key**. Store it offline. Company data is encrypted
> with keys that only members hold. If every owner loses their password **and** the recovery key,
> the data cannot be recovered by anyone, including the server operator.

HTTPS, configuration and backups for production: [docs/GETTING-STARTED.md](docs/GETTING-STARTED.md).

## Documentation

The [documentation index](docs/README.md) lists every guide, by area, with one line on what it covers:
[Getting started](docs/README.md#getting-started) ·
[Accounting and ledger](docs/README.md#accounting-and-ledger) ·
[Sales and customers](docs/README.md#sales-and-customers) ·
[Purchasing and suppliers](docs/README.md#purchasing-and-suppliers) ·
[Inventory and point of sale](docs/README.md#inventory-and-point-of-sale) ·
[Banking and payments](docs/README.md#banking-and-payments) ·
[Tax: VAT, Corporate Tax, Excise, e-invoicing](docs/README.md#tax-vat-corporate-tax-excise-e-invoicing-faf-filing) ·
[People, attendance and payroll](docs/README.md#people-attendance-and-payroll) ·
[Integrations, plugins and API](docs/README.md#integrations-plugins-and-api) ·
[Security](docs/README.md#security) ·
[Hosting, operations and releases](docs/README.md#hosting-operations-and-releases) ·
[Reference](docs/README.md#reference).

## Security

Each company's data is encrypted with its own key, sealed to each member's key; the server holds no master
key, so a stolen database reveals no business data. Sign-in needs a passkey or an authenticator app, and every
request is signed by a device key the browser cannot export. The design and its limits are in
[docs/SECURITY-MODEL.md](docs/SECURITY-MODEL.md); it has not been independently audited yet. Report a
vulnerability as [SECURITY.md](SECURITY.md) says.

## Contributing

Contributions are welcome: read [CONTRIBUTING.md](CONTRIBUTING.md) and the
[Code of Conduct](CODE_OF_CONDUCT.md). The code layout is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
and the open items in [docs/ROADMAP.md](docs/ROADMAP.md).

## License

[GNU Affero General Public License v3.0 or later](LICENSE): use, modify and self-host it freely; if you offer a
modified version as a network service, publish your changes under the same licence. The plugin SDK and the
plugins in [plugins/](plugins) are [MIT](plugins/LICENSE), so plugins may use any licence. Third-party
components: [docs/THIRD-PARTY.md](docs/THIRD-PARTY.md).

## Disclaimer

> [!CAUTION]
> **Fiscenvo is provided "as is", without warranty of any kind.** Everything it produces must be
> reviewed by a qualified accountant or tax adviser before you rely on it. It is not tax advice, not an
> Accredited Service Provider and not FTA-accredited software. [Full disclaimer](docs/DISCLAIMER.md)
