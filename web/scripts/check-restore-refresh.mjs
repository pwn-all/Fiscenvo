// Call with a signed-in Playwright owner page on a company settings URL.
// Simulate the end of a restore without writing any records.
import assert from 'node:assert/strict';

export async function checkRestoreRefresh(page) {
	const settings = new URL(page.url());
	settings.search = '?tab=data';
	const cid = settings.pathname.split('/')[2];
	const company = new URL('/api/companies/' + cid, settings).href;
	const job = { id: 'restore-1', kind: 'restore', status: 'restoring', expires_at: '2030-01-01', info: { progress: 25 } };
	const restored = 'Restored Trading LLC';
	const status = async (route) => route.fulfill({ json: { empty: true, jobs: [job] } });
	const complete = async (route) => {
		job.status = 'restored';
		job.info = { restored: 10, files: 1 };
		await route.fulfill({ json: job });
	};
	const profile = async (route) => {
		if (job.status !== 'restored') return route.continue();
		const response = await route.fetch();
		const json = await response.json();
		json.profile.legal_name = restored;
		json.profile_version = 'restored';
		await route.fulfill({ response, json });
	};
	await page.route(company, profile);
	await page.route(company + '/backup', status);
	await page.route(company + '/backup/jobs/' + job.id, complete);
	try {
		await page.goto(settings.href);
		await page.locator('section:has(#bk-restore) .alert.ok').waitFor();
		await page.getByRole('tab').first().click();
		const name = page.locator('#co-legal_name');
		await name.waitFor();
		assert.equal(await name.inputValue(), restored, 'the form still shows the pre-restore profile');
		const size = page.viewportSize();
		try {
			for (const width of [390, 768, 1440]) {
				await page.setViewportSize({ width, height: 844 });
				await name.evaluate((el) => el.scrollIntoView({ block: 'center' }));
				const button = page.locator('form:has(#co-legal_name) button[type=submit]').last();
				const clear = await button.evaluate((el) => {
					const box = el.getBoundingClientRect();
					const y = box.top + box.height / 2;
					return [box.left + 5, box.right - 5].every((x) => el.contains(document.elementFromPoint(x, y)));
				});
				assert(clear, 'The profile save button is covered at ' + width + 'px');
			}
		} finally {
			if (size) await page.setViewportSize(size);
		}
	} finally {
		await page.unroute(company, profile);
		await page.unroute(company + '/backup', status);
		await page.unroute(company + '/backup/jobs/' + job.id, complete);
	}
}
