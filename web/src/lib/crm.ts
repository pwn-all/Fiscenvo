// CRM, contracts and bank-justification shapes (see docs/CRM.md).
import { sumAmounts } from './calc.ts';
import { bi, t, type Key } from './i18n/index.svelte.ts';

export type StageKind = 'open' | 'won' | 'lost';
export type Stage = { id: string; name: string; probability: number; kind: StageKind };

type Named = Pick<Stage, 'id' | 'name'>;
/** The text of a stage every company starts with: a deal's (`crm`) or an applicant's (`rcr`). */
const startStage = (id: string, of: 'crm' | 'rcr') => `${of}.stage.${id}` as Key;
/** A stage's name in the reader's language until somebody renames it; a renamed one as it was typed. */
export const stageName = (s: Named, of: 'crm' | 'rcr' = 'crm') => (s.name === bi(startStage(s.id, of)).en ? t(startStage(s.id, of)) : s.name);
/** The stage of a deal, by `stageName`. */
export const dealStage = (d: Pick<Deal, 'stage' | 'stage_name'>) => stageName({ id: d.stage, name: d.stage_name });
/** The name to save for a stage edited by its `stageName`: one left as it was keeps following the reader's language. */
export function storedName(s: Named): string {
	const start = bi(startStage(s.id, 'crm')).en;
	return start && s.name.trim() === t(startStage(s.id, 'crm')) ? start : s.name;
}

export type CrmSettings = { stages: Stage[]; private_notes: boolean };

export type Deal = {
	id: string;
	title: string;
	customer_id: string | null;
	customer_name: string | null;
	value: string;
	currency: string;
	expected_close: string | null;
	owner_id: string | null;
	owner_name: string | null;
	stage: string;
	stage_name: string;
	stage_kind: StageKind;
	probability: number;
	probability_override: number | null;
	weighted_value: string;
	notes: string | null;
	quote_ids: string[];
	/** Its own invoices and those made from its quotes. */
	invoice_ids: string[];
	/** Sales orders made from its quotes. */
	order_ids: string[];
	closed_at: string | null;
	/** `by_name`: also of a member who has left; null when nobody is known. */
	history: { stage: string; at: string; by: string | null; by_name: string | null }[];
	created_at: string;
	updated_at: string;
	/** Custom fields (docs/CUSTOMIZATION.md). */
	custom_fields?: Record<string, unknown>;
};

export type Task = {
	updated_at?: string;
	id: string;
	title: string;
	notes: string | null;
	customer_id: string | null;
	deal_id: string | null;
	assignee_id: string | null;
	assignee_name: string | null;
	due_date: string | null;
	/** The exact moment of a timed task (then `due_date` is its UAE day). */
	due_at: string | null;
	done: boolean;
	overdue: boolean;
	created_at: string;
};

export type TimelineEvent = {
	delivery?: 'accepted' | 'held' | 'sent' | 'delivered' | 'read' | 'failed' | null;
	type: string;
	at: string;
	id: string;
	title?: string;
	text?: string;
	author?: string;
	author_id?: string;
	stage?: string;
	amount?: string | null;
	currency?: string | null;
	link?: string | null;
	payment_id?: string;
	/** A statement, reminder letter or WhatsApp send: whether it went out. */
	ok?: boolean;
};

export type ContractTerms = {
	title: string | null;
	parties: string | null;
	subject: string | null;
	value: string | null;
	currency: string | null;
	start_date: string | null;
	end_date: string | null;
	renewal: string | null;
	notice_days: number | null;
	/** The end and the notice date of the running term: a contract that renews by itself moves on by its own length. */
	term_end: string | null;
	notice_date: string | null;
};

export type Contract = ContractTerms & {
	updated_at?: string;
	id: string;
	title: string;
	filename: string;
	party: 'customer' | 'supplier';
	customer_id: string | null;
	customer_name: string | null;
	supplier_name: string | null;
	status: 'active' | 'expired' | 'terminated';
	state: 'active' | 'expired' | 'terminated';
	invoice_ids: string[];
	expense_ids: string[];
	suggestion: (ContractTerms & { confidence: string | null; notes: string | null }) | null;
	mime: string;
	size: number;
	uploaded_by: string;
	created_at: string;
};

export type Member = { user_id: string; name: string };

/** The members to choose from, with the one a record names although they have left. */
export function people(members: Member[], id: string | null | undefined, name: string | null | undefined): { value: string; label: string }[] {
	const list = members.map((m) => ({ value: m.user_id, label: m.name }));
	return id && !list.some((o) => o.value === id) ? [{ value: id, label: name ?? '—' }, ...list] : list;
}

export type Facts = {
	payment: {
		date: string | null;
		amount: string;
		currency: string;
		reference: string | null;
		payer: string | null;
		description: string | null;
		direction: 'in' | 'out' | 'credit' | 'cheque' | 'cheque_return' | 'reversal';
		recorded: boolean;
	};
	company: { legal_name: string | null; trn: string | null };
	customer: {
		id: string;
		name: string;
		legal_name: string | null;
		trn: string | null;
		licence: string | null;
		licence_authority: string | null;
		address: string;
	} | null;
	invoices: { id: string; customer_id: string | null; number: string | null; kind: string; issue_date: string; total: string; due: string; currency: string; status: string }[];
	contracts: { id: string; title: string; subject: string | null; start_date: string | null; end_date: string | null; filename: string }[];
	candidates: { id: string; title: string; start_date: string | null; end_date: string | null }[];
	missing: ('invoice' | 'contract')[];
	letter_en: string;
	letter_ar: string;
};

/** Reads a picked file as a data URL for the JSON upload endpoints. */
export function dataUrl(file: File): Promise<string> {
	return new Promise((resolve, reject) => {
		const r = new FileReader();
		r.onload = () => resolve(String(r.result));
		r.onerror = () => reject(r.error);
		r.readAsDataURL(file);
	});
}

/** The stage one step before/after, for keyboard moves on the board. */
export function neighbour(stages: Stage[], current: string, step: number): Stage | null {
	const i = stages.findIndex((s) => s.id === current);
	return i < 0 ? null : (stages[i + step] ?? null);
}

/** Exact sums of deal amounts, one per currency (deals are not converted). */
export function totals(deals: Deal[], key: 'value' | 'weighted_value'): { currency: string; amount: string }[] {
	const by = new Map<string, string[]>();
	for (const d of deals) by.set(d.currency, [...(by.get(d.currency) ?? []), d[key]]);
	return [...by].map(([currency, v]) => ({ currency, amount: sumAmounts(v) }));
}
