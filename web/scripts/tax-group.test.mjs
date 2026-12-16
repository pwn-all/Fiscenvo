import assert from 'node:assert/strict';
import test from 'node:test';
import { mountPage } from './mount-page.mjs';

test('a later subsidiary and its effective date are saved with its ownership', async (t) => {
	const { page, url, errors } = await mountPage(t, `
		import { app } from '/src/lib/state.svelte.ts';
		import Group from '/src/routes/c/[cid]/tax/group/+page.svelte';
		app.company = { id: 'demo', role: 'owner' };
		app.me = { companies: ['demo','trading','retail'].map(id => ({ id, name: id, role:'owner' })) };
		mount(Group, { target: document.body });
	`);
	const group = { id: 'g', name: 'Group', companies: ['demo','trading'], tax_group: {
		parent: 'demo', effective_from: '2024-01-01', ownership: { trading: '100' }, pre_grouping_losses: {},
		filed: [{start:'2024-01-01',end:'2024-12-31'}]
	} };
	await page.route('**/api/**', (route) => {
		const path = new URL(route.request().url()).pathname;
		if (path === '/api/groups') return route.fulfill({ json: [group] });
		if (path.endsWith('/corporate-tax')) return route.fulfill({ status:404, json: { code:'not_started' } });
		return route.fulfill({ json: group });
	});
	await page.goto(url, { waitUntil: 'networkidle' });
	assert.deepEqual(errors, []);
	const button = (name) => page.getByRole('button', { name, exact: true });
	await button('Edit the Tax Group').click();
	await button('Next').click();
	const retail = page.getByRole('checkbox', { name: 'retail' });
	assert.equal(await retail.count(), 1);
	await retail.check();
	await page.locator('#tg-own-retail').fill('٩٨');
	await page.locator('#tg-join-retail').fill('2025-01-01');
	await button('Next').click();
	const saved = page.waitForRequest((req) => req.url().endsWith('/tax-group') && req.method() === 'PUT');
	await button('Save the Tax Group').click();
	const body = (await saved).postDataJSON();
	assert.deepEqual(body.joined_on, { retail: '2025-01-01' });
	assert.deepEqual(body.ownership, { trading:'100', retail:'98' });
	assert.deepEqual(errors, []);
});
