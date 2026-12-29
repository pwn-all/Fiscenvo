// Second thoughts: what was entered is reversed, refused, taken back or removed, and what is left still adds up.
import { agree, assert, books, company, day, dismiss, download, everyShape, fill, fits, go, join, month, pick, press, sees, settle, signUp, submit, test, year } from './lib.mjs';
import { PDF, bill, business, doc, invoice, line, picture } from './seed.mjs';

const p = await signUp('Aisha Al Suwaidi');
const co = await company(p);
const who = await business(co);
const main = p.locator('main');
const dialog = p.locator('dialog[open]').last();
const tab = async (name, scope = main) => (await scope.locator('[role=tab]').filter({ hasText: name }).first().click(), await settle(p));
const file = { name: 'scan.pdf', mimeType: 'application/pdf', buffer: PDF };
const row = async (text) => (await main.locator('button').filter({ hasText: text }).first().click(), await settle(p));
const staff = await join(p, co, 'Priya Nair', 'employee');

test('the dashboard shows the money of each bank account and what is not matched yet', async () => {
	const its = await company(p, { legal_name: 'Al Noor Gulf LLC', legal_id: '7654388', trn: '100777888900003' });
	const add = (body) => its('POST', 'bank/accounts', body);
	const enbd = await add({ name: 'ENBD Current', bank: 'Emirates NBD', iban: 'AE250260001015333439601', opening_balance: '250000', opening_date: day(-60) });
	await add({ name: 'Wio USD', bank: 'Wio Bank', currency: 'USD', exchange_rate: '3.6725', opening_balance: '10000', opening_date: day(-60) });
	const float = await add({ name: 'Petty cash', kind: 'cash', custodian: 'Priya Nair' });
	await its('POST', 'ledger/journals', { date: day(-5), memo: 'Cash of the owner', lines: [{ account: float.ledger_code, debit: '500' }, { account: '3000', credit: '500' }] });
	const visa = await add({ name: 'Corporate Visa', kind: 'card', bank: 'Emirates NBD' });
	const bring = (account, amount) => its('POST', `bank/accounts/${account.id}/import`, { content: `Date,Description,Reference,Amount\n${day(-2)},LINE,R1,${amount}\n`, filename: 'lines.csv' });
	await bring(enbd, '-5000.00');
	await bring(visa, '-1200.00');
	await go(p, its.at());
	const card = p.locator('section[aria-labelledby=dash-bank]');
	// 245,000 in dirhams and 10,000 dollars at 3.6725; the float and the card are not in the bank. What is owed on a card is a
	// positive figure; foreign money has its dirhams beside it.
	for (const s of ['281,725', 'Cash floats: AED 500.00', 'Owed on cards: AED 1,200.00', '2 to reconcile', '36,725.00', '245,000.00']) await sees(p, s, card);
	assert.equal(await card.locator('li').count(), 4);
	assert.equal(Number((await its('GET', 'bank/balances')).totals.bank), 281725);
	await fits(p);
	await p.context().setOffline(true);
	await sees(p, 'You are offline');
	await p.context().setOffline(false);
	await p.waitForFunction(() => !document.querySelector('.offline'));
});

test('a document and a certificate the employee sent are accepted or refused with the reason', async () => {
	await co('PUT', `people/${who.priya.id}`, { ...(await co('GET', `people/${who.priya.id}`)), user_id: (await co('GET', 'members')).members.find((m) => m.name === 'Priya Nair')?.user_id });
	await go(staff, co.at('/profile'));
	for (const n of ['A-1', 'A-2']) {
		await fill(staff, { '#me-number': n, '#me-expires': day(300), '#me-file': file });
		await submit(staff, staff.locator('main form').filter({ has: staff.locator('#me-number') }));
	}
	const ask = async (to) => {
		await go(staff, co.at('/profile'));
		await fill(staff, { '#me-cert-to': to });
		await submit(staff, staff.locator('main form').filter({ has: staff.locator('#me-cert-to') }));
	};
	const certificates = async () => (await go(p, co.at('/people')), await row('Priya Nair'), await tab('Certificates', dialog));
	await ask('Emirates NBD');
	await go(p, co.at('/people'));
	await tab('Documents');
	await press(p, /^Accept$/, 'main');
	await press(p, /^Refuse$/, 'main');
	await fill(p, { '#hr-reject-note': 'The photo is dark' });
	await submit(p);
	await certificates();
	await press(p, /^Refuse$/, dialog);
	await fill(p, { '#hr-refuse-note': 'Ask your bank for its form' });
	await submit(p);
	await ask('The landlord');
	await certificates();
	await download(p, () => dialog.locator('li button').filter({ hasText: 'Issue' }).first().click());
	await dismiss(p);
	await go(staff, co.at('/profile'));
	await sees(staff, 'The photo is dark');
	await sees(staff, 'Ask your bank for its form');
	await download(staff, () => staff.locator('main button[aria-label="Download the certificate"]').click());
});

test('a claim is thrown away; another is paid with the payroll and taken out again', async () => {
	const run = await co('POST', 'payroll/runs', { month: month().slice(0, 7) });
	const mine = books(staff, co.id);
	await go(staff, co.at('/claims'));
	for (const title of ['Taxi to the site', 'By mistake']) {
		await press(staff, 'New claim', 'main');
		await fill(staff, { '#ecl-title': title });
		await staff.locator('#ecl-title').blur(); // kept as soon as the field is left
		await settle(staff);
		await press(staff, 'Add receipt');
		await fill(staff, { '#rc-merchant': 'Careem', '#rc-date': day(-3), '#rc-amount': title.length > 12 ? '80' : '20' });
		await submit(staff);
		if (title === 'By mistake') {
			await staff.locator('dialog[open] button').filter({ hasText: 'Careem' }).first().click();
			await settle(staff);
			await press(staff, 'Remove receipt');
			await agree(staff);
			await press(staff, 'Delete claim');
		} else await press(staff, 'Submit for approval');
		await agree(staff);
		await dismiss(staff);
	}
	assert.equal((await mine('GET', 'claims')).some((c) => c.title === 'By mistake'), false);
	await go(p, co.at('/claims'));
	await row('Taxi to the site');
	await press(p, /^Approve$/);
	await agree(p);
	if (!(await p.locator('dialog[open]').count())) await row('Taxi to the site');
	await pick(p, '#ecl-emp', 'Priya Nair');
	await press(p, 'Pay with this run');
	assert.equal((await co('GET', `payroll/runs/${run.id}`)).reimbursements.length, 1);
	await go(p, co.at('/payroll'));
	await row(/draft/i);
	await sees(p, '80.00');
	await go(p, co.at('/claims'));
	await row('Taxi to the site');
	await press(p, 'Take out of the run');
	assert.equal((await co('GET', `payroll/runs/${run.id}`)).reimbursements.length, 0);
	await dismiss(p);
});

test('a purchase is moved to the trash; one of closed books is reversed and entered again', async () => {
	await bill(co, 'Twice Entered', 300, { date: day(-4) });
	await bill(co, 'Wrong Amount', 700, { date: day(-4) });
	await bill(co, 'Never Bought', 90, { date: day(-4) });
	const totals = async () => (await co('GET', 'expenses')).filter?.((e) => !e.reversal && !e.voided).length;
	await go(p, co.at('/expenses'));
	const before = await totals();
	await row('Twice Entered');
	await press(p, /^(Delete|Move to trash)$/);
	await agree(p);
	assert.equal(await totals(), before - 1);
	await co('PUT', 'ledger/settings', { ...(await co('GET', 'ledger/settings')), adjusting_entries_only: true });
	await go(p, co.at('/expenses'));
	await row('Wrong Amount');
	await press(p, 'Reverse and re-enter');
	await fill(p, { '#ex-net': '750', '#ex-doc': 'WRO-750' });
	await submit(p);
	await agree(p);
	await dismiss(p);
	const now = await co('GET', 'expenses');
	assert.equal(now.filter((e) => e.supplier_name === 'Wrong Amount' && !e.reversal)[0].totals.net_aed, '750.00');
	await row('Wrong Amount');
	await press(p, 'Open the reversed original');
	await press(p, 'Open the corrected copy');
	await dismiss(p);
	await row('Never Bought');
	await press(p, /^Reverse$/);
	await agree(p);
	assert.equal((await co('GET', 'expenses')).filter((e) => e.supplier_name === 'Never Bought' && !e.reversal).length, 0);
	await co('PUT', 'ledger/settings', { ...(await co('GET', 'ledger/settings')), adjusting_entries_only: false });
});

test('files, their links and folders are taken back; a scan becomes a purchase', async () => {
	await go(p, co.at('/files'));
	await main.locator('input[type=file][multiple]').first().setInputFiles([file, { name: 'receipt.png', mimeType: 'image/png', buffer: await picture(p) }]);
	await settle(p, 400);
	const { id } = await co('POST', 'files/folders', { name: 'Old papers' });
	assert.ok(id);
	await go(p, co.at('/files'));
	await row('Old papers');
	await main.locator('button[aria-label="Delete folder"]').click();
	await agree(p);
	await go(p, co.at('/files'));
	await row('scan.pdf');
	await press(p, 'Move to trash', dialog);
	await agree(p);
	assert.equal((await main.innerText()).includes('scan.pdf'), false);
	await row('receipt.png');
	await dialog.locator('button').filter({ hasText: 'Create expense' }).click();
	await p.waitForURL(/documents\?review=/);
	await settle(p);
	await dismiss(p);
});

test('a payment is removed, a payment above the total is refunded, an order billed in part is closed', async () => {
	const sale = await invoice(co, who.oasis, [line('Survey', '1000')], { issue_date: day(-2) });
	const payment = { date: day(-1), amount: '500', method: '30', account: who.enbd.ledger_code };
	await co('POST', `invoices/${sale.id}/payments`, payment);
	await go(p, co.at(`/invoices/${sale.id}`));
	await sees(p, '550.00', 'main');
	await main.locator('button[aria-label="Remove payment"]').click();
	await agree(p);
	assert.equal(Number((await co('GET', `invoices/${sale.id}`)).totals.due), 1050);
	const po = await co('POST', 'purchase-orders', { supplier: { name: 'Gulf Paper Trading LLC' }, issue_date: day(-3), currency: 'AED', lines: [{ description: 'Paper', quantity: '100', unit_code: 'C62', unit_price: '10', tax_category: 'S' }] });
	await go(p, co.at(`/purchase-orders/${po.id}`));
	await press(p, 'Mark as sent', 'main');
	await press(p, 'Create purchase', 'main');
	await fill(p, { '#po-bill-date': day(-1), '#po-bill-number': 'GP-40' });
	await dialog.locator('input.qty, input[inputmode=decimal]').first().fill('40');
	await submit(p);
	await agree(p);
	await go(p, co.at(`/purchase-orders/${po.id}`));
	await press(p, 'Close order', 'main');
	await agree(p);
	const closed = await co('GET', `purchase-orders/${po.id}`);
	assert.deepEqual([closed.status, Number(closed.lines[0].billed), closed.can_receive], ['billed', 40, false]);
	await fits(p);
});

test('an employee entered by mistake goes; a quote is written again', async () => {
	const wrong = await co('POST', 'employees', { name: 'Wrong Person', nationality: 'IN', person_id: '10000077', joining_date: day(-1), routing_code: '302620101', iban: 'AE070331234567890123456', basic: '1000', housing: '0', transport: '0', other_allowances: '0' });
	await go(p, co.at('/payroll?tab=employees'));
	await tab('Employees');
	await row('Wrong Person');
	await dialog.locator('button.danger').filter({ hasText: 'Delete' }).click();
	await agree(p);
	assert.equal((await co('GET', 'employees')).some((e) => e.id === wrong.id), false);
	const quote = await co('POST', 'quotes', { customer_id: who.gulf.id, issue_date: day(), valid_until: day(20), currency: 'AED', transaction_flags: '00000000', lines: [line('Lighting plan', '900')] });
	await go(p, co.at(`/quotes/${quote.id}`));
	await press(p, /^Edit$/, 'main');
	await p.waitForURL(/\/edit$/);
	await settle(p);
	await fill(p, { '#l0-price': '950' });
	await submit(p, p.locator('main form').last());
	await sees(p, '997.50', 'main');
});

test('records keep their own files, versions and fields', async () => {
	await co('PUT', 'custom-fields', { fields: [{ key: 'po_ref', record: 'sales', label: 'Site number', type: 'text' }] });
	const quote = await co('POST', 'quotes', { customer_id: who.gulf.id, issue_date: day(), valid_until: day(20), currency: 'AED', transaction_flags: '00000000', lines: [line('Signs', '300')] });
	await go(p, co.at(`/quotes/${quote.id}`));
	await press(p, 'Edit details', 'main');
	await main.locator('input[id^="cfv-"]').fill('S-12');
	await press(p, /^Save$/, 'main');
	await sees(p, 'S-12', 'main');
	assert.equal((await co('GET', `quotes/${quote.id}`)).custom_fields.po_ref, 'S-12');
	await press(p, 'Mark as sent', 'main');
	await main.locator('button').filter({ hasText: /^\s*(Accept|Mark as accepted|Accepted)/ }).first().click();
	await settle(p);
	await press(p, 'Convert to invoice', 'main');
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}/);
	assert.equal((await co('GET', `quotes/${quote.id}`)).status, 'converted');
	const sale = await invoice(co, who.gulf, [line('Survey', '500')]);
	await go(p, co.at(`/invoices/${sale.id}`));
	const files = main.locator('section.linked');
	await files.locator('input[type=file]').setInputFiles([{ ...file, name: 'site-plan.pdf' }]);
	await settle(p, 300);
	await files.locator('button.name').filter({ hasText: 'site-plan.pdf' }).click();
	await settle(p, 300);
	// A purchase whose document was replaced keeps both, each with its fingerprint.
	await bill(co, 'Kept Papers', 60, { date: day(-3) });
	for (const n of [1, 2]) {
		await go(p, co.at('/expenses'));
		await row('Kept Papers');
		await dialog.locator('form .btn.sm input[type=file]').last().setInputFiles({ ...file, buffer: Buffer.concat([PDF, Buffer.from(`\n%${n}`)]) });
		await settle(p);
		await submit(p, dialog.locator('form').first());
		await agree(p);
	}
	await go(p, co.at('/expenses'));
	await row('Kept Papers');
	await press(p, 'Versions of the file', dialog);
	assert.equal(await dialog.locator('.versions li').count(), 2);
	await dialog.locator('.versions li button').last().click();
	await settle(p);
	await dismiss(p);
});

test('an approved research project earns its credit in the Corporate Tax return', async () => {
	await go(p, co.at('/projects'));
	await press(p, 'New project', 'main');
	await fill(p, { '#pj-name': 'Heat-proof paint' });
	await dialog.locator('label').filter({ hasText: 'Pre-approved by the Emirates' }).locator('input[type=checkbox]').check();
	await submit(p);
	await sees(p, 'Required');
	await fill(p, { '#pj-billing': 'non_billable', '#pj-rd-ref': 'RDTIC-2026-01', '#pj-rd-date': `${year()}-01-02` });
	await submit(p);
	const project = (await co('GET', 'projects')).find?.((x) => x.name === 'Heat-proof paint') ?? (await co('GET', 'projects')).projects.find((x) => x.name === 'Heat-proof paint');
	await bill(co, 'Test laboratory', 30000, { date: day(-2), project_id: project.id, category: 'professional_fees' });
	await go(p, co.at(`/tax/ct/${year()}-01-01`));
	await sees(p, 'RDTIC-2026-01', 'main');
	if (await main.locator('button').filter({ hasText: 'Use the figures from the accounts' }).count()) await press(p, 'Use the figures from the accounts', 'main');
	await fill(p, { '#rd-staff': '4', '#rd-0-staff_costs': '400000', '#rd-0-consumables': '200000', '#rd-0-cost_contribution': '1000' });
	await settle(p);
	await fill(p, { '#rd-0-ref': 'CCA-1', '#rd-0-shared': '1' });
	await press(p, /^Save/, 'main');
	const { rd } = (await co('GET', `filings/ct/${year()}-01-01`)).ct;
	assert.ok(Number(rd.credit) > 0, JSON.stringify(rd));
});

test('what an app writes with a token is reviewed; a customer entered twice is removed; a member leaves', async () => {
	await co('PUT', 'ai/enabled', { enabled: true, consent: true });
	const { token } = await co('POST', 'tokens', { name: 'Books Bot', scope: 'full', expires_days: 30 });
	const made = await p.evaluate(async ([url, token, body]) => {
		const r = await fetch(url, { method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' }, body: JSON.stringify(body) });
		return { status: r.status, json: await r.json() };
	}, [`/api/companies/${co.id}/invoices`, token, { kind: 'invoice', due_date: day(20), ...doc(who.gulf, [line('Shelves', '400')]) }]);
	assert.ok(made.status < 300, JSON.stringify(made));
	await go(p, co.at('/review'));
	await main.locator('button.item').first().click();
	await sees(p, 'Open the record', 'aside');
	await p.locator('aside textarea').fill('The price is agreed');
	await press(p, 'Mark reviewed', 'aside');
	assert.equal((await co('GET', 'review?open=true')).some((x) => x.record_id === made.json.id), false);
	const twice = await co('POST', 'customers', { kind: 'individual', name: 'Oasis Retail (copy)', address: { street: 'Al Wasl Road', city: 'Dubai', emirate: 'DXB', country: 'AE' } });
	await go(p, co.at(`/customers/${twice.id}`));
	await press(p, 'Edit customer', 'main');
	await dialog.locator('button.danger').filter({ hasText: 'Delete' }).click();
	await agree(p);
	await p.waitForURL(/\/customers$/);
	assert.equal((await co('GET', 'customers')).some((c) => c.id === twice.id), false);
	const q = await join(p, co, 'Tariq Viewer', 'viewer');
	// They leave the company: the door closes at once.
	await go(p, co.at('/team'));
	await main.locator('li, tr, .member').filter({ hasText: 'Tariq Viewer' }).locator('button').filter({ hasText: 'Revoke access' }).first().click();
	await agree(p);
	await go(q, co.at('/invoices'));
	await fits(q);
	assert.equal((await co('GET', 'members')).members.some((m) => m.name === 'Tariq Viewer'), false);
});

everyShape(p, 'Upkeep', () => ['', '/claims', '/people', '/files', '/expenses'].map((x) => co.at(x)));
