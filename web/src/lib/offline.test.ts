// The till's offline store (offline.ts): the browser's IndexedDB and the one in memory keep the same promises.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { browser, failed, fakeIndexedDB, server } from '../../scripts/test-browser.mjs';
import { deviceId, idbStore, memoryStore, Till, type Store } from './offline.ts';

const idb = fakeIndexedDB();
browser({ indexedDB: idb });
const { post } = await import('./api.ts');
const { isNetwork, refused, signedOff } = await import('./pos.ts');

let n = 0;
/** One session number per test, since the IndexedDB is shared; a sale is `{ total }`, its receipt number `POS-<n>`. */
const session = () => `s${++n}`;
const sale = (total: string) => async (seq: number) => ({ entry: { seq, body: { total, seq }, receipt: `POS-${seq}` }, number: `POS-${seq}` });

const stores: [string, () => Store, () => void][] = [['IndexedDB', idbStore, () => void (idb.abortNext = true)]];
const memory = memoryStore();
stores.push(['memory', () => memory, () => memory.abortNext()]);

for (const [name, make, abortNext] of stores) {
	test(`${name}: values are kept, changed in one step, listed and removed`, async () => {
		const s = make();
		await s.put('cache', 'a', { v: 1 });
		assert.deepEqual(await s.get('cache', 'a'), { v: 1 });
		assert.equal(await s.update<number>('meta', 'n', (old) => (old ?? 0) + 1), 1);
		assert.deepEqual((await Promise.all([1, 2, 3].map(() => s.update<number>('meta', 'n', (old) => old! + 1)))).sort(), [2, 3, 4]);
		assert.deepEqual(await s.keys('cache'), ['a']);
		await s.del('cache', 'a');
		assert.deepEqual([await s.get('cache', 'a'), await s.keys('cache')], [undefined, []]);
		await s.del('meta', 'n');
	});

	test(`${name}: a receipt number is taken once, with its sale, and never by a closing register`, async () => {
		const s = make();
		const c = (seq: number, key: string, value: unknown = {}) => ({ counter: `seq:claim`, closing: `closing:claim`, seq, key: `claim:${key}`, value });
		assert.equal(await s.claim(c(1, 'a', { total: '5' })), 'ok');
		assert.equal(await s.claim(c(1, 'b')), 'taken');
		await assert.rejects(s.claim(c(2, 'a')), { name: 'ConstraintError' });
		assert.deepEqual([await s.get('meta', 'seq:claim'), await s.get('queue', 'claim:a')], [1, { total: '5' }], 'a refused write changes nothing');
		abortNext();
		await assert.rejects(s.claim(c(2, 'b')));
		assert.deepEqual([await s.get('meta', 'seq:claim'), await s.get('queue', 'claim:b')], [1, undefined], 'nor does a full disk');
		assert.equal(await s.closing('closing:claim', 'claim:', 'tab'), false, 'a sale is waiting');
		await s.del('queue', 'claim:a');
		assert.equal(await s.closing('closing:claim', 'claim:', 'tab'), true);
		assert.equal(await s.closing('closing:claim', 'claim:', 'other tab'), false, 'another tab is closing it');
		assert.equal(await s.claim(c(2, 'b')), 'closing');
	});

	test(`${name}: only the owner of a sale settles it, and only the last number is given back`, async () => {
		const s = make();
		const claim = (seq: number) => s.claim({ counter: 'seq:settle', closing: 'closing:settle', seq, key: `settle:${seq}`, value: { ticket: `t${seq}`, sendingUntil: 9 } });
		const settle = (seq: number, outcome: 'issued' | 'refused' | 'waiting', ticket = `t${seq}`) => s.settle({ counter: 'seq:settle', key: `settle:${seq}`, seq, ticket, outcome });
		for (const seq of [1, 2, 3]) await claim(seq);
		assert.equal(await settle(1, 'issued', 'stranger'), false);
		assert.equal(await settle(1, 'issued'), true);
		assert.equal(await settle(1, 'issued'), false, 'already settled');
		assert.equal(await settle(2, 'refused'), false, 'a later receipt is printed');
		assert.equal((await s.get<{ refused: boolean }>('queue', 'settle:2'))!.refused, true);
		assert.equal(await settle(3, 'waiting'), true);
		assert.equal((await s.get<{ sendingUntil?: number }>('queue', 'settle:3'))!.sendingUntil, undefined);
		assert.equal(await settle(3, 'refused'), true);
		assert.deepEqual([await s.get('meta', 'seq:settle'), await s.get('queue', 'settle:3')], [2, undefined], 'number 3 is free again');
	});
}

test('A till reloaded without a network goes on selling: same device, cached catalogue, next number, sales sent in order', async () => {
	const id = session();
	const before = await Till.open(idbStore(), id);
	const device = await deviceId(idbStore());
	await before.cache('items', [{ id: 'i1', price: '5.00' }]);
	await before.seen(7);
	await before.enqueue(1, sale('10'));

	const after = await Till.open(idbStore(), id);
	assert.equal(await deviceId(idbStore()), device);
	assert.deepEqual(await after.cache('items'), [{ id: 'i1', price: '5.00' }]);
	assert.equal(await after.cache('prices'), undefined);
	assert.equal((await after.enqueue(1, sale('20'))).seq, 9);
	const sent: unknown[] = [];
	const result = await after.sync(async (b) => (sent.push(b), { number: 'POS', conflicts: sent.length === 1 ? ['price', 'stock'] : [] }), (q) => String(q.receipt), () => false, String);
	assert.deepEqual([result, sent], [{ sent: 2, failed: null }, [{ total: '10', seq: 8 }, { total: '20', seq: 9 }]]);
	assert.deepEqual(await after.pending(), []);
	assert.deepEqual((await after.history()).map((x) => x.status).sort(), ['queued', 'queued', 'synced', 'synced']);
	assert.ok((await after.history()).some((x) => x.message === 'price; stock'));
	assert.equal(await (await Till.open(idbStore(), session())).cache('items'), undefined, 'another session sees none of it');
});

test('A sale whose answer was lost waits in the queue and is sent again as it was', async () => {
	const till = await Till.open(idbStore(), session());
	await till.enqueue(1, sale('21'));
	const send = () => till.sync((b) => post<{ number: string }>('/api/companies/c1/pos/sales', b), (q) => String(q.receipt), (e) => isNetwork(e) || signedOff(e), String);
	const page = () => new Response('<html>', { headers: { 'content-type': 'text/html' } });
	const keys: string[] = [];
	for (const answer of [failed, page, () => [409, { error: 'request_repeated' }], () => [409, { error: 'request_running' }], () => [401, { error: 'session_expired' }]]) {
		const sent = server((r) => (keys.push(r.headers['Idempotency-Key']), answer()));
		assert.deepEqual(await send(), { sent: 0, failed: null });
		assert.ok(sent.length > 0);
		const e = await post('/api/companies/c1/pos/sales', { total: '21', seq: 1 }).catch((x) => x);
		assert.equal(refused(e), false, 'nothing says it was not recorded');
		assert.equal((await till.pending()).length, 1);
	}
	server((r) => (keys.push(r.headers['Idempotency-Key']), { number: 'POS-1' }));
	assert.deepEqual(await send(), { sent: 1, failed: null });
	assert.equal(new Set(keys).size, 1, 'one key: the server records it once');
	assert.deepEqual(await till.pending(), []);
	server(() => [422, { error: 'validation_failed' }]);
	assert.equal(refused(await post('/api/x').catch((x) => x)), true);
});

test('Two tabs of one till selling at once never share a receipt number', async () => {
	const id = session();
	const [a, b] = await Promise.all([Till.open(idbStore(), id), Till.open(idbStore(), id)]);
	const sales = await Promise.all([a.enqueue(1, sale('1')), b.enqueue(1, sale('2')), a.enqueue(1, sale('3')), b.enqueue(1, sale('4'))]);
	assert.deepEqual(sales.map((s) => s.seq).sort(), [1, 2, 3, 4]);
	assert.deepEqual((await b.pending<{ total: string }, string>()).map((q) => q.body.total).sort(), ['1', '2', '3', '4']);
});

test('A sale the disk had no room for is refused, and its number goes to the next one', async () => {
	const till = await Till.open(idbStore(), session());
	idb.abortNext = true;
	await assert.rejects(till.enqueue(1, sale('10')), { name: 'QuotaExceededError' });
	assert.deepEqual(await till.pending(), []);
	assert.equal((await till.enqueue(1, sale('11'))).seq, 1);
});

test('A register closed and shredded leaves nothing readable, and still refuses a tab left open', async () => {
	const id = session();
	const till = await Till.open(idbStore(), id);
	await till.cache('items', ['x']);
	const q = await till.enqueue(1, sale('10'));
	assert.equal(await till.beginClose(), false);
	await till.drop(q, 'POS-1', 'price changed');
	await till.drop(q, 'POS-1', 'price changed');
	assert.deepEqual((await till.history()).filter((x) => x.status === 'failed').map((x) => x.message), ['price changed'], 'dropped once');
	assert.equal(await till.beginClose(), true);
	await till.markClosed();
	await till.shred();
	const s = idbStore();
	const left = (await Promise.all(['meta', 'cache', 'queue', 'log'].map((x) => s.keys(x)))).flat().filter((k) => k.includes(id));
	assert.deepEqual(left, [`closing:${id}`]);
	await assert.rejects(till.enqueue(1, sale('10')), { message: 'The register is closing' });
	assert.equal(await till.closing(), true);
});

test('Without IndexedDB the store says so instead of hanging', async () => {
	idb.failOpen = true;
	await assert.rejects(idbStore().get('meta', 'device'), { name: 'InvalidStateError' });
	idb.failOpen = false;
});
