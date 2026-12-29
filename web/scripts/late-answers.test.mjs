import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('the bank lines of the account before cannot be opened while the next ones load', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import Bank from '/src/routes/c/[cid]/bank/+page.svelte';
		app.company = { id: 'demo', role: 'owner', profile: {} };
		mount(Bank, { target: document.body });
	`, (id) => /\/components\/[^/]+\.svelte$/.test(id));
	const account = (id, name) => ({ id, name, kind: 'bank', currency: 'AED', ledger_code: '1010', balance: '0', counts: { unmatched: 1, total: 1 }, archived: false });
	const line = (id, account_id, description) => ({ id, account_id, date: '2026-12-01', amount: '1', description, status: 'unmatched', links: [] });
	let release;
	const held = new Promise((done) => (release = done));
	await page.route('**/api/**', async (route) => {
		const at = new URL(route.request().url());
		let json = {};
		if (at.pathname.endsWith('/bank/accounts')) json = { accounts: [account('a', 'First bank'), account('b', 'Second bank')], ledger_accounts: [] };
		if (at.pathname.endsWith('/bank/balances')) json = { accounts: [] };
		if (at.pathname.endsWith('/bank/imports')) json = [];
		if (at.pathname.endsWith('/bank/transactions')) {
			const second = at.searchParams.get('account_id') === 'b';
			if (second) await held;
			json = { total: 1, items: [second ? line('2', 'b', 'Fee') : line('1', 'a', 'Big receipt')] };
		}
		return route.fulfill({ json });
	});
	await page.goto(url, { waitUntil: 'networkidle' });
	const row = (name) => page.getByRole('button', { name });
	await row(/Big receipt/).waitFor();
	await row(/Second bank/).click();
	assert.ok(await row(/Big receipt/).evaluate((b) => (b.focus(), b.closest('[inert]') && document.activeElement !== b)), 'inert: no button to press or to focus');
	release();
	await row(/Fee/).waitFor();
	assert.equal(await page.getByText('Big receipt').count(), 0);
	assert.deepEqual(errors, []);
});

test('an error of the postings stays with them', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import Journal from '/src/lib/components/ledger/Journal.svelte';
		app.company = { id: 'demo', role: 'owner', profile: {} };
		mount(Journal, { target: document.body, props: { cid: 'demo', accounts: [], yearStart: '2026-01-01' } });
	`);
	let release;
	const held = new Promise((done) => (release = done));
	await page.route('**/api/**', async (route) => {
		if (!new URL(route.request().url()).pathname.endsWith('/postings')) return route.fulfill({ json: [] });
		await held;
		return route.fulfill({ status: 422, json: { error: 'validation', message: 'invalid', fields: { from: 'out_of_range' } } });
	});
	await page.goto(url, { waitUntil: 'networkidle' });
	await page.getByRole('tab', { name: 'All postings' }).click();
	await page.getByRole('tab', { name: 'Manual entries' }).click();
	release();
	await page.waitForLoadState('networkidle');
	assert.equal(await page.getByRole('alert').count(), 0);
	await page.getByRole('tab', { name: 'All postings' }).click();
	await page.getByRole('alert').waitFor();
	assert.deepEqual(errors, []);
});
