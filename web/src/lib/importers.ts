// CSV import from other apps (Zoho Books, QuickBooks, Xero, spreadsheets): parsing, header auto-mapping
// and value normalisation. Pure functions; the server validates every row again.
import { sumAmounts } from './calc.ts';
import { countryCode } from './countries.ts';
import type { CustomerInput, Emirate, ExpenseInput } from './types.ts';

export type CsvRow = { line: number; cells: string[] };
export type Csv = { headers: string[]; rows: CsvRow[] };

function detectDelimiter(text: string): string {
	let commas = 0;
	let semis = 0;
	let quoted = false;
	for (const ch of text) {
		if (ch === '"') quoted = !quoted;
		else if (!quoted && (ch === '\n' || ch === '\r')) break;
		else if (!quoted && ch === ',') commas++;
		else if (!quoted && ch === ';') semis++;
	}
	return semis > commas ? ';' : ',';
}

/** RFC 4180: quoted fields, "" escapes, newlines inside quotes, `,` or `;` auto-detected, BOM stripped. */
export function parseCsv(input: string): Csv {
	const text = input.replace(/^\uFEFF/, '');
	const delim = detectDelimiter(text);
	const records: CsvRow[] = [];
	let cells: string[] = [];
	let cell = '';
	let quoted = false;
	let line = 1;
	let start = 1;
	const endRecord = () => {
		cells.push(cell);
		if (cells.some((c) => c.trim() !== '')) records.push({ line: start, cells });
		cells = [];
		cell = '';
	};
	for (let i = 0; i < text.length; i++) {
		const ch = text[i];
		if (quoted) {
			if (ch === '"' && text[i + 1] === '"') {
				cell += '"';
				i++;
			} else if (ch === '"') quoted = false;
			else {
				if (ch === '\n') line++;
				cell += ch;
			}
		} else if (ch === '"' && cell === '') quoted = true;
		else if (ch === delim) {
			cells.push(cell);
			cell = '';
		} else if (ch === '\n' || ch === '\r') {
			if (ch === '\r' && text[i + 1] === '\n') i++;
			endRecord();
			line++;
			start = line;
		} else cell += ch;
	}
	if (cell !== '' || cells.length) endRecord();
	const [head, ...rows] = records;
	return { headers: (head?.cells ?? []).map((h) => h.trim()), rows };
}

const norm = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, '');

export const SYNONYMS = {
	customers: {
		name: ['displayname', 'contactname', 'customername', 'name', 'customer', 'fullname'],
		legal_name: ['companyname', 'company', 'legalname', 'businessname', 'organisation', 'organization'],
		email: ['email', 'emailid', 'emailaddress', 'primaryemail'],
		phone: ['phone', 'mobile', 'workphone', 'mobilephone', 'phonenumber', 'telephone'],
		trn: ['trn', 'taxregistrationnumber', 'vatnumber', 'taxnumber', 'taxid', 'vatregistrationnumber'],
		street: ['billingaddress', 'billingstreet', 'address', 'addressline1', 'poaddressline1', 'street', 'billingaddressline1'],
		city: ['billingcity', 'city', 'pocity'],
		region: ['billingstate', 'state', 'region', 'emirate', 'poregion', 'province'],
		country: ['billingcountry', 'country', 'pocountry'],
		postal_code: ['billingcode', 'zip', 'zipcode', 'postalcode', 'popostalcode', 'postcode']
	},
	expenses: {
		date: ['date', 'expensedate', 'billdate', 'invoicedate', 'transactiondate', 'txndate'],
		supplier_name: ['vendor', 'vendorname', 'supplier', 'suppliername', 'payee', 'merchant', 'contact', 'contactname'],
		supplier_trn: ['vendortrn', 'suppliertrn', 'trn', 'taxregistrationnumber', 'vatnumber', 'taxnumber'],
		document_number: ['reference', 'referencenumber', 'ref', 'billnumber', 'billno', 'invoicenumber', 'invoiceno', 'documentnumber'],
		description: ['description', 'memo', 'notes', 'details', 'account', 'expenseaccount', 'item'],
		net: ['subtotal', 'net', 'netamount', 'amountexclvat', 'amountbeforetax', 'amount', 'expenseamount'],
		vat: ['vat', 'vatamount', 'tax', 'taxamount'],
		total: ['total', 'totalamount', 'gross', 'grosstotal', 'amountinclvat'],
		currency: ['currency', 'currencycode']
	}
} as const;

export type ImportKind = keyof typeof SYNONYMS;
export type Mapping = Record<string, number>; // field → column index, -1 = not mapped

/** Maps each field to the first unused column whose header matches a synonym (in priority order). */
export function autoMap(headers: string[], kind: ImportKind): Mapping {
	const normalized = headers.map(norm);
	const used = new Set<number>();
	const out: Mapping = {};
	for (const [field, names] of Object.entries(SYNONYMS[kind])) {
		out[field] = -1;
		for (const n of names as readonly string[]) {
			const i = normalized.findIndex((h, idx) => h === n && !used.has(idx));
			if (i >= 0) {
				out[field] = i;
				used.add(i);
				break;
			}
		}
	}
	return out;
}

export type DateFormat = 'DMY' | 'MDY' | 'YMD';

/** Normalises a date to YYYY-MM-DD; `fmt` decides how ambiguous dd/mm vs mm/dd input is read. */
export function normDate(input: string, fmt: DateFormat): string | null {
	const s = input.trim().replace(/[T ].*$/, '');
	let y: string;
	let mo: string;
	let d: string;
	const iso = s.match(/^(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})$/);
	const other = s.match(/^(\d{1,2})[-/.](\d{1,2})[-/.](\d{2}|\d{4})$/);
	if (iso) [, y, mo, d] = iso;
	else if (other) {
		const [, a, b, c] = other;
		y = c.length === 2 ? `20${c}` : c;
		[mo, d] = fmt === 'MDY' ? [a, b] : [b, a];
	} else return null;
	const date = new Date(Date.UTC(Number(y), Number(mo) - 1, Number(d)));
	if (date.getUTCFullYear() !== Number(y) || date.getUTCMonth() !== Number(mo) - 1 || date.getUTCDate() !== Number(d)) return null;
	return `${y}-${mo.padStart(2, '0')}-${d.padStart(2, '0')}`;
}

/** "1,234.56", "1.234,56", "AED 99", "(12.5)" → plain decimal with 2 places, rounded half away from zero. */
export function normDecimal(input: string): string | null {
	let s = input.trim();
	const negative = /^\(.*\)$/.test(s) || s.startsWith('-');
	s = s.replace(/[^\d.,]/g, '');
	if (!s) return null;
	const dot = s.lastIndexOf('.');
	const comma = s.lastIndexOf(',');
	if (dot >= 0 && comma >= 0) s = comma > dot ? s.replace(/\./g, '').replace(',', '.') : s.replace(/,/g, '');
	else if (comma >= 0) {
		const decimals = s.length - comma - 1;
		s = s.split(',').length === 2 && decimals > 0 && decimals <= 2 ? s.replace(',', '.') : s.replace(/,/g, '');
	}
	if (!/^\d+(\.\d+)?$/.test(s)) return null;
	return sumAmounts([negative ? `-${s}` : s]);
}

const EMIRATE_NAMES: Record<string, Emirate> = {
	abudhabi: 'AUH', auh: 'AUH', dubai: 'DXB', dxb: 'DXB', sharjah: 'SHJ', shj: 'SHJ', ajman: 'AJM', ajm: 'AJM',
	ummalquwain: 'UAQ', ummalqaiwain: 'UAQ', uaq: 'UAQ', rasalkhaimah: 'RAK', rak: 'RAK', fujairah: 'FUJ', fuj: 'FUJ'
};
export const emirateCode = (s: string | undefined): Emirate | undefined => EMIRATE_NAMES[norm(s ?? '')];

const cellOf = (cells: string[], map: Mapping) => (field: string) => (map[field] >= 0 ? (cells[map[field]] ?? '').trim() : '');
const opt = (s: string) => s || undefined;
const minus = (a: string, b: string) => sumAmounts([a, b.startsWith('-') ? b.slice(1) : `-${b}`]);

export function mapCustomer(cells: string[], map: Mapping): CustomerInput {
	const get = cellOf(cells, map);
	const legal = get('legal_name');
	const rawCountry = get('country');
	const country = countryCode(rawCountry) ?? (rawCountry ? rawCountry : 'AE');
	const ae = country === 'AE';
	return {
		kind: legal ? 'business' : 'individual',
		name: get('name') || legal,
		legal_name: opt(legal),
		trn: opt(get('trn').replace(/\D/g, '')),
		email: opt(get('email').toLowerCase()),
		phone: opt(get('phone').replace(/[\s()-]/g, '')),
		address: {
			street: get('street'),
			city: get('city'),
			country,
			emirate: ae ? (emirateCode(get('region')) ?? emirateCode(get('city'))) : undefined,
			region: ae ? undefined : opt(get('region')),
			postal_code: opt(get('postal_code'))
		}
	};
}

export function mapExpense(cells: string[], map: Mapping, fmt: DateFormat): ExpenseInput {
	const get = cellOf(cells, map);
	let net = normDecimal(get('net'));
	let vat = normDecimal(get('vat'));
	const total = normDecimal(get('total'));
	if (vat === null && net !== null && total !== null) vat = minus(total, net);
	if (net === null && total !== null) net = vat !== null ? minus(total, vat) : total;
	vat ??= '0.00';
	const supplier = get('supplier_name');
	return {
		date: normDate(get('date'), fmt) ?? get('date'),
		supplier_name: supplier,
		supplier_trn: opt(get('supplier_trn').replace(/\D/g, '')),
		supplier_country: 'AE',
		document_number: opt(get('document_number')),
		description: get('description') || supplier,
		category: 'other',
		currency: (get('currency') || 'AED').toUpperCase(),
		net_amount: net ?? '',
		vat_amount: vat,
		treatment: Number(vat) > 0 ? 'standard' : 'out_of_scope',
		recoverable_percent: '100'
	};
}
