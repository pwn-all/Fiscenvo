// Marketplace settlement API types (backend/src/marketplaces.rs) and the mapping kept per marketplace.
import { SETTLEMENT_PRESETS, settlementMapping, type DateFormat, type Marketplace, type RowKind, type SettlementKind, type SettlementMapping, type SettlementPayout, type SettlementRow } from './importers.ts';

export const MARKETPLACES: Marketplace[] = ['noon', 'amazon', 'other'];
export const MARKETPLACE_NAME: Record<Marketplace, string> = { noon: 'noon', amazon: 'Amazon.ae', other: '' };

export type SettlementDoc = {
	kind: 'invoice' | 'credit_note' | 'expense' | 'expense_credit';
	date: string;
	month?: string | null;
	emirate?: string | null;
	amount: string;
	vat: string;
	total: string;
	id?: string | null;
	number?: string | null;
	done: boolean;
	original?: string | null;
	/** The fee invoice was recorded before: this settlement paid it. */
	recorded?: boolean;
};
export type Payout = SettlementPayout & { id?: string; bank_line?: { id: string; date: string } | null };
type Sums = {
	marketplace: Marketplace;
	reference?: string | null;
	start: string;
	end: string;
	orders_mode: boolean;
	rows: number;
	orders: number;
	sales: string;
	refunds: string;
	fees: string;
	fee_vat: string;
	other: string;
	recoverable: boolean;
	supplier_name: string;
	unbooked: string;
	left: string;
	payouts: Payout[];
	documents: SettlementDoc[];
};
export type Settlement = Sums & { id: string; status: 'importing' | 'booked'; created_at: string; fee_invoice?: string | null; payments: number };
/** `date`: refunds of that day without an order number (`order` is then the day). */
export type RefundedOrder = { order: string; date?: string; amount: string };
type Brief = { id: string; reference?: string | null; start: string; end: string; status: string };
export type SettlementPlan = Sums & {
	supplier_trn?: string | null;
	payments: { order: string; amount: string; invoice?: string | null }[];
	warnings: string[];
	/** The purchase recorded under the fee invoice's number already, and whether this settlement can pay it. */
	fee_document?: { id: string; date: string; number?: string | null; open: string; pays: boolean } | null;
	/** Per refunded order, what came back, while sales billed without VAT before the registration can still be refunded: the
	 * import asks which of them were sold then. */
	refunds_to_date: RefundedOrder[];
	duplicate: Brief | null;
	overlaps: Brief[];
};
export type SavedMapping = {
	preset: string;
	date: string[];
	order?: string;
	emirate?: string;
	reference?: string;
	currency?: string;
	payout?: string;
	payout_date?: string;
	type: string[];
	amounts: { column: string; kind: SettlementKind | 'type' }[];
	kinds: Record<string, RowKind>;
	fees_positive: boolean;
	date_format: DateFormat | '';
};
export type Profile = { supplier_name?: string | null; supplier_trn?: string | null; orders_invoiced: boolean; mapping?: SavedMapping | null };
export type Overview = { settlements: Settlement[]; profiles: Record<Marketplace, Profile>; amazon_plugin: boolean };
/** Evidence and approval belong to one file. Only the mapping and supplier profile are reusable. */
export function settlementForm() {
	return { feeInvoice: '', feeExpense: '', overlapOk: false, otherDocument: false, sold: {} as Record<string, 'before' | 'after' | ''> };
}

/** The refunded orders said to be sold before the VAT registration; undefined while one of them has no answer. */
export const soldBefore = (refunds: RefundedOrder[], sold: Record<string, string>): string[] | undefined =>
	refunds.length && refunds.every((r) => sold[r.order]) ? refunds.filter((r) => sold[r.order] === 'before').map((r) => r.order) : undefined;

export type ImportBody = {
	marketplace: Marketplace;
	reference?: string;
	rows: SettlementRow[];
	payouts: SettlementPayout[];
	fee_invoice?: string;
	fee_expense_id?: string;
	supplier_name?: string;
	supplier_trn?: string;
	orders_invoiced: boolean;
	overlap_ok?: boolean;
	/** The fee invoice's number is recorded on another document: book this one too. */
	allow_duplicate?: boolean;
	/** The refunded orders sold before the VAT registration (`soldBefore`). */
	before_registration?: string[];
	mapping?: SavedMapping;
};

/** Report formats offered for a marketplace (the empty preset: columns chosen by hand). */
export const presetsFor = (m: Marketplace) => [...Object.entries(SETTLEMENT_PRESETS).filter(([, p]) => p.marketplace === m).map(([k]) => k), ''];

/** A mapping by column names, so the next report of the same layout maps itself. */
export function saveMapping(m: SettlementMapping, headers: string[], preset: string): SavedMapping {
	const name = (i: number) => (i >= 0 ? headers[i] : undefined);
	return {
		preset,
		date: m.date.map((i) => headers[i]!),
		order: name(m.order),
		emirate: name(m.emirate),
		reference: name(m.reference),
		currency: name(m.currency),
		payout: name(m.payout),
		payout_date: name(m.payout_date),
		type: m.type.map((i) => headers[i]!),
		amounts: m.amounts.map((a) => ({ column: headers[a.col]!, kind: a.kind })),
		kinds: m.kinds,
		fees_positive: m.fees_positive,
		date_format: m.date_format
	};
}

/** A saved mapping applied to a file: only when every column it names is there; otherwise `null`. */
export function restoreMapping(s: SavedMapping, headers: string[]): SettlementMapping | null {
	const at = (h?: string) => (h === undefined ? -1 : headers.indexOf(h));
	const named = [...s.date, ...s.type, ...s.amounts.map((a) => a.column), s.order, s.emirate, s.reference, s.currency, s.payout, s.payout_date];
	if (named.some((h) => h !== undefined && !headers.includes(h))) return null;
	return {
		...settlementMapping(headers, ''),
		date: s.date.map(at),
		order: at(s.order),
		emirate: at(s.emirate),
		reference: at(s.reference),
		currency: at(s.currency),
		payout: at(s.payout),
		payout_date: at(s.payout_date),
		type: s.type.map(at),
		amounts: s.amounts.map((a) => ({ col: at(a.column), kind: a.kind })),
		kinds: s.kinds ?? {},
		fees_positive: !!s.fees_positive,
		date_format: s.date_format === 'YMD' ? '' : s.date_format // no answer for a file that writes the day or the month first
	};
}
