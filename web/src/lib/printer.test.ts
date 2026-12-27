// Direct receipt printing (printer.ts): what reaches the printer, and what the till does when it does not answer.
import { beforeEach, mock, test } from 'node:test';
import assert from 'node:assert/strict';
import { browser } from '../../scripts/test-browser.mjs';
import type { Receipt } from './pos.ts';

type Drawn = { text: string; x: number; y: number; align: string; font: string };
let drawn: Drawn[] = [];
let sizes: [number, number][] = [];
/** A canvas whose every character is half its font size wide; each drawn text prints one black dot at its place. */
function canvas() {
	const g: Record<string, unknown> = { font: '', textAlign: 'left' };
	const c = { width: 0, height: 0, getContext: () => g };
	const px = () => Number(/(\d+)px/.exec(g.font as string)![1]);
	let dots: number[] = [];
	Object.assign(g, {
		measureText: (s: string) => ({ width: (s.length * px()) / 2 }),
		fillText: (text: string, x: number, y: number) => (drawn.push({ text, x, y, align: g.textAlign as string, font: g.font as string }), dots.push(Math.floor(y) * c.width)),
		fillRect: () => (dots = []),
		setLineDash() {}, beginPath() {}, moveTo() {}, lineTo() {}, stroke() {},
		getImageData: (_x: number, _y: number, w: number, h: number) => {
			sizes.push([w, h]);
			const data = new Uint8ClampedArray(w * h * 4).fill(255);
			for (const i of dots) data.fill(0, i * 4, i * 4 + 3);
			return { width: w, height: h, data };
		}
	});
	return c;
}

type Port = ReturnType<typeof port>;
function port(usbVendorId?: number, usbProductId?: number) {
	const p = {
		opened: [] as number[],
		closed: 0,
		bytes: [] as number[],
		stalled: false,
		writable: null as WritableStream<Uint8Array> | null,
		getInfo: () => ({ usbVendorId, usbProductId }),
		async open(o: { baudRate: number }) {
			p.opened.push(o.baudRate);
			// As Web Serial: a write that never ends is given up when the stream is aborted.
			p.writable = new WritableStream({
				write: (b, c) => (p.stalled ? new Promise((_, fail) => c.signal.addEventListener('abort', () => fail(new Error('aborted')))) : void p.bytes.push(...b))
			});
		},
		async close() {
			p.closed++;
			p.writable = null;
		}
	};
	return p;
}
function usb(more: object = {}) {
	const d = {
		vendorId: 0x04b8, productId: 0x0202, productName: 'TM-T20', opened: false, bytes: [] as number[], claimed: [] as number[], status: 'ok',
		configuration: null as object | null,
		open: async () => void (d.opened = true),
		close: async () => void (d.opened = false),
		selectConfiguration: async () => void (d.configuration = { interfaces: d.interfaces }),
		interfaces: [
			{ interfaceNumber: 0, claimed: false, alternate: { interfaceClass: 3, endpoints: [] } },
			{ interfaceNumber: 1, claimed: false, alternate: { interfaceClass: 7, endpoints: [{ endpointNumber: 1, direction: 'in', type: 'bulk' }, { endpointNumber: 2, direction: 'out', type: 'bulk' }] } }
		],
		claimInterface: async (n: number) => void d.claimed.push(n),
		transferOut: async (endpoint: number, data: Uint8Array) => (assert.equal(endpoint, 2), d.bytes.push(...data), { status: d.status }),
		...more
	};
	return d;
}

let ports: Port[] = [];
let devices: ReturnType<typeof usb>[] = [];
beforeEach(() => {
	drawn = [];
	sizes = [];
	ports = [];
	devices = [];
	const chooser = <T>(list: () => T[]) => async () => {
		if (!list().length) throw new DOMException('Nothing chosen', 'NotFoundError');
		return list()[0];
	};
	browser({
		document: { createElement: canvas },
		navigator: { serial: { requestPort: chooser(() => ports), getPorts: async () => ports }, usb: { requestDevice: chooser(() => devices), getDevices: async () => devices } }
	});
	mock.method(console, 'warn', () => {});
});

const printer = await (browser({ navigator: {} }), import('./printer.ts'));

const receipt = (more: object = {}, doc: object = {}): Receipt =>
	({
		document: {
			kind: 'invoice', number: 'POS-1-000007', issue_date: '2026-12-01', issued_at: '2026-12-01T20:30:00Z', currency: 'AED', b2c: true, type_code: '388',
			seller: { legal_name: 'Acme Trading LLC', legal_name_ar: 'أكمي للتجارة', trade_name: 'Acme', trn: '100123456700003', vat_registered: true, address: { street: 'Main Street', city: 'Dubai', emirate: 'DXB', country: 'AE' }, invoice_footer: 'Returns within 14 days' },
			lines: [
				{ description: 'Coffee beans', quantity: '2', unit_price: '52.5', tax_category: 'S', discount_percent: '10' },
				{ description: '', name: 'قهوة', quantity: '1', unit_price: '10', tax_category: 'Z' }
			],
			totals: { tax_exclusive: '100.00', tax_inclusive: '104.50', tax_total_aed: '4.50', breakdown: [{ category: 'S', tax: '4.50' }, { category: 'Z', tax: '0.00' }], lines: [{ net: '90.00', tax: '4.50' }, { net: '10.00', tax: '0.00' }], adjustments: [] },
			...doc
		},
		tenders: [{ method: 'cash', amount: '104.50' }], change: '5.50', foreign: [], returned: [], refunds: [], session_id: 's', refund_of: null,
		...more
	}) as unknown as Receipt;
const lines = () => drawn.map((d) => d.text.replaceAll('\u200e', ''));
/** The value drawn on the same line as a label. */
const beside = (label: string) => {
	const at = drawn.find((d) => d.text.startsWith(label));
	return drawn.find((d) => at && d.y === at.y && d !== at)?.text;
};

test('Printer settings are kept per company on this device, and a damaged record means the print dialog', () => {
	const usual = { transport: 'dialog', width: 80, autoPrint: false, drawer: false, baudRate: 9600 };
	assert.deepEqual(printer.loadPrinter('c1'), usual);
	printer.savePrinter('c1', { ...usual, transport: 'serial', width: 58 } as never);
	assert.deepEqual([printer.loadPrinter('c1').width, printer.loadPrinter('c2').width], [58, 80]);
	localStorage.setItem('pos_printer:c1', JSON.stringify({ width: 100 }));
	assert.equal(printer.loadPrinter('c1').width, 80);
	localStorage.setItem('pos_printer:c1', '{');
	assert.deepEqual(printer.loadPrinter('c1'), usual);
	assert.deepEqual(printer.supports(), { serial: true, usb: true });
	browser({ navigator: {} });
	assert.deepEqual(printer.supports(), { serial: false, usb: false });
});

test('Without a connected printer the till is told to use the print dialog', async () => {
	assert.equal(await printer.printReceipt('c1', receipt()), false);
	assert.equal(await printer.printerName('c1'), null);
	assert.equal(await printer.connectPrinter('c1', 'serial'), false, 'the chooser was closed');
	printer.savePrinter('c1', { ...printer.loadPrinter('c1'), transport: 'usb', drawer: true });
	assert.equal(await printer.kickDrawer('c1'), false, 'no printer allowed yet');
	browser({ navigator: { serial: { requestPort: async () => { throw new DOMException('Blocked', 'SecurityError'); } } } });
	await assert.rejects(printer.connectPrinter('c1', 'serial'), { name: 'SecurityError' });
});

test('A receipt goes to a serial printer as one image with feed and cut, and the drawer opens when asked for', async () => {
	ports = [port(0x067b, 0x2303)];
	assert.equal(await printer.connectPrinter('c1', 'serial'), true);
	assert.deepEqual([ports[0].opened, printer.loadPrinter('c1').device, await printer.printerName('c1')], [[9600], '067b:2303', '067b:2303']);
	assert.equal(await printer.printReceipt('c1', receipt()), true);
	const b = ports[0].bytes;
	assert.deepEqual(b.slice(0, 7), [0x1b, 0x40, 0x1d, 0x76, 0x30, 0, 576 / 8], 'reset, then an image the paper wide');
	assert.deepEqual(b.slice(-6), [0x1b, 0x64, 4, 0x1d, 0x56, 1], 'feed and cut');
	const [w, h] = sizes[0];
	assert.equal(b.length, 2 + (w / 8) * h + 8 * Math.ceil(h / 255) + 6);
	b.length = 0;
	assert.equal(await printer.kickDrawer('c1'), false, 'not asked for in the settings');
	printer.savePrinter('c1', { ...printer.loadPrinter('c1'), drawer: true });
	assert.equal(await printer.kickDrawer('c1'), true);
	assert.deepEqual(b, [0x1b, 0x70, 0, 25, 250]);
	// Another speed reopens the port; the same settings keep it.
	assert.deepEqual(ports[0].opened, [9600]);
	printer.savePrinter('c1', { ...printer.loadPrinter('c1'), baudRate: 19200, width: 58 });
	assert.equal(await printer.printTest('c1'), true);
	assert.deepEqual([ports[0].opened, ports[0].closed, sizes.at(-1)![0]], [[9600, 19200], 1, 384]);
	assert.ok(lines().includes('58 mm · 384 dots'));
});

test('A stalled printer gives up after 20 seconds, and the next receipt opens it again', async () => {
	ports = [port()];
	await printer.connectPrinter('c1', 'serial');
	assert.equal(await printer.printerName('c1'), '', 'a printer that does not tell its name');
	ports[0].stalled = true;
	mock.timers.enable({ apis: ['setTimeout'] });
	const job = printer.printReceipt('c1', receipt());
	for (let i = 0; i < 20; i++) await new Promise((r) => setImmediate(r));
	mock.timers.tick(20_000);
	assert.equal(await job, false);
	mock.timers.reset();
	assert.equal(ports[0].closed, 1);
	ports[0].stalled = false;
	assert.equal(await printer.printReceipt('c1', receipt()), true);
	assert.equal(ports[0].opened.length, 2);
});

test('A USB printer is found again by its id, claimed on its printer interface, and a failed transfer is told', async () => {
	devices = [usb()];
	assert.equal(await printer.connectPrinter('c1', 'usb'), true);
	assert.deepEqual([devices[0].claimed, printer.loadPrinter('c1').device, await printer.printerName('c1')], [[1], '04b8:0202', 'TM-T20']);
	assert.equal(await printer.printReceipt('c1', receipt()), true);
	assert.deepEqual(devices[0].bytes.slice(-3), [0x1d, 0x56, 1]);
	devices[0].status = 'stall';
	assert.equal(await printer.printReceipt('c1', receipt()), false);
	assert.equal(devices[0].opened, false, 'let go of, to be opened afresh');
	const same = usb();
	devices = [usb({ productId: 1 }), same];
	assert.equal(await printer.printTest('c1'), true);
	assert.deepEqual([devices[0].bytes.length, same.bytes.length > 0], [0, true]);
	devices = [usb({ interfaces: [] })];
	await assert.rejects(printer.connectPrinter('c1', 'usb'), { message: 'no USB printer interface' });
});

test('The receipt shows the seller, the lines with VAT, the totals and what was paid', () => {
	printer.renderReceipt(receipt(), 576);
	const text = lines();
	for (const t of ['Acme', 'Acme Trading LLC', 'أكمي للتجارة', 'Main Street, Dubai, Dubai', 'Coffee beans', 'قهوة', 'Returns within 14 days']) assert.ok(text.includes(t), t);
	assert.ok(text.some((t) => t.includes('100123456700003')));
	assert.equal(beside('Number'), 'POS-1-000007');
	assert.equal(beside('Date'), '02/12/2026, 00:30', 'the time of the sale in the UAE');
	assert.equal(beside('2 × 52.50 −10% · 5%'), '94.50');
	assert.equal(beside('Total incl. VAT'), '104.50');
	assert.equal(beside('Cash'), '110.00', 'cash as handed over');
	assert.equal(beside('Change'), '5.50');
	const arabic = drawn.find((d) => d.text === 'قهوة')!;
	assert.deepEqual([arabic.align, arabic.x], ['right', 576 - 8]);
	assert.ok(!text.some((t) => /exchange rate/i.test(t)));
});

test('Another currency adds the VAT in AED and the rate; foreign cash is told apart from the sale’s own', () => {
	const foreign = [{ currency: 'USD', amount: '20', rate: '3.6725', value: '73.45' }];
	printer.renderReceipt(receipt({ foreign, sold_at: '2026-12-01T08:00:00Z' }), 576);
	assert.equal(beside('Date'), '01/12/2026, 12:00', 'an offline sale: when it was sold');
	assert.equal(beside('Cash / نقدًا\u200e USD 20.00 × 3.6725'), '73.45');
	assert.equal(drawn.filter((d) => d.text === '36.55').length, 1, '110 handed over, 73.45 of it in dollars');
	drawn = [];
	printer.renderReceipt(receipt({ tenders: [{ method: 'card', amount: '104.50', terminal: { card: '•••• 4242' } }], change: '0' }, { currency: 'USD', exchange_rate: '3.6725' }), 576);
	assert.ok(drawn.some((d) => d.text === '3.6725'));
	assert.ok(lines().some((t) => t.endsWith('•••• 4242')));
	assert.equal(beside('Change'), undefined);
});

test('A credit note names its original, its reason and the refund; a business buyer is on the receipt', () => {
	printer.renderReceipt(
		receipt({ change: '0' }, {
			kind: 'credit_note', type_code: '381', b2c: false, issued_at: undefined,
			credit_note: { original_number: 'POS-1-000001', original_issue_date: '2026-11-30', reason_code: 'goods_returned' },
			customer: { name: 'Buyer', legal_name: 'Buyer LLC', trn: '100999999900003', address: { street: 'S', city: 'Sharjah', country: 'AE' } },
			adjustments: [{ reason: 'Loyalty', tax_category: 'S', charge: false }],
			totals: { ...receipt().document.totals, adjustments: [{ amount: '1.00' }] }
		}),
		384
	);
	const text = lines().join('\n');
	assert.match(text, /POS-1-000001 · 30\/11\/2026/);
	assert.match(text, /Buyer LLC\n.*100999999900003\nS, Sharjah/);
	assert.match(text, /Refunded/);
	assert.equal(beside('Loyalty'), '−1.00');
	assert.equal(beside('Date'), '01/12/2026', 'no time: the day it is dated');
	assert.equal(beside('Cash'), '104.50');
	assert.ok(drawn.every((d) => d.x >= 0 && d.x <= 384));
});

test('Long words are cut and long texts wrapped to the paper', () => {
	const word = 'W'.repeat(150);
	printer.renderReceipt(receipt({}, { lines: [{ description: `Set of ${word} end`, quantity: '1', unit_price: '1', tax_category: 'S' }] }), 384);
	const body = drawn.filter((d) => /^(Set of|W+|W* ?end)$/.test(d.text)).map((d) => d.text);
	assert.equal(body.join(' ').replace(/W W/g, 'WW').replace(/W W/g, 'WW').replaceAll(' ', ''), `Setof${word}end`);
	for (const t of body) assert.ok((t.length * 20) / 2 <= 384, t);
});
