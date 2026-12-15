# Bank facilities: loans, letters of credit, guarantees

**Bank → Bank facilities** keeps what a company owes or has promised through its banks: loans with their schedules,
letters of credit for imports, trust receipts that settle them, guarantees issued for the company or received from
suppliers, and the credit lines they draw on. Money a facility moves reaches the books as **bank lines matched to it**
(imported statements, feeds, or entries by hand: [BANK.md](BANK.md#cash-floats-and-entries-by-hand)); what moves no
money is posted by the facility itself. Everything is sealed with the company key; the kind, whether it is open and the
date its reminders read stay in plaintext (`bank_facilities`).

## Kinds

| Kind | What it holds | Posts |
| ---- | ------------- | ----- |
| `line` | A credit line: bank, limit, review date | Nothing. Its loans, credits and guarantees count against the limit (`utilised`, `available`, in AED: a limit in another currency at its `rate`). |
| `loan` | Principal (AED), drawn on (`start`), maturity (`expiry`), interest (`loan.rate`, % a year), repayment (`loan.method`), `every` months, day count | Interest accrued (below). Drawdown and instalments come from bank lines. |
| `lc` | Letter of credit: amount and currency (`rate` AED per unit), opened, expiry, supplier, purchase order, cash margin % | Nothing itself: margin and charges are bank lines; a trust receipt makes a loan. |
| `guarantee` | `direction` `issued` (for the company: performance, advance payment, tender, retention, financial, customs, labour) or `received` (from a supplier or subcontractor), amount, issued, expiry, claim expiry, beneficiary, margin %, commission % a year every `commission_months` | An invocation's use of the margin. A received guarantee never posts. |

Every facility may name its **bank account** (`account_id`, a dirham account: its lines are suggested there) and its
**credit line** (`line_id`).

## Loans

- **Schedule.** `annuity` (equal instalments: the payment of the nominal rate of a period, rounded; each period's
  interest by its own day count; the last instalment takes what is left), `equal` (equal principal, the last taking the
  rounding), `bullet` (all at maturity: a trust receipt) or `custom` (the bank's schedule typed in: date, principal,
  interest; dated after the start, in order, the principal adding up to the loan; its last date is the maturity). Day
  count `30/360` (a twelfth of the yearly rate a month), `act/360` or `act/365`. Example: 120,000 at 6% over 12 months
  repays 10,327.97 a month; the principal of the schedule adds up to 120,000.
- **Interest accrued** (accrual basis, IAS 23): each instalment's interest over its period by days, a share at each
  month end in it and the rest on its due date (`ledger::spread`): Dr 7150 Interest expense, Cr 2620 Accrued interest
  (`source: "facility"`). Nothing accrues after the loan is repaid in full. Interest accrues from the start date by the
  schedule, whether or not the drawdown is matched yet; a loan whose interest would fall in a closed period is refused
  (`409 period_locked`), as is a change of its terms that moves posted interest.
- **Drawdown** (money in, `part: "drawdown"`): Dr bank, Cr 2610 Bank borrowings; never more than the principal
  (`422 links: exceeds_facility`). A loan can also **pay a bill directly** (event `bill_paid`, e.g. a vehicle loan paid
  to the dealer): the bill gets a payment of method `loan` from 2610 (Dr 2000, Cr 2610).
- **Instalment** (money out, `part: "instalment"`): the principal the schedule asks next goes to 2610, the rest is
  interest out of what accrued (Dr 2620). On the last repayment the interest paid beyond or short of what accrued goes
  to 7150, so 2620 clears. On the **cash basis** nothing accrues: interest is a cost when paid (the 2620 debit becomes
  7150, as gratuity and pensions are booked when paid, `ledger::derive`).
- **Current and non-current** (IAS 1.69): `current` is the principal the schedule repays within 12 months, after what
  was repaid ahead; `non_current` the rest. The commitments report shows both.
- **Corporate Tax**: interest on 7150 (the company's code of the role) is the interest expenditure Corporate Tax reads
  for net interest (Decree-Law 47/2022 Art. 30, [CORPORATE-TAX.md](CORPORATE-TAX.md#interest)).

Example (tests `loans_accrue_interest_and_split_instalments`): drawn 1 January, instalments of 10,327.97 on 1 February
and 1 March: 2610 holds 100,495.42 at 31 March; 7150 holds 1,637.63 (January 580.65 and 1 February 19.35, February
531.67 and 1 March 19.69, March 486.27 of April's instalment); 2620 holds the 486.27 not paid yet.

## Letters of credit and trust receipts

1. **Opened**: the credit's amount counts against its credit line. The **margin** the bank blocks is a bank line matched
   as `margin`: Dr 1190 Margin deposits (restricted cash, no creditor). A USD 100,000 credit at 3.6725 with a 10% margin
   blocks AED 36,725. The bank's **charges** (`charge`) become purchases of bank charges from the bank with 5% VAT,
   recovered with its tax invoice (a bank's fee is a taxable financial service: Executive Regulation Art. 42(1)).
2. **Amended** (`amended`): a new amount or expiry.
3. **Documents presented** (`documents`): the supplier's bill, entered as a bill (from the purchase order), is drawn on
   the credit: 40,000 of 100,000 leaves 60,000 undrawn (`open_amount`).
4. **Settled by payment** (`settled`): the bank paid the supplier from the account; match that bank line to the bill.
   When the bank keeps the margin towards the payment, the line is less than the bill: write the difference off to 1190
   ([BANK.md](BANK.md#find-and-match)).
5. **Settled by a trust receipt** (`trust_receipt`, with its maturity and `loan: { rate, day_count }`): the bank paid
   the bill with a loan. A `loan` (bullet, the bill's open amount at the credit's rate) is made and pays the bill from
   2610: a 90-day trust receipt of USD 100,000 at 3.6725 and 8% act/360 puts 367,250 in 2610; 30 days of September
   accrue 2,448.33 (Dr 7150, Cr 2620); repaid at maturity with 7,345.00 of interest, 2610 and 2620 clear.
6. **Expired** or **cancelled**: closed; nothing more is drawn and the line is free again. The margin coming back is a
   bank line matched as `release` (Dr bank, Cr 1190).

The last event can be taken back (`DELETE …/events/last`) with the bill payment and the trust receipt's loan it made,
while no bank line is matched to that loan and no closed period would change.

## Guarantees

- **Issued**: issuing posts nothing; an open issued guarantee is a **contingent liability** in the report (IAS 37.86).
  Its margin is a bank line (`margin`, Dr 1190); its **commission**, a percentage a year charged every
  `commission_months`, is suggested each period at that amount with 5% VAT and booked as a bank-charge purchase
  (`charge`): 50,000 at 1.5% a quarter is 187.50 plus 9.38 VAT. **Extended** (`extended`): its reminders move to the new
  date. **Released** (`released`, all or part): it secures less (a partial release lowers the line's use); the margin
  coming back is a bank line (`release`). **Invoked** (`invoked`): the margin held that day is used first (Dr 7900
  Other expenses, Cr 1190, on the invocation's date); what the bank pays beyond it is a bank line matched as
  `invocation` (Dr 7900). A margin used so is not held any more (`margin_held`): a release of it is refused
  (`422 links: exceeds_margin`).
- **Received** from a supplier or subcontractor: a memo with its claim expiry (a contingent asset in the report, IAS
  37.89); **claimed** when called; it never posts (the money received is booked from its bank line).

## Reminders and the report

- **Reminders**: a facility expiring or maturing within 30 days (its claim expiry when later) is a notice in the bell
  (`facility_expiry`, red within 7 days) for members who reach the bank, and a weekly email to owners and admins
  (counts only). A new date reminds again.
- **Commitments report** (`GET /bank/facilities/report?date=&format=xlsx|pdf|csv`): guarantees issued and still open,
  letters of credit not drawn, guarantees received, loans with their current and non-current principal, and what each
  credit line leaves available.

## API

All under `/api/companies/:cid/bank/facilities` (bank area; viewers read, accountants write; API tokens need the
`full` scope for `DELETE`).

| Method | Path | Body | Result |
| ------ | ---- | ---- | ------ |
| GET | `` | – | `Facility[]` with figures: loans `schedule` (`paid`), `drawn`, `repaid`, `outstanding`, `current`, `non_current`, `accrued_interest`; lines `utilised`, `available` (AED); credits and guarantees `open_amount`, `drawn`; all `margin_held`, `lines`, `status` |
| POST / PUT | `[/:id]` | `{ kind, name, bank, reference?, account_id?, line_id?, currency?, rate?, amount, start, expiry?, notes?, loan?: { rate, method, every, day_count, schedule? }, supplier?, purchase_order_id?, direction?, guarantee_kind?, counterparty?, claim_expiry?, link?: { kind, id }, margin_percent?, commission_percent?, commission_months? }` (`kind` fixed once made) | `Facility`; `422` field errors (loans in AED: `currency: invalid`; `loan.schedule: invalid`; `amount: terms_locked` once lines are matched); `409 period_locked` |
| DELETE | `/:id` | – | `204`; `409 facility_used` while lines, events or other facilities refer to it |
| POST | `/:id/events` | `{ kind, date, amount?, expiry?, expense_id?, note?, loan? }` | `Facility`; `422 kind: invalid \| closed`, `amount: required \| exceeds_open`, `expense_id: required \| invalid`; a loan is `cancelled` only while nothing is drawn (`409 facility_used`) and none of its interest is in a closed period (`409 period_locked`) |
| DELETE | `/:id/events/last` | – | `Facility` |
| GET | `/report?date&format` | – | `{ date, header, rows }`, or the file |

A bank line is matched to a facility with `POST /bank/transactions/:id/match { links: [{ kind: "facility", id, part }] }`
(`part`: `drawdown`, `instalment`, `margin`, `release`, `charge`, `invocation`; alone; dirham accounts): `422 links:
facility_part \| exceeds_facility \| exceeds_margin \| loan_repaid \| not_invoked`. The line is then categorised to the
accounts above (`splits`) with `facility: { id, part }`, or (a charge) matched to the purchase made from it. Undoing the
line takes it back.

## Limits

- Loans are in dirhams; a margin or charge moves through a dirham account (a foreign-currency loan would need 2610
  revalued).
- Charges are not capitalised into landed costs; a credit's charges stay bank charges.
- A credit's documents name a bill entered by hand (from the purchase order); the drawing does not create it.
- To spend an LC margin, match a smaller AED bank debit to one bill for the full amount and credit the
  difference to Margin deposits (normally 1190). The bill must identify one LC through its documents by that
  date. The settlement reduces `margin_held` and cannot exceed it. Undo restores the margin. Review older
  matches manually as the app does not infer a facility retrospectively.
