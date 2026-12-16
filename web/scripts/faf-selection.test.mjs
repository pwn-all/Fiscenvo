// Run from web with node --test scripts/faf-selection.test.mjs. Uses the same optional
// PLAYWRIGHT_MODULE and CHROMIUM_PATH as scripts/fta-screens.mjs.
import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('a late VAT check cannot replace the selected Excise file', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import FafExport from '/src/lib/components/FafExport.svelte';
		mount(FafExport, { target: document.body, props: { cid: 'demo', excise: true } });
	`);
	const pending = Promise.withResolvers();
	await page.route('**/api/**/faf/check?*', (route) => pending.resolve(route));
	await page.goto(url);
	const check = page.locator('#faf-to').locator('xpath=ancestor::section').locator('button.btn').first();
	await check.click({ timeout: 10000 });
	const route = await pending.promise;
	await page.getByRole('tab').last().click();
	const part = { ok: true, lines: 1 };
	await route.fulfill({ json: { ok: true, supplies: part, purchases: part, ledger: part, warnings: [] } });
	await page.waitForLoadState('networkidle');
	assert.deepEqual(errors, []);
	assert.equal(await page.locator('tbody tr').count(), 0);
	assert.ok(await check.isEnabled());
});

test('VAT checks show a posting difference even when the file totals agree', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import FafExport from '/src/lib/components/FafExport.svelte';
		mount(FafExport, { target: document.body, props: { cid: 'demo' } });
	`);
	const part = { ok: true, lines: 1, vat: '0.00', return_vat: '0.00', debit: '1100.00', credit: '1100.00' };
	const output = { books: '0.00', timing: '0.00', entered: '0.00', return: '0.00', unexplained: '0.00' };
	const input = { ...output, books: '600.00', return: '1100.00', unexplained: '500.00' };
	await page.route('**/api/**/faf/check?*', (route) => route.fulfill({ json: {
		ok: true, supplies: part, ledger: part, warnings: [],
		purchases: { ...part, recoverable_vat: '1100.00', return_recoverable_vat: '1100.00' },
		vat_accounts: { input, output, ok: false }
	} }));
	await page.goto(url);
	await page.getByRole('button', { name: 'Check', exact: true }).click({ timeout: 10000 });
	await page.waitForLoadState('networkidle');
	assert.deepEqual(errors, []);
	assert.match(await page.locator('body').innerText(), /Unexplained difference/);
	assert.match(await page.locator('tbody tr').last().innerText(), /500\.00/);
	assert.equal(await page.locator('.alert.ok').count(), 0);
	await page.setViewportSize({ width: 390, height: 844 });
	const gap = page.locator('tbody .danger');
	assert.equal(await gap.evaluate((cell) => {
		const r = cell.getBoundingClientRect();
		return r.left >= 0 && r.right <= window.innerWidth;
	}), true, 'the unexplained amount fits on the phone');
});
