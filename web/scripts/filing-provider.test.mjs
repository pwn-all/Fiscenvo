// Run from web with node --test scripts/filing-provider.test.mjs; CHROMIUM_PATH picks another browser.
import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('a runnable filing plugin can be selected and used to submit an approved return', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import Settings from '/src/routes/c/[cid]/settings/+page.svelte';
		import ReturnPage from '/src/routes/c/[cid]/tax/[kind]/[start]/+page.svelte';
		app.company = { id: 'demo', role: 'owner', profile: { vat_registered: true } };
		mount(location.search ? Settings : ReturnPage, { target: document.body });
	`, (id) => /\/components\/[^/]+\.svelte$/.test(id));
	const install = '12345678-4321-4321-4321-123456789abc';
	const plugin = 'plugin:' + install;
	let providers = [{ install, name: 'Filing partner', plugin: 'test.filing' }];
	let provider = 'manual';
	await page.route('**/api/**', (route) => {
		const r = route.request();
		const path = new URL(r.url()).pathname;
		let json = {};
		if (path.endsWith('/plugins/providers') && r.url().endsWith('?kind=filing')) json = providers;
		if (path.endsWith('/filing-provider')) {
			if (r.method() === 'PUT') provider = r.postDataJSON().provider;
			json = { provider, has_api_key: false };
		}
		if (path.endsWith('/tax-settings')) json = { vat_period_months: 3, ct_year_end_month: 12 };
		if (path.endsWith('/filings/vat/2026-01-01')) json = {
			kind: 'vat', status: 'approved', period_start: '2026-01-01', period_end: '2026-03-31',
			due_date: '2026-04-28', checklist: [], checks: [], adjustments: {}, invoices: [], expenses: []
		};
		return route.fulfill({ json });
	});
	await page.goto(url + '?tab=tax', { waitUntil: 'networkidle' });
	assert.deepEqual(errors, []);
	const choice = page.getByRole('radio', { name: 'Filing partner' });
	await choice.waitFor({ state: 'attached' });
	assert.ok(await page.locator('input[name="fprov"]').count() >= 2);
	await choice.check();
	await Promise.all([
		page.waitForResponse((res) => res.url().endsWith('/filing-provider') && res.request().method() === 'PUT'),
		choice.locator('xpath=ancestor::form').locator('button').last().click()
	]);
	assert.equal(provider, plugin);
	const submit = page.getByRole('button', { name: 'Submit to tax integrator' });
	for (const [mode, enabled] of [[plugin,true], ['http',true], ['manual',false], [plugin,false]]) {
		provider = mode;
		if (!enabled) providers = [];
		await page.goto(url, { waitUntil: 'networkidle' });
		assert.deepEqual(errors, []);
		await page.getByRole('button', { name: 'Mark as filed' }).waitFor();
		if (enabled) await submit.waitFor();
		await page.waitForLoadState('networkidle');
		assert.equal(await submit.count(), enabled ? 1 : 0);
	}
});
