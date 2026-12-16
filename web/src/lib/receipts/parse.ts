// On-device receipt understanding: turns OCR text into the same raw shape the cloud AI returns
// (see backend `expenses::extract_schema`). Pure functions, no browser APIs, unit-tested.
import { isTrn } from '../validators.ts';
import { suggestVat, sumAmounts } from '../calc.ts';
import { uaeToday } from '../dates.ts';

export type Treatment = 'standard' | 'zero' | 'exempt' | 'out_of_scope' | 'reverse_charge' | 'import_goods';
export type Confidence = 'high' | 'medium' | 'low';
export type Issue =
	| 'unreadable'
	| 'trn_missing'
	| 'date_missing'
	| 'total_missing'
	| 'totals_mismatch'
	| 'vat_not_5'
	| 'vat_derived'
	| 'reverse_charge_guess'
	| 'no_vat_found'
	| 'pages_missing';

export type RawReceipt = {
	supplier_name: string | null;
	supplier_trn: string | null;
	supplier_country: string | null;
	document_number: string | null;
	date: string | null;
	description: string | null;
	currency: string | null;
	net_amount: string | null;
	vat_amount: string | null;
	total_amount: string | null;
	treatment: Treatment | null;
	category: string | null;
	confidence: Confidence;
	issues: Issue[];
};

/** Arabic-Indic and Extended Arabic-Indic digits → ASCII. */
export function normalizeDigits(s: string): string {
	return s
		.replace(/[٠-٩]/g, (d) => String(d.charCodeAt(0) - 0x660))
		.replace(/[۰-۹]/g, (d) => String(d.charCodeAt(0) - 0x6f0))
		.replace(/٫/g, '.') // Arabic decimal separator
		.replace(/٬/g, ','); // Arabic thousands separator
}

// Amounts as integer fils (1/100 AED) to avoid float drift.
const toFils = (whole: string, frac: string) => BigInt(whole.replace(/[.,\s]/g, '')) * 100n + BigInt(frac.padEnd(2, '0').slice(0, 2));
export const fmt = (f: bigint) => `${f < 0n ? '-' : ''}${(f < 0n ? -f : f) / 100n}.${String((f < 0n ? -f : f) % 100n).padStart(2, '0')}`;

/** Monetary amounts on a line. Two decimals are required unless a currency marker is adjacent. */
export function amountsIn(line: string): bigint[] {
	const out: bigint[] = [];
	const withDecimals = /(?<![\d.,])(\d{1,3}(?:[,.\s]\d{3})+|\d+)[.,](\d{2})(?![\d%])/g;
	for (const m of line.matchAll(withDecimals)) {
		const after = line.slice(m.index! + m[0].length).trimStart();
		if (after.startsWith('%')) continue;
		out.push(toFils(m[1], m[2]));
	}
	if (out.length) return out;
	const withCurrency = /(?:AED|Dhs?\.?|DHS|درهم)\s*(\d{1,3}(?:,\d{3})+|\d+)(?![\d.,%])|(\d{1,3}(?:,\d{3})+|\d+)\s*(?:AED|Dhs?\b|DHS|درهم)/gi;
	for (const m of line.matchAll(withCurrency)) out.push(toFils(m[1] ?? m[2], '00'));
	return out;
}

const TOTAL_RE =
	/grand\s*total|total\s*amount|total\s*due|amount\s*due|net\s*payable|amount\s*payable|total\s*(?:incl|inclusive|with)|balance\s*due|\btotal\b|الإجمالي|المجموع|المبلغ المستحق/i;
const TOTAL_EXCLUDE =
	/sub\s*-?\s*total|total\s*(?:qty|quantity|items?|discount|savings|vat|tax|excl|exclusive|before|net|taxable|without)|items?\s*count|المجموع الفرعي/i;
const NET_RE =
	/sub\s*-?\s*total|net\s*amount|taxable\s*(?:amount|value|supplies)|total\s*(?:excl|exclusive|before\s*(?:vat|tax)|without\s*vat)|amount\s*(?:excl|before)|net\s*total|المبلغ الخاضع|قبل الضريبة|المجموع الفرعي/i;
const VAT_RE = /\bvat\b|\btax\b|ضريبة القيمة المضافة|القيمة المضافة|الضريبة/i;
const VAT_EXCLUDE = /\btrn\b|reg(?:istration)?|number|\bno\b|incl|excl|exclusive|before|taxable|invoice|الرقم/i;
const TRN_LABEL = /\btrn\b|tax\s*reg|vat\s*(?:reg|no|number|#)|tax\s*(?:id|no|number)|الرقم الضريبي|رقم التسجيل الضريبي/i;
const BUYER_RE = /customer|buyer|bill\s*to|client|sold\s*to|العميل|المشتري/i;
const DATE_LABEL = /\b(?:invoice|bill|issue|tax\s*invoice|receipt|transaction|txn)?\s*date\b|dated|التاريخ/i;
const DUE_LABEL = /due\s*date|period|from|until|expiry|valid/i;
const DOCNO_RE =
	/(?:tax\s*invoice|invoice|inv|receipt|rcpt|bill|document|doc|ref(?:erence)?|order|transaction|trx|txn)\s*(?:no\.?|num(?:ber)?|#|:)\s*[:#.]?\s*([A-Z0-9][A-Z0-9\-/]{2,30})/i;
const DOCNO_AR = /رقم\s*(?:الفاتورة|الإيصال)\s*[:#]?\s*([A-Z0-9][A-Z0-9\-/]{2,30})/i;
const HEADER_NOISE =
	/tax\s*invoice|simplified|^\s*invoice|receipt|welcome|thank|\btrn\b|tel\b|phone|fax|mobile|www\.|http|@|p\.?\s*o\.?\s*box|date|cashier|branch|store\s*(?:no|#)|\bvat\b|فاتورة|إيصال/i;

const MERCHANTS: [RegExp, string, string][] = [
	[/\bdewa\b|dubai electricity|\bsewa\b|sharjah electricity|\baddc\b|\baadc\b|\bfewa\b|etihad water|\btaqa\b/i, 'utilities', 'Electricity & water'],
	[/etisalat|\be&\s|emirates integrated|virgin mobile|\bdu\s+(?:telecom|mobile)/i, 'utilities', 'Telecom & internet'],
	[/\benoc\b|\badnoc\b|emarat|\beppco\b|petrol|diesel|\bfuel\b/i, 'travel', 'Fuel'],
	[/\bsalik\b|\brta\b|parkin|parking|careem|\buber\b|taxi|metro/i, 'travel', 'Transport'],
	[/emirates airline|flydubai|etihad airways|air arabia|airline|hotel|marriott|hilton|hyatt|booking\.com/i, 'travel', 'Travel'],
	[/restaurant|\bcaf[eé]\b|coffee|bistro|grill|kitchen|pizza|burger|starbucks|costa|tim hortons|mcdonald|\bkfc\b|bakery|catering|eatery/i, 'entertainment', 'Meals & hospitality'],
	[/stationery|\bjarir\b|office\s*(?:supplies|depot)|printing|toner/i, 'office', 'Office supplies'],
	[/microsoft|google|adobe|amazon web services|\baws\b|zoom|slack|atlassian|github|openai|anthropic|notion|dropbox/i, 'software', 'Software subscription'],
	[/carrefour|\blulu\b|spinneys|choithrams|union coop|waitrose|grandiose|supermarket|hypermarket|\bnesto\b/i, 'office', 'Supplies'],
	[/advertis|marketing|meta platforms|google ads|linkedin/i, 'marketing', 'Advertising'],
	[/advocates|law firm|legal consult|auditors?|chartered accountants|consultancy/i, 'professional_fees', 'Professional services'],
	[/\bbank\b.*(?:charge|fee|commission)/i, 'bank_charges', 'Bank charges']
];

const MONTHS = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'];

function iso(y: number, m: number, d: number, today: string): string | null {
	if (y < 100) y += 2000;
	if (m < 1 || m > 12 || d < 1 || d > 31) return null;
	const date = new Date(Date.UTC(y, m - 1, d));
	if (date.getUTCMonth() !== m - 1) return null; // 31 Feb and friends
	const s = date.toISOString().slice(0, 10);
	const max = new Date(Date.parse(today) + 3 * 86400000).toISOString().slice(0, 10);
	return y >= 2015 && s <= max ? s : null;
}

/** All plausible dates on a line, UAE order (day first) unless the numbers rule it out. */
export function datesIn(line: string, today: string): string[] {
	const out: string[] = [];
	for (const m of line.matchAll(/\b(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})\b/g)) {
		const v = iso(+m[1], +m[2], +m[3], today);
		if (v) out.push(v);
	}
	for (const m of line.matchAll(/\b(\d{1,2})[-/.](\d{1,2})[-/.](\d{4}|\d{2})\b/g)) {
		const [a, b, y] = [+m[1], +m[2], +m[3]];
		const v = b > 12 && a <= 12 ? iso(y, a, b, today) : iso(y, b, a, today);
		if (v) out.push(v);
	}
	const mon = MONTHS.join('|');
	for (const m of line.matchAll(new RegExp(`\\b(\\d{1,2})(?:st|nd|rd|th)?[\\s\\-.,]*(${mon})[a-z]*\\.?[\\s\\-.,]*(\\d{4}|\\d{2})\\b`, 'gi'))) {
		const v = iso(+m[3], MONTHS.indexOf(m[2].toLowerCase().slice(0, 3)) + 1, +m[1], today);
		if (v) out.push(v);
	}
	for (const m of line.matchAll(new RegExp(`\\b(${mon})[a-z]*\\.?\\s+(\\d{1,2}),?\\s+(\\d{4})\\b`, 'gi'))) {
		const v = iso(+m[3], MONTHS.indexOf(m[1].toLowerCase().slice(0, 3)) + 1, +m[2], today);
		if (v) out.push(v);
	}
	return out;
}

/** Fix common OCR confusions inside a run that should be digits (TRN after its label). */
const digitize = (s: string) => s.replace(/[Oo]/g, '0').replace(/[Il|!]/g, '1').replace(/S/g, '5').replace(/B/g, '8');

export function trnsIn(line: string): string[] {
	const candidates = [line];
	const label = line.match(TRN_LABEL);
	if (label) candidates.unshift(digitize(line.slice(label.index! + label[0].length)));
	const out: string[] = [];
	for (const c of candidates) {
		for (const m of c.matchAll(/(?:\d[\s-]?){14}\d/g)) {
			const digits = m[0].replace(/\D/g, '');
			if (isTrn(digits) && !out.includes(digits)) out.push(digits);
		}
	}
	return out;
}

function lastAmount(lines: string[], i: number): bigint | null {
	const here = amountsIn(lines[i]);
	if (here.length) return here[here.length - 1];
	// Two-column layouts: the amount may be on the next line on its own.
	const next = lines[i + 1];
	if (next && !/[a-z]{3}/i.test(next.replace(/AED|Dhs?/gi, ''))) {
		const a = amountsIn(next);
		if (a.length) return a[a.length - 1];
	}
	return null;
}

/** The number of pages a document says it has ("Page 1 of 3", "Pg 2/3", "صفحة 1 من 3"), when it says so. */
export function statedPages(text: string): number | null {
	const t = normalizeDigits(text);
	const m = t.match(/\b(?:page|pg\.?)\s*(\d{1,3})\s*(?:of|\/)\s*(\d{1,3})\b/i) ?? t.match(/صفحة\s*(\d{1,3})\s*من\s*(\d{1,3})/);
	if (!m) return null;
	const [page, of] = [Number(m[1]), Number(m[2])];
	return page >= 1 && page <= of && of <= 500 ? of : null;
}

export function parseReceiptText(text: string, today = uaeToday()): RawReceipt {
	const lines = normalizeDigits(text)
		.split(/\r?\n/)
		// OCR of a photo scaled to 2400 px never makes longer lines; the amount regexes are quadratic on longer ones.
		.map((l) => l.replace(/\s+/g, ' ').trim().slice(0, 1000))
		.filter(Boolean);
	const issues: Issue[] = [];
	const letters = lines.join(' ').replace(/[^a-z؀-ۿ]/gi, '').length;
	if (letters < 15) issues.push('unreadable');

	// Supplier TRN: prefer a labelled one that is not the buyer's.
	let trn: string | null = null;
	for (const l of lines) {
		const found = BUYER_RE.test(l) ? [] : trnsIn(l);
		if (!found.length) continue;
		if (TRN_LABEL.test(l)) {
			trn = found[0];
			break;
		}
		trn ??= found[0];
	}

	// Date: a labelled invoice date first, then any date that is not a due/period date.
	let date: string | null = null;
	for (const pass of [0, 1]) {
		for (const l of lines) {
			if (pass === 0 ? !DATE_LABEL.test(l) || DUE_LABEL.test(l) : DUE_LABEL.test(l)) continue;
			const d = datesIn(l, today);
			if (d.length) {
				date = d[0];
				break;
			}
		}
		if (date) break;
	}

	let documentNumber: string | null = null;
	for (const l of lines) {
		const m = l.match(DOCNO_RE) ?? l.match(DOCNO_AR);
		if (m && !isTrn(m[1].replace(/\D/g, '')) && /\d/.test(m[1])) {
			documentNumber = m[1].replace(/[.:]+$/, '');
			break;
		}
	}

	// Supplier name: the first meaningful header line.
	const header = lines.slice(0, 8);
	const supplier =
		header.find((l) => /[a-z؀-ۿ]{3}/i.test(l) && !HEADER_NOISE.test(l) && !/^[\d\s\-+/.,:]+$/.test(l) && l.length <= 80) ?? null;

	// Amounts by role.
	let total: bigint | null = null;
	let net: bigint | null = null;
	let vat: bigint | null = null;
	let vatMentioned = false;
	lines.forEach((l, i) => {
		if (VAT_RE.test(l) && !TRN_LABEL.test(l)) vatMentioned = true;
		if (NET_RE.test(l)) {
			const a = lastAmount(lines, i);
			if (a !== null && net === null) net = a;
		} else if (VAT_RE.test(l) && !VAT_EXCLUDE.test(l) && !(TOTAL_RE.test(l) && !TOTAL_EXCLUDE.test(l))) {
			const a = lastAmount(lines, i);
			if (a !== null && vat === null) vat = a;
		} else if (TOTAL_RE.test(l) && !TOTAL_EXCLUDE.test(l)) {
			const a = lastAmount(lines, i);
			if (a !== null && (total === null || a > total)) total = a;
		}
	});
	if (total === null) {
		const all = lines.flatMap((l) => (TRN_LABEL.test(l) ? [] : amountsIn(l)));
		if (all.length) total = all.reduce((a, b) => (b > a ? b : a));
	}

	// Currency and treatment. A foreign reverse-charge notice is not evidence of tax included in the price.
	const all = lines.join(' ');
	const count = (re: RegExp) => (all.match(re) ?? []).length;
	const currencies: [string, number][] = [
		['AED', count(/\bAED\b|\bDhs?\b|\bDHS\b|درهم/gi)],
		['USD', count(/\bUSD\b|US\$|\$/g)],
		['EUR', count(/\bEUR\b|€/g)],
		['GBP', count(/\bGBP\b|£/g)],
		['SAR', count(/\bSAR\b/g)]
	];
	const currency = currencies[0][1] > 0 ? 'AED' : (currencies.slice(1).sort((a, b) => b[1] - a[1]).find(([, c]) => c > 0)?.[0] ?? 'AED');

	const reverse = currency !== 'AED' && !trn;

	// Reconcile: two of {net, vat, total} determine the third.
	let t = total as bigint | null;
	let n = net as bigint | null;
	let v = vat as bigint | null;
	if (t !== null && v !== null && n === null) n = t - v;
	else if (n !== null && v !== null && t === null) t = n + v;
	else if (t !== null && n !== null && v === null && t >= n) v = t - n;
	else if (t !== null && n === null && v === null) {
		if (!reverse && (vatMentioned || trn)) {
			n = (t * 100n + 52n) / 105n; // VAT-inclusive at 5%, rounded
			v = t - n;
			issues.push('vat_derived');
		} else {
			n = t;
			v = 0n;
		}
	}
	let consistent = false;
	if (t !== null && n !== null && v !== null) {
		const diff = n + v - t;
		consistent = diff >= -2n && diff <= 2n;
		if (!consistent) issues.push('totals_mismatch');
		const expected = (n * 5n + 50n) / 100n;
		if (v > 0n && (v - expected > 5n || expected - v > 5n)) issues.push('vat_not_5');
	}
	if (t === null) issues.push('total_missing');
	if (!date) issues.push('date_missing');

	let treatment: Treatment;
	if (reverse) {
		treatment = 'reverse_charge';
		issues.push('reverse_charge_guess');
	} else if (v !== null && v > 0n) {
		treatment = 'standard';
		if (!trn) issues.push('trn_missing');
	} else {
		treatment = 'out_of_scope';
		issues.push('no_vat_found');
	}

	const merchant = MERCHANTS.find(([re]) => re.test([supplier ?? '', ...header].join(' ')));
	const score = (trn ? 2 : 0) + (date ? 1 : 0) + (t !== null ? 1 : 0) + (consistent ? 2 : 0) + (supplier ? 1 : 0) + (documentNumber ? 1 : 0);
	const confidence: Confidence = issues.includes('unreadable') ? 'low' : score >= 6 ? 'high' : score >= 3 ? 'medium' : 'low';

	return {
		supplier_name: supplier ? supplier.replace(/[\s.,:;|-]+$/, '') : null,
		supplier_trn: trn,
		supplier_country: trn || currency === 'AED' ? 'AE' : null,
		document_number: documentNumber,
		date,
		description: merchant?.[2] ?? null,
		currency,
		net_amount: n !== null ? fmt(n) : null,
		vat_amount: reverse && n !== null ? suggestVat(fmt(n), treatment, undefined, currency) : v !== null ? fmt(v) : null,
		total_amount: t !== null ? fmt(t) : null,
		treatment,
		category: merchant?.[1] ?? 'other',
		confidence,
		issues: [...new Set(issues)]
	};
}

export type ReceiptSuggestion = {
	suggestion: Record<string, string>;
	confidence: Confidence;
	issues: Issue[];
};

const TREATMENTS: Treatment[] = ['standard', 'zero', 'exempt', 'out_of_scope', 'reverse_charge', 'import_goods'];
const CATEGORIES = ['cost_of_sales', 'rent', 'utilities', 'salaries', 'travel', 'entertainment', 'vehicles', 'professional_fees', 'software', 'marketing', 'office', 'bank_charges', 'other', 'employee_benefits'];

/** Keeps only fields that pass the same rules as manual input (the server re-checks them anyway). */
export function toSuggestion(raw: Partial<RawReceipt>): ReceiptSuggestion {
	const s: Record<string, string> = {};
	const str = (v: unknown, max: number) => (typeof v === 'string' && v.trim() ? v.trim().slice(0, max) : null);
	const dec = (v: unknown) => {
		const t = typeof v === 'string' ? v.replace(/,/g, '').trim() : '';
		return /^\d+(\.\d{1,2})?$/.test(t) ? sumAmounts([t]) : null;
	};
	const put = (k: string, v: string | null) => v !== null && (s[k] = v);
	put('supplier_name', str(raw.supplier_name, 200));
	const trn = str(raw.supplier_trn, 40)?.replace(/[\s-]/g, '') ?? null;
	put('supplier_trn', trn && isTrn(trn) ? trn : null);
	const country = str(raw.supplier_country, 2)?.toUpperCase() ?? null;
	put('supplier_country', country && /^[A-Z]{2}$/.test(country) ? country : null);
	put('document_number', str(raw.document_number, 100));
	put('date', str(raw.date, 10) && /^\d{4}-\d{2}-\d{2}$/.test(raw.date!) && !Number.isNaN(Date.parse(raw.date!)) ? raw.date! : null);
	put('description', str(raw.description, 500));
	const cur = str(raw.currency, 3)?.toUpperCase() ?? null;
	put('currency', cur && /^[A-Z]{3}$/.test(cur) ? cur : null);
	const [net, vat, total] = [dec(raw.net_amount), dec(raw.vat_amount), dec(raw.total_amount)];
	put('treatment', raw.treatment && TREATMENTS.includes(raw.treatment) ? raw.treatment : null);
	// A receipt shows the supplier's charge. The buyer calculates reverse charge separately.
	if (s.treatment === 'reverse_charge' || s.treatment === 'import_goods') {
		const paid = net ?? total;
		put('net_amount', paid);
		if (paid) put('vat_amount', suggestVat(paid, s.treatment, undefined, s.currency));
	} else {
		put('net_amount', net ?? (total && vat ? sumAmounts([total, '-' + vat]) : null));
		put('vat_amount', vat);
	}
	const category = raw.category && CATEGORIES.includes(raw.category) ? raw.category : null;
	put('category', category);
	if (category === 'entertainment' || category === 'vehicles' || category === 'employee_benefits') s.recoverable_percent = '0'; // blocked input tax
	return { suggestion: s, confidence: raw.confidence ?? 'low', issues: raw.issues ?? [] };
}
