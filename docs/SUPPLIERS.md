# Suppliers: profiles, supplier portal and supplier payments

Purchases → **Suppliers** lists the suppliers of your purchase orders and purchases. Opening one makes its
**profile**: name, TRN, email, country and its bank details (IBAN, BIC). Orders and purchases keep their own
copy of the supplier; a profile is found for them by TRN, else by name (the rule incoming
e-invoices use, [INBOUND.md](INBOUND.md); names compare folded: case, spaces, Unicode forms and invisible
characters aside, so a look-alike spelling is the same supplier). A supplier has one profile: creating it again returns the existing
one. **New supplier** asks for the name and TRN and creates the profile when they are saved.

A profile also keeps the **reverse charge declarations the company gave** the supplier (`rc_declarations_given`: the
goods, the day given, until when; metal scrap one per purchase), records VAT law asks to keep for those supplies
(Decree-Law Art. 78(1)(j), [TAX-FILING.md](TAX-FILING.md#domestic-reverse-charge)).

A profile carries the company's **custom fields** of suppliers ([CUSTOMIZATION.md](CUSTOMIZATION.md), record
type `supplier`: a rating, a category, a contract end), checked when the profile is saved, and **files** of
Files can be linked to it and show on its page (purchases area).

Bank details are where supplier payments go. **Replacing** an IBAN or BIC already on file needs an admin (an
accountant may add them), because "our bank details changed" is the classic supplier-payment fraud; every
change is audited (`supplier.updated` with `bank_details_changed`, ids only). The ways round it need an admin
too: **deleting** a profile with bank details (and adding it again with others), and another **TRN or name** on
one (the bills saved from then on find it by them). Two profiles share neither a TRN nor a name where one of them
has no TRN (`422 name: taken`), with one exception: members of a VAT group have one TRN and bank details of their own.
**New supplier** asks when the TRN is on file under another name, and `allow_duplicate: true` keeps both; beside a
profile with bank details this too needs an admin. Of several profiles with a document's TRN, the one of its name is meant.

**Every bill is linked to one profile**, and is paid to that profile's bank details only: payment batches,
remittance advice and the supplier portal follow the link and never look the supplier up again. The link is
set when the bill is saved (entered by hand, from an incoming e-invoice or the supplier portal, a scanned
document, a purchase order, an import): the profile chosen (`supplier_id`, which must be that supplier's), else
the one profile that fits it (the same TRN where both have one, else the same name; of members of a VAT group, the one
with the bill's name). When several fit (one by
TRN and another by name, or profiles of one name with different TRNs and a bill without a TRN), none is chosen
for it: an admin links it. Editing the bill's supplier (another TRN or name, folded as above) links it again the same way;
nothing else does:

- renaming a profile, giving it another TRN, or adding a profile of the same name never moves a bill;
- a profile with open bills linked to it cannot be deleted (`409 supplier_bills`): pay them, or have an admin
  link them to another profile first. A delete and a bill saved with that profile at the same moment run one
  after the other: the delete is refused, or the bill is saved without a profile (a bulk import alike). A bill
  whose profile is gone all the same (it was paid then and its payment was undone since) is paid to nobody until an
  admin links it; an edit of it drops the gone profile, and it is linked again as a bill without one (below);
- **an admin** links a bill to another profile of its supplier, one that fits it as above
  (`PUT /expenses/:id/supplier`, `422 supplier_id: invalid` for any other), audited
  (`expense.supplier_changed` with both profiles); a batch already holding the bill must be made again. The
  bills to pay of a new batch, and the purchase itself, offer an admin or the owner the profiles that fit a bill
  without one (or whose profile was deleted); other members see that an admin chooses.

Bills saved before links existed, and bills whose supplier had no profile then, paid ones too (the supplier's
history), are linked the first time they are needed (the bills to pay, a batch, the supplier's page or portal,
a profile saved or deleted, by an accountant or above), once and audited (`expense.supplier_linked`): one in a
sent or paid payment batch to the profile the batch paid it to (none if that profile is gone since: an admin
links it), the others by the rule above; until then they cannot be put in a batch. A batch made before links
checks such a bill by the supplier it recorded (TRN, else name): its bank match is unchanged, and its file
and sending while the batch's profile is the one profile that fits the bill (a bill edited to fit several, e.g.
given another profile's TRN, refuses them: `409 batch_changed`, make the batch again once an admin chose).
Profile saves, deletes and these links take the company's supplier lease, one at a time (`409 conflict`:
retry).

## Address, offices, licence and representative

A profile also holds what the FTA expects of the supplier file and what the checks before input tax is
deducted rest on (Requirements Document Appendix 1 "Supplier file"; FTA Decision 13/2026 Art. 3):

- its **address**, where it is established: street, city, its **emirate** in the UAE (`422 address.emirate:
  required`), a region abroad; the address takes the profile's country;
- the **offices you deal with** (a label and an address each, up to 20, labels unique): branches you buy from;
- its **trade licence**: number, issuing authority, licensed activities, expiry;
- its **authorised representative**: name, Emirates ID or passport number, expiry;
- the **purchases expected** from it over the next 12 months (AED, excluding VAT), a judgement only you can make,
  which decides the checks its purchases need (below).

All of these are optional: a profile without them works normally.

**Outsourcing provider (Corporate Tax).** A supplier that performs core income-generating activities a Qualifying Free
Zone Person outsourced (Cabinet Decision 100/2023 Art. 8(2)-(3)) is marked as such (`outsourcing: { ct_trn, fte,
supervised }`: its Corporate Tax TRN, the full-time employees it provides on average, and your adequate supervision).
The Free Zone schedule of the Corporate Tax return lists it with the period's purchases from it (fields 12.1.25-12.1.32;
[CORPORATE-TAX.md](CORPORATE-TAX.md#qualifying-free-zone-persons)).

**Each purchase keeps the address it was dealt with.** A purchase saved with a supplier that has a profile copies,
into the purchase, the office it names (the purchase form offers the supplier's offices; `supplier_office: {
label }`, `422 supplier_office: invalid` for one the profile does not have), else the profile's address. The copy
is taken when the purchase is saved with that supplier or names another office, never when the profile changes: two
offices of one supplier stay apart on past purchases after the supplier moves. Purchases saved by earlier versions, or
before the supplier had an address, have none. The copy is evidence, not a posting: it can be set on a purchase in
the books.

**History.** Every change of a profile keeps who made it, when, and each field before and after, sealed with the
company key (Purchases → Suppliers → the supplier → **History**; `revisions`, kind `suppliers`). A change of its bank
details also emails the owners and admins (`supplier.bank_details_changed`, ids only in the audit log): where
supplier payments go has changed, so confirm it with the supplier through a contact you already know.

## Verification before input tax is deducted

Since 1 October 2026, FTA Decision 13/2026 (made under Decree-Law 8/2017 Art. 54 (bis), added by Federal Decree-Law
16/2025) sets the checks a registrant makes of its suppliers and of the supplies it receives before it deducts their
input tax. Where tax evasion is established in the supply chain, the FTA may deny recovery if the buyer
should have known. The checks are evidence of what the buyer could reasonably have known. They are not a
blanket condition for all purchases ([FTA VATP048, 11 November 2026](https://tax.gov.ae/datafolder/Files/Guides/VAT/PublicClarifications/VATP048%20Verification%20of%20the%20Validity%20and%20Integrity%20of%20Supplies.pdf)).
Fiscenvo
never refuses one: it says what each purchase needs, records the checks with their evidence, and the VAT return
warns about the input tax not verified yet (`input_tax_supplier_unverified`, with `unverified_input_tax`, the input
tax at risk). Deferring that input tax until it is verified is a separate company choice ([Settings → Tax](TAX-FILING.md#deferring-unverified-input-vat)).

**What a purchase needs** (from the purchase's own date; earlier purchases are never assessed):

| Purchase | Needs |
| -------- | ----- |
| Consideration under AED 10,000 excluding VAT, and the supplier's supplies not above AED 100,000 over the previous 12 months nor over the next 12 (Art. 6) | Nothing |
| Any other | A supplier check in force on the purchase date, and the supply's own checks |
| The supplier's supplies above AED 375,000 over the previous or the next 12 months (Art. 3(4)) | The same, the supplier check with the bank's confirmation and the review of public sources |

"The previous 12 months" are the 12 months before the purchase's date (a purchase of 5 October 2026 looks at 5 October
2025 to 4 October 2026); "the next 12 months" are the purchases recorded from its date on (itself included), and the
profile's expected purchases. A supplier's supplies are its purchases in the books (net in AED, credit notes deducted;
advances and releases from a customs suspension aside), found through the profile they are linked to, else their TRN,
else their name. Only input tax the supplier charged is at risk: standard-rated lines (residual input tax counted
before the recovery percentage); the reverse charge and import VAT are the company's own.

**A supplier check** (Purchases → Suppliers → the supplier → **Supplier checks → Record a check**, five steps;
accountants and above; the profile needs its address first, `409 supplier_address_missing`):

1. *Identity* (Art. 3(1)): a company's incorporation verified in official databases or against its certificate or trade licence, its
   name, address and staff matching, and a valid Emirates ID or passport of its representative; an individual's ID
   or passport, and a meeting in person, by phone or by video before the supply.
2. *Place of business* (Art. 3(2)): verified electronically (including web maps) or by a visit, and fit for its activities.
3. *Risks* (Art. 3(3)): its address or its key staff changed more than twice in the previous 12 months, or
   transactions out of proportion with its business; each needs a written explanation. The app counts the changes
   of the profile's address and representative in its history and ticks those indicators itself.
4. *Bank and public sources* (Art. 3(4)): a written confirmation from a UAE bank that it holds an account (such as an IBAN letter), and a
   review of public reviews and media.
5. *Review*: what the check achieves (incomplete, standard, enhanced). An incomplete check can be saved and
   completed later.

A check is valid for 12 months: one of 1 October 2026 covers purchases up to 30 September 2027 (Art. 5(1)). One made
after a purchase, before its input tax is deducted, covers it too ("before deduction", Art. 2). The supplier's list
shows *Checked* (amber in its last 30 days), *Bank confirmation needed* (a standard check of a supplier above AED
375,000), *Check expired* or *Check needed* (when its supplies call for checks of every purchase). Attach the evidence to the check (its card, Files; link kind `supplier_check`). A correction keeps
the earlier answers in the check's history. A check belongs to the legal supplier it was made of (its name and TRN then):
when a profile's TRN is changed, the bills of the old TRN keep its checks and the new one needs a check of its own. A name
changed under the same TRN, or a TRN added to a profile that had none, needs no new check. Checks are never deleted and outlive a deleted profile (with the name and
TRN as checked), still covering the purchases linked to it.

Owners and admins with Purchases access see a bell notice when the check a supplier's cover ends with (the one its
page shows: of the checks giving what its purchases need, the last to end; a newer check replaces an older one, but a
newer standard check does not hide the end of the enhanced one a supplier above AED 375,000 needs) is in its last 30
days, through its last valid day (Art. 5(1)). The first
automation run in that window emails them once per check (English and Arabic) when the instance sends email; a
corrected check is reminded of again. The notice opens the supplier. Deleted suppliers are left out.

**Verify with your bank.** When the company's bank connection offers IBAN verification
([BANK-CONNECTORS.md](BANK-CONNECTORS.md#iban-verification-verify_iban)), the Supplier checks card shows **Verify with
your bank** for a supplier's UAE IBAN (accountants and above): the bank says whether the IBAN has an account and
whether its account title (often partly masked) fits the supplier's name. The answer is kept sealed as evidence with
the bank's reference and appears in the register; step 4 of a check shows it next to the bank confirmation. Art.
3(4)(a) asks for a written confirmation from a UAE bank obtained from the supplier: the app does not tick it for you,
the check supports it. Another holder or no such account warns on the supplier and on its purchases' **Checks before
input tax**, and never blocks a purchase or a payment. The same question within 24 hours gets the stored answer; a
test bank's answers are labelled test data.

**The supply checks** (Art. 4) are on the purchase (the purchase → **Checks before input tax**; accountants and
above; never posted, so a purchase of a filed period takes them too, kept in its history): the commercial reasons,
the price against the market, the supplier's licensed activity, the goods' origin and the supplier's right to sell
them, payments through a third party or to an account outside the supplier's country and payments in cash (each with
its explanation; the app knows a profile IBAN of another country, and a payment in cash as the cash limit reads it:
paid in cash, by an employee in cash, out of the cash account, or a bill to be paid in cash; and asks for it), and an
intermediary's role. Saved again while it stays complete (a note added, an answer reworded), a supply check keeps when
and by whom it was completed: the day the deferral of its input tax reads. Changing supplier or materially changing
the purchase (including price, goods or payment method) requires fresh supply checks under Art. 5(2). The previous
answers stay in history.

**A transfer to an account abroad.** A payment batch does not pay by transfer a purchase the decision covers whose
supplier's IBAN is of another country than the supplier's (a UAE company paid into a London account, say) until the
purchase's supply check records the commercial explanation (Art. 4(2)(a)): `422 expense_ids.N: foreign_account`. Record
it under the purchase → **Checks before input tax**, then make the batch. Purchases the decision does not cover (under
AED 10,000 per Art. 6, or dated before 1 October 2026) and payments by cheque are not held. This is the one place the
decision holds something up: the money would otherwise leave on a payment the decision asks to justify first.

**The policy** (Art. 5(4)): Settings → Tax → **Supplier verification policy** (owners and admins): the members who
implement, review and supervise the checks, their powers and responsibilities, and the day it was adopted. Kept with
its history; complete only while each person named is still a member of the company.

**The register** (Purchases → Suppliers → **Register of checks**): every check with its answers and evidence files,
the policy printed first, as a sealed PDF, CSV or XLSX for an FTA audit (Tax → Check a return file tells whether a
copy was changed).

Judgement calls: the decision does not say which supplies count towards the AED 100,000 and 375,000, nor how "the
next 12 months" are known in advance; Fiscenvo counts the purchases in the books and adds the expectation you enter.
Purchases with the same TRN count together even if the supplier profile was deleted and recreated. A replacement
profile requires its own verification. A VAT group member counts the whole group's purchases from the supplier (by its TRN) for its days in the group: the
group is one taxable person ([TAX-FILING.md](TAX-FILING.md#vat-groups)). Its own purchases before it joined or after
it left count only for its days outside the group, as the supplies it received itself.
Reverse-charge and import VAT are left out of the warning (no supplier collects that tax).

## Supplier portal

One private link per supplier, the customer portal's design ([PORTAL.md](PORTAL.md)): the supplier opens it
without an account and sees, in English or Arabic, on a phone or a desktop:

- the **purchase orders** you sent it (not drafts), with their lines and totals, to **acknowledge** or
  **reject** once each, with an optional note (a delivery date, a reason). An order belongs to one supplier: the profile
  it is linked to (`supplier_id`, set when the order is saved), else the profile with its TRN, else the only profile of
  its name. One that several suppliers of one name could be is in no portal until you say which: on a draft next to the
  supplier's name, on a sent order at the top of its page;
- its **bills** (approved purchases linked to its profile) with their payment state: unpaid (with the due
  date), partly paid (money or an advance of yours covers part of it; a credit note does not count), payment in progress
  (in a batch sent to the bank) or paid (with the date). The supplier profile and
  portal show the original supplier amount and outstanding balance separately, even after settlement. For
  existing links the next refresh adds the original amount;
- its **credit notes and advances not used yet**, and per currency what is **still to be paid**: the closing balance of our own
  statement of the supplier that day ([STATEMENTS.md](STATEMENTS.md)), its bills less those (test
  `the_supplier_page_says_what_the_statement_does`);
- **remittance advice** of the payment batches that paid it: reference, requested date, amount and the
  invoices each payment covers;
- the **payments** made outside a batch: recorded by hand, matched from a bank line, by cheque or paid when bought, each
  with its date, amount and invoice (a cheque returned unpaid with a minus; of a batch's cheque the bank paid in part, the return of the whole and the part
  paid, so that with its remittance the page adds up to what was paid). Your own payment reference is not shown;
- **Send invoice** on an open order (sent, partly or fully received, or partly billed: the invoice for the rest; not
  billed in full): a PDF or a PINT AE XML
  invoice, at most 5 MB (XML 2 MB).

On the supplier's profile (owners, admins and accountants): create the link (30 or 90 days, 1 year or until
revoked), email it (bilingual, to the profile's email), copy, update or revoke it.

### Where the answers and invoices go

- **An answer** is recorded at once (the page shows it) and written into the purchase order (decision, time
  and note) by the next member request: opening the order or the orders list, or the automation run. The
  order page shows "Acknowledged by the supplier" or "Rejected by the supplier" with the note.
- **An invoice** lands in the **purchases inbox**, never in the books: an XML invoice among the incoming
  e-invoices (Purchases → Incoming, marked "From the supplier portal"), checked like any other and offered to
  bill the order the supplier named; a PDF in the document inbox (Purchases → Documents, "uploaded by" the
  supplier), to read with AI or by hand. The PDF enters the inbox through the inbox's own insert, sealed with
  the company key like any upload, so it is the same document in Files → *From records* ([FILES.md](FILES.md)):
  one store, no copy. A member converts it into an expense through those existing paths,
  and expense approvals apply as usual ([PURCHASING.md](PURCHASING.md)). Uploads move when a member next opens
  the incoming e-invoices, deletes the supplier, or runs automation (every time the app is opened). The order
  is checked again when the file arrives: one billed, cancelled or deleted since the page was built takes
  nothing (`409 order_closed`). Deleting the supplier writes its pending answers into the orders first.

### How it stays zero-knowledge

- The page is encrypted with the link key exactly like the customer portal (snapshot AAD
  `supplier-portal:{id}`, `X-Portal-Proof` header, only the proof's hash stored, `404` for an unknown id or a
  wrong proof, `410 portal_gone` when revoked or expired, rate limits, `no-store`, `noindex`).
- What the supplier **sends** cannot be encrypted with the link key by the server (it does not hold it). Each
  link therefore has its own X25519 key pair: the server checks the file (a PDF by its signature and without
  active content, refused like a careers CV since the inbox opens it in the browser: `recruit::pdf_active`; XML
  must parse as a UBL invoice or credit note; a file the operator's malware scanner flags is refused, `file: malware`;
  anything else is refused and never stored) and seals it at once to the link's
  public key (`crypto::seal`, AAD `supplier-upload:{company}:{id}`); a note is sealed the same way. The secret
  key is sealed with the company key (`supplier_portals.upload_secret_enc`, re-encrypted by key rotation), so
  only a member's request opens them, re-encrypts them with the company key in the inbox and drops the sealed
  copy, in one transaction (`FOR UPDATE SKIP LOCKED`: each upload lands once).
- **No enumeration.** A page is built only from orders, bills and payments of that supplier (TRN, else name).
  A supplier answers only an order that was open for it at the last update, is still sent or being received and
  is the version on its page (`409 order_changed` after any change: the page reloads), once
  (`409 order_closed`). It sends invoices only against its own open orders (`409 order_closed`), at most 30 a
  day per link.
- **Audit** (ids only): `supplier_portal.created`, `.emailed`, `.revoked`, `.viewed` (hourly),
  `.order_answered` and `.invoice_uploaded` with the visitor's IP, `.invoice_received` when it lands.
- **Automation rules** ([CUSTOMIZATION.md](CUSTOMIZATION.md)) hear `purchase_order.acknowledged` once, when
  the supplier's acceptance is written into the order.

The page is a snapshot, updated when an order is sent or marked sent, when a payment batch is sent or
cancelled, with **Update**, and for every live link in `POST /automation/run`. Answers and invoices do not
wait for an update.

## Paying suppliers

A batch can also pay **by cheque** (`method: "cheque"`, [BANK.md](BANK.md#printing-cheques)): no IBANs, one cheque per
supplier profile for its bills, issued when the batch is marked sent (the batch is then paid; the cheques clear by
their own bank lines) and printed from Bank → Cheques. Each supplier can have up to 50 bills on one cheque.
Split larger groups across batches. If a cheque bounces or is cancelled, the outstanding amount is available
for a replacement batch. The original issue and its approved allocations stay in the batch history.

Purchases → **Supplier payments**. A **bill** is an approved purchase to pay later that is still owed
([PURCHASING.md](PURCHASING.md#bills-and-payments)): entered with a due date (or *pay later*, due on the supplier's
payment terms), billed from a purchase order, or an open bill brought over from another app
([MIGRATION.md](MIGRATION.md)). It stays owed until payments recorded on it settle it, past its due date too
(*overdue*); a part-paid bill is listed for what is left. Purchases paid in cash, by card, by an employee or from a
marketplace payout are paid already. A bill appears with its due date and what is left to pay (net plus VAT;
reverse-charge VAT is owed to the FTA, not paid to the supplier).

A supplier **credit note** is **open** while its money is still to come back: entered to be settled later (a due
date), or an open one brought over from another app. A self-billed credit note of a bill still owed is applied to
that bill when issued ([E-INVOICING.md](E-INVOICING.md#self-billed-credit-notes)).

### Payment terms

A supplier's profile (and a customer's) can carry **payment terms**: days to pay, counted from the document's date
or from the end of its month (`payment_terms: { days, end_of_month }`). A bill to pay later without a due date is
due on its supplier's terms, else on its date; an invoice is due on its customer's terms, else the company's
(Settings → payment terms), also when a recurring schedule sets no days of its own. End of month + 30 days on 10
January is 2 March. Documents keep the due dates they were saved with.

### E-invoicing

**Sends e-invoices from** (`einvoicing_since`): the day the supplier issues its tax invoices as e-invoices (VAT
Decree-Law Art. 65(5)). The VAT return lists purchases from it dated from that day that came in no other way (typed
in, not converted from a received e-invoice nor booked by a self-billed invoice): input tax needs the tax invoice in
e-invoice form once one is required (Art. 55(1)(c); check `expense_without_einvoice`, [TAX-FILING.md](TAX-FILING.md#evidence-of-input-tax)).
Left empty, the first of the supplier's e-invoices converted here tells, else 1 July 2027, when every business is on
the system. A date later than that silences a supplier the Minister excludes.

### A batch, step by step

1. **Account**. Choose a bank account, payment method, payment date (today in the UAE to 365 days ahead)
   and "bills due by". A transfer needs the account's IBAN and, if the bank requires it in the file, the BIC.
2. **Bills**. Pick unpaid bills in the account's currency due by the chosen date. Transfers require a supplier
   profile with an IBAN. Cheques need only the payee profile. A utility bill can be paid through the bank
   connection without the supplier's IBAN. Reloading keeps each selection still eligible for that method.
   Bills already in a batch show it and cannot be picked twice (one live batch per bill, enforced by the database).
3. **Review** and **Create batch**: Review opens only once the server worked out the batch for exactly the account,
   method, date and bills picked (a refusal stays on the step it concerns, with its reason; an answer for a
   selection changed meanwhile is dropped), and shows only its figures. **Create batch** makes that batch: when it
   no longer works out to the total reviewed (a bill paid in part, a credit note added), nothing is made and the
   review shows the new figures. The batch gets a number (`PAY-00001`). The open credit notes of the
   suppliers whose bills it pays (in its currency, linked to the same profile, not in another batch) are set
   against those bills at once, oldest first, up to what is left to pay: one supplier's transfer is never
   negative, and a credit note larger than that is set off in part and keeps the rest for later. The batch lists
   each credit note as a negative line of that supplier's transfer, and its total is what leaves the bank. A
   transfer its credit notes cover exactly pays nothing: it is left out of the bank files, and when the batch is
   marked sent its credit notes are applied to its bills (credit applied on both documents, recorded by the
   batch: no money moves); a cancel takes that back, in the same transaction, and is refused when the books are closed
   on that day (`409 period_locked`). A covered bill is never paid by a bank line of its own, nor suggested for one (`422 links:
   batch_not_payable`). A batch they cover entirely has no file (`409 nothing_to_pay`) and is paid when marked
   sent; no bank line can be matched to it (`422 links: batch_not_payable`). Its page offers neither the bank files
   nor sending through the bank, only **Mark sent**, which sets the credit off. Sending, cancelling and the bank's
   paying it each run in one transaction under the batch's row lock: two tabs sending at once get one 200 and one
   `409 batch_changed`, and a cancel racing a send ends either sent with the set-off or cancelled with nothing
   settled.

**Maker-checker.** The owner sets an amount (Payment rules, AED). A batch whose total in AED (at the paying
account's rate, or at the rates its bills and credit notes were booked at when that is more: an account's rate
is any accountant's to edit) is above it waits
for a **second approval** by an admin or the owner other than the member who made it (`409 own_batch`); no bank
file is made before that. Without an amount, batches are approved when made. Only the owner sets or changes
the amount; admins set the CSV layout.

**Files** (approved, sent or paid batches; before the first send each bill and credit note is checked again,
and one deleted, sent back for approval, changed in amount or moved to another supplier, or a supplier's profile
with other bank details than the batch's, refuses the file and the send, `409 batch_changed`: cancel the batch
and make a new one). Each transfer pays a supplier's bills less its credit notes:

- **ISO 20022 `pain.001.001.03`** (customer credit transfer initiation), the version UAE banks' file upload
  and host-to-host channels commonly take: one payment information block with **batch booking** (one debit on
  the statement for the batch), one transfer per supplier and IBAN, even for a shared collection account (bills of one supplier are paid together,
  less its credit notes), the supplier's invoice and credit note numbers as unstructured remittance information
  (140 characters), `ChrgBr SHAR`, the
  debtor agent's BIC or `NOTPROVIDED`, the creditor agent only where the supplier's BIC is known. The structured address requirement applies from November 2027. The file writes the company and supplier towns saved in the batch, when known, as `TwnNm` (35 characters) before `Ctry`. Names and
  references are cut to the schema's lengths and XML-escaped. The generator is tested against the official
  ISO 20022 schema (`PAIN001_XSD=…/pain.001.001.03.xsd cargo test pain001`, with `xmllint`) and, without it,
  by its structure.
- **CSV** in the bank's own layout: Payment rules → CSV layout sets the separator (comma, semicolon, tab or
  pipe), a header row and the
  columns in order, each one of: supplier name, IBAN, BIC, country, TRN, amount (two decimals, a dot), currency,
  payment date (YYYY-MM-DD), payment reference, invoice numbers (text or list), our name, IBAN or BIC, batch
  number, supplier email, or a **fixed text** (for a purpose or product code the bank requires on every row).
  Cells are quoted and spreadsheet formulas neutralised.

**Through your bank.** Where the owner allows it and the paying account is mapped to a bank connection whose bridge
makes payments, an owner or admin sends the approved batch from the app instead (**Send through your bank**, a
confirmation that says sandbox or live): one instruction per transfer with its idempotency key, the bank's statuses
back on the batch and its bills, a rejected payment's bills open again, no file and no "mark sent" while the bank
has it. Utility bills are paid the same way from a batch of method *utility bill*. See
[BANK-PAYMENTS.md](BANK-PAYMENTS.md).

**Sent.** Upload the file in your online banking, then **Mark sent**: the bills show *payment in progress*
(also on the supplier's portal) until the bank line is reconciled. **Email remittance advice** sends each
supplier with an email on its profile what the batch pays it, bill by bill, each credit note set against them
marked as such (bilingual by default; needs SMTP); its portal lists them with a minus.
A manual payment and a new batch both check the outstanding amount and reservation while holding the bill
lock. If another payment got there first, refresh the list before trying again. Any credit left after a set-off
can go towards another batch or be matched to a refund.

Only payments linked to this batch count towards settlement or prevent cancellation. A partial payment before
the batch was created reduces the bill's balance and stays separate. A bill a line of the batch paid before bills
had payments of their own (an older version: the bill paid by its date) counts as paid by that line.

A batch the bank has not paid can be **cancelled**; its bills can be batched again. A cancel while a bank line
is being matched to its bills gets `409 already_reconciled` (and a match of a batch cancelled meanwhile `422
links: batch_not_payable`), so a batch the bank paid is never cancelled.

**Reconciliation** ([BANK.md](BANK.md#reconciliation)). When the statement shows the batch's debit, the bank
line suggests the batch (exact total, near its date, its number in the text) and matching it records **a
payment on each bill from that account on the line's date**, of what the batch pays it, so the ledger moves it
out of 2000 Accounts payable on the day the money left, from the right bank account. Its credit notes get the
same on the same date (the credit comes back into that account), so the bills and credit notes of the batch leave
nothing in 2000 and the bank shows the net transfer. A bank that lists each transfer separately: match each line
to the bills and credit notes of that transfer (each for what the batch pays it, a credit note negative). When all
its bills and credit notes are matched the batch is **paid** (read under the batch's lock, which an undo holds while it
takes a bill's payment off: a match finishing during an undo of another of its lines leaves the batch sent); undoing a match removes those payments (the bills
are owed again) and the batch is sent again, in the same transaction that takes each bill's payment off, so no
other batch can take the bill meanwhile (another batch that already holds one: `409 in_batch`, cancel it first). A bill in a batch waiting for its approval cannot be matched (`422 links:
in_payment_batch`), nor from another account (`wrong_account`), nor for another amount
(`bill_amount_mismatch`), nor once it is no longer what the batch paid (edited to another amount or supplier,
or sent back for approval: `bill_changed`; restore or approve it first). Moving a bill's payment date is refused when the books are closed on
either date, or when it would change input tax in a filed VAT return (`409 period_locked`).

**Audit** (ids and counts only): `payment_batch.created`, `.approved`, `.exported` (with the format), `.sent`,
`.remittance_emailed`, `.cancelled`, `.paid`, `.unpaid`, `.settings_changed`, `.bank_sent`, `.bank_status`. Automation rules hear
`payment_batch.approved` (by the second member, or when made below the owner's amount) and `.sent`, for
members who see purchases and the bank.

**Assistant and MCP.** `list_bills_to_pay` and `list_payment_batches` (read), `create_payment_batch` (write:
it pays nothing; approving, the file and sending, also through the bank, stay with people in the app).

### Judgement calls

- The UAE has no single bank file standard; `pain.001.001.03` is the version the UAE's large banks publish for
  corporate file uploads, and the CSV layout covers the rest. Banks may also require Latin characters only and
  purpose-of-payment codes for UAEFTS transfers: keep supplier names in English on their profiles and add the
  code as a fixed CSV column; the pain.001 file carries no purpose code.
- Payment batches are records, not payments: the app moves money only through a bank connection the owner allowed
  ([BANK-PAYMENTS.md](BANK-PAYMENTS.md)), and the books change only when the bank line is matched.

## Credit cards

See [BANK.md](BANK.md#credit-cards).

## API

Supplier profiles (viewer reads, accountant writes; replacing bank details, or deleting or giving another TRN
or name to a profile with them: admin):

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/api/companies/:cid/suppliers` | – | profiles and suppliers of orders and purchases without one (`id: null`), `{ id, name, trn, email, country, iban, bic, portal }[]` |
| POST | `/api/companies/:cid/suppliers` | `{ name, trn?, email?, country?, iban?, bic?, custom_fields?, payment_terms?: { days, end_of_month }, einvoicing_since?, allow_duplicate? }` | `201` profile, or `200` the existing profile of that supplier (`allow_duplicate: true`: also beside another company with its TRN). `422 payment_terms.days: out_of_range` (over 365), `einvoicing_since: invalid_date` |
| GET | `/api/companies/:cid/suppliers/:id` | – | `{ supplier, orders, bills, ask_kind }` (`ask_kind`: the page asks for `kind`; orders by TRN, else name; the bills linked to it, with `state`, `due_date`, `paid_at`, `overdue`, `amount` left to pay, `batch`) |
| PUT / DELETE | `/api/companies/:cid/suppliers/:id` | profile & `{ updated_at?, allow_duplicate? }` | profile / `204`. `409 supplier_changed` (someone saved the profile since the `updated_at` sent; without it the last save wins), `422 name: taken` (another profile of that supplier), `409 supplier_bills` (deleting a profile open bills are linked to), `409 conflict` (another profile is being saved) |
| PUT | `/api/companies/:cid/expenses/:id/supplier` | `{ supplier_id }` | admin. The expense with its new link; `422 supplier_id: invalid` (no such profile, or not one of the bill's supplier), `409 expense_changed` |

A profile also takes `address?` (as a company address; its country is the profile's), `offices?: { label, address }[]`,
`licence?: { number, authority?, activities?, expiry? }`, `representative?: { name, id_type: "emirates_id" \| "passport",
id_number, id_expiry? }`, `expected_annual_aed?` and `kind?: "business" \| "individual"` (asked where a dealer's transfers
count and no TRN, licence or legal form tells: [COMPLIANCE.md](COMPLIANCE.md#aml)); the list adds each profile's `verification: { level, valid_until,
expired, due_soon, sufficient, requirement: "from_10000" \| "every_purchase" \| "enhanced", previous_12m, next_12m }`
(`next_12m`: recorded from today on, or the expected purchases when larger). Its history:
`GET /api/companies/:cid/history/suppliers/:id`.

Checks before input tax (FTA Decision 13/2026; viewer reads; accountant records):

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/api/companies/:cid/suppliers/:id/checks` | – | `{ checks: Check[], state, changes: { address, staff } }` (changes in the last 12 months) |
| POST | `/api/companies/:cid/suppliers/:id/checks` | `{ performed_on, person: "legal" \| "natural", incorporation, identity_document, met, premises?: "electronic" \| "visit", premises_fit, risk_address, risk_staff, risk_volume, risk_explanation?, bank_confirmation, public_review, notes? }` | `201 Check`; `409 supplier_address_missing`, `422 performed_on: out_of_range` (in the future) |
| PUT | `/api/companies/:cid/suppliers/:id/checks/:check` | as POST | `Check` (the earlier answers in `history/supplier_checks/:check`). `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| GET | `/api/companies/:cid/suppliers/checks/export?format=pdf\|csv\|xlsx` | – | the register, sealed |
| GET | `/api/companies/:cid/suppliers/:id/iban-check` | – | `{ iban, available, sandbox, provider, last: IbanCheck \| null }`: the supplier's UAE IBAN (else `null`), whether the bank connection verifies IBANs, and the latest check of that IBAN |
| POST | `/api/companies/:cid/suppliers/:id/iban-check` | – | `IbanCheck` (with `cached: true` when the same IBAN and name were checked within 24 hours); accountant; tokens need `full`; `409 iban_not_verifiable \| bank_not_supported \| sync_running`, `bank_*` errors |
| GET / PUT | `/api/companies/:cid/expenses/:id/verification` | PUT: `{ commercial_reason?, unusual_payment, payment_explanation?, cash, cash_reason?, market_price, licensed_activity, goods_origin?: bool \| null, intermediary, intermediary_explanation?, notes? }` | `{ need: "none" \| "standard" \| "enhanced", reason, net, previous, next, expected, supplier, supplier_ok, supply_ok, facts: { cash, foreign_account }, vat, at_risk, supply_check }` |
| GET / PUT | `/api/companies/:cid/tax-settings/verification` | `{ implementer?, reviewer?, supervisor?, responsibilities?, adopted_on? }` | owners and admins change it (tokens need `full`); `{ …, names, complete }`, `422 implementer: invalid` (not a member) |

`Check`: the body's answers with `id`, `supplier_id`, `supplier_name`, `supplier_trn`, `by_name`, `level: "none" |
"standard" | "enhanced"`, `valid_until`, `created_at`, `updated_at`. A purchase's `supply_check` adds `by`, `by_name`
and `at`; its `supplier` adds `iban_check` (the latest check of the supplier's IBAN). `IbanCheck`: `{ id, iban, name,
valid, result: "matched" | "not_matched" | "unknown", account_title, bank_name, bic, reference, checked_at, provider,
sandbox, by_name, created_at, warn }` (`warn`: no such account or another holder).

Supplier portal (owner, admin, accountant; tokens need `full` to email or revoke):

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/api/companies/:cid/suppliers/:id/portal` | – | `{ portal \| null, email_enabled }` |
| POST | `/api/companies/:cid/suppliers/:id/portal` | `{ expires_days? }` | `Portal` (as the customer portal) |
| DELETE | `/api/companies/:cid/suppliers/:id/portal` | – | `204` |
| POST | `/api/companies/:cid/suppliers/:id/portal/email` | `{ to?, cc?, subject?, message?, language? }` | `{ ok, to, portal }` |

Public (header `X-Portal-Proof`):

| Method | Path | Returns |
| ------ | ---- | ------- |
| GET | `/api/supplier-portal/:id` | `{ nonce, data, expires_at, refreshed_at, answers: { po_id, decision, at }[], uploads: { id, po_id, kind, at, received }[] }` |
| POST | `/api/supplier-portal/:id/orders/:po` | `{ decision: "accepted" \| "rejected", version, note? }` → `{ po_id, decision }`; `409 order_changed \| order_closed` |
| POST | `/api/supplier-portal/:id/invoices` | `{ po_id, filename, file }` (a data URL) → `202 { id, status: "received" }`; `422 file: invalid \| invalid_type \| invalid_document \| active_content \| too_large`, `409 order_closed` |

The decrypted page: `{ v: 1, generated_at, logo, buyer: { name, legal_name_ar, trn, email, phone, website,
brand_color }, supplier: { name }, orders: { id, number, status, issue_date, expected_date, currency, net, vat,
total, notes, lines: { description, quantity, unit_code, unit_price, tax_category }[], answer, version }[],
bills: { id, number, date, due_date, currency, amount, original_amount, outstanding, state: "unpaid" | "partly_paid" | "in_progress" | "paid", paid_at }[],
remittances: { number, reference, execution_date, sent_at, currency, amount, status, bills: { number, date,
amount }[] }[], payments: { date, currency, amount, number, bill_date }[] }`: `payments` are those no remittance advice
of the page tells of, the latest first, `number` and `bill_date` their bill's.

Payment batches (viewer reads; accountant makes, sends and cancels; admin approves and sets the CSV layout;
owner sets the approval amount; the bank area must be visible; tokens need `full` to approve, email or change
the rules):

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/api/companies/:cid/payment-batches` | – | `{ batches: Batch[], settings }` |
| GET | `/api/companies/:cid/payment-batches/bills?account_id=&due_by=` | – | `{ account: { id, currency, iban, ready }, bills }` (with `supplier_id` the bill is linked to, its `iban`, `ready`) |
| POST | `/api/companies/:cid/payment-batches[?preview=true]` | `{ account_id, execution_date?, expense_ids, note?, method?: "transfer" \| "cheque", total? }` (bills; the suppliers' open credit notes are added to a transfer batch) | `201 Batch` with `items`, `method`, `cheques`; with `preview=true` no batch is saved (bills without a profile are linked to theirs as when the bills to pay are listed) and the answer is `{status: "approved" \| "pending", currency, total, credits, bills}`: the batch as it would be made now, its credit notes set off and whether another member approves it (the wizard's review step); `total` (optional): the total the review showed, the batch is made only while it still works out to it (`409 batch_changed`: a bill paid in part or a credit note added since; the wizard sends it and reviews again); `422 expense_ids: too_many` for over 50 bills on one cheque, `422 expense_ids.N: no_iban \| no_supplier \| in_batch \| currency \| not_payable \| foreign_account` (an account outside the supplier's country without the supply check's explanation, [above](#verification-before-input-tax-is-deducted)), `account_id: invalid \| no_iban` |
| GET | `/api/companies/:cid/payment-batches/:id` | – | `Batch` with `items` |
| POST | `/api/companies/:cid/payment-batches/:id/approve` | – | `Batch`; `409 own_batch \| batch_status` |
| GET | `/api/companies/:cid/payment-batches/:id/file?format=pain001\|csv` | – | the file, kept first exactly as it leaves in Files → Tax archive → Bank files and linked to the batch (a new version at each download; [FILES.md](FILES.md#tax-archive)); `409 batch_status \| batch_changed \| no_iban \| nothing_to_pay` |
| POST | `/api/companies/:cid/payment-batches/:id/mark-sent` | – | `Batch`; `409 batch_status \| batch_changed` |
| POST | `/api/companies/:cid/payment-batches/:id/email` | `{ language? }` | `{ sent, skipped, failed }` |
| POST | `/api/companies/:cid/payment-batches/:id/cancel` | – | `Batch`; `409 batch_paid \| already_reconciled` |
| GET / PUT | `/api/companies/:cid/payment-batches/settings` | `{ approval_threshold_aed?, csv: { delimiter, header, columns: { header, field, value? }[] } }` | settings |

`Batch`: `{ id, number, status: "pending" | "approved" | "sent" | "paid" | "cancelled", account_id,
account_name, currency, total, total_aed, bills, credit_notes, suppliers, execution_date, note, created_by_name,
approved_by_name, approved_at, sent_at, remitted_at, created_at, can_approve }`; `total` is net of the credit
notes. Its `items` are `{ expense_id, supplier_id, supplier_name, iban, bic, email, bill_number, bill_date, amount,
end_to_end }`, a credit note with a negative `amount` in its supplier's transfer (`end_to_end`). Bank lines match
a batch with `{ links: [{ kind: "batch", id }] }`.

`POST /automation/run` reports `supplier_portal: { answers, invoices, refreshed }`.

## Storage and backup

`suppliers`, `supplier_checks`, `supplier_check_settings` (the policy), `payment_batches` (+ `payment_batch_items`,
plaintext ids for the one-live-batch rule) and `payment_batch_settings` are sealed with the company key and in the full
backup (migration 0135 adds the checks and the policy). Portal links, answers and
sealed uploads are not ([BACKUP.md](BACKUP.md)): applied answers are in the purchase orders and opened uploads
in the inbox.

## Limitations

- A batch pays each bill what is left of it (no part of a bill), and a credit note of a supplier without bills
  in the batch is not used; record a part payment by hand or by a bank line, or apply a credit note to one bill
  (`apply-credit`).
- A PDF invoice from the portal is not linked to its order once in the document inbox; bill the order from the
  order page (an XML invoice offers it).
- The portal page is a snapshot (see above); a supplier's answer reaches the order on the next member request.
- pain.001 carries no purpose-of-payment code; use the CSV layout's fixed column where the bank requires one.
- Supplier checks: no reminder in the bell before a check runs out (the supplier list and the VAT return show it);
  input tax is never deferred until verified (a company setting still to come); a payment batch does not ask for
  the explanation of an account abroad (the purchase's supply checks do).
