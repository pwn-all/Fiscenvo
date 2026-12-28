# UAE Corporate Tax: how Fiscenvo computes it

This page explains the rules the Corporate Tax (CT) pack applies and where each comes from. It was
researched on 10 December 2026 from primary sources:
- the law and its implementing decisions (Ministry of Finance, Federal Tax Authority);
- the FTA's public guides. These are not legally binding and can lag the law: the Small Business
  Relief guide still shows the old 2026 end date.

Anything we could not confirm is listed under [Open points](#open-points). **The pack prepares figures
for your accountant to review; it is not tax advice.** See the [disclaimer](DISCLAIMER.md).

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
| MD302 | [Ministerial Decision No. 302 of 2024 on the Participation Exemption and Foreign Permanent Establishment Exemption](https://mof.gov.ae/wp-content/uploads/2024/12/2-Ministerial-Decision-No-302-of-2024-on-the-Participation-Exemption-and-Foreign-Permanent-Establishment-Exemption-on-the-Taxation-of-Corporations-and-Businesses-for-publishing.pdf) |
| MD116 | [Ministerial Decision No. 116 of 2023 on the Participation Exemption](https://mof.gov.ae/wp-content/uploads/2023/08/Ministerial-Decision-No.-116-of-2023-on-the-Participation-Exemption-for-Corporate-Tax-Purposes.pdf) (read 14 December 2026) |
| MD134 | Ministerial Decision No. 134 of 2023 on the General Rules for Determining Taxable Income (realisation basis, Art. 2 and 8) |
| CTGIDL1 | [FTA guide: Interest Deduction Limitation Rules](https://tax.gov.ae/Datafolder/Files/Guides/CT/Interest-Deduction-guide.pdf) (examples 20 and 21) |
| CD215 | [Cabinet Decision No. 215 of 2025](https://mof.gov.ae/wp-content/uploads/2026/03/Cabinet-Decision-No.-215-of-2025-on-Research-Development-Tax-Credit-en.pdf) on R&D Tax Credit (issued 31 December 2025; read 14 December 2026) |
| MD24 | [Ministerial Decision No. 24 of 2026](https://mof.gov.ae/wp-content/uploads/2026/03/Ministerial-Decision-No.-24-of-2026-on-the-Implementation-of-Certain-Provisions-of-Cabinet-Decision-No.-215-of-2025-on-Research-Development-Tax-Credit-en.pdf) on the R&D Tax Credit (18 March 2026; read 14 December 2026) |

The Tax Group, Free Zone and transfer pricing rules below were checked on 11 December 2026 against
these sources.

## Prepayments ("advance payments")

There is no special CT rule for prepayments. Taxable income starts from accounting profit (CTL Art. 20).
An expense is deductible when it is *incurred* (Art. 28). The FTA reads "incurred" as the moment the
accounting standard records the expense (CTGDTI1 §4.5.7). So **the year of the deduction depends on the
accounting basis**:

- **Accrual basis.** IFRS, or IFRS for SMEs when revenue is at most AED 50m (MD114 Art. 4).
  From years beginning 1 January 2027 the third edition retains the finance and operating lease model
  ([IASB project summary](https://www.ifrs.org/content/dam/ifrs/project/2019-comprehensive-review-of-the-ifrs-for-smes-standard/ifrs-standard/project-summary.pdf), p. 8).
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
    2026, and so is an advance paid to a supplier before its bill ([PURCHASING.md](PURCHASING.md#supplier-advances)).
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
  - Confirm FTA approval for a voluntary switch from cash to accrual (CTL Art. 20(6)). Above the cash
    ceiling, absent approval to stay on cash, accrual is mandatory (CTGACS1 §4.2.5).
  - The return leaves accounting profit as booked. On the first day of a change to accrual, it adds the
    cumulative difference between accrual and cash profits from earlier taxable periods, after automatic
    expense add-backs. This includes receivables, payables, deferrals and prepayments. A change to cash
    uses the opposite sign. Each change enters line 18 once, before interest and losses.
  - This is a reconciliation of the books, not a prescribed allocation method. Check it against the terms
    of the approval, especially where there are manual adjustments or opening balances predating these
    books. New approvals preserve each year's difference. For older approvals that lack this detail,
    the app reconstructs the difference from the books without changing the approved result.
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
| | Cash then accrual (AED 120,000 opening adjustment) | 36,450 | 47,250 | 83,700 |
| Profit AED 400k in 2026, 900k in 2027 | Accrual | 2,250 | 36,450 | 38,700 |
| | Cash | 0 | 47,250 | 47,250 (the 375k band of 2026 is wasted) |

The figures are checked by the unit tests in `backend/src/corporate_tax.rs`.

## How the CT pack computes the tax

1. **Tax Period.**
   - A company's first period can run for 6 to 18 calendar months (CTP003). No earlier CT period is
     offered once that start is set. The AED 12m interest threshold is prorated by days / 365 outside
     a full 12-month period (MD 126/2023 Art. 8). For example, 31 January–31 December 2025 is 335 days.
   - A change of financial year requires an application to the FTA (CT Law Arts. 57–58, FTA Decision 5/2023
     Art. 2). Enter the approved transition when changing a calendar with saved returns. It starts at the old
     year boundary and ends in the new year-end month. Saved returns keep their original boundaries.
     If an older installation already changed the calendar across a saved return, first restore the year
     end matching all saved dates, then enter the approved change and its transition.
     A filed December 2025 year followed by a June year end can have January–June 2026 as the transition
     and July 2026–June 2027 as the next full year. These dates record an existing approval.
     The FTA application must precede the period being shortened. A current period can be extended
     up to 18 months, and the next period shortened to 6–12 months (Decision 5/2023 Art. 2(2)–(5)).
   - Periods starting before 1 June 2023 are not Tax Periods (Art. 69).
   - The return and payment are due nine months after the period ends (Arts. 48, 53).
     Under FTA Decision 7/2024 Art. 2, both fall on 31 December 2024 for a first period ending by
     29 February 2024 when the taxpayer confirms incorporation, establishment or recognition under
     UAE law on or after 1 June 2023 (`ct_uae_formation`). Reconcile any earlier deadline retained on
     a filed return with the FTA (`ct_first_deadline_review`). The app moves a
     weekend due date to the next business day; check UAE public holidays yourself.
2. **Who is taxable.** Natural persons are taxable only when business turnover exceeds AED 1m in a
   January–December calendar year starting in 2024 or later (Cabinet Decision 49/2023, CTGRNP1 §3.3.2). Confirm business turnover for approval. An open earlier year without turnover neither creates nor consumes
   losses or R&D credits. Its revenue and accounting basis still inform the provisional computation. Confirm turnover
   before approval for years affecting losses, credits, the revenue ceiling or a change of basis (`ct_prior_turnover_missing`).
   An Exempt Person owes nothing from its exemption's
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
   - Expense tags apply only to costs that reduced profit before tax. Corporate Tax booked below that
     line (for example on 8000) is already excluded. The same cost on 6300 requires the Corporate Tax tag. Corporate
     Tax a voluntary disclosure or a journal sets against 2600 is added back whatever expense account it is on, and a
     refund of it booked there is not taxed. What the same entry has on 8xxx explains 2600 first: other costs in it stay
     deductible.
   - 50% of entertaining customers, shareholders, suppliers or business partners (Art. 32). Staff
     entertainment is fully deductible.
   - In full: fines and penalties (except compensation for damages or breach of contract),
     non-qualifying donations, bribes, distributions, Corporate Tax, foreign tax, and a natural-person
     owner's drawings (Art. 33).
   - A purchase goes by its tag. Entertainment is of clients unless tagged otherwise. What no purchase books (a journal,
     a bank line, a voluntary disclosure) goes by its account: 6500 Entertainment is of clients and 7370 Tax penalties
     are fines. Book staff events without a purchase to another account.
   - The owner's private share of mixed costs. The rules above apply to the business share only, so a
     cost is never added back beyond its amount.
   - Each rule takes its share of what the one before leaves of a cost: first the excess over market value, then the
     private share, then the percentage of the tag. AED 100,000 paid to the owner for client entertainment worth
     40,000 adds back 60,000 and half of 40,000: 80,000. With no tag and a private share of 50% it is 80,000 too; with
     neither, 60,000 (test `a_cost_above_market_value_is_added_back_once`). An excess you enter as `connected_excess`
     may be about a salary or a benefit that no purchase holds, so it leaves the add-backs of purchases whole. How much of
     it is about purchases is a second figure, `connected_excess_purchases` (at most the first): that part is taken off the
     period's purchases from connected persons in proportion before their tags and private shares. The return asks for it
     (`ct_connected_excess_purchases`, a warning) when such a purchase has a tag or a private share. AED 100,000 of the
     owner's salary above market value and 50,000 of client entertainment billed by him add back 100,000 and 25,000 (test
     `an_excess_of_the_salary_leaves_the_add_backs_of_purchases`).
   - Payments to connected persons above market value (Art. 36; you assess the excess), or the excess the transfer
     pricing values recorded in the return show ([Transfer pricing values](#transfer-pricing-values)). Not for a
     company whose shares are listed on a Recognised Stock Exchange or one under the regulatory oversight of a
     competent authority in the UAE (Art. 36(6)(a)-(b): the CT profile's *listed*, *regulated*, or *bank or insurance
     provider*): nothing is added back for its connected persons, a `connected_excess` entered is dropped with the
     warning `ct_connected_excess_exempt`, the market value review (`ct_connected_persons_review`) is not asked, and
     the payments are still disclosed (test
     `listed_or_regulated_companies_pay_connected_persons_without_the_market_value_limit`). In a Tax Group each
     member's own profile decides for its payments. No Cabinet Decision under Art. 36(6)(c) was found.
   - Costs of earning exempt income (Art. 28(2)(b)): the adjustment `exempt_income_costs`.
   - Interest on Related Party loans that Art. 31 disallows (return field 9.2.6): a manual add-back.
   - Include only exempt income already recognised in profit before tax (Art. 22). A dividend
     may be in revenue or other income. Enter it once. The manual exemption is limited to positive
     income account balances after exempt gains already entered under [participations](#participations).
   - With the [realisation basis](#realisation-basis) elected, unrealised gains and losses in its scope come out.
   - Then the [interest limitation](#interest), after every other adjustment and before losses.
6. **Small Business Relief** (Art. 21; MD73 as amended by MD131).
   - Conditions:
     - the person is resident and is neither a Qualifying Free Zone Person nor a constituent company of an MNE group
       under [CD 44/2020 Art. 1](https://mof.gov.ae/wp-content/uploads/2022/08/CabinetDecisionno44of2020onMultinationalCompanies.pdf).
       For multinational members enter consolidated revenue for the immediately preceding fiscal year
       (`ct.mne_prior_revenue`). AED 3.15 billion or more, or a missing answer, blocks the election.
       Each Tax Group member supplies its own answer. The profile amount for transfer pricing covers the current period;
     - revenue is at most AED 3m in this **and every earlier** Tax Period. A natural person's is the higher of these
       books' revenue and the turnover declared in the return, as the person's other businesses count (test
       `a_natural_persons_turnover_decides_the_relief`). A disclosure's change of revenue moves both (test
       `a_disclosed_sale_moves_a_natural_persons_turnover`). The years in a Tax Group count too: the group's revenue for the
       Parent, whose periods they were, its own line's for a Subsidiary; while the group's return is not marked filed, the
       company's own books' (test `revenue_of_the_groups_years_ends_small_business_relief`);
     - the period starts on or after 1 June 2023 and ends by 31 December 2029.
   - If elected, taxable income is deemed nil. That period's losses are neither used nor created; earlier
     losses are kept, unless the ownership and business continuity of item 7 fails in that period: then
     they are lost as in any other period (Art. 39). The interest limitation does not apply either (Art. 21(2)):
     interest carried in is neither deducted nor lost, and return line 19 is lines 1-18 added up (test
     `relief_year_leaves_interest_carried_out_of_line_19`).
   - A subsequent disclosure retests earlier revenue and restores an existing election when the last threshold breach is reversed.
   - The pack shows the tax without the relief so you can compare.
7. **Losses** (Art. 37–39).
   - Enter a migrated balance with the last day of the period that generated it. Only subsequent
     periods can use it. Exclude losses before CT or before the recorded first period ends (Art. 37(3)).
     The earliest six-month company period ends 30 November 2023. Natural persons use 31 December from 2024.
     Invalid opening balances are flagged and excluded from open computations. A loss already carried out of that period in the books takes precedence.
   - A loss is added to a pool, kept however old: a return replays every earlier Tax Period back to the first one
     (none before June 2023), and an approved or filed one hands on its snapshot's pool (test
     `loss_from_ten_periods_back_still_available`: a 2024 loss in the 2034 return, with or without a return approved
     in between). One not approved is worked out as its own return works it out (`filings::ct_replay`): from the books,
     with its own errors of earlier periods, its transfer pricing adjustments from its documents and the values its
     return recorded (test `an_earlier_return_worked_out_again_keeps_its_transfer_pricing`), and a Qualifying Free Zone
     Person's 0%/9% tax.
   - Use of the pool is mandatory: oldest first, at most 75% of taxable income before relief.
   - The pool is lost unless at least 50% of ownership is unchanged or the same business continues, each loss tested
     from the period it arose in (below).
     Natural persons are not tested, nor a company whose shares are listed on a Recognised Stock Exchange (Art.
     39(3); *Shares listed on a Recognised Stock Exchange* in the CT profile, `listed`): its return asks no continuity
     question, reads no shareholder register (`ct.loss_continuity.listed`) and keeps its losses and R&D credits whoever
     owns it (test `a_listed_company_keeps_its_losses_and_credits_whoever_owns_it`). A Tax Group follows its
     Parent's answer, listed or not: a Subsidiary's pre-grouping losses are tested on its own ownership (Art. 42(5)).
   - A [voluntary disclosure](TAX-FILING.md#voluntary-disclosures) works its period's loss relief out again from the
     corrected taxable income before losses: the loss of the period, the losses used within the 75% and those carried
     out (`corporate_tax::relieve_again`), from the losses the return brought in, received and transferred. Later
     returns replay from it. One approved or filed in between keeps the losses it used and transferred, and the rest
     passes through it (`corporate_tax::losses_through`). When that return used more than is now there, or less than
     the 75% it now had to use (Art. 37(4)), the check `ct_filed_return_losses_changed` (warning) names it: it needs
     a disclosure of its own. Under Small Business Relief the corrected period still neither uses nor creates a loss
     (Art. 21(2)(d)). Test `a_disclosure_that_changes_a_loss_carries_it_on`: 2026 filed on 500,000 and corrected by
     -1,300,000 is a loss of 800,000; 2027 uses 750,000 of it; 2027 corrected by +400,000 uses all 800,000.
   - A return's result keeps the pool it brought in, each loss with the period it arose in (`losses_brought_in`), so
     a disclosure gives back what the period used with its own dates (`corporate_tax::brought_in`), for the
     continuity test of later periods. Results kept before December 2026 do not have it: what they used comes back
     dated from the start of Corporate Tax, the strictest test.
   - Losses from before a company's first Tax Period are never relieved (Arts. 37(3)(a)-(b), 69): the profile refuses
     them, and a return leaves out one that an earlier approval still carries or that comes out of a Tax Group. A
     pre-grouping balance is dated the day before the member joined, so one declared for a member that joined on the
     first day of its first Tax Period is left out of its own later returns (Art. 42(5)). The check
     `ct_opening_loss_invalid` (warning) names the dates. The group's return uses the balance as declared: declare
     only Tax Losses of the member's own Tax Periods.
   - A later return's own disclosure starts from the losses it carries in now, when a submitted disclosure of an
     earlier return changed them: that disclosure's result passed through the returns approved or filed between
     (`filings::ct_carried_in`). The check `ct_filed_return_losses_changed` still names such a return. In the test,
     2026's loss reduced to 500,000 and 2027 then corrected by -1,000,000: 2027 relieves 300,000 of its 400,000 from
     the 500,000 and 200,000 of 2026 reaches 2028. A period between that is neither approved nor filed in the app is
     worked out again from its books on the way (test `a_disclosure_reaches_a_filed_return_through_a_period_never_approved`).
   - A return whose ownership continuity failed passes nothing carried in on, even when it had nothing then: a loss a
     disclosure of an earlier period restores stops there (`continuity_failed` in its result; test
     `a_loss_restored_later_does_not_pass_a_return_whose_continuity_failed`). Results kept before it take it from the
     return's answer (`filings::ct_result`), which alone decides when nothing is carried in.
   - Each loss is tested from the start of the Tax Period it arose in to the end of the one using it (Art. 39(1)(a)):
     when the return does not answer the question, the shareholder register is read from the start of **every**
     earlier Tax Period (and of the opening losses' periods), not only of those carried in now. A test that fails from
     one day fails from every earlier one, so the return records the end of the latest period it fails from
     (`ct_result.continuity_cut`): the losses that arose then or before are lost (`losses.forfeited`), later ones are
     used as usual. A loss a disclosure of such a period gives back later stops at that return too, on every path that
     carries losses through a filed return (`losses_through`, `relieve_again`; tests
     `each_loss_and_credit_is_tested_from_its_own_period`, `a_loss_given_back_later_is_tested_from_its_own_period`: 30%
     sold in 2025 and 30% more in 2027, 2027 keeps 2026's loss and loses the 800,000 a 2025 disclosure gives back,
     whether it comes before 2027 is filed or after). Returns approved before December 2026 did not record it: what they
     passed on is as they were filed.
8. **Tax.** 0% on the first AED 375,000 of each Tax Period, never pro-rated (CD116), and 9% above. It is settled in
   the order of CTL Art. 44 (as replaced by Federal Decree-Law 28/2025): the [foreign tax credit](#foreign-tax-credit),
   limited per source of income, then the [R&D tax credit](#rd-tax-credit); the rest is payable (EmaraTax's tax
   summary shows both credits together as line 25, Tax Credits, and the rest as line 26).
9. **Warnings.**
   - Net interest above AED 12m with what was brought forward ([Interest](#interest)): the limit applies.
   - Full IFRS and an audit above AED 50m of revenue.
   - An SBR election that is not available.
   - Relief that would save tax.
   - A lost loss pool.

## The return as EmaraTax shows it

Each Tax Period's return (`GET /filings/ct/:start`) carries the Corporate Tax return as EmaraTax lays it out
(`ct_schedule.rs`; FTA CT return user manual pp. 43-57; CTGTXR1 §6, §9-11), every amount beside the **whole
dirhams** EmaraTax shows and you type in (a filed return shows even the tax line so: 9% × (taxable income − 375,000)
= x.24 as x; half a dirham is shown away from zero, EmaraTax's own rule for .5 is not confirmed):

- **`ct.accounting_schedule`**, on the return's basis:
  - the statement of profit or loss: operating revenue, expenditure incurred in deriving it (cost of sales), gross
    profit; salaries, wages and related charges, depreciation and amortisation, fines and penalties, donations, client
    entertainment, other expenses and their total; dividends received and other non-operating revenue; interest income
    and expenditure, gains and losses on disposals of assets, foreign exchange gains and losses, each with its net; the
    net profit, which is the return's accounting income (profit before Corporate Tax). A line is read from each posting
    line once: an asset's disposal, its invoice's other income and a partial retirement's loss are disposals; then
    interest (the [interest accounts](#interest) and the [sub-types](LEDGER.md#account-sub-types) interest income and
    finance cost), exchange differences (sub-type `fx`, gains and losses per account), the revenue lines and cost of
    sales; the operating costs by the purchase's tag (fines, donations, client entertainment; without a purchase, 6500
    Entertainment is client entertainment, and 7370 Tax penalties are fines whatever booked them), by sub-type (salaries,
    depreciation, also each asset class's depreciation account), else
    other expenses. Dividends received are the income accounts of sub-type dividends and, of the other income, the
    dividends listed in the return's income from participations (in a Tax Group's schedule the accounts only).
    Disposals at a gain and at a loss in one period show as their net (a known shortcut). The
    salaries line is a payroll total: a member without payroll totals sees it blank, also in an approved return's
    snapshot and its files (as the Free Zone schedule's salaries per emirate);
  - other comprehensive income: nil (the app books none), so total comprehensive income is the net profit;
  - the statement of financial position at the period's end by sub-type: current assets, property, plant and
    equipment, intangible, financial and other non-current assets, current and non-current liabilities, share
    capital, retained earnings (with the earnings not closed to it), other equity, each total;
  - on the **cash basis** the statement of profit or loss only (CTGTXR1 §6.1);
  - the average number of employees in the period, to one decimal: the days each employee (People) was employed in
    it over its days; EBITDA (net profit before interest, depreciation and amortisation, an accounting figure, not the
    interest limitation's);
  - `audit`: why audited statements are required and the return's answers ([below](#audited-financial-statements)).
- **`ct.tax_summary`**, lines 1-26: accounting income (1); the realisation basis (6), UAE dividends (8, the
  `exempt_income` adjustment) and participations (9) taken out; non-deductible expenditure (14: the add-backs not named
  elsewhere, 50% of client entertainment, fines, donations, private use and the others); interest (15: Art. 31's
  add-back and the limitation's adjustment); related parties and connected persons (16: the excess over market value
  and transfer pricing, upward less downward); other adjustments (18: other add-backs, errors of earlier
  periods, other deductions); taxable income before losses (19), losses used (20), received from another company of
  the group (21), pre-grouping losses (22), taxable income (23), the tax (24), tax credits (25), tax payable (26).
  Lines 1-18 add up to 19 and 19-22 to 23 to the fils. A loss period shows 19 and 23 negative, as EmaraTax does; under
  Small Business Relief line 23 is nil. Lines the app does not compute (2-5, 7, 10-13, 17) are nil.

The return's files carry both: the JSON whole, the CSV line by line, and **XLSX** and **PDF** files in this layout
(`GET /filings/ct/:start/export?format=xlsx|pdf`), each sealed like every return file
([TAX-FILING.md](TAX-FILING.md#return-files)). A Tax Group's report carries the same for the group
([below](#tax-groups)). An approved or filed return keeps its snapshot: a return approved before this layout existed
shows it from the live books.

IFRS for SMEs retains the distinction between finance and operating leases in Section 20 of the third edition.

### Audited financial statements

Federal Decree-Law 32/2021 on Commercial Companies, Art. 27, requires every mainland LLC and joint stock company to have its accounts audited annually regardless of the tax thresholds.

Audited financial statements are required (CT Law Art. 54(2); Ministerial Decision 84/2025 Art. 2 for Tax Periods from
1 January 2025, MD 82/2023 before) of a person outside a Tax Group whose revenue exceeds AED 50 million in the period
and of every Qualifying Free Zone Person whatever its revenue; a Tax Group prepares audited special-purpose aggregated
statements (MD 84/2025 Art. 2(2); FTA Decision 7/2025 Art. 2(2)), before 2025 above AED 50 million. While the return
does not say the statements were audited (`ct.audited`), the check **`ct_audit_required`** (warning) names why
(`revenue_above_50m`, `qualifying_free_zone_person`). The return's audit answers (`ct.audited`, `ct.audit_opinion`,
`ct.auditor`) go into the schedule.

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
  a bank or insurer, its depreciation too (MD126 Art. 12(5)).
- **The limitation (Schedule 19; Art. 30(1)-(4); MD126 Art. 8-9; CTGIDL1 §6).** When the period's net interest
  with the disallowed interest brought forward (19.2.4) exceeds the de minimis, net interest is deductible up to the
  higher of the de minimis and 30% of adjusted EBITDA (19.2.6): taxable income before this rule and before losses,
  plus the period's net interest and the depreciation and amortisation in the P&L (the depreciation accounts, the
  right-of-use role 7210 and each registered asset's class account) as far as taxable income deducts it (MD126 Art. 9(1)(b)):
  not what a price above market value, private use or its tag adds back. Nil if negative (19.2.5). What is not deductible is
  carried forward and deducted in the next ten Tax Periods, the oldest first (Art. 30(4): the brought-forward amounts
  go before the period's own, as the FTA's example 21 does), and expires after the tenth (19.3.4). The return shows
  the schedule (`ct.interest_cap`, also in `ct_result.interest` with the carried amounts in `interest_after`) and
  adds the period's disallowed amount (19.2.8) and deducts what was brought forward and used (19.2.9); within the de
  minimis everything brought forward is deducted. Examples (tests `corporate_tax::interest_*`): net interest
  12,000,001 with EBITDA 10,000,000 disallows AED 1; 20m with EBITDA 40m deducts 12m and carries 8m, which a next
  year of 2m within the de minimis deducts in full; FTA example 21 (22.6m brought forward, 19m of the year, EBITDA
  77m) deducts 23.1m and carries 18.5m of the year's own.
- **Not modelled:** interest on debt agreed before 9 December 2022 (MD126 Art. 11) and on Qualifying Infrastructure
  Projects (Art. 14), a member's pre-grouping disallowed interest in a Tax Group (MD126 Art. 12(1)), and interest
  disallowed by the transfer pricing values. Book them as you see fit with your adviser (other add-backs or
  deductions). Carried interest starts in this app: interest disallowed before it is not entered.

## Foreign tax credit

The return lists each source of foreign income included in the period's taxable income (`ct.foreign_tax`: country,
income, foreign tax paid, evidence). A source's credit is the foreign tax paid, at most the UAE tax due on that
income (Art. 47(2)), taken as the period's tax at its average rate: tax x income / taxable income (the income at most
the taxable income). What a source cannot use is lost, never carried forward or back (Art. 47(3)), and another
source's room is not used by it. A Qualifying Free Zone Person's base is its own tax; a Tax Group's, the group's.
When source limits together exceed UAE tax, the schedule allocates the total credit in proportion to
those limits, rounding cumulative amounts to fils. This allocation reconciles the display. Each row
reports applied credit and unused foreign tax.
The FTA Double Taxation Relief Guide (CTGDTI1 §4.9.2) applies the weighted average rate to net foreign income. Example (test `foreign_tax_credit_per_source`): taxable
income 575,000 (tax 18,000) with two sources of 100,000, A paying 20,000 and B nothing: A's credit is 18,000 x 100,000
/ 575,000 = 3,130.43. Each source needs its net income (`ct.foreign_tax.<i>.income`, required).
Only historical approved and filed snapshots retain a single claim. Re-enter old drafts by source before approval.
New submissions reject `adjustments.foreign_tax_credit`.

## R&D tax credit

CD215 and MD24, for Tax Periods starting on or after 1 January 2026 (CD215 Art. 13; MD24 Art. 17). CTL Art. 44(3)
settles the tax with such a credit after the withholding tax credit (none: Withholding Tax is levied at 0%) and the
foreign tax credit.

- **Projects.** An R&D Project the Emirates Research and Development Council pre-approved (CD215 Art. 3(1)(b); MD24
  Art. 4) is marked on the project: *Pre-approved by the Emirates Research and Development Council*, with the Council's
  reference and the approval date, the proof the claim is filed with (CD215 Art. 9(1)(a); [PROJECTS.md](PROJECTS.md)).
  Only these projects can be claimed. A project whose mark is removed drops out of the returns not approved yet (check
  `ct_rd_project_not_approved`); approved returns keep their snapshot.
- **The claim** (the return's *R&D tax credit* section; made in the return of the period the spend is incurred in,
  CD215 Art. 9(2)). Per project, the qualifying spend by category:
  - Staff Costs before the uplift (MD24 Art. 8): salaries, allowances, medical insurance, pension, gratuity, bonuses,
    benefits in kind and training of the R&D Staff, for staff not full time on R&D their time's share; no stock option
    plans, no recharges from a member of the same Tax Group;
  - consumables (Art. 9), subcontracting to a person in the UAE (Art. 10), and the arm's length share contributed
    under a cost contribution arrangement (Art. 11);
  - costs capitalised for an internally generated intangible go under their own category (CD215 Art. 5(1)(f)).

  The return also asks the average R&D Staff of the period: each month's full-time equivalent R&D Staff added up and
  divided by the months with R&D activity (MD24 Art. 2(4)).
- **From the books.** For each pre-approved project the section shows what the period's books hold: the time logged on
  it at the members' cost rates and purchases tagged to it as salaries or benefits (staff costs); materials, utilities,
  software and other costs (consumables); professional fees (subcontracting); and the rest tagged to it (capitalised,
  not deductible or other categories), which is not suggested. *Use the figures from the accounts* copies them into the
  claim. What qualifies is your judgement (CD215 Art. 5(3): wholly and exclusively for the R&D, deductible, not funded
  by a grant, under no other relief).
- **The minimum.** A project counts only with at least AED 500,000 of spend in the period, before the uplift (CD215
  Art. 5(3)(b)): 499,999.99 earns nothing, 500,000.00 counts (test `rd_project_below_the_minimum_earns_nothing`).
- **The uplift.** Staff Costs count at 130% (MD24 Art. 8(3)).
- **The rates** (MD24 Art. 2(1), (7)) apply to the qualifying expenditure of the counted projects, uplift included:
  - 15% on the first AED 1,000,000, with at least 2 R&D Staff on average;
  - 35% on the next 1,000,000, with at least 6;
  - 50% from 2,000,000 to 5,000,000, with at least 14.

  A slice whose staff minimum is not met takes the highest rate whose minimum is met. Fewer than 2 staff earn nothing.
  Nothing above AED 5m earns a credit, so a period's credit is at most AED 2,000,000. Each slice is rounded to the
  fils. Examples (test `rd_tiers_at_their_boundaries`):
  - 1,000,000.10 with 6 staff: 150,000.00 + 0.04;
  - 3,000,000 with 5.99 staff: 450,000; with 6: 850,000; with 14: 1,000,000;
  - 5,000,000 or more with 14 staff: 2,000,000.
- **Not available** (`ct.rd.blockers`, check `ct_rd_claim_blocked`): a Tax Period starting before 1 January 2026 (one
  starting 31 December 2025 is out); a natural person (CD215 Art. 1: juridical persons); a period the company is not
  subject to Corporate Tax in, as an Exempt Person (Art. 4(1)); Small Business Relief applied (Art. 4(2)); fewer than 2
  R&D Staff; no project at the minimum. A Qualifying Free Zone Person claims only when the
  return confirms that its income from the R&D activities is taxed at 9% or that it is subject to Top-up Tax (Art.
  3(2)).
- **Late claims** (CD215 Art. 9(3)): a claim submitted after the return's due date is not considered unless the FTA
  accepts it in exceptional circumstances. A return still open after its due date (it can only be submitted from
  today) earns nothing (`claimed_after_due_date`) until you tick *The FTA accepted this claim after the due date*
  (`ct.rd.accepted_late`; test `rd_claim_after_the_due_date_needs_the_ftas_acceptance`). An earlier return still open
  after its due date counts the same way in a later return's figures: its credit reaches them only once the box is
  ticked (test `a_late_claim_in_an_earlier_open_return_carries_nothing`). So does one approved before its due date but
  neither sent to the integrator nor marked filed by then: later returns work it out again as an open one
  (`filings::carried_from`); sent in time (*submitted*), its claim stands and the return is not told it is blocked
  (test `an_approved_claim_not_submitted_by_its_due_date_carries_nothing`). Marking a return with a
  credit filed after its due date answers `409 rd_claim_late` unless that box is ticked: reopen it and remove the claim
  or confirm the FTA's acceptance. Sending such a return to the integrator after its due date (*Submit*, `POST
  …/filings/ct/:start/submit`) is refused the same way before the integrator has it (test
  `an_integrator_is_not_sent_a_late_rd_claim`). A Tax Group return marked filed late is refused the same way unless a
  member's return confirms it (test `a_late_rd_claim_in_a_group_return_needs_the_ftas_acceptance`, with the Parent's
  short first Tax Period set in the test database); until it is marked filed by its due date, its claim reaches the
  group's later periods only so confirmed (`tax_group::replay`).
- **Use and carry-forward.** The credit reduces the tax left after the foreign tax credit. Credits carried in go
  first, the oldest first, then the period's own (CD215 Art. 6(1)-(2)). The rest is carried forward without a time
  limit (Art. 6(3)) and never refunded (MD24 Art. 2(2)). The return shows `ct.rd` (per project `lines`, `tiers`,
  `credit`, `brought_forward`, `used`, `used_from`, `carried_forward`, `forfeited`, `clawback`) and the line
  *Less: R&D tax credit* before the tax payable. The `used_from` breakdown preserves the origin of credits used.
  Older returns without the breakdown use the last claim date for restored credit. Check continuity for those
  returns if several years of credits were used. A voluntary disclosure recalculates the credit used against
  the corrected tax and carries the balance into subsequent open periods
  ([TAX-FILING.md](TAX-FILING.md#voluntary-disclosures); test `a_corporate_tax_disclosure_never_refunds_a_credit`).
  A return approved or filed in between keeps the credit it used, oldest first, and its own claim; what the
  disclosure restored passes through it (`corporate_tax::rd_through`; test `rd_tax_credit_from_projects_to_the_return`:
  2026 corrected after 2027 was approved, the 11,250 restored reaches 2028), unless that return lost what it carried
  in: ownership continuity failed or a claw-back applied (`ct.rd.carried_lost`: `continuity` (the return's answer) or
  `clawback`, recorded even when nothing was carried in then, judged on the period's first day and whether it was a
  Qualifying Free Zone Person, as its result keeps them; results kept before that judge by the period's last day; for
  the shareholder register's per-period test see *Ownership* below), so a credit restored since is lost there too,
  and after a claw-back the
  credit used counts afresh (MD24 Art. 5(1), 16(2); test `rd_through_a_period_that_lost_what_it_carried`). A
  disclosure that takes credit away (more tax of its period uses more of it) while a later filed return used that
  credit lists that return (`rd_overused`: its period and the amount it used beyond what is left; *Later returns used
  R&D tax credit…* on the disclosure; a group disclosure lists the group's later returns the same way): that return
  needs its own disclosure (`corporate_tax::rd_shortfall`). What reaches it passes through the periods between as later
  returns carry it, one never approved (or not marked filed, for a group) worked out from its books (tests
  `rd_overuse_counts_a_period_never_approved_between`, `a_group_disclosure_lists_later_returns_that_used_its_rd_credit`).
  A disclosure changing Small Business Relief rechecks MD 24/2026 Art. 16 using the R&D balances before
  forfeiture (`ct_result.rd_brought_in`). It suspends a current claim during relief. Confirm any repayment
  already settled with the FTA separately. Check the original balances if an archived return lacks this breakdown.
  A return filed with no R&D schedule (nothing carried in nor claimed then) uses in its own disclosure a credit that
  reaches it since; one that applied Small Business Relief or was not a Taxable Person within five years of the last
  claim passes none of it (*shortcut:* such a return is tested by its end, its start not being kept); a return
  without a claim of its own passes on the last claim that reaches it now (test
  `rd_reaching_a_period_filed_without_a_schedule`). That disclosure starts from the credits that reach the
  return now (`filings::ct_carried_in`, `corporate_tax::rd_rebase`), not those it was filed with: in the test, 2026
  corrected again leaves 2027 18,000 of the 96,750 it used, and 2027's disclosure, its income unchanged, pays 78,750
  more.
  Examples:
  - test `rd_credit_after_the_foreign_tax_credit`: taxable income 2,000,000 (tax 146,250), a foreign tax credit of
    10,000 and one project with AED 600,000 of consumables and 2 R&D Staff: 90,000 off, 46,250 payable;
  - test `rd_unused_credit_used_next_year_oldest_first`: 2026's 90,000 against a tax of 11,250 carries 78,750; in 2027
    (tax 90,000, its own credit 75,000) the 78,750 goes first, then 11,250 of 2027's, and 63,750 is carried.

  A Qualifying Free Zone Person's earlier period not approved yet is worked out again at its own 0%/9% tax, so the
  credits carried from it are what that tax used (test `an_earlier_qfzp_period_worked_out_again_keeps_its_rd_credit`).
- **Ownership** (MD24 Art. 5): a credit carried in is lost when less than 50% of the ownership stayed with the same
  persons from the start of the period it arose in to the end of the one using it (Art. 5(1)(a)) and the same or a
  similar business did not continue (Art. 5(1)(b); check `ct_rd_forfeited_continuity`). The return's continuity answer
  (the losses question) decides for all of them; without one, the shareholder register is read from the start of every
  earlier Tax Period, as for losses, and the credits that arose in a period ending on or before the recorded
  `ct_result.continuity_cut` are lost while newer ones pass. A credit a disclosure gives back later meets the same cut
  in every return it passes, filed before or after that disclosure (`rd_before_use`, `rd_rebase`, `rd_shortfall`; test
  `a_credit_given_back_later_is_tested_from_its_own_period`: 30% sold in 2026 and 30% more in 2028, 2028 uses 2027's
  75,000 and never the 54,000 a 2026 disclosure gives back: its own disclosure of +500,000 owes 60,000, not 6,000; test
  `a_credit_restored_later_does_not_pass_a_period_whose_register_failed`). The question shows unticked when the
  register sets a cut (`ct.loss_continuity.holds`). An answer that continuity holds while the register sets a cut
  raises `ct_register_ownership_changed`. A listed company (Art. 5(2)) is not tested: the CT profile's `listed`. A Tax
  Group follows its Parent's answer (no register).
- **Claw-back** (MD24 Art. 16(2)): within five years of the end of the Tax Period of the last claim, a period that
  applies Small Business Relief, in which the company is a Qualifying Free Zone Person when that claim was not made as
  one, or in which it is no longer a Taxable Person (an Exempt Person) shows every credit used so far to repay
  (`ct.rd.clawback`, check `ct_rd_clawback`); the credits not used are lost (check `ct_rd_forfeited_clawback`, alone
  when nothing was used: nothing to repay). The window ends on the same day five
  years later: a claim for a period ending 31 December 2026 runs to 31 December 2031, so a 2031 period still claws
  back and a 2032 one does not (test `rd_clawback_within_five_years`). The amount is not added to the period's tax
  payable: the FTA prescribes how and when it is repaid, and no other credit, relief or loss may reduce it (CD215 Art.
  8(3)). Liquidation and moving the company abroad, also in Art. 16(2), are not in the books: report them yourself.
- **Tax Groups** (MD24 Art. 2(3), 13): the group's computation adds up the members' claims, their spend and R&D Staff
  together for the thresholds (test `rd_claims_added_up_for_the_group`: two members with one R&D Staff each earn 15%
  together), uses the credit against the group's tax and carries it with the group through its filed returns.
  For a Cost Contribution Arrangement, each party includes all of its arrangement's eligible staff in its own
  total (Art. 2(3)–(6)). Enter the same `arrangement_ref` and monthly average `arrangement_staff` for each
  participating project. Report only the company's share of expenditure. The group counts each arrangement's
  FTEs once. Three shared staff and two AED 1m contributions give AED 300,000 credit. Reconcile workers
  split across several arrangements before entering the totals. Multiple contributing members must identify
  each arrangement and agree on its staffing or the group calculation returns `409 rd_arrangement_staff`.
- **Documents** (CD215 Art. 9(1); MD24 Art. 12): with a credit the return reminds you to file the claim with the
  Council approval, a senior management declaration, the breakdown of the spend and audited financial statements
  (`ct_rd_claim_documents`; `ct_rd_audit_required` blocks approval and filing of a positive claim until audited statements are confirmed, including for each claiming group member), and to keep
  the technical records for seven years.
- **Not modelled:** pre-grouping credits of a member that joins a Tax Group (MD24 Art. 13(2)); credits transferred to
  another company or on a business restructuring (Art. 6-7); Top-up Tax (Art. 14); the claw-back of one project whose
  conditions failed (CD215 Art. 8). For that, remove the project's mark and repay as the FTA tells you.

## Participations

Use the same **issuer registration reference** (`issuer_ref`) and residence country for holdings in the same
legal entity. For each income date the app combines the ownership and cost of matching holdings, including
those of other Tax Group members on the group return (MD302 Art. 3, CTGTGR1 §8.4.2). The company name
alone cannot establish identity. Unlinked holdings stay separate. Use the actual cost and share held by each
member. Check additional holdings of Qualifying Group members outside this Tax Group separately.

The participation exemption (Art. 22–23, MD116 and MD302). **Settings → Tax → Participations** (`PUT
/ct-profile/participations`, accountants) records each holding: name, country, share of capital, acquisition cost,
date acquired (and disposed of), the intention to hold 12 months, the rate of the tax on its profits, whether it is a
Qualifying Free Zone Person or Exempt Person, the 5% profit and liquidation rights, and your confirmation of the 50%
asset test. Each return lists the period's income from them (`ct.participation_income`: dividend, gain or loss on
disposal, exchange difference or impairment, dated, gains positive). The income date must fall within the
return and between acquisition and disposal, including those dates. A holding edited after a draft was saved
is checked again. An out-of-range line no longer earns an exemption.

For periods starting **on or after 1 January 2025**, MD302 replaces MD116 (Arts. 15–16). AED 4 million
of aggregate acquisition cost now satisfies both the minimum holding and the profit and liquidation
rights condition (Art. 8). The asset test applies only to Related Parties (Arts. 9–10). Confirm
`related_party: false` for an unrelated investment. Where this is unknown the asset test remains in use.
Earlier periods keep both tests even if the income was received in 2025.

A line is exempt when the applicable conditions hold:

| Condition | Rule |
| --------- | ---- |
| Foreign distribution deductible by the issuer | Only the balance above `issuer_deduction` qualifies (Art. 23(6)(a)). For partial exemption see `exempt_portion`. |
| A UAE company's dividend | exempt whatever the holding (Art. 22(1)) |
| 5% or more, or an acquisition cost of AED 4,000,000 or more | Arts. 23(2), 23(11), MD116 and MD302 Art. 8(1) |
| Acquired for an interest failing Art. 23(2) or a transfer exempt under Art. 26 or 27 | No Art. 23 exemption for two years from `exchange_on` (Art. 23(9)). For a continuous Art. 27 series enter the first transfer date (MD302 Art. 4). Handle a subsequent relief reversal in the adjustment period with your adviser. |
| Held 12 months, or bought to be (a disposal needs the 12 months passed) | Art. 23(2)(a), 23(5)(b) |
| Taxed at 9% or more where resident (a UAE company, a QFZP or Exempt Person counts as met) | Arts. 23(2)(b), 23(4), MD116 and MD302 Art. 6 |
| At least 5% of profits and liquidation proceeds, or the cost alternative from 2025 | Art. 23(2)(c), MD302 Art. 8 |
| At most 50% of assets would fail to qualify (Related Parties only from 2025) | Art. 23(2)(d), MD302 Arts. 9–10 |

Otherwise it stays taxable and the return says which condition failed (`ct.participations.lines[].reason`, check
`ct_participation_not_exempt`). Registered UAE dividends go to line 8 (`exempt_income`). Enter a reversal as a negative dividend.
The reversal increases taxable income in both company and Tax Group returns.
Other exempt gains less exempt losses go to line 9 (`ct_result.participation_exempt`).
In both cases what earning exempt income cost is added back with `exempt_income_costs`.

**An impairment deducted before the holding qualified** (Art. 23(6)(b)) is taken back out of its later exempt income, up to
its amount and in the order of time (`participations::recapture`): AED 100,000 of impairment deducted in 2024, when the
asset test failed, leaves AED 50,000 of a dividend of AED 150,000 exempt in 2025, and a profit of AED 1m pays 51,750. The
line shows it (`recaptured`; reason `impairment_deducted` when nothing is left exempt). An impairment of a year with Small
Business Relief, or one the realisation basis leaves out, was not deducted. An approved or filed return that exempted all of
it is named by `ct_filed_return_impairment` until a disclosure of it or a row in a later return corrects it (test
`an_impairment_deducted_before_is_taken_back`). In a Tax Group each earlier period is worked out with the members and the
realisation basis it had, a filed one with the accounts the election named then (test
`an_impairment_the_election_left_out_of_a_group_return_is_not_taken_back`): a member that joins later does not make an impairment of a filed year exempt (test
`an_impairment_a_filed_group_return_deducted_is_taken_back_after_a_member_joins`). Record the impairment in the return that deducts it, also while the
holding does not qualify.

**The 12 months together.** Holdings linked by `issuer_ref` that reach 5% or AED 4 million only together need the 12 months
from the day they did, without interruption (MD302 Arts. 3, 8(6)): AED 2m bought in January 2024 and AED 2m in April 2025
count from April 2025, so a disposal in September 2025 is taxed. Falling below the minimum within those 12 months raises
`ct_participation_clawback` for every holding of the issuer that could exempt income (Art. 23(10): the income they
exempted is taxed in that period, which your adviser works out); the group's report lists members' holdings the same way,
counted together (`participation_clawbacks`). A small holding sold early while the rest still reaches the minimum raises
nothing (test `holdings_that_qualify_together_need_the_year_together`). Not modelled: a loss on liquidation stays deductible (Art. 23(8);
leave it untagged). Check holdings outside the Tax Group with your adviser under the
Qualifying Group aggregation rules in Art. 3 of MD116 and MD302.

### Investment property held at fair value

**Not modelled.** [MD 173/2025](https://web.archive.org/web/20251208100319/https://mof.gov.ae/wp-content/uploads/2025/07/Ministerial-Decision-No.-173-of-2025-on-Depreciation-Adjustments-for-Investment-Properties-held-at-Fair-Value-for-the-Purposes-of-Federal-Decree-Law-No.-47.pdf)
Arts. 2–4 and 7 apply from periods beginning 1 January 2025. An accrual taxpayer using the realisation
basis can elect irrevocably for all qualifying fair-value investment buildings, excluding land. Elect in the
first applicable return holding such property, or the first return without Small Business Relief after using it.
Missing the deadline forfeits the election. Art. 2(5) allows the realisation election in the same return.
Handle the elections separately on EmaraTax. Enter the lower of 4% of original cost per year (prorated)
and opening tax written-down value in **Other deductions**. Keep an external schedule of opening values
and Art. 4 add-backs on realisation, including changes to the cost model, exemption or relief.

## Realisation basis

**Settings → Tax → Realisation basis** records the election of Art. 20(3) (MD134 Art. 8): (a) assets and liabilities
at fair value or subject to impairment, or (b) those held on capital account, from the Tax Period it starts in, with
the accounts that hold unrealised gains and losses in its scope. From then, those accounts' net result is taken out of
taxable income (`ct.realisation`, `ct_result.unrealised_excluded`): under (a) the unrealised exchange differences of
the revaluation runs (7310) count too; under (b) receivables, payables and other revenue-account items stay taxed as
booked. The revaluation runs are reversed the next day, so the settlement books the whole difference as realised (7300)
and it is taxed then (MD134 Art. 2(3)(c), (4)(c)); keep your own accounts the same way (reverse the unrealised entry
when the item is realised).

On the accrual basis, elect in the first Tax Period. Banks and insurance providers can choose only
capital account items (MD134 Art. 8(1)–(2)). The decision, including no election, then binds later periods.
Enter the first day of the period (`realisation.from`). If the first period is unset and there is no earlier
return or migrated history, this date declares the first period. A later departure requires exceptional
FTA approval (Art. 8(3)). Record `realisation.approved_ref` with the effective date of the new option,
including `withdrawn` to end an election. It cannot change an approved or filed period (409
`election_irrevocable`). Earlier decisions remain effective for earlier periods. The mapped accounts may
still change when a later acquisition needs another one.

**Once.** An impairment or exchange difference of a participation that is both a row of the return and on an account of the
election leaves taxable income once: as exempt when the holding qualifies (line 9; the election's line leaves it out),
else as unrealised (line 6). The row is on those accounts when they hold its amount in the period, as one entry (whatever
else nets the account; an entry and its reversal in the period aside: the journal reversed from it, not another entry of the
same amount) or as the whole result of an account, alone or with the other
rows; the line says so (`election`). Other entries there that can hold it raise `ct_participation_unrealised`, for an impairment also when
the holding does not qualify, as its later income would be taxed for it: enter the row as
booked, and take the row of a reversed entry out. A group's report lists such holdings (`participation_unrealised`), also for
an impairment of an earlier period not yet taken back. A group return filed before the app kept the election's accounts is
read with those named now; when they leave out another amount than the return did, the holding is listed: name the
accounts it was filed with as well. The user's own `exempt_income` cannot take
out a gain the election already does. AED 900,000 of profit after an exempt impairment of 100,000 is taxed on AED 1m
(56,250) with the row, the election or both (test `an_impairment_leaves_taxable_income_once`).

Example (test
`foreign_credit_participations_and_realisation`): an unrealised gain of 3,000 on a loan is taxed without the election
and out with it.

A change between the accrual and the cash basis counts what the earlier returns taxed, so without the unrealised gains
and losses the election left out (`ct_result.accrual_unrealised`): EUR 100,000 invoiced at 4.00 in 2025, 4.50 at the
year end and when received in 2026, is taxed on 400,000 in 2025 (accrual) and 450,000 - 400,000 = 50,000 in 2026 (cash;
test `a_change_of_basis_taxes_a_difference_when_it_is_realised`).

## Losses moved between companies (Art. 38)

A company can transfer a Tax Loss to another company of the user's group that is not a Tax Group with it (Tax Group
members pool their losses instead): both resident juridical persons, not Exempt or Qualifying Free Zone Persons, the
same financial year end and accounting standards in the period of use. One company owns at least 75% of
the other or one person owns at least 75% of both directly or indirectly. Two owners of 50% each cannot
combine their holdings (CTP013). Enter that owner and the date both entities existed under that ownership.
It must run from the start of each loss period through the end of the period of use (CTP014). A subsidiary
formed and held since 1 March 2024 can give its first loss to its parent, whose January–December 2024 loss
cannot go to that subsidiary. Set its first period from incorporation. If bought on 1 July 2024, neither
company can transfer a calendar 2024 loss to the other. Re-enter undated transfers when both returns are open. On **Tax → Tax group**, *Losses moved between companies* (`PUT /api/groups/:id/loss-transfers`, owner
of both companies, both returns open) writes the transfer into both returns (`ct.loss_transfers`; a return's own save
keeps them). The transferor first uses its own losses, then the transfer leaves its pool (Art. 37(4), 38(2)(c)): out of
the losses of the Tax Periods starting on or after the day the ownership has held (`held_since`, Art. 38(1)(d)), the oldest
of these first. Older losses stay with the company: with 500,000 of 2024, 700,000 of 2025 and an ownership since
1 January 2025, 700,000 can move (test `a_loss_since_the_ownership_moves_past_an_older_one`). Losses taken out of a Tax
Group keep the periods they arose in where the company's own returns show what was declared for it
([Tax Groups](#tax-groups)); otherwise that period is not known, so they cannot move unless the ownership has held since the
company's first Tax Period (`422 amount: loss_period_unknown`, check `ct_loss_period_unknown`). A transfer above what is left
of them is refused (`amount`: `exceeds_available`, CTGTXR1 17.3.4), and if the books later leave less, the transferor's return raises the error
`ct_loss_transfer_exceeds_available`. The receiver uses its own losses
first, then the received ones within what is left of 75% of its taxable income (Art. 38(2)(b)); what it cannot use is
lost (CTGTXR1 17.3.4; `ct_loss_transfer_unused`). Example (test `losses_transferred_between_companies`): A has
1,000,000 of losses, B 800,000 of taxable income: 600,000 moves, B's taxable income is 200,000 (tax nil) and A keeps
400,000. The returns show schedules 17.2 and 17.3 (`ct.loss_transfers`). Under Small Business Relief neither company can give or receive
a loss (Art. 21(2)(d)). Remove the transfer before electing relief or withdraw the election before
setting a transfer (409 `loss_transfer_under_sbr`). Approval rechecks both returns, so the approver
needs tax read access in the other company. If the amounts or eligibility changed, reconcile both
returns before approval (409 `loss_transfer_changed`). A receiver is held to its own transfer in the transferor's return as
corrected, not to the others (test `a_receiver_is_held_to_its_own_transfer`). A voluntary disclosure of the transferor's filed return that leaves it less to give
shows schedule 17.3 as corrected (the transfers in order, up to what is left) and lists each receiver whose transfer
shrank (`transfers_reduced`: `{ company, name, trn, filed, corrected }`; test
`a_disclosure_that_shrinks_a_transferred_loss_reduces_the_transfer`), and is submitted though no tax changes. The
receiver used more than it was given and corrects its own return: its disclosure takes the reduction off the transfer
of the company that corrected (a row `losses_received` naming that transferor, `company`, the reduction as a negative
amount; at most what is left of that transfer after earlier disclosures, else `422 rows.N.amount: out_of_range`, checked
again on submission; a company that transferred nothing to it `422 rows.N.company: invalid`), its relief is worked out again from the rest
and schedule 17.2 shows each transfer received as corrected, whatever order they were made in (tests
`a_shrunk_loss_transfer_is_disclosed_by_both_companies`: 600,000 moved, 300,000 left, the receiver's tax from 2,250
to 29,250; `a_receivers_correction_reduces_the_transfer_it_names`: 300,000 from A, then 300,000 from B, A's reduced by
200,000 leaves A 100,000 and B 300,000). *Shortcut:* the receiver's return is the other company's: the app does not change it, and while the
transferor's return stays filed the transfer recorded in a receiver's open return is not changed either.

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
`{ period, increase, revenue?, description }`: the first day of an earlier Tax Period, the increase in Taxable Income and what
was wrong. Enter the underlying error once. What it adds (field 9.5.3) follows from its period worked out again
(`filings::ct_corrections`):
- **The period's tax does not change** (before R&D credits, after the foreign tax credit): only the losses the error uses
  up of those carried forward are added, nothing without any (Tax Procedures Law Art. 10(5)). The check
  `ct_error_no_tax_effect` says that the earlier return itself still has to be corrected. 2025 with relief, revenue
  2,950,000 and profit 300,000, plus an omitted sale of 60,000: relief is lost, 360,000 stays in the 0% band and 2026
  adds nothing (test `an_error_without_tax_adds_only_the_losses_it_takes`).
- **Relief is lost and tax becomes due:** the period's entire positive corrected income before loss relief. Losses are
  applied once, in the receiving return. 425,000 of profit plus an omitted sale of 60,000 takes revenue from 2,950,000
  to 3,010,000: the impact is 9,900 and the adjustment 485,000, as the filed Taxable Income was nil. The guide does not
  mention relief lost through an error: a company for which this costs much more than the impact may ask the FTA for a
  private clarification.
- **Otherwise** the whole increase.

When relief is lost and the period is a Tax Loss without it, the row adds nothing and the loss is carried nowhere: the
check `ct_error_loss_unused` names the period, `loss_unused` the amount. A disclosure of the period carries the loss on
(test `an_error_that_leaves_an_uncarried_loss_says_so`).
The total adjustment is added back (`add_backs.prior_period_errors`) and the return shows each period with its
`tax_impact`: the change in that period's Payable Tax (Art. 10(1)), its filed result taxed again with the increase as a
voluntary disclosure works it out, losses included, 9% on what it moves above the zero-rate band, less the foreign tax and R&D credits
it had left, which absorb the extra tax first (the R&D credits that reach it now when a disclosure of an earlier
return changed them, test `an_error_of_a_return_a_disclosure_left_less_credit_costs_its_tax`: 18,000, not nil), plus
the R&D credit later filed returns used that it would no longer
leave them (their tax rises by as much; test `rd_tax_credit_from_projects_to_the_return`), counting only what they
lack because of the error: what an earlier disclosure already left them short of stays that disclosure's matter (test
`an_error_is_charged_only_the_rd_shortfall_it_adds`: 2028 already 15,000 short, an error of 10,000 in 2027 costs
nothing, one of 500,000 costs 11,250). For a period filed elsewhere the estimate is 9% of the whole increase.

Enter the gross revenue increase separately, including zero for unchanged revenue. Approval requires the amount if the earlier
year had Small Business Relief, this return elects it or a later period can still elect it. If the earlier
year had relief, `tax_impact` stays null until the revenue change is known. The disclosure computation
retests relief on the corrected revenue, which also counts towards the threshold in subsequent periods.
Above AED 10,000 of impact for one period the check `ct_correction_needs_voluntary_disclosure` blocks approval: a [voluntary
disclosure](TAX-FILING.md#voluntary-disclosures) corrects it. A 2025 period taxed on 1,000,000: +100,000 has an
impact of 9,000 (this return), +120,000 of 10,800 (a disclosure). All errors of one period count together, those in
other approved or filed returns included: `tax_impact` is their total, the adjustment only what this return's rows add
to them. The filed 2026 return took 2025 to 485,000; 55,000 more in 2027 has an impact of 14,850, a disclosure, which
starts from the 485,000 (test `errors_of_one_period_count_together_across_returns`). A filed return keeps the
adjustment it was filed with.

A corrected revenue above AED 3m ends the relief of every later period too. The check `ct_filed_return_relief_lost` names
the approved or filed ones that took it, whether the correction is a row here or a submitted disclosure. Each needs its
own disclosure, with a zero row if its own figures were right (test
`relief_of_later_filed_years_ends_with_an_earlier_one`).

A Tax Group's periods are the group's, whose return the Parent files: members do not file returns of their own
(Decree-Law 47/2022 Art. 40(4)-(5)). Which return covers a Tax Period follows the one rule of [Tax Groups](#tax-groups).
A company's own return therefore refuses a row of a group period, still a member or taken out (`422 tax_group_period`),
and any row while its own period is a group period (`422 tax_group_member`). That message says where an error of one of
the company's own earlier Tax Periods goes instead: the company files no return of its own for a group period, so
unless a return of its own for an earlier Tax Period that is not due yet can take it, a voluntary disclosure of that
period's return within 20 Business Days (Executive Regulation of the Tax Procedures Law, Art. 10(1)(a), 10(1)(b)). Rows
saved before (on a return saved before a group was recorded for their period) stay, and may be reduced or removed; a
period's rows that grow in number or amount are refused as above. The check `ct_errors_tax_group_period` names their
periods: an error on a return of the company's own, which would tax them (approval is refused, `409 tax_group_period`),
a warning on a group period's return, whose rows the group's return does not read. A later return holding a row of a
period also refuses a voluntary disclosure of that period's return (`409 already_corrected`), so the check says to
remove them. The group's return does not read members' rows, and the group's page has no field for errors of earlier
Tax Periods: the app records the Parent's correction of a group period as a voluntary disclosure of the group's return
[on the group's page](#tax-groups), once that return is marked filed here. Tests
`a_company_return_takes_no_errors_of_a_group_period`, `a_row_saved_before_a_group_covered_its_period_may_only_shrink`,
`a_members_errors_of_earlier_periods_leave_the_group_return_alone`.

## Filing

Marking a Corporate Tax return filed locks nothing by itself; its tax goes into the [FTA
account](TAX-FILING.md#fta-account), due nine months after the period. While the books are open to the period's end
the filed return offers *Close the books to <period end>* (`offer_close_books`): the existing close-the-books date,
so an expense of the year answers `409 period_locked` afterwards and adjustments go into an open period. VAT quarters
reaching past the year keep their own lock. The mark's reference and date can be corrected and a mark set by mistake
taken back, as for the other returns ([TAX-FILING.md](TAX-FILING.md#review-workflow)).

## Tax Groups

A Parent and its Subsidiaries can file one return as a Tax Group (CTL Art. 40–42; MD301; CTGTGR1).
Code: `backend/src/tax_group.rs`; UI: *Tax → Tax group* (`/c/:cid/tax/group`).

**Where it lives.**
- A Tax Group is defined on one of your consolidation groups ([CONSOLIDATION.md](CONSOLIDATION.md)):
  its members are the group's companies. The group then lives with its companies, each record sealed with that
  company's key and in its backups (`tax_group_records`): its returns marked filed and their disclosures are tax
  records kept 7 years (Art. 56) whoever defined it, and any owner of every member works with it.
- **Design: who keeps what.** The Parent represents the group and files its returns (Art. 40(5)): its record is the
  whole group, every member's lines, the accounting schedule and the disclosures, and the group's screen reads it. Every
  other company, a member or one taken out with returns filed with it, keeps only its own part
  (`tax_group::kept_by`): the group's dates, whether it is still in it, its own ownership, joining day and
  pre-grouping losses, and of each return filed with it its own line, pre-grouping balance, disclosure rows, and its own
  projected effective exit balance and revisit warnings (`exit_snapshots`, with no group totals, ceilings, prior-period
  provenance, ordinary-replay checkpoints or other members' figures); of a disclosure that corrects nothing of its own,
  only its own line as
  corrected (not the reason, the tax audit, the dates or the reference). That is all its own returns need (`Membership`:
  its group periods, Art. 40(4); what it takes out, Art. 42(6)), and its admins, who read its backups, see nothing of
  the Parent's or the other members' figures. A
  company taken out of the group was in it from its first day in the group (the group's start or its joining day, kept
  as `left` when it is taken out) to the last return filed with it; where that stay had a return marked filed with it,
  the completed stay `(start, end)` is also kept in `stays`: a group year is the group's whether or not its return was
  marked filed, so the company's own return of that year is refused and its loss stays pooled even if the company is
  admitted again later, while the years between two stays stay its own (tests
  `a_member_taken_out_twice_keeps_its_first_stint`,
  `a_member_admitted_again_keeps_the_unmarked_years_of_its_earlier_stay`). A company taken out before the app kept that
  day counts from its first return filed with the group. While it is a member again, its group years start from
  its new joining day, and so do its pre-grouping losses: those declared when it was admitted again, its own unused
  Tax Losses on that day (Art. 42(3)), replace what its earlier stay left, which it took out (Art. 42(6)) and its own
  returns since used or added to (Art. 37). The report, the return as filed and a voluntary disclosure of any return
  of the new stay all start from them, so they are neither lost nor used twice (`replay`; tests
  `a_member_admitted_again_starts_from_the_pre_grouping_losses_declared_then`,
  `a_disclosure_of_a_re_admitted_members_first_return_keeps_the_losses_declared_for_its_new_stay`). The figure is
  required when its joining day is set or moved for a company admitted again, 0 too (`422
  tax_group.pre_grouping_losses.<id>: required`): a company admitted again is one taken out of the group (`left`) or
  named by a return filed for a period before its new joining day. A member already back whose joining day stays as it
  is keeps what it was saved with, none counting as 0. The setup requests pre-grouping and cessation hints for every
  member — founding members on `effective_from` and later joiners on `joined_on` — via
  `GET /api/groups/:id/tax-group/pre-grouping?company&joined_on`, inspecting all of the company's Tax Group
  memberships: the losses its own last Corporate Tax return marked filed carried forward, as the submitted disclosures
  of it or of an earlier return (including earlier Tax Group disclosures) left them (`ct_carried_in`), or what a prior
  Tax Group stay's filed return left it, whichever period ended later. Its own return from before a stay in any Tax
  Group is never offered, since that stay used or kept those losses: with that stay's return not marked filed nothing
  is offered (tests `a_company_admitted_again_declares_its_pre_grouping_losses`,
  `the_pre_grouping_figure_offered_is_the_one_left_on_joining`,
  `pre_grouping_suggestion_excludes_losses_consumed_by_another_group`). Taken out again before a return of its
  later stay is marked filed and with that stay's first day as its first day outside, its group years end with the earlier stay, and what it takes out is that stay's, dated
  before that stay began, so its own returns between the stays use it (test
  `a_member_taken_out_again_before_its_second_stay_is_filed_keeps_its_pre_grouping_losses`). Every change rewrites every record in one
  transaction from the Parent's; key rotation re-seals each with its company, and a password reset of the user who
  defined the group loses nothing. A record restored from a backup is a closed copy, the restored company taken out of
  the group: its own returns keep its group years, and it never becomes a group to work with or writes into the
  live members ([BACKUP.md](BACKUP.md)).
- Defining it and computing its tax need the **Owner** role in every member. Each computation and filing writes
  `tax_group.computed` / `tax_group.filed` to the audit log of the companies participating in that Tax Period, including
  historical members opened for an earlier period (`tax_group.updated` / `tax_group.removed` when the definition
  changes).
- **Which return covers a company's Tax Period** is one rule (`tax_group::covering`), followed by the return's check
  and approval, its errors of earlier Tax Periods, the losses its later returns and voluntary disclosures carry, and
  the true-up warnings: a group period is one of a group return marked filed with the company in it (including any
  standalone transition period that overlaps a filed group return), one of an earlier completed stay kept when it left
  (`stays`), or one of its stay now, from its first day in the group (a later joiner's joining day) to the group's end;
  once it is taken out, its last stay runs to the day before its first day outside the group. Taking a member out in the
  consolidation group (`PUT /api/groups/:id`) asks for that day (`left_on`, [CONSOLIDATION.md](CONSOLIDATION.md#api)), the
  start of a Tax Period: a year that has ended keeps the member, also while its group return is not marked filed, and
  taking a filed mark back leaves the member in the year (test `a_member_taken_out_stays_in_the_year_not_filed_yet`). Working
  such a year out needs the member's books, so the Owner role in it: `409 historical_member_unavailable` without,
  also for taking the mark back. Corporate Tax calendar changes are
  likewise checked against filed group return intervals so a standalone transition period cannot overlap a filed group
  period, without blocking unrelated tax-settings updates or restoring a legacy calendar that matches misaligned filed
  group boundaries; a pre-existing transition period that partially overlaps an
  ended group remains blocked for standalone approval while resolving the group's actual stay end for carry-in.
  Its years before its first stay, between two stays and after its last one are its own. A group recorded later
  (retroactively) covers its periods whatever the company's own returns of them say, so a voluntary disclosure of an
  earlier standalone return skips the group's periods when carrying losses forward (tests
  `a_members_stays_are_the_groups_periods`, `each_membership_pattern_names_its_return`,
  `a_member_admitted_again_and_still_in_keeps_its_first_stay_the_groups`,
  `a_member_taken_out_again_after_its_second_stay_keeps_the_year_between_its_own`,
  `a_member_admitted_again_keeps_the_unmarked_years_of_its_earlier_stay`,
  `a_disclosure_before_a_group_recorded_later_skips_the_groups_period`).
- Each member keeps its own CT return and computation. **A group period is the group's** (Art. 40(4)-(5)): the
  member's own return of it holds only the answers the group computation reads (its manual adjustments and period
  inputs, not errors of earlier Tax Periods: [errors of earlier periods](#errors-of-earlier-periods)), shows the error
  check `ct_tax_group_member` and is not approved (`409 tax_group_member`): the Parent files the group's return. The member's
  later returns skip its group periods: its losses of those years stay with the group. After each stay a
  Subsidiary carries on with only its own unused pre-grouping losses (Art. 42(6), 42(7)(b), CTGTGR1 §10.2.3). They keep
  the Tax Periods they arose in when what its own returns had left on joining is the amount declared: the group used the
  oldest first. Declared otherwise, the periods are not known, and the losses are dated the day before that stay began
  (`carry_out_from`; test `a_loss_keeps_its_period_through_a_tax_group`). So a year between two stays starts from what the first stay left; the Parent, when the
  group ends, also with the group's losses, disallowed interest and R&D credits (Art. 42(7)(a)): from that stay's filed
  group returns with the member in them, propagating any voluntary disclosure on an earlier filed return of that stay
  through subsequent filed returns (none filed in that stay: the pre-grouping losses declared for that stay, never an
  earlier stay's balance; tests
  `a_group_ended_before_a_re_admitted_members_stay_is_filed_hands_on_that_stays_losses`,
  `a_group_disclosure_propagates_through_subsequent_filed_periods_on_exit`). The group's last return not marked filed
  yet gives the warning `ct_tax_group_not_filed`.
  - **Point to confirm with a tax adviser on cessation (Art. 42(7)).** When a Tax Group ends (`effective_to`) while a
    Subsidiary in the group at cessation has unused pre-grouping Tax Losses, the app leaves each Subsidiary's unused
    pre-grouping Tax Losses with that Subsidiary and leaves the group's losses and the Parent's own pre-grouping losses
    with the Parent:
    - Where the Parent **continues to be a Taxable Person** (Art. 42(7)(a)): FTA guide CTGTGR1 §10.2.3 (citing Art.
      42(6) and 42(7)(a)) states that "any unutilised Tax Loss of the Tax Group and any pre-Grouping Tax Losses of the
      Parent Company shall remain with the Parent Company". Decree-Law 47/2022 Art. 42(7)(a) ("Where the Parent Company
      continues to be a Taxable Person, all Tax Losses shall remain with the Parent Company") and CTGTGR1 §10.7's
      cessation paragraph ("Where a Tax Group ceases to exist and the Parent Company continues to be a Taxable Person,
      any Tax Losses of a Tax Group will become Tax Losses of the Parent Company") can also be read with Art. 42(3) and
      without the explicit Subsidiary pre-grouping exception written in Art. 42(6) and Art. 42(7)(b) to leave unused
      Subsidiary pre-grouping losses with the continuing Parent; MD 301/2024 does not address cessation loss allocation.
    - Where the Parent **ceases to be a Taxable Person** without a continuation under Art. 40(12) (Art. 42(7)(b)): each
      Subsidiary keeps its own unused pre-grouping Tax Losses, while the Tax Group's own Tax Losses and the Parent's
      pre-grouping Tax Losses are forfeited (CTGTGR1 §10.2.3, §10.7).
    Where a Subsidiary in an ended group at cessation (from the final filed return ending on `effective_to`, or current
    membership and `ceased_members` removed after `effective_to` passed when that period is not yet marked filed,
    excluding Subsidiaries that left before cessation under Art. 42(6)) has unused pre-grouping Tax Losses, the warning
    check `ct_tax_group_ceased_pre_grouping` appears on that Subsidiary's and the Parent's returns for the Tax Period
    immediately following cessation — including when the Subsidiary immediately joins another Tax Group or is removed
    from the consolidation group after cessation — and is surfaced on `GET /api/groups/:id/tax-group/pre-grouping`
    (tests `a_ceased_group_with_subsidiary_pre_grouping_losses_warns_the_affected_returns`,
    `ceased_pre_grouping_warns_when_joining_another_group_or_removed_after_cessation`,
    `unfiled_final_period_keeps_cessation_warning_after_member_removal`,
    `removing_member_with_future_effective_to_does_not_extend_stay`).
  A Subsidiary taken out of the group keeps as the group's every period of a return filed with it, every earlier
  completed stay (`stays`), and its last stay up to its last return filed with the group, bounded by the group's
  `effective_from..=effective_to` dates; unfiled historical Tax Periods of the group use period-specific membership,
  inventory and P&L eliminations restricted to that period's participants, the preserved per-stay and historical member
  allocation order (`stay_orders`, `member_order`, MD 301/2024 Art. 7(3)), stay-specific ownership (`stay_ownership`),
  and each stay's recorded pre-grouping loss declaration (`stay_pre_grouping`), refusing to compute or file an unfiled
  historical period if an earlier stay's declaration, opening balance provenance, or former member is unavailable
  (`409 tax_group_incomplete` / `historical_member_unavailable`). Group returns with zero opening pre-grouping balance
  still record substantive ownership continuity (Art. 39, 42(5)) whenever the member brought pre-grouping losses into
  that stay. Exit carry-out is computed chronologically once per period across all participating members in allocation
  order in the Parent's complete record (versioned `exit_snapshots`), incorporating disclosure and prior-filing
  provenance (`prior_disclosures`, `prior_filings`), recomputing accessible unfiled intervening periods from the books
  (before member removal or against the proposed definition on definition saves, propagating substantive historical
  computation failures rather than freezing stale checkpoints), preserving unaffected earlier snapshot prefixes when an
  earlier unfiled gap involves an unavailable former Subsidiary or a legacy calendar overlap skips an unfiled
  predecessor, reconstructing every recoverable contiguous gap-free filing segment while flagging unverified
  pre-version-2 snapshots in `ct_filed_return_losses_changed`, and recording versioned Parent-only ordinary-replay
  checkpoints (`replay`, preserving recorded loss consumption, per-member mandatory ceiling checks with legacy
  checkpoint migration, and cumulative Small Business Relief revenue history including carried seed blockers) alongside
  exit balances so losing access to a former Subsidiary does not alter subsequent group computations or relief
  eligibility (failing closed with `409 historical_member_unavailable` when an ordinary-replay checkpoint is absent
  across an inaccessible gap, or when unfiling/filing a legacy return would leave an affected unavailable gap at or
  after the changed period); pre-grouping suggestions (`/tax-group/pre-grouping`) prefer the Parent's full calculation
  over a stripped Subsidiary copy for the same return end date and retain any `losses_changed` warning; and
  sharing one 75% ceiling per period (pre-grouping losses first in allocation order, capped to remaining room, then
  group-level losses against the remaining room under Art. 37(2) and MD 301/2024 Art. 7) while raising
  `ct_filed_return_losses_changed` when a later filed period must be revisited. Disclosing a filed group return with no
  earlier group disclosure or stale prior-filing provenance across the preceding chain reads its filed snapshot directly
  without replaying unrelated open historical periods, while replayed disclosures propagate corrected Small Business
  Relief revenue history (`earlier_period_above_limit`). Removing an obsolete Art. 38 loss transfer with amount `0`
  remains permitted on two editable returns even after a Tax Group retroactively covers that period.
  Test `a_member_leaving_a_tax_group_takes_out_only_its_pre_grouping_losses`: the Parent earns 1,000,000 and the
  Subsidiary loses 2,000,000 in 2025, the group's only year (a loss of 1,000,000 carried forward); in 2026 the
  Subsidiary earns 3,000,000 and pays 236,250, (3,000,000 − 375,000) × 9%, not 56,250 with its 2025 loss used again,
  and the Parent uses 750,000 of the group's 1,000,000 against its own 1,000,000. Its pre-grouping losses are dated the
  day before it joined.
- To admit another subsidiary, edit the Tax Group. Select it under **Add subsidiaries**, enter the
  FTA-approved first day of membership, the ownership percentage and any pre-grouping losses (required, 0 too, for a
  company admitted again; the latest figure the app has is filled in with its source).
  The company enters the consolidation group in the same update. In the Tax Group it participates
  from that Tax Period, including in eliminations, R&D and the accounting schedule. A joining date
  cannot change a filed period (CT Law Arts. 40(9), 41). An original member without a date starts
  with the group.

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
   adjustments of its own CT return for the period (add-backs from expense tags included) and the adjustments of the
   transfer pricing values recorded in it ([Transfer pricing values](#transfer-pricing-values)) on its dealings
   outside the group: a document with another member is removed with the group's eliminations (Art. 42(1)), so its
   rows do not count; manual rows do (`filings::group_tp`). A fixed asset bought from another member before both were in
   the group stays in the group's costs, so its depreciation, write-downs and disposal keep the share above or below
   market value recorded in the return of its purchase (MD134 Art. 3(1); test
   `an_asset_bought_before_the_group_keeps_its_market_value`).
   Choose the group's own realisation basis in Tax Group setup (CTGTGR1 §8.4.5, MD134 Art. 8). Its decision,
   including no election, overrides previous member elections when computing group periods. Use common
   account codes for the group. With any bank or insurer only capital-account treatment is available.
   A later change or withdrawal requires an FTA-approved exception and starts in an open period. When joining
   or leaving, reconcile any outstanding pre-entry gains and losses at realisation and carry the group's
   decision into each former member's profile (MD301 Art. 13). The group does not rewrite company profiles.
2. Intra-group transactions are removed using the consolidation eliminations: income and costs of
   invoices and expenses between members, matched by TRN (Art. 42(1)). The add-backs from the tags of
   a removed expense go with it: the member keeps the add-backs of its remaining costs, rounded once
   (50% of entertainment kept, not two rounded totals subtracted). External fines and penalties booked by
   journal, voluntary disclosure or bank line on 7370 stay in the member's add-backs (Art. 33(2)). When only one member
   booked an intercompany document, its side is still removed and the difference is listed for you to reconcile.
   For [linked inventory receipts](CONSOLIDATION.md), the computation and statements use the same elimination
   as consolidation (MD301 Art. 6(2)). Goods costing the seller AED 80, invoiced to another member for AED 100,
   carry at AED 80 while held. The AED 20 margin enters group profit on outside sale, attributed to the seller.
   Stock acquired before the Tax Group formed keeps its purchase cost. A pre-grouping sale generated
   no deferred group margin to release on resale.
   **A company that leaves within two years** (Art. 42(9)-(10), MD301 Art. 11, CTGTGR1 §8.3). What the eliminations still
   left out on transfers between two members is taken into the group's income in the period that starts with one of the two
   leaving (in the group's last period when it ends): the margin in goods the buyer still holds, by receipt, or keeps as a
   fixed asset, and in an asset sold from the register what its lower depreciation has not given back
   (`consolidation::Held`). Goods bought for AED 600,000, sold to
   a member for 1m in July 2025 and unsold when it leaves on 1 January 2026 add 400,000 to 2026: with a profit of 1m the tax is
   92,250 (test `a_member_that_leaves_brings_its_deferred_margin_back`). A loss left out comes back as a loss. It is line 12 of
   the tax summary (`result.group_transfers`), in the contribution of the member that transferred, the Parent's when that
   one left, with each transfer behind it: `members[].transfers: { seller, buyer, seller_name, buyer_name, kind:
   "goods"|"asset", number, date, amount, kept_out? }`. Two years are counted from the receipt of the goods or the sale of the asset: from
   the second anniversary on it stays out (`kept_out: "two_years"`) and both companies go on from the group's value (MD301
   Art. 13), which you adjust in their returns.
   The gain on a **fixed asset** also stays out while the company that left is still in one Qualifying Group with the group
   (`kept_out: "relief"`): tick it under the transfers (`relief_kept` of the Tax Group); not ticked, it comes in. Take the tick
   back if that ends, or the asset is sold outside, within the two years (Art. 26(4)): while the return of the period the
   company left in is open it takes the gain in, a filed one is corrected by a disclosure.
   Marking a return filed keeps what its members' transfers still leave out (`held_back`), so a company sold later need not
   be opened again. On a return filed before, its books are read while you own it; else the report says so
   (`transfers_unknown`) and you enter the income in the Parent's own return of the period (`other_addbacks`). A group
   ended with a period already filed lists what is due in that return (`transfers_due`, those kept out by the relief marked) for a disclosure,
   from the members' books as they are now, or from `held_back` while one of them is out of your reach; `transfers_unknown` here means that you correct that return itself. The amount stays listed until a
   disclosure says that its rows hold it (`transfers: true`; tests `a_filed_group_that_ends_says_what_its_transfers_left_out`,
   `a_disclosure_says_that_it_holds_the_transfers_due`). One recorded before the app asked (`disclosures[].transfers` null) does
   not say it: check whether it holds the amount.
   A disclosure can take in a margin that `held_back` still names (goods sold on before the year's end, entered late). When the
   return as disclosed has the total income the members' books give, the disclosure keeps what those books still leave out,
   and only that comes back later (test `a_margin_taken_in_by_a_disclosure_does_not_come_back`). Otherwise the period in which
   it comes back says so (`transfers_disclosed`): if the disclosure held the margin, take it off as another deduction in the
   Parent's own return of that period.
   Not in it: goods sold to a member but not received into its stock or assets by the last day (record the receipt), and services
   charged to a member's stock as a landed cost, whose income the group never leaves out.
   **A member from the cash basis.** The group is on the accrual basis. What a member earned or spent before it joined and its
   own returns on the cash basis had not taxed yet joins its contribution in its first period in the group
   (`members[].basis_change`, line 18 of the tax summary), as a change of basis does for a company alone (Art. 20(6)).
   **After the group**, a former member and the former Parent go on with the accounting basis the group applied (MD301 Art. 13;
   CTGTGR1 §6.5.2, §8.4.5.1): the first return after it is on the accrual basis whatever it asks for
   (`ct.basis_from_group`, check `ct_cash_basis_after_group`); one approved on the cash basis keeps its figures. A later year may
   change the basis as any other, and its return then takes out what was taxed before it was paid. A member in the group in
   2025 only invoices 400,000 in December 2024 and 300,000 in December 2025, each paid the next February, and 300,000 in
   December 2026: the first two are taxed in 2025 and the third in 2026, each once, also when 2027 is on the cash basis (test
   `open_invoices_of_a_cash_basis_member_are_taxed_once`). Gains the group's realisation basis left out are not taken off
   that history: check the adjustment of a former member under that election.
3. The AED 375,000 0% band applies **once** for the group (CD116 Art. 2(1); CTGTGR1 §8.4.1).
   The interest limitation uses only external interest. EBITDA adds back the depreciation left in the group's costs:
   for an asset transferred between members, the depreciation on the seller's carrying amount, and only what taxable income
   deducts of it. Private-use add-backs
   follow the same amount. Banks' and insurers' entire post-elimination profit,
   depreciation and net interest are outside this calculation (MD126 Art. 12(5)). Their profit still counts
   for group tax. If the limitation restricts deductions, divide deductible net interest among members in
   proportion to their positive current net interest before carry-forward. A net interest recipient has no
   share in that denominator. Apply each member's adjustment before its own loss ceiling, also on disclosure
   (CTGTGR1 §9.2.3.1, examples 31–32). When nothing is limited, each member deducts its own net interest, and interest
   the group brought forward and deducts now is shared in the same proportion (without net interest in the period, by the
   members' income), so that the members' incomes add up to the group's. The one case where they do not is the guide's
   own example 32: a limited group with a net interest recipient. The group's total interest adjustment enters its tax
   calculation once.
4. Losses are pooled at group level. A group return **marked filed** (*Mark as filed*, `POST
   /api/groups/:id/corporate-tax/filed { start, filed_on, reference?, revision? }`; written under the group's row lock
   only over the group it was worked out from, so of two requests at once, or a return marked filed while the group's
   dates or members change, the second gets `409 group_changed`, test
   `a_return_marked_filed_while_the_dates_change_is_refused`; with the report's `revision`, also once its figures
   changed since the screen, test `a_tax_group_changes_only_from_the_version_shown`) keeps its result, the losses and interest it
   carried forward, the members' pre-grouping balances and its lines; it shows as filed from then on, and later periods
   replay from the latest filed one (the revenue of every filed period counts for the relief test). Without one they
   replay from the group's first period, so no loss is dropped however old (`DELETE …/filed?start=` takes the mark
   back; `409 disclosed` once it has a voluntary disclosure). The interest limitation applies to the group as one
   person, its disallowed interest carried like its losses.
   For reductions from 10 November 2026, the Parent confirms the assessment on submission when the preview
   shows `assessment_required`. The same `tax_assessment` fields and limits apply as for [individual disclosures](API.md)
   (Federal Decree-Law 15/2026, amended Art. 10(3)).

   **Voluntary disclosure of a group return** (*Voluntary disclosures* on a filed period; `POST
   /api/groups/:id/corporate-tax/disclosures`), on the path of a company's ([TAX-FILING.md](TAX-FILING.md#voluntary-disclosures)):
   each row says what a member's taxable income before losses, and its revenue, change by. The group's loss relief is worked out again
   (`corporate_tax::relieve_again` through `disclosures::ct_corrected`): each member's pre-grouping losses reach at
   most its corrected income (MD301 Art. 7(1)) and go first within the shared 75% (Art. 7(2)), then the group's pool;
   the members' pre-grouping balances after the period follow. The tax follows at 9% above the band, less the
   credits. `?preview=true` shows the figures before and after, the difference, the route, the deadline (20 Business
   Days from finding the error) and the penalty (1% a month or part from the day after the due date, 15% more after an
   audit notice) up to the submission day entered (today when none is entered, or one in the future or before the
   error was found); the screen works it out again when that day changes before recording; without it, the disclosure
   is recorded as submitted on EmaraTax with its reference and date (owner of every member), final, in order
   (`409 disclosure_order`), and refused when it changes nothing (`409 no_difference`).
   The report of the filed period keeps showing the return as filed, with its disclosures. While you own every member of
   the period, it is also worked out from their books again: `books_changed: { company, amount }[]` names the members whose
   contribution would differ from the return as it stands now, by a dirham or more, with their change of revenue
   (`revenue`; on its own when it passes the limit of Small Business Relief), and the screen offers a disclosure
   with those rows (test `a_filed_group_return_says_that_its_books_changed`). A disclosure by amounts keeps the return's own
   interest, losses and credits. Where the books change those too, it would give another result than they do:
   `books_anew: { taxable_income, payable, losses, interest }` then says what the books give (the last two carried forward),
   the screen proposes no disclosure, and the return is to be worked out anew. 11,000,000 of interest filed and 2,000,000 more
   booked later is 18,000,000 of income, not 17,000,000, as 1,000,000 is above the limit (test
   `interest_above_the_ceiling_is_no_disclosure_by_amounts`).
   A row's `revenue` changes the member's and the group's revenue, which later periods test Small Business Relief on (test
   `a_disclosed_group_sale_counts_for_small_business_relief`). Later periods replay from
   the last disclosure, through the group returns filed after it, which keep what they used
   (`corporate_tax::losses_through`); one that used more losses or pre-grouping losses than now reach it, or less than
   it had to, is listed in the report (`losses_changed`) for a disclosure of its own, and a later return's own
   disclosure starts from what reaches it now. So is one that used fewer pre-grouping losses than now reach it within
   the 75% and its members' incomes: they go first and must be used (Art. 37(4), 42(5); MD301 Art. 7; test
   `filed_group_returns_keep_their_members_and_must_use_pre_grouping_losses`). Each member's line of a filed return
   names its member (`company`), so the consolidation group's companies listed in another order or one removed later
   leave the lines with theirs (lines filed before they named it are taken by position). A disclosure row is for a
   member the return was filed with: the screen offers the members of that period's report, one removed since
   included (named from the user's companies when the group no longer names it). A member removed later keeps its pre-grouping balance through the returns filed
   with it, so a disclosure giving it back losses reaches them (test
   `a_removed_subsidiary_keeps_its_pre_grouping_losses_in_the_filed_returns`); a member that joined, or was admitted
   again, after a filed return starts from what was declared for it. The Tax Group, and its consolidation group, is not removed while it has
   returns marked filed (`409 tax_group_filed`): take the marks back first; one with a disclosure stays. Nor do its
   dates leave one out: a start after a filed return or an end before one answers `409 tax_group_filed` (test
   `a_tax_groups_dates_keep_its_filed_returns`). Once the group has ended (`effective_to`) and its last return is marked
   filed, or was due, by the day the error was found, no group return is left to correct an error in: it is disclosed
   whatever its amount (`route: required`, Executive Regulation of the Tax Procedures Law Art. 10(1)(b)(2); test
   `an_ended_tax_groups_error_needs_a_disclosure`). The preview answers a `revision` (the group as stored and the whole
   preview: figures, route, penalty, R&D credit used by later returns); sent with the record, a disclosure that no
   longer works out so, or a group that changed since (ended meanwhile), is refused with `409 group_changed` (tests
   `a_group_disclosure_is_recorded_as_previewed`, `an_ended_tax_groups_error_needs_a_disclosure`). Every change of the
   group (`PUT /api/groups/:id`, its Tax Group, a filed mark taken back) takes the group's `revision` the same way
   ([API.md](API.md#revisions)). Changing only what is carried forward (losses, disallowed interest, R&D credit) is
   a change to record (test `a_group_disclosure_that_changes_only_carried_interest_is_recorded`). Like the group return,
   a disclosure books nothing: book its tax and
   penalty in the Parent's books. Test `a_group_return_is_corrected_by_a_voluntary_disclosure`: 2025 filed on 1,200,000
   (the Subsidiary's 200,000 using 200,000 of its 500,000 pre-grouping losses) and corrected by +400,000 for the Parent
   and -150,000 for the Subsidiary (1,450,000) is taxed on 1,400,000 (92,250, 36,000 more, penalty 1,080); the Subsidiary uses
   50,000, so 2026 starts from its 450,000 left. A group return filed before its pass-through was recorded keeps no
   `continuity_failed`: one whose continuity failed with nothing carried in still passes a loss restored since.
5. **Pre-grouping losses** you declare per member are used first (MD301 Art. 7(2)), each only up to
   that member's own taxable income before losses, and all together within the 75% cap of the
   group's income (MD301 Art. 7(1); the FTA's example 36). Unused amounts stay with the member.
   Apply continuity separately to each member's pre-grouping losses (Art. 39, 42(5), CTGTGR1 §8.4.4).
   The Parent answers for the group pool. Each member's own CT return answers for its pre-grouping amount.
   Listed companies are exempt. Without an answer the share register checks continuous holdings from the
   oldest known loss period, or from joining when the declaration contains no dates. If the register lacks
   that history, the return assumes continuity. Confirm the full history and any business-continuity exception
   in each member's return. A failed test permanently removes only the affected balance. When a submitted disclosure of a member's own return from before
   it joined changes the losses it brings into the group (`filings::ct_carried_in` to its date of admission), the
   report says so against the amount declared (`pre_grouping_changed`: `{ company, declared, corrected }`): the
   declaration is yours to update (Art. 42(3)). When the stay's first return is already filed with another amount, the
   report names it (`pre_grouping_filed`: `{ company, period_start, filed, declared }`): a disclosure of that return, with a row
   of 0 when nothing else changes, works its losses out again from the amount declared now, and the later returns follow
   (test `a_corrected_declaration_reaches_the_filed_return`: 500,000 corrected to 100,000 takes 2025 from 11,250 to 47,250).
   Group losses arising before a subsidiary joined cannot offset its income (Art. 42(4), CTGTGR1
   §10.3). After pre-grouping relief, exclude the net income attributable to the subsidiaries that
   joined after each loss arose, after eliminations and interest attribution (CTGTGR1 example 35). For example, with AED 1.6 million of income, AED 600,000 of
   pre-grouping relief and AED 500,000 of net income attributable to new members, up to 75% of
   AED 500,000, or AED 375,000, may come from the old pool. The shared 75% ceiling still applies.
   Start attribution at the member's contribution after eliminations (MD301 Arts. 6–8, CTGTGR1
   §§9.2.1–2, pp. 113–121). An ordinary service eliminated on aggregation provides no income to
   absorb a pre-grouping loss, even when its standalone transfer-pricing schedule records a higher
   market value. Pricing adjustments remain for transactions retained on aggregation. Review separately
   any prior deductible loss requiring a transaction to stay in the accounts, or a market-value adjustment
   on a later realisation of an asset transferred within the group (CTGTGR1 examples 29–30).
6. Revenue for the thresholds is the members' aggregate, intra-group sales included (our cautious
   reading of "aggregated Revenue", CTGTGR1 §8.4.1). Small Business Relief is not applied on the group
   page; it says when the relief may be available.
7. **The group's return as EmaraTax shows it** (`schedule`, `tax_summary`, `audit` of the report): the aggregated
   accounting schedule of FTA Decision 7/2025 Art. 3, the members' statements line by line from their pre-tax profits
   (Art. 3(4)(f)) with the income, costs and balances of their documents with each other taken out as the
   consolidation eliminates them (Art. 3(4)(a)); investments and the equity they mirror stay (Art. 3(3)(d)). What a
   document booked differently by two members leaves unbalanced is a current asset (`intercompany_difference`). The
   average employees are the members' sum; a group return marked filed keeps its schedule as filed. The tax summary is
   the group's; its add-backs are one sum, line 14 (the group computation holds them so). Audited aggregated statements are required of every Tax Group from 2025 (above
   AED 50 million before); the answer is the Parent's return's (`ct.audited`).
   The CSV, XLSX and PDF of the report carry the same, after the members' rows: signed columns from the accounting income to
   the transfers taken in add up to each contribution, the members' total and the interest limitation to the group's taxable
   income before losses (test `the_group_file_adds_up_and_carries_the_return`). A group return marked filed also keeps the audit
   answers, the members' names and their ownership its files show (test `a_filed_groups_file_stays_as_filed`); one filed before
   they were kept shows them as they are now.

Worked example (unit test `tax_group::one_band_and_intercompany_removed`): the Parent earns 600k of
which 100k from the Subsidiary, which books that 100k as a cost and earns 300k. The group is taxed on
900k: 9% × (900k − 375k) = AED 47,250. Two standalone returns would pay 20,250.

## Transfer pricing disclosure

The return asks for transactions with Related Parties and payments to Connected Persons (Art. 55(1)).
Code: `backend/src/transfer_pricing.rs`; UI: *Tax → Related parties*.

- **Tags.** In the CT profile, tag counterparties as Related Party (Art. 35) and/or Connected Person
  (Art. 36), with the reason (family, 50% ownership, control, permanent establishment, partnership,
  trust; owner, director or officer, or related to one of them), country of tax residence and TRN or TIN.
  Under CTP010 a director sits on the board or equivalent governing body. An officer directs the business
  or can bind it with discretion. Look at authority rather than job titles. Include their salary.
  - A linked customer takes priority on invoices and credit notes. Otherwise the customer's TRN must
    identify a single party. For expenses use a unique supplier TRN, or the exact supplier name within a shared
    TRN. If one side has no TRN use a unique name. Different TRNs never match. Ambiguous documents stay out
    with a `ct_tp_ambiguous_party` warning. Link the customer, correct the supplier name or enter the
    transaction manually and remove the manual line if a later link resolves the match.
  - Accountants can tag; the rest of the profile stays admin-only.
- **Aggregation.** Invoices, credit notes and expenses of the Tax Period, in AED net of VAT as booked (a margin-scheme sale less the VAT on its margins; a disclosed
  agent's invoices are its principal's and left out), by party and type, income and expenditure apart.
  - A document is in one schedule: that of the period it is billed in (its tax point or date of supply), or of an earlier one
    whose books recognise its cost or income first, as a service of December invoiced in January. An approved return keeps
    the documents it holds: such an invoice entered after its approval, or for a return approved before schedules named
    these documents (`transfer_pricing.across`), is in the period it is billed in.
  - Include transactions between members of a VAT group in each member's own Corporate Tax schedule.
    Only a Corporate Tax Group consolidates its members for Corporate Tax (Art. 40).
  - The booked amount includes whole-document discounts and charges (Art. 34). Each is shared over the positive
    supplies of its VAT category in proportion to their net prices. A delivery charge in a VAT category no line has
    is a service of its own, here and in the revenue of a [Free Zone company](#qualifying-free-zone-persons)
    (`transfer_pricing::standalone_charges`), also on an invoice of fixed assets alone.
    Amounts collected for others and releases of retention stay out. Credit notes reverse the adjusted amount.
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
- **Connected Persons with their Related Parties.** A Connected Person is tested "together with its Related Parties"
  (CTGTXR1 §9.3.9 and §16.2): link a tagged Connected Person to the tagged parties that are its Related Parties
  (`related_parties` on the party); their payments are added to its own (`connected[].related`). A director paid
  300,000 and his company 300,000 cross AED 500,000 together. The AED 600,000 tests the threshold (`value`).
  Record the market value of the director's own AED 300,000 (`own_payment`) on that row, then the company's
  on its own row (CTGTXR1 16.2.5–7). Check existing open returns with linked parties for combined market values.
- **Market values.** The Related Party schedule is required when all transactions "recorded in the Financial
  Statements or at Market Value" exceed AED 40m (CTGTXR1 §16.1): with arm's length values recorded, the total at those
  values (`related_total_market`) is tested too, and each type likewise against AED 4m.
- **Export.** CSV, XLSX or PDF of the schedule (from the approved snapshot once approved), with the method, the
  arm's length or market value, the adjustments and the evidence recorded.

When changing a classification, send `expected` with the period start and `updated_at` returned on read
(null for a new return). The server rejects a period or version mismatch with `409 filing_changed`.
The Related parties screen waits for both the schedule and the classification before enabling edits.
A new list of manual transactions replaces the previous list in full.

### Transfer pricing values

Each schedule row can record what the return asks of it (`PUT /filings/ct/:start/classification { tp_values: {
"<party>:<type>" | "<party>:connected" | "<party>:<type>:connected": TpValue | null } }`, accountants, open return): the transfer pricing method
(comparable uncontrolled price, resale price, cost plus, transactional net margin, profit split or other with its
description; Art. 34(3)-(4), field 16.1.6), the arm's length value of the income and of the expenditure (16.1.8), or a
Connected Person's Market Value (16.2.6), and the evidence. Income below its arm's length value and expenditure above
it are **upward adjustments**, added to taxable income (`add_backs.transfer_pricing`; a Connected Person paid above
Market Value, Art. 36(1), except for a listed or regulated company, Art. 36(6): see
[How the CT pack computes the tax](#how-the-ct-pack-computes-the-tax)). Deduct and disclose every taxpayer decrease under Art. 34(1), regardless of thresholds.

**A document of several types.** A Qualifying Free Zone Person's revenue follows the value recorded for a type into the
class of the lines of that type only: AED 960,000 of goods at market value and 40,000 of consultancy worth 60,000 on one
invoice leave 60,000 of other revenue, as on two (test `a_market_value_moves_only_the_revenue_of_its_type`).

**When a difference counts.** The schedule compares the period's documents with their market value. Taxable income changes
as the profit and loss does: the difference is a share of each document (AED 1,000,000 booked and 600,000 of market value:
40%), and a period adds back that share of what it deducts for the document, because Art. 36(1) and Art. 34(1) limit
deductions: the months of a service, the payments on the cash basis. Revenue billed ahead below its market value follows
its months in the same way, and so do decreases. A fixed asset bought from a Related Party has its own order (MD134 Art. 3;
FTA guide CTGACS1, examples 9 and 10). Bought above market value, none of its depreciation and write-downs is deducted until its net book
value is down to the market value, from then on all of it is, and a sale adds back what the book value still holds above
it. Bought below, its depreciation stays what the books say and a sale takes the difference off, all that is left of it
whatever the book value is by then (a fully depreciated asset too), if the seller has taxed the difference (Art. 3(1)(b)):
confirm it on the row (`seller_taxed`). Without it nothing is taken off and the row shows the amount (`unconfirmed`). A
return approved before the confirmation was asked keeps its decrease, also for later periods. MD134 Art. 3 is about Related
Parties only: an asset bought from a Connected Person who is none is limited by Art. 36(1), so each deduction loses the same
share. Bought for AED 1,000,000 with a market value of 600,000 and ten years of life, a year of 99,999.96 deducts nothing
from a Related Party and 59,999.98 from such a director. Later periods read the
share from the return the document is in, also when that return claimed Small Business Relief. `transfer_pricing.applied`
(`{ upward, downward }`) is what the return's taxable income holds, documents of earlier periods included. A return
approved without it held the whole difference at once: later periods add nothing for its documents, and private use and
tags apply there to the rest of the cost. The election of
MD134 Art. 3(2), to recognise the excess on an asset at once, is not offered. An advance to a supplier counts for what no bill of the
same schedule has taken up of it (AED 300,000 ahead, applied to a bill of 300,000, is one payment of 300,000, also for the
disclosure limits); on the cash basis, which deducts it when paid, the part a bill took up has the bill's share and the bill takes it back at that share: 400,000 ahead, of which 300,000 for goods worth 240,000 and 100,000 worth 70,000, adds back 60,000 and 30,000. An advance
of December for a bill of June is in both years' schedules, each with its market value (tests
`an_advance_to_a_connected_person_counts_once`, `an_advance_billed_in_the_next_year_counts_in_its_own`). Income follows the
same rule as costs: a fee for October to December invoiced in January is in the schedule of the year that earned it (tests
`income_billed_later_is_at_market_value_in_the_year_that_earns_it`, `a_members_income_billed_later_is_raised_once`).
Manual rows have no document and count in their own period; goods still in stock and the payments of a lease on the balance sheet count when billed.

| AED 1,000,000 billed, AED 600,000 of market value | Period of the document | Next period |
| --- | --- | --- |
| Asset bought on 1 December, two years | 41,666.67, all of its depreciation | 358,333.33 of 500,000.04 |
| Rent of the next year, billed on 20 December | 0 | 400,000 |
| The same, the first year under Small Business Relief | 0 | 400,000 |
| Cash basis, billed on 20 December and paid in January | 0 | 400,000 |

(Tests `the_excess_over_market_value_follows_the_deduction`, `an_asset_above_market_value_deducts_nothing_until_it_is_down_to_it`,
`a_connected_persons_asset_loses_the_same_share_of_each_deduction`, `a_service_billed_later_is_in_the_schedule_of_its_year`,
`a_return_that_taxed_the_whole_excess_keeps_it`.)

Confirm the rationale, arm’s length analysis including benchmarking, reconciliation and matching related-party adjustments.
Missing confirmation triggers a warning. Corresponding adjustments under Art. 34(10)–(11) go through the FTA. An expense can appear on both schedules. The Connected Person row adds only the excess
still deductible after the Related Party adjustment for that recipient's expenditure (Art. 36(5)). Income
adjustments remain separate. When the same person receives different types of payment, enter separate
market values on the rows for those types (16.2.5–7). Clear an existing combined market value first to
show the individual rows. Each row uses the same combined disclosure threshold. Enter either these values or the manual `connected_excess` for the same payment to a Connected Person, not both.

### Master file and local file

Both exports use the parties saved with the schedule at approval. For a schedule lacking party details,
verify the labelled current-register reconstruction against the archived export. If an identity is missing
the server returns 409 to prevent a partial export.

A master file and a local file are kept when the period's revenue is AED 200,000,000 or more, or the company is a
member of a multinational group whose consolidated revenue is AED 3,150,000,000 or more (MD97 Art. 2(1); the group
revenue is `mne_group_revenue` in the profile): check `ct_tp_documentation_required` (`ct.tp_documentation`:
`revenue` or `mne_group`). The **local file** export (`GET /filings/ct/:start/local-file?format=csv|xlsx|pdf`) lists the
schedule's transactions with the parties of MD97 Art. 2(2)-(3): non-residents (country of tax residence not AE),
Exempt Persons, residents under Small Business Relief and residents taxed at another rate (flags `exempt`, `sbr`,
`other_rate` on the party), never a natural person or partner dealing as if independent (`independent`). A resident
taxed like the company is left out. Tag a non-resident’s UAE permanent establishment separately from
its head office. `same_rate_uae_pe` excludes only that tag from the local file (MD97 Art. 2(3)(d)).
Use distinct customer links or supplier identifiers so the transactions match the right tag.
- **Consistency with the market value add-back.** Record the market value on the schedule or
  enter any uncovered excess manually (Art. 36). The return warns when the expense's connected-person
  flag disagrees with the supplier's tag. If there are payments but no assessment, it asks you to
  check their market value.

## Qualifying Free Zone Persons

For a company whose CT profile says Qualifying Free Zone Person (QFZP). Code: `backend/src/qfzp.rs`;
UI: the QFZP card in the CT return.

- **Rates.** 0% on Qualifying Income, 9% on the rest of taxable income, with **no AED 375,000 band**
  (Art. 3(2); CD116 Art. 2(1); CTGFZP1 §3.3). Within the de minimis, other income is Qualifying Income too
  (CD100 Art. 3(1)(d), "any other income provided that the Qualifying Free Zone Person satisfies the de minimis
  requirements"): only the excluded revenue (permanent establishments, Free Zone immovable property, IP other than
  qualifying IP; CD100 Arts. 5-7) is taxed at 9%.
- **Classification.** Asset sales count at gross proceeds excluding VAT. The invoice and credit note supply the classification.
  Direct disposals use the other-income rule on bank proceeds. Disposal gains and clearing entries are excluded.
  Every other income posting of the period is classified:
  - classes: *qualifying*; *non-qualifying*; *excluded* (Free Zone immovable property as defined in
    CD100 Art. 4(3)(a), Domestic or Foreign Permanent Establishment, IP other than qualifying IP);
  - order: your choice on the document, then a rule for the item, the customer, the item type
    (goods / services) or the income account;
  - invoice revenue is split in the proportion of its lines (also when it is spread over a service
    period or counted when paid), each line at its revenue as booked (a margin-scheme line less the VAT
    on its margin) with the document's allowances and charges of its own VAT category (test
    `an_allowance_lowers_the_class_of_its_own_category`); a market value moves the revenue of its transaction type only, of which
    a charge in a VAT category of no line is services (test `a_charge_of_no_line_is_a_service_in_both_calculations`). Deductions of advances, retentions and retention releases carry no revenue weight;
  - revenue nothing covers stays **unclassified**, counts as non-qualifying and is flagged until you
    classify it. Nothing is assumed.
- **De minimis** (CD100 Art. 4; MD229 Art. 3). Non-qualifying revenue (unclassified included) must be
  at most the lower of **5% of total revenue** and **AED 5,000,000**. Excluded revenue is left out of
  both sides. Exactly the limit passes; 5% is rounded down to the fils, so one fils more fails.
- **Taxable activities** (CTGFZP1 §§5.4–5.5, Examples 17–19). Allocate the adjusted profit or loss
  between the qualifying and taxable operations **before** the general interest limitation and loss
  relief. Only taxable operations use the interest allowance, create or use tax losses and bear the
  9% tax. A qualifying loss cannot be carried forward. For example, a qualifying loss of AED 2m
  alongside a taxable branch profit of AED 5m leaves AED 450,000 tax.
  - The default allocation uses the excluded share of revenue, bounded between 0% and 100%.
    When costs differ, enter the actual **signed** taxable result in `qfzp_non_qualifying_income`.
    A positive figure may exceed the combined profit. Review any existing open allocations entered
    after loss relief. Approved and filed returns retain their original figures.
  - Enter taxable operations' interest expense after specific disallowances, interest income and
    depreciation in `qfzp_interest_expense`, `qfzp_interest_income` and `qfzp_depreciation`.
    Omitted amounts use the revenue share. An explicit zero allocates none of that amount.
- **Foreign tax credit** (Art. 47(2)). The per-source cap uses the income subject to 9% after loss relief.
- **Qualifying IP** (CD100 Art. 7; MD229 Art. 4; return schedule 12.2). Revenue classified *Qualifying IP income*
  (class `qualifying_ip`) is Qualifying Income in the proportion of the nexus fraction of the assets the return lists
  (`ct.ip_assets`: overall income, qualifying and overall expenditure, records kept): (qualifying expenditure + a 30%
  uplift, as far as the two stay within the overall expenditure) / overall expenditure x overall income. That part
  counts in the de minimis test; the rest is taxed at 9% and left out of it, like excluded revenue (CD100 Art. 4(3)(c),
  7(2)). Example: 70 of 100 of expenditure and 1,000 of income: uplift 21, Qualifying Income 910. No asset entered, none
  of it qualifies (`ct_qfzp_ip_assets_missing`); records not kept: `ct_qfzp_ip_records`.
- **Other conditions.** Each return answers, for its Tax Period, the conditions besides the de minimis as the
  return's confirmations ask them (`ct.qfzp_conditions`): adequate assets, qualified employees and operating
  expenditure in a Free Zone (12.1.33-12.1.35; Art. 18(1)(a); CD100 Art. 8), audited financial statements (12.1.38;
  MD229 Art. 5(1)(b); MD 84/2025), no election for the normal rates (Art. 18(1)(c), 19), Related Party transactions at
  arm's length (12.1.36; Art. 34) and transfer pricing documentation (12.1.37; Art. 55). Returns answered before hold
  `substance` (it answers the three adequacy ones) and `transfer_pricing` (it answers the documentation too); the audited
  statements follow the return's audit answer (`ct.audited`) when not answered on their own. Not answered counts as met
  and is reported (`ct_qfzp_conditions_unanswered`, not asked in a period the status is lost for).
- **The audit** (every return): `ct.audited`, `ct.audit_opinion` (unmodified, qualified, adverse, disclaimer) and
  `ct.auditor`, for the return's audit questions.
- **Loss of status.** Failing the de minimis or a condition loses the status from the start of that Tax
  Period and for the next four, short periods counted as periods (Art. 18(2); MD229 Art. 5(2)). The return
  replays the earlier periods (up to 8): a filed or approved return keeps what its approved figures said (a
  later change of rules or profile cannot restore the status early), the others are worked out again; a failure
  inside a lost window starts nothing new. The period is then taxed at the normal rates, with the failing period,
  the reason and the last day (`status_lost_from`, `status_lost_reason`, `status_lost_until`) and the check
  `ct_qfzp_status_lost`. Example (tested): a short first period July to December 2024 fails the de minimis;
  2025 meets it and is still taxed at 9% above the band; 2028 is the last period without the status; 2029
  qualifies again. While the status is lost, a resident can elect Small Business Relief if it meets
  the ordinary conditions (FTA Small Business Relief Guide, p. 21).
- **Free Zone schedule** (`ct.qfzp_schedule`; CTGTXR1 §12.1.11-12.1.39), from:
  - the customers' flags *A Free Zone Person* and *the Beneficial Recipient* (customer form, Free Zone): revenue
    classified qualifying from Free Zone Persons goes to 12.1.16 (with the de minimis met, their other revenue too),
    from others to 12.1.17; non-qualifying revenue from others and from beneficial Free Zone Persons (Excluded
    Activities) to 12.1.11-12.1.12, from Free Zone Persons that are not the Beneficial Recipient to 12.1.13;
  - the Qualifying Activities ticked in the profile (12.1.18; MD229 Art. 2(1)(a)-(n)) and the Qualifying IP (12.1.19);
  - the employees' work locations (People: from a date, the emirate and *In a Free Zone*): full-time employees (not
    part-time or job sharing) on the period's first and last day, (N1 + N2) / 2 to one decimal, in total and in a Free
    Zone (12.1.20-12.1.22). Ten employees on both days, six then eight in a Free Zone: 10, of which 7;
  - the costs in deriving Qualifying Income (12.1.23-12.1.24): the period's operating costs (interest and
    depreciation left out) and capitalised purchases in the share of revenue taxed at 0%, or your adviser's figures
    (`ct.qfzp_opex`, `ct.qfzp_capex`);
  - the suppliers marked as outsourcing providers (supplier page: Corporate Tax TRN, employees provided, supervision)
    with what the period's purchases from them came to (12.1.25-12.1.32);
  - the confirmations above (12.1.33-12.1.38);
  - EBITDA and salaries per emirate (12.1.39): salaries by each employee's emirate in the month paid (for members who
    see payroll totals), EBITDA (profit before interest, tax, depreciation and amortisation) in proportion to the
    period's sales by the emirate of the establishment that made them (the VAT return's; Executive Regulation Art.
    72(2)), the rest in the company's emirate. *Judgement:* the FTA gives no method; confirm it with your adviser.
- **Designated Zone distributors** (FTA Decision 6/2026, Tax Periods from 1 January 2026). With *Distribution in or
  from a Designated Zone* among the activities, the return shows when the agreed-upon procedures report (ISRS 4400) is
  due, 30 days after the return (`aup_due`, check `ct_qfzp_aup_due`), the Tax page and the bell show
  `ct_qfzp_aup_due` from the period's end until then, and owners and admins get one email. *Evidence* (`GET
  /filings/ct/:start/qfzp-evidence?format=csv|xlsx|pdf`, Tax with sales and purchases) lists every sale of goods of the
  period from a stock location in a Designated Zone, with the buyer's reseller evidence (customer form) and the zone,
  then the goods imported in the period with their customs declarations, for the auditor to sample.
- **Not checked by the app:** whether an activity is a Qualifying or an Excluded Activity (you classify revenue), and
  the adequacy itself (you confirm it).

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
| PUT | `/api/companies/:cid/ct-profile/qfzp-rules` | accountant | `{ rules: { by: "item"\|"customer"\|"item_type"\|"account", key, class: "qualifying"\|"non_qualifying"\|"excluded"\|"qualifying_ip" }[] }` → `Profile` |
| PUT | `/api/companies/:cid/ct-profile/participations` | accountant | `{ participations: Participation[] }` → `Profile` |
| GET | `/api/companies/:cid/filings/ct/:start/classification` | read | `{ revenue: QfzpLine[], related: TpTxn[], tp_ambiguous: UUID[], tp_manual, status, updated_at, … }` |
| PUT | `/api/companies/:cid/filings/ct/:start/classification` | accountant, open return | `{ expected?: {period_start, updated_at}, qfzp?: { <doc id>: class \| null }, tp?: { <doc id>: type \| null }, tp_manual?: Manual[] }`; `null` takes the document's choice back |
| GET | `/api/companies/:cid/filings/ct/:start/transfer-pricing?format=csv\|xlsx\|pdf` | read | the schedule file, sealed like every return file ([TAX-FILING.md](TAX-FILING.md#return-files)) |
| GET | `/api/companies/:cid/filings/ct/:start/local-file?format=csv\|xlsx\|pdf` | read | the local file's transactions (MD97 Art. 2(2)-(3)), sealed |
| GET | `/api/companies/:cid/filings/ct/:start/qfzp-evidence?format=csv\|xlsx\|pdf` | read (tax, sales, purchases) | a Designated Zone distributor's evidence, sealed |
| PUT / DELETE | `/api/groups/:id/tax-group` | owner of every member, session | `{ parent, effective_from, effective_to?, ownership: { <id>: "%" }, joined_on?: { <id>: YYYY-MM-DD }, pre_grouping_losses: { <id>: AED }, relief_kept?: <id>[], realisation?: { option, from, accounts, approved_ref? }, revision? }`; without `relief_kept` it stays as it is; PUT `409 group_changed` with the group's `revision` once it changed since, and without it when a group edit or filing raced with the decision (the group is written only over the version it was read at); PUT `409 tax_group_filed` when the dates leave out a return marked filed; PUT `422 tax_group.pre_grouping_losses.<id>: required` for a company admitted again without its figure (0 too); DELETE `409 tax_group_filed` while returns are marked filed (also `DELETE /api/groups/:id`) |
| GET | `/api/groups/:id/tax-group/pre-grouping?company&joined_on?` | owner of the group and of `company`, session | `{ admitted_again, amount, source: own_return \| group_return \| null, period_start, period_end }`: whether a figure is required, and the latest unused Tax Losses the app has of the company before its joining day (default today), from its own last Corporate Tax return marked filed or the group's return of its earlier stay ([above](#tax-groups)); `422 joined_on: invalid_date` |
| GET | `/api/companies/:cid/filings/ct/:start/export?format=json\|csv\|xlsx\|pdf` | read | the return's sealed file; XLSX and PDF in EmaraTax's layout ([The return as EmaraTax shows it](#the-return-as-emaratax-shows-it)) |
| GET | `/api/groups/:id/corporate-tax?start=&format=csv\|xlsx\|pdf` | owner of every member, session | `{ period, periods[] (with filed), members[], result, filed, conditions[], mismatches[], no_trn[], schedule, tax_summary, audit: { required, audited }, disclosures[], losses_changed[], pre_grouping_changed[], pre_grouping_filed[], transfers_due[], transfers_disclosed, books_changed: { company, amount, revenue? }[], books_anew: { taxable_income, payable, losses, interest } \| null, participation_clawbacks: { company, holding }[], participation_unrealised: { company, holding }[] }` or the file |
| POST / DELETE | `/api/groups/:id/corporate-tax/filed` | owner of every member, session | POST `{ start, filed_on, reference?, revision? }` → the group (409 `already_filed`; `filed_on` after the period, not in the future; 409 `group_changed` when the group changed while it was worked out, or with the report's `revision` once the group or its figures changed since); DELETE `?start=&revision=` → 204 (409 `disclosed`, `group_changed`) |
| POST | `/api/groups/:id/corporate-tax/disclosures?preview=` | owner of every member, session | `{ start, rows: { company, amount, revenue?, note? }[], transfers?, reason, aware_on, audit_notified?, submitted_on, reference, revision?, tax_assessment? }` → `{ period_start, period_end, return_due, rows, transfers, before, after, lines[], difference, route, deadline, payment_due, penalty: { months, rate, rule, audit, amount }, rd_overused: { period_start, amount }[], revision }`; `transfers: true` when the rows hold the report's `transfers_due` (`422 transfers: invalid` when none is due); with the preview's `revision` the record is refused (`409 group_changed`) when the group changed or it no longer works out so (route and R&D credit used by later returns included); a row's `company` must be a member the return was filed with; `preview=true` records nothing and needs no reference or date (a valid `submitted_on` dates the penalty, else today) |
| GET / PUT | `/api/groups/:id/loss-transfers` | owner of both companies, session | GET `?start=` (left out: the current Tax Period, named in the answer) → `{ period_start, transfers: { from, to, amount, ownership, owner, held_since }[] }`; PUT `{ from, to, period_start, amount, ownership, owner, held_since, confirmed }` (amount 0 takes it back) → the same |

```ts
type Party = { id?: string; name: string; customer_id?: string; trn?: string; tin?: string; country: string;
               related_party: boolean; connected_person: boolean; basis: string;
               related_parties?: string[] /* its Related Parties, other tagged parties */;
               exempt?: boolean; sbr?: boolean; other_rate?: boolean; independent?: boolean; same_rate_uae_pe?: boolean /* local file */ };
type TpValue = { method?: 'cup' | 'resale_price' | 'cost_plus' | 'tnmm' | 'profit_split' | 'other'; method_other?: string;
                 market_income?: string; market_expenditure?: string; evidence?: string; downward_approved?: boolean;
                 seller_taxed?: boolean /* an asset bought below market value: the seller taxed the difference */ };
type Participation = { id?: string; name: string; country: string; percent: string; acquisition_cost?: string;
                       acquired_on: string; exchange_on?: string; intends_12_months: boolean; tax_rate?: string; qfzp_or_exempt: boolean;
                       rights_5: boolean; asset_test: boolean; related_party?: boolean; disposed_on?: string };
type Manual = { party: string; type: string; income: boolean; amount: string; description?: string };
```

```ts
type Exemption = { category: 'a' | 'b' | 'c' | 'd' | 'e' | 'f' | 'g' | 'h' | 'i'; applied_on?: string;
                   approved_ref?: string /* ≤ 50 */; effective_from?: string };
// Profile: exemption?: Exemption (counts only with exempt: true); bank_or_insurer: boolean; listed?: boolean
// (shares on a Recognised Stock Exchange: no continuity test, Art. 39(3)); regulated?: boolean (under the regulatory
// oversight of a competent authority in the State: no Market Value limit for Connected Persons, Art. 36(6)(b));
// interest_accounts: string[] (≤ 50 income or cost codes)
// PeriodInputs (PUT /filings/ct/:start `ct`): mne_prior_revenue?: string; qfzp_conditions?: { adequate_assets?, adequate_employees?,
// adequate_opex?, audited_accounts?, no_election?, transfer_pricing?, tp_documentation?, substance? (older): boolean };
// foreign_tax?: { country, income, tax_paid, evidence? }[]; participation_income?: { participation, kind:
// 'dividend'|'disposal'|'fx'|'impairment', date, amount, issuer_deduction?, description? }[]; ip_assets?: { name, overall_income,
// qualifying_expenditure, overall_expenditure, records_kept }[]; audited?, audit_opinion?, auditor?; qfzp_opex?,
// qfzp_capex?; loss_transfers (read only: the group writes them). Adjustments may hold `interest_specific` (Art. 31,
// return 9.2.6), `exempt_income_costs` (Art. 28(2)(b)) and `connected_excess_purchases` (the part of `connected_excess`
// about purchases, at most that: `422 adjustments.connected_excess_purchases: out_of_range`).
// Profile: qfzp_activities?: string[] (MD229 Art. 2(1)); mne_group_revenue?: string; realisation?: { option:
// 'fair_value'|'capital_account'|'withdrawn', from, accounts: string[], approved_ref?: string }; participations (own endpoint).
// Customers: free_zone_person, beneficial_recipient, reseller_evidence (≤ 300); suppliers: outsourcing?: { ct_trn?,
// fte?, supervised }; People: work_locations?: { from, emirate, free_zone }[].
// PeriodInputs rd?: { staff /* average R&D Staff, ≤ 1,000,000, 2 dp */, qfzp_taxed?: boolean, accepted_late?: boolean
// /* the FTA accepted a claim made after the due date */, projects: { project_id
// /* a pre-approved project */, staff_costs, consumables, subcontracting, cost_contribution }[] /* ≤ 50; lines without
// an amount are dropped */ }. Projects: rd?: { council_ref /* 1-50 */, approved_on /* not in the future */ }.
```

The CT return (`GET /filings/ct/:start`) also carries `ct.accounting_schedule` and `ct.tax_summary` (a taxable
person's; [The return as EmaraTax shows it](#the-return-as-emaratax-shows-it)), `ct.transfer_pricing` (the schedule, with what was
recorded per row and `upward`, `downward`, `unconfirmed`; `upward`, `downward`, `downward_pending`, `related_total_market`,
`across`), `ct.qfzp` (the split, the de
minimis test, `status_lost_from`, `status_lost_reason`, `status_lost_until`, `ip_revenue`, `ip_qualifying`,
`ip_assets`), `ct.interest` (`{ expense, income, net, excluded }`), and when they apply `ct.interest_cap` (Schedule 19),
`ct.foreign_credits`, `ct.participations`, `ct.realisation`, `ct.loss_transfers`, `ct.qfzp_schedule` and
`ct.tp_documentation`; the checks `ct_tp_evidence_missing`, `ct_tp_documentation_required`,
`ct_participation_not_exempt`, `ct_participation_clawback`, `ct_participation_unrealised`, `ct_filed_return_impairment`
(approved or filed periods), `ct_loss_period_unknown`, `ct_loss_transfer_not_allowed`, `ct_loss_transfer_unused`,
`ct_loss_transfer_exceeds_available`, `ct_loss_transfer_under_sbr`, `ct_filed_return_losses_changed`,
`ct_tax_group_member` (error: a Tax Group's period, not approved), `ct_errors_tax_group_period` (errors of earlier Tax
Periods saved before a Tax Group covered their period or this one: an error on a return of the company's own, a warning
on a group period's), `ct_tax_group_not_filed`, `ct_tax_group_ceased_pre_grouping` (warning on an affected Subsidiary's
and Parent's standalone return right after cessation when a Subsidiary has unused pre-grouping losses: confirm the
Art. 42(7)(a) reading with a tax adviser),
`ct_connected_excess_exempt`, `ct_connected_excess_purchases`,
`ct_qfzp_ip_assets_missing`, `ct_qfzp_ip_records`,
`ct_qfzp_aup_due`, and
`ct_audit_required`, `ct_tp_disclosure_required`, `ct_connected_disclosure_required`, `ct_connected_untagged`,
`ct_connected_unflagged`, `ct_qfzp_unclassified`, `ct_qfzp_de_minimis_breached`, `ct_qfzp_status_lost`,
`ct_qfzp_conditions_unanswered`, `ct_exempt_person`, `ct_exemption_pending` (information) and
`ct_exemption_mid_period`. With pre-approved projects (from 2026) or a claim or credits carried in, `ct.rd` holds the
R&D schedule and `projects` (each with `rd` and the period's `books`: `staff_costs`, `consumables`, `subcontracting`,
`other`), with the checks `ct_rd_claim_blocked`, `ct_rd_project_not_approved`, `ct_rd_clawback`, `ct_rd_forfeited_clawback`,
`ct_rd_forfeited_continuity`, `ct_rd_audit_required` and `ct_rd_claim_documents` (information); `ct_result` holds
`rd_tax_credit`, `rd` and `rd_after` (the credits carried, the total used and the last claim).
Errors (422 `fields`): `parties.<i>.*`, `rules.<i>.*`, `qfzp.<id>`, `tp.<id>`, `tp_manual.<i>.*`,
`exemption.category`, `exemption.applied_on`, `exemption.effective_from`, `exemption.approved_ref`,
`interest_accounts`, `interest_accounts.<i>`, `ct.qfzp_conditions`, `qfzp_activities`, `mne_group_revenue`,
`realisation.option`, `realisation.from` (`not_period_start`), `realisation.accounts.<i>`, `participations.<i>.*`,
`ct.foreign_tax.<i>.*`, `ct.participation_income.<i>.*`, `ct.ip_assets.<i>.*`, `ct.audit_opinion`, `ct.auditor`,
`ct.rd.staff`, `ct.rd.projects` (`too_many`), `ct.rd.projects.<i>.project_id` (`invalid`, `duplicate`),
`ct.rd.projects.<i>.<category>`, for projects `rd.council_ref` and `rd.approved_on` (`out_of_range` in the future),
`tp_values.<key>[.*]`, `parties.<i>.related_parties`; for loss transfers `from`, `to`, `amount` (`exceeds_available`,
`loss_period_unknown`), `ownership`,
`confirmed`, `period_start` (409 `tax_group_members`, `conflict` when a return is not open); for a filed group return
`filed_on`, `reference`; for a group disclosure `rows` (`required`, `too_long`), `rows.<i>.company` (`invalid`: not a
member), `rows.<i>.amount`, `rows.<i>.note`, `reason`, `aware_on`, `reference`, `submitted_on` (409 `not_filed`,
`disclosure_order`, `no_difference`, `changed`); 409 `election_irrevocable`;
for Tax Groups `tax_group.parent`, `tax_group.ownership.<id>` (`ownership_below_95`),
`tax_group.effective_from` (`not_period_start`), `tax_group.effective_to` (`not_period_end`) and
`companies.<i>` (`owner_required`, `not_resident`, `not_juridical`, `qualifying_free_zone_person`,
`exempt_person`, `financial_year_differs`, `tax_settings_missing`).

## Penalties to avoid (CD75)

- FTA Decision 3/2024 (22 February 2024), Arts. 3 and 5. A UAE juridical person formed from 1 March
  2024 applies within three months of incorporation, establishment or recognition. A first accounting period
  does not establish that date, so no company reminder is inferred. A resident natural person whose calendar-year
  business turnover exceeds AED 1 million applies by 31 March of the next year. Without a CT TRN,
  `ct_registration_required`
  uses declared turnover, falling back to accrual books for review. Check excluded personal income separately.
- **Late registration:** AED 10,000. It is waived when the first return is filed within seven months of
  the end of the first Tax Period.
- **Late return:** AED 500 per month for the first year, then AED 1,000 per month.
- **Late payment:** 14% per year, charged monthly.
- **Incorrect return:** AED 500 unless corrected before the deadline. A voluntary disclosure costs 1% per
  month on the difference.
- **Records:** keep them for seven years (Art. 56).

## Top-up Tax

**Not covered.** Determine scope separately for multinational groups at the EUR 750 million threshold.
CD 142/2024 as amended by CD 194/2026, Arts. 8.1.2 and 15.4, gives 15 months from fiscal year end
for the Top-up Tax and Pillar Two information returns, 18 months for the first transition year
(30 June 2027 for calendar 2025). Art. 17 Bis (2) precludes using non-refundable CT credits, including
the R&D credit, against Top-up Tax despite MD 24/2026 Art. 14.

## Open points

- CD 194/2026 (11 December 2026) and CTP010 (reported 1 April 2026, date to confirm) rely on
  secondary material, including the treatment in Art. 17 Bis (2).

- CTP013 and CTP014 (27 November 2026), read in secondary copies. The single owner and continuity dates are declared.

- CTP011 (15 July 2026), read in a secondary copy, departs from CTGTXR1 field 16.1.9 on prior approval.
  The clarification applies from implementation of the legislation. `downward_approved` confirms evidence and
  `downward_pending` is the amount awaiting confirmation.

- Directive on Tax Transactions 9/2026 of 18 December 2026, clauses 1–3, verified from a secondary copy.
  For periods starting from 1 January 2026 the revenue thresholds use booked revenue plus related-party
  market income less booked income, excluding liabilities and dividends. This applies to relief and its
  history, the cash basis, SME reporting, audit and documentation limits and the Free Zone test. The P&L
  stays at book values. For the Free Zone split each difference follows its documents and their class
  proportions. Unmatched differences are unclassified. Review any manual rows and cash timing differences.
  Enter natural person turnover and imported history at arm’s length. Top-up Tax is outside this rule.

- The FTA has published no transition rules between the cash and accrual bases.
- That financial years before June 2023 do not count for the "every earlier period" relief test is our
  reading of the defined term "Tax Period".
- EmaraTax shows every amount of the CT return in whole dirhams, the tax line too (a filed return shows 9% x
  (taxable income − 375,000) = x.24 as a whole dirham); which way it rounds .5 was not confirmed. The return's
  whole-dirham figures ([The return as EmaraTax shows it](#the-return-as-emaratax-shows-it)) take .5 away from zero
  until it is.
- Some decisions were read only through FTA guide footnotes: MD 82, 115, 120 and 134 of 2023, and
  Cabinet Decision 49 of 2023.
- The transfer pricing thresholds (AED 40m, 4m, 500k) are in the FTA returns guide only; the FTA
  Decision announced for them was not found. Whether payments exempt under Art. 36(6) count was not
  confirmed. The drop-down values of form field 16.2.3 (payment or benefit) are not published.
- The agreed-upon procedures deadline (FTA Decision 6/2026) is taken as 30 calendar days after the return's due date,
  from published summaries of the decision.
- The foreign tax credit's average rate, the costs in deriving Qualifying Income by revenue share and EBITDA per
  emirate by sales are the app's methods, for your adviser to confirm.
- The Free Zone Persons guide (CTGFZP1) still cites MD 265/2023; MD229 replaced it.
- The Qualifying IP nexus formula of MD229 Art. 4 is an image in the published text; the app uses the formula as the
  FTA's return schedule 12.2 (CTGTXR1 §12.2.5-12.2.6) and MD 265/2023 describe it.
- R&D tax credit: the FTA has not published the claim's return fields nor how a claw-back is repaid (MD24 Art. 16(2):
  "in the manner and within the timeline prescribed by the Authority"). That a slice of expenditure whose staff
  minimum is not met takes the next lower rate (MD24 Art. 2(7)) is the app's reading; the claw-back window is counted
  from the first day of the period of the event.
