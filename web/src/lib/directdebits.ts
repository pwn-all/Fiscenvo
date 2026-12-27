// Direct debits (docs/DIRECT-DEBITS.md): the shapes of `/direct-debits` and the instalment plan the collect step
// proposes. Amounts are decimal strings; the server checks everything again.
import { fmtCents, parseDec } from './calc.ts';
import { isDate } from './validators.ts';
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
	/** Active at the bank of the collection account's connection, in its mode: a collection may use it. */
	collectable: boolean;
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
	/** Why an approved collection with an instalment due cannot be sent now (the error code sending would answer). */
	send_blocked: string | null;
	can_cancel: boolean;
	approval: { status: string; decision?: { comment?: string | null; by_name: string } | null } | null;
};

export const FREQUENCIES = ['daily', 'weekly', 'monthly', 'quarterly', 'half_yearly', 'yearly'] as const;
export const ID_TYPES = ['emirates_id', 'passport', 'trade_licence', 'other'] as const;

type Asked = { totals: { due: string }; due_later?: Record<string, string> };

/** What an invoice asks for on `day`, from today on: released retention is owed from its release (`due_later`). */
export function dueOn(inv: Asked, day: string): string {
	const last = Object.keys(inv.due_later ?? {}).filter((d) => d <= day).sort().at(-1);
	return last ? inv.due_later![last] : inv.totals.due;
}

/** The first day from `today` on which it asks for something. */
export function askedFrom(inv: Asked, today: string): string | undefined {
	return [today, ...Object.keys(inv.due_later ?? {}).sort()].find((d) => Number(dueOn(inv, d)) > 0);
}

type Limits = Pick<Mandate, 'amount_type' | 'min_amount' | 'max_amount' | 'start_date' | 'expiry_date' | 'frequency'>;

/** Counts that collect the whole balance within the per-debit limits (direct_debits::check_instalments). */
export function debitCounts(total: string, m: Limits): number[] {
	const cents = toCents(total);
	const max = toCents(m.max_amount);
	const min = m.amount_type === 'fixed' ? max : toCents(m.min_amount ?? '0.01');
	if (min <= 0n) return [];
	return Array.from({ length: 24 }, (_, i) => i + 1).filter((n) => min * BigInt(n) <= cents && cents <= max * BigInt(n));
}

/** The day of debit `n` (from 0) after `first`, as often as the mandate allows (direct_debits::next_debit). */
export function debitDate(first: string, n: number, frequency: string): string {
	if (frequency === 'daily' || frequency === 'weekly') {
		const [y, m, d] = first.split('-').map(Number) as [number, number, number];
		return new Date(Date.UTC(y, m - 1, d + (frequency === 'weekly' ? 7 : 1) * n)).toISOString().slice(0, 10);
	}
	const months = { quarterly: 3, half_yearly: 6, yearly: 12 }[frequency] ?? 1;
	return addMonths(first, months * n);
}

/** Debits for the full balance at the mandate's frequency. Keep spare cents on the last debit unless its cap requires sharing them. */
export function plan(total: string, count: number, first: string, m: Limits): { date: string; amount: string }[] {
	if (!debitCounts(total, m).includes(count) || !isDate(first) || first < m.start_date) return [];
	if (m.expiry_date && debitDate(first, count - 1, m.frequency) > m.expiry_date) return [];
	const cents = toCents(total);
	const part = cents / BigInt(count);
	const remainder = cents % BigInt(count);
	const spread = part + remainder > toCents(m.max_amount);
	return Array.from({ length: count }, (_, i) => {
		let extra = i === count - 1 ? remainder : 0n;
		if (spread) extra = BigInt(count - i) <= remainder ? 1n : 0n;
		return { date: debitDate(first, i, m.frequency), amount: fmtCents(part + extra) };
	});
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
