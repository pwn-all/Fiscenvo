// Ordinary business of a Dubai trading and services company, put in through the API, dated from today.
import { day, month, monthEnd, year } from './lib.mjs';

export const IBAN = 'AE070331234567890123456';
/** Another valid UAE IBAN for each number. */
export const iban = (n) => {
	const account = `033${String(n).padStart(16, '0')}`;
	return `AE${String(98n - (BigInt(`${account}101400`) % 97n)).padStart(2, '0')}${account}`;
};
export const DUBAI = { street: 'Al Wasl Road', city: 'Dubai', emirate: 'DXB', country: 'AE' };
export const line = (description, unit_price, quantity = '1', more = {}) => ({ description, item_type: 'S', quantity, unit_code: 'C62', unit_price, tax_category: 'S', ...more });
export const goods = (item, unit_price, quantity = '1', more = {}) => line(item.name, unit_price, quantity, { item_id: item.id, item_type: 'G', hs_code: item.hs_code, unit_code: 'H87', ...more });
export const doc = (customer, lines, more = {}) => ({ customer_id: customer.id, issue_date: day(), currency: 'AED', payment_means: '30', transaction_flags: '00000000', lines, ...more });

export async function invoice(co, customer, lines, more = {}) {
	const draft = await co('POST', 'invoices', { kind: 'invoice', due_date: more.issue_date ? undefined : day(30), ...doc(customer, lines, more) });
	return co('POST', `invoices/${draft.id}/issue`, {});
}
export const bill = (co, supplier_name, net, more = {}) =>
	co('POST', 'expenses', {
		date: day(-10), supplier_name, supplier_trn: '100555666700003', supplier_country: 'AE', document_number: `${supplier_name.slice(0, 3).toUpperCase()}-${net}-${more.date ?? ''}`, description: `${supplier_name} services`,
		category: 'other', currency: 'AED', net_amount: String(net), vat_amount: (net * 0.05).toFixed(2), treatment: 'standard', recoverable_percent: '100', payment_method: 'bank_transfer', ...more
	});

/** Two customers in the UAE and one abroad, two suppliers. */
export async function contacts(co) {
	const customer = (name, trn, email) => co('POST', 'customers', { kind: 'business', name, legal_name: name, trn, email, address: DUBAI });
	return {
		oasis: await customer('Oasis Retail LLC', '100765432100003', 'ap@oasis.example.com'),
		gulf: await customer('Gulf Interiors FZE', '100222333400003', 'pay@gulf.example.com'),
		bavaria: await co('POST', 'customers', { kind: 'business', name: 'Bavaria Technik GmbH', legal_name: 'Bavaria Technik GmbH', address: { street: 'Leopoldstr. 1', city: 'Munich', region: 'Bavaria', country: 'DE' } }),
		paper: await co('POST', 'suppliers', { name: 'Gulf Paper Trading LLC', trn: '100222333444003', email: 'orders@gulfpaper.example.com', iban: IBAN, payment_terms: { days: 30 }, address: DUBAI }),
		print: await co('POST', 'suppliers', { name: 'Print House LLC', trn: '100222333555003', email: 'pay@print.example.com', iban: 'AE290330000012345678901', address: DUBAI })
	};
}
export async function accounts(co) {
	const add = (body) => co('POST', 'bank/accounts', body);
	return {
		enbd: await add({ name: 'ENBD Current', bank: 'Emirates NBD', iban: 'AE250260001015333439601', opening_balance: '250000', opening_date: `${year(-1)}-01-01` }),
		wio: await add({ name: 'Wio USD', bank: 'Wio Bank', iban: 'AE950860000009876543210', currency: 'USD', exchange_rate: '3.6725', opening_balance: '10000', opening_date: `${year(-1)}-01-01` }),
		cash: await add({ name: 'Office petty cash', kind: 'cash', custodian: 'Priya Nair' }),
		card: await add({ name: 'Corporate Visa', kind: 'card', bank: 'Emirates NBD' })
	};
}
export async function catalogue(co) {
	const item = (body) => co('POST', 'items', { item_type: 'G', unit_code: 'H87', tax_category: 'S', currency: 'AED', hs_code: '940520', ...body });
	const lamp = await item({ name: 'Desk lamp', sku: 'LAMP', barcode: '6291041500213', price: '200', cost: '80', track_stock: true });
	const mug = await item({ name: 'Coffee mug', sku: 'MUG', price: '50', cost: '15', hs_code: '691200', track_stock: true });
	const hour = await item({ name: 'Engineer hour', sku: 'ENG', item_type: 'S', unit_code: 'HUR', hs_code: undefined, price: '320' });
	await co('POST', `items/${lamp.id}/movements`, { kind: 'opening', date: day(-200), quantity: '60', unit_cost: '80' });
	await co('POST', `items/${mug.id}/movements`, { kind: 'opening', date: day(-200), quantity: '100', unit_cost: '15' });
	return { lamp, mug, hour };
}
export const employee = (name, person_id, basic, more = {}) => ({
	name, nationality: 'IN', person_id, joining_date: `${year(-3)}-03-01`, designation: 'Technician', department: 'Operations', routing_code: '302620101', iban: IBAN,
	basic: String(basic), housing: '2000', transport: '500', other_allowances: '0', ...more
});

/** A year of it: sales and payments, purchases, a statement, two employees with paid months. */
export async function business(co) {
	const who = await contacts(co);
	const bank = await accounts(co);
	const items = await catalogue(co);
	const invoices = [];
	for (let m = -11; m <= 0; m++) {
		const date = m ? month(m).slice(0, 8) + '05' : month(0);
		const sale = await invoice(co, m % 2 ? who.oasis : who.gulf, [line('Fit-out consultancy', String(20000 + m * 500)), goods(items.lamp, '200', '2')], { issue_date: date, due_date: m ? monthEnd(m) : day(20) });
		if (m < -1) await co('POST', `invoices/${sale.id}/payments`, { date: monthEnd(m), amount: sale.totals.tax_inclusive, method: '30', account: bank.enbd.ledger_code });
		invoices.push(sale);
		await bill(co, 'Business Bay Properties', 9000, { date, category: 'rent' });
		await bill(co, 'DEWA', 1150, { date, category: 'utilities' });
	}
	await invoice(co, who.bavaria, [line('Design study', '8000', '1', { tax_category: 'Z' })], { issue_date: day(-3), currency: 'USD', exchange_rate: '3.6725', transaction_flags: '00000001' });
	const open = await bill(co, 'Print House LLC', 5200, { supplier_id: who.print.id, supplier_trn: '100222333555003', category: 'marketing', pay_later: true, due_date: day(15) });
	const sale = invoices.at(-2);
	const csv = `Date;Description;Reference;Debit;Credit\n${uae(day(-6))};TRANSFER ${sale.number ?? ''};T1;;${sale.totals.tax_inclusive}\n${uae(day(-5))};BANK CHARGES;C1;52.50;\n${uae(day(-4))};TRANSFER UNKNOWN;U1;;5000.00\n${uae(day(-3))};PRINT HOUSE;P1;5460.00;\n`;
	await co('POST', `bank/accounts/${bank.enbd.id}/import`, { content: csv, filename: 'statement.csv' });
	await co('PUT', 'payroll/settings', { employer_id: '1000000234567', routing_code: '302620122' });
	const priya = await co('POST', 'employees', employee('Priya Nair', '10000011', 9000));
	const omar = await co('POST', 'employees', employee('Omar Haddad', '12345678', 7000, { nationality: 'JO', joining_date: `${year(-1)}-06-01` }));
	for (const m of [-2, -1]) {
		const run = await co('POST', 'payroll/runs', { month: month(m).slice(0, 7) });
		await co('POST', `payroll/runs/${run.id}/approve`, { updated_at: (await co('GET', `payroll/runs/${run.id}`)).updated_at });
		if (m === -2) await co('POST', `payroll/runs/${run.id}/paid`, { date: monthEnd(m) });
	}
	return { ...who, ...bank, ...items, invoices, open, priya, omar };
}
/** A date as a bank writes it. */
export const uae = (date) => date.split('-').reverse().join('/');
/** The smallest PDF with a page. */
export const PDF = (() => {
	const objects = ['<</Type/Catalog/Pages 2 0 R>>', '<</Type/Pages/Kids[3 0 R]/Count 1>>', '<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]>>'];
	let text = '%PDF-1.4\n';
	const at = objects.map((o, i) => [text.length, (text += `${i + 1} 0 obj${o}endobj\n`)][0]);
	const start = text.length;
	text += `xref\n0 4\n0000000000 65535 f \n${at.map((n) => `${String(n).padStart(10, '0')} 00000 n \n`).join('')}trailer<</Size 4/Root 1 0 R>>\nstartxref\n${start}\n%%EOF`;
	return Buffer.from(text, 'latin1');
})();
/** A photo of a receipt, drawn by the browser. */
export async function picture(page) {
	const url = await page.evaluate(() => {
		const c = Object.assign(document.createElement('canvas'), { width: 600, height: 800 });
		const g = c.getContext('2d');
		g.fillStyle = '#fff';
		g.fillRect(0, 0, 600, 800);
		g.fillStyle = '#000';
		g.font = '34px sans-serif';
		['TAX INVOICE', 'Careem Rides LLC', 'TRN 100222333444003', 'Date 05/01/2026', 'Total before VAT 100.00', 'VAT 5% 5.00', 'Total AED 105.00'].forEach((s, i) => g.fillText(s, 40, 80 + i * 70));
		return c.toDataURL('image/png');
	});
	return Buffer.from(url.split(',')[1], 'base64');
}
