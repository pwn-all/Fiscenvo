// Records of the company as the app names, finds and links them (custom.ts, dimensions.ts, files.ts, purchasing.ts,
// cheques.ts, marketplaces.ts, crm.ts, notices.ts, projects.ts, items.ts, outreach.ts, attendance.ts, mailpresets.ts).
import { beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { browser, failed, server } from '../../scripts/test-browser.mjs';
import { weekdays } from './attendance.ts';
import { actions, type Cheque } from './cheques.ts';
import { countryName } from './countries.ts';
import { dataUrl, neighbour, people, totals, type Deal, type Stage } from './crm.ts';
import * as custom from './custom.ts';
import { dimensionsOf, namedIn, sharesLabel, withShares, type Dimension } from './dimensions.ts';
import { atBank, type DdCollection } from './directdebits.ts';
import * as files from './files.ts';
import type { SettlementMapping } from './importers.ts';
import { emptyItem } from './items.ts';
import { MAIL_PRESETS, preset, presetOf } from './mailpresets.ts';
import { presetsFor, restoreMapping, saveMapping, settlementForm } from './marketplaces.ts';
import { dismissedNotices, dismissNotice, noticeId, toInvoiceNotice, type Notice } from './notices.ts';
import { blankCampaign } from './outreach.ts';
import { emptyProject } from './projects.ts';
import { decideUrl, recordHref as requestHref, type ApprovalRequest } from './purchasing.ts';

beforeEach(() => browser());

const field = (f: Partial<custom.FieldDef>): custom.FieldDef => ({ key: 'k', record: 'customer', label: 'K', type: 'text', options: [], required: false, print: false, list: false, ...f });

// --- Links to records ---------------------------------------------------------------------------------------------

const ROUTES = new URL('../routes/', import.meta.url);
/** The page of a path (`[id]` for any name), or null when the app has none. */
function pageOf(path: string): string | null {
	let dir = ROUTES;
	for (const part of path.split('/').filter(Boolean)) {
		const next = [part, ...readdirSync(dir).filter((d) => d.startsWith('['))].find((d) => existsSync(new URL(`${encodeURIComponent(d)}/`, dir)));
		if (!next) return null;
		dir = new URL(`${encodeURIComponent(next)}/`, dir);
	}
	const page = new URL('+page.svelte', dir);
	return existsSync(page) ? readFileSync(page, 'utf8') : null;
}

test('Every link to a record opens a page of the app that knows the tab or the record it names', () => {
	const request = (kind: string) => requestHref('c1', { kind, record_id: 'r1', parent_id: 'p1' } as ApprovalRequest);
	const hrefs = [
		...files.LINK_KINDS.map((kind) => files.recordHref('c1', { kind, id: 'r1' })),
		...custom.OBJECTS.map((o) => custom.recordHref('c1', o, 'r1')!),
		...['invoice', 'credit_note', 'purchase_order', 'journal', 'dd_collection', 'bill'].map(request)
	];
	for (const href of hrefs) {
		assert.ok(href?.startsWith('/c/c1/'), href);
		const [path, query] = href.split('?');
		const page = pageOf(path);
		assert.ok(page, `no page for ${href}`);
		for (const [name, value] of new URLSearchParams(query)) {
			assert.ok(page.includes(`get('${name}')`), `${href}: the page does not read ${name}`);
			if (name === 'tab') assert.match(page, new RegExp(`'${value}'`), `${href}: no such tab`);
		}
	}
	assert.equal(custom.recordHref('c1', 'invoice', null), null);
	assert.equal(custom.recordHref('c1', 'unheard_of', 'x'), null);
});

test('An approval is decided where its record lives', () => {
	const url = (kind: string) => decideUrl('c1', { kind, record_id: 'r', parent_id: 'p' } as ApprovalRequest, 'approve').replace('/api/companies/c1/', '');
	assert.deepEqual(['invoice', 'credit_note', 'purchase_order', 'journal', 'dd_collection', 'bill'].map(url), [
		'invoices/r/approve', 'invoices/r/approve', 'purchase-orders/r/approve', 'ledger/journals/r/approve', 'direct-debits/collections/r/approve', 'purchase-orders/p/bills/r/approve'
	]);
});

test('A deal or task keeps showing the member who has left; nobody is offered twice', () => {
	const members = [{ user_id: 'u1', name: 'Omar' }];
	assert.deepEqual(people(members, 'u2', 'Sam'), [{ value: 'u2', label: 'Sam' }, { value: 'u1', label: 'Omar' }]);
	assert.deepEqual(people(members, 'u1', 'Omar'), [{ value: 'u1', label: 'Omar' }]);
	assert.deepEqual(people(members, null, null), [{ value: 'u1', label: 'Omar' }]);
});

// --- Custom fields ------------------------------------------------------------------------------------------------

test('Custom fields are fetched once per company, again after a failure, a change or on demand', async () => {
	const settings = (label: string) => ({ fields: [field({ label })], updated_at: 'v1' });
	server(failed);
	await assert.rejects(custom.loadFields('c1'), { error: 'network' });
	let sent = server((r) => (r.method === 'PUT' ? { ...r.json, updated_at: 'v2' } : settings('A')));
	assert.equal((await custom.loadFields('c1'))[0].label, 'A');
	await custom.loadFields('c1');
	assert.equal(sent.length, 1);
	assert.equal((await custom.saveDefinitions('c1', settings('B') as custom.FieldSettings)).updated_at, 'v2');
	assert.equal((await custom.loadFields('c1'))[0].label, 'B');
	assert.equal(sent.length, 2);
	assert.equal((await custom.loadFields('c1', true))[0].label, 'A');
	sent = server(() => settings('C'));
	await custom.loadFields('c2');
	assert.equal(sent[0].path, '/api/companies/c2/custom-fields');
});

test('Every kind of record can be picked in a link field, by a name people know', async () => {
	const row = { id: 'id-1', name: 'Name', number: 'N-1', supplier_name: 'Vendor', title: 'Title', employee_name: 'Sara', month: '2026-11' };
	server((r) => {
		const key = { projects: 'projects', members: 'members', leave: 'requests', approved: 'timesheets', 'payment-batches': 'batches' }[r.path.split('/').at(-1)!];
		return key ? { [key]: [row] } : [row];
	});
	const label = async (t: custom.LinkTarget | custom.ObjectKey) => (await custom.linkOptions('c1', t)).map((o) => `${o.value} ${o.label}`).join();
	for (const t of ['customer', 'item', 'project', 'employee', 'member', 'supplier', 'file', 'person', 'applicant'] as const) assert.equal(await label(t), 'id-1 Name', t);
	for (const t of ['invoice', 'quote', 'purchase_order', 'sales_order', 'delivery_note', 'payment_batch'] as const) assert.equal(await label(t), 'id-1 N-1', t);
	assert.deepEqual([await label('expense'), await label('deal'), await label('leave'), await label('timesheet')], ['id-1 Vendor', 'id-1 Title', 'id-1 Sara', 'id-1 Name · 2026-11']);
	assert.deepEqual(await custom.linkOptions('c1', 'other' as custom.LinkTarget), []);
	// A draft without a number shows its customer; a member goes by the user's id; a payee without a record is left out.
	server(() => [{ id: 'draft-0001', customer_name: 'Acme' }, { id: 'nameless-1' }]);
	assert.deepEqual((await custom.linkOptions('c1', 'invoice')).map((o) => o.label), ['Acme', 'nameless']);
	server(() => ({ members: [{ user_id: 'u1', name: 'Omar' }] }));
	assert.deepEqual(await custom.linkOptions('c1', 'member'), [{ value: 'u1', label: 'Omar' }]);
	server(() => [{ id: null, name: 'Once' }, row]);
	assert.equal((await custom.linkOptions('c1', 'supplier')).length, 1);
});

test('Lists name the records their link fields point to, and go on without a kind the member cannot read', async () => {
	const sent = server((r) => (r.path.endsWith('/customers') ? [{ id: 'a', name: 'Acme' }] : [403, { error: 'forbidden' }]));
	const links = [field({ type: 'link', link: 'customer' }), field({ type: 'link', link: 'customer', key: 'k2' }), field({ type: 'link', link: 'deal' }), field({})];
	const names = await custom.linkNames('c1', links);
	assert.deepEqual(names, { a: 'Acme' });
	assert.equal(sent.length, 2);
	assert.equal(custom.display(links[0], 'a', String, names), 'Acme');
});

test('A field’s label and help follow the language; lists show and filter the fields marked for them', () => {
	const f = field({ label: 'Size', label_ar: 'الحجم', help: 'In cm', help_ar: 'سم', type: 'choice', list: true });
	assert.deepEqual([custom.labelOf(f, 'ar'), custom.labelOf(f, 'ru'), custom.helpOf(f, 'ar'), custom.helpOf(f, 'en'), custom.helpOf(field({}), 'ar')], ['الحجم', 'Size', 'سم', 'In cm', undefined]);
	assert.deepEqual(custom.listFields([f, field({}), field({ record: 'item', list: true })], 'customer'), [f]);
	assert.deepEqual(custom.TYPES.filter((type) => custom.filterable(field({ type }))), ['yes_no', 'choice', 'multi_choice']);
	const rule = custom.emptyRule();
	assert.ok(custom.EVENTS[rule.object].includes(rule.event));
});

// --- Dimensions ---------------------------------------------------------------------------------------------------

const branch: Dimension = { id: 'b', name: 'Branch', values: [{ id: 'dxb', name: 'Dubai' }, { id: 'auh', name: 'Abu Dhabi' }] };

test('Dimensions are fetched once per company; a failed fetch hides them until the next one, not for good', async () => {
	server(failed);
	assert.deepEqual(await dimensionsOf('c1'), []);
	const sent = server(() => [branch]);
	assert.deepEqual(await dimensionsOf('c1'), [branch]);
	await dimensionsOf('c1');
	assert.equal(sent.length, 1);
	await dimensionsOf('c1', true);
	assert.equal(sent.length, 2);
});

test('A line’s shares of one dimension change without touching the others', () => {
	const dims = { dxb: '100', sales: '100' };
	assert.deepEqual(namedIn(branch, dims), ['dxb']);
	assert.deepEqual(withShares(branch, dims, { dxb: '60', auh: '40' }), { sales: '100', dxb: '60', auh: '40' });
	assert.deepEqual(withShares(branch, undefined, {}), {});
	assert.deepEqual([sharesLabel(branch, dims), sharesLabel(branch, { dxb: '60.00', auh: '40' }), sharesLabel(branch, undefined)], ['Dubai', 'Dubai 60% · Abu Dhabi 40%', '']);
});

// --- Files --------------------------------------------------------------------------------------------------------

test('Files: who sees a linked one, what may be uploaded, and how size and type are shown', () => {
	const level = (closed: string) => (a: string) => (a === closed ? 'none' : 'view');
	assert.equal(files.seesLink('payment_batch', level('bank'), true), false);
	assert.equal(files.seesLink('payment_batch', level(''), false), true);
	assert.equal(files.seesLink('payroll_run', level(''), false), false, 'payroll is for owners and admins');
	assert.equal(files.seesLink('payroll_run', level(''), true), true);
	assert.equal(files.seesLink('invoice', level('files'), true), false);
	assert.deepEqual([files.uploadProblem('a.PDF', 10), files.uploadProblem('a.exe', 10), files.uploadProblem('pdf', 10), files.uploadProblem('a.pdf', 0), files.uploadProblem('a.pdf', files.FILE_MAX + 1)], [null, 'file_type', 'file_type', 'file_type', 'file_too_large']);
	assert.deepEqual([1, 2048, 5 * 1048576].map(files.size), ['1 KB', '2 KB', '5.0 MB']);
	const types = ['application/pdf', 'image/png', 'text/csv', 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet', 'text/plain', 'application/msword'];
	assert.deepEqual(types.map(files.kindOf), ['pdf', 'image', 'sheet', 'sheet', 'text', 'doc']);
	assert.deepEqual(types.map(files.previewable), [true, true, false, false, false, false]);
});

test('Folders make a tree with its breadcrumbs; tags are listed by use and entered once', () => {
	const folder = (id: string, parent_id: string | null) => ({ id, parent_id, name: id.toUpperCase() }) as files.Folder;
	const folders = [folder('a', null), folder('b', 'a'), folder('c', 'b'), folder('d', null)];
	assert.deepEqual(files.tree(folders).map((f) => `${f.depth}${f.id}`), ['0a', '1b', '2c', '0d']);
	assert.deepEqual(files.trail(folders, 'c').map((f) => f.id), ['a', 'b', 'c']);
	assert.deepEqual([files.trail(folders, null), files.trail(folders, 'gone')], [[], []]);
	const loop = [folder('x', 'y'), folder('y', 'x')];
	assert.equal(files.trail(loop, 'x').length, 12, 'a damaged tree ends');
	const file = (...tags: string[]) => ({ tags }) as files.FileItem;
	assert.deepEqual(files.tagsOf([file('b', 'a'), file('c', 'b'), file()]), ['b', 'a', 'c']);
	assert.deepEqual(files.parseTags(' Lease, lease,,2026 '), ['Lease', '2026']);
	const typed = { typed_name: 'Sara', accepted_at: 't1' } as files.Evidence;
	const pass = { method: 'uaepass', signer: null, signed_at: 't2', timestamp: 't3' } as files.Evidence;
	assert.deepEqual([files.signedBy(typed), files.signedBy(pass)], [{ name: 'Sara', at: 't1' }, { name: '—', at: 't3' }]);
});

test('A picked file is read as a data URL, and a file that cannot be read is an error', async () => {
	browser({
		FileReader: class {
			result = '';
			error = new Error('unreadable');
			onload = () => {};
			onerror = () => {};
			async readAsDataURL(b: Blob) {
				if (b.size === 0) return this.onerror();
				this.result = `data:${b.type};base64,${Buffer.from(await b.arrayBuffer()).toString('base64')}`;
				this.onload();
			}
		}
	});
	for (const read of [files.readDataUrl, (b: Blob) => dataUrl(b as File)]) {
		assert.equal(await read(new Blob(['hi'], { type: 'text/plain' })), 'data:text/plain;base64,aGk=');
		await assert.rejects(read(new Blob([])), { message: 'unreadable' });
	}
});

// --- Cheques, marketplaces, deals ---------------------------------------------------------------------------------

test('A cheque offers what the bank and the books allow in its state', () => {
	const cheque = (direction: 'in' | 'out', status: string, links = 0, cleared: object | null = null) => actions({ direction, status, links: Array(links), cleared } as unknown as Cheque);
	assert.deepEqual(cheque('in', 'held'), ['return', 'allocate']);
	assert.deepEqual(cheque('in', 'in_hand', 1), ['deposit', 'clear', 'bounce', 'partial', 'return']);
	assert.deepEqual(cheque('in', 'in_hand'), ['deposit', 'bounce', 'return', 'allocate'], 'nothing to clear against yet');
	assert.deepEqual(cheque('in', 'bounced', 1), ['deposit', 'return', 'replace']);
	assert.deepEqual(cheque('out', 'issued', 1), ['clear', 'bounce', 'partial', 'return', 'cancel']);
	assert.deepEqual(cheque('out', 'held'), ['return', 'cancel', 'allocate']);
	assert.deepEqual(cheque('out', 'partly_paid', 1), ['clear']);
	assert.deepEqual(cheque('in', 'cleared', 1, { line: null }), ['bounce'], 'cleared by hand');
	assert.deepEqual(cheque('in', 'cleared', 1, { line: 'l1' }), [], 'cleared by a bank line');
	assert.deepEqual(cheque('out', 'cancelled'), ['replace']);
});

test('A settlement mapping is kept by column names and fits the next file only when it has them all', () => {
	const headers = ['Order', 'Date', 'Type', 'Amount', 'Fee'];
	const mapping: SettlementMapping = {
		date: [1], order: 0, emirate: -1, reference: -1, currency: -1, payout: -1, payout_date: -1, type: [2],
		amounts: [{ col: 3, kind: 'type' }, { col: 4, kind: 'fee' as never }], kinds: { Sale: 'sale' as never }, fees_positive: true, date_format: 'dmy' as never
	};
	const saved = saveMapping(mapping, headers, 'noon');
	assert.deepEqual([saved.order, saved.emirate, saved.amounts[1]], ['Order', undefined, { column: 'Fee', kind: 'fee' }]);
	const moved = ['Fee', 'Amount', 'Type', 'Date', 'Order', 'New'];
	const again = restoreMapping(JSON.parse(JSON.stringify(saved)), moved)!;
	assert.deepEqual([again.date, again.order, again.type, again.amounts.map((a) => a.col), again.emirate, again.fees_positive, again.kinds], [[3], 4, [2], [1, 0], -1, true, { Sale: 'sale' }]);
	assert.equal(restoreMapping(saved, ['Order', 'Date', 'Type', 'Amount']), null);
	assert.equal(presetsFor('other').at(-1), '');
	assert.ok(presetsFor('noon').length > 1);
	assert.deepEqual(settlementForm(), { feeInvoice: '', feeExpense: '', overlapOk: false, otherDocument: false, sold: {} });
});

test('Deals move one stage at a time and are summed per currency, exactly', () => {
	const stages = [{ id: 'new' }, { id: 'won' }] as Stage[];
	assert.deepEqual([neighbour(stages, 'new', 1)?.id, neighbour(stages, 'won', 1), neighbour(stages, 'new', -1), neighbour(stages, 'gone', 1)], ['won', null, null, null]);
	const deal = (currency: string, value: string) => ({ currency, value }) as Deal;
	assert.deepEqual(totals([deal('AED', '0.10'), deal('USD', '5'), deal('AED', '0.20')], 'value'), [{ currency: 'AED', amount: '0.30' }, { currency: 'USD', amount: '5.00' }]);
});

test('A direct debit is with the bank while an instalment’s answer is out', () => {
	const c = (...states: string[]) => atBank({ instalments: states.map((status) => ({ status })) } as DdCollection);
	assert.deepEqual([c('paid', 'pending'), c('unknown'), c('paid', 'failed'), c()], [true, true, false, false]);
});

// --- Notices and defaults -----------------------------------------------------------------------------------------

test('Goods delivered but not invoiced: a warning, and past the deadline a danger counting those', () => {
	const notice = (count: number, overdue: number) => toInvoiceNotice({ count, overdue }, '2026-12-01', '/x', 'Open');
	assert.equal(notice(0, 0), null);
	assert.equal(toInvoiceNotice(null, '2026-12-01', '/x', 'Open'), null);
	assert.deepEqual([notice(3, 0)!.code, notice(3, 0)!.n, notice(3, 0)!.tone], ['to_invoice', 3, 'warn']);
	assert.deepEqual([notice(3, 2)!.code, notice(3, 2)!.n, notice(3, 2)!.tone], ['to_invoice_late', 2, 'danger']);
	assert.notEqual(noticeId(notice(3, 0)!), noticeId(notice(3, 2)!), 'late comes back after a dismissal');
});

test('A dismissed notice stays away in its company; the last fifty are remembered', () => {
	const n = (code: string) => ({ code, date: '2026-12-01' }) as Notice;
	assert.deepEqual(dismissNotice('c1', n('a')), ['a:2026-12-01']);
	assert.deepEqual([dismissedNotices('c1'), dismissedNotices('c2')], [['a:2026-12-01'], []]);
	for (let i = 0; i < 50; i++) dismissNotice('c1', n(`x${i}`));
	assert.deepEqual([dismissedNotices('c1').length, dismissedNotices('c1').includes('a:2026-12-01')], [50, false]);
	localStorage.setItem('notices_dismissed:c1', '{');
	assert.deepEqual(dismissedNotices('c1'), []);
});

test('A mail server is recognised by its host, never by a look-alike', () => {
	assert.deepEqual(['smtp.gmail.com', ' SMTP.Office365.com ', 'imap.zoho.eu', 'mail.acme.ae', 'notgmail.com', '', null].map(presetOf), ['google', 'microsoft', 'zoho', 'other', 'other', null, null]);
	for (const p of MAIL_PRESETS) {
		assert.equal(preset(p.id), p);
		for (const s of [p.smtp, p.imap]) if (s) assert.equal(presetOf(s.host), p.id);
	}
	assert.equal(preset('unknown').id, 'other');
});

test('New records start with the VAT the company may charge', () => {
	assert.deepEqual([emptyItem(true).tax_category, emptyItem(false).tax_category], ['S', 'O']);
	assert.deepEqual([emptyProject(true).tax_category, emptyProject(false).tax_category], ['S', 'O']);
	const campaign = blankCampaign();
	assert.equal(campaign.mode, 'approve', 'nothing is sent without a person');
	assert.ok(campaign.steps.length <= campaign.max_touches && campaign.send_from < campaign.send_until);
	assert.deepEqual([weekdays('en')[0], weekdays('en')[6]], ['Mon', 'Sun']);
	assert.deepEqual([countryName('AE'), countryName('not a code')], ['United Arab Emirates', 'not a code']);
});
