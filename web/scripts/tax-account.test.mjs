import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('the FTA account displays separate refund deadlines and reads older balances', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import TaxAccount from '/src/lib/components/TaxAccount.svelte';
		mount(TaxAccount, { target: document.body, props: { cid: 'demo' } });
	`);
	const lot = { id: 'one', kind: 'vat', source: 'opening', origin_end: '2021-12-31',
		amount: '500', offset: '0', refunded: '0', remaining: '500', expires_on: '2026-12-31', state: 'expiring' };
	const account = { lots: [lot], available: { vat: '500' }, outstanding: { vat: '0' },
		entries: [], obligations: [], refunds: [] };
	await page.route('**/api/companies/demo/tax-account', (route) => route.fulfill({ json: account }));
	await page.goto(url, { waitUntil: 'networkidle' });
	assert.deepEqual(errors, []);
	assert.match(await page.locator('.totals').innerText(), /500\.00/);
	assert.match(await page.locator('table').innerText(), /31 Dec 2026/);

	lot.refund_by = '2027-02-18';
	account.refundable = account.available;
	account.available = { vat: '0' };
	await page.reload({ waitUntil: 'networkidle' });
	assert.deepEqual(errors, []);
	assert.match(await page.locator('.totals').innerText(), /500\.00/);
	assert.match(await page.locator('table').innerText(), /18 Feb 2027/);
});
