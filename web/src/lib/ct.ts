// Transfer pricing disclosure, Qualifying Free Zone Person revenue and Tax Groups
// (docs/CORPORATE-TAX.md; backend transfer_pricing.rs, qfzp.rs, tax_group.rs).

export const TP_TYPES = ['goods', 'services', 'intellectual_property', 'interest', 'assets', 'liabilities', 'other', 'dividends'] as const;
export type TpType = (typeof TP_TYPES)[number];
export const TP_BASES = ['family', 'ownership', 'control', 'permanent_establishment', 'partnership', 'trust', 'owner', 'director', 'related_to_owner_or_director'] as const;

export type Party = {
	id?: string;
	name: string;
	customer_id?: string | null;
	trn?: string | null;
	tin?: string | null;
	country: string;
	related_party: boolean;
	connected_person: boolean;
	basis: string;
};
export type TpSchedule = {
	rows: { party: string; type: TpType; income: string; expenditure: string; disclose: boolean }[];
	by_type: Record<string, string>;
	related_total: string;
	related_required: boolean;
	connected: { party: string; value: string; disclose: boolean }[];
	connected_required: boolean;
	total_threshold: string;
	type_threshold: string;
	connected_threshold: string;
};
export type TpTxn = {
	id: string | null;
	party: string;
	source: 'invoice' | 'credit_note' | 'expense' | 'manual';
	reference: string;
	date: string | null;
	type: TpType;
	income: boolean;
	amount: string;
	by: 'default' | 'document' | 'manual';
};
export type TpManual = { party: string; type: TpType; income: boolean; amount: string; description: string };

export const QFZP_CLASSES = ['qualifying', 'non_qualifying', 'excluded'] as const;
/** Conditions besides the de minimis a return answers for its Tax Period (CT Law Art. 18(1); MD 229/2025 Art. 5(1)). */
export const QFZP_CONDITIONS = ['substance', 'audited_accounts', 'no_election', 'transfer_pricing'] as const;
export type QfzpClass = (typeof QFZP_CLASSES)[number];
export const QFZP_RULE_KINDS = ['item', 'customer', 'item_type', 'account'] as const;
export type QfzpRule = { by: (typeof QFZP_RULE_KINDS)[number]; key: string; class: QfzpClass };
export type QfzpLine = { id: string | null; source: string; reference: string; customer: string | null; class: QfzpClass | null; by: string; amount: string };
export type QfzpResult = {
	qualifying: string;
	non_qualifying: string;
	excluded: string;
	unclassified: string;
	total_revenue: string;
	de_minimis_revenue: string;
	de_minimis_limit: string;
	de_minimis_met: boolean;
	taxable_income: string;
	non_qualifying_share: string;
	taxable_non_qualifying: string;
	allocation: 'revenue_share' | 'manual';
	tax: string | null;
	/** The status is lost: the first day of the Tax Period that failed, why, and the end of the fourth period after it. */
	status_lost_from?: string | null;
	status_lost_reason?: string | null;
	status_lost_until: string | null;
};
/** Documents behind the QFZP split and the transfer pricing schedule of one CT return. */
export type Classification = {
	period_start: string;
	period_end: string;
	status: string;
	qualifying_free_zone: boolean;
	revenue: QfzpLine[];
	related: TpTxn[];
	tp_manual: TpManual[];
};

export type TaxGroupDef = {
	parent: string;
	effective_from: string;
	effective_to?: string | null;
	ownership: Record<string, string>;
	pre_grouping_losses: Record<string, string>;
};
export type TaxGroupMember = {
	company: string;
	name: string;
	parent: boolean;
	ownership: string | null;
	revenue: string;
	accounting_income: string;
	add_backs: string;
	exempt_income: string;
	other_deductions: string;
	standalone_income: string;
	eliminated_income: string;
	eliminated_costs: string;
	contribution: string;
	pre_grouping_available: string;
	pre_grouping_used: string;
};
/** The Corporate Tax result (backend corporate_tax::Result) of a Tax Group. */
export type CtResult = {
	taxable_person: boolean;
	income_before_losses: string;
	sbr_eligible: boolean;
	losses_used: string;
	pre_grouping_used: string;
	loss_created: string;
	losses_after: { amount: string }[];
	taxable_income: string;
	zero_rate_band: string;
	tax: string;
	foreign_tax_credit: string;
	payable: string;
	warnings: string[];
};
export type TaxGroupReport = {
	group: { id: string; name: string; companies: string[]; year_end_month: number; tax_group?: TaxGroupDef | null };
	period: { start: string; end: string; due: string };
	periods: { start: string; end: string }[];
	members: TaxGroupMember[];
	result: CtResult;
	conditions: { company: string; code: string }[];
	mismatches: { seller: number; buyer: number; difference: string }[];
	no_trn: string[];
};
