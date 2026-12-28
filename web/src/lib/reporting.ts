// Budgets (docs/BUDGETS.md) and group consolidation (docs/CONSOLIDATION.md) API types.
import type { Basis, PlGroup } from '#lib/ledger.ts';
import type { TaxGroupDef } from '#lib/ct.ts';

export type Budget = {
	/** A budget of one tracking dimension value (B115). */
	value_id?: string | null;
	id: string;
	name: string;
	/** First day of the financial year. */
	start: string;
	is_default: boolean;
	/** The one to show when none is chosen: the list of budgets names it. */
	current?: boolean;
	/** Account code → 12 monthly amounts, positive for income and for costs. */
	lines: Record<string, string[]>;
	income: string;
	costs: string;
	profit: string;
	updated_at: string;
};

export type Variance = {
	budget: string;
	actual: string;
	variance: string;
	variance_pct: string | null;
	adverse: boolean;
};
export type BudgetView = 'month' | 'quarter' | 'ytd' | 'year';
export type BudgetTotalKey = 'revenue' | 'cost_of_sales' | 'gross_profit' | 'operating_expenses' | 'other_income' | 'profit_before_tax' | 'tax' | 'net_profit';
export type BudgetReport = {
	budget: { id: string; name: string; start: string; is_default: boolean };
	basis: Basis;
	view: BudgetView;
	month: number;
	from: string;
	to: string;
	lines: ({ code: string; name: string; role?: string; group: PlGroup } & Variance)[];
	totals: Record<BudgetTotalKey, Variance>;
	monthly: { month: string; revenue: Variance; net_profit: Variance }[];
};

export type Group = {
	id: string;
	name: string;
	companies: string[];
	year_end_month: number;
	/** First day of the group's financial year today is in. */
	year_start: string;
	tax_group?: TaxGroupDef | null;
	/** Subsidiary → the first day outside the Tax Group proposed for taking it out, from the group's Tax Periods. */
	left_on?: Record<string, string>;
	/** The version stored: sent back with a change (`409 group_changed` once the group changed). */
	revision: string;
};
export type Cells = { amounts: string[]; elimination: string; total: string };
export type GroupSectionKey = PlGroup | 'assets' | 'liabilities' | 'equity' | 'accounts';
export type GroupReport = {
	group: Group;
	kind: 'pl' | 'bs' | 'tb';
	basis: Basis;
	from: string | null;
	to: string;
	year_start: string;
	columns: { id: string; name: string }[];
	sections: {
		key: GroupSectionKey;
		lines: ({ code: string; name: string } & Cells)[];
		subtotal: Cells;
	}[];
	totals: ({
		key: 'gross_profit' | 'profit_before_tax' | 'net_profit' | 'total_assets' | 'liabilities_and_equity' | 'balance';
	} & Cells)[];
	mismatches: {
		seller: number;
		buyer: number;
		sales: string;
		purchases: string;
		difference: string;
	}[];
	no_trn: string[];
};
