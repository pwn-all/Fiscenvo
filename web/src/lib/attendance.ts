// Time and attendance (docs/ATTENDANCE.md): API shapes and the pure helpers of the clock, unit tested in
// selfcheck.test.ts. Times are UAE times (+04:00, no daylight saving), whatever the browser's time zone.
import { formatDuration } from './projects.ts';

export type PunchKind = 'in' | 'break_start' | 'break_end' | 'out';
export type Punch = { kind: PunchKind; at: string; source: string; note?: string; network?: string };
export type Hours = { start: string; end: string; break_minutes: number };
export type Schedule = { id?: string; name: string; days: (Hours | null)[]; shifts: boolean; weekly_minutes?: number; over_legal?: boolean; short_break?: boolean };
export type ExceptionKind = 'holiday' | 'day_off' | 'short_day' | 'ramadan' | 'event';
export type CalException = {
	id?: string;
	kind: ExceptionKind;
	name: string;
	from: string;
	to: string;
	employees: string[];
	hours?: string | null;
	start?: string | null;
	end?: string | null;
	extra: boolean;
};
export type Rates = { overtime: string; night: string; rest_day: string; holiday: string; basis: 'basic' | 'fixed'; pay_rest_days: boolean };
export type Policy = { grace_minutes: number; rates: Rates; annual_leave_days: 'calendar' | 'working' | null; record_network: boolean };
export type Person = {
	employee_id: string;
	name: string;
	department?: string | null;
	end_date?: string | null;
	user_id: string | null;
	schedule_id: string | null;
	probation_end: string | null;
	overtime_exempt: boolean;
	annual_adjustment: string;
};
export type Settings = { version: string | null; policy: Policy; schedules: Schedule[]; exceptions: CalException[]; people: Person[]; minimum: Rates };
export type Holiday = { kind: ExceptionKind; name: string; from: string; to: string; moon: boolean };

export type DayPlan = {
	kind: 'work' | 'rest' | 'holiday' | 'day_off';
	start: string | null;
	end: string | null;
	break_minutes: number;
	normal: number;
	required: number;
	label: string | null;
	reduced: boolean;
	events: { name: string; start: string; end: string; extra: boolean }[];
};
export type Pay = 'full' | 'half' | 'unpaid';
export type DayLine = {
	date: string;
	kind: DayPlan['kind'];
	label: string | null;
	expected: number;
	worked: number;
	overtime: number;
	night: number;
	rest_day: number;
	holiday: number;
	late: number;
	early: number;
	absent: boolean;
	leave: LeaveKind | null;
	leave_pay: Pay | null;
	missing_out: boolean;
	pending: boolean;
	first_in: string | null;
	last_out: string | null;
};
export type Totals = {
	expected: number;
	worked: number;
	overtime: number;
	night: number;
	rest_day: number;
	holiday: number;
	late: number;
	early: number;
	absent_days: number;
	paid_leave_days: number;
	half_pay_days: number;
	unpaid_leave_days: number;
	missing_out: number;
	pending: number;
	over_daily_cap: number;
	daily_normal: number;
};
export type SheetMonth = { days: DayLine[]; totals: Totals; overtime_exempt: boolean; status: 'approved' | 'open'; approved_by: string | null; approved_at: string | null };
export type Change = { what: string; by_name: string; at: string; reason: string | null; before: Punch[] };
export type Shift = {
	id: string;
	employee_id: string;
	day: string;
	punches: Punch[];
	state: 'in' | 'break' | 'out';
	forgotten: boolean;
	auto_closed: boolean;
	request: { punches: Punch[]; reason: string; at: string } | null;
	history: Change[];
	name?: string;
};
export const LEAVE_KINDS = ['annual', 'sick', 'maternity', 'parental', 'bereavement', 'study', 'national_service', 'unpaid', 'other'] as const;
export type LeaveKind = (typeof LEAVE_KINDS)[number];
export type Decision = { status: string; by_name: string; at: string; comment: string | null };
export type LeaveRequest = {
	id: string;
	employee_id: string;
	status: 'pending' | 'approved' | 'rejected' | 'cancelled';
	kind: LeaveKind;
	from: string;
	to: string;
	note: string | null;
	paid: boolean;
	days: number;
	decision: Decision | null;
	name?: string;
};
export type Balances = {
	annual: { accrued: string; adjustment: string; taken: string; pending: number; balance: string; counts: 'calendar' | 'working' | null };
	sick: { full: number; half: number; unpaid: number; max: number };
};
export type Me =
	| { linked: false }
	| {
			linked: true;
			employee: { id: string; name: string };
			now: string;
			today: { plan: DayPlan; line: DayLine | null; leave: LeaveKind | null };
			state: 'in' | 'break' | 'out';
			open: Shift | null;
			remind: boolean;
			month: string;
			sheet: SheetMonth;
			shifts: Shift[];
			leave: LeaveRequest[];
			balances: Balances;
			schedule: { name: string; days: (Hours | null)[] } | null;
			record_network: boolean;
			annual_leave_days: 'calendar' | 'working' | null;
	  };
export type TeamRow = {
	employee_id: string;
	name: string;
	department: string | null;
	state: 'in' | 'break' | 'out' | 'leave' | 'rest' | 'holiday' | 'day_off';
	since: string | null;
	forgotten: boolean;
	line: DayLine;
	plan: DayPlan;
};
export type Team = { now: string; people: TeamRow[]; requests: Shift[]; leave: LeaveRequest[] };
export type SheetRow = { employee_id: string; name: string; department: string | null; totals: Totals; status: 'approved' | 'open' };

/** Left-to-right inside translated text (a time range in Arabic). */
export const ltr = (s: string) => `\u2066${s}\u2069`;

/** Hours and minutes of a number of minutes ("7:30"). */
export const hm = (minutes: number) => formatDuration(Math.max(0, Math.round(minutes)));

/** A moment's UAE time of day ("08:05"), whatever the browser's time zone. */
export function uaeTime(iso: string | null | undefined): string {
	if (!iso) return '';
	const d = new Date(iso);
	return Number.isNaN(d.getTime()) ? '' : new Date(d.getTime() + 4 * 3_600_000).toISOString().slice(11, 16);
}

/** The one-tap action for a clock state, and the second one (a break while in). */
export function nextActions(state: 'in' | 'break' | 'out'): { main: PunchKind; other?: PunchKind } {
	if (state === 'in') return { main: 'out', other: 'break_start' };
	if (state === 'break') return { main: 'break_end' };
	return { main: 'in' };
}

/** Minutes worked by these punches up to `now` (ms), breaks excluded: the running total. */
export function workedSoFar(punches: Punch[], now: number): number {
	let total = 0;
	let from: number | null = null;
	for (const p of punches) {
		const at = Date.parse(p.at);
		if (p.kind === 'in' || p.kind === 'break_end') from = at;
		else if (from !== null) {
			total += at - from;
			from = null;
		}
	}
	if (from !== null && now > from) total += now - from;
	return Math.floor(total / 60_000);
}

/** Punches typed as UAE times of `day` ("08:00"); a time earlier than the one before is the next day. */
export function punchesFrom(day: string, times: { in: string; break_start?: string; break_end?: string; out: string }): { kind: PunchKind; at: string }[] {
	const order: PunchKind[] = ['in', 'break_start', 'break_end', 'out'];
	const rows = order.filter((k) => times[k as keyof typeof times]).map((k) => ({ kind: k, time: times[k as keyof typeof times]! }));
	let date = day;
	let last = '';
	return rows.map((r) => {
		if (last && r.time < last) {
			const d = new Date(`${date}T12:00:00Z`);
			d.setUTCDate(d.getUTCDate() + 1);
			date = d.toISOString().slice(0, 10);
		}
		last = r.time;
		return { kind: r.kind, at: `${date}T${r.time}:00+04:00` };
	});
}

/** A shift's punches back as the times of the request form. */
export function timesOf(punches: Punch[]): { in: string; break_start: string; break_end: string; out: string } {
	const at = (k: PunchKind) => uaeTime(punches.find((p) => p.kind === k)?.at);
	return { in: at('in'), break_start: at('break_start'), break_end: at('break_end'), out: at('out') };
}

/** Monday-first weekday names in the UI language. */
export function weekdays(locale: string): string[] {
	// 2024-01-01 was a Monday.
	return Array.from({ length: 7 }, (_, i) => new Intl.DateTimeFormat(locale, { weekday: 'short', timeZone: 'UTC' }).format(new Date(Date.UTC(2024, 0, 1 + i))));
}

/** The month before or after `ym` (YYYY-MM). */
export function shiftMonth(ym: string, by: number): string {
	const [y, m] = ym.split('-').map(Number) as [number, number];
	const d = new Date(Date.UTC(y, m - 1 + by, 1));
	return d.toISOString().slice(0, 7);
}
