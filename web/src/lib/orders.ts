// Sales orders, delivery notes and deposits (docs/SALES-ORDERS.md). Pure helpers, unit-tested in selfcheck.
import { decimalInput, fmtCents, lineNet, parseDec } from './calc.ts';
import type { Customer, Invoice, Line, Totals } from './types.ts';
import type { LotLine } from './items.ts';
import { isDecimal } from './validators.ts';

export type OrderStatus = 'draft' | 'confirmed' | 'closed' | 'cancelled';
export type Fill = 'none' | 'partial' | 'full';

/** Per order line: what was ordered, delivered (delivery notes), invoiced (issued) and is on draft invoices. */
export type Progress = {
	line: number;
	goods: boolean;
	ordered: string;
	delivered: string;
	invoiced: string;
	drafted: string;
	to_deliver: string;
	to_invoice: string;
	/** Stock items: units on hand at the order's location. */
	on_hand: string | null;
};

/** Only an entered percentage can bill a line. Preview the same four-decimal increment as the invoice. */
export function progressStep(p: Pick<Progress, 'ordered' | 'invoiced' | 'drafted'>, line: Pick<Line, 'unit_price' | 'discount_percent'>, input?: string) {
	const percent = decimalInput(input ?? '').trim();
	const pct = parseDec(percent);
	if (!pct || pct.v <= 0n) return null;
	const units = (s: string) => {
		const d = parseDec(s);
		return d ? (d.v * 10000n) / 10n ** BigInt(d.s) : 0n;
	};
	const divisor = 100n * 10n ** BigInt(pct.s);
	const target = (units(p.ordered) * pct.v + divisor / 2n) / divisor;
	const billed = units(p.invoiced) + units(p.drafted);
	if (target <= billed) return null;
	// The work to date less what was billed of it, so the certificates add up to the contract.
	const net = (n: bigint) => lineNet({ ...line, quantity: `${n / 10000n}.${String(n % 10000n).padStart(4, '0')}` });
	return { percent, cents: net(target) - net(billed) };
}

/** Why a typed percentage bills nothing (`done`: billed so far): no number, or less than that already. Null for a line left
 * alone or where it was. */
export function progressError(done: number, input?: string): 'invalid_decimal' | 'out_of_range' | null {
	const percent = decimalInput(input ?? '').trim();
	if (!percent) return null;
	if (!isDecimal(percent, 28)) return 'invalid_decimal';
	return Number(percent) < done - 0.0001 ? 'out_of_range' : null;
}

export type OrderSummary = {
	id: string;
	number: string;
	status: OrderStatus;
	issue_date: string;
	delivery_date: string | null;
	currency: string;
	customer_id: string;
	customer_name: string;
	total: string;
	total_aed: string;
	/** null: services only, nothing to deliver. */
	delivered: Fill | null;
	invoiced: Fill;
	to_invoice: boolean;
	/** Earliest VAT invoice deadline of goods delivered and not invoiced (Decree-Law Art. 67(1)). */
	deadline: string | null;
	overdue: boolean;
	quote_id: string | null;
};

export type OrderDoc = { id: string; number: string | null; kind: 'invoice' | 'credit_note'; status: 'draft' | 'issued'; deposit: boolean; issue_date: string; total: string; currency: string; remaining: string | null };

/** Invoice-shaped like a quote: `due_date` is "deliver by", `location_id` "ships from". */
export type Order = Omit<Invoice, 'kind' | 'status'> & {
	kind: 'sales_order';
	status: OrderStatus;
	number: string;
	quote: { id: string; number: string } | null;
	quote_id?: string | null;
	confirmed_at?: string | null;
	closed_at?: string | null;
	cancelled_at?: string | null;
	sent_at?: string | null;
	progress: Progress[];
	delivered: Fill | null;
	invoiced: Fill;
	to_invoice: boolean;
	deadline: string | null;
	overdue: boolean;
	deliveries: { id: string; number: string; status: DeliveryStatus; date: string; received_by: string | null }[];
	invoices: OrderDoc[];
	/** What its advances, drafts included, leave of its net for another one. */
	advance_room: string;
	/** Progress billing: the value (net), certified on issued invoices, retention held, deposits left to recover. */
	contract: { value: string; certified: string; percent: string; to_bill: string; retention_held: string; advance_left: string };
};

export type DeliveryStatus = 'draft' | 'delivered' | 'cancelled';
/** A delivered line's units: batches or serials and bins (resolved first expiry first out when the goods left), and
 * a kit's components per unit, as they left. */
export type DeliveryLine = {
	line: number | null;
	item_id: string | null;
	description: string;
	quantity: string;
	unit_code: string;
	invoiced: string;
	lots?: LotLine[];
	components?: { item_id: string; quantity: string }[];
};
export type Proof = { received_by: string; received_at: string; file: string | null; recorded_by: string; recorded_at: string };
export type Delivery = {
	id: string;
	number: string;
	status: DeliveryStatus;
	sales_order_id: string | null;
	order_number: string | null;
	customer_id: string;
	customer: Customer | null;
	date: string;
	location_id: string | null;
	purchase_order: string | null;
	notes: string | null;
	lines: DeliveryLine[];
	proof: Proof | null;
	custom_fields?: Record<string, unknown>;
	delivered_at: string | null;
	invoiced: Fill;
	deadline: string | null;
	overdue: boolean;
	invoices: { id: string; number: string | null; status: string }[];
	created_at: string;
	updated_at: string;
};
export type DeliverySummary = {
	id: string;
	number: string;
	status: DeliveryStatus;
	date: string;
	customer_id: string;
	customer_name: string;
	sales_order_id: string | null;
	order_number: string | null;
	lines: number;
	invoiced: Fill;
	deadline: string | null;
	overdue: boolean;
	received: boolean;
};

export type ReportView = 'open' | 'backlog' | 'progress' | 'uninvoiced';
export const REPORT_VIEWS: ReportView[] = ['open', 'backlog', 'progress', 'uninvoiced'];
export type Report = { view: ReportView; rows: Record<string, string | number | null>[]; total_aed: string };

export const ORDER_TONE: Record<OrderStatus, string> = { draft: '', confirmed: 'info', closed: 'ok', cancelled: 'danger' };
export const DELIVERY_TONE: Record<DeliveryStatus, string> = { draft: '', delivered: 'ok', cancelled: 'danger' };
export const FILL_TONE: Record<Fill, string> = { none: '', partial: 'warn', full: 'ok' };

/** The VAT deadline of delivered goods: past it (`late`), within 3 days (`soon`), or nothing to say. */
export function deadlineState(deadline: string | null, overdue: boolean, today: string): 'late' | 'soon' | null {
	if (!deadline) return null;
	if (overdue || deadline < today) return 'late';
	const days = (Date.parse(deadline) - Date.parse(today)) / 86_400_000;
	return days <= 3 ? 'soon' : null;
}

/**
 * The lines of a deposit (a tax invoice for an advance) as the server makes them: one per VAT category of the
 * order, each the category's share of the advance (`percent` of its net, or `amount` spread by net). `room`: what the
 * order's earlier advances leave of its net; percentages that make up the whole may round a fils over it in each
 * category, and the last one takes what is left. A preview: the server's own split is the one issued.
 */
export function depositLines(breakdown: Totals['breakdown'], opts: { percent?: string; amount?: string }, room?: string): Line[] {
	const parts = breakdown.filter((b) => (parseDec(b.taxable)?.v ?? 0n) > 0n);
	const cents = (s: string) => {
		const d = parseDec(s);
		return d ? (d.v * 100n) / 10n ** BigInt(d.s) : 0n;
	};
	const total = parts.reduce((a, b) => a + cents(b.taxable), 0n);
	const pct = parseDec(opts.percent);
	const amount = parseDec(opts.amount);
	if (!total || (!pct && !amount)) return [];
	// Half away from zero, like the server.
	const div = (n: bigint, d: bigint) => (n * 2n + d) / (d * 2n);
	const shares = parts.map((b) => (pct ? div(cents(b.taxable) * pct.v, 100n * 10n ** BigInt(pct.s)) : div(cents(opts.amount!) * cents(b.taxable), total)));
	const over = pct && room !== undefined ? shares.reduce((a, s) => a + s, 0n) - cents(room) : 0n;
	const capped = over > 0n && over <= BigInt(parts.length) && cents(room!) > 0n;
	let left = pct ? cents(room ?? '0') : cents(opts.amount!);
	return parts.map((b, i) => {
		let share = shares[i]!;
		if (!pct || capped) {
			// Rounding several small shares up must not make the last category negative.
			if (i === parts.length - 1 || share > left) share = left;
			left -= share;
		}
		return { description: '', item_type: 'S', quantity: '1', unit_code: 'C62', unit_price: fmtCents(share), tax_category: b.category };
	});
}
