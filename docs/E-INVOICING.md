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
| Pilot / voluntary | Taxpayers the Ministry invited who agreed in writing (MD 244/2025 Art. 3), volunteers (Art. 4) | – | from 1 Jul 2026 |
| 1 | Revenue ≥ AED 50 M | 30 Oct 2026 | **1 Jan 2027** |
| 2 | Revenue < AED 50 M | 31 Mar 2027 | **1 Jul 2027** |
| 3 | Government entities | 31 Mar 2027 | 1 Oct 2027 |

Legal basis: Ministerial Decision 243/2025 on the system, amended by MD 197/2026 (in force 1 Oct 2026); MD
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

**What MD 197/2026 changed (from 1 October 2026):**
- Excluded Transactions (MD 243/2025 Art. 4(1) as replaced): (a) a Government Entity's sovereign activity not
  in competition with the private sector; (b) an airline's international passenger transport with an
  electronic ticket; (c) its ancillary services with an Electronic Miscellaneous Document; (d) its
  international cargo with an airway bill, for 24 months from the go-live; (e) financial services exempt or
  zero-rated under VAT Executive Regulation Art. 42; (f) transactions between members of the same Tax Group,
  for 24 months from 1 January 2027; (g) others the Minister determines. Excluded Persons are named by a
  Minister's decision (Art. 4(2)). Anyone may still send them voluntarily (Art. 4(3)). See [Excluded
  transactions and VAT groups](#excluded-transactions-and-vat-groups).
- A person who is not a VAT registrant issues and transmits within **14 Business Days** of the Date of
  Business Transaction (the earlier of the transaction and its payment); a registrant within the VAT law's
  timeline (Art. 6(4)-(5)). See [Deadlines and penalties](#deadlines-and-penalties).
- Storage (new Art. 11): e-invoices, e-credit notes and their associated data are kept for the Tax Procedures
  Law period and produced to the FTA on request ([Records](#records)).
- Art. 12 (notifying the FTA of a system failure within 2 Business Days) and the definition of System Failure
  are repealed; Tax Group and Taxable Person are defined.

Predefined endpoints, where nobody receives the document over Peppol and it is only reported:
`0235:9900000097` deemed supplies, `9900000098` buyers not on Peppol (yet), `9900000099` exports ([Buyers
not on Peppol](#buyers-not-on-peppol-and-buyers-abroad), [Deemed supplies](#deemed-supplies)).

## Your phase and go-live

**Settings → E-invoicing → Your e-invoicing obligations** (owner/admin; also in the onboarding step) holds the
company's e-invoicing profile (`GET`/`PUT /api/companies/{cid}/einvoicing/profile`, sealed with the company
key). It decides when the checks, deadlines and notices of this page start:

- **Who you are**: a business (phased by Revenue), a Government Entity (1 October 2027), or a business that
  sells only to consumers (not subject: no e-invoicing notices or checks).
- **Revenue.** Unless entered, the phase follows the income in the books (sales and other income on the
  accrual basis, as financial statements show it: a fixed asset sold counts only its gain) of the financial
  year that had ended by 30 October 2026, the day first-phase persons had to appoint their ASP: a calendar
  year's 2025, a June year end's year ended 30 June 2026. A company whose first financial period had not ended
  by then has the 12 months to that day. AED 50,000,000.00 or more is the first phase, 49,999,999.99 the
  second. *This reading is the app's: the decree names the most recent Accounting Period without a reference
  date.* A company whose books here do not hold that year (it moved here later) enters the Revenue from its
  financial statements, the year end and the source (audited statements, other documents the FTA accepts).
  The figure from the books is shown only to members with the accounting area; the phase and dates to everyone
  who opens the page.
- **Voluntary adoption or the Pilot Programme** from a date (1 July 2026 or later): checks and deadlines
  start then, penalties only from the mandatory date.
- **Getting ready**: the day the ASP was appointed (the reminder to appoint one stops), the day of
  onboarding through EmaraTax, and whether the ASP confirmed the Peppol participant identifier.

The go-live (`filings::einvoicing_golive`) is the voluntary start, else the mandatory date; the VAT return's
e-invoice checks, the [deadlines](#deadlines-and-penalties) and the dashboard notices use it. Changing the
profile never changes a filed return (it keeps its approved figures and checks).

**Readiness** (`GET …/einvoicing/readiness`): the steps of the MoF checklist (Guidelines App. 2) the app can
follow (go-live known, which books without any income in that year are not: enter the Revenue then; ASP
appointed, TIN on file, EmaraTax onboarding, participant identifier, a live provider connected here, received
e-invoices fetched) and the data e-invoices still need: the company's TIN,
TRN and licence; business customers in the UAE without a TIN, licence or registration number, or emirate;
goods without an HS code; units outside UN/ECE Recommendation 20.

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
| Summary / continuous supply / e-commerce | flags 4, 5, 7 | invoicing period required for summary invoices; deliver-to address for e-commerce (ibr-142-ae) |
| Deliver to (triangular sales, e-commerce, exports) | a delivery address, recipient and date on the document, or one of the customer's (see below) | `Delivery` (IBG-13): `ActualDeliveryDate`, `DeliveryLocation/Address`, `DeliveryParty` |
| Payment means | the UAE list: 1, 10, 20, 21, 30, 49, 54, 55, 68 | `PaymentMeans` (UNCL 4461); a credit transfer names the payee's IBAN (ibr-192-ae) |
| Goods vs services | item type `G`/`S`/`B` (BTAE-13) | HS code required for goods (checked on issue; not on a consumer's simplified invoice) |
| Line discounts | `discount_percent` | line `AllowanceCharge` reason 95 |
| Seller not VAT registered | `vat_registered=false` | TIN as `PartyTaxScheme` (IBT-032), `480` documents |
| Sale to a consumer (B2C) | customer kind `individual` without TRN, TIN or Peppol endpoint | not an e-invoice: a simplified tax invoice, see below |
| Profit margin scheme | flag 3; purchase price per line; the user confirms the conditions | every line `N` at 5% with no VAT (ibr-116/108-ae), see below |
| Disclosed agent billing | a principal (a customer with a TRN) | flag 6, Principal ID (BTAE-14) in `SellerSupplierParty`, see below |
| Self-billing | `kind=self_billed`, a supplier with a recorded agreement | PINT AE Self-Billing: `selfbilling-1@ae-1`, `389`, supplier as seller, see below |
| Self-billed tax credit note | from an issued self-billed invoice, with a credit-note reason | PINT AE Self-Billing `CreditNote`, `261`, `BillingReference`, see below |

**Not yet supported:** document-level allowances and charges, attachments, and the Tax Data Document
itself (the ASP produces it).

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
only, which receives every e-invoice anyway.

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
own address stands for it): without it, issuing is refused before a number is taken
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
held when the registration is cancelled) is invoiced with flag 2 (*Deemed supply* in the editor), valued at cost
(Art. 37; picking a catalogue item fills in its cost). MoF guidelines §10.4 scenario 2:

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
debit card, `68` online payment service, `1` instrument not defined (deemed supplies). Drafts saved before with
`42` (payment to bank account) or `48` (bank card) become `30` and `54`; any other code is refused
(`payment_means: invalid`). A point-of-sale card sale is `54`.

A credit transfer names the account paid (ibr-192-ae): ours on what we sell; on a **self-billed** invoice the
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
  separate, ordinary invoice to the principal ([LEDGER.md](LEDGER.md#disclosed-agent-billing)).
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
  the written agreement (`self_billing_agreed`; a TRN is required with it). Keep the signed agreement.
- **Invoices → Self-billed → New self-billed invoice** opens the editor with the supplier in place of the
  customer (only suppliers with an agreement are listed). Issuing is refused without an agreement dated
  on or before the invoice (`customer.self_billing_agreed: required` / `out_of_range`), without the
  supplier's TRN, TIN and legal ID or our TRN, when no line is taxable (`lines: not_taxable`), for a
  credit transfer (the payee's IBAN would be the supplier's, which the app does not keep:
  `payment_means: requires_supplier_iban`), for reverse-charge lines and for flags other than summary
  invoice and continuous supply.
- **Numbering:** a series of its own, `SB-00001`, `SB-00002`, …
- **XML:** PINT AE Self-Billing 1.0.5: `CustomizationID urn:peppol:pint:selfbilling-1@ae-1`, `ProfileID
  urn:peppol:bis:selfbilling`, `InvoiceTypeCode 389`, the supplier as `AccountingSupplierParty` and us as
  `AccountingCustomerParty` (BIS section 1.1: "The customer and invoice sender are the same entity"), as in
  the official sample *Self Billing.xml*. It is submitted to our ASP like any e-invoice.
- **Books:** it is our purchase. Issuing books it as an expense in the same step, exactly as a received
  supplier e-invoice is converted ([INBOUND.md](INBOUND.md)), with the XML attached: input VAT (box 9),
  the payable, the expense category suggested from the lines. Pay it and change its category on that
  expense (*Open the purchase*). Self-billed invoices never appear among sales, receivables, payment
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
Tax Credit Note as one of the six e-invoice categories. Fiscenvo reads the recorded `self_billing_agreed` as
covering credit notes too (the conservative reading: one written agreement, which should say so).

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
  - **refunded**: once the purchase is paid, the supplier owes the credit back; it counts as received on the
    credit note's date until its purchase is given the day the money arrives (*Open the purchase*).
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
- its tax date is its own issue date (`supply_date` is dropped), so it lands in the return of the
  period it is issued in, in the same boxes as any sale; it is a receivable of its own in the ledger
  (`AR`) and a positive line in the FAF supply listing;
- it can only reference an issued invoice of the same customer (`422
  debit_note.original_invoice_id: invalid`).

A **supplier debit note** is recorded as a purchase marked *Debit note* (the document picker of the
purchase form), with the supplier invoice it raises; it counts like any purchase. A received PINT AE
invoice that references an earlier invoice is recognised as one when it is converted.

## Validation

Every draft is validated on save, with the code lists of PINT AE 1.0.5 (`backend/src/codelists.rs`, generated by
`scripts/codelists.sh` from the official genericode files): currencies ISO 4217 (ibr-cl-04), countries ISO 3166-1
(ibr-cl-14, every address), units UN/ECE Recommendation 20 with Recommendation 21 (ibr-cl-23; items and lines; the
editors offer the 30 most used) and Peppol endpoint schemes (EAS, ibr-cl-25). Before a number is assigned,
`pint_ae::check` re-validates the document against the UAE rules (seller TIN/TRN, buyer identifiers and endpoint,
reverse charge buyer TRN, IBAN for credit transfers, deliver-to, beneficiary, and that a summary, deemed-supply or
margin-scheme document is never wholly exempt or out of scope, ibr-157-ae; for a consumer only the VAT rules above)
and returns field-level errors that the editor highlights.

Run the official artefacts against generated documents:

```bash
./scripts/validate-pint-ae.sh
# ok    buyer-not-onboarded-invoice.xml
# ok    continuous-supply-invoice.xml
# ok    credit-note.xml
# …     (29 samples, one per scenario)
# 1309 documents (29 samples, 1280 flag and category combinations), 0 failed
```

The samples (`pint_ae::tests::samples`) cover every scenario above: each transaction flag, buyers not on Peppol
and abroad, deliver-to and triangular sales, free-zone beneficiaries, deemed supplies to a business and to a
person, a seller not registered for VAT (`480` with the TIN as IBT-032), `81` and volume-discount credit notes, a
government buyer (`CD`) paying by cheque, and self-billing with the supplier's IBAN. The **matrix**
(`pint_ae::tests::matrix`) builds every combination of the eight transaction flags with each tax category, as an
invoice and a credit note, to a buyer in the UAE and abroad, and keeps those the draft validation and the
pre-issue check accept: the Schematron must accept them all, so `check` never lets through what the ASP would
refuse. The script downloads and caches the OASIS UBL 2.1 XSD, the OpenPeppol PINT AE 1.0.5 Schematron
(`PINT-UBL-validation-preprocessed`, `PINT-jurisdiction-aligned-rules`; the PINT AE Self-Billing 1.0.5
artefacts for self-billed documents) and Saxon-HE, and runs each validator once per folder. It fails on any
XSD error or any fatal assertion. CI runs it on every push.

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
and secrets never in logs or error messages.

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
  it twice. A first hand-over reads the latest page; a retry after a hand-over that went unanswered pages on,
  newest first, until it finds the number, the list ends or a whole page is older than the document (at most 50
  pages; beyond that it sends nothing and asks you to look in A-Cube). A-Cube documents no order for this list,
  so only retries depend on it. One the buyer's ASP rejected does not count: a corrected document goes again
  under the same number.
- **Status**: `GET /invoices/{uuid}` (then `/credit-notes/{uuid}`). Per A-Cube's
  [lifecycle](https://docs.acubeapi.com/documentation/gov-ae/documents/lifecycle), `accepted` and `rejected`
  (the buyer's ASP's answer) are final; A-Cube retries `sending_failed` and `delivery_failed` itself, so they
  stay *submitted*. `400`/`422` on submit → *rejected* with the violations. Delivery: `delivered`,
  `accepted`, `rejected` as A-Cube says, anything else pending. Reporting: A-Cube sends no event for tax
  reporting and keeps it apart from the document's status, so Fiscenvo asks for the Tax Data Document
  (`GET /invoices/{uuid}/tdd`) until it is there: then *reported*, and the TDD is kept in the [record](#records).
- **Received documents** (Settings → E-invoicing, *Bring in the e-invoices the provider receives for you*):
  `GET /invoices?direction=incoming&tin=…` and `/credit-notes?…`, then `GET /{invoices|credit-notes}/{uuid}/source`
  for each new one's XML. A-Cube has no cursor or date filter: pages are read newest first until a page holds
  only documents already here, at most 10 a fetch ([INBOUND.md](INBOUND.md#from-the-provider)).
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
  `not_required`; anything else pending. An answer without a status (a proxy's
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
"next": "cursor" }`, oldest first, at most 20 documents of 2 MB a page; an empty list means up to date. Fiscenvo
sends the last `next` it stored, so the bridge may forget what it gave before it. An `id` or `next` longer than
1 KB is ignored.

Submit and status return JSON:

```json
{ "id": "asp-reference", "status": "submitted | accepted | delivered | rejected | failed", "message": "optional detail",
  "exchange_status": "optional: pending | delivered | accepted | rejected | not_required",
  "reporting_status": "optional: pending | reported | failed | not_required", "reporting_reference": "optional" }
```

The three optional fields tell the delivery to the buyer and the reporting to the FTA apart; a bridge that
leaves them out works as before, and its documents show both as not stated.

- `2xx` with a JSON object carrying `id` → state from `status` (`delivered` is shown as accepted).
- `4xx` → the document is marked *rejected* and `message` is shown to the user, except `401`, `403`, `408` and
  `429`: a refused key, a timeout or a rate limit says nothing about the document, which is queued as below.
- Anything else (`5xx`, a redirect, a `2xx` that is not JSON or has no `id`) or network errors → the user sees
  the error (`424 asp_error`) and the document is *queued*: the automation run sends it again
  ([Transmission](#sending-on-issue-the-queue-and-retries)). The `Idempotency-Key` makes retries safe.
  A document recorded as submitted without a reference (older versions) can be submitted again.

More native adapters are welcome as contributions, for ASPs whose API documentation is public and whose
terms allow a published client: implement them in [`backend/src/asp.rs`](../backend/src/asp.rs).

## Transmission

What the mandate counts is an e-invoice issued and transmitted through an accredited provider (MD 243/2025
Art. 6(5) and (7)): within the VAT timeline, and in any case within 14 business days of the transaction (Art.
6(5) as replaced by MD 197/2026). This section is how Fiscenvo gets it there and keeps track of it.

### Live, test and sandbox

Every answer records the provider and where it went: `live` (an ASP's production service), `test` (A-Cube's
sandbox host, or Flick's documented sandbox `https://sb-ae-api.flick.network`) or `sandbox` (the built-in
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
  automation run asks again, more rarely as the document ages (a quarter of its age, from 10 minutes up to 12
  hours), for 30 days after the provider took it. An answer that says nothing new writes nothing: no new
  version, no amendment. Documents submitted before this release are checked once they are refreshed or changed.
  Providers' webhooks are not taken in: without the company key they could only be read at the next automation
  run, which asks the provider anyway (and A-Cube sends no event for tax reporting).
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
- anyone else: 14 Business Days (weekends and the [official holidays](TAX-FILING.md) skipped) from the Date
  of Business Transaction, the earlier of the date of supply and a payment already recorded (MD 243/2025
  Art. 6(5) as replaced by MD 197/2026).

The deadline is set on issue and never moves. The invoice list's **E-invoices late** filter, the bell and the
worklist (`GET …/einvoices/worklist`) show documents past it without a live transmission; the worklist also
counts those to send, refused and not confirmed by the FTA, and estimates the penalties at stake under Cabinet
Decision 173/2026: AED 100 for each document transmitted late or still not transmitted, by the month it became
late, at most AED 5,000 a calendar month for invoices and as much for credit notes; only documents dated from
the company's mandatory date count (voluntary e-invoicing is not penalised). An estimate, shown with its
source: the FTA decides.

Separately, the VAT law's deadline for the tax invoice itself: issuing one more than 14 days after the date of
supply (a consumer's simplified tax invoice: on the date of supply), or a tax credit note more than 14 days
after its event, records the days late on the document and raises `invoice_issued_late` or
`credit_note_issued_late` in the VAT return (AED 2,500 a case: Cabinet Decision 40/2017 Table 3 items 4-5).
Documents issued before these checks existed carry no flag.

### Correcting a refused e-invoice

A document the provider refused before the buyer or the FTA had it (status *rejected*, or *failed* without ever
being accepted, delivered or reported) is corrected under its number (**Correct and resubmit**,
`POST …/einvoice/correct`, accountant+): the seller's, buyer's and principal's details are taken again from their
records (fix the customer's TIN or address there first), each line's item name, type, HS code and GTIN and the
references can be changed, and amounts, quantities, prices, tax categories and dates stay as issued (`422
as_issued`, the totals are checked equal). It gets a new UUID (BTAE-07) and is sent again at once. The previous
version stays in the amendment history and its XML in the record. A provider that holds the number already
(Flick keeps it until both tracks have ended without success) answers with that document: then credit and
re-issue. A document that was never refused (not sent, or validated in a sandbox) is not corrected this way:
it may already have been printed or emailed as a tax invoice.

### Credit and re-issue

An e-invoice the buyer has is corrected by a credit note (MD 243/2025 Art. 6(2)(d) for administrative or numerical
errors). **Credit and re-issue** (`POST …/reissue`) does both steps: a credit note for the whole invoice, issued at
once (reason `DL8.61.1.A` by default: the supply as invoiced is cancelled and invoiced anew, so goods come back to
stock with the credit note and leave again with the new invoice), which settles what is still owed on it; and a
draft copy dated today, without the old date of supply (the credit note and the new invoice fall in the same
period), to correct and issue. The two are linked (`replaces`, `reissued_as`); an invoice is re-issued once. Where
the member's credit notes wait for approval ([PURCHASING.md](PURCHASING.md#approvals)) it is refused (`409
approval_required`): the credit note is then made and issued for approval on its own.

## Excluded transactions and VAT groups

An invoice can carry the reason it is excluded from e-invoicing (**More options → E-invoicing** in the editor,
`einvoice_excluded`; MD 243/2025 Art. 4(1) as replaced by MD 197/2026): `sovereign`, `airline_ticket`,
`airline_ancillary`, `airway_bill`, `financial_services` or `tax_group`. Issuing checks what the app can:
a sovereign activity needs the company to be a Government Entity (its [profile](#your-phase-and-go-live));
financial services only exempt (`DL8.46.1`) or zero-rated (an export of them) lines; an airway bill within 24
months of the company's go-live; a Tax Group transaction dated up to 31 December 2028 (`422
einvoice_excluded: invalid | expired`). Without a reason chosen, issuing finds two: an invoice of only exempt
financial services (`DL8.46.1`; residential rent, `DL8.46.2`, stays in scope), and a sale to a customer marked
**Member of the same VAT group as us** dated up to 31 December 2028. A credit or debit note follows the invoice
it corrects: excluded for the invoice's reason, not checked again (a 2029 credit note for an intra-group sale of
2028 stays out, as the sale did), and an e-invoice when that invoice was sent voluntarily.

An excluded document is not handed over on issue, in bulk or by the retry queue (`409 excluded`; one already
queued leaves the queue), and is not in the VAT return's `einvoice_not_sent`, the deadlines or the worklist.
**Send voluntarily** (`POST …/submit?voluntary=true`, audited `einvoice.voluntary`) sends it all the same: from
then on it is an e-invoice like any other (Art. 4(3)).

**A member of a VAT group** (company profile, **We are a member of a VAT group**): its VAT TRN is the
group's, and its TIN, its e-invoicing identifier, is the first 10 digits of its own Corporate Tax TRN, not the
group representative's (MoF Mandatory Fields v1.1 §2; Guidelines §13.2). The TIN then defaults from the
Corporate Tax TRN, never from the VAT TRN, and saving the profile without either is refused (`422 tin:
required`). The seller's second tax identifier that PINT AE allows for group members (IBT-032, optional) is not
written.

## Changes of registered data

Saving the company profile with a change of data registered with the FTA (legal name, legal form, licence,
address, email, TRN or VAT registration, TIN or Corporate Tax TRN, VAT group) records a change to report when the
company had a TRN or TIN on file before (identifiers entered for the first time are no change), listed in
**Settings → E-invoicing**: to the FTA in EmaraTax within 20 Business Days of the change (TPL
Executive Regulation Art. 6(4)), and to the ASP within 5 Business Days of the FTA confirming it (MD 243/2025
Art. 5(3); in EmaraTax, by reverification: Guidelines §13.5). An owner or admin records the day the FTA
confirmed it and the day (and how) the ASP was told (`PUT …/einvoicing/changes/{id}`, audited
`einvoicing.data_change_updated`). Until then the dashboard and the bell show the next deadline; a late notice
to the ASP shows its penalty, AED 250 a day up to AED 5,000 a calendar month (CD 173/2026). A-Cube's
`POST /legal-entities/{uuid}/sync` only republishes the Peppol capabilities, so it is not offered as the notice.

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
E-invoicing Guidelines §5.4 and App. 4 §16.1–16.2.3). The first time a live provider takes a document, Fiscenvo
keeps the exact XML it sent, with its SHA-256, the specification (CustomizationID) and the app version that wrote
it; every answer that changes the document's status, delivery or reporting; and the Tax Data Document where the
provider serves one (A-Cube). The rows are sealed with the company key and never updated or deleted
(`einvoice_archive`); they are part of key rotation and of the full backup and restore. Download, email and any
later hand-over use the kept XML, so a later change of the generator (a new PINT AE version) never changes what
was sent. Documents sent before this was kept have no copy and are generated as before; documents validated in a
sandbox or test service are not kept (nothing was transmitted). The invoice page lists the record (**E-invoice
record**; `GET …/einvoice`). Retention follows the Tax Procedures Law (Executive Regulation Art. 71(1); at
least 5 years after the tax period), and records related to real estate are kept 15 years after the end
of the tax period they relate to (Art. 71(2), checked against the Ministry of Finance's consolidated
text of October 2026).
Plan your backups accordingly.
