# Virtual accounts

A virtual account is an IBAN the company's bank gives one customer. The customer pays into it; the money lands in
the company's own bank account, and the bank's records name the virtual account, so every receipt says who paid.
Fiscenvo opens one per customer on request, through a connected bank that offers them
([BANK-CONNECTORS.md](BANK-CONNECTORS.md), capability `virtual_accounts`).

## What it does

- **Opened on request.** On a customer's page (**Statement** tab), an owner or admin chooses the bank account the
  payments arrive in and confirms. The confirmation says whether the connection is the bank's **sandbox** (test
  data, no real money) or **live**. Banks open virtual accounts asynchronously: it shows **Being opened** until the
  bank completes it, then **Open** with its IBAN.
- **Printed where the customer pays.** While it is open, the customer's invoices carry its IBAN as their bank
  details: on the PDF and as the e-invoice's payee account (`PayeeFinancialAccount`, IBT-084, with payment means 30),
  with the bank and BIC of the account it pays into. The IBAN is fixed on each invoice when it is issued, so later
  changes never alter an issued invoice; an e-invoice the provider refused takes it again when it is corrected and
  resubmitted ([E-INVOICING.md](E-INVOICING.md#correcting-a-refused-e-invoice)), with the seller's other details. Invoices in another currency than the virtual account's keep the company's
  own bank details. The customer's statements (PDF, XLSX, CSV, email and the monthly run) say "Pay to IBAN …" for
  the currency of the virtual account.
- **Receipts matched to the customer.** A bank line (from a bank feed or an imported statement file) whose text
  names the virtual account's number or IBAN, or the reference of a line of its bank statement, is suggested for
  that customer's open invoices (reason "paid into its virtual account"). When its amount is exactly one of them,
  automation matches it by itself, as it does for an invoice number in the bank's text; a line naming one
  customer's virtual account and another customer's invoice or recorded payment is left to a person,
  even when only the other customer's invoice matches the amount. The virtual account still identifies its
  customer after their last open invoice has been paid. A reference learned from its statement counts on lines of the bank
  account it pays into, in that account's currency: another bank may give the same reference to another payer. A number, IBAN
  or reference that
  several customers' virtual accounts name (a test bank's fixed answers) names none of them.
- **The bank's statement as evidence.** Accountants fetch the bank's own statement of the virtual account for a
  period (at most 366 days, up to today). **Save to Files** keeps it as a PDF linked to the customer. Missing or malformed lines, a further page or over 5,000 rows prevent saving a partial statement. Request shorter intervals or check the source with the bank (Cabinet Decision 74/2023, Arts. 2 and 4). The
  references of its lines are remembered for the matching above. A closing changes the account's status only, so
  references a statement stores meanwhile stay.
- **Close** records **Being closed** before contacting the bank. New invoices and customer statements stop using the IBAN
  immediately. A definite refusal of the initial request returns the account to **Active**, and the next **Close** goes
  under a new key (`<id>:close:<n>`, n refusals so far): the bank answers a key it refused with that refusal again. After an interruption,
  use **Refresh** to repeat the close with the original bank reference. Issued invoices and matched payments stay
  unchanged. A new account can be opened once the bank confirms closure.

## Rules and limits

- One live virtual account per customer (being opened, open or being closed).
- Opening and closing change something at the bank: owners and admins only, in the app or with an API token of the
  `full` scope; the assistant and automation never open or close one. Each request carries an idempotency key (the
  virtual account's id; closing uses `<id>:close`, after a refused close `<id>:close:<n>`; a restored backup gives it a new id and keeps the old one as its
  key), so a retry is the same request at the bank. When the bank's
  answer is lost, it stays **Being opened**: **Refresh** asks the bank about the same key, and sends the request
  again with that key only when the bank never received it.
- Opened in a bank's sandbox, it is reached only through a sandbox connection: switched to the live bank, its test
  number is never refreshed, closed or asked for a statement there (`409 bank_not_supported`). If the sandbox
  mapping disappears, cannot be verified or shares the same account with a live route, the test number is
  excluded from new payment instructions and receipt matching. The customer panel warns that it is disconnected.
  Restore the sandbox mapping to close it. Issued invoices retain their original payment details.
- A bank that refuses the request leaves nothing behind (the error is shown); a bank that has the service off for
  the company answers `not_supported`, and the feature is hidden for that connection for a day, or until its accounts are loaded again.
- An IBAN is printed only when its check digits are valid; an open virtual account without one shows a warning.
- Stored sealed with the company key (`virtual_accounts.data`, covered by key rotation); in the backup (bank
  module). The audit log records `virtual_account.created`, `virtual_account.closing`, `virtual_account.close_refused`, `virtual_account.closed` and
  `virtual_account.statement` with ids only.
- A customer with a virtual account being opened, open or being closed cannot be deleted (`409 virtual_account_open`):
  close it first, so no account stays open at the bank with nothing in the app to close it. A deletion and an opening
  at the same moment take turns on the customer: either the opening comes first and the deletion is refused, or the
  deletion does and the opening answers `404`. A deleted customer with a virtual account, open or closed, stays in
  the trash rather than being purged after 30 days: its invoices printed that IBAN and its bank was told of it.
- Rate limits: 30 opening, refreshing or closing requests per company and hour, 30 statements per hour.

## Setup

1. A bank bridge (Settings → Services → Bank bridge, or the operator's) and a bank connection on the **Bank**
   page whose bank offers virtual accounts. Some banks need extra connection fields for them (the bank's ids of
   the company's virtual account service): the connection form lists them.
2. Map the bank's account to an account in Fiscenvo (Bank feeds → **Into account**): virtual accounts pay into
   mapped accounts.
3. Open one on a customer's page.

## API

See [API.md](API.md#virtual-accounts).
