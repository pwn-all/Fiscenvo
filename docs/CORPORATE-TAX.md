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
   calendar year (Cabinet Decision 49/2023 via CTGTNP1).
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
   - Exempt income is deducted only when it is included in accounting income.
6. **Small Business Relief** (Art. 21; MD73 as amended by MD131).
   - Conditions:
     - the person is resident, not a Qualifying Free Zone Person and not a member of a multinational
       group;
     - revenue is at most AED 3m in this **and every earlier** Tax Period;
     - the period starts on or after 1 June 2023 and ends by 31 December 2029.
   - If elected, taxable income is deemed nil. That period's losses are neither used nor created; earlier
     losses are kept.
   - The pack shows the tax without the relief so you can compare.
7. **Losses** (Art. 37–39).
   - A loss is added to a pool.
   - Use of the pool is mandatory: oldest first, at most 75% of taxable income before relief.
   - The pool is lost unless at least 50% of ownership is unchanged or the same business continues.
     Natural persons are not tested.
8. **Tax.** 0% on the first AED 375,000 of each Tax Period, never pro-rated (CD116), and 9% above. A
   foreign tax credit is limited to the tax.
9. **Warnings.**
   - Interest limitation above AED 12m, pro-rated.
   - Full IFRS and an audit above AED 50m of revenue.
   - An SBR election that is not available.
   - Relief that would save tax.
   - A lost loss pool.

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
- Some decisions were read only through FTA guide footnotes: MD 82, 115, 120, 126 and 134 of 2023, and
  Cabinet Decision 49 of 2023.
