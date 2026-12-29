// Goods: the catalogue, price lists, locations and bins, batches and serials, transfers, counts, assemblies, landed costs,
// reordering, marketplace sales, and the till from opening to the Z report.
import { agree, assert, closed, company, day, dismiss, download, everyControl, everyPress, everyShape, expected, fill, fits, go, join, month, open, pick, press, sees, settle, signIn, signUp, submit, test, unfold } from './lib.mjs';
import { DUBAI, bill, contacts, doc, goods } from './seed.mjs';

const p = await signUp('Rashid Al Suwaidi');
const co = await company(p);
const who = await contacts(co);
await co('POST', 'bank/accounts', { name: 'ENBD Current', bank: 'Emirates NBD', opening_balance: '100000' });
const main = p.locator('main');
const dialog = p.locator('dialog[open]').last();
const tab = async (name, scope = main) => (await scope.locator('[role=tab]').filter({ hasText: name }).first().click(), await settle(p));
const item = async (name) => (await co('GET', 'items')).find((i) => i.name === name);

test('items are added: goods in stock, a batch, a serial, a kit and a service', async () => {
	await go(p, co.at('/items'));
	const add = async (fields, tracking) => {
		await press(p, 'New item', 'main');
		await fill(p, fields);
		if (tracking !== undefined) {
			await dialog.locator('label').filter({ has: p.locator('input[type=checkbox]') }).filter({ hasText: /stock/i }).first().locator('input').check();
			if (tracking) (await p.locator('#it-tracking').click(), await p.locator('#it-tracking-list [role=option]').nth(tracking).click());
		}
		await submit(p);
		await closed(p);
	};
	await press(p, 'New item', 'main');
	await submit(p);
	assert.ok(await dialog.locator('[role=alert]').count());
	await dismiss(p);
	const piece = (name, sku, price, cost, more = {}) => ({ '#it-name': name, '#it-type': 'G', '#it-sku': sku, '#it-price': price, '#it-hs': '940520', '#it-cost': cost, '#it-category': 'Shop', ...more });
	await add(piece('Desk lamp', 'LAMP', '200', '80', { '#it-barcode': '6291041500213', '#it-weight': '1.2' }), 0);
	await add(piece('Olive oil', 'OIL', '40', '20', { '#it-hs': '150920' }), 1);
	await add(piece('Coffee machine', 'CM', '1500', '900', { '#it-hs': '851671' }), 2);
	await add({ '#it-name': 'Engineer hour', '#it-type': 'S', '#it-price': '320', '#it-unit': 'HUR' });
	await press(p, 'New item', 'main');
	await fill(p, piece('Gift set', 'GIFT', '260', '0'));
	await dialog.locator('label').filter({ has: p.locator('input[type=checkbox]') }).filter({ hasText: /stock/i }).first().locator('input').check();
	await dialog.locator('button').filter({ hasText: /component/i }).first().click();
	const lamp = await item('Desk lamp');
	await fill(p, { '#it-comp-0': lamp.id, '#it-cq-0': '1', '#it-reorder': '5', '#it-reorder-qty': '10', '#it-lead': '7', '#it-safety': '3', '#it-sup': 'Gulf Paper Trading LLC' });
	await submit(p);
	assert.equal((await co('GET', 'items')).length, 5);
	await fill(p, { 'main input[type=search]': 'lamp' });
	await sees(p, 'Desk lamp', 'main');
	for (const t of ['Goods', 'Services', 'All']) await tab(t);
	await go(p, co.at(`/items?open=${lamp.id}`));
	await tab('Details', dialog);
	await fill(p, { '#it-reorder': '100', '#it-reorder-qty': '50', '#it-sup': 'Gulf Paper Trading LLC' });
	await submit(p);
});

test('a second shop with bins is opened', async () => {
	await go(p, co.at('/inventory?tab=locations'));
	await tab('Locations');
	await press(p, 'New location', 'main');
	await fill(p, { '#loc-name': 'Marina shop', '#loc-code': 'MAR', '#loc-address': 'Marina Walk 3', '#loc-emirate': 'DXB' });
	for (const b of ['A-1', 'A-2', 'B-1']) {
		await fill(p, { 'dialog[open] input[aria-label="New bin"]': b });
		await dialog.locator('input[aria-label="New bin"]').press('Enter');
	}
	await dialog.locator('ul button').last().click();
	await submit(p);
	await sees(p, 'Marina shop', 'main');
	await pick(p, '#stk-default', /Main/);
	await main.locator('button').filter({ hasText: /^Save$/ }).first().click();
	await settle(p);
	if (await p.locator('#stk-expiry-days').count()) {
		await fill(p, { '#stk-expiry-days': '45' });
		await main.locator('button').filter({ hasText: /^Save$/ }).last().click();
		await settle(p);
		await agree(p);
	}
	assert.equal((await co('GET', 'stock/locations')).locations.length, 2);
});

test('stock comes in, is corrected and written down; batches and serials are named', async () => {
	const lamp = await item('Desk lamp');
	await go(p, co.at(`/items?open=${lamp.id}&tab=stock`));
	await tab('Stock', dialog);
	await press(p, 'Opening stock', dialog);
	assert.equal(await p.locator('#mv-in-journal').isChecked(), false, 'the books hold no stock of another app');
	await fill(p, { '#mv-date': day(-60), '#mv-qty': '60', '#mv-cost': '80' });
	await submit(p, dialog.locator('form').first());
	// What was typed is saved: the dialog closes without a question. What is typed and not saved is asked about.
	await p.keyboard.press('Escape');
	await settle(p);
	assert.equal(await p.locator('dialog[open]').count(), 0, 'nothing typed is left');
	// What is typed under one tab waits while the other is looked at.
	await go(p, co.at(`/items?open=${lamp.id}`));
	await fill(p, { '#it-price': '199' });
	await tab('Stock', dialog);
	await press(p, 'Receive stock', dialog);
	await fill(p, { '#mv-qty': '7' });
	await tab('Details', dialog);
	assert.equal(await p.locator('#it-price').inputValue(), '199');
	await tab('Stock', dialog);
	assert.equal(await p.locator('#mv-qty').inputValue(), '7');
	await p.keyboard.press('Escape');
	await sees(p, 'Discard unsaved changes?');
	await agree(p);
	// What someone else saves meanwhile is not undone by the form open here, also after a receipt beside it.
	expected(/409 .*\/items\//);
	await go(p, co.at(`/items?open=${lamp.id}`));
	await fill(p, { '#it-price': '199' });
	await co('PUT', `items/${lamp.id}`, { ...(await co('GET', `items/${lamp.id}`)), description: 'Brass, 45 cm' });
	await tab('Stock', dialog);
	await press(p, 'Receive stock', dialog);
	await fill(p, { '#mv-date': day(-30), '#mv-qty': '20', '#mv-cost': '100' });
	await submit(p, dialog.locator('form').first());
	await tab('Details', dialog);
	await submit(p, dialog.locator('form').last());
	await sees(p, 'Changed by someone else');
	await agree(p);
	const both = await co('GET', `items/${lamp.id}`);
	assert.deepEqual([both.description, Number(both.price), Number(await p.locator('#it-price').inputValue())], ['Brass, 45 cm', 200, 200]);
	// A receipt begun waits while the details are saved.
	await tab('Stock', dialog);
	await press(p, 'Receive stock', dialog);
	await fill(p, { '#mv-qty': '7' });
	await tab('Details', dialog);
	await fill(p, { '#it-desc': 'Brass, 50 cm' });
	await submit(p, dialog.locator('form').last());
	assert.equal(await p.locator('#mv-qty').inputValue(), '7');
	assert.equal((await co('GET', `items/${lamp.id}`)).description, 'Brass, 50 cm');
	await press(p, 'Adjust stock', dialog);
	await fill(p, { '#mv-date': day(-20), '#mv-qty': '-2', '#mv-reason': 'Broken' });
	await submit(p, dialog.locator('form').first());
	// 60 x 80 + 20 x 100 = 6,800 for 80: 85 each.
	await sees(p, '85.00');
	await press(p, 'Stock write-down', dialog);
	await fill(p, { '#mv-date': day(-10), '#mv-qty': '-300', '#mv-reason': 'Out of fashion' });
	await submit(p, dialog.locator('form').first());
	const now = await co('GET', `items/${lamp.id}`);
	assert.equal(Number(now.stock.on_hand), 78);
	// 5 received by mistake: put right to 4, then taken back. The item keeps both with their reasons.
	await press(p, 'Receive stock', dialog);
	await fill(p, { '#mv-date': day(-5), '#mv-qty': '5', '#mv-cost': '90' });
	await submit(p, dialog.locator('form').first());
	await press(p, /^Take back$/, dialog);
	await press(p, 'Correct it', dialog);
	await fill(p, { '#mv-why': 'One was missing', '#mv-qty': '4' });
	await submit(p, dialog.locator('form').first());
	assert.equal(Number((await co('GET', `items/${lamp.id}`)).stock.on_hand), 82);
	await press(p, /^Take back$/, dialog);
	await fill(p, { '#mv-why': 'Meant for another shop' });
	await submit(p, dialog.locator('form').first());
	await sees(p, 'Meant for another shop');
	const back = await co('GET', `items/${lamp.id}`);
	assert.deepEqual([Number(back.stock.on_hand), back.stock.value, back.taken_back.length], [78, now.stock.value, 2]);
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), dialog));
	const oil = await item('Olive oil');
	await go(p, co.at(`/items?open=${oil.id}&tab=stock`));
	await press(p, 'Receive stock', dialog);
	await fill(p, { '#mv-date': day(-20), '#mv-qty': '30', '#mv-cost': '20' });
	await settle(p);
	if (!(await dialog.locator('input[type=date]').nth(1).count())) await press(p, /Add a batch|batch/i, dialog.locator('form').first());
	const lot = dialog.locator('form label').filter({ hasText: /^Batch/ }).locator('input').first();
	await lot.fill('L-24');
	await dialog.locator('form label').filter({ hasText: /^Expiry/ }).locator('input').first().fill(day(20));
	await dialog.locator('form label').filter({ hasText: /^Quantity/ }).last().locator('input').fill('30');
	await submit(p, dialog.locator('form').first());
	await dialog.locator('button[title="Batch history"]').first().click();
	await settle(p);
	await press(p, /^Back$/, dialog);
	const machine = await item('Coffee machine');
	await go(p, co.at(`/items?open=${machine.id}&tab=stock`));
	await press(p, 'Receive stock', dialog);
	await fill(p, { '#mv-date': day(-20), '#mv-qty': '2', '#mv-cost': '900' });
	const code = dialog.locator('form input[aria-label*="erial"], form input[aria-label*="can"]').first();
	for (const s of ['SN-1', 'SN-2']) (await code.fill(s), await code.press('Enter'), await settle(p), await sees(p, s));
	await submit(p, dialog.locator('form').first());
	assert.equal(Number((await co('GET', `items/${machine.id}`)).stock.on_hand), 2);
	assert.equal(Number((await co('GET', `items/${oil.id}`)).stock.on_hand), 30);
});

test('stock moves between the shops, is counted and assembled', async () => {
	const [lamp, gift] = [await item('Desk lamp'), await item('Gift set')];
	await go(p, co.at('/inventory'));
	await tab('Transfers');
	await press(p, 'New transfer', 'main');
	await submit(p);
	await fill(p, { '#tr-item-0': lamp.id, '#tr-qty-0': '10' });
	const to = p.locator('#tr-to');
	await to.selectOption({ label: 'Marina shop' });
	await settle(p);
	if (await p.locator('#tr-bin-0').count()) await pick(p, '#tr-bin-0', 'A-1');
	await press(p, 'Add item');
	await dialog.locator('button[aria-label=Remove]').last().click();
	await fill(p, { '#tr-notes': 'For the weekend' });
	await submit(p);
	await press(p, /^Edit$/, dialog);
	await fill(p, { '#tr-qty-0': '12' });
	await submit(p);
	await fill(p, { '#tr-when': day(-3) });
	await press(p, /^Send$/, dialog);
	await agree(p);
	await fill(p, { '#tr-when': day(-2) });
	await press(p, /^Receive$/, dialog);
	await dismiss(p);
	// Between a Designated Zone and the mainland the movement bears the reference of the FTA, also after it was sent.
	const { locations } = await co('GET', 'stock/locations');
	const shop = locations.find((l) => l.name === 'Marina shop');
	const zone = async (designated_zone) => co('PUT', `stock/locations/${shop.id}`, { ...(await co('GET', 'stock/locations')).locations.find((l) => l.id === shop.id), designated_zone });
	await zone('DZ-0001');
	await go(p, co.at('/inventory'));
	await tab('Transfers');
	await main.locator('ul button, tr button, .list-item').filter({ hasText: 'Marina shop' }).first().click();
	await settle(p);
	await fill(p, { '#tr-ref-late': 'FTA-DZ-7' });
	await press(p, /^Save$/, dialog);
	await dismiss(p);
	assert.equal((await co('GET', 'stock/transfers')).find((x) => x.to_location_id === shop.id).fta_reference, 'FTA-DZ-7');
	await zone(null);
	const there = (await co('GET', `items/${lamp.id}`)).stock;
	assert.ok(Object.values(there.locations).map(Number).includes(12), JSON.stringify(there));
	await tab(/count/i);
	await press(p, 'New stock count', 'main');
	await p.locator('#sc-loc').selectOption({ label: 'Marina shop' });
	await dialog.locator('input[type=radio]').last().check({ force: true });
	await dialog.locator('input[type=radio]').first().check({ force: true });
	await fill(p, { '#sc-date': day(), '#sc-notes': 'Year end' });
	await submit(p);
	await settle(p);
	await dialog.locator('input[aria-label^="Counted"][aria-label*="Desk lamp"]').first().fill('11');
	await press(p, /found/i, dialog);
	await fill(p, { '#sc-f-item': lamp.id, '#sc-f-qty': '1' });
	await dialog.locator('form button').filter({ hasText: /^Cancel$/ }).click();
	await press(p, /^Save$/, dialog);
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), dialog));
	await press(p, 'Submit for approval', dialog);
	await agree(p);
	await press(p, 'Send back', dialog);
	await agree(p, 'Count the back room');
	await press(p, 'Submit for approval', dialog);
	await agree(p);
	await press(p, /^Approve$/, dialog);
	await agree(p);
	await sees(p, /adjustments? recorded/);
	await dismiss(p);
	assert.ok(Object.values((await co('GET', `items/${lamp.id}`)).stock.locations).map(Number).includes(11));
	await tab(/assembl/i);
	await press(p, 'New assembly', 'main');
	await fill(p, { '#as-item': gift.id, '#as-qty': '5', '#as-date': day(), '#as-labour': '25', '#as-notes': 'Holiday sets' });
	await submit(p);
	await dismiss(p);
	const made = await co('GET', `items/${gift.id}`);
	assert.equal(Number(made.stock.on_hand), 5);
	await go(p, co.at('/inventory'));
	await tab(/assembl/i);
	await main.locator('ul button, .list-item').first().click();
	await settle(p);
	await press(p, 'Cancel it', dialog);
	await agree(p);
	await dismiss(p);
	await press(p, 'New assembly', 'main');
	await pick(p, '#as-kind', /dis|apart/i);
	await dismiss(p);
});

test('freight is added to the cost of the goods it brought', async () => {
	await bill(co, 'Falcon Freight', 760, { category: 'other', date: day(-25) });
	await go(p, co.at('/inventory'));
	await tab(/landed/i);
	await press(p, 'New landed cost', 'main');
	await pick(p, '#lc-expense', /Falcon Freight/);
	await press(p, /^Next$/, dialog);
	for (const id of ['#lc-charge', '#lc-method']) (await p.locator(id).click(), await p.locator(`${id}-list [role=option]`).first().click());
	await fill(p, { '#lc-notes': 'By sea' });
	await press(p, /^Next$/, dialog);
	await dialog.locator('form input').first().fill('lamp');
	await press(p, /^Search$/, dialog);
	await dialog.locator('input[type=checkbox]').first().check();
	await press(p, 'Preview', dialog);
	await press(p, 'Add to stock cost', dialog);
	await settle(p);
	await dismiss(p);
	assert.equal((await co('GET', 'stock/landed-costs')).length, 1);
	await main.locator('ul button, .list-item').first().click();
	await settle(p);
	await press(p, 'Cancel it', dialog);
	await agree(p);
	await dismiss(p);
});

test('what runs low is ordered from its supplier, and the value of the stock is reported', async () => {
	await go(p, co.at('/inventory'));
	await tab(/reorder/i);
	await sees(p, 'Desk lamp', 'main');
	if (await p.locator('#stk-other').count()) await fill(p, { '#stk-other': 'Gulf Paper Trading LLC' });
	await main.locator('input[aria-label="To order"]').first().fill('40');
	await press(p, 'Create purchase orders', 'main');
	await agree(p);
	assert.ok(((await co('GET', 'purchase-orders')).items ?? (await co('GET', 'purchase-orders'))).length >= 1);
	await tab(/valu/i);
	await fill(p, { '#val-date': day() });
	await settle(p);
	await sees(p, 'Desk lamp', 'main');
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await tab(/batch|expir|lots/i);
	await fill(p, { '#exp-days': '60' });
	await settle(p);
	await sees(p, 'L-24', 'main');
	for (const f of ['CSV', 'XLSX', 'PDF']) await download(p, () => press(p, new RegExp(`^${f}$`), 'main'));
	await main.locator('button').filter({ hasText: 'L-24' }).first().click();
	await settle(p);
	await dismiss(p);
	await main.locator('form input').last().fill('L-24');
	await main.locator('form button').last().click();
	await settle(p);
	await main.locator('button').filter({ hasText: 'L-24' }).last().click();
	await settle(p);
	await dismiss(p);
});

test('an item is reordered by location and its last levels are taken away', async () => {
	const lamp = await item('Desk lamp');
	await go(p, co.at(`/items?open=${lamp.id}`));
	await unfold(p);
	await press(p, 'Add a location', dialog);
	await press(p, 'Add a location', dialog);
	await dialog.locator('.rule button[aria-label="Remove"]').last().click();
	await fill(p, { '#it-rv-0': '5', '#it-rq-0': '20', '#it-lead': '7' });
	await submit(p);
	const [level] = (await co('GET', `items/${lamp.id}`)).reorder;
	assert.deepEqual([Number(level.level), Number(level.quantity)], [5, 20]);
	await co('PUT', `items/${lamp.id}`, { ...(await co('GET', `items/${lamp.id}`)), reorder: [] });
});

test('a price list gives partners less, by quantity and dates', async () => {
	const lamp = await item('Desk lamp');
	await go(p, co.at('/items/price-lists'));
	await everyControl(p, co.at('/items/price-lists'));
	const list = await co('POST', 'price-lists', { name: 'Trade partners', currency: 'AED', percent: '-10', valid_from: month(-1), items: [{ item_id: lamp.id, min_quantity: '10', price: '150' }] });
	await co('PUT', `customers/${who.oasis.id}`, { ...(await co('GET', `customers/${who.oasis.id}`)), price_list_id: list.id, credit: undefined, overpaid: undefined });
	await go(p, co.at('/invoices/new'));
	await fill(p, { '#inv-customer': who.oasis.id, '#l0-item': lamp.id });
	await settle(p, 300);
	assert.equal(Number(await p.locator('#l0-price').inputValue()), 180);
	await fill(p, { '#l0-qty': '10' });
	await p.locator('#l0-qty').blur();
	await settle(p, 500);
	assert.equal(Number(await p.locator('#l0-price').inputValue()), 150);
});

test('of two people on one record the second is told, keeps what was typed and loads the present one on a click', async () => {
	expected(/409 .*\/price-lists\//);
	const list = await co('POST', 'price-lists', { name: 'Two people', currency: 'AED', percent: '-10' });
	await go(p, co.at('/items/price-lists'));
	await press(p, 'Edit', main.locator('li').filter({ hasText: 'Two people' }));
	await fill(p, { '#pl-name': 'Two people, renamed' });
	await co('PUT', `price-lists/${list.id}`, { name: 'Two people', currency: 'AED', percent: '-5' }); // the other one was first
	await submit(p);
	await sees(p, 'Changed by someone else');
	await press(p, 'Cancel');
	assert.equal(await p.locator('#pl-name').inputValue(), 'Two people, renamed');
	await submit(p);
	await press(p, 'Load the present version');
	assert.deepEqual([await p.locator('#pl-name').inputValue(), Number(await p.locator('#pl-percent').inputValue())], ['Two people', -5]);
	await fill(p, { '#pl-name': 'Two people, renamed' });
	await submit(p);
	await closed(p);
	const saved = await co('GET', `price-lists/${list.id}`);
	assert.deepEqual([saved.name, Number(saved.percent)], ['Two people, renamed', -5]);
});

test('batches and serials are picked when goods go out', async () => {
	const [oil, machine] = [await item('Olive oil'), await item('Coffee machine')];
	const order = await co('POST', 'sales-orders', doc(who.gulf, [goods(oil, '40', '4'), goods(machine, '1500', '1')]));
	await co('POST', `sales-orders/${order.id}/status`, { status: 'confirmed' });
	await go(p, co.at(`/orders/${order.id}`));
	await press(p, /^Deliver$/, 'main');
	const suggest = dialog.locator('button').filter({ hasText: 'Suggest' });
	for (let i = 0; i < (await suggest.count()); i++) (await suggest.nth(i).click(), await settle(p));
	await sees(p, 'All assigned');
	await submit(p);
	await agree(p);
	assert.equal(Number((await co('GET', `items/${machine.id}`)).stock.on_hand), 1);
	await go(p, co.at('/invoices/new'));
	await fill(p, { '#inv-customer': who.gulf.id, '#l0-item': oil.id });
	await settle(p);
	const scan = main.locator('input[aria-label*="Scan a barcode"]');
	await scan.fill('6291041500213');
	await scan.press('Enter');
	await settle(p);
	assert.equal(await p.locator('#l1-desc, #l0-desc').count(), 2);
	// A batch twice is two of it; a serial number counts once.
	for (const code of ['L-24', 'L-24', 'SN-2', 'SN-2', 'NOPE-2']) (await scan.fill(code), await scan.press('Enter'), await settle(p));
	await sees(p, 'No item with the code NOPE-2');
	assert.equal(Number(await p.locator('#l0-qty').inputValue()), 3);
	assert.equal(Number(await p.locator('#l2-qty').inputValue()), 1);
});

test('the till opens, sells for cash, card and points, takes a return and closes on its count', async () => {
	await go(p, co.at('/pos/sessions'));
	await fill(p, { '#pos-prefix': 'POS-', '#pos-max': '10' });
	await press(p, 'Add a currency', 'main');
	await fill(p, { 'main input[aria-label=Currency]': 'USD', 'main input[aria-label="Rate (AED)"]': '3.6725' });
	for (const width of [390, 768, 1280, 1920]) {
		await p.setViewportSize({ width, height: 1000 });
		assert.ok(await main.locator('input[aria-label="Rate (AED)"]').first().evaluate((i) => i.scrollWidth <= i.clientWidth), `the rate is readable at ${width} px`);
	}
	await p.setViewportSize({ width: 1440, height: 1000 });
	await press(p, 'Add a register', 'main');
	await fill(p, { 'main input[aria-label="Register name"]': 'Front counter' });
	await main.locator('label').filter({ hasText: 'Loyalty points' }).locator('input').check();
	await fill(p, { '#loy-earn': '1', '#loy-value': '0.05', '#loy-expiry': '12' });
	await submit(p, main.locator('form').first());
	await co('POST', 'customers', { kind: 'individual', name: 'Maryam Ali', phone: '+971501110022', address: DUBAI });
	await go(p, co.at('/pos'));
	await fill(p, { '#pos-float': '500', '#pos-register': 'Front counter' });
	await press(p, 'Open register');
	const add = async (name) => (await p.locator('button').filter({ hasText: name }).first().click(), await settle(p, 60));
	const pay = async () => (await p.locator('aside button.primary, button.primary').filter({ hasText: /pay|charge/i }).first().click(), await settle(p));
	await fill(p, { 'input[type=search]': '6291041500213' });
	await p.locator('input[type=search]').first().press('Enter');
	await settle(p);
	await add('Desk lamp');
	await p.locator('button[aria-label="One more"]').first().click();
	await p.locator('button[aria-label="One less"]').first().click();
	await p.locator('input[aria-label="Line discount %"]').first().fill('10');
	await add('Coffee machine');
	const serial = dialog.locator('input[aria-label="Serial number"]');
	if (await serial.count()) (await serial.fill('SN-2'), await submit(p));
	await p.locator('button[aria-label=Remove]').last().click();
	await press(p, 'Change', p.locator('body'));
	await fill(p, { 'dialog[open] input[type=search]': 'Maryam' });
	await dialog.locator('button').filter({ hasText: 'Maryam Ali' }).click();
	await settle(p);
	await pay();
	// Two lamps at 200 less 10% and VAT: 378.
	await sees(p, '378.00');
	await press(p, 'All by card');
	await press(p, 'Exact cash');
	await fill(p, { '#pay-card': '78', '#pay-cash': '400' });
	await sees(p, '100.00');
	await press(p, 'Complete sale');
	await sees(p, 'POS-');
	await press(p, 'Print receipt');
	await press(p, 'New sale');
	await add('Desk lamp');
	await press(p, 'Change', p.locator('body'));
	await fill(p, { 'dialog[open] input[type=search]': 'Maryam' });
	await dialog.locator('button').filter({ hasText: 'Maryam Ali' }).click();
	await settle(p);
	await pay();
	// 5 dirhams in points, 50 dollars (183.63) and 30 in cash: 8.63 back.
	await fill(p, { '#pay-points': '5', '#pay-fx': 'USD', '#pay-fx-amount': '50', '#pay-cash': '30' });
	await sees(p, '8.63');
	await unfold(p);
	await press(p, 'Complete sale');
	await press(p, 'New sale');
	const usd = p.locator('[role=tab]').filter({ hasText: 'USD' });
	if (await usd.count()) {
		await usd.click();
		await add('Desk lamp');
		await p.locator('button').filter({ hasText: /^Clear$/ }).click();
		await agree(p);
		await p.locator('[role=tab]').filter({ hasText: 'AED' }).click();
	}
	await p.locator('button[aria-label=Refund]').click();
	await settle(p);
	await dialog.locator('button').filter({ hasText: 'POS-' }).last().click();
	await settle(p);
	await dialog.locator('input[aria-label^="Return"]').first().fill('1');
	await settle(p, 400);
	await dialog.locator('[role=tab]').first().click();
	await fill(p, { '#refund-reason': 'Too bright' });
	await settle(p, 400);
	await press(p, /^Refund /, dialog);
	await settle(p, 400);
	await dismiss(p);
	for (const [t, amount, why] of [['Cash in', '100', 'Change'], ['Cash out', '40', 'Water']]) {
		await p.locator('button[aria-label="Cash in or out"]').click();
		await dialog.locator('[role=tab]').filter({ hasText: t }).click();
		await fill(p, { '#mv-amount': amount, '#mv-reason': why });
		await submit(p);
		await dismiss(p);
	}
	await p.locator('button[aria-label="Receipt printer"]').click();
	await settle(p);
	for (let i = 0; i < 4; i++) {
		await p.locator('#printer-transport').click();
		await p.locator('#printer-transport-list [role=option]').nth(i).click({ timeout: 800 }).catch(() => p.keyboard.press('Escape'));
		if (!(await p.locator('dialog[open]').count())) await p.locator('button[aria-label="Receipt printer"]').click();
		for (const b of await dialog.locator('label input[type=checkbox]').all()) await b.click();
	}
	await dismiss(p);
	// The camera is the browser's own test picture; what a reader finds in it is played. Without a reader the code is typed.
	await p.locator('button[aria-label="Scan with the camera"]').click();
	await dialog.locator('form input').fill('6291041500213');
	await submit(p);
	await sees(p, '210.00', 'aside');
	await p.evaluate(() => (window.BarcodeDetector = class { detect = async () => [{ rawValue: '6291041500213' }]; }));
	await p.locator('button[aria-label="Scan with the camera"]').click();
	await sees(p, '420.00', 'aside');
	await p.locator('button').filter({ hasText: /^Clear$/ }).click();
	await dismiss(p);
	await p.locator('button[aria-label="Close register"]').click();
	await settle(p);
	await download(p, () => press(p, 'X report', dialog));
	for (const f of await dialog.locator('input[id^=close-]').all()) if ((await f.getAttribute('id')) !== 'close-note') await f.fill('500');
	await settle(p);
	if (await p.locator('#close-note').count()) await fill(p, { '#close-note': 'Counted twice' });
	await submit(p);
	await agree(p);
	await settle(p);
	await download(p, () => press(p, 'Z report', p.locator('body')));
	const sessions = await co('GET', 'pos/sessions');
	assert.equal((sessions.items ?? sessions)[0].status, 'closed');
	await go(p, co.at('/pos/sessions'));
	await main.locator('button[aria-label^="Z report"]').first().click();
	await settle(p);
});

test('a sale made without the network waits, is sent when it is back, and a refused one is dropped', async () => {
	await go(p, co.at('/pos'));
	await fill(p, { '#pos-float': '100', '#pos-register': 'Front counter' });
	await press(p, 'Open register');
	const sell = async (first) => {
		await first();
		await p.locator('button').filter({ hasText: 'Desk lamp' }).first().click();
		await p.locator('button.primary').filter({ hasText: /^\s*Pay/ }).first().click();
		await dialog.locator('button').filter({ hasText: 'Exact cash' }).click();
		await dialog.locator('button').filter({ hasText: 'Complete sale' }).click();
		await dialog.locator('button').filter({ hasText: 'New sale' }).click();
	};
	await sell(async () => p.context().setOffline(true));
	const waits = p.locator('button.sync');
	await sees(p, '1 waiting');
	// The server refuses the sale when it is sent: a manager drops it with a trace.
	const refuse = (r) => (r.request().method() === 'POST' ? r.fulfill({ status: 422, json: { error: 'validation', message: 'Invalid', fields: { lines: 'invalid' } } }) : r.fallback());
	await p.route(/\/pos\/sales$/, refuse);
	expected(/422 POST .*pos\/sales/);
	await p.context().setOffline(false);
	await p.waitForFunction(() => document.querySelector('button.sync.danger'));
	p.busy = 0;
	await p.unroute(/\/pos\/sales$/, refuse);
	await waits.click();
	await press(p, 'Drop the refused sale', dialog);
	await sees(p, 'Dropped by a manager');
	await dismiss(p);
	assert.equal(await waits.count(), 0);
	// The next one goes out as soon as the network is back.
	const before = (await co('GET', 'pos')).session.report.sales;
	await sell(async () => p.context().setOffline(true));
	await sees(p, '1 waiting');
	await p.context().setOffline(false);
	await waits.waitFor({ state: 'detached' });
	p.busy = 0;
	assert.equal((await co('GET', 'pos')).session.report.sales, before + 1);
});

test('codes, serial numbers and unknown codes are typed or scanned at the till', async () => {
	await go(p, co.at('/pos'));
	const search = p.locator('input[type=search]').first();
	const code = async (text) => (await search.fill(text), await search.press('Enter'), await settle(p, 200));
	await code('NOPE-1');
	await sees(p, 'No item with the code NOPE-1');
	await code('L-24');
	await sees(p, 'L-24');
	await code('L-24');
	await sees(p, 'L-24 × 2');
	for (let i = 0; i < 2; i++) await p.locator('button[aria-label="One less"]').first().click();
	await code('SN-2');
	await code('SN-2');
	await sees(p, 'SN-2 is already listed.');
	await p.locator('button[aria-label="One more"]').first().click();
	await fill(p, { 'dialog[open] input[aria-label="Serial number"]': 'SN-9' });
	await submit(p);
	await sees(p, 'SN-9');
	await press(p, /^Clear$/, p.locator('body'));
	// Two in a row, the second before the first is looked up.
	for (const s of ['L-24', 'SN-2']) (await search.fill(s), await search.press('Enter'));
	await sees(p, /L-24[\s\S]*SN-2|SN-2[\s\S]*L-24/, 'aside');
	await press(p, /^Clear$/, p.locator('body'));
});

test('a card goes to the terminal first; what it took and no sale shows is used, paid back or closed with a reason', async () => {
	const at = (path) => (url) => url.pathname === `/api/companies/${co.id}/pos${path}`;
	const terminal = { install: 'i1', id: 't1', name: 'Counter terminal', refunds: true, currencies: ['AED'] };
	const [asked, sold] = [[], []];
	const number = (await co('GET', 'pos')).session.documents.find((d) => d.kind === 'invoice').number;
	const real = await co('GET', `pos/sales?number=${number}`);
	// The terminal's answers in turn; a payment by a terminal plugin is stood in for up to the request of the till.
	const answers = [{ status: 'pending' }, { status: 'pending' }, { status: 'cancelled' }, { status: 'approved', amount: '100.00', card: '**** 4242' }, { status: 'approved' }];
	const op = (id, kind) => ({ id, kind, install: 'i1', terminal: 't1', amount: '210.00', currency: 'AED', sale_id: null, approval: null, at: new Date().toISOString(), tx: { status: 'approved', transaction_id: id, reference: 'R1', card: '**** 1111' }, used_by: null });
	let unused = [];
	await p.route(at('/terminals'), (r) => r.fulfill({ json: [terminal] }));
	await p.route((url) => url.pathname.includes(`${co.id}/pos/terminal/`), (r) => {
		const body = r.request().postDataJSON();
		asked.push({ to: r.request().url().split('/').pop(), ...body });
		return r.fulfill({ json: { transaction_id: 'x1', ...(answers.shift() ?? { status: 'approved' }), operation: body.operation } });
	});
	await p.route(at('/sales'), (r) => (r.request().method() === 'POST' && !r.request().postDataJSON().preview ? (sold.push(r.request().postDataJSON()), r.fulfill({ json: real })) : r.fallback()));
	await p.route(at(''), async (r) => {
		const answer = await r.fetch();
		const state = await answer.json();
		if (state.session) state.session.report.unused_approvals = unused;
		return r.fulfill({ response: answer, json: state });
	});
	await go(p, co.at('/pos'));
	const lamp = () => p.locator('button').filter({ hasText: 'Desk lamp' }).first().click();
	const pay = async () => (await p.locator('button.primary').filter({ hasText: /^\s*Pay/ }).first().click(), await settle(p));
	await lamp();
	await pay();
	await press(p, 'All by card');
	await dialog.locator('button').filter({ hasText: 'Complete sale' }).click();
	await sees(p, 'Waiting for the card');
	await dialog.locator('[role=status] button').filter({ hasText: 'Cancel' }).click();
	await dialog.locator('.alert.danger').filter({ hasText: 'Cancelled on the terminal' }).first().waitFor({ timeout: 9000 });
	await press(p, 'Complete sale');
	await sees(p, 'approved AED 100.00; AED 110.00 is still to pay');
	await press(p, 'Complete sale');
	await sees(p, number);
	assert.deepEqual(asked.map((x) => [x.to, x.amount]), [['sale', '210.00'], ['cancel', undefined], ['status', undefined], ['sale', '210.00'], ['sale', '110.00']]);
	assert.deepEqual(sold[0].payments.map((x) => [x.method, x.amount, x.terminal.operation]), [['card', '100.00', asked[3].operation], ['card', '110.00', asked[4].operation]]);
	await press(p, 'New sale');

	// Two approvals no sale shows: one is paid back, the other pays the cart; a refund is only listed.
	unused = [op('a1', 'sale'), op('a2', 'sale'), op('a3', 'refund')];
	await go(p, co.at('/pos'));
	await sees(p, 'Counter terminal');
	unused = unused.slice(1);
	await press(p, 'Refund to card', dialog);
	assert.equal(asked.at(-1).approval, 'a1');
	await dismiss(p);
	await lamp();
	await p.locator('button[aria-label="Close register"]').click();
	await settle(p);
	await press(p, 'Show them', dialog);
	await press(p, 'Use for the current sale', p.locator('body'));
	await press(p, 'Complete sale', p.locator('body'));
	await sees(p, 'New sale');
	assert.deepEqual(sold[1].payments, [{ method: 'card', amount: '210.00', terminal: { operation: 'a2' } }]);
	await dismiss(p);

	// A sale paid on that terminal goes back to its card.
	const back = [];
	await p.route(at(`/sales/${real.document.id}`), (r) => r.fulfill({ json: { ...real, cards: [{ install: 'i1', terminal: 't1', transaction_id: 'x1', amount: '210.00', left: '210.00' }] } }));
	await p.route(at(`/sales/${real.document.id}/refund`), (r) => (r.request().postDataJSON().preview ? r.fallback() : (back.push(r.request().postDataJSON()), r.fulfill({ json: real }))));
	await p.locator('button[aria-label=Refund]').click();
	await settle(p);
	await fill(p, { 'dialog[open] input[aria-label="Receipt number"]': 'POS-NONE' });
	await press(p, 'Find', dialog);
	await sees(p, 'No point of sale receipt has this number.');
	await dialog.locator('button').filter({ hasText: number }).first().click();
	await settle(p);
	await dialog.locator('button').filter({ hasText: /^All$/ }).first().click();
	await dialog.locator('[role=tab]').filter({ hasText: 'Card' }).click();
	await settle(p, 400);
	await press(p, /^Refund AED.210\.00/, dialog);
	await sees(p, 'New sale');
	assert.deepEqual(back.map((x) => [x.method, x.terminals]), [['card', [{ operation: asked.at(-1).operation }]]]);
	await dismiss(p);
	await p.unrouteAll();

	await go(p, co.at('/pos'));
	await p.locator('button[aria-label="Close register"]').click();
	await settle(p);
	const { report } = (await co('GET', 'pos')).session;
	await fill(p, { '#close-counted': String(Number(report.expected_cash) - 3), '#close-note': 'Three dirhams short' });
	await sees(p, '3.00');
	await submit(p);
	await agree(p);
	const [closed] = (await co('GET', 'pos/sessions')).items ?? (await co('GET', 'pos/sessions'));
	assert.equal(closed.status, 'closed');
	await dismiss(p);
});

// Another shop with a till of its own, in a browser that keeps the app for the hours without a network.
const uae = day();
let till, shop, soap;
const tile = (name) => till.locator('button.tile').filter({ hasText: name });
const quantity = (n) => till.locator('aside input[aria-label=Quantity]').last().fill(n);
/** Takes the money for the cart: exact cash, or what `money` fills in. */
const cashUp = async (money) => {
	await till.locator('aside button.primary').filter({ hasText: /^\s*Pay/ }).click();
	const box = till.locator('dialog[open]').last();
	if (money) await fill(till, money);
	else await box.locator('button').filter({ hasText: 'Exact cash' }).click();
	await box.locator('button').filter({ hasText: 'Complete sale' }).click();
	await box.locator('button').filter({ hasText: 'New sale' }).click();
};
const register = async (name, float = '200') => {
	await go(till, shop.at('/pos'));
	await fill(till, { '#pos-float': float, '#pos-register': name });
	await press(till, 'Open register');
};
const closeWith = async (counted) => {
	await till.locator('button[aria-label="Close register"]').click();
	await fill(till, counted);
};
const session = async () => (await shop('GET', 'pos')).session;
const synced = () => till.locator('button.sync').waitFor({ state: 'detached' });

test('a till without the network sells ten at the price of ten, keeps the sale over a reload and sends it as printed', async () => {
	till = await open({ serviceWorkers: 'allow' });
	till.person = p.person;
	await go(till, '/login');
	await signIn(till);
	shop = await company(p, { legal_name: 'Corner Shop LLC', legal_id: '7654399', trn: '100555444300003' });
	const piece = (name, price) => shop('POST', 'items', { name, item_type: 'G', unit_code: 'H87', tax_category: 'S', currency: 'AED', hs_code: '340111', price });
	soap = await piece('Olive soap', '10');
	await piece('Bath towel', '100');
	const list = (name, currency, prices) => shop('POST', 'price-lists', { name, currency, items: prices.map(([min_quantity, price]) => ({ item_id: soap.id, min_quantity, price })) });
	const kiosk = await list('Kiosk', 'AED', [['1', '9'], ['10', '8']]);
	const dollars = await list('By the box', 'USD', [['5', '2']]);
	await shop('PUT', 'pos/settings', {
		prefix: 'POS-', cashier_max_discount: '0', cashier_refunds: false, currencies: [{ code: 'EUR', rate: '4', date: uae }],
		registers: [{ name: 'Counter' }, { name: 'Kiosk', price_list_id: kiosk.id }, { name: 'Boxes', price_list_id: dollars.id }]
	});
	await register('Kiosk');
	await till.evaluate(() => navigator.serviceWorker.ready.then(() => 0));
	// One is 9.45 with its VAT, ten are 84.00.
	await sees(till, '9.45', 'main');
	await till.context().setOffline(true);
	await tile('Olive soap').click();
	await quantity('10');
	await sees(till, '84.00', 'aside');
	await cashUp();
	await sees(till, '1 waiting');
	await till.reload();
	await sees(till, '1 waiting');
	await sees(till, 'Olive soap');
	// After a reload this browser may not say when the network is back: then the till tries every 30 seconds, or when told to.
	await till.context().setOffline(false);
	const quick = { timeout: 2000 }; // it may go by itself at any moment
	await till.locator('button.sync').click(quick).catch(() => {});
	await till.locator('dialog[open] button').filter({ hasText: 'Send now' }).click(quick).catch(() => {});
	await dismiss(till);
	await synced();
	await settle(till);
	assert.equal(await till.locator('dialog[open]').count(), 0, 'the log closed while it sends stays closed');
	const { report, documents } = await session();
	assert.deepEqual([documents[0].total, report.offline, report.conflicts], ['84.00', 1, 0]);
	await closeWith({ '#close-counted': '284' });
	await submit(till);
	assert.equal(await session(), null);
});

test('euros taken without the network keep the rate on the receipt; the count of the drawer agrees', async () => {
	await register('Counter');
	await till.context().setOffline(true);
	const settings = (await shop('GET', 'pos')).settings;
	await shop('PUT', 'pos/settings', { ...settings, currencies: [{ code: 'EUR', rate: '4.1', date: uae }] });
	await tile('Bath towel').click();
	// 105.00 of 30 euros at 4: 15.00 back.
	await cashUp({ '#pay-fx': 'EUR', '#pay-fx-amount': '30' });
	await sees(till, '1 waiting');
	await till.context().setOffline(false);
	await synced();
	await settle(till);
	await closeWith({ '#close-counted': '185', '#close-EUR': '30' });
	await sees(till, /Difference\s*AED\s?0\.00/, 'dialog[open]');
	await submit(till);
	const [last] = (await shop('GET', 'pos/sessions')).items ?? (await shop('GET', 'pos/sessions'));
	assert.deepEqual([last.status, Number(last.difference)], ['closed', 0]);
});

test('a refund waits for its amount, and a session closed with a filled cart leaves the next one nothing', async () => {
	await register('Kiosk');
	await tile('Olive soap').click();
	await quantity('10');
	await cashUp();
	await settle(till);
	await till.locator('button[aria-label=Refund]').click();
	const box = till.locator('dialog[open]').last();
	await box.locator('button').filter({ hasText: 'POS-' }).first().click();
	const sent = [];
	await till.route(/\/refund$/, async (r) => {
		sent.push(!!r.request().postDataJSON().preview);
		if (sent.length === 1) await new Promise((done) => setTimeout(done, 1500));
		await r.continue();
	});
	await box.locator('input[aria-label^="Return"]').fill('1');
	const pay = box.locator('button.block');
	await pay.click({ timeout: 700 }).catch(() => {});
	assert.ok(!sent.includes(false), 'nothing is paid back before the server said how much');
	await sees(till, 'Refund AED 8.40', pay);
	await pay.click();
	await settle(till);
	await till.unrouteAll();
	assert.equal(Number((await session()).report.refunded), 8.4);
	await dismiss(till);
	await tile('Bath towel').click();
	await closeWith({ '#close-counted': '275.60' });
	await submit(till);
	await fill(till, { '#pos-float': '200', '#pos-register': 'Kiosk' });
	await press(till, 'Open register');
	await sees(till, 'Olive soap');
	assert.equal(await till.locator('aside .line').count(), 0, 'the cart is empty');
	await closeWith({ '#close-counted': '200' });
	await submit(till);
});

test('a register whose prices could not be read sells nothing; then it sells at its own', async () => {
	await go(till, shop.at('/pos'));
	await till.route(/\/pos\/items$/, (r) => r.abort());
	await fill(till, { '#pos-float': '0', '#pos-register': 'Kiosk' });
	await press(till, 'Open register');
	await sees(till, 'The prices of this register have not been read yet');
	assert.equal(await till.locator('button.tile').count(), 0);
	await till.unrouteAll();
	await till.context().setOffline(true);
	await till.context().setOffline(false);
	await sees(till, '9.45', tile('Olive soap'));
	await closeWith({ '#close-counted': '0' });
	await submit(till);
});

test('a quantity whose price is in another currency is not sold', async () => {
	await register('Boxes', '0');
	await tile('Olive soap').click();
	const pay = till.locator('aside button.primary').filter({ hasText: /^\s*Pay/ });
	assert.ok(await pay.isEnabled());
	await quantity('5');
	await sees(till, 'This item has no price in AED.', 'aside');
	assert.ok(await pay.isDisabled());
	await quantity('4');
	assert.ok(await pay.isEnabled());
	await till.locator('button').filter({ hasText: /^Clear$/ }).click();
});

test('every control of the till is on the screen of a phone, in both directions', async () => {
	/** Controls that are drawn, belong to nothing that scrolls sideways, and reach outside the window. */
	const outside = () => till.evaluate(() => [...document.querySelectorAll('.pos button, .pos a, .pos input, dialog[open] button, dialog[open] input')].filter((e) => {
		const r = e.getBoundingClientRect();
		const scrolls = (x) => x && (/auto|scroll/.test(getComputedStyle(x).overflowX) && x.scrollWidth > x.clientWidth ? true : scrolls(x.parentElement));
		return r.width && (r.left < -0.5 || r.right > innerWidth + 0.5) && !scrolls(e.parentElement);
	}).map((e) => e.getAttribute('aria-label') || e.textContent.trim()));
	try {
		for (const locale of ['en', 'ar']) {
			await till.evaluate((l) => localStorage.setItem('locale', l), locale);
			for (const width of [360, 390, 430]) {
				await till.setViewportSize({ width, height: 800 });
				await go(till, shop.at('/pos'));
				await tile('Bath towel').click();
				assert.deepEqual(await outside(), [], `${locale} ${width}`);
				await till.locator('.cartbar').click();
				await till.locator('aside .line').waitFor();
				assert.deepEqual(await outside(), [], `the cart, ${locale} ${width}`);
				await till.locator('aside button.primary').click();
				await till.locator('#pay-cash').waitFor();
				assert.deepEqual(await outside(), [], `paying, ${locale} ${width}`);
				await dismiss(till);
			}
		}
	} finally {
		await till.evaluate(() => localStorage.setItem('locale', 'en'));
		await till.setViewportSize({ width: 1440, height: 1000 });
	}
});

test('a cashier reaches the till and nothing else', async () => {
	const q = await join(p, co, 'Noura Cashier', 'cashier');
	await q.waitForURL(/\/pos/);
	await go(q, co.at('/invoices'));
	await q.waitForURL(/\/pos/);
	assert.ok(await q.locator('#pos-float').isVisible(), 'the till is theirs to open');
	await fits(q);
});

test('sales of a marketplace are imported from its report', async () => {
	await go(p, co.at('/marketplaces'));
	await everyControl(p, co.at('/marketplaces'));
	const csv = `Order ID,Date,SKU,Title,Quantity,Price,Commission,Total\nN-1,${day(-3)},LAMP,Desk lamp,1,210,-21,189\nN-2,${day(-2)},LAMP,Desk lamp,2,420,-42,378\n`;
	const file = main.locator('input[type=file]').first();
	if (await file.count()) {
		await file.setInputFiles({ name: 'noon.csv', mimeType: 'text/csv', buffer: Buffer.from(csv) });
		await settle(p, 400);
	}
});

test('each view of the stock and each item fits the screen', async () => {
	await go(p, co.at('/inventory'));
	for (const t of await main.locator('[role=tab]').allInnerTexts()) (await tab(t.replace(/\d+/g, '').trim()), await fits(p, t));
	for (const name of ['Desk lamp', 'Olive oil', 'Coffee machine']) (await go(p, co.at(`/items?open=${(await item(name)).id}&tab=stock`)), await fits(p, name));
});
everyPress(p, ['/items', '/inventory', '/pos/sessions']);

everyShape(p, 'Stock', () => ['/items', '/items/price-lists', '/inventory', '/pos', '/pos/sessions', '/marketplaces'].map((x) => co.at(x)));
