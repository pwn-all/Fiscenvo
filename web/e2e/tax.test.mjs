// Tax: a VAT return from open to filed, its payment, the FTA account and a disclosure; Corporate Tax with its schedules;
// excise with stamps; related parties; tax and VAT groups.
import { agree, assert, card, closed, company, confirm, contents, day, dismiss, download, everyControl, everyPress, everyShape, fill, fits, go, month, monthEnd, pick, press, sees, settle, signUp, submit, test, unfold, year } from './lib.mjs';
import { DUBAI, PDF, bill, business, contacts, invoice, line } from './seed.mjs';

const p = await signUp('Sara Haddad');
const co = await company(p);
const main = p.locator('main');
const dialog = p.locator('dialog[open]').last();
const form = p.locator('main form').first();
const who = await business(co);
// The last quarter that ended, and last year's Corporate Tax period.
const quarter = month(-((Number(day().slice(5, 7)) - 1) % 3) - 3);
const ct = `${year(-1)}-01-01`;
const check = async (kind, start, of = co) => {
	const all = async () => (await of('GET', `filings/${kind}/${start}`)).checklist.filter((c) => !c.confirmed_by);
	for (let n = (await all()).length; n > 0; n--) {
		await main.locator('button').filter({ hasText: /^Confirm$/ }).first().click();
		await fill(p, { '#confirm-note': 'Reviewed' });
		await submit(p);
	}
	assert.equal((await all()).length, 0);
};

test('a VAT return is adjusted, reviewed, approved and marked filed', async () => {
	await go(p, co.at('/tax'));
	await sees(p, 'VAT returns');
	await go(p, co.at(`/tax/vat/${quarter}`));
	const before = await co('GET', `filings/vat/${quarter}`);
	const net = Number(before.vat.payable);
	const box = main.locator('input[aria-label$=" 9"]').last();
	await box.fill('nonsense');
	await press(p, 'Save changes', 'main');
	assert.ok(await main.locator('[aria-invalid=true]').count());
	await box.fill('-100');
	await press(p, 'Add a correction', 'main');
	if (await p.locator('#vc-period-0').count()) {
		await fill(p, { '#vc-period-0': `${year(-1)}-01-01`, '#vc-box-0': '1b', '#vc-found-0': day(-1), '#vc-amount-0': '200', '#vc-vat-0': '10', '#vc-note-0': 'A till roll left out' });
		await fill(p, { '#fw-notes': 'Checked with the bank' });
		await press(p, 'Save changes', 'main');
		await main.locator('button').filter({ hasText: 'Remove' }).first().click();
	}
	if (await p.locator('#vbx-7-amount').count()) {
		await fill(p, { '#vbx-7-amount': '0', '#vbx-7-vat': '0', '#vbx-7-note': 'Nothing imported' });
		if (await p.locator('#vbx-2-amount').count()) await fill(p, { '#vbx-2-amount': '0', '#vbx-2-vat': '0' });
		if (await p.locator('#vbx-6-amount').count()) await fill(p, { '#vbx-6-amount': '0', '#vbx-6-vat': '0' });
	}
	await press(p, 'Save changes', 'main');
	const after = await co('GET', `filings/vat/${quarter}`);
	assert.equal(Number(after.vat.payable).toFixed(2), (net + 100).toFixed(2));
	await press(p, 'Request review', 'main');
	await check('vat', quarter);
	await main.locator('button').filter({ hasText: /^Undo$/ }).first().click();
	await settle(p);
	await check('vat', quarter);
	await press(p, /^Approve$/, 'main');
	await confirm(p);
	for (const f of ['JSON', 'CSV', 'XLSX', 'XML']) await download(p, () => press(p, f, 'main'));
	await press(p, 'Reopen', 'main');
	await confirm(p);
	await press(p, /^Approve$/, 'main');
	await confirm(p);
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#filed-ref': '', '#filed-at': '2020-01-01' });
	await submit(p);
	assert.ok(await p.locator('dialog[open] [role=alert]').count());
	await fill(p, { '#filed-ref': 'VAT-Q', '#filed-at': day() });
	await submit(p);
	assert.equal((await co('GET', `filings/vat/${quarter}`)).status, 'filed');
	if (await p.locator('#pay-amount').count()) {
		await fill(p, { '#pay-amount': '500', '#pay-date': day(), '#pay-ref': 'GIBAN-1' });
		await press(p, /^Record$/, 'main');
	}
	await press(p, 'Archive again', 'main');
	await main.locator('input[type=file][accept^=".xlsx"]').setInputFiles({ name: 'template.xlsx', mimeType: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet', buffer: Buffer.from('not a workbook') });
	await settle(p);
});

test('a filed return is corrected by a voluntary disclosure', async () => {
	await go(p, co.at(`/tax/vat/${quarter}`));
	await press(p, 'Prepare a voluntary disclosure', 'main');
	await p.waitForURL(/disclosures\/new/);
	await settle(p);
	await press(p, 'Save draft', 'main');
	assert.ok(await main.locator('[role=alert]').count());
	await fill(p, { '#vd-box-0': '1b', '#vd-amount-0': '300000', '#vd-tax-0': '15000', '#vd-note-0': 'A contract left out', '#vd-reason': 'An invoice was found in a drawer', '#vd-aware': day() });
	await press(p, 'Add a', 'main');
	const rows = main.locator('button').filter({ hasText: /^Remove$/ });
	if (await rows.count()) await rows.last().click();
	await press(p, 'Save draft', 'main');
	await p.waitForURL(/disclosures\/[0-9a-f-]{36}/);
	const id = /disclosures\/([0-9a-f-]{36})/.exec(p.url())[1];
	await sees(p, '15,000.00', 'main');
	for (const f of ['CSV', 'XLSX', 'PDF', 'JSON']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await press(p, /^Approve/, 'main');
	await agree(p);
	await main.locator('button.primary').last().click();
	await settle(p);
	if (await p.locator('#vd-ref').count()) {
		await fill(p, { '#vd-ref': 'VD-1' });
		await settle(p, 400);
		await p.locator('dialog[open] button.primary, dialog[open] button').last().click();
		await settle(p);
	}
	const d = await co('GET', `disclosures/${id}`);
	assert.ok(['approved', 'submitted'].includes(d.status), d.status);
	if (await p.locator('#vd-assessed-late').count()) {
		await fill(p, { '#vd-assessed-late': day() });
		await press(p, 'Record the assessment', 'main');
	}
	await go(p, co.at('/tax?tab=disclosures'));
	await sees(p, /15,000\.00|VAT/, 'main');
});

test('the FTA account takes payments, a credit brought in and a refund', async () => {
	await go(p, co.at('/tax?tab=account'));
	const entry = async (what, fields) => {
		await press(p, /^Record$/, 'main');
		await fill(p, { '#fa-entry': what });
		await settle(p, 60);
		await fill(p, fields);
		await p.locator('dialog[open] button.primary').click();
		await settle(p);
		const refused = await p.locator('dialog[open]').count();
		if (refused) await dismiss(p);
		return !refused;
	};
	const kinds = await (async () => {
		await press(p, /^Record$/, 'main');
		const all = await p.locator('#fa-entry').evaluate((e) => [...e.options].map((o) => o.value));
		for (const k of all) (await fill(p, { '#fa-entry': k }), await settle(p, 40));
		await dismiss(p);
		return all;
	})();
	assert.ok(kinds.includes('payment') && kinds.includes('opening'));
	assert.ok(await entry('opening', { '#fa-origin': `${year(-2)}-12-31`, '#fa-date': `${year(-1)}-01-01`, '#fa-amount': '2000', '#fa-ref': 'Credit' }));
	await entry('payment', { '#fa-date': day(), '#fa-amount': '100', '#fa-ref': 'GIBAN-2' });
	await sees(p, '2,000.00', 'main');
	const refund = kinds.find((k) => /refund_(claimed|applied|requested|application)/.test(k)) ?? kinds.find((k) => /refund/.test(k));
	await entry(refund, { '#fa-date': day(), '#fa-amount': '300' });
	await main.locator('button').filter({ hasText: /^Remove$/ }).first().click();
	await settle(p);
	await agree(p);
	await go(p, co.at('/tax?tab=archive'));
	await sees(p, /VAT|archive/i, 'main');
});

test('the FTA audit file is checked, sealed and read back', async () => {
	await go(p, co.at('/tax'));
	await fill(p, { '#faf-from': month(-3), '#faf-to': monthEnd(-1) });
	await press(p, /^Check$/, 'main');
	await sees(p, /VAT/, 'main');
	const faf = await download(p, () => press(p, 'Download FAF', 'main'));
	const file = { name: faf.suggestedFilename(), mimeType: 'text/csv', buffer: await contents(faf) };
	await press(p, 'Download the seal', 'main');
	await download(p, () => press(p, 'Master files', 'main'));
	const files = main.locator('input[type=file]');
	if (await files.count()) await files.last().setInputFiles(file);
	await settle(p);
});

let person;
test('the Corporate Tax return: profile, adjustments, participations, foreign tax, errors, audit, approval', async () => {
	await go(p, co.at('/settings?tab=tax'));
	await p.locator('main label').filter({ hasText: 'multinational group' }).click();
	await fill(p, { '#ctp-mne-rev': '1000000' });
	await p.locator('main label').filter({ hasText: 'multinational group' }).click();
	await p.locator('main label').filter({ hasText: 'Exempt Person' }).click();
	await p.locator('#ctp-ex-cat').selectOption({ index: 1 });
	await p.locator('main label').filter({ hasText: 'Exempt Person' }).click();
	await press(p, 'Add a loss', 'main');
	await fill(p, { '#ctp-loss-end-0': `${year(-2)}-12-31`, '#ctp-loss-amt-0': '50000' });
	await press(p, 'Add a period', 'main');
	await fill(p, { '#ctp-h-start-0': `${year(-2)}-01-01`, '#ctp-h-end-0': `${year(-2)}-12-31`, '#ctp-h-rev-0': '4000000' });
	for (const pickOne of ['#ctp-int-acc', '#ctp-real-acc']) if (await p.locator(pickOne).count()) await p.locator(pickOne).selectOption({ index: 1 });
	await submit(p, p.locator('main form').filter({ has: p.locator('#ctp-entity') }));
	await press(p, 'Add a participation', 'main');
	await fill(p, { '#pt-name': 'Falcon GmbH', '#pt-country': 'DE', '#pt-pct': '25', '#pt-cost': '400000', '#pt-acq': `${year(-3)}-01-01`, '#pt-rate': '15' });
	for (const l of ['12 months', 'at least 5%', 'at most 50%']) await p.locator('dialog[open] label').filter({ hasText: l }).first().click();
	await submit(p);
	assert.equal(await p.locator('dialog[open]').count(), 0);
	await go(p, co.at(`/tax/ct/${ct}`));
	await press(p, 'Cash', main.locator('[role=tablist], .tabs, main').first());
	await main.locator('[role=tab]').first().click();
	await settle(p);
	for (const f of (await main.locator('input[id^=ct-]:not([type=radio])').all()).slice(0, 3)) await f.fill('1000');
	await press(p, 'Add income', 'main');
	await p.locator('#ctp-pi-p-0').selectOption({ index: 1 });
	await p.locator('#ctp-pi-k-0').selectOption({ index: 1 });
	await fill(p, { '#ctp-pi-d-0': `${year(-1)}-06-01`, '#ctp-pi-a-0': '30000' });
	await press(p, 'Add a source', 'main');
	await fill(p, { '#ftc-c-0': 'DE', '#ftc-i-0': '20000', '#ftc-t-0': '1500', '#ftc-e-0': 'Assessment 2025' });
	await press(p, 'Add an error', 'main');
	await fill(p, { '#cte-period-0': `${year(-2)}-01-01`, '#cte-increase-0': '500', '#cte-desc-0': 'Late invoice' });
	await press(p, 'Remove', main.locator('section').filter({ has: p.locator('#cte-period-0') }));
	await p.locator('input[name=ct-audited]').first().check({ force: true });
	await settle(p);
	if (await p.locator('#ct-opinion').count()) (await p.locator('#ct-opinion').selectOption({ index: 1 }), await fill(p, { '#ct-auditor': 'KP Auditors' }));
	await press(p, 'Save changes', 'main');
	const f = await co('GET', `filings/ct/${ct}`);
	assert.equal(f.ct.inputs.audited, true);
	await check('ct', ct);
	await press(p, /^Approve$/, 'main');
	await confirm(p);
	for (const x of ['Export JSON', 'Export CSV']) await download(p, () => press(p, x, 'main'));
	for (const x of await main.locator('button').filter({ hasText: /^(XLSX|PDF)$/ }).all()) await download(p, () => x.click());
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#filed-ref': 'CT-1', '#filed-at': day() });
	await submit(p);
	assert.equal((await co('GET', `filings/ct/${ct}`)).status, 'filed');
	await go(p, co.at(`/tax/disclosures/new?kind=ct&start=${ct}`));
	await fill(p, { '#vd-amount-0': '100000', '#vd-reason': 'Costs booked twice', '#vd-aware': day() });
	await press(p, 'Save draft', 'main');
	await p.waitForURL(/disclosures\/[0-9a-f-]{36}/);
	await press(p, 'Delete draft', 'main');
	await agree(p);
});

test('related parties are named and their dealings priced', async () => {
	await go(p, co.at('/tax?tab=related'));
	await press(p, 'Add a counterparty', 'main');
	await submit(p);
	await fill(p, { '#rp-name': 'Al Noor Holding', '#rp-trn': '100999888700003', '#rp-country': 'AE' });
	await p.locator('dialog[open] label').filter({ hasText: 'Connected Person (Art. 36)' }).click();
	await settle(p, 60);
	const boxes = p.locator('dialog[open] input[type=checkbox]');
	if (!(await boxes.first().isChecked())) await boxes.first().click();
	await p.locator('#rp-basis').selectOption({ index: 2 });
	await submit(p);
	await closed(p);
	await sees(p, 'Al Noor Holding', 'main');
	await p.locator('#tp-period').selectOption({ index: 0 });
	await settle(p);
	if (await p.locator('#tpm-party').count()) {
		await p.locator('#tpm-party').selectOption({ index: 1 });
		await p.locator('#tpm-type').selectOption({ index: 1 });
		await fill(p, { '#tpm-dir': 'expenditure', '#tpm-amount': '600000', '#tpm-desc': 'Management fee' });
		await press(p, 'Add a transaction', 'main');
		await sees(p, '600,000.00', 'main');
		await main.locator('button').filter({ hasText: 'Market value' }).first().click();
		await settle(p);
		const inputs = p.locator('dialog[open] input[inputmode=decimal]');
		for (let i = 0; i < (await inputs.count()); i++) await inputs.nth(i).fill('500000');
		for (const s of await p.locator('dialog[open] select').all()) await s.selectOption({ index: 1 });
		for (const s of await p.locator('dialog[open] textarea').all()) await s.fill('Benchmark of three offers');
		await submit(p);
		await dismiss(p);
	}
	for (const f of await main.locator('button').filter({ hasText: /(CSV|XLSX|PDF)$/ }).all()) await download(p, () => f.click());
	person = true;
	await main.locator('button[aria-label=Edit]').first().click();
	await fill(p, { '#rp-name': 'Al Noor Holding LLC' });
	await submit(p);
	// A customer who is a related party: its invoices are listed by themselves and can be typed by hand.
	await press(p, 'Add a counterparty', 'main');
	await fill(p, { '#rp-customer': who.oasis.id });
	assert.equal(await p.locator('#rp-name').inputValue(), 'Oasis Retail LLC');
	await p.locator('#rp-basis').selectOption({ index: 1 });
	await submit(p);
	await sees(p, 'Oasis Retail LLC', 'main');
	await main.locator('button[aria-label=Delete]').first().click();
	await agree(p);
});

test('an excise registrant records its goods, stamps and return', async () => {
	await go(p, co.at('/tax?tab=excise'));
	const excise = await card(p, 'excise');
	await excise.locator('input[type=checkbox]').first().check();
	await fill(p, { '#ex-trn': '100123456700011', '#ex-from': `${year(-1)}-01-01` });
	await submit(p, excise);
	for (const l of await excise.locator('label').all()) await l.click();
	await submit(p, excise);
	await excise.locator('input[type=checkbox]').first().check();
	await submit(p, excise);
	await submit(p, excise);
	assert.equal((await co('GET', 'excise/settings')).registered, true);
	// The item says what the tax of its kind is worked out from.
	await go(p, co.at('/items'));
	await press(p, 'New item', 'main');
	await fill(p, { '#it-name': 'Rose lemonade', '#it-type': 'G', '#it-hs': '220210', '#it-price': '9' });
	await unfold(p);
	await dialog.locator('label').filter({ hasText: 'These are excise goods' }).locator('input').check();
	for (const kind of ['Cigarettes', 'Other tobacco', 'Liquids for electronic', 'Energy drinks', 'Sweetened drinks']) (await pick(p, '#it-ex-cat', kind), await settle(p, 40));
	await fill(p, { '#it-ex-drp': '9', '#it-ex-vol': '0.33', '#it-ex-sugar': '30' });
	await submit(p);
	const sweet = (await co('GET', 'items')).find((i) => i.name === 'Rose lemonade');
	assert.deepEqual([sweet.excise.category, Number(sweet.excise.sugar_g)], ['sweetened', 30]);
	const drink = await co('POST', 'items', { name: 'Volt Energy', sku: 'VOLT', item_type: 'G', unit_code: 'H87', tax_category: 'S', currency: 'AED', hs_code: '220210', price: '12', cost: '4', track_stock: true,
		excise: { category: 'energy', retail_price: '10', stamps: true } });
	await go(p, co.at('/tax?tab=excise'));
	if (drink) {
		await co('POST', `items/${drink.id}/movements`, { kind: 'opening', date: day(-60), quantity: '100', unit_cost: '4' });
		const start = main.locator('button').filter({ hasText: 'Record stamps' });
		if (await start.count()) {
			await go(p, co.at('/tax?tab=excise'));
			await press(p, 'Record stamps', 'main');
			await pick(p, '#st-item', 'Volt Energy');
			await fill(p, { '#st-first': 'AE0001', '#st-last': 'AE0100', '#st-order': 'ORD-1', '#st-date': day(-5), '#st-cost': '20' });
			await submit(p, main.locator('form').filter({ has: p.locator('#st-item') }));
			await fill(p, { 'main input[type=search]': 'AE0001' });
			await main.locator('button').filter({ hasText: /^Search$/ }).first().click();
			await settle(p);
		}
	}
	const start = month(-1);
	await go(p, co.at(`/tax/excise/${start}`));
	await sees(p, 'TRN 100123456700011', 'main');
	for (const t of await main.locator('[role=tab]').all()) (await t.click(), await settle(p, 40));
	await main.locator('input[aria-label="Tax 7"]').fill('10');
	await press(p, 'Add a product', 'main');
	if (await p.locator('#stock-date-0').count()) {
		await fill(p, { '#stock-date-0': start, '#stock-old-0': '1', '#stock-excluded-0': '0', '#stock-note-0': 'Counted by hand' });
		await main.locator('button').filter({ hasText: /^Delete$/ }).last().click();
		assert.equal(await p.locator('#stock-date-0').count(), 0);
	}
	await press(p, 'Save changes', 'main');
	await check('excise', start);
	await press(p, /^Approve$/, 'main');
	await agree(p);
	await download(p, () => press(p, /^PDF$/, 'main'));
});

test('a free zone company answers for its 0% income', async () => {
	const zone = await company(p, { legal_name: 'Falcon Free Zone FZE', legal_form: 'free_zone_establishment', legal_id: '99887', trn: '100777666500003' });
	const w = await contacts(zone);
	for (const n of [40000, 90000]) await invoice(zone, w.bavaria, [line('Commodity trade', String(n), '1', { tax_category: 'Z' })], { issue_date: `${year(-1)}-06-10`, due_date: `${year(-1)}-07-10`, transaction_flags: '00000001' });
	await invoice(zone, w.oasis, [line('Advice', '20000')], { issue_date: `${year(-1)}-07-10`, due_date: `${year(-1)}-08-10` });
	await go(p, zone.at('/settings?tab=tax'));
	await p.locator('main label').filter({ hasText: /^Qualifying Free Zone Person/ }).click();
	await settle(p);
	await p.locator('main form').filter({ has: p.locator('#ctp-entity') }).locator('input[type=checkbox]').nth(7).check();
	for (const l of (await p.locator('main label').filter({ hasText: /trading of qualifying|holding of shares|treasury|manufactur/i }).all()).slice(0, 2)) await l.click();
	await submit(p, p.locator('main form').filter({ has: p.locator('#ctp-entity') }));
	const saved = await zone('GET', 'ct-profile');
	assert.equal(saved.qualifying_free_zone, true);
	await go(p, zone.at(`/tax/ct/${ct}`));
	for (const r of await main.locator('input[type=radio][name^=qz-]').all()) (await r.check({ force: true }), await settle(p));
	const add = main.locator('button').filter({ hasText: /Qualifying IP|Add an? (IP|asset)|intellectual/i });
	if (await add.count()) {
		await add.first().click();
		await fill(p, { '#ip-n-0': 'Patent', '#ip-i-0': '10000', '#ip-q-0': '5000', '#ip-o-0': '8000' });
	}
	for (const s of (await main.locator('select:visible').all()).slice(0, 12)) {
		const options = await s.evaluate((e) => [...e.options].map((o) => o.value));
		await s.selectOption(options[1] ?? options[0]);
		await settle(p, 60);
	}
	// Standing rules classify the documents to come; a rule goes as it came.
	for (const by of ['item_type', 'account', 'customer']) {
		await fill(p, { '#qz-by': by });
		await settle(p, 60);
		await p.locator('#qz-key').selectOption({ index: 1 });
		await fill(p, { '#qz-class': 'non_qualifying' });
		await press(p, 'Add a rule', 'main');
	}
	assert.equal((await zone('GET', 'ct-profile')).qfzp_rules.length, 3);
	await main.locator('li.rule button[aria-label=Delete]').first().click();
	await settle(p);
	assert.equal((await zone('GET', 'ct-profile')).qfzp_rules.length, 2);
	if (await p.locator('#qz-opex').count()) await fill(p, { '#qz-opex': '50000', '#qz-capex': '10000' });
	await press(p, 'Save changes', 'main');
	for (const b of (await main.locator('button').filter({ hasText: /^Evidence/ }).all())) await download(p, () => b.click());
	await fits(p);
	await everyControl(p, zone.at(`/tax/ct/${ct}`), { inline: true });
});

test('companies form a group: consolidation, a VAT group, a tax group and its filed return', async () => {
	const east = await company(p, { legal_name: 'Falcon East LLC', legal_id: '55001', trn: '100555444300003' });
	const west = await company(p, { legal_name: 'Falcon West LLC', legal_id: '55002', trn: '100555444400003' });
	const buyer = await east('POST', 'customers', { kind: 'business', name: 'Falcon West LLC', legal_name: 'Falcon West LLC', trn: '100555444400003', address: DUBAI });
	await invoice(east, buyer, [line('Management', '100000')], { issue_date: `${year(-1)}-05-10`, due_date: `${year(-1)}-06-10` });
	const out = await east('POST', 'customers', { kind: 'business', name: 'Oasis', legal_name: 'Oasis LLC', trn: '100765432100003', address: DUBAI });
	await invoice(east, out, [line('Consultancy', '900000')], { issue_date: `${year(-1)}-05-11`, due_date: `${year(-1)}-06-10` });
	await bill(west, 'Consultant', 200000, { date: `${year(-1)}-05-20` });
	await go(p, east.at('/group'));
	await press(p, 'New group', 'main');
	await submit(p);
	await fill(p, { '#grp-name': 'Falcon Group' });
	for (const l of await p.locator('dialog[open] label').filter({ has: p.locator('input[type=checkbox]') }).all()) await l.locator('input').setChecked(/Falcon (East|West) LLC/.test(await l.innerText()));
	await submit(p);
	await fill(p, { '#grp-from': ct, '#grp-to': `${year(-1)}-12-31` });
	await settle(p);
	await sees(p, '900,000.00', 'main');
	for (const t of await main.locator('[role=tab]').all()) (await t.click(), await settle(p));
	await fill(p, { '#grp-basis': 'cash' });
	await settle(p);
	await download(p, () => press(p, /^CSV$/, 'main'));
	await press(p, 'Edit group', 'main');
	await fill(p, { '#grp-name': 'Falcon Family' });
	await submit(p);
	const vat = p.locator('section[aria-labelledby$="-title"]').filter({ has: p.locator('button[aria-expanded]') }).first();
	await vat.locator('button[aria-expanded]').click();
	await settle(p, 250);
	if (await p.locator('#vg-rep').count()) {
		await fill(p, { '#vg-trn': '100444444400003' });
		await vat.locator('button').filter({ hasText: /^Next$/ }).first().click();
		await fill(p, { '#vg-join-0': `${year()}-01-01`, '#vg-join-1': `${year()}-01-01` });
		await main.locator('button').filter({ hasText: /^Save$/ }).first().click();
		await settle(p);
		await agree(p);
	}
	await main.locator('#intercompany summary').click();
	await settle(p);
	await main.locator('button').filter({ hasText: 'Create purchase draft' }).first().click();
	await settle(p);
	// Losses move between the two while there is no Tax Group.
	await go(p, east.at('/tax/group'));
	await fill(p, { '#lt-start': ct });
	await settle(p);
	await fill(p, { '#lt-from': west.id, '#lt-to': east.id, '#lt-amount': '50000', '#lt-own': '100' });
	await main.locator('form label').last().click();
	await press(p, /^Transfer$/, 'main');
	await sees(p, '50,000.00', 'main');
	await press(p, 'Take back', 'main');
	await agree(p);
	await press(p, 'Set up the Tax Group', 'main');
	await fill(p, { '#tg-parent': east.id });
	await press(p, /^Next$/, 'main');
	// Both companies of the group are in; a third is taken in and out again.
	const third = main.locator('label').filter({ hasText: 'Falcon Free Zone FZE' }).locator('input');
	await third.check();
	await third.uncheck();
	await fill(p, { [`[id="tg-own-${west.id}"]`]: '100', [`[id="tg-pre-${west.id}"]`]: '1000' });
	await press(p, /^Next$/, 'main');
	await fill(p, { '#tg-from': ct });
	if (await p.locator('#tg-election').count()) {
		await p.locator('#tg-election').selectOption({ index: 1 });
		await p.locator('#tg-election').selectOption({ index: 0 });
	}
	await press(p, 'Save the Tax Group', 'main');
	await settle(p, 400);
	if (await p.locator('#tg-period').count()) await p.locator('#tg-period').selectOption(ct);
	await settle(p);
	await sees(p, 'Falcon West LLC', 'main');
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#tg-filed-on': day(), '#tg-filed-ref': 'CT-WRONG' });
	await submit(p);
	await press(p, /^Take back$/, 'main');
	await agree(p);
	await press(p, 'Mark as filed', 'main');
	await fill(p, { '#tg-filed-on': day(), '#tg-filed-ref': 'CT-GRP' });
	await submit(p);
	await press(p, 'Prepare a voluntary disclosure', 'main');
	await fill(p, { '#tgvd-amount-0': '400000', '#tgvd-note-0': 'Sale left out', '#tgvd-reason': 'Booked to the wrong member', '#tgvd-aware': day() });
	await submit(p);
	if (await p.locator('#tgvd-ref').count()) {
		await fill(p, { '#tgvd-ref': 'VD-GRP', '#tgvd-on': day() });
		await submit(p);
		if (await p.locator('dialog[open]').count()) await submit(p);
	}
	await dismiss(p);
	await go(p, east.at('/tax/group'));
	await everyShapeOnce([east.at('/group'), east.at('/tax/group')]);
});

async function everyShapeOnce(paths) {
	await p.setViewportSize({ width: 390, height: 844 });
	for (const x of paths) (await go(p, x), await fits(p, x));
	await p.setViewportSize({ width: 1440, height: 1000 });
}

const older = month(-((Number(day().slice(5, 7)) - 1) % 3) - 6);
everyPress(p, ['/tax', '/tax?tab=account', '/tax?tab=disclosures', '/tax?tab=archive', '/tax?tab=related', '/tax?tab=excise', `/tax/vat/${older}`, `/tax/ct/${year()}-01-01`]);
everyPress(p, ['/settings?tab=tax'], { inline: true });

everyShape(p, 'Tax', () => ['', '?tab=account', '?tab=disclosures', '?tab=archive', '?tab=related', '?tab=excise', `/vat/${quarter}`, `/ct/${ct}`, `/disclosures/new?kind=vat&start=${quarter}`, '/group'].map((x) => co.at(`/tax${x}`)));
