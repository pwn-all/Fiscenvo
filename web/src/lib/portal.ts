// Customer portal (docs/PORTAL.md). The page holds the link key from the URL fragment, proves it to the
// server with a hash of it (never the key itself) and decrypts the snapshot and the PDFs here.
import { sumAmounts } from './calc.ts';
import { b64uDecode } from './sales.ts';

export type PortalDoc = {
	id: string;
	kind: 'invoice' | 'credit_note';
	number: string;
	issue_date: string;
	due_date: string | null;
	currency: string;
	total: string;
	paid: string;
	due: string;
	status: 'paid' | 'partial' | 'unpaid' | 'written_off';
	overdue: boolean;
	pay_url: string | null;
	/** A tax invoice for an advance payment (docs/SALES-ORDERS.md). */
	deposit?: boolean;
};
export type PortalOrder = {
	id: string;
	number: string;
	status: 'confirmed' | 'closed' | 'cancelled';
	issue_date: string;
	delivery_date: string | null;
	currency: string;
	total: string;
	delivered: 'none' | 'partial' | 'full' | null;
	invoiced: 'none' | 'partial' | 'full';
};
export type PortalDelivery = { id: string; number: string; date: string; status: 'delivered' | 'cancelled'; order_number: string | null; received_by: string | null; received_at: string | null };
export type PortalQuote = {
	id: string;
	number: string;
	status: 'sent' | 'accepted' | 'declined' | 'expired' | 'converted';
	issue_date: string;
	valid_until: string | null;
	currency: string;
	total: string;
	/** Sent back with an answer: the server refuses it (`changed`) when the quote was saved since. */
	version: string;
};
/** A statement line: `amount` raises (+) or lowers (−) what the customer owes. */
/** `date` counts it on the account; `doc_date`, a document's own date when that is another day, is what it shows. */
export type Entry = { date: string; doc_date?: string; kind: 'invoice' | 'credit_note' | 'payment' | 'refund' | 'write_off' | 'cheque' | 'cheque_returned' | 'retention'; number: string; currency: string; amount: string };
export type PortalPage = {
	v: number;
	generated_at: string;
	seller: { name: string; legal_name_ar: string | null; trn: string | null; email: string | null; phone: string | null; website: string | null; brand_color: string | null };
	logo: string | null;
	customer: { name: string };
	documents: PortalDoc[];
	quotes: PortalQuote[];
	/** Absent on pages built before sales orders existed. */
	orders?: PortalOrder[];
	deliveries?: PortalDelivery[];
	statement: Entry[];
	/** Receipt vouchers issued for the customer's payments (docs/SALES.md "Vouchers"); absent on older pages. */
	receipts?: { id: string; number: string; kind: string; date: string; currency: string; amount: string; documents: string }[];
	/** The customer's subscriptions (docs/SALES.md "Subscriptions"); absent on older pages. */
	subscriptions?: { plan: string; currency: string; amount: string; frequency: string; interval: number; next_run: string | null; ends: string | null }[];
};
export type Answer = { quote_id: string; decision: 'accepted' | 'declined'; at: string };
export type Portal = { page: PortalPage; refreshed_at: string; expires_at: string | null; answers: Answer[] };
export type Link = { id: string; key: Uint8Array<ArrayBuffer>; proof: string };

export class PortalError extends Error {
	code: 'gone' | 'bad' | 'closed' | 'changed';
	constructor(code: 'gone' | 'bad' | 'closed' | 'changed') {
		super(code);
		this.code = code;
	}
}

const b64u = (b: ArrayBuffer) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

/** The link from its id and URL fragment; the proof is b64u(SHA-256("fiscenvo-portal:" ‖ key)), as `proof` in portal.rs. */
export async function link(id: string, fragment: string): Promise<Link> {
	let key: Uint8Array<ArrayBuffer>;
	try {
		key = b64uDecode(fragment);
	} catch {
		throw new PortalError('bad');
	}
	if (key.length !== 32) throw new PortalError('bad');
	const prefix = new TextEncoder().encode('fiscenvo-portal:');
	const input = new Uint8Array(prefix.length + key.length);
	input.set(prefix);
	input.set(key, prefix.length);
	return { id, key, proof: b64u(await crypto.subtle.digest('SHA-256', input)) };
}

async function call(l: Link, path: string, init: RequestInit = {}): Promise<Response> {
	const res = await fetch(`/api/portal/${encodeURIComponent(l.id)}${path}`, {
		...init,
		credentials: 'omit',
		headers: { 'X-Portal-Proof': l.proof, ...(init.body ? { 'Content-Type': 'application/json' } : {}) }
	});
	if (res.status === 410) throw new PortalError('gone');
	if (res.status === 409) {
		const body = await res.json().catch(() => ({}));
		throw new PortalError(body.error === 'quote_changed' ? 'changed' : 'closed');
	}
	if (!res.ok) throw new Error(`HTTP ${res.status}`);
	return res;
}

/** Decrypts a snapshot or file with the link key (AES-256-GCM, `aad` as the server sealed it). */
export async function open(l: Link, aad: string, body: { nonce: string; data: string }): Promise<ArrayBuffer> {
	const k = await crypto.subtle.importKey('raw', l.key, 'AES-GCM', false, ['decrypt']);
	try {
		return await crypto.subtle.decrypt(
			{ name: 'AES-GCM', iv: b64uDecode(body.nonce), additionalData: new TextEncoder().encode(aad) },
			k,
			b64uDecode(body.data)
		);
	} catch {
		throw new PortalError('bad');
	}
}

export async function openPortal(l: Link): Promise<Portal> {
	let res: Response;
	try {
		res = await call(l, '');
	} catch (e) {
		// Unknown id and wrong key look alike to the server (404): either way the link is not usable.
		throw e instanceof PortalError ? e : (e as Error).message === 'HTTP 404' ? new PortalError('bad') : e;
	}
	const body = await res.json();
	const page = JSON.parse(new TextDecoder().decode(await open(l, `portal:${l.id}`, body))) as PortalPage;
	return { page, refreshed_at: body.refreshed_at, expires_at: body.expires_at, answers: body.answers };
}

/** A document's PDF copy, decrypted. */
export async function pdfOf(l: Link, docId: string): Promise<Blob> {
	const body = await (await call(l, `/files/${encodeURIComponent(docId)}`)).json();
	return new Blob([await open(l, `portal-file:${l.id}:${docId}`, body)], { type: 'application/pdf' });
}

export async function answer(l: Link, quote: PortalQuote, decision: 'accepted' | 'declined'): Promise<void> {
	const body = JSON.stringify({ decision, version: quote.version });
	await call(l, `/quotes/${encodeURIComponent(quote.id)}`, { method: 'POST', body });
}

export type StatementLine = Entry & { balance: string };
export type Statement = { currency: string; opening: string; lines: StatementLine[]; closing: string };

/** Signed balances include excess receipts, completed refunds and unapplied credits in the snapshot. */
export function balances(entries: Entry[]) {
	const groups = new Map<string, string[]>();
	for (const { currency, amount } of entries) {
		const amounts = groups.get(currency) ?? [];
		amounts.push(amount);
		groups.set(currency, amounts);
	}
	return [...groups.keys()].sort().map((currency) => ({ currency, amount: sumAmounts(groups.get(currency)!) }));
}

/**
 * The statement of account for `from`…`to` (inclusive, YYYY-MM-DD), one per currency: the opening
 * balance is every line before `from`, then the period's lines with a running balance. Lines after `to`
 * are left out. Exact decimal sums (no floats).
 */
export function statement(entries: Entry[], from: string, to: string): Statement[] {
	const currencies = [...new Set(entries.map((e) => e.currency))].sort();
	return currencies.map((currency) => {
		const mine = entries.filter((e) => e.currency === currency);
		const opening = sumAmounts(mine.filter((e) => e.date < from).map((e) => e.amount));
		let balance = opening;
		const lines = mine
			.filter((e) => e.date >= from && e.date <= to)
			.map((e) => ({ ...e, balance: (balance = sumAmounts([balance, e.amount])) }));
		return { currency, opening, lines, closing: balance };
	});
}
