import type { FilingsOverview } from './types.ts';

/** Filing a return can leave tax outstanding. It stays on the deadline card while the
 * estimate follows only the VAT period the tax calendar marks current. */
export function dashboardPeriods({ vat, ct }: Pick<FilingsOverview, 'vat' | 'ct'>) {
	const estimate = vat.find((p) => p.state === 'current');
	const deadline = [...vat, ...ct].filter((p) => p.state !== 'done').sort((a, b) => a.due_date.localeCompare(b.due_date))[0];
	return { estimate, deadline };
}

/** The UAE calendar day (UTC+4), whatever the browser's time zone: the server validates and books every date by it, so
 * every date a form defaults to or is limited by is this day (`format.ts` `today`). */
export function uaeToday(now = new Date()): string {
	return new Intl.DateTimeFormat('en-CA', { timeZone: 'Asia/Dubai' }).format(now);
}

/** The first day of the calendar quarter `ymd` (YYYY-MM-DD) falls in: of `uaeToday()`, the UAE VAT quarter running now. */
export function quarterStart(ymd: string): string {
	const month = Math.floor((Number(ymd.slice(5, 7)) - 1) / 3) * 3 + 1;
	return `${ymd.slice(0, 4)}-${String(month).padStart(2, '0')}-01`;
}
