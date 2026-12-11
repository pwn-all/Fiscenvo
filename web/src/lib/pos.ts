// Point of sale (backend/src/pos.rs, docs/POS.md): types and the cart arithmetic. Amounts follow the invoice
// engine exactly (calc.ts mirrors the server), so the screen shows what the receipt will say.
import { computeTotals, fmtCents, parseDec } from './calc.ts';
import type { Item } from './items.ts';
import type { CompanyProfile, Invoice, Line, Totals } from './types.ts';

export type TenderMethod = 'cash' | 'card';
export type Tender = { method: TenderMethod; amount: string };
export type PosSettings = { prefix: string; cashier_max_discount: string; cashier_refunds: boolean; walk_in_customer_id?: string | null };
export type Report = {
	sales: number;
	refunds: number;
	gross_sales: string;
	refunded: string;
	net_sales: string;
	discounts: string;
	tenders: { method: TenderMethod; sales: string; refunds: string }[];
	vat: { category: string; rate: string | null; taxable: string; tax: string }[];
	float: string;
	cash_in: string;
	cash_out: string;
	expected_cash: string;
	counted: string | null;
	difference: string | null;
};
export type CashMove = { kind: 'in' | 'out'; amount: string; reason: string; at: string };
export type SessionDocument = { id: string; kind: 'invoice' | 'credit_note'; number: string; total: string; issued_at?: string; tenders: Tender[] };
export type Session = {
	id: string;
	number: number;
	status: 'open' | 'closed';
	user_id: string | null;
	cashier: string;
	register?: string | null;
	float: string;
	moves: CashMove[];
	note?: string | null;
	opened_at: string;
	closed_at: string | null;
	report: Report;
	documents: SessionDocument[];
};
export type SessionSummary = Pick<Session, 'id' | 'number' | 'status' | 'cashier' | 'register' | 'opened_at' | 'closed_at'> & {
	net_sales: string | null;
	difference: string | null;
};
export type PosState = { settings: PosSettings; max_discount: string; can_refund: boolean; session: Session | null };
export type Receipt = {
	document: Invoice & { seller: CompanyProfile };
	session_id: string;
	refund_of: string | null;
	tenders: Tender[];
	change: string;
	/** Quantity already returned, per line of a sale. */
	returned: string[];
	refunds: { id: string; number: string }[];
};

export type CartLine = { item: Item; quantity: string; discount: string };

export const zNumber = (n: number) => `Z-${String(n).padStart(5, '0')}`;
/** The X (open) or Z (closed) report's file name. */
export const reportFile = (s: { status: string; number: number }) => `${s.status === 'closed' ? 'Z' : 'X'}-${String(s.number).padStart(5, '0')}.pdf`;

/** Empty, or a percentage from 0 to 100 with at most 2 decimals. */
export const percentOk = (v: string) => !v.trim() || (/^\d{1,3}(\.\d{1,2})?$/.test(v.trim()) && Number(v) <= 100);

/** Hundredths of a percent ("12.5" → 1250); null when not a percentage with at most 2 decimals. */
function hundredths(p: string): bigint | null {
	const d = parseDec(p || '0');
	if (!d || d.s > 2 || d.v < 0n) return null;
	return d.v * 10n ** BigInt(2 - d.s);
}

/**
 * The line's own discount and the order discount compounded (100 − (100 − a)(100 − b) / 100), rounded half up to
 * 2 decimals: what the invoice line carries, since the invoice engine has no document-level discount.
 */
export function compound(line: string, order: string): string {
	const a = hundredths(line);
	const b = hundredths(order);
	if (a === null || b === null) return '';
	const e = (a * 10000n + b * 10000n - a * b + 5000n) / 10000n;
	return e === 0n ? '' : fmtCents(e);
}

/** A cart line as an invoice line, priced from the catalogue. */
export function toLine(c: CartLine, orderDiscount: string): Line {
	const { item } = c;
	return {
		description: item.description || item.name,
		name: item.name,
		item_type: item.item_type,
		quantity: c.quantity,
		unit_code: item.unit_code,
		unit_price: item.price,
		discount_percent: compound(c.discount, orderDiscount) || undefined,
		tax_category: item.tax_category,
		item_id: item.id
	};
}

/** The cart's totals, computed as the issued invoice will compute them. */
export const cartTotals = (cart: CartLine[], orderDiscount: string): Totals =>
	computeTotals(cart.map((c) => toLine(c, orderDiscount)));

/** Shelf price: what one unit costs including VAT. */
export const shelfPrice = (item: Item): string =>
	computeTotals([toLine({ item, quantity: '1', discount: '' }, '')]).tax_inclusive;

/** A line's amount including its VAT (net + line VAT). */
export const lineGross = (t: Totals, i: number): string => {
	const l = t.lines[i];
	return l ? fmtCents((parseDec(l.net)?.v ?? 0n) + (parseDec(l.tax)?.v ?? 0n)) : '0.00';
};

const cents = (v: string | undefined | null) => {
	const d = parseDec(v || '0');
	return d && d.s <= 2 ? d.v * 10n ** BigInt(2 - d.s) : null;
};

/**
 * What the customer handed over against `total` (as the server settles it): card never exceeds the total, cash
 * beyond what is left is change. `left` > 0 while more is needed; `error` for an unusable amount.
 */
export function tenderState(total: string, card: string, cash: string): { left: string; change: string; error: 'invalid' | 'card_over' | null } {
	const [t, k, c] = [cents(total) ?? 0n, cents(card), cents(cash)];
	if (k === null || c === null || k < 0n || c < 0n) return { left: total, change: '0.00', error: 'invalid' };
	if (k > t) return { left: '0.00', change: '0.00', error: 'card_over' };
	const left = t - k - c;
	return { left: fmtCents(left > 0n ? left : 0n), change: fmtCents(left < 0n ? -left : 0n), error: null };
}

/** The tenders to send: card first, then cash; empty amounts left out. */
export function tenders(card: string, cash: string): Tender[] {
	const out: Tender[] = [];
	if ((cents(card) ?? 0n) > 0n) out.push({ method: 'card', amount: card.trim() });
	if ((cents(cash) ?? 0n) > 0n) out.push({ method: 'cash', amount: cash.trim() });
	return out;
}

/** Banknote amounts a customer is likely to hand over for `total` (AED notes 5–1000). */
export function quickCash(total: string): string[] {
	const t = cents(total) ?? 0n;
	if (t <= 0n) return [];
	const out = new Set<bigint>();
	for (const note of [5n, 10n, 20n, 50n, 100n, 200n, 500n, 1000n]) {
		const n = note * 100n;
		const up = ((t + n - 1n) / n) * n;
		if (up > t) out.add(up);
		if (out.size >= 4) break;
	}
	return [...out].sort((a, b) => (a < b ? -1 : 1)).map((c) => fmtCents(c));
}

/** Finds the catalogue item a scanner (or a typed code) names: barcode first, then SKU. */
export function byCode(items: Item[], code: string): Item | undefined {
	const c = code.trim();
	if (!c) return undefined;
	return items.find((i) => i.barcode === c) ?? items.find((i) => i.sku?.toLowerCase() === c.toLowerCase());
}
