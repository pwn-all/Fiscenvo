import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('closing the books saves the task just ticked before it signs', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import CloseChecklist from '/src/lib/components/ledger/CloseChecklist.svelte';
		import ConfirmHost from '/src/lib/components/ConfirmHost.svelte';
		app.company = { id: 'demo', role: 'owner', profile: {} };
		mount(ConfirmHost, { target: document.body });
		mount(CloseChecklist, { target: document.body, props: { cid: 'demo', onchange() {} } });
	`);
	const sent = [];
	let tasks = [{ id: '1', title: 'Accrue rent', assignee: null, status: 'open' }];
	let closed = false;
	await page.route('**/api/**', (route) => {
		const request = route.request();
		const path = new URL(request.url()).pathname;
		if (path.endsWith('/members')) return route.fulfill({ json: { members: [] } });
		if (request.method() !== 'GET') sent.push([request.method(), request.postDataJSON()]);
		if (request.method() === 'PUT') tasks = request.postDataJSON().tasks;
		if (request.method() === 'POST') closed = true;
		return route.fulfill({ json: { period_start: '2026-01-01', period_end: '2026-01-31', closed, books_closed_until: null, checks: [], tasks, ready: true, signed: null } });
	});
	await page.goto(url, { waitUntil: 'networkidle' });
	await page.getByRole('checkbox').check();
	await page.getByRole('button', { name: 'Close the books' }).click();
	await page.getByRole('dialog').getByRole('button', { name: 'Close the books' }).click();
	await page.waitForLoadState('networkidle');
	assert.deepEqual(sent.map(([method]) => method), ['PUT', 'POST']);
	assert.equal(sent[0][1].tasks[0].status, 'done');
	assert.deepEqual(sent[1][1], {}, 'no override');
	assert.deepEqual(errors, []);
});
