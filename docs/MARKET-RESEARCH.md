# UAE accounting & e-invoicing market (December 2026)

This research was compiled from public sources on 9 December 2026 to decide what Fiscenvo must
do better. Accreditation statuses come from the official registers:
- the [FTA tax accounting software register](https://tax.gov.ae/en/tax.support/tax.accounting.software.vendors/accredited.tax.accounting.software.vendors.aspx);
- the [MoF ASP list](https://mof.gov.ae/en/about-us/initiatives/einvoicing/einvoicing-accredited-service-providers-asps/), with 91 accredited providers on that date.

Anything not confirmed is marked *unverified*. Both registers change often, so re-check them before
quoting them.

## Comparison

| Product | Price (AED / month) | VAT 201 / CT | Arabic | FTA software register | E-invoicing (PINT AE) | Hosting | Notes |
| ------- | ------------------- | ------------ | ------ | --------------------- | --------------------- | ------- | ----- |
| **Zoho Books** | Free; 69 / 129 / 159 / 349 / 799; +10 per extra user | Files VAT 201 to EmaraTax; CT figures from Professional | Bilingual EN/AR invoices | Listed (valid to Nov 2026) | **Is an ASP**; add-on from Professional: 100 free a year, then AED 41 per 100 | UAE data centres since Jan 2026 | Yearly invoice caps per tier; multi-currency and custom roles only on higher tiers |
| **QuickBooks Online** | ≈77–327 (billed in USD; *unverified*) | VAT report, manual filing; no CT | No Arabic UI | Not listed | "Coming soon" via Fonoa | US (*unverified*) | Simple Start has 1 user and no multi-currency |
| **Xero** | ≈26–301 (USD) | VAT return, manual filing | English only; Arabic templates break letter joining | Listed (to Mar 2027) | Live through partner Casim | AWS, region not stated | Multi-currency only on Premium; few direct UAE bank feeds |
| **TallyPrime** | 2,340 / 7,020 one-time + renewal | VAT reports | *unverified* | Listed (to Nov 2026) | **Is an ASP** | Desktop; hosted remote desktop | Weak cloud |
| **Odoo** | ≈62–118 per user (USD) | VAT 201 and CT reports (Enterprise) | Full RTL | Expired (Jun 2025) | Native module reported Nov 2026 (*unverified*), partners | Google Cloud, **Dammam (KSA)** | Implementation often costs 2–5× the subscription |
| **Wafeq** | 69 / 99 / 249; unlimited users | VAT and CT (vendor claim) | Arabic-first | Expired (Aug 2026) | **Is an ASP** | Google Cloud, **Dammam (KSA)** | Bank feeds moved to a higher plan |
| **Daftra** | ≈110–257 | *unverified* | Arabic-first | Listed (to May 2027) | Claims ASP status but is not on the MoF list | *unverified* | Basic plan: 100 invoices per month, 1 user |
| **Qoyod** | ≈SAR 60 | KSA (ZATCA) focus | Arabic-first | Not listed | None for the UAE | KSA (*unverified*) | No UAE edition |
| **Naqood** | Free; ≈590 per year | VAT; CT (vendor claim) | *unverified* | Listed (to Feb 2027) | Through Tax Star (ASP), 100–1,200 per year by plan | *unverified* | WPS payroll, WhatsApp |

## What users complain about

- **Price creep and tier gating** (Zoho, Xero, Wafeq): low first-year prices, then important
  features (multi-currency, roles, bank feeds, e-invoicing) move to higher tiers.
- **Per-document e-invoicing fees** on top of the subscription, with opaque ASP pricing between
  AED 0.15 and 5 per invoice.
- **Arabic done badly:** no Arabic UI, or bilingual invoices with broken letter shaping (Xero, QuickBooks).
- **Data residency:** only Zoho hosts in the UAE. Odoo and Wafeq host in Saudi Arabia; Xero and
  QuickBooks probably in the US.
- **Bank feeds** are unreliable or unavailable for most UAE banks, so CSV and PDF imports remain common.
- **Desktop-era tools** (Tally, Sage 50) have no real cloud experience.
- **Registers lapse:** several vendors' FTA software listings have expired.

## Where Fiscenvo is positioned

1. **Any ASP, no markup.** Native PINT AE generation, validated against the official Schematron, and a
   neutral connector. The business picks its ASP and pays the ASP directly.
2. **Self-host anywhere, including in the UAE.** One container plus PostgreSQL; your data stays in
   your jurisdiction.
3. **Real bilingual output.** An RTL interface and EN/AR tax invoices rendered by the browser's text
   engine, so Arabic shapes correctly.
4. **Security as a feature.** Per-company keys, member-held key access, cryptographic revocation and
   device-bound sessions. No competitor documents anything comparable.
5. **No tiers.** Unlimited users, currencies and documents, because it is open source (AGPL-3.0).

Gaps we still have to close are listed in the [roadmap](../README.md#roadmap).

## Sources

Vendor pricing and feature pages: [Zoho](https://www.zoho.com/ae/books/pricing/),
[Zoho e-invoicing](https://www.zoho.com/ae/books/help/e-invoicing/), [QuickBooks UAE](https://quickbooks.intuit.com/ae/e-invoicing/),
[Xero UAE pricing](https://www.xero.com/ae/pricing-plans/), [Xero e-invoicing](https://www.xero.com/ae/accounting-software/send-invoices/e-invoicing-software/),
[Tally](https://tallysolutions.com/mena/uae-vat/tallyprime-peppol-certified-provider-for-uae-einvoicing/),
[Odoo UAE](https://oec.sh/odoo-pricing/united-arab-emirates), [Wafeq](https://www.wafeq.com/en-ae/fta-e-invoicing),
[Daftra](https://www.daftra.com/en/plans), [Naqood](https://naqood.ae/compare/).
Reviews and analysis: [Capterra – Zoho Books](https://www.capterra.com/p/163115/Zoho-Books/reviews/),
[Software Finder – Wafeq](https://softwarefinder.com/accounting-software/wafeq/reviews),
[Xero community – Arabic](https://community.xero.com/developer/discussion/4004547),
[Khaleej Times – Odoo hosting](https://www.khaleejtimes.com/business/odoo-extends-cloud-hosting-from-googles-saudi-arabia-data-centre-in-dammam),
[Zoho UAE data centres](https://tbreak.com/zoho-uae-data-centres-dubai-abu-dhabi-launch/),
[ASP pricing guide](https://trustbill.ae/en/blog/uae-e-invoicing-cost-pricing-guide),
[KPMG – ASP accreditation](https://kpmg.com/ae/en/home/insights/2025/03/accreditation-process-for-uae-e-invoicing.html).

## Re-check of 11 December 2026

This section backs the comparison table in the [README](../README.md#why). Every claim was checked on
11 December 2026 against official sources: vendor pages, help centres and app stores, the FTA register and the
MoF ASP list. Where an official page did not confirm a claim, the table shows "?". Where no official page
mentions a feature, it shows "–". The section above is from 9 December and is kept as it was; where they
differ, this section is newer.

### Registers

- **FTA tax accounting software register** ([page](https://tax.gov.ae/en/tax.support/tax.accounting.software.vendors/accredited.tax.accounting.software.vendors.aspx),
  46 entries, last updated 17 Nov 2026). Xero 2026 is listed to Mar 2027. Zoho Books (release_Oct_14) is
  listed to Nov 2026 and Wafeq 26 to Aug 2026, so both dates have passed. Odoo 17 is listed to Jun 2025.
  Neither QuickBooks nor Fiscenvo is listed. Others: TallyPrime 6.2 to Nov 2026, Daftra to May 2027,
  Naqood 1.72 to Feb 2027.
- **MoF ASP list** ([page](https://mof.gov.ae/en/about-us/initiatives/einvoicing/einvoicing-accredited-service-providers-asps/),
  91 providers). Listed: Zoho Software Trading LLC, Wafeq FZ-LLC, Casim L.L.C-FZ (Xero's partner), Fonoa Gulf
  Technology Services LLC (QuickBooks' partner), Tally Software Solutions FZCO and Tax Star L.L.C-FZ. Not
  listed: Intuit, Xero, Odoo, Daftra. Fiscenvo is not an ASP; it hands documents to one.

### Zoho Books

| Claim | Finding | Source |
| ----- | ------- | ------ |
| Since | Launched in 2011 | [Zoho news](https://www.zoho.com/news/zoho-finance-platform-achieves-50-percent-year-over-year-growth.html) |
| E-invoicing | Zoho is an accredited ASP. Professional plan and above: 100 transactions a year free, then packs (100 for AED 41 down to 100,000 for AED 20,000). Zoho does not say whether you can use another ASP: **?** | [E-invoicing](https://www.zoho.com/ae/books/e-invoicing/), [pricing](https://www.zoho.com/ae/books/pricing/) |
| Arabic | Arabic interface with right-to-left layout; bilingual invoice templates; e-invoices are bilingual by default | [Organisation settings](https://www.zoho.com/books/help/settings/organization-settings.html), [e-invoicing help](https://www.zoho.com/ae/books/help/e-invoicing/) |
| Hosting | Data centres in Dubai and Abu Dhabi since 13 Jan 2026. The announcement does not name Books: **?** | [Zoho news](https://www.zoho.com/news/zoho-corporation-opens-its-first-data-centres-in-uae.html) |
| Users and currencies | Free (1 user) and AED 69 / 129 / 159 / 349 / 799 a month, with 3 to 15 users. Extra users AED 10. Multi-currency from Professional | [Pricing comparison](https://www.zoho.com/ae/books/pricing/pricing-comparison.html) |
| Bank feeds | A direct feed from one UAE bank, another bank's integration and an aggregator for others. Which UAE banks and which plans: **?** | [Bank feeds help](https://www.zoho.com/ae/books/help/banking/feeds.html) |
| Apps | "Over 2000" extensions in the whole Zoho Marketplace. Books alone: **?** | [Marketplace FAQ](https://www.zoho.com/marketplace/faq.html) |
| Payments | Stripe, PayPal and PayTabs built in; Telr through the Marketplace. N-Genius not found | [Add-ons](https://www.zoho.com/ae/books/addons/) |
| Corporate Tax | Return figures (Professional plan and above), which you enter in EmaraTax. No tax groups, transfer pricing or QFZP found | [CT help](https://www.zoho.com/ae/books/help/corporate-tax/) |
| Point of sale | Separate product, Zoho POS, connected to Books and working offline | [Zoho POS](https://www.zoho.com/en-ae/pos/features/) |
| FAF | FTA Audit File (CSV) and Excise Tax Audit File (XLSX). EX200 return: **?** | [VAT reports](https://www.zoho.com/ae/books/help/vat-uae/vat-reports.html) |
| Portal, claims | Customer portal on all plans; expense claims through Zoho Expense | [Portal](https://www.zoho.com/ae/books/help/customer-portal/), [Expense](https://www.zoho.com/ae/books/help/integrations/expense-integration.html) |

### QuickBooks Online

| Claim | Finding | Source |
| ----- | ------- | ------ |
| Since | QuickBooks Online began service in 2000 | [Intuit investors](https://investors.intuit.com/news-events/press-releases/) |
| E-invoicing | "Built into QuickBooks… Subject to launch and plan eligibility". The ASP is Fonoa; "Intuit International LLC is not an Accredited Service Provider". Price and a choice of ASP: **?** | [E-invoicing](https://quickbooks.intuit.com/ae/e-invoicing/) |
| Arabic | Arabic interface in the international (Global) product. Arabic invoices: **?** The UAE FAQ and a 2024 staff reply disagree | [Language support](https://quickbooks.intuit.com/learn-support/en-global/help-article/account-management/intuit-quickbooks-online-language-support/L98iAidx5_ROW_en) |
| Hosting | AWS; UAE region: **?** | [Privacy and security](https://quickbooks.intuit.com/learn-support/en-us/help-article/security-privacy/privacy-security-quickbooks/L7q2gUqfM_US_en_US), [UAE privacy](https://quickbooks.intuit.com/ae/privacy/) |
| Users and currencies | Simple Start 1, Essentials 3, Plus 5, Advanced 25 users; multi-currency from Essentials. AED prices were not shown on the live page: **?** | [Pricing](https://quickbooks.intuit.com/ae/pricing/) |
| Bank feeds | Five major UAE banks listed | [Bank feeds](https://quickbooks.intuit.com/ae/bank-feeds/) |
| Apps | "Supported Apps 750+". UAE gateway apps: **?** (the app store needs JavaScript) | [Accounting software](https://quickbooks.intuit.com/ae/accounting-software/) |
| Corporate Tax | No native feature found; a third-party app (Tax Star) was seen only in search results | [CT guide](https://quickbooks.intuit.com/ae/resources/taxes/corporate-tax-uae/) |
| Point of sale | No built-in point of sale; apps only (Intuit community answer) | QuickBooks community |
| FAF, excise | **?** | – |

### Xero

| Claim | Finding | Source |
| ----- | ------- | ------ |
| Since | "Changing the game globally since 2006" | [About](https://www.xero.com/ae/about/) |
| E-invoicing | Included on Starter, Standard and Premium at no extra cost, through Casim (an ASP) chosen in EmaraTax. In October 2026 customers could practise on the Peppol test network. Choice of ASP: **?** | [E-invoicing](https://www.xero.com/ae/accounting-software/send-invoices/e-invoicing-software/), [UAE accounting](https://www.xero.com/ae/accounting-software/) |
| Arabic | "Xero software will be in English"; VAT returns are generated in Arabic. Arabic invoice templates: **?** | [UAE accounting](https://www.xero.com/ae/accounting-software/) |
| Hosting | AWS servers in the US, per an older UK GDPR page; no current UAE statement | [Xero and GDPR](https://www.xero.com/uk/data/xero-and-gdpr/) |
| Users and currencies | USD 7 / 32 / 54 / 82 a month; Starter is capped at 20 invoices and 5 bills; multi-currency on Premium only. Users per plan: **?** | [Pricing](https://www.xero.com/ae/pricing-plans/) |
| Bank feeds | Direct feeds from two UAE providers, others via an integrated partner (not named) | [UAE accounting](https://www.xero.com/ae/accounting-software/) |
| Apps | "Connect 1,000+ apps"; PayTabs documents its own Xero plugin. Telr, N-Genius, Ziina, Tabby, Tamara: not found | [Xero AE](https://www.xero.com/ae/), [PayTabs](https://support.paytabs.com/) |
| Corporate Tax | Not mentioned on the UAE pages | [UAE accounting](https://www.xero.com/ae/accounting-software/) |
| Point of sale | Through apps (for example Square) | [Retail](https://www.xero.com/ae/small-businesses/retail/) |
| FAF | "Whenever you need an FAF, just ask Xero". Excise: **?** | [Submit VAT online](https://www.xero.com/ae/accounting-software/submit-vat-online/) |

### Odoo

| Claim | Finding | Source |
| ----- | ------- | ------ |
| Since | TinyERP, 2005 | [The Odoo story](https://www.odoo.com/blog/odoo-news-5/the-odoo-story-56) |
| Open source | Community edition under LGPL-3. Full accounting is Enterprise-only, and the UAE reports module is not in Community | [Licences](https://www.odoo.com/documentation/19.0/legal/licenses.html), [editions](https://www.odoo.com/page/editions) |
| E-invoicing | Odoo 19 has a PINT AE module (`l10n_ae_ubl_pint`), but "Peppol settings stay hidden for UAE companies for now". Not an ASP | [UAE localisation](https://www.odoo.com/documentation/19.0/applications/finance/fiscal_localizations/united_arab_emirates.html), [code](https://github.com/odoo/odoo/tree/19.0/addons/l10n_ae_ubl_pint) |
| Arabic | Right-to-left Arabic interface; bilingual GCC-format invoices and receipts | [UAE localisation](https://www.odoo.com/documentation/19.0/applications/finance/fiscal_localizations/united_arab_emirates.html) |
| Hosting | The "Middle East & Southern Asia" region runs in India and Saudi Arabia; backups in France, the Netherlands and Canada. The city is not named | [Privacy](https://www.odoo.com/privacy) |
| Users and currencies | Priced per user (EUR 24.90 Standard, 44.90 Custom a month, billed monthly). AED prices and currency gating: **?** | [Pricing](https://www.odoo.com/pricing) |
| Bank feeds | Enterprise only, through aggregators. UAE banks: **?** | [Bank synchronisation](https://www.odoo.com/documentation/19.0/applications/finance/accounting/bank/bank_synchronization.html) |
| Apps | 120,490 listings in Odoo Apps, counting each version separately. Built-in payment providers include Stripe, Paymob, Adyen and PayPal; no Telr, N-Genius, PayTabs, Ziina, Tabby or Tamara | [Odoo Apps](https://apps.odoo.com/apps/modules/browse), [payment providers](https://www.odoo.com/documentation/19.0/applications/finance/payment_providers.html) |
| Corporate Tax | A Corporate Tax report. Tax groups, QFZP and returns: **?** | [UAE localisation](https://www.odoo.com/documentation/19.0/applications/finance/fiscal_localizations/united_arab_emirates.html) |
| Point of sale | Native, with an offline mode | [Point of Sale](https://www.odoo.com/documentation/19.0/applications/sales/point_of_sale.html) |
| FAF, excise | **?** (not in the UAE docs) | – |

### Wafeq

| Claim | Finding | Source |
| ----- | ------- | ------ |
| Since | Founded in 2019 | [About](https://www.wafeq.com/en-ae/about) |
| E-invoicing | Wafeq is an accredited ASP; e-invoicing is "included in your Wafeq plan". Receiving e-invoices is not on Starter. Choice of ASP: **?** | [ASP](https://www.wafeq.com/en-ae/asp-e-invoicing-uae) |
| Arabic | Bilingual interface and Arabic/English invoices (Wafeq's own pages) | [ASP](https://www.wafeq.com/en-ae/asp-e-invoicing-uae) |
| Hosting | "Moved our data residency and server infrastructure to Dammam, Saudi Arabia" (Oracle region). The privacy policy names Google Cloud | [Press release](https://www.wafeq.com/en-ae/press-releases/wafeq-moves-its-data-base-residency-and-servers-location-to-dammam-saudi-arabia), [privacy](https://www.wafeq.com/en-ae/privacy-policy) |
| Users and currencies | AED 69 / 99 / 249 a month, multi-currency on all plans. Users: the pricing page says unlimited, but a Wafeq blog post says 2 and 5 on the lower plans | [Pricing](https://www.wafeq.com/en-ae/pricing) |
| Bank feeds | One live UAE bank connection | [Wafeq blog](https://www.wafeq.com/en-ae/business-hub/for-business/accounting-cloud-software-in-uae:-revolutionize-your-business-with-wafeq) |
| Apps | 21 integrations; payment ones are Stripe, Comfi and Aura Finance | [Integrations](https://www.wafeq.com/en-ae/integrations) |
| Corporate Tax | Per-account tax treatment and a Taxable Income report. Tax groups, transfer pricing, QFZP: **?** | [Corporate Tax](https://www.wafeq.com/en-ae/tax-and-reporting/corporate-tax-in-uae:-everything-you-need-to-know-compliance-rates-exemptions-and-how-wafeq-simplifies-it-all) |
| Point of sale | No native POS; sales from an external POS are recorded as cash invoices; Foodics integration | [Help](https://www.wafeq.com/en/wafeq-help/invoicing-and-receipts/recording-sales-from-a-point-of-sale-with-simplified-invoices) |
| FAF | Only a screenshot caption on a blog post: **?** Excise: **?** | [Blog](https://www.wafeq.com/en-ae/tax-and-reporting/what-specific-features-must-software-have-to-be-considered-fta-approved-in-the-uae) |

### Fiscenvo, for the same rows

- First public release 10 Dec 2026, version 0.1.0. Not on the FTA register and not an ASP.
- PINT AE is validated against the official Schematron in CI and handed to any ASP through a vendor-neutral
  bridge, or natively to A-Cube and Flick Network, two accredited ASPs with public APIs
  ([E-INVOICING.md](E-INVOICING.md#connecting-an-asp)).
- Live bank feeds need a separately deployed bank bridge ([BANK-CONNECTORS.md](BANK-CONNECTORS.md));
  statement files work without one.
- 19 plugins ([plugins](plugins/)): 17 payment plugins plus Shopify and Amazon.ae. With Stripe built in,
  that makes 17 payment providers (Adyen has two plugins: card terminals and Pay by Link). Zapier and Make apps are also available.
- Corporate Tax: Tax Groups, transfer pricing disclosure and QFZP ([CORPORATE-TAX.md](CORPORATE-TAX.md)).
  Point of sale with offline sales, terminals and printers ([POS.md](POS.md)). VAT and excise FAF and EX200
  ([FAF.md](FAF.md), [EXCISE.md](EXCISE.md)).
- The encryption and session design ([SECURITY-MODEL.md](SECURITY-MODEL.md)) has not had an independent
  audit yet.

### What changed since 9 December

- QuickBooks e-invoicing is now marketed as built in through Fonoa, "subject to launch and plan
  eligibility"; on 9 December it was "coming soon".
- QuickBooks has an Arabic interface in its international product, so the earlier "no Arabic UI" was wrong.
- Zoho Books' register listing (to Nov 2026) has now passed its date.
- Wafeq's own press release puts its servers in Dammam on Oracle Cloud; the earlier note said Google Cloud.
- Odoo: its privacy page names India and Saudi Arabia for the region; Dammam is not confirmed. The PINT AE
  module exists, but Peppol is not enabled for the UAE in the documentation.
- Xero: e-invoicing is included in the plan, not a separate cost.
