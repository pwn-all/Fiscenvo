// Transfer pricing disclosure, Qualifying Free Zone Person revenue and Tax Groups
// (docs/CORPORATE-TAX.md; backend transfer_pricing.rs, qfzp.rs, tax_group.rs).
import { sumAmounts } from './calc.ts';
import { addDays } from './dates.ts';

/** Hide the old period before starting a read. Only the last request may
 * display data or an error, even if the user switches back to the same year. */
export function periodLoader<T>(display: (value: T | null) => void, failed: (error: unknown) => void) {
	let generation = 0;
	return async (read: (() => Promise<T>) | null) => {
		const current = ++generation;
		display(null);
		if (!read) return;
		try {
			const data = await read();
			if (generation === current) display(data);
		} catch (error) {
			if (generation === current) failed(error);
		}
	};
}

/** Use the return's signed lines. A saved register total may also include the UAE dividends on line 8. */
export function ctExemptionAdjustment(summary: { key: string; amount: string | null }[] | undefined, key: 'uae_dividends' | 'participations', exempt?: string) {
	const line = summary?.find((row) => row.key === key)?.amount;
	const amount = line ?? (exempt?.startsWith('-') ? exempt.slice(1) : '-' + (exempt || '0'));
	return sumAmounts([amount]);
}

/** An empty allocation uses the revenue share, and an empty part about purchases is asked for. Only a typed zero answers. */
export function ctAdjustmentEntries(values: Record<string, string | undefined>) {
	return Object.entries(values).filter(([k, v]) => k !== 'foreign_tax_credit' && ((!k.startsWith('qfzp_') && k !== 'connected_excess_purchases') || v?.trim()));
}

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
	/** Its Related Parties among the tagged ones: a Connected Person is tested together with them (CTGTXR1 §16.2). */
	related_parties?: string[];
	/** Local file (MD 97/2023 Art. 2(2)-(3)): exempt, under Small Business Relief, taxed at another rate; dealing as if independent. */
	exempt?: boolean;
	sbr?: boolean;
	other_rate?: boolean;
	independent?: boolean;
	same_rate_uae_pe?: boolean;
};
/** Transfer pricing methods (CT Law Art. 34(3)-(4); return field 16.1.6). */
export const TP_METHODS = ['cup', 'resale_price', 'cost_plus', 'tnmm', 'profit_split', 'other'] as const;
/** What a return records of a schedule row: method, arm's length (or Market) value and evidence. */
export type TpValue = {
	method?: string | null;
	method_other?: string | null;
	market_income?: string | null;
	market_expenditure?: string | null;
	evidence?: string | null;
	downward_approved?: boolean;
	/** The seller of an asset bought below market value has taxed the difference (MD 134/2023 Art. 3(1)(b)). */
	seller_taxed?: boolean;
};
export type TpSchedule = {
	parties?: Party[];
	rows: { party: string; type: TpType; income: string; expenditure: string; disclose: boolean; recorded?: TpValue | null; upward?: string; downward?: string; unconfirmed?: string }[];
	by_type: Record<string, string>;
	related_total: string;
	related_required: boolean;
	connected: { party: string; type?: string; value: string; disclose: boolean; related?: string; own_payment?: string; recorded?: TpValue | null; upward?: string }[];
	connected_required: boolean;
	total_threshold: string;
	type_threshold: string;
	connected_threshold: string;
	related_total_market?: string | null;
	upward?: string;
	downward?: string;
	downward_pending?: string;
	/** What this return's taxable income holds of them; absent on returns that held the whole difference at once. */
	applied?: { upward: string; downward: string };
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

export const QFZP_CLASSES = ['qualifying', 'non_qualifying', 'excluded', 'qualifying_ip'] as const;
/** Conditions besides the de minimis a return answers for its Tax Period, as confirmations 12.1.33-12.1.38 ask them
 * (CT Law Art. 18(1); MD 229/2025 Art. 5(1); CD 100/2023 Art. 8). Older returns hold `substance` for the first three. */
export const QFZP_CONDITIONS = ['adequate_assets', 'adequate_employees', 'adequate_opex', 'audited_accounts', 'no_election', 'transfer_pricing', 'tp_documentation'] as const;
/** Qualifying Activities, MD 229/2025 Art. 2(1)(a)-(n) (return field 12.1.18). */
export const QFZP_ACTIVITIES = [
	'manufacturing',
	'processing',
	'commodities_trading',
	'holding_shares',
	'ships',
	'reinsurance',
	'fund_management',
	'wealth_management',
	'headquarter_services',
	'treasury_financing',
	'aircraft_financing',
	'distribution',
	'logistics',
	'ancillary'
] as const;
/** A Qualifying IP asset of the period (return schedule 12.2) and its Qualifying Income by the nexus fraction. */
export type IpAsset = { name: string; overall_income: string; qualifying_expenditure: string; overall_expenditure: string; records_kept: boolean };
export type IpResult = { name: string; overall_income: string; uplift: string; qualifying_income: string; excess: string };
/** The Free Zone schedule of the return besides the de minimis (CTGTXR1 §12.1.11-12.1.39). */
export type QfzpSchedule = {
	non_qualifying_other: string;
	non_qualifying_not_beneficial: string;
	fzp_revenue: string;
	non_fzp_qualifying: string;
	activities: string[];
	qualifying_ip: string;
	all_in_free_zone: boolean | null;
	fte: string;
	fte_free_zone: string;
	opex: string;
	capex: string;
	costs_by: 'revenue_share' | 'manual';
	outsourcing: { name: string; address: string | null; ct_trn: string | null; spend: string; fte: string | null; supervised: boolean }[];
	confirmations: Record<string, boolean | null>;
	emirates: { emirate: string; ebitda: string; salaries: string | null }[];
	aup_due: string | null;
};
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
	qualifying_income?: string;
	non_qualifying_share: string;
	taxable_non_qualifying: string;
	allocation: 'revenue_share' | 'manual';
	tax: string | null;
	/** The status is lost: the first day of the Tax Period that failed, why, and the end of the fourth period after it. */
	status_lost_from?: string | null;
	status_lost_reason?: string | null;
	status_lost_until: string | null;
	ip_revenue?: string;
	ip_qualifying?: string;
	ip_assets?: IpResult[];
};
/** Documents behind the QFZP split and the transfer pricing schedule of one CT return. */
export type Classification = {
	updated_at?: string | null;
	period_start: string;
	period_end: string;
	status: string;
	qualifying_free_zone: boolean;
	revenue: QfzpLine[];
	related: TpTxn[];
	tp_ambiguous?: string[];
	tp_manual: TpManual[];
	tp_values: Record<string, TpValue>;
};

type CtVersion = Pick<Classification, 'period_start' | 'updated_at' | 'status'>;

/** Two parallel reads can straddle another member's save. */
export function sameCtVersion(a: CtVersion, b: CtVersion) {
	// A return names its version by `revision`, not by a time: only two times are compared.
	const timed = a.updated_at !== undefined && b.updated_at !== undefined;
	return a.period_start === b.period_start && a.status === b.status && (!timed || a.updated_at === b.updated_at);
}

/** A manual transaction list replaces the whole list for this version of one return. */
export function classificationVersion(docs: CtVersion | null, start: string) {
	if (!docs || docs.period_start !== start || !['open', 'in_review'].includes(docs.status)) return null;
	return { period_start: docs.period_start, updated_at: docs.updated_at ?? null };
}

/** A holding in another juridical person (CT Law Art. 23, MD 116/2023 and MD 302/2024) and income from it in one return. */
export type Participation = {
	id?: string;
	name: string;
	country: string;
	percent: string;
	issuer_ref?: string;
	acquisition_cost?: string | null;
	acquired_on: string;
	exchange_on?: string;
	intends_12_months: boolean;
	tax_rate?: string | null;
	qfzp_or_exempt: boolean;
	rights_5: boolean;
	asset_test: boolean;
	related_party?: boolean | null;
	disposed_on?: string | null;
};
export const PARTICIPATION_KINDS = ['dividend', 'disposal', 'fx', 'impairment'] as const;
export type ParticipationIncome = { participation: string; kind: string; date: string; amount: string; issuer_deduction?: string | null; description?: string | null };
export type ForeignSource = { country: string; income?: string | null; tax_paid: string; evidence?: string | null };
/** A Tax Loss moved between two companies of the user's group (CT Law Art. 38), as each return holds it. */
export type LossTransfer = { direction: 'in' | 'out'; company: string; name: string; trn?: string | null; amount: string; ownership: string; owner?: string; held_since?: string };
/** Schedule 19 of the return: the General Interest Deduction Limitation Rule (Art. 30; MD 126/2023). */
export type InterestCap = {
	expense: string;
	income: string;
	brought_forward: string;
	net: string;
	ebitda: string;
	limit: string;
	applies: boolean;
	deductible: string;
	disallowed: string;
	brought_forward_used: string;
	expired: string;
	carried_forward: string;
	adjustment: string;
};

export type TaxGroupDef = {
	parent: string;
	effective_from: string;
	effective_to?: string | null;
	ownership: Record<string, string>;
	pre_grouping_losses: Record<string, string>;
	realisation?: { option: string; from: string; accounts: string[]; approved_ref?: string } | null;
	joined_on?: Record<string, string>;
	/** Companies that left and stay in one Qualifying Group with it: the gains on assets moved with them stay out. */
	relief_kept?: string[] | null;
	/** The group returns marked filed (read only): the group keeps covering them and is not removed while they are. */
	filed?: { start: string; end: string; lines?: { company?: string }[] }[];
};
/** The first day outside the Tax Group proposed for a `company` taken out of it: the day after the last year that ended,
 * filed or not, else after its last group return filed (its first day in the group without one). The server checks it. */
export function firstDayOutside(tg: TaxGroupDef, company: string, today: string): string {
	const last = (tg.filed ?? []).filter((f) => f.lines?.some((l) => l.company === company)).map((f) => f.end).sort().at(-1);
	const after = (end: string) => addDays(end, 1);
	let day = last ? after(last) : (tg.joined_on?.[company] ?? tg.effective_from);
	for (let next = nextYear(day); next <= today; next = nextYear(day)) day = next;
	const end = tg.effective_to ? after(tg.effective_to) : day;
	return day > end ? end : day;
}
const nextYear = (ymd: string) => `${Number(ymd.slice(0, 4)) + 1}${ymd.slice(4)}`;
/** What to declare as a joining company's pre-grouping losses (`GET /api/groups/:id/tax-group/pre-grouping`). */
export type PreGroupingHint = {
	/** It was in the group before: a figure is required, 0 too. */
	admitted_again: boolean;
	/** The latest figure the app has, and where it is from. */
	amount: string | null;
	source: 'own_return' | 'group_return' | null;
	period_start: string | null;
	period_end: string | null;
	/** Last day of a Tax Group that ended right before joining while this company still had unused pre-grouping losses. */
	ceased_pre_grouping?: string | null;
};
export type TaxGroupMember = {
	company: string;
	/** Null for a member that has left the group since (a filed return keeps its line). */
	name: string | null;
	parent: boolean;
	ownership: string | null;
	revenue: string;
	accounting_income: string;
	add_backs: string;
	exempt_income: string;
	other_deductions: string;
	/** In its first period in the group: what its own returns on the cash basis had not taxed yet. */
	basis_change?: string;
	standalone_income: string;
	attributable_income?: string;
	interest_excluded?: boolean;
	net_interest?: string;
	eliminated_income: string;
	eliminated_costs: string;
	contribution: string;
	pre_grouping_continuity?: boolean;
	pre_grouping_available: string;
	pre_grouping_used: string;
	/** Transfers with a company that left the group with this period: those not kept out are in `contribution`. */
	transfers?: GroupTransfer[];
	/** The Parent's: what transfers with a company that left had left out is not known. */
	transfers_unknown?: boolean;
};
/** What the elimination of a transfer between two members had left out of the group's income (backend `Transfer`). */
export type GroupTransfer = {
	seller: string;
	buyer: string;
	seller_name: string;
	buyer_name: string;
	kind: 'goods' | 'asset';
	number: string;
	date: string;
	amount: string;
	/** Why it stays out: "two_years" or "relief". */
	kept_out?: string;
};
/** The companies other than the Parent whose answer decides whether the assets of `transfers` keep the relief
 * (Art. 26): those no longer among the `members`, or, when the group ended, every one but the Parent. */
export function reliefCompanies(transfers: GroupTransfer[], members: string[], parent: string, ended: boolean): { id: string; name: string }[] {
	const out = new Map<string, string>();
	for (const x of transfers) {
		if (x.kind !== 'asset' || x.kept_out === 'two_years') continue;
		for (const [id, name] of [[x.seller, x.seller_name], [x.buyer, x.buyer_name]] as const) {
			if (id !== parent && (ended || !members.includes(id))) out.set(id, name);
		}
	}
	return [...out].map(([id, name]) => ({ id, name }));
}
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
	/** The members' R&D Tax Credits used against the group's tax (left out when none). */
	rd_tax_credit?: string;
	payable: string;
	warnings: string[];
};
/** A member's row of the group computation as the server works it out (tax_group.rs `compute`): what the group
 * removes (intercompany costs less income) and its adjustments, the rest of its contribution (add-backs kept, exempt
 * income, deductions, participations, the realisation basis, downward transfer pricing), so the row adds up. */
export function memberRow(m: Pick<TaxGroupMember, 'accounting_income' | 'eliminated_income' | 'eliminated_costs' | 'contribution'>): { removed: string; adjustments: string } {
	const neg = (x: string) => {
		const s = x.trim();
		return s.startsWith('-') ? s.slice(1) : `-${s}`;
	};
	const removed = sumAmounts([m.eliminated_costs, neg(m.eliminated_income)]);
	return { removed, adjustments: sumAmounts([m.contribution, neg(m.accounting_income), neg(removed)]) };
}
export type TaxGroupReport = {
	group: { id: string; name: string; companies: string[]; year_end_month: number; tax_group?: TaxGroupDef | null };
	period: { start: string; end: string; due: string };
	/** The group's version with this period's figures: marking it filed sends it back (`409 group_changed`). */
	revision: string;
	periods: { start: string; end: string; filed?: boolean }[];
	/** The period's group return was marked filed: its figures as computed then. */
	filed?: { filed_on: string; reference?: string | null } | null;
	members: TaxGroupMember[];
	result: CtResult;
	conditions: { company: string; code: string }[];
	mismatches: { seller: number; buyer: number; difference: string }[];
	no_trn: string[];
	/** The aggregated accounting schedule and the tax summary as EmaraTax shows them (FTA Decision 7/2025). */
	schedule?: import('./types.ts').CtSchedule;
	tax_summary?: import('./types.ts').CtSummaryLine[];
	audit?: { required: boolean; audited: boolean | null };
	/** A filed return's voluntary disclosures, oldest first. */
	disclosures?: GroupDisclosureView[];
	/** Filed returns before an open one whose losses no longer add up after a disclosure (each needs its own). */
	losses_changed?: string[];
	/** Members whose own disclosure changed the losses they brought into the group, against what is declared. */
	pre_grouping_changed?: { company: string; declared: string; corrected: string }[];
	/** Members' loans settled in the period that trued up interest of earlier Tax Periods (docs/FACILITIES.md). */
	interest_trued_up?: (import('./types.ts').TrueUp & { company: string })[];
	/** Members whose first group return, filed, brought in other pre-grouping losses than are declared now. */
	pre_grouping_filed?: { company: string; period_start: string; filed: string; declared: string }[];
	/** Transfers due in this filed return since the group ended with it. */
	transfers_due?: GroupTransfer[];
	/** Members whose books no longer give their contribution to this filed return, with the difference. */
	books_changed?: { company: string; amount: string }[];
	/** Members' holdings that fell below the minimum interest within a year (Art. 23(10)). */
	participation_clawbacks?: { company: string; holding: string }[];
	/** Members' holdings with an impairment or exchange difference the realisation basis may leave out too (Art. 20(3)). */
	participation_unrealised?: { company: string; holding: string }[];
};

/** A group return's figures before or after a voluntary disclosure (backend `disclosures::shown`). */
export type DisclosedCt = {
	taxable_income: string;
	income_before_losses: string;
	losses: { available: string; used: string; created: string; forfeited: string; carried_forward: string };
	tax_due: string;
	payable: string;
	ct_result: CtResult;
};

/** A voluntary disclosure of a filed group return, worked out or as submitted (backend tax_group.rs `disclosure_json`). */
export type GroupDisclosureView = {
	assessment_required: boolean;
	rows: { company: string; amount: string; note: string }[];
	reason: string;
	aware_on: string;
	submitted_on?: string | null;
	/** A preview's: sent back when recording, refused (`409 group_changed`) once the group or the disclosure works out otherwise. */
	revision?: string;
	reference?: string | null;
	deadline: string | null;
	payment_due?: string | null;
	before: DisclosedCt;
	after: DisclosedCt;
	difference: string;
	route: 'required' | 'optional' | 'next_return' | 'time_barred';
	/** Later filed group returns that used R&D credit this disclosure takes away, each needing its own. */
	rd_overused?: { period_start: string; amount: string }[];
	penalty: { months: number; rate: string; rule: '2026' | '2021'; audit: boolean; amount: string };
};

// R&D Tax Credit (Cabinet Decision 215/2025, Ministerial Decision 24/2026; backend corporate_tax.rs `rd_credit`).
export const RD_CATEGORIES = ['staff_costs', 'consumables', 'subcontracting', 'cost_contribution'] as const;
export type RdCategory = (typeof RD_CATEGORIES)[number];
/** One project's qualifying spend in the return's claim (AED, staff costs before the 30% uplift). */
export type RdSpend = { project_id: string; arrangement_ref?: string; arrangement_staff?: string } & Partial<Record<RdCategory, string>>;
/** The claim: average R&D Staff, the projects, and a Qualifying Free Zone Person's 9% (or Top-up Tax) confirmation. */
export type RdClaim = { staff: string; projects: RdSpend[]; qfzp_taxed?: boolean; accepted_late?: boolean };
/** The schedule, with the pre-approved projects and what the books hold for each in the period. */
export type RdFigures = {
	lines: (RdSpend & { spend_total: string; uplift: string; meets_minimum: boolean })[];
	expenditure: string;
	staff: string;
	tiers: { portion: string; rate: string; credit: string }[];
	credit: string;
	blockers: string[];
	brought_forward: string;
	forfeited: string;
	used: string;
	carried_forward: string;
	clawback: string;
	projects: {
		id: string;
		name: string;
		code?: string | null;
		rd: { council_ref: string; approved_on: string };
		books: { staff_costs: string; consumables: string; subcontracting: string; other: string };
	}[];
};

/** The claim the return edits: one line per pre-approved project (`rd.projects`), with the saved amounts in it. */
export function rdInputs(saved: RdClaim | null | undefined, rd: RdFigures | undefined): RdClaim | null {
	if (!rd) return saved ?? null;
	const line = (id: string) => saved?.projects.find((x) => x.project_id === id);
	return {
		staff: saved?.staff ?? '',
		qfzp_taxed: !!saved?.qfzp_taxed,
		accepted_late: !!saved?.accepted_late,
		// A category the claim left at 0 shows blank.
		projects: rd.projects.map((p) => ({ ...line(p.id), project_id: p.id, ...Object.fromEntries(RD_CATEGORIES.map((k) => [k, Number(line(p.id)?.[k]) ? line(p.id)![k] : ''])) }))
	};
}

/** What a save sends: every line, a blank amount as 0 (the server keeps lines with an amount); none when all blank. */
export function rdBody(c: RdClaim | null | undefined, dec: (v: string) => string): RdClaim | null {
	if (!c || !(c.staff?.trim() || c.projects.some((p) => RD_CATEGORIES.some((k) => p[k]?.trim())))) return null;
	const amount = (v?: string) => dec(v?.trim() || '0');
	return {
		staff: amount(c.staff),
		qfzp_taxed: !!c.qfzp_taxed,
		accepted_late: !!c.accepted_late,
		projects: c.projects.map((p) => ({
			project_id: p.project_id,
			...Object.fromEntries(RD_CATEGORIES.map((k) => [k, amount(p[k])])),
			...(Number(amount(p.cost_contribution)) && (p.arrangement_ref?.trim() || p.arrangement_staff?.trim())
				? { arrangement_ref: p.arrangement_ref?.trim(), arrangement_staff: p.arrangement_staff?.trim() ? amount(p.arrangement_staff) : undefined }
				: {})
		}))
	};
}

/** Field errors before a save, keyed as the server's (`ct.rd.staff`, `ct.rd.projects.<i>.<category>`). */
export function rdErrors(c: RdClaim | null | undefined, ok: (v: string) => boolean): Record<string, string> {
	const out: Record<string, string> = {};
	if (!c) return out;
	if (c.staff?.trim() && !ok(c.staff)) out['ct.rd.staff'] = 'invalid_decimal';
	c.projects.forEach((p, i) => [...RD_CATEGORIES, 'arrangement_staff' as const].forEach((k) => p[k]?.trim() && !ok(p[k]!) && (out[`ct.rd.projects.${i}.${k}`] = 'invalid_decimal')));
	return out;
}

/** What a loan's true-ups ask of the returns concerned, as i18n keys (docs/FACILITIES.md "Loans"): the rule for an earlier
 * return submitted to the FTA (Art. 10(1) of the Executive Regulation of the Tax Procedures Law) and for one not
 * submitted yet, whatever the app records of it; where a share of the company's own earlier Tax Period is added back,
 * which while the settlement period is a Tax Group's (`group`) is no return of that period; who corrects a Tax Group
 * period's share; the settlement period's return when already approved or filed here; the interest limitation. As
 * `facilities::advice` on the server. */
export function trueUpNotes(list: Pick<import('./types.ts').TrueUp, 'status' | 'group' | 'periods'>[]) {
	const shares = list.flatMap((x) => x.periods);
	const own = list.map((x) => x.status);
	const ownShare = (x: (typeof list)[number]) => x.periods.some((p) => !p.group);
	return [
		shares.length > 0 && 'ctx.trued_earlier',
		list.some((x) => !x.group && ownShare(x)) && 'ctx.trued_own',
		list.some((x) => x.group && ownShare(x)) && 'ctx.trued_own_in_group',
		shares.some((p) => p.group) && 'ctx.trued_group',
		own.includes('filed') ? 'ctx.trued_closed' : own.some((s) => s === 'approved' || s === 'submitted') && 'ctx.trued_approved',
		list.length > 0 && 'ctx.trued_interest'
	].filter((k) => k !== false) as ('ctx.trued_earlier' | 'ctx.trued_own' | 'ctx.trued_own_in_group' | 'ctx.trued_group' | 'ctx.trued_closed' | 'ctx.trued_approved' | 'ctx.trued_interest')[];
}

/** A true-up share's label, as an i18n key: whether the return covering its period, a Tax Group's or the company's own,
 * is marked filed here. Information only: a return may have been submitted outside the app. */
export const trueUpShare = (p: { status: string; group?: boolean }) =>
	`ctx.trued_${p.group ? 'group_' : ''}${p.status === 'filed' ? 'marked' : 'unmarked'}` as const;
