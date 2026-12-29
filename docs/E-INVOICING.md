# UAE e-invoicing (PINT AE)

Fiscenvo produces structured e-invoices in the format mandated by the UAE Ministry of Finance:
**Peppol PINT AE 1.0.5** in **UBL 2.1** syntax, or the previous release, 1.0.4, for a company whose provider still
validates it ([PINT AE versions](#pint-ae-versions)). It hands them to an Accredited Service Provider (ASP)
for exchange and tax reporting.

> For the current rules and the list of accredited providers, check
> the [MoF e-invoicing page](https://mof.gov.ae/en/about-us/initiatives/einvoicing/) before relying on
> dates or penalties. This document is not tax advice; see the [disclaimer](DISCLAIMER.md).

## The mandate in one table

| Phase | Who | Appoint an ASP by | E-invoicing mandatory from |
| ----- | --- | ----------------- | -------------------------- |
| Pilot / voluntary | Taxpayers the Ministry invited who agreed in writing (MD 244/2025 Art. 3), volunteers (Art. 4) | – | from 1 Jul 2026 |
| 1 | Revenue ≥ AED 50 M | 30 Oct 2026 | **1 Jan 2027** |
| 2 | Revenue < AED 50 M | 31 Mar 2027 | **1 Jul 2027** |
| 3 | Government entities | 31 Mar 2027 | 1 Oct 2027 |

Legal basis: Ministerial Decision 243/2025 on the system, amended by MD 197/2026 (in force 1 Oct 2026) and MD 269/2026 (on Gazette publication). MD
244/2025 on the roll-out, Art. 5(1)(a) replaced by MD 66/2026 (30 October 2026; the October guidelines show 31
October, the decision wins); ASP accreditation under MD 168/2026; penalties under Cabinet Decision 173/2026.
"Revenue" is the gross income of the most recent Accounting Period in the financial statements, or other
documents the FTA accepts (MD 244/2025 Art. 1): how Fiscenvo reads it is in [Your phase and
go-live](#your-phase-and-go-live). A person dealing only with consumers is not subject (Art. 5(2); see [Sales to
consumers](#sales-to-consumers-b2c)); a person e-invoicing voluntarily follows every rule but the penalties
(MD 243/2025 Art. 4(3); Guidelines §8.2).

**Penalties (Cabinet Decision 173/2026).** Electronic-invoicing penalties apply only from the date a person
must implement the system, never to voluntary e-invoicing:

| Violation | Penalty | Cap |
| --------- | ------- | --- |
| Not implementing the system or not appointing an ASP in time (issuer or recipient) | AED 5,000, then AED 5,000 for each further month | AED 50,000 in any 12 months |
| An e-invoice not issued and transmitted in time | AED 100 each | AED 5,000 a calendar month |
| An e-credit note not issued and transmitted in time | AED 100 each | AED 5,000 a calendar month |
| Not telling the ASP of a change of data registered with the FTA within 5 Business Days (MD 243/2025 Art. 5(3)) | AED 250 a day | AED 5,000 a calendar month |

The tax invoice and tax credit note deadlines of the VAT law carry their own penalty: AED 2,500 a case
(Cabinet Decision 40/2017 Table 3 items 4-5).

**Scope, timing and records under MD 197/2026 and MD 269/2026**
- Excluded Transactions (MD 243/2025 Art. 4(1)(a)–(j) as replaced by MD 269/2026): (a) a Government Entity's sovereign activity not
  in competition with the private sector; (b) an airline's international passenger transport with an
  electronic ticket; (c) its ancillary services with an Electronic Miscellaneous Document; (d) its
  international cargo with an airway bill, for 24 months from the go-live; (e) financial services exempt or
  zero-rated under VAT Executive Regulation Art. 42; (f) transactions between members of the same Tax Group,
  for 24 months from 1 January 2027, (g) a natural person's board and board subcommittee duties,
  (h) business transactions of a natural person neither registered nor required to register for VAT,
  (i) imports under VAT Executive Regulation Art. 50 including the related agent's charges and fees when
  cleared by a VAT-registered import agent through 30 June 2027 at customs value up to AED 1,000,
  (j) further transactions the Minister determines. Excluded Persons are named by a
  Minister's decision (Art. 4(2)). Anyone may still send them voluntarily (Art. 4(3)). See [Excluded
  transactions and VAT groups](#excluded-transactions-and-vat-groups).
- A person who is not a VAT registrant issues and transmits within **14 Business Days** of the Date of
  Business Transaction (the earlier of the transaction and its payment); a registrant within the VAT law's
  timeline (Art. 6(4)-(5)), which covers tax documents only, so a registrant's exempt or out-of-scope invoice
  (`480`, `81`) has the 14 Business Days too. See [Deadlines and penalties](#deadlines-and-penalties).
- Storage (new Art. 11): e-invoices, e-credit notes and their associated data are kept for the Tax Procedures
  Law period and produced to the FTA on request ([Records](#records)).
- Art. 12 (notifying the FTA of a system failure within 2 Business Days) and the definition of System Failure
  are repealed; Tax Group and Taxable Person are defined.

Predefined endpoints, where nobody receives the document over Peppol and it is only reported:
`0235:9900000097` deemed supplies, `9900000098` buyers not on Peppol (yet), `9900000099` exports ([Buyers
not on Peppol](#buyers-not-on-peppol-and-buyers-abroad), [Deemed supplies](#deemed-supplies)).

[MD 168/2026](https://mof.gov.ae/wp-content/uploads/2026/10/Ministerial-Decision-No-168-of-2026-on-Eligibility-criteria-and-Accreditation-Procedure-EN-FINAL.pdf) Art. 9(4) and Schedule 1 provide 100 free exchanges
and reports per end user each year from signing the provider agreement. Accreditation lasts two years
from grant (Art. 13(3)). Check the MoF list at appointment and renewal. Cancellation can revoke customer
links on expiry (Art. 15(7)). A provider whose accreditation ends must notify users within five Business
Days (Art. 16(3)–(4)).

## Your phase and go-live

**Settings → E-invoicing → Your e-invoicing obligations** (owner/admin; also in the onboarding step) holds the
company's e-invoicing profile (`GET`/`PUT /api/companies/{cid}/einvoicing/profile`, sealed with the company
key). It decides when the checks, deadlines and notices of this page start:

- **Who you are**: a business (phased by Revenue), a Government Entity (1 October 2027), or a business that
  sells only to consumers. The last choice applies only while sales are exclusively to consumers
  (MD 244/2025 Art. 5(2)). Reassess the phase before a business sale from 1 January 2027, or earlier
  voluntary adoption. Existing business sales from that date prevent the retail-only choice. If an older
  profile contradicts them, the worklist and VAT checks use the Revenue phase.
- **Natural person.** Under the Revenue option, enter the first day the Art. 4(1)(h) exclusion applies
  (`non_taxable_from`). This confirms both the legal status and commencement. Only a sole establishment
  or a natural person recorded as Other can use this. An LLC cannot. Enter the earlier of effective VAT
  registration and the date registration is required (`vat_due_from`), even if registration is pending.
  Without an end date there is no compulsory start, ASP deadline or exposure. The Revenue phase applies
  from that end date at the earliest. The company profile's VAT registration overrides an open claim.
  With voluntary adoption (`voluntary_from`) in force on the supply date, sales are sent as voluntary e-invoices
  instead of being excluded.
  An excluded commercial sale by a board member or qualifying natural person needs no seller TIN.
  Voluntary transmission and XML generation still require complete PINT details. The exclusion concerns
  the seller's business, never a customer's status. B2C rules remain separate.
- **Revenue.** Unless entered, the phase follows the income in the books (sales and other income on the
  accrual basis, as financial statements show it: a fixed asset sold counts only its gain) of the financial
  year that had ended by 30 October 2026, the day first-phase persons had to appoint their ASP: a calendar
  year's 2025, a June year end's year ended 30 June 2026. A company whose first financial period had not ended
  by then has the 12 months to that day. AED 50,000,000.00 or more is the first phase, 49,999,999.99 the
  second. *This reading is the app's: the decree names the most recent Accounting Period without a reference
  date.* A company whose books here do not hold that year (it moved here later) enters the Revenue from its
  financial statements, the year end and the source (audited statements, other documents the FTA accepts).
  The figure from the books is shown only to members with the accounting area; the phase and dates to everyone
  who opens the page. VAT checks need Revenue only for periods overlapping January through June 2027
  (MD 244/2025 Art. 5 as amended by MD 66/2026). Entered Revenue takes precedence. Otherwise checks
  reuse the books figure for up to ten minutes while the posting and audit chains remain unchanged.
  A new journal, approval or other recorded change invalidates it. Opening the phase profile refreshes it.
- **Voluntary adoption or the Pilot Programme** from a date (1 July 2026 or later): checks and deadlines
  start then, penalties only from the mandatory date.
- **Getting ready**: the day the ASP was appointed (the reminder to appoint one stops), the day of
  onboarding through EmaraTax, and whether the ASP confirmed the Peppol participant identifier.

**Notices and reminder emails.** Until they pass, the dashboard and the bell show the day to appoint the ASP of the
company's phase (`einvoicing_asp_deadline_large`: Revenue of AED 50 million or more, 30 October 2026;
`einvoicing_asp_deadline`: under AED 50 million, 31 March 2027; `einvoicing_asp_deadline_government`: Government
Entities, 31 March 2027; until the appointment is recorded) and its mandatory date (`einvoicing_golive`). The same
dates are emailed to owners and admins 90, 30 and 7 days before each, once per stage (`reminder_log`, audited
`einvoicing.reminder_sent`), from the automation run (the profile is sealed), unless **Settings → Tax → Email
reminders** is off. A company that sells only to consumers gets neither.

The go-live (`filings::einvoicing_golive`) is the voluntary start, else the mandatory date; the VAT return's
e-invoice checks, the [deadlines](#deadlines-and-penalties) and the dashboard notices use it. Changing the
profile never changes a filed return (it keeps its approved figures and checks).

**Readiness** (`GET …/einvoicing/readiness`): the steps of the MoF checklist (Guidelines App. 2) the app can
follow (go-live known, which books without any income in that year are not: enter the Revenue then; ASP
appointed, TIN on file, EmaraTax onboarding, participant identifier, a live provider connected here, received
e-invoices fetched) and the data e-invoices still need: the company's TIN,
TRN and licence; business customers in the UAE without a TIN, licence or registration number, or emirate;
goods without an HS code (all of it a warning only [until the go-live](#before-the-go-live)); units outside UN/ECE Recommendation 20.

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
| Tax credit note | from an issued invoice, with reason `DL8.61.1.A`–`E` or `VD`; no date of supply, so it counts in the VAT period of its own date ([TAX-FILING.md](TAX-FILING.md#credit-and-debit-notes-their-own-period)) | `CreditNote` document, `381`/`81`, `BillingReference`, no `TaxPointDate` |
| Debit note | from an issued invoice, with reason `DL8.61.1.B`, `C` or `E` (see below) | `Invoice` document, `380`/`480`, `BillingReference` |
| Foreign currency | currency + exchange rate (≤ 6 decimals) | `TaxCurrencyCode AED`, `TaxExchangeRate`, VAT total in AED, BTAE-20 total in AED |
| Buyers not on Peppol (yet), buyers abroad | the customer's e-invoicing status, its participant id in any Peppol scheme, its tax number abroad (see below) | predefined endpoint `9900000098`, buyer identifier IBT-046 (the TIN, scheme `0235`) |
| Exports | transaction flag 8 | the buyer's Peppol id, else predefined endpoint `9900000099`; deliver-to address |
| Deemed supply | transaction flag 2; nothing is paid and only its VAT is booked (see below) | predefined endpoint `9900000097` always, payment means `1`, no due date |
| Free trade zone | transaction flag 1; a beneficiary other than the buyer (see below) | beneficiary id (BTAE-01): the buyer's TRN, TIN or tax number abroad, or the one given |
| Summary / continuous supply / e-commerce | flags 4, 5, 7 | invoicing period required for summary invoices, within one calendar month; a continuous supply's period, billing frequency (IBT-008) and contract (IBT-012, BTAE-05), see below; deliver-to address for e-commerce (ibr-142-ae) |
| Retention (contracting) | `retention` on an invoice or a sales order (docs/SALES-ORDERS.md) | withheld with VAT: a note in the payment terms (IBT-020); with VAT on release: a negative line, and its release a tax invoice of its own, see below |
| Deliver to (triangular sales, e-commerce, exports) | a delivery address, recipient and date on the document, or one of the customer's (see below) | `Delivery` (IBG-13): `ActualDeliveryDate`, `DeliveryLocation/Address`, `DeliveryParty` |
| Payment means | the UAE list: 1, 10, 20, 21, 30, 49, 54, 55, 68 | `PaymentMeans` (UNCL 4461); a credit transfer names the payee's IBAN (ibr-192-ae) |
| Goods vs services | item type `G`/`S`/`B` (BTAE-13) | HS code required for goods from the go-live (checked on issue; [before it](#before-the-go-live) and on a consumer's simplified invoice it is not) |
| Line discounts | `discount_percent` | line `AllowanceCharge` reason 95 |
| Seller not VAT registered | `vat_registered=false` | TIN as `PartyTaxScheme` (IBT-032), `480` documents |
| Sale to a consumer (B2C) | customer kind `individual` without TRN, TIN or Peppol endpoint | not an e-invoice: a simplified tax invoice, see below |
| Profit margin scheme | flag 3; purchase price per line; the user confirms the conditions | every line `N` at 5% with no VAT (ibr-116/108-ae), see below |
| Disclosed agent billing | a principal (a customer with a TRN) | flag 6, Principal ID (BTAE-14) in `SellerSupplierParty`, see below |
| Self-billing | `kind=self_billed`, a supplier with a recorded agreement | PINT AE Self-Billing: `selfbilling-1@ae-1`, `389`, supplier as seller, see below |
| Self-billed tax credit note | from an issued self-billed invoice, with a credit-note reason | PINT AE Self-Billing `CreditNote`, `261`, `BillingReference`, see below |
| Discounts and charges on the whole document | `adjustments`: an amount or a percentage, a reason, a VAT category (see below) | document `AllowanceCharge` (IBG-20/21) with its `TaxCategory`; `AllowanceTotalAmount`, `ChargeTotalAmount` |
| Final invoice after an advance | deduction lines of a sales order's advance (docs/SALES-ORDERS.md) | a `BillingReference` per advance tax invoice and a note (IBT-022), see below |
| Self-billed by your customers | a customer with a self-billing agreement; its `389`/`261` (or `480`/`81` under the self-billing specification) received in Incoming e-invoices | booked as your sale or its credit note, never sent, see below |
| One credit note for several invoices | `credit_note.references` | a `BillingReference` per invoice (IBG-03, 0..n) |
| Batch numbers | a line's batches (docs/ITEMS.md), optionally one e-invoice line per batch | `Item/ItemInstance/LotIdentification/LotNumberID` (BTAE-24) |
| Supporting documents | `attachments` (files of Files), `embed_pdf` | `AdditionalDocumentReference/Attachment/EmbeddedDocumentBinaryObject` (IBG-24) |
| Paid at issue (a sale paid at the till) | automatic | `PrepaidAmount` (IBT-113), `PayableAmount` the rest, no `DueDate` when nothing is due |

**Not supported:** the Tax Data Document itself (the ASP produces it), and spreading an advance over the final
invoice's line amounts (App. 5 §17.1.1 "should"; the deduction stays a line of its own, see below).

## Buyers not on Peppol and buyers abroad

Every UAE buyer is identified by its TIN (IBT-046, scheme `0235`; MoF guidelines v2.1, App. 6 §18.2.1) and, when
VAT registered, its TRN (IBT-048). Where the e-invoice goes (IBT-049) follows the customer's **e-invoicing status**
(customer form, *E-invoicing*):

| Status | Endpoint | |
| ------ | -------- | - |
| *Automatic* (the default), or *On Peppol* | its Peppol participant id if one is recorded, else its TIN (`0235:1XXXXXXXXX`); a buyer abroad with neither: `0235:9900000098` (`9900000099` on an export) | delivered over Peppol |
| *Not on e-invoicing yet*, until its start date | `0235:9900000098` | reported to the FTA only; send the PDF tax invoice too (§10.2.2) |
| *Outside UAE e-invoicing* | `0235:9900000098` (`9900000099` on an export) | reported to the FTA only (§18.3.3) |

A buyer *not on e-invoicing yet* goes live on its phase's date (MD 244/2025 as amended by MD 66/2026, Art. 5(1):
revenue of AED 50 million or more 1 January 2027, other businesses 1 July 2027, government entities 1 October 2027):
documents dated from its start date go to its TIN, earlier ones keep `9900000098`. The endpoint is taken from the
customer as it was when the document was issued, so changing the status later never changes an issued e-invoice.

**Participant lookup.** *Check on Peppol* (on a saved customer with a TIN or a participant id;
`POST /customers/{id}/peppol-check`) asks the company's e-invoicing provider, which reads the Peppol network
(SML, then the participant's SMP): found, the status becomes *On Peppol*; not found, *Not on e-invoicing yet*
(a customer *outside UAE e-invoicing* stays so). Flick answers with its lookup
(`GET /v1/peppol/lookup/{scheme:value}`), a bridge with `GET /participants/{scheme:value}` (below); the sandbox and
A-Cube cannot (`409 no_lookup`): set the status by hand. The participant id goes to the company's own provider
only, which receives every e-invoice anyway. A negative answer clears an expected start date that has
arrived and retains a future date. Saved contact identifiers omit 9900000097–99. New issues and
corrections derive these addresses from the transaction and participation. Issued copies keep their routing.
A foreign personal tax number alone does not turn a private purchase into a business sale.

**Buyers abroad.** A foreign buyer's own Peppol participant id is recorded as `scheme:value` in any scheme of the
Peppol EAS list (`9930:DE123456789`, `0088:5790000435951`; a GLN's check digit is checked). Without one, a sale
that is not an export goes to `9900000098` (§18.2.2) and an export to `9900000099` (§10.4 scenario 8). On a
predefined `0235` endpoint other than an export, PINT AE asks for IBT-046 or IBT-048 (ibr-135-ae): a UAE TIN or
TRN, else the buyer's **tax number abroad** (its VAT or tax number, customer form), which becomes IBT-046; a legal
registration alone is refused before issue (`customer.tin` or `customer.foreign_tax_id: required`). A company
number abroad needs no UAE registration type (BTAE-16 is for businesses registered in the UAE, §18.2.1; ibr-180-ae
exempts `9900000098/99`): it goes as `PartyLegalEntity/CompanyID` without a scheme.

## Deliver to and free-zone beneficiaries

**Deliver to (IBG-13).** An invoice can name where the goods go: an address (with an emirate in the UAE, a region
abroad), a recipient (IBT-070) and its TRN or TIN ("Delivery to Party ID", the recipient of a triangular sale,
MoF guidelines §12.2(12)), and the delivery date (IBT-072). The editor offers the buyer's address and the
customer's saved **delivery addresses** (customer form). PINT AE needs one for an e-commerce supply (flag 7,
ibr-142-ae) and for an export to a buyer whose address is in the UAE (flag 8, ibr-152-ae; to a buyer abroad its
own address stands for it): without it, issuing is refused from the go-live on, before a number is taken
(`delivery.address.street: required`). An invoice drafted from a delivery note carries the delivery date, one
from a sales order the order's deliver-to; a credit note keeps its invoice's. The PDF prints it under *Bill to*.

**Free-zone beneficiary (BTAE-01).** With flag 1 the beneficiary is the buyer, identified by its TRN, else its TIN
or tax number abroad, else (a buyer abroad) its registration number (§18.3.4). When the end user is another
company (§10.4 scenario 1), give its name and identifier on the invoice; without any identifier issuing is
refused (`beneficiary.id: required`). PINT AE carries the identifier only (`BuyerCustomerParty`); the PDF also
prints the name.

**Designated zones.** A supply to or from a party established in a free zone is the guidelines' scenario 1 ("A supply to
or from a party established in a Free Zone", §10.4; a Free Zone is "a designated and defined geographic area within the
State that is specified in a decision issued by the Cabinet", §4). When the company's profile or the buyer names its
designated zone (`designated_zone`, [TAX-FILING.md](TAX-FILING.md#designated-zones)), issuing sets flag 1 itself, with
the beneficiary above; the user can still set it by hand.

**Export details.** An export may carry its customs declaration (BTAE-21, `customs_declaration`,
`StatementDocumentReference/ID`), its Incoterms 2020 rule (BTAE-22, `incoterms`, `Delivery/DeliveryTerms/ID` with
`schemeID="Incoterms"`; delivery terms always carry their code, ibr-196-ae) and each good's country of origin (IBT-159,
`origin_country`, `Item/OriginCountry/IdentificationCode`) when the supplier wishes to declare them (MoF guidelines
§12.2(11)). They are frozen on issue with the document; the export's evidence for its zero rate, its customs
declaration included, is recorded after issue ([TAX-FILING.md](TAX-FILING.md#exports)).

## Deemed supplies

A deemed supply (Federal Decree-Law 8/2017 Art. 11: goods or services given away, put to private use, or still
held when the registration is cancelled) is invoiced with flag 2 (*Deemed supply* in the editor). Goods use cost
(Art. 37). For services use direct and indirect costs bearing input tax (FTA Directive 5/2026, 20 July).
Divide the open market value or comparable service value by (1 + net profit margin from last year's accounts,
or the sector average if unavailable), then multiply by last year's share of costs bearing input tax.
AED 10,000 ÷ 1.25 × 60% gives AED 4,800 and AED 240 VAT at 5%. Only goods receive the catalogue cost.
Keep the calculation in Files.

MoF guidelines §10.4 scenario 2:

- the buyer endpoint is always `0235:9900000097`, whatever the recipient's own endpoint: the e-invoice is reported
  to the FTA only;
- nothing is paid: no due date, no payment terms, payment means `1` *instrument not defined* (as the official
  sample; ibr-127-ae and ibr-191-ae exempt flag 2);
- the recipient is identified by its TRN, TIN or (a person) Emirates ID (IBT-048 or IBT-046; ibr-135-ae); *The
  company itself (private use)* records the company as the recipient;
- the PDF is titled *Tax Invoice · Deemed Supply* and shows no bank details.

**Books.** Only the output VAT is booked: on the cost account 7900 (other expenses), or owner drawings (3200) when
the company itself is the recipient; no revenue, no receivable, nothing to collect (no reminders, statement
balance, payment link or payment), on either basis (docs/LEDGER.md "Deemed supplies"). VAT 201 box 1 reports
its value and VAT; a credit note of it takes the VAT back. Documents issued before this rule keep their postings.
A deemed supply is a taxable supply: a wholly exempt or out-of-scope one is refused (ibr-157-ae).

## Payment means

The payment method is one of the UAE list of PINT AE 1.0.5 (codelist `UNCL4461.gc`): `10` cash, `20` cheque
(post-dated cheques too), `21` banker's draft, `30` credit transfer, `49` direct debit, `54` credit card, `55`
debit card, `68` online payment service, `1` instrument not defined (deemed supplies and points-only sales or refunds). Drafts saved before with
`42` (payment to bank account) or `48` (bank card) become `30` and `54`; any other code is refused
(`payment_means: invalid`). A point-of-sale card sale is `54`. When the customer pays or receives loyalty points,
`PaymentMeansCode/@name` (IBT-082) lists the methods used, including the points.

A credit transfer names the account paid (ibr-192-ae): ours on what we sell, on a credit note as on an invoice
(without our IBAN issuing is refused: `payment_means: requires_iban`); on a **self-billed** invoice the
supplier's, the IBAN of its supplier profile (*Suppliers*, matched by TRN) frozen on issue; without one, issuing is
refused (`payment_means: no_supplier_iban`): add it there or choose another method. Issued documents keep their
code (their XML does not change).

## Sales to consumers (B2C)

E-invoicing covers business and government buyers only. A VAT-registered supplier still issues a tax
invoice for every taxable supply (Federal Decree-Law 8/2017, Art. 65(1)); when the recipient is not a
Registrant it may be a **simplified tax invoice** (Executive Regulation, Cabinet Decision 52/2017 as
amended, Art. 59(5)(a)), which carries the words "Tax Invoice", the supplier's name, address and TRN,
the date of issue, a description and the total with the VAT in AED (Art. 59(2)). Art. 59(16) rules
simplified invoices out only for documents issued as e-invoices. Checked against the Ministry of
Finance's consolidated text of the Executive Regulation on 11 December 2026.

A customer is a **consumer** when its kind is `individual` and it has no TRN, TIN or Peppol endpoint
(the customer form says so). The reporting address 9900000098 as its endpoint marks an individual without a TIN as a
business buyer not on e-invoicing yet: it stays on the contact and its invoices are reported e-invoices. An individual with a TRN (a sole trader registered for VAT) is a business
buyer and gets an e-invoice.

### Before the go-live

What only the e-invoice asks for is needed from the company's own go-live on ([Your phase and
go-live](#your-phase-and-go-live)), compared with the date of supply:

| What | Before the go-live | From the go-live |
| --- | --- | --- |
| HS code of goods; service code under PINT AE 1.0.4 | issued without; the readiness list names the items | refused (`422 lines.N.hs_code: required`) |
| The buyer's TIN (a tax number abroad for a buyer there), legal registration and its type, legal name | issued without; the readiness list names the customers | refused (`customer.tin`, `customer.foreign_tax_id`, `customer.legal_id`…) |
| The company's TIN; the IBAN of a credit transfer; the deliver-to address of an online sale or an export; a free-zone beneficiary | issued without | refused |
| The company's TRN and the buyer's under the reverse charge; VAT registration for a taxed line; the purchase price of a margin sale; the principal's TRN | refused | refused |

The VAT law asks a tax invoice for the supplier's and a registered buyer's name, address and TRN and "a description of the
Goods or Services supplied" (Executive Regulation Art. 59(1)), and a simplified one for a description only (Art. 59(2)).
An invoice issued this way is marked (`before_einvoicing`). Its XML and its sending ask for everything (`422` names it),
and until it is there emails and share links carry the PDF only. A credit note of an e-invoice already handed over is an
e-invoice on any date. From the go-live on, a goods line without an HS code takes its item's when it is issued. A
self-billed document needs everything on any date: the purchase is booked from its e-invoice.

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

## Profit margin scheme

Second-hand goods, antiques and collectors' items can be taxed on the margin instead of the price
(Federal Decree-Law 8/2017 Art. 43; Executive Regulation, Cabinet Decision 52/2017 as amended by Cabinet
Decision 100/2024, Art. 29). In the editor, **Profit margin scheme** turns it on for the whole invoice:

- each line asks for the **purchase price per unit** (what was paid, plus purchase costs whose VAT could
  not be recovered, Art. 29(5)); issuing is refused without it (`lines.N.purchase_price: required`), since
  there is no margin to tax;
- the margin is the selling price less the purchase price and is VAT-inclusive (Art. 29(4)), so the VAT
  is 5/105 of it, per line; a line sold at a loss or at cost owes none, and losses are not set off
  against other lines (FTA guide *Profit Margin Scheme*, VATGPM1, January 2026, section 4.3);
- whether the goods qualify cannot be checked by the app. Art. 29(1)–(3) allows the scheme for
  second-hand goods, antiques (over 50 years old) and collectors' items that were subject to VAT before,
  bought from a non-registrant, from a seller who also used the scheme, or without recovering their
  input tax (Art. 53 of the Executive Regulation), and only when no tax invoice showing VAT is issued
  for the sale. The user ticks a confirmation with these conditions in plain words (`margin_confirmed`);
  issuing is refused without it;
- the document shows **no VAT amount** and says so (Art. 29(7): a tax invoice "that clearly states that
  the Tax was charged with reference to the profit margin ... except the amount of Tax"). PDF and print
  show the total only, with "Profit margin scheme: VAT is charged on the profit margin (Article 29 of
  the Executive Regulation of Federal Decree-Law No. 8 of 2017); no VAT amount is shown." in English
  and Arabic, and "Margin" in the VAT column;
- XML: flag 3 (`00100000`), every line and the breakdown in category `N` ("Standard rate additional
  VAT") at 5% with a VAT amount of 0, as the official sample *Margin scheme.xml* and rules ibr-116-ae,
  ibr-108-ae, ibr-111-ae and ibr-105-ae require; the MoF guidelines (section 10.4, scenario 3) say the
  VAT amount "should be 0" on the e-invoice;
- the VAT on the margin is booked as output VAT and goes in box 1 of the return (see
  [TAX-FILING.md](TAX-FILING.md#vat-201-prefill) and [LEDGER.md](LEDGER.md)). Goods bought for the scheme
  are recorded as expenses with the treatment *Goods for the margin scheme* (`margin_goods`): their price
  goes in box 9 without VAT. Telling the FTA that the scheme is used (Art. 43(1)) is done in the return
  (VATGPM1 section 6.1): the return says when to answer Yes.

A credit note copied from a margin-scheme invoice keeps the scheme, the purchase prices and the
confirmation, so a full credit reverses the margin VAT exactly; for a partial credit edit the lines.

## Disclosed agent billing

An agent acting **in the name and on behalf of** a principal makes the principal's supply, not its own
(Decree-Law Art. 9(1)); a registered agent may issue the tax invoice "as if that agent had made the
supply", the principal then issuing none, if both keep each other's name, address and TRN (Executive
Regulation Art. 59(11)). The MoF guidelines (section 10.4, scenario 6, e.g. an insurance broker collecting
premiums) say the responsibility stays with the supplier and that the scenario does not apply to
undisclosed agents, which act in their own name (Art. 9(2)) and invoice as ordinary sellers.

In the editor, **Billing as a disclosed agent** asks for the principal: a customer record with a TRN.

- The document is issued by us as seller (our name, address and TRN, as Art. 59(11) and PINT AE
  require: rule ibr-176-ae forbids the seller's VAT identifier being the principal's), with flag 6
  (`00000100`) and the principal's TRN as **Principal ID** (BTAE-14,
  `cac:SellerSupplierParty/cac:Party/cac:PartyIdentification/cbc:ID`, ibr-137-ae, ibr-132-ae), as in the
  official sample *Disclosed.agent.billing.xml*. Issuing is refused without the principal's TRN
  (`principal.trn: required`) or with our own (`principal_id: invalid`).
- PDF and print name the principal: "Issued as disclosed agent, in the name and on behalf of
  <principal>, TRN …" in English and Arabic.
- The sale and its VAT are the principal's: our books record what the buyer owes as due to the principal
  (account 2050), not as sales or VAT, and our VAT return leaves the invoice out. Our commission is a
  separate, ordinary invoice to the principal ([LEDGER.md](LEDGER.md#pint-ae-special-scenarios)).
- Credit notes copied from it keep the principal.

## Self-billing

The buyer may raise the tax invoice for a supply it receives when it is a Registrant, the supplier and
the buyer **agreed in writing** that the supplier will not issue tax invoices for these supplies, the
invoice has every particular of a tax invoice and displays the words **"Tax Invoice raised by buyer"**
(Executive Regulation Art. 59(9); the supplier's own invoice is then not a tax invoice, Art. 59(10)).
The MoF guidelines (section 10.3) add that self-billing exists for tax invoices and tax credit notes only
(never commercial invoices), so the supplier must be registered for VAT, and that the buyer must be on the
e-invoicing system.

- **The agreement** is recorded on the supplier's customer record: *Self-billing agreement*, the date of
  the written agreement (`self_billing_agreed`; a TRN is required with it), its last day when it has one
  (`self_billing_until`; empty: open-ended) and whether it covers tax invoices only (`self_billing_invoices_only`:
  the supplier then issues its own tax credit notes, Art. 60(4) being a separate agreement). Keep the signed
  agreement; link it to the contact in Files. The FTA Requirements Document §3.1 describes self-billing "for a
  period of approval effective until a given date or period outlined in the contracts"; the Executive Regulation
  (Art. 59(9)) asks only for the written agreement, so an agreement without an end keeps working. Issuing after
  the last day is refused (`customer.self_billing_until: out_of_range`), and a self-billed credit note under an
  agreement for invoices only (`customer.self_billing_invoices_only: not_covered`). An agreement (either way, see
  [Self-billed by your customers](#self-billed-by-your-customers)) ending within 30 days shows on the dashboard
  (`self_billing_ending`).
- **Invoices → Self-billed → New self-billed invoice** opens the editor with the supplier in place of the
  customer (only suppliers with an agreement are listed). Issuing is refused without an agreement dated
  on or before the invoice (`customer.self_billing_agreed: required` / `out_of_range`), without the
  supplier's TRN, TIN and legal ID or our TRN, when no line is taxable (`lines: not_taxable`) or a taxed discount
  or charge sits on exempt and out-of-scope lines only (ibr-151-ae: `adjustments.N.tax_category: invalid`), for a
  credit transfer to a supplier whose profile has no IBAN (`payment_means: no_supplier_iban`: the payee is the
  supplier, see [payment means](#payment-means) above), for reverse-charge lines and for flags other than summary
  invoice and continuous supply.
- **Numbering:** a series of its own, `SB-00001`, `SB-00002`, … (Executive Regulation Art. 59(1)(d)).
  `SB-` and `SBCN-` followed by digits are reserved for self-billing. Imports move the counters past
  matching numbers of any document type. An occupied number from an older import or backup advances
  the fixed series on issue without changing any issued document.
- **XML:** PINT AE Self-Billing 1.0.5: `CustomizationID urn:peppol:pint:selfbilling-1@ae-1`, `ProfileID
  urn:peppol:bis:selfbilling`, `InvoiceTypeCode 389`, the supplier as `AccountingSupplierParty` and us as
  `AccountingCustomerParty` (BIS section 1.1: "The customer and invoice sender are the same entity"), as in
  the official sample *Self Billing.xml*. It is submitted to our ASP like any e-invoice.
- **Books:** it is our purchase. Issuing books it as an expense in the same step, exactly as a received
  supplier e-invoice is converted ([INBOUND.md](INBOUND.md)), with the XML attached: input VAT (box 9),
  the payable and the expense category suggested from the lines. Unpaid amounts become open bills due on the
  invoice due date. Issuing the document moves no bank funds. Pay it and change its category on that
  expense (*Open the purchase*). Keep the purchase and its XML together. To change the supplier or amounts,
  correct the refused document or issue a self-billed credit note. Self-billed invoices never appear among sales, receivables, payment
  links, the customer portal or the sales VAT boxes.
- PDF and print are headed by the supplier, billed to us, titled **Tax Invoice raised by buyer** /
  فاتورة ضريبية صادرة عن المشتري.

The assistant's `create_invoice_draft` tool takes `kind: "self_billed"`, `margin_scheme` (with
`purchase_price` on lines) and `principal_id`; it only ever writes drafts, and the margin confirmation is
given by the user before issuing.

### Self-billed credit notes

Under the same kind of agreement the buyer may raise the supplier's **tax credit note**: it is then treated as
issued by the supplier when the buyer is a Registrant, both agreed that the supplier will not issue tax credit
notes for these supplies, it has every particular of a tax credit note and displays the words **"Tax Credit
Note created by buyer"** (Executive Regulation Art. 60(4)); a credit note the supplier issues for such a supply
is then not a tax credit note (Art. 60(5)). The MoF guidelines (section 10.1) list the self-billed electronic
Tax Credit Note as one of the six e-invoice categories. A recorded agreement covers credit notes too unless it is
marked as covering tax invoices only (`self_billing_invoices_only`).

- **Self-billed invoice → Create self-billed credit note** (next to the invoice's other actions) drafts it
  from an issued self-billed invoice: the same supplier, currency, rate and lines, reason C (consideration
  altered). Cut the lines down to the credit, choose the reason (A–E or VD, as for any credit note) and issue
  it. It is refused with the same checks as a self-billed invoice (agreement on or before its date, the
  supplier's TRN, TIN and legal ID, a taxable line), and when its invoice is not an issued self-billed
  invoice of the same supplier (`credit_note.original_invoice_id: invalid`) or has another exchange rate.
  A credit transfer is the supplier paying the credit back to our account (our IBAN is the payee account).
- **Numbering:** a series of its own, `SBCN-00001`, `SBCN-00002`, …
- **XML:** PINT AE Self-Billing 1.0.5 `CreditNote`: the same `CustomizationID` and `ProfileID`,
  `CreditNoteTypeCode 261` (BIS section 1.5.1 "Self-Billing Credit Note"; rule ibr-cl-01 allows 261 and 81
  only), the reason as `DiscrepancyResponse` (BTAE-03), the self-billed invoice as `BillingReference`
  (IBG-03), no due date (rules ibr-127-ae and ibr-191-ae exempt 261), the supplier as seller, as in the
  official sample *Self billing tax credit note.xml*. It is submitted to our ASP like any e-invoice.
- **Books:** it is a supplier credit note. Issuing books it as an expense marked *Credit note*, with the XML
  attached and the invoice's number as the original document: its cost and input VAT count negative, so box 9
  of the return falls in the period of its date and the FTA Audit File lists it as an `AP Credit Note`. How it
  is settled follows the invoice's purchase, as a sales credit note first settles its invoice:
  - **applied**: while that purchase is a bill still owed, the credit note is applied to it when issued, in the
    same transaction (credit applied on both documents, [PURCHASING.md](PURCHASING.md#bills-and-payments)): the
    payable (2000) falls by the credit and only the rest is paid, whenever and however the bill is paid (by hand,
    a bank line, a payment batch); no payment date is copied, so nothing is left behind when the bill's payment
    moves;
  - **outstanding credit** stays open until applied to another bill or refunded. Record the refund
    from **Open the purchase** when the money arrives. Only the recorded refund increases the bank balance.
- PDF and print: headed by the supplier, titled **Tax Credit Note created by buyer** / إشعار دائن ضريبي صادر
  عن المشتري, with the original invoice and the reason.

### Sources (checked 12 December 2026)

- PINT AE Billing 1.0.5, <https://docs.peppol.eu/poac/ae/v1.0.5/pint-ae/>: BIS sections 1.5.1 (document
  types 380/381/389/261/480/81) and 1.5.2 (transaction type flags); semantic model BTAE-02 and BTAE-14
  ("In case of Disclosed Agent billing, provide the tax registration number (TRN) of the principal");
  syntax binding of BTAE-14 (`cac:SellerSupplierParty`); code list AETaxCat (`N` Standard rate additional
  VAT); jurisdiction Schematron rules ibr-102/105/108/111/114/115/116/137/157/176-ae; samples
  *Margin scheme.xml* and *Disclosed.agent.billing.xml* in `resources.zip`.
- PINT AE Self-Billing 1.0.5, <https://docs.peppol.eu/poac/ae/v1.0.5/pint-ae-sb/>: BIS sections 1.1
  (roles), 1.5.1 (261 "Self billed credit note") and 5.1.1 (identifiers); Schematron rules ibr-cl-01
  (389/480, 261/81), ibr-127-ae, ibr-191-ae and ibr-192-ae; samples *Self Billing.xml* and *Self billing tax
  credit note.xml*.
- Ministry of Finance, *UAE Electronic Invoicing Guidelines* v2.1 (25 November 2026),
  <https://mof.gov.ae/wp-content/uploads/2026/10/UAE-Electronic-Invoicing-Guidelines_En.pdf>: sections
  6.2, 10.1 (the six categories, self-billed electronic Tax Credit Notes among them), 10.3 and 10.4
  (scenarios 3 margin scheme and 6 agent billing); *UAE Electronic Invoice Mandatory Fields* v1.1 (28
  October 2026).
- Federal Decree-Law No. 8 of 2017 and its amendments, as published by the Ministry of Finance
  (consolidated to Federal Decree-Law 16/2025, FTA copy of 28 November 2025): Art. 9 (supply via agent),
  Art. 43 (profit margin).
- Cabinet Decision No. 52 of 2017 and its amendments, as published by the Ministry of Finance (October
  2026), <https://mof.gov.ae/wp-content/uploads/2026/10/Cabinet-Decision-No.-52-of-2017-of-the-Executive-Regulation-of-Federal-Decree-Law-No-8-of-2017-and-its-amendments_En.pdf>:
  Art. 29 (profit margin scheme), Art. 59(9)–(11) (self-billing, agents), Art. 60(4)–(5) (self-billed tax
  credit notes).
- FTA, *Profit Margin Scheme* VAT guide VATGPM1 (January 2026),
  <https://tax.gov.ae/Datafolder/Files/Pdf/2026/Guide/Profit%20Margin-Scheme-EN-02-01-2026-re.pdf>:
  sections 3.5, 4.3, 5.2 and 6 (return boxes 1 and 9, the scheme question).

## Self-billed by your customers

The other way round: a customer of yours may raise **your** tax invoices and credit notes for what you sell it,
under the same conditions (Executive Regulation Art. 59(9), 60(4); MD 243/2025 Art. 9: both registrants). Its
e-invoice names you as the seller (`AccountingSupplierParty`), is a `389` (tax invoice) or `261` (tax credit note)
of PINT AE Self-Billing, and the customer transmits it; the MoF guidelines §10.3 ask to "check any self-billing
arrangements with customers".

- **The agreement** is recorded on the customer: *This customer raises your tax invoices* (`self_billed_by`: agreed
  on, until, tax invoices only), with its TRN.
- **Received** (uploaded, in the inbox or fetched from the provider), such a document is recognised: its type is
  `389`/`261`, or `480`/`81` under the self-billing specification (a commercial invoice the buyer issued on the
  company's behalf: not self-billing for VAT, MoF guidelines §10.3, but booked the same way as an untaxed sale), and
  its seller's TRN or TIN is the company's. A VAT group member's TRN is the group's on the
  document's date of supply as well (an invoice's `TaxPointDate`, else its issue date); as every member keeps its own
  TIN (MoF guidelines §13.2), the group's TRN with another member's TIN is that member's document (`buyer_not_us`),
  not this one's, also when the company profile holds the group's TRN (*We are a member of a VAT group*) and the other
  members are not kept here. It is marked *Raised by buyer*; no purchase is
  previewed and `buyer_not_us` does not apply. Without an agreement of that customer covering its date (and, for a
  credit note, credit notes) it shows the blocking check `self_billing_agreement_missing`: book it only with a
  reason, as any blocking check.
- **Book as a sale** (`POST …/inbound/{id}/convert`) makes it an issued sales document of your books: an invoice
  or a credit note of that customer (matched by TIN, otherwise by an unambiguous TRN), with the buyer's lines
  (their quantity and price when these give the line's amount, else one unit at it), its discounts and charges, its
  dates (a due date or date of supply that is not a date is left out), currency and rate, its UUID and type code,
  and the customer's number with its TRN (`SB-00001/100123456700003`: customers' series overlap) or individual TIN
  when a TRN is shared. A VAT group member's sale keeps the group's TRN as its seller's, as one it issues does. Its
  buyer keeps the TRN the document names (a customer found by TIN may have none, or its own instead of the group's).
  A sale to another member of the group is disregarded (Decree-Law Art. 14(4)) by the rule issuing follows
  ([TAX-FILING.md](TAX-FILING.md#vat-groups)): the buyer's TRN is the group's or a member's on its date of supply, a
  note as the return reads the invoice it corrects (also one booked before the registration was recorded), and
  without a registration the group's TRN on the company profile. It is booked out of scope like one you issue when
  every line, discount and charge is in category `O`, else refused (`409 vat_group_internal`: the buyer corrects it,
  or record it by hand). Each item code is read from whichever
  `CommodityClassification` carries it (0..n). A
  domestic reverse-charge line (`AE`) keeps its goods type (`NatureCode`, BTAE-09) and GTIN (another line keeps a
  `StandardItemIdentification` only when it is a GTIN, 8 to 14 digits), and the supply needs what issuing one needs
  (the customer's declarations and verified registration, [TAX-FILING.md](TAX-FILING.md#domestic-reverse-charge)):
  without them it is refused (`422 lines.N.tax_category: rc_conditions_unmet`) unless the company chose to be
  warned in its VAT return instead; metal scrap is declared supply by supply, so under the default it is recorded by
  hand with its declaration date. Its totals must come out of your VAT rules exactly as the
  buyer stated them (`409 totals_differ`: record it by hand), and what it owes is its total: a payable the buyer
  rounded (`PayableRoundingAmount`, IBT-114) or reduced by an amount paid (`PrepaidAmount`, IBT-113) is refused
  (`409 unsupported`: record it by hand and apply the payment). It books receivables, revenue and output VAT (VAT 201
  box 1, or 4 and 5) on its date. Foreign currency AED totals are checked against the exchange rate.
  A credit naming several sales links them by customer and buyer-issued number and settles in reference order.
  An unresolved additional number blocks conversion. One commit books the sale and marks the received document converted; the number refuses the same
  document twice (`409 duplicate`). The full buyer number stays in `raised_by_buyer.number` and the XML.
  Above 100 characters the indexed number uses the first 40 characters and a SHA-256 digest of the complete
  buyer number before the customer suffix, so neither side books a transaction twice: the buyer has its purchase, you your
  sale.
- **Never sent**: submitting it returns `409 self_billed_by_buyer`, the automation queue drops it, and neither the
  e-invoice worklist nor the VAT return's `einvoice_not_sent` check counts it; its XML
  (download, email) is the one received. PDF and print are titled **Tax Invoice raised by buyer** / **Tax Credit
  Note created by buyer**. Payments, reminders, statements and the portal treat it as any sale.
- **Its notes**: while the agreement covers them, the customer issues the credit and debit notes that correct it too
  (Art. 60(4)-(5): one the supplier issued would be no tax credit note), so issuing your own returns `409
  self_billed_by_buyer`; under an agreement for tax invoices only you issue the credit notes, which name the
  customer's number.

## Discounts and charges on the whole document

A discount on the whole invoice (MoF guidelines §12.2(13): "Document Level Allowances") or a charge on it
(§12.2(7): surcharges such as a municipality fee or a tourism levy; §12.2(8): import VAT an agent paid, Executive
Regulation Art. 50) is an **adjustment** of the document (`adjustments`, at most 20): a charge or an allowance, an
amount or a percentage of the lines of its category (`percent`; PINT AE gets the percentage and its base too), a
reason (`reason`, or `reason_code` from UNCL 5189 for allowances and UNCL 7161 for charges: ibr-033/038,
ibr-cl-19/20), and a VAT category of `S`, `Z`, `E` (with its exemption code, ibr-168/169-ae), `O` or `AE` (only
with reverse-charge lines), never `N` (ibr-114/115-ae).

- **VAT** is worked out on each category after its adjustments, as it is due on the consideration after a
  discount (Decree-Law Art. 36): 5% off AED 1,000 of standard-rated lines leaves 950.00, VAT 47.50, in VAT 201
  box 1. A discount taking its category below zero is refused (`adjustments.N.amount: out_of_range`); a category
  only an adjustment uses (an out-of-scope fee) is one of its own. One in a taxed category (`S`, `Z`, `AE`) needs a
  seller registered for VAT (`adjustments.N.tax_category: requires_vat_registration`) and, on an e-invoice, a taxed
  line: a tax invoice or credit note has one (ibr-151-ae) and a document of exempt or out-of-scope lines only has
  exempt or out-of-scope adjustments only (ibr-122-ae), so a taxed fee on exempt rent goes on a line of its own
  (`adjustments.N.tax_category: invalid` on issue).
- **XML:** a document `AllowanceCharge` per adjustment after the payment terms (in a credit note after the exchange
  rate, UBL 2.1's order), with its `TaxCategory` (an exempt one states `Percent 0`, an out-of-scope one none:
  aligned-ibrp-e/o-06/07); `LegalMonetaryTotal` gets `AllowanceTotalAmount` and `ChargeTotalAmount`
  (ibr-co-11/12/13). The lines keep their own amounts (BTAE-08, BTAE-10).
- **Books:** sales take the net after the adjustments. A charge **collected for someone else** (`on_behalf`: the
  Tourism Dirham a hotel collects for the government) is no revenue (IFRS 15.47): it waits in 2050 *Due to
  principals* until paid over ([LEDGER.md](LEDGER.md#charges-collected-for-others)); its VAT, if any, is output
  VAT as usual. The FTA Audit File lists each adjustment as a row of its own after the lines (an allowance
  negative).
- **Where:** invoices, credit notes, debit notes and recurring templates; not on a margin-scheme invoice (its VAT is
  per line, on margins), an advance or a document deducting one, quotes or sales orders. A credit note drafted
  from an invoice takes its adjustments too; one with lines of its own does not.

## Final invoices after an advance

An advance invoiced on a tax invoice (Decree-Law Art. 25(7)) is deducted on the final invoice as a line of its own
(docs/SALES-ORDERS.md). Its e-invoice references the advance's e-invoice, as App. 5 §17.1.1 requires ("the final
eInvoice shall reference the eInvoice(s) issued for the advance payment"; §17.1, §12.2(9)): one `BillingReference`
(IBG-03: number and date) per advance tax invoice, frozen on issue (`advances`), and the document's note (IBT-022,
once: ibr-sr-51) says "Final invoice for the amount after the advance payments invoiced on INV-00007 of 2027-01-02".
The postings to 2400 do not change. Spreading the advance over the final invoice's line amounts (App. 5 §17.1.1:
a separate negative line "should not be used where the advance can be appropriately reflected through the
invoice line amounts") is not built: the negative line is accepted by the official Schematron.

## Continuous supplies and summary invoices

**Continuous supply** (transaction flag 5): the invoice can state the period it bills (IBT-073/074,
`period_start`, `period_end`), how often it is billed (IBT-008, `billing_frequency`, code list FreqBilling: `DLY`,
`WKY`, `Q15`, `MTH`, `Q45`, `Q60`, `QTR`, `YRL`, `HYR`, `OTH`; ibr-005-ae) and the contract it bills under
(`contract: { reference, value? }`: IBT-012 and BTAE-05, written as in the official sample *Continuous supplies*,
`ContractDocumentReference/ID` and `DocumentDescription` "AED 1000000"). PINT AE 1.0.5 makes all three optional
(0..1), and no rule asks for them on flag 5; MoF guidelines §12.2(18) ask to keep the contract value current when it
is used. A frequency sits in the invoice period, so it needs the dates (ibr-co-19: `422 period_start: required`);
`OTH` needs a note saying how often (ibr-160-ae: `422 notes: required`). An invoice the CRM links to a customer
contract takes, on issue, the contract's title as its reference and its value when in the invoice's currency
(docs/CRM.md), unless the draft names one. A recurring schedule of a continuous supply gives each invoice the
period from its run to the day before the next and the frequency of the schedule (weekly `WKY`, monthly `MTH`, every
3 months `QTR`, 6 `HYR`, 12 or yearly `YRL`; other intervals none). When it is a summary invoice too, each period must
fall within one calendar month. The period stays as entered for VAT: the date of
supply of a continuous supply is still the earliest of its invoice, payment or due date (Decree-Law Art. 26). Issued
later than planned, its invoice is dated and taxed on the day it is issued, not on the planned day.

**Summary tax invoice** (flag 4): it covers the supplies to one person in one calendar month (the PINT AE
transaction-type list, Executive Regulation Art. 59(6)) and is issued within 14 days after that month (Art.
59(13)(b)); a period that crosses a month is refused (`422 period_end: not_same_month`): 1 January to 5 February
is two invoices. Enter the actual date of supply within that period, including when it equals the issue day.
VAT, the ledger and the audit file use that date (Decree-Law Art. 25). Separate supplies that fall in
different reporting periods or require different tax points.

## Retention in e-invoices

Retention ([SALES-ORDERS.md](SALES-ORDERS.md#retention)) is billed so that the e-invoice says what is taxed now:

- **VAT upfront**: the invoice is taxed in full and the payment terms (IBT-020) say what is withheld and until when
  ("Retention 10% (AED 30,000.00) is withheld from this amount, due on …"). The amount due (IBT-115) stays the whole;
  the books keep the part held apart until it is released (1105, [LEDGER.md](LEDGER.md#retention)).
- **VAT on release**: the retention is a negative line of its own ("Less retention 10% (invoiced when released)",
  quantity -1, the work's VAT category), so the taxable amount and the VAT exclude it; the release is a tax invoice
  of its own, its line naming the invoice it releases. Both pass the official Schematron
  (`scripts/validate-pint-ae.sh`, samples `retention-*`).

## Issue date

An e-invoice's issue date (IBT-002) is the day it is issued; the day of the supply goes in *Date of supply*
(IBT-007 `TaxPointDate`, MoF guidelines §12.2(23)), which keeps the VAT period and the deadline (MD 243/2025 Art.
6(4)-(5)) where they belong. From the company's **mandatory** go-live (when lateness is penalised, Cabinet
Decision 173/2026) an e-invoice dated another day is refused (`422 issue_date: must_be_today`); the invoice page
offers **Date it today** (the draft's date becomes its date of supply, but for a continuous supply, taxed on its invoice's
day; its due date follows the terms again; when its date of supply moves, it takes the Central Bank's rate of the new one) or,
for a tax invoice issued on paper while the e-invoicing system was down (MoF guidelines App. 3 §15.3), keeping the
date with its reason (`issue_date_reason`). A voluntary adopter is not held to it before its mandatory date;
consumers' simplified tax invoices and excluded transactions are no e-invoices. A recurring invoice issued by
automation after its day is issued today when the rule refuses it, with its day as the date of supply, or today's for a
continuous supply, at the Central Bank's rate of that date (Decree-Law Art. 69). Without one it stays a draft with its rate to
be checked.

The issue time (IBT-168) is written only when the moment it was issued falls on its issue date in Gulf time, so no
document states a moment that never existed; a sale a till made without the network keeps the moment it was made
(`issued_at` is the sale's, docs/POS.md).

## One credit note for several invoices

"References to these multiple electronic Tax Invoices can be provided in one electronic Tax Credit Note" (MoF
guidelines §12.2(3)). A credit note names its original invoice and, in `credit_note.references`, the other issued
invoices it also credits (the editor's *Also credits* list: the customer's other issued invoices in the currency).
Each must be an issued invoice of the same buyer, principal, currency and rate, booked and e-invoiced as the original (a
consumer's, a deemed supply, an excluded transaction alike), not an advance, not written off; otherwise `422
credit_note.references.N.invoice_id: invalid`. Their numbers and dates are taken from the invoices.
The note must be dated on or after every invoice it credits (`422 issue_date: before_original`). Not with lines
returning a fixed asset or an advance (they correct their one invoice). The XML has a `BillingReference` each;
the PDF lists them under *Original invoices*. In the transaction that issues it the credit settles the original first, then the others in
order, while credit is left. A note that an earlier version issued without coming to settle it is settled by the next
`POST /automation/run`, once: not when its credit was ever applied or refunded, and not in a closed or filed period.

**An invoice credited in parts.** VAT is rounded per document (Executive Regulation Art. 61), so the parts can round to a
fils more or less than the invoice's VAT. On issue each credit note keeps 5% of its net unless the VAT then left on the
invoices would be more than a fils away from 5% of the net left; the note that credits the rest of the net takes the VAT
that is left (`credited_vat`): 2 × 10.50 with VAT 1.05 is credited as 0.53 and 0.52, and nothing stays open. The
difference stays within the 0.02 PINT AE accepts (aligned-ibrp-s-09). The lines keep their 5% (BTAE-08), and the document
prints the difference as *VAT rounding difference* (`totals.vat_rounding`) between the category's VAT and the total.

The net of each line is rounded too: 3 × 10.25 less 5% is 29.21, one alone 9.74. The note that takes back the last units
of a VAT category takes the net that is left, 9.73: it carries what the roundings of the lines and percentages add up to as
an allowance (reason code 95) or charge (ABK), *Rounding of the earlier credit notes*, and its lines stay as sold. An allowance entered on the
note itself is no rounding: it stays, and as much is left to credit. Anything else beyond what is left is refused, and the refusal says what is left. Margin-scheme
notes and notes of advances are not adjusted.

In another currency each note's VAT in AED (IBT-111) is its own VAT at the invoice's rate (Decree-Law Art. 69), and the VAT
on the difference it states (Executive Regulation Art. 60(1)(e)) is the same amount. So the notes of one invoice can add
up to slightly more or less than its VAT in AED: USD 1.00 of VAT at 3.6725 is AED 3.67, two notes of USD 0.50 are AED 1.84
each. The books and the VAT return take what each document states, and the difference stays in output VAT.

A credit note the customer raises under self-billing keeps the VAT it states, up to 0.02 from 5% of its net (and as much
beyond the VAT its invoice has left: it stays a credit); a larger
difference, or totals that do not add up, are refused (`409 totals_differ`).

When issuing a credit note, the invoice ID determines the number and date printed on the note.
If a request supplies just the number and date, an issued invoice of that customer with that number
still counts as a local reference. For a tax invoice issued elsewhere, enter `credit_note.previous_aed`,
the supply value in AED after all earlier corrections and before VAT. This amount must cover the
current reduction. The issued note keeps both values and the VAT on their difference (Executive
Regulation Art. 60(1)(e)). Check outside records for earlier credits against an external invoice.

## Batch numbers

A line's batches (docs/ITEMS.md "Batches, serials and bins", frozen on issue) reach the e-invoice as its batch
number (BTAE-24, `Item/ItemInstance/LotIdentification/LotNumberID`, MoF guidelines §12.2(15)): a line whose units
are all of one batch or serial number carries it. BTAE-24 occurs once per line, so a line of several batches
carries none, unless **Settings → Company → Branding & invoicing: E-invoices: one line per batch**
(`einvoice_batch_lines`, frozen with
the seller on issue) is on: the line is then written once per batch, at the same price and discount, when those
parts add up to its own net to the cent (else, by rounding, it stays whole without a batch number). The document,
its totals and the books do not change.

## Supporting documents

Files of Files can be embedded in the e-invoice (`attachments`, IBG-24): a delivery note, a timesheet, a signed
copy. At most 5 files (the invoice's own PDF, `embed_pdf`, counts as one) and 5 MB in all; PDF, PNG, JPEG, CSV or
Excel (the types of ibr-cl-24 Files keeps). On issue each is checked (`attachments.N: invalid` a file this member
does not see; `file_type`; `attachments: too_large`) and frozen: its version and SHA-256 (`embedded`). The XML has
an `AdditionalDocumentReference` each with the file in base64 (`EmbeddedDocumentBinaryObject`, its `mimeCode` and
`filename`); the copy a live provider took is archived with them inside. A file changed or removed after issue
makes the XML refuse to generate (`409 attachment_missing`) until it was sent.

## Paid amount

A document paid when it is issued, such as a sale to a business paid at the till, states it: `PrepaidAmount`
(IBT-113) and the rest as `PayableAmount` (IBT-115; MoF mandatory fields v1.1 field 34: "the outstanding amount"),
with no due date when nothing is due (ibr-127-ae). Only payments recorded with it on issue count (`prepaid`, frozen
then): one recorded later does not change the e-invoice already issued. An advance deducted on a final invoice keeps
the App. 5 approach (a deduction line, above), not the paid amount.

## Reverse charge statement

A tax invoice for a supply on which the recipient accounts for the tax must carry "a statement that
the Recipient is required to account for Tax, and a reference to the relevant provision of the
Decree-Law" (Executive Regulation, Cabinet Decision 52/2017 as amended, Art. 59(1)(l); checked against
the Ministry of Finance's consolidated text of October 2026 on 11 December 2026). Every invoice and
credit note with reverse-charge (`AE`) lines prints, in English and Arabic, on the PDF and on screen:

> Reverse charge: the recipient is required to account for the VAT on this supply (Article 48(8) of
> Federal Decree-Law No. 8 of 2017).

The clause comes from the line's goods type (BTAE-09): `DL8.48.3.x` (oil, gas and hydrocarbons) is
Art. 48(3), `DL8.48.8.x` (precious metals and stones and jewellery: gold, silver, palladium, platinum, diamonds, pearls,
rubies, sapphires, emeralds, Cabinet Decision 127/2024; electronic devices; metal scrap, Cabinet Decision 153/2025;
named by Cabinet decision under Art. 48(8)) is Art. 48(8); a document with both prints both. PINT AE has no document-level note
for it, but each line has IBT-185, "a textual statement of the reason ... why no VAT is being charged"
(`Item/ClassifiedTaxCategory/TaxExemptionReason`): the XML puts the English statement there on every
reverse-charge line, which the official Schematron accepts.

Issuing a reverse-charge line needs the buyer's written declarations, received before the date of supply (for metal
scrap, those of this supply), and its registration verified with the FTA's tool by then; otherwise the supply is
standard rated ([TAX-FILING.md](TAX-FILING.md#domestic-reverse-charge)).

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
- its tax date is when the increase was identified (`debit_note.event_date`, defaulting to issue).
  It lands in that period's return, in the same boxes as any sale. It is a receivable of its own in the ledger
  (`AR`) and a positive line in the FAF supply listing;
- it can only reference an issued invoice of the same customer (`422
  debit_note.original_invoice_id: invalid`).

A **supplier debit note** is recorded as a purchase marked *Debit note* (the document picker of the
purchase form), with the supplier invoice it raises; it counts like any purchase. A received PINT AE
invoice that references an earlier invoice is recognised as one when it is converted.

## Validation

Every draft is validated on save, with the code lists of the current PINT AE release (`backend/src/codelists.rs`, generated by
`scripts/codelists.sh` from the official genericode files): currencies ISO 4217 (ibr-cl-04), countries ISO 3166-1
(ibr-cl-14, every address), units UN/ECE Recommendation 20 with Recommendation 21 (ibr-cl-23; items and lines; the
editors offer the 30 most used) and Peppol endpoint schemes (EAS, ibr-cl-25). Before a number is assigned,
`pint_ae::check` re-validates the document against the UAE rules (seller TIN/TRN, buyer identifiers and endpoint,
reverse charge buyer TRN, IBAN for credit transfers, deliver-to, beneficiary, and that a summary, deemed-supply or
margin-scheme document is never wholly exempt or out of scope, ibr-157-ae; for a consumer only the VAT rules above;
under the legacy release also what 1.0.4 asks, [PINT AE versions](#pint-ae-versions)) and returns field-level errors
that the editor highlights.

Run the official artefacts of both releases against generated documents:

```bash
./scripts/validate-pint-ae.sh
# PINT AE 1.0.5
# ok    attachments-invoice.xml
# ok    batch-invoice.xml
# …     (44 samples, one per scenario)
# PINT AE 1.0.5: 1020 documents (44 samples, 976 flag and category combinations), 0 failed
# PINT AE 1.0.4
# …
# PINT AE 1.0.4: 1068 documents (44 samples, 1024 flag and category combinations), 0 failed
```

The samples (`pint_ae::tests::samples`) cover every scenario above: each transaction flag, buyers not on Peppol
and abroad, deliver-to and triangular sales, free-zone beneficiaries, deemed supplies to a business and to a
person, a seller not registered for VAT (`480` with the TIN as IBT-032), `81` and volume-discount credit notes, a
government buyer (`CD`) paying by cheque, self-billing with the supplier's IBAN, discounts and charges on the whole
document (standard-rated, exempt with its code, an out-of-scope fee, in a foreign-currency credit note), a final
invoice referencing its advance, a credit note for two invoices, batch numbers (one line, and one line per batch),
a sale paid at the till and embedded attachments. The **matrix**
(`pint_ae::tests::matrix`) builds every combination of the eight transaction flags with each tax category, as an
invoice and a credit note, to a buyer in the UAE and abroad, and keeps those the draft validation and the
pre-issue check accept: the Schematron must accept them all, so `check` never lets through what the ASP would
refuse. Samples and matrix are issued under each release (`samples_in`, `matrix_in`; under 1.0.4 with what it asks
beyond 1.0.5, such as service accounting codes) and validated against that release's artefacts. The script downloads
and caches, at pinned checksums, the OASIS UBL 2.1 XSD, the OpenPeppol PINT AE Schematron of both releases
(`PINT-UBL-validation-preprocessed`, `PINT-jurisdiction-aligned-rules`; the PINT AE Self-Billing artefacts of the
same release for self-billed documents) and Saxon-HE, and runs each validator once per folder. It fails on any XSD
error or any fatal assertion of either release and prints a count per release. CI runs it on every push.

## PINT AE versions

Fiscenvo supports the **current** PINT AE release and the **previous** one as **legacy**: today 1.0.5 (17 November
2026, <https://docs.peppol.eu/poac/ae/v1.0.5/>) and 1.0.4 (29 July 2026, still at the specification's home
<https://docs.peppol.eu/poac/ae/>). Public validators and some providers still run 1.0.4, and 1.0.5 changed what they
accept. **Settings → E-invoicing → PINT AE rules version** (owner or admin, `PUT …/einvoicing/profile`
`pint_rules: current | legacy`, audited as `einvoicing.profile_updated`, kept in backups) chooses the one your
provider validates; current is the default. A document follows the setting when it is issued and keeps its release
(`pint_version` on the invoice): its XML downloads the same after the setting changes, and correcting a refused
e-invoice takes the release set then, often the reason it was refused. When the next release comes out it becomes
current and 1.0.5 legacy; 1.0.4 is then no longer offered (`pint_ae::VERSIONS`, `scripts/validate-pint-ae.sh`).

Where a field is allowed by both releases it is written under both, so most documents are valid under either. The
differences, from the 1.0.5 release notes and a rule-by-rule comparison of the two sets of Schematron, code lists,
semantic model and syntax binding (billing and self-billing alike):

| 1.0.5 change | What 1.0.4 asks | Current (1.0.5) | Legacy (1.0.4) |
|---|---|---|---|
| ibr-185-ae removed, ibr-186-ae relaxed (Change 6) | services (`S`) and goods with services (`B`) carry a Service accounting code (BTAE-17, `Item/AdditionalItemIdentification/ID`, scheme `SAC`, ibr-189-ae) | written when given | required: `lines.N.service_code`. 1.0.4 published no list of codes (BTAE-17-2, the list version, has no list either), so any code of up to 50 characters is taken; items keep it and lines copy it |
| ibr-180/183-ae and ibr-101-ae except 9900000098/99 (Change 20) | a buyer registration (IBT-047) under a 0235 endpoint has its UAE type (BTAE-16) even on the predefined endpoints | a registration abroad goes without a type (MoF guidelines §18.2) | `customer.legal_id_type` required: choose the type closest to the registration (a company number abroad: Commercial/Trade licence with its registry as authority) |
| ibr-168/169-ae test the exemption code (Change 13) | an exempt document-level discount or charge has a reason code (IBT-098/105) | the exemption code, and the reason code when given | both: `adjustments.N.reason_code` required |
| aligned-ibrp-ae-06/07 (Change 8) | a reverse-charge discount or charge states a rate of 0 | 5 | 0 (the breakdown, aligned-ibrp-ae-08, does not depend on it) |
| ibr-006-ae, code DL8.48.8.3 (Change 7) | no metal scrap among the reverse-charge goods | accepted | refused: `lines.N.rc_goods_type` `pint_legacy` |
| ibr-cl-25, EAS 9960 (PINT 1.1.4) | no Taiwan UBN endpoint scheme | accepted | refused: `customer.peppol_endpoint` `pint_legacy` |
| ibr-149-ae (Change 3) | a buyer on a 0235 endpoint that is neither `1…` nor `9…` has its TRN | its legal registration | both: `customer.trn` required |
| ibr-147/131/146-ae in exact decimals (Change 24) | line nets and percentage discounts or charges in floating point: 347.5 × 0.35 = 121.625 is 121.62 there, 50% of 1.15 is 0.57 | written as computed | a line 1.0.4 would compute differently is refused (`lines.N.unit_price` `pint_legacy_rounding`: change the quantity or price); a discount or charge it would compute differently is written without its percentage and base (both optional) |
| BTAE-06 removed, IBT-008 bound (Change 1) | the frequency of billing is bound to `InvoicePeriod/Description` but validated in `DescriptionCode` | `DescriptionCode` | both |

The other changes do not touch what Fiscenvo writes: rules 1.0.5 made stricter that its documents already meet
(ibr-122-ae no `Z` on a 480/81, ibr-123/145-ae one line VAT category, ibr-128/132/143/144-ae address and TRN contexts,
ibr-177-ae seller tax identifier on every document, ibr-183-ae no type `CL`, ibr-198-ae one credit note reason, ibr-sr-64
to 70 cardinalities, decimals by currency precision in ibr-091/121-126 and ibr-co-10 to 16, where amounts are always
rounded to 2 decimals), processor-error fixes (aligned-ibrp-s-08, ibr-102/010/012-ae), rules on elements never written
(payee ibr-017/105/106 and ibr-sr-19, tax representative ibr-056 and ibr-sr-57, ibr-113 for 0208, ICD 0249-0251), the
AETaxCat code list's `N` (a Greek capital Nu in the 1.0.4 file; the rules always used the Latin N), cardinalities and
wording in the data model (Changes 21, 22, 28, 31, 32, 34) and new or corrected examples.

## Connecting an ASP

Configure in **Settings → E-invoicing** (owner/admin). Credentials are encrypted with the company key.

| Provider | Use |
| -------- | --- |
| `none` | Default. XML can still be downloaded and uploaded manually to any ASP portal. |
| `sandbox` | Built-in simulator: marks documents as accepted without transmitting anything. For demos and training: what it accepts still counts as not sent ([Transmission](#transmission)). |
| `acube` | Native adapter for [A-Cube](#a-cube-acube) (accredited ASP). |
| `flick` | Native adapter for [Flick Network](#flick-network-flick) (accredited ASP). |
| `http` | Generic bridge protocol below. Implement it in a thin adapter in front of your ASP's API, or ask the ASP to support it. |

The secret (API key or password) is write-only. It stays only with the provider, URL and account it was
saved for: changing any of them needs the secret again. **Test connection** (owner/admin,
`POST /api/companies/{cid}/einvoicing/test`) signs in with the saved credentials and reads the account;
nothing is sent. Every adapter goes through the same outgoing-request guard as the bridge: public `https`
hosts only (unless `ALLOW_INSECURE_ASP`), no redirects, a 30-second timeout, the data-residency allowlist,
and secrets never in logs or error messages. The endpoint URL is a plain address: one with a user name or
password, a query or a fragment is refused (`422 endpoint_url: invalid_url`; it would swallow the paths added to
it), and a failed call says only what kind of failure it was (timed out, no connection), never the URL. A
provider's document reference goes into a path as one percent-encoded segment; `.` or `..` is refused.

Native adapters send the PINT AE XML Fiscenvo generates as is. A provider's answer becomes our state like
this: a refusal by its XML schema or PINT AE Schematron check → *rejected* with its reasons ([correct
it](#correcting-a-refused-e-invoice)); a final failure → *failed*; the buyer's ASP accepting it → *accepted*;
anything still in progress → *submitted* (the automation run checks again; **Refresh** asks now). Where the
provider tells them apart, the delivery to the buyer and the reporting to the FTA are kept as well ([Delivery
and reporting](#delivery-to-the-buyer-and-reporting-to-the-fta)). Errors that say nothing about the document
(sign-in refused, provider down, an answer lost on the way) show `424 asp_error` and queue the document for
another attempt; sending again is safe, as each adapter says below.

### A-Cube (`acube`)

[A-Cube](https://docs.acubeapi.com/documentation/gov-ae/) is on the MoF list as Platform ACube Technologies
LLC (A-Cube). Its UAE API is public ([OpenAPI](https://docs.acubeapi.com/openapi/gov-ae-api.json)) and has a
free [sandbox](https://docs.acubeapi.com/documentation/gov-ae/environments/sandbox).

- **Settings**: environment (production `https://ae.api.acubeapi.com` or sandbox
  `https://ae-sandbox.api.acubeapi.com`), the A-Cube account email and password. Onboard the company (its
  TIN) in A-Cube first; a [sub-account](https://docs.acubeapi.com/documentation/gov-ae/legal-entities/sub-accounts)
  that sees only this company limits what the password can reach.
- **Sign-in**: `POST https://common.api.acubeapi.com/login` with the email, password and environment returns a
  24-hour JWT ([authentication](https://docs.acubeapi.com/documentation/common/authentication)). Fiscenvo
  keeps it in memory for 23 hours, for the endpoint, account and password it was given for (a changed
  password signs in again), and signs in again once if A-Cube ends the session early (HTTP 401). Nothing of it
  is stored.
- **Submit**: `POST /invoices` (or `/credit-notes` for a credit note) with the XML. A-Cube has no
  idempotency key, so Fiscenvo first looks for the same number among the issuer's outgoing documents
  (`GET /invoices?direction=outgoing&tin=…&itemsPerPage=100&page=…`) and takes that document instead of sending
  it twice. A first hand-over reads the latest page; a retry after a hand-over that went unanswered, or whose
  server stopped before it could record the answer, pages on,
  newest first, until it finds the number, the list ends or a whole page is older than the document (at most 50
  pages; beyond that it sends nothing and asks you to look in A-Cube). A-Cube documents no order for this list,
  so only retries depend on it, and a page counts as newest first only when its first document is dated
  strictly later than its last (`invoiceDate`, a credit note's `creditNoteDate`): a page of one day, or
  without dates, never ends the search. One the buyer's ASP rejected does not count: a corrected document goes
  again under the same number.
- **Status**: `GET /invoices/{uuid}` (then `/credit-notes/{uuid}`). Per A-Cube's
  [lifecycle](https://docs.acubeapi.com/documentation/gov-ae/documents/lifecycle), `accepted` and `rejected`
  (the buyer's ASP's answer) are final; A-Cube retries `sending_failed` and `delivery_failed` itself, so they
  stay *submitted*. `400`/`422` on submit → *rejected* with the violations. Delivery: `delivered`,
  `accepted`, `rejected` as A-Cube says, anything else pending. Reporting: A-Cube sends no event for tax
  reporting and keeps it apart from the document's status, so Fiscenvo asks for the Tax Data Document
  (`GET /invoices/{uuid}/tdd`) until it is there: then *reported*, and the TDD is kept in the [record](#records).
  Reporting is pending from the hand-over on, also when the buyer's ASP has accepted the document already. An answer
  with another document's `uuid` is an error (`424`) and changes nothing.
  Only an XML document counts as the TDD: a proxy's or firewall's page in its place (HTML, even with `200`)
  leaves reporting pending, and a `401` there signs in again, as on any other call.
- **Received documents** (Settings → E-invoicing, *Bring in the e-invoices the provider receives for you*):
  `GET /invoices?direction=incoming&tin=…` and `/credit-notes?…`, then `GET /{invoices|credit-notes}/{uuid}/source`
  for each new one's XML. The inbox remembers the list and page when it reaches the fetch limit.
  A page of known documents does not end the scan. After both lists it restarts at page one to catch new
  arrivals and changes in page order. Each fetch reads up to ten pages
  ([INBOUND.md](INBOUND.md#from-the-provider)). The same document under a second A-Cube reference is matched by its
  UUID and sender, kept once and its new reference remembered, so it is not downloaded again.
- **Registration at A-Cube** (Settings → E-invoicing, owners and admins; `GET …/einvoicing/registration`): the
  company's legal entity as A-Cube holds it, found by TIN among the account's (`GET /legal-entities`, the OpenAPI's
  `LegalEntityOutput`): its onboarding status (`Reserved`, `Pending`, `Active`, `Inactive`), whether it is enabled,
  the legal name and VAT TRN A-Cube took from EmaraTax, the Peppol capabilities it publishes for receiving, and when
  it last published them. A legal name or TRN that differs from the company profile is named (a VAT TRN A-Cube
  lacks while the company is registered too; a VAT group member's is compared with the group's TRN, which its
  e-invoices carry): after a change of registered data the FTA confirmed, it shows whether A-Cube has it. *Publish on Peppol again*
  (`POST …/einvoicing/registration/sync`, an admin, token `full`, audited `einvoicing.capabilities_published`)
  calls A-Cube's `POST /legal-entities/{uuid}/sync`, which pushes the current capabilities to the Peppol SMP.
  A-Cube's API offers no way to send it changed registered data: those reach it from EmaraTax.
- **Terms**: A-Cube publishes no API terms that restrict client software; its
  [partner programme](https://www.acubeapi.com/en/partners) and [privacy policy](https://www.iubenda.com/privacy-policy/43171605)
  are public. Pricing for production is by agreement with A-Cube.

### Flick Network (`flick`)

[Flick](https://docs.flick.network/global-einvoicing/uae-einvoicing) is on the MoF list as Flick Network
L.L.C. Its UAE API is public
([reference](https://developer.flick.network/api-references/regional/uae/reference),
[OpenAPI](https://developer.flick.network/openapi-files/regional/uae-api-references.yaml)).

- **Settings**: the API URL Flick assigns to the account (the OpenAPI file says "the one shared with you";
  the documented sandbox is `https://sb-ae-api.flick.network`), the company's participant id (a UUID) and an
  API key (`flick_ae…`) that may act for it.
- **Submit**: `POST /v1/participants/{participant}/documents/native?no_error=true` with the XML and the key in
  `X-Flick-Auth-Key`. Flick refuses a number it already holds; with `no_error` it answers `200` with that
  document instead, so a retry after a lost answer records the original and never files twice.
- **Status**: `GET /v1/participants/{participant}/documents/{id}`. `completed` → *accepted*; `failed` →
  *failed* once the FTA-reporting or delivery track has settled without success (until then Flick is
  retrying, so it stays *submitted*); the first live errors are shown. Each track is kept too: delivery
  `delivered` (the recipient's Message Level Status: accepted), `failed` and settled (rejected),
  `not_required`; reporting `reported` (with `reporting_reference` when Flick gives one), `failed` and settled,
  `not_required`; anything else pending. An answer about another document or without a status (a proxy's
  page, a cut-off body) is an error (`424`) and the stored state stays. `400` on submit → *rejected* with the
  rule ids.
- **Test**: `GET /v1/participants/{participant}`.
- **Received documents**: the incoming event feed `GET /v1/participants/{participant}/events?direction=incoming`,
  each `document.received` with `GET …/documents/{id}/xml?raw=true` (the document as received, in its Standard
  Business Document envelope, which Fiscenvo opens). The first request of a fetch acknowledges the position the
  previous fetch stored (`ack_cursor`), after what it gave was stored; the others only read on (`cursor`).
- **Participant lookup** (*Check on Peppol* on a customer): `GET /v1/peppol/lookup/{scheme:value}`, answered
  from the SML and SMP; `data.is_registered` sets the customer's e-invoicing status.
- **Terms**: Flick's [terms and conditions](https://www.flick.network/en/terms-and-conditions) (updated
  23 October 2024) say nothing about the API; they forbid reproducing or reverse engineering Flick's own
  software, which a client of its published API does not do.

### Providers without an adapter (checked 12 December 2026)

| Provider | On the [MoF list](https://mof.gov.ae/en/about-us/initiatives/einvoicing/einvoicing-accredited-service-providers-asps/) | Why there is no native adapter |
| -------- | --- | --- |
| Avalara | Yes (Avalara Gulf Technologies LLC) | Docs are public ([E-Invoicing API](https://developer.avalara.com/products/e-invoicing/)), but the [Site Terms](https://legal.avalara.com/#siteterms) "Developer Tools" clause forbids using them "to build or provide a competitive product or service" (Fiscenvo itself generates PINT AE and prepares VAT returns) and puts conditions on open-source licensing; the sandbox needs a Technology Partner or Not-for-Resale agreement ([sandbox access](https://developer.avalara.com/products/e-invoicing/integration-guides/elr/tlh8792062576116/)); the UAE mandate id is not in the public docs. |
| Pagero | Yes (Pagero Gulf FZ-LLC) | Docs are public ([REST APIs](https://pagero.github.io/partners/apis/)), but REST access is "only recommended for partners" with client credentials Pagero issues per partner ([guidelines](https://pagero.github.io/partners/partner-integration-guidelines/)); the HTTPS channel needs a setup ordered from Pagero ([HTTPS](https://pagero.github.io/communication/advanced/https/)). No public terms for third-party clients. |
| EDICOM | Yes (EDICOM Middle East Services) | No public API documentation for the UAE service. |
| Comarch | Yes (Comarch Middle East FZ LLC) | No public API documentation ([UAE page](https://www.comarch.com/trade-and-services/data-management/e-invoicing/e-invoicing-in-uae/)). |
| TronStride (Aigentrix) | Yes (TronStride FZC) | Docs are public ([API](https://tronstride.com/api-docs/)), but the answer of the raw-XML endpoint is not documented (the sample is the invoice itself), it has no idempotency for raw XML, and no terms are published. |
| Storecove | No | Not on the MoF list. |
| Sovos | No | Not on the MoF list; UAE details are in gated docs ([UAE guide](https://docs.sovos.com/en/e-invoicing/compliance-network-implementation-guide/united-arab-emirates/about-compliance-in-united-arab-emirates)). |

Every other ASP works through the `http` bridge.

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

**Participant lookup** `GET {endpoint}/participants/{scheme:value}` (optional; *Check on Peppol*) answers
`{ "is_registered": true | false }` from the Peppol SML/SMP.

**Received documents** `GET {endpoint}/inbox?after=<cursor>` (optional; [INBOUND.md](INBOUND.md#from-the-provider))
answers `{ "documents": [{ "id": "asp-reference", "xml": "<Invoice…>", "received_at": "optional RFC 3339" }],
"next": "cursor" }`, oldest first, a page of at most 64 MB, each document at most 10 MB (a larger one is listed as not
brought in); an empty list means up to date. Fiscenvo
sends the last `next` it stored, so the bridge may forget what it gave before it. A document with absent or blank
XML, or an invalid or missing `id` (including one over 1,024 bytes), is not brought in and stops no other: the pages after
it are read on, and later fetches ask again from the page it is on until it comes, or until one of them has read ten pages from that one on. A `next` over 1,024 bytes is ignored.

Submit and status return JSON:

```json
{ "id": "asp-reference", "status": "submitted | accepted | delivered | rejected | failed", "message": "optional detail",
  "exchange_status": "optional: pending | delivered | accepted | rejected | not_required",
  "reporting_status": "optional: pending | reported | failed | not_required", "reporting_reference": "optional",
  "uuid": "optional: the BTAE-07 UUID of the document the bridge holds under id" }
```

The `id` may stay the same for every version of a number (the bridge's own reference, the number itself): a
submit is about the version its `Idempotency-Key` names. A bridge that still holds the number with an earlier
version and did not take this one answers that version's `uuid`; a `uuid` other than the one submitted records the
document as refused ("credit and re-issue"), and nothing is archived as sent. A-Cube's and Flick's references are
their own per document, so for them a reference an earlier version was answered with says the same.

A status reply naming another reference or UUID fails with `424 asp_error`. The current state and archive
stay intact. A status reply may leave out `id` and `uuid`, or give them as `null`. Refresh checks the provider URL and account as well as environment and provider for transmissions
with a saved service identifier. A bridge may move: documents under way are asked for at the endpoint URL set up now, and
after a change of it (more than a last slash) only a status reply that names the document's `uuid` counts, as another
service may use the same `id` for another document. So a bridge that is to move must answer `uuid`; without it the documents keep their state and the
check fails with `424 asp_error`. Earlier records without that identifier use the provider information they hold.
A correction checks the buyer's reverse-charge declarations and verification again. A change to whether
the supply was internal to a VAT group requires credit and reissue (`409 group_treatment_changed`).

The three optional fields tell the delivery to the buyer and the reporting to the FTA apart; a bridge that
leaves them out still works, and its documents show both as not stated.

- `2xx` with a JSON object carrying `id` → state from `status` (`delivered` is shown as accepted).
- `4xx` with a JSON object on a submit → the document is marked *rejected* and `message` is shown to the user, except
  `401`, `403`, `408` and `429`: a refused key, a timeout or a rate limit says nothing about the document, which is
  queued as below. So is a `4xx` without a JSON object: a gateway's own page while the bridge is away.
- On a status check only a `2xx` with one of the statuses above is an answer: a `4xx` there (a wrong route, a
  reference the bridge no longer keeps) or an answer without a status is an error (`424`) and the stored state
  stays, so an accepted document is never refused, nor made submitted again, by a status check.
- Anything else (`5xx`, a redirect, a `2xx` that is not JSON or has no `id`) or network errors → the user sees
  the error (`424 asp_error`) and the document is *queued*: the automation run sends it again
  ([Transmission](#sending-on-issue-the-queue-and-retries)). The `Idempotency-Key` makes retries safe.
  A document recorded as submitted without a reference (older versions) can be submitted again.

More native adapters are welcome as contributions, for ASPs whose API documentation is public and whose
terms allow a published client: implement them in [`backend/src/asp.rs`](../backend/src/asp.rs).

## Transmission

What the mandate counts is an e-invoice issued and transmitted through an accredited provider (MD 243/2025
Art. 6(5) and (7)): within the VAT timeline, and in any case within 14 business days of the transaction (Art.
6(5) as replaced by MD 197/2026). After a terminal refusal, the deadline check uses the time the provider
takes the new transmission. A status refresh keeps that time. The earlier attempts remain in the history.

### Live, test and sandbox

Every answer records the provider and where it went: `live` (an ASP's production service), `test` (A-Cube's
sandbox host, or Flick's documented sandbox `https://sb-ae-api.flick.network`, however the URL writes the host:
in capitals, with its default port or a path) or `sandbox` (the built-in
simulator; documents recorded before this was kept count as sandbox when their reference starts with
`SANDBOX-`). Only a live transmission makes a document *sent*: the VAT return's `einvoice_not_sent` check, the
list filters and the **Services** onboarding step (done only with a live provider) all read it that way. A
document validated in the sandbox or a test service is sent once more, under the same number and UUID, once a
live provider is set up; a live transmission is final (`409 Already submitted`).

### Sending on issue, the queue and retries

- **Send e-invoices as soon as they are issued** (Settings → E-invoicing, owner/admin, `auto_submit`): every
  e-invoice is handed over the moment it is issued: by hand, by a recurring schedule, at a till for a
  business buyer, by a marketplace settlement, self-billed documents and credit notes alike. A consumer's
  simplified tax invoice never is, nor a document brought over from another app. Issuing never fails because
  of the provider.
- **The queue.** A hand-over the provider does not answer (unreachable, `5xx`, an unusable reply) leaves the
  document *queued*, with the attempt logged (time, outcome, the provider's words; the latest 20 are kept: the
  evidence of an outage, MoF E-invoicing Guidelines App. 3 §15.3). The automation run (`automation/run`, which
  runs whenever a member opens the app; the server holds no company key to do it alone) sends queued documents
  again, oldest first, 5 minutes after a failed attempt, then 10, 20, 40… up to every 6 hours. A provider that
  still does not answer ends that run's hand-overs, so an outage costs one timeout per run. The queue is in the
  database (`invoices.einvoice_status`, `einvoice_next_at`, plaintext so the run can find it): a restart keeps
  it. A retry sends the same XML with the same `Idempotency-Key`, and A-Cube and Flick recognise a number they
  already hold, so a document is never filed twice. A lease keeps a click, a bulk send and the automation run
  from sending one document at the same moment (`409 einvoice_busy`).
- **Checks.** While the provider has not finished (status *submitted*, delivery or reporting pending), the
  automation run asks again (under the document's lease, as a hand-over: `409 einvoice_busy` meanwhile), more
  rarely as the document ages (a quarter of its age, from 10 minutes up to 12
  hours), for 30 days after the provider took it. An answer that says nothing new writes nothing: no new
  version, no amendment. Documents submitted before this release are checked once they are refreshed or changed.
- **Status webhooks: applied at once** (Settings → E-invoicing, *Apply provider status at once*, Flick and A-Cube,
  owner only; optional). Without it the checks above are the source of status. With it the provider tells
  the server which document changed and the server asks the provider about it at once, through the same check
  (`refresh`, under the document's lease: `409 einvoice_busy` meanwhile, so never two writers at once; a busy
  document is tried again after 5 and 10 seconds). Nothing in the webhook is believed but *which document*: the
  status comes from the provider's own answer, so a forged or replayed event can at worst cause one more check.
  - **What it needs.** The server holds no company key, so the owner grants one, as for Stripe's pay page: the
    company key sealed to a token of its own whose secret is wrapped under the operator's `PLUGIN_KEY`
    ([SECURITY-MODEL.md](SECURITY-MODEL.md), "E-invoice status webhooks"). Only the owner turns it on, in a session
    of their own (admins see it and the address; API tokens never reach it); without `PLUGIN_KEY` it is refused
    (`409 background_unavailable`). It acts with the owner's role capped at accountant and only for this: opening a
    document a webhook names, asking the provider and recording the answer. Audited as `einvoice.webhook_granted`,
    `einvoice.webhook_secret_updated` and `einvoice.webhook_revoked` (identifiers only).
  - **Ends.** Turning it off deletes the sealed copy and rotates the company key. Another provider, endpoint URL or
    account revokes it as well (`reason: provider_changed`), a replaced `PLUGIN_KEY` revokes it at start-up, and so
    does the owner who granted it leaving the company, stepping down from owner (`reason: owner_left`, the company
    key rotates) or being made to change their password (`reason: password_change`): the setting then shows it off,
    for another owner to grant again. A rotated company key keeps it (the sealed copy is re-sealed, as every token's);
    a backup does not carry it (restored companies grant it again).
  - **Address and secret.** The settings show the address to give the provider:
    `https://<server>/api/einvoice-hooks/<flick|acube>/<company>/<secret>`, where the secret is derived from
    `PLUGIN_KEY` and the grant (a new grant makes a new address; only owners and admins see it). The owner pastes the
    provider's webhook secret, which is write-only and kept encrypted under `PLUGIN_KEY` so it is checked before the
    company is opened. Unknown or revoked addresses answer `404`, a bad signature or token `401`, anything else
    `202` (or `200` for an event already taken); bodies above 64 KiB are refused, 120 calls a minute per company to its address (calls to another address use none
    of them).
  - **Flick** signs each delivery: `X-Flick-Signature: sha256=<hex HMAC-SHA256 of the raw body>` under the
    subscription's signing secret (`whsec_…`, shown once when the subscription is made or its key rotated:
    [API reference](https://developer.flick.network/api-references/regional/uae/reference), *Webhooks*). In Flick,
    create a subscription with the address for `document.completed` and `document.failed` (or the stage events
    `document.reporting.*` and `document.exchange.*`, not both levels), then paste its secret. The signature is
    checked over the raw body in constant time before anything is parsed. Flick's reference does not say whether
    the HMAC key is the secret as shown or the 256 bits it encodes, so either is accepted. Used from the body: `id`
    (deduplication) and `data.document_id`; `document.received` (`direction: incoming`) is left to the inbound
    feed.
  - **A-Cube** signs nothing for its UAE service and authenticates event destinations with a shared token only
    ([Securing webhooks](https://docs.acubeapi.com/documentation/gov-ae/webhooks/security)). Because a webhook only
    names a document, that is enough: in A-Cube, create event destinations (`POST /event-destinations`) for
    `invoice.outbound` and `credit_note.outbound` with the address as `target`, `"authType": "header"`,
    `"authKey": "X-Auth-Token"` and a token of your own (16 to 256 characters) as `authToken`, and paste the same
    token here; it is compared in constant time. Used from the body: `eventId` and `invoiceUuid` or
    `creditNoteUuid` (`documentId` in destinations made before 20 November 2026,
    [Webhook Event Types](https://docs.acubeapi.com/documentation/gov-ae/webhooks/types)); `*.inbound`,
    `document.received` and `legal_entity.*` are ignored.
  - **Finding the document.** Both providers deliver at least once: an event `id` is taken once per company (kept
    30 days). The document is found by the provider's reference, through a SHA-256 of it kept next to the sealed
    document (`invoices.einvoice_ref_hash`), in the company of the address only; a document of another company or
    of none is ignored and logged without content. Turning the webhooks on fills that hash in for every document
    already at the provider (the owner's session has the key; counted in `einvoice.webhook_granted` as `indexed`), so
    one handed over before is found at once too. The document is first marked for the next automation run, then checked at once in the background
    (the provider is answered without waiting): whatever stops the check (the provider down, the document busy, the
    granting owner gone), the automation run asks.
- **Several at once.** Invoices → filter *E-invoices to send* → **Send n e-invoices** (`POST
  /einvoices/submit`): not sent yet, queued, or validated only in a sandbox or test service.
- **Alerts.** A refusal (*rejected*, *failed*) in the live environment emails the owners and admins
  (`einvoice.rejected`); the bell shows the documents refused and those queued, linked to the list filtered on
  them.

### Delivery to the buyer and reporting to the FTA

In the five-corner model the supplier's ASP delivers the document to the buyer's ASP (corner 4) and reports its
tax data to the FTA (corner 5), and forwards the FTA's confirmation (Guidelines §5.1 steps 4–10, App. 4
§16.2.4). The document keeps both tracks apart from its status:

| Track | Values |
| ----- | ------ |
| Delivered to the buyer | `pending`, `delivered`, `accepted` (the buyer's ASP's Message Level Status), `rejected`, `not_required` (a predefined endpoint 9900000097–99: reported only, no buyer to deliver to) |
| Reported to the FTA | `pending`, `reported` (with the FTA's reference when the provider gives one), `failed`, `not_required` |

What the FTA has taken stays known: once *reported*, a later answer changes neither that nor the reference, the document
counts as transmitted, and it is neither corrected nor sent again under its number. When the provider says otherwise
later, its word is kept beside it (`reporting.contradicted`) and shown on the invoice: ask the provider, and correct an error
with a credit note.

Unknown stays unknown: a provider that does not say shows *Not stated by the provider*. Two days after a
document was sent without a confirmed report it shows *Unconfirmed*, and the VAT return lists sent documents
without that confirmation (`einvoice_not_reported`, info): the person must make sure the FTA has the tax data of
every e-invoice (App. 3 §15.3, MD 243/2025 Art. 6(6)).

### Deadlines and penalties

When an e-invoice is issued and e-invoicing applies to it (dated on or after the company's go-live, not to a
consumer, not excluded), it gets the last day to issue and transmit it (`einvoice_due`):

- a VAT registrant: a tax invoice 14 days from its date of supply (Decree-Law Art. 67(1)); a summary tax
  invoice 14 days after the end of the month of supply (Executive Regulation Art. 59(13)(b)); a tax credit
  note 14 days from the event it records (Art. 62(2)), its **date of the event** (the supply cancelled, the
  price reduced, the goods returned; the credit note's own date when not given); a self-billed document the
  same (both parties are registrants: MD 243/2025 Art. 9);
- anyone else, and a registrant's document that is no tax document (`480` and `81`: only exempt or
  out-of-scope lines, for which the VAT law sets no timeline): 14 Business Days (weekends and the [official
  holidays](TAX-FILING.md) skipped) from the Date of Business Transaction, the earlier of the date of supply
  and a payment already recorded (MD 243/2025 Art. 6(5) as replaced by MD 197/2026); 14 days for a Date of
  Business Transaction before 1 October 2026, when MD 197/2026 came into force.

For a [sale billed after filing](TAX-FILING.md#when-input-tax-is-recovered), the deadline runs from the date of
supply stated on the invoice. A standard tax invoice for 28 June is due on 12 July. Issuing it on 21 July is nine
days late (`issued_late_days`), even though its VAT counts in July's return.

The deadline is set on issue and never moves. The invoice list's **E-invoices late** filter, the bell and the
worklist (`GET …/einvoices/worklist`) show documents past it without a live transmission; the worklist also
counts those to send, refused and not confirmed by the FTA, and estimates the penalties at stake under Cabinet
Decision 173/2026: AED 100 for each document transmitted late or still not transmitted, by the month it became
late, at most AED 5,000 a calendar month for invoices and as much for credit notes; only documents dated from
the company's mandatory date count (voluntary e-invoicing is not penalised, nor an excluded transaction sent
voluntarily, nor the notes that follow it: MD 243/2025 Art. 4(3) as replaced by MD 197/2026). A document issued
while its date was thought to be before the go-live (the Revenue that puts the company in the first phase
entered, or booked, only later) has no deadline set: the worklist counts it with its deadline computed now, as
e-invoicing applied to it all along (the list filter and the bell follow the deadlines set on issue). Not confirmed
by the FTA means transmitted 48 hours ago or more without the FTA's receipt (MoF E-invoicing Guidelines App. 3
§15.3); a document sent by a version that did not keep the time of sending counts from its acceptance, else at
once, and is never counted as transmitted late. An
estimate, shown with its source: the FTA decides.

Separately, the VAT law's deadline for the tax invoice itself: issuing one more than 14 days after the date of
supply (a consumer's simplified tax invoice: on the date of supply), or a tax credit note more than 14 days
after its event, records the days late on the document and raises `invoice_issued_late` or
`credit_note_issued_late` in the VAT return (AED 2,500 a case: Cabinet Decision 40/2017 Table 3 items 4-5).
Documents issued before these checks existed carry no flag.

### Correcting a refused e-invoice

A document the provider refused before the buyer or the FTA had it (status *rejected*, or *failed* without ever
being accepted, delivered or reported) is corrected under its number (**Correct and resubmit**,
`POST …/einvoice/correct`, accountant+), once the provider is done with it: a *failed* transmission whose other
track is still pending may yet reach the buyer or the FTA, and Flick keeps the document and its number until
both tracks have ended, so it waits for that (`409 not_correctable`), and is not sent again as it is either.
When an earlier hand-over went unanswered and the refusal names no document of the provider's, the provider may hold this
version after all: correcting hands the same version over once more first, and goes on only if it is refused again. If
the provider takes or already holds it, its answer is recorded and nothing is corrected (`409 not_correctable`: credit
and re-issue instead); if it does not answer, the document is queued (`424 asp_error`).
The seller's (a VAT group member's with the group's TRN, as on issue), buyer's and principal's details are taken
again from their records (fix the customer's TIN or address there first), and so are a self-billed invoice's
supplier account (its supplier profile's IBAN, for a credit transfer), an invoice's payee account (the customer's
virtual account when it has an active one, [VIRTUAL-ACCOUNTS.md](VIRTUAL-ACCOUNTS.md), else the company's IBAN) and
the payment means rules (a deemed supply is paid by no means) and the PINT AE release now set ([PINT AE
versions](#pint-ae-versions)); each line's item name, type, HS code, service accounting code and GTIN and the
references can be changed,
and amounts, quantities, prices, tax categories and dates stay as issued (`422
as_issued`, the totals are checked equal). It gets a new UUID (BTAE-07) and is sent again at once. The previous
version stays in the amendment history and its XML in the record. A self-bill updates its linked purchase,
supplier details and XML in the same transaction before sending. The prior XML remains in the purchase's
file history. A supplier change requires fresh supply checks. Payments and coding stay in place. A closed
period blocks the correction, and an open payment batch blocks changing its supplier.

If a provider still holds the number and answers with the version sent before, the corrected document
is marked *rejected*. Its XML stays in the archive as an attempt. Check the original transmission before
issuing a credit and replacement. Fiscenvo identifies the earlier version by the reference for A-Cube
and Flick (theirs are per document), and for the bridge by the
`uuid` it answers ([Bridge protocol](#bridge-protocol-http-provider)): a bridge may give every version of a number one
reference, so its reference alone says nothing. A document that was never refused (not sent, or validated in a sandbox) is not corrected this way:
it may already have been printed or emailed as a tax invoice.

### Credit and re-issue

When an invoice disposes of a fixed asset, use a credit note for the actual change.
The replacement cannot take over that link, so the combined action is unavailable (`409 linked_invoice`).
It creates no draft or stock movement in that case.

The copy of a sales order's invoice bills the order in its place ([SALES-ORDERS.md](SALES-ORDERS.md#how-it-works)). Goods that
left on a delivery note stay with the customer: the reason is then `DL8.61.1.C` by default, and `A` or `D`, which bring goods
back, are refused (`422 reason_code: invalid`). The copy bills the goods the invoice took out of stock itself, so
their credit note must bring them back (`A` or `D`, else `422 reason_code: invalid`). An invoice with both kinds is not
re-issued in one step (`409 mixed_goods`): credit the delivered goods with reason `C` and the others with reason `A`, then
bill both again. The copy of a subscription's invoice stands for its period: a later change of
plan credits the copy.

An e-invoice the buyer has is corrected by a credit note (MD 243/2025 Art. 6(2)(d) for administrative or numerical
errors). **Credit and re-issue** (`POST …/reissue`) does both steps: a credit note for the whole invoice, issued at
once (reason `DL8.61.1.A` by default: the supply as invoiced is cancelled and invoiced anew), which settles what is still owed on it; and a
draft copy dated today, to correct and issue. The copy keeps the invoice's date of supply (Executive Regulation Art.
59(1)(f)) and its rate while that day lies in the VAT return of today: its VAT and revenue then count on that day, those of
the credit note on the day it is issued. When the day belongs to an earlier VAT return, or a return with it is approved or the
books are closed over it, the copy counts on its own date (it has no `supply_date` of its own); its PDF and XML still state the day of
supply (`supply_dropped`), and its exchange rate stays that of the supply (VAT Law Art. 69), so a paper correction moves no dirham.
Every further copy states the same supply date on the PDF, in the XML and on the customer's page, including for a
sale billed after filing. That day decides whether both parties belong to the same VAT group.
Without a filing calendar each month counts as a return of its own.
Such a copy counts wholly on its own date, as the credit note does: a service period it states is for the reader, and the
replaced invoice keeps the revenue of that period. It is no summary invoice, which must state its date of supply. The
copy is not counted as issued late for a supply the first invoice declared: its deadline runs from its own date. The two are linked (`replaces`, `reissued_as`); an invoice is re-issued once: it is
marked before its credit note is issued, so when the mark cannot be saved (the invoice kept changing meanwhile,
`409 invoice_changed`) nothing is issued and a retry never credits it twice. Where
the member's credit notes wait for approval ([PURCHASING.md](PURCHASING.md#approvals)) it is refused (`409
approval_required`): the credit note is then made and issued for approval on its own.

**The goods of a copy.** A copy issued with the goods its credit note takes back (the same items, quantities, batches and serial
numbers, at the same location; prices, bins and services do not matter) is a correction on paper. The first dispatch stands, at
its day and cost: neither the credit note nor the copy moves stock, cost of sales or Excise Tax (`moves_goods: false`, and
`dispatched_by` names the invoice that sent the goods). Goods returned later with a credit note of the copy come back at the
cost of that dispatch, and a project bears the cost when the copy's lines name it; tracking dimensions stay those of the first
invoice. Until the copy is issued, or when it is discarded, the credit note's goods are back in stock. Other goods come back with
the credit note and leave with the copy, on its date of supply, or today where that day is closed. The credit note also keeps its
return when its own day has closed, or a Corporate Tax return with it was approved, before the copy is issued: the same goods then
leave again with the copy, from the day they came back, and no Excise Tax is due a second time.

**A payment of the invoice it replaces** fits the new one on the day the money came, also before the new invoice's date:
undo the bank match (or delete the payment) on the old invoice and match or enter it on the new one. The old invoice
declared the VAT on it, so this is no advance. That holds from the old invoice's date of supply on and up to its total; more
than that before the new invoice's date is an advance (`422 date: advance_required`).

## Excluded transactions and VAT groups

An invoice can carry the reason it is excluded from e-invoicing (**More options → E-invoicing** in the editor,
`einvoice_excluded`; MD 243/2025 Art. 4(1)(a)–(j) as replaced by MD 269/2026): `sovereign`, `airline_ticket`,
`airline_ancillary`, `airway_bill`, `financial_services`, `tax_group`, `board_duties`, `non_taxable_individual`
or `import_agent`. There is no general override for (j). For (g)–(i), give the supporting record
(`exclusion_evidence`) and confirm the conditions applied on the supply date. The automatic (h) choice
uses the natural person's profile declaration. Board work excludes separate consulting. For (i) give
`customs_value_aed` and `customs_cleared_on` for the goods, including when invoicing only the agent's fee.
The clearance date controls the cut-off, even for an invoice dated later. Only a VAT-registered seller can choose (i). A
recurring schedule never repeats these facts: each of its drafts needs the clearance of its own consignment
([SALES.md](SALES.md#recurring-invoices)).

[MD 269/2026](https://mof.gov.ae/wp-content/uploads/2026/12/Ministerial-Decision-No.-269-of-2026-amending-MD-No.-243-of-2025-En.pdf)
Art. 4 takes effect on Official Gazette publication. Confirm publication before applying the exclusion.
10 December 2026 is the issue date and a lower bound. The exact publication date is unverified.

Issuing checks the original six cases too. For example,
a sovereign activity needs the company to be a Government Entity (its [profile](#your-phase-and-go-live));
financial services only exempt (`DL8.46.1`) or zero-rated (an export of them) lines; an airway bill within 24
months of the company's go-live; a sale to a member of the same Tax Group from 1 January 2027 through 31 December 2028 (`422
einvoice_excluded: invalid | expired`). Alongside (h), issuing identifies an invoice of only exempt
financial services (`DL8.46.1`; residential rent, `DL8.46.2`, stays in scope), and a sale to a customer marked
**Member of the same VAT group as us** in that same window. A recorded VAT group registration on the supply date takes precedence over the checkbox. Without a
registration, a checked box inconsistent with the group TRN blocks issue (`customer_id: group_trn_mismatch`). Changing customer clears the draft's Tax Group choice. A credit or debit note follows the invoice
it corrects: excluded for the invoice's reason, not checked again (a 2029 credit note for an intra-group sale of
2028 stays out, as the sale did), and an e-invoice when that invoice was sent voluntarily.

An excluded document is not handed over on issue, in bulk or by the retry queue (`409 excluded`; one already
queued leaves the queue), and is not in the VAT return's `einvoice_not_sent`, the deadlines or the worklist.
**Send voluntarily** (`POST …/submit?voluntary=true`, audited `einvoice.voluntary`) sends it all the same: from
then on the transmission deadline also feeds the invoice list and bell for supplies from go-live, without penalty exposure (Art. 4(3)).
For (g) and (h), what was missing when the invoice was issued is taken at the first voluntary sending: the TIN and the
IBAN of a credit transfer from the company profile, the buyer's identifiers from the customer and the HS code of goods
from the line's item. Enter it there and send again (`422` names it). Anything else a complete e-invoice needs, such as
the HS code of a line without an item, cannot be added to an issued invoice: `409 reissue_required`, use **Credit and
re-issue** and send the new invoice. Until then an excluded document is emailed and shared as its PDF, without XML.
**Credit and re-issue** leaves an exclusion found on issue out of the copy, so issuing the copy decides it again.

**A member of a VAT group** (company profile, **We are a member of a VAT group**): its VAT TRN is the
group's, and its TIN, its e-invoicing identifier, is the first 10 digits of its own Corporate Tax TRN, not the
group representative's (MoF Mandatory Fields v1.1 §2; Guidelines §13.2). The TIN then defaults from the
Corporate Tax TRN, never from the VAT TRN, and saving the profile without either is refused (`422 tin:
required`). A member writes the group TRN as the seller VAT identifier (IBT-031, required on a tax invoice:
IBR-134-AE; MoF Mandatory Fields, field 15) and its own TIN as its endpoint (IBT-034), which is what identifies it
on Peppol. The seller's tax registration identifier (IBT-032) is not written: no mandatory field asks for it on a
tax invoice. PINT AE 1.0.5 would accept it in a second seller tax scheme group whose scheme is not `VAT`
(IBR-178-AE, IBR-133-AE; the 1.0.5 release notes reword IBR-178-AE, which read as if `VAT` were then not allowed,
with the test unchanged)
([rules](https://docs.peppol.eu/poac/ae/pint-ae/trn-invoice/rule/PINT-jurisdiction-aligned-rules/), checked
15 December 2026). Once the group is registered on **Consolidation** ([TAX-FILING.md → VAT groups](TAX-FILING.md#vat-groups)),
a member's documents carry the registration's group TRN from its first day in the group whatever TRN its profile
holds, so the profile may keep the member's own TRN (consolidation then tells the members apart), and a sale to
another member is excluded as `tax_group` and issued out of scope without the customer being marked. Without a
registration, a sale to a customer whose TRN is the profile's (the group's) is one to another member too: issued out
of scope and marked so.

## Changes of registered data

Saving the company profile with a change of data registered with the FTA (legal name, legal form, licence,
address, email, TRN or VAT registration, TIN or Corporate Tax TRN, VAT group) records a change to report when the
company had a TRN or TIN on file before (identifiers entered for the first time are no change), listed in
**Settings → E-invoicing**: to the FTA in EmaraTax within 20 Business Days of the change (TPL
Executive Regulation Art. 6(4)), and to the ASP within 5 Business Days of the FTA confirming it (MD 243/2025
Art. 5(3); in EmaraTax, by reverification: Guidelines §13.5). An owner or admin records the day the FTA
confirmed it and the day (and how) the ASP was told (`PUT …/einvoicing/changes/{id}`, audited
`einvoicing.data_change_updated`), in that order (the ASP told on or after the FTA's confirmation, whichever of
the two dates is changed). Until then the dashboard and the bell show the next deadline; a late notice to the ASP
shows its penalty, AED 250 a day up to AED 5,000 a calendar month (CD 173/2026), for the days from the company's
mandatory date (voluntary e-invoicing is not penalised). A company with only consumers as customers is not
subject (MD 244/2025 Art. 5(2)): it reports the change to the FTA only, with no ASP to tell. A-Cube's
`POST /legal-entities/{uuid}/sync` only republishes the Peppol capabilities, so it is not the notice to the ASP;
[Registration at A-Cube](#a-cube-acube) shows whether A-Cube's copy of the registered data has changed.

## Field mapping (selection)

| App field | PINT AE term | UBL |
| --------- | ------------ | --- |
| Company TIN (first 10 digits of the Corporate Tax TRN, else of the VAT TRN; a VAT group member's own) | IBT-034 seller electronic address, scheme `0235` | `AccountingSupplierParty/Party/EndpointID` |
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
| GTIN (required on a reverse-charge line; 8 to 14 digits on any line, else `lines.N.gtin: invalid`) | IBT-157 | `StandardItemIdentification/ID[@schemeID='0160']` |
| Principal's TRN (agent billing) | BTAE-14 | `SellerSupplierParty/Party/PartyIdentification/ID` |
| Buyer's Peppol participant (else its TIN, or a predefined endpoint) | IBT-049, scheme IBT-049-1 (EAS) | `AccountingCustomerParty/Party/EndpointID/@schemeID` |
| Buyer's TIN (else its tax number abroad, or a person's Emirates ID) | IBT-046 | `AccountingCustomerParty/Party/PartyIdentification/ID` (`@schemeID="0235"` for a TIN) |
| Free-zone beneficiary's identifier | BTAE-01 | `BuyerCustomerParty/Party/PartyIdentification/ID` |
| Export's customs declaration | BTAE-21 | `StatementDocumentReference/ID` (invoices) |
| Incoterms 2020 rule | BTAE-22 | `Delivery/DeliveryTerms/ID[@schemeID='Incoterms']` |
| Country of origin of a good | IBT-159 | `Item/OriginCountry/IdentificationCode` |
| Deliver-to date, address, recipient and its TRN or TIN | IBT-072, IBG-15, IBT-070 | `Delivery/ActualDeliveryDate`, `DeliveryLocation/Address`, `DeliveryParty/PartyName/Name`, `DeliveryParty/PartyIdentification/ID` |
| Supplier profile IBAN (self-billed credit transfer) | IBT-084 | `PaymentMeans/PayeeFinancialAccount/ID` |
| Item custom fields marked "print" (frozen on issue) | IBG-32: IBT-160 name, IBT-161 value | `Item/AdditionalItemProperty/Name`, `Value` |
| Discount / charge on the whole document | IBG-20 / IBG-21 (IBT-092…IBT-105) | `AllowanceCharge` (document level), `LegalMonetaryTotal/AllowanceTotalAmount`, `ChargeTotalAmount` |
| Advance tax invoices of a final invoice; the other invoices a credit note credits | IBG-03 | `BillingReference/InvoiceDocumentReference/ID`, `IssueDate` |
| A line's batch number | BTAE-24 | `Item/ItemInstance/LotIdentification/LotNumberID` |
| Supporting documents | IBG-24, IBT-125 | `AdditionalDocumentReference/Attachment/EmbeddedDocumentBinaryObject` |
| Paid when issued | IBT-113 | `LegalMonetaryTotal/PrepaidAmount` |
| Billing frequency of a continuous supply | IBT-008 | `InvoicePeriod/DescriptionCode` |
| Contract reference and value | IBT-012, BTAE-05 | `ContractDocumentReference/ID`, `DocumentDescription` |
| Payment terms (with retention withheld) | IBT-020 | `PaymentTerms/Note` |

Other custom fields never reach the XML: PINT AE has no element for user-defined document data (the
decision and the spec references: [CUSTOMIZATION.md](CUSTOMIZATION.md#documents-and-pint-ae)).

## Records

Issued documents are never edited or deleted. Corrections are made by credit note (or, for an
increase, by debit note), as Article 6 of
MD 243/2025 requires; only an e-invoice refused before the buyer or the FTA had it is [corrected under its
number](#correcting-a-refused-e-invoice), with the previous version kept.

**How long.** The Tax Procedures Law period (MD 243/2025 Art. 11 as replaced by MD 197/2026): five years after
the tax period of a taxable person, five years after the calendar year for anyone else, seven years for real
estate records (Executive Regulation of the Tax Procedures Law Art. 3(1)); four more years during a dispute
with the FTA, a tax audit, or once an audit is notified before the period ends, one more year after a voluntary
disclosure made in the fifth year, two more while a refund application waits for a decision (Art. 3(2); MoF
E-invoicing Guidelines §5.4). VAT records of real estate are kept 15 years (VAT Executive Regulation Art. 71(2),
below).

**The e-invoice record.** E-invoices, e-credit notes and their associated data are retained for the Tax Procedures
Law period and must be producible to the FTA, complete and readable, with their integrity preserved; leaving the
storage to the ASP does not move the obligation (MD 243/2025 Art. 11 as replaced by MD 197/2026 Art. 2; MoF
E-invoicing Guidelines §5.4 and App. 4 §16.1–16.2.3). Before sending each version to a live provider, Fiscenvo
seals the exact XML, its SHA-256, the specification (CustomizationID) and the app version that wrote it.
The copy survives immediate rejection or an unanswered request. Retries use the same bytes. A correction has
a new UUID and a separate copy. Fiscenvo also keeps each live submission answer, changes to delivery and
reporting, and the Tax Data Document where the provider serves one (A-Cube). The rows are sealed with the company key and never updated or deleted
(`einvoice_archive`); they are part of key rotation and of the full backup and restore. Each row is written
under the company key's lock: a key rotated while the provider was being asked refuses the row (`409
key_rotated`, sent again safely) rather than keep one sealed with the retired key. Download, email and any
later hand-over use the kept XML, so a later change of the generator (a new PINT AE version) never changes what
was sent. Documents sent before this was kept have no copy and are generated again; documents validated in a
sandbox or test service are not kept (nothing was transmitted). **E-invoice record** (`GET …/einvoice`)
lists each version. Download even a refused version with `GET …/xml?record=<id>`. Retention follows the Tax Procedures Law (Executive Regulation Art. 71(1); at
least 5 years after the tax period), and records related to real estate are kept 15 years after the end
of the tax period they relate to (Art. 71(2), checked against the Ministry of Finance's consolidated
text of October 2026).
Plan your backups accordingly.
