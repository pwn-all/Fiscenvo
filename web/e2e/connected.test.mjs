// What works through others: a connected bank (against the stand-in bridge of services.mjs) that sends lines, checks IBANs,
// pays suppliers, bills and salaries, collects by direct debit and opens virtual accounts; and a plugin with its button.
import { createHash, generateKeyPairSync, sign } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { agree, assert, card, company, day, dismiss, everyControl, everyShape, fill, fits, go, month, open, pick, press, sees, settle, signUp, submit, test } from './lib.mjs';
import { IBAN, bill, contacts, employee, invoice, line } from './seed.mjs';

const p = await signUp('Ali Al Ketbi');
const co = await company(p);
const who = await contacts(co);
const main = p.locator('main');
const dialog = p.locator('dialog[open]').last();
const enbd = await co('POST', 'bank/accounts', { name: 'Demo current', bank: 'Demo Bank', iban: IBAN, opening_balance: '50000', opening_date: day(-60) });
const inv = await invoice(co, who.oasis, [line('Consultancy', '2000')], { issue_date: day(-12), due_date: day(10) });

test('a bank is connected, its accounts mapped and its lines brought in', async () => {
	await go(p, co.at('/bank'));
	await press(p, 'Connect a bank', 'main');
	await fill(p, { '#bf-provider': 'demo' });
	await submit(p, main.locator('form').filter({ has: p.locator('#bf-provider') }));
	assert.ok(await main.locator('.err').count(), 'the company id is asked for');
	await fill(p, { '#bf-company': 'ALNOOR', '#bf-key': 'secret' });
	await submit(p, main.locator('form').filter({ has: p.locator('#bf-provider') }));
	await settle(p, 300);
	await p.locator('select[id^=bf-map-][id$=demo-aed]').selectOption(enbd.id);
	await press(p, /^Save$/, 'main');
	await press(p, 'Sync now', 'main');
	await settle(p, 300);
	const lines = (await co('GET', `bank/transactions?account_id=${enbd.id}`)).items;
	assert.deepEqual(lines.map((l) => Number(l.amount)).sort((a, b) => a - b), [-52.5, 2100]);
	await go(p, co.at('/bank'));
	await sees(p, 'ACCOUNT FEE', 'main');
	await main.locator('[role=switch]').first().click();
	await settle(p);
	await agree(p);
	await press(p, /^Accounts$/, 'main');
	await co('POST', 'automation/run', {});
	// A bank with a consent page sends the browser there and back.
	const [away] = await Promise.all([
		p.waitForRequest(/consent\.example\.com/),
		(async () => {
			await p.route('https://consent.example.com/**', (r) => r.fulfill({ contentType: 'text/html', body: 'Consent' }));
			await press(p, 'Connect a bank', 'main');
			await fill(p, { '#bf-provider': 'consent' });
			await submit(p, main.locator('form').filter({ has: p.locator('#bf-provider') }));
		})()
	]);
	await go(p, `/bank-feeds/callback?state=${new URL(away.url()).searchParams.get('state')}&code=1`);
	await go(p, co.at('/bank'));
	await sees(p, 'Consent Bank', 'main');
	await main.locator('button').filter({ hasText: 'Disconnect' }).last().click();
	await settle(p);
	await agree(p);
});

test('an IBAN is checked with the bank and the payment batch sent through it', async () => {
	await go(p, co.at(`/suppliers/${who.print.id}`));
	await press(p, 'Verify with your bank', 'main');
	await sees(p, /P\*\*\*/, 'main');
	const settings = await co('GET', 'payment-batches/settings');
	await co('PUT', 'payment-batches/settings', { ...settings, bank_payments: true, bank_purpose: 'GDI' });
	const b = await bill(co, 'Print House LLC', 5200, { supplier_trn: '100222333555003', pay_later: true, due_date: day(2) });
	const batch = await co('POST', 'payment-batches', { account_id: enbd.id, expense_ids: [b.id] });
	await go(p, co.at(`/supplier-payments/${batch.id}`));
	await press(p, 'Send through your bank', 'main');
	await fill(p, { '#bp-purpose': 'GDS' });
	await dialog.locator('label').filter({ hasText: 'I checked these IBANs' }).locator('input').check();
	await dialog.locator('button.primary, button.danger').last().click();
	await settle(p, 300);
	await press(p, 'Check status', 'main');
	await settle(p, 300);
	const sent = await co('GET', `payment-batches/${batch.id}`);
	assert.ok(['sent', 'paid'].includes(sent.status), sent.status);
	await go(p, co.at('/supplier-payments'));
	await press(p, 'New payment batch', 'main');
	await bill(co, 'DEWA', 1150, { pay_later: true, due_date: day(3) });
	await pick(p, '#pb-method', /biller|utility|bill/i);
	await pick(p, '#pb-biller', 'Etisalat');
	await fill(p, { '#pb-consumer': '050123', '#pb-type': 'mobile', '#pb-pin': '1234' });
	await pick(p, '#pb-biller', 'DEWA');
	await fill(p, { '#pb-consumer': '2001234567' });
	await press(p, 'Check amount due', dialog);
	await sees(p, '1,207.50');
	await press(p, /^Next$/, dialog);
	await settle(p);
	await dialog.locator('input[type=checkbox]:enabled').first().check();
	await press(p, /^Next$/, dialog);
	await settle(p);
	await press(p, 'Create batch', dialog);
	await settle(p, 300);
	await press(p, 'Send through your bank', 'main');
	const sure = dialog.locator('input[type=checkbox]');
	if (await sure.count()) await sure.first().check();
	await dialog.locator('button.primary, button.danger').last().click();
	await settle(p, 300);
	await fits(p);
});

test('salaries go to the bank as a file and MOHRE’s records are compared', async () => {
	await co('PUT', 'payroll/settings', { employer_id: '1000000234567', routing_code: '302620122' });
	await co('POST', 'employees', employee('Priya Nair', '10000011', 9000, { emirates_id: '784-1985-1234567-1' }));
	await go(p, co.at('/payroll'));
	await main.locator('[role=tab]').filter({ hasText: 'Settings' }).click();
	await settle(p);
	const setup = await card(p, 'pbk');
	await pick(p, '#pbk-connection', 'Demo Bank');
	await submit(p, setup);
	await pick(p, '#pbk-account', 'Current account');
	await submit(p, setup);
	await fill(p, { '#pbk-reg': 'C0099900011122233344', '#pbk-eid': '784-1985-1234567-1' });
	await submit(p, setup);
	await settle(p);
	const run = await co('POST', 'payroll/runs', { month: month(-1).slice(0, 7) });
	await co('POST', `payroll/runs/${run.id}/approve`, { updated_at: (await co('GET', `payroll/runs/${run.id}`)).updated_at });
	await go(p, co.at('/payroll'));
	await main.locator('ul button, .list-item').first().click();
	await settle(p);
	await press(p, 'Send to the bank', dialog);
	await fill(p, { '#pbk-date': day(1) });
	await p.locator('dialog[open]').last().locator('input[type=checkbox]').check();
	await submit(p);
	await settle(p, 300);
	await press(p, 'Check status', p.locator('dialog[open]').last());
	await settle(p, 300);
	const now = await co('GET', `payroll/runs/${run.id}`);
	assert.equal(now.bank_file.status, 'completed');
	await dismiss(p);
	await main.locator('[role=tab]').filter({ hasText: 'WPS calendar' }).click();
	await settle(p);
	await press(p, 'Check now', 'main');
	await press(p, 'Compare now', 'main');
	await main.locator('[role=tab]').filter({ hasText: 'Employees' }).click();
	await settle(p);
	await main.locator('button').filter({ hasText: 'Priya Nair' }).click();
	await settle(p);
	await press(p, 'Verify with your bank', dialog);
	await sees(p, /P\*\*\*/);
	await dismiss(p);
});

test('a customer signs a mandate, is debited in instalments and gets an IBAN of its own', async () => {
	await go(p, co.at('/settings?tab=payments'));
	const settings = await card(p, 'dd-settings');
	await settings.locator('label').filter({ hasText: 'Collect invoices by direct debit' }).locator('input').check();
	await fill(p, { '#dd-account': enbd.id });
	await submit(p, settings);
	assert.equal((await co('GET', 'direct-debits')).settings.account_id, enbd.id);
	const debt = await invoice(co, who.oasis, [line('Maintenance', '800')], { issue_date: day(-5), due_date: day(5) });
	await go(p, co.at(`/customers/${who.oasis.id}?tab=statement`));
	await main.locator('[role=tab]').filter({ hasText: 'Statement' }).click();
	await settle(p);
	await press(p, 'Register a mandate', 'main');
	await settle(p);
	await fill(p, { '#dd-iban': IBAN, '#dd-id-number': 'CN-1234567', '#dd-mobile': '+971501234567' });
	await press(p, /^Next$/, dialog);
	await fill(p, { '#dd-amount-type': 'fixed' });
	await fill(p, { '#dd-amount-type': 'variable', '#dd-max': '5000', '#dd-min': '10', '#dd-frequency': 'monthly', '#dd-start': day(), '#dd-expiry': day(400), '#dd-purpose': 'Maintenance contract' });
	await press(p, /^Next$/, dialog);
	await press(p, /^Back$/, dialog);
	await press(p, /^Next$/, dialog);
	await press(p, 'Send to the bank', dialog);
	await settle(p, 300);
	await go(p, co.at(`/customers/${who.oasis.id}?tab=statement`));
	await press(p, 'Check status', 'main');
	await settle(p, 200);
	await sees(p, 'MDT-0001', 'main');
	await go(p, co.at(`/invoices/${debt.id}`));
	const collect = main.locator('button').filter({ hasText: /collect|direct debit/i });
	await collect.first().click();
	await settle(p);
	for (const t of await dialog.locator('[role=tab]').all()) (await t.click(), await settle(p));
	await dialog.locator('[role=tab]').first().click();
	await press(p, 'Ask to collect', dialog);
	await settle(p, 200);
	await press(p, 'Send to the bank', 'main');
	await p.locator('dialog[open] button.primary, dialog[open] button.danger').last().click();
	await settle(p, 300);
	await press(p, 'Check status', 'main');
	await settle(p, 300);
	assert.equal((await co('GET', `invoices/${debt.id}`)).payment_status, 'paid');
	await go(p, co.at(`/customers/${who.gulf.id}?tab=statement`));
	await press(p, 'Open a virtual account', 'main');
	await pick(p, '#va-account', 'Demo current');
	await press(p, /^Next$/, dialog);
	await press(p, /^Back$/, dialog);
	await press(p, /^Next$/, dialog);
	await press(p, 'Open at the bank', dialog);
	await settle(p, 300);
	await sees(p, /AE95/, 'main');
	await press(p, 'Copy IBAN', 'main');
	await press(p, 'Bank statement', 'main');
	await fill(p, { '#va-from': day(-30), '#va-to': day() });
	await press(p, /^Show$/, dialog);
	await sees(p, '500.00');
	await press(p, 'Save to Files', dialog);
	await dismiss(p);
	await press(p, /^Close$/, 'main');
	await agree(p);
	await go(p, co.at('/settings?tab=payments'));
	await everyControl(p, co.at('/settings?tab=payments'), { skip: /remove/i });
});

/** The example plugin of the repository, packed and signed as its publisher does (docs/PLUGINS.md). */
const publisher = generateKeyPairSync('ed25519');
function helloPlugin(more = () => {}) {
	const { privateKey, publicKey } = publisher;
	const manifest = JSON.parse(readFileSync('../plugins/examples/hello/manifest.json', 'utf8'));
	manifest.publisher.key = publicKey.export({ type: 'spki', format: 'der' }).subarray(-32).toString('base64');
	more(manifest);
	const bytes = Buffer.from(JSON.stringify(manifest));
	const wasm = readFileSync('../backend/tests/fixtures/hello.wasm');
	const digest = (b) => createHash('sha256').update(b).digest();
	return Buffer.from(JSON.stringify({ manifest: bytes.toString('base64'), wasm: wasm.toString('base64'), signature: sign(null, Buffer.concat([digest(bytes), digest(wasm)]), privateKey).toString('base64') }));
}

test('a plugin is installed with the permissions it asks for, greets from the dashboard and leaves', async () => {
	await go(p, co.at('/settings?tab=plugins'));
	await main.locator('input[type=file]').setInputFiles({ name: 'hello.fpk', mimeType: 'application/json', buffer: helloPlugin() });
	await settle(p, 400);
	for (const box of await dialog.locator('input[type=checkbox]:enabled').all()) await box.check();
	await dialog.locator('button').last().click();
	await settle(p, 400);
	await agree(p);
	const plugin = (await co('GET', 'plugins'))[0] ?? (await co('GET', 'plugins')).plugins?.[0];
	assert.equal(plugin.name, 'Hello');
	await go(p, co.at(`/settings/plugins/${plugin.id}`));
	await fill(p, { '#ps-greeting': 'Marhaba' });
	await submit(p, main.locator('form').first());
	await sees(p, 'Hello', 'main');
	await go(p, co.at());
	await press(p, 'Say hello', 'main');
	await settle(p, 500);
	await dismiss(p);
	await sees(p, 'Greetings', 'main');
	await go(p, co.at('/settings?tab=plugins'));
	const toggle = main.locator('[role=switch]').first();
	await toggle.click();
	await settle(p);
	await agree(p);
	await toggle.click();
	await settle(p);
	await agree(p);
	await dismiss(p);
	await go(p, co.at(`/settings/plugins/${plugin.id}`));
	const granted = main.locator('input[type=checkbox]:enabled');
	if (await granted.count()) {
		await granted.last().click();
		await main.locator('button:enabled').filter({ hasText: /save|remove|update/i }).last().click();
		await settle(p);
	}
	await fits(p);
	await press(p, 'Uninstall', 'main');
	await agree(p);
});

test('a newer version of a plugin asks for more; its settings, its addresses and its work are the owner’s to give and to stop', async () => {
	const label = (en) => ({ en, ar: en });
	const install = async (more) => {
		await go(p, co.at('/settings?tab=plugins'));
		await main.locator('input[type=file]').setInputFiles({ name: 'hello.fpk', mimeType: 'application/json', buffer: helloPlugin(more) });
		await settle(p, 400);
		for (const box of await dialog.locator('input[type=checkbox]:enabled').all()) await box.check();
		await dialog.locator('button').last().click();
		await settle(p, 400);
		await agree(p);
	};
	const first = (m) => {
		m.permissions.push({ id: 'secrets.store', required: true, reason: 'Keeps a key' });
		m.settings.push({ key: 'token', type: 'secret', label: label('Token') }, { key: 'loud', type: 'boolean', label: label('Loud') }, { key: 'tone', type: 'select', options: ['warm', 'formal'], label: label('Tone') });
	};
	await install(first);
	const all = await co('GET', 'plugins');
	const { id } = (all.plugins ?? all)[0];
	const own = co.at(`/settings/plugins/${id}`);
	await go(p, own);
	await fill(p, { '#ps-token': 'sesame', '#ps-tone': 'formal' });
	await main.locator('label').filter({ hasText: 'Loud' }).locator('input').check();
	await submit(p, main.locator('form').first());
	const kept = (await co('GET', `plugins/${id}`)).settings;
	assert.deepEqual(['token', 'loud', 'tone'].map((k) => kept.find((s) => s.key === k)).map((s) => s.set ?? s.value), [true, true, 'formal']);
	await install((m) => {
		first(m);
		m.version = '1.1.0';
		m.permissions.push({ id: 'webhooks.receive', required: false, reason: 'Hears of news' });
		m.webhooks = ['news'];
	});
	await go(p, own);
	await sees(p, '1.1.0', 'main');
	const review = main.locator('button').filter({ hasText: /^Review$/ });
	if (await review.count()) {
		await review.click();
		for (const box of await dialog.locator('input[type=checkbox]:enabled').all()) await box.check();
		await press(p, 'Allow selected', dialog);
		await agree(p);
	}
	await main.locator('section[aria-labelledby=plg-hooks] button').filter({ hasText: 'Copy' }).click();
	assert.match(await p.evaluate(() => navigator.clipboard.readText()), /\/api\/plugin-hooks\//);
	await press(p, 'Stop background work', 'main');
	await agree(p);
	assert.ok(!(await co('GET', `plugins/${id}`)).granted.includes('webhooks.receive'));
	await press(p, 'Uninstall', 'main');
	await agree(p);
});

test('the payment page of a plugin takes the customer to the provider and back', async () => {
	const guest = await open();
	const install = '00000000-0000-4000-8000-000000000001';
	let state = { company: 'Al Noor Trading LLC', number: 'INV-00001', amount: '2100.00', due: '2100.00', currency: 'AED', provider: 'Ziina', paid: false, status: 'open' };
	await guest.route(/\/api\/pay\//, (r) => r.fulfill({ json: r.request().method() === 'POST' ? { url: `${new URL(r.request().url()).origin}/pay/${install}/1/t?result=success` } : state }));
	await go(guest, `/pay/${install}/1/t`);
	await fits(guest);
	for (const back of ['cancel', 'failure', 'success']) (await go(guest, `/pay/${install}/1/t?result=${back}`), await fits(guest));
	await go(guest, `/pay/${install}/1/t`);
	await guest.locator('button').filter({ hasText: /^Pay with/ }).click();
	await settle(guest);
	state = { ...state, paid: true, due: '0.00', status: 'paid' };
	await go(guest, `/pay/${install}/1/t`);
	assert.ok(await guest.locator('main').count());
});

everyShape(p, 'Connected bank', () => ['/bank', `/customers/${who.oasis.id}?tab=statement`, '/payroll?tab=settings', '/settings?tab=plugins', `/invoices/${inv.id}`].map((x) => co.at(x)));
