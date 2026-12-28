import { sumAmounts } from './calc.ts';

/** What the drawee has paid of a cheque collected in parts, every collection added up; nothing for any other, nor once it
 * bounced. */
export const collected = (c: Pick<Cheque, 'status' | 'paid' | 'prior'>) => (c.paid && c.status !== 'bounced' ? sumAmounts([...(c.prior ?? []).map((p) => p.clearing?.amount), c.paid]) : null);

export function chequeTotals(items: Pick<Cheque, 'status' | 'amount' | 'paid' | 'prior' | 'currency'>[]) {
	const groups = new Map<string, string[]>();
	for (const c of items) {
		if (!groups.has(c.currency)) groups.set(c.currency, []);
		groups.get(c.currency)!.push(collected(c) ?? c.amount);
	}
	return [...groups].map(([currency, values]) => ({ currency, amount: sumAmounts(values) }));
}

// Types of the cheque register (/api/companies/:cid/cheques, docs/BANK.md "Cheques") and cheque books
// (/bank/cheque-books, "Printing cheques").
export type ChequeStatus =
	| 'held'
	| 'in_hand'
	| 'deposited'
	| 'cleared'
	| 'bounced'
	| 'partly_paid'
	| 'returned'
	| 'replaced'
	| 'issued'
	| 'cancelled';
export type ChequeLink = { kind: 'invoice' | 'expense'; id: string; amount: string; label: string };
export type ChequeEvent = { status: string; date: string; at: string; by: string; reason?: string; amount?: string };
export type Cheque = {
	updated_at?: string;
	id: string;
	direction: 'in' | 'out';
	status: ChequeStatus;
	number: string;
	bank: string;
	party: string;
	contact_id: string | null;
	amount: string;
	currency: string;
	date: string;
	cheque_date: string;
	security: boolean;
	memo: string | null;
	links: ChequeLink[];
	account_id: string | null;
	deposited_on: string | null;
	cleared: { date: string; account: string; line: string | null; amount: string } | null;
	/** The latest collection of a part; the ones before it are in `prior`. */
	paid: string | null;
	prior?: { clearing: Cheque['cleared'] }[];
	residual?: string;
	replaces: string | null;
	replaced_by: string | null;
	payee_only: boolean;
	batch: string | null;
	book_id: string | null;
	history: ChequeEvent[];
	/** Days to its date (negative: past it). */
	days: number;
	stale: boolean;
	printed: number;
};
export type Bucket = { key: string; count: number; amount: string };
export type ChequeCurrency = {
	currency: string;
	count: number;
	amount: string;
	by_bank: Bucket[];
	by_month: Bucket[];
	buckets: Partial<Record<'due' | 'week' | 'month' | 'later', string>>;
};
export type ChequeSide = {
	count: number;
	currencies: ChequeCurrency[];
	stale: number;
	bounced: number;
};
export type ChequeList = { items: Cheque[]; summary: { received: ChequeSide; issued: ChequeSide } };

export type Mm = { x: number; y: number };
export type ChequeLayout = {
	preset: string;
	width: number;
	height: number;
	date: Mm;
	date_pitch: number;
	payee: Mm;
	payee_width: number;
	words: Mm;
	words_width: number;
	words_gap: number;
	figures: Mm;
	crossing: Mm;
	language: 'en' | 'ar';
	font: number;
};
export type ChequeBook = {
	id: string;
	account_id: string;
	first: string;
	last: string;
	next: string | null;
	left: number;
	layout: ChequeLayout;
	voided: { number: string; reason: string; at: string; by: string }[];
};

/** What each action takes a cheque from (as the server checks it). */
export function actions(c: Cheque): string[] {
	const s = c.status;
	const out: string[] = [];
	const incoming = c.direction === 'in';
	const allocated = c.links.length > 0;
	if (incoming && (s === 'in_hand' || s === 'bounced')) out.push('deposit');
	if (s === 'cleared' && c.residual && /[1-9]/.test(c.residual)) out.push('partial');
	if (s === 'partly_paid' && c.prior?.length) out.push('undo_partial');
	if (allocated && (incoming ? ['in_hand', 'deposited', 'partly_paid'] : ['issued', 'partly_paid']).includes(s)) out.push('clear');
	if ((incoming ? ['in_hand', 'deposited'] : ['issued']).includes(s)) {
		out.push('bounce');
		if (allocated) out.push('partial');
	} else if (s === 'cleared' && c.cleared && !c.cleared.line) out.push('bounce'); // marked cleared by hand only
	if ((incoming ? ['held', 'in_hand', 'deposited', 'bounced'] : ['held', 'issued', 'bounced']).includes(s)) out.push('return');
	if (!incoming && (s === 'issued' || s === 'held')) out.push('cancel');
	if (['bounced', 'returned', 'cancelled'].includes(s)) out.push('replace');
	// A security cheque (held) is allocated when the guarantee is called on.
	if (!allocated && (incoming ? ['held', 'in_hand', 'deposited'] : ['held', 'issued']).includes(s)) out.push('allocate');
	return out;
}
