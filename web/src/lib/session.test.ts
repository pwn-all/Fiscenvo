// Signing in and out and the signed requests (api.ts, auth.ts, device.ts, passkeys.ts, state.svelte.ts).
import { beforeEach, mock, test } from 'node:test';
import assert from 'node:assert/strict';
import { browser, failed, fakeIndexedDB, server } from '../../scripts/test-browser.mjs';
import { arrivals, page, visits } from '../../scripts/test-app.mjs';

const idb = fakeIndexedDB();
browser({ indexedDB: idb });
const api = await import('./api.ts');
const { ApiError } = api;
const auth = await import('./auth.ts');
const device = await import('./device.ts');
const passkeys = await import('./passkeys.ts');
const state = await import('./state.svelte.ts');
const { modals, reloads, signedOut } = await import('./dialog.svelte.ts');
const unsaved = await import('./unsaved.ts');
unsaved.askBeforeLeaving();

beforeEach(() => {
	browser({ indexedDB: idb });
	visits.length = 0;
	state.toasts.length = 0;
	unsaved.unanswered.clear();
});

const b64u = (b: Uint8Array | ArrayBuffer) => Buffer.from(b as Uint8Array).toString('base64url');
const at = (path: string) => browser({ indexedDB: idb, location: new URL(path, 'https://app.test/') });

test('A browser without a device key sends requests unsigned, with its fingerprint', async () => {
	const sent = server(() => ({ ok: true }));
	assert.equal(await device.hasDeviceKey(), false);
	assert.deepEqual(await api.get('/api/health'), { ok: true });
	assert.match(sent[0].headers['X-Einv-Fp'], /^[0-9a-f]{64}$/);
	assert.equal(sent[0].headers['X-Einv-Sig'], undefined);
	assert.equal(sent[0].body, undefined);
	assert.equal(sent[0].credentials, 'same-origin');
});

test('An automatic run did something when any count of its answer is above zero', () => {
	const idle = { sales: { recurring: { issued: 0, failed: 0 }, reminders: { sent: 0 } }, bank: { matched: 0 }, rotated: false, note: 'none', packs: null };
	assert.equal(state.didWork(idle), false);
	assert.equal(state.didWork({ ...idle, bank: { matched: 2 } }), true);
	assert.equal(state.didWork({ rotated: true }), true);
	assert.equal(state.didWork({ skipped: 'role' }), false);
});

test('Signing in registers a new device key, and every later request is signed over time, method, path and body', async () => {
	const log = server((r) => (r.path === '/api/auth/login' ? { user: { id: 'u1' } } : new Response(null, { status: 204 })));
	assert.deepEqual(await auth.authenticate('/api/auth/login', { email: 'a@b.ae' }), { id: 'u1' });
	const { device_key, fingerprint, email } = log[0].json;
	assert.equal(email, 'a@b.ae');
	assert.equal(fingerprint, log[0].headers['X-Einv-Fp']);

	assert.equal(await api.put("/api/customers?q=D'Souza é", { name: 'Ω' }), undefined);
	const r = log[1];
	assert.equal(r.path, '/api/customers?q=D%27Souza%20%C3%A9');
	assert.equal(r.headers['Content-Type'], 'application/json');
	const key = await crypto.subtle.importKey('raw', Buffer.from(device_key, 'base64url'), { name: 'ECDSA', namedCurve: 'P-256' }, false, ['verify']);
	const hash = Buffer.from(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(r.body))).toString('hex');
	const signed = new TextEncoder().encode(`${r.headers['X-Einv-Ts']}\nPUT\n${r.path}\n${hash}`);
	assert.ok(await crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, key, Buffer.from(r.headers['X-Einv-Sig'], 'base64url'), signed));
	assert.ok(Math.abs(Number(r.headers['X-Einv-Ts']) - Date.now()) < 5000);
});

test('A POST without a body sends an empty object, a DELETE none', async () => {
	const sent = server(() => new Response(null, { status: 204 }));
	assert.equal(await api.post('/api/x'), undefined);
	await api.del('/api/x');
	assert.deepEqual([sent[0].method, sent[0].body, sent[1].method, sent[1].body], ['POST', '{}', 'DELETE', undefined]);
});

test('The same write sent twice at once goes out once; a later one, another body and every read go out', async () => {
	const sent = server((r) => (r.method === 'GET' ? {} : { n: 1 }));
	const [a, b] = await Promise.all([api.post('/api/budgets', { name: 'A' }), api.post('/api/budgets', { name: 'A' })]);
	assert.deepEqual([a, b, sent.length], [{ n: 1 }, { n: 1 }, 1]);
	await Promise.all([api.post('/api/budgets', { name: 'A' }), api.post('/api/budgets', { name: 'B' }), api.get('/api/x'), api.get('/api/x')]);
	assert.equal(sent.length, 5);
	const refusing = server(() => [422, { error: 'validation' }]);
	await Promise.allSettled([api.post('/api/x', {}), api.post('/api/x', {})]);
	await assert.rejects(api.post('/api/x', {}));
	assert.equal(refusing.length, 2);
});

test('A device with a wrong clock learns the server’s time and repeats the refused request once', async () => {
	const hour = 3_600_000;
	const answer = (status: number, body: unknown, offset: number) => Response.json(body, { status, headers: { date: new Date(Date.now() + offset).toUTCString() } });
	let sent = server((r) => (Number(r.headers['X-Einv-Ts']) > Date.now() + hour / 2 ? answer(200, { ok: 1 }, hour) : answer(401, { error: 'bad_signature' }, hour)));
	assert.deepEqual(await api.get('/api/me'), { ok: 1 });
	assert.equal(sent.length, 2);
	assert.deepEqual(visits, []);
	// The clock is set right again: a request goes out with the old correction, is refused and repeated.
	sent = server((r) => (Number(r.headers['X-Einv-Ts']) < Date.now() + hour / 2 ? answer(200, { ok: 2 }, 0) : answer(401, { error: 'bad_signature' }, 0)));
	assert.deepEqual(await api.get('/api/me'), { ok: 2 });
	assert.equal(sent.length, 2);
	// Refused though the clock is right: no endless repeating.
	sent = server(() => answer(401, { error: 'bad_signature' }, 0));
	await assert.rejects(api.get('/api/me'), { error: 'bad_signature' });
	assert.equal(sent.length, 1);
});

test('Errors carry the server’s code, message, fields and data; a proxy’s page and a lost network do too', async () => {
	server(() => [422, { error: 'validation', message: 'Check the form', fields: { name: 'required' }, summary: { n: 2 } }]);
	const e = await api.post('/api/x', { a: 1 }).catch((x) => x);
	assert.ok(e instanceof ApiError);
	assert.deepEqual([e.status, e.error, e.message, e.fields, e.data.summary], [422, 'validation', 'Check the form', { name: 'required' }, { n: 2 }]);
	server(() => new Response('<html>', { status: 502, statusText: 'Bad Gateway' }));
	await assert.rejects(api.get('/api/x'), { status: 502, error: 'http_502', message: 'Bad Gateway', fields: {} });
	server(failed);
	await assert.rejects(api.get('/api/x'), { status: 0, error: 'network' });
});

const html = (status = 200) => new Response('<html>Sign in to the guest network', { status, headers: { 'content-type': 'text/html' } });
const cut = () => new Response('{"id":', { headers: { 'content-type': 'application/json' } });
const keys = (sent: { headers: Record<string, string> }[]) => sent.map((r) => r.headers['Idempotency-Key']);
/** What a write sent with this answer throws. */
const refusedWith = async (answer: () => unknown, body: object = { amount: '300.00' }) => {
	const sent = server(answer);
	const e = await api.post('/api/companies/c1/invoices/i1/payments', body).catch((x) => x);
	assert.ok(e instanceof ApiError);
	return { sent, e };
};

test('The words of the server’s parser are shown to nobody: a value that is no number marks its fields', async () => {
	const refusal = (status: number, message: string, plain = false) =>
		server(() => (plain ? new Response(message, { status }) : [status, { error: 'bad_request', message }]));
	const told = async (body: unknown) => {
		const e = await api.post('/api/companies/c1/x', body).then(() => assert.fail('refused'), (e) => e);
		return [state.errorText(e), state.fieldErrors(e)];
	};
	const say = 'Enter a valid number.';
	refusal(400, 'Invalid request: invalid value: string "\\u{2060}1,500", expected a Decimal type representing a fixed-point number');
	assert.deepEqual(await told({ basic: '\u20601,500', pension: { salary: '100' }, lines: [{ amount: '5' }, { amount: '1,500' }] }), [say, { basic: 'invalid_decimal', 'lines.1.amount': 'invalid_decimal' }]);
	refusal(422, 'Failed to deserialize the JSON body into the target type: links[0].amount: invalid value: string "abc", expected a Decimal type representing a fixed-point number at line 1 column 40', true);
	assert.deepEqual(await told({ links: [{ id: 'e1', amount: ' abc ' }] }), [say, { 'links.0.amount': 'invalid_decimal' }]);
	refusal(400, 'Invalid request: missing field `kind`');
	assert.deepEqual(await told({}), ['The request was not understood.', {}]);
	// What the server says for people stays.
	refusal(400, 'Text cannot contain NUL characters');
	assert.deepEqual(await told({}), ['Text cannot contain NUL characters', {}]);
});

test('An answer that is not the server’s is an error, never a success', async () => {
	for (const answer of [html, cut, () => new Response('ok')]) {
		server(answer);
		await assert.rejects(api.get('/api/x'), { status: 0, error: 'network' });
		await assert.rejects(api.post('/api/x', { a: 1 }), { status: 0, error: 'network' });
	}
	server(() => html());
	await assert.rejects(api.getBlob('/api/x.pdf'), { error: 'network' });
	await assert.rejects(api.postFile('/api/x.xlsx', {}), { error: 'network' });
	server(() => new Response('<p>', { headers: { 'content-type': 'text/html', 'content-disposition': 'attachment' } }));
	assert.equal(await (await api.getBlob('/api/files/f1/content')).text(), '<p>', 'an HTML file of the company');
	server(() => new Response(null, { status: 204 }));
	assert.equal(await api.del('/api/x'), undefined);
});

test('A write whose answer was lost is sent again under the same key, until an answer came', async () => {
	let first: string | undefined;
	const running = () => [409, { error: 'request_running' }];
	const refusals = [[401, 'invalid_credentials'], [408, 'timeout'], [429, 'rate_limited'], [409, 'busy'], [403, 'password_change_required'], [503, 'busy'], [503, 'request_interrupted'], [500, 'internal']] as const;
	for (const answer of [failed, () => html(504), () => html(), cut, running, ...refusals.map(([status, error]) => () => [status, { error }]), () => html(404)]) {
		const { sent } = await refusedWith(answer);
		first ??= keys(sent)[0];
		assert.match(first, /^[0-9a-f]{8}-[0-9a-f]{4}-4/);
		assert.deepEqual(keys(sent), [first]);
	}
	const sent = server(() => ({ id: 'p1' }));
	await api.post('/api/companies/c1/invoices/i1/payments', { amount: '300.00' });
	await api.post('/api/companies/c1/invoices/i1/payments', { amount: '300.00' });
	assert.equal(keys(sent)[0], first);
	assert.notEqual(keys(sent)[1], first, 'the next equal payment is another one');
	await api.get('/api/x');
	assert.equal(keys(sent)[2], undefined);
	for (const clear of ['validation_failed', 'request_interrupted', 'request_done', 'confirmation_required']) {
		const before = keys((await refusedWith(() => [409, { error: clear }])).sent)[0];
		assert.notEqual(keys((await refusedWith(() => [409, { error: clear }])).sent)[0], before, clear);
	}
});

type Sent = { method: string; path: string; headers: Record<string, string>; json?: unknown };
/** A server that says `state` of the writes it is asked about and gives the others `answer`. */
const knows = (state: string, answer: (r: Sent) => unknown = () => ({ id: 'p1' })) =>
	server((r: Sent) => (r.path.startsWith('/api/idempotency/') ? { state } : answer(r))) as Sent[];
const seen = (sent: Sent[]) => sent.map((r) => (r.method === 'GET' ? r.path : r.json));
const until = async (done: () => boolean) => {
	for (const end = Date.now() + 5000; Date.now() < end && !done(); ) await new Promise((next) => setImmediate(next));
	assert.ok(done());
};
const PAY = '/api/companies/c1/invoices/i2/payments';
/** A write whose answer is lost: its key. */
const loses = async (path: string, body: object) => {
	const sent = server(failed);
	await assert.rejects(api.post(path, body), { status: 0, error: 'network' });
	assert.equal(sent.length, 1);
	return keys(sent)[0];
};

test('A corrected write first asks what became of the one before: saved, it is not sent', async () => {
	const [plain, corrected] = [{ amount: '300.00' }, { amount: '300.00', reference: 'TT 4711' }];
	let first = await loses(PAY, plain);
	const pages = reloads.n;
	let sent = knows('done');
	const e = await api.post(PAY, corrected).catch((x) => x);
	assert.deepEqual([e.status, e.error, seen(sent)], [409, 'saved_before', [`/api/idempotency/${first}`]]);
	assert.match(state.errorText(e), /What you sent first was saved.*were not sent/);
	assert.equal(reloads.n, pages + 1, 'the page behind shows it');
	await api.post(PAY, corrected);
	assert.deepEqual(seen(sent).slice(1), [corrected], 'told, the person may still add another one');

	// Still running: said so, nothing sent, and asked again next time. Never arrived: the correction goes out as a new one.
	first = await loses(PAY, plain);
	sent = knows('running');
	await assert.rejects(api.post(PAY, corrected), { status: 0, error: 'request_running' });
	assert.equal(sent.length, 1);
	sent = knows('unknown');
	await api.post(PAY, corrected);
	assert.deepEqual(seen(sent), [`/api/idempotency/${first}`, corrected]);
	assert.notEqual(keys(sent)[1], first);

	await loses(PAY, plain);
	sent = knows('interrupted');
	await assert.rejects(api.post(PAY, corrected), { status: 0, error: 'request_interrupted' });
	assert.equal(sent.length, 1);
	// Another place is another matter.
	await loses(PAY, plain);
	sent = knows('done');
	await api.post('/api/companies/c1/customers', corrected);
	assert.deepEqual(seen(sent), [corrected]);
	await api.post(PAY, plain);
});

test('A closed dialog ends its lost write: told when it was done, and the same action again is a new one', async () => {
	const CASH = '/api/companies/c1/pos/sessions/s1/cash';
	const water = { kind: 'out', amount: '50', reason: 'Water' };
	const dialog = {} as HTMLDialogElement;
	const close = () => {
		modals.open = [];
		api.endUnanswered((w) => w.dialog === dialog);
	};
	modals.open = [dialog];
	const first = await loses(CASH, water);
	let sent = knows('done');
	const pages = reloads.n;
	close();
	await until(() => state.toasts.length === 1);
	assert.deepEqual([seen(sent), state.toasts[0].kind, reloads.n], [[`/api/idempotency/${first}`], 'ok', pages + 1]);
	assert.match(state.toasts[0].text, /went through/);
	await api.post(CASH, water);
	assert.deepEqual(seen(sent).slice(1), [water], 'nothing left to ask');
	assert.notEqual(keys(sent)[1], first);

	// Closed while on its way, and never arrived: asked once it is lost, nothing to tell.
	modals.open = [dialog];
	state.toasts.length = 0;
	let drop = () => {};
	sent = knows('unknown', () => new Promise((_, fail) => (drop = () => fail(new TypeError()))));
	const closing = assert.rejects(api.post(CASH, water), { error: 'network' });
	await until(() => sent.length === 1);
	close();
	drop();
	await closing;
	await until(() => sent.length === 2 && !unsaved.unanswered.size);
	assert.equal(state.toasts.length, 0);
});

test('A closed dialog is asked about until the server answers, and an equal action meanwhile is never taken for it', async (t) => {
	const dialog = {} as HTMLDialogElement;
	modals.open = [dialog];
	const first = await loses(PAY, { amount: '50.00' });
	modals.open = [];
	t.mock.timers.enable({ apis: ['setTimeout'] });
	let sent = server(failed) as Sent[];
	api.endUnanswered((w) => w.dialog === dialog);
	await until(() => sent.length === 1);
	// The same payment entered anew asks first.
	await assert.rejects(api.post(PAY, { amount: '50.00' }), { error: 'network' });
	assert.deepEqual(seen(sent), [`/api/idempotency/${first}`, `/api/idempotency/${first}`]);
	sent = knows('done');
	await new Promise((next) => setImmediate(next));
	t.mock.timers.tick(5000);
	await until(() => state.toasts.length === 1);
	assert.deepEqual([seen(sent), unsaved.unanswered.size], [[`/api/idempotency/${first}`], 0]);
});

test('Another write to the same place answered, a lost one beside it is settled too', async () => {
	const held: Record<number, [(v: unknown) => void, (e: Error) => void]> = {};
	const sent = knows('done', (r) => new Promise((give, fail) => (held[(r.json as { n: number }).n] = [give, fail])));
	const [first, second] = [assert.rejects(api.post(PAY, { n: 1 }), { error: 'network' }), api.post(PAY, { n: 2 })];
	await until(() => !!held[1] && !!held[2]);
	held[1][1](new TypeError());
	await first;
	held[2][0]({ id: 'p2' });
	await second;
	await until(() => state.toasts.length === 1);
	assert.deepEqual([sent.length, unsaved.unanswered.size], [3, 0]);
});

test('The next message of a chat goes out, and the same word later is a message of its own', async () => {
	const CHAT = '/api/companies/c1/chats/k1/messages';
	const yes = await loses(CHAT, { message: 'yes' });
	const sent = knows('done');
	for (const message of ['Did you do it?', 'yes']) await api.post(CHAT, { message });
	assert.deepEqual(seen(sent), [`/api/idempotency/${yes}`, { message: 'Did you do it?' }, { message: 'yes' }]);
	assert.equal(new Set([yes, ...keys(sent).slice(1)]).size, 3);
	assert.equal(state.toasts.length, 1);
	await loses(CHAT, { message: 'yes' });
	const busy = knows('running');
	await assert.rejects(api.post(CHAT, { message: 'Hello?' }), { error: 'request_running' });
	assert.equal(busy.length, 1);
	knows('unknown');
	await api.post(CHAT, { message: 'yes' });
});

test('A file whose answer was lost is sent again after others and gets the first answer, not a second copy', async () => {
	const DOCS = '/api/companies/c1/documents';
	const first = await loses(DOCS, { name: 'b.pdf' });
	const told = state.toasts.length;
	const sent = knows('done');
	for (const name of ['c.pdf', 'd.pdf', 'b.pdf', 'b.pdf']) await api.post(DOCS, { name });
	const asked = `/api/idempotency/${first}`;
	assert.deepEqual(seen(sent), [asked, { name: 'c.pdf' }, { name: 'd.pdf' }, { name: 'b.pdf' }, { name: 'b.pdf' }]);
	assert.deepEqual([keys(sent)[3], keys(sent)[4] === first, state.toasts.length], [first, false, told + 1]);

	// Two at once: the answer of one is lost before the other is there.
	const held: Record<string, [(v: unknown) => void, (e: Error) => void]> = {};
	const both = knows('done', (r) => new Promise((give, fail) => (held[(r.json as { name: string }).name] = [give, fail])));
	const [lost, other] = [assert.rejects(api.post(DOCS, { name: 'e.pdf' }), { error: 'network' }), api.post(DOCS, { name: 'f.pdf' })];
	await until(() => !!held['e.pdf'] && !!held['f.pdf']);
	held['e.pdf'][1](new TypeError());
	await lost;
	held['f.pdf'][0]({ id: 'd6' });
	await other;
	const again = api.post(DOCS, { name: 'e.pdf' });
	await until(() => both.length === 3);
	held['e.pdf'][0]({ id: 'd5' });
	await again;
	assert.equal(keys(both)[2], keys(both)[0], 'sent again under its key');
});

test('Previews, the till’s sales and routes without a session are never asked about', async () => {
	const lost = async (path: string, body: object, other: object) => {
		server(failed);
		const e = await api.post(path, body).catch((x) => x);
		const sent = knows('done');
		await api.post(path, other);
		assert.deepEqual(seen(sent), [other], path);
		return state.errorText(e);
	};
	const net = 'Network error. Check your connection.';
	assert.equal(await lost('/api/companies/c1/payment-batches?preview=true', { n: 1 }, { n: 2 }), net);
	assert.equal(await lost('/api/companies/c1/import/customers', { rows: [1], dry_run: true }, { rows: [1], dry_run: false }), net);
	assert.equal(await lost('/api/companies/c1/justification', { invoice: 1 }, { invoice: 2 }), net);
	assert.equal(await lost('/api/careers/j1/apply', { n: 1 }, { n: 2 }), net);
	assert.match(await lost('/api/companies/c1/pos/sales', { seq: 1 }, { seq: 2 }), /answer was lost/);
});

test('A payment done once is found again after the server was busy in between, and a write answered 204 ends its key', async () => {
	const done = new Map<string, unknown>();
	let turn = 0;
	const sent = server((r) => {
		turn++;
		if (turn === 2) return [503, { error: 'busy' }]; // before it looked at the key
		const key = r.headers['Idempotency-Key'];
		if (!done.has(key)) done.set(key, { paid: `${(done.size + 1) * 100}.00` });
		return turn === 1 ? failed() : done.get(key); // the first answer is lost
	});
	const pay = () => api.post<{ paid: string }>('/api/companies/c1/tax-account/entries', { amount: '100.00' });
	await assert.rejects(pay(), { status: 0, error: 'network' });
	await assert.rejects(pay(), { status: 503, error: 'busy' });
	assert.deepEqual(await pay(), { paid: '100.00' });
	assert.equal(new Set(keys(sent)).size, 1);

	const again = server(() => new Response(null, { status: 204 }));
	const redeliver = () => api.post('/api/companies/c1/webhooks/w1/deliveries/d1/redeliver');
	await redeliver();
	await redeliver();
	assert.equal(new Set(keys(again)).size, 2, 'asked for twice on purpose');
});

test('A lost answer says how saving again is safe; signing in only names the network', async () => {
	const { e } = await refusedWith(() => html(504));
	assert.deepEqual([e.status, e.error], [0, 'network']);
	assert.match(state.errorText(e), /answer was lost.*Save again without changes/);
	server(failed);
	for (const call of [api.get('/api/x'), api.post('/api/auth/login', {})]) assert.equal(state.errorText(await call.catch((x) => x)), 'Network error. Check your connection.');
	assert.deepEqual([(await refusedWith(() => [409, { error: 'request_running' }])).e.status, (await refusedWith(() => [409, { error: 'request_done' }])).e.status], [0, 0]);
});

test('Another page ends the lost writes of the page left, but not that of a chat', async () => {
	const go = (to: string) => arrivals.forEach((run) => run({ from: { url: new URL('https://app.test/a') }, to: { url: new URL(to, 'https://app.test/') } }));
	const [CUSTOMERS, CHATS] = ['/api/companies/c1/customers', '/api/companies/c1/chats'];
	const [form, chat, sale] = [await loses(CUSTOMERS, { n: 1 }), await loses(CHATS, { n: 1 }), await loses('/api/companies/c1/pos/sales', { n: 1 })];
	go('/a?tab=2');
	assert.equal(await loses(CUSTOMERS, { n: 1 }), form);
	const sent = knows('done');
	go('/b');
	await until(() => state.toasts.length === 1);
	assert.deepEqual(seen(sent), [`/api/idempotency/${form}`]);
	assert.notEqual(await loses(CUSTOMERS, { n: 1 }), form);
	assert.notEqual(await loses('/api/companies/c1/pos/sales', { n: 1 }), sale);
	assert.equal(await loses(CHATS, { n: 1 }), chat);
});

test('The page loads again behind a dialog once it closes, and never over what was typed on it', () => {
	const typed = (inside: boolean) => ({ target: { closest: () => (inside ? {} : null) } }) as unknown as Event;
	const go = () => arrivals.forEach((run) => run({ from: { url: new URL('https://app.test/a') }, to: { url: new URL('https://app.test/b') } }));
	const n = reloads.n;
	go();
	modals.open = [{} as HTMLDialogElement];
	unsaved.noteEdit(typed(true));
	unsaved.reloadBehind(true);
	assert.equal(reloads.n, n);
	modals.open = [];
	unsaved.reloadBehind();
	unsaved.reloadBehind();
	assert.equal(reloads.n, n + 1, 'once');
	unsaved.noteEdit(typed(false));
	unsaved.reloadBehind(true);
	assert.equal(reloads.n, n + 1);
	go();
});

test('A request the browser had sent twice by itself is signed again at once and signs nobody out', async () => {
	at('/c/c1/invoices/i1');
	const repeated = (r: { headers: Record<string, string> }, sent: number) => (sent === 1 ? [409, { error: 'request_repeated' }] : { key: r.headers['Idempotency-Key'] });
	for (const call of [() => api.post<{ key: string }>('/api/x', { n: 1 }), () => api.get<{ key: string }>('/api/x')]) {
		let n = 0;
		const sent = server((r) => repeated(r, ++n));
		const { key } = await call();
		assert.deepEqual(keys(sent), [key, key], 'the same key');
	}
	const sent = server(() => [409, { error: 'request_repeated' }]);
	await assert.rejects(api.post('/api/x', { n: 1 }), { status: 0, error: 'network' });
	assert.deepEqual([sent.length, visits, signedOut.reason], [2, [], null]);
});

test('A lost session clears the company and goes to sign-in, but not from pages for people signed out', async () => {
	state.app.me = { user: { id: 'u1' } } as never;
	state.app.company = { id: 'c1' } as never;
	at('/c/c1/invoices');
	server(() => [401, { error: 'session_expired' }]);
	await assert.rejects(api.get('/api/me'), { error: 'session_expired' });
	assert.deepEqual(visits, [['/login?reason=session_expired', undefined]]);
	assert.deepEqual([state.app.me, state.app.company], [null, null]);
	for (const path of ['/login', '/reset', '/invite']) {
		at(path);
		await assert.rejects(api.get('/api/me'));
	}
	assert.equal(visits.length, 1);
	// A wrong password is a 401 too, and no lost session.
	at('/c/c1/settings');
	server(() => [401, { error: 'invalid_credentials' }]);
	await assert.rejects(api.post('/api/x'));
	assert.equal(visits.length, 1);
});

const lost = () => server(() => [401, { error: 'session_expired' }]);
test('A lost session keeps a page with unsaved work, and a background request never leaves any page', async () => {
	at('/c/c1/invoices/new');
	const me = { user: { id: 'u1', email: 'a@b.ae' } } as never;
	state.app.me = me;
	state.app.company = { id: 'c1' } as never;
	lost();
	await assert.rejects(api.poll('/api/companies/c1/notifications'), { error: 'session_expired' });
	assert.deepEqual([visits.length, signedOut.reason, state.app.me], [0, 'session_expired', me]);
	const sent = lost();
	await assert.rejects(api.poll('/api/companies/c1/notifications'), { status: 401 });
	assert.equal(sent.length, 0, 'timers wait for the sign-in');
	signedOut.reason = null;

	unsaved.noteEdit({ target: { type: 'search' } } as never);
	assert.equal(unsaved.hasUnsaved(), false, 'a search only filters');
	unsaved.noteEdit({ target: { type: 'text' } } as never);
	const refused = await api.post('/api/companies/c1/invoices', {}).catch((e) => e);
	assert.deepEqual([refused.error, visits.length, signedOut.reason], ['session_expired', 0, 'session_expired']);
	assert.equal(state.errorText(refused), '', 'the dialog says it; in the form it would stay after signing in');
	state.toastError(refused);
	assert.deepEqual([state.toasts.length, state.fieldErrors(refused)], [0, {}]);
	const wrong = await api.post('/api/auth/login', {}).catch((e) => e);
	assert.notEqual(state.errorText(wrong), '', 'the dialog’s own errors are shown');
	server(() => [403, { error: 'password_change_required' }]);
	await assert.rejects(api.post('/api/companies/c1/invoices', {}));
	assert.equal(visits.length, 0);

	// Signing in over the page: the same person's goes on, in every tab.
	server(() => ({ user: { id: 'u1' } }));
	assert.equal(auth.pageOwner(), 'u1');
	await auth.authenticate('/api/auth/login', {});
	auth.signedInElsewhere({ key: 'locale', newValue: 'ar' });
	assert.equal(signedOut.reason, 'session_expired');
	auth.signedInElsewhere({ key: 'signed_in', newValue: localStorage.getItem('signed_in') });
	assert.deepEqual([signedOut.reason, state.app.me, visits.length], [null, me, 0]);
	await auth.signedInElsewhere({ key: 'signed_in', newValue: 'u2 1' });
	assert.deepEqual([visits, state.app.me, state.app.company], [[['/login', { replaceState: true }]], null, null], 'another person’s is left');

	// Another page: nothing typed there.
	for (const run of arrivals) run({ from: { url: new URL('https://app.test/c/c1/invoices/new') }, to: { url: new URL('https://app.test/login') } });
	assert.equal(unsaved.hasUnsaved(), false);
	lost();
	await assert.rejects(api.poll('/api/me'));
	assert.deepEqual([visits.length, signedOut.reason], [1, null], 'nothing is open that could be kept');
});

test('Signing in again returns to the page a lost session left, once, and never after signing out', async () => {
	at('/c/c1/invoices?status=draft#x');
	lost();
	await assert.rejects(api.get('/api/companies/c1'));
	const go = async () => {
		visits.length = 0;
		server(() => ({ user: { id: 'u1', mfa: true } }));
		await auth.afterAuth();
		return visits[0][0];
	};
	assert.equal(await go(), '/c/c1/invoices?status=draft#x');
	assert.equal(await go(), '/');
	sessionStorage.setItem('return_to', '/c/c1');
	lost();
	await auth.logout();
	assert.deepEqual(visits.slice(1), [['/login', { replaceState: true }]]);
	assert.equal(await go(), '/');
});

test('A refused sign-in keeps the key of the session another tab still uses', async () => {
	const user = { user: { id: 'u1' } };
	server(() => user);
	await auth.authenticate('/api/auth/login', {});
	const raw = async () => b64u(await crypto.subtle.exportKey('raw', (await stored())!.publicKey));
	const key = await raw();
	server(() => [401, { error: 'invalid_credentials' }]);
	await assert.rejects(auth.authenticate('/api/auth/login', {}));
	assert.equal(await raw(), key);
	// Another tab signed in: its key signs here too.
	const pair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
	await stored(pair);
	const sig = Buffer.from((await device.signMessage('m'))!, 'base64url');
	assert.ok(await crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, pair.publicKey, sig, new TextEncoder().encode('m')));
	await device.clearDeviceKey();
});

test('A session that must set up a second factor or change its password goes there, once', async () => {
	for (const [error, target] of [['mfa_setup_required', '/mfa'], ['password_change_required', '/password']]) {
		visits.length = 0;
		server(() => [403, { error }]);
		at('/');
		await assert.rejects(api.get('/api/companies'), { error });
		at(target);
		await assert.rejects(api.get('/api/companies'), { error });
		assert.deepEqual(visits, [[target, undefined]]);
	}
});

test('Files come with the name the server gave them, and download under the name asked for', async () => {
	server((r) => new Response('PDF', { headers: r.path === '/api/named' ? { 'content-disposition': 'attachment; filename="INV-1.pdf"' } : {} }));
	const named = await api.postFile('/api/named', {});
	assert.deepEqual([named.name, await named.blob.text()], ['INV-1.pdf', 'PDF']);
	assert.equal((await api.postFile('/api/other', {})).name, null);
	const blob = await api.postBlob('/api/zip', { ids: [] });
	const clicked: unknown[] = [];
	browser({ document: { createElement: () => ({ click() { clicked.push([this.download, this.href]); } }) } });
	mock.timers.enable({ apis: ['setTimeout'] });
	const revoke = mock.method(URL, 'revokeObjectURL');
	api.downloadBlob(blob, 'March.zip');
	assert.equal((clicked[0] as string[])[0], 'March.zip');
	assert.match((clicked[0] as string[])[1], /^blob:/);
	assert.equal(revoke.mock.callCount(), 0);
	mock.timers.tick(1000);
	assert.equal(revoke.mock.callCount(), 1);
	mock.timers.reset();
	mock.restoreAll();
});

test('A company logo is fetched once, again when it changed or was forgotten, and none is null', async () => {
	let sent = server(() => new Response('png'));
	const first = await api.logoUrl('c1');
	assert.match(first!, /^blob:/);
	assert.equal(await api.logoUrl('c1'), first);
	assert.equal(sent.length, 1);
	assert.notEqual(await api.logoUrl('c1', true), first);
	api.forgetLogo('c1');
	await api.logoUrl('c1');
	assert.equal(sent.length, 3);
	sent = server(() => [404, { error: 'not_found' }]);
	assert.equal(await api.logoUrl('c2'), null);
});

/** What this browser has stored as its device key (or `put` there). */
const stored = (put?: CryptoKeyPair) =>
	new Promise<CryptoKeyPair | undefined>((resolve) => {
		const open = idb.open('einv');
		open.onsuccess = () => {
			const keys = open.result.transaction('keys', 'readwrite').objectStore('keys');
			const req = put ? keys.put(put, 'device') : keys.get('device');
			req.onsuccess = () => resolve(req.result);
		};
	});

test('The device key is kept without a way to read it, and is gone after signing out', async () => {
	await (await device.newDeviceKey()).keep();
	assert.equal((await stored())!.privateKey.extractable, false);
	server(() => { throw new Error('the session may already be gone'); });
	localStorage.setItem('pos-shell:c1', 'x');
	localStorage.setItem('locale', 'en');
	state.app.me = {} as never;
	await auth.logout();
	assert.deepEqual([localStorage.getItem('pos-shell:c1'), localStorage.getItem('locale'), state.app.me], [null, 'en', null]);
	assert.deepEqual(visits, [['/login', { replaceState: true }]]);
	assert.equal(await stored(), undefined);
	assert.equal(await device.signMessage('m'), null);
});

test('A key kept from an earlier visit signs again; without storage the key lives in memory only', async () => {
	const pair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
	await stored(pair);
	assert.equal(await device.hasDeviceKey(), true);
	const sig = Buffer.from((await device.signMessage('m'))!, 'base64url');
	assert.ok(await crypto.subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, pair.publicKey, sig, new TextEncoder().encode('m')));
	await device.clearDeviceKey();

	idb.failOpen = true;
	assert.equal(await device.hasDeviceKey(), false);
	await (await device.newDeviceKey()).keep();
	assert.ok(await device.signMessage('m'));
	await device.clearDeviceKey();
	assert.equal(await device.hasDeviceKey(), false);
	idb.failOpen = false;
});

test('After signing in: a required password change, then the second factor, then the app connection, the invitation, the page', async () => {
	const go = async (user: object, fallback?: string) => {
		visits.length = 0;
		server(() => ({ user }));
		await auth.afterAuth(fallback);
		assert.deepEqual(visits[0][1], { replaceState: true });
		return visits[0][0];
	};
	auth.rememberOAuthReturn('/oauth/authorize?client=1');
	assert.equal(await go({ mfa: false, password_change_required: true }), '/password');
	assert.equal(await go({ mfa: false }), '/mfa');
	assert.equal(await go({ mfa: true }), '/oauth/authorize?client=1');
	assert.equal(await go({ mfa: true }, '/c/c1'), '/c/c1', 'the connection is asked for once');
	sessionStorage.setItem('invite_token', 'x');
	assert.equal(await go({ mfa: true }), '/invite');
	sessionStorage.removeItem('invite_token');
	// Not a place outside the consent page, not one asked for over 10 minutes ago, not a damaged record.
	auth.rememberOAuthReturn('https://evil.test/');
	assert.equal(await go({ mfa: true }), '/');
	sessionStorage.setItem('oauth_return', JSON.stringify({ url: '/oauth/authorize?client=1', at: Date.now() - 600_001 }));
	assert.equal(await go({ mfa: true }), '/');
	sessionStorage.setItem('oauth_return', '{');
	assert.equal(await go({ mfa: true }), '/');
	assert.deepEqual(state.app.me, { user: { mfa: true } });
});

test('Password strength: length counts before variety', () => {
	assert.deepEqual(['short', 'Sh0rt!', 'abcdefghijkl', 'Abcdefghijk1', 'abcdefghijklmnop', 'abcdefghijklmnopqrst'].map(auth.passwordStrength), [0, 0, 1, 2, 1, 2]);
});

test('Errors are told in the user’s language: by code, else in the server’s words', () => {
	const e = (code: string, message = '') => new ApiError(409, code, message);
	assert.equal(state.errorText(e('network')), 'Network error. Check your connection.');
	assert.equal(state.errorText(e('conflict', 'The invoice is already paid')), 'The invoice is already paid');
	assert.equal(state.errorText(e('no_such_code', 'Said by the server')), 'Said by the server');
	assert.equal(state.errorText(e('no_such_code')), 'Unexpected error.');
	assert.equal(state.errorText(new TypeError('x is undefined')), 'Unexpected error.');
	assert.deepEqual(state.fieldErrors(new ApiError(422, 'validation', '', { name: 'required' })), { name: 'required' });
	assert.deepEqual(state.fieldErrors(new Error('x')), {});
});

test('Toasts go by themselves, errors later; a refused form in an open modal shows no toast', () => {
	mock.timers.enable({ apis: ['setTimeout'] });
	state.toast('Saved');
	state.toastError(new ApiError(0, 'network', ''));
	assert.deepEqual(state.toasts.map((x) => [x.kind, x.text]), [['ok', 'Saved'], ['err', 'Network error. Check your connection.']]);
	mock.timers.tick(3500);
	assert.deepEqual(state.toasts.map((x) => x.kind), ['err']);
	mock.timers.tick(3500);
	assert.equal(state.toasts.length, 0);

	const refused = new ApiError(422, 'validation', '', { name: 'required' });
	modals.open.push({} as HTMLDialogElement);
	const before = modals.refused;
	state.toastError(refused);
	assert.deepEqual([state.toasts.length, modals.refused, modals.fields], [0, before + 1, { name: 'required' }]);
	modals.open.length = 0;
	state.toastError(refused);
	assert.equal(state.toasts.length, 1);
	mock.timers.reset();
});

test('A role and its areas decide what a member may change', () => {
	const as = (role: string, access?: object) => void (state.app.company = { role, access } as never);
	page.url = new URL('https://app.test/c/c1/invoices/new');
	state.app.company = null;
	assert.deepEqual([state.canWrite(), state.isAdmin(), state.isOwner(), state.isEmployee()], [false, false, false, false]);
	as('accountant');
	assert.deepEqual([state.canWrite(), state.canWrite('bank'), state.isAdmin()], [true, true, false]);
	as('admin', { sales: 'view', bank: 'none' });
	assert.deepEqual([state.canWrite(), state.canWrite('purchases'), state.level('bank'), state.isAdmin(), state.isOwner()], [false, true, 'none', true, false]);
	for (const role of ['viewer', 'cashier', 'employee']) {
		as(role);
		assert.equal(state.canWrite(), false, role);
	}
	assert.equal(state.isEmployee(), true);
	as('owner');
	assert.deepEqual([state.isOwner(), state.isAdmin()], [true, true]);
	// A page outside the areas (settings): the role alone.
	page.url = new URL('https://app.test/c/c1/trash');
	as('accountant', { sales: 'none' });
	assert.equal(state.canWrite(), true);
	state.app.company = null;
});

test('Data residency: nothing is allowed until the server says, a failed question is asked again', async () => {
	assert.equal(state.allowed('stripe'), false);
	server(failed);
	await state.loadResidency();
	assert.equal(state.allowed('stripe'), false);
	const sent = server(() => ({ residency: { mode: 'ae', services: { stripe: true, anthropic: false } } }));
	await Promise.all([state.loadResidency(), state.loadResidency()]);
	assert.equal(sent.length, 1);
	assert.deepEqual(['stripe', 'anthropic', 'gleif'].map(state.allowed), [true, false, false]);
	state.residency.mode = 'off';
	assert.equal(state.allowed('gleif'), true);
});

// --- Passkeys -----------------------------------------------------------------------------------------------------

const PRF = new Uint8Array(32).fill(7);
const bytes = (...b: number[]) => Uint8Array.from(b).buffer;
const credential = (prf: object | undefined) => ({
	rawId: bytes(251, 255, 1),
	getClientExtensionResults: () => ({ prf }),
	response: {
		clientDataJSON: bytes(1),
		attestationObject: bytes(2),
		authenticatorData: bytes(3),
		signature: bytes(4),
		userHandle: bytes(5)
	}
});
function authenticator(credentials: object, caps?: () => Promise<object>) {
	browser({ indexedDB: idb, PublicKeyCredential: caps ? { getClientCapabilities: caps } : {}, navigator: { ...navigator, credentials } });
}
const options = { challenge: 'AQID', rp: { id: 'app.test', name: 'App' }, rpId: 'app.test', user: { id: 'BA', name: 'a', displayName: 'A' }, excludeCredentials: [{ id: 'BQ' }], timeout: 1, prfSalt: b64u(PRF) };

test('Adding a passkey sends what the authenticator made and the secret that unlocks the keys', async () => {
	let asked: { publicKey: PublicKeyCredentialCreationOptions & { extensions: { prf: { eval: { first: Uint8Array } } } } } | undefined;
	authenticator({ create: async (o: typeof asked) => ((asked = o), credential({ results: { first: PRF.buffer } })) });
	const sent = server((r) => (r.path.endsWith('/options') ? options : {}));
	await passkeys.addPasskey('secret', 'Laptop');
	assert.deepEqual(sent[0].json, { password: 'secret' });
	assert.deepEqual([...(asked!.publicKey.challenge as Uint8Array)], [1, 2, 3]);
	assert.deepEqual([...(asked!.publicKey.excludeCredentials![0].id as Uint8Array)], [5]);
	assert.deepEqual([...asked!.publicKey.extensions.prf.eval.first], [...PRF]);
	assert.deepEqual(sent[1].json, { name: 'Laptop', credential_id: '-_8B', client_data_json: 'AQ', attestation_object: 'Ag', prf: b64u(PRF) });
});

test('An authenticator that gives the secret only at sign-in is asked once more; one without it adds nothing', async () => {
	let asks = 0;
	authenticator({ create: async () => credential({ enabled: true }), get: async () => (asks++, credential({ results: { first: PRF.buffer } })) }, async () => ({ 'extension:prf': true }));
	let sent = server((r) => (r.path.endsWith('/options') ? options : {}));
	await passkeys.addPasskey('secret', 'Key');
	assert.deepEqual([asks, sent[1].json.prf], [1, b64u(PRF)]);

	authenticator({ create: async () => credential(undefined) });
	sent = server(() => options);
	await assert.rejects(passkeys.addPasskey('secret', 'Key'), { code: 'no_prf' });
	assert.equal(sent.length, 1, 'nothing stored');
	authenticator({}, async () => ({ 'extension:prf': false }));
	await assert.rejects(passkeys.addPasskey('secret', 'Key'), { code: 'no_prf' });
	assert.equal(sent.length, 1, 'refused before the password is sent');
	authenticator({}, async () => { throw new Error('not told'); });
	assert.equal(await passkeys.prfMaybeSupported(), true);
});

test('Signing in with a passkey binds a new device key; closing the browser’s prompt is no error to show', async () => {
	authenticator({ get: async () => credential({ results: { first: PRF.buffer } }) });
	const sent = server((r) => (r.path.endsWith('/options') ? options : { user: { id: 'u9' } }));
	assert.deepEqual(await passkeys.signInWithPasskey(), { id: 'u9' });
	const { device_key, fingerprint, ...body } = sent[1].json;
	assert.ok(device_key && fingerprint);
	assert.deepEqual(body, { credential_id: '-_8B', client_data_json: 'AQ', authenticator_data: 'Aw', signature: 'BA', user_handle: 'BQ', prf: b64u(PRF) });

	const refusing = (e: unknown) => authenticator({ get: async () => { throw e; } });
	refusing(new DOMException('closed', 'NotAllowedError'));
	const cancelled = await passkeys.signInWithPasskey().catch((e) => e);
	assert.equal(passkeys.passkeyErrorText(cancelled), '');
	const broken = new DOMException('insecure', 'SecurityError');
	refusing(broken);
	await assert.rejects(passkeys.signInWithPasskey(), broken);
	assert.equal(passkeys.passkeyErrorText(broken), null);
	assert.match(passkeys.passkeyErrorText(new passkeys.PasskeyError('no_prf'))!, /cannot unlock/);
});

test('A browser without passkeys says so; the offer comes after a password sign-in until answered', async () => {
	delete (globalThis as { PublicKeyCredential?: unknown }).PublicKeyCredential;
	for (const run of [passkeys.signInWithPasskey(), passkeys.addPasskey('p', 'n')]) {
		const e = await run.catch((x) => x);
		assert.equal(passkeys.passkeyErrorText(e), 'This browser does not support passkeys.');
	}
	const user = { passkeys: 0, email_verified: true };
	sessionStorage.setItem('offer_passkey', '1');
	assert.equal(passkeys.offerPasskey(user), false);
	authenticator({});
	sessionStorage.setItem('offer_passkey', '1');
	assert.equal(passkeys.offerPasskey(user), true);
	assert.deepEqual([undefined, { ...user, passkeys: 1 }, { ...user, email_verified: false }].map(passkeys.offerPasskey), [false, false, false]);
	passkeys.answerPasskeyOffer(false);
	assert.equal(passkeys.offerPasskey(user), false);
	sessionStorage.setItem('offer_passkey', '1');
	assert.equal(passkeys.offerPasskey(user), true, 'offered again after the next sign-in');
	passkeys.answerPasskeyOffer(true);
	sessionStorage.setItem('offer_passkey', '1');
	assert.equal(passkeys.offerPasskey(user), false, 'never again on this browser');
});
