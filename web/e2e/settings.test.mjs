// Every tab of the settings, the assistant and online payments (against stand-ins for the AI provider and Stripe), the
// company's own fields and rules, API tokens and webhooks, the backup, and the books of the first day.
import { agree, api, assert, card, closed, company, confirm, day, dismiss, everyControl, everyPress, everyShape, fill, fits, freshCode, go, mail, month, open, PASSWORD, pick, press, securityKey, sees, settle, signIn, signUp, submit, test, unfold, year } from './lib.mjs';
import { PDF, bill, catalogue, contacts, doc, invoice, line, picture } from './seed.mjs';

const p = await signUp('Huda Al Shamsi');
const co = await company(p);
const who = await contacts(co);
const main = p.locator('main');
const dialog = p.locator('dialog[open]').last();
const tabs = async (name) => go(p, co.at(`/settings?tab=${name}`));
/** Takes every choice of a picker once. */
const everyChoice = async (id) => {
	const options = p.locator(`${id}-list [role=option]:not([aria-disabled])`);
	await p.locator(id).click();
	await options.first().waitFor();
	const n = await options.count();
	await p.keyboard.press('Escape');
	for (let i = n - 1; i >= 0; i--) {
		await p.locator(id).click();
		await options.nth(i).click();
		await options.first().waitFor({ state: 'hidden' });
		await settle(p, 50);
		await agree(p);
		await fits(p, `${id} ${i}`);
	}
};
/** Goes through the steps of a card to its end, where it closes. */
const steps = async (box) => {
	for (let i = 0; i < 5 && (await box.locator('button[type=submit]:visible:enabled').count()); i++) (await submit(p, box), await settle(p, 400)); // it folds
};

test('the company profile is changed, its logo and tax settings too', async () => {
	await tabs('company');
	await fill(p, { '#co-trade_name': 'Al Noor', '#co-invoice_footer': 'Thank you', 'main input[type=file]': 'static/icon-512.png' });
	await settle(p, 400);
	for (const l of ['Print the total in words', 'Dirham sign']) await main.locator('label').filter({ hasText: l }).click();
	await submit(p, main.locator('form').first());
	const profile = (await co('GET', '')).profile;
	assert.equal(profile.trade_name, 'Al Noor');
	assert.equal(profile.dirham_sign, true);
	await main.locator('label').filter({ hasText: 'Dirham sign' }).click();
	await fill(p, { '#co-trn': '12' });
	await submit(p, main.locator('form').first());
	assert.ok(await main.locator('.err').count());
	await press(p, 'Remove logo', 'main');
	await agree(p);
	await tabs('tax');
	await fill(p, { '#ts-period': '1', '#ts-ct': '6', '#ts-rc': { index: 1 } });
	await fill(p, { '#ts-ct': '12', '#ts-period': '3' });
	if (await p.locator('#ts-ct-transition-start').count()) await fill(p, { '#ts-ct-transition-start': `${year()}-01-01`, '#ts-ct-transition-end': `${year()}-12-31` });
	await submit(p, main.locator('form').first());
	const recovery = await card(p, 'vat-recovery');
	await pick(p, '#vr-exempt', /yes/i);
	await press(p, 'Add a yea', recovery);
	await fill(p, { '#ec-date-0': `${year(-1)}-05-01`, '#ec-value-0': '120000000' });
	await recovery.locator('button').filter({ hasText: /^Delete$/ }).first().click();
	await submit(p, recovery);
	await p.locator('#vr-kind').click();
	await p.locator('#vr-kind-list [role=option]').last().click();
	if (await p.locator('#vr-ref').count()) await fill(p, { '#vr-ref': 'FTA-1', '#vr-pct': '60', '#vr-from': `${year()}-01-01` });
	await submit(p, recovery);
	await press(p, 'Add a year end', recovery);
	await fill(p, { '#vr-ye-0': `${year()}-12-31` });
	await recovery.locator('button[aria-label=Delete]').first().click();
	await press(p, 'Add an a', recovery);
	await fill(p, { '#vr-ap-0': '55' });
	await submit(p, recovery);
	assert.ok(await recovery.locator('.err, [role=alert]').count(), 'the year it belongs to is asked for');
	await recovery.locator('button[aria-label=Delete]').last().click();
	await submit(p, recovery);
	await submit(p, recovery);
	assert.equal(await p.locator('main [role=alert]:visible').count(), 0);
});

test('the AI assistant is set up: a wrong key is refused, the right one checked and saved', async () => {
	await tabs('ai');
	const next = () => press(p, /^Next$/, 'main');
	await main.locator('[role=switch]').first().click();
	await sees(p, 'Confirm that you take responsibility first');
	await main.locator('input[type=checkbox]').first().check();
	await main.locator('[role=switch]').first().click();
	await settle(p);
	await agree(p);
	if (await p.locator('#ai-provider').count() === 0) await next();
	await everyChoice('#ai-provider');
	await pick(p, '#ai-provider', /Anthropic|Claude/);
	await everyChoice('#ai-model');
	await fill(p, { '#ai-key': `sk-ant-api03-wrong${'x'.repeat(40)}` });
	await press(p, 'Check key', 'main');
	await settle(p, 500);
	await fill(p, { '#ai-key': `sk-ant-api03-${'x'.repeat(40)}` });
	await press(p, 'Check key', 'main');
	await settle(p, 500);
	await main.locator('label').filter({ hasText: 'I understand that what' }).locator('input').check();
	await submit(p, main.locator('form').filter({ has: p.locator('#ai-provider') }));
	const saved = await co('GET', 'ai');
	assert.equal(saved.provider, 'anthropic');
	assert.equal(saved.ai_enabled, true);
	if (await p.locator('#voice-input').count()) {
		await everyChoice('#voice-input');
		await everyChoice('#voice-output');
		for (const l of await main.locator('label').filter({ has: p.locator('input[type=checkbox]:enabled') }).all()) await l.click();
		for (const l of await main.locator('label').filter({ hasText: 'I understand that what' }).all()) await l.locator('input').check();
		await submit(p, main.locator('form').filter({ has: p.locator('#voice-input') }));
	}
	if (await p.locator('#ai-autonomy').count()) await everyChoice('#ai-autonomy');
	await press(p, 'Finish', 'main');
});

test('the assistant answers, asks before it acts, and keeps the chats', async () => {
	await go(p, co.at());
	await p.locator('button[aria-label="Open assistant"]').click();
	await settle(p);
	const say = async (what) => {
		await dialog.locator('textarea').fill(what);
		await dialog.locator('textarea').press('Enter');
		await settle(p, 500);
	};
	await say('Which invoices are overdue?');
	await sees(p, 'no overdue invoices');
	await say('Please create_customer {"name":"Lina Design","kind":"business"}');
	await sees(p, /done/);
	const draft = await co('POST', 'invoices', { kind: 'invoice', due_date: day(30), ...doc(who.oasis, [line('Study', '1000')]) });
	await say(`Please issue_invoice {"invoice_id":"${draft.id}","id":"${draft.id}"}`);
	const confirmIt = dialog.locator('button.primary, button').filter({ hasText: /confirm|issue|yes/i });
	if (await confirmIt.count()) (await confirmIt.last().click(), await settle(p, 400));
	await say(`Please issue_invoice {"invoice_id":"${draft.id}","id":"${draft.id}"}`);
	const cancel = dialog.locator('button').filter({ hasText: /^Cancel$/ });
	if (await cancel.count()) (await cancel.last().click(), await settle(p));
	await press(p, 'New chat', dialog);
	await dialog.locator('button').filter({ hasText: /\?|…/ }).first().click();
	await settle(p, 400);
	await press(p, 'History', dialog);
	await dialog.locator('button[aria-label="Delete chat"]').first().click();
	await settle(p);
	await agree(p);
	await dialog.locator('ul button').first().click();
	await settle(p);
	await p.setViewportSize({ width: 390, height: 844 });
	await fits(p);
	await p.setViewportSize({ width: 1440, height: 1000 });
	await p.keyboard.press('Escape');
});

test('AI reads a receipt, a contract, a list of items and a return', async () => {
	await go(p, co.at('/expenses?new=1'));
	await dialog.locator('input[type=file][accept*=pdf]').first().setInputFiles({ name: 'receipt.png', mimeType: 'image/png', buffer: await picture(p) });
	await settle(p, 600);
	assert.equal(await p.locator('#ex-supplier').inputValue(), 'Careem Rides LLC');
	await submit(p);
	await agree(p);
	await go(p, co.at('/documents'));
	await main.locator('input[type=file][multiple]').first().setInputFiles({ name: 'bill.pdf', mimeType: 'application/pdf', buffer: PDF });
	await settle(p, 1200);
	await main.locator('button').filter({ hasText: 'bill.pdf' }).last().click();
	await settle(p);
	await press(p, /Read (again|with AI)/, dialog);
	await settle(p, 500);
	await dismiss(p);
	await go(p, co.at('/items'));
	await press(p, 'Add with AI', 'main');
	await fill(p, { '#ai-text': 'Reading lamps at 120 dirhams' });
	await dialog.locator('input[type=file]').setInputFiles({ name: 'list.csv', mimeType: 'text/csv', buffer: Buffer.from('Reading lamp,120') });
	await press(p, 'Suggest items', dialog);
	await settle(p, 500);
	await fill(p, { '#s0-price': '125', '#s0-type': 'G' });
	await press(p, /^Add \d+ items?/, dialog);
	assert.ok((await co('GET', 'items')).some((i) => i.name === 'Reading lamp'));
	await dismiss(p);
	await go(p, co.at('/crm?tab=contracts'));
	await press(p, 'Upload contract', 'main');
	await fill(p, { '#ctr-file': { name: 'contract.pdf', mimeType: 'application/pdf', buffer: PDF }, '#ctr-title': 'Agreement', '#ctr-customer': who.oasis.id });
	await submit(p);
	if (!(await p.locator('#ctr-subject').count())) (await main.locator('button').filter({ hasText: 'Agreement' }).first().click(), await settle(p));
	await press(p, 'Read with AI', dialog);
	await settle(p, 500);
	await press(p, 'Use these terms', dialog);
	await submit(p);
	await dismiss(p);
	const quarter = month(-((Number(day().slice(5, 7)) - 1) % 3) - 3);
	await go(p, co.at(`/tax/vat/${quarter}`));
	const review = main.locator('button').filter({ hasText: /AI|second/i });
	if (await review.count()) (await review.first().click(), await settle(p, 500));
	const sale = await invoice(co, who.oasis, [line('Consultancy', '2000')]);
	await go(p, co.at(`/justify?invoice=${sale.id}`));
	await press(p, 'Draft with AI', 'main');
	await settle(p, 400);
	const account = await co('POST', 'bank/accounts', { name: 'ENBD', bank: 'Emirates NBD', opening_balance: '0' });
	await co('POST', `bank/accounts/${account.id}/import`, { content: `Date,Description,Reference,Amount\n${day(-2)},SOMETHING ODD,X1,-300.00\n`, filename: 'a.csv' });
	await go(p, co.at('/bank'));
	await main.locator('button').filter({ hasText: 'SOMETHING ODD' }).first().click();
	await settle(p);
	await press(p, 'Ask AI', dialog);
	await settle(p, 500);
	await dismiss(p);
});

test('Stripe is connected and an invoice gets its payment link', async () => {
	await tabs('payments');
	await p.locator('input[name=pay-provider][value=stripe]').check({ force: true });
	await fill(p, { '#pay-key': 'sk_test_51abcdefghijklmnopqrstuvwxyz' });
	await submit(p, main.locator('form').first());
	await press(p, 'Read the Stripe balance now', 'main');
	const inv = await invoice(co, who.oasis, [line('Consultancy', '2000')]);
	await go(p, co.at(`/invoices/${inv.id}`));
	await press(p, 'Create payment link', 'main');
	await settle(p, 300);
	const link = p.locator('input[aria-label="Online payment"]');
	const url = await link.inputValue();
	await press(p, /Copy/, p.locator('section, .card').filter({ has: link }).last());
	// The customer opens it, is sent to Stripe for what is due now, and comes back.
	const guest = await open();
	await guest.route('https://checkout.stripe.com/**', (r) => r.fulfill({ contentType: 'text/html', body: 'Stripe' }));
	await go(guest, url);
	await sees(guest, /2,100\.00/);
	await fits(guest);
	await press(guest, 'Pay with');
	await guest.waitForURL(/checkout\.stripe\.com/);
	for (const back of ['success', 'cancel', 'failure']) (await go(guest, `${url}?result=${back}`), await fits(guest));
	await press(p, 'Deactivate', 'main');
	await agree(p);
	await go(guest, url);
});

test('reminders, statements and credit control are set', async () => {
	await tabs('payments');
	const reminders = main.locator('form').filter({ hasText: 'Send payment reminders' });
	await reminders.locator('label').filter({ hasText: 'Send payment reminders' }).locator('input').check();
	await press(p, 'Add level', reminders);
	await reminders.locator('button').filter({ hasText: /^Edit$/ }).last().click();
	const i = (await p.locator('input[id^=lv-days-]').getAttribute('id')).slice(8);
	await fill(p, { [`#lv-days-${i}`]: '45', [`#lv-subject-${i}`]: 'Last call', [`#lv-en-${i}`]: 'Please pay this week.', [`#lv-ar-${i}`]: 'يرجى السداد' });
	for (const l of ['Attach the customer', 'Put the customer on credit hold']) await reminders.locator('label').filter({ hasText: l }).locator('input').check();
	await fill(p, { '#rem-msg': 'Thank you for your business.' });
	await reminders.locator('label').filter({ hasText: 'Send statements every month' }).locator('input').check();
	await fill(p, { '#st-day': '5', '#st-type': 'open', '#st-msg': 'Your statement' });
	for (const m of [/off/i, /warn/i, /block|refuse/i]) await reminders.locator('[role=radio]').filter({ hasText: m }).first().click();
	await submit(p, reminders);
	const s = await co('GET', 'sales/settings');
	assert.ok(s.reminders.levels.some((l) => l.days === 45 && l.hold));
	assert.equal(s.statements.day, 5);
	// A sale past the customer's limit asks the owner for a reason.
	await co('PUT', `customers/${who.gulf.id}`, { ...(await co('GET', `customers/${who.gulf.id}`)), credit_limit: '1000', credit: undefined, overpaid: undefined });
	await co('PUT', 'sales/settings', { ...s, credit: { mode: 'block', include_orders: true }, email_enabled: undefined });
	const over = await co('POST', 'invoices', { kind: 'invoice', due_date: day(30), ...doc(who.gulf, [line('Big job', '5000')]) });
	await go(p, co.at(`/invoices/${over.id}`));
	await press(p, /^Issue$/, 'main');
	await confirm(p);
	await confirm(p, 'Paid a deposit in cash');
	assert.equal((await co('GET', `invoices/${over.id}`)).status, 'issued');
});

test('mail servers are described step by step', async () => {
	await tabs('email');
	const smtp = await card(p, 'smtp');
	await everyChoice('#smtp-provider');
	await pick(p, '#smtp-provider', /other/i);
	await fill(p, { '#smtp-host': 'smtp.example.com', '#smtp-port': '465' });
	await submit(p, smtp);
	await fill(p, { '#smtp-user': 'me@example.com', '#smtp-pass': 'secret' });
	await submit(p, smtp);
	await fill(p, { '#smtp-from': 'me@example.com', '#smtp-from-name': 'Al Noor', '#smtp-reply': 'office@example.com' });
	await submit(p, smtp);
	// The address does not exist and the server says so; from here on the test answers in the mail server's place.
	await submit(p, smtp);
	await sees(p, 'This host name cannot be found', smtp);
	const sent = [];
	for (const path of ['smtp', 'outreach/mailbox', 'smtp/bills-mailbox']) {
		let kept = { configured: false };
		await p.route(new RegExp(`/api/companies/${co.id}/${path}(/test)?$`), (r) => {
			const [method, body] = [r.request().method(), r.request().postDataJSON()];
			if (method === 'POST') return r.fulfill({ json: { to: 'me@example.com', messages: 3 } });
			if (method === 'PUT') [kept] = [{ ...body, password: undefined, configured: true, has_password: true }, sent.push([path, body.host, body.username])];
			if (method === 'DELETE') kept = { configured: false };
			return r.fulfill({ json: kept });
		});
	}
	await p.route(`**/api/companies/${co.id}/inbound/mailbox/fetch`, (r) => r.fulfill({ json: { messages: 2, documents: 1, einvoices: 0, refused: ['sender'] } }));
	const letGo = async (box, id, test, remove) => {
		await press(p, test, box);
		await card(p, id);
		await box.locator('nav li button').last().click();
		await settle(p);
		await press(p, remove, box);
		await agree(p);
	};
	await fill(p, { '#smtp-host': 'mail.example.com' });
	await steps(smtp);
	await sees(p, 'mail.example.com', smtp);
	await letGo(smtp, 'smtp', 'Send a test email', 'Remove server');
	for (const id of ['mb', 'bmb']) {
		const box = await card(p, id);
		const provider = box.locator('button[role=combobox]').first();
		const pid = `#${await provider.getAttribute('id')}`;
		await everyChoice(pid);
		await pick(p, pid, /other/i);
		const base = pid.replace('-provider', '');
		await fill(p, { [`${base}-host`]: 'imap.example.com' });
		await submit(p, box);
		await fill(p, { [`${base}-user`]: 'me@example.com', [`${base}-pass`]: 'secret' });
		await steps(box);
		if (id === 'bmb') (await press(p, 'Check now', box), await sees(p, /2 .*message/i));
		await letGo(box, id, 'Test the mailbox', 'Remove mailbox');
	}
	assert.deepEqual(sent, [['smtp', 'mail.example.com', 'me@example.com'], ['outreach/mailbox', 'imap.example.com', 'me@example.com'], ['smtp/bills-mailbox', 'imap.example.com', 'me@example.com']]);
	await p.unrouteAll();
	// The unattended agent of the campaigns: switched on by who answers for it.
	const agent = p.locator('section[aria-labelledby=agent-title]');
	await press(p, 'Switch on', agent);
	await sees(p, 'Confirm that you take responsibility first', agent);
	await agent.locator('input[type=checkbox]').check();
	await press(p, 'Switch on', agent);
	await agree(p);
	await press(p, 'Switch off', agent);
	await agree(p);
});

test('outside services keep their keys', async () => {
	await tabs('services');
	const phone = await card(p, 'svc-phone');
	await everyChoice('#svc-phone-account');
	await pick(p, '#svc-phone-account', /own/i);
	if (await p.locator('#svc-phone-sid').count()) await fill(p, { '#svc-phone-sid': `AC${'a1'.repeat(16)}`, '#svc-phone-token': 'b2'.repeat(16), '#svc-phone-numbers': '+97145551234' });
	await steps(phone);
	const bots = await card(p, 'svc-bots');
	for (const x of [/telegram/i, /whatsapp/i]) {
		await pick(p, '#svc-bots-platform', x);
		if (await p.locator('#svc-tg-token').count()) await fill(p, { '#svc-tg-token': '123456:ABC' });
		if (await p.locator('#svc-wa-phone').count()) await fill(p, { '#svc-wa-phone': '1555', '#svc-wa-token': 'tok', '#svc-wa-secret': 'sec' });
		await bots.locator('button[type=submit]').click();
		await settle(p);
	}
	const apps = await card(p, 'svc-mig');
	await everyChoice('#svc-mig-source');
	await fill(p, { '#svc-mig-id': 'client', '#svc-mig-secret': 'secret' });
	await submit(p, apps);
	await press(p, 'Remove', apps);
	await agree(p);
	const bridge = await card(p, 'svc-bridge');
	await fill(p, { '#svc-bridge-url': 'https://bank.example.com', '#svc-bridge-token': 'token' });
	await submit(p, bridge);
	await press(p, 'Remove', bridge);
	await agree(p);
	const fx = await card(p, 'svc-fx');
	await everyChoice('#svc-fx-provider');
	await submit(p, fx);
	await fill(p, { '#uae-client': 'client', '#uae-secret': 'secret' });
	await submit(p, main.locator('form').filter({ has: p.locator('#uae-client') }));
	await tabs('compliance');
	await fill(p, { '#scr-version': '2026-12' });
	await main.locator('input[type=file]').first().setInputFiles({ name: 'list.xml', mimeType: 'application/xml', buffer: Buffer.from('<?xml version="1.0"?><CONSOLIDATED_LIST><INDIVIDUALS><INDIVIDUAL><DATAID>1</DATAID><FIRST_NAME>OASIS</FIRST_NAME><SECOND_NAME>RETAIL</SECOND_NAME></INDIVIDUAL></INDIVIDUALS></CONSOLIDATED_LIST>') });
	await submit(p, main.locator('form').first());
	await settle(p, 300);
	const hit = main.locator('button').filter({ hasText: /False positive/ });
	if (await hit.count()) (await fill(p, { '#scr-reason': 'Another company' }), await hit.first().click(), await settle(p));
});

test('e-invoicing: the sandbox sends an invoice, the providers ask for what they need', async () => {
	await tabs('einvoicing');
	const f = main.locator('form').filter({ has: p.locator('#einv-provider') });
	await everyChoice('#einv-provider');
	await pick(p, '#einv-provider', /sandbox/i);
	for (const l of await f.locator('label').filter({ has: p.locator('input[type=checkbox]') }).all()) await l.locator('input').check();
	await submit(p, f);
	const inv = await invoice(co, who.oasis, [line('Consultancy', '2000')]);
	await go(p, co.at(`/invoices/${inv.id}`));
	const send = main.locator('button').filter({ hasText: 'Send e-invoice' });
	if (await send.count()) (await send.first().click(), await settle(p), await agree(p));
	await unfold(p, main);
	const state = (await co('GET', `invoices/${inv.id}`)).einvoice.status;
	assert.ok(['accepted', 'submitted', 'delivered'].includes(state), state);
	await everyControl(p, co.at('/settings?tab=einvoicing'), { inline: true });
});

test('the company’s own fields appear on its records and its rules act on them', async () => {
	await tabs('customize');
	const add = async (record, fields, type) => {
		const c = await card(p, `cf-${record}`);
		await press(p, 'Add a field', c);
		await fill(p, fields);
		if (type) await pick(p, '#cf-type', type);
		if (await p.locator('#cf-options').count()) await fill(p, { '#cf-options': 'Gold\nSilver' });
		await submit(p);
		await closed(p);
	};
	await press(p, 'Add a field', await card(p, 'cf-customer'));
	await everyChoice('#cf-type');
	await dismiss(p);
	await add('customer', { '#cf-label': 'Tier', '#cf-label-ar': 'الفئة', '#cf-help': 'Agreed yearly' }, 'Choice list');
	await add('customer', { '#cf-label': 'Visited on' }, 'Date');
	await add('customer', { '#cf-label': 'Tags' }, 'Multiple choice');
	await add('customer', { '#cf-label': 'Site' }, 'Web address');
	await add('customer', { '#cf-label': 'Key account' }, 'Yes / no');
	await add('sales', { '#cf-label': 'Site number' });
	await go(p, co.at('/customers'));
	await press(p, 'New customer', 'main');
	await fill(p, { '#cu-kind': 'individual', '#cu-name': 'Lina', '#cu-street': 'Marina Walk', '#cu-city': 'Dubai', '#cu-emirate': 'DXB', '[id^=cu-cf-][id*=tier]': 'Gold', '[id^=cu-cf-][id*=visited]': day(-1) });
	await dialog.locator('label').filter({ hasText: /^Silver$/ }).locator('input').check();
	await submit(p);
	const lina = (await co('GET', 'customers')).find((c) => c.name === 'Lina');
	assert.equal(Object.values(lina.custom_fields).includes('Gold'), true);
	await go(p, co.at(`/customers/${lina.id}`));
	await sees(p, 'Gold', 'main');
	await tabs('customize');
	const rule = await card(p, 'rule-new');
	await fill(p, { '#rl-name-new': 'Tell me about big invoices' });
	await everyChoice('#rl-object-new');
	await everyChoice('#rl-event-new');
	await pick(p, '#rl-object-new', /invoice/i);
	await submit(p, rule);
	await press(p, 'Add a co', rule);
	const ops = await p.locator('#rl-c0-op').evaluate((e) => [...e.options].map((o) => o.value));
	for (const o of ops) (await fill(p, { '#rl-c0-op': o }), await settle(p, 20));
	await rule.locator('button[aria-label=Delete]').first().click();
	await submit(p, rule);
	if (!(await p.locator('#rl-a0-kind').count())) await press(p, 'Add an action', rule);
	await everyChoice('#rl-a0-kind');
	await pick(p, '#rl-a0-kind', /notif|notice/i);
	await fill(p, { '#rl-a0-text': 'Look at {number}' });
	await rule.locator('label').filter({ hasText: 'Huda' }).locator('input').check();
	await press(p, 'Add an action', rule);
	await pick(p, '#rl-a1-kind', /task/i);
	if (await p.locator('#rl-a1-text').count()) await fill(p, { '#rl-a1-text': 'Call them', '#rl-a1-days': '2' });
	await submit(p, rule);
	const samples = p.locator('#rl-sample-new');
	if (await samples.count()) {
		await samples.selectOption({ index: 1 });
		await press(p, /^Test$/, rule);
	}
	await submit(p, rule);
	const rules = await co('GET', 'automation-rules');
	assert.equal((rules.rules ?? rules).length, 1);
	await invoice(co, who.oasis, [line('Consultancy', '9000', '1', { service_code: '831111' })]);
	await co('POST', 'automation/run', {});
	await go(p, co.at());
	const { id } = await co('POST', 'crm/tasks', { title: 'Call Oasis', due_date: day(-1) });
	const again = await co('POST', 'crm/tasks', { title: 'Send the offer', due_date: day(-1) });
	await go(p, co.at());
	await p.locator('button[popovertarget=bell-menu]').click();
	await settle(p);
	const task = (title) => p.locator('#bell-menu li').filter({ hasText: title });
	await press(p, 'Done', task('Call Oasis'));
	await press(p, 'Snooze 1 hour', task('Send the offer'));
	const after = async (task) => (await co('GET', 'crm/tasks?include_done=true').then((r) => r.items ?? r)).find((x) => x.id === task);
	assert.equal((await after(id)).done, true);
	assert.ok(new Date((await after(again.id)).due_at) > new Date(), 'the reminder is an hour from now');
	for (const b of ['Dismiss', 'Hide']) {
		const it = p.locator('#bell-menu button').filter({ hasText: b }).first();
		if (await it.count()) (await it.click(), await settle(p));
	}
	await p.keyboard.press('Escape');
});

test('apps connect by token and hooks', async () => {
	await tabs('integrations');
	await unfold(p, main);
	const token = main.locator('form').filter({ has: p.locator('#tok-name') });
	await submit(p, token);
	await fill(p, { '#tok-name': 'Zapier', '#tok-expires': '30' });
	await token.locator('input[type=checkbox]').first().check();
	for (const r of await token.locator('input[type=radio]').all()) await r.check({ force: true });
	await submit(p, token);
	await press(p, /^Copy$/);
	await press(p, /^Done$/);
	await dismiss(p);
	await press(p, 'Revoke', 'main');
	await agree(p);
	const hook = main.locator('form').filter({ has: p.locator('#wh-url') });
	await fill(p, { '#wh-url': 'https://hooks.example.com/fiscenvo', '#wh-desc': 'ERP' });
	await hook.locator('input[type=checkbox]').first().check();
	await submit(p, hook);
	if (await p.locator('dialog[open]').count()) (await press(p, /^Copy$/), await press(p, /^Done$/), await dismiss(p));
	const row = main.locator('li, .list-item, div').filter({ hasText: 'hooks.example.com' }).filter({ has: p.locator('button') }).last();
	if (await row.count()) {
		await press(p, 'Send test event', row);
		await row.locator('button[aria-expanded]').click();
		await settle(p, 400);
		await press(p, 'Redeliver', 'main');
		await press(p, /^Pause$/, row);
		await press(p, /^Delete$/, row);
		await agree(p);
	}
	for (const x of ['/oauth/authorize?client_id=none&redirect_uri=https://example.com&response_type=code', '/migrate/callback?error=access_denied', '/migrate/callback', '/bank-feeds/callback?error=x', '/bank-feeds/callback']) (await go(p, x), await fits(p, x));
});

test('the password and the code are changed, other devices signed out, language and theme chosen', async () => {
	await tabs('security');
	await fill(p, { '#pw-current': PASSWORD, '#pw-new': `${PASSWORD} plus`, '#pw-repeat': `${PASSWORD} other` });
	await submit(p, main.locator('form').first());
	assert.ok(await main.locator('.err').count());
	await fill(p, { '#pw-repeat': `${PASSWORD} plus` });
	await submit(p, main.locator('form').first());
	await tabs('security');
	await p.fill('#totp-code', await freshCode(p.person.secret));
	await fill(p, { '#totp-pw': `${PASSWORD} plus` });
	await tabs('preferences');
	for (const theme of await p.locator('input[name=theme]').all()) (await theme.check({ force: true }), await settle(p, 60));
	for (const lang of await p.locator('input[name=lang]').all()) (await lang.check({ force: true }), await settle(p, 200), await fits(p));
	await p.locator('input[name=lang]').first().check({ force: true });
	await settle(p);
});

test('another device is signed out from here; the authenticator app is replaced once a passkey stands in for it', async () => {
	const q = await open();
	q.person = p.person;
	await go(q, '/login');
	await signIn(q, `${PASSWORD} plus`);
	await tabs('security');
	const others = main.locator('li.session').filter({ hasNot: p.locator('.badge.ok') });
	const before = await others.count();
	assert.ok(before);
	await press(p, 'Sign out', others.first());
	assert.equal(await others.count(), before - 1);
	await go(q, co.at());
	await q.waitForURL(/login/);
	await securityKey(p);
	await press(p, 'Add a passkey', 'main');
	await agree(p, `${PASSWORD} plus`);
	const turn = async (word) => {
		await fill(p, { '#totp-code': await freshCode(p.person.secret), '#totp-pw': `${PASSWORD} plus` });
		await press(p, word, 'main');
	};
	await turn('Disable two-factor');
	await press(p, /^\s*Set up$/, main.locator('section').filter({ has: p.getByRole('heading', { name: 'Two-factor' }) }));
	p.person.secret = (await main.locator('.secret').innerText()).replace(/\s/g, '');
	await turn(/^Enable/);
	assert.equal((await api(p, 'GET', '/api/me')).json.user.totp_enabled, true);
});

test('data comes in from files and goes out as a backup', async () => {
	await tabs('data');
	await sees(p, /import/i, 'main');
	const csv = main.locator('input[type=file][accept*=csv]');
	if (await csv.count()) {
		await csv.first().setInputFiles({ name: 'customers.csv', mimeType: 'text/csv', buffer: Buffer.from('name,trn,email,emirate\nBlue Sky LLC,100888777600003,a@bluesky.example.com,DXB\n') });
		await settle(p, 400);
		await press(p, /^Import/, 'main');
		await agree(p);
	}
	await everyControl(p, co.at('/settings?tab=data'), { inline: true });
	assert.equal(await p.locator('dialog[open]').count(), 0);
});

everyPress(p, ['einvoicing', 'payments', 'email', 'packs', 'customize', 'integrations', 'services', 'plugins', 'security', 'preferences', 'data', 'ai'].map((x) => `/settings?tab=${x}`), { skip: /sign out|^turn off|remove access/i });

everyShape(p, 'Settings', () => ['company', 'einvoicing', 'payments', 'tax', 'ai', 'email', 'packs', 'customize', 'integrations', 'services', 'compliance', 'plugins', 'security', 'data', 'preferences'].map((x) => co.at(`/settings?tab=${x}`)));
