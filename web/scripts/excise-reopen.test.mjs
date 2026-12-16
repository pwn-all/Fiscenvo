import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('reopening an approved Excise return loads the stockpile goods', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import ExciseReturn from '/src/lib/components/ExciseReturn.svelte';
		const declarations = { imports: [], production: [], releases: [], deductible: [], zone_movements: [] };
		const props = $state({ cid: 'demo', start: '2026-01-01', stockpile: [], ex: { declarations, payable: '0', boxes: [] },
			editable: false, adj: {}, adjErrors: {} });
		mount(ExciseReturn, { target: document.body, props });
		window.edit = (editable) => props.editable = editable;
	`);
	let requests = 0;
	await page.route('**/api/companies/demo/items', (route) => {
		requests++;
		return route.fulfill({ json: [
			{ id: 'one', name: 'Volt Energy', track_stock: true, excise: {} },
			{ id: 'two', name: 'Pencils', track_stock: true },
			{ id: 'three', name: 'Untracked', track_stock: false, excise: {} }
		] });
	});
	await page.goto(url, { waitUntil: 'networkidle' });
	assert.deepEqual(errors, []);
	assert.equal(requests, 0);
	await page.evaluate(() => window.edit(true));
	await page.locator('#stockpile button').click();
	await page.locator('#stock-item-0').click();
	await page.waitForLoadState('networkidle');
	assert.equal(requests, 1);
	await page.getByRole('option', { name: 'Volt Energy' }).waitFor();
	assert.equal(await page.getByRole('option').count(), 1);
	await page.getByRole('option').click();
	assert.match(await page.locator('#stock-item-0').innerText(), /Volt Energy/);
	assert.deepEqual(errors, []);
});
