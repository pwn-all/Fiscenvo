<script lang="ts">
	// The till (docs/POS.md): full screen over the app and touch-sized, for a tablet or phone (the PWA) or a desktop
	// with a keyboard-wedge scanner. Shelf prices include VAT; every total is computed exactly as the issued invoice
	// computes it, and the server repeats every check (catalogue prices, discount limit, tenders).
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { api, ApiError, downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { app, canSell as maySell, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, num, today } from '#lib/format.ts';
	import { registeredForPurchase } from '#lib/purchasing.ts';
	import { atMost, fmtCents, parseDec, sumAmounts } from '#lib/calc.ts';
	import { guardUnsaved } from '#lib/unsaved.ts';
	import {
		AED, byCode, cardDue, cardRefund, cartTotals, compound, hasPrice, isNetwork, lineGross, offlineReceipt, percentOk, priceIn, priceOf, quantityOk, queuedUnits, quickCash, rateIsFresh,
		receiptNumber, refused, reportFile, saleCurrency, saleRefused, sameAmount, shelfPrice, signedOff, tenderLabel, tenderState, tenders, toLine, valueIn, zNumber,
		type CartLine, type PosCurrency, type PosCustomer, type PosItem, type PosState, type Receipt, type SaleCurrency, type Session,
		type Tender, type Terminal, type TerminalOp, type TerminalTx
	} from '#lib/pos.ts';
	import { deviceId, idbStore, memoryStore, Till, type LogEntry, type Queued, type Reservation } from '#lib/offline.ts';
	import { kickDrawer, loadPrinter, printReceipt as printDirect } from '#lib/printer.ts';
	import type { CompanyProfile, Line } from '#lib/types.ts';
	import type { LotLine } from '#lib/items.ts';
	import type { LookupMatch } from '#lib/inventory.ts';
	import Modal from '#lib/components/Modal.svelte';
	import PrinterSettings from '#lib/components/PrinterSettings.svelte';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import PosReceipt, { printReceipt } from '#lib/components/PosReceipt.svelte';
	import BarcodeScanner from '#lib/components/BarcodeScanner.svelte';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/pos`);
	let pos = $state<PosState | null>(null);
	let items = $state<PosItem[]>([]);
	let error = $state('');
	const session = $derived(pos?.session ?? null);
	const canSell = $derived(maySell());

	// --- Offline: the till's own copy of what it needs, and the queue (offline.ts) ----------------------
	const store = typeof indexedDB === 'undefined' ? memoryStore() : idbStore();
	let device = $state('');
	let till = $state<Till | null>(null);
	let queued = $state(0);
	/** Units of the sales the device holds: `on_hand` is the server's figure, which does not know them yet. */
	let waiting = $state.raw(new Map<string, number>());
	async function countQueue() {
		const held = till ? await till.pending<SaleBody, Receipt>() : [];
		queued = held.length;
		waiting = queuedUnits(held.map((q) => q.body));
	}
	const inStock = (i: PosItem) => round4(Number(i.on_hand) - (waiting.get(i.id) ?? 0));
	let offline = $state(false); // the last request found no network
	const noNetwork = $derived(offline || !app.online);
	let syncing = $state(false);
	let logOpen = $state(false);
	let log = $state<LogEntry[]>([]);
	let syncFailed = $state<Reservation | null>(null);
	type SaleBody = { lines: { item_id: string; quantity: string; discount_percent?: string; unit_price?: string; tax_category?: string; exemption_code?: string; lots?: LotLine[] }[]; [k: string]: unknown };
	const lastSession = (id: string) => `pos-session:${id}`;

	/** Keeps the session's records on the device: what an offline till sells from. */
	async function keep(p: PosState, list: PosItem[]) {
		if (!p.session) return;
		till = await Till.open(store, p.session.id);
		localStorage.setItem(lastSession(cid), p.session.id);
		// Only what the app shell needs to open offline; the rest stays in the encrypted copy.
		const c = app.company;
		if (c) localStorage.setItem(`pos-shell:${cid}`, JSON.stringify({ id: c.id, role: c.role, key_version: c.key_version, created_at: c.created_at,
			profile: { legal_name: c.profile.legal_name, trade_name: c.profile.trade_name } }));
		// The seller for offline receipts: the full profile, never the app shell's name-only one.
		const kept = await till.cache<{ profile?: CompanyProfile }>('state').catch(() => undefined);
		const profile = app.company?.profile?.address ? app.company.profile : kept?.profile;
		await till.cache('state', { pos: p, items: list, profile });
		await countQueue();
	}

	async function load(id: string) {
		error = '';
		device = await deviceId(store).catch(() => crypto.randomUUID());
		try {
			const [p, list] = await Promise.all([get<PosState>(`/api/companies/${id}/pos`), get<PosItem[]>(`/api/companies/${id}/pos/items`)]);
			[pos, items, offline] = [p, list, false];
			await keep(p, list);
			unusedOpen = (p.session?.report.unused_approvals.length ?? 0) > 0; // money taken that no sale shows
			terminals = await get<Terminal[]>(`/api/companies/${id}/pos/terminals`).catch(() => []);
			terminalChoice ||= terminals[0] ? `${terminals[0].install}|${terminals[0].id}` : '';
			sync();
		} catch (e) {
			const last = localStorage.getItem(lastSession(id));
			if (!isNetwork(e) || !last) return void (error = errorText(e));
			// No network: sell from the copy kept with the open session.
			till = await Till.open(store, last);
			const kept = await till.cache<{ pos: PosState; items: PosItem[]; profile?: CompanyProfile }>('state');
			if (!kept) return void (error = errorText(e));
			[pos, items, offline] = [kept.pos, kept.items, true];
			await countQueue();
		}
	}
	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});
	/** `stock`: with the catalogue too, once sales the server had not counted reached it. Another session has its own. */
	const refresh = async (stock = false) => {
		try {
			const p = await get<PosState>(base);
			const list = stock || p.session?.id !== session?.id ? await get<PosItem[]>(`${base}/items`) : items;
			[pos, items, offline] = [p, list, false];
			await keep(p, list);
		} catch (e) {
			offline = isNetwork(e);
		}
	};

	/** Sends waiting offline sales in order; online sales wait until they are through. A lost session refuses no sale. */
	async function sync(background = false) {
		if (!till || syncing || !queued || recording) return;
		syncing = true;
		try {
			const r = await till.sync<SaleBody, Receipt>(
				(body) => api<Receipt>('POST', `${base}/sales`, body, background).then((x) => ({ number: x.document.number ?? '', conflicts: x.conflicts })),
				(q) => q.receipt.document.number ?? '',
				(e) => isNetwork(e) || signedOff(e),
				describe
			);
			await countQueue();
			syncFailed = r.failed;
			offline = !r.failed && queued > 0;
			if (r.sent) refresh(true);
			if (r.failed) toast(t('pos.sync_failed'), 'err');
		} finally {
			syncing = false;
		}
	}
	$effect(() => {
		const retry = () => {
			if (session && !items.length) refresh(true); // opened without its catalogue
			return sync(true);
		};
		addEventListener('online', retry);
		const timer = setInterval(retry, 30_000);
		return () => (removeEventListener('online', retry), clearInterval(timer));
	});
	const readLog = async () => void (log = till ? await till.history() : []);
	const showLog = () => readLog().then(() => (logOpen = true));
	async function dropFirst() {
		const target = till;
		const failed = syncFailed;
		const sid = session?.id ?? localStorage.getItem(lastSession(cid));
		if (!failed || !target || !sid) return;
		const first = (await target.pending<SaleBody, Receipt>())[0];
		if (!first || first.seq !== failed.seq || first.ticket !== failed.ticket) {
			syncFailed = null;
			await countQueue();
			return readLog();
		}
		// The server gives the number up first, so the sales numbered after it can still be recorded; a number
		// already used there, or a closed session, has nothing left to give up.
		try {
			await post(`${base}/sessions/${sid}/void`, { seq: first.seq, reason: t('pos.sync_dropped') });
		} catch (e) {
			if (!(e instanceof ApiError && ['number_taken', 'session_closed'].includes(e.error))) return void toastError(e);
		}
		await target.drop(first, first.receipt.document.number ?? '', t('pos.sync_dropped'));
		await countQueue();
		syncFailed = null;
		readLog();
	}

	/** The first field error of a 422 in words, else the error itself. */
	function describe(e: unknown): string {
		const [field, code] = Object.entries(fieldErrors(e))[0] ?? [];
		if (code === 'refund_together') return tc('v', code);
		return field ? `${field}: ${tc('v', code)}` : errorText(e);
	}

	// --- Opening ---------------------------------------------------------------------------------------
	let float = $state('');
	let register = $state('');
	let openErrors = $state<Record<string, string>>({});
	let busy = $state(false);

	async function openSession(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		openErrors = {};
		try {
			const s = await post<Session>(`${base}/sessions`, { float: float.trim() || '0', register: register.trim() || undefined, device });
			// The till's catalogue as of the opening: offline prices are checked against the prices since then, and the one
			// read before has another register's prices. Without it there is nothing to sell until it is read.
			[items, pos] = [[], { ...pos!, session: s }];
			items = await get<PosItem[]>(`${base}/items`).catch((e) => {
				offline = isNetwork(e);
				toastError(e);
				return [];
			});
			await keep(pos, items);
			searchEl?.focus();
		} catch (err) {
			openErrors = fieldErrors(err);
			if (!Object.keys(openErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	// --- Catalogue and scanning ------------------------------------------------------------------------
	let q = $state('');
	let category = $state('');
	let searchEl = $state<HTMLInputElement>();
	let scanOpen = $state(false);
	const categories = $derived([...new Set(items.map((i) => i.category).filter((c): c is string => !!c))].sort((a, b) => a.localeCompare(b)));
	const shown = $derived(
		items.filter(
			(i) => (!category || i.category === category) && `${i.name} ${i.sku ?? ''} ${i.barcode ?? ''}`.toLowerCase().includes(q.trim().toLowerCase())
		)
	);
	// The sale's currency: AED, or one the admin set up with the day's Central Bank rate.
	let saleCode = $state(AED.code);
	const currencies = $derived(pos?.settings.currencies ?? []);
	const saleCur = $derived(saleCurrency(currencies, saleCode));
	const shelf = $derived(new Map(items.map((i) => [i.id, priceIn(priceOf(i), saleCur) ? shelfPrice(i, saleCur) : ''])));

	function scan(code: string) {
		scanOpen = false;
		const it = byCode(items, code);
		if (it) add(it);
		else scanLot(code);
	}
	function onSearchKey(e: KeyboardEvent) {
		if (e.key !== 'Enter') return;
		e.preventDefault();
		const it = byCode(items, q) ?? (shown.length === 1 ? shown[0] : undefined);
		if (it) add(it);
		else if (q.trim()) scanLot(q.trim());
	}
	/** A code that is no item barcode: a batch or serial number, or a GS1 code carrying one (`/pos/scan`). */
	async function lookup(code: string): Promise<LookupMatch | undefined> {
		try {
			const r = await get<{ matches: LookupMatch[] }>(`${base}/scan?code=${encodeURIComponent(code.trim())}`);
			return r.matches.find((m) => m.lot) ?? r.matches[0];
		} catch {
			return undefined; // offline: only the catalogue's own codes
		}
	}
	async function scanLot(code: string) {
		q = '';
		const m = await lookup(code);
		const it = m && items.find((i) => i.id === m.item_id);
		const next = q; // scanned or typed while this one was looked up
		if (it) add(it, m.lot ?? undefined);
		else toast(t('pos.not_found', { code }), 'err');
		q = next || (it ? '' : code);
	}

	// A serial item is sold one serial number per unit: added without one, the till asks for it.
	let serialFor = $state<PosItem | null>(null);
	let serialCode = $state('');
	let serialOpen = $state(false);
	function askSerial(item: PosItem) {
		serialFor = item;
		serialCode = '';
		serialOpen = true;
	}
	async function giveSerial(e: SubmitEvent) {
		e.preventDefault();
		const raw = serialCode.trim();
		const item = serialFor;
		if (!raw || !item) return;
		const m = await lookup(raw);
		serialOpen = false;
		add(item, m?.item_id === item.id && m.lot ? m.lot : raw);
	}
	// A keyboard-wedge scanner types into whatever has focus: outside a field, its keys go to the search box.
	function onKey(e: KeyboardEvent) {
		if (!session || e.ctrlKey || e.metaKey || e.altKey || e.key.length !== 1 || document.querySelector('dialog[open]')) return;
		const el = document.activeElement;
		if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) return;
		searchEl?.focus();
	}

	// --- Cart ------------------------------------------------------------------------------------------
	let cart = $state<CartLine[]>([]);
	guardUnsaved(() => cart.length > 0);
	let orderDiscount = $state('');
	let customer = $state<PosCustomer | null>(null);
	let cartOpen = $state(false); // phones: the cart is a sheet
	const totals = $derived(cartTotals(cart, orderDiscount, saleCur));
	const cur = $derived(saleCur.code);
	const limit = $derived(pos?.max_discount ?? '0');
	const overLimit = $derived(cart.some((c) => Number(compound(c.discount, orderDiscount) || 0) > Number(limit)));
	// A quantity can reach a price in a currency that is not the sale's. A customer's own price list only the server knows.
	const noPrice = (c: CartLine) => !customer && !hasPrice(c, saleCur);
	const badInput = $derived(cart.length > 200 || cart.some((c) => !quantityOk(c.quantity) || !percentOk(c.discount) || noPrice(c)) || !percentOk(orderDiscount));

	const round4 = (n: number) => String(Math.round(n * 10000) / 10000);
	function add(item: PosItem, lot?: string) {
		if (!shelf.get(item.id)) return void toast(t('pos.not_in_currency', { currency: saleCur.code }), 'err');
		const serial = item.tracking === 'serial';
		if (serial && !lot) return askSerial(item);
		if (serial && cart.some((c) => c.lots?.some((l) => l.lot === lot))) return void toast(t('lot.duplicate', { lot: lot! }), 'err');
		q = '';
		const at = cart.findIndex((c) => c.item.id === item.id && !c.discount);
		if (at < 0) return void cart.push({ item, quantity: '1', discount: '', lots: lot ? [{ lot, quantity: '1' }] : [] });
		const c = cart[at]!;
		c.quantity = round4(Number(c.quantity) + 1);
		if (!lot) return;
		c.lots ??= [];
		const same = c.lots.find((l) => l.lot === lot);
		if (same) same.quantity = round4(Number(same.quantity) + 1);
		else c.lots.push({ lot, quantity: '1' });
	}
	function step(i: number, by: number) {
		const c = cart[i]!;
		if (by > 0 && c.item.tracking === 'serial') return askSerial(c.item);
		const n = Number(c.quantity) + by;
		if (n <= 0) return void cart.splice(i, 1);
		c.quantity = round4(n);
		// One unit less: the last batch or serial scanned goes first.
		const last = c.lots?.at(-1);
		if (by < 0 && last && c.lots!.reduce((a, l) => a + Number(l.quantity), 0) > n) {
			if (Number(last.quantity) > 1) last.quantity = round4(Number(last.quantity) - 1);
			else c.lots!.pop();
		}
	}
	function clearCart() {
		cart = [];
		orderDiscount = '';
		customer = null;
		taxFree = '';
		attempt = null;
		// Money a terminal took for the abandoned cart never pays the next one: it is listed as unused (use it or pay it back).
		if (approved.length) {
			approved = [];
			refresh().then(() => (unusedOpen = unused.length > 0));
		}
	}

	// --- Customer --------------------------------------------------------------------------------------
	let customersOpen = $state(false);
	let matching = $state<PosCustomer[]>([]);
	let cq = $state('');
	// Search only (2+ characters), answered by the server with names and TRNs.
	$effect(() => {
		const q = cq.trim();
		if (q.length < 2) return void (matching = []);
		const timer = setTimeout(() => {
			get<PosCustomer[]>(`${base}/customers?q=${encodeURIComponent(q)}`).then((list) => void (cq.trim() === q && (matching = list)), toastError);
		}, 250);
		return () => clearTimeout(timer);
	});
	function chooseCustomer() {
		customersOpen = true;
		cq = '';
	}
	function pick(c: PosCustomer | null) {
		// The walk-in customer is the default; choosing it explicitly is the same.
		customer = c && c.id !== pos?.settings.walk_in_customer_id ? c : null;
		customersOpen = false;
		// Its loyalty points, to pay with (docs/POS.md "Loyalty points").
		points = null;
		if (customer && pos?.settings.loyalty) get<{ points: string; worth: string }>(`${base}/loyalty?customer=${customer.id}`).then((p) => void (customer?.id === c?.id && (points = p)), () => {});
	}
	let points = $state<{ points: string; worth: string } | null>(null);
	let usePoints = $state('');

	// --- Payment and receipt ---------------------------------------------------------------------------
	let payOpen = $state(false);
	/** A tourist's tax-free tag (Tax Refunds for Tourists Scheme); the server checks the scheme and its AED 250 minimum. */
	let taxFree = $state('');
	let card = $state('');
	let cash = $state('');
	let payError = $state('');
	// Card terminals from terminal plugins; '' records the card by hand.
	let terminals = $state<Terminal[]>([]);
	let terminalChoice = $state('');
	let terminalTx = $state<TerminalTx | null>(null);
	let terminalBusy = $state(false);
	// Card payments terminals approved for this sale, not yet recorded: money taken, kept until the sale is.
	let approved = $state<Tender[]>([]);
	// The terminal charge or refund in progress: its operation id is sent again on a retry, never a new one.
	let attempt = $state<{ id: string; amount: string; about: string } | null>(null);
	const chosen = $derived(terminals.find((x) => `${x.install}|${x.id}` === terminalChoice));

	/** The operation of a charge (`about` the terminal) or refund (`about` the sale) of `amount`: the one in progress when it is the same, else a new one. */
	function operation(amount: string, about: string) {
		if (!attempt || !sameAmount(attempt.amount, amount) || attempt.about !== about) attempt = { id: crypto.randomUUID(), amount, about };
		return attempt.id;
	}

	/** Runs one terminal operation to its end: polls every 5 seconds (as Adyen suggests); Cancel asks the terminal to stop. */
	async function onTerminal(start: () => Promise<TerminalTx>): Promise<TerminalTx> {
		terminalBusy = true;
		try {
			let tx = (terminalTx = await start());
			while (tx.status === 'pending') {
				await new Promise((r) => setTimeout(r, 5000));
				tx = terminalTx = await post<TerminalTx>(`${base}/terminal/status`, { operation: tx.operation });
			}
			attempt = null; // over: a new charge is a new operation
			return tx;
		} catch (e) {
			if (refused(e)) attempt = null; // nothing was sent under it
			throw e;
		} finally {
			terminalBusy = false;
		}
	}
	async function cancelTerminal() {
		if (!terminalTx) return;
		terminalTx = await post<TerminalTx>(`${base}/terminal/cancel`, { operation: terminalTx.operation }).catch((e) => (toastError(e), terminalTx));
	}
	let fxCode = $state('');
	let fxAmount = $state('');
	const fxRate = $derived(currencies.find((c) => c.code === fxCode)?.rate ?? '');
	const foreign = $derived(cur === 'AED' && fxCode && fxRate ? { currency: fxCode, amount: fxAmount, rate: fxRate } : undefined);
	type Quote = { quote: string; total: string; lines: Line[]; exchange_rate?: string };
	let quote = $state<Quote | null>(null);
	const dueNow = $derived(quote?.total ?? totals.tax_inclusive);
	const cartLines = () => cart.map((c) => ({ item_id: c.item.id, quantity: c.quantity, discount_percent: compound(c.discount, orderDiscount) || undefined, lots: c.lots?.length ? $state.snapshot(c.lots) : undefined }));
	const pay = $derived(tenderState(dueNow, card, cash, foreign, customer ? usePoints : ''));
	// What card and cash settle: the total less what loyalty points pay.
	const owed = $derived(
		customer && Number(usePoints) > 0 && Number(usePoints) <= Number(dueNow) ? sumAmounts([dueNow, `-${usePoints.trim()}`]) : dueNow
	);
	// The till's id for the sale in the payment window, the same on every retry (`client_id`): a sale whose
	// answer was lost, or that went to the offline queue, is never recorded twice.
	let saleId = $state<string | null>(null);
	let saleSession = $state<string | undefined>();
	// Another cart is another sale: the id kept to retry a sale whose answer was lost never records a different one.
	$effect(() => {
		void [cart.map((c) => [c.item.id, c.quantity, c.discount, c.lots?.map((l) => `${l.lot}:${l.quantity}`).join()]), orderDiscount, customer?.id, cur];
		saleId = null;
		saleSession = undefined;
		quote = null;
	});

	// A session is its own till: nothing of the cart, its price or the cash forms goes into the next one.
	let cartOf: string | undefined;
	$effect(() => {
		const id = session?.id;
		untrack(() => {
			if (cartOf && cartOf !== id) {
				approved = [];
				clearCart();
				[saleId, saleSession, quote, payOpen, cashOpen] = [null, undefined, null, false, false];
				moveAmount = moveReason = '';
			}
			cartOf = id;
		});
	});

	// Card payments a terminal approved that no sale recorded (the till reloaded, the sale failed): shown on load
	// and at closing, to use for the sale on the till or pay back to the card.
	let unusedOpen = $state(false);
	const unused = $derived(session?.report.unused_approvals ?? []);
	const opAmount = (o: TerminalOp) => o.tx?.amount || o.amount;
	const opTerminal = (o: TerminalOp) => terminals.find((x) => x.install === o.install && x.id === o.terminal);
	const fits = (o: TerminalOp) =>
		o.kind === 'sale' && cart.length > 0 && o.currency === cur && !approved.some((a) => a.terminal?.operation === o.id) &&
		Number(sumAmounts([...approved.map((a) => a.amount), opAmount(o)])) <= Number(totals.tax_inclusive);
	function useApproval(o: TerminalOp) {
		approved.push({ method: 'card', amount: opAmount(o), terminal: { operation: o.id } });
		unusedOpen = false;
		startPay();
	}
	async function payBack(o: TerminalOp) {
		busy = true;
		try {
			const op = operation(opAmount(o), o.id);
			const tx = await onTerminal(() => post<TerminalTx>(`${base}/terminal/refund`, { operation: op, approval: o.id }));
			if (tx.status === 'approved') toast(t('pos.unused_paid_back'));
			else toast(tx.message || t(`pos.terminal.${tx.status}`), 'err');
			await refresh();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
	let receipt = $state<Receipt | null>(null);
	let receiptOpen = $state(false);
	let receiptEl = $state<HTMLElement>();

	async function startPay() {
		if (busy) return;
		const client_id = (saleId ??= crypto.randomUUID());
		saleSession ??= session?.id;
		if (!quote) {
			busy = true;
			try {
				const priced = await post<Quote>(`${base}/sales`, {
					preview: true, client_id, session_id: saleSession, device, customer_id: customer?.id, currency: cur, lines: cartLines()
				});
				if (saleId !== client_id) return; // the cashier edited the cart meanwhile
				quote = priced;
			} catch (e) {
				if (saleId !== client_id) return;
				if (!isNetwork(e)) return void toast(describe(e), 'err');
				if (!store.durable) return void toast(t('pos.storage_needed'), 'err');
				if (customer || approved.length) return void toast(t('pos.needs_network'), 'err');
				offline = true;
			} finally {
				busy = false;
			}
		}
		card = approved.length ? sumAmounts(approved.map((a) => a.amount)) : '';
		cash = '';
		usePoints = '';
		fxAmount = '';
		fxCode = cur === 'AED' ? (currencies[0]?.code ?? '') : '';
		payError = '';
		payOpen = true;
	}
	// Without the network the till sells to walk-in customers for cash or a manually recorded card.
	const queueable = $derived(store.durable && !customer && !chosen && !approved.length);

	type Recording = {
		till: Till;
		entry: Queued<SaleBody, Receipt>;
		given: Tender[];
		printable: boolean;
	};
	let recording = $state.raw<Recording | null>(null);

	async function complete() {
		if (recording) return sendReserved(recording);
		// No VAT outside the registration, also without the network: before any money is taken (the server checks it too).
		if (pos?.vat && cart.some((c) => !['E', 'O'].includes(c.item.tax_category)) && !registeredForPurchase(pos.vat.registered, pos.vat, today())) {
			return void (payError = t('pos.vat_outside'));
		}
		if (!quote && cart.some(noPrice)) return void (payError = t('pos.not_in_currency', { currency: cur }));
		// What the receipt will say, from one reading of the settings: they can be read again while this waits.
		const lines = quote?.lines ?? cart.map((c) => toLine(c, orderDiscount, saleCur));
		const currency = { code: cur, rate: quote?.exchange_rate ?? saleCur.rate };
		const [rates, change] = [currencies, foreign];
		// What else the server would refuse the sale for, before a card is charged or a receipt printed.
		const refusal = pos && saleRefused(pos, {
			lines, items, currency, tag: taxFree,
			cash: sumAmounts([owed, `-${card || '0'}`]), named: !!customer
		});
		if (refusal) return void (payError = tc(refusal === 'cdd_required' ? 'err' : 'v', refusal));
		busy = true;
		payError = '';
		terminalTx = null;
		saleId ??= crypto.randomUUID();
		try {
			if (await till?.closing()) {
				busy = false;
				return void (payError = t('pos.retry_close'));
			}
			if (till) await countQueue(); // another tab may have queued meanwhile
		} catch {
			busy = false;
			return void (payError = t('pos.storage_needed'));
		}
		let given = tenders(card, cash, change);
		if (customer && Number(usePoints) > 0) given = [{ method: 'loyalty', amount: usePoints.trim() }, ...given];
		// A card on a terminal: paid there first; the sale is recorded only once the terminal approves. What a
		// terminal already approved for this sale stays its card payment; only the rest is charged.
		const term = chosen;
		if (approved.length || (term && given.some((g) => g.method === 'card'))) {
			try {
				// The sale needs the network once the card is paid: waiting offline sales go first.
				if (queued) await sync();
				if (!quote || queued) throw new ApiError(0, 'network', t('pos.needs_network'));
				const due = cardDue(card, approved);
				// Without a terminal chosen, the rest of the card amount is recorded by hand.
				const byHand: Tender[] = Number(due) > 0 && !term ? [{ method: 'card', amount: due }] : [];
				if (Number(due) > 0 && term) {
					const op = operation(due, terminalChoice);
					const tx = await onTerminal(() =>
						post<TerminalTx>(`${base}/terminal/sale`, { operation: op, install: term.install, terminal: term.id, amount: due, currency: cur })
					);
					if (tx.status !== 'approved') {
						busy = false;
						return void (payError = tx.message || t(`pos.terminal.${tx.status}`));
					}
					approved.push({ method: 'card', amount: tx.amount || due, terminal: { operation: tx.operation } });
					const left = cardDue(card, approved);
					if (Number(left) > 0) {
						busy = false;
						return void (payError = t('pos.partial', { amount: money(sumAmounts(approved.map((a) => a.amount)), cur), left: money(left, cur) }));
					}
				}
				given = [...approved, ...byHand, ...given.filter((g) => g.method !== 'card')];
			} catch (e) {
				busy = false;
				return void (payError = isNetwork(e) ? t('pos.needs_network') : describe(e));
			}
		}
		const body: SaleBody = {
			customer_id: customer?.id,
			lines: cartLines().map((line, i) => {
				const price = quote?.lines[i];
				return { ...line, unit_price: price?.unit_price, tax_category: price?.tax_category, exemption_code: price?.exemption_code };
			}),
			payments: given,
			currency: cur,
			device,
			client_id: saleId,
			session_id: saleSession,
			quote: quote?.quote,
			tax_free_tag: taxFree.trim() || undefined
		};
		try {
			// A tab that comes online waits for earlier numbers. Offline printing can continue behind them.
			if (queued) await sync();
			const online = !!quote && !queued;
			if (!online && !queueable) throw new ApiError(0, 'network', t('pos.needs_network'));
			// Without the network the receipt is printed first: a rate the server would refuse is refused now.
			const used = [...given.map((g) => g.currency), currency.code];
			if (!online && rates.some((c) => used.includes(c.code) && !rateIsFresh(c))) throw new ApiError(409, 'rate_outdated', '');
			if (!till || !session || session.id !== saleSession) throw new ApiError(0, 'network', t('pos.needs_network'));
			const entry = await reserve(till, session, body, { lines, sale: currency, given, rates }, online);
			if (online) return await sendReserved({ till, entry, given, printable: queueable });
			await countQueue().catch(() => void queued++); // stored already: its receipt is printed whatever counting says
			done(entry.receipt, given);
		} catch (e) {
			payError = describe(e);
		} finally {
			busy = false;
		}
	}

	/** One counter for both paths. A reload before the reply can resend this exact numbered sale. */
	async function reserve(till: Till, session: Session, body: SaleBody, printed: { lines: Line[]; sale: SaleCurrency; given: Tender[]; rates: PosCurrency[] }, online: boolean) {
		const soldAt = new Date().toISOString();
		const { lines, sale: currency, given } = printed;
		body.lines = body.lines.map((l, i) => ({
			...l, unit_price: lines[i]!.unit_price, tax_category: lines[i]!.tax_category, exemption_code: lines[i]!.exemption_code
		}));
		// The seller as kept in the encrypted copy (the app shell offline knows only the name).
		const profile = (await till.cache<{ profile?: CompanyProfile }>('state'))?.profile ?? app.company?.profile;
		const { series, next_receipt } = session;
		// What the receipt values other currencies at: the server books the same, or asks for the price again.
		const rates = Object.fromEntries([
			...printed.rates.filter((c) => given.some((g) => g.currency === c.code)).map((c) => [c.code, c.rate]),
			...(currency.code !== 'AED' && !body.quote ? [[currency.code, currency.rate]] : [])
		]);
		return till.enqueue<SaleBody, Receipt>(next_receipt, async (seq) => {
			const sale: SaleBody = { ...body, receipt_seq: seq };
			if (queueable) sale.offline = { seq, sold_at: soldAt };
			sale.rates = rates;
			const r = offlineReceipt({ number: receiptNumber(series, seq), soldAt, seller: profile!, ...printed });
			return { entry: { seq, body: sale, receipt: r }, number: r.document.number ?? '' };
		}, online);
	}

	/** A retry uses the original session, client id, quote, tenders and number, even after closing the dialog. */
	async function sendReserved(pending: Recording) {
		const { till, entry, given, printable } = pending;
		recording = pending;
		busy = true;
		payError = '';
		try {
			const body = { ...entry.body, offline: undefined };
			const issued = await post<Receipt>(`${base}/sales`, body);
			await till.settle(entry, 'issued');
			recording = null;
			offline = false;
			done(issued, given);
		} catch (e) {
			if (isNetwork(e) && printable) {
				// The receipt and its number were committed before the request went out.
				await till.settle(entry, 'waiting').catch(() => {});
				recording = null;
				await countQueue().catch(() => void queued++);
				offline = true;
				done(entry.receipt, given);
			} else {
				payError = describe(e);
				if (refused(e)) {
					const released = await till.settle(entry, 'refused');
					recording = null;
					if (!released) {
						await countQueue();
						syncFailed = queued ? { seq: entry.seq, ticket: entry.ticket } : null;
						await till.log({ at: new Date().toISOString(), number: entry.receipt.document.number ?? '', status: 'failed', message: payError });
					}
					if (e instanceof ApiError && ['quote_changed', 'number_taken', 'session_closed'].includes(e.error)) {
						[saleId, quote, payOpen] = [null, null, false];
						toast(payError, 'err');
						await refresh();
					}
				}
			}
		} finally {
			busy = false;
		}
	}

	function done(r: Receipt, given: ReturnType<typeof tenders>) {
		// The server's number for an online sale: the next offline one follows it, even before a refresh.
		const s = pos?.session;
		const n = s && !r.offline && r.document.number?.startsWith(s.series) ? Number(r.document.number.slice(s.series.length)) : NaN;
		if (s && n >= s.next_receipt) s.next_receipt = n + 1;
		// What is on the shelf now (the catalogue is not fetched again after each sale; one still on the device is in `waiting`).
		if (!r.offline)
			for (const l of r.document.lines) {
				const item = items.find((i) => i.id === l.item_id);
				if (item?.on_hand != null) item.on_hand = round4(Number(item.on_hand) - Number(l.quantity));
			}
		approved = [];
		saleId = null;
		payOpen = false;
		cartOpen = false;
		clearCart();
		show(r, true);
		if (given.some((g) => g.method === 'cash')) kickDrawer(cid);
		toast(t(r.offline ? 'pos.queued' : 'pos.sold', { number: r.document.number ?? '' }));
		if (!r.offline) refresh();
	}

	function show(r: Receipt, sale = false) {
		receipt = r;
		receiptOpen = true;
		if (sale && loadPrinter(cid).autoPrint) setTimeout(print, 50);
	}
	/** Straight to a connected thermal printer, else the print dialog. */
	async function print() {
		if (receipt && (await printDirect(cid, receipt))) return;
		if (receiptEl) printReceipt(receiptEl);
	}

	// --- Refunds ---------------------------------------------------------------------------------------
	let refundOpen = $state(false);
	let refundNo = $state('');
	let sale = $state<Receipt | null>(null);
	let back = $state<string[]>([]);
	let refundMethod = $state<'cash' | 'card' | 'loyalty'>('cash');
	// A sale to a named customer can be paid back as points when the shop runs them.
	const refundMethods = $derived<('cash' | 'card' | 'loyalty')[]>(
		pos?.settings.loyalty && sale?.document.currency === 'AED' && sale.document.customer_id && sale.document.customer_id !== pos.settings.walk_in_customer_id ? ['cash', 'card', 'loyalty'] : ['cash', 'card']
	);
	let refundReason = $state('');
	let refundError = $state('');
	let refundSession = $state<string | undefined>();
	let refundId = $state<string | null>(null); // the till's id for this refund, the same on every retry
	// Each card keeps its own id while waiting for an answer or recording an approval; the refund stays locked meanwhile.
	let cardOps = $state<Record<string, { id: string; amount: string }>>({});
	// Amounts of the server carry at most two decimals.
	const cents = (v: string) => {
		const d = parseDec(v) ?? { v: 0n, s: 2 };
		return d.s >= 2 ? d.v / 10n ** BigInt(d.s - 2) : d.v * 10n ** BigInt(2 - d.s);
	};
	// The last refund recording sent and not answered for sure: sent again as it was (kept across the dialog).
	let sent = $state<{ sale: string; body: Record<string, unknown> } | null>(null);
	// Keep every field and the lookup fixed until we know the outcome, including after closing the dialog.
	const refundPending = $derived(!!sent || Object.keys(cardOps).length > 0);
	const refundLocked = $derived(busy || refundPending);
	const recent = $derived((session?.documents ?? []).filter((d) => d.kind === 'invoice').slice(0, 8));
	const badReturn = (qty: string) => !!qty.trim() && !parseDec(qty);
	const refundLines = $derived(
		sale ? back.map((qty, i) => ({ line: i, quantity: qty.trim() })).filter((l) => Number(l.quantity) > 0) : []
	);
	// The server allocates the rounding over a sale's refunds so they add up to it (docs/POS.md): only its figure for
	// what is chosen now is shown and paid back.
	let preview = $state<{ key: string; total?: string; error?: string } | null>(null);
	let previewTry = $state(0);
	const refundKey = $derived(sale ? `${sale.document.id}:${refundMethod}:${JSON.stringify(refundLines)}` : '');
	const refundTotal = $derived(preview?.key === refundKey ? preview.total : undefined);
	const previewError = $derived(!refundPending && preview?.key === refundKey ? preview.error : '');
	const askTotal = () =>
		post<{ total: string }>(`${base}/sales/${sale!.document.id}/refund`, { lines: refundLines, session_id: refundSession, method: refundMethod, preview: true });
	$effect(() => {
		void previewTry;
		const key = refundKey;
		if (!key || !refundLines.length || refundLocked) return;
		let active = true;
		const timer = setTimeout(async () => {
			try {
				const { total } = await askTotal();
				if (active) preview = { key, total };
			} catch (e) {
				if (active) preview = { key, error: describe(e) || t('err.unknown') };
			}
		}, 250);
		return () => {
			active = false;
			clearTimeout(timer);
		};
	});

	function startRefund() {
		if (refundPending || busy) return void (refundOpen = true);
		refundId = null;
		refundSession = session?.id;
		refundNo = '';
		sale = null;
		refundReason = '';
		refundError = '';
		refundOpen = true;
	}
	async function findSale(id?: string) {
		if (refundLocked) return;
		busy = true;
		refundError = '';
		try {
			sale = await get<Receipt>(id ? `${base}/sales/${id}` : `${base}/sales?number=${encodeURIComponent(refundNo.trim())}`);
			preview = null;
			refundMethod = 'cash';
			back = sale.document.lines.map(() => '');
		} catch (e) {
			refundError = e instanceof ApiError && e.status === 404 ? t('pos.no_receipt') : errorText(e);
		} finally {
			busy = false;
		}
	}
	const left = (i: number) => round4(Number(sale!.document.lines[i]!.quantity) - Number(sale!.returned[i] ?? 0));
	async function doRefund() {
		busy = true;
		refundError = '';
		try {
			const saleId = sale!.document.id;
			// A recording whose answer was lost is sent again exactly as it was (its id, its terminal approval): the
			// server replays it. A new preview would count against the quantities it may already have taken.
			if (sent && sent.sale !== saleId) return;
			let body = sent?.body ?? null;
			if (!body) {
				// Back to the cards on the terminals that took them, each its own share (a sale paid on two cards), when their
				// plugin refunds; what no terminal pays back goes back by hand.
				const back: { operation: string }[] = [];
				if (refundMethod === 'card') {
					// Sent again after a failed recording, the same refund answers as approved: it is paid back once.
					const { total } = await askTotal(); // the server's amount, never the estimate
					let rest = cents(total);
					for (const c of sale!.cards ?? []) {
						const term = terminals.find((x) => x.install === c.install && x.id === c.terminal && x.refunds);
						const share = rest < cents(c.left) ? rest : cents(c.left);
						if (!term || share <= 0n) continue;
						const amount = fmtCents(share);
						const key = `${sale!.document.id}:${c.transaction_id}`;
						const tx = await cardRefund(cardOps, key, amount, (operation) =>
							onTerminal(() => post<TerminalTx>(`${base}/terminal/refund`, { operation, sale_id: saleId, card: c.transaction_id, amount }))
						);
						if (tx.status !== 'approved') return void (refundError = tx.message || t(`pos.terminal.${tx.status}`));
						back.push({ operation: tx.operation });
						rest -= share;
					}
				}
				body = { lines: refundLines, session_id: refundSession, method: refundMethod, terminals: back, reason: refundReason.trim() || undefined, client_id: (refundId ??= crypto.randomUUID()) };
				sent = { sale: saleId, body };
			}
			const r = await post<Receipt>(`${base}/sales/${saleId}/refund`, body);
			sent = null;
			attempt = null;
			cardOps = {};
			refundId = null;
			refundOpen = false;
			show(r, true);
			if (refundMethod === 'cash') kickDrawer(cid);
			toast(t('pos.refunded', { number: r.document.number ?? '' }));
			refresh();
		} catch (e) {
			refundError = describe(e);
			if (refused(e) && sent) [refundId, sent, preview] = [null, null, null];
		} finally {
			busy = false;
		}
	}

	// --- Cash in and out, closing -----------------------------------------------------------------------
	let cashOpen = $state(false);
	let moveKind = $state<'in' | 'out'>('in');
	let moveAmount = $state('');
	let moveReason = $state('');
	let moveErrors = $state<Record<string, string>>({});
	async function moveCash(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		moveErrors = {};
		try {
			const s = await post<Session>(`${base}/sessions/${session!.id}/cash`, { kind: moveKind, amount: moveAmount.trim(), reason: moveReason.trim() });
			pos = { ...pos!, session: s };
			cashOpen = false;
			moveAmount = moveReason = '';
			toast(t('pos.cash_saved'));
		} catch (err) {
			moveErrors = fieldErrors(err);
			if (!Object.keys(moveErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	let closeOpen = $state(false);
	let counted = $state('');
	let closeNote = $state('');
	let closeErrors = $state<Record<string, string>>({});
	let closed = $state<Session | null>(null);
	let countedForeign = $state<Record<string, string>>({});
	let overrideReason = $state('');
	const isAdmin = $derived(app.company?.role === 'owner' || app.company?.role === 'admin');
	let printerOpen = $state(false);
	// Expected cash can be negative (refunds above takings): negate the string, never prefix a second minus.
	const negate = (v: string) => (v.startsWith('-') ? v.slice(1) : `-${v}`);
	const diff = $derived(session && parseDec(counted) ? sumAmounts([counted, negate(session.report.expected_cash)]) : null);
	async function closeSession(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		closeErrors = {};
		// Sales another tab queued count too: the device's queue decides, and no tab queues one while closing.
		const closingTill = till;
		if (closingTill && !(await closingTill.beginClose().catch(() => false))) {
			queued = await closingTill.pending().then((q) => q.length, () => queued);
			toast(queued ? t('pos.close_queued', { n: queued }) : t('pos.retry_close'), 'err');
			busy = false;
			return;
		}
		try {
			const counted_foreign = Object.entries(countedForeign).filter(([, v]) => v?.trim()).map(([currency, amount]) => ({ currency, amount: amount.trim() }));
			const override_reason = unused.length ? overrideReason.trim() || undefined : undefined;
			closed = await post<Session>(`${base}/sessions/${session!.id}/close`, { counted: counted.trim(), counted_foreign, note: closeNote.trim() || undefined, override_reason });
			overrideReason = '';
			pos = { ...pos!, session: null };
			countedForeign = {};
			await closingTill?.markClosed(); // a tab still open on this session queues nothing more
			await closingTill?.shred(); // nothing waits any more: the session's records and key go
			till = null;
			localStorage.removeItem(lastSession(cid));
			localStorage.removeItem(`pos-shell:${cid}`); // nothing left to sell offline
			closeOpen = false;
			counted = closeNote = '';
			toast(t('pos.closed'));
		} catch (err) {
			if (err instanceof ApiError && err.error === 'session_closed') {
				await closingTill?.markClosed();
				closeOpen = false;
				await refresh();
			} else {
				await closingTill?.endClose(refused(err) || signedOff(err)); // an earlier attempt is marked by the till itself
			}
			closeErrors = fieldErrors(err);
			if (!refused(err) && !signedOff(err)) toast(t('pos.retry_close'), 'err');
			else if (!Object.keys(closeErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
	async function report(s: Session) {
		try {
			downloadBlob(await getBlob(`${base}/sessions/${s.id}/report`), reportFile(s));
		} catch (e) {
			toastError(e);
		}
	}
	const signed = (d: string | null) => (d && Number(d) > 0 ? t('pos.over') : d && Number(d) < 0 ? t('pos.short') : '');
</script>

<svelte:head><title>{t('pos.title')} · {t('app.name')}</title></svelte:head>
<svelte:window onkeydown={onKey} />

<div class="pos">
	<header class="bar">
		<a class="btn ghost sm exit" href="/c/{cid}" aria-label={t('pos.exit')}><Icon name="chevron" size={16} /><span class="hide-sm">{t('pos.exit')}</span></a>
		<div class="grow title">
			<span class="strong">{t('pos.title')}</span>
			{#if session}<span class="muted small">{zNumber(session.number)}{session.register ? ` · ${session.register}` : ''}{session.location != null ? ` · ${session.location || t('stk.main')}` : ''} · {session.cashier}</span>{/if}
		</div>
		{#if noNetwork || (session && (queued || syncFailed))}
			<button class="badge {syncFailed ? 'danger' : noNetwork ? 'warn' : 'info'} sync" onclick={showLog} aria-live="polite">
				<Icon name={noNetwork ? 'offline' : 'refresh'} size={14} />{noNetwork ? t('pos.offline') : t('pos.online')}{queued ? ` · ${t('pos.queued_n', { n: queued })}` : ''}
			</button>
		{/if}
		{#if unused.length}
			<button class="badge danger sync" onclick={() => (unusedOpen = true)}><Icon name="alert" size={14} />{t('pos.unused_n', { n: unused.length })}</button>
		{/if}
		{#if session}
			{#if pos?.can_refund}<button class="btn sm" onclick={startRefund} aria-label={t('pos.refund')}><Icon name="refresh" size={16} /><span class="hide-sm">{t('pos.refund')}</span></button>{/if}
			<button class="btn sm" onclick={() => (cashOpen = true)} aria-label={t('pos.cash_move')}><Icon name="wallet" size={16} /><span class="hide-sm">{t('pos.cash_move')}</span></button>
			<button class="btn sm" onclick={() => ((closeOpen = true), (closed = null))} aria-label={t('pos.close')}><Icon name="lock" size={16} /><span class="hide-sm">{t('pos.close')}</span></button>
		{/if}
		<button class="btn ghost sm icon" onclick={() => (printerOpen = true)} title={t('pos.printer')} aria-label={t('pos.printer')}><Icon name="printer" size={18} /></button>
		<a class="btn ghost sm icon" href="/c/{cid}/pos/sessions" title={t('pos.sessions')} aria-label={t('pos.sessions')}><Icon name="sliders" size={18} /></a>
	</header>

	{#if error}
		<div class="center"><div class="alert danger" role="alert">{error}</div></div>
	{:else if !pos}
		<div class="center" aria-busy="true"><div class="skeleton" style="height: 240px; width: min(420px, 90vw)"></div></div>
	{:else if !canSell}
		<div class="center"><div class="card narrow"><p>{t('pos.no_role')}</p></div></div>
	{:else if recording}
		<div class="center">
			<div class="card narrow stack">
				<p role="status" dir="auto">{t('pos.sale_retry', { number: recording.entry.receipt.document.number ?? '' })}</p>
				<button class="btn primary" disabled={busy} onclick={() => (payOpen = true)}>{t('pos.pay_title')}</button>
			</div>
		</div>
	{:else if !session}
		<div class="center">
			<form class="card narrow stack loose" onsubmit={openSession}>
				<div class="stack tight">
					<h1>{t('pos.open_title')}</h1>
					<p class="muted">{t('pos.open_sub')}</p>
				</div>
				{#if closed}
					<div class="alert ok row between">
						<span>{t('pos.closed')} · {zNumber(closed.number)} · {t('pos.difference')} {money(closed.report.difference)} {signed(closed.report.difference)}</span>
						<button type="button" class="btn sm" onclick={() => report(closed!)}><Icon name="download" size={16} />{t('pos.z_report')}</button>
					</div>
				{/if}
				<Field id="pos-float" label={t('pos.float')} bind:value={float} inputmode="decimal" dir="ltr" placeholder="0.00" error={openErrors.float} />
				{#if pos.settings.registers?.length}
					<Field id="pos-register" label={t('pos.register')} bind:value={register} placeholder={t('pos.pick_register')} options={pos.settings.registers.map((r) => ({ value: r.name, label: r.name }))} error={openErrors.register} />
				{:else}
					<Field id="pos-register" label={t('pos.register')} bind:value={register} optional maxlength={60} hint={t('pos.register_hint')} error={openErrors.register} />
				{/if}
				<button class="btn primary block big" type="submit" disabled={busy}>{t('pos.open')}</button>
			</form>
		</div>
	{:else}
		<div class="till">
			<section class="catalogue" aria-label={t('nav.items')}>
				<div class="row search">
					<input
						class="grow"
						type="search"
						bind:this={searchEl}
						bind:value={q}
						onkeydown={onSearchKey}
						placeholder={t('pos.search')}
						aria-label={t('pos.search')}
						autocomplete="off"
					/>
					<button class="btn icon" onclick={() => (scanOpen = true)} title={t('pos.scan')} aria-label={t('pos.scan')}><Icon name="camera" /></button>
				</div>
				{#if currencies.length}
					<div class="tabs cats" role="tablist" aria-label={t('pos.currency')}>
						{#each [AED, ...currencies] as c (c.code)}
							<button role="tab" aria-selected={cur === c.code} disabled={cart.length > 0 && cur !== c.code} onclick={() => (saleCode = c.code)}>{c.code}</button>
						{/each}
					</div>
				{/if}
				{#if categories.length}
					<div class="tabs cats" role="tablist" aria-label={t('items.category')}>
						<button role="tab" aria-selected={!category} onclick={() => (category = '')}>{t('pos.all')}</button>
						{#each categories as c (c)}
							<button role="tab" aria-selected={category === c} onclick={() => (category = c)}>{c}</button>
						{/each}
					</div>
				{/if}
				{#if !items.length}
					<p class="empty">{t(busy ? 'common.loading' : noNetwork ? 'pos.no_catalogue' : 'pos.no_items')}</p>
				{:else if !shown.length}
					<p class="empty">{t('items.none_found')}</p>
				{:else}
					<div class="tiles">
						{#each shown as i (i.id)}
							<button class="tile" onclick={() => add(i)} disabled={!shelf.get(i.id)}>
								<span class="tname">{i.name}</span>
								<span class="row between">
									<span class="strong">{shelf.get(i.id) ? money(shelf.get(i.id), cur) : '—'}</span>
									{#if i.on_hand !== null}<span class="badge {Number(inStock(i)) <= 0 ? 'warn' : ''}">{num(inStock(i))}</span>{/if}
								</span>
							</button>
						{/each}
					</div>
				{/if}
			</section>

			<aside class="cart" class:open={cartOpen} aria-label={t('pos.cart')}>
				<div class="row between cust">
					<div class="stack tiny grow">
						<span class="strong ellipsis" dir="auto">{customer ? customer.name : t('pos.walk_in')}</span>
						<span class="small muted">{customer && !customer.consumer ? t('pos.b2b_note') : t('pos.b2c_note')}</span>
					</div>
					<button class="btn sm" onclick={chooseCustomer}><Icon name="users" size={16} />{t('pos.change_customer')}</button>
					<button class="btn sm icon only-sm" onclick={() => (cartOpen = false)} aria-label={t('common.close')}><Icon name="x" size={16} /></button>
				</div>

				<div class="lines">
					{#if !cart.length}
						<p class="muted small pad">{t('pos.cart_empty')}</p>
					{/if}
					{#each cart as c, i (i)}
						<div class="line">
							<div class="row between">
								<span class="strong grow ellipsis" dir="auto">{c.item.name}</span>
								<span class="strong num">{money(lineGross(totals, i), cur)}</span>
							</div>
							{#if c.lots?.length}
								<span class="small muted lots" dir="ltr">{c.lots.map((l) => (Number(l.quantity) === 1 ? l.lot : `${l.lot} × ${num(l.quantity)}`)).join(', ')}</span>
							{/if}
							<div class="row">
								<button class="btn sm icon" onclick={() => step(i, -1)} aria-label={t('pos.less')}>−</button>
								<input class="qty" bind:value={c.quantity} inputmode="decimal" dir="ltr" aria-label={t('pos.qty')} aria-invalid={!quantityOk(c.quantity)} readonly={c.item.tracking === 'serial'} />
								<button class="btn sm icon" onclick={() => step(i, 1)} aria-label={t('pos.more')}>+</button>
								<span class="small muted grow">× {money(shelfPrice(c.item, saleCur, c.quantity), cur)}</span>
								{#if Number(limit) > 0}
									<input class="disc" bind:value={c.discount} inputmode="decimal" dir="ltr" placeholder="%" aria-label={t('pos.line_discount')} aria-invalid={!percentOk(c.discount)} title={t('pos.discount_max', { n: limit })} />
								{/if}
								<button class="btn ghost sm icon" onclick={() => cart.splice(i, 1)} aria-label={t('pos.remove')}><Icon name="trash" size={16} /></button>
							</div>
							{#if !quantityOk(c.quantity)}<span class="err small" role="alert">{t('pos.qty_invalid')}</span>
							{:else if noPrice(c)}<span class="err small" role="alert">{t('pos.not_in_currency', { currency: cur })}</span>{/if}
						</div>
					{/each}
				</div>

				<div class="sum stack tight">
					{#if Number(limit) > 0 && cart.length}
						<label class="row between small">
							<span class="muted">{t('pos.order_discount')} · {t('pos.discount_max', { n: limit })}</span>
							<input class="disc" bind:value={orderDiscount} inputmode="decimal" dir="ltr" placeholder="%" aria-invalid={!percentOk(orderDiscount)} />
						</label>
					{/if}
					{#if overLimit}<p class="err" role="alert">{t('pos.discount_over', { n: limit })}</p>{/if}
					{#if cart.length > 200}<p class="err" role="alert">{t('pos.too_many_lines')}</p>{/if}
					<div class="row between small muted"><span>{t('pos.subtotal')}</span><span class="num">{money(totals.tax_exclusive, cur)}</span></div>
					{#each totals.breakdown as b (b.category)}
						<div class="row between small muted"><span>{t('pos.vat_line', { rate: b.rate !== null ? `${b.rate}%` : tc('tax', b.category) })}</span><span class="num">{money(b.tax, cur)}</span></div>
					{/each}
					{#if cur !== 'AED'}<div class="row between small muted"><span>{t('pos.vat_aed', { rate: saleCur.rate ?? '' })}</span><span class="num">{money(totals.tax_total_aed)}</span></div>{/if}
					<div class="row between total"><span>{t('pos.total')}</span><span class="num">{money(totals.tax_inclusive, cur)}</span></div>
					<div class="row">
						{#if cart.length}<button class="btn" onclick={clearCart}>{t('pos.clear')}</button>{/if}
						<button class="btn primary big grow" disabled={busy || !cart.length || overLimit || badInput} onclick={startPay}>
							{t('pos.pay', { amount: money(totals.tax_inclusive, cur) })}
						</button>
					</div>
				</div>
			</aside>

			<button class="cartbar only-sm" onclick={() => (cartOpen = true)} hidden={cartOpen}>
				<Icon name="cart" /><span class="grow">{t('pos.cart')} · {t('pos.items_n', { n: cart.length })}</span><span class="strong">{money(totals.tax_inclusive, cur)}</span>
			</button>
		</div>
	{/if}
</div>

<Modal bind:open={logOpen} title={t('pos.sync_log')}>
	<div class="stack">
		<p class="small muted">{t('pos.sync_hint')}</p>
		<div class="row">
			<button class="btn" onclick={() => sync().then(readLog)} disabled={syncing || !queued}><Icon name="refresh" size={16} />{t('pos.sync_now')}</button>
			{#if syncFailed && app.company?.role !== 'cashier'}<button class="btn danger" onclick={dropFirst}>{t('pos.sync_drop')}</button>{/if}
		</div>
		<ul class="list">
			{#each log as l (l.at + l.number)}
				<li class="list-item small">
					<span class="badge {l.status === 'failed' ? 'danger' : l.status === 'synced' ? 'ok' : 'warn'}">{tc('pos.sync', l.status)}</span>
					<span class="grow stack tiny"><span class="mono">{l.number}</span>{#if l.message}<span class="muted">{l.message}</span>{/if}</span>
					<span class="muted">{new Date(l.at).toLocaleTimeString()}</span>
				</li>
			{:else}
				<li class="list-item small muted">{t('pos.sync_empty')}</li>
			{/each}
		</ul>
	</div>
</Modal>

<!-- The printer settings save each change themselves: nothing to lose on closing. -->
<Modal bind:open={printerOpen} title={t('pos.printer')} dirty={false}>
	{#if printerOpen}<PrinterSettings {cid} />{/if}
</Modal>

<Modal bind:open={scanOpen} title={t('pos.scan')}>
	{#if scanOpen}<BarcodeScanner onscan={scan} />{/if}
</Modal>

<Modal bind:open={serialOpen} title={t('lot.serial_for', { name: serialFor?.name ?? '' })}>
	<form class="stack" onsubmit={giveSerial}>
		<p class="small muted">{t('lot.serial_needed')}</p>
		<!-- svelte-ignore a11y_autofocus -->
		<input bind:value={serialCode} dir="ltr" autocomplete="off" autofocus placeholder={t('lot.scan_serial_ph')} aria-label={t('lot.serial')} />
		<div class="row end">
			<button type="button" class="btn" onclick={() => (serialOpen = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={!serialCode.trim()}>{t('pos.add')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={customersOpen} title={t('pos.choose_customer')}>
	<div class="stack">
		<input type="search" bind:value={cq} placeholder={t('pos.customer_search')} aria-label={t('pos.customer_search')} />
		<p class="hint">{t('pos.customer_search_hint')}</p>
		<ul class="list picks">
			<li><button class="pick" onclick={() => pick(null)}><span class="grow strong">{t('pos.walk_in')}</span><span class="badge">{t('pos.b2c_note')}</span></button></li>
			{#each matching.filter((c) => c.id !== pos?.settings.walk_in_customer_id) as c (c.id)}
				<li>
					<button class="pick" onclick={() => pick(c)}>
						<span class="grow stack tiny"><span class="strong">{c.name}</span>{#if c.trn}<span class="small muted mono">{c.trn}</span>{/if}</span>
						<span class="badge {c.consumer ? '' : 'info'}">{c.consumer ? t('pos.b2c_note') : t('pos.b2b_note')}</span>
					</button>
				</li>
			{/each}
		</ul>
	</div>
</Modal>

<Modal bind:open={payOpen} title={t('pos.pay_title')}>
	<div class="stack loose">
		<div class="due"><span class="muted">{t('pos.due')}</span><span class="amount">{money(dueNow, cur)}</span></div>
		{#if quote && !sameAmount(dueNow, totals.tax_inclusive)}
			<p class="hint" role="status" dir="auto">{t('pos.repriced', { amount: money(totals.tax_inclusive, cur) })}</p>
		{/if}
		{#if recording}
			<p role="status" dir="auto">{t('pos.sale_retry', { number: recording.entry.receipt.document.number ?? '' })}</p>
		{:else}
		<div class="grid c2">
			<Field id="pay-cash" label={t('pos.cash_received')} bind:value={cash} inputmode="decimal" dir="ltr" placeholder="0.00" />
			<Field id="pay-card" label={t('pos.card_amount')} bind:value={card} inputmode="decimal" dir="ltr" placeholder="0.00" />
			{#if cur === 'AED' && customer && points && Number(points.points) > 0}
				<Field id="pay-points" label={t('loy.pay_with', { points: points.points, worth: money(points.worth, cur) })} bind:value={usePoints} inputmode="decimal" dir="ltr" placeholder="0.00" hint={t('loy.pay_hint')} />
			{/if}
		</div>
		{#if terminals.length}
			<Field id="pay-terminal" label={t('pos.terminal_choice')} bind:value={terminalChoice}
				options={[...terminals.map((x) => ({ value: `${x.install}|${x.id}`, label: x.name })), { value: '', label: t('pos.manual_card') }]} />
		{:else if isAdmin}
			<p class="small muted">{t('pos.no_terminal')} <a href="/c/{cid}/settings?tab=plugins">{t('pos.no_terminal_link')}</a></p>
		{/if}
		{#if terminalBusy || terminalTx}
			<div class="alert {terminalTx?.status === 'approved' ? 'ok' : terminalTx?.status === 'pending' || !terminalTx ? '' : 'danger'} row between" role="status" aria-live="polite">
				<span>{t(`pos.terminal.${terminalTx?.status ?? 'pending'}`)}{terminalTx?.card ? ` · ${terminalTx.card}` : ''}</span>
				{#if terminalBusy}<button type="button" class="btn sm" onclick={cancelTerminal}>{t('common.cancel')}</button>{/if}
			</div>
		{/if}
		{#if approved.length}<p class="hint">{t('pos.card_approved', { amount: money(sumAmounts(approved.map((a) => a.amount)), cur) })}</p>{/if}
		{#if cur === 'AED' && currencies.length}
			<div class="grid c2">
				<Field id="pay-fx" label={t('pos.foreign_cash')} bind:value={fxCode} options={currencies.map((c) => ({ value: c.code, label: `${c.code} · ${c.rate}` }))} />
				<Field id="pay-fx-amount" label={t('pos.amount_in', { currency: fxCode })} bind:value={fxAmount} inputmode="decimal" dir="ltr" placeholder="0.00"
					hint={fxAmount.trim() && fxRate ? `= ${money(valueIn(fxAmount, fxRate))}` : undefined} />
			</div>
		{/if}
		<div class="row">
			<button class="btn sm" onclick={() => ((cash = sumAmounts([owed, `-${card || '0'}`])), undefined)}>{t('pos.exact_cash')}</button>
			{#each quickCash(owed) as note (note)}
				<button class="btn sm" onclick={() => (cash = note)}>{money(note, cur)}</button>
			{/each}
			<button class="btn sm" onclick={() => ((card = owed), (cash = ''))}>{t('pos.all_card')}</button>
		</div>
		{#if pay.error === 'card_over'}
			<p class="err" role="alert">{t('pos.card_over')}</p>
		{:else if Number(pay.left) > 0}
			<div class="row between"><span>{t('pos.left')}</span><span class="strong num">{money(pay.left, cur)}</span></div>
		{:else if Number(pay.change) > 0}
			<div class="row between change"><span>{t('pos.change')}</span><span class="num">{money(pay.change, cur)}</span></div>
		{/if}
		<details open={!!taxFree}>
			<summary class="small">{t('tf.pos_toggle')}</summary>
			<Field id="pay-tft" label={t('tf.tag')} bind:value={taxFree} optional dir="ltr" maxlength={50} hint={t('tf.tag_hint')} />
		</details>
		{/if}
		{#if payError}<div class="alert danger" role="alert">{payError}</div>{/if}
		<button class="btn primary block big" disabled={busy || !!pay.error || Number(pay.left) > 0} onclick={complete}>{t('pos.complete')}</button>
	</div>
</Modal>

<Modal bind:open={receiptOpen} title={t('pos.receipt')}>
	{#if receipt}
		<div class="stack">
			<div class="paper"><PosReceipt {receipt} bind:el={receiptEl} /></div>
			<div class="row end">
				<button class="btn" onclick={print}><Icon name="printer" size={18} />{t('pos.print')}</button>
				<button class="btn primary" onclick={() => ((receiptOpen = false), searchEl?.focus())}>{t('pos.new_sale')}</button>
			</div>
		</div>
	{/if}
</Modal>

<Modal bind:open={refundOpen} title={t('pos.refund_title')}>
	<div class="stack loose">
		<form class="row" onsubmit={(e) => (e.preventDefault(), findSale())}>
			<input class="grow" disabled={refundLocked} bind:value={refundNo} placeholder={t('pos.receipt_number')} aria-label={t('pos.receipt_number')} dir="ltr" autocomplete="off" />
			<button class="btn" type="submit" disabled={refundLocked || !refundNo.trim()}><Icon name="search" size={16} />{t('pos.find')}</button>
		</form>
		{#if !sale && recent.length}
			<div class="stack tight">
				<span class="label">{t('pos.recent')}</span>
				<div class="row">
					{#each recent as d (d.id)}<button class="btn sm" disabled={refundLocked} onclick={() => findSale(d.id)}><span class="mono">{d.number}</span> · {money(d.total, d.currency)}</button>{/each}
				</div>
			</div>
		{/if}
		{#if sale}
			<div class="stack tight">
				<span class="strong mono">{sale.document.number}</span>
				{#each sale.document.lines as l, i (i)}
					<div class="row between rline">
						<span class="grow stack tiny">
							<span>{l.name || l.description}</span>
							<span class="small muted">{t('pos.sold_qty', { n: num(l.quantity) })}{Number(sale.returned[i]) > 0 ? ` · ${t('pos.returned_qty', { n: num(sale.returned[i]!) })}` : ''} · {t('pos.left_to_return', { n: num(left(i)) })}</span>
						</span>
						<input class="qty" bind:value={() => back[i], (typed) => (back[i] = atMost(typed ?? '', left(i)))} inputmode="decimal" dir="ltr" placeholder="0" aria-label="{t('pos.return_qty')}: {l.name || l.description}" aria-invalid={badReturn(back[i]!)} disabled={refundLocked || Number(left(i)) <= 0} />
						<button class="btn sm" onclick={() => (back[i] = left(i))} disabled={refundLocked || Number(left(i)) <= 0}>{t('pos.all')}</button>
					</div>
				{/each}
			</div>
			<div class="tabs seg" role="tablist" aria-label={t('pos.refund_method')}>
				{#each refundMethods as m (m)}
					<button role="tab" disabled={refundLocked} aria-selected={refundMethod === m} onclick={() => (refundMethod = m)}>{t(tenderLabel(m))}</button>
				{/each}
			</div>
			<Field disabled={refundLocked} id="refund-reason" label={t('pos.refund_reason')} bind:value={refundReason} optional maxlength={500} />
			{#if refundPending && !busy}<p class="hint" role="status" dir="auto">{t('pos.refund_retry')}</p>{/if}
			<button class="btn primary block big" disabled={busy || !refundLines.length || back.some(badReturn) || (!refundPending && !refundTotal)} onclick={doRefund}>{refundTotal ? t('pos.refund_total', { amount: money(refundTotal, sale.document.currency) }) : t(refundLines.length && !previewError && !refundPending ? 'pos.refund_asking' : 'pos.refund')}</button>
		{/if}
		{#if previewError || refundError}
			<div class="alert danger row between" role="alert" dir="auto">
				<span>{previewError || refundError}</span>
				{#if previewError}<button type="button" class="btn sm" onclick={() => ((preview = null), previewTry++)}>{t('common.retry')}</button>{/if}
			</div>
		{/if}
	</div>
</Modal>

<Modal bind:open={cashOpen} title={t('pos.cash_move')}>
	<form class="stack loose" onsubmit={moveCash}>
		<div class="tabs seg" role="tablist" aria-label={t('pos.cash_move')}>
			<button type="button" role="tab" aria-selected={moveKind === 'in'} onclick={() => (moveKind = 'in')}>{t('pos.cash_in')}</button>
			<button type="button" role="tab" aria-selected={moveKind === 'out'} onclick={() => (moveKind = 'out')}>{t('pos.cash_out')}</button>
		</div>
		<Field id="mv-amount" label={t('pos.amount')} bind:value={moveAmount} inputmode="decimal" dir="ltr" placeholder="0.00" error={moveErrors.amount} />
		<Field id="mv-reason" label={t('pos.reason')} bind:value={moveReason} maxlength={200} hint={t('pos.cash_hint')} error={moveErrors.reason} />
		<button class="btn primary block" type="submit" disabled={busy || !moveAmount.trim() || !moveReason.trim()}>{moveKind === 'in' ? t('pos.cash_in') : t('pos.cash_out')}</button>
	</form>
</Modal>

<Modal bind:open={unusedOpen} title={t('pos.unused_title')}>
	<div class="stack">
		<p class="small muted">{t('pos.unused_hint')}</p>
		<ul class="list">
			{#each unused as o (o.id)}
				{@const term = opTerminal(o)}
				<li class="list-item stack tight">
					<div class="row between">
						<span class="strong num">{o.kind === 'refund' ? '−' : ''}{money(opAmount(o), o.currency)}</span>
						<span class="small muted">{o.at ? new Date(o.at).toLocaleString() : ''}</span>
					</div>
					<span class="small muted">{term?.name ?? o.terminal}{o.tx?.reference ? ` · ${o.tx.reference}` : ''}{o.tx?.card ? ` · ${o.tx.card}` : ''}</span>
					{#if o.kind === 'sale'}
						<div class="row">
							<button class="btn sm primary" disabled={busy || !fits(o)} onclick={() => useApproval(o)}>{t('pos.unused_use')}</button>
							<button class="btn sm" disabled={busy || terminalBusy || !term?.refunds} onclick={() => payBack(o)}>{t('pos.unused_refund')}</button>
						</div>
						{#if term && !term.refunds}<span class="hint">{t('pos.unused_no_refund')}</span>{/if}
					{:else}
						<span class="hint">{t('pos.unused_refund_kind')}</span>
					{/if}
				</li>
			{:else}
				<li class="list-item small muted">{t('pos.unused_none')}</li>
			{/each}
		</ul>
		{#if terminalBusy}
			<div class="alert row between" role="status" aria-live="polite">
				<span>{t(`pos.terminal.${terminalTx?.status ?? 'pending'}`)}</span>
				<button type="button" class="btn sm" onclick={cancelTerminal}>{t('common.cancel')}</button>
			</div>
		{/if}
	</div>
</Modal>

<Modal bind:open={closeOpen} title={t('pos.close_title')}>
	{#if session}
		{@const r = session.report}
		<form class="stack loose" onsubmit={closeSession}>
			<dl class="facts">
				<dt>{t('pos.sales_n')}</dt><dd class="num">{r.sales} · {money(r.gross_sales)}</dd>
				<dt>{t('pos.refunds_n')}</dt><dd class="num">{r.refunds} · {money(r.refunded)}</dd>
				{#each r.tenders as tn (tn.method + tn.currency)}<dt>{t(tenderLabel(tn.method))}</dt><dd class="num">{money(sumAmounts([tn.sales, `-${tn.refunds}`]), tn.currency)}</dd>{/each}
				<dt>{t('pos.float_short')}</dt><dd class="num">{money(r.float)}</dd>
				<dt>{t('pos.cash_in')} / {t('pos.cash_out')}</dt><dd class="num">{money(r.cash_in)} / {money(r.cash_out)}</dd>
				<dt class="strong">{t('pos.expected')}</dt><dd class="num strong">{money(r.expected_cash)}</dd>
			</dl>
			{#if queued}<div class="alert warn" role="alert">{t('pos.close_queued', { n: queued })}</div>{/if}
			{#if unused.length}
				<div class="alert danger stack tight" role="alert">
					<span>{t('pos.close_unused', { n: unused.length })}</span>
					<span><button type="button" class="btn sm" onclick={() => (unusedOpen = true)}>{t('pos.unused_show')}</button></span>
				</div>
				{#if isAdmin}<Field id="close-override" label={t('pos.close_override')} bind:value={overrideReason} maxlength={500} />{/if}
			{/if}
			{#each r.drawers.filter((d) => d.currency !== 'AED') as d (d.currency)}
				<Field id="close-{d.currency}" field={`counted_foreign.${d.currency}`} label={t('pos.counted_in', { currency: d.currency, expected: money(d.expected, d.currency) })} bind:value={countedForeign[d.currency]} inputmode="decimal" dir="ltr" placeholder="0.00" error={closeErrors[`counted_foreign.${d.currency}`]} />
			{/each}
			<Field id="close-counted" label={t('pos.counted')} bind:value={counted} inputmode="decimal" dir="ltr" placeholder="0.00" hint={t('pos.close_hint')} error={closeErrors.counted} />
			{#if diff !== null}
				<div class="row between"><span>{t('pos.difference')}</span><span class="strong num">{money(diff)} {signed(diff)}</span></div>
			{/if}
			<Field id="close-note" label={t('pos.reason')} bind:value={closeNote} optional maxlength={500} />
			<div class="row between">
				<button type="button" class="btn" onclick={() => report(session!)}><Icon name="download" size={16} />{t('pos.x_report')}</button>
				<button class="btn primary" type="submit" disabled={busy || !counted.trim() || queued > 0 || offline || (unused.length > 0 && !(isAdmin && overrideReason.trim()))}>{t('pos.close')}</button>
			</div>
		</form>
	{/if}
</Modal>

<style>
	.pos {
		position: fixed;
		inset: 0;
		z-index: 40;
		display: grid;
		grid-template-columns: minmax(0, 1fr); /* never as wide as the title on one line */
		grid-template-rows: auto minmax(0, 1fr);
		background: var(--bg);
		overflow: hidden;
	}
	.bar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--s1);
		padding: 10px var(--s2);
		padding-block-start: max(10px, env(safe-area-inset-top));
		border-block-end: 1px solid var(--border);
		background: var(--surface);
	}
	.exit :global(svg) {
		transform: scaleX(-1);
	}
	.title {
		display: flex;
		flex: 1 1 12rem;
		flex-direction: column;
		min-width: 0;
	}
	.title > span {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.center {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		place-items: center;
		padding: var(--s3) var(--s2);
		overflow-y: auto;
	}
	.narrow {
		width: min(460px, 100%);
	}
	.btn.big {
		min-height: 56px;
		font-size: 1.05rem;
	}
	.till {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(340px, 420px);
		min-height: 0;
	}
	.catalogue {
		display: flex;
		flex-direction: column;
		gap: var(--s2);
		padding: var(--s2);
		min-height: 0;
		overflow-y: auto;
	}
	.search input {
		min-height: 52px;
		font-size: 1.05rem;
	}
	.cats {
		margin: 0;
		flex: none;
	}
	.tiles {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
		gap: var(--s1);
	}
	.tile {
		display: flex;
		flex-direction: column;
		justify-content: space-between;
		gap: var(--s1);
		min-height: 96px;
		padding: 14px;
		border: 1px solid var(--border);
		border-radius: var(--radius);
		background: var(--surface);
		color: var(--text);
		font: inherit;
		text-align: start;
		cursor: pointer;
		transition:
			transform 0.15s var(--ease),
			border-color 0.2s var(--ease);
	}
	.tile:hover {
		border-color: var(--border-strong);
	}
	.tile:active {
		transform: scale(0.97);
	}
	.tname {
		display: -webkit-box;
		-webkit-line-clamp: 2;
		line-clamp: 2;
		-webkit-box-orient: vertical;
		overflow: hidden;
		font-weight: 500;
	}
	.cart {
		display: flex;
		flex-direction: column;
		min-height: 0;
		border-inline-start: 1px solid var(--border);
		background: var(--surface);
	}
	.cust {
		padding: var(--s2);
		border-block-end: 1px solid var(--border);
		flex-wrap: nowrap;
	}
	.lines {
		flex: 1;
		overflow-y: auto;
		padding: 0 var(--s2);
	}
	.pad {
		padding: var(--s2) 0;
	}
	.line {
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: 12px 0;
		border-block-end: 1px solid var(--border);
	}
	.lots {
		overflow-wrap: anywhere;
	}
	.qty {
		width: 72px;
		min-height: 36px;
		padding: 4px 8px;
		text-align: center;
	}
	.disc {
		width: 64px;
		min-height: 36px;
		padding: 4px 8px;
		text-align: center;
	}
	.sum {
		padding: var(--s2);
		padding-block-end: max(var(--s2), env(safe-area-inset-bottom));
		border-block-start: 1px solid var(--border);
	}
	.total {
		font-size: 1.35rem;
		font-weight: 600;
	}
	.stack.tiny {
		gap: 2px;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.only-sm {
		display: none;
	}
	.cartbar {
		align-items: center;
		gap: var(--s1);
		margin: var(--s1) var(--s2);
		margin-block-end: max(var(--s1), env(safe-area-inset-bottom));
		min-height: 56px;
		padding: 0 20px;
		border: 0;
		border-radius: 999px;
		background: var(--accent);
		color: var(--accent-contrast);
		font: inherit;
		font-weight: 500;
		cursor: pointer;
	}
	.due {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 4px;
	}
	.due .amount {
		font-size: 2.2rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
	}
	.change {
		font-size: 1.3rem;
		font-weight: 600;
		color: var(--ok);
	}
	.paper {
		padding: var(--s2);
		border-radius: var(--radius);
		background: #fff;
		overflow-x: auto;
	}
	.picks {
		max-height: 50vh;
		overflow-y: auto;
	}
	.pick {
		display: flex;
		align-items: center;
		gap: var(--s1);
		width: 100%;
		min-height: var(--tap);
		padding: 10px 12px;
		border: 0;
		border-radius: var(--radius-sm);
		background: none;
		color: inherit;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.pick:hover {
		background: var(--surface-2);
	}
	.rline {
		flex-wrap: nowrap;
	}
	.seg {
		margin: 0;
	}
	.facts {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 8px 16px;
		margin: 0;
	}
	.facts dd {
		margin: 0;
	}
	.sync {
		border: 0;
		cursor: pointer;
		font: inherit;
		font-size: 0.78rem;
	}
	@media (max-width: 899px) {
		.till {
			grid-template-columns: minmax(0, 1fr);
			grid-template-rows: minmax(0, 1fr) auto;
		}
		.only-sm {
			display: inline-flex;
		}
		.cartbar[hidden] {
			display: none;
		}
		.cart {
			display: none;
			border: 0;
		}
		.cart.open {
			display: flex;
			position: fixed;
			inset: 0;
			z-index: 41;
		}
		.hide-sm {
			display: none;
		}
	}
	@media (max-width: 639px) {
		/* The way out and the title, then the buttons. */
		.title {
			flex-basis: calc(100% - 60px);
		}
		.sync {
			white-space: normal;
			text-align: start;
		}
	}
</style>
