// Plugins (docs/PLUGINS.md): API types and the pure logic of the consent dialog. Plain TypeScript so
// self-checks can import it.
import { date, isolated, money, num } from './format.ts';
import { t } from './i18n/index.svelte.ts';

export type Risk = 'low' | 'medium' | 'high' | 'critical';
export type Label = { en: string; ar?: string };
export type CatalogEntry = { id: string; group: string; risk: Risk; critical: boolean };
export type Policy = { policy: 'off' | 'verified' | 'any'; background: boolean; catalog: CatalogEntry[] };

/** A permission as the consent dialog shows it. `reason` and `required` come from the manifest. */
export type Perm = CatalogEntry & { required?: boolean; reason?: string };
export type Combo = { code: string; permissions: string[] };

export type Inspection = {
	manifest: { id: string; name: string; version: string; description?: Label };
	verified: boolean;
	publisher: { name: string; key: string };
	package_hash: string;
	permissions: Perm[];
	hosts: string[];
	combos: Combo[];
	installed: null | { id: string; version: string; granted: string[] };
	added: string[];
	removed: string[];
};

export type SettingField = {
	key: string;
	type: 'string' | 'secret' | 'number' | 'boolean' | 'select';
	label: Label;
	options?: string[];
	value?: unknown;
	set?: boolean;
};

export type Install = {
	id: string;
	plugin_id: string;
	name: string;
	version: string;
	description: Label;
	publisher: { name: string; key: string };
	verified: boolean;
	enabled: boolean;
	background: boolean;
	granted: string[];
	pending: string[];
	settings: SettingField[];
	actions: { id: string; context: string; label: Label }[];
	provides: { payment?: { currencies: string[] }; filing?: object; terminal?: { currencies: string[]; refunds: boolean } };
	webhooks: { name: string; url: string }[];
	/** The latest failure of its background work within a week; `given_up`: an event or webhook is not tried again. */
	last_error: { kind: 'event' | 'webhook' | 'schedule'; name: string; error: string; given_up: boolean; at: string } | null;
	installed_by: string | null;
	installed_at: string;
	updated_at: string;
};

export type ActionContext = 'invoice' | 'customer' | 'expense' | 'bank_line' | 'filing' | 'dashboard';
export type PluginAction = { install: string; plugin: string; name: string; action: string; label: Label | string; critical: boolean };
export type Table = { columns: string[]; rows: (string | number | null)[][] };
export type ActionResult = { message?: string; link?: string; table?: Table };
// shortcut: widget `data` has no fixed shape in the contract; a number/string, a list or a table is rendered by shape.
export type WidgetData = number | string | string[] | Table | { value: number | string; caption?: string };
export type Widget = { install: string; plugin: string; widget: string; title: Label | string; data: WidgetData };
export type Provider = { install: string; plugin: string; name: string; currencies: string[] };
export type FilingPlugin = Omit<Provider, 'currencies'>;
export const filingInstalled = (provider: string, plugins: FilingPlugin[]) =>
	plugins.some((p) => `plugin:${p.install}` === provider);

/** Catalogue groups in the order of docs/PLUGINS.md; unknown groups go last. */
export const GROUPS = ['customers', 'sales', 'purchases', 'money', 'bank', 'accounting', 'tax', 'payroll', 'files', 'crm', 'messages', 'ai', 'automation', 'data', 'internet', 'interface', 'secrets'];
export const RISK_TONE: Record<Risk, string> = { low: 'ok', medium: 'info', high: 'warn', critical: 'danger' };

export const isHost = (id: string) => id.startsWith('net:');

/**
 * `net:*.myshopify.com` → `myshopify.com`: a host template, granted as the one site the installer names; `''` for the
 * site template `net:*` (any one public site, such as a WooCommerce store); `null` for anything else.
 */
export const hostSuffix = (id: string) => (id === 'net:*' ? '' : id.startsWith('net:*.') ? id.slice(6) : null);

/** One DNS label, as the server checks it. */
export const isLabel = (s: string) => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(s);

const LOCAL_TLDS = ['localhost', 'local', 'internal', 'intranet', 'lan', 'home', 'corp', 'arpa'];

/** An exact public host name, as the server checks it: labels and dots, no IP address, port or local name. */
export function isPublicHost(h: string) {
	const labels = h.split('.');
	const tld = labels[labels.length - 1];
	return h.length <= 253 && labels.length >= 2 && labels.every(isLabel) && !/^\d+$/.test(tld) && !LOCAL_TLDS.includes(tld);
}

/** The label typed for a template, from what a person may paste (`https://My-Store.myshopify.com/`). */
export function labelOf(typed: string, suffix: string) {
	const h = typed.trim().toLowerCase().replace(/^https?:\/\//, '').replace(/\/.*$/, '');
	return h.endsWith(`.${suffix}`) ? h.slice(0, -suffix.length - 1) : h;
}

/** The host a template is granted as, from what was typed; `null` while it is not a valid one. */
export function namedHost(id: string, typed: string) {
	const suffix = hostSuffix(id);
	if (suffix === null) return null;
	const name = labelOf(typed, suffix);
	if (suffix === '') return isPublicHost(name) ? name : null;
	return isLabel(name) ? `${name}.${suffix}` : null;
}

/** The label (the whole host for the site template) of the site already granted for a host template, or ''. */
export function namedLabel(id: string, granted: string[]) {
	const suffix = hostSuffix(id);
	if (suffix === null) return '';
	// The site template is asked alone, so its one `net:` grant is the site.
	if (suffix === '') return granted.find((g) => g.startsWith('net:') && isPublicHost(g.slice(4)))?.slice(4) ?? '';
	const hit = granted.map((g) => (g.startsWith('net:') && g.endsWith(`.${suffix}`) ? g.slice(4, -suffix.length - 1) : '')).find(isLabel);
	return hit ?? '';
}

/** The grant to send: each ticked host template replaced by the site named for it; `null` while one is missing or invalid. */
export function concreteGrant(granted: string[], typed: Record<string, string>): string[] | null {
	const out: string[] = [];
	for (const id of granted) {
		if (hostSuffix(id) === null) {
			out.push(id);
			continue;
		}
		const host = namedHost(id, typed[id] ?? '');
		if (!host) return null;
		out.push(`net:${host}`);
	}
	return out;
}

/** A label in the reader's language, English when the plugin has none. */
export const loc = (l: Label | string | undefined, locale: string) => (typeof l === 'string' ? l : (l && ((locale === 'ar' && l.ar) || l.en)) || '');

/** What a critical step does, as the server read it off the records (docs/PLUGINS.md "Critical actions"). Texts are data:
 * names come from customers and plugins. */
type Step = {
	plugin: string;
	op: string;
	document?: { number: string | null; date: string };
	currency?: string;
	total?: string;
	party?: string;
	amount?: string;
	date?: string;
	reference?: string | null;
	line?: { date: string; amount: string } | null;
	loans?: { name: string; amount: string }[];
};

/** The sentence a member agrees to, in the reader's language; for a step this app does not know, the server's in English. */
export function stepText(answer: { summary?: unknown; step?: unknown }): string {
	const x = answer.step as Step | undefined;
	const doc = () => (x!.document!.number ? isolated(x!.document!.number) : t('plg.step.draft', { date: date(x!.document!.date) }));
	const what = {
		issue_invoice: () => t('plg.step.issue', { document: doc(), total: money(x!.total, x!.currency), party: isolated(x!.party!) }),
		record_payment: () =>
			t(x!.reference ? 'plg.step.payment_ref' : 'plg.step.payment', {
				amount: money(x!.amount, x!.currency),
				date: date(x!.date),
				document: doc(),
				total: money(x!.total, x!.currency),
				party: isolated(x!.party!),
				reference: isolated(x!.reference ?? '')
			}),
		reconcile_bank_transaction: () =>
			[
				x!.line ? t('plg.step.loan_line', { date: date(x!.line.date), amount: num(x!.line.amount, 2) }) : t('plg.step.loan'),
				...x!.loans!.map((l) => t('plg.step.loan_gap', { loan: isolated(l.name), amount: money(l.amount) }))
			].join(' ')
	}[x?.op ?? ''];
	return x && what ? `${isolated(x.plugin)}: ${what()}` : typeof answer.summary === 'string' ? answer.summary : '';
}

/** Catalogue facts for any permission id; sites are always high-risk internet access. */
export function describe(id: string, catalog: CatalogEntry[]): Perm {
	const hit = catalog.find((c) => c.id === id);
	if (hit) return hit;
	return isHost(id) ? { id, group: 'internet', risk: 'high', critical: false } : { id, group: 'other', risk: 'high', critical: false };
}

/** The dialog's list: asked permissions plus each site as its own entry (from `hosts` when not asked as `net:`). */
export function consentList(ins: Pick<Inspection, 'permissions' | 'hosts'>): Perm[] {
	const asked = new Set(ins.permissions.map((p) => p.id));
	const sites = ins.hosts.filter((h) => !asked.has(`net:${h}`)).map((h): Perm => ({ id: `net:${h}`, group: 'internet', risk: 'high', critical: false }));
	return [...ins.permissions, ...sites];
}

/** Permissions grouped by catalogue group, groups in catalogue order, items in the given order. */
export function groupPerms<T extends { group: string }>(perms: T[]): { group: string; items: T[] }[] {
	const out: { group: string; items: T[] }[] = [];
	for (const p of perms) {
		const g = out.find((x) => x.group === p.group);
		if (g) g.items.push(p);
		else out.push({ group: p.group, items: [p] });
	}
	const rank = (g: string) => (GROUPS.includes(g) ? GROUPS.indexOf(g) : GROUPS.length);
	return out.sort((a, b) => rank(a.group) - rank(b.group));
}

/** Required permissions still unticked (install stays disabled while any are left). */
export const missingRequired = (perms: Perm[], granted: string[]) => perms.filter((p) => p.required && !granted.includes(p.id)).map((p) => p.id);

/** A dangerous combination is live once every permission in it is ticked. */
export const comboLive = (c: Combo, granted: string[]) => c.permissions.every((id) => granted.includes(id));

/** Ticks a fresh dialog starts with: none for a new plugin; for an update, what is already granted and still asked. */
export const initialGrant = (ins: Pick<Inspection, 'installed'>, perms: Perm[]) =>
	ins.installed ? perms.map((p) => p.id).filter((id) => ins.installed!.granted.includes(id) || namedLabel(id, ins.installed!.granted) !== '') : [];

/** Shape of a widget's data, so the dashboard picks how to draw it. */
export function widgetKind(d: WidgetData): 'number' | 'list' | 'table' {
	if (Array.isArray(d)) return 'list';
	if (d && typeof d === 'object' && 'columns' in d) return 'table';
	return 'number';
}
