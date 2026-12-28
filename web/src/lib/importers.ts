// CSV import from other apps (Zoho Books, QuickBooks, Xero, spreadsheets): parsing, header auto-mapping
// and value normalisation. Pure functions; the server validates every row again.
import { asTyped, decimalInput, normalizeDigits, sumAmounts, sumPurchaseVat, unclearAmount } from './calc.ts';
import { countryCode } from './countries.ts';
import { isTrn } from './validators.ts';
import { CURRENCIES, EXPENSE_CATEGORIES, type CustomerInput, type Emirate, type ExpenseInput } from './types.ts';

export type CsvRow = { line: number; cells: string[] };
export type Csv = { headers: string[]; rows: CsvRow[] };

/** A text file's characters: UTF-8 when it is, UTF-16 by its mark, else the older encoding of its app (Bitrix24's
 * Windows-1251), or of Windows here: Arabic (1256) when that makes whole Arabic words, Western (1252) when it would put
 * Arabic letters inside Latin words. The person sees the result in the import's preview. */
export function decode(bytes: Uint8Array, legacy: 'windows-1252' | 'windows-1251' = 'windows-1252'): string {
	const mark = (bytes[0]! << 8) | bytes[1]!;
	if (mark === 0xfffe || mark === 0xfeff) return new TextDecoder(mark === 0xfffe ? 'utf-16le' : 'utf-16be').decode(bytes);
	try {
		return new TextDecoder('utf-8', { fatal: true }).decode(bytes);
	} catch {
		if (legacy !== 'windows-1252') return new TextDecoder(legacy).decode(bytes);
		const arabic = new TextDecoder('windows-1256').decode(bytes);
		const count = (re: RegExp) => arabic.match(re)?.length ?? 0;
		const words = count(/(?<![A-Za-z\u0621-\u0652])[\u0621-\u0652]{2,}(?![A-Za-z\u0621-\u0652])/g);
		return words > count(/[A-Za-z][\u0621-\u0652]|[\u0621-\u0652][A-Za-z]/g) ? arabic : new TextDecoder(legacy).decode(bytes);
	}
}
export const readText = async (file: Blob): Promise<string> => decode(new Uint8Array(await file.arrayBuffer()));

function detectDelimiter(text: string): string {
	const count: Record<string, number> = { ',': 0, ';': 0, '\t': 0 };
	let quoted = false;
	for (const ch of text) {
		if (ch === '"') quoted = !quoted;
		else if (!quoted && (ch === '\n' || ch === '\r')) break;
		else if (!quoted && ch in count) count[ch]!++;
	}
	return count['\t']! > Math.max(count[',']!, count[';']!) ? '\t' : count[';']! > count[',']! ? ';' : ',';
}

/** RFC 4180: quoted fields, "" escapes, newlines inside quotes, `,` `;` or tab auto-detected, BOM stripped. */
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
		legal_name_ar: ['legalnamear', 'legalnamearabic', 'companynamearabic', 'arabicname', 'namearabic'],
		email: ['email', 'emailid', 'emailaddress', 'primaryemail'],
		phone: ['phone', 'mobile', 'workphone', 'mobilephone', 'phonenumber', 'telephone'],
		trn: ['trn', 'taxregistrationnumber', 'vatnumber', 'taxnumber', 'taxid', 'vatregistrationnumber'],
		foreign_tax_id: ['foreigntaxid', 'foreigntaxnumber'],
		tin: ['tin'],
		street: ['billingaddress', 'billingstreet', 'address', 'addressline1', 'poaddressline1', 'street', 'billingaddressline1'],
		city: ['billingcity', 'city', 'pocity'],
		emirate: ['emirate'],
		region: ['billingstate', 'state', 'region', 'poregion', 'province'],
		country: ['billingcountry', 'country', 'pocountry'],
		postal_code: ['billingcode', 'zip', 'zipcode', 'postalcode', 'popostalcode', 'postcode'],
		// Of this app's own file.
		kind: ['kind'],
		designated_zone: ['designatedzone']
	},
	expenses: {
		date: ['date', 'expensedate', 'billdate', 'invoicedate', 'transactiondate', 'txndate'],
		supplier_name: ['vendor', 'vendorname', 'supplier', 'suppliername', 'payee', 'merchant', 'contact', 'contactname'],
		supplier_trn: ['vendortrn', 'suppliertrn', 'trn', 'taxregistrationnumber', 'vatnumber', 'taxnumber'],
		document_number: ['reference', 'referencenumber', 'ref', 'billnumber', 'billno', 'invoicenumber', 'invoiceno', 'documentnumber'],
		credit_note: ['iscredit', 'iscreditnote', 'creditnote', 'documenttype', 'transactiontype', 'type', 'credit'],
		original_document: ['originaldocument', 'originalinvoice', 'originalinvoicenumber', 'originalbillnumber'],
		description: ['description', 'memo', 'notes', 'details', 'account', 'expenseaccount', 'item'],
		category: ['category', 'expensecategory'],
		net: ['subtotal', 'net', 'netamount', 'amountexclvat', 'amountbeforetax', 'amount', 'expenseamount'],
		vat: ['vat', 'vatamount', 'tax', 'taxamount'],
		total: ['total', 'totalamount', 'gross', 'grosstotal', 'amountinclvat'],
		due_date: ['duedate', 'due', 'paymentdue', 'paymentduedate'],
		paid: ['paid', 'amountpaid', 'paidamount', 'totalpaid', 'invoiceamountpaid'],
		open: ['balance', 'balancedue', 'openbalance', 'amountdue', 'invoiceamountdue', 'outstanding', 'outstandingamount'],
		paid_at: ['paidat', 'paidon', 'paiddate', 'datepaid', 'paymentdate'],
		paid_rate: ['paidrate', 'paymentrate', 'paymentexchangerate'],
		payment_method: ['paymentmethod', 'paidby', 'paymentmode'],
		applied: ['applied', 'creditsapplied', 'appliedcredits'],
		currency: ['currency', 'currencycode'],
		exchange_rate: ['exchangerate', 'rate', 'fxrate'],
		supplier_country: ['suppliercountry', 'vendorcountry'],
		treatment: ['treatment', 'vattreatment'],
		customs: ['customs', 'customstreatment'],
		import_value: ['importvalue', 'customsvalue', 'importvatbase'],
		permit_no: ['permitno', 'customsdeclarationnumber'],
		supply_date: ['supplydate', 'dateofsupply', 'customsclearancedate'],
		received_on: ['receivedon', 'datereceived', 'receiveddate'],
		vat_date: ['vatdate'],
		recoverable_percent: ['recoverablepercent'],
		attribution: ['attribution'],
		intended_payment_method: ['intendedpaymentmethod'],
		paid_in_cash: ['paidincash']
	},
	// A payroll register from another payroll system (one line per employee for the month). The labour
	// card number is deliberately not matched to a generic "employee id": that is the other system's code.
	payroll: {
		name: ['employeename', 'name', 'fullname', 'employee', 'staffname'],
		person_id: ['labourcard', 'laborcard', 'labourcardno', 'labourcardnumber', 'personid', 'personcode', 'mohrepersonid', 'molid', 'workpermitno'],
		emirates_id: ['emiratesid', 'eid', 'emiratesidno', 'emiratesidnumber', 'nationalid'],
		iban: ['iban', 'ibanno', 'bankaccount', 'accountnumber', 'salarycard', 'cardnumber'],
		basic: ['basic', 'basicsalary', 'basicpay', 'basicwage'],
		housing: ['housing', 'housingallowance', 'hra', 'accommodation', 'accommodationallowance'],
		transport: ['transport', 'transportallowance', 'transportation', 'conveyance'],
		other_allowances: ['otherallowances', 'otherallowance', 'allowances', 'fixedallowances'],
		overtime: ['overtime', 'ot', 'bonus', 'commission', 'variablepay', 'variable', 'incentive'],
		deductions: ['deductions', 'totaldeductions', 'deduction', 'loanrecovery'],
		net: ['net', 'netpay', 'netsalary', 'nettransfer', 'netamount', 'salarytransferred'],
		employer_costs: ['employercost', 'employercosts', 'employercontribution', 'employerpension', 'gpssaemployer'],
		leave_days: ['leavedays', 'unpaidleave', 'unpaidleavedays', 'lopdays', 'lop'],
		start: ['startdate', 'periodstart', 'payfrom', 'from'],
		end: ['enddate', 'periodend', 'payto', 'to'],
		nationality: ['nationality'],
		joining_date: ['joiningdate', 'dateofjoining', 'doj', 'hiredate'],
		routing_code: ['routingcode', 'agentid', 'bankroutingcode', 'routing', 'wpsagentid'],
		designation: ['designation', 'jobtitle', 'position']
	},
	// Open invoices or bills at a cut-over (docs/MIGRATION.md "Open items from a spreadsheet"), as other apps' aged
	// receivables and payables exports name their columns.
	opening: {
		number: ['invoicenumber', 'invoiceno', 'billnumber', 'billno', 'number', 'documentnumber', 'reference', 'ref', 'no'],
		date: ['invoicedate', 'billdate', 'date', 'documentdate', 'transactiondate', 'txndate'],
		due_date: ['duedate', 'due', 'paymentdue'],
		contact: ['customername', 'suppliername', 'vendorname', 'customer', 'supplier', 'vendor', 'contactname', 'contact', 'name', 'party'],
		trn: ['trn', 'taxregistrationnumber', 'vatnumber', 'taxnumber'],
		currency: ['currency', 'currencycode'],
		rate: ['exchangerate', 'rate', 'fxrate'],
		total: ['total', 'invoicetotal', 'billtotal', 'amount', 'totalamount', 'gross'],
		vat: ['vatamount', 'taxamount', 'vat', 'totaltax', 'totalvat', 'vatinthetotal'],
		vat_taken_back: ['vattakenback', 'inputvatreversed', 'vatreversed'],
		open: ['balance', 'balancedue', 'amountdue', 'open', 'openamount', 'outstanding', 'outstandingamount', 'due_amount', 'dueamount'],
		credit: ['iscredit', 'iscreditnote', 'creditnote', 'documenttype', 'type', 'credit']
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

/** A bank's loan schedule pasted as lines of date, principal, interest: between tabs or semicolons, or else commas, where
 * an amount with a comma of its own makes one cell too many and the line is refused, not misread. */
export const parseSchedule = (text: string): { date: string; principal: string; interest: string }[] =>
	text
		.split(/\r?\n/)
		.map((l) => l.split(/[;\t]/.test(l) ? /[;\t]/ : ',').map((c) => c.trim()))
		.filter((c) => c.some(Boolean)) // a line without its date is refused, not left out
		.map(([date, principal = '', interest = '0', ...more]) => ({ date: date!, principal: more.some(Boolean) ? [principal, interest, ...more].join(',') : decimalInput(asTyped(principal)), interest: decimalInput(asTyped(interest)) }));

export type DateFormat = 'DMY' | 'MDY' | 'YMD';
/** The date without its time. */
const dayPart = (input: string) => normalizeDigits(input).trim().replace(/[T ][\s\S]*$/, ''); // not .*$: a later newline made that retry from every space
const NUMERIC_DATE = /^(\d{1,2})[-/.](\d{1,2})[-/.](\d{2}|\d{4})$/;

export type DateOrder = {
	/** The order one of the dates proves (the 25th is no month): it is that of all of them, whatever the app usually writes. */
	proven: 'DMY' | 'MDY' | null;
	/** The date that proves it; else one that leaves it open, so a person has to say; '' when there is no doubt. */
	sample: string;
};
/** What the dates of a file say about their own order, by the rule for bank statements (`proven_date_format` in
 * backend/src/bank/statement.rs): dates that contradict each other prove nothing. */
export function dateOrder(cells: string[]): DateOrder {
	const dates = cells.map(dayPart).filter((s) => NUMERIC_DATE.test(s));
	// Only a real day proves an order: 02/31/2026 is none, whichever way it is read.
	const over = (part: 1 | 2, order: DateFormat) => dates.find((s) => Number(NUMERIC_DATE.exec(s)![part]) > 12 && normDate(s, order));
	const [day, month] = [over(1, 'DMY'), over(2, 'MDY')];
	if (day && !month) return { proven: 'DMY', sample: day };
	if (month && !day) return { proven: 'MDY', sample: month };
	const twoWays = dates.find((s) => normDate(s, 'DMY') !== normDate(s, 'MDY') && normDate(s, 'DMY') && normDate(s, 'MDY'));
	return { proven: null, sample: twoWays ?? day ?? '' };
}
/** The cells of these columns, for `dateOrder`; -1 is no column. */
export const columnCells = (rows: CsvRow[], columns: number[]): string[] =>
	columns.filter((i) => i >= 0).flatMap((i) => rows.map((r) => r.cells[i] ?? ''));

/** Normalises a date to YYYY-MM-DD; `fmt` decides how ambiguous dd/mm vs mm/dd input is read ('': not known, so not read). */
export function normDate(input: string, fmt: DateFormat | ''): string | null {
	const s = dayPart(input);
	let y: string;
	let mo: string;
	let d: string;
	const iso = s.match(/^(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})$/);
	const other = s.match(NUMERIC_DATE);
	if (iso) [, y, mo, d] = iso;
	else if (other) {
		const [, a, b, c] = other;
		if (!fmt && Number(a) !== Number(b)) return null;
		y = c.length === 2 ? `20${c}` : c;
		[mo, d] = fmt === 'MDY' ? [a, b] : [b, a];
	} else return null;
	const date = new Date(Date.UTC(Number(y), Number(mo) - 1, Number(d)));
	if (date.getUTCFullYear() !== Number(y) || date.getUTCMonth() !== Number(mo) - 1 || date.getUTCDate() !== Number(d)) return null;
	return `${y}-${mo.padStart(2, '0')}-${d.padStart(2, '0')}`;
}

// The API removes blank and null fields before validation. Keep malformed cells
// as explicit spreadsheet errors so an invalid value never defaults to zero.
export const INVALID_CELL = '#VALUE!';
const currencyAffix = new RegExp('^(?:' + CURRENCIES.join('|') + '|\\p{Sc})|(?:' + CURRENCIES.join('|') + '|\\p{Sc})$', 'iu');

/** A whole spreadsheet amount, optionally signed, grouped, currency-labelled or in scientific notation.
 * Move the decimal point in text, then round once with the ordinary exact money arithmetic. */
export function normDecimal(input: string): string | null {
	const exact = exactDecimal(input);
	return exact === null ? null : sumAmounts([exact]);
}

function exactDecimal(input: string): string | null {
	const trimmed = input.trim();
	if (!trimmed || trimmed.length > 128) return null;
	const text = normalizeDigits(trimmed).replace(/[\u2212\uff0d]/g, '-');
	let s = text.replace(currencyAffix, '').trim();
	const outerCurrency = s !== text;
	const brackets = s.startsWith('(') && s.endsWith(')');
	const negative = brackets || s.startsWith('-') || s.endsWith('-');
	if (brackets) s = s.slice(1, -1);
	else if (/^[-+]/.test(s)) s = s.slice(1);
	else if (s.endsWith('-')) s = s.slice(0, -1);
	s = s.trim();
	if (!outerCurrency) s = s.replace(currencyAffix, '').trim();
	const number = /^([\d., '\u00a0\u202f]+)(?:e([+-]?\d+))?$/i.exec(s);
	if (!number) return null;
	const shift = Number(number[2] ?? 0);
	if (Math.abs(shift) > 64) return null;
	const mantissa = decimalInput(asTyped(number[1]!.replaceAll("'", ' '))); // Swiss thousands: 1'234.50
	if (!/^(?:\d+(?:\.\d+)?|\.\d+)$/.test(mantissa)) return null;
	const [whole, fraction = ''] = mantissa.split('.');
	const digits = whole + fraction;
	const point = whole!.length + shift;
	const decimal = point <= 0 ? '0.' + '0'.repeat(-point) + digits
		: point >= digits.length ? digits.padEnd(point, '0')
		: digits.slice(0, point) + '.' + digits.slice(point);
	return negative ? '-' + decimal : decimal;
}

const EMIRATE_NAMES: Record<string, Emirate> = {
	aeaz: 'AUH', aedu: 'DXB', aesh: 'SHJ', aeaj: 'AJM', aeuq: 'UAQ', aerk: 'RAK', aefu: 'FUJ',
	abudhabi: 'AUH', auh: 'AUH', dubai: 'DXB', dxb: 'DXB', sharjah: 'SHJ', shj: 'SHJ', ajman: 'AJM', ajm: 'AJM',
	ummalquwain: 'UAQ', ummalqaiwain: 'UAQ', uaq: 'UAQ', rasalkhaimah: 'RAK', rak: 'RAK', fujairah: 'FUJ', fuj: 'FUJ'
};
export const emirateCode = (s: string | undefined): Emirate | undefined => EMIRATE_NAMES[norm(s ?? '')];

const cellOf = (cells: string[], map: Mapping) => (field: string) => (map[field] >= 0 ? (cells[map[field]] ?? '').trim() : '');
/** The same, of customers and purchases: "-", "N/A" and "none" say that there is nothing. */
const filledOf = (cells: string[], map: Mapping) => (field: string) => cellOf(cells, map)(field).replace(NOTHING, '');
const NOTHING = /^(?:[-–—]+|n\/a|none)$/i;
const opt = (s: string) => s || undefined;
/** The digits of an identifier (a TRN, a labour card), in any script and however they are grouped. A cell that says something
 * else is an error of its row, never an identifier left out. */
const idOf = (s: string) => (s && !NOTHING.test(s) ? normalizeDigits(s).replace(/\D/g, '') || INVALID_CELL : undefined);
/** The country of a customer or supplier: the file's, else that of a tax number that starts with its country (LU26888617). */
const countryOf = (raw: string, tax: string) => (raw ? (countryCode(raw) ?? raw) : (countryCode(/^([a-z]{2})[ .-]?\d/i.exec(tax)?.[1]) ?? 'AE'));
/** The UAE tax number of a customer or supplier; one abroad has it only when registered here as well. */
const trnOf = (tax: string, country: string) => {
	const id = idOf(tax);
	return country === 'AE' || isTrn(id ?? '') ? id : undefined;
};
const minus = (a: string, b: string) => sumAmounts([a, b.startsWith('-') ? b.slice(1) : `-${b}`]);

export function mapCustomer(cells: string[], map: Mapping): CustomerInput {
	const get = filledOf(cells, map);
	const [legal, legalAr] = [get('legal_name'), get('legal_name_ar')];
	const country = countryOf(get('country'), get('trn'));
	const trn = trnOf(get('trn'), country);
	const ae = country === 'AE';
	const kind = (['business', 'government', 'individual'] as const).find((k) => k === get('kind').toLowerCase());
	return {
		kind: kind ?? (legal || legalAr ? 'business' : 'individual'),
		name: get('name') || legal || legalAr,
		legal_name: opt(legal),
		legal_name_ar: opt(legalAr),
		trn,
		foreign_tax_id: opt(get('foreign_tax_id')) ?? (ae || trn ? undefined : opt(get('trn'))),
		// A member of a VAT group has the group's TRN and a TIN of its own.
		tin: idOf(get('tin')),
		email: opt(get('email').toLowerCase()),
		phone: opt(normalizeDigits(get('phone')).replace(/[\s()-]/g, '')),
		address: {
			street: get('street'),
			city: get('city'),
			country,
			emirate: ae ? (emirateCode(get('emirate')) ?? emirateCode(get('region')) ?? emirateCode(get('city'))) : undefined,
			region: ae ? undefined : opt(get('region') || get('emirate')),
			postal_code: opt(get('postal_code'))
		},
		designated_zone: opt(get('designated_zone'))
	};
}

/** Excel stores dates as day numbers since 1899-12-30; registers exported as XLSX keep them that way. */
export function excelDate(input: string): string | null {
	const s = normalizeDigits(input);
	if (!/^\d{5}(\.\d+)?$/.test(s)) return null;
	const n = Math.floor(Number(s));
	if (n < 20000 || n > 80000) return null;
	return new Date(Date.UTC(1899, 11, 30) + n * 86_400_000).toISOString().slice(0, 10);
}

export type PayrollRow = Record<string, string | number | undefined>;

/** One register line for POST /payroll/import; the server matches the employee and checks everything. */
export function mapPayroll(cells: string[], map: Mapping, fmt: DateFormat | ''): PayrollRow {
	const get = cellOf(cells, map);
	const amount = (f: string) => get(f) ? (normDecimal(get(f)) ?? INVALID_CELL) : undefined;
	// Whole days only (docs/PAYROLL.md "Import"): half a day is neither none nor one.
	const days = get('leave_days') ? Number(exactDecimal(get('leave_days')) ?? NaN) : undefined;
	const day = (f: string) => (get(f) ? (excelDate(get(f)) ?? normDate(get(f), fmt) ?? get(f)) : undefined);
	const row: PayrollRow = {
		name: opt(get('name')),
		person_id: idOf(get('person_id')),
		emirates_id: idOf(get('emirates_id')),
		iban: opt(normalizeDigits(get('iban')).replace(/\s/g, '').toUpperCase()),
		basic: amount('basic') ?? '0',
		housing: amount('housing'),
		transport: amount('transport'),
		other_allowances: amount('other_allowances'),
		overtime: amount('overtime'),
		deductions: amount('deductions'),
		net: amount('net'),
		employer_costs: amount('employer_costs'),
		leave_days: days === undefined || (Number.isInteger(days) && days >= 0) ? days : INVALID_CELL,
		start: day('start'),
		end: day('end'),
		nationality: opt(countryCode(get('nationality')) ?? get('nationality')),
		joining_date: day('joining_date'),
		routing_code: idOf(get('routing_code')),
		designation: opt(get('designation'))
	};
	// Deductions are entered as positive amounts, whatever sign the register used.
	if (typeof row.deductions === 'string') row.deductions = row.deductions.replace(/^-/, '');
	return Object.fromEntries(Object.entries(row).filter(([, v]) => v !== undefined));
}

// XLSX: a zip of XML parts. Only what a register needs is read: the first worksheet, shared and inline
// strings, numbers. shortcut: formats, formulas without cached values and dates styled as text are
// read as they are stored; use CSV export from the payroll system if a column comes out wrong.
const u16 = (b: Uint8Array, o: number) => b[o]! | (b[o + 1]! << 8);
const u32 = (b: Uint8Array, o: number) => (u16(b, o) | (u16(b, o + 2) << 16)) >>> 0;
// What one archive may unpack to: a few KB of deflate, or many entries over the same bytes, can claim gigabytes.
const MAX_UNZIPPED = 64 << 20;

/** The text files of a zip whose names pass `keep` (XLSX parts; the CSVs of a CRM's export archive).
 * Names are map keys only: nothing is written anywhere, so `../` or absolute names cannot escape. */
export async function unzip(
	buf: ArrayBuffer,
	keep: (name: string) => boolean = (n) => n.endsWith('.xml'),
	text: (bytes: Uint8Array) => string = (bytes) => new TextDecoder().decode(bytes)
): Promise<Map<string, string>> {
	const b = new Uint8Array(buf);
	let eocd = -1;
	for (let i = b.length - 22; i >= Math.max(0, b.length - 66_000); i--) {
		if (u32(b, i) === 0x06054b50) {
			eocd = i;
			break;
		}
	}
	if (eocd < 0) throw new Error('not a zip file');
	const out = new Map<string, string>();
	let total = 0;
	let p = u32(b, eocd + 16);
	for (let n = u16(b, eocd + 10); n > 0; n--) {
		if (u32(b, p) !== 0x02014b50) throw new Error('bad zip directory');
		const [encrypted, method] = [u16(b, p + 8) & 1, u16(b, p + 10)];
		const size = u32(b, p + 20);
		const [nameLen, extraLen, commentLen] = [u16(b, p + 28), u16(b, p + 30), u16(b, p + 32)];
		const local = u32(b, p + 42);
		const name = new TextDecoder().decode(b.subarray(p + 46, p + 46 + nameLen));
		p += 46 + nameLen + extraLen + commentLen;
		if (!keep(name) || encrypted) continue;
		const start = local + 30 + u16(b, local + 26) + u16(b, local + 28);
		const raw = b.slice(start, start + size);
		let data: Uint8Array = raw;
		if (method === 8) {
			let left = MAX_UNZIPPED - total;
			const cap = new TransformStream<Uint8Array, Uint8Array>({
				transform: (chunk, c) => ((left -= chunk.length) < 0 ? c.error(new Error('zip too large')) : c.enqueue(chunk))
			});
			const stream = new Blob([raw]).stream().pipeThrough(new DecompressionStream('deflate-raw')).pipeThrough(cap);
			data = new Uint8Array(await new Response(stream).arrayBuffer());
		} else if (method !== 0) continue;
		if ((total += data.length) > MAX_UNZIPPED) throw new Error('zip too large');
		out.set(name, text(data));
	}
	return out;
}

/** Text with XML's character references decoded (and `&nbsp;` for HTML tables); any other entity stays
 * as written: DTD entities are never expanded. A code point outside Unicode, or a surrogate (no character:
 * the server would refuse the JSON it ends up in), becomes U+FFFD. */
export const xmlText = (s: string) =>
	s.replace(/&(#x?[0-9a-fA-F]+|amp|lt|gt|quot|apos|nbsp);/g, (_, e: string) => {
		if (e[0] !== '#') return ({ amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ' } as Record<string, string>)[e]!;
		const n = e[1] === 'x' ? parseInt(e.slice(2), 16) : Number(e.slice(1));
		return n <= 0x10ffff && (n < 0xd800 || n > 0xdfff) ? String.fromCodePoint(n) : '\uFFFD'; // NaN fails the test too
	});

/** `[attributes, body]` of each `<tag …>…</tag>` or `<tag …/>` in `src` (`tag` a regex source; any case).
 * One forward pass: a lazy `<tag>([\s\S]*?)</tag>` regex rescans to the end from every later open tag when
 * a close tag is missing, quadratic on a hostile file. A missing `>` or close tag ends the scan. */
export function* elements(src: string, tag: string): Generator<[string, string]> {
	const open = new RegExp(`<(?:${tag})(?=[\\s/>])`, 'gi');
	const close = new RegExp(`</(?:${tag})\\s*>`, 'gi');
	while (open.exec(src)) {
		const gt = src.indexOf('>', open.lastIndex);
		if (gt < 0) return;
		const attrs = src.slice(open.lastIndex, gt);
		if (attrs.endsWith('/')) {
			open.lastIndex = gt + 1;
			yield [attrs.slice(0, -1), ''];
			continue;
		}
		close.lastIndex = gt + 1;
		const end = close.exec(src);
		if (!end) return;
		open.lastIndex = close.lastIndex;
		yield [attrs, src.slice(gt + 1, end.index)];
	}
}

/** A number cell is stored with a point whatever the language: 10.125 is never ten thousand, and as 10.1250 it is read so. */
const numberCell = (v: string) => (unclearAmount(asTyped(v)) ? `${v}0` : v);
const runs = (s: string) => [...elements(s, 't')].map(([, body]) => xmlText(body)).join('');

/** The file of the first worksheet a user sees: the workbook says the order, not the files' names. */
function firstSheet(files: Map<string, string>): string | undefined {
	const attr = (attrs: string, name: string) => xmlText(new RegExp(`(?:^|\\s)${name}="([^"]*)"`).exec(attrs)?.[1] ?? '');
	const parts = new Map([...elements(files.get('xl/_rels/workbook.xml.rels') ?? '', 'Relationship')].filter(([a]) => attr(a, 'Type').endsWith('/worksheet')).map(([a]) => [attr(a, 'Id'), attr(a, 'Target')]));
	for (const [a] of elements(files.get('xl/workbook.xml') ?? '', 'sheet')) {
		const target = parts.get(attr(a, '\\w+:id'));
		if (target && ['', 'visible'].includes(attr(a, 'state'))) return target.startsWith('/') ? target.slice(1) : `xl/${target}`;
	}
	return [...files.keys()].filter((k) => /^xl\/worksheets\/sheet\d+\.xml$/.test(k)).sort((a, b) => a.length - b.length || a.localeCompare(b))[0];
}

/** The first worksheet of an XLSX file as rows of text, like `parseCsv`. */
export async function readXlsx(buf: ArrayBuffer): Promise<Csv> {
	const files = await unzip(buf, (name) => /\.(xml|rels)$/.test(name));
	const shared = [...elements(files.get('xl/sharedStrings.xml') ?? '', 'si')].map(([, body]) => runs(body));
	const xml = files.get(firstSheet(files) ?? '');
	if (xml === undefined) throw new Error('no worksheet');
	// Gaps before a far-right cell are filled in: never more cells than the sheet has characters.
	let budget = xml.length;
	const records: CsvRow[] = [];
	for (const [rowAttrs, rowBody] of elements(xml, 'row')) {
		const cells: string[] = [];
		for (const [attrs, body] of elements(rowBody, 'c')) {
			const ref = /\br="([A-Z]+)\d+"/.exec(attrs)?.[1] ?? '';
			const col = ref ? [...ref].reduce((n, ch) => n * 26 + ch.charCodeAt(0) - 64, 0) - 1 : cells.length;
			if (col > 16383) continue; // past Excel's last column (XFD)
			const type = /\bt="(\w+)"/.exec(attrs)?.[1];
			const v = elements(body, 'v').next().value?.[1];
			const text = type === 's' ? (shared[Number(v)] ?? '') : type === 'inlineStr' ? runs(body) : xmlText(v ?? '');
			// The text a formula made (`t="str"`) is text: only a number is stored with a point.
			cells[col] = !type || type === 'n' ? numberCell(text) : text;
		}
		if ((budget -= cells.length) < 0) throw new Error('sheet too large');
		const filled = Array.from(cells, (x) => x ?? '');
		if (filled.some((x) => x.trim() !== '')) records.push({ line: Number(/\br="(\d+)"/.exec(rowAttrs)?.[1] ?? records.length + 1), cells: filled });
	}
	const [head, ...rows] = records;
	return { headers: (head?.cells ?? []).map((h) => h.trim()), rows };
}

/** Boolean credit flags and document types used by purchase and opening exports.
 * A non-empty unknown value must reach validation instead of reversing a sign. */
function documentKind(raw: string): 'bill' | 'credit' | 'debit' | null {
	const kind = raw.trim().toLowerCase().replace(/[\s_-]/g, '');
	if (!raw.trim() || ['0', 'false', 'n', 'no', 'bill', 'invoice', 'taxinvoice', 'purchase', 'expense', 'vendorbill', 'supplierbill', 'salesinvoice', 'purchaseinvoice', 'accrec', 'accpay'].includes(kind)) return 'bill';
	if (['1', 'true', 'y', 'yes', 'cn', 'credit', 'creditnote', 'taxcreditnote', 'creditmemo', 'vendorcredit', 'suppliercredit', 'suppliercreditnote', 'return', 'salesreturn', 'purchasereturn', 'accreccredit', 'accpaycredit'].includes(kind)) return 'credit';
	if (['dn', 'debit', 'debitnote', 'supplierdebitnote'].includes(kind)) return 'debit';
	return null;
}

type ExpenseRow = Omit<ExpenseInput, 'credit_note'> & {
	credit_note: boolean | typeof INVALID_CELL;
	/** What the file says was paid, or is left of the total, of the whole document. The server works out the payment, where the
	 * total is: with all the document's lines and the VAT the file left out (`paid_in_file` in backend/src/io.rs). */
	paid?: string;
	open?: string;
	paid_rate?: string;
	/** Settled without money (an advance, a credit note): owed again until it is applied here. */
	applied?: string;
	/** The person's word for a purchase that says neither when it is due nor what was paid. */
	owed?: boolean;
};

/** Whether a purchase says neither when it is due nor what was paid of it: a person has to say if it is paid. An advance
 * always is. */
export const paidUnsaid = (cells: string[], map: Mapping): boolean =>
	!['due_date', 'paid', 'open'].some(filledOf(cells, map)) && categoryOf(filledOf(cells, map)('category')) !== 'supplier_advance';
const categoryOf = (s: string) => EXPENSE_CATEGORIES.find((c) => c === s.toLowerCase().replace(/[\s-]+/g, '_')) ?? 'other';

const PAYMENT_METHODS: readonly string[] = ['bank_transfer', 'card', 'credit_card', 'cheque', 'cash', 'employee', 'marketplace'];
/** A means of payment the app knows, or `mixed` (its own export: several), which the server refuses; another app's own words
 * ("Visa 1234") are left out. */
const methodOf = (s: string) => {
	const method = s.toLowerCase().replace(/[\s-]+/g, '_');
	return method === 'mixed' || PAYMENT_METHODS.includes(method) ? (method as ExpenseInput['payment_method']) : undefined;
};

/** `owed`: what the person answered for purchases that do not say whether they are paid (`paidUnsaid`). */
export function mapExpense(cells: string[], map: Mapping, fmt: DateFormat | '', owed = false): ExpenseRow {
	const get = filledOf(cells, map);
	const kind = documentKind(get('credit_note'));
	const currency = (get('currency') || 'AED').toUpperCase();
	let net = normDecimal(get('net'));
	let vat = normDecimal(get('vat'));
	const total = normDecimal(get('total'));
	const supplier = get('supplier_name');
	const base = get('import_value');
	const customs = get('customs').toLowerCase();
	let treatment = get('treatment').toLowerCase();
	if (!treatment && (base || customs)) treatment = 'import_goods';
	// Self-assessed VAT is outside the supplier payable. Require its own
	// column even at zero, so a missing amount cannot silently omit tax.
	const selfAssessed = treatment === 'reverse_charge' || (treatment === 'import_goods' && (!customs || customs === 'reverse_charge'));
	// It keeps the 5% of a foreign net exact until it is dirhams (`purchaseVatDp`).
	const exact = selfAssessed && currency !== 'AED' ? exactDecimal(get('vat')) : null;
	if (exact !== null) vat = sumPurchaseVat([exact]);
	if (!selfAssessed && !get('vat') && net !== null && total !== null) vat = minus(total, net);
	if (!get('net') && total !== null) net = !selfAssessed && vat !== null ? minus(total, vat) : total;
	// Left out, the server works it out as the purchase form does; a total alone does not say whether VAT is in it.
	vat ??= get('vat') ? INVALID_CELL : selfAssessed || (treatment && get('net')) ? '' : '0.00';
	treatment ||= Number(vat) > 0 ? 'standard' : 'out_of_scope';
	const day = (field: string) => normDate(get(field), fmt) ?? get(field);
	const country = countryOf(get('supplier_country').toUpperCase(), get('supplier_trn'));
	const amount = (field: string) => (get(field) ? (normDecimal(get(field)) ?? INVALID_CELL) : undefined);
	return {
		date: day('date'),
		due_date: opt(day('due_date')),
		paid: amount('paid'),
		open: get('paid') ? undefined : amount('open'),
		paid_at: opt(day('paid_at')),
		paid_rate: get('paid_rate') ? (exactDecimal(get('paid_rate')) ?? INVALID_CELL) : undefined,
		payment_method: methodOf(get('payment_method')),
		applied: amount('applied'),
		owed: paidUnsaid(cells, map) ? owed : undefined,
		supplier_name: supplier,
		supplier_trn: trnOf(get('supplier_trn'), country),
		supplier_country: country,
		document_number: opt(get('document_number')),
		credit_note: kind === null ? INVALID_CELL : kind === 'credit',
		debit_note: kind === 'debit',
		original_document: opt(get('original_document')),
		description: get('description') || supplier,
		category: categoryOf(get('category')),
		currency,
		// Without one the server takes the Central Bank's of the day, as for a purchase typed in, and says so.
		exchange_rate: currency === 'AED' || !get('exchange_rate') ? undefined : (exactDecimal(get('exchange_rate')) ?? INVALID_CELL),
		net_amount: get('total') && total === null ? INVALID_CELL : (net ?? (get('net') ? INVALID_CELL : '')),
		vat_amount: vat,
		// Keep an unrecognised value for the server to flag in the row preview.
		treatment: treatment as ExpenseInput['treatment'],
		customs: opt(customs) as ExpenseInput['customs'],
		import_value: normDecimal(base) ?? (base ? INVALID_CELL : undefined),
		permit_no: opt(get('permit_no')),
		supply_date: opt(day('supply_date')),
		received_on: opt(day('received_on')),
		vat_date: opt(day('vat_date')),
		attribution: opt(get('attribution').toLowerCase()) as ExpenseInput['attribution'],
		intended_payment_method: methodOf(get('intended_payment_method')) as ExpenseInput['intended_payment_method'],
		paid_in_cash: /^(true|yes|1)$/i.test(get('paid_in_cash')) || undefined,
		recoverable_percent: normDecimal(get('recoverable_percent')) ?? (get('recoverable_percent') ? INVALID_CELL : '')
	};
}

// --- Marketplace settlement reports (docs/MARKETPLACES.md) ------------------------------------------------
// A report is mapped to rows of one kind each, signed from the seller's side (positive: money to the seller):
// `sale` what customers paid, VAT included (refunds negative); `fee` the marketplace's fees without VAT;
// `fee_vat` the VAT on them; `other` anything else, left in the clearing account. Rows whose type says
// `payout` are the transfers to the bank; `ignore` drops a row (subtotals, opening balances).

export type SettlementKind = 'sale' | 'fee' | 'fee_vat' | 'other';
export type RowKind = SettlementKind | 'payout' | 'ignore';
export const SETTLEMENT_KINDS: readonly SettlementKind[] = ['sale', 'fee', 'fee_vat', 'other'];
export const ROW_KINDS: readonly RowKind[] = [...SETTLEMENT_KINDS, 'payout', 'ignore'];
export type Marketplace = 'noon' | 'amazon' | 'other';
export type AmountColumn = { col: number; kind: SettlementKind | 'type' };
export type SettlementMapping = {
	/** First non-empty of these columns is the row's date. */
	date: number[];
	order: number;
	emirate: number;
	/** The settlement or statement id: first non-empty value in the file. */
	reference: number;
	currency: number;
	/** On payout rows their amount; otherwise the file's first non-empty value (Amazon's `total-amount`). */
	payout: number;
	payout_date: number;
	/** Joined with " / " into the row's type. */
	type: number[];
	amounts: AmountColumn[];
	kinds: Record<string, RowKind>;
	/** The report shows fees (and their VAT) as positive amounts. */
	fees_positive: boolean;
	/** '' while nobody has said which (`dateOrder`). */
	date_format: DateFormat | '';
};
export type SettlementRow = { date: string; order?: string; emirate?: Emirate; kind: SettlementKind; amount: string };
export type SettlementPayout = { date: string; amount: string; reference?: string };
export type MappedSettlement = {
	rows: SettlementRow[];
	payouts: SettlementPayout[];
	reference?: string;
	problems: { line: number; error: 'date' | 'amount' | 'currency' | 'emirate' }[];
	/** Distinct row types with how many rows carry amounts and their total. */
	types: { key: string; count: number; total: string }[];
};

type Preset = {
	marketplace: Marketplace;
	date: string[];
	order: string[];
	reference: string[];
	currency: string[];
	payout: string[];
	payout_date: string[];
	type: string[];
	amounts: [string, SettlementKind | 'type'][];
	/** Row type → kind, first match wins; then `fallback`. */
	rules: [RegExp, RowKind][];
	fallback: RowKind;
	date_format: DateFormat;
};

// Amazon's flat file V2 settlement report: columns as listed in the SP-API report type reference; values of
// transaction-type / amount-type / amount-description are not published, so unknown ones go to `other`.
// noon's two exports: columns from its help centre (Statement Detail Report, Transaction View), unverified
// against a real file (spelling, signs and where the VAT on fees sits): check the mapping on the first import.
export const SETTLEMENT_PRESETS: Record<string, Preset> = {
	noon_statement: {
		marketplace: 'noon',
		date: ['returned_date', 'delivered_date', 'shipped_date', 'ordered_date', 'statement_date'],
		order: ['order_nr'],
		reference: ['statement_nr'],
		currency: ['currency_code'],
		payout: [],
		payout_date: [],
		type: ['fee_name'],
		amounts: [
			['net_proceeds', 'sale'],
			['noon_promo', 'sale'],
			['referral_fee', 'fee'],
			['fbn_outbound_fee', 'fee'],
			['shipping_fee', 'fee'],
			['noon_markup', 'other'],
			['other_amounts', 'type']
		],
		rules: [
			[/^$/, 'other'],
			[/vat|tax/i, 'fee_vat'],
			[/rebate|compensat|reimburs|subsid/i, 'other'],
			[/./, 'fee']
		],
		fallback: 'other',
		date_format: 'YMD'
	},
	noon_transactions: {
		marketplace: 'noon',
		date: ['transaction date', 'order date'],
		order: ['order number'],
		reference: [],
		currency: ['currency'],
		payout: ['total'],
		payout_date: [],
		type: ['transaction type'],
		amounts: [
			['net proceeds', 'sale'],
			['shipping credits', 'sale'],
			['order subsidies', 'sale'],
			['referral fee', 'fee'],
			['fulfillment & logistic fee', 'fee'],
			['other order fee', 'fee'],
			['non-order fee', 'fee'],
			['non-order subsidy', 'other'],
			['others', 'other']
		],
		rules: [[/payment|payout/i, 'payout']],
		fallback: 'other',
		date_format: 'YMD'
	},
	amazon_v2: {
		marketplace: 'amazon',
		date: ['posted-date', 'posted-date-time'],
		order: ['order-id'],
		reference: ['settlement-id'],
		currency: ['currency'],
		payout: ['total-amount'],
		payout_date: ['deposit-date'],
		type: ['transaction-type', 'amount-type', 'amount-description'],
		amounts: [['amount', 'type']],
		rules: [
			[/\/ (ItemPrice|Promotion) \//i, 'sale'],
			[/reserve|reimburs|compensat|transfer/i, 'other'],
			[/\b(vat|tax)\b/i, 'fee_vat'],
			[/fee|commission|subscription|storage|fulfil|fba|advertis|closing|label/i, 'fee']
		],
		fallback: 'other',
		date_format: 'DMY'
	}
};

/** The kind a preset gives a row type. */
export function presetKind(key: string, preset: string): RowKind {
	const p = SETTLEMENT_PRESETS[preset];
	if (!p) return 'other';
	return p.rules.find(([re]) => re.test(key))?.[1] ?? p.fallback;
}

/** A preset's mapping for a file, by header names; columns the file lacks stay unmapped. */
export function settlementMapping(headers: string[], preset: string): SettlementMapping {
	const p = SETTLEMENT_PRESETS[preset];
	const normalized = headers.map(norm);
	const col = (name: string) => normalized.indexOf(norm(name));
	const first = (names: string[] = []) => names.map(col).find((i) => i >= 0) ?? -1;
	const all = (names: string[] = []) => names.map(col).filter((i) => i >= 0);
	return {
		date: all(p?.date),
		order: first(p?.order),
		emirate: first(['delivery emirate', 'destination emirate', 'emirate', 'ship state', 'shipping state']),
		reference: first(p?.reference),
		currency: first(p?.currency),
		payout: first(p?.payout),
		payout_date: first(p?.payout_date),
		type: all(p?.type),
		amounts: (p?.amounts ?? []).map(([name, kind]) => ({ col: col(name), kind })).filter((a) => a.col >= 0),
		kinds: {},
		fees_positive: false,
		date_format: p?.date_format ?? 'DMY'
	};
}

const typeKey = (cells: string[], m: SettlementMapping) =>
	m.type
		.map((i) => (cells[i] ?? '').trim())
		.filter(Boolean)
		.join(' / ');

const dayOf = (s: string, fmt: DateFormat | '') => (s ? (excelDate(s) ?? normDate(s, fmt)) : null);

/** Rows and payouts of a report under a mapping; `preset` gives the kind of a type the mapping leaves open. */
export function mapSettlement(csv: Csv, m: SettlementMapping, preset: string): MappedSettlement {
	const kindOf = (key: string): RowKind => m.kinds[key] ?? presetKind(key, preset);
	const cell = (cells: string[], i: number) => (i >= 0 ? (cells[i] ?? '').trim() : '');
	const merged = new Map<string, SettlementRow>();
	const payouts: SettlementPayout[] = [];
	const problems: MappedSettlement['problems'] = [];
	const types = new Map<string, { count: number; amounts: string[] }>();
	let reference: string | undefined;
	let latest = '';
	// V2 puts the settlement currency on its header, whose detail amount is normally blank.
	const header = preset === 'amazon_v2' ? csv.rows.find((r) =>
		!typeKey(r.cells, m) && !m.amounts.some((a) => cell(r.cells, a.col)) &&
		(cell(r.cells, m.payout) || cell(r.cells, m.currency))) : undefined;
	const inherited = header ? cell(header.cells, m.currency).toUpperCase() : '';
	if (header && inherited && inherited !== 'AED') {
		return { rows: [], payouts: [], problems: [{ line: header.line, error: 'currency' }], types: [] };
	}
	for (const r of csv.rows) {
		reference ||= cell(r.cells, m.reference) || undefined;
		const amounts = m.amounts
			.map((a) => ({ ...a, value: normDecimal(cell(r.cells, a.col)) }))
			.filter((a) => cell(r.cells, a.col) !== '');
		if (amounts.some((a) => a.value === null)) {
			problems.push({ line: r.line, error: 'amount' });
			continue;
		}
		const key = typeKey(r.cells, m);
		const kind = kindOf(key);
		const payoutCell = cell(r.cells, m.payout);
		const moving = amounts.filter((a) => Number(a.value) !== 0);
		if (!moving.length && !(kind === 'payout' && payoutCell)) continue; // the header row of a settlement, blank lines
		const t = types.get(key) ?? { count: 0, amounts: [] };
		t.count++;
		t.amounts.push(...moving.map((a) => a.value!));
		types.set(key, t);
		if (kind === 'ignore') continue;
		const currency = cell(r.cells, m.currency).toUpperCase() || inherited;
		if (currency && currency !== 'AED') {
			problems.push({ line: r.line, error: 'currency' });
			continue;
		}
		const date = m.date.map((i) => dayOf(cell(r.cells, i), m.date_format)).find((d) => d);
		if (!date) {
			problems.push({ line: r.line, error: 'date' });
			continue;
		}
		if (date > latest) latest = date;
		const order = cell(r.cells, m.order) || undefined;
		if (kind === 'payout') {
			// shortcut: a payout row is a transfer to the seller whatever its sign; a negative payout (the seller
			// paying the marketplace) is entered by hand in the check step.
			const value = payoutCell ? normDecimal(payoutCell) : sumAmounts(moving.map((a) => a.value!));
			if (value === null) problems.push({ line: r.line, error: 'amount' });
			else payouts.push({ date, amount: value.replace(/^-/, ''), reference: order });
			continue;
		}
		const destination = cell(r.cells, m.emirate);
		const emirate = emirateCode(destination);
		if (destination && !emirate && moving.some((a) => a.kind === 'sale' || (a.kind === 'type' && kind === 'sale'))) {
			problems.push({ line: r.line, error: 'emirate' });
			continue;
		}
		const kindIn = (a: (typeof moving)[number]): SettlementKind =>
			a.kind !== 'type' ? a.kind : SETTLEMENT_KINDS.includes(kind as SettlementKind) ? (kind as SettlementKind) : 'other';
		// Without an order number nothing says which sale came back: a refund stays apart from the day's sales.
		const refund = !order && Number(sumAmounts(moving.filter((a) => kindIn(a) === 'sale').map((a) => a.value!))) < 0;
		for (const a of moving) {
			const k = kindIn(a);
			const fee = k === 'fee' || k === 'fee_vat';
			const amount = m.fees_positive && fee ? minus('0', a.value!) : a.value!;
			const delivery = k === 'sale' ? emirate : undefined;
			const id = JSON.stringify([date, order, k, delivery, k === 'sale' && refund]);
			const prev = merged.get(id);
			merged.set(id, { date, order, ...(delivery && { emirate: delivery }), kind: k, amount: prev ? sumAmounts([prev.amount, amount]) : amount });
		}
	}
	// Amazon: the settlement's own first row carries the total paid and its deposit date.
	if (!payouts.length && header && m.payout >= 0) {
		const total = cell(header.cells, m.payout);
		const value = total ? normDecimal(total) : null;
		if (total && value === null && !problems.some((p) => p.line === header.line)) {
			problems.push({ line: header.line, error: 'amount' });
		}
		const when = dayOf(cell(header.cells, m.payout_date), m.date_format);
		if (value !== null && Number(value) !== 0) payouts.push({ date: when ?? latest, amount: value, reference });
	}
	return {
		rows: [...merged.values()].filter((r) => Number(r.amount) !== 0),
		payouts,
		reference,
		problems,
		types: [...types.entries()].map(([key, t]) => ({ key, count: t.count, total: sumAmounts(t.amounts) }))
	};
}

/** One open document for `POST /opening-items` (docs/MIGRATION.md): amounts as plain decimals, a credit note when the
 * type column says so or the open amount is negative. The server checks every row again. */
export type OpeningRow = {
	number: string;
	date: string;
	due_date?: string;
	contact: string;
	trn?: string;
	currency?: string;
	rate?: string;
	total?: string;
	/** The VAT in the total, when the file has it. */
	vat?: string;
	/** A bill's: the input VAT the old app had taken back by the cut-over. */
	vat_taken_back?: string;
	open: string;
	credit: boolean | null;
};

export function mapOpening(cells: string[], map: Mapping, fmt: DateFormat | ''): OpeningRow {
	const get = cellOf(cells, map);
	const amount = (s: string) => (s ? normDecimal(s) : null);
	const balance = get('open') || get('total');
	const open = amount(balance) ?? (balance ? INVALID_CELL : '');
	const total = amount(get('total'));
	const vat = amount(get('vat'));
	const taken = amount(get('vat_taken_back'));
	const kind = documentKind(get('credit'));
	const credit = kind === null ? null : kind === 'credit' || open.startsWith('-');
	const abs = (x: string | null) => (x && x.startsWith('-') ? x.slice(1) : (x ?? undefined));
	return {
		number: get('number'),
		date: normDate(get('date'), fmt) ?? get('date'),
		due_date: opt(normDate(get('due_date'), fmt) ?? get('due_date')),
		contact: get('contact'),
		trn: idOf(get('trn')),
		currency: opt(get('currency').toUpperCase()),
		rate: get('rate') ? (exactDecimal(get('rate')) ?? INVALID_CELL) : undefined,
		total: get('total') && total === null ? INVALID_CELL : abs(total),
		vat: get('vat') && vat === null ? INVALID_CELL : abs(vat),
		vat_taken_back: get('vat_taken_back') && taken === null ? INVALID_CELL : abs(taken),
		open: abs(open) ?? '',
		credit
	};
}
