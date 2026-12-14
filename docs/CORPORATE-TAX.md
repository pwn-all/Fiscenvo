# UAE Corporate Tax: how Fiscenvo computes it

This page explains the rules the Corporate Tax (CT) pack applies and where each comes from. It was
researched on 10 December 2026 from primary sources:
- the law and its implementing decisions (Ministry of Finance, Federal Tax Authority);
- the FTA's public guides. These are not legally binding and can lag the law: the Small Business
  Relief guide still shows the old 2026 end date.

Anything we could not confirm is listed under [Open points](#open-points). **The pack prepares figures
for your accountant to review; it is not tax advice.** See the [disclaimer](../README.md#disclaimer).

## Sources

| Code | Document |
| ---- | -------- |
| CTL | [Federal Decree-Law No. 47 of 2022](https://mof.gov.ae/wp-content/uploads/2022/12/Federal-Decree-Law-No.-47-of-2022-EN.pdf) (Corporate Tax Law) |
| MD114 | [Ministerial Decision No. 114 of 2023](https://mof.gov.ae/wp-content/uploads/2023/05/Ministerial-Decision-No.-114-of-2023-on-the-Accounting-Standards-and-Methods-for-Corporate-Tax-Purposes.pdf) (accounting standards, cash basis) |
| MD73, MD131 | [Ministerial Decision No. 73 of 2023](https://mof.gov.ae/wp-content/uploads/2023/04/Ministerial-Decision-No.-73-of-2023-on-Small-Business-Relief-for-the-Purposes-of-Federal-Decree-Law-No.-47-of-2022.pdf) on Small Business Relief, as amended by [Ministerial Decision No. 131 of 2026](https://mof.gov.ae/wp-content/uploads/2026/08/Ministerial-Decision-No.-131-of-2026-Amending-Certain-Provisions-of-Ministerial-Decision-No.-73-of-2023-on-Small-Business-Relief-for-the-Purposes-of-Federal-Decree-Law-No.-47-of-2022-EN.pdf) (relief until 31 Dec 2029) |
| CD116 | [Cabinet Decision No. 116 of 2022](https://mof.gov.ae/wp-content/uploads/2023/04/Cabinet-Decision-No-116-of-2022-on-the-annual-Taxable-Income-subject-to-Corporate-Tax.pdf) (AED 375,000 band) |
| CD75 | [Cabinet Decision No. 75 of 2023 as amended](https://tax.gov.ae/Datafolder/Files/Legislation/Cabinet%20Decision%20No.%2075%20of%202023%20and%20amendments%20-%20For%20Publishing.pdf) (penalties) |
| CTGACS1 | [FTA guide: Accounting Standards](https://tax.gov.ae/Datafolder/Files/Guides/CT/Accounting%20Standards%20Guide%20-%2006%2011%202023.pdf) |
| CTGDTI1 | [FTA guide: Determination of Taxable Income](https://tax.gov.ae/DataFolder/Files/Pdf/2024/Determination%20of%20Taxable%20Income%20-%2031%2007%202024.pdf) |
| CTGSBR1 | [FTA guide: Small Business Relief](https://tax.gov.ae/Datafolder/Files/Guides/CT/Small%20Business%20Relief%20Guide%20-%20EN%20-%2029%2008%202023.pdf) |
| CTGTXR1 | [FTA guide: Corporate Tax Returns](https://www.tax.gov.ae/Datafolder/Files/Guides/CT/CT-Returns-EN-11-11-2024.pdf) |
| CTP003 | [FTA public clarification: first Tax Period](https://tax.gov.ae/DataFolder/Files/Pdf/2024/CTP003%20-%20First%20Tax%20Period%20of%20juridical%20person.pdf) |
| CTL-2026 | [CT Law consolidated with its amendments to FDL 28/2025](https://mof.gov.ae/wp-content/uploads/2026/01/Federal-Decree-Law-No.-47-of-2022-and-its-amendments-en-v13.1.26.pdf) (MoF, Jan 2026; "not an official translation") |
| MD301 | [Ministerial Decision No. 301 of 2024 on Tax Groups](https://mof.gov.ae/wp-content/uploads/2024/12/1-Ministerial-Decision-No.-301-of-2024-on-Tax-Group-for-the-Purposes-of-Federal-Decree-Law-No.-47-of-2022-on-the-Taxation-of-Corporations-and-Businesses-for-publishing.pdf) (Tax Periods from 1 Jan 2025; MD 125/2023 before) |
| CTGTGR1 | [FTA guide: Tax Groups](https://tax.gov.ae/DataFolder/Files/Guides/CT/Tax%20Group%20Guide%20EN.pdf) (Nov 2026) |
| CD100 | [Cabinet Decision No. 100 of 2023 on Qualifying Income](https://mof.gov.ae/wp-content/uploads/2023/11/Cabinet-Decision-No.-100-of-2023-on-Determining-Qualifying-Income-for-the-Qualifying-Free-Zone-Person.pdf) |
| MD229 | [Ministerial Decision No. 229 of 2025 on Qualifying and Excluded Activities](https://mof.gov.ae/wp-content/uploads/2025/09/EN-Ministerial-Decision-No.-229-of-2025-Regarding-Qualifying-Activities-and-Excluded-Activities.pdf) (replaces MD 265/2023, effective from 1 June 2023) |
| CTGFZP1 | [FTA guide: Free Zone Persons](https://tax.gov.ae/Datafolder/Files/Guides/CT/Free%20Zone%20Persons%20-%2020%2005%202024%20final%20for%20GCD.pdf) (May 2024; still cites MD 265/2023) |
| FTAD6 | [FTA Decision No. 6 of 2026](https://tax.gov.ae/Datafolder/Files/Legislation/2026/FTA%20Decision%20No.%206%20of%202026%20on%20Determining%20the%20Additional%20Procedures%20for%20the%20Compliance%20of%20QFZP%20-%20for%20publishing%20-%2007%202026.pdf) (QFZP compliance procedures, Tax Periods from 1 Jan 2026) |
| MD126 | [Ministerial Decision No. 126 of 2023 on the General Interest Deduction Limitation Rule](https://tax.gov.ae/datafolder/Files/Pdf/2023/Ministerial%20Decision%20No.%20126%20of%202023%20on%20the%20General%20Interest%20Deduction%20Limitation%20Rule%20-%20for%20publishing.pdf) (read 14 December 2026) |
| FTAD15 | [FTA Decision No. 15 of 2026](https://tax.gov.ae/datafolder/Files/Legislation/2026/FTADecisionNo15Of2026onProvisionsonExemptionFromCorporateTax.pdf) on exemption applications (in force 15 September 2026) |
| CTGTP1 | [FTA guide: Transfer Pricing](https://tax.gov.ae/Datafolder/Files/Pdf/2023/Transfer%20Pricing%20Guide%20-%20EN%20-%2023%2010%202023.pdf) (Oct 2023) |
| MD97 | [Ministerial Decision No. 97 of 2023 on TP documentation](https://www.mof.gov.ae/wp-content/uploads/2023/05/Ministerial-Decision-No.-97-of-2023-for-the-Purposes-of-Federal-Decree-Law-No.-47-of-2022.pdf) |

The Tax Group, Free Zone and transfer pricing rules below were checked on 11 December 2026 against
these sources.

## Prepayments ("advance payments")

There is no special CT rule for prepayments. Taxable income starts from accounting profit (CTL Art. 20).
An expense is deductible when it is *incurred* (Art. 28). The FTA reads "incurred" as the moment the
accounting standard records the expense (CTGDTI1 §4.5.7). So **the year of the deduction depends on the
accounting basis**:

- **Accrual basis.** IFRS, or IFRS for SMEs when revenue is at most AED 50m (MD114 Art. 4).
  - A prepayment is an asset, expensed over the period it covers. Rent paid in December 2026 for 2027 is
    deducted in 2027, not in 2026 (CTGACS1 §4.1.1: "it does not matter when the invoice was received or
    the payment was made").
  - Accrued costs go to the year the service is received. Example: December services invoiced in
    January belong to December.
  - Customer advances and multi-period service invoices are income as the service is delivered
    (IFRS 15).
- **Cash basis.** Allowed when revenue *measured on the cash basis* is at most AED 3m for that Tax
  Period, with no application. Otherwise only with FTA approval in exceptional circumstances (MD114
  Art. 2; CTGACS1 §4.2).
  - Income counts when received and expenses when paid, so the December prepayment is deducted in
    2026.
  - "Paid" means:
    - bank transfer or debit card: on the day of payment;
    - credit card: when the card bill is settled;
    - cheque: when it is cashed (each post-dated rent cheque counts when it clears).
  - Capital purchases are deducted when paid; there is no depreciation (CTGDTI1 §10.3.7).
  - Salaries are deducted when the pay run is paid (December pay paid in January counts in January).
    Payroll and gratuity provisions exist only on the accrual basis; gratuity counts when paid out.
- **Salaries in the figures.** The computation uses the books of the member who opens it. Payroll
  postings (monthly totals) are in them for owners and admins (whatever their payroll area) and for
  accountants or viewers an owner or admin granted payroll totals ([SECURITY-MODEL.md → Access per
  area](SECURITY-MODEL.md#access-per-area)); for anyone else the accounting income leaves salaries out and
  is overstated. Only owners and admins approve a return, so an approved snapshot includes payroll.
- **Choosing and switching the basis.**
  - The basis is chosen in each return (CTGTXR1 §4.1.4).
  - Above AED 3m of cash revenue, the accrual basis is required.
  - Moving from cash to accrual needs FTA approval (CTL Art. 20(6)).
  - No transition rules are published, so the app prevents counting the same cost twice.
- **Limits.**
  - Costs must be wholly and exclusively for the business (Art. 28).
  - The general anti-abuse rule (Art. 50) names deferral of tax as a tax advantage. Timing payments to
    stay under the AED 3m thresholds, or prepaying connected persons beyond the contract, can be
    challenged.
  - Refundable deposits are not expenses.
- **No CT instalments.** CT has no advance-payment or instalment regime: the tax is paid once, within
  nine months after the period ends (Art. 48).

Worked example. AED 120,000 rent for January–December 2027 is paid by bank transfer on 20 December
2026; the VAT on it is recoverable.

| Scenario | Basis | Tax 2026 | Tax 2027 | Total |
| -------- | ----- | -------- | -------- | ----- |
| Profit before rent AED 900k each year | Accrual | 47,250 | 36,450 | 83,700 |
| | Cash | 36,450 | 47,250 | 83,700 (timing only) |
| Profit AED 400k in 2026, 900k in 2027 | Accrual | 2,250 | 36,450 | 38,700 |
| | Cash | 0 | 47,250 | 47,250 (the 375k band of 2026 is wasted) |

The figures are checked by the unit tests in `backend/src/corporate_tax.rs`.

## How the CT pack computes the tax

1. **Tax Period.**
   - The financial year; a company's first period can be 6 to 18 months (CTP003).
   - Periods starting before 1 June 2023 are not Tax Periods (Art. 69).
   - The return and payment are due nine months after the period ends (Art. 48). The app moves a
     weekend due date to the next business day; check UAE public holidays yourself.
2. **Who is taxable.** Natural persons are taxable only when business turnover exceeds AED 1m in a
   calendar year (Cabinet Decision 49/2023 via CTGTNP1). An Exempt Person owes nothing from its exemption's
   effective date ([Exempt Persons](#exempt-persons)).
3. **Basis.**
   - The accrual basis is the default.
   - The cash basis is accepted only within the AED 3m limit, or with FTA approval.
   - The accrual "revenue" used for thresholds includes all income, net of VAT.
   - Asset sale proceeds count in that revenue once, in full, on both bases (the accrual gain is not
     counted again).
4. **Accounting income** comes from the ledger on the chosen basis. On the accrual basis that includes:
   - prepayments, accruals and deferred revenue;
   - depreciation of capital items;
   - payroll and gratuity provisions;
   - irrecoverable VAT as part of cost.
5. **Add-backs.**
   - 50% of entertaining customers, shareholders, suppliers or business partners (Art. 32). Staff
     entertainment is fully deductible.
   - In full: fines and penalties (except compensation for damages or breach of contract),
     non-qualifying donations, bribes, distributions, Corporate Tax, foreign tax, and a natural-person
     owner's drawings (Art. 33).
   - The owner's private share of mixed costs. The rules above apply to the business share only, so a
     cost is never added back beyond its amount.
   - Payments to connected persons above market value (Art. 36; you assess the excess).
   - Costs of earning exempt income.
   - Interest on Related Party loans that Art. 31 disallows (return field 9.2.6): a manual add-back.
   - Exempt income is deducted only when it is included in accounting income.
6. **Small Business Relief** (Art. 21; MD73 as amended by MD131).
   - Conditions:
     - the person is resident, not a Qualifying Free Zone Person and not a member of a multinational
       group;
     - revenue is at most AED 3m in this **and every earlier** Tax Period;
     - the period starts on or after 1 June 2023 and ends by 31 December 2029.
   - If elected, taxable income is deemed nil. That period's losses are neither used nor created; earlier
     losses are kept, unless the ownership and business continuity of item 7 fails in that period: then
     they are lost as in any other period (Art. 39).
   - The pack shows the tax without the relief so you can compare.
7. **Losses** (Art. 37–39).
   - A loss is added to a pool.
   - Use of the pool is mandatory: oldest first, at most 75% of taxable income before relief.
   - The pool is lost unless at least 50% of ownership is unchanged or the same business continues.
     Natural persons are not tested.
8. **Tax.** 0% on the first AED 375,000 of each Tax Period, never pro-rated (CD116), and 9% above. A
   foreign tax credit is limited to the tax.
9. **Warnings.**
   - Net interest above AED 12m ([Interest](#interest)): the 30% of EBITDA limit may apply.
   - Full IFRS and an audit above AED 50m of revenue.
   - An SBR election that is not available.
   - Relief that would save tax.
   - A lost loss pool.

## Interest

The return asks for interest expenditure and income (section 9.2; CTGTXR1 §9.2). Fiscenvo reads them from the
P&L of the period, on the basis the return uses:

- **The accounts.** 4150 Interest income and 7150 Interest expense are kept for these roles in every chart
  ([LEDGER.md](LEDGER.md#accounts-reserved-for-a-role); on a free code after it when a company's own account
  already held the code: that account counts as interest only if the profile names it), and the CT profile can name
  other accounts of the company that hold interest (`interest_accounts`, e.g. a "Loan interest" account brought over
  from another app). Book loan interest, bank charges for borrowing and deposit interest there (journals or bank
  lines).
- **Net interest expenditure** (Art. 30(2)) is the expenditure, less interest another rule disallows (the Art. 31
  add-back, Art. 30(5)), less the income; it is shown in the return (`ct.interest`).
- **The de minimis** (Art. 30(3); MD126 Art. 8): the limitation does not apply while net interest is at most
  AED 12,000,000, in proportion (by days over 365) for a Tax Period longer or shorter than 12 months; a 12-month
  period of a leap year keeps 12m. Exactly 12,000,000.00 passes, 12,000,000.01 warns
  (`ct_interest_limitation_applies`). Banks and insurance providers (`bank_or_insurer` in the profile) and natural
  persons are outside the rule (Art. 30(6)).
- **Tax Groups** add the members' net interest (interest between members nets out), leaving out a member that is
  a bank or insurer (MD126 Art. 12(5)).
- **Not computed yet:** EBITDA, the 30% cap and the disallowed interest carried forward for ten periods (Schedule
  19). Above the de minimis, work the deduction out with your adviser and enter the excess as an add-back.

## Exempt Persons

An Exempt Person (CT Law Art. 4) is ticked in the CT profile, with its exemption: the category (Art. 4(1)(a) to
(i)), the day it applied, the FTA's approval reference and the date the exemption takes effect (`exemption`).

- **From that date** (the start of the Tax Period applied for, or the FTA's own date, Art. 4(4)) the computation
  stops: `taxable_person` is false, no tax, no Small Business Relief, and the check `ct_exempt_person`. The return
  shows what the Exempt Person must still do: keep the records showing the exemption for seven years (Art. 56(2)),
  answer the FTA's requests for a declaration (Art. 53(5)) and stay registered if the FTA requires it (Art. 51(2)).
  Failing a condition ends the exemption from the start of that Tax Period (Art. 4(5)): untick the profile.
- **Before the approval** (no date yet) the tax is computed as for anyone, with the information check
  `ct_exemption_pending`. A date inside a Tax Period is flagged (`ct_exemption_mid_period`): the app cannot split
  the period, your adviser does.
- Categories (f) to (i) apply to the FTA within 90 Business Days after the end of the Tax Period in which the
  conditions were met (FTAD15 Art. 2-3): until the profile records the day it applied, the Tax page and the bell show
  `ct_exemption_apply_by` with that date (official holidays skipped), the return of the period has the check of the
  same name, and owners and admins get one email ([TAX-FILING.md](TAX-FILING.md#registration-thresholds)).
- An Exempt Person cannot join a Tax Group (Art. 40(1)(e)): unchanged.

## Errors of earlier periods

An error of an earlier Tax Period whose tax impact is AED 10,000 or less is corrected in the next return (Executive
Regulation of the Tax Procedures Law, Cabinet Decision 74/2023 as amended, Art. 10(1)(b); FTA guide CTGTXR1 §9.5,
fields 9.5.1-9.5.4). The return's **errors of earlier Tax Periods** (`ct_errors` on `PUT /filings/ct/:start`) are rows
`{ period, increase, description }`: the first day of an earlier Tax Period, the increase in Taxable Income and what
was wrong. Their total is added back (`add_backs.prior_period_errors`) and the return shows each period with its
`tax_impact`: the earlier period's filed result taxed again with the increase, 9% on what it moves above the zero-rate
band (nothing under Small Business Relief; 9% of the whole increase when that period was not filed here). Above AED
10,000 of impact for one period the check `ct_correction_needs_voluntary_disclosure` blocks approval: a [voluntary
disclosure](TAX-FILING.md#voluntary-disclosures) corrects it. A 2025 period taxed on 1,000,000: +100,000 has an
impact of 9,000 (this return), +120,000 of 10,800 (a disclosure). Losses carried forward are not applied again to
the increase (the impact shown is the larger one).

## Filing

Marking a Corporate Tax return filed locks nothing by itself; its tax goes into the [FTA
account](TAX-FILING.md#fta-account), due nine months after the period. While the books are open to the period's end
the filed return offers *Close the books to <period end>* (`offer_close_books`): the existing close-the-books date,
so an expense of the year answers `409 period_locked` afterwards and adjustments go into an open period. VAT quarters
reaching past the year keep their own lock.

## Tax Groups

A Parent and its Subsidiaries can file one return as a Tax Group (CTL Art. 40–42; MD301; CTGTGR1).
Code: `backend/src/tax_group.rs`; UI: *Tax → Tax group* (`/c/:cid/tax/group`).

**Where it lives.**
- A Tax Group is defined on one of your consolidation groups ([CONSOLIDATION.md](CONSOLIDATION.md)):
  its members are the group's companies. It is sealed with the group, with your own key.
- Defining it and computing its tax need the **Owner** role in every member. Each computation writes
  `tax_group.computed` to every member's audit log (`tax_group.updated` / `tax_group.removed` when
  it changes).
- Each member keeps its own CT return and computation.

**Conditions (Art. 40(1); MD301 Art. 2–3).** The app checks, when you save and on every computation:

| Condition | How the app knows |
| --------- | ----------------- |
| Every member is a resident juridical person | Each member's CT profile (resident, entity) |
| No member is a Qualifying Free Zone Person or an Exempt Person | CT profile flags ("Exempt Person" is a profile setting) |
| Same financial year | Each member's tax calendar (year-end month) |
| The Parent holds at least 95% of share capital, voting rights and profits / net assets, directly or indirectly | **You declare** the lowest of the three per Subsidiary |
| Group starts at a Tax Period | The first day must be a Tax Period start of the Parent (Art. 41(1)) |

You confirm the rest yourself: the same accounting standards (Art. 40(1)(h)), and no member being
tax resident elsewhere under a treaty (MD301 Art. 3).

**Computation (Art. 42; MD301 Art. 6–7).**
1. Each member's figures come from its own books on the **accrual basis**, with the manual
   adjustments of its own CT return for the period (add-backs from expense tags included).
2. Intra-group transactions are removed using the consolidation eliminations: income and costs of
   invoices and expenses between members, matched by TRN (Art. 42(1)). The add-backs from the tags of
   a removed expense go with it: the member keeps the add-backs of its remaining costs, rounded once
   (50% of entertainment kept, not two rounded totals subtracted). When only one side booked a document, its side is still removed and
   the difference is listed for you to reconcile.
3. The AED 375,000 0% band applies **once** for the group (CD116 Art. 2(1); CTGTGR1 §8.4.1).
4. Losses are pooled at group level and replayed from the group's first period (up to 8 earlier
   periods; older losses must be entered as pre-grouping losses).
5. **Pre-grouping losses** you declare per member are used first (MD301 Art. 7(2)), each only up to
   that member's own taxable income before losses, and all together within the 75% cap of the
   group's income (MD301 Art. 7(1); the FTA's example 36). Unused amounts stay with the member.
   They meet the same continuity test as the group's losses (Art. 39, 42(5)): when the Parent's
   return says it fails, both are forfeited for good.
   *Judgement:* MD301 Art. 8 wants the member's income at arm's length; the app uses its income as
   booked.
6. Revenue for the thresholds is the members' aggregate, intra-group sales included (our cautious
   reading of "aggregated Revenue", CTGTGR1 §8.4.1). Small Business Relief is not applied on the group
   page; it says when the relief may be available.

Worked example (unit test `tax_group::one_band_and_intercompany_removed`): the Parent earns 600k of
which 100k from the Subsidiary, which books that 100k as a cost and earns 300k. The group is taxed on
900k: 9% × (900k − 375k) = AED 47,250. Two standalone returns would pay 20,250.

## Transfer pricing disclosure

The return asks for transactions with Related Parties and payments to Connected Persons (Art. 55(1)).
Code: `backend/src/transfer_pricing.rs`; UI: *Tax → Related parties*.

- **Tags.** In the CT profile, tag counterparties as Related Party (Art. 35) and/or Connected Person
  (Art. 36), with the reason (family, 50% ownership, control, permanent establishment, partnership,
  trust; owner, director, related to an owner or director), country of tax residence and TRN or TIN.
  - A party is matched to invoices by customer or customer TRN, and to expenses by supplier TRN or,
    when the party or the expense has none, the exact supplier name. A different TRN is another
    supplier, whatever the name.
  - Accountants can tag; the rest of the profile stays admin-only.
- **Aggregation.** Invoices, credit notes and expenses of the Tax Period (the same documents as the
  return), in AED net of VAT as booked (a margin-scheme sale less the VAT on its margins; a disclosed
  agent's invoices are its principal's and left out), by party and type, income and expenditure apart.
  - Types (CTGTXR1 field 16.1.2): goods, services, intellectual property, interest, assets,
    liabilities, other. Dividends are kept apart: neither disclosed nor counted, for Related Parties
    or Connected Persons (they are not deductible, Art. 33(4), so Art. 36(1) does not reach them).
  - Default type: goods for goods invoice lines and purchases booked as cost of sales, assets for
    capitalised purchases, services otherwise. Change it per document (for interest, royalties,
    recharges or assets).
  - Loans, interest or benefits booked by journal have no counterparty: enter them as manual lines.
- **Thresholds** (CTGTXR1 §9.3 and §16, Nov 2024):

  | Schedule | Required when | Then disclosed |
  | -------- | ------------- | -------------- |
  | Related Parties (16.1) | all Related Party transactions **exceed AED 40,000,000** | each type above **AED 4,000,000** with all Related Parties |
  | Connected Persons (16.2) | one Connected Person received payments or benefits **above AED 500,000** | that person |

  These numbers are published only in the FTA guide; CTGTP1 announces an FTA Decision that had not
  been published on 11 Dec 2026. Values are gross: income and expenditure add up.
- **Export.** CSV, XLSX or PDF of the schedule (from the approved snapshot once approved). The TP
  method, arm's length value and market value columns are left for your adviser.
- **Consistency with the market value add-back.** The add-back for payments to Connected Persons
  above market value (Art. 36) stays a manual adjustment. The return warns when expenses flagged
  "connected person" come from an untagged supplier, or expenses from a tagged Connected Person are
  not flagged, and asks for the market value review when either has payments.

## Qualifying Free Zone Persons

For a company whose CT profile says Qualifying Free Zone Person (QFZP). Code: `backend/src/qfzp.rs`;
UI: the QFZP card in the CT return.

- **Rates.** 0% on Qualifying Income, 9% on the rest of taxable income, with **no AED 375,000 band**
  (Art. 3(2); CD116 Art. 2(1); CTGFZP1 §3.3). Within the de minimis, other income is Qualifying Income too
  (CD100 Art. 3(1)(d), "any other income provided that the Qualifying Free Zone Person satisfies the de minimis
  requirements"): only the excluded revenue (permanent establishments, Free Zone immovable property, IP other than
  qualifying IP; CD100 Arts. 5-7) is taxed at 9%.
- **Classification.** Every income posting of the period is classified:
  - classes: *qualifying*; *non-qualifying*; *excluded* (Free Zone immovable property as defined in
    CD100 Art. 4(3)(a), Domestic or Foreign Permanent Establishment, IP other than qualifying IP);
  - order: your choice on the document, then a rule for the item, the customer, the item type
    (goods / services) or the income account;
  - invoice revenue is split in the proportion of its lines (also when it is spread over a service
    period or counted when paid), each line at its revenue as booked (a margin-scheme line less the VAT
    on its margin);
  - revenue nothing covers stays **unclassified**, counts as non-qualifying and is flagged until you
    classify it. Nothing is assumed.
- **De minimis** (CD100 Art. 4; MD229 Art. 3). Non-qualifying revenue (unclassified included) must be
  at most the lower of **5% of total revenue** and **AED 5,000,000**. Excluded revenue is left out of
  both sides. Exactly the limit passes; 5% is rounded down to the fils, so one fils more fails.
- **Tax.** When met, taxable income (after losses) is split in proportion to revenue: the share of
  the excluded revenue is taxed at 9%; non-qualifying and unclassified revenue within the de minimis is
  Qualifying Income (0%). Costs are rarely spread evenly, so you can enter your adviser's own figure
  (*Taxable income of excluded revenue*, adjustment `qfzp_non_qualifying_income`), which replaces the split. A class that credit notes make negative keeps the share between 0% and 100%; when
  total revenue is negative, the share is all of the income if the taxed revenue is positive and none
  of it if not, so the split never flips.
- **Foreign tax credit.** Limited to this tax (Art. 47(2)), not to the tax at the normal rates.
- **Other conditions.** Each return answers, for its Tax Period, the conditions besides the de minimis
  (`ct.qfzp_conditions`): adequate substance (Art. 18(1)(a); CD100 Art. 8), audited financial statements (MD229
  Art. 5(1)(b); MD 84/2025), no election for the normal rates (Art. 18(1)(c), 19) and arm's length prices with
  transfer pricing documentation (Art. 18(1)(d), 34, 55). Not answered counts as met and is reported
  (`ct_qfzp_conditions_unanswered`, not asked in a period the status is lost for), as before the question existed.
- **Loss of status.** Failing the de minimis or a condition loses the status from the start of that Tax
  Period and for the next four, short periods counted as periods (Art. 18(2); MD229 Art. 5(2)). The return
  replays the earlier periods (up to 8): a filed or approved return keeps what its approved figures said (a
  later change of rules or profile cannot restore the status early), the others are worked out again; a failure
  inside a lost window starts nothing new. The period is then taxed at the normal rates, with the failing period,
  the reason and the last day (`status_lost_from`, `status_lost_reason`, `status_lost_until`) and the check
  `ct_qfzp_status_lost`. Example (tested): a short first period July to December 2024 fails the de minimis;
  2025 meets it and is still taxed at 9% above the band; 2028 is the last period without the status; 2029
  qualifies again.
- **Not checked by the app:** the Qualifying and Excluded Activities themselves (MD229 Art. 2), and FTA
  Decision 6/2026's agreed-upon procedures report for Designated Zone distribution.

Worked examples (unit tests in `qfzp.rs`, `tests/corporate_tax.rs`): with AED 100m of revenue, 5m of
non-qualifying revenue passes and 5,000,000.01 fails; with 980k qualifying and 20k non-qualifying revenue and
300k taxable income, nothing is taxed (the 20k is within the de minimis); with 7m of permanent establishment
revenue added, 7/8 of the taxable income is taxed at 9% from the first dirham.
Your adviser should confirm the reading against the FTA's Free Zone Persons guide (CTGFZP1, May 2024), which
predates MD229.

## API

| Method | Path | Role | Body / answer |
| ------ | ---- | ---- | ------------- |
| GET / PUT | `/api/companies/:cid/ct-profile` | read / admin | `Profile` (`exempt`, `exemption`, `bank_or_insurer`, `interest_accounts`; PUT keeps the tags and rules) |
| PUT | `/api/companies/:cid/ct-profile/related-parties` | accountant | `{ parties: Party[] }` → `Profile` |
| PUT | `/api/companies/:cid/ct-profile/qfzp-rules` | accountant | `{ rules: { by: "item"\|"customer"\|"item_type"\|"account", key, class: "qualifying"\|"non_qualifying"\|"excluded" }[] }` → `Profile` |
| GET | `/api/companies/:cid/filings/ct/:start/classification` | read | `{ revenue: QfzpLine[], related: TpTxn[], tp_manual, status, … }` |
| PUT | `/api/companies/:cid/filings/ct/:start/classification` | accountant, open return | `{ qfzp?: { <doc id>: class \| null }, tp?: { <doc id>: type \| null }, tp_manual?: Manual[] }`; `null` takes the document's choice back |
| GET | `/api/companies/:cid/filings/ct/:start/transfer-pricing?format=csv\|xlsx\|pdf` | read | the schedule file, sealed like every return file ([TAX-FILING.md](TAX-FILING.md#return-files)) |
| PUT / DELETE | `/api/groups/:id/tax-group` | owner of every member, session | `{ parent, effective_from, effective_to?, ownership: { <id>: "%" }, pre_grouping_losses: { <id>: AED } }` |
| GET | `/api/groups/:id/corporate-tax?start=&format=csv\|xlsx\|pdf` | owner of every member, session | `{ period, periods, members[], result, conditions[], mismatches[], no_trn[] }` or the file |

```ts
type Party = { id?: string; name: string; customer_id?: string; trn?: string; tin?: string; country: string;
               related_party: boolean; connected_person: boolean; basis: string };
type Manual = { party: string; type: string; income: boolean; amount: string; description?: string };
```

```ts
type Exemption = { category: 'a' | 'b' | 'c' | 'd' | 'e' | 'f' | 'g' | 'h' | 'i'; applied_on?: string;
                   approved_ref?: string /* ≤ 50 */; effective_from?: string };
// Profile: exemption?: Exemption (counts only with exempt: true); bank_or_insurer: boolean;
// interest_accounts: string[] (≤ 50 income or cost codes)
// PeriodInputs (PUT /filings/ct/:start `ct`): qfzp_conditions?: { substance?, audited_accounts?, no_election?,
// transfer_pricing?: boolean }; adjustments may hold `interest_specific` (Art. 31, return 9.2.6)
```

The CT return (`GET /filings/ct/:start`) now also carries `ct.transfer_pricing` (the schedule),
`ct.qfzp` (the split, the de minimis test, `status_lost_from`, `status_lost_reason` and
`status_lost_until`) and `ct.interest` (`{ expense, income, net, excluded }`), and the checks
`ct_tp_disclosure_required`, `ct_connected_disclosure_required`, `ct_connected_untagged`,
`ct_connected_unflagged`, `ct_qfzp_unclassified`, `ct_qfzp_de_minimis_breached`, `ct_qfzp_status_lost`,
`ct_qfzp_conditions_unanswered`, `ct_exempt_person`, `ct_exemption_pending` (information) and
`ct_exemption_mid_period`.
Errors (422 `fields`): `parties.<i>.*`, `rules.<i>.*`, `qfzp.<id>`, `tp.<id>`, `tp_manual.<i>.*`,
`exemption.category`, `exemption.applied_on`, `exemption.effective_from`, `exemption.approved_ref`,
`interest_accounts`, `interest_accounts.<i>`, `ct.qfzp_conditions`;
for Tax Groups `tax_group.parent`, `tax_group.ownership.<id>` (`ownership_below_95`),
`tax_group.effective_from` (`not_period_start`), `tax_group.effective_to` (`not_period_end`) and
`companies.<i>` (`owner_required`, `not_resident`, `not_juridical`, `qualifying_free_zone_person`,
`exempt_person`, `financial_year_differs`, `tax_settings_missing`).

## Penalties to avoid (CD75)

- **Late registration:** AED 10,000. It is waived when the first return is filed within seven months of
  the end of the first Tax Period.
- **Late return:** AED 500 per month for the first year, then AED 1,000 per month.
- **Late payment:** 14% per year, charged monthly.
- **Incorrect return:** AED 500 unless corrected before the deadline. A voluntary disclosure costs 1% per
  month on the difference.
- **Records:** keep them for seven years (Art. 56).

## Open points

- The FTA has published no transition rules between the cash and accrual bases.
- Whether the lease model in IFRS for SMEs (3rd edition) stays an operating-lease model was not
  confirmed.
- That financial years before June 2023 do not count for the "every earlier period" relief test is our
  reading of the defined term "Tax Period".
- How EmaraTax rounds the tax line was not confirmed; return inputs are whole dirhams.
- Some decisions were read only through FTA guide footnotes: MD 82, 115, 120 and 134 of 2023, and
  Cabinet Decision 49 of 2023.
- The transfer pricing thresholds (AED 40m, 4m, 500k) are in the FTA returns guide only; the FTA
  Decision announced for them was not found. Whether payments exempt under Art. 36(6) count was not
  confirmed. The drop-down values of form field 16.2.3 (payment or benefit) are not published.
- Connected Persons are tested one tagged party at a time; the guide adds "together with its Related
  Parties", which the app cannot know: add those amounts yourself.
- The Free Zone Persons guide (CTGFZP1) still cites MD 265/2023; MD229 replaced it.
- The Qualifying IP nexus formula of MD229 Art. 4 is an image in the published text and was not
  extracted: classify IP income yourself.
