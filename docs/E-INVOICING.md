# UAE e-invoicing (PINT AE)

Fiscenvo produces structured e-invoices in the format mandated by the UAE Ministry of Finance:
**Peppol PINT AE 1.0.5** in **UBL 2.1** syntax. It hands them to an Accredited Service Provider (ASP)
for exchange and tax reporting.

> Facts below were checked against primary sources on 9 December 2026. Regulations change, so re-check
> the [MoF e-invoicing page](https://mof.gov.ae/en/about-us/initiatives/einvoicing/) before relying on
> dates or penalties. This document is not tax advice; see the [disclaimer](../README.md#disclaimer).

## The mandate in one table

| Phase | Who | Appoint an ASP by | E-invoicing mandatory from |
| ----- | --- | ----------------- | -------------------------- |
| Pilot / voluntary | Invited taxpayers, volunteers | – | 1 Jul 2026 |
| 1 | Revenue ≥ AED 50 M | 30 Oct 2026 | **1 Jan 2027** |
| 2 | Revenue < AED 50 M | 31 Mar 2027 | **1 Jul 2027** |
| 3 | Government entities | 31 Mar 2027 | 1 Oct 2027 |

Legal basis: Ministerial Decisions 243/2025 and 244/2025 (amended by MD 66/2026 and MD 197/2026),
ASP accreditation under MD 168/2026, penalties under Cabinet Decision 173/2026:
- AED 5,000 per month for not implementing the system;
- AED 100 per invoice that is not issued or transmitted, capped at AED 5,000 per month.

B2C supplies are out of scope until the Minister decides otherwise (see [Sales to consumers](#sales-to-consumers-b2c)).
Transactions within a VAT group are excluded for 24 months from 1 Jan 2027.

## The 5-corner model and where this app sits

```mermaid
flowchart LR
    C1["C1 Supplier<br/><b>Fiscenvo</b>"] -->|PINT AE XML| C2[C2 Supplier's ASP]
    C2 -->|Peppol AS4| C3[C3 Buyer's ASP]
    C3 --> C4[C4 Buyer]
    C2 -->|Tax Data Document| C5[(C5 FTA)]
    C3 -->|Tax Data Document| C5
```

| The app (C1) does | The ASP (C2) does |
| ----------------- | ----------------- |
| Captures every mandatory field, calculates all amounts, assigns the invoice number and the UUID (BTAE-07) | Validates again, looks up the buyer in the Peppol SMP, transmits over AS4 |
| Generates PINT AE UBL 2.1 XML that passes the official Schematron | Reports the Tax Data Document to the FTA |
| Keeps the issued document immutable (snapshots of seller and buyer) | Returns delivery and validation status |

PINT AE has no signature inside the XML; transport security is the ASP's job.

## What is supported

| Scenario | How | PINT AE details |
| -------- | --- | --------------- |
| Standard tax invoice | `kind=invoice`, lines in `S` | `InvoiceTypeCode 380`, 5% only (ibr-190-ae) |
| Zero-rated, exempt, out-of-scope lines | `Z`, `E` (+ exemption code `DL8.46.1`–`.4`), `O` | VAT breakdown per category |
| Invoice that is entirely exempt or out of scope | automatic, printed as *Invoice* / *Credit Note* (no VAT, so not a tax invoice or tax credit note) | `480` (or `81` for credit notes) |
| Domestic reverse charge | `AE` + goods type (`DL8.48.x`, BTAE-09) + GTIN; the document states that the recipient accounts for the VAT (see below) | buyer TRN required, line VAT 0, the statement as IBT-185 |
| Tax credit note | from an issued invoice, with reason `DL8.61.1.A`–`E` or `VD` | `CreditNote` document, `381`/`81`, `BillingReference` |
| Debit note | from an issued invoice, with reason `DL8.61.1.B`, `C` or `E` (see below) | `Invoice` document, `380`/`480`, `BillingReference` |
| Foreign currency | currency + exchange rate (≤ 6 decimals) | `TaxCurrencyCode AED`, `TaxExchangeRate`, VAT total in AED, BTAE-20 total in AED |
| Exports to buyers not on Peppol | transaction flag 8 | predefined endpoint `9900000099`, delivery address |
| Deemed supply | transaction flag 2 | predefined endpoint `9900000097` |
| Free trade zone | transaction flag 1 | beneficiary id (BTAE-01) = buyer TRN |
| Summary / continuous supply / e-commerce | flags 4, 5, 7 | invoicing period required for summary invoices |
| Goods vs services | item type `G`/`S`/`B` (BTAE-13) | HS code required for goods (checked on issue; not on a consumer's simplified invoice) |
| Line discounts | `discount_percent` | line `AllowanceCharge` reason 95 |
| Seller not VAT registered | `vat_registered=false` | TIN as `PartyTaxScheme` (IBT-032), `480` documents |
| Sale to a consumer (B2C) | customer kind `individual` without TRN, TIN or Peppol endpoint | not an e-invoice: a simplified tax invoice, see below |

**Not yet supported:** margin scheme (`N`), disclosed agent billing (principal ID), self-billing
(`389`/`261`), document-level allowances and charges, attachments, and the Tax Data Document itself
(the ASP produces it). The pre-issue check rejects these flags with a clear message, so no invalid
document is produced.

## Sales to consumers (B2C)

E-invoicing covers business and government buyers only. A VAT-registered supplier still issues a tax
invoice for every taxable supply (Federal Decree-Law 8/2017, Art. 65(1)); when the recipient is not a
Registrant it may be a **simplified tax invoice** (Executive Regulation, Cabinet Decision 52/2017 as
amended, Art. 59(5)(a)), which carries the words "Tax Invoice", the supplier's name, address and TRN,
the date of issue, a description and the total with the VAT in AED (Art. 59(2)). Art. 59(16) rules
simplified invoices out only for documents issued as e-invoices. Checked against the Ministry of
Finance's consolidated text of the Executive Regulation on 11 December 2026.

A customer is a **consumer** when its kind is `individual` and it has no TRN, TIN or Peppol endpoint
(the customer form says so). An individual with a TRN (a sole trader registered for VAT) is a business
buyer and gets an e-invoice as before; a business or government buyer without a TIN is still refused.
Invoices and credit notes to a consumer (not deemed supplies):

- skip the PINT AE buyer rules (endpoint, legal ID, legal name, free zone beneficiary, IBAN for credit
  transfers), the seller's Peppol endpoint (TIN) and the HS code of goods lines (ibr-184/186-ae; Art. 59(2)
  asks only for a description). The VAT rules stay: the seller's TRN on a VAT
  document, VAT registration for taxed lines, and never the reverse charge (it needs the buyer's TRN;
  Art. 59(5) excludes simplified invoices for it);
- are numbered in the same series as other invoices (sales at the [point of sale](POS.md) in the POS series)
  and counted in the VAT return;
- are never sent to the ASP, have no XML (`409 not_einvoice`) and are left out of the return's
  "not sent as e-invoices" check;
- print as **Simplified Tax Invoice** / فاتورة ضريبية مبسطة (a credit note keeps its *Tax Credit Note*
  title), still with every particular of a full tax invoice.

The status is frozen when the document is issued (`b2c` in the API): editing the customer later does
not change an issued document, and a credit note takes the status of the invoice it corrects. That
invoice must be an issued invoice of the same customer (`422 credit_note.original_invoice_id: invalid`
otherwise); a credit-note reference on an ordinary invoice is ignored. A simplified tax invoice is due on the date of supply (Art. 59(13)(a)),
not within the 14 days of a full one.

## Reverse charge statement

A tax invoice for a supply on which the recipient accounts for the tax must carry "a statement that
the Recipient is required to account for Tax, and a reference to the relevant provision of the
Decree-Law" (Executive Regulation, Cabinet Decision 52/2017 as amended, Art. 59(1)(l); checked against
the Ministry of Finance's consolidated text of October 2026 on 11 December 2026). Every invoice and
credit note with reverse-charge (`AE`) lines prints, in English and Arabic, on the PDF and on screen:

> Reverse charge: the recipient is required to account for the VAT on this supply (Article 48(8) of
> Federal Decree-Law No. 8 of 2017).

The clause comes from the line's goods type (BTAE-09): `DL8.48.3.x` (oil, gas and hydrocarbons) is
Art. 48(3), `DL8.48.8.x` (gold and diamonds, electronic devices, metal scrap, named by Cabinet decision
under Art. 48(8)) is Art. 48(8); a document with both prints both. PINT AE has no document-level note
for it, but each line has IBT-185, "a textual statement of the reason ... why no VAT is being charged"
(`Item/ClassifiedTaxCategory/TaxExemptionReason`): the XML puts the English statement there on every
reverse-charge line, which the official Schematron accepts.

## Debit notes

When the tax on an issued invoice goes up (the price rises, the tax treatment changes, or too little tax
was charged: Art. 61(1)(b), (c) and (e) of Federal Decree-Law 8/2017), the supplier issues **a new tax
invoice for the additional amount** and pays the extra tax in the period in which the increase was
identified (Art. 62(1)). The law has no "tax debit note" (only the tax credit note of Art. 62(2) and
Executive Regulation Art. 60), and PINT AE 1.0.5 has none either: its code lists allow `380`/`480` for
invoices and `381`/`81` for credit notes only (Schematron rule `ibr-cl-01`; UN/CEFACT `383` is
rejected). The FTA's Requirements Document for Tax Accounting Software still asks for "credit/debit
notes", so Fiscenvo's debit note is exactly that additional tax invoice:

- **Invoice → Debit note** starts a draft from an issued invoice with its customer, currency, rate and
  lines; the user keeps only the increase and gives the reason (and an explanation);
- it is an invoice (`kind: "invoice"`, the invoice number series, `380`, or `480` when nothing is
  taxed) that references the original in `BillingReference` (IBG-03, allowed on invoices), and an
  e-invoice exactly when the original was;
- it prints as **Tax Invoice · Debit Note** / فاتورة ضريبية · إشعار مدين (the words "Tax Invoice" stay,
  Executive Regulation Art. 59(1)(a)), with the original invoice and the reason, *Simplified Tax
  Invoice · Debit Note* for a consumer and *Debit Note* / إشعار مدين when it carries no VAT;
- its tax date is its own issue date (`supply_date` is dropped), so it lands in the return of the
  period it is issued in, in the same boxes as any sale; it is a receivable of its own in the ledger
  (`AR`) and a positive line in the FAF supply listing;
- it can only reference an issued invoice of the same customer (`422
  debit_note.original_invoice_id: invalid`).

A **supplier debit note** is recorded as a purchase marked *Debit note* (the document picker of the
purchase form), with the supplier invoice it raises; it counts like any purchase. A received PINT AE
invoice that references an earlier invoice is recognised as one when it is converted.

## Validation

Every draft is validated on save. Before a number is assigned, `pint_ae::check` re-validates the
document against the UAE rules (seller TIN/TRN, buyer identifiers, reverse charge buyer TRN, IBAN for
credit transfers, and so on; for a consumer only the VAT rules above) and returns field-level errors
that the editor highlights.

Run the official artefacts against generated samples of every scenario:

```bash
./scripts/validate-pint-ae.sh
# ok    credit-note.xml
# ok    debit-note.xml
# ok    export-invoice.xml
# ok    foreign-currency-invoice.xml
# ok    out-of-scope-invoice.xml
# ok    reverse-charge-invoice.xml
# ok    standard-invoice.xml
```

The script downloads and caches the OASIS UBL 2.1 XSD, the OpenPeppol PINT AE 1.0.5 Schematron
(`PINT-UBL-validation-preprocessed`, `PINT-jurisdiction-aligned-rules`) and Saxon-HE. It fails on any
XSD error or any fatal assertion. CI runs it on every push.

## Connecting an ASP

Configure in **Settings → E-invoicing** (owner/admin). Credentials are encrypted with the company key.

| Provider | Use |
| -------- | --- |
| `none` | Default. XML can still be downloaded and uploaded manually to any ASP portal. |
| `sandbox` | Built-in simulator: marks documents as accepted without transmitting anything. For demos and training. |
| `http` | Generic bridge protocol below. Implement it in a thin adapter in front of your ASP's API, or ask the ASP to support it. |

### Bridge protocol (`http` provider)

All requests use `Authorization: Bearer <api key>` and must go to a public `https` endpoint.
Redirects are not followed.

**Submit** `POST {endpoint}/documents`

```http
Content-Type: application/xml
Idempotency-Key: <BTAE-07 UUID of the document>

<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2">…</Invoice>
```

**Status** `GET {endpoint}/documents/{id}`

Both return JSON:

```json
{ "id": "asp-reference", "status": "submitted | accepted | delivered | rejected | failed", "message": "optional detail" }
```

- `2xx` with a JSON object carrying `id` → state from `status` (`delivered` is shown as accepted).
- `4xx` → the document is marked *rejected* and `message` is shown to the user.
- Anything else (`5xx`, a redirect, a `2xx` that is not JSON or has no `id`) or network errors → nothing
  changes; the user sees the error (`424 asp_error`) and can retry. The `Idempotency-Key` makes retries safe.
  A document recorded as submitted without a reference (older versions) can be submitted again.

Native adapters for specific ASPs are welcome as contributions: implement them in
[`backend/src/asp.rs`](../backend/src/asp.rs).

## Field mapping (selection)

| App field | PINT AE term | UBL |
| --------- | ------------ | --- |
| Company TIN (first 10 digits of TRN) | IBT-034 seller electronic address, scheme `0235` | `AccountingSupplierParty/Party/EndpointID` |
| Company TRN | IBT-031 | `PartyTaxScheme/CompanyID` (`VAT`) |
| Legal ID + type + authority | IBT-030, BTAE-15, BTAE-12 | `PartyLegalEntity/CompanyID/@schemeAgencyID`, `@schemeAgencyName` |
| Emirate / region | IBT-039 / IBT-054 | `PostalAddress/CountrySubentity` (AUH, DXB, SHJ, AJM, UAQ, RAK, FUJ) |
| Transaction flags | BTAE-02 | `ProfileExecutionID` (8 × `0/1`) |
| Document UUID | BTAE-07 | `UUID` |
| Credit note reason | BTAE-03 | `DiscrepancyResponse/ResponseCode` |
| Exchange rate | BTAE-04 | `TaxExchangeRate/CalculationRate` |
| Line VAT in AED | BTAE-08 | `ItemPriceExtension/TaxTotal/TaxAmount` |
| Line total incl. VAT in AED | BTAE-10 | `ItemPriceExtension/Amount` |
| Item type | BTAE-13 | `CommodityClassification/CommodityCode` |
| HS code | IBT-158 | `ItemClassificationCode[@listID='HS']` |
| Reverse-charge goods type | BTAE-09 | `CommodityClassification/NatureCode` |

## Records

Issued documents are never edited or deleted. Corrections are made by credit note (or, for an
increase, by debit note), as Article 6 of
MD 243/2025 requires. Retention follows the Tax Procedures Law (Executive Regulation Art. 71(1); at
least 5 years after the tax period), and records related to real estate are kept 15 years after the end
of the tax period they relate to (Art. 71(2), checked against the Ministry of Finance's consolidated
text of October 2026).
Plan your backups accordingly.
