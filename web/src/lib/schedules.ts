// Schedules that repeat (recurring invoices, bills and journals) make every date since the last run at once when the
// company is next opened (`run_recurring` in backend/src/sales.rs): who saves one with past dates is asked first.
import { ask } from './dialog.svelte.ts';
import { dateIsRight } from './datecheck.ts';
import { addDays, uaeToday } from './dates.ts';
import { date } from './format.ts';
import { t } from './i18n/index.svelte.ts';
import { addMonths } from './notices.ts';
import { BLOCKED_CATEGORIES, type ExpenseInput } from './types.ts';

export type Schedule = { start_date: string; frequency: string; interval: number; end_date?: string | null; max_runs?: number | null };
/** What a schedule makes and what becomes of it. */
export type Makes = 'draft' | 'issue' | 'send' | 'expected' | 'booked' | 'posted' | 'reversed';

/** How many dates of one schedule a run of the automation makes (`CATCH_UP_LIMIT`). */
export const AT_ONCE = 36;

/** The dates the server makes by `today` and the first one after it, as `next_after` counts them: from the start, after the
 * day of the last run. */
export function dueRuns(s: Schedule, today: string, after = '', done = 0): { due: string[]; next: string | null } {
	const due: string[] = [];
	const every = Math.max(1, s.interval) * ({ monthly: 1, quarterly: 3, yearly: 12 }[s.frequency] ?? 0);
	if (!/^\d{4}-\d{2}-\d{2}$/.test(s.start_date) || Number.isNaN(Date.parse(s.start_date))) return { due, next: null };
	for (let n = 0; n < 10_000; n++) {
		const day = every ? addMonths(s.start_date, n * every) : addDays(s.start_date, n * 7 * Math.max(1, s.interval));
		if (day <= after) continue;
		if (s.end_date && day > s.end_date) break;
		if (day > today) return { due, next: day };
		if (!s.max_runs || done + due.length < s.max_runs) due.push(day);
	}
	return { due, next: null };
}

const KIND = { draft: 'invoice', issue: 'invoice', send: 'invoice', expected: 'bill', booked: 'bill', posted: 'journal', reversed: 'journal' } as const;
function question(due: string[], makes: Makes) {
	const all = [t('rec.past_when', { from: date(due[0]), to: date(due.at(-1)) }), t(`rec.past_how.${makes}`)];
	if (due.length > AT_ONCE) all.push(t('rec.past_limit', { n: AT_ONCE }));
	all.push(t('rec.past_stop'));
	return { title: t(`rec.past_title.${KIND[makes]}`, { n: due.length }), body: all };
}

/** The first date to save a schedule with, null when it is not to be saved. One question about the date: how many documents
 * of the past it would make, or else whether a date far from today is right. `before`: the schedule being changed. */
export async function firstDate(s: Schedule, makes: Makes, before?: { start_date?: string; paused: boolean; runs: number; history?: { run_date: string }[] } | null): Promise<string | null> {
	const { due, next } = before?.paused ? { due: [], next: null } : dueRuns(s, uaeToday(), before?.history?.[0]?.run_date, before?.runs);
	if (due.length < 2) return (await dateIsRight(s.start_date, before?.start_date)) ? s.start_date : null;
	const { title, body } = question(due, makes);
	const make = t('rec.past_make', { n: due.length });
	// shortcut: after 31 January, "start with 28 February" goes on on the 28th; a first date apart from the day it counts from needs a field on the server.
	const answer = await ask({ title, body: body.join(' '), confirm: next ? t('rec.past_next', { date: date(next) }) : make, other: next ? make : undefined });
	return !answer ? null : answer === true && next ? next : s.start_date;
}

/** Whether to resume a paused schedule, asked when that makes several documents of past dates at once. */
export async function resumeIsRight(s: Schedule & { next_run: string | null; runs: number }, makes: Makes): Promise<boolean> {
	const due = s.next_run ? dueRuns(s, uaeToday(), addDays(s.next_run, -1), s.runs).due : [];
	if (due.length < 2) return true;
	const { title, body } = question(due, makes);
	return !!(await ask({ title, body: [...body, t('rec.past_skip')].join(' '), confirm: t('rec.past_make', { n: due.length }) }));
}

/** The bill of a schedule as its form sends it back: what it holds (`was`: made by a tool or another app, say) with what
 * the form shows (`typed`) over it, less what belonged to a value that is another now. The server fills what is left out. */
export function scheduleBill(was: Partial<ExpenseInput> | null | undefined, typed: Partial<ExpenseInput>): Partial<ExpenseInput> {
	if (!was) return typed;
	const kept = { ...was } as Record<string, unknown>;
	const changed = (...fields: (keyof ExpenseInput)[]) => fields.some((f) => (was[f] ?? '') !== (typed[f] ?? ''));
	const drop = (...fields: string[]) => fields.forEach((f) => delete kept[f]);
	const blocked = (b: Partial<ExpenseInput>) => BLOCKED_CATEGORIES.includes(b.category!);
	if (changed('supplier_name', 'supplier_trn')) drop('supplier_office');
	if (changed('currency')) drop('exchange_rate', 'fx_source');
	if (changed('treatment')) drop('customs', 'import_value', 'permit_no');
	if (changed('category')) drop('account', 'lease_id', 'employee_benefit', 'deductibility');
	if (blocked(was) !== blocked(typed)) drop('recoverable_percent');
	return { ...kept, ...typed };
}
