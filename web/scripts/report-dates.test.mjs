import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('the reports begin with the financial year of the server, and so does the ledger behind a balance', async (t) => {
	const { page, url, errors, quiet } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import Reports from '/src/lib/components/ledger/Reports.svelte';
		app.company = { id: 'demo', role: 'owner', profile: {} };
		const accounts = [{ code: '1010', name: 'Bank', type: 'asset' }];
		mount(Reports, { target: document.body, props: { cid: 'demo', accounts, basis: 'accrual', yearStart: '2025-09-01' } });
	`);
	const asked = [];
	await page.route('**/api/**', (route) => {
		const at = new URL(route.request().url());
		if (!at.pathname.includes('/ledger/reports/')) return route.fulfill({ json: [] });
		asked.push([at.pathname.split('/').at(-1), at.searchParams.get('kind'), at.searchParams.get('from')]);
		if (at.pathname.endsWith('/general-ledger')) {
			const account = { code: '1010', name: 'Bank', type: 'asset' };
			return route.fulfill({ json: { account, from: '2025-09-01', to: at.searchParams.get('to'), opening: '0', lines: [], closing: '100000' } });
		}
		const columns = [{ key: 'period', from: null, to: at.searchParams.get('to') }];
		const rows = [{ kind: 'account', key: '1010', name: 'Bank', amounts: ['100000'] }];
		return route.fulfill({ json: { kind: at.searchParams.get('kind'), layout: 'classified', basis: 'accrual', columns, rows } });
	});
	await page.goto(url);
	await page.getByRole('button', { name: /100,000/ }).waitFor();
	assert.deepEqual(asked, [['statement', 'profit_and_loss', '2025-09-01']]);
	await page.getByRole('tab', { name: 'Balance sheet' }).click();
	await page.getByRole('button', { name: /100,000/ }).click();
	await quiet();
	assert.equal(await page.locator('#lg-from').inputValue(), '2025-09-01');
	assert.deepEqual(asked.filter((x) => x[0] === 'general-ledger'), [['general-ledger', null, null]], 'asked once, without a start');
	assert.deepEqual(errors, []);
});
