// The public pages behind a link with a key (files.ts, portal.ts, suppliers.ts, sales.ts): the server holds only
// ciphertext, sealed here as the Rust server seals it.
import { beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { browser, failed, server } from '../../scripts/test-browser.mjs';
import * as files from './files.ts';
import * as portal from './portal.ts';
import { openShare, splitEmails, type Snapshot } from './sales.ts';
import * as suppliers from './suppliers.ts';

beforeEach(() => browser());

const KEY = new Uint8Array(32).map((_, i) => 255 - i);
const FRAGMENT = Buffer.from(KEY).toString('base64url');
const b64u = (b: ArrayBuffer | Uint8Array) => Buffer.from(b as Uint8Array).toString('base64url');
const gcm = (aad: string, iv: Uint8Array) => ({ name: 'AES-GCM', iv, additionalData: new TextEncoder().encode(aad) });
const aes = (use: KeyUsage) => crypto.subtle.importKey('raw', KEY, 'AES-GCM', false, [use]);
async function seal(aad: string, plain: unknown) {
	const iv = crypto.getRandomValues(new Uint8Array(12));
	const data = plain instanceof Uint8Array ? plain : new TextEncoder().encode(JSON.stringify(plain));
	return { nonce: b64u(iv), data: b64u(await crypto.subtle.encrypt(gcm(aad, iv), await aes('encrypt'), data)) };
}
const unseal = async (aad: string, body: { nonce: string; data: string }) =>
	Buffer.from(await crypto.subtle.decrypt(gcm(aad, Buffer.from(body.nonce, 'base64url')), await aes('decrypt'), Buffer.from(body.data, 'base64url')));
const proof = async (prefix: string) => b64u(await crypto.subtle.digest('SHA-256', Buffer.concat([Buffer.from(prefix), KEY])));

test('A link proves its key with a hash, and a damaged key is refused before the server is asked', async () => {
	const sent = server(() => ({}));
	assert.equal((await files.link('f1', FRAGMENT)).proof, await proof('fiscenvo-files:'));
	assert.equal((await portal.link('p1', FRAGMENT)).proof, await proof('fiscenvo-portal:'));
	for (const open of [files.link, portal.link]) for (const bad of ['', 'AAAA', '%%%']) await assert.rejects(open('x', bad), { code: 'bad' });
	assert.equal(sent.length, 0);
});

test('A file link opens its page and files; the key itself never leaves the browser', async () => {
	const l = await files.link('f/1', FRAGMENT);
	const page = { kind: 'share', company: 'Acme', name: 'Contract', files: [] };
	const sent = server(async (r) =>
		r.path.endsWith('/items/i1')
			? seal('files-link-item:f/1:i1', new Uint8Array([1, 2, 3]))
			: { ...(await seal('files-link:f/1', page)), status: 'open', expires_at: null, done_at: null, uploads: 2 }
	);
	assert.deepEqual(await files.openLink({ ...l, password: 'pw' }), { page, status: 'open', expires_at: null, done_at: null, uploads: 2 });
	assert.deepEqual([sent[0].path, sent[0].credentials, sent[0].headers], ['/api/file-links/f%2F1', 'omit', { 'X-Link-Proof': l.proof, 'X-Link-Password': 'pw' }]);
	assert.ok(!JSON.stringify(sent).includes(FRAGMENT));
	const blob = await files.fileOf(l, { item: 'i1', name: 'a.pdf', mime: 'application/pdf', size: 3 });
	assert.deepEqual([blob.type, [...new Uint8Array(await blob.arrayBuffer())]], ['application/pdf', [1, 2, 3]]);
	// Ciphertext made for another link does not open here.
	server(async () => ({ ...(await seal('files-link:other', page)), status: 'open' }));
	await assert.rejects(files.openLink(l), { code: 'bad' });
});

test('A signer’s acceptance and an uploaded file reach the server encrypted', async () => {
	const l = await files.link('f1', FRAGMENT);
	const document = new Blob(['the contract']);
	const hash = await files.sha256Hex(document);
	assert.equal(hash, Buffer.from(await crypto.subtle.digest('SHA-256', Buffer.from('the contract'))).toString('hex'));
	const sent = server((r) => (r.path.endsWith('/upload') ? { uploads: 3 } : r.path.endsWith('/uaepass') ? { status: 'accepted' } : { done_at: '2026-12-01T10:00:00Z' }));
	assert.equal(await files.accept(l, 'Sara Ali', hash), '2026-12-01T10:00:00Z');
	assert.deepEqual([sent[0].method, sent[0].headers['Content-Type']], ['POST', 'application/json']);
	assert.deepEqual(JSON.parse(String(await unseal('files-link-answer:f1', sent[0].json))), { typed_name: 'Sara Ali', accepted: true, sha256: hash });
	// Larger than one call to String.fromCharCode takes.
	const bytes = new Uint8Array(100_000).map((_, i) => i);
	assert.equal(await files.upload(l, new File([bytes], 'رخصة.pdf')), 3);
	const plain = await unseal('files-link-upload:f1', sent[1].json);
	const newline = plain.indexOf(10);
	assert.deepEqual(JSON.parse(String(plain.subarray(0, newline))), { name: 'رخصة.pdf' });
	assert.deepEqual(new Uint8Array(plain.subarray(newline + 1)), bytes);
	assert.equal(await files.uaepassBack(l, 'finished', 'proc-1'), 'accepted');
	assert.deepEqual(sent[2].json, { status: 'finished', signer_process_id: 'proc-1' });
	assert.equal(files.uaepassKey('f1'), 'uaepass-link:f1');
});

test('A file link tells why it does not open', async () => {
	const l = await files.link('f1', FRAGMENT);
	const cases: [number, string, string][] = [
		[410, '', 'gone'], [404, '', 'bad'], [429, '', 'busy'], [401, 'password_required', 'password'], [403, 'wrong_password', 'wrong_password'],
		[409, 'too_many_uploads', 'full'], [409, 'already_signed', 'signed']
	];
	for (const [status, error, code] of cases) {
		server(() => [status, { error }]);
		await assert.rejects(files.openLink(l), { code }, `${status} ${error}`);
	}
	server(() => new Response('<html>', { status: 503 }));
	await assert.rejects(files.openLink(l), { message: 'HTTP 503' });
});

test('The customer portal opens its snapshot and documents, and answers a quote for the version shown', async () => {
	const l = await portal.link('p1', FRAGMENT);
	const page = { v: 1, seller: { name: 'Acme' }, documents: [] };
	const sent = server(async (r) =>
		r.path.includes('/files/') ? seal('portal-file:p1:d1', new Uint8Array([37, 80])) : r.path.includes('/quotes/') ? new Response(null, { status: 204 })
		: { ...(await seal('portal:p1', page)), refreshed_at: 'now', expires_at: null, answers: [] });
	assert.deepEqual(await portal.openPortal(l), { page, refreshed_at: 'now', expires_at: null, answers: [] });
	const pdf = await portal.pdfOf(l, 'd1');
	assert.deepEqual([pdf.type, pdf.size], ['application/pdf', 2]);
	await portal.answer(l, { id: 'q1', version: 'v7' } as portal.PortalQuote, 'accepted');
	assert.deepEqual([sent[2].path, sent[2].json, sent[2].headers['X-Portal-Proof']], ['/api/portal/p1/quotes/q1', { decision: 'accepted', version: 'v7' }, l.proof]);
});

test('The customer portal tells an ended link, a wrong one, a changed quote and a lost network apart', async () => {
	const l = await portal.link('p1', FRAGMENT);
	const opening = async (status: number, body: unknown = {}) => (server(() => [status, body]), portal.openPortal(l).then(() => 'opened', (e) => e.code ?? e.message));
	assert.deepEqual([await opening(410), await opening(404), await opening(500), await opening(200, { nonce: 'AAAA', data: 'AAAA' })], ['gone', 'bad', 'HTTP 500', 'bad']);
	server(failed);
	await assert.rejects(portal.openPortal(l), TypeError);
	const quote = { id: 'q', version: 'v' } as portal.PortalQuote;
	server(() => [409, { error: 'quote_changed' }]);
	await assert.rejects(portal.answer(l, quote, 'declined'), { code: 'changed' });
	server(() => new Response('?', { status: 409 }));
	await assert.rejects(portal.answer(l, quote, 'declined'), { code: 'closed' });
});

test('The supplier’s page opens, answers an order with a note and takes an invoice', async () => {
	const l = await portal.link('s1', FRAGMENT);
	const page = { v: 1, buyer: { name: 'Acme' }, orders: [] };
	const sent = server(async (r) =>
		r.method === 'POST' ? new Response(null, { status: 204 }) : { ...(await seal('supplier-portal:s1', page)), refreshed_at: 'now', expires_at: null, answers: [], uploads: [] });
	assert.deepEqual(await suppliers.openSupplierPortal(l), { page, refreshed_at: 'now', expires_at: null, answers: [], uploads: [] });
	const order = { id: 'o1', version: 'v2' } as suppliers.SupplierOrder;
	await suppliers.answerOrder(l, order, 'rejected', '  too late ');
	await suppliers.answerOrder(l, order, 'accepted', ' ');
	await suppliers.sendInvoice(l, 'o1', 'inv.pdf', 'data:application/pdf;base64,AA==');
	assert.deepEqual(sent.slice(1).map((r) => [r.path, r.json]), [
		['/api/supplier-portal/s1/orders/o1', { decision: 'rejected', version: 'v2', note: 'too late' }],
		['/api/supplier-portal/s1/orders/o1', { decision: 'accepted', version: 'v2' }],
		['/api/supplier-portal/s1/invoices', { po_id: 'o1', filename: 'inv.pdf', file: 'data:application/pdf;base64,AA==' }]
	]);
	const refusal = async (status: number, body: unknown) => (server(() => [status, body]), suppliers.answerOrder(l, order, 'accepted', '').catch((e) => e.code ?? e.message));
	assert.deepEqual(
		[await refusal(410, {}), await refusal(404, {}), await refusal(409, { error: 'order_changed' }), await refusal(409, {}), await refusal(422, { fields: { file: 'file_type' } }), await refusal(400, { error: 'bad_request' }), await refusal(500, {})],
		['gone', 'bad', 'changed', 'closed', 'file_type', 'bad_request', 'HTTP 500']
	);
});

test('A shared invoice opens with its key only, for as long as the server keeps it', async () => {
	const snapshot = { v: 1, kind: 'invoice', doc: { number: 'INV-1' } };
	const sent = server(() => seal('share:s 1', snapshot));
	assert.deepEqual(await openShare('s 1', FRAGMENT), snapshot as unknown as Snapshot);
	assert.deepEqual([sent[0].path, sent[0].credentials], ['/api/share/s%201', 'omit']);
	for (const key of ['AAAA', b64u(new Uint8Array(32))]) await assert.rejects(openShare('s 1', key), { code: 'bad' });
	for (const status of [404, 410]) {
		server(() => [status, {}]);
		await assert.rejects(openShare('s 1', FRAGMENT), { code: 'gone' });
	}
	server(() => [500, {}]);
	await assert.rejects(openShare('s 1', FRAGMENT), { message: 'HTTP 500' });
	assert.deepEqual(splitEmails(' a@x.ae, b@y.ae;c@z.ae\n'), ['a@x.ae', 'b@y.ae', 'c@z.ae']);
});

test('A link’s badge, and a batch’s and an IBAN check’s colour', () => {
	const l = { revoked: false, expired: false, status: 'open', kind: 'share' } as const;
	assert.deepEqual([l, { ...l, expired: true }, { ...l, expired: true, status: 'signed' as const }, { ...l, revoked: true, expired: true }].map(files.linkState), ['open', 'expired', 'signed', 'revoked']);
	assert.deepEqual(['paid', 'on_hold', 'pending', 'unpaid', 'anything'].map(suppliers.tone), ['ok', 'danger', 'warn', '', '']);
	const check = (valid: boolean, result: string) => suppliers.ibanOutcome({ valid, result } as suppliers.IbanCheck);
	assert.deepEqual([check(false, 'matched'), check(true, 'matched'), check(true, 'not_matched'), check(true, 'unknown')], [
		{ key: 'invalid', tone: 'danger' }, { key: 'matched', tone: 'ok' }, { key: 'not_matched', tone: 'danger' }, { key: 'unknown', tone: '' }
	]);
});
