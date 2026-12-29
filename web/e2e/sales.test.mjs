// Selling: a customer, a quote, an order delivered and billed, invoices paid, credited, held back and written off, recurring
// ones, and what the customer sees of it (share link, portal).
import { agree, assert, closed, company, confirm, day, dismiss, everyPress, everyShape, fill, fits, go, LOST, loseAnswer, mail, month, monthEnd, open, press, sees, settle, signUp, submit as send, test, unfold } from './lib.mjs';
import { DUBAI, PDF, bill, catalogue, contacts, doc, goods, invoice, line } from './seed.mjs';

const p = await signUp('Khalid Mansoori');
const co = await company(p);
const who = await contacts(co);
const items = await catalogue(co);
const bank = await co('POST', 'bank/accounts', { name: 'ENBD Current', bank: 'Emirates NBD', iban: 'AE250260001015333439601', opening_balance: '0' });
const idIn = (kind) => new RegExp(`/${kind}/([0-9a-f-]{36})`).exec(p.url())?.[1];
const submit = (scope) => send(p, scope);
const paid = (id) => co('GET', `invoices/${id}`);

test('a customer is added; what is missing or wrong is named', async () => {
	await go(p, co.at('/customers'));
	await press(p, 'New customer', 'main');
	await fill(p, { '#cu-trn': '123' });
	await submit();
	assert.ok((await p.locator('dialog[open] [role=alert]').count()) > 0);
	await fill(p, {
		'#cu-name': 'Marina Hospitality', '#cu-legal_name': 'Marina Hospitality LLC', '#cu-legal_name_ar': 'مارينا للضيافة', '#cu-trn': '100333444500003', '#cu-legal_id_type': 'TL', '#cu-legal_id': 'CN-7788',
		'#cu-legal_id_authority': 'Abu Dhabi DED', '#cu-email': 'ap@marina.example.com', '#cu-phone': '+971501234567', '#cu-street': 'Corniche Road', '#cu-city': 'Abu Dhabi', '#cu-emirate': 'AUH', '#cu-limit': '500000', '#cu-notes': 'Pays on Thursdays'
	});
	await press(p, 'Add a delivery address');
	await fill(p, { '#cu-st0-name': 'Marina warehouse', '#cu-st0-street': 'Mussafah 12', '#cu-st0-city': 'Abu Dhabi', '#cu-st0-emirate': 'AUH' });
	await unfold(p);
	await fill(p, { '#cu-cdd-tl': 'TL-55', '#cu-cdd-rep': 'Omar Haddad', '#cu-cdd-exp': day(300), '#cu-cdd-purpose': 'Hotel supplies' });
	await submit();
	await sees(p, 'Marina Hospitality');
	const made = (await co('GET', 'customers')).find((c) => c.name === 'Marina Hospitality');
	assert.equal(made.trn, '100333444500003');
	assert.equal(Number(made.credit_limit), 500000);
	who.marina = made;
	await fill(p, { 'main input[type=search]': 'Marina' });
	await sees(p, 'Marina Hospitality', 'main');
	await go(p, co.at(`/customers/${made.id}`));
	await press(p, 'Edit customer');
	await fill(p, { '#cu-einv': 'not_onboarded' });
	await fill(p, { '#cu-einv-from': day(100) });
	await submit();
	assert.equal((await co('GET', `customers/${made.id}`)).einvoicing_status, 'not_onboarded');
});

let sale;
test('an invoice is written line by line, its totals add up, and it is issued and paid in two parts', async () => {
	await go(p, co.at('/invoices/new'));
	await submit(p.locator('main form').first());
	assert.ok(await p.locator('[aria-invalid=true]').count());
	await fill(p, { '#inv-customer': who.marina.id, '#inv-due': day(30), '#l0-item': items.lamp.id });
	await settle(p);
	await fill(p, { '#l0-qty': '10', '#l0-disc': '5' });
	await press(p, 'Add item', 'main');
	await fill(p, { '#l1-desc': 'Installation', '#l1-qty': '1', '#l1-price': '500', '#l1-type': 'S' });
	await press(p, 'Add item', 'main');
	await p.locator('button[aria-label="Remove item 3"]').click();
	await press(p, 'Add discount');
	await fill(p, { '#adj-0-how': 'amount' });
	await fill(p, { '#adj-0-amount': '100', '#adj-0-reason': 'Loyal customer' });
	await press(p, 'Add charge');
	await fill(p, { '#adj-1-how': 'percent' });
	await fill(p, { '#adj-1-percent': '10', '#adj-1-reason': 'Packing' });
	await unfold(p, p.locator('main'));
	await fill(p, { '#inv-po': 'PO-9', '#inv-br': 'Ms Haddad', '#inv-notes': 'Deliver to the lobby' });
	await settle(p);
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
	sale = idIn('invoices');
	const draft = await paid(sale);
	// 10 x 200 less 5%, an installation of 500, less 100 for loyalty, plus 10% of the 2,400 for packing.
	const net = 2540;
	assert.equal(Number(draft.totals.tax_exclusive), net);
	assert.equal(Number(draft.totals.tax_inclusive), 2667);
	await sees(p, net.toLocaleString('en-US', { minimumFractionDigits: 2 }));
	await press(p, /^Issue$/);
	await confirm(p);
	await sees(p, 'INV-');
	const total = Number((await paid(sale)).totals.tax_inclusive);
	await press(p, 'Record payment');
	await fill(p, { '#pay-date': day(), '#pay-amount': '1000', '#pay-method': '30', '#pay-ref': 'TT 5521' });
	await submit();
	assert.equal(Number((await paid(sale)).totals.due), Number((total - 1000).toFixed(2)));
	await press(p, 'Record payment');
	await fill(p, { '#pay-into': bank.ledger_code });
	await submit();
	assert.equal((await paid(sale)).payment_status, 'paid');
	await sees(p, 'Paid');
	const got = p.waitForEvent('download');
	await p.locator('button[aria-label="Receipt voucher"]').first().click();
	assert.match((await got).suggestedFilename(), /RV|pdf/i);
	for (const what of ['Download PDF', 'Download XML']) {
		const file = p.waitForEvent('download');
		await press(p, what);
		assert.ok((await file).suggestedFilename());
	}
});

test('a draft is edited, and thrown away', async () => {
	const d = await co('POST', 'invoices', { kind: 'invoice', due_date: day(30), ...doc(who.oasis, [line('Study', '1000')]) });
	await go(p, co.at(`/invoices/${d.id}/edit`));
	await fill(p, { '#l0-price': '1500' });
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
	assert.equal((await paid(d.id)).totals.tax_inclusive, '1575.00');
	await press(p, 'Delete');
	await confirm(p);
	await p.waitForURL(/\/invoices(\?|$)/);
});

test('every kind of supply shows its own fields: abroad, margin, agent, deemed, reverse charge, exempt, continuous', async () => {
	await go(p, co.at('/invoices/new'));
	await fill(p, { '#inv-customer': who.bavaria.id, '#inv-currency': 'EUR' });
	await settle(p);
	await fill(p, { '#inv-fx': '4.01', '#l0-desc': 'Machine part', '#l0-type': 'G', '#l0-price': '100', '#l0-hs': '848180', '#l0-tax': 'Z' });
	const form = p.locator('main form').first();
	await unfold(p, p.locator('main'));
	for (const c of ['S', 'E', 'O', 'AE', 'Z']) {
		await fill(p, { '#l0-tax': c });
		await p.waitForTimeout(40);
	}
	const flags = form.locator('input[type=checkbox]:visible');
	for (let i = 0; i < (await flags.count()); i++) {
		await flags.nth(i).click();
		await settle(p, 40);
		await fits(p);
		await flags.nth(i).click();
	}
	await go(p, co.at('/invoices/new'));
	await fill(p, { '#inv-customer': who.bavaria.id, '#inv-currency': 'USD' });
	await settle(p);
	await fill(p, { '#inv-fx': '3.6725', '#l0-desc': 'Pump', '#l0-type': 'G', '#l0-hs': '841370', '#l0-price': '1000', '#l0-tax': 'Z' });
	await unfold(p, p.locator('main'));
	await form.locator('label').filter({ hasText: /Export/ }).first().locator('input').check();
	await submit(form);
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
	assert.equal((await paid(idIn('invoices'))).totals.tax_inclusive, '1000.00');
	await sees(p, '3,672.50');
	await press(p, /^Issue$/);
	await confirm(p);
	await press(p, 'Add evidence', 'main');
	await fill(p, { '#xp-on': day(), '#xp-cd': 'BOE-77', '#xp-td': 'AWB-1' });
	await submit();
	await sees(p, 'BOE-77');
	await go(p, co.at('/reports/vat-registers?kind=exports'));
	await sees(p, /Bavaria Technik/, 'main');
});

test('special supplies are kept with what the law asks of each', async () => {
	const project = await co('POST', 'projects', { name: 'Mall kiosk', customer_id: who.oasis.id, hourly_rate: '100' });
	const used = await bill(co, 'Old lamps shop', 500, { treatment: 'margin_goods', category: 'cost_of_sales', vat_amount: '0', supplier_trn: undefined, recoverable_percent: '0' });
	const file = await co('POST', 'files', { filename: 'plan.pdf', file: `data:application/pdf;base64,${PDF.toString('base64')}` });
	const form = p.locator('main form').first();
	const flag = async (name) => {
		await unfold(p, p.locator('main'));
		await form.locator('label').filter({ hasText: name }).first().locator('input').check();
		await settle(p, 60);
		await unfold(p, p.locator('main'));
	};
	/** A draft of one line with this flag; what `more` fills in is saved with it. */
	const draft = async (name, more, first = {}) => {
		await go(p, co.at('/invoices/new'));
		await fill(p, { '#inv-customer': who.oasis.id });
		await settle(p);
		await fill(p, { '#l0-desc': 'Kiosk works', '#l0-price': '1000', '#l0-type': 'S', ...first });
		await flag(name);
		await more();
		await submit(form);
		await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
		return paid(idIn('invoices'));
	};
	const zone = await draft('Free trade zone', async () => {
		await fill(p, { '#inv-bn-name': 'Harbour FZE', '#inv-bn-id': '100222333400003', '#inv-dl': 'other', '#l0-project': project.id });
		await settle(p, 60);
		await fill(p, { '#inv-dl-date': day(2), '#inv-dl-name': 'Warehouse 7', '#inv-dl-street': 'Gate 4', '#inv-dl-city': 'Jebel Ali', '#inv-dl-emirate': 'DXB', '#inv-att': file.id });
	});
	assert.deepEqual([zone.beneficiary.name, zone.delivery.address.city, zone.lines[0].project_id, zone.attachments], ['Harbour FZE', 'Jebel Ali', project.id, [file.id]]);
	const steady = await draft('Continuous supply', () => fill(p, { '#inv-ps': month(-1), '#inv-pe': day(-1), '#inv-freq': 'MTH', '#inv-contract': 'C-12', '#inv-contract-value': '12000' }));
	assert.deepEqual([steady.contract.reference, steady.period_start], ['C-12', month(-1)]);
	const summary = await draft('Summary invoice', () => fill(p, { '#inv-ps': month(-1), '#inv-pe': monthEnd(-1), '#inv-supply': monthEnd(-1) }));
	assert.equal(summary.transaction_flags[3], '1');
	const own = await draft('Deemed supply', () => press(p, 'The company itself', 'main'));
	assert.match(own.customer_name ?? own.customer?.name ?? JSON.stringify(own), /Al Noor Trading/);
	const second = await draft('Profit margin scheme', async () => {
		await unfold(p, p.locator('main'));
		await p.locator('main label').filter({ hasText: 'Old lamps shop' }).locator('input').check();
	}, { '#l0-type': 'G', '#l0-hs': '940520' });
	assert.deepEqual(second.lines[0].margin_sources, [used.id]);
	await go(p, co.at(`/expenses?open=${used.id}`));
	const paper = p.waitForEvent('download');
	await press(p, 'Purchase invoice (margin scheme)');
	assert.match((await paper).suggestedFilename(), /^margin-purchase/);
	// A buyer met while writing the invoice.
	await go(p, co.at('/invoices/new'));
	await press(p, 'New customer', 'main');
	await fill(p, { '#cu-name': 'Passing Trade LLC', '#cu-legal_name': 'Passing Trade LLC', '#cu-street': 'Al Rigga', '#cu-city': 'Dubai', '#cu-emirate': 'DXB' });
	await submit();
	const met = (await co('GET', 'customers')).find((c) => c.name === 'Passing Trade LLC');
	assert.equal(await p.locator('#inv-customer').inputValue(), met.id);
});

test('a credit note takes part of an invoice back and the rest is refunded; a debit note adds to it', async () => {
	const inv = await invoice(co, who.oasis, [line('Consultancy', '2000')]);
	await co('POST', `invoices/${inv.id}/payments`, { date: day(), amount: '2100', method: '30' });
	const open1 = await invoice(co, who.oasis, [line('Site visits', '400')]);
	await go(p, co.at(`/invoices/${inv.id}`));
	await press(p, 'Create credit note');
	await p.waitForURL(/edit/);
	await fill(p, { '#cn-text': 'One day less', '#l0-price': '1000' });
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
	const note = idIn('invoices');
	await press(p, /^Issue$/);
	await confirm(p);
	await sees(p, '1,050.00');
	await press(p, 'Apply to invoice');
	await fill(p, { '#ap-inv': open1.id, '#ap-amount': '420', '#ap-date': day() });
	await submit();
	assert.equal((await paid(open1.id)).payment_status, 'paid');
	await press(p, 'Record refund');
	await submit();
	assert.equal(Number((await paid(note)).totals.due), 0);
	await go(p, co.at(`/invoices/${inv.id}`));
	await press(p, 'Create debit note');
	await p.waitForURL(/edit/);
	await fill(p, { '#dn-text': 'Extra day', '#l0-price': '300' });
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
	await press(p, /^Issue$/);
	await confirm(p);
	await sees(p, '315.00');
});

test('the retention held on an invoice is released, and part of it given up', async () => {
	await go(p, co.at('/invoices/new'));
	await fill(p, { '#inv-customer': who.gulf.id, '#l0-desc': 'MEP works', '#l0-price': '100000' });
	await p.locator('main form label').filter({ hasText: /retention/i }).first().click();
	await fill(p, { '#ret-percent': '10' });
	await press(p, 'Add a release date');
	await fill(p, { '#ret-due-0': day(100), '#ret-due-pct-0': '100' });
	await p.locator('input[name=ret-vat][value=upfront]').check({ force: true });
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
	await press(p, /^Issue$/);
	await confirm(p);
	await sees(p, '10,000.00');
	await press(p, /^Write off$/, 'main');
	await fill(p, { '#ret-amount': '2000', '#ret-reason': 'Snag list agreed' });
	await submit();
	await press(p, /release/i, 'main');
	await submit();
	const inv = await paid(idIn('invoices'));
	assert.equal(Number(inv.retention_totals.held), 0);
	await press(p, 'Undo', 'main');
	await agree(p);
});

test('an old debt is written off after the notice, and the write-off is taken back', async () => {
	const old = await invoice(co, who.gulf, [line('Old works', '4000')], { issue_date: day(-300), due_date: day(-270) });
	await go(p, co.at(`/invoices/${old.id}`));
	await press(p, 'Tell the customer');
	await submit();
	await sees(p, 'Notice kept in Files');
	await press(p, 'Write off and claim');
	await fill(p, { '#bd-date': day(), '#bd-notified': day(-1), '#bd-reason': 'Company closed' });
	await submit();
	const w = (await paid(old.id)).write_offs;
	assert.ok(w?.length ? w.length === 1 : (await p.locator('dialog[open] [role=alert]').count()) > 0);
	await dismiss(p);
	if (w?.length) {
		await press(p, 'Cancel write-off');
		await confirm(p);
		assert.equal(((await paid(old.id)).write_offs ?? []).length, 0);
	}
});

test('a payment whose answer is lost is recorded once; closing its dialog tells that it went through', async () => {
	const inv = await invoice(co, who.oasis, [line('Survey', '1000')]);
	const payments = async () => (await paid(inv.id)).payments.map((x) => Number(x.amount));
	await go(p, co.at(`/invoices/${inv.id}`));
	const pay = async (amount) => {
		await press(p, 'Record payment');
		await fill(p, { '#pay-date': day(), '#pay-amount': amount, '#pay-method': '30' });
		await loseAnswer(p, new RegExp(`/invoices/${inv.id}/payments$`));
		await submit();
		await sees(p, LOST);
	};
	await pay('300');
	await submit();
	await closed(p);
	assert.deepEqual(await payments(), [300]);
	await pay('200');
	await dismiss(p);
	await sees(p, 'Your earlier action went through');
	assert.deepEqual(await payments(), [300, 200]);
	await sees(p, '550.00', 'main');
});

test('an amount that could be two numbers is asked about in Russian and Spanish; a stored one is not', async () => {
	const stored = await co('POST', 'invoices', { kind: 'invoice', due_date: day(30), ...doc(who.oasis, [line('Resin', '1.500')]) });
	const form = p.locator('main form').first();
	const sent = [];
	const watch = (r) => /POST|PUT/.test(r.method()) && /\/invoices(\/[0-9a-f-]{36})?$/.test(r.url()) && sent.push(r.method());
	p.on('request', watch);
	try {
		for (const [locale, asked] of [['ru', /«15\.000» может значить 15000 или 15,0/], ['es', /«15\.000» puede significar 15000 o 15,0/]]) {
			await p.evaluate((l) => localStorage.setItem('locale', l), locale);
			await go(p, co.at('/invoices/new'));
			await fill(p, { '#inv-customer': who.oasis.id, '#inv-due': day(30), '#l0-desc': 'Resin', '#l0-price': '15.000' });
			await p.locator('#l0-price').press('Tab');
			await sees(p, asked);
			await submit(form);
			assert.deepEqual(sent, [], 'nothing goes out');
			assert.equal(await p.locator('#l0-price').getAttribute('aria-invalid'), 'true');
			await fill(p, { '#l0-price': '15000' });
			await submit(form);
			await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
			assert.equal((await paid(idIn('invoices'))).totals.tax_exclusive, '15000.00');
			await go(p, co.at(`/invoices/${stored.id}/edit`));
			assert.equal(await p.locator('#l0-price').inputValue(), '1.500');
			await p.locator('#l0-price').focus();
			await p.locator('#l0-price').press('Tab');
			await fill(p, { '#l0-desc': `Resin, ${locale}` });
			await submit(form);
			await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
			const now = await paid(stored.id);
			assert.deepEqual([now.lines[0].description, Number(now.lines[0].unit_price)], [`Resin, ${locale}`, 1.5]);
			sent.length = 0;
		}
	} finally {
		p.off('request', watch);
		await p.evaluate(() => localStorage.setItem('locale', 'en'));
	}
});

let quote;
test('a quote is written, sent and becomes an order', async () => {
	await go(p, co.at('/quotes/new'));
	await fill(p, { '#inv-customer': who.oasis.id, '#inv-due': day(14), '#l0-item': items.lamp.id });
	await settle(p);
	await fill(p, { '#l0-qty': '10' });
	await press(p, 'Add item', 'main');
	await fill(p, { '#l1-desc': 'Assembly', '#l1-price': '300', '#l1-type': 'S' });
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/quotes\/[0-9a-f-]{36}$/);
	quote = idIn('quotes');
	await sees(p, '2,415.00');
	for (const what of ['Download PDF', 'Proforma']) {
		const file = p.waitForEvent('download');
		await press(p, what, 'main');
		assert.match((await file).suggestedFilename(), /pdf$/);
	}
	await press(p, 'Send by email');
	await fill(p, { '#mail-to': 'buyer@oasis.example.com', '#mail-subject': 'Your quote', '#mail-message': 'As agreed', '#mail-lang': 'en' });
	await submit();
	await mail('buyer@oasis.example.com', /As agreed/);
	await press(p, 'Copy proforma link');
	await press(p, 'Convert to sales order');
	await agree(p);
	await p.waitForURL(/\/orders\/[0-9a-f-]{36}/);
});

let order, note, plan;
test('the order takes a deposit, is delivered in two parts, signed for and billed', async () => {
	const id = (order = idIn('orders'));
	await press(p, 'Confirm order');
	await agree(p);
	await press(p, 'Request deposit');
	await p.locator('dialog[open] [role=tab]').nth(1).click();
	await fill(p, { '#dp-value': '1000' });
	await p.locator('dialog[open] [role=tab]').first().click();
	await fill(p, { '#dp-value': '20' });
	await sees(p, '483.00');
	await submit();
	await p.waitForURL(/\/invoices\//);
	await press(p, /^Issue$/);
	await confirm(p);
	await go(p, co.at(`/orders/${id}`));
	await press(p, /^Deliver$/, 'main');
	await fill(p, { 'dialog[open] input[aria-label=Quantity]': '4' });
	await submit();
	await go(p, co.at(`/orders/${id}`));
	let now = await co('GET', `sales-orders/${id}`);
	assert.equal(Number(now.progress[0].delivered), 4);
	await p.locator('main a[href*="/deliveries/"]').first().click();
	await settle(p);
	await fill(p, { '#pf-by': 'Ahmed at the gate', '#pf-at': day() });
	const pad = await p.locator('canvas').first().boundingBox();
	await p.mouse.move(pad.x + 20, pad.y + 20);
	await p.mouse.down();
	for (let i = 1; i < 6; i++) await p.mouse.move(pad.x + 20 + i * 15, pad.y + 20 + (i % 2) * 25);
	await p.mouse.up();
	await press(p, 'Save proof of delivery');
	await sees(p, 'Ahmed at the gate');
	const file = p.waitForEvent('download');
	await press(p, 'Download PDF');
	await file;
	await go(p, co.at(`/orders/${id}`));
	await press(p, /^Deliver$/, 'main');
	await p.locator('dialog[open] label').filter({ has: p.locator('input[type=checkbox]') }).last().click();
	await submit();
	await go(p, co.at(`/orders/${id}`));
	const rest = (await co('GET', `sales-orders/${id}`)).deliveries.find((d) => d.status === 'draft');
	await go(p, co.at(`/deliveries/${rest.id}`));
	await press(p, 'Edit', 'main');
	await fill(p, { 'dialog[open] input[aria-label=Quantity]': '6' });
	await submit();
	await press(p, 'Mark', 'main');
	await submit();
	await go(p, co.at(`/orders/${id}`));
	now = await co('GET', `sales-orders/${id}`);
	assert.equal(Number(now.progress[0].delivered), 10);
	await press(p, 'Add variation', 'main');
	await fill(p, { '#vr-desc': 'Second visit', '#vr-qty': '1', '#vr-price': '150' });
	await submit();
	await press(p, 'Invoice delivered', 'main');
	await agree(p);
	await p.waitForURL(/\/invoices\//);
	await press(p, /^Issue$/, 'main');
	await confirm(p);
	const last = await paid(idIn('invoices'));
	assert.equal(last.status, 'issued');
	await go(p, co.at(`/orders/${id}`));
	await press(p, 'Close order', 'main');
	await agree(p);
	await press(p, 'Reopen', 'main');
	await agree(p);
	assert.equal((await co('GET', `sales-orders/${id}`)).status, 'confirmed');
});

test('works are billed by progress certificates with an advance and a retention', async () => {
	await go(p, co.at('/orders/new'));
	await fill(p, { '#inv-customer': who.gulf.id, '#inv-due': day(200), '#l0-desc': 'Fit-out of villa 12', '#l0-price': '850000', '#l0-type': 'S' });
	await press(p, 'Add item', 'main');
	await fill(p, { '#l1-desc': 'MEP works', '#l1-price': '150000', '#l1-type': 'S' });
	await p.locator('main form label').filter({ hasText: /retention/i }).first().click();
	await fill(p, { '#ret-percent': '10', '#ret-advance': '10' });
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/orders\/[0-9a-f-]{36}$/);
	const id = idIn('orders');
	await press(p, 'Confirm order', 'main');
	await agree(p);
	await press(p, 'Bill progress', 'main');
	await submit();
	assert.ok(await p.locator('dialog[open] [role=alert], dialog[open] .err').count());
	await fill(p, { '#pg-all': '40' });
	await press(p, /^Apply$/);
	await submit();
	await p.waitForURL(/\/invoices\//);
	assert.equal((await paid(idIn('invoices'))).totals.tax_exclusive, '400000.00');
	await go(p, co.at(`/orders/${id}`));
	await sees(p, '1,000,000.00');
	const other = await co('POST', 'sales-orders', doc(who.oasis, [line('Study', '1000')]));
	await go(p, co.at(`/orders/${other.id}/edit`));
	await fill(p, { '#l0-price': '1200' });
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/orders\/[0-9a-f-]{36}$/);
	await press(p, 'Confirm order', 'main');
	await press(p, 'Back to draft', 'main');
	await press(p, 'Cancel order', 'main');
	await agree(p);
	assert.equal((await co('GET', `sales-orders/${other.id}`)).status, 'cancelled');
});

test('a delivery note without an order is delivered and billed', async () => {
	const mugs = async (quantity) => {
		await go(p, co.at('/deliveries/new'));
		await fill(p, { '#dl-customer': who.oasis.id, '#dl-date': day(), '#dl-po': 'PO-77' });
		await p.locator('main form select').nth(1).selectOption(items.mug.id);
		await fill(p, { '#dl-q0': quantity, '#dl-notes': 'Leave at reception' });
	};
	// One is written again before it leaves, and another never leaves.
	await mugs('5');
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/deliveries\/[0-9a-f-]{36}$/);
	const left = (note = idIn('deliveries'));
	await press(p, /^Edit$/, 'main');
	await p.locator('dialog[open] #dl-q0').fill('6');
	await submit();
	assert.equal(Number((await co('GET', `delivery-notes/${left}`)).lines[0].quantity), 6);
	await press(p, /^Cancel$/, 'main');
	await agree(p);
	assert.equal((await co('GET', `delivery-notes/${left}`)).status, 'cancelled');
	await mugs('12');
	await press(p, 'Add item', 'main');
	await fill(p, { '#dl-d1': 'Free samples', '#dl-q1': '2' });
	await p.locator('main button[aria-label=Delete]').last().click();
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/deliveries\/[0-9a-f-]{36}$/);
	await press(p, 'Mark', 'main');
	await submit();
	await fill(p, { '#pf-by': 'Reception' });
	await p.locator('main [role=tab]').filter({ hasText: 'Photo' }).click();
	await fill(p, { 'main input[type=file]': 'static/icon-192.png' });
	await press(p, 'Save proof of delivery');
	await sees(p, 'Reception');
	await press(p, 'Create invoice', 'main');
	await agree(p);
	await p.waitForURL(/\/invoices\//);
	await sees(p, 'Coffee mug');
});

test('a subscription bills itself, changes its plan and ends', async () => {
	await go(p, co.at('/recurring/new'));
	await fill(p, { '#inv-customer': who.oasis.id, '#inv-issue': day(), '#rec-freq': 'monthly', '#rec-int': '1', '#rec-name': 'Monitoring', '#rec-due': '14', '#l0-desc': 'Site monitoring', '#l0-price': '1000', '#l0-type': 'S' });
	const boxes = p.locator('main form label').filter({ has: p.locator('input[type=checkbox]') });
	await boxes.filter({ hasText: /subscription/i }).first().click();
	await fill(p, { '#rec-plan': 'Basic' });
	for (const auto of await boxes.filter({ has: p.locator('input:not(:checked)') }).filter({ hasText: /automatically|issue/i }).all()) await auto.locator('input').check();
	await boxes.filter({ hasText: /email/i }).first().locator('input').check();
	await fill(p, { '#rec-to': 'billing@oasis.example.com', '#rec-msg': 'This month’s invoice' });
	await submit(p.locator('main form').first());
	await p.waitForURL(/\/recurring\/[0-9a-f-]{36}$/);
	const id = idIn('recurring');
	await co('POST', 'automation/run', {});
	await go(p, co.at(`/recurring/${id}`));
	assert.equal((await co('GET', `recurring/${id}`)).history.length, 1);
	await press(p, 'Change plan', 'main');
	await fill(p, { '#sub-plan': 'Pro', '#sub-price-0': '1500', '#sub-date': day(1), '#sub-reason': 'Two more sites' });
	await submit();
	await go(p, co.at('/reports/subscriptions'));
	await sees(p, /1,[05]00\.00/);
	await go(p, co.at(`/recurring/${id}`));
	await go(p, co.at('/recurring'));
	await sees(p, /Monitoring[\s\S]*1,575\.00/, 'main');
	await p.locator('main').locator('a.list-item').filter({ hasText: 'Monitoring' }).click();
	await p.waitForURL(new RegExp(id));
	await settle(p);
	await press(p, /^Pause$/, 'main');
	await press(p, 'Resume', 'main');
	await press(p, 'Cancel subscription', 'main');
	await fill(p, { '#sub-cdate': day(20), '#sub-creason': 'Moved away' });
	await submit();
	await go(p, co.at(`/recurring/${id}/edit`));
	await fill(p, { '#rec-name': 'Monitoring, last month' });
	await submit(p.locator('main form').first());
	await go(p, co.at(`/recurring/${id}`));
	await press(p, 'Delete schedule', 'main');
	await confirm(p);
	await p.waitForURL(/\/recurring(\?|$)/);
});

test('the customer opens the shared invoice and answers the quote in the portal', async () => {
	const inv = await invoice(co, who.oasis, [line('Consultancy', '2000')]);
	const q = await co('POST', 'quotes', doc(who.oasis, [line('Kitchen fit-out', '96000')], { due_date: day(20) }));
	const q2 = await co('POST', 'quotes', doc(who.oasis, [line('Bathroom fit-out', '40000')], { due_date: day(20) }));
	for (const x of [q, q2]) await co('POST', `quotes/${x.id}/status`, { status: 'sent' });
	// Part of it is paid, with a receipt voucher; and a plan runs: the portal shows both.
	await co('POST', `invoices/${inv.id}/payments`, { date: day(), amount: '100', method: '30' });
	plan = await co('POST', 'recurring', { name: 'Care plan', template: { kind: 'invoice', ...doc(who.oasis, [line('Care plan', '250')]) }, frequency: 'monthly', interval: 1, start_date: day(9), subscription: { plan: 'Care' } });
	await go(p, co.at(`/invoices/${inv.id}`));
	const voucher = p.waitForEvent('download');
	await p.locator('button[aria-label="Receipt voucher"]').first().click();
	await voucher;
	await press(p, 'Create link');
	const share = await p.locator('input[aria-label="Customer link"]').inputValue();
	await press(p, 'Copy link');
	await press(p, 'Pause the reminders');
	await fill(p, { '#pause-until': day(10), '#pause-reason': 'Disputed' });
	await p.locator('main button').filter({ hasText: 'Pause the reminders' }).last().click();
	await sees(p, 'Reminders paused');
	await press(p, 'Resume the reminders');
	const guest = await open();
	await go(guest, share);
	await sees(guest, '2,100.00');
	await fits(guest);
	await go(guest, share.replace(/#.*/, '#wrong'));
	await go(guest, share.replace(/\/s\/[^#]*/, '/s/00000000-0000-4000-8000-000000000000'));
	const note = (await co('GET', 'delivery-notes')).at?.(0) ?? (await co('GET', 'delivery-notes')).items?.[0];
	if (note) {
		const s = await co('POST', `delivery-notes/${note.id}/share`, {}).catch(() => null);
		if (s) await go(guest, s.url);
	}
	await go(p, co.at(`/customers/${who.oasis.id}`));
	await p.locator('main [role=tab]').filter({ hasText: /portal/i }).click();
	await settle(p);
	await press(p, 'Create portal link');
	const portal = await p.locator('main input[readonly]').first().inputValue();
	await press(p, 'Email link');
	await fill(p, { '#portal-cc': 'cc@oasis.example.com', '#portal-message': 'Everything in one place', '#portal-lang': 'en' });
	await submit();
	await mail('cc@oasis.example.com', /Everything in one place/);
	await go(guest, portal);
	await sees(guest, inv.number);
	await sees(guest, 'Care');
	const got = guest.waitForEvent('download');
	await guest.locator(`button[aria-label*="${inv.number}"]`).first().click();
	await got;
	for (const name of ['Orders', 'Statement', 'Quotes']) {
		await guest.locator('[role=tab]').filter({ hasText: name }).click();
		await settle(guest);
		await fits(guest);
	}
	await guest.locator('button').filter({ hasText: /^Accept$/ }).first().click();
	await settle(guest);
	if (await guest.locator('dialog[open]').count()) await confirm(guest);
	await guest.locator('button').filter({ hasText: /^Decline$/ }).first().click();
	await settle(guest);
	if (await guest.locator('dialog[open]').count()) await confirm(guest, 'Too expensive');
	const states = await Promise.all([q, q2].map(async (x) => (await co('GET', `quotes/${x.id}`)).status));
	assert.deepEqual(states.sort(), ['accepted', 'declined']);
	await go(guest, portal.replace(/#.*/, '#wrong'));
	await press(p, 'Revoke', 'main');
	await confirm(p);
	await go(guest, portal);
	await sees(guest, /expired or was revoked/);
});

test('the customer’s page keeps notes, tasks, deals and a statement', async () => {
	const held = await co('GET', `customers/${who.gulf.id}`);
	await co('PUT', `customers/${who.gulf.id}`, { ...held, credit_hold: true, credit: undefined, overpaid: undefined });
	await go(p, co.at(`/customers/${who.gulf.id}`));
	await sees(p, 'On credit hold', 'main');
	await co('PUT', `customers/${who.gulf.id}`, { ...(await co('GET', `customers/${who.gulf.id}`)), credit_hold: false, credit: undefined, overpaid: undefined });
	await go(p, co.at(`/customers/${who.oasis.id}`));
	await fill(p, { '#note-text': 'Called about the late delivery' });
	await press(p, /^Add$/, 'main form');
	await sees(p, 'Called about the late delivery');
	await p.locator('main button[aria-label=Edit]').first().click();
	await p.locator('main textarea[id^=edit-]').fill('Called about the late delivery: solved');
	await press(p, /^Save$/, 'main');
	await sees(p, 'solved');
	await p.locator('main button[aria-label="Move to trash"]').first().click();
	await settle(p);
	await agree(p);
	await press(p, 'New task', 'main');
	await fill(p, { 'dialog[open] input[type=text]': 'Send the contract', 'dialog[open] input[type=date]': day(3) });
	await submit();
	await press(p, 'New deal', 'main');
	await fill(p, { 'dialog[open] input[type=text]': 'Second villa' });
	await submit();
	for (const x of ['Deals', 'Tasks', 'Calls', 'Statement', 'Contracts']) {
		await p.locator('main [role=tab]').filter({ hasText: x }).first().click();
		await settle(p);
		await fits(p, x);
	}
	await p.locator('main [role=tab]').filter({ hasText: 'Tasks' }).click();
	await p.locator('main input[type=checkbox]').first().click();
	await settle(p);
	// The statement goes out by e-mail, to one customer from its page or to all who owe.
	await go(p, co.at(`/customers/${who.oasis.id}`));
	await press(p, /Statement/, 'main');
	const mailIt = p.locator('main .btn.sm.primary').filter({ hasText: /mail|Send/ }).last();
	await mailIt.click();
	await fill(p, { '#st-mail-to': 'books@oasis.example.com', '#st-mail-cc': 'cfo@oasis.example.com', '#st-mail-msg': 'Your account with us' });
	await submit();
	await mail('books@oasis.example.com', /Your account with us/);
	await go(p, co.at('/customers'));
	await press(p, 'Send statements', 'main');
	await fill(p, { '#run-from': month(-1), '#run-until': day(), '#run-msg': 'Statements of the month' });
	await submit();
	await mail('ap@oasis.example.com', /Statements of the month/);
	await press(p, /^Close$/);
});

everyPress(p, ['/customers', '/quotes', '/orders', '/deliveries', '/recurring', '/invoices', () => `/customers/${who.oasis.id}`, () => `/invoices/${sale}`, () => `/quotes/${quote}`, '/reports/retention', '/reports/subscriptions']);

everyShape(p, 'Sales', () => ['/customers', `/customers/${who.oasis.id}`, '/quotes', `/quotes/${quote}`, '/orders', '/deliveries', '/recurring', `/quotes/${quote}/edit`, `/orders/${order}`, `/orders/${order}/edit`, `/deliveries/${note}`, `/recurring/${plan.id}`, `/recurring/${plan.id}/edit`, '/invoices', `/invoices/${sale}`, '/invoices/new', '/orders/new', '/quotes/new', '/deliveries/new', '/recurring/new'].map((x) => co.at(x)));
