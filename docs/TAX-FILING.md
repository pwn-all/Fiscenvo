# VAT returns, Corporate Tax and the filing workflow

Fiscenvo prepares your **VAT 201** return and a **Corporate Tax filing pack** from the
invoices and expenses you record, and the monthly **Excise Tax return (EX200)** for excise-registered
companies ([EXCISE.md](EXCISE.md)). It asks your accountants to confirm that everything is in place,
reminds the team by email before deadlines, and keeps an approved, immutable snapshot of what was
filed.

> Facts were checked against FTA guides and Ministry of Finance decisions on 9 December 2026. This is
> software, not tax advice: a qualified accountant or tax adviser must review every return before it
> is filed. See the [disclaimer](../README.md#disclaimer).

## Can it file on EmaraTax automatically?

**Not directly, and no one else can either, unless they hold a private FTA arrangement.** There is no
public EmaraTax filing API: no specification, developer portal or partner onboarding is published. Zoho
markets itself as an FTA "Digital Tax Integrator", but how a vendor obtains that status is not public.

What the app does today:

1. **Manual filing (default).** You approve the return, then type the figures into EmaraTax (or use its
   offline template). Export JSON, CSV or XLSX in EmaraTax box order (the XLSX names the taxpayer and
   TRN, the period and the software name and version above the boxes), then *Mark as filed* with the FTA
   reference number. Marking it filed **locks the period**: nothing dated inside it can be added,
   edited or deleted.
2. **Integrator bridge (prepared).** If you work with an FTA-approved tax integrator, set
   *Settings → Tax & filing → Integrator* to `http`. *Submit* then sends the approved figures to
   `POST {endpoint}/returns` with `Authorization: Bearer <key>` and
   `Idempotency-Key: <company>:<kind>:<period start>:<approval id>` (each approval is its own submission: a return reopened and approved again is sent as new; approvals stored before this key existed keep `<company>:<kind>:<period start>`). The body is the same JSON as the export. The reply
   `{ "id", "status": "submitted" | "filed" | "rejected", "reference", "message" }` updates the filing.
   The same SSRF protections apply as for e-invoicing endpoints.

## Tax calendar

*Settings → Tax & filing*:

| Setting | Where to find it |
| ------- | ---------------- |
| VAT period length (monthly or quarterly) | VAT registration certificate |
| First day of any VAT period | Certificate. It fixes your FTA "stagger": e.g. stagger 1 = Feb–Apr, May–Jul, … |
| Financial year end month | Corporate Tax registration (most companies: December) |
| Email reminders | On by default; sent to owners, admins and accountants |

Due dates:
- **VAT:** 28 days after the period ends.
- **Corporate Tax:** the last day of the 9th month after the year end.

Both move to Monday when they fall on the UAE weekend. Public holidays are not taken into account yet.

The calendar (period lengths and dates) and the filing **status** are the only tax data stored
unencrypted, so reminders can be sent while nobody is logged in. Figures, adjustments, notes and the
filing reference stay encrypted.

## VAT 201 prefill

| Box | Source in the app |
| --- | ----------------- |
| 1a–1g | Standard-rated (`S`) sales and credit notes, by the emirate of your establishment (from the company address). Credit notes reduce the amounts. Profit margin scheme sales (`N`): the selling price less the VAT on the margin in the amount column, that VAT in the VAT column (FTA guide VATGPM1, January 2026, section 6.2). Adjustment column: negative values only (bad debt relief and similar). |
| 2 | Tourist refunds. **Filled by the FTA** on EmaraTax; shown as 0. |
| 3 | Expenses with treatment *reverse charge* (imported services, domestic reverse-charge purchases): self-assessed VAT. |
| 4 | Zero-rated (`Z`) sales. |
| 5 | Exempt (`E`) sales. |
| 6 | Expenses with treatment *import goods*. **The FTA prefills this from customs**; our figure is for reconciliation. |
| 7 | Manual adjustment to imports. |
| 9 | Standard-rated expenses with a recoverable share (blocked costs such as entertainment and private-use vehicles default to 0% recoverable), and the purchase price of goods bought for the profit margin scheme (treatment `margin_goods`, amount column only, in the period they are bought: VATGPM1 section 6.3). |
| 10 | Recovery of the VAT in boxes 3 and 6. |
| 12–14 | Totals; box 14 = payable (negative = refundable, then box 15 asks whether to request a refund). |

The **tax point** is the invoice's *date of supply* when set, otherwise the issue date. Out-of-scope
(`O`) sales are not reported. Invoices billed as a **disclosed agent** are the principal's supplies
(Federal Decree-Law 8/2017 Art. 9(1)) and are left out: the principal reports them. **Self-billed
invoices** are purchases: the expense booked when they are issued counts in box 9.

The return form asks whether the **profit margin scheme** was used in the period; that answer is how
the FTA is told the scheme is applied (Decree-Law Art. 43(1); VATGPM1 section 6.1). When the period has
margin-scheme sales or `margin_goods` purchases, the figures carry `profit_margin_scheme: true` and the
return page says to answer *Yes*. Domestic reverse-charge supplies **you make** (gold, electronics) are shown
as information only. Which box a supplier uses for them is not settled in the FTA guidance, so ask
your adviser.

### Automatic checks

| Code | Meaning |
| ---- | ------- |
| `drafts_in_period` | Draft invoices dated in the period: issue or delete them. |
| `expense_missing_trn` | Input VAT claimed without a supplier TRN: not recoverable without a valid tax invoice. |
| `expense_vat_mismatch` | VAT on a standard-rated expense is not 5% of the net amount (±AED 1). |
| `blocked_input_claimed` | Entertainment or vehicle costs with recoverable VAT. |
| `customer_missing_trn` | Standard-rated sales to UAE businesses without a TRN on file. |
| `einvoice_not_sent` | Invoices after 1 Jan 2027 not yet accepted by your e-invoicing provider. |
| `domestic_reverse_charge_sales` | You made domestic reverse-charge supplies; check how to report them. |

## Review workflow

```mermaid
stateDiagram-v2
    [*] --> open
    open --> in_review: Request review (emails the team)
    in_review --> approved: every checklist item confirmed + admin approves
    approved --> filed: Mark as filed (FTA reference) / integrator files
    approved --> submitted: Submit to integrator
    submitted --> filed
    approved --> open: Reopen
    submitted --> open: Reopen
    filed --> [*]: period locked
```

- **Checklist.** Any accountant, admin or owner can confirm each item (with a note).
  - VAT items: sales complete, purchases complete, imports and reverse charge recorded, adjustments
    reviewed, figures reconciled.
  - CT items: revenue complete, expenses complete, adjustments reviewed, Small Business Relief decision,
    financial statements ready.
  - Excise items: movements complete, designated zones reconciled, deductions evidenced, stockpiling
    reviewed, figures reconciled ([EXCISE.md](EXCISE.md#return)).
- **Approval** (owner or admin) freezes a snapshot of the figures. If data changes afterwards, the
  filing shows *changed since approval*, so you can reopen before filing.
- **AI review (optional).** The configured assistant reads the figures, the checks and an anonymised
  document list. Counterparty names and addresses are removed; amounts, dates, treatments and
  descriptions are sent. It returns findings for the accountant. It never approves or files anything,
  and does not run on a filed return.
- **Corrections after filing** go into a later period: up to AED 10,000 net difference in a later return,
  above that a voluntary disclosure. Filed returns cannot be reopened.

## Reminders

Emails are sent at most once per stage. Nothing is sent for filed periods or for periods more than
60 days overdue. Excise returns get no reminder emails: the reminder job runs without the company key,
and whether a company is registered for excise is sealed with it. The Tax page shows their due dates.

| VAT | Corporate Tax |
| --- | ------------- |
| Period closed: prepare and confirm (first 3 days after the period ends) | 90, 30 and 7 days before the due date |
| 14, 7, 3 and 1 days before the due date | Overdue |
| Overdue | |

The Tax page also shows **notices**:
- refund applications for VAT credits older than 5 years must be made by **31 Dec 2026** (Federal
  Decree-Law 16/2025, Art. 74);
- the deadline to appoint an e-invoicing ASP;
- the date e-invoicing becomes mandatory for you. That date is estimated from your last 12 months of
  revenue (as booked: not what you billed as a disclosed agent, and a margin-scheme sale less the VAT on
  its margins): AED 50 M or more means 1 Jan 2027, otherwise 1 Jul 2027.

Penalties since 14 Apr 2026 (Cabinet Decision 129/2025):
- late filing: AED 1,000 (AED 2,000 for a repeat within 24 months);
- late payment: 14% a year, charged monthly.

## Corporate Tax filing pack

| Line | Source |
| ---- | ------ |
| Revenue | Issued invoices minus credit notes in the financial year (AED, net of VAT). |
| Expenses | All expenses in the year (net). |
| Non-recoverable VAT | VAT you paid but cannot recover: it is a cost. |
| Accounting profit | Revenue − expenses − non-recoverable VAT. *Simplified: no depreciation, accruals or payroll; replace it with your IFRS figure via the adjustments.* |
| Entertainment add-back | 50% of entertainment costs (Art. 32), editable. |
| Exempt income, other add-backs and deductions | Manual. |
| Tax losses used | Manual, capped at 75% of taxable income. |
| Taxable income × rate | 0% up to AED 375,000, 9% above. |
| Small Business Relief | Offered when revenue ≤ AED 3 M and the period ends by **31 Dec 2029** (Ministerial Decision 131/2026). Not for Qualifying Free Zone Persons or members of multinational groups. |

Audited financial statements are needed when revenue exceeds AED 50 M, or for a Qualifying Free Zone
Person. The pack is a starting point for your adviser, not a full CT return.
