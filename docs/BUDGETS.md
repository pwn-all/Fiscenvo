# Budgets

A budget plans the profit and loss of one financial year: an amount per income or expense account
per month. The app compares it with the actual figures from the ledger ([LEDGER.md](LEDGER.md)) on
the company's accounting basis, or the other basis on request.

Code: `backend/src/budgets.rs`, migration `0017_reporting.sql`, UI `Accounting → Budgets`
(`web/src/lib/components/ledger/Budgets.svelte`).

## Rules

- **Year.** A budget starts on the first day of a financial year, which follows the Corporate Tax year
  end in Tax settings, or with the last twelve months of a year longer than that
  ([LEDGER.md](LEDGER.md#financial-years)). Months are counted from that day, so a year from April has April as month 1;
  of a first Tax Period that starts within a month, that month counts from its first day.
  A budget keeps its start, and can be edited, when the financial years change after it.
- **Amounts.** Amounts are positive for income and for costs, like the P&L. Only income and expense
  accounts can be budgeted. Accounts left at zero in every month are dropped.
  Enter a year total such as `12,000.01` to spread it across twelve months. The final month
  takes the remaining fils. Invalid totals leave the existing monthly amounts intact.
- **Several budgets per year.** One per year is the default (the first one, until another is made
  default). When the default is deleted, made an ordinary budget or moved to another year, the oldest other one of its year
  takes its place. The Budgets tab and the AI assistant open the default budget of the current year while its twelve months
  last, then the latest one whose twelve months include today (`current` in the list).
- **Draft from last year.** Every account's monthly actual figures for the previous financial year,
  changed by one percentage (for example +10). Each month takes the same month of that year: of a year longer than twelve
  months its last twelve count, and the months a shorter one does not have stay empty.
- **Variance.** Variance is actual minus budget, and the percentage is of the budget. A line is
  *adverse* (worse than plan) when income or profit is below budget, or a cost is above it.
- **Views.** A month, its quarter, the year to date up to that month, or the full year. Group
  subtotals and gross profit, profit before tax and net profit follow the P&L layout.
- **Budget of one dimension value.** A budget can be for one value of a tracking dimension (`value_id`: a branch, a
  cost centre, [DIMENSIONS.md](DIMENSIONS.md)): its actual figures, and its draft from last year, are that value's
  share of the books. `422 value_id: invalid` for a value the company does not have.

## Data and encryption

| Table | Plaintext | Encrypted (`data`, company key, AAD `budgets:id`) |
| ----- | --------- | ------------------------------------------------- |
| `budgets` | id, company, year start, default flag, timestamps | name, amounts by account and month |

The year start is not secret: the financial year end is a plain column of `companies` already.
`budgets.data` is re-encrypted on key rotation (`budgets::ROTATED`) and included in the full backup.

## API

All routes are under `/api/companies/:cid`. Reading needs any role; changes need accountant or above.

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/budgets` | – | `Budget[]`, newest year first |
| POST | `/budgets` | `BudgetIn` | `201 Budget` |
| GET | `/budgets/:id` | – | `Budget` |
| PUT | `/budgets/:id` | `BudgetIn` (without `from_actuals_percent`) | `Budget`. `PUT` takes `updated_at` ([concurrent edits](API.md#concurrent-edits)) |
| DELETE | `/budgets/:id?updated_at=` | – | `204`; `409 record_changed` when it changed since that version |
| GET | `/budgets/:id/report?view=&month=&basis=` | – | `BudgetReport` |

```ts
type BudgetIn = {
  name: string;                       // 1–100 characters
  start?: string;                     // first day of a financial year; default the current one
  is_default?: boolean;
  lines?: Record<string, string[]>;   // account code → 12 monthly amounts
  from_actuals_percent?: string;      // -100 to 1000: fill from last year's actuals (ignores lines)
};
type Budget = BudgetIn & { id: string; start: string; is_default: boolean;
  income: string; costs: string; profit: string; updated_at: string;
  current?: boolean };                // in the list: the budget to show when none is chosen
type Variance = { budget: string; actual: string; variance: string;
  variance_pct: string | null; adverse: boolean };
type BudgetReport = {
  budget: { id, name, start, is_default }; basis: 'accrual' | 'cash';
  view: 'month' | 'quarter' | 'ytd' | 'year'; month: number; // 1–12, month of the year
  from: string; to: string;
  lines: ({ code, name, role?, group } & Variance)[]; // role: the role account it is, for its name in the reader's language
  totals: Record<'revenue' | 'cost_of_sales' | 'gross_profit' | 'operating_expenses' |
                 'other_income' | 'profit_before_tax' | 'tax' | 'net_profit', Variance>;
  monthly: { month: 'YYYY-MM'; revenue: Variance; net_profit: Variance }[]; // 12 entries
};
```

Errors (422 `fields`): `start: not_year_start`, `lines.<code>: invalid_account | twelve_months`,
`lines: too_many` (over 300 accounts), amounts with more than 2 decimals or over 10¹².

## AI tools

| Tool | Access | Does |
| ---- | ------ | ---- |
| `list_budgets` | read | Budgets with planned income, costs and profit |
| `get_budget_vs_actual` | read | The report above; defaults to the current year's default budget, year to date |
| `create_budget_from_actuals` | write | A new budget from last year's actuals ± a percentage |

## Limits

- One currency (AED), like the ledger.
- Budgets cover P&L accounts only, not the balance sheet or cash flow.
