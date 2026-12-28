// Client-side validators for instant feedback. The server re-validates everything.
// Each returns an error code from docs/API.md ("Validation codes") or null when valid.

export type Code = string | null;

const blank = (v: string | undefined | null) => !v || !v.trim();

export const isTrn = (v: string) => /^1\d{12}03$/.test(v);
export const isTin = (v: string) => /^1\d{9}$/.test(v);
export const isDuns = (v: string) => /^\d{9}$/.test(v);

/** ISO 7064 MOD 97-10 over an alphanumeric string (letters A–Z map to 10–35). */
function mod97(s: string): number {
	let rem = 0;
	for (const ch of s) {
		const code = ch.charCodeAt(0);
		const digits = code >= 65 && code <= 90 ? String(code - 55) : ch;
		for (const d of digits) rem = (rem * 10 + Number(d)) % 97;
	}
	return rem;
}

export function isLei(v: string): boolean {
	return /^[A-Z0-9]{18}\d{2}$/.test(v) && mod97(v) === 1;
}

export function normalizeIban(v: string): string {
	return v.replace(/\s+/g, '').toUpperCase();
}

export function isIban(raw: string): boolean {
	const v = normalizeIban(raw);
	if (!/^[A-Z]{2}\d{2}[A-Z0-9]{11,30}$/.test(v)) return false;
	if (v.startsWith('AE') && v.length !== 23) return false;
	return mod97(v.slice(4) + v.slice(0, 4)) === 1;
}

export const isEmail = (v: string) => /^[^\s@]+@[^\s@]+\.[^\s@]{2,}$/.test(v);
export const normalizePhone = (v: string) => v.replace(/[\s()-]/g, '');
export const isPhone = (v: string) => /^\+[1-9]\d{6,14}$/.test(normalizePhone(v));

export function isHttpsUrl(v: string): boolean {
	try {
		return new URL(v).protocol === 'https:';
	} catch {
		return false;
	}
}

/** `v` for an href or a navigation when it is http(s), mailto, tel or a path on this site, else undefined:
 * never `javascript:`, `data:` or `blob:`. The browser's own URL parser decides, so `java\tscript:` or
 * leading control characters are seen exactly as the browser will see them. */
export function safeUrl(v: string | null | undefined): string | undefined {
	try {
		return v && /^(https?|mailto|tel):$/.test(new URL(v, 'https://relative.invalid').protocol) ? v : undefined;
	} catch {
		return undefined;
	}
}

export function isDecimal(v: string, maxDp: number, allowNegative = false): boolean {
	const re = new RegExp(`^${allowNegative ? '-?' : ''}\\d+(\\.\\d{1,${maxDp}})?$`);
	return re.test(v.trim());
}

/** The share of input tax recovered on a purchase or reversed on a supplier credit note. */
export function recoveryPercent(value: string, method: string, credit: boolean): boolean {
	return isDecimal(value, credit && method === 'marketplace' ? 12 : 2) && Number(value) <= 100;
}

/** A negative quantity deducts an advance or retention left off until release (docs/SALES-ORDERS.md). */
export function lineQuantity(v: string | undefined, line: Pick<import('./types.ts').Line, 'deposit_id' | 'retention'>): Code {
	const deduction = !!line.deposit_id || !!line.retention;
	if (!v?.trim()) return 'required';
	if (!isDecimal(v, 4, deduction)) return 'invalid_decimal';
	return (deduction ? Number(v) < 0 : Number(v) > 0) ? null : 'out_of_range';
}

export const isDate = (v: string) => /^\d{4}-\d{2}-\d{2}$/.test(v) && !Number.isNaN(Date.parse(v));

// Field-level helpers returning codes ------------------------------------------------

export const required = (v: string | undefined | null): Code => (blank(v) ? 'required' : null);

export function length(v: string | undefined, min: number, max: number, req = true): Code {
	if (blank(v)) return req ? 'required' : null;
	const n = v!.trim().length;
	if (n < min) return 'too_short';
	if (n > max) return 'too_long';
	return null;
}

/** Optional value that must pass `test` when present. */
export const opt =
	(test: (v: string) => boolean, code: string) =>
	(v: string | undefined | null): Code =>
		blank(v) ? null : test(v!.trim()) ? null : code;

export const optTrn = opt(isTrn, 'invalid_trn');
export const optTin = opt(isTin, 'invalid_tin');
export const optLei = opt((v) => isLei(v.toUpperCase()), 'invalid_lei');
export const optDuns = opt(isDuns, 'invalid_duns');
export const optIban = opt(isIban, 'invalid_iban');
export const optEmail = opt(isEmail, 'invalid_email');
export const optPhone = opt(isPhone, 'invalid_phone');
export const optUrl = opt(isHttpsUrl, 'invalid_url');
export const optDate = opt(isDate, 'invalid_date');

/** The rows of a table someone filled in: one with nothing in any of `keys` is as it was added and goes; every other stays,
 * to be checked (`lacking`), never left out unsaid. */
export const typedRows = <T extends object>(rows: T[], ...keys: (keyof T)[]): T[] => rows.filter((r) => keys.some((k) => !blankCell(r[k])));
const blankCell = (v: unknown) => !String(v ?? '').trim();
/** What such rows lack of `keys`: `{ "<name>.<i>.<key>": "required" }`. */
export const lacking = <T extends object>(name: string, rows: T[], ...keys: (keyof T & string)[]): Record<string, string> =>
	Object.fromEntries(rows.flatMap((r, i) => keys.filter((k) => blankCell(r[k])).map((k) => [`${name}.${i}.${k}`, 'required'])));

/** Drop null entries so `Object.keys(errors).length` tells whether a form is valid. */
export function clean(errors: Record<string, Code>): Record<string, string> {
	const out: Record<string, string> = {};
	for (const [k, v] of Object.entries(errors)) if (v) out[k] = v;
	return out;
}

// A foreign personal tax number does not establish a business purchase (MD 244/2025, Art. 1).
export function consumerContact(c: { kind?: string; trn?: string | null; tin?: string | null; peppol_endpoint?: string | null }): boolean {
	return c.kind === 'individual' && !c.trn?.trim() && !c.tin?.trim() && !c.peppol_endpoint?.trim();
}
