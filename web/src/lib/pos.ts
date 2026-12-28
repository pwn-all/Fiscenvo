// Point of sale (backend/src/pos.rs, docs/POS.md): types and the cart arithmetic. Amounts follow the invoice
// engine exactly (calc.ts mirrors the server), so the screen shows what the receipt will say.
import { computeTotals, decimalInput, divRound4, fmtCents, parseDec, sumAmounts } from './calc.ts';
import { addDays, uaeToday } from './dates.ts';
import { lineQuantity } from './validators.ts';
export { divRound4 } from './calc.ts';
import { ApiError } from './api.ts';
import type { CompanyProfile, Invoice, ItemType, Line, TaxCategory, Totals } from './types.ts';
import type { LotLine, Tracking } from './items.ts';

/** No answer came, or the server cannot say yet: what was sent may be recorded. */
export const isNetwork = (e: unknown) => e instanceof ApiError && e.status === 0;
export const signedOff = (e: unknown) => e instanceof ApiError && e.status === 401;
/**
 * Only a 4xx with the server's own error code says nothing was recorded; a 5xx or a gateway's error may come after the
 * sale was issued, so its retry ids are kept and the retry replays it. Nor does a lost session (401) say what came of an
 * attempt before it.
 */
export const refused = (e: unknown) => e instanceof ApiError && e.status >= 400 && e.status < 500 && !signedOff(e) && !e.error.startsWith('http_');

/** The catalogue as the till sees it (`GET /pos/items`): no cost or stock value, only what is on hand. */
export type PosItem = {
	id: string;
	name: string;
	description?: string | null;
	sku?: string | null;
	barcode?: string | null;
	category?: string | null;
	item_type: ItemType;
	unit_code: string;
	/** What one unit sells at today. */
	price: string;
	currency: string;
	/** What it sells at outside the price list, and the price list the register sells at, each price from the quantity it
	 * starts at (`priceOf`). Without them only `price` is known. */
	catalogue_price?: string;
	list?: { currency: string; valid_from?: string | null; valid_to?: string | null; prices: { min_quantity: string; price: string }[] } | null;
	tax_category: TaxCategory;
	exemption_code?: string | null;
	/** Left out of a tax-free tag. */
	tourist_refund_excluded?: boolean;
	on_hand: string | null;
	/** Batch or serial tracking: a serial item is sold one scanned serial number per unit. */
	tracking?: Tracking;
};
/** A buyer to choose at the till (`GET /pos/customers?q=`): name and TRN only. */
export type PosCustomer = { id: string; name: string; trn: string | null; consumer: boolean };

export type TenderMethod = 'cash' | 'card' | 'loyalty';
export const tenderLabel = (method: TenderMethod) => `pos.tender.${method}` as const;
/**
 * A card payment on a terminal (a terminal plugin). The till names only the `operation` it started; the server
 * fills in the rest from what the plugin answered the server itself.
 */
export type TerminalRef = {
	operation: string;
	install?: string;
	terminal?: string;
	transaction_id?: string;
	reference?: string | null;
	card?: string | null;
};
export type Terminal = { install: string; id: string; name: string; refunds: boolean; currencies: string[] };
export type TerminalTx = {
	/** The till's id for this payment or refund, the same on every retry. */
	operation: string;
	status: 'pending' | 'approved' | 'declined' | 'cancelled' | 'failed';
	transaction_id: string;
	amount?: string | null;
	currency?: string | null;
	reference?: string | null;
	card?: string | null;
	message?: string | null;
};
/** Keep the same operation across a lost reply or an approved leg of a split refund.
 * The server replays a final refusal forever, so only that card needs a fresh attempt. */
export async function cardRefund(
	ops: Record<string, { id: string; amount: string }>,
	key: string,
	amount: string,
	send: (id: string) => Promise<TerminalTx>
): Promise<TerminalTx> {
	const prev = ops[key];
	const id = prev?.amount === amount ? prev.id : crypto.randomUUID();
	ops[key] = { id, amount };
	const tx = await send(id);
	if (ops[key]?.id !== id) return tx;
	if (tx.status === 'declined' || tx.status === 'cancelled' || tx.status === 'failed') delete ops[key];
	else ops[key] = { id: tx.operation, amount }; // the server may have found an open refund after a reload
	return tx;
}

/** A card charge (`sale`) or refund the server started on a terminal, with the plugin's answer to the server. */
export type TerminalOp = {
	id: string;
	kind: 'sale' | 'refund';
	install: string;
	terminal: string;
	amount: string;
	currency: string;
	sale_id: string | null;
	approval: string | null;
	at: string | null;
	tx: Omit<TerminalTx, 'operation'> | null;
	used_by: string | null;
};
/** `currency`: cash in another (configured) currency on an AED sale; `terminal`: a card paid on a terminal. */
export type Tender = { method: TenderMethod; amount: string; currency?: string; terminal?: TerminalRef };
/** A currency the till takes: AED per unit, the Central Bank's rate published on `date`. */
export type PosCurrency = { code: string; rate: string; date: string };
export type ForeignCash = { currency: string; amount: string; rate: string; value: string };
export type PosSettings = {
	/** The version an edit of the settings is checked against. */
	updated_at?: string;
	prefix: string;
	cashier_max_discount: string;
	cashier_refunds: boolean;
	walk_in_customer_id?: string | null;
	currencies: PosCurrency[];
	/** The shop's registers and the stock location each sells from (none: the default location). */
	registers: PosRegister[];
	/** The price list the till sells at when its register has none (docs/ITEMS.md "Price lists"). */
	price_list_id?: string | null;
	/** Loyalty points (docs/POS.md "Loyalty points"): points per AED paid, AED per point redeemed, months they last. */
	loyalty?: { earn: string; value: string; expiry_months?: number | null } | null;
};
export type PosRegister = { name: string; location_id?: string | null; price_list_id?: string | null };
export type Drawer = {
	currency: string;
	rate: string;
	float: string;
	cash_in: string;
	cash_out: string;
	cash_sales: string;
	cash_refunds: string;
	expected: string;
	counted: string | null;
	difference: string | null;
};
export type Report = {
	sales: number;
	refunds: number;
	gross_sales: string;
	refunded: string;
	net_sales: string;
	discounts: string;
	by_currency: { currency: string; gross_sales: string; refunded: string }[];
	tenders: { method: TenderMethod; currency: string; sales: string; refunds: string }[];
	vat: { category: string; rate: string | null; taxable: string; tax: string }[];
	drawers: Drawer[];
	offline: number;
	conflicts: number;
	voided: string[];
	/** Terminal approvals no document recorded: used for a sale or paid back, or listed by the Z report. */
	unused_approvals: TerminalOp[];
	float: string;
	cash_in: string;
	cash_out: string;
	expected_cash: string;
	counted: string | null;
	difference: string | null;
};
export type CashMove = { kind: 'in' | 'out'; amount: string; reason: string; at: string };
export type SessionDocument = { id: string; kind: 'invoice' | 'credit_note'; number: string; currency: string; total: string; issued_at?: string; tenders: Tender[] };
export type Session = {
	id: string;
	number: number;
	status: 'open' | 'closed';
	user_id: string | null;
	cashier: string;
	register?: string | null;
	/** The stock location its sales leave from; `location` is its name ("" for the main location). */
	location_id?: string | null;
	location?: string | null;
	float: string;
	moves: CashMove[];
	note?: string | null;
	opened_at: string;
	closed_at: string | null;
	report: Report;
	documents: SessionDocument[];
	/** The register's receipt series (`POS-12-`) and the number its next receipt takes. */
	series: string;
	next_receipt: number;
};
export type SessionSummary = Pick<Session, 'id' | 'number' | 'status' | 'cashier' | 'register' | 'opened_at' | 'closed_at'> & {
	net_sales: string | null;
	difference: string | null;
};
export type PosState = {
	settings: PosSettings;
	max_discount: string;
	can_refund: boolean;
	session: Session | null;
	/** The company's VAT registration: what `registeredForPurchase` reads, kept for a till without the network. */
	vat?: { registered: boolean; vat_first_period_start: string; vat_first_period_end?: string | null; vat_final_period_end?: string | null };
	/** Whether the shop is in the Tax Refunds for Tourists Scheme. */
	tourist_refunds?: boolean;
	/** The cash (AED) from which the server asks who a walk-in customer is; none: any amount. */
	cash_limit?: string | null;
};
export type Receipt = {
	document: Invoice & { seller: CompanyProfile };
	session_id: string;
	refund_of: string | null;
	tenders: Tender[];
	change: string;
	foreign: ForeignCash[];
	sold_at?: string | null;
	offline?: boolean;
	conflicts?: string[];
	/** Quantity already returned, per line of a sale. */
	returned: string[];
	refunds: { id: string; number: string }[];
	/** The cards a sale was paid with on terminals and what each has left to pay back. */
	cards?: { install: string; terminal: string; transaction_id: string; card?: string | null; amount: string; left: string }[];
};

/** `lots`: the batches or serial numbers scanned for this line (the server picks the rest of a batch item first expiry first). */
export type CartLine = { item: PosItem; quantity: string; discount: string; lots?: LotLine[] };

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

/** The sale's currency and its rate (AED per unit); AED has none. */
export type SaleCurrency = { code: string; rate?: string };
export const AED: SaleCurrency = { code: 'AED' };
/** The chosen currency at the rate of the settings as they are now; AED once they no longer have it. */
export const saleCurrency = (currencies: PosCurrency[], code: string): SaleCurrency => currencies.find((c) => c.code === code) ?? AED;

/** What `quantity` of an item sells at on `day`, as the server prices it (`pricing::price_for`): the price list's price with
 * the largest quantity reached, on the list's days, else the catalogue's. */
export function priceOf(item: PosItem, quantity = '1', day = uaeToday()): { price: string; currency: string } {
	const l = item.list;
	if (l && (!l.valid_from || l.valid_from <= day) && (!l.valid_to || day <= l.valid_to)) {
		const reached = l.prices.filter((p) => Number(p.min_quantity) <= Number(quantity)).at(-1);
		if (reached) return { price: reached.price, currency: l.currency };
	}
	return { price: item.catalogue_price ?? item.price, currency: item.currency };
}

/** A catalogue price in the sale's currency: as is in its own, converted from AED at the sale's rate; '' otherwise. */
export function priceIn(item: Pick<PosItem, 'price' | 'currency'>, sale: SaleCurrency): string {
	if (item.currency === sale.code) return item.price;
	return item.currency === 'AED' && sale.rate ? divRound4(item.price, sale.rate) : '';
}

/** Whether a cart line has a price in the sale's currency for its quantity: a break of the price list can be in another. */
export const hasPrice = (c: CartLine, sale: SaleCurrency = AED): boolean => priceIn(priceOf(c.item, c.quantity), sale) !== '';

/** `amount × rate` to fils, as the server values foreign cash. */
export const valueIn = (amount: string, rate: string): string => {
	const a = parseDec(amount);
	const r = parseDec(rate);
	if (!a || !r) return '';
	const v = a.v * r.v;
	const s = a.s + r.s;
	if (s <= 2) return fmtCents(v * 10n ** BigInt(2 - s));
	const div = 10n ** BigInt(s - 2);
	return fmtCents(v / div + ((v % div) * 2n >= div ? 1n : 0n));
};

/** A cart line as an invoice line, priced for its quantity in the sale's currency. */
export function toLine(c: CartLine, orderDiscount: string, sale: SaleCurrency = AED): Line {
	const { item } = c;
	return {
		description: item.description || item.name,
		name: item.name,
		item_type: item.item_type,
		quantity: c.quantity,
		unit_code: item.unit_code,
		unit_price: priceIn(priceOf(item, c.quantity), sale),
		discount_percent: compound(c.discount, orderDiscount) || undefined,
		tax_category: item.tax_category,
		exemption_code: item.exemption_code ?? undefined,
		item_id: item.id
	};
}

/** The cart's totals, computed as the issued invoice will compute them (VAT in AED at the sale's rate). */
export const cartTotals = (cart: CartLine[], orderDiscount: string, sale: SaleCurrency = AED): Totals =>
	computeTotals(cart.map((c) => toLine(c, orderDiscount, sale)), [], sale.rate, sale.code);

/** Shelf price: what one unit costs including VAT, in the sale's currency (`quantity`: bought together). */
export const shelfPrice = (item: PosItem, sale: SaleCurrency = AED, quantity = '1'): string =>
	computeTotals([{ ...toLine({ item, quantity, discount: '' }, '', sale), quantity: '1' }]).tax_inclusive;

/** Units the server takes on a line: more than none, at most 4 decimals. A receipt printed for more could never be sent. */
export const quantityOk = (v: string) => lineQuantity(v, {}) === null && Number(v) <= 1_000_000_000;

/** Units of each item in sales the device still holds: gone from the shelf, not yet from the server's stock. */
export function queuedUnits(sales: { lines: { item_id?: string; quantity: string }[] }[]): Map<string, number> {
	const out = new Map<string, number>();
	for (const l of sales.flatMap((s) => s.lines)) if (l.item_id) out.set(l.item_id, (out.get(l.item_id) ?? 0) + Number(l.quantity));
	return out;
}

/** What the server would refuse of a sale at the till for (`vat_records::tax_free_check`, `aml::before_save`), told before any
 * money is taken: without the network the receipt is printed first. `cash`: what the sale keeps of it, in its currency. */
export function saleRefused(
	pos: Pick<PosState, 'tourist_refunds' | 'cash_limit'>,
	sale: { lines: Line[]; items: PosItem[]; currency: SaleCurrency; tag: string; cash: string; named: boolean }
): 'not_in_scheme' | 'below_minimum' | 'cdd_required' | null {
	if (sale.tag.trim() && pos.tourist_refunds !== undefined) {
		if (!pos.tourist_refunds) return 'not_in_scheme';
		const excluded = new Set(sale.items.filter((i) => i.tourist_refund_excluded).map((i) => i.id));
		const totals = computeTotals(sale.lines, [], sale.currency.rate, sale.currency.code).lines;
		const goods = sale.lines.flatMap((l, i) => (l.tax_category === 'S' && l.item_type !== 'S' && !excluded.has(l.item_id ?? '') ? [totals[i]!.net_aed] : []));
		if (Number(sumAmounts(goods)) < 250) return 'below_minimum';
	}
	if (pos.cash_limit && !sale.named && Number(valueIn(sale.cash, sale.currency.rate ?? '1')) >= Number(pos.cash_limit)) return 'cdd_required';
	return null;
}

/** Whether a rate may be used on `day` (Decree-Law Art. 69, as the server asks): published that day or the day before. */
export const rateIsFresh = (c: PosCurrency, day = uaeToday()) => c.date <= day && c.date >= addDays(day, -1);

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
export function tenderState(
	total: string,
	card: string,
	cash: string,
	foreign?: { amount: string; rate: string },
	points = '' // AED paid with loyalty points (docs/POS.md "Loyalty points"): the rest is what card and cash settle
): { left: string; change: string; error: 'invalid' | 'card_over' | null } {
	const f = foreign?.amount.trim() ? cents(foreign.amount) === null ? null : cents(valueIn(foreign.amount, foreign.rate)) : 0n;
	const p = points.trim() ? cents(points) : 0n;
	const [t0, k, c0] = [cents(total) ?? 0n, cents(card), cents(cash)];
	const c = c0 === null || f === null || c0 < 0n || f < 0n ? null : c0 + f;
	if (k === null || c === null || p === null || k < 0n || c < 0n || p < 0n || p > t0) return { left: total, change: '0.00', error: 'invalid' };
	const t = t0 - p;
	if (k > t) return { left: '0.00', change: '0.00', error: 'card_over' };
	const left = t - k - c;
	return { left: fmtCents(left > 0n ? left : 0n), change: fmtCents(left < 0n ? -left : 0n), error: null };
}

/** The tenders to send: card first, then cash, then foreign cash; empty amounts left out. */
export function tenders(card: string, cash: string, foreign?: { currency: string; amount: string }): Tender[] {
	const out: Tender[] = [];
	if ((cents(card) ?? 0n) > 0n) out.push({ method: 'card', amount: decimalInput(card) });
	if ((cents(cash) ?? 0n) > 0n) out.push({ method: 'cash', amount: decimalInput(cash) });
	if (foreign && (cents(foreign.amount) ?? 0n) > 0n) out.push({ method: 'cash', amount: decimalInput(foreign.amount), currency: foreign.currency });
	return out;
}

/** What is left to charge on a terminal: the card amount less what terminals already approved for the sale. */
export function cardDue(card: string, approved: Tender[]): string {
	const due = (cents(card) ?? 0n) - approved.reduce((sum, t) => sum + (cents(t.amount) ?? 0n), 0n);
	return fmtCents(due > 0n ? due : 0n);
}

/** Two amounts are the same money (`10` and `10.00`). */
export const sameAmount = (a: string, b: string) => cents(a) !== null && cents(a) === cents(b);

/** A receipt number of a register's series. */
export const receiptNumber = (series: string, seq: number) => `${series}${String(seq).padStart(4, '0')}`;

/**
 * The receipt of a sale made without the network, built as the server will issue it (same number, lines,
 * totals and tenders), so it can be printed at once. The server repeats every figure when it arrives.
 */
export function offlineReceipt(o: {
	number: string;
	soldAt: string;
	seller: CompanyProfile;
	lines: Line[];
	sale: SaleCurrency;
	given: Tender[];
	rates: PosCurrency[];
}): Receipt {
	const totals = computeTotals(o.lines, [], o.sale.rate, o.sale.code);
	const t = cents(totals.tax_inclusive) ?? 0n;
	const card = o.given.filter((g) => g.method === 'card').reduce((sum, g) => sum + (cents(g.amount) ?? 0n), 0n);
	const foreign: ForeignCash[] = o.given
		.filter((g) => g.method === 'cash' && g.currency && g.currency !== o.sale.code)
		.map((g) => {
			const rate = o.rates.find((r) => r.code === g.currency)?.rate ?? '0';
			return { currency: g.currency!, amount: fmtCents(cents(g.amount) ?? 0n), rate, value: valueIn(g.amount, rate) };
		});
	const cash =
		o.given.filter((g) => g.method === 'cash' && (!g.currency || g.currency === o.sale.code)).reduce((sum, g) => sum + (cents(g.amount) ?? 0n), 0n) +
		foreign.reduce((sum, f) => sum + (cents(f.value) ?? 0n), 0n);
	const applied = t - card;
	const tenders: Tender[] = o.given.filter((g) => g.method === 'card').map((g) => ({ method: 'card', amount: fmtCents(cents(g.amount) ?? 0n) }));
	if (applied > 0n) tenders.push({ method: 'cash', amount: fmtCents(applied) });
	const day = new Intl.DateTimeFormat('en-CA', { timeZone: 'Asia/Dubai' }).format(new Date(o.soldAt));
	const document = {
		id: '',
		kind: 'invoice',
		status: 'issued',
		payment_status: 'paid',
		number: o.number,
		uuid: null,
		type_code: null,
		customer_id: '',
		customer: null,
		issue_date: day,
		due_date: day,
		currency: o.sale.code,
		exchange_rate: o.sale.rate,
		transaction_flags: '00000000',
		payment_means: card > 0n && applied <= 0n ? '54' : '10', // the server's: a card sale is a credit card (UAE list)
		lines: o.lines,
		payments: [],
		totals,
		einvoice: { status: 'not_sent' },
		b2c: true,
		created_at: o.soldAt,
		updated_at: o.soldAt,
		issued_at: o.soldAt,
		seller: o.seller
	} as unknown as Receipt['document'];
	return {
		document,
		session_id: '',
		refund_of: null,
		tenders,
		change: fmtCents(cash - applied > 0n ? cash - applied : 0n),
		foreign,
		sold_at: o.soldAt,
		offline: true,
		conflicts: [],
		returned: o.lines.map(() => '0'),
		refunds: []
	};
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
export function byCode(items: PosItem[], code: string): PosItem | undefined {
	const c = code.trim();
	if (!c) return undefined;
	return items.find((i) => i.barcode === c) ?? items.find((i) => i.sku?.toLowerCase() === c.toLowerCase());
}
