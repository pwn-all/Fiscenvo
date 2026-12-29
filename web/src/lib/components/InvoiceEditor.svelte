<script lang="ts">
	import { onMount, untrack, type Snippet } from 'svelte';
	import { goto } from '$app/navigation';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { trackEdits } from '#lib/dismiss.ts';
	import { guardUnsaved } from '#lib/unsaved.ts';
	import { beforeRetention, deemedPrice, computeTotals, decimalInput, fmtCents, retentionParts, suggestCategory, sumAmounts } from '#lib/calc.ts';
	import { date, money, today } from '#lib/format.ts';
	import { invoiceDueDate } from '#lib/dates.ts';
	import { app, errorText, fieldErrors, level, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { clean, consumerContact, isDate, isDecimal, lineQuantity, type Code } from '#lib/validators.ts';
	import {
		BILLING_FREQUENCIES,
		CREDIT_REASONS,
		DEBIT_REASONS,
		CURRENCIES,
		EINVOICE_EXCLUSIONS,
		EMIRATES,
		EXEMPTION_CODES,
		INCOTERMS,
		ITEM_TYPES,
		PAYMENT_MEANS,
		RC_GOODS_TYPES,
		TAX_CATEGORIES,
		TX_FLAGS,
		UNIT_CODES,
		type Customer,
		type Delivery,
		type EinvoiceExclusion,
		type Emirate,
		type Expense,
		type Invoice,
		type InvoiceInput,
		type InvoiceSummary,
		type Line,
		type BillingFrequency
	} from '#lib/types.ts';
	import { emptyAddress, normalizeAddress, validateAddress } from '#lib/profile.ts';
	import Field from './Field.svelte';
	import AddressFields from './AddressFields.svelte';
	import FxRate from './FxRate.svelte';
	import Modal from './Modal.svelte';
	import CustomerForm from './CustomerForm.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Icon from './Icon.svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import { itemLine, priceRequests, trimLots, type Item } from '#lib/items.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import type { Locations, LookupMatch } from '#lib/inventory.ts';
	import LotsEditor from './LotsEditor.svelte';
	import DimsPicker from './DimsPicker.svelte';
	import CustomFields from './CustomFields.svelte';
	import type { ProjectList } from '#lib/projects.ts';
	import { accountName, type FixedAsset } from '#lib/ledger.ts';

	// `mode`: the same editor writes quotes and recurring-invoice templates; `onsave` then replaces
	// the invoice API call and `extra` adds a section (e.g. the schedule) under the dates.
	let {
		cid,
		invoice = null,
		kind = 'invoice',
		mode = 'invoice',
		onsave,
		onreload,
		extra
	}: {
		cid: string;
		invoice?: Invoice | null;
		kind?: 'invoice' | 'credit_note' | 'self_billed';
		mode?: 'invoice' | 'quote' | 'order' | 'template';
		/** Saves it; answers the page to go to. */
		onsave?: (input: InvoiceInput) => Promise<string | undefined>;
		/** Reads the document again and mounts the editor on it, when somebody else saved it meanwhile. */
		onreload?: () => Promise<void>;
		extra?: Snippet;
	} = $props();

	const emptyLine = (margin = false): Line => ({
		description: '',
		item_type: 'S',
		quantity: '1',
		unit_code: 'C62',
		unit_price: '',
		tax_category: margin ? 'N' : 'S'
	});

	function initial(): InvoiceInput {
		if (invoice) {
			const keys: (keyof InvoiceInput)[] = [
				'kind', 'customer_id', 'issue_date', 'due_date', 'supply_date', 'stock_release_date', 'currency', 'exchange_rate',
				'transaction_flags', 'purchase_order', 'buyer_reference', 'period_start', 'period_end',
				'payment_means', 'credit_note', 'debit_note', 'lines', 'notes', 'terms', 'location_id', 'principal_id',
				'margin_confirmed', 'sales_order_id', 'deposit', 'custom_fields', 'emirate', 'delivery', 'beneficiary',
				'einvoice_excluded', 'exclusion_evidence', 'customs_value_aed', 'customs_cleared_on', 'rc_declared_on', 'customs_declaration', 'incoterms', 'tax_free_tag',
				'adjustments', 'attachments', 'embed_pdf', 'issue_date_reason', 'retention', 'advance_recovery', 'certificate',
				'billing_frequency', 'contract'
			];
			// A deep plain copy: `invoice` may be a reactive proxy, which structuredClone rejects.
			const copy = $state.snapshot(Object.fromEntries(keys.map((k) => [k, invoice![k]]))) as unknown as InvoiceInput;
			// Retention lines are the server's, made again from the terms on every save (docs/SALES-ORDERS.md "Retention").
			if (copy.kind === 'invoice') copy.lines = copy.lines.filter((l) => !l.retention);
			// Saved before the UAE payment means list: payment to bank account is a transfer, a bank card a credit card.
			copy.payment_means = (({ '42': '30', '48': '54' }) as Record<string, InvoiceInput['payment_means']>)[copy.payment_means] ?? copy.payment_means;
			return copy;
		}
		const issue = today();
		return {
			kind,
			customer_id: new URLSearchParams(location.search).get('customer') ?? '', // dashboard "top customers"
			issue_date: issue,
			currency: 'AED',
			transaction_flags: '00000000',
			// A self-billed invoice's transfer pays the IBAN of the supplier's profile (ibr-192-ae).
			payment_means: '30',
			credit_note: kind === 'credit_note' ? { reason_code: 'DL8.61.1.C' } : undefined,
			lines: [emptyLine()],
			custom_fields: {}
		};
	}

	let inv = $state<InvoiceInput>(initial());
	let customers = $state<Customer[]>([]);
	const consumerBuyer = $derived.by(() => {
		const c = customers.find((x) => x.id === inv.customer_id);
		return !!c && consumerContact(c) && inv.transaction_flags?.[1] !== '1';
	});
	const buyer = $derived(customers.find((x) => x.id === inv.customer_id));
	let catalogue = $state<Item[]>([]);
	let locs = $state<Locations | null>(null);
	let projects = $state<{ id: string; name: string; active: boolean }[]>([]);
	// Income accounts for the line's account (B116), for members who keep the books.
	let incomeAccounts = $state<{ code: string; name: string }[]>([]);
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	const edits = trackEdits(() => inv);
	guardUnsaved(() => edits.edited);
	let newCustomerOpen = $state(false);
	let dueAuto = $state(untrack(() => mode === 'invoice' ? !invoice?.due_date : mode === 'quote' && !invoice));
	const selfBilled = $derived(inv.kind === 'self_billed');
	// A self-billed document with a credit-note reference is a self-billed credit note.
	const isCredit = $derived(inv.kind === 'credit_note' || (selfBilled && !!inv.credit_note));
	const isDebit = $derived(inv.kind === 'invoice' && !!inv.debit_note);
	// Self-billing only with a supplier that agreed in writing (Executive Regulation Art. 59(9)).
	const parties = $derived(selfBilled ? customers.filter((c) => c.self_billing_agreed || c.id === inv.customer_id) : customers);
	// A principal is identified by its TRN (BTAE-14).
	const principals = $derived(customers.filter((c) => (c.trn && c.id !== inv.customer_id) || c.id === inv.principal_id));

	onMount(async () => {
		get<Item[]>(`/api/companies/${cid}/items`).then((list) => (catalogue = list), () => {}); // the picker is optional
		// "Sell on an invoice" from the fixed asset register: one line for the asset (docs/LEDGER.md "Selling a fixed asset").
		// Selling a fixed asset changes the register: only with full Accounting access (docs/SECURITY-MODEL.md).
		const asset = !invoice && kind === 'invoice' && level('accounting') === 'full' ? new URLSearchParams(location.search).get('asset') : null;
		if (asset)
			get<FixedAsset[]>(`/api/companies/${cid}/ledger/fixed-assets`).then((list) => {
				const a = list.find((x) => x.id === asset);
				if (a) inv.lines = [{ ...emptyLine(), description: t('lg.assets.sale_line', { name: a.name }), item_type: 'G', unit_code: 'H87', tax_category: app.company?.profile.vat_registered === false ? 'O' : 'S', asset_id: a.id }];
			}, () => {});
		// Templates and quotes keep it too, so a recurring invoice issued by automation takes stock from there.
		get<Locations>(`/api/companies/${cid}/stock/locations`).then((l) => {
			locs = l;
			inv.location_id ||= l.default_location_id;
		}, () => {});
		get<ProjectList>(`/api/companies/${cid}/projects`).then(
			(r) => (projects = r.projects.map((p) => ({ id: p.id, name: p.name, active: p.status === 'active' }))),
			() => {}
		);
		if (level('accounting') !== 'none')
			get<{ code: string; name: string; type: string }[]>(`/api/companies/${cid}/ledger/accounts`).then(
				(list) => (incomeAccounts = list.filter((a) => a.type === 'income')),
				() => {}
			);
		try {
			customers = (await get<Customer[]>(`/api/companies/${cid}/customers`)).sort((a, b) => a.name.localeCompare(b.name));
		} catch (e) {
			error = errorText(e);
		}
	});

	// Only a suggested price follows a change of rate. Typing a price takes the line out of this set.
	const defaults = new WeakMap<Line, Item>();
	/** Lines whose customer price could not be read: the price they show is the catalogue's, or the one before. */
	const unpriced = new SvelteSet<object>();
	const prices = priceRequests(unpriced);
	const savedPrices = new WeakMap(untrack(() => inv.lines.filter((l) => l.item_id).map((l) => [l, { quantity: l.quantity, price: l.unit_price }] as const)));
	function manualPrice(line: Line) {
		prices.cancel(line);
		savedPrices.delete(line);
		defaults.delete(line);
	}
	$effect(() => {
		const { currency, customer_id, issue_date } = inv;
		const deemed = flags[DEEMED];
		const rate = deemed ? inv.exchange_rate : undefined;
		untrack(() => {
			for (const line of inv.lines) {
				prices.cancel(line);
				const item = defaults.get(line);
				if (!item) continue;
				if (deemed) line.unit_price = deemedPrice(line.item_type, item.cost, currency, rate);
				else listPrice(line, customer_id, issue_date);
			}
		});
	});

	/** Fills a line from a catalogue item, with nothing left of another item picked there before; the selling price only when
	 * the currencies match. */
	function pickItem(line: Line, id: string) {
		manualPrice(line);
		const item = catalogue.find((x) => x.id === id);
		if (!item) {
			line.item_id = undefined;
			return;
		}
		if (line.item_id !== item.id) line.lots = [];
		line.item_id = item.id;
		Object.assign(line, itemLine(item));
		// A margin-scheme line stays in N with its purchase price; a self-billed one is never AE (we buy).
		if (!flags[MARGIN]) {
			line.tax_category = selfBilled && item.tax_category === 'AE' ? 'S' : item.tax_category;
			line.exemption_code = item.tax_category === 'E' ? item.exemption_code : undefined;
		}
		defaults.set(line, item);
		// A deemed supply is valued at what the goods cost (Decree-Law Art. 37).
		line.unit_price = flags[DEEMED] ? deemedPrice(line.item_type, item.cost, inv.currency, inv.exchange_rate) : item.currency === inv.currency ? item.price : '';
		onCategory(line);
		listPrice(line);
	}

	/** The price of the line's item on the customer's price list for its quantity (docs/ITEMS.md "Price lists"), when the
	 * list prices it in the document's currency: picked, or a quantity break reached. A sale, never a deemed supply. */
	function listPrice(line: Line, customer = inv.customer_id, date = inv.issue_date) {
		prices.cancel(line);
		if (!line.item_id || flags[DEEMED] || selfBilled || isCredit) return;
		const item = defaults.get(line);
		const saved = savedPrices.get(line);
		if (item) line.unit_price = item.currency === inv.currency ? item.price : '';
		if (!customer || (!item && !saved)) return;
		const units = (quantity: string) => decimalInput(quantity || '1').trim() || '1';
		if (!isDecimal(units(line.quantity), 4)) return; // no quantity to price yet
		const lookup = (quantity: string) => {
			const q = new URLSearchParams({ customer, quantity: units(quantity), date: date || today() });
			return get<{ price: string; currency: string }>(`/api/companies/${cid}/items/${line.item_id}/price?${q}`);
		};
		// On a reopened draft, keep a custom price which differed from the price at the saved quantity.
		const quote = lookup(line.quantity);
		const price = saved
			? Promise.all([lookup(saved.quantity), quote]).then(([old, next]) => old?.currency === inv.currency && Number(old.price) === Number(saved.price) ? next : null)
			: quote;
		prices.update(line, inv.currency, price);
	}

	// Discounts and charges on the whole document (IBG-20/21): invoices and their templates, not a margin-scheme
	// invoice (VAT on each line's margin) nor an advance or a document deducting one (the server's rule).
	const adjustable = $derived(
		(mode === 'invoice' || mode === 'template') && inv.transaction_flags[2] !== '1' && !inv.deposit && !inv.lines.some((l) => l.deposit_id)
	);
	// Retention (docs/SALES-ORDERS.md "Retention"): on an invoice, order, quote or template that sells for itself; not an
	// advance, a debit note, a margin-scheme, agent or deemed sale, nor a release of retention (the server's rule).
	const retainable = $derived(
		(mode !== 'invoice' || inv.kind === 'invoice') && // an order's or quote's own kind is its document's
			!inv.deposit &&
			!isDebit &&
			![1, 2, 5].some((f) => inv.transaction_flags[f] === '1') && // deemed, margin scheme, agent
			!inv.lines.some((l) => l.retention_of)
	);
	const retained = $derived(retainable ? retentionParts(inv.lines, inv.retention) : []);
	const withheld = $derived(fmtCents(retained.reduce((s, p) => s + p.cents, 0n)));
	// Left off the tax invoice: its lines, as the server will make them, are in the totals.
	const retentionLines = $derived(
		(mode === 'invoice' || mode === 'template') && inv.retention?.vat === 'on_release'
			? retained.map((p) => ({ description: '', item_type: 'S' as const, quantity: '-1', unit_code: 'C62', unit_price: fmtCents(p.cents), tax_category: p.category, exemption_code: p.exemption_code, retention: true }))
			: []
	);
	// A percentage is of the work before retention, as the server sets it on saving; a credit note takes it as its invoice did.
	const ofWork = untrack(() => beforeRetention(invoice));
	const discounts = $derived((inv.adjustments ?? []).map((a) => ({ ...a, before_retention: ofWork })));
	const totals = $derived(computeTotals([...inv.lines, ...retentionLines], [], inv.exchange_rate, inv.currency, adjustable ? discounts : []));
	function setRetention(on: boolean) {
		inv.retention = on ? { percent: '10', vat: 'upfront', schedule: [] } : undefined;
	}
	const adjCategories = $derived(TAX_CATEGORIES.filter((c) => c !== 'AE' || inv.lines.some((l) => l.tax_category === 'AE')));
	function addAdjustment(charge: boolean) {
		const category = inv.lines.find((l) => l.tax_category !== 'N')?.tax_category ?? 'S';
		inv.adjustments = [...(inv.adjustments ?? []), { charge, percent: charge ? undefined : '', amount: charge ? '' : undefined, tax_category: category }];
	}

	// Supporting documents embedded in the e-invoice (IBG-24): files of Files, chosen by name.
	type FileRow = { id: string; name: string; mime: string; size: number };
	let files = $state<FileRow[] | null>(null);
	const EMBEDDABLE = ['application/pdf', 'image/png', 'image/jpeg', 'text/csv', 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet'];
	const embeddable = $derived((files ?? []).filter((f) => EMBEDDABLE.includes(f.mime) && !(inv.attachments ?? []).includes(f.id)));
	const attachable = $derived(mode === 'invoice' && !selfBilled && !consumerBuyer);
	$effect(() => {
		if (attachable && !files) untrack(loadFiles);
	});
	async function loadFiles() {
		files = [];
		try {
			const r = await get<FileRow[] | { files: FileRow[] }>(`/api/companies/${cid}/files`);
			files = Array.isArray(r) ? r : r.files;
		} catch {
			// Without access to Files there is nothing to attach.
		}
	}
	const fileName = (id: string) => files?.find((f) => f.id === id)?.name ?? id;

	// A credit note for several invoices (IBG-03 0..n): the customer's other issued invoices in its currency.
	let others = $state<{ id: string; number: string | null; issue_date: string; total: string }[] | null>(null);
	$effect(() => {
		if (isCredit && !selfBilled && mode === 'invoice' && inv.credit_note?.original_invoice_id && inv.customer_id && others === null) untrack(loadOthers);
	});
	async function loadOthers() {
		others = [];
		try {
			const list = await get<InvoiceSummary[]>(`/api/companies/${cid}/invoices?kind=invoice`);
			others = list
				.filter((x) => x.status === 'issued' && !x.debit_note && x.customer_id === inv.customer_id && x.currency === inv.currency && (x.principal_id || null) === (inv.principal_id || null) && x.id !== inv.credit_note?.original_invoice_id)
				.map((x) => ({ id: x.id, number: x.number, issue_date: x.issue_date, total: x.total }));
		} catch {
			// The original invoice alone.
		}
	}
	// Its number and date for the draft's preview; the server takes them from the invoice again on issue.
	function toggleRef(o: { id: string; number: string | null; issue_date: string }, on: boolean) {
		const cn = inv.credit_note!;
		const refs = (cn.references ?? []).filter((r) => r.invoice_id !== o.id);
		cn.references = on ? [...refs, { invoice_id: o.id, number: o.number ?? '', issue_date: o.issue_date }] : refs;
	}

	// Batches and serial numbers: which ones an invoice delivers or a credit note takes back (not on quotes or templates).
	const trackingOf = (id?: string) => catalogue.find((x) => x.id === id)?.tracking ?? 'none';
	const withLots = (l: Line) => mode === 'invoice' && !selfBilled && trackingOf(l.item_id) !== 'none';
	const lotBins = $derived(locs?.locations.find((l) => l.id === inv.location_id)?.bins ?? []);
	let code = $state('');

	/** A scanned code: an item's barcode or SKU, or a batch or serial number (GS1 codes carry both); fills its line. */
	async function scan(e: KeyboardEvent | MouseEvent) {
		if (e instanceof KeyboardEvent && e.key !== 'Enter') return;
		e.preventDefault();
		const raw = code.trim();
		if (!raw) return;
		code = ''; // the next scan comes before this one is looked up
		let m: Pick<LookupMatch, 'item_id' | 'lot'> | undefined;
		try {
			m = (await get<{ matches: LookupMatch[] }>(`/api/companies/${cid}/stock/lookup?code=${encodeURIComponent(raw)}`)).matches[0];
		} catch {
			// No stock access: the catalogue's own barcodes and SKUs still work.
			const it = catalogue.find((x) => x.barcode === raw || x.sku === raw);
			m = it && { item_id: it.id, lot: null };
		}
		if (!m || !catalogue.some((x) => x.id === m!.item_id)) {
			code ||= raw;
			return void toast(t('pos.not_found', { code: raw }), 'err');
		}
		const { item_id, lot } = m;
		let line = inv.lines.findLast((l) => l.item_id === item_id);
		const fresh = !line;
		if (!line) {
			const last = inv.lines.at(-1);
			line = last && !last.item_id && !last.description.trim() ? last : (inv.lines.push(emptyLine(flags[MARGIN])), inv.lines.at(-1)!);
			pickItem(line, item_id);
			line.quantity = '1';
		}
		line.lots ??= [];
		const lots = line.lots; // the reactive copy
		if (lot && trackingOf(item_id) === 'serial') {
			if (lots.some((l) => l.lot === lot)) return void toast(t('lot.duplicate', { lot }), 'err');
			lots.push({ lot, quantity: '1' });
			if (lots.length > Number(line.quantity)) {
				line.quantity = String(lots.length);
				listPrice(line);
			}
			return;
		}
		if (!fresh) {
			line.quantity = String(Number(line.quantity) + 1);
			listPrice(line);
		}
		if (!lot) return;
		const same = lots.find((l) => l.lot === lot);
		if (same) same.quantity = String(Number(same.quantity) + 1);
		else lots.push({ lot, quantity: '1' });
	}
	// Where stock leaves from (returns come back to): asked only with several locations and stock items.
	// A credit note for a price or tax change takes no goods back (only reasons A and D restock).
	const restockHint = $derived(
		isCredit &&
			!['DL8.61.1.A', 'DL8.61.1.D'].includes(inv.credit_note?.reason_code ?? '') &&
			inv.lines.some((l) => catalogue.find((i) => i.id === l.item_id)?.track_stock)
	);
	// Establishments in more than one emirate: each sale names the one that makes it, its VAT 201 box 1a–1g
	// (Executive Regulation Art. 72(2)). Left empty, issuing takes the location's emirate, else the company's.
	const ownEmirate = $derived(app.company?.profile.address?.emirate);
	const establishments = $derived([
		...new Set([ownEmirate, ...(locs?.locations ?? []).filter((l) => !l.archived).map((l) => l.emirate)].filter((e): e is Emirate => !!e))
	]);
	const autoEmirate = $derived(locs?.locations.find((l) => l.id === inv.location_id)?.emirate ?? ownEmirate);
	const hasStock = $derived(inv.lines.some((l) => catalogue.find((i) => i.id === l.item_id)?.track_stock));
	const askLocation = $derived((locs?.locations.filter((l) => !l.archived).length ?? 0) > 1 && hasStock);
	const askRelease = $derived(mode === 'invoice' && !selfBilled && !isDebit && !isCredit && !inv.sales_order_id && (hasStock || !!inv.stock_release_date));
	const flags = $derived(inv.transaction_flags.split('').map((c) => c === '1'));
	// Margin scheme (3) and agent billing (6) have their own section; a self-billed invoice may only be a summary
	// or a continuous supply.
	const FREE_ZONE = 0;
	const DEEMED = 1;
	const MARGIN = 2;
	const AGENT = 5;

	// Profit margin scheme: the purchases a line's goods were bought with and the costs of buying them, whose cost is its
	// purchase price (Executive Regulation Art. 29(5)); goods bought for the scheme first.
	let marginSources = $state<{ id: string; goods: boolean; label: string }[] | null>(null);
	$effect(() => {
		if (flags[MARGIN] && !marginSources) untrack(loadSources);
	});
	async function loadSources() {
		marginSources = [];
		try {
			const list = await get<Expense[]>(`/api/companies/${cid}/expenses`);
			const zero = (e: Expense) => Number(e.totals.recoverable_vat_aed) === 0 && Number(e.totals.residual_vat_aed) === 0;
			marginSources = list
				.filter((e) => !e.credit_note && !e.reversal && (e.treatment === 'margin_goods' || zero(e)))
				.map((e) => ({ id: e.id, goods: e.treatment === 'margin_goods', label: `${date(e.date)} · ${e.supplier_name} · ${e.description} · ${money(e.totals.total_aed)}` }))
				.sort((a, b) => Number(b.goods) - Number(a.goods));
		} catch {
			// Without the purchases area the purchase price is typed.
		}
	}
	function toggleSource(line: Line, id: string, on: boolean) {
		line.margin_sources = on ? [...(line.margin_sources ?? []), id] : (line.margin_sources ?? []).filter((x) => x !== id);
	}

	// Designated zones (docs/TAX-FILING.md): the category the zones suggest for a line, when it differs.
	const zoneHint = (l: Line) => {
		if (selfBilled || flags[MARGIN] || mode === 'template') return null;
		const s = suggestCategory(!!app.company?.profile.designated_zone, { zone: !!buyer?.designated_zone, abroad: !!buyer && buyer.address.country !== 'AE' }, l.item_type);
		return s && s.category !== l.tax_category ? s : null;
	};
	// Domestic reverse charge: what the buyer's records lack for a line on its date of supply (the server refuses or warns).
	const supplied = $derived(inv.supply_date || inv.issue_date);
	const rcMissing = (l: Line) =>
		l.tax_category === 'AE' &&
		(l.rc_goods_type === 'DL8.48.8.3'
			? !inv.rc_declared_on || inv.rc_declared_on >= supplied
			: !(buyer?.rc_declarations ?? []).some((d) => d.goods_types.includes(l.rc_goods_type ?? '') && d.received_on < supplied && (!d.valid_until || supplied <= d.valid_until)));
	const scrap = $derived(inv.lines.some((l) => l.tax_category === 'AE' && l.rc_goods_type === 'DL8.48.8.3'));
	const unverified = $derived(inv.lines.some((l) => l.tax_category === 'AE') && !(buyer?.trn_verified_on && buyer.trn_verified_on < supplied));
	const exporting = $derived(!selfBilled && (flags[7] || (!!buyer && buyer.address.country !== 'AE')));
	const generalFlags = $derived(
		TX_FLAGS.map((f, i) => ({ f, i })).filter(({ i }) => (selfBilled ? i === 3 || i === 4 : i !== MARGIN && i !== AGENT && i !== DEEMED))
	);
	// Deliver-to (IBG-13): e-commerce supplies (flag 7) and exports to a buyer with a UAE address (flag 8) need one.
	const needsDelivery = $derived(flags[6] || (flags[7] && buyer?.address.country === 'AE'));
	let deliveryChoice = $state(untrack(() => (invoice?.delivery?.address ? 'other' : '')));
	const shipTos = $derived(buyer?.ship_to ?? []);
	const deliveryOpts = $derived([
		{ value: '', label: t('dv.none') },
		{ value: 'buyer', label: t('dv.buyer') },
		...shipTos.map((d, i) => ({ value: `ship${i}`, label: [d.party_name, d.address?.city].filter(Boolean).join(' · ') || t('pe.ship_to') })),
		{ value: 'other', label: t('dv.other') }
	]);

	/** Fills the deliver-to from the choice: the buyer's address, one of its delivery addresses, or one to type. */
	function chooseDelivery() {
		const keep = { date: inv.delivery?.date };
		const c = deliveryChoice;
		if (!c) inv.delivery = keep.date ? keep : undefined;
		else if (c === 'buyer' && buyer) inv.delivery = { ...keep, party_name: buyer.legal_name || buyer.name, address: { ...buyer.address } };
		else if (c.startsWith('ship')) inv.delivery = { ...keep, ...$state.snapshot(shipTos[Number(c.slice(4))]) };
		else inv.delivery = { ...keep, ...inv.delivery, address: inv.delivery?.address ?? emptyAddress() };
	}

	/** Deemed supply (flag 2): nothing is paid, so no due date, terms or payment means but 1 (the server's rule). */
	function setDeemed(on: boolean) {
		setFlag(DEEMED, on);
		if (on) [inv.payment_means, inv.due_date, inv.terms, dueAuto] = ['1', undefined, undefined, false];
		else {
			inv.payment_means = '30';
			dueAuto = mode === 'invoice' || mode === 'quote';
		}
	}

	/** The company as the recipient of its own deemed supply (private use): its contact, made from the profile once. */
	async function ourselves() {
		const p = app.company?.profile;
		if (!p) return;
		const own = customers.find((c) => (c.tin && c.tin === p.tin) || (c.trn && c.trn === p.trn));
		if (own) return selectCustomer(own.id);
		try {
			const body = { kind: 'business', name: `${p.legal_name} (${t('dm.self_name')})`.slice(0, 200), legal_name: p.legal_name, trn: p.trn, tin: p.tin,
				legal_id_type: p.legal_id_type, legal_id: p.legal_id, legal_id_authority: p.legal_id_authority, passport_country: p.passport_country,
				address: p.address };
			customerCreated(await post<Customer>(`/api/companies/${cid}/customers`, body));
		} catch (err) {
			error = errorText(err);
		}
	}

	function setFlag(i: number, on: boolean) {
		const f = inv.transaction_flags.padEnd(8, '0').split('');
		f[i] = on ? '1' : '0';
		inv.transaction_flags = f.join('');
	}

	/** Every line of a margin-scheme invoice is in category N (ibr-116-ae); leaving the scheme puts them back at 5%. */
	function setMargin(on: boolean) {
		setFlag(MARGIN, on);
		for (const l of inv.lines) {
			l.tax_category = on ? 'N' : 'S';
			onCategory(l);
		}
		if (!on) inv.margin_confirmed = false;
	}

	function setAgent(on: boolean) {
		setFlag(AGENT, on);
		if (!on) inv.principal_id = undefined;
	}

	// A quote has a validity date, an order its delivery date. Only invoices follow the customer's terms.
	$effect(() => {
		if (dueAuto && !isCredit && !flags[DEEMED] && isDate(inv.issue_date)) {
			inv.due_date = invoiceDueDate(inv.issue_date, app.company?.profile.payment_terms_days ?? 30, mode === 'invoice' ? buyer?.payment_terms : null);
		}
	});

	function onCategory(line: Line) {
		if (line.tax_category !== 'O') line.would_be_taxable = undefined;
		if (line.tax_category !== 'E') line.exemption_code = undefined;
		else line.exemption_code ??= 'DL8.46.1';
		if (line.tax_category !== 'AE') {
			line.rc_goods_type = undefined;
			line.gtin = undefined;
		} else line.rc_goods_type ??= 'DL8.48.8.2';
	}

	const decimal = (v: string | undefined, dp: number, req = true): Code =>
		!v?.trim() ? (req ? 'required' : null) : isDecimal(v, dp) ? null : 'invalid_decimal';

	function validate(): Record<string, string> {
		const e: Record<string, Code> = {
			customer_id: inv.customer_id ? null : 'required',
			issue_date: isDate(inv.issue_date) ? null : 'invalid_date',
			due_date: inv.due_date && !isDate(inv.due_date) ? 'invalid_date' : null,
			supply_date: !inv.supply_date
				? flags[3] && mode !== 'template' && !isDebit && !isCredit ? 'required' : null
				: !isDate(inv.supply_date) || inv.supply_date > inv.issue_date
					? 'invalid_date'
					: flags[3] && ((inv.period_start && inv.supply_date < inv.period_start) || (inv.period_end && inv.supply_date > inv.period_end))
						? 'out_of_range' : null,
			currency: /^[A-Z]{3}$/.test(inv.currency) ? null : 'invalid',
			exchange_rate: inv.currency !== 'AED' ? decimal(inv.exchange_rate, 6) : null,
			period_start: (flags[3] || inv.billing_frequency) && !inv.period_start && mode !== 'template' ? 'required' : null,
			period_end:
				(flags[3] || inv.billing_frequency) && !inv.period_end && mode !== 'template'
					? 'required'
					: flags[3] && inv.period_start && inv.period_end && inv.period_start.slice(0, 7) !== inv.period_end.slice(0, 7)
						? 'not_same_month'
						: null,
			notes: inv.billing_frequency === 'OTH' && !inv.notes?.trim() ? 'required' : null,
			lines: inv.lines.length ? null : 'min_one_line',
			principal_id: flags[AGENT] && !inv.principal_id ? 'required' : null,
			'beneficiary.id': flags[FREE_ZONE] && inv.beneficiary?.name?.trim() && !inv.beneficiary.id?.trim() ? 'required' : null,
			...(inv.delivery?.address ? validateAddress(inv.delivery.address, 'delivery.address.') : {})
		};
		if (isCredit && inv.credit_note) {
			e['credit_note.original_number'] =
				inv.credit_note.reason_code !== 'VD' && !inv.credit_note.original_number?.trim() ? 'required' : null;
		}
		if (isDebit && inv.debit_note) {
			const day = inv.debit_note.event_date;
			e['debit_note.event_date'] = day && (!isDate(day) || day > inv.issue_date || day < (inv.debit_note.original_issue_date ?? '')) ? 'out_of_range' : null;
			e['debit_note.original_number'] = inv.debit_note.original_number?.trim() ? null : 'required';
			e['debit_note.original_issue_date'] = isDate(inv.debit_note.original_issue_date ?? '') ? null : 'invalid_date';
		}
		if (retainable && inv.retention) {
			const r = inv.retention;
			e['retention.percent'] = decimal(r.percent, 2) ?? (Number(r.percent) > 100 || Number(r.percent) <= 0 ? 'out_of_range' : null);
			e['retention.cap'] = decimal(r.cap, 2, false);
			(r.schedule ?? []).forEach((d, i) => {
				e[`retention.schedule.${i}.date`] = isDate(d.date) ? null : 'invalid_date';
				e[`retention.schedule.${i}.percent`] = decimal(d.percent, 2) ?? (Number(d.percent) > 100 ? 'out_of_range' : null);
			});
			e['retention.schedule'] = Number(sumAmounts((r.schedule ?? []).map((d) => d.percent))) > 100 ? 'out_of_range' : null;
		}
		if (mode === 'order' && inv.advance_recovery?.trim()) {
			e.advance_recovery = decimal(inv.advance_recovery, 2) ?? (Number(inv.advance_recovery) > 100 ? 'out_of_range' : null);
		}
		(adjustable ? (inv.adjustments ?? []) : []).forEach((a, i) => {
			const p = `adjustments.${i}.`;
			e[p + (a.amount !== undefined ? 'amount' : 'percent')] =
				a.amount !== undefined ? decimal(a.amount, 2) : (decimal(a.percent, 2) ?? (Number(a.percent) > 100 ? 'out_of_range' : null));
			e[p + 'reason'] = a.reason?.trim() || a.reason_code ? null : 'required';
			e[p + 'exemption_code'] = a.tax_category === 'E' && !a.exemption_code ? 'required' : null;
		});
		inv.lines.forEach((l, i) => {
			const p = `lines.${i}.`;
			e[p + 'description'] = l.description.trim() ? null : 'required';
			e[p + 'quantity'] = lineQuantity(l.quantity, l);
			e[p + 'unit_price'] = decimal(l.unit_price, 4);
			e[p + 'discount_percent'] =
				decimal(l.discount_percent, 4, false) ?? (Number(l.discount_percent ?? 0) > 100 ? 'out_of_range' : null);
			e[p + 'exemption_code'] = l.tax_category === 'E' && !l.exemption_code ? 'required' : null;
			e[p + 'rc_goods_type'] = l.tax_category === 'AE' && !l.rc_goods_type ? 'required' : null;
			e[p + 'gtin'] = l.tax_category === 'AE' && !/^\d{8,14}$/.test(l.gtin ?? '') ? (l.gtin ? 'invalid' : 'required') : null;
			e[p + 'purchase_price'] = l.tax_category === 'N' ? decimal(l.purchase_price, 4, false) : null;
		});
		return clean(e);
	}

	const opt = (v?: string) => (v && v.trim() ? v.trim() : undefined);

	function payload(): InvoiceInput {
		return {
			...inv,
			due_date: mode === 'invoice' && dueAuto ? undefined : opt(inv.due_date),
			exchange_rate: inv.currency === 'AED' ? undefined : opt(inv.exchange_rate),
			purchase_order: opt(inv.purchase_order),
			buyer_reference: opt(inv.buyer_reference),
			period_start: opt(inv.period_start),
			period_end: opt(inv.period_end),
			notes: opt(inv.notes),
			terms: opt(inv.terms),
			credit_note: isCredit && inv.credit_note
				? {
						...inv.credit_note,
						previous_aed: inv.credit_note.original_invoice_id ? undefined : opt(decimalInput(inv.credit_note.previous_aed ?? '')),
						original_number: opt(inv.credit_note.original_number),
						original_issue_date: opt(inv.credit_note.original_issue_date),
						reason: opt(inv.credit_note.reason),
						event_date: opt(inv.credit_note.event_date),
						references: inv.credit_note.references?.length ? inv.credit_note.references : undefined
					}
				: undefined,
			debit_note: isDebit && inv.debit_note
				? { ...inv.debit_note, event_date: opt(inv.debit_note.event_date), original_number: opt(inv.debit_note.original_number), original_issue_date: opt(inv.debit_note.original_issue_date), reason: opt(inv.debit_note.reason) }
				: undefined,
			// A credit or debit note counts in the period of its own date (Decree-Law Art. 62(1), 63).
			supply_date: isDebit || isCredit ? undefined : opt(inv.supply_date),
			stock_release_date: askRelease ? opt(inv.stock_release_date) : undefined,
			emirate: inv.emirate || undefined,
			lines: inv.lines.map((l) => ({
				...l,
				description: l.description.trim(),
				name: opt(l.name),
				hs_code: l.item_type === 'S' ? undefined : opt(l.hs_code),
				service_code: l.item_type === 'G' ? undefined : opt(l.service_code),
				quantity: l.quantity.trim(),
				unit_price: l.unit_price.trim(),
				discount_percent: opt(l.discount_percent),
				gtin: opt(l.gtin),
				purchase_price: l.tax_category === 'N' ? opt(l.purchase_price) : undefined,
				margin_sources: l.tax_category === 'N' && l.margin_sources?.length ? l.margin_sources : undefined,
				origin_country: exporting && l.item_type !== 'S' ? opt(l.origin_country) : undefined,
				lots: withLots(l) && l.lots?.length ? trimLots(l.lots, l.quantity) : undefined
			})),
			principal_id: flags[AGENT] ? inv.principal_id || undefined : undefined,
			// A self-billed invoice is the supplier's document: the company's sales fields are not on it.
			custom_fields: inv.kind === 'self_billed' ? {} : inv.custom_fields,
			delivery: deliveryPayload(inv.delivery),
			beneficiary: flags[FREE_ZONE] && inv.beneficiary?.id?.trim() ? { name: opt(inv.beneficiary.name), id: inv.beneficiary.id.trim() } : undefined,
			einvoice_excluded: inv.einvoice_excluded || undefined,
			exclusion_evidence: opt(inv.exclusion_evidence ?? ''),
			customs_value_aed: inv.einvoice_excluded === 'import_agent' ? opt(decimalInput(inv.customs_value_aed ?? '')) : undefined,
			customs_cleared_on: inv.einvoice_excluded === 'import_agent' ? opt(inv.customs_cleared_on ?? '') : undefined,
			rc_declared_on: scrap ? opt(inv.rc_declared_on) : undefined,
			customs_declaration: exporting ? opt(inv.customs_declaration) : undefined,
			incoterms: exporting ? inv.incoterms || undefined : undefined,
			tax_free_tag: opt(inv.tax_free_tag),
			adjustments: adjustable && inv.adjustments?.length
				? inv.adjustments.map((a) => ({
						...a,
						amount: a.amount !== undefined ? decimalInput(a.amount).trim() : undefined,
						percent: a.amount === undefined ? decimalInput(a.percent ?? '').trim() : undefined,
						reason: opt(a.reason),
						exemption_code: a.tax_category === 'E' ? a.exemption_code : undefined,
						on_behalf: a.charge && a.on_behalf ? true : undefined
					}))
				: undefined,
			attachments: attachable && inv.attachments?.length ? inv.attachments : undefined,
			embed_pdf: attachable && inv.embed_pdf ? true : undefined,
			issue_date_reason: mode === 'invoice' ? opt(inv.issue_date_reason) : undefined,
			retention: retainable && inv.retention
				? {
						percent: decimalInput(inv.retention.percent).trim(),
						cap: opt(decimalInput(inv.retention.cap ?? '')),
						vat: inv.retention.vat,
						schedule: (inv.retention.schedule ?? []).map((d) => ({ date: d.date, percent: decimalInput(d.percent).trim() }))
					}
				: undefined,
			advance_recovery: mode === 'order' ? opt(decimalInput(inv.advance_recovery ?? '')) : undefined,
			billing_frequency: flags[4] ? inv.billing_frequency || undefined : undefined,
			contract: flags[4] && inv.contract?.reference?.trim()
				? { reference: inv.contract.reference.trim(), value: opt(decimalInput(inv.contract.value ?? '')) }
				: undefined
		};
	}

	function deliveryPayload(d?: Delivery): Delivery | undefined {
		if (!d || selfBilled) return undefined;
		const out = {
			party_name: opt(d.party_name),
			party_id: opt(d.party_id),
			address: d.address ? normalizeAddress(d.address) : undefined,
			emirate: !d.address && flags[6] ? d.emirate : undefined,
			// A template's invoices are delivered on their own days.
			date: mode === 'template' ? undefined : opt(d.date)
		};
		return out.party_name || out.party_id || out.address || out.emirate || out.date ? out : undefined;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (busy) return;
		busy = true;
		await prices.settle();
		errors = validate();
		if (Object.keys(errors).length) {
			error = t('common.fix_errors');
			busy = false;
			return;
		}
		const failed = inv.lines.flatMap((l, i) => (unpriced.has(l) ? [i + 1] : []));
		if (failed.length && !(await ask({ title: t('ed.price_failed_title'), body: t('ed.price_failed_body', { lines: failed.join(', ') }), confirm: t('ed.price_failed_save') }))) return void (busy = false);
		// A template's first date has its own question (schedules.ts).
		if (mode !== 'template' && (!(await dateIsRight(inv.issue_date, invoice?.issue_date)) || !(await dateIsRight(inv.supply_date, invoice?.supply_date)))) return void (busy = false);
		error = '';
		try {
			let to: string | undefined;
			if (onsave) to = await onsave(payload());
			else {
				// Against the version loaded: another member's save since is refused (409), not overwritten.
				const saved = invoice
					? await put<Invoice>(`/api/companies/${cid}/invoices/${invoice.id}`, { ...payload(), updated_at: invoice.updated_at })
					: await post<Invoice>(`/api/companies/${cid}/invoices`, payload());
				toast(t('ed.saved'));
				to = `/c/${cid}/invoices/${saved.id}`;
			}
			if (!to) return;
			edits.edited = false; // saved, the page is left without a question
			await goto(to);
		} catch (err) {
			if (onreload && (await changedMeanwhile(err, onreload))) return;
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	function selectCustomer(id: string) {
		const other = id !== inv.customer_id;
		if (other && inv.einvoice_excluded === 'tax_group') inv.einvoice_excluded = null;
		inv.customer_id = id;
		// Goods are not sent to an address of the customer before.
		if (other && (deliveryChoice === 'buyer' || deliveryChoice.startsWith('ship'))) {
			if (deliveryChoice !== 'buyer' || !buyer) deliveryChoice = '';
			chooseDelivery();
		}
	}

	function customerCreated(c: Customer) {
		edits.edited = true; // it comes after the click that asked for it
		customers = [...customers, c].sort((a, b) => a.name.localeCompare(b.name));
		selectCustomer(c.id);
		newCustomerOpen = false;
	}

	const opts = <T extends string>(values: readonly T[], prefix: string) => values.map((v) => ({ value: v, label: tc(prefix, v) }));
	const currencyOpts = CURRENCIES.map((c) => ({ value: c, label: c }));
	const lineErr = (i: number, f: string) => errors[`lines.${i}.${f}`];
</script>

<form class="editor" onsubmit={save} {...edits.on} novalidate>
	<div class="main stack loose">
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

		<section class="card stack">
			<div class="cust">
				<div class="grow">
					<Field
						id="inv-customer"
						label={selfBilled ? t('sb.supplier') : t('ed.customer')}
						bind:value={() => inv.customer_id, selectCustomer}
						options={parties.map((c) => ({ value: c.id, label: c.trn ? `${c.name} · ${c.trn}` : c.name }))}
						placeholder={selfBilled ? t('sb.choose_supplier') : t('ed.choose_customer')}
						error={errors.customer_id}
					/>
				</div>
				<button type="button" class="btn" onclick={() => (newCustomerOpen = true)}><Icon name="plus" size={18} />{selfBilled ? t('sb.new_supplier') : t('ed.new_customer')}</button>
			</div>
			{#if selfBilled}
				<p class="alert info small">{t('sb.intro')}</p>
				{#if !parties.length}<p class="small muted">{t('sb.no_suppliers')}</p>{/if}
			{/if}

			<div class="grid c3">
				<Field id="inv-issue" label={mode === 'template' ? t('rec.start') : t('ed.issue_date')} type="date" bind:value={inv.issue_date} error={errors.issue_date} />
				{#if !isCredit && mode !== 'template' && !flags[DEEMED]}
					<Field id="inv-due" label={mode === 'quote' ? t('sq.valid_until') : mode === 'order' ? t('so.deliver_by') : t('ed.due_date')} type="date" bind:value={inv.due_date} error={errors.due_date} oninput={() => (dueAuto = false)} />
				{/if}
				{#if (mode === 'invoice' || (mode !== 'template' && flags[3])) && !isDebit && !isCredit}
					<Field id="inv-supply" label={t('ed.supply_date')} type="date" bind:value={inv.supply_date} optional={!flags[3]} hint={flags[3] ? t('cs.summary_supply') : t('ed.supply_hint')} error={errors.supply_date} />
				{/if}
				{#if mode === 'invoice' && invoice?.supply_dropped && !inv.supply_date}
					<p class="alert warn small" role="status" style="grid-column: 1 / -1">{t(invoice.replaces ? 'einv.supply_dropped' : 'view.late_note', { date: date(invoice.supply_dropped) })}</p>
				{/if}
				<Field id="inv-currency" label={t('ed.currency')} bind:value={inv.currency} options={currencyOpts} error={errors.currency} />
				{#if inv.currency !== 'AED'}
					{#if isCredit}
						<Field id="inv-fx" field="exchange_rate" label={t('ed.exchange_rate')} bind:value={inv.exchange_rate} inputmode="decimal" dir="ltr" hint={t('ed.exchange_hint', { cur: inv.currency })} error={errors.exchange_rate} />
					{:else}
						<!-- The Central Bank's rate on the date of supply (docs/FX-RATES.md); a credit note keeps its invoice's. -->
						<FxRate {cid} id="inv-fx" label={t('ed.exchange_rate')} currency={inv.currency} date={inv.supply_date || invoice?.supply_dropped || inv.issue_date} bind:value={inv.exchange_rate} error={errors.exchange_rate} />
					{/if}
				{/if}
				{#if !flags[DEEMED]}
					<!-- 1 "instrument not defined" is a deemed supply's: offered only to a draft that has it. -->
					<Field id="inv-pm" field="payment_means" label={t('ed.payment_means')} bind:value={inv.payment_means} options={opts(PAYMENT_MEANS.filter((m) => m !== '1' || inv.payment_means === '1'), 'pm')} error={errors.payment_means} />
				{/if}
				{#if askLocation}
					<Field
						id="inv-loc"
						label={isCredit ? t('stk.return_location') : mode === 'order' ? t('so.ships_from') : t('stk.sale_location')}
						bind:value={inv.location_id}
						options={locs!.locations.filter((l) => !l.archived || l.id === inv.location_id).map((l) => ({ value: l.id, label: l.name || t('stk.main') }))}
						error={errors.location_id}
					/>
				{/if}
				{#if askRelease}
					<Field
						id="inv-release"
						label={t('dv.release')}
						type="date"
						bind:value={inv.stock_release_date}
						optional
						hint={t('dv.release_hint')}
						error={errors.stock_release_date}
					/>
				{/if}
				{#if !selfBilled && (mode === 'invoice' || mode === 'template') && establishments.length > 1}
					<Field
						id="inv-emirate"
						label={t('ed.emirate')}
						bind:value={inv.emirate}
						options={establishments.map((e) => ({ value: e, label: tc('emirate', e) }))}
						placeholder={autoEmirate ? t('ed.emirate_auto', { emirate: tc('emirate', autoEmirate) }) : undefined}
						optional
						hint={t('ed.emirate_hint')}
						error={errors.emirate}
					/>
				{/if}
			</div>
		</section>

		{#if extra}{@render extra()}{/if}

		{#if !selfBilled && mode !== 'quote' && mode !== 'order'}
			<section class="card stack">
				<label class="check">
					<input type="checkbox" checked={flags[MARGIN]} onchange={(e) => setMargin(e.currentTarget.checked)} />
					<span class="strong">{t('mg.toggle')}</span>
				</label>
				<p class="small muted">{t('mg.intro')}</p>
				{#if flags[MARGIN]}
					<label class="check confirm">
						<input type="checkbox" bind:checked={inv.margin_confirmed} aria-invalid={!!errors.margin_confirmed} />
						<span class="small">{t('mg.confirm')}</span>
					</label>
					<p class="hint">{t('mg.confirm_hint')}</p>
				{/if}
				<hr class="divider" />
				<label class="check">
					<input type="checkbox" checked={flags[AGENT]} onchange={(e) => setAgent(e.currentTarget.checked)} />
					<span class="strong">{t('ag.toggle')}</span>
				</label>
				<p class="small muted">{t('ag.intro')}</p>
				{#if flags[AGENT]}
					<Field
						id="inv-principal"
						label={t('ag.principal')}
						bind:value={inv.principal_id}
						options={principals.map((c) => ({ value: c.id, label: `${c.name} · ${c.trn ?? ''}` }))}
						placeholder={t('ag.choose')}
						error={errors.principal_id}
					/>
				{/if}
				<hr class="divider" />
				<label class="check">
					<input type="checkbox" checked={flags[DEEMED]} onchange={(e) => setDeemed(e.currentTarget.checked)} />
					<span class="strong">{t('dm.toggle')}</span>
				</label>
				<p class="small muted">{t('dm.intro')}</p>
				{#if flags[DEEMED]}
					<p class="hint">{t('dm.cost')}</p>
					<div class="row wrap">
						<button type="button" class="btn sm" onclick={ourselves}><Icon name="user" size={16} />{t('dm.self')}</button>
						<span class="small muted">{t('dm.self_hint')}</span>
					</div>
				{/if}
			</section>
		{/if}

		{#if isCredit && inv.credit_note}
			<section class="card stack">
				<h2>{t('cn.section')}</h2>
				<div class="grid c3">
					<Field id="cn-reason" label={t('cn.reason_code')} bind:value={inv.credit_note.reason_code} options={opts(CREDIT_REASONS, 'cr')} hint={restockHint ? t('stk.return_hint') : undefined} />
					<Field
						id="cn-number"
						label={t('cn.original_number')}
						bind:value={inv.credit_note.original_number}
						readonly={!!inv.credit_note.original_invoice_id}
						optional={inv.credit_note.reason_code === 'VD'}
						dir="ltr"
						error={errors['credit_note.original_number']}
					/>
					<Field id="cn-date" label={t('cn.original_date')} type="date" bind:value={inv.credit_note.original_issue_date} readonly={!!inv.credit_note.original_invoice_id} optional={inv.credit_note.reason_code === 'VD'} error={errors['credit_note.original_issue_date']} />
				</div>
				<div class="grid c2">
					<Field
						id="cn-event"
						label={t('mnd.event_date')}
						type="date"
						bind:value={inv.credit_note.event_date}
						optional
						hint={t('mnd.event_hint')}
						error={errors['credit_note.event_date']}
					/>
					{#if !inv.credit_note.original_invoice_id && (inv.credit_note.reason_code !== 'VD' || inv.credit_note.original_number?.trim())}
						<Field
							id="cn-previous"
							label={t('cn.previous_aed')}
							bind:value={inv.credit_note.previous_aed}
							inputmode="decimal"
							hint={t('cn.previous_hint')}
							error={errors['credit_note.previous_aed']}
						/>
					{/if}
					<Field id="cn-text" label={t('cn.reason')} bind:value={inv.credit_note.reason} optional />
				</div>
				{#if others !== null && inv.credit_note.reason_code !== 'VD'}
					<fieldset class="stack tight">
						<legend class="label">{t('ei.refs_title')}</legend>
						<p class="hint">{t('ei.refs_hint')}</p>
						{#if others.length}
							<div class="refs">
								{#each others as o (o.id)}
									<label class="check">
										<input type="checkbox" checked={(inv.credit_note.references ?? []).some((r) => r.invoice_id === o.id)} onchange={(e) => toggleRef(o, e.currentTarget.checked)} />
										<span><span class="mono">{o.number}</span> · {date(o.issue_date)} · {money(o.total, inv.currency)}</span>
									</label>
								{/each}
							</div>
						{:else}
							<p class="small muted">{t('ei.refs_none')}</p>
						{/if}
						{#if errors['credit_note.references']}<p class="err" role="alert">{tc('v', errors['credit_note.references'])}</p>{/if}
					</fieldset>
				{/if}
			</section>
		{/if}

		{#if isDebit && inv.debit_note}
			<section class="card stack">
				<h2>{t('dn.section')}</h2>
				<p class="small muted">{t('dn.hint')}</p>
				<div class="grid c3">
					<Field id="dn-reason" label={t('dn.reason_code')} bind:value={inv.debit_note.reason_code} options={opts(DEBIT_REASONS, 'cr')} />
					<Field id="dn-number" label={t('dn.original_number')} bind:value={inv.debit_note.original_number} readonly={!!inv.debit_note.original_invoice_id} dir="ltr" error={errors['debit_note.original_number']} />
					<Field id="dn-date" label={t('dn.original_date')} type="date" bind:value={inv.debit_note.original_issue_date} readonly={!!inv.debit_note.original_invoice_id} error={errors['debit_note.original_issue_date']} />
				</div>
				<Field id="dn-event" label={t('dn.discovery')} type="date" bind:value={inv.debit_note.event_date} optional hint={t('dn.discovery_hint')} error={errors['debit_note.event_date']} />
				<Field id="dn-text" label={t('dn.reason')} bind:value={inv.debit_note.reason} optional />
			</section>
		{/if}

		<section class="card stack">
			<div class="row between">
				<h2>{t('ed.lines')}</h2>
				{#if catalogue.length}
					<div class="row scan">
						<input class="grow" bind:value={code} onkeydown={scan} dir="ltr" autocomplete="off" placeholder={t('lot.scan_line')} aria-label={t('lot.scan_line')} />
						<button type="button" class="btn sm" disabled={!code.trim()} onclick={scan}><Icon name="plus" size={16} />{t('lot.add')}</button>
					</div>
				{/if}
			</div>
			{#if errors.lines}<p class="err" role="alert">{tc('v', errors.lines)}</p>{/if}
			<ol class="lines">
				{#each inv.lines as line, i (i)}
					<li class="line">
						<div class="line-head row between">
							<span class="small muted strong">{t('ed.line_n', { n: i + 1 })}</span>
							<span class="row">
								<span class="num strong">{money(totals.lines[i]?.net, inv.currency)}</span>
								<button
									type="button"
									class="btn ghost icon sm"
									aria-label={t('ed.remove_line', { n: i + 1 })}
									disabled={inv.lines.length === 1}
									onclick={() => inv.lines.splice(i, 1)}
								>
									<Icon name="trash" size={18} />
								</button>
							</span>
						</div>
						<div class="line-grid">
							{#if catalogue.length || line.item_id}
								<div class="field desc">
									<label for="l{i}-item">{t('items.pick')}</label>
									<select id="l{i}-item" value={line.item_id ?? ''} onchange={(e) => pickItem(line, e.currentTarget.value)}>
										<option value="">{t('items.free_text')}</option>
										{#each catalogue as it (it.id)}<option value={it.id}>{it.name}{it.sku ? ` · ${it.sku}` : ''}</option>{/each}
									</select>
								</div>
							{/if}
							{#if line.asset_id}
								<p class="small muted desc"><span class="badge info">{t('lg.assets.sold_line')}</span></p>
								{#if level('accounting') !== 'full'}<p class="alert warn small desc">{t('lg.assets.needs_accounting')}</p>{/if}
							{/if}
							<div class="field desc">
								<label for="l{i}-desc">{t('line.description')}</label>
								<input id="l{i}-desc" bind:value={line.description} aria-invalid={!!lineErr(i, 'description')} />
								{#if lineErr(i, 'description')}<span class="err">{tc('v', lineErr(i, 'description'))}</span>{/if}
							</div>
							<div class="field">
								<label for="l{i}-qty">{t('line.quantity')}</label>
								<input
									id="l{i}-qty"
									bind:value={line.quantity}
									inputmode="decimal"
									dir="ltr"
									aria-invalid={!!lineErr(i, 'quantity')}
									oninput={() => prices.cancel(line)}
									onchange={() => {
										if (line.lots?.length) line.lots = trimLots(line.lots, line.quantity);
										listPrice(line);
									}}
								/>
								{#if lineErr(i, 'quantity')}<span class="err">{tc('v', lineErr(i, 'quantity'))}</span>{/if}
							</div>
							<div class="field">
								<label for="l{i}-unit">{t('line.unit')}</label>
								<select id="l{i}-unit" bind:value={line.unit_code}>
									{#each [...new Set([...UNIT_CODES, line.unit_code])] as u (u)}<option value={u}>{tc('unit', u)}</option>{/each}
								</select>
							</div>
							<div class="field">
								<label for="l{i}-price">{t('line.unit_price')}</label>
								<input id="l{i}-price" bind:value={line.unit_price} oninput={() => manualPrice(line)} inputmode="decimal" dir="ltr" placeholder="0.00" aria-invalid={!!lineErr(i, 'unit_price')} />
								{#if lineErr(i, 'unit_price')}<span class="err">{tc('v', lineErr(i, 'unit_price'))}</span>{/if}
								{#if unpriced.has(line)}
									<span class="err" role="alert">{t('ed.price_failed')} <button type="button" class="btn sm" onclick={() => listPrice(line)}>{t('common.retry')}</button></span>
								{/if}
							</div>
							<div class="field">
								<label for="l{i}-disc">{t('line.discount')}</label>
								<input id="l{i}-disc" bind:value={line.discount_percent} inputmode="decimal" dir="ltr" placeholder="0" aria-invalid={!!lineErr(i, 'discount_percent')} />
								{#if lineErr(i, 'discount_percent')}<span class="err">{tc('v', lineErr(i, 'discount_percent'))}</span>{/if}
							</div>
							{#if line.tax_category === 'N'}
								<div class="field">
									<label for="l{i}-cost">{t('mg.purchase_price')}</label>
									<input id="l{i}-cost" readonly={isCredit} bind:value={line.purchase_price} inputmode="decimal" dir="ltr" placeholder="0.00" title={t('mg.purchase_hint')} aria-invalid={!!lineErr(i, 'purchase_price')} />
									{#if lineErr(i, 'purchase_price')}<span class="err">{tc('v', lineErr(i, 'purchase_price'))}</span>{/if}
								</div>
							{:else}
								<div class="field">
									<label for="l{i}-tax">{t('line.tax')}</label>
									<select id="l{i}-tax" bind:value={line.tax_category} onchange={() => onCategory(line)}>
										{#each TAX_CATEGORIES.filter((c) => !selfBilled || c !== 'AE') as c (c)}<option value={c}>{tc('tax', c)}</option>{/each}
									</select>
								</div>
							{/if}
							<div class="field">
								<label for="l{i}-type">{t('line.item_type')}</label>
								<select id="l{i}-type" bind:value={line.item_type} onchange={(e) => {
									if (flags[DEEMED] && defaults.has(line) && e.currentTarget.value !== 'G') line.unit_price = '';
								}}>
									{#each ITEM_TYPES as it (it)}<option value={it}>{tc('item', it)}</option>{/each}
								</select>
							</div>
							{#if projects.length || line.project_id}
								<div class="field">
									<label for="l{i}-project">{t('pj.project')}</label>
									<select id="l{i}-project" bind:value={line.project_id}>
										<option value={null}>{t('pj.none')}</option>
										{#each projects.filter((p) => p.active || p.id === line.project_id) as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
									</select>
								</div>
							{/if}
							{#if incomeAccounts.length > 1 && !line.asset_id && !line.deposit_id && !line.retention && !line.retention_of}
								<div class="field">
									<label for="l{i}-account">{t('dim.account')}</label>
									<select id="l{i}-account" bind:value={line.account} aria-invalid={!!lineErr(i, 'account')}>
										<option value={null}>{t('dim.no_override')}</option>
										{#each incomeAccounts as a (a.code)}<option value={a.code}>{a.code} · {accountName(a)}</option>{/each}
									</select>
									{#if lineErr(i, 'account')}<span class="err">{tc('v', lineErr(i, 'account'))}</span>{/if}
								</div>
							{/if}
							<DimsPicker {cid} id="l{i}-dims" bind:value={line.dims} required={selfBilled ? undefined : 'sales'} error={lineErr(i, 'dims')} />
							{#if line.item_type !== 'S'}
								<div class="field">
									<label for="l{i}-hs">{t('line.hs_code')}</label>
									<input id="l{i}-hs" bind:value={line.hs_code} inputmode="numeric" dir="ltr" aria-invalid={!!lineErr(i, 'hs_code')} />
									{#if lineErr(i, 'hs_code')}<span class="err">{tc('v', lineErr(i, 'hs_code'))}</span>{/if}
								</div>
							{/if}
							<!-- Asked only by the legacy PINT AE release (Settings → E-invoicing). -->
							{#if line.item_type !== 'G'}
								<div class="field">
									<label for="l{i}-sac">{t('pv.service_code')}</label>
									<input id="l{i}-sac" bind:value={line.service_code} dir="ltr" maxlength="50" aria-invalid={!!lineErr(i, 'service_code')} />
									{#if lineErr(i, 'service_code')}<span class="err">{tc('v', lineErr(i, 'service_code'))}</span>{/if}
								</div>
							{/if}
							{#if line.tax_category === 'E'}
								<div class="field wide">
									<label for="l{i}-ex">{t('line.exemption')}</label>
									<select id="l{i}-ex" bind:value={line.exemption_code} aria-invalid={!!lineErr(i, 'exemption_code')}>
										{#each EXEMPTION_CODES as c (c)}<option value={c}>{tc('ex', c)}</option>{/each}
									</select>
								</div>
							{/if}
							{#if line.tax_category === 'O' && !selfBilled}
								<div class="field full stack tight">
									<label class="check"><input type="checkbox" bind:checked={line.would_be_taxable} /><span>{t('line.would_be_taxable')}</span></label>
									<span class="hint">{t('line.would_be_taxable_hint')}</span>
								</div>
							{/if}
							{#if line.tax_category === 'AE'}
								<div class="field wide">
									<label for="l{i}-rc">{t('line.rc_goods_type')}</label>
									<select id="l{i}-rc" bind:value={line.rc_goods_type} aria-invalid={!!lineErr(i, 'rc_goods_type')}>
										{#each RC_GOODS_TYPES as c (c)}<option value={c}>{tc('rc', c)}</option>{/each}
									</select>
								</div>
								<div class="field">
									<label for="l{i}-gtin">{t('line.gtin')}</label>
									<input id="l{i}-gtin" bind:value={line.gtin} inputmode="numeric" dir="ltr" maxlength={14} aria-invalid={!!lineErr(i, 'gtin')} />
									{#if lineErr(i, 'gtin')}<span class="err">{tc('v', lineErr(i, 'gtin'))}</span>{/if}
								</div>
							{/if}
						</div>
						{#if line.tax_category === 'N' && marginSources?.length}
							<details class="line-extra" open={!!line.margin_sources?.length}>
								<summary class="small strong">{t('mg.sources', { n: line.margin_sources?.length ?? 0 })}</summary>
								<p class="hint">{t('mg.sources_hint')}</p>
								<div class="sources">
									{#each marginSources as s (s.id)}
										<label class="check small"><input type="checkbox" checked={line.margin_sources?.includes(s.id)} onchange={(e) => toggleSource(line, s.id, e.currentTarget.checked)} /><span>{#if s.goods}<span class="badge info">{t('mg.goods')}</span>{' '}{/if}{s.label}</span></label>
									{/each}
								</div>
								{#if lineErr(i, 'margin_sources')}<span class="err">{tc('v', lineErr(i, 'margin_sources'))}</span>{/if}
							</details>
						{/if}
						{#if zoneHint(line)}
							{@const z = zoneHint(line)!}
							<p class="alert info small line-extra">
								{t('dz.suggest', { category: tc('tax', z.category) })} {t(`dz.reason.${z.reason}`)}
								<button type="button" class="btn sm" onclick={() => ((line.tax_category = z.category), onCategory(line))}>{t('dz.apply')}</button>
							</p>
						{/if}
						{#if rcMissing(line)}<p class="alert warn small line-extra">{t('rcd.missing')}</p>{/if}
						{#if exporting && line.item_type !== 'S'}
							<div class="line-extra origin">
								<CountrySelect id="l{i}-origin" label={t('xp.origin')} bind:value={line.origin_country} optional error={lineErr(i, 'origin_country')} />
							</div>
						{/if}
						{#if withLots(line)}
							<div class="line-lots">
								<LotsEditor
									{cid}
									id="l{i}-lots"
									item_id={line.item_id!}
									tracking={trackingOf(line.item_id)}
									direction={isCredit ? 'in' : 'out'}
									bins={lotBins}
									quantity={line.quantity}
									bind:value={() => line.lots ?? [], (v) => ((line.lots = v), (edits.edited = true))}
									location_id={inv.location_id || undefined}
									date={inv.issue_date}
									{errors}
									prefix="lines.{i}.lots"
								/>
							</div>
						{/if}
					</li>
				{/each}
			</ol>
			<div>
				<button type="button" class="btn" onclick={() => inv.lines.push(emptyLine(flags[MARGIN]))}><Icon name="plus" size={18} />{t('ed.add_line')}</button>
			</div>
		</section>

		{#if adjustable}
			<section class="card stack">
				<div class="stack tight">
					<h2>{t('ei.adj_title')}</h2>
					<p class="small muted">{t('ei.adj_hint')}</p>
				</div>
				{#if inv.adjustments?.length}
					<ol class="lines">
						{#each inv.adjustments as a, i (i)}
							<li class="line stack tight">
								<div class="row between">
									<span class="badge {a.charge ? 'warn' : 'info'}">{a.charge ? t('ei.charge') : t('ei.discount')}</span>
									<button type="button" class="btn sm ghost" onclick={() => inv.adjustments?.splice(i, 1)} aria-label={t('ei.remove')}><Icon name="trash" size={16} />{t('ei.remove')}</button>
								</div>
								<div class="adj-grid">
									<Field
										id="adj-{i}-how"
										label={t('ei.how')}
										bind:value={() => (a.amount !== undefined ? 'amount' : 'percent'), (v) => (v === 'amount' ? ([a.amount, a.percent] = [a.percent ?? '', undefined]) : ([a.percent, a.amount] = [a.amount ?? '', undefined]))}
										options={[{ value: 'amount', label: t('ei.how_amount') }, { value: 'percent', label: t('ei.how_percent') }]}
									/>
									{#if a.amount !== undefined}
										<Field id="adj-{i}-amount" label={t('ei.amount')} bind:value={a.amount} inputmode="decimal" dir="ltr" error={errors[`adjustments.${i}.amount`]} />
									{:else}
										<Field id="adj-{i}-percent" label={t('ei.percent')} bind:value={a.percent} inputmode="decimal" dir="ltr" hint={totals.adjustments?.[i]?.base ? `${money(totals.adjustments[i]!.amount, inv.currency)}` : undefined} error={errors[`adjustments.${i}.percent`]} />
									{/if}
									<Field id="adj-{i}-cat" label={t('ei.category')} bind:value={a.tax_category} options={opts(adjCategories, 'tax')} oninput={() => (a.exemption_code = a.tax_category === 'E' ? (a.exemption_code ?? 'DL8.46.1') : undefined)} error={errors[`adjustments.${i}.tax_category`]} />
									{#if a.tax_category === 'E'}
										<Field id="adj-{i}-ex" label={t('line.exemption')} bind:value={a.exemption_code} options={opts(EXEMPTION_CODES, 'ex')} error={errors[`adjustments.${i}.exemption_code`]} />
									{/if}
									<div class="wide">
										<Field id="adj-{i}-reason" label={t('ei.reason')} bind:value={a.reason} placeholder={a.charge ? t('ei.reason_ph_charge') : t('ei.reason_ph_discount')} maxlength={200} error={errors[`adjustments.${i}.reason`]} />
									</div>
								</div>
								{#if a.charge}
									<label class="check">
										<input type="checkbox" bind:checked={a.on_behalf} aria-describedby="adj-{i}-ob-hint" />
										<span class="stack tight"><span>{t('ei.on_behalf')}</span><span id="adj-{i}-ob-hint" class="small muted">{t('ei.on_behalf_hint')}</span></span>
									</label>
								{/if}
							</li>
						{/each}
					</ol>
				{/if}
				{#if errors.adjustments}<p class="err" role="alert">{tc('v', errors.adjustments)}</p>{/if}
				<div class="row wrap">
					<button type="button" class="btn" onclick={() => addAdjustment(false)}><Icon name="plus" size={18} />{t('ei.add_discount')}</button>
					<button type="button" class="btn" onclick={() => addAdjustment(true)}><Icon name="plus" size={18} />{t('ei.add_charge')}</button>
				</div>
			</section>
		{/if}

		{#if retainable && !isCredit && !selfBilled}
			<section class="card stack">
				<label class="check">
					<input type="checkbox" checked={!!inv.retention} onchange={(e) => setRetention(e.currentTarget.checked)} />
					<span class="stack tight"><span class="strong">{t('ret.toggle')}</span><span class="small muted">{t(mode === 'order' || mode === 'quote' ? 'ret.intro_order' : 'ret.intro')}</span></span>
				</label>
				{#if inv.retention}
					<div class="grid c3">
						<Field id="ret-percent" label={t('ret.percent')} bind:value={inv.retention.percent} inputmode="decimal" dir="ltr" error={errors['retention.percent']} />
						<Field id="ret-cap" label={t('ret.cap', { currency: inv.currency })} bind:value={inv.retention.cap} inputmode="decimal" dir="ltr" optional hint={t(mode === 'order' ? 'ret.cap_order_hint' : 'ret.cap_hint')} error={errors['retention.cap']} />
						{#if mode === 'invoice' && Number(withheld) > 0}
							<div class="stack tight"><span class="small muted">{t('ret.withheld')}</span><span class="num strong">{money(withheld, inv.currency)}</span></div>
						{/if}
					</div>
					<fieldset class="stack tight vat">
						<legend class="small strong">{t('ret.vat')}</legend>
						{#each ['upfront', 'on_release'] as const as v (v)}
							<label class="check">
								<input type="radio" name="ret-vat" value={v} bind:group={inv.retention.vat} />
								<span class="stack tight"><span>{t(`ret.vat.${v}`)}</span><span class="small muted">{t(`ret.vat.${v}_hint`)}</span></span>
							</label>
						{/each}
					</fieldset>
					<div class="stack tight">
						<span class="small strong">{t('ret.schedule')}</span>
						<span class="small muted">{t('ret.schedule_hint')}</span>
						{#each inv.retention.schedule ?? [] as d, i (i)}
							<div class="row wrap sched">
								<Field id="ret-due-{i}" label={t('ret.due_date')} type="date" bind:value={d.date} error={errors[`retention.schedule.${i}.date`]} />
								<Field id="ret-due-pct-{i}" label={t('ret.due_percent')} bind:value={d.percent} inputmode="decimal" dir="ltr" error={errors[`retention.schedule.${i}.percent`]} />
								<button type="button" class="btn sm ghost" onclick={() => inv.retention?.schedule?.splice(i, 1)} aria-label={t('ei.remove')}><Icon name="trash" size={16} /></button>
							</div>
						{/each}
						{#if errors['retention.schedule']}<p class="err" role="alert">{tc('v', errors['retention.schedule'])}</p>{/if}
						<div><button type="button" class="btn sm" onclick={() => (inv.retention!.schedule = [...(inv.retention!.schedule ?? []), { date: '', percent: '50' }])}><Icon name="plus" size={16} />{t('ret.add_due')}</button></div>
					</div>
				{/if}
				{#if mode === 'order'}
					<hr class="divider" />
					<Field id="ret-advance" label={t('ret.advance_recovery')} bind:value={inv.advance_recovery} inputmode="decimal" dir="ltr" optional hint={t('ret.advance_recovery_hint')} error={errors.advance_recovery} />
				{/if}
			</section>
		{/if}

		{#if attachable}
			<section class="card stack">
				<div class="stack tight">
					<h2>{t('ei.att_title')}</h2>
					<p class="small muted">{t('ei.att_hint')}</p>
				</div>
				{#if inv.attachments?.length}
					<ul class="att">
						{#each inv.attachments as f, i (f)}
							<li class="row between">
								<span class="row"><Icon name="file" size={16} /><span class="ellipsis" dir="auto">{fileName(f)}</span></span>
								<button type="button" class="btn sm ghost" onclick={() => inv.attachments?.splice(i, 1)} aria-label={t('ei.remove')}><Icon name="x" size={16} /></button>
							</li>
						{/each}
					</ul>
				{/if}
				{#if embeddable.length && (inv.attachments?.length ?? 0) + (inv.embed_pdf ? 1 : 0) < 5}
					<div class="grid c2">
						<Field
							id="inv-att"
							label={t('ei.att_choose')}
							bind:value={() => '', (v) => v && (inv.attachments = [...(inv.attachments ?? []), v])}
							options={[{ value: '', label: '—' }, ...embeddable.map((f) => ({ value: f.id, label: f.name }))]}
							hint={t('ei.att_count', { n: (inv.attachments?.length ?? 0) + (inv.embed_pdf ? 1 : 0) })}
							error={errors.attachments}
						/>
					</div>
				{:else if files !== null && !files.length}
					<p class="small muted">{t('ei.att_none')}</p>
				{/if}
				<!-- Five in all, the PDF included. -->
				<label class="check"><input type="checkbox" bind:checked={inv.embed_pdf} disabled={!inv.embed_pdf && (inv.attachments?.length ?? 0) >= 5} /><span>{t('ei.att_pdf')}</span></label>
			</section>
		{/if}

		{#if scrap || unverified}
			<section class="card stack tight">
				<h2>{t('rcd.invoice_title')}</h2>
				{#if unverified}<p class="alert warn small">{t('rcd.unverified')}</p>{/if}
				{#if scrap}
					<p class="small muted">{t('rcd.scrap_hint')}</p>
					<div class="grid c2"><Field id="inv-rc-on" label={t('rcd.scrap_received')} type="date" bind:value={inv.rc_declared_on} optional error={errors.rc_declared_on} /></div>
				{/if}
			</section>
		{/if}

		{#if exporting && mode === 'invoice' && !isCredit}
			<section class="card stack tight">
				<h2>{t('xp.details')}</h2>
				<p class="small muted">{t('xp.details_hint')}</p>
				<div class="grid c2">
					<Field id="inv-customs" label={t('xp.customs_declaration')} bind:value={inv.customs_declaration} optional dir="ltr" maxlength={50} error={errors.customs_declaration} />
					<Field id="inv-incoterms" label={t('xp.incoterms')} bind:value={inv.incoterms} options={[{ value: '', label: t('common.none') }, ...INCOTERMS.map((c) => ({ value: c, label: c }))]} error={errors.incoterms} />
				</div>
			</section>
		{/if}

		{#if inv.kind !== 'self_billed'}
			<section class="card custom"><CustomFields {cid} record="sales" bind:values={inv.custom_fields} {errors} fresh={!invoice} idp="inv-cf" /></section>
		{/if}

		<details class="card more" open={needsDelivery || flags[FREE_ZONE] || !!inv.delivery || flags[3] || flags[4]}>
			<summary class="strong">{t('ed.more_options')}</summary>
			<div class="stack" style="margin-top: 16px">
				<fieldset class="stack tight">
					<legend class="label">{t('ed.flags')}</legend>
					<p class="hint">{t('ed.flags_hint')}</p>
					<div class="flags">
						{#each generalFlags as { f, i } (f)}
							<label class="check">
								<input type="checkbox" checked={flags[i]} onchange={(e) => setFlag(i, e.currentTarget.checked)} />
								<span>{tc('flag', f)}</span>
							</label>
						{/each}
					</div>
				</fieldset>
				{#if mode === 'invoice'}
					<div class="grid c2">
						<Field
							id="inv-excl"
							label={t('mnd.excl_label')}
							bind:value={() => inv.einvoice_excluded ?? '', (v) => { inv.einvoice_excluded = (v || null) as EinvoiceExclusion | null; inv.exclusion_evidence = null; }}
							options={[{ value: '', label: t('mnd.excl_none') }, ...EINVOICE_EXCLUSIONS.filter((x) => x !== 'import_agent' || app.company?.profile.vat_registered || inv.einvoice_excluded === x).map((x) => ({ value: x, label: tc('mnd.excl', x) }))]}
							hint={t('mnd.excl_hint')}
							error={errors.einvoice_excluded}
						/>
						{#if inv.einvoice_excluded === 'import_agent'}
							<Field id="inv-cv" label={t('mnd.customs_value')} bind:value={inv.customs_value_aed} inputmode="decimal" dir="ltr" error={errors.customs_value_aed} />
							<Field id="inv-clear" type="date" label={t('mnd.cleared')} bind:value={inv.customs_cleared_on} error={errors.customs_cleared_on} />
						{/if}
						{#if inv.einvoice_excluded === 'import_agent' || inv.einvoice_excluded === 'board_duties' || inv.einvoice_excluded === 'non_taxable_individual'}
							<Field id="inv-evidence" label={t('mnd.excl_evidence')} hint={t('mnd.evidence_hint_269')} bind:value={inv.exclusion_evidence} error={errors.exclusion_evidence} />
						{/if}
					</div>
				{/if}
				{#if flags[3] || flags[4]}
					<div class="grid c3">
						<Field id="inv-ps" field="period_start" label={t('ed.period_start')} type="date" bind:value={inv.period_start} optional={!flags[3]} error={errors.period_start} />
						<Field id="inv-pe" label={t('ed.period_end')} type="date" bind:value={inv.period_end} optional={!flags[3]} hint={flags[3] ? t('cs.summary_month') : undefined} error={errors.period_end} />
						{#if flags[4]}
							<Field
								id="inv-freq"
								label={t('cs.frequency')}
								bind:value={() => inv.billing_frequency ?? '', (v) => (inv.billing_frequency = (v || undefined) as BillingFrequency | undefined)}
								options={BILLING_FREQUENCIES.map((f) => ({ value: f, label: tc('cs.freq', f) }))}
								placeholder={t('cs.frequency_none')}
								optional
								hint={inv.billing_frequency === 'OTH' ? t('cs.other_hint') : t(mode === 'template' ? 'cs.template_hint' : 'cs.frequency_hint')}
								error={errors.billing_frequency}
							/>
						{/if}
					</div>
				{/if}
				{#if flags[4] && !selfBilled}
					<div class="grid c2">
						<Field id="inv-contract" label={t('cs.contract')} bind:value={() => inv.contract?.reference ?? '', (v) => (inv.contract = v ? { ...inv.contract, reference: v } : undefined)} optional maxlength={100} hint={t('cs.contract_hint')} error={errors['contract.reference']} />
						<Field id="inv-contract-value" label={t('cs.contract_value', { currency: inv.currency })} bind:value={() => inv.contract?.value ?? '', (v) => inv.contract && (inv.contract = { ...inv.contract, value: v || undefined })} optional inputmode="decimal" dir="ltr" error={errors['contract.value']} />
					</div>
				{/if}
				{#if flags[FREE_ZONE] && !selfBilled}
					<fieldset class="stack tight">
						<legend class="label">{t('bn.title')}</legend>
						<p class="hint">{t('bn.hint')}</p>
						<div class="grid c2">
							<Field id="inv-bn-name" label={t('bn.name')} bind:value={() => inv.beneficiary?.name, (v) => (inv.beneficiary = { id: '', ...inv.beneficiary, name: v })} optional />
							<Field id="inv-bn-id" label={t('bn.id')} bind:value={() => inv.beneficiary?.id, (v) => (inv.beneficiary = { ...inv.beneficiary, id: v ?? '' })} optional dir="ltr" error={errors['beneficiary.id']} />
						</div>
					</fieldset>
				{/if}
				{#if !selfBilled}
					<fieldset class="stack tight">
						<legend class="label">{t('dv.title')}</legend>
						<p class="hint">{t('dv.hint')}</p>
						<div class="grid c2">
							<Field id="inv-dl" label={t('dv.choose')} bind:value={deliveryChoice} options={deliveryOpts} oninput={chooseDelivery} error={needsDelivery && !inv.delivery?.address ? errors['delivery.address.street'] : undefined} />
							{#if flags[6] && consumerBuyer && !inv.delivery?.address}
								<Field id="inv-dl-emirate" label={t('mkt.col.emirate')} optional
									options={EMIRATES.map((e) => ({ value: e, label: tc('emirate', e) }))}
									bind:value={() => inv.delivery?.emirate, (v) => (inv.delivery = { ...inv.delivery, emirate: v || undefined })}
									error={errors['delivery.emirate']} />
							{/if}
							{#if inv.delivery && mode !== 'template'}
								<Field id="inv-dl-date" label={t('dv.date')} type="date" bind:value={inv.delivery.date} optional error={errors['delivery.date']} />
							{/if}
						</div>
						{#if inv.delivery?.address}
							<div class="stack">
								<div class="grid c2">
									<Field id="inv-dl-name" label={t('dv.party_name')} bind:value={inv.delivery.party_name} optional error={errors['delivery.party_name']} />
									<Field id="inv-dl-id" label={t('dv.party_id')} bind:value={inv.delivery.party_id} optional dir="ltr" hint={t('dv.party_id_hint')} error={errors['delivery.party_id']} />
								</div>
								<AddressFields bind:address={inv.delivery.address} {errors} idp="inv-dl" prefix="delivery.address." />
							</div>
						{/if}
					</fieldset>
				{/if}
				{#if mode === 'invoice' && inv.kind === 'invoice' && !isDebit && buyer?.kind === 'individual'}
					<Field id="inv-tft" field="tax_free_tag" label={t('tf.tag')} bind:value={inv.tax_free_tag} optional dir="ltr" maxlength={50} hint={t('tf.tag_hint')} error={errors.tax_free_tag} />
				{/if}
				<div class="grid c2">
					<Field id="inv-po" label={t('ed.po')} bind:value={inv.purchase_order} optional dir="ltr" />
					<Field id="inv-br" label={t('ed.buyer_ref')} bind:value={inv.buyer_reference} optional dir="ltr" />
				</div>
				{#if !flags[DEEMED]}<Field id="inv-terms" label={t('ed.terms')} bind:value={inv.terms} optional />{/if}
				<Field id="inv-notes" label={t('ed.notes')} type="textarea" bind:value={inv.notes} optional rows={3} />
				{#if mode === 'invoice' && !consumerBuyer}
					<Field id="inv-date-reason" label={t('ei.reason_label')} bind:value={inv.issue_date_reason} optional maxlength={500} placeholder={t('ei.reason_ph')} hint={t('ei.today_title')} error={errors.issue_date_reason} />
				{/if}
			</div>
		</details>
	</div>

	<aside class="side">
		<div class="card totals stack tight" aria-live="polite">
			{#if flags[MARGIN]}
				<!-- The buyer sees only the total (Executive Regulation Art. 29(7)); the VAT on the margin is ours to pay. -->
				<div class="row between small"><span class="muted">{t('mg.vat')}</span><span class="num">{isCredit || inv.lines.some((l) => l.margin_sources?.length) ? t('mg.on_issue') : money(totals.margin_vat, inv.currency)}</span></div>
				<hr class="divider detail" style="margin: 4px 0" />
				<div class="row between total"><span>{t('p.total_margin')}</span><span class="num">{money(totals.tax_inclusive, inv.currency)}</span></div>
			{:else}
				{#if adjustable && inv.adjustments?.length}
					<div class="row between small detail"><span class="muted">{t('ei.lines_total')}</span><span class="num">{money(totals.line_total, inv.currency)}</span></div>
					{#each inv.adjustments as a, i (i)}
						<div class="row between small detail">
							<span class="muted ellipsis" dir="auto">{a.charge ? t('ei.charge') : t('ei.discount')}{a.reason?.trim() ? ` · ${a.reason.trim()}` : ''}</span>
							<span class="num">{money(a.charge ? totals.adjustments?.[i]?.amount : `-${totals.adjustments?.[i]?.amount ?? '0'}`, inv.currency)}</span>
						</div>
					{/each}
				{/if}
				<div class="row between detail"><span class="muted">{t('tot.subtotal')}</span><span class="num">{money(totals.tax_exclusive, inv.currency)}</span></div>
				{#each totals.breakdown as b (b.category + b.rate)}
					<div class="row between small detail">
						<span class="muted">{t('tot.vat_line', { label: tc('tax', b.category), amount: money(b.taxable, inv.currency) })}</span>
						<span class="num">{money(b.tax, inv.currency)}</span>
					</div>
				{/each}
				<div class="row between"><span class="muted">{t('tot.vat')}</span><span class="num">{money(totals.tax_total, inv.currency)}</span></div>
				<hr class="divider detail" style="margin: 4px 0" />
				<div class="row between total"><span>{t('tot.total')}</span><span class="num">{money(totals.tax_inclusive, inv.currency)}</span></div>
				{#if (mode === 'invoice' || mode === 'template') && inv.retention && Number(withheld) > 0}
					{#if inv.retention.vat === 'upfront'}
						<!-- Amounts of calc.ts carry exactly two decimals: their digits are cents. -->
						<div class="row between small"><span class="muted">{t('ret.held_row')}</span><span class="num">{money(`-${withheld}`, inv.currency)}</span></div>
						<div class="row between small"><span class="muted">{t('ret.payable_now')}</span><span class="num strong">{money(fmtCents(BigInt(totals.tax_inclusive.replace('.', '')) - BigInt(withheld.replace('.', ''))), inv.currency)}</span></div>
					{:else}
						<div class="row between small"><span class="muted">{t('ret.left_off_row')}</span><span class="num">{money(withheld, inv.currency)}</span></div>
					{/if}
				{/if}
			{/if}
			{#if inv.currency !== 'AED'}
				<div class="row between small"><span class="muted">{t('tot.aed_vat')}</span><span class="num">{flags[MARGIN] && (isCredit || inv.lines.some((l) => l.margin_sources?.length)) ? t('mg.on_issue') : money(flags[MARGIN] ? totals.margin_vat_aed : totals.tax_total_aed)}</span></div>
				<div class="row between small"><span class="muted">{t('tot.aed_total')}</span><span class="num">{money(totals.tax_inclusive_aed)}</span></div>
			{/if}
			<button type="submit" class="btn primary block" style="margin-top: 8px" disabled={busy}>{busy ? t('common.loading') : mode === 'quote' ? t('sq.save') : mode === 'order' ? t('so.save') : mode === 'template' ? t('common.save') : t('ed.save_draft')}</button>
		</div>
	</aside>
</form>

<Modal bind:open={newCustomerOpen} title={t('ed.new_customer')} wide>
	{#if newCustomerOpen}<CustomerForm {cid} onsaved={customerCreated} oncancel={() => (newCustomerOpen = false)} />{/if}
</Modal>

<style>
	.vat {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.sched {
		align-items: flex-end;
		gap: 8px;
	}
	.editor {
		display: grid;
		gap: var(--s3);
		grid-template-columns: minmax(0, 1fr);
	}
	@media (min-width: 1100px) {
		.editor {
			grid-template-columns: minmax(0, 1fr) 320px;
			align-items: start;
		}
		.side {
			position: sticky;
			top: var(--s3);
		}
	}
	/* On phones/tablets the totals stick to the bottom like a checkout bar. */
	@media (max-width: 1099px) {
		.side {
			position: sticky;
			bottom: calc(72px + env(safe-area-inset-bottom));
			z-index: 5;
		}
		.totals {
			box-shadow: 0 -8px 24px rgb(0 0 0 / 0.08);
			padding: 12px var(--s2);
		}
		.detail {
			display: none;
		}
	}
	@media (min-width: 640px) and (max-width: 1099px) {
		.side {
			bottom: var(--s2);
		}
	}
	.total {
		font-size: 1.15rem;
		font-weight: 650;
	}
	.cust {
		display: flex;
		gap: var(--s1);
		align-items: flex-end;
		flex-wrap: wrap;
	}
	.lines {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--s2);
	}
	.line {
		border: 1px solid var(--border);
		border-radius: var(--radius);
		padding: 12px;
		background: transparent;
	}
	.line-head {
		margin-block-end: 8px;
	}
	.line-grid {
		display: grid;
		gap: 10px;
		grid-template-columns: repeat(2, minmax(0, 1fr));
	}
	.line-grid .desc,
	.line-grid .wide,
	.line-grid .full {
		grid-column: 1 / -1;
	}
	/* Global: the dimension pickers' labels (a child component) look the same. */
	.line-grid :global(label:not(.check)) {
		font-size: 0.75rem;
		color: var(--muted);
		font-weight: 550;
	}
	@media (min-width: 720px) {
		.line-grid {
			grid-template-columns: 1fr 1fr 1.2fr 0.8fr 1.4fr;
		}
		.line-grid .wide {
			grid-column: span 2;
		}
	}
	.confirm {
		align-items: flex-start;
	}
	.line-lots,
	.line-extra {
		margin-block-start: 10px;
	}
	.line-extra .btn {
		margin-inline-start: 6px;
	}
	.sources {
		display: grid;
		gap: 4px;
		max-block-size: 220px;
		overflow-y: auto;
	}
	.origin {
		max-inline-size: 320px;
	}
	.scan {
		flex-wrap: nowrap;
		gap: 6px;
		min-width: min(100%, 22rem);
	}
	.flags {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
		gap: 0 var(--s2);
	}
	.more summary {
		cursor: pointer;
		min-height: 24px;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	/* A company without sales custom fields gets no empty card. */
	.custom:not(:has(fieldset)) {
		display: none;
	}
	.adj-grid {
		display: grid;
		gap: 10px;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 11rem), 1fr));
	}
	.adj-grid .wide {
		grid-column: 1 / -1;
	}
	.refs {
		display: grid;
		gap: 4px;
		max-block-size: 220px;
		overflow-y: auto;
	}
	.att {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		min-inline-size: 0;
	}
</style>
