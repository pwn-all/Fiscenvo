# Fiscenvo documentation

Every guide, by area, with one line on what it covers. Each module guide gives the rules with their legal
sources, the screens and the API. The whole feature list is in [FEATURES.md](FEATURES.md); the HTTP API is in
[API.md](API.md).

- [Getting started](#getting-started)
- [Accounting and ledger](#accounting-and-ledger)
- [Sales and customers](#sales-and-customers)
- [Purchasing and suppliers](#purchasing-and-suppliers)
- [Inventory and point of sale](#inventory-and-point-of-sale)
- [Banking and payments](#banking-and-payments)
- [Tax: VAT, Corporate Tax, Excise, e-invoicing, FAF, filing](#tax-vat-corporate-tax-excise-e-invoicing-faf-filing)
- [People, attendance and payroll](#people-attendance-and-payroll)
- [Integrations, plugins and API](#integrations-plugins-and-api)
- [Security](#security)
- [Hosting, operations and releases](#hosting-operations-and-releases)
- [Reference](#reference)

## Getting started

| Guide | What it covers |
| ----- | -------------- |
| [GETTING-STARTED.md](GETTING-STARTED.md) | The desktop download, Docker Compose, the first setup, deployment behind HTTPS and every environment variable |
| [FEATURES.md](FEATURES.md) | Everything Fiscenvo does, by area, with a link to each module's guide |
| [manual/en.md](manual/en.md) · [manual/ar.md](manual/ar.md) | The user and auditor manual, in English and Arabic |
| [MIGRATION.md](MIGRATION.md) | Moving from Zoho Books, QuickBooks Online, Xero or Tally at a cut-over date: opening balances, open documents, history |
| [COMPARISON.md](COMPARISON.md) | Fiscenvo next to Zoho Books, QuickBooks, Xero, Odoo and Wafeq, with the method and the check dates |

## Accounting and ledger

| Guide | What it covers |
| ----- | -------------- |
| [LEDGER.md](LEDGER.md) | Double-entry books derived from the documents: chart of accounts, journals, accruals, fixed assets, leases, financial statements, closing the books |
| [FX-RATES.md](FX-RATES.md) | Exchange rates by provider (the Central Bank of the UAE for tax documents), exchange differences and revaluation |
| [BUDGETS.md](BUDGETS.md) | Budgets per account and month, and budget against actual |
| [DIMENSIONS.md](DIMENSIONS.md) | Tracking dimensions (branch, cost centre, department) and an income account per invoice line |
| [REPORTS.md](REPORTS.md) | Custom reports, scheduled management packs and the 13-week cash-flow forecast |
| [CONSOLIDATION.md](CONSOLIDATION.md) | Group consolidation, eliminations by TRN and intercompany reconciliation |
| [FILES.md](FILES.md) | The company's documents: folders, versions, retention, share links, e-signatures, document requests and the tax archive |
| [BACKUP.md](BACKUP.md) | A company's full backup as encrypted zip parts, and its restore into a new company |

## Sales and customers

| Guide | What it covers |
| ----- | -------------- |
| [SALES.md](SALES.md) | Quotes, recurring invoices and subscriptions, email with the PDF and XML, share links, vouchers, payment reminders, WhatsApp |
| [SALES-ORDERS.md](SALES-ORDERS.md) | Sales orders, delivery notes, deposits, proforma invoices, progress billing and retention |
| [PORTAL.md](PORTAL.md) | The customer portal: invoices, quotes, statement and online payment behind one private link |
| [STATEMENTS.md](STATEMENTS.md) | Statements of account, ageing, credit limits and credit hold, statements on WhatsApp |
| [PROJECTS.md](PROJECTS.md) | Projects, time tracking, timesheets, invoicing unbilled work and profitability |
| [CRM.md](CRM.md) | The CRM timeline, deals, tasks, the notification bell, contracts and bank response packs |
| [CRM-IMPORT.md](CRM-IMPORT.md) | Importing a CRM from Salesforce, HubSpot, Zoho CRM, Pipedrive, Dynamics 365, Freshsales, Bitrix24, Kommo or files |
| [OUTREACH.md](OUTREACH.md) | AI campaigns by email and phone: goals, approvals, replies and limits |
| [CALLS.md](CALLS.md) | AI phone calls through Twilio: how a call runs, setup, the UAE calling rules, costs |

## Purchasing and suppliers

| Guide | What it covers |
| ----- | -------------- |
| [PURCHASING.md](PURCHASING.md) | Purchase orders, two- and three-way matching, bill lines, approvals, recurring bills, bills by email, retention on bills |
| [SUPPLIERS.md](SUPPLIERS.md) | Supplier profiles, the supplier checks before input tax, the supplier portal and payment batches (pain.001, CSV, cheques) |
| [EXPENSE-CLAIMS.md](EXPENSE-CLAIMS.md) | Employee expense claims: receipts on the phone, approval, reimbursement |
| [INBOUND.md](INBOUND.md) | Incoming supplier e-invoices: fetched from the ASP, uploaded or posted to the company inbox, checked and booked |

## Inventory and point of sale

| Guide | What it covers |
| ----- | -------------- |
| [ITEMS.md](ITEMS.md) | The catalogue, price lists, stock per location, transfers, counts, batches, serials, bins, kits, assembly, landed costs |
| [POS.md](POS.md) | The point of sale: registers, offline sales, card terminals, receipt printers, refunds, loyalty points, Z reports |
| [MARKETPLACES.md](MARKETPLACES.md) | Settlement reports from noon, Amazon.ae and other marketplaces, booked once through a clearing account |

## Banking and payments

| Guide | What it covers |
| ----- | -------------- |
| [BANK.md](BANK.md) | Bank accounts, statement import, reconciliation and rules, cheques and PDCs, cash floats, credit cards, payment provider accounts |
| [BANK-CONNECTORS.md](BANK-CONNECTORS.md) | Live bank feeds through a bank bridge, IBAN verification and bank notifications, and the bridge protocol |
| [BANK-PAYMENTS.md](BANK-PAYMENTS.md) | Supplier batches and utility bills paid through the bank connection |
| [DIRECT-DEBITS.md](DIRECT-DEBITS.md) | Direct-debit mandates and collections through the bank connection |
| [VIRTUAL-ACCOUNTS.md](VIRTUAL-ACCOUNTS.md) | A virtual IBAN per customer, printed on its invoices and matched automatically |
| [FACILITIES.md](FACILITIES.md) | Loans, letters of credit, trust receipts, guarantees and credit lines |

Stripe and payment provider accounts are in [BANK.md](BANK.md#payment-providers); payment plugins are under
[Integrations](#integrations-plugins-and-api).

## Tax: VAT, Corporate Tax, Excise, e-invoicing, FAF, filing

| Guide | What it covers |
| ----- | -------------- |
| [E-INVOICING.md](E-INVOICING.md) | PINT AE 1.0.5 and 1.0.4: every scenario, the field mapping, ASP connections and the bridge protocol, transmission, phases and deadlines |
| [TAX-FILING.md](TAX-FILING.md) | The VAT 201 return, its checks, the EmaraTax offline template, VAT groups, partial exemption, the FTA account, voluntary disclosures, return files |
| [CORPORATE-TAX.md](CORPORATE-TAX.md) | How the Corporate Tax computation works and the law behind each rule: reliefs, Tax Groups, Free Zone Persons, transfer pricing, R&D credit |
| [EXCISE.md](EXCISE.md) | Excise Tax: excise goods and rates, designated zones, the EX200 return, digital tax stamps |
| [FAF.md](FAF.md) | The FTA Audit File for VAT and Excise: format, sources and how each field is filled |
| [fta/README.md](fta/README.md) | The FTA tax accounting software certification pack: [checklist](fta/checklist.md), [requirements crosswalk](fta/requirements.md) and [test cases](fta/test-cases.md) |

## People, attendance and payroll

| Guide | What it covers |
| ----- | -------------- |
| [PEOPLE.md](PEOPLE.md) | Employee profiles, UAE documents with expiry reminders, self-service, Emiratisation, recruitment and the careers page |
| [ATTENDANCE.md](ATTENDANCE.md) | Schedules, public holidays, clocking, leave, overtime and monthly timesheets for payroll |
| [PAYROLL.md](PAYROLL.md) | Payroll runs, WPS files, gratuity, pensions, loans, final settlements, salary slips and payroll register import |

## Integrations, plugins and API

| Guide | What it covers |
| ----- | -------------- |
| [API.md](API.md) | The HTTP API: every endpoint, its body and its errors |
| [INTEGRATIONS.md](INTEGRATIONS.md) | API tokens, OAuth 2.1 and the MCP server for ChatGPT, Claude, Grok and Gemini CLI |
| [PLUGINS.md](PLUGINS.md) | Signed WebAssembly plugins: permissions, sandbox, the SDK and the published plugins |
| [WEBHOOKS.md](WEBHOOKS.md) | Signed outbound webhooks for Zapier, Make, n8n or your own systems |
| [ZAPIER-MAKE.md](ZAPIER-MAKE.md) | The Zapier and Make apps: triggers, actions and private installation |
| [CUSTOMIZATION.md](CUSTOMIZATION.md) | Custom fields and no-code automation rules |
| [MESSENGERS.md](MESSENGERS.md) | The assistant in Telegram and WhatsApp, and its security trade-off |
| [VOICE.md](VOICE.md) | Speaking to the assistant and hearing its answers |

Plugin guides. Payments: [Adyen Pay by Link](plugins/adyen-paybylink.md), [Adyen card terminals](plugins/adyen-terminal.md),
[Amazon Payment Services](plugins/aps.md), [Checkout.com](plugins/checkoutcom.md), [Mamo Pay](plugins/mamo.md),
[MyFatoorah](plugins/myfatoorah.md), [N-Genius](plugins/ngenius.md), [noon payments](plugins/noonpay.md),
[Paymennt](plugins/paymennt.md), [Paymob](plugins/paymob.md), [PayPal](plugins/paypal.md),
[PayTabs](plugins/paytabs.md), [Tabby](plugins/tabby.md), [Tamara](plugins/tamara.md), [Tap](plugins/tap.md),
[Telr](plugins/telr.md), [Ziina](plugins/ziina.md). Sales channels: [Amazon.ae](plugins/amazon.md),
[Shopify](plugins/shopify.md), [WooCommerce](plugins/woocommerce.md).

## Security

| Guide | What it covers |
| ----- | -------------- |
| [SECURITY-MODEL.md](SECURITY-MODEL.md) | Key hierarchy, encryption, sessions, roles and access per area, audit trail, integrity chains, what is not protected |
| [PASSKEYS.md](PASSKEYS.md) | Email verification and passkeys that unlock the encryption keys (WebAuthn PRF) |
| [COMPLIANCE.md](COMPLIANCE.md) | The security requirements of e-invoicing accreditation, mapped to the product and to the operator's duties |
| [SECURITY.md](../SECURITY.md) | How to report a vulnerability |

## Hosting, operations and releases

| Guide | What it covers |
| ----- | -------------- |
| [OPERATIONS.md](OPERATIONS.md) | Running Fiscenvo: settings in the panel or on the server, high availability, backups and recovery, monitoring, local mode, incidents |
| [HOSTING.md](HOSTING.md) | The vendor's hosted service in the UAE and its answers for the FTA application form |
| [RELEASES.md](RELEASES.md) | Official builds, the downloads, build identity and verifying a signed release |
| [ARCHITECTURE.md](ARCHITECTURE.md) | How the server, the web app and the database fit together, and the source layout |

## Reference

| Document | What it covers |
| -------- | -------------- |
| [MARKET-RESEARCH.md](MARKET-RESEARCH.md) | The UAE market checks behind the comparison: vendors, plans, registers, every source and its date |
| [ROADMAP.md](ROADMAP.md) | What is not built yet |
| [THIRD-PARTY.md](THIRD-PARTY.md) | Third-party components and their licences |
| [DISCLAIMER.md](DISCLAIMER.md) | No warranty, no liability, not advice, not accredited |
| [CONTRIBUTING.md](../CONTRIBUTING.md) | Development setup, tests and pull requests |
