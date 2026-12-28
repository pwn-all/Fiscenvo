// Ledger API types (docs/LEDGER.md) and small helpers for the accounting pages.
import { bi, t } from '#lib/i18n/index.svelte.ts';
import type { CloseTask } from './types.ts';
import type { Key } from '#lib/i18n/index.svelte.ts';

export type Basis = 'accrual' | 'cash';
export type AccountType = 'asset' | 'liability' | 'equity' | 'income' | 'expense';
/** `role`: kept for a role of the backend's ROLE_ACCOUNTS (interest income or expense), on its code or the next free one.
 * `subtype`: where the statements show it (`SUBTYPES`; docs/LEDGER.md "Account sub-types"). */
export type Account = { code: string; name: string; type: AccountType; custom: boolean; role?: string; subtype?: string; balance?: string };

/** The sub-types an account of each type may have (the backend's `ledger::subtypes`). */
export const SUBTYPES: Record<AccountType, string[]> = {
	asset: ['current', 'cash', 'ppe', 'intangible', 'financial', 'non_current'],
	liability: ['current', 'non_current', 'borrowings', 'borrowings_non_current'],
	equity: ['share_capital', 'retained_earnings', 'other_equity'],
	income: ['operating', 'interest', 'dividends', 'fx'],
	expense: ['operating', 'salaries', 'depreciation', 'finance_cost', 'fx']
};

export type StatementKind = 'profit_and_loss' | 'balance_sheet' | 'trial_balance' | 'cash_flow' | 'changes_in_equity';
/** A column: a period (`from`–`to`; a balance at `to` without `from`) or `total`, `change`, `percent`, `debit`, `credit`, an equity component. */
export type StatementColumn = { key: string; from: string | null; to: string | null };
/** `key`: the account's code for an `account` row, else the label's key; `amounts` follow the columns. */
export type StatementRow = { kind: 'heading' | 'account' | 'line' | 'subtotal' | 'total'; key: string; name?: string; role?: string; flow?: 'receipts' | 'payments'; amounts: (string | null)[] };
/** `GET /ledger/reports/statement` (docs/LEDGER.md "Financial statements"). */
export type Statement = {
	kind: StatementKind;
	layout: string;
	basis: Basis;
	columns: StatementColumn[];
	rows: StatementRow[];
	income?: { accrual: string; cash: string };
};
export type LedgerSettings = {
	framework?: string;
	basis: Basis;
	accounts: Account[];
	cash_basis_limit: number;
	books_closed_until: string | null;
	adjusting_entries_only: boolean;
	/** The company's financial year today is in, and the days a budget may start on around it (docs/LEDGER.md). */
	financial_year: { start: string; end: string };
	budget_starts: string[];
};

/** A posted record reversed by an adjusting entry (docs/LEDGER.md "Corrections by adjusting entries"). */
export type Reversal = { at: string; by: string; replaced_by: string | null };

export type PostLine = { account: string; debit: string; credit: string };
export type Posting = { date: string; source: string; source_id: string | null; reference: string; memo: string; lines: PostLine[] };

export type JournalLine = { account: string; debit: string; credit: string; dims?: Record<string, string> };
export type Journal = {
	id: string;
	date: string;
	reference?: string;
	memo: string;
	lines: JournalLine[];
	reverses?: string;
	reversed: boolean;
	reversal_pending?: boolean;
	created_at: string;
	/** Not in the books while it waits for approval, or once rejected (docs/PURCHASING.md "Approvals"). */
	posted?: boolean;
	approval?: import('./purchasing.ts').ApprovalRequest | null;
	/** A recurring accrual's reversal on the 1st, made with it. */
	auto_reversal?: boolean;
};

export type TrialBalance = {
	as_of: string;
	basis: Basis;
	rows: { code: string; name: string; type: AccountType; debit: string; credit: string }[];
	total_debit: string;
	total_credit: string;
};

export type PlGroup = 'revenue' | 'other_income' | 'cost_of_sales' | 'operating_expenses' | 'tax';
export type ProfitAndLoss = {
	from: string;
	to: string;
	basis: Basis;
	lines: { code: string; name: string; group: PlGroup; amount: string }[];
	revenue: string;
	cost_of_sales: string;
	gross_profit: string;
	operating_expenses: string;
	other_income: string;
	profit_before_tax: string;
	corporate_tax: string;
	net_profit: string;
	income_accrual_basis: string;
	income_cash_basis: string;
	disposal_proceeds: string;
	tax: { by_deductibility: Record<string, string>; private_use: string; connected_persons: string };
};

export type BsLine = { code: string; name: string; amount: string };
export type BalanceSheet = {
	as_of: string;
	basis: Basis;
	year_start: string;
	assets: BsLine[];
	liabilities: BsLine[];
	equity: BsLine[];
	prior_years_earnings: string;
	current_year_earnings: string;
	total_assets: string;
	total_liabilities: string;
	total_equity: string;
};

export type GeneralLedger = {
	account: Account;
	from: string;
	to: string;
	opening: string;
	closing: string;
	/** `fcy`: the amount in the document's currency when not AED (docs/FX-RATES.md). */
	lines: { date: string; source: string; source_id: string | null; reference: string; memo: string; debit: string; credit: string; balance: string; fcy?: { currency: string; amount: string } }[];
};

/** Exchange differences of a period per currency (`GET /ledger/reports/fx`); gains positive. */
export type FxReport = {
	from: string;
	to: string;
	total: string;
	currencies: {
		currency: string;
		realised: string;
		unrealised: string;
		total: string;
		items: { date: string; kind: 'payment' | 'refund' | 'credit_applied' | 'retention_release' | 'transfer' | 'claim' | 'receipt' | 'bill_payment' | 'revaluation' | 'reversal'; source_id: string; reference: string; amount: string; gain: string }[];
	}[];
};

export type AssetClass = { id: string; name: string; useful_life_months: number; method: string; rate: string | null; total_units: string | null; };
export type AssetChange = { date: string; amount: string; };
export type FixedAsset = {
	updated_at?: string;
	/** Tracking dimension values of its depreciation (B115). */
	dims?: Record<string, string>;
	class_id?: string;
	class?: AssetClass;
	method: string;
	rate?: string;
	total_units?: string;
	tag?: string;
	location?: string;
	custodian?: string;
	in_use_from?: string;
	impairments: AssetChange[];
	production: AssetChange[];
	partial_disposals: AssetChange[];
	id: string;
	source: 'manual' | 'expense';
	name: string;
	acquired: string;
	cost: string;
	residual: string;
	useful_life_months: number;
	paid_from: string | null;
	disposed: string | null;
	proceeds: string;
	notes?: string | null;
	reversal?: Reversal;
	corrects?: string;
	capital_scheme?: CapitalScheme | null;
	/** Sold on an invoice (set by the server); `returned` when a credit note took the sale back. */
	sale?: { invoice_id: string; date: string; proceeds: string; credited: string; returned: string | null } | null;
	accumulated_depreciation: string;
	/** The cost still in the books: none once disposed of, less after a partial disposal. */
	cost_held: string;
	net_book_value: string;
	monthly_depreciation: string;
	schedule: { date: string; amount: string }[];
};

/** An asset under the capital assets scheme (docs/TAX-FILING.md "Capital assets scheme"). */
export type CapitalScheme = {
	building: boolean;
	first_use?: string | null;
	first_use_year?: boolean;
	input_tax?: string | null;
	initial_percent?: string | null;
	uses: { year: number; attribution: 'taxable' | 'exempt' | 'residual' }[];
	disposal?: 'taxable' | 'exempt' | 'non_business' | null;
	/** The day it went with a transfer of the business (Art. 58(13)). */
	transferred?: string | null;
	/** Received with a business: the year of the scheme its first tax year is. */
	continues?: number | null;
};

/** Account name in the current language: an account of the default chart by its role or code while it has the name it
 * came with; one the company named itself, also at such a code, by that name. */
export function accountName(a: { code: string; name: string; role?: string | null }): string {
	const keys = [`lg.role.${a.role ?? a.code}`, `lg.acct.${a.code}`] as Key[];
	const key = keys.find((k) => bi(k).en === a.name);
	return key ? t(key) : a.name;
}

/** RFC 4180 CSV with a BOM so spreadsheet apps open UTF-8 (Arabic) correctly. A text a spreadsheet would run as a
 * formula (a supplier chooses its own name) gets a leading `'`, as in the server's files; signed numbers stay numbers. */
export function toCsv(rows: (string | number | null | undefined)[][]): Blob {
	const cell = (v: string | number | null | undefined) => {
		let s = v == null ? '' : String(v);
		if (/^[=+\-@\t\r]/.test(s) && !/^[+-](\d+\.?\d*|\.\d+)(e[+-]?\d+)?$/i.test(s)) s = `'${s}`;
		return /[",\n\r]/.test(s) ? `"${s.replaceAll('"', '""')}"` : s;
	};
	return new Blob(['﻿' + rows.map((r) => r.map(cell).join(',')).join('\r\n')], { type: 'text/csv;charset=utf-8' });
}

/** A close checklist's own tasks as the server takes them: "—" in the picker is an empty string, nobody. */
export const closeTasks = (tasks: CloseTask[]) => tasks.map((x) => ({ ...x, title: x.title.trim(), assignee: x.assignee || null }));
