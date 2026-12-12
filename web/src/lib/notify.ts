// The notification bell and task due times: pure helpers, unit tested in selfcheck.test.ts.
import type { Task } from './crm.ts';
import { noticeId, noticeTone, type Notice } from './notices.ts';

export type Severity = 'critical' | 'warning' | 'info';
/** A timed task reads "due now" for this long after its time, then "overdue". */
export const DUE_NOW_MS = 30 * 60_000;

const pad = (n: number) => String(n).padStart(2, '0');

/** A moment as the task form's local date (YYYY-MM-DD) and time (HH:MM) inputs. */
export function localParts(d: Date): { date: string; time: string } {
	return { date: `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`, time: `${pad(d.getHours())}:${pad(d.getMinutes())}` };
}

/** Quick due choices: `hours` from now (to the minute; 11:00 + 5 = 16:00 today), or tomorrow at `hour`:00. */
export function quickDue(now: Date, choice: { hours: number } | { tomorrow: number }): { date: string; time: string } {
	if ('hours' in choice) return localParts(new Date(now.getTime() + choice.hours * 3_600_000));
	const d = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, choice.tomorrow);
	return localParts(d);
}

/** The form's date and optional time as the API's fields: with a time the task is due at that moment of this
 * browser's day (a time without a date means today). */
export function dueFields(date: string, time: string, today: string): { due_date: string | null; due_at: string | null } {
	if (!time) return { due_date: date || null, due_at: null };
	return { due_date: date || today, due_at: new Date(`${date || today}T${time}`).toISOString() };
}

type Due = Pick<Task, 'due_date' | 'due_at'>;

/** Overdue (critical), due now or due today (warning), or later today (info). */
export function taskSeverity(t: Due, now: number, today: string): Severity {
	if (!t.due_at) return t.due_date && t.due_date < today ? 'critical' : 'warning';
	const past = now - Date.parse(t.due_at);
	return past < 0 ? 'info' : past < DUE_NOW_MS ? 'warning' : 'critical';
}

const RANK: Record<Severity, number> = { critical: 0, warning: 1, info: 2 };
const NOTICE: Record<string, Severity> = { danger: 'critical', warn: 'warning', info: 'info' };

export type BellItem<T extends Due = Task> = { key: string; severity: Severity; at: number } & ({ task: T } | { notice: Notice });

/** Tasks and notices, the most severe first, then the soonest (the most overdue) first. A date (a date-only
 * task, a notice) counts from the end of its day, after the timed tasks of that day. */
export function bellItems<T extends Due & { id: string }>(tasks: T[], notices: Notice[], now: number, today: string): BellItem<T>[] {
	const endOf = (day: string | null) => Date.parse(`${day}T23:59:59`);
	const items: BellItem<T>[] = [
		...tasks.map((task) => ({ key: `task:${task.id}`, severity: taskSeverity(task, now, today), at: task.due_at ? Date.parse(task.due_at) : endOf(task.due_date), task })),
		...notices.map((notice) => ({ key: noticeId(notice), severity: NOTICE[noticeTone(notice)] ?? 'info', at: endOf(notice.date), notice }))
	];
	return items.sort((a, b) => RANK[a.severity] - RANK[b.severity] || a.at - b.at);
}

/** The bell's mark: how many tasks are due or overdue (0: a dot only), in the colour of the most severe item. */
export function bellMark(items: BellItem<Due & { id: string }>[]): { count: number; severity: Severity } | null {
	if (!items.length) return null;
	return { count: items.filter((i) => 'task' in i && i.severity !== 'info').length, severity: items[0]!.severity };
}

/** Timed tasks whose time came after `since`, up to `now`: announced once with a toast. */
export function becameDue<T extends Due>(tasks: T[], since: number, now: number): T[] {
	return tasks.filter((t) => {
		const at = t.due_at ? Date.parse(t.due_at) : NaN;
		return at > since && at <= now;
	});
}
