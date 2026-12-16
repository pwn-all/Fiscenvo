// Direct receipt printing at the till (docs/POS.md, "Printing"). The receipt is drawn with the Canvas 2D API at the
// printer's dot width, so the browser shapes the Arabic, and goes out as an ESC/POS raster image over Web Serial or
// WebUSB: it prints on any ESC/POS printer, with or without Arabic code pages. Settings live on this device
// (localStorage, per company); the server is not involved. Without a connected printer the till uses the print dialog.
import { bi, type Key } from '#lib/i18n/index.svelte.ts';
import { sumAmounts } from '#lib/calc.ts';
import { lineGross, type Receipt } from '#lib/pos.ts';
import type { Address } from '#lib/types.ts';
import { concat, DOTS, drawerKick, feedCut, INIT, raster, toBits } from '#lib/escpos.ts';

export type Transport = 'dialog' | 'serial' | 'usb';
export type PrinterSettings = {
	transport: Transport;
	width: 58 | 80;
	autoPrint: boolean;
	drawer: boolean;
	baudRate: number;
	/** USB vendor:product of the chosen printer, to find it again among the devices this site may use. */
	device?: string;
};

const DEFAULTS: PrinterSettings = { transport: 'dialog', width: 80, autoPrint: false, drawer: false, baudRate: 9600 };
const storeKey = (cid: string) => `pos_printer:${cid}`;

export function loadPrinter(cid: string): PrinterSettings {
	try {
		const s: PrinterSettings = { ...DEFAULTS, ...JSON.parse(localStorage.getItem(storeKey(cid)) ?? '{}') };
		return { ...s, width: s.width === 58 ? 58 : 80 };
	} catch {
		return { ...DEFAULTS };
	}
}
export const savePrinter = (cid: string, s: PrinterSettings) => localStorage.setItem(storeKey(cid), JSON.stringify(s));

// The parts of Web Serial and WebUSB used here (not in TypeScript's DOM types).
type SerialPort = {
	readonly writable: WritableStream<Uint8Array> | null;
	getInfo(): { usbVendorId?: number; usbProductId?: number };
	open(o: { baudRate: number }): Promise<void>;
	close(): Promise<void>;
};
type UsbEndpoint = { endpointNumber: number; direction: 'in' | 'out'; type: string };
type UsbInterface = { interfaceNumber: number; claimed: boolean; alternate: { interfaceClass: number; endpoints: UsbEndpoint[] } };
type UsbDevice = {
	vendorId: number;
	productId: number;
	productName?: string;
	opened: boolean;
	configuration: { interfaces: UsbInterface[] } | null;
	open(): Promise<void>;
	close(): Promise<void>;
	selectConfiguration(n: number): Promise<void>;
	claimInterface(n: number): Promise<void>;
	transferOut(endpoint: number, data: Uint8Array): Promise<{ status: string }>;
};
type Nav = {
	serial?: { requestPort(): Promise<SerialPort>; getPorts(): Promise<SerialPort[]> };
	usb?: { requestDevice(o: { filters: { classCode: number }[] }): Promise<UsbDevice>; getDevices(): Promise<UsbDevice[]> };
};
const nav = () => navigator as unknown as Nav;

/** Direct connections this browser offers: Chrome and Edge on computers and on Android. */
export const supports = () => ({ serial: !!nav().serial, usb: !!nav().usb });

// ---------------------------------------------------------------------------------------------
// Connection: one printer per browser tab, every job queued so writes never interleave.
// ---------------------------------------------------------------------------------------------

type Link = { transport: Transport; device: string; name: string; baudRate: number; write(b: Uint8Array): Promise<void>; close(): Promise<void> };
let link: Link | null = null;
let queue: Promise<unknown> = Promise.resolve();

const CHUNK = 4096;
const hex4 = (n?: number) => (n ?? 0).toString(16).padStart(4, '0');
const usbId = (vendor?: number, product?: number) => (vendor === undefined ? '' : `${hex4(vendor)}:${hex4(product)}`);

// A stalled printer (paper out, cover open, unplugged) must not hang the till: a chunk gets 20 s (4 KB takes ~4 s at 9600 baud).
function timed<T>(p: Promise<T>): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const late = new Promise<never>((_, fail) => (timer = setTimeout(() => fail(new Error('printer timeout')), 20_000)));
	return Promise.race([p, late]).finally(() => clearTimeout(timer));
}

async function serialLink(port: SerialPort, baudRate: number): Promise<Link> {
	if (!port.writable) await port.open({ baudRate });
	const info = port.getInfo();
	const device = usbId(info.usbVendorId, info.usbProductId);
	return {
		transport: 'serial',
		device,
		name: device,
		baudRate,
		async write(data) {
			const w = port.writable!.getWriter();
			try {
				for (let i = 0; i < data.length; i += CHUNK) await timed(w.write(data.subarray(i, i + CHUNK)));
			} catch (e) {
				await w.abort().catch(() => {});
				throw e;
			} finally {
				w.releaseLock();
			}
		},
		close: () => port.close()
	};
}

async function usbLink(dev: UsbDevice): Promise<Link> {
	if (!dev.opened) await dev.open();
	if (!dev.configuration) await dev.selectConfiguration(1);
	// The USB printer class interface (7) and its bulk OUT endpoint, as for any USB printer.
	const itf = dev.configuration!.interfaces.find((i) => i.alternate.interfaceClass === 7);
	const out = itf?.alternate.endpoints.find((e) => e.direction === 'out' && e.type === 'bulk');
	if (!itf || !out) throw new Error('no USB printer interface');
	if (!itf.claimed) await dev.claimInterface(itf.interfaceNumber);
	const device = usbId(dev.vendorId, dev.productId);
	return {
		transport: 'usb',
		device,
		name: dev.productName || device,
		baudRate: 0,
		async write(data) {
			for (let i = 0; i < data.length; i += CHUNK) {
				const r = await timed(dev.transferOut(out.endpointNumber, data.subarray(i, i + CHUNK)));
				if (r.status !== 'ok') throw new Error(`USB transfer ${r.status}`);
			}
		},
		close: () => dev.close()
	};
}

async function drop() {
	const l = link;
	link = null;
	await l?.close().catch(() => {});
}

/** The printer of these settings, reopened from the ports or devices the user already allowed (no prompt). */
async function ensure(s: PrinterSettings): Promise<Link | null> {
	if (s.transport === 'dialog') return null;
	if (link && link.transport === s.transport && (!s.device || link.device === s.device) && (s.transport === 'usb' || link.baudRate === s.baudRate)) return link;
	await drop();
	const mine = (id: string) => !s.device || id === s.device;
	if (s.transport === 'serial') {
		const port = ((await nav().serial?.getPorts()) ?? []).find((p) => mine(usbId(p.getInfo().usbVendorId, p.getInfo().usbProductId)));
		if (port) link = await serialLink(port, s.baudRate);
	} else {
		const dev = ((await nav().usb?.getDevices()) ?? []).find((d) => mine(usbId(d.vendorId, d.productId)));
		if (dev) link = await usbLink(dev);
	}
	return link;
}

function run<T>(task: () => Promise<T>): Promise<T> {
	const p = queue.then(task);
	queue = p.catch(() => {});
	return p;
}

/** Sends a job; false when this device prints through the dialog, no printer is connected, or the printer failed. */
function send(s: PrinterSettings, bytes: () => Uint8Array): Promise<boolean> {
	return run(async () => {
		try {
			const l = await ensure(s);
			if (!l) return false;
			await l.write(bytes());
			return true;
		} catch (e) {
			console.warn('printer:', e);
			await drop();
			return false;
		}
	});
}

/**
 * Asks the user to choose the printer (call it from a click: the browser shows its chooser) and keeps it for this
 * company on this device. False when the chooser was closed; throws when the printer cannot be opened.
 */
export async function connectPrinter(cid: string, transport: 'serial' | 'usb'): Promise<boolean> {
	let dev: SerialPort | UsbDevice;
	try {
		dev = transport === 'serial' ? await nav().serial!.requestPort() : await nav().usb!.requestDevice({ filters: [{ classCode: 7 }] });
	} catch (e) {
		if ((e as DOMException).name === 'NotFoundError') return false;
		throw e;
	}
	const s = { ...loadPrinter(cid), transport };
	return run(async () => {
		await drop();
		link = transport === 'serial' ? await serialLink(dev as SerialPort, s.baudRate) : await usbLink(dev as UsbDevice);
		savePrinter(cid, { ...s, device: link.device });
		return true;
	});
}

/** The connected printer's name ('' when it reports none), or null: printing goes through the dialog. */
export const printerName = (cid: string): Promise<string | null> => run(async () => (await ensure(loadPrinter(cid)))?.name ?? null).catch(() => null);

/** Prints the receipt directly. False when it should go through the print dialog instead (the setting, or no printer). */
export function printReceipt(cid: string, receipt: Receipt): Promise<boolean> {
	const s = loadPrinter(cid);
	return send(s, () => concat(INIT, raster(bitsOf(renderReceipt(receipt, DOTS[s.width]))), feedCut()));
}

/** Opens the cash drawer wired to the printer, when this device's settings ask for it: call after a cash sale or refund. */
export function kickDrawer(cid: string): Promise<boolean> {
	const s = loadPrinter(cid);
	return s.drawer ? send(s, () => drawerKick(2)) : Promise.resolve(false);
}

/** A test page: both languages, the paper width, a full-width bar (nothing cut at the edges) and a dithered grey ramp. */
export function printTest(cid: string): Promise<boolean> {
	const s = loadPrinter(cid);
	return send(s, () => {
		const w = DOTS[s.width];
		const p = sheet(w);
		p.text(L('printer.test_page'), { size: Math.round(p.u * 1.25), bold: true, center: true });
		p.text(`${s.width} mm · ${w} dots`, { center: true });
		p.bar(Math.round(p.u / 2));
		const ramp = new Uint8Array(w * 48).map((_, i) => Math.round(((i % w) * 255) / (w - 1)));
		return concat(INIT, raster(bitsOf(p.done())), raster(toBits({ width: w, height: 48, data: ramp }, true)), feedCut());
	});
}

// ---------------------------------------------------------------------------------------------
// Drawing: the same content as PosReceipt.svelte, laid out for a thermal printer.
// ---------------------------------------------------------------------------------------------

const FONT = "system-ui, -apple-system, 'Segoe UI', Tahoma, 'Noto Sans Arabic', sans-serif";
// First strong letter Hebrew or Arabic: the line is right to left (as dir="auto").
const RTL = /^[^\p{L}]*[\p{Script=Arabic}\p{Script=Hebrew}]/u;
// After the Arabic half of a label, so what follows ("5%", ": TRN") stays on its right as in the HTML receipt's isolate.
const LRM = '\u200e';
const L = (k: Key) => `${bi(k).en} / ${bi(k).ar}${LRM}`;

type Op = (g: CanvasRenderingContext2D) => void;
type Style = { size?: number; bold?: boolean; center?: boolean };

/** A receipt-wide canvas laid out top to bottom: measured first, drawn once the height is known. */
function sheet(width: number) {
	const canvas = document.createElement('canvas');
	const g = canvas.getContext('2d')!;
	// Font size in dots: 24 ≈ 3 mm at 203 dpi, the HTML receipt's 12 px; 58 mm paper stays readable and wraps more.
	const u = width >= DOTS[80] ? 24 : 20;
	const pad = Math.round(u / 3);
	const ops: Op[] = [];
	let y = pad;
	const font = (size: number, bold?: boolean) => `${bold ? 700 : 400} ${size}px ${FONT}`;

	// Words on lines of at most `max` dots; a word longer than a line is cut.
	function wrap(s: string, max: number): string[] {
		const out: string[] = [];
		let cur = '';
		for (const word of s.trim().split(/\s+/)) {
			const next = cur ? `${cur} ${word}` : word;
			if (!cur || g.measureText(next).width <= max) cur = next;
			else {
				out.push(cur);
				cur = word;
			}
			while (cur.length > 1 && g.measureText(cur).width > max) {
				let n = cur.length - 1;
				while (n > 1 && g.measureText(cur.slice(0, n)).width > max) n--;
				out.push(cur.slice(0, n));
				cur = cur.slice(n);
			}
		}
		out.push(cur);
		return out;
	}

	function put(s: string, x: number, align: CanvasTextAlign, size: number, bold: boolean | undefined, rtl: boolean, top: number, lh: number) {
		ops.push((c) => {
			c.font = font(size, bold);
			c.direction = rtl ? 'rtl' : 'ltr';
			c.textAlign = align;
			c.fillText(s, x, top + lh / 2);
		});
	}

	return {
		u,
		/** A paragraph, wrapped; right to left and right-aligned when it starts with Arabic. */
		text(s: string | null | undefined, { size = u, bold, center }: Style = {}) {
			if (!s?.trim()) return;
			g.font = font(size, bold);
			const rtl = RTL.test(s);
			const lh = Math.round(size * 1.35);
			for (const line of wrap(s, width - 2 * pad)) {
				put(line, center ? width / 2 : rtl ? width - pad : pad, center ? 'center' : rtl ? 'right' : 'left', size, bold, rtl, y, lh);
				y += lh;
			}
		},
		/** A label with its value at the end of the first line (the HTML receipt's `rc-row`); numbers left to right. */
		pair(label: string, value: string, { size = u, bold }: Style = {}) {
			g.font = font(size, bold);
			const lh = Math.round(size * 1.35);
			put(value, width - pad, 'right', size, bold, false, y, lh);
			for (const line of wrap(label, width - 2 * pad - g.measureText(value).width - u / 2)) {
				put(line, pad, 'left', size, bold, false, y, lh);
				y += lh;
			}
		},
		rule() {
			const at = y + u / 2;
			ops.push((c) => {
				c.lineWidth = 2;
				c.setLineDash([u / 3, u / 4]);
				c.beginPath();
				c.moveTo(pad, at);
				c.lineTo(width - pad, at);
				c.stroke();
			});
			y += u;
		},
		bar(h: number) {
			const at = y;
			ops.push((c) => c.fillRect(0, at, width, h));
			y += h + pad;
		},
		gap(h: number) {
			y += h;
		},
		done(): HTMLCanvasElement {
			canvas.width = width;
			canvas.height = Math.ceil(y + pad);
			g.fillStyle = '#fff';
			g.fillRect(0, 0, canvas.width, canvas.height);
			g.fillStyle = g.strokeStyle = '#000';
			g.textBaseline = 'middle';
			for (const op of ops) op(g);
			return canvas;
		}
	};
}

const bitsOf = (c: HTMLCanvasElement) => toBits(c.getContext('2d')!.getImageData(0, 0, c.width, c.height));

const n2 = new Intl.NumberFormat('en-AE', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const nq = new Intl.NumberFormat('en-AE', { maximumFractionDigits: 4 });
const amt = (v?: string | null) => n2.format(Number(v ?? 0));
const when = (v?: string) =>
	v ? new Intl.DateTimeFormat('en-GB', { dateStyle: 'short', timeStyle: 'short', timeZone: 'Asia/Dubai' }).format(new Date(v)) : '';
const day = (v?: string) => (v ? v.split('-').reverse().join('/') : '');
const address = (a?: Address) =>
	a ? [a.building, a.street, a.additional, a.city, a.emirate ? bi(`emirate.${a.emirate}` as Key).en : ''].filter(Boolean).join(', ') : '';
const rate = (c: string) => (c === 'S' ? '5%' : c === 'Z' ? '0%' : bi(`tax.${c}` as Key).en);

/** The receipt as an image `widthDots` wide (384 for 58 mm, 576 for 80 mm paper), black on white. */
export function renderReceipt(receipt: Receipt, widthDots: number): HTMLCanvasElement {
	const d = receipt.document;
	const seller = d.seller;
	const credit = d.kind === 'credit_note';
	// The words the law asks for: "Tax Invoice" (simplified to a consumer: Executive Regulation Art. 59(2)), or "Tax Credit Note".
	const title = credit ? bi('p.credit_note') : d.b2c ? bi('p.simplified_tax_invoice') : bi('p.tax_invoice');
	const p = sheet(widthDots);
	const big = { size: Math.round((p.u * 14) / 12), bold: true, center: true };
	const small = { size: Math.round((p.u * 11) / 12) };

	if (seller.trade_name) p.text(seller.trade_name, big);
	p.text(seller.legal_name, { bold: true, center: true });
	p.text(seller.legal_name_ar, { bold: true, center: true });
	p.text(address(seller.address), { center: true });
	p.text(seller.phone, { center: true });
	if (seller.trn) p.text(`${L('p.trn')}: ${seller.trn}`, { center: true });
	p.rule();
	p.text(title.en, big);
	p.text(title.ar, big);
	p.pair(L('p.number'), d.number ?? '');
	p.pair(L('p.date'), when(receipt.sold_at ?? d.issued_at) || day(d.issue_date));
	if (credit && d.credit_note) {
		p.pair(L('p.original_invoice'), `${d.credit_note.original_number} · ${day(d.credit_note.original_issue_date)}`);
		p.text(`${L('p.reason')}: ${L(`cr.${d.credit_note.reason_code}` as Key)}`, small);
	}
	if (!d.b2c && d.customer) {
		p.rule();
		p.text(L('p.buyer'), { bold: true });
		p.text(d.customer.legal_name || d.customer.name);
		if (d.customer.trn) p.text(`${L('p.trn')}: ${d.customer.trn}`);
		p.text(address(d.customer.address), small);
	}
	p.rule();
	d.lines.forEach((l, i) => {
		if (i) p.gap(Math.round(p.u / 3));
		p.text(l.name || l.description);
		const disc = l.discount_percent ? ` −${l.discount_percent}%` : '';
		p.pair(`${nq.format(Number(l.quantity))} × ${amt(l.unit_price)}${disc} · ${rate(l.tax_category)}`, amt(lineGross(d.totals, i)), small);
	});
	p.rule();
	d.adjustments?.forEach((a, i) => {
		p.pair(`${a.reason} · ${rate(a.tax_category)}`, `${a.charge ? '+' : '−'}${amt(d.totals.adjustments?.[i]?.amount)}`);
	});
	p.pair(L('p.subtotal'), amt(d.totals.tax_exclusive));
	for (const b of d.totals.breakdown) p.pair(`${L('p.vat')} ${rate(b.category)}`, amt(b.tax));
	p.pair(`${L('p.total')} ${d.currency}`, amt(d.totals.tax_inclusive), { size: Math.round((p.u * 15) / 12), bold: true });
	// Another currency: the VAT in AED and the rate (Executive Regulation Art. 59(1); Decree-Law Art. 69).
	if (d.currency !== 'AED') {
		p.pair(L('p.vat_aed'), amt(d.totals.tax_total_aed));
		p.pair(L('p.rate'), d.exchange_rate ?? '');
	}
	p.rule();
	if (credit) p.text(L('p.refund_paid'), { bold: true });
	const foreign = receipt.foreign ?? [];
	for (const t of receipt.tenders) {
		// Cash handed over in the sale's currency: what reached the document plus the change, less foreign cash.
		const own = t.method === 'cash' && !credit ? sumAmounts([t.amount, receipt.change, ...foreign.map((f) => `-${f.value}`)]) : t.amount;
		if (Number(own) > 0) p.pair(`${L(t.method === 'cash' ? 'p.cash' : 'p.card')}${t.terminal?.card ? ` ${t.terminal.card}` : ''}`, amt(own));
	}
	for (const f of foreign) p.pair(`${L('p.cash')} ${f.currency} ${amt(f.amount)} × ${f.rate}`, amt(f.value));
	if (Number(receipt.change) > 0) p.pair(L('p.change'), amt(receipt.change));
	if (seller.invoice_footer) {
		p.rule();
		p.text(seller.invoice_footer, { ...small, center: true });
	}
	p.rule();
	p.text(L('p.thanks'), { center: true });
	return p.done();
}
