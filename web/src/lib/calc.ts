// Invoice totals, mirroring the server algorithm in docs/API.md.
// Exact decimal arithmetic on BigInt: a value is `v / 10^s`. No floats touch money.
import { i18n } from './i18n/index.svelte.ts';
import type { BoxFigure, Adjustment, Line, Payment, TaxCategory, Totals } from './types';

type Dec = { v: bigint; s: number };

const DEC_RE = /^-?\d+(\.\d+)?$/;

const isDigit = (code: number) => /\p{Nd}/u.test(String.fromCodePoint(code));
/** Its value: Unicode puts the decimal digits of every script in runs of ten that begin with its zero. */
function digitValue(d: string): string {
	const code = d.codePointAt(0)!;
	let n = 0;
	while (isDigit(code - n - 1)) n++;
	return String(n % 10);
}

/** The digits of every script, and the Arabic and full-width separators, as ASCII (`validate::latin_digits` on the server). */
export function normalizeDigits(s: string): string {
	return s
		.replace(/(?![0-9])\p{Nd}/gu, digitValue)
		.replace(/[٫．]/g, '.') // decimal separators
		.replace(/[٬，]/g, ','); // thousands separators
}

/** Before an amount a person typed or a file brought: invisible, it stays with the text through every form, so "15.000" typed
 * is told from a stored quantity the app put into the field itself. */
const TYPED = '\u2060';
const bare = (s: string) => normalizeDigits(s).replaceAll(TYPED, '').trim();
export const asTyped = (input: string): string => TYPED + input.replaceAll(TYPED, '');

/** "1,500", or "15.000" typed (`asTyped`), where the app itself prints a decimal comma: fifteen hundred or one and a half, so it
 * is refused and never guessed. */
export function unclearAmount(input: string): boolean {
	const mark = input.includes(TYPED) ? '[.,]' : ',';
	return ['ru', 'es'].includes(i18n.locale) && new RegExp(`^-?[1-9]\\d{0,2}${mark}\\d{3}$`).test(bare(input));
}

/** Both readings of an unclear amount, each written so that it means only that. */
export function amountReadings(input: string): { typed: string; whole: string; part: string } {
	const typed = bare(input);
	const [int, decimals = ''] = typed.split(/[.,]/);
	const short = decimals.replace(/0{1,2}$/, '');
	return { typed, whole: int + decimals, part: `${int},${short.length === 3 ? short + '0' : short}` };
}

/** Grouped by thousands, or the Indian way (12,34,567), which many accountants here write. */
const GROUPED = /^[1-9]\d{0,2}(?:,\d{3})+$|^[1-9]\d?(?:,\d{2})+,\d{3}$/;
/** The digits of a whole number, bare or properly grouped by one kind of mark; else null. */
function wholeNumber(s: string): string | null {
	if (/^\d+$/.test(s)) return s;
	return new Set(s.match(/\D/g)).size === 1 && GROUPED.test(s.replace(/\D/g, ',')) ? s.replace(/\D/g, '') : null;
}

/** A typed or pasted amount as the server reads it ("1500.50"), however its thousands and decimals are written (docs/POS.md
 * "Amounts"). What is no number, or could be two, comes back as typed, with Latin digits, and is refused like other text. */
export function decimalInput(input: string): string {
	const text = bare(input);
	if (unclearAmount(input)) return input.includes(TYPED) ? asTyped(text) : text;
	const [, sign, typed] = /^(-?)(\d[\d.,\s]*)$/.exec(text) ?? [];
	// One point alone is the decimal point.
	if (!typed || /^\d+(?:\.\d+)?$/.test(typed)) return text;
	const body = typed.replace(/\s/g, ' ');
	const whole = wholeNumber(body);
	if (whole) return sign + whole;
	const [, int = '', mark, decimals = ''] = /^(.*)([.,])(\d+)$/.exec(body) ?? [];
	// A comma and three digits reads as thousands, so after an ungrouped "1500" it says nothing for sure ("0,500" does).
	const thousands = mark === ',' && decimals.length === 3 && int !== '0' && !int.includes('.');
	const units = mark && !int.includes(mark) && !thousands ? wholeNumber(int) : null;
	return units ? `${sign}${units}.${decimals}` : text;
}

/** A typed whole number from 0 to `max` as the server reads it, in Arabic digits too; null when it is none. */
export function wholeInput(input: string, max: number): string | null {
	const n = decimalInput(input);
	return /^\d+$/.test(n) && Number(n) <= max ? n : null;
}

export function parseDec(input: string | undefined | null): Dec | null {
	const str = decimalInput(input ?? '');
	if (!DEC_RE.test(str)) return null;
	const [int, frac = ''] = str.split('.');
	return { v: BigInt(int + frac), s: frac.length };
}

/** What `body`, about to be sent, holds at its amounts (`keys`: their names) that is no number: by field path, as the
 * server names its refusals. */
export function badAmounts(body: unknown, keys: string[], path = '', key = ''): Record<string, string> {
	if (body && typeof body === 'object') return Object.assign({}, ...Object.entries(body).map(([k, v]) => badAmounts(v, keys, path ? `${path}.${k}` : k, k)));
	return keys.includes(key) && typeof body === 'string' && body.trim() && !parseDec(body) ? { [path]: 'invalid_decimal' } : {};
}

const pow10 = (n: number) => 10n ** BigInt(n);

/** Exact statement totals can have different decimal scales. */
export function equalDecimals(a: string | null | undefined, b: string | null | undefined): boolean {
	const x = parseDec(a);
	const y = parseDec(b);
	return x !== null && y !== null && x.v * pow10(y.s) === y.v * pow10(x.s);
}

/** Round to 2 decimals, half away from zero. Returns cents. */
function round2(d: Dec): bigint {
	if (d.s <= 2) return d.v * pow10(2 - d.s);
	const div = pow10(d.s - 2);
	const neg = d.v < 0n;
	const abs = neg ? -d.v : d.v;
	let q = abs / div;
	if ((abs % div) * 2n >= div) q += 1n;
	return neg ? -q : q;
}

const mul = (a: Dec, b: Dec): Dec => ({ v: a.v * b.v, s: a.s + b.s });
const cents = (c: bigint): Dec => ({ v: c, s: 2 });

function units4(input?: string | null): bigint {
	const d = parseDec(input);
	return d ? (d.v * 10000n) / pow10(d.s) : 0n;
}

/** A quantity as typed, stopped at what is `left` of it. */
export function atMost(typed: string, left: string): string {
	const [a, b] = [parseDec(typed), parseDec(left)];
	return a && b && a.v * 10n ** BigInt(b.s) > b.v * 10n ** BigInt(a.s) ? left : typed;
}

/** Ordered or received quantity less what was already received or billed, to four decimal places. */
export function quantityLeft(total?: string | null, used?: string | null): string {
	const left = units4(total) - units4(used);
	if (left <= 0n) return '0';
	const fraction = (left % 10000n).toString().padStart(4, '0').replace(/0+$/, '');
	return String(left / 10000n) + (fraction ? '.' + fraction : '');
}

/** Format cents as a plain decimal string with 2 decimals ("-12.50"). */
export function fmtCents(c: bigint): string {
	const neg = c < 0n;
	const abs = neg ? -c : c;
	const frac = (abs % 100n).toString().padStart(2, '0');
	return `${neg ? '-' : ''}${abs / 100n}.${frac}`;
}

/** `a / b` rounded half away from zero to 4 decimals (both positive), exactly as the server converts prices. */
export function divRound4(a: string, b: string): string {
	const x = parseDec(a);
	const y = parseDec(b);
	if (!x || !y || x.v < 0n || y.v <= 0n) return '';
	const n = x.v * 10n ** BigInt(y.s + 4);
	const d = y.v * 10n ** BigInt(x.s);
	let q = n / d;
	if ((n % d) * 2n >= d) q += 1n;
	const str = q.toString().padStart(5, '0');
	return `${str.slice(0, -4)}.${str.slice(-4)}`;
}

/** Deemed goods use cost. A service, including a mixed line, needs the VAT-bearing costs calculation. */
export function deemedPrice(type: Line['item_type'], cost: string | null | undefined, currency: string, rate?: string | null): string {
	return type === 'G' ? catalogueCost(cost, currency, rate) : '';
}

/** The catalogue holds cost in AED, even when its selling price uses another currency. */
export function catalogueCost(cost: string | null | undefined, currency: string, rate?: string | null): string {
	if (!cost) return '';
	return currency.trim().toUpperCase() === 'AED' ? cost : divRound4(cost, rate ?? '');
}

// A unit price can be less than a fils. Amounts and VAT on the same document still use two decimals.
const priceFormat = new Intl.NumberFormat('en-AE', { minimumFractionDigits: 2, maximumFractionDigits: 4 });
export const printedPrice = (price: string): string => priceFormat.format(Number(price));

/** Remove the saved manual part from a calculated VAT adjustment. */
export function automaticAdjustment(total: string, manual?: string): string {
	return fmtCents(round2(parseDec(total) ?? ZERO) - round2(parseDec(manual) ?? ZERO));
}

/** Box 7 corrects the customs prefill to the imports in the books. */
export function importDifference(recorded: BoxFigure, prefill: BoxFigure): BoxFigure | null {
	if (!prefill.amount.trim() && !prefill.vat.trim()) return null;
	const diff = (key: keyof BoxFigure) => {
		const value = parseDec(prefill[key].trim() || '0');
		const books = parseDec(recorded[key]);
		return value && value.s <= 2 && books ? fmtCents(round2(books) - round2(value)) : null;
	};
	const amount = diff('amount');
	const vat = diff('vat');
	return amount && vat ? { amount, vat } : null;
}

export function rateOf(cat: TaxCategory): string | null {
	if (cat === 'S' || cat === 'AE' || cat === 'N') return '5';
	if (cat === 'Z') return '0';
	return null;
}

const ZERO: Dec = { v: 0n, s: 0 };

/** Line net amount in cents (gross − discount). Invalid input counts as zero. */
export function lineNet(line: Pick<Line, 'quantity' | 'unit_price' | 'discount_percent' | 'rounding'>): bigint {
	const gross = round2(mul(parseDec(line.quantity) ?? ZERO, parseDec(line.unit_price) ?? ZERO));
	const pct = parseDec(line.discount_percent) ?? ZERO;
	// gross × pct / 100: dividing by 100 is two more decimal places of scale
	const discount = round2({ v: gross * pct.v, s: 2 + pct.s + 2 });
	// The fils of a progress certificate's line (docs/SALES-ORDERS.md "Progress billing").
	return gross - discount + round2(parseDec(line.rounding) ?? ZERO);
}

/** VAT actually charged on the document: S at 5%, everything else (incl. reverse charge) 0. */
function chargedRate(cat: TaxCategory): bigint {
	return cat === 'S' ? 5n : 0n;
}

const taxOf = (netCents: bigint, cat: TaxCategory): bigint =>
	round2({ v: netCents * chargedRate(cat), s: 4 });

/** VAT on the profit margin of a margin-scheme line, in cents: the margin (net − quantity × purchase price) is
 * VAT-inclusive, so the VAT is 5/105 of it, and a sale at a loss owes none (Executive Regulation Art. 29(4); FTA
 * guide VATGPM1 4.3). Mirrors `calc::margin_vat` on the server. */
export function marginVat(netCents: bigint, quantity: string, purchasePrice: string | undefined): bigint {
	const cost = round2(mul(parseDec(quantity) ?? ZERO, parseDec(purchasePrice) ?? ZERO));
	const margin = netCents - cost;
	return margin > 0n ? (margin * 10n + 105n) / 210n : 0n; // margin × 5/105, half up
}

export function computeTotals(
	lines: Line[],
	payments: Pick<Payment, 'amount'>[] = [],
	exchangeRate?: string,
	currency = 'AED',
	adjustments: Adjustment[] = []
): Totals {
	const fx = currency === 'AED' ? { v: 1n, s: 0 } : (parseDec(exchangeRate) ?? { v: 1n, s: 0 });
	const aed = (c: bigint) => round2(mul(cents(c), fx));

	const groups = new Map<string, { category: TaxCategory; rate: string | null; taxable: bigint }>();
	const lineOut: Totals['lines'] = [];
	let net = 0n;
	let margin = 0n;
	let marginAed = 0n;

	for (const line of lines) {
		const n = lineNet(line);
		if (line.tax_category === 'N') {
			const m = marginVat(n, line.quantity, line.purchase_price);
			margin += m;
			marginAed += aed(m);
		}
		const tax = taxOf(n, line.tax_category);
		net += n;
		lineOut.push({ net: fmtCents(n), tax: fmtCents(tax), net_aed: fmtCents(aed(n)), tax_aed: fmtCents(aed(tax)) });
		const rate = rateOf(line.tax_category);
		const key = `${line.tax_category}|${rate}`;
		const g = groups.get(key) ?? { category: line.tax_category, rate, taxable: 0n };
		g.taxable += n;
		groups.set(key, g);
	}

	// Discounts and charges on the whole document change their category's taxable amount before its VAT is rounded
	// (`calc::compute_doc` on the server): an amount, or a percentage of that category's lines, before the retention left
	// off them.
	const linesOf = (cat: TaxCategory, beforeRetention?: boolean) =>
		lines.reduce((sum, l, i) => (l.tax_category === cat && !(beforeRetention && l.retention) ? sum + (parseDec(lineOut[i]!.net) ?? ZERO).v : sum), 0n);
	let allowances = 0n;
	let charges = 0n;
	const adjOut = adjustments.map((a) => {
		const base = a.amount ? null : linesOf(a.tax_category, a.before_retention);
		const amount = a.amount
			? round2(parseDec(a.amount) ?? ZERO)
			: round2({ v: (base ?? 0n) * (parseDec(a.percent) ?? ZERO).v, s: 2 + (parseDec(a.percent) ?? ZERO).s + 2 });
		if (a.charge) charges += amount;
		else allowances += amount;
		const key = `${a.tax_category}|${rateOf(a.tax_category)}`;
		const g = groups.get(key) ?? { category: a.tax_category, rate: rateOf(a.tax_category), taxable: 0n };
		g.taxable += a.charge ? amount : -amount;
		groups.set(key, g);
		return { amount: fmtCents(amount), base: base === null ? null : fmtCents(base) };
	});
	const exclusive = net - allowances + charges;

	let taxTotal = 0n;
	const breakdown = [...groups.values()].map((g) => {
		const tax = taxOf(g.taxable, g.category);
		taxTotal += tax;
		return { category: g.category, rate: g.rate, taxable: fmtCents(g.taxable), tax: fmtCents(tax) };
	});

	const inclusive = exclusive + taxTotal;
	const paid = payments.reduce((sum, p) => sum + round2(parseDec(p.amount) ?? ZERO), 0n);
	const due = inclusive - paid > 0n ? inclusive - paid : 0n;

	return {
		line_total: fmtCents(net),
		allowance_total: fmtCents(allowances),
		charge_total: fmtCents(charges),
		adjustments: adjOut,
		tax_exclusive: fmtCents(exclusive),
		tax_total: fmtCents(taxTotal),
		tax_inclusive: fmtCents(inclusive),
		paid: fmtCents(paid),
		due: fmtCents(due),
		breakdown,
		tax_total_aed: fmtCents(aed(taxTotal)),
		tax_inclusive_aed: fmtCents(aed(inclusive)),
		margin_vat: fmtCents(margin),
		margin_vat_aed: fmtCents(marginAed),
		lines: lineOut
	};
}

/** A category's VAT at its rate, as its lines add up to it: a credit note's rounding difference has a row of its own. */
export function categoryVat(b: Totals['breakdown'][number], rounding?: string): string {
	return b.category === 'S' && rounding ? fmtCents(round2(parseDec(b.tax) ?? ZERO) - round2(parseDec(rounding) ?? ZERO)) : b.tax;
}

/** Whether a document's percentages are of its work before retention. The server marks them so; only a credit note of an
 * invoice issued before that keeps them unmarked, of what the retention left. */
export function beforeRetention(saved: { kind: string; lines: Line[]; adjustments?: Adjustment[] } | null | undefined): boolean {
	return saved?.kind !== 'credit_note' || !saved.lines.some((l) => l.retention) || !saved.adjustments?.some((a) => a.percent && !a.before_retention);
}

/** `amount × pct / 100`, rounded half away from zero to 2 decimals ("" for invalid input). */
export function percentOf(amount: string | undefined | null, pct: string | number): string {
	const a = parseDec(amount);
	const p = parseDec(String(pct));
	if (!a || !p) return '';
	return fmtCents(round2({ v: a.v * p.v, s: a.s + p.s + 2 }));
}

/** Sum of decimal strings as a 2-decimal string; invalid entries count as zero. */
export function sumAmounts(values: (string | null | undefined)[]): string {
	return fmtCents(values.reduce((acc, v) => acc + round2(parseDec(v) ?? ZERO), 0n));
}

/** Twelve budget amounts in fils, with any remainder in the final month. */
export function spreadAnnual(input: string): string[] | null {
	const total = parseDec(input);
	if (!total || total.s > 2) return null;
	const fils = round2(total);
	const each = fils / 12n;
	const last = fils - each * 11n;
	const limit = 100_000_000_000_000n; // Same monthly limit as budgets.rs.
	if (last < -limit || last > limit) return null;
	return Array.from({ length: 12 }, (_, i) => fmtCents(i === 11 ? last : each));
}

/** A foreign purchase may need four places to keep 5% exact until conversion to AED (VATP004). */
export function purchaseVatDp(currency: string, treatment: string, customs = 'reverse_charge'): number {
	return currency !== 'AED' && (treatment === 'reverse_charge' || (treatment === 'import_goods' && customs === 'reverse_charge')) ? 4 : 2;
}

function vatAmount(units: bigint): string {
	const digits = (units < 0n ? -units : units).toString().padStart(5, '0');
	return (units < 0n ? '-' : '') + digits.slice(0, -4) + '.' + digits.slice(-4).replace(/0{1,2}$/, '');
}

export function sumPurchaseVat(values: string[]): string {
	return vatAmount(values.reduce((sum, v) => sum + units4(v), 0n));
}

/** Mirror ExpenseData::totals. Residual VAT is apportioned in the return (Executive Regulation Art. 55). */
export function recoverableVatAed(lines: { vat_amount: string; recoverable_percent: string; attribution?: string }[], exchangeRate: string): string {
	const fx = parseDec(exchangeRate);
	if (!fx || fx.v <= 0n) return '';
	let total = 0n;
	for (const line of lines) {
		if (line.attribution === 'exempt' || line.attribution === 'residual') continue;
		const vat = parseDec(line.vat_amount || '0');
		const pct = parseDec(line.recoverable_percent);
		if (!vat || !pct) return '';
		total += round2({ v: round2(mul(vat, fx)) * pct.v, s: pct.s + 4 });
	}
	return fmtCents(total);
}

export function selfAssessedVatAed(net: string, exchangeRate: string): string {
	const n = parseDec(net);
	const fx = parseDec(exchangeRate);
	return n && fx && fx.v > 0n ? fmtCents(round2(mul(mul(n, fx), { v: 5n, s: 2 }))) : '';
}

/** Suggested VAT for a purchase: 5% when charged or self-assessed (reverse charge, imports), otherwise 0. Goods
 * under a customs suspension carry no VAT until released. */
export function suggestVat(net: string, treatment: string, customs = 'reverse_charge', currency = 'AED', importValue = ''): string {
	// Goods declared at customs are taxed on their import value (customs value with duties), when given.
	const base = treatment === 'import_goods' && importValue ? decimalInput(importValue) : net;
	if (purchaseVatDp(currency, treatment, customs) === 4) {
		const n = parseDec(base);
		return n ? vatAmount(round2(n) * 5n) : '';
	}
	const vat = ['standard', 'reverse_charge', 'import_goods'].includes(treatment) && !(treatment === 'import_goods' && customs === 'suspended');
	return vat ? percentOf(base, 5) : '0.00';
}

/** The net of a purchase paid in one amount (a bank line): 5/105 of it is VAT where the supplier charged it. */
export function netOfTotal(total: string, treatment: string): string {
	const cents = BigInt(Math.round(Number(total) * 100));
	return fmtCents(treatment === 'standard' ? cents - marginVat(cents, '1', '0') : cents);
}

/**
 * What designated zones say a line's VAT category is (Decree-Law Art. 51; Executive Regulation Art. 30(3) and 51;
 * docs/TAX-FILING.md "Designated zones"), with the reason to show: `null` when no zone is involved. Services are taxed
 * as in the State; goods between two zones are out of scope while they stay under customs control (consumed in the
 * zone, 5%); goods moved into a zone are no export; goods leaving a zone for the mainland are the importer's to account
 * for, so out of scope only when the customer imports them. The user keeps the last word.
 */
export function suggestCategory(
	sellerZone: boolean,
	buyer: { zone: boolean; abroad: boolean },
	itemType: string
): { category: TaxCategory; reason: 'export' | 'services' | 'zone_to_zone' | 'mainland_to_zone' | 'zone_to_mainland' } | null {
	if (!sellerZone && !buyer.zone) return null;
	const goods = itemType !== 'S';
	if (buyer.abroad) return goods ? { category: 'Z', reason: 'export' } : null;
	if (!goods) return { category: 'S', reason: 'services' };
	if (sellerZone && buyer.zone) return { category: 'O', reason: 'zone_to_zone' };
	return { category: 'S', reason: buyer.zone ? 'mainland_to_zone' : 'zone_to_mainland' };
}

type RetentionPart = { category: TaxCategory; exemption_code?: string; cents: bigint };

/** What retention withholds of the work a document certifies (`invoices::withheld` on the server): its percent of the
 * lines' net (advance deductions, retention lines and releases not counted), rounded, at most its cap; in cents, per tax
 * category and exemption reason using rounded cumulative shares (`invoices::retention_lines`). */
export function retentionParts(lines: Line[], r: { percent: string; cap?: string } | undefined | null): RetentionPart[] {
	const pct = parseDec(r?.percent);
	if (!r || !pct || pct.v <= 0n) return [];
	const base: RetentionPart[] = [];
	for (const l of lines) {
		if (l.deposit_id || l.retention || l.retention_of) continue;
		const category = l.tax_category;
		const exemption_code = category === 'E' ? l.exemption_code : undefined;
		const part = base.find((p) => p.category === category && p.exemption_code === exemption_code);
		if (part) part.cents += lineNet(l);
		else base.push({ category, exemption_code, cents: lineNet(l) });
	}
	const parts = base.filter((part) => part.cents > 0n);
	const whole = parts.reduce((s, part) => s + part.cents, 0n);
	let total = round2({ v: whole * pct.v, s: 2 + pct.s + 2 });
	const cap = parseDec(r.cap);
	if (cap && round2(cap) < total) total = round2(cap);
	let running = 0n;
	let given = 0n;
	return parts.flatMap((part) => {
		running += part.cents;
		const cumulative = (2n * total * running + whole) / (2n * whole); // half up
		const cents = cumulative - given;
		given = cumulative;
		return cents > 0n ? [{ ...part, cents }] : [];
	});
}
