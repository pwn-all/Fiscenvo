import { intlLocale } from './i18n/index.svelte';
import { withDirham } from './dirham.ts';

// The company shows AED amounts with the UAE Dirham sign (U+20C3) instead of "AED" (`CompanyProfile.dirham_sign`): set
// when a company is opened.
let dirhamSign = false;
export function useDirhamSign(on: boolean) {
	dirhamSign = on;
}

// Display only: amounts arrive as exact decimal strings; Number() is safe for formatting.
export function money(amount: string | null | undefined, currency = 'AED', maxDp = 2): string {
	const n = Number(amount ?? 0) + 0; // a negative zero is shown as zero
	if (dirhamSign && currency === 'AED') return withDirham(n, intlLocale(), maxDp);
	try {
		return new Intl.NumberFormat(intlLocale(), {
			style: 'currency',
			currency,
			minimumFractionDigits: 2,
			maximumFractionDigits: maxDp
		}).format(n);
	} catch {
		return `${currency} ${n.toFixed(maxDp)}`;
	}
}

export function num(value: string | number, maxDp = 4): string {
	return new Intl.NumberFormat(intlLocale(), { maximumFractionDigits: maxDp }).format(Number(value));
}

/** A date on its own in right-to-left text: its digits never join a Latin number before it ("INV-00036 · 17/12/2026"). */
export const isolated = (text: string) => (intlLocale().startsWith('ar') ? `\u2068${text}\u2069` : text);

export function date(value: string | null | undefined): string {
	if (!value) return '';
	// A calendar date at UTC noon, so no time zone shifts it; a moment on its UAE day, as the server books it.
	const plain = /^\d{4}-\d{2}-\d{2}$/.test(value);
	const d = new Date(plain ? value + 'T12:00:00Z' : value);
	if (Number.isNaN(d.getTime())) return value;
	return isolated(new Intl.DateTimeFormat(intlLocale(), { dateStyle: 'medium', timeZone: plain ? 'UTC' : 'Asia/Dubai' }).format(d));
}

/** A date in the Umm al-Qura Hijri calendar ("Shawwal 1, 1449 AH"), shown beside the Gregorian one where Islamic
 * dates matter (public holidays, documents). Empty when the browser has no such calendar. */
export function hijri(value: string | null | undefined): string {
	const d = value && /^\d{4}-\d{2}-\d{2}$/.test(value) ? new Date(value + 'T12:00:00Z') : null;
	if (!d || Number.isNaN(d.getTime())) return '';
	const loc = intlLocale();
	try {
		const tag = `${loc}${loc.includes('-u-') ? '' : '-u'}-ca-islamic-umalqura`;
		return new Intl.DateTimeFormat(tag, { day: 'numeric', month: 'long', year: 'numeric', timeZone: 'UTC' }).format(d);
	} catch {
		return '';
	}
}

export function dateTime(value: string | null | undefined): string {
	if (!value) return '';
	const d = new Date(value);
	if (Number.isNaN(d.getTime())) return value;
	return isolated(new Intl.DateTimeFormat(intlLocale(), { dateStyle: 'medium', timeStyle: 'short' }).format(d));
}

export function monthLabel(ym: string): string {
	const d = new Date(ym + '-15T12:00:00Z');
	return new Intl.DateTimeFormat(intlLocale(), { month: 'short', timeZone: 'UTC' }).format(d);
}

/** Today as YYYY-MM-DD: the UAE day the server books by, not the browser's (`dates.ts`). */
export { addDays, lastDay, uaeToday as today } from './dates.ts';

/** Time of day of a moment in the user's time zone ("16:00"). */
export function clock(value: string): string {
	const d = new Date(value);
	return Number.isNaN(d.getTime()) ? value : new Intl.DateTimeFormat(intlLocale(), { timeStyle: 'short' }).format(d);
}
