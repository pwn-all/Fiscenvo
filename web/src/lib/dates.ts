import { filingDeadlines, type FilingsOverview, type PaymentTerms, type TaxSettings } from './types.ts';

/** Filing a return can leave tax outstanding. It stays on the deadline card (the earliest of VAT, Corporate Tax and
 * Excise) while the estimate follows only the VAT period the tax calendar marks current. */
export function dashboardPeriods(f: Pick<FilingsOverview, 'vat' | 'ct' | 'excise'>) {
	return { estimate: f.vat.find((p) => p.state === 'current'), deadline: filingDeadlines(f)[0] };
}

export function addDays(ymd: string, days: number): string {
	const d = new Date(ymd + 'T12:00:00Z');
	d.setUTCDate(d.getUTCDate() + days);
	return d.toISOString().slice(0, 10);
}

/** Preview customers::PaymentTerms::due. The server resolves an automatic date again at issue. */
export function invoiceDueDate(issue: string, companyDays: number, terms?: PaymentTerms | null): string {
	if (terms?.end_of_month) {
		const end = new Date(issue + 'T12:00:00Z');
		end.setUTCMonth(end.getUTCMonth() + 1, 0);
		issue = end.toISOString().slice(0, 10);
	}
	return addDays(issue, terms?.days ?? companyDays);
}

/** The UAE calendar day (UTC+4), whatever the browser's time zone: the server validates and books every date by it, so
 * every date a form defaults to or is limited by is this day (`format.ts` `today`). */
export function uaeToday(now = new Date()): string {
	return new Intl.DateTimeFormat('en-CA', { timeZone: 'Asia/Dubai' }).format(now);
}

/** A document date more than a year from today, before or after: a typing mistake more often than not. */
export function unlikelyDate(ymd: string, today = uaeToday()): boolean {
	const year = (by: number) => String(Number(today.slice(0, 4)) + by) + today.slice(4);
	return /^\d{4}-\d{2}-\d{2}$/.test(ymd) && (ymd < year(-1) || ymd > year(1));
}

/** The last UAE day of something that ends at this moment: a membership's `valid_until` is the midnight after it. */
export const lastDay = (until: string) => uaeToday(new Date(Date.parse(until) - 1));

type YearCalendar = Pick<TaxSettings, 'ct_year_end_month' | 'ct_first_period_start' | 'ct_first_period_end' | 'ct_transitions'>;
/** First and last day of the financial year `ymd` is in, as `ledger::Years` has it: the first Tax Period as entered, a
 * recorded change of the year end, else twelve months to the year-end month. */
export function financialYear(ymd: string, tax: YearCalendar): [string, string] {
	const { ct_first_period_start: from, ct_first_period_end: to } = tax;
	if (from && to && from <= ymd && ymd <= to) return [from, to];
	const change = tax.ct_transitions?.find((c) => ymd <= c.end);
	if (change && ymd >= change.start) return [change.start, change.end];
	const month = change ? Number(addDays(change.start, -1).slice(5, 7)) : tax.ct_year_end_month;
	const year = Number(ymd.slice(0, 4)) + (Number(ymd.slice(5, 7)) > month ? 1 : 0);
	const last = (y: number) => new Date(Date.UTC(y, month, 0)).toISOString().slice(0, 10);
	const start = addDays(last(year - 1), 1);
	return [to && start <= to && to < ymd ? addDays(to, 1) : start, last(year)];
}

/** The days a budget of twelve months may start on around `today`: the previous, this and the next financial year, and in
 * one longer than twelve months the year to the year-end month. */
export function budgetStarts(today: string, tax: YearCalendar): string[] {
	const [start, end] = financialYear(today, tax);
	const next = addDays(end, 1);
	const within = `${Number(next.slice(0, 4)) - 1}${next.slice(4)}`;
	return [financialYear(addDays(start, -1), tax)[0], start, ...(within > start ? [within] : []), next];
}

/** The first day of the calendar quarter `ymd` (YYYY-MM-DD) falls in: of `uaeToday()`, the UAE VAT quarter running now. */
export function quarterStart(ymd: string): string {
	const month = Math.floor((Number(ymd.slice(5, 7)) - 1) / 3) * 3 + 1;
	return `${ymd.slice(0, 4)}-${String(month).padStart(2, '0')}-01`;
}

/** The date of supply of a draft dated today after its own day: that day, which its VAT period follows; none for a
 * continuous supply (transaction flag 5), taxed on its invoice's day (VAT Decree-Law Art. 26(1)), but for a summary
 * invoice (flag 4), which must state one. */
export function redatedSupply(inv: { issue_date: string; supply_date?: string | null; transaction_flags: string }, today: string): string | undefined {
	if (inv.transaction_flags[4] === '1') return inv.transaction_flags[3] === '1' ? today : undefined;
	return inv.supply_date || (inv.issue_date < today ? inv.issue_date : undefined);
}

type Rated = Parameters<typeof redatedSupply>[0] & { kind?: string; exchange_rate?: string | null; credit_note?: unknown; debit_note?: unknown };
/** Its exchange rate then: of the date of supply (Decree-Law Art. 69), so left to the server when that moves; a note keeps its own. */
export const redatedRate = (inv: Rated, today: string): string | null | undefined =>
	inv.kind === 'credit_note' || inv.credit_note || inv.debit_note || (redatedSupply(inv, today) ?? today) === (inv.supply_date || inv.issue_date) ? inv.exchange_rate : undefined;
