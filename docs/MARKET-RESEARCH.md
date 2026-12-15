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

Updated on 15 December 2026 for version 1.0.1-beta.

- Source published on 10 Dec 2026; the first build, `v0.1.0-beta.1`, tagged on 12 Dec 2026; the current version,
  `1.0.1-beta`, is still a beta (a pre-release, [RELEASES.md](RELEASES.md)). Not on the FTA register and not an
  ASP (both checked on 15 Dec 2026, below). The FTA's test data, which certification asks for, was requested on
  15 Dec 2026 and has not been received ([FTA answer pack](fta/checklist.md#gaps), gap 14).
- PINT AE is validated against the official Schematron in CI and handed to any ASP through a vendor-neutral
  bridge, or natively to A-Cube and Flick Network, two accredited ASPs with public APIs
  ([E-INVOICING.md](E-INVOICING.md#connecting-an-asp)); their status webhooks are applied at once if the owner
  allows it.
- VAT 201: no automatic filing, as there is no public EmaraTax filing API. The return is typed in, or EmaraTax's
  offline template is filled from the approved return; one filled this way was uploaded into EmaraTax on 15 Dec
  2026 and every box was read as filled ([TAX-FILING.md](TAX-FILING.md#emaratax-offline-template)).
- Live bank feeds, payments sent to the bank, the WPS file sent to the bank, direct debits and virtual accounts
  all need a separately deployed bank bridge whose provider adapters are distributed under their own terms
  ([BANK-CONNECTORS.md](BANK-CONNECTORS.md)); statement files and payment files work without one.
- 20 plugins ([plugins](plugins/)): 17 payment plugins plus Shopify, Amazon.ae and WooCommerce. With Stripe built in,
  that makes 17 payment providers (Adyen has two plugins: card terminals and Pay by Link). Zapier and Make apps are also available.
- Corporate Tax: Tax Groups, transfer pricing disclosure, QFZP, the R&D tax credit and voluntary disclosures, also
  of a Tax Group's return ([CORPORATE-TAX.md](CORPORATE-TAX.md)). Point of sale with offline sales, terminals and
  printers ([POS.md](POS.md)). VAT and excise FAF and EX200 ([FAF.md](FAF.md), [EXCISE.md](EXCISE.md)).
- Not done: EmaraTax's voluntary disclosure template (no blank one to check against); goAML report files (no
  public schema); UAE PASS long-term validation and hash signing ([FILES.md](FILES.md)); device-bound sessions
  are tested with simulated requests only ([SECURITY-MODEL.md](SECURITY-MODEL.md)).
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

## Re-check of 12 December 2026

Sales orders, inventory depth, time and attendance, HR and recruitment, documents, custom fields and
automation, and supplier portals and payment files, checked against official pages only. The README table
uses these cells. In the tables below CE is Odoo Community and EE is Odoo Enterprise.

|  | Zoho Books | QuickBooks | Xero | Odoo | Wafeq |
| --- | :---: | :---: | :---: | :---: | :---: |
| Sales orders, delivery notes, deposits | SO Professional+; challans all plans¹ | SO Plus+; packing slips; deposit workaround | Quotes, packing slip, prepayments; no SO | CE: Sales + Inventory apps | No SO; delivery notes Plus+ |
| Batches/expiry, serials, bins, landed costs | Batch/serial/bins Elite+; landed cost Professional+² | Basic FIFO, Plus+; lots/serials –³ | Basic tracked items; apps only | CE: Inventory app, all four | Basic, Premium+; no lots/serials/bins |
| Time and attendance → payroll | Separate app Zoho Payroll (Premium) or People | Timesheets only; no UAE payroll | Projects time add-on; payroll apps | Attendances, Time Off CE; Payroll EE | Payroll Premium+; no attendance/leave |
| HR records with expiring documents, recruitment | Separate apps Zoho Payroll/People, Recruit | Basic employee profile only | Apps only | CE: Employees + Recruitment apps | Basic employee records only |
| Document management, e-signature, requests | Folders; Zoho Sign Premium+ | E-sign Plus+; requests accountant-only | Folders; e-sign, requests accountant-only | EE: Documents + Sign apps | Attachments only |
| Custom fields, no-code automation | Fields Standard+; workflows Professional+ | Fields Essentials+; workflows Advanced only | – | Rules CE (dev mode); Studio EE | Fields Plus+; approvals Premium+; no rules |
| Supplier portal, supplier payment files | Portal Premium+; batch file BillPay add-on⁴ | Portal ?; Bill Pay US only | No portal; generic CSV batch file | PO portal CE; ISO 20022 EE | No portal; bank payouts, no files |

¹ Partial deliveries (packages/shipments) come from the Zoho Inventory add-on, which "must have a paid Zoho
Inventory organization". Retainer invoices (Professional+) cover advances.<br>
² Zoho's pricing page sells Elite as "bundled with full-fledged inventory management", but its help says the
Inventory add-ons need a paid Zoho Inventory organisation. Treat Elite+ as a lower bound.<br>
³ QuickBooks' inventory articles for QBO do not mention lots, serials, expiry, bins or landed cost. The only
official serial/lot article is for QuickBooks Desktop Enterprise. So "–" rests on omission.<br>
⁴ BillPay add-on (AED 120 / 159 a month) exports a batch file for the bank portal; the formats are not listed,
so ISO 20022 pain.001: **?**

### Per vendor: claim | finding | source

#### Zoho Books

| Claim | Finding | Source |
| --- | --- | --- |
| Plan gating (rows 1, 2, 5, 6, 7) | "Sales orders", "Retainer invoicing", "Apply landed costs to purchases": Professional+. "Delivery Challans": all plans. "Batch tracking", "Track serial numbers": Elite, Ultimate. "Track bin locations": Elite 2,000, Ultimate 5,000 bins per warehouse. "Vendor portal", "Zoho Sign", "Custom functions": Premium+. "Custom fields": Standard+. "Workflow rules": Professional 10, Premium+ 200. "Custom approval workflows": Premium+. "Document management": all plans. Re-checked by me today. | https://www.zoho.com/ae/books/pricing/pricing-comparison.html |
| Partial deliveries | Packages and shipments come from the "Zoho Inventory add-on"; "You must have a paid Zoho Inventory organization to enable Zoho Inventory add-ons". "You can create multiple packages for a single sales order." | https://www.zoho.com/ae/books/help/items/advanced-inventory.html, https://www.zoho.com/inventory/help/sales-orders/packages.html |
| Batch expiry | Batch tracking with "details like expiry dates" | https://www.zoho.com/ae/books/accounting-software/inventory-accounting/ |
| Customer advances | Retainer invoices for "advance payment", held as a liability; excess payments kept as credit | https://www.zoho.com/ae/books/help/retainer-invoice/, https://www.zoho.com/ae/books/help/payments-received/basic-functions.html |
| Time and attendance | Books has project timesheets (Professional+). Zoho Payroll UAE (a separate product): "Employee check-in and check-out", "Defining working hours", "Overtime calculation" on its Premium plan only; "WPS - SIF download" included | https://www.zoho.com/en-ae/payroll/pricing-comparison/ |
| People ↔ Payroll | Zoho People can sync payable days and overtime to Payroll, but "You cannot integrate Zoho Payroll with Zoho People if the Leave and Attendance module is enabled" | https://www.zoho.com/en-ae/payroll/help/employer/integrations/integrations-people.html |
| HR documents, recruitment | Zoho Payroll UAE: "Personal documents with expiry notification" on all plans. Recruitment is Zoho People + Zoho Recruit (job boards) | https://www.zoho.com/en-ae/payroll/pricing-comparison/, https://www.zoho.com/people/ats-recruitment-software.html |
| Documents module | Folders, folder permissions, autoscan. Versions, share links and document requests are not mentioned | https://www.zoho.com/ae/books/help/documents/documents.html |
| E-signature | Zoho Sign integration, "Available Plans Premium Elite Ultimate"; sign invoices and quotes | https://www.zoho.com/ae/books/help/integrations/sign-integration.html |
| Automation | Workflow rules plus Deluge custom functions linked to workflow rules | https://www.zoho.com/ae/books/help/settings/automation/workflow-actions/custom-functions.html |
| Vendor portal | Vendors "Upload transaction documents which you can verify and convert to bills" and track payments | https://www.zoho.com/ae/books/help/vendor-portal/ |
| Supplier payment files | BillPay add-on, "Vendor batch payments", AED 120 / 159 a month; batch is exported and "upload[ed] into your bank portal". The file formats are not listed: pain.001 **?** | https://www.zoho.com/ae/books/pricing/, https://www.zoho.com/ae/books/help/billpay-addon/batch-payments.html |

#### QuickBooks Online

| Claim | Finding | Source |
| --- | --- | --- |
| Plan gating (UAE) | "Sales orders", "Purchase orders", "Inventory", "Contract upload and e-signature": Plus and Advanced. "Custom fields": Essentials 4, Plus 4, Advanced 12. "Workflow automation": Advanced only. "Enter time": all plans. Payroll not listed. Re-checked by me today. | https://quickbooks.intuit.com/ae/pricing/ |
| Sales orders | "You can create sales orders manually if you have QuickBooks Online Plus or QuickBooks Online Advanced"; one order can link to several invoices | https://quickbooks.intuit.com/learn-support/en-global/help-article/sales-orders/create-manage-sales-orders/L1K2AQ1Lx_ROW_en |
| Delivery notes | One non-editable packing slip per invoice | https://quickbooks.intuit.com/learn-support/en-global/help-article/manage-customers/create-print-packing-slip/L6t0iNK2k_ROW_en |
| Deposits | Workaround: liability account plus a "retainer item" deducted on the final invoice | https://quickbooks.intuit.com/learn-support/en-global/help-article/service-items/record-retainer-deposit/L6B5RsY6l_ROW_en |
| Inventory | "Inventory features are available only for QuickBooks Online Plus and Advanced", FIFO. No lots, serials, expiry, bins or landed cost. UAE FAQ: "separate QBO subscription per location" | https://quickbooks.intuit.com/learn-support/en-global/help-article/stock-management/set-track-inventory-quickbooks-online/L22FZLBGN_ROW_en, https://quickbooks.intuit.com/ae/inventory-management/ |
| Payroll | "the QuickBooks Online International version doesn't have a payroll functionality inbuilt" | https://quickbooks.intuit.com/learn-support/en-global/help-article/journal-entries/recording-payroll-transactions-manually/L3yNUtHNu_ROW_en |
| Time | Manual timesheets with clock in and out; no schedules, leave or overtime. QuickBooks Time is not offered for the Global edition (community answer confirmed by a moderator) | https://quickbooks.intuit.com/learn-support/en-global/help-article/time-tracking/enter-single-time-activity-timesheet/L4TgOVQju_ROW_en, https://quickbooks.intuit.com/learn-support/global/manage-your-account/qb-time-is-not-sync-with-out-qbonline-please-help-us-on-this/00/1316321 |
| HR | Employee profile: personal info, employment details, emergency contact, one government ID field. No documents, expiry or recruitment | https://quickbooks.intuit.com/learn-support/en-global/help-article/worker-profile/manage-employees-quickbooks-without-payroll/L7uQajLwW_ROW_en |
| Documents | E-signature on proposals (Plus+); "An accountant can create a client request to request documents"; only accountants create folders | https://quickbooks.intuit.com/learn-support/en-global/help-article/client-relationships/create-send-proposals/L6nlEXigC_ROW_en, https://quickbooks.intuit.com/learn-support/en-global/help-article/bookkeeping-processes/using-shared-documents-quickbooks-online/L2VkU6hGi_ROW_en |
| Workflows | Advanced only, "60+ workflow automation templates" | https://quickbooks.intuit.com/learn-support/en-global/help-article/feature-preferences/use-workflows-quickbooks-online-advanced-send/L6uaB8H5G_ROW_en |
| Supplier payments | Bill Pay: "Not available in U.S. territories or outside the U.S." Supplier portal and bank payment files: none found either way (**?**) | https://quickbooks.intuit.com/learn-support/en-us/help-article/pay-bills/pay-payable-network-members-quickbooks-bill-pay/L323IjtnI_US_en_US, https://quickbooks.intuit.com/ae/accounts-payable/ |

#### Xero

| Claim | Finding | Source |
| --- | --- | --- |
| Sales orders | Not on the UAE feature list (quotes and purchase orders only). Sales orders are in Xero Inventory Plus, "only available in the United States" | https://www.xero.com/ae/accounting-software/all-features/, https://www.xero.com/us/accounting-software/manage-inventory/inventory-plus/ |
| Delivery notes | Basic packing slip ("also sometimes called a delivery note") printed from an approved invoice; no partial deliveries | https://central.xero.com/0/article/Print-a-packing-slip |
| Deposits | Prepayments, base currency only | https://central.xero.com/0/article/Record-a-prepayment |
| Inventory | "Manage up to 4,000 finished items"; lots, serials, expiry, bins, landed costs not mentioned; points to App Store apps | https://www.xero.com/ae/accounting-software/manage-inventory/ |
| Payroll, time | Payroll needs "a third-party payroll app". Projects has a timer, an add-on from USD 7 a month (not on Lite). No clock in/out, schedules or overtime | https://www.xero.com/ae/accounting-software/payroll/, https://www.xero.com/ae/accounting-software/track-projects/, https://www.xero.com/ae/pricing-plans/ |
| HR | "Xero integrates with specialist payroll apps that provide a wide range of payroll and HR functions"; nothing native | https://central.xero.com/0/article/Options-to-manage-your-payroll-with-Xero |
| Documents | File library with Inbox, Archive and your own folders; no versions or share links mentioned. Xero Ask (document requests) and e-signature are Partner Hub / Xero HQ tools for accountants | https://central.xero.com/0/article/Manage-your-file-library, https://www.xero.com/ae/accountants-bookkeepers/partner-hub/, https://central.xero.com/0/article/Set-up-document-packs-for-your-practice-in-Xero-HQ-AU |
| Custom fields, automation | Custom fields idea "Not in pipeline"; Xero, 21 Nov 2025: "not on our current development roadmap". Only fixed automations (reminders, repeating invoices, bank rules) | https://productideas.xero.com/forums/967115-invoices-quotes/suggestions/44960422-contacts-custom-fields-on-invoices-and-contacts, https://www.xero.com/ae/accounting-software/all-features/ |
| Supplier payments | Global edition: "Xero will create an export file using a generic file format which you can edit"; base currency only. Bank-specific formats only in NZ (and BACS in the UK). No ISO 20022. No supplier portal in the UAE feature list | https://central.xero.com/0/article/Pay-multiple-bills-GL, https://central.xero.com/0/article/Pay-multiple-bills-UK |

#### Odoo (19.0)

| Claim | Finding | Source |
| --- | --- | --- |
| Editions | Sales, Inventory, Purchase, Employees, Recruitment, Time Off: both editions. Accounting, Payroll, Documents, Sign, Planning, Studio: Enterprise only | https://www.odoo.com/page/editions |
| Down payments, backorders | Down payments in the Sales app; operation type "Create Backorder" (Ask / Always / Never) | https://www.odoo.com/documentation/19.0/applications/sales/sales/invoicing/down_payment.html, https://www.odoo.com/documentation/19.0/applications/inventory_and_mrp/inventory/warehouses_storage/inventory_management/operation_type.html |
| Lots, expiry, serials | Expiration dates after enabling lots and serials; `product_expiry` is LGPL (Community) | https://www.odoo.com/documentation/19.0/applications/inventory_and_mrp/inventory/product_management/product_tracking/expiration_dates.html |
| Bins | Storage locations and putaway rules | https://www.odoo.com/documentation/19.0/applications/inventory_and_mrp/inventory/shipping_receiving/daily_operations/putaway.html |
| Landed costs | Inventory settings; `stock_landed_costs` is LGPL in Community | https://www.odoo.com/documentation/19.0/applications/inventory_and_mrp/inventory/inventory_valuation/landed_costs.html, https://raw.githubusercontent.com/odoo/odoo/19.0/addons/stock_landed_costs/__manifest__.py |
| Attendance | Attendances app "functions as a time clock", kiosk mode, "Extra Hours"; `hr_attendance` is LGPL in Community | https://www.odoo.com/documentation/19.0/applications/hr/attendances.html |
| UAE payroll | Payroll (Enterprise) takes work entries from Attendances, Planning or Timesheets; UAE localisation has WPS, end of service and an overtime allowance | https://www.odoo.com/documentation/19.0/applications/hr/payroll.html, https://www.odoo.com/documentation/19.0/applications/hr/payroll/payroll_localizations/united_arab_emirates.html |
| HR documents, recruitment | Employee form: visa and work permit numbers with "Expires on" fields; Recruitment app with applicant stages | https://www.odoo.com/documentation/19.0/applications/hr/employees/new_employee.html, https://www.odoo.com/documentation/19.0/applications/hr/recruitment.html |
| Documents, Sign | Folders, "Manage versions", share links, "Requesting files"; Sign for e-signature (both Enterprise) | https://www.odoo.com/documentation/19.0/applications/productivity/documents.html, https://www.odoo.com/documentation/19.0/applications/productivity/sign.html |
| Automation | Automation rules via Studio "or activate developer mode"; `base_automation` is LGPL in Community. Custom fields without Studio: code only, no docs page | https://www.odoo.com/documentation/19.0/applications/studio/automated_actions.html |
| Vendor portal | Vendors as portal users see RFQs and POs ("Our Orders"); no bill upload found | https://www.odoo.com/documentation/19.0/applications/inventory_and_mrp/purchase/advanced/edi.html |
| Payment files | Batch payments in one electronic file; ISO 20022 "supports any currency worldwide", default "PAIN.001.001.09". In Accounting (Enterprise) | https://www.odoo.com/documentation/19.0/applications/finance/accounting/payments/batch.html, https://www.odoo.com/documentation/19.0/applications/finance/accounting/payments/sepa_payments.html |

#### Wafeq

| Claim | Finding | Source |
| --- | --- | --- |
| Plans | Starter AED 69, Plus 99, Premium 249, Enterprise on request; feature lists from the pricing page. No sales orders, document management, e-signature or vendor portal in the list; "Accounts payable automation" Enterprise | https://www.wafeq.com/en-ae/pricing |
| Delivery notes | Made from quotes or invoices; they "do not currently affect the quantity of inventory items"; nothing on partial deliveries | https://www.wafeq.com/en/wafeq-help/items-and-inventory/using-delivery-notes |
| Advances | "Invoice Payment / Advance" creates a linked credit note | https://help.wafeq.com/hc/en-ae/articles/21799124075548-How-to-record-a-customer-advance-payment |
| Inventory | "Inventory tracking and multiple warehouses are included in the Premium and Enterprise plans"; no lots, expiry or bins. "Wafeq doesn't track a serial number for each unit". Landed cost only by manual value adjustment | https://www.wafeq.com/en-ae/features/inventory, https://help.wafeq.com/hc/en-ae/articles/27097284945436-Custom-Fields, https://help.wafeq.com/hc/en-ae/articles/20727798355228-Wafeq-Inventory-Full-Setup-and-Workflow |
| Payroll, attendance | UAE payroll with WPS SIF, GPSSA and end of service; overtime entered by hand; no attendance or leave. HR and attendance via the PalmHR integration | https://help.wafeq.com/hc/en-ae/articles/19497199800476-Wafeq-Payroll-Cycle-A-Complete-Guide, https://help.wafeq.com/hc/en-ae/articles/22792349683356-Wafeq-PalmHR-Integration |
| HR records | Name, email, linked user, date hired, country, city, address. No documents, expiry or recruitment | https://help.wafeq.com/hc/en-ae/articles/27070879469980-Employee-Management-in-Wafeq |
| Custom fields, approvals | "Plus includes 1 custom field, Premium includes 10 and Enterprise has no limit"; "Approval workflows are included in the Premium and Enterprise plans"; no automation rules | https://www.wafeq.com/en-ae/features/customization, https://www.wafeq.com/en-ae/features/approval-workflows |
| Supplier payments | Payout automation from bills with maker/checker/authoriser roles through connected banks (Wio, HSBC, Al Rajhi, SAB); no bank file formats mentioned | https://www.wafeq.com/en-ae/payout-automation, https://help.wafeq.com/hc/en-ae/articles/22556845249436-Wio-integration |

### Re-check of existing cells

#### FTA tax accounting software register: no change

Register: https://tax.gov.ae/en/tax.support/tax.accounting.software.vendors/accredited.tax.accounting.software.vendors.aspx
— 46 entries on 4 pages, header "Page last updated: Tuesday, November 17, 2026". I read all four pages.

| Vendor | Entry | Valid till | Status on 12 Dec 2026 |
| --- | --- | --- | --- |
| Zoho Books | Zoho Corporation Pte. Ltd., Zoho Books, release_Oct_14 | Nov 2026 | Expired |
| QuickBooks | not listed | – | – |
| Xero | Xero, Xero, 2026 | Mar 2027 | Valid |
| Odoo | Odoo Middle East DMCC, Odoo, 17 | Jun 2025 | Expired |
| Wafeq | Wafeq FZ-LLC, Wafeq, 26 | Aug 2026 | Expired |

The README row stays as it is.

#### Apps and integrations: one change

| Vendor | README now | Finding | Source | Change |
| --- | --- | --- | --- | --- |
| Zoho Books | 2,000+ (all of Zoho) | Marketplace JSON `"totalExtensions":175` for product=books; "over 2000" is all Zoho products | https://marketplace.zoho.com/getdata?startFrom=0&limit=15&product=books&plan=All&price=All&rating=0&categoryId=-1&pageaction=viewall&deployment=0, https://www.zoho.com/marketplace/faq.html | **175 (2,000+ across Zoho)** |
| QuickBooks | 750+ | "750+" supported apps | https://quickbooks.intuit.com/ae/accounting-software/ | none |
| Xero | 1,000+ | "Integrate with 1000+ apps" | https://www.xero.com/ae/ | none |
| Odoo | 120k+ listings | "121039 Apps found" (each version counted separately) | https://apps.odoo.com/apps/modules/browse | none (120k+ still true) |
| Wafeq | 21 | Category filters total 21 (AI 5, analytics 2, banking 5, HR 2, inventory 4, payments 3) | https://www.wafeq.com/en-ae/integrations | none |

### Uncertainties

- Zoho: whether batches, serials and bins on Elite also need a paid Zoho Inventory organisation (pricing page and help disagree). BillPay export formats (pain.001) not listed.
- QuickBooks: supplier portal not documented either way. "–" for lots and serials rests on omission. The QuickBooks Time and non-US bill payment answers come from community threads (2023–2024), not help articles.
- Xero: assumes the UAE uses the Global (-GL) help articles. The custom-fields source is Xero's ideas forum. Xero Central pages need JavaScript.
- Odoo: Enterprise-only status of `account_sepa`, `account_batch_payment` and UAE payroll is inferred from the editions page plus absence from the Community repository. Whether UAE banks accept the generic ISO 20022 file was not checked.
- Wafeq: which plan the Wio "Prepare Payments" flow needs. Help-centre pages return 403 to plain fetches and were read through the help centre's public API.

## Re-check of 15 December 2026

Only the two registers were checked again, on 15 December 2026, by reading every page. Nothing else in the sections
above was re-checked; vendor prices and features are as of 11 and 12 December.

### FTA tax accounting software register

[Register](https://tax.gov.ae/en/tax.support/tax.accounting.software.vendors/accredited.tax.accounting.software.vendors.aspx):
"46 Items found" on 4 pages, header "Page last updated: Tuesday, November 17, 2026", so no change since the
12 December check. "Valid till" as the register shows it; a month before December 2026 has passed.

| Vendor | Entry (company, software, version) | Valid till |
| --- | --- | --- |
| Zoho Books | Zoho Corporation Pte.Ltd., Zoho Books, release_Oct_14 | Nov 2026 (passed) |
| QuickBooks | not listed | – |
| Xero | Xero, Xero, 2026 | Mar 2027 |
| Odoo | Odoo Middle East DMCC, Odoo, 17 | Jun 2025 (passed) |
| Wafeq | Wafeq FZ-LLC, Wafeq, 26 | Aug 2026 (passed) |
| TallyPrime | Tally Software Solutions FZCO, TallyPrime, 6.2; and Tally Solutions Private Limited, TallyPrime, 4.0 | Nov 2026 (passed); Aug 2025 (passed) |
| Daftra | IZAM L.L.C-FZ, Daftra, 1 | May 2027 |
| Naqood | Naqood LLC, Naqood - Free Accounting Software, 1.72 | Feb 2027 |
| Fiscenvo | not listed | – |

Change from the table at the top: TallyPrime 6.2's date (Nov 2026) has now passed too, as Zoho Books' has.

### MoF ASP list

[List](https://mof.gov.ae/en/about-us/initiatives/einvoicing/einvoicing-accredited-service-providers-asps/): 91
providers, numbered 1 to 91; the list has no date of its own (the site footer says "Last updated on 14/12/2026").

- Listed, with their accreditation numbers: Zoho Software Trading LLC (121988), Casim L.L.C-FZ (178533), Fonoa Gulf
  Technology Services LLC (149104), Wafeq FZ-LLC (129932), Tally Software Solutions FZCO (162503), Tax Star L.L.C-FZ
  (175257), Platform ACube Technologies LLC (A-Cube) (188961), Flick Network L.L.C (138271).
- Not listed: Intuit or QuickBooks, Xero, Odoo, Daftra (nor IZAM), Naqood, Fiscenvo.
- The list does not say which software vendor an ASP works with: Casim for Xero and Fonoa for QuickBooks come from
  those vendors' own pages (11 December, above), not from the list.

Unverified on 15 December: the Arabic pages of both registers.
