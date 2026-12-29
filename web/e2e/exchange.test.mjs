// What goes out and comes back: e-invoices through a provider (sent, refused, corrected, issued anew), card payments and
// their refunds, a talk with the assistant, a chat on Telegram, web hooks; and work that waits for a second person. The
// other sides are the stand-ins of services.mjs.
import { agree, assert, company, day, dismiss, everyPress, everyShape, fill, fits, go, join, open, pick, press, sees, settle, signUp, submit, test, unfold } from './lib.mjs';
import { bill, contacts, doc, invoice, line } from './seed.mjs';

const OUTSIDE = process.env.E2E_SERVICES;
const p = await signUp('Reem Al Zaabi');
const co = await company(p);
const who = await contacts(co);
const main = p.locator('main');
const dialog = p.locator('dialog[open]').last();
const happen = (what) => fetch(`${OUTSIDE}/test/${what}`);
const status = async (id) => (await co('GET', `invoices/${id}`)).einvoice.status;
const service = { service_code: '831111' };

test('an e-invoice goes to the provider, is delivered and reported', async () => {
	await go(p, co.at('/settings?tab=einvoicing'));
	const form = main.locator('form').filter({ has: p.locator('#einv-provider') });
	await pick(p, '#einv-provider', /HTTP|bridge|other/i);
	await fill(p, { '#einv-endpoint': `${OUTSIDE}/asp`, '#einv-key': 'asp-key' });
	await submit(p, form);
	await sees(p, 'Enter a full https:// address', 'main');
	await fill(p, { '#einv-endpoint': 'https://asp.example.com' });
	for (const box of await form.locator('input[type=checkbox]:enabled').all()) await box.check();
	await submit(p, form);
	const saved = await co('GET', 'einvoicing');
	assert.deepEqual([saved.provider, saved.endpoint_url], ['http', 'https://asp.example.com']);
	await co('PUT', 'einvoicing', { ...saved, endpoint_url: `${OUTSIDE}/asp`, api_key: 'asp-key' });
	const inv = await invoice(co, who.oasis, [line('Consultancy', '2000', '1', service)]);
	await go(p, co.at(`/invoices/${inv.id}`));
	if (await main.locator('button').filter({ hasText: 'Send e-invoice' }).count()) (await press(p, 'Send e-invoice', 'main'), await agree(p));
	await press(p, 'Refresh status', 'main');
	assert.equal(await status(inv.id), 'accepted');
	await sees(p, 'FTA-1', 'main');
	await unfold(p, main);
	await sees(p, 'SHA-256', 'main');
	// The buyer has it: it is credited and issued anew.
	await press(p, 'Credit and re-issue', 'main');
	await agree(p);
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}\/edit/);
	await go(p, co.at(`/invoices/${inv.id}`));
	await sees(p, 'Re-issued as', 'main');
	await go(p, co.at(`/customers/${who.oasis.id}`));
	await press(p, 'Edit customer', 'main');
	await press(p, 'Check on Peppol', dialog);
	await dismiss(p);
});

test('a refused e-invoice is corrected under its number', async () => {
	const inv = await invoice(co, who.gulf, [line('Advice', '700', '1', service)], { buyer_reference: 'REFUSE' });
	await go(p, co.at(`/invoices/${inv.id}`));
	if (await main.locator('button').filter({ hasText: 'Send e-invoice' }).count()) (await press(p, 'Send e-invoice', 'main'), await agree(p));
	await sees(p, 'identifier is unknown', 'main');
	assert.equal(await status(inv.id), 'rejected');
	await press(p, 'Correct and resubmit', 'main');
	await fill(p, { '#fx-type-0': 'G' });
	await fill(p, { '#fx-type-0': 'S', '#fx-name-0': 'Advice, December', '#fx-ref': 'Ms Haddad', '#fx-po': 'PO-1' });
	await submit(p);
	assert.equal(await p.locator('dialog[open]').count(), 0);
	assert.notEqual(await status(inv.id), 'rejected');
});

test('an e-invoice bears the day it is issued, or the reason why not', async () => {
	const draft = (d) => co('POST', 'invoices', { kind: 'invoice', due_date: day(20), ...doc(who.oasis, [line('Study', '1000', '1', service)], { issue_date: day(-3), ...d }) });
	for (const keep of [false, true]) {
		const d = await draft();
		await go(p, co.at(`/invoices/${d.id}`));
		// The server asks for this from the company's mandatory go-live on; before that day the first answer is played here.
		await p.route(`**/invoices/${d.id}/issue`, (r) => r.fulfill({ status: 422, json: { error: 'validation', message: 'Invalid', fields: { issue_date: 'must_be_today' } } }), { times: 1 });
		await press(p, /^Issue$/, 'main');
		await agree(p);
		if (keep) {
			await press(p, 'It was issued on paper', 'main');
			await fill(p, { '#keep-reason': 'The network was down' });
			await main.locator('section[role=alert] button').last().click();
			await settle(p);
		} else await press(p, 'Date it today', 'main');
		await agree(p);
		const now = await co('GET', `invoices/${d.id}`);
		assert.deepEqual([now.status, now.issue_date], ['issued', keep ? day(-3) : day()]);
	}
});

test('what was not sent goes out in one go', async () => {
	const saved = await co('GET', 'einvoicing');
	await co('PUT', 'einvoicing', { ...saved, auto_submit: false });
	const waiting = [];
	for (const n of ['310', '320']) waiting.push(await invoice(co, who.oasis, [line('Site visit', n, '1', service)]));
	await go(p, co.at('/invoices?filter=einvoice_send'));
	await main.locator('select.status').selectOption('einvoice_send');
	await settle(p);
	await press(p, /^Send .*2/, 'main');
	await agree(p);
	for (const i of waiting) assert.notEqual(await status(i.id), 'not_sent');
	await co('PUT', 'einvoicing', { ...saved, auto_submit: true });
});

test('a card payment is recorded once Stripe has it, and refunded to the card', async () => {
	await go(p, co.at('/settings?tab=payments'));
	await p.locator('input[name=pay-provider][value=stripe]').check({ force: true });
	await fill(p, { '#pay-key': 'sk_test_51abcdefghijklmnopqrstuvwxyz' });
	await submit(p, main.locator('form').first());
	const inv = await invoice(co, who.oasis, [line('Consultancy', '1000', '1', service)]);
	await go(p, co.at(`/invoices/${inv.id}`));
	await press(p, 'Create payment link', 'main');
	const guest = await open();
	await go(guest, await p.locator('input[aria-label="Online payment"]').inputValue());
	await press(guest, 'Pay with');
	await guest.waitForURL(/checkout\.stripe\.com/);
	await happen('paid');
	const check = async () => {
		await co('POST', 'payments/sync', {});
		return co('GET', `invoices/${inv.id}`);
	};
	assert.equal((await check()).payment_status, 'paid');
	await go(p, co.at(`/invoices/${inv.id}`));
	await sees(p, 'Card · online', 'main');
	await press(p, 'Create credit note', 'main');
	await p.waitForURL(/edit/);
	await submit(p, main.locator('form').first());
	await p.waitForURL(/\/invoices\/[0-9a-f-]{36}$/);
	await press(p, /^Issue$/, 'main');
	await agree(p);
	await press(p, 'Record refund', 'main');
	await p.locator('#rf-to').click();
	await p.locator('#rf-to-list [role=option]').nth(1).click(); // the first is another way than the card
	assert.equal(await p.locator('#pay-amount').inputValue(), '1050.00');
	await submit(p);
	await sees(p, '1,050.00', 'main');
	await happen('refunded');
	// A day later nobody has confirmed it: the owner reads Stripe's dashboard and closes it by hand. Then Stripe sends the money
	// back, and the recorded refund is reversed. The days between are played.
	let play = { status: 'pending', created_at: new Date(Date.now() - 2 * 86400_000).toISOString() };
	const asked = [];
	let shown;
	await p.route(/\/api\/companies\/[^/]+\/invoices\/[0-9a-f-]{36}(\/refunds\/[^/]+\/(resolve|reverse))?$/, async (route) => {
		const [request, act] = [route.request(), /\/(resolve|reverse)$/.exec(route.request().url())?.[1]];
		if (act) asked.push([act, request.postDataJSON().outcome]);
		else if (request.method() !== 'GET') return route.fallback();
		if (act) play = act === 'resolve' ? { status: 'refunded', returned_at: new Date().toISOString(), message: 'The card is closed' } : { status: 'failed' };
		const json = act ? shown : (shown = await (await route.fetch()).json());
		for (const r of json.online_refunds ?? []) Object.assign(r, play);
		await route.fulfill({ status: 200, json });
	});
	await p.reload();
	await settle(p);
	await press(p, 'Close refund', 'main');
	await submit(p);
	assert.ok(await dialog.locator('.err').count(), 'what was checked is asked for');
	await pick(p, '#rf-outcome', 'It was not refunded');
	await pick(p, '#rf-outcome', 'It was refunded');
	await fill(p, { '#rf-ref': 're_77', '#rf-note': 'Seen in the dashboard' });
	await submit(p);
	await sees(p, 'The card is closed', 'main');
	await press(p, 'Reverse the recorded refund', 'main');
	await agree(p);
	await settle(p);
	assert.deepEqual(asked, [['resolve', 'refunded'], ['reverse', undefined]]);
	await p.unrouteAll();
});

test('more than the total is a credit on the customer', async () => {
	const inv = await invoice(co, who.gulf, [line('Consultancy', '500', '1', service)]);
	await go(p, co.at(`/invoices/${inv.id}`));
	await press(p, 'Create payment link', 'main');
	const guest = await open();
	await go(guest, await p.locator('input[aria-label="Online payment"]').inputValue());
	await press(guest, 'Pay with');
	await guest.waitForURL(/checkout\.stripe\.com/);
	await co('POST', `invoices/${inv.id}/payments`, { date: day(), amount: '525', method: '30' });
	await happen('paid');
	await co('POST', 'payments/sync', {});
	await go(p, co.at(`/invoices/${inv.id}`));
	const over = main.locator('button').filter({ hasText: 'Refund overpayment' });
	if (Number((await co('GET', `invoices/${inv.id}`)).overpaid ?? 0) > 0) {
		await over.click();
		await fill(p, { '#ovp-amount': '525' });
		await submit(p);
		await dismiss(p);
	}
});

test('one talks to the assistant and hears it', async () => {
	await go(p, co.at('/settings?tab=ai'));
	await main.locator('input[type=checkbox]').first().check();
	await main.locator('[role=switch]').first().click();
	await settle(p);
	await agree(p);
	if (!(await p.locator('#ai-provider').count())) await press(p, /^Next$/, 'main');
	await pick(p, '#ai-provider', /Anthropic/);
	await fill(p, { '#ai-key': `sk-ant-api03-${'x'.repeat(40)}` });
	const consent = () => main.locator('label').filter({ hasText: 'I understand that what' }).locator('input');
	await consent().check();
	await submit(p, main.locator('form').filter({ has: p.locator('#ai-provider') }));
	await pick(p, '#voice-input', /OpenAI/i);
	await fill(p, { '#voice-key': `sk-${'y'.repeat(48)}` });
	for (const l of await main.locator('label').filter({ hasText: /Read replies aloud/ }).all()) await l.locator('input').check();
	if (await consent().count()) await consent().check();
	await submit(p, main.locator('form').filter({ has: p.locator('#voice-input') }));
	assert.equal((await co('GET', 'ai')).voice.input, 'openai');
	await go(p, co.at());
	await p.locator('button[aria-label="Open assistant"]').click();
	await settle(p);
	// What cannot be undone waits for a yes: refused once, then given.
	const draft = await co('POST', 'invoices', { kind: 'invoice', due_date: day(20), ...doc(who.oasis, [line('Asked by chat', '150', '1', service)]) });
	const issued = async () => (await co('GET', `invoices/${draft.id}`)).status;
	for (const [answer, now] of [[/^Cancel$/, 'draft'], [/^Confirm$/, 'issued']]) {
		await dialog.locator('textarea').fill(`Please issue_invoice {"invoice":"${draft.id}"}`);
		await dialog.locator('textarea').press('Enter');
		const card = dialog.locator('.action.confirm:not(.done)');
		await card.waitFor();
		await press(p, answer, card);
		assert.equal(await issued(), now);
	}
	const mic = dialog.locator('button[aria-pressed]').last();
	await mic.click();
	await p.waitForTimeout(900);
	await mic.click();
	await settle(p, 800);
	const heard = async () => `${await dialog.locator('textarea').inputValue().catch(() => '')} ${await dialog.innerText()}`;
	assert.match(await heard(), /Which invoices are overdue/);
	await dialog.locator('button[aria-label="Start a hands-free conversation"]').click();
	await p.waitForTimeout(3500);
	await press(p, /^Stop$/, dialog);
	await settle(p);
	await fits(p);
	await p.keyboard.press('Escape');
});

test('a chat on Telegram is linked and let go', async () => {
	await go(p, co.at('/settings?tab=integrations'));
	const on = main.locator('button').filter({ hasText: 'Switch on for this company' });
	await on.click();
	await sees(p, 'Confirm that you take responsibility first', 'main');
	await main.locator('label').filter({ hasText: 'accept that: messages to the bot' }).locator('input').check();
	await on.click();
	await settle(p);
	await press(p, /^Connect Telegram/, 'main');
	await sees(p, 'Open Telegram', 'main');
	await press(p, /^Done$/, 'main');
	await press(p, 'Switch off for this company', 'main');
	await agree(p);
});

test('a web hook hears of an event, is asked again and paused', async () => {
	await go(p, co.at('/settings?tab=integrations'));
	const form = main.locator('form').filter({ has: p.locator('#wh-url') });
	await fill(p, { '#wh-url': `${OUTSIDE}/hook`, '#wh-desc': 'ERP' });
	await submit(p, form);
	assert.ok(await main.locator('[role=alert]').count(), 'an event has to be chosen');
	for (const box of (await form.locator('input[type=checkbox]').all()).slice(0, 3)) await box.check();
	await submit(p, form);
	await press(p, /^Copy$/, dialog);
	await press(p, /^Done$/, dialog);
	await press(p, 'Send test event', 'main');
	await main.locator('button[aria-expanded]').filter({ hasText: /log|deliver/i }).first().click();
	await settle(p, 400);
	await press(p, 'Redeliver', 'main');
	await press(p, /^Pause$/, 'main');
	await press(p, /^(Resume|Turn on|Activate)$/, 'main');
	await main.locator('button').filter({ hasText: /^Delete$/ }).last().click();
	await settle(p);
	await agree(p);
	assert.equal((await co('GET', 'webhooks')).endpoints.length, 0);
});

test('what an accountant makes waits for the owner, who approves or sends it back', async () => {
	const { updated_at } = await co('PUT', 'expense-approvals/settings', { enabled: true, threshold_aed: '1000' });
	await co('PUT', 'approvals/settings', { updated_at, enabled: true, threshold_aed: '1000', invoices: { enabled: true }, credit_notes: { enabled: true }, purchase_orders: { enabled: true }, journals: { enabled: true }, matching: { bill_on: 'received', quantity_tolerance_pct: '0', price_tolerance_pct: '2' } });
	const q = await join(p, co, 'Priya Nair', 'accountant');
	const { books } = await import('./lib.mjs');
	const theirs = books(q, co.id);
	for (const n of [400, 900]) await bill(theirs, 'Office World', n, { document_number: `OW-${n}` });
	const drafts = [];
	for (const n of ['3000', '4000']) {
		const d = await theirs('POST', 'invoices', { kind: 'invoice', due_date: day(20), ...doc(who.oasis, [line('Study', n, '1', service)]) });
		await go(q, co.at(`/invoices/${d.id}`));
		await press(q, /^Issue$/, 'main');
		await agree(q);
		drafts.push(d);
	}
	await sees(q, /approv/i, 'main');
	await theirs('POST', 'ledger/journals', { date: day(-1), memo: 'Accrual', lines: [{ account: '6200', debit: '50' }, { account: '2500', credit: '50' }] });
	await go(p, co.at('/approvals'));
	await sees(p, 'Office World', 'main');
	await press(p, /^Reject$/, 'main');
	await submit(p);
	await fill(p, { '#apr-reason': 'The receipt is missing' });
	await submit(p);
	await press(p, /^Approve$/, 'main');
	await agree(p);
	await main.locator('[role=tab]').nth(1).click();
	await settle(p);
	await press(p, /^Reject$/, 'main');
	await fill(p, { '#apr-reason': 'Wrong month' });
	await submit(p);
	for (let i = 0; i < 2; i++) (await press(p, /^Approve$/, 'main'), await agree(p));
	const states = await Promise.all(drafts.map(async (d) => (await co('GET', `invoices/${d.id}`)).status));
	assert.ok(states.includes('issued'), states.join());
	await go(q, co.at('/approvals'));
	await sees(q, 'The receipt is missing', 'main');
	await go(q, co.at('/approvals?tab=documents'));
	await fits(q);
	for (const d of drafts) await go(q, co.at(`/invoices/${d.id}`));
});

everyPress(p, ['/approvals', '/settings?tab=ai', () => `/customers/${who.gulf.id}`]);
everyShape(p, 'Exchange', () => ['/approvals', '/settings?tab=einvoicing', '/settings?tab=integrations'].map((x) => co.at(x)));
