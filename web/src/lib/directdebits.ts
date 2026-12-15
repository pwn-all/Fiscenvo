// Direct debits (docs/DIRECT-DEBITS.md): the shapes of `/direct-debits` and the instalment plan the collect step
// proposes. Amounts are decimal strings; the server checks everything again.
import { fmtCents, parseDec } from './calc.ts';
import { addMonths } from './notices.ts';

export type DdAccount = { id: string; name: string; currency: string; provider_name: string; sandbox: boolean };
export type DdOverview = { settings: { enabled: boolean; account_id: string | null }; accounts: DdAccount[]; route: DdAccount | null };

export type Mandate = {
	id: string;
	customer_id: string;
	status: 'unknown' | 'pending' | 'active' | 'rejected' | 'cancelled' | 'expired';
	provider_name: string;
	sandbox: boolean;
	payer: { name: string; iban: string; type: string; id_type: string; reference: string };
	currency: string;
	start_date: string;
	expiry_date: string | null;
	amount_type: 'fixed' | 'variable';
	max_amount: string;
	min_amount: string | null;
	frequency: string;
	purpose: string | null;
	reference: string | null;
	mandate_reference: string | null;
	reason: string | null;
	checked_at: string | null;
	by_name: string;
	created_at: string;
};

export type Instalment = {
	date: string;
	amount: string;
	status: 'scheduled' | 'unknown' | 'not_sent' | 'pending' | 'paid' | 'bounced' | 'rejected' | 'cancelled';
	reference: string | null;
	reason: string | null;
	processed_on: string | null;
	payment_id: string | null;
	not_recorded: string | null;
	due: boolean;
};

export type DdCollection = {
	id: string;
	invoice_id: string;
	mandate_id: string;
	status: 'pending_approval' | 'approved' | 'rejected' | 'cancelled' | 'done';
	label: string;
	currency: string;
	account_id: string | null;
	total: string;
	sandbox: boolean | null;
	instalments: Instalment[];
	sent_by_name: string | null;
	checked_at: string | null;
	can_send: boolean;
	can_cancel: boolean;
	approval: { status: string; decision?: { comment?: string | null; by_name: string } | null } | null;
};

/** Today in the UAE, as the server dates mandates and collections (a browser elsewhere may be a day off). */
export const uaeToday = (): string => new Intl.DateTimeFormat('en-CA', { timeZone: 'Asia/Dubai' }).format(new Date());

export const FREQUENCIES = ['daily', 'weekly', 'monthly', 'quarterly', 'half_yearly', 'yearly'] as const;
export const ID_TYPES = ['emirates_id', 'passport', 'trade_licence', 'other'] as const;

/** `count` monthly instalments of `total` from `first`: equal parts, the cents left over on the last; none when the
 * total is not an amount or the count is outside 1–24. */
export function plan(total: string, count: number, first: string): { date: string; amount: string }[] {
	const d = parseDec(total);
	if (!d || d.s > 2 || !Number.isInteger(count) || count < 1 || count > 24) return [];
	const cents = toCents(total);
	if (cents <= 0n) return [];
	const part = cents / BigInt(count);
	return Array.from({ length: count }, (_, i) => ({
		date: addMonths(first, i),
		amount: fmtCents(i === count - 1 ? cents - part * BigInt(count - 1) : part)
	}));
}

/** An amount of at most two decimals in cents (0 when it is none). */
function toCents(a: string): bigint {
	const d = parseDec(a);
	return d && d.s <= 2 ? d.v * 10n ** BigInt(2 - d.s) : 0n;
}

/** The bank has (or may have) an instalment of it. */
export function atBank(c: DdCollection): boolean {
	return c.instalments.some((i) => i.status === 'unknown' || i.status === 'pending');
}

/** What goes to the bank now (the confirmation names it). */
export function dueTotal(c: DdCollection): string {
	return fmtCents(c.instalments.filter((i) => i.due).reduce((s, i) => s + toCents(i.amount), 0n));
}
