// Custom fields and automation rules (docs/CUSTOMIZATION.md): the shapes the API uses, a per-company cache
// of the field definitions for forms, lists and detail views, and the pickers' choices.
// The API client is loaded when first needed, so the pure helpers below also run in the node self-checks.
const get = async <T>(path: string): Promise<T> => (await import('./api.ts')).get<T>(path);

export const RECORDS = ['customer', 'item', 'sales', 'purchase', 'project', 'deal', 'employee'] as const;
export type RecordType = (typeof RECORDS)[number];
export const TYPES = ['text', 'number', 'date', 'yes_no', 'choice', 'multi_choice', 'link', 'email', 'url'] as const;
export type FieldType = (typeof TYPES)[number];
export const LINKS = ['customer', 'item', 'invoice', 'quote', 'expense', 'purchase_order', 'project', 'deal', 'employee', 'member'] as const;
export type LinkTarget = (typeof LINKS)[number];

export type FieldDef = {
	key: string;
	record: RecordType;
	label: string;
	label_ar?: string | null;
	type: FieldType;
	options: string[];
	link?: LinkTarget | null;
	required: boolean;
	default?: unknown;
	help?: string | null;
	help_ar?: string | null;
	print: boolean;
	list: boolean;
};
export type Values = Record<string, unknown>;

const cache = new Map<string, Promise<FieldDef[]>>();

/** The company's field definitions, fetched once per page load (`fresh` after Settings saved them). */
export function loadFields(cid: string, fresh = false): Promise<FieldDef[]> {
	if (fresh || !cache.has(cid)) {
		const p = get<{ fields: FieldDef[] }>(`/api/companies/${cid}/custom-fields`).then((d) => d.fields ?? []);
		p.catch(() => cache.delete(cid));
		cache.set(cid, p);
	}
	return cache.get(cid)!;
}

export const fieldsOf = (defs: FieldDef[], record: RecordType) => defs.filter((f) => f.record === record);

/** The label in the interface language (Arabic when given). */
export const labelOf = (f: FieldDef, locale: string) => (locale === 'ar' && f.label_ar ? f.label_ar : f.label);
export const helpOf = (f: FieldDef, locale: string) => (locale === 'ar' && f.help_ar ? f.help_ar : f.help) || undefined;

/** Only the values of fields that exist (a deleted field's value is dropped on save). */
export function pruneValues(defs: FieldDef[], record: RecordType, values: Values | undefined): Values {
	const keys = new Set(fieldsOf(defs, record).map((f) => f.key));
	return Object.fromEntries(Object.entries(values ?? {}).filter(([k, v]) => keys.has(k) && v !== '' && v !== null && v !== undefined && !(Array.isArray(v) && !v.length)));
}

/** A value as text; yes/no and links through the caller's words and names. */
export function display(f: FieldDef, v: unknown, yesNo: (b: boolean) => string, names?: Record<string, string>): string {
	if (v === null || v === undefined || v === '') return '';
	if (f.type === 'yes_no') return yesNo(v === true);
	if (Array.isArray(v)) return v.join(', ');
	if (f.type === 'link') return names?.[String(v)] ?? String(v).slice(0, 8);
	return String(v);
}

/** Records a link field can point to: their id and a name, from the record lists the app already has. */
export async function linkOptions(cid: string, target: LinkTarget): Promise<{ value: string; label: string }[]> {
	const base = `/api/companies/${cid}`;
	type Row = Record<string, unknown>;
	const rows = async (path: string, key?: string) => {
		const d = await get<unknown>(`${base}/${path}`);
		return ((key ? (d as Record<string, unknown>)[key] : d) as Row[]) ?? [];
	};
	const name = (r: Row, ...keys: string[]) => keys.map((k) => r[k]).find((x) => typeof x === 'string' && x) as string | undefined;
	const map = (list: Row[], ...keys: string[]) => list.map((r) => ({ value: String(r.id ?? r.user_id), label: name(r, ...keys) ?? String(r.id).slice(0, 8) }));
	switch (target) {
		case 'customer':
			return map(await rows('customers'), 'name');
		case 'item':
			return map(await rows('items'), 'name');
		case 'invoice':
			return map(await rows('invoices'), 'number', 'customer_name');
		case 'quote':
			return map(await rows('quotes'), 'number');
		case 'expense':
			return map(await rows('expenses'), 'supplier_name', 'description');
		case 'purchase_order':
			return map(await rows('purchase-orders'), 'number');
		case 'project':
			return map(await rows('projects', 'projects'), 'name');
		case 'deal':
			return map(await rows('crm/deals'), 'title');
		case 'employee':
			return map(await rows('employees'), 'name');
		case 'member':
			return map(await rows('members', 'members'), 'name');
	}
}

/** Names of the records the link fields among `fields` point to, by id (for lists and detail views). */
export async function linkNames(cid: string, fields: FieldDef[]): Promise<Record<string, string>> {
	const names: Record<string, string> = {};
	const targets = [...new Set(fields.filter((f) => f.type === 'link' && f.link).map((f) => f.link!))];
	for (const target of targets) for (const o of await linkOptions(cid, target).catch(() => [])) names[o.value] = o.label;
	return names;
}

// --- Automation rules -------------------------------------------------------------------------------------

export const OBJECTS = ['customer', 'item', 'invoice', 'quote', 'expense', 'purchase_order', 'project', 'deal', 'employee'] as const;
export type ObjectKey = (typeof OBJECTS)[number];
/** The record type whose custom fields an object has. */
export const RECORD_OF: Record<ObjectKey, RecordType> = {
	customer: 'customer',
	item: 'item',
	invoice: 'sales',
	quote: 'sales',
	expense: 'purchase',
	purchase_order: 'purchase',
	project: 'project',
	deal: 'deal',
	employee: 'employee'
};
/** Events per object, as the server offers them (rules.rs `EVENTS`). */
export const EVENTS: Record<ObjectKey, string[]> = {
	customer: ['created', 'updated', 'field_changed', 'daily', 'weekly'],
	item: ['created', 'updated', 'field_changed', 'below_reorder', 'daily', 'weekly'],
	invoice: ['created', 'updated', 'field_changed', 'issued', 'paid', 'overdue', 'daily', 'weekly'],
	quote: ['created', 'updated', 'field_changed', 'accepted', 'converted', 'daily', 'weekly'],
	expense: ['created', 'updated', 'field_changed', 'submitted', 'approved', 'daily', 'weekly'],
	purchase_order: ['created', 'updated', 'field_changed', 'sent', 'daily', 'weekly'],
	project: ['created', 'updated', 'field_changed', 'daily', 'weekly'],
	deal: ['created', 'updated', 'field_changed', 'stage_changed', 'daily', 'weekly'],
	employee: ['created', 'updated', 'field_changed', 'daily', 'weekly']
};
/** Built-in fields offered for conditions (any custom field is offered too, as `cf.<key>`). */
export const RULE_FIELDS: Record<ObjectKey, string[]> = {
	customer: ['name', 'kind', 'email', 'address.emirate', 'address.country'],
	item: ['name', 'sku', 'category', 'price', 'item_type', 'track_stock'],
	invoice: ['kind', 'status', 'payment_status', 'currency', 'totals.tax_inclusive', 'totals.due', 'days_overdue'],
	quote: ['status', 'currency', 'totals.tax_inclusive'],
	expense: ['category', 'supplier_name', 'currency', 'totals.total_aed', 'approval'],
	purchase_order: ['status', 'supplier.name', 'currency'],
	project: ['name', 'status', 'billing', 'currency'],
	deal: ['title', 'stage', 'value', 'currency'],
	employee: ['name', 'designation', 'nationality']
};
export const OPS = ['eq', 'ne', 'contains', 'gt', 'lt', 'empty', 'not_empty'] as const;
export const ACTIONS = ['notify', 'email', 'task', 'set_field', 'add_tag', 'assign_owner', 'webhook'] as const;
export const WITH_CUSTOMER: ObjectKey[] = ['customer', 'invoice', 'quote', 'project', 'deal'];

export type Cond = { field: string; op: (typeof OPS)[number]; value?: string | null };
export type Action = {
	kind: (typeof ACTIONS)[number];
	to?: 'customer' | 'members' | null;
	members: string[];
	subject?: string | null;
	text?: string | null;
	field?: string | null;
	value?: unknown;
	member?: string | null;
	days?: number | null;
	endpoint?: string | null;
};
export type RuleDef = {
	name: string;
	active: boolean;
	object: ObjectKey;
	event: string;
	field?: string | null;
	days?: number | null;
	weekday?: number | null;
	conditions: Cond[];
	actions: Action[];
};
export type Run = { id: string; rule_id: string; record_id: string | null; trigger: string; status: 'ok' | 'failed' | 'skipped'; error: string | null; actions: number; at: string };
export type Rule = RuleDef & { id: string; saved_by: string | null; saved_by_name: string | null; next_run: string | null; runs?: Run[] };
export type TestResult = {
	matched: boolean;
	trigger: boolean;
	conditions: { field: string; op: string; value: unknown; actual: unknown; ok: boolean }[];
	actions: { kind: string; recipients: number; subject: string | null; text: string | null; field: string | null; value: unknown }[];
};

export const emptyRule = (): RuleDef => ({ name: '', active: true, object: 'invoice', event: 'issued', conditions: [], actions: [{ kind: 'notify', members: [], text: '' }] });

/** Where a record of an object opens in the app. */
export function recordHref(cid: string, object: string, id: string | null): string | null {
	if (!id) return null;
	const paths: Record<string, string> = {
		customer: `customers/${id}`,
		invoice: `invoices/${id}`,
		quote: `quotes/${id}`,
		purchase_order: `purchase-orders/${id}`,
		project: `projects/${id}`,
		expense: `expenses?open=${id}`,
		deal: `crm?deal=${id}`,
		item: `items?open=${id}`,
		employee: 'payroll'
	};
	return paths[object] ? `/c/${cid}/${paths[object]}` : null;
}

// --- Lists -------------------------------------------------------------------------------------------------

/** Fields shown as list columns; choices and yes/no among them also filter the list. */
export const listFields = (defs: FieldDef[], record: RecordType) => fieldsOf(defs, record).filter((f) => f.list);
export const filterable = (f: FieldDef) => f.type === 'choice' || f.type === 'multi_choice' || f.type === 'yes_no';

/** Whether a record's values meet the list's custom filters (`yes`/`no` for yes/no fields; empty: any). */
export function passes(values: Values | undefined, filter: Record<string, string>): boolean {
	return Object.entries(filter).every(([k, want]) => {
		if (!want) return true;
		const v = values?.[k];
		if (want === 'yes' || want === 'no') return (v === true) === (want === 'yes');
		return Array.isArray(v) ? v.includes(want) : v === want;
	});
}

/** Spreadsheet columns that fill custom fields on import: `cf_<key>` (as the exports write them) or the
 * field's label in either language. */
export function customColumns(headers: string[], defs: FieldDef[], record: RecordType): { index: number; key: string }[] {
	const norm = (s: string | null | undefined) => (s ?? '').trim().toLowerCase();
	const out: { index: number; key: string }[] = [];
	for (const f of fieldsOf(defs, record)) {
		const index = headers.findIndex((h) => norm(h) === `cf_${f.key}` || norm(h) === norm(f.label) || (!!f.label_ar && norm(h) === norm(f.label_ar)));
		if (index >= 0) out.push({ index, key: f.key });
	}
	return out;
}
