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
| **TallyPrime** | 2,340 / 7,020 one-time + renewal | VAT reports | *unverified* | Listed (to Nov 2026) | **Is an ASP** | Desktop; hosted remote desktop | Weak mobile and cloud |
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
- **Desktop-era tools** (Tally, Sage 50) have no real mobile experience.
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
