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
