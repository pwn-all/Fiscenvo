// What a screen calls things, and what can be read and reached on it: accounts, stages, menus, plugin steps, amounts that
// are no number, the focus after a question (ledger.ts, crm.ts, plugins.ts, calc.ts, focus.ts and the pages' sources).
import { beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { browser } from '../../scripts/test-browser.mjs';
import { ar, en } from './i18n/dicts.ts';
import { ru } from './i18n/locales/ru.ts';
import { zh } from './i18n/locales/zh.ts';
import { hi } from './i18n/locales/hi.ts';
import { es } from './i18n/locales/es.ts';

browser();
const { i18n } = await import('./i18n/index.svelte.ts');
const { accountName } = await import('./ledger.ts');
const { asTyped, badAmounts, decimalInput } = await import('./calc.ts');
const { dealStage, stageName, storedName } = await import('./crm.ts');
const { giveFocusBack, noteFocus } = await import('./focus.ts');
const { stepText } = await import('./plugins.ts');

beforeEach(() => void (i18n.locale = 'en'));
const languages = Object.entries({ en, ar, ru, zh, hi, es }) as [string, Record<string, string>][];
const root = new URL('../', import.meta.url);
const sources = (readdirSync(root, { recursive: true }) as string[]).filter((f) => f.endsWith('.svelte')).map((f): [string, string] => [f, readFileSync(new URL(f, root), 'utf8')]);
const rust = (file: string) => readFileSync(new URL(`../../../backend/src/${file}`, import.meta.url), 'utf8');

test('An account is named in the reader’s language until the company names it itself', () => {
	i18n.locale = 'ar';
	assert.equal(accountName({ code: '6100', name: 'Rent' }), 'الإيجار');
	// Kept for a role: by the role where the server names it (its code may be another), else by the code.
	assert.equal(accountName({ code: '7151', name: 'Interest expense', role: '7150' }), 'مصروفات الفوائد');
	assert.equal(accountName({ code: '7150', name: 'Interest expense' }), 'مصروفات الفوائد');
	// An account of the company's own, also at a code of the default chart.
	assert.equal(accountName({ code: '7150', name: 'Vans' }), 'Vans');
	assert.equal(accountName({ code: '2150', name: 'Loan of a partner' }), 'Loan of a partner');
	assert.equal(accountName({ code: '1011', name: 'ENBD Current' }), 'ENBD Current');
});

test('Every account the books start with has its name by its code, in every language', () => {
	const src = rust('ledger.rs');
	const codes = Object.fromEntries([...src.matchAll(/pub const (\w+): &str = "(\d{4})";/g)].map((m) => [`acct::${m[1]}`, m[2]!]));
	const list = (name: string) => {
		const at = src.indexOf(`pub const ${name}`);
		return [...src.slice(at, src.indexOf('];', at)).matchAll(/\((acct::\w+|"\d{4}"), "([^"]+)", AccountType/g)].map((m) => [codes[m[1]!] ?? m[1]!.slice(1, -1), m[2]!] as const);
	};
	const all = [...list('DEFAULT_ACCOUNTS').map(([c, n]) => [`lg.acct.${c}`, n]), ...list('ROLE_ACCOUNTS').map(([c, n]) => [`lg.role.${c}`, n])] as [string, string][];
	assert.ok(all.length > 70, 'the chart was not found in the source');
	// The server's own words, or `accountName` would take them for the company's.
	assert.deepEqual(all.filter(([k, n]) => (en as Record<string, string>)[k] !== n), []);
	assert.deepEqual(languages.flatMap(([l, texts]) => all.filter(([k]) => !texts[k]).map(([k]) => `${l} ${k}`)), []);
});

test('No screen builds the label of an account from its code and the server’s English name', () => {
	const bare = /\{(\w+)\.code\}[^`{}]{0,40}\$?\{\1\.name\}/g;
	assert.equal([...'`${a.code} · ${a.name}`'.matchAll(bare)].length, 1);
	assert.deepEqual(sources.flatMap(([f, s]) => [...s.matchAll(bare)].map((m) => `${f}: ${m[0]}`)), []);
});

test('A stage every company starts with is named in the reader’s language until somebody renames it', () => {
	const ids = (file: string, call: RegExp) => [...rust(file).matchAll(call)].map((m) => [m[1]!, m[2]!]);
	const deals = ids('crm.rs', /^ {8}\("(\w+)", "([^"]+)", \d+, "(?:open|won|lost)"\)/gm);
	const applicants = ids('people.rs', /stage\("(\w+)", "([^"]+)"\)/g);
	assert.deepEqual([deals.length, applicants.length], [6, 4]);
	for (const [of, list] of [['crm', deals], ['rcr', applicants]] as const)
		for (const [id, name] of list) for (const [l, texts] of languages) assert.ok(l === 'en' ? texts[`${of}.stage.${id}`] === name : texts[`${of}.stage.${id}`], `${l} ${of}.stage.${id}`);

	i18n.locale = 'ar';
	assert.equal(stageName({ id: 'lead', name: 'Lead' }), 'عميل محتمل');
	assert.equal(stageName({ id: 'new', name: 'New' }, 'rcr'), 'جديد');
	assert.equal(dealStage({ stage: 'won', stage_name: 'Signed' }), 'Signed');
	assert.equal(stageName({ id: 'stage_x1', name: 'Lead' }), 'Lead');
	// Edited in the reader's language: one left alone goes back as it was, one typed over is the company's.
	assert.equal(storedName({ id: 'lead', name: 'عميل محتمل' }), 'Lead');
	assert.equal(storedName({ id: 'lead', name: 'استفسار' }), 'استفسار');
	assert.equal(storedName({ id: 'stage_x1', name: 'زيارة' }), 'زيارة');
});

test('A page has the name its menu has, and a text that sends someone to a page uses it', () => {
	const layout = readFileSync(new URL('routes/c/[cid]/+layout.svelte', root), 'utf8');
	const groups = [...layout.matchAll(/label: t\('([^']+)'\),\s+en: en\[/g)].map((m) => m[1]!);
	const wrong: string[] = [];
	let seen = 0;
	for (const [, path, nav] of layout.matchAll(/link\('(\/[a-z-]+)', '([^']+)'/g)) {
		const page = new URL(`routes/c/[cid]${path}/+page.svelte`, root);
		const title = existsSync(page) && /<h1[^>]*>\{t\('([^']+)'\)/.exec(readFileSync(page, 'utf8'))?.[1];
		const same = title && [nav!, ...groups].find((k) => (en as Record<string, string>)[k] === (en as Record<string, string>)[title]);
		if (!title || !same) continue; // a page with a longer title of its own
		seen++;
		for (const [l, texts] of languages) if (texts[title] !== texts[same]) wrong.push(`${l} ${path}: ${texts[title]}, in the menu ${texts[same]}`);
	}
	assert.ok(seen > 15);
	assert.deepEqual(wrong, []);
	const names: Record<string, string[]> = { 'hx.hr_in_people': ['nav.people'], 'att.not_linked': ['att.nav', 'att.tab_setup', 'att.people'], 'att.exempt_note': ['att.tab_setup', 'att.people'] };
	for (const [l, texts] of languages) for (const [k, parts] of Object.entries(names)) for (const x of parts) assert.ok(texts[k]!.includes(texts[x]!), `${l} ${k} names ${texts[x]}`);
});

test('Only what makes invoices speaks of the next invoice', () => {
	assert.deepEqual(sources.filter(([, s]) => s.includes("'rec.next'")).map(([f]) => f), ['routes/c/[cid]/recurring/+page.svelte']);
});

test('What a plugin is allowed to do is asked in the reader’s language, from the server’s facts', () => {
	const plain = (s: string) => s.replace(/[\u2066-\u2069\u200e\u200f]/g, '').replaceAll('\u00a0', ' ');
	const issue = { summary: 'Probe: Issue invoice: draft 2026-12-28 AED 10.50, Gulf Interiors FZE', step: { op: 'issue_invoice', plugin: 'Probe', document: { number: null, date: '2026-12-28' }, currency: 'AED', total: '10.50', party: 'Gulf Interiors FZE' } };
	assert.equal(plain(stepText(issue)), 'Probe: Issue the draft of 28 Dec 2026, AED 10.50, Gulf Interiors FZE');
	const paid = { op: 'record_payment', plugin: 'Probe', document: { number: 'INV-7', date: '2026-12-01' }, currency: 'USD', total: '1050.00', party: 'Oasis', amount: '100', date: '2026-12-02', reference: 'TT-9' };
	assert.equal(plain(stepText({ step: paid })), 'Probe: Record a payment of $100.00 on 2 Dec 2026 for INV-7, $1,050.00, Oasis, reference TT-9');
	assert.ok(!stepText({ step: { ...paid, reference: null } }).includes('reference'));
	const gap = { op: 'reconcile_bank_transaction', plugin: 'Probe', line: { date: '2026-12-03', amount: '-5150.00' }, loans: [{ name: 'Van loan', amount: '150.00' }] };
	assert.equal(plain(stepText({ step: gap })), 'Probe: Final settlement of a loan by the bank line of 3 Dec 2026, -5,150. Van loan: AED 150.00 of principal booked against interest.');
	i18n.locale = 'ar';
	assert.match(plain(stepText(issue)), /^Probe: إصدار المسودة المؤرخة .*10\.50.*، Gulf Interiors FZE$/);
	// Another version of the server: its own sentence.
	assert.equal(stepText({ summary: 'Probe: Something new', step: { op: 'something_new', plugin: 'Probe' } }), 'Probe: Something new');
	assert.equal(stepText({ summary: 'Probe: Pay', step: null }), 'Probe: Pay');
	// Every critical change a plugin can ask for has its sentence: the operations behind a critical permission, and the match
	// that closes a loan (`registry::effective_access`).
	const src = rust('plugins/runtime.rs');
	const critical = [...rust('plugins/manifest.rs').matchAll(/"([a-z.]+)",[^"]*"[a-z]+",[^"]*"critical"/g)].map((m) => m[1]!);
	const ops = [...src.slice(src.indexOf('const OPS'), src.indexOf('// Not agent tools')).matchAll(/\("(\w+)", "([a-z.]+)"\)/g)];
	const asked = ops.filter((m) => critical.includes(m[2]!) && m[2] !== 'payroll.read').map((m) => m[1]!);
	assert.deepEqual([critical.includes('sales.issue'), asked], [true, ['issue_invoice', 'record_payment']]);
});

test('An amount that is no number, or could be two, is found by the name the server gives its field', () => {
	const keys = ['amount', 'vat', 'basic'];
	const body = { corrections: [{ box: '1b', amount: '100', vat: '' }, { box: 'abc', amount: 'abc', vat: '-5.00' }], previous_app: { c1: { '6': { amount: decimalInput(asTyped('1,500')), vat: '75' } } }, notes: 'x', basic: null };
	assert.deepEqual(badAmounts(body, keys), { 'corrections.1.amount': 'invalid_decimal' });
	i18n.locale = 'ru';
	const typed = { ...body, previous_app: { c1: { '6': { amount: decimalInput(asTyped('1,500')), vat: '75' } } }, basic: asTyped('9,000') };
	assert.deepEqual(badAmounts(typed, keys), { 'corrections.1.amount': 'invalid_decimal', 'previous_app.c1.6.amount': 'invalid_decimal', basic: 'invalid_decimal' });
	assert.deepEqual(badAmounts({ basic: '9000,50', amount: '9 000' }, keys), {});
});

test('After a question the focus is back on the button that asked, once it can take it', () => {
	const seen: string[] = [];
	const body = {};
	let mutated = () => {};
	let watching = 0;
	class Observer {
		constructor(run: () => void) { mutated = run; }
		observe() { watching++; }
		disconnect() { watching--; }
	}
	const doc = { body, activeElement: body as unknown };
	const el = (name: string, disabled = false) => ({ name, disabled, isConnected: true, matches() { return this.disabled; }, focus() { seen.push(name); doc.activeElement = this; } });
	browser({ document: doc, MutationObserver: Observer });
	const focus = (e: unknown, aside = false) => noteFocus({ target: e as EventTarget }, aside);

	const save = el('save', true);
	focus(save);
	focus(el('cancel'), true); // inside the question
	giveFocusBack();
	assert.deepEqual([seen, watching], [[], 1], 'the form is still busy');
	mutated();
	assert.deepEqual([seen, watching], [[], 1]);
	save.disabled = false;
	mutated();
	assert.deepEqual([seen, watching], [['save'], 0]);

	// The close button of the question just closed still has it: the form's button takes it.
	doc.activeElement = { closest: () => ({}) };
	giveFocusBack();
	assert.deepEqual(seen, ['save', 'save']);
	seen.pop();

	// Something else has the focus, or the button is gone: left alone.
	giveFocusBack();
	assert.deepEqual(seen, ['save']);
	doc.activeElement = body;
	save.isConnected = false;
	giveFocusBack();
	assert.deepEqual([seen, watching], [['save'], 0]);
	browser();
});

test('A dialog over a dialog has a title of its own, and no card cuts off its table', () => {
	const modal = sources.find(([f]) => f.endsWith('/Modal.svelte'))![1];
	assert.match(modal, /aria-labelledby="\{(\w+)\}-title"[\s\S]*<h2 id="\{\1\}-title">/);
	// `.card.flush` hides what is wider: the part that scrolls sits inside it.
	assert.deepEqual(sources.flatMap(([f, s]) => [...s.matchAll(/class="([^"]*)"/g)].filter((m) => /\bflush\b/.test(m[1]!) && /\btable-wrap\b/.test(m[1]!)).map(() => f)), []);
});

test('A button that sends, books, moves or makes something names the version the page shows', () => {
	const buttons: Record<string, string[]> = {
		'routes/c/[cid]/quotes/[id]/+page.svelte': ['${base}/status', '${base}/${path}'],
		'routes/c/[cid]/orders/[id]/+page.svelte': ['${base}/status', '${base}/invoice', '${base}/variation', '${base}/deliver', '${base}/deposit'],
		'routes/c/[cid]/deliveries/[id]/+page.svelte': ['${base}/deliver', '${base}/cancel', '${base}/invoice'],
		'routes/c/[cid]/purchase-orders/[id]/+page.svelte': ['${base}/email', '${base}/mark-sent', '${base}/receive', '${base}/receipts/take-back', '${base}/bill', '${base}/close', '${base}/cancel', '${base}/supplier'],
		'routes/c/[cid]/recurring/[id]/+page.svelte': ['${base}/pause', '${base}/change', '${base}/cancel'],
		'routes/c/[cid]/invoices/[id]/+page.svelte': ['${path}/issue'],
		'routes/c/[cid]/crm/campaigns/[id]/+page.svelte': ['${base}/campaigns/${id}/status'],
		'lib/components/SendShare.svelte': ['${base}/email', '${base}/whatsapp'],
		'lib/components/StockTransfers.svelte': ['/stock/transfers/${id}/${action}'],
		'lib/components/ReportPacks.svelte': ['/report-packs/${p.id}/email'],
		'lib/components/RecurringSchedules.svelte': ['${url}/${id}/pause'],
		'lib/components/Cheques.svelte': ['${base}/cheques/${c.id}/replace', '${base}/cheques/${c.id}/${action}'],
		'lib/components/ledger/FixedAssets.svelte': ['${base}/${editing.id}/reverse', '${base}/${a.id}/reverse'],
		'lib/components/Timesheet.svelte': ['/timesheet`, {']
	};
	const text = Object.fromEntries(sources);
	const unnamed = Object.entries(buttons).flatMap(([file, paths]) =>
		paths.flatMap((path) => {
			// What each call of this path sends: the rest of its line, or as far as the object it opens there goes.
			const calls = text[file]!.split(path).slice(1).map((rest) => (/^.*\{\n/.test(rest) ? rest.split('});')[0]! : rest.split('\n')[0]!));
			if (!calls.length) return [`${file}: ${path} is not there`];
			return calls.filter((c) => !/updated_at/.test(c) && !/\bbody\b/.test(c)).map(() => `${file}: ${path}`);
		})
	);
	assert.deepEqual(unnamed, []);
	assert.deepEqual(Object.keys(buttons).filter((f) => !text[f]!.includes('changedMeanwhile(')), []);
});

test('A form put on the present version takes no default of its page for a field somebody emptied', () => {
	const kept = /\w\?\.\w+ \?\? (customerId|dealId|projectId|app\.me\?\.user)/;
	assert.ok(kept.test("s?.customer_id ?? customerId"));
	const forms = sources.filter(([f]) => /(Deal|Task|Contract)Form\.svelte$/.test(f));
	assert.equal(forms.length, 3);
	assert.deepEqual(forms.filter(([, s]) => kept.test(s)).map(([f]) => f), []);
	// The one field that keeps a copy of its own is made anew with the record.
	const terms = sources.filter(([f, s]) => !f.endsWith('PaymentTermsField.svelte') && s.includes('<PaymentTermsField'));
	assert.deepEqual(terms.map(([f]) => f.split('/').at(-1)).sort(), ['+page.svelte', 'CustomerForm.svelte']);
	assert.match(terms.find(([f]) => f.includes('suppliers'))![1], /\{#key supplier\.updated_at\}<PaymentTermsField/);
	assert.match(sources.find(([f]) => f.endsWith('customers/[id]/+page.svelte'))![1], /\{#key customer\.updated_at\}<CustomerForm/);
});
