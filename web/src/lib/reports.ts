// Custom reports and management packs (docs/REPORTS.md). The server owns the allow-list of sources and
// fields (`GET /custom-reports/sources`); this file only types it and labels values.
import { i18n, intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
import { date, monthLabel, num } from '#lib/format.ts';

export type Kind = 'text' | 'date' | 'money' | 'amount' | 'number' | 'id';
export type FieldInfo = { key: string; label: string; kind: Kind; group: boolean; values: string[] };
export type SourceInfo = { key: string; label: string; admin: boolean; allowed: boolean; date: boolean; fields: FieldInfo[] };
export type Sources = { periods: string[]; sources: SourceInfo[]; max_rows: number; preview_rows: number };

export type Agg = { func: 'sum' | 'count' | 'avg'; field?: string };
export type Filters = {
	period?: string;
	from?: string;
	to?: string;
	customer: string[];
	status: string[];
	category: string[];
	account: string[];
	currency: string[];
};
export type ReportDef = {
	name: string;
	source: string;
	columns: string[];
	filters: Filters;
	group_by?: string | null;
	aggregates: Agg[];
	sort?: { field: string; desc: boolean } | null;
	chart?: { kind: 'bar' | 'line'; column: string } | null;
};
export type SavedReport = ReportDef & { id: string; updated_at: string };

export type Column = { key: string; field: string; func: string | null; kind: Kind; label: string };
export type Cell = string | null;
export type Output = { columns: Column[]; rows: Cell[][]; totals: Cell[] | null; count: number; truncated: boolean; from: string | null; to: string | null };

export type Schedule = { every: 'week' | 'month' | 'quarter' | 'year'; weekday: number; day: number; month?: number };
export type Delivery = {
	id: string;
	at: string;
	trigger: 'schedule' | 'manual';
	status: 'sent' | 'partial' | 'failed';
	error: string | null;
	recipients: number;
	period_start: string;
	period_end: string;
};
export type PackDef = { name: string; reports: string[]; standard: string[]; period: string; schedule: Schedule; members: string[]; emails: string[]; formats: string[] };
export type Pack = PackDef & { id: string; updated_at?: string; next_run: string; deliveries: Delivery[] };

export const STANDARD = ['profit_and_loss', 'balance_sheet', 'cash_flow', 'changes_in_equity', 'cash_forecast', 'aged_receivables', 'aged_payables', 'vat_summary'];
export const PACK_PERIODS = ['last_month', 'last_quarter', 'year_to_date', 'last_year'];
/** Each value filter and the field it matches (the server checks the same pairs). */
export const FILTERS = [
	['customer', 'customer_id'],
	['status', 'status'],
	['category', 'category'],
	['account', 'account'],
	['currency', 'currency']
] as const;
export type FilterName = (typeof FILTERS)[number][0];

export const emptyFilters = (): Filters => ({ customer: [], status: [], category: [], account: [], currency: [] });

/** A new report on `source`: its first few columns, newest first. */
export function starter(src: SourceInfo): ReportDef {
	const columns = src.fields.filter((f) => f.kind !== 'id').slice(0, 5).map((f) => f.key);
	return { name: '', source: src.key, columns, filters: emptyFilters(), group_by: null, aggregates: [], sort: null, chart: null };
}

/** Custom fields' labels by `cf.<key>` (docs/CUSTOMIZATION.md), registered when the builder loads. */
const customLabels = new Map<string, { label: string; label_ar?: string | null }>();
export function rememberCustom(fields: { key: string; label: string; label_ar?: string | null }[]) {
	for (const f of fields) customLabels.set(`cf.${f.key}`, f);
}
/** Tracking dimensions' labels by `dim.<id>` (B115): the company's own names, as the sources list them. */
export function rememberDimensions(fields: { key: string; label: string }[]) {
	for (const f of fields) if (f.key.startsWith('dim.')) customLabels.set(f.key, f);
}
export const fieldLabel = (key: string) => {
	const f = customLabels.get(key);
	if (!f && key.startsWith('dim.')) return t('dim.filter');
	return f ? (i18n.locale === 'ar' && f.label_ar ? f.label_ar : f.label) : tc('rb.f', key);
};

export function columnLabel(c: Column): string {
	if (!c.func) return c.field === 'month' || c.field === 'quarter' ? tc('rb.group', c.field) : fieldLabel(c.field);
	if (c.func === 'count') return t('rb.agg.count');
	return t(c.func === 'sum' ? 'rb.agg_of.sum' : 'rb.agg_of.avg', { field: fieldLabel(c.field) });
}

const VAT_CATEGORIES = ['S', 'Z', 'E', 'O', 'AE'];
const CODED = ['status', 'kind', 'side', 'account_type', 'origin'];

/** Codes shown as words: statuses, expense categories, VAT treatments, payment methods, emirates. */
export function valueLabel(field: string, value: string): string {
	if (field === 'category') return VAT_CATEGORIES.includes(value) ? tc('tax', value) : tc('cat', value) !== value ? tc('cat', value) : tc('treat', value);
	if (field === 'treatment') return tc('treat', value);
	if (field === 'method') return tc('pm', value);
	if (field === 'emirate') return tc('emirate', value);
	if (CODED.includes(field)) return tc('rb.v', value);
	return value;
}

const decimals = () => new Intl.NumberFormat(intlLocale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 });

/** A result cell for display. */
export function cellText(c: Column, v: Cell): string {
	if (v === null || v === '') return '';
	if (c.kind === 'money' || c.kind === 'amount') return decimals().format(Number(v));
	if (c.kind === 'number') return num(v, 2);
	if (c.kind === 'date') return date(v);
	if (c.field === 'month' && /^\d{4}-\d{2}$/.test(v)) return `${monthLabel(v)} ${v.slice(0, 4)}`;
	return valueLabel(c.field, v);
}

/** Every column key the result will have, to sort or chart by. */
export function outputKeys(def: ReportDef): string[] {
	if (!def.group_by) return def.columns;
	return [def.group_by, ...def.aggregates.map(aggKey)];
}

export const aggKey = (a: Agg) => (a.func === 'count' || !a.field ? 'count' : `${a.func}_${a.field}`);

/** "Monthly on day 1" / "Every Monday" / "Quarterly on day 5" / "Yearly on 15 January". */
export function scheduleText(s: Schedule): string {
	if (s.every === 'month') return t('mp.sched.month', { day: s.day });
	if (s.every === 'quarter') return t('mp.sched.quarter', { day: s.day });
	if (s.every === 'year') return t('mp.sched.year', { day: s.day, month: monthName(s.month ?? 1) });
	return t('mp.sched.week', { day: weekdayName(s.weekday) });
}

/** 1 = January … 12 = December, in the interface language. */
export function monthName(n: number): string {
	return new Intl.DateTimeFormat(intlLocale(), { month: 'long', timeZone: 'UTC' }).format(new Date(Date.UTC(2026, n - 1, 1)));
}

/** 1 = Monday … 7 = Sunday, in the interface language. */
export function weekdayName(n: number): string {
	return new Intl.DateTimeFormat(intlLocale(), { weekday: 'long', timeZone: 'UTC' }).format(new Date(Date.UTC(2026, 0, 4 + n)));
}
