# Group consolidation

A user who works in several companies can combine them into a group and see a consolidated profit
and loss, balance sheet and trial balance in AED. The report has one column per company, an
eliminations column and the group total. The trade between members is removed.

Code: `backend/src/consolidation.rs`, migration `0017_reporting.sql`, UI `/c/:cid/group` (the
"Group reports" item of the account menu, shown with two or more companies where the user is an
accountant or above).

## Who can see what

- A group belongs to one user. Other members of the companies do not see it.
- Every company of a group must be one where the user is an **accountant, admin or owner**. This is
  checked when the group is saved and again for every report. Losing the role or access makes the
  report fail with `403 company_access`.
- The report opens each company with **this user's own membership key**, like opening the company
  itself. A group therefore never reaches data the user cannot already read.
- Each report writes a `consolidation.report` entry to the audit log of every member company.
- Groups need a browser session. API tokens reach one company only, so they get `403`.

## Encryption

| Table | Plaintext | Encrypted (`sealed`) |
| ----- | --------- | -------------------- |
| `consolidation_groups` | id, user, timestamps | name, member company ids, year-end month |

`sealed` is encrypted with a key derived from the user's own X25519 secret:
HKDF-SHA256, info `consolidation-groups:<user id>`, AAD `consolidation_groups:<id>`. No company key
is involved, so company key rotation does not touch it.

The server cannot read groups without the user's unlocked session. After a password reset the user has
a new secret, so old groups can no longer be decrypted. They are skipped and can be created again.

## Elimination

**Finding intercompany documents.** Documents are matched by TRN:

- an issued invoice or credit note of member A whose customer TRN is member B's TRN is a sale to B;
- an expense of member B whose supplier TRN is member A's TRN is a purchase from A.

A member without a TRN cannot be matched. The report lists it (`no_trn`), and its trade is not
removed.

**What is removed.** All ledger postings of those documents on these accounts:

- income and expense accounts: the intercompany sale and the matching cost;
- receivables, accrued income, prepayments, payables, deferred revenue and accrued expenses: the
  amounts the members owe each other.

**What stays.**

- VAT, which is owed to or reclaimed from the FTA, not between members.
- Cash and bank movements.
- Stock and fixed assets. Unrealised profit in stock or assets bought from another member is not
  eliminated. This is a shortcut. The seller's cost of goods sold (and excise) on an intercompany sale
  is removed with the sale, which is right while the buyer still holds the goods; once the buyer has
  used or resold them, the group's cost of those goods is understated until stock is tracked across
  members.

**When the two sides differ.**

- Each side is removed as booked. Examples: B has not booked A's invoice yet; amounts or periods
  differ; B capitalised the purchase.
- The difference goes to the line "Intercompany differences (to reconcile)", so the consolidated trial
  balance still balances.
- Each pair of members whose sales and purchases differ in the period is listed under `mismatches`.

**Periods and basis.**

- The profit and loss covers `from`–`to`.
- The balance sheet and trial balance cover everything up to `to`.
- Current-year earnings start at the group's year end (`year_end_month`, default December).
- The basis (accrual by default, or cash) applies to every member.

## API

Account-level routes (no company in the path).

| Method | Path | Body | Returns |
| ------ | ---- | ---- | ------- |
| GET | `/api/groups` | – | `Group[]` |
| POST | `/api/groups` | `GroupIn` | `201 Group` |
| PUT | `/api/groups/:id` | `GroupIn` | `Group` |
| DELETE | `/api/groups/:id` | – | `204` |
| GET | `/api/groups/:id/report?kind=pl\|bs\|tb&from=&to=&basis=` | – | `GroupReport` |

A group can also be a Corporate Tax **Tax Group** (`tax_group`, set with `PUT /api/groups/:id/tax-group`
by an owner of every member; see [CORPORATE-TAX.md](CORPORATE-TAX.md#tax-groups)). Editing the group
keeps it, and a change of members must leave it valid (else 422 on `companies.<i>` / `tax_group.*`).

```ts
type GroupIn = { name: string; companies: string[]; year_end_month?: number }; // 2–20 companies
type Group = GroupIn & { id: string; year_end_month: number; tax_group: TaxGroup | null };
type Cells = { amounts: string[]; elimination: string; total: string }; // amounts per member column
type GroupReport = {
  group: Group; kind: 'pl' | 'bs' | 'tb'; basis: 'accrual' | 'cash';
  from: string | null; to: string; year_start: string;
  columns: { id: string; name: string }[];
  // pl: revenue, cost_of_sales, operating_expenses, other_income, tax (positive amounts)
  // bs: assets, liabilities, equity (equity ends with prior_years and current_year earnings)
  // tb: accounts (balances, debit positive)
  sections: { key: string; lines: ({ code: string; name: string } & Cells)[]; subtotal: Cells }[];
  // pl: gross_profit, profit_before_tax, net_profit; bs: total_assets, liabilities_and_equity; tb: balance
  totals: ({ key: string } & Cells)[];
  mismatches: { seller: number; buyer: number; sales: string; purchases: string; difference: string }[];
  no_trn: string[]; // member company ids without a TRN
};
```

Errors (422 `fields`):

- `companies: two_to_twenty`;
- `companies.<i>: accountant_required`, for a company the user is not a member of, or only a viewer;
- `year_end_month: out_of_range`.

The web app exports each report as CSV.

## Limits

- **TRN only.** Matching uses the TRN, not names or e-invoice identifiers. Members in one VAT group
  share a TRN, so their trade is attributed to the first other member with that TRN.
- **Full consolidation only.** There are no minority interests, equity method or ownership
  percentages: every member counts 100%.
- **Share capital and investments in subsidiaries are not eliminated.** If the parent records its
  investment as an asset, eliminate it with a journal in the parent.
