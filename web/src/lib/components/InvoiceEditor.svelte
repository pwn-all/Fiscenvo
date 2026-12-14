<script lang="ts">
	import { onMount, untrack, type Snippet } from 'svelte';
	import { goto } from '$app/navigation';
	import { get, post, put } from '#lib/api.ts';
	import { computeTotals } from '#lib/calc.ts';
	import { addDays, money, today } from '#lib/format.ts';
	import { app, errorText, fieldErrors, level, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { clean, isDate, isDecimal, lineQuantity, type Code } from '#lib/validators.ts';
	import {
		CREDIT_REASONS,
		DEBIT_REASONS,
		CURRENCIES,
		EXEMPTION_CODES,
		ITEM_TYPES,
		PAYMENT_MEANS,
		RC_GOODS_TYPES,
		TAX_CATEGORIES,
		TX_FLAGS,
		UNIT_CODES,
		type Customer,
		type Emirate,
		type Invoice,
		type InvoiceInput,
		type Line
	} from '#lib/types.ts';
	import Field from './Field.svelte';
	import FxRate from './FxRate.svelte';
	import Modal from './Modal.svelte';
	import CustomerForm from './CustomerForm.svelte';
	import Icon from './Icon.svelte';
	import { trimLots, type Item } from '#lib/items.ts';
	import type { Locations, LookupMatch } from '#lib/inventory.ts';
	import LotsEditor from './LotsEditor.svelte';
	import CustomFields from './CustomFields.svelte';
	import type { ProjectList } from '#lib/projects.ts';
	import type { FixedAsset } from '#lib/ledger.ts';

	// `mode`: the same editor writes quotes and recurring-invoice templates; `onsave` then replaces
	// the invoice API call and `extra` adds a section (e.g. the schedule) under the dates.
	let {
		cid,
		invoice = null,
		kind = 'invoice',
		mode = 'invoice',
		onsave,
		extra
	}: {
		cid: string;
		invoice?: Invoice | null;
		kind?: 'invoice' | 'credit_note' | 'self_billed';
		mode?: 'invoice' | 'quote' | 'order' | 'template';
		onsave?: (input: InvoiceInput) => Promise<void>;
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
				'kind', 'customer_id', 'issue_date', 'due_date', 'supply_date', 'currency', 'exchange_rate',
				'transaction_flags', 'purchase_order', 'buyer_reference', 'period_start', 'period_end',
				'payment_means', 'credit_note', 'debit_note', 'lines', 'notes', 'terms', 'location_id', 'principal_id',
				'margin_confirmed', 'sales_order_id', 'deposit', 'custom_fields', 'emirate'
			];
			// A deep plain copy: `invoice` may be a reactive proxy, which structuredClone rejects.
			return $state.snapshot(Object.fromEntries(keys.map((k) => [k, invoice![k]]))) as unknown as InvoiceInput;
		}
		const issue = today();
		const terms = app.company?.profile.payment_terms_days ?? 30;
		return {
			kind,
			customer_id: new URLSearchParams(location.search).get('customer') ?? '', // dashboard "top customers"
			issue_date: issue,
			due_date: kind !== 'credit_note' && mode !== 'order' ? addDays(issue, terms) : undefined, // an order's is "deliver by"
			currency: 'AED',
			transaction_flags: '00000000',
			// We pay a self-billed invoice: a credit transfer would need the supplier's IBAN (ibr-192-ae).
			payment_means: kind === 'self_billed' ? '42' : '30',
			credit_note: kind === 'credit_note' ? { reason_code: 'DL8.61.1.C' } : undefined,
			lines: [emptyLine()],
			custom_fields: {}
		};
	}

	let inv = $state<InvoiceInput>(initial());
	let customers = $state<Customer[]>([]);
	const consumerBuyer = $derived.by(() => {
		const c = customers.find((x) => x.id === inv.customer_id);
		return !!c && c.kind === 'individual' && !c.trn && !c.tin && !c.peppol_endpoint && inv.transaction_flags?.[1] !== '1';
	});
	let catalogue = $state<Item[]>([]);
	let locs = $state<Locations | null>(null);
	let projects = $state<{ id: string; name: string; active: boolean }[]>([]);
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	let newCustomerOpen = $state(false);
	let dueAuto = untrack(() => !invoice && mode !== 'order');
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
				if (a) inv.lines = [{ ...emptyLine(), description: t('lg.assets.sale_line', { name: a.name }), item_type: 'G', unit_code: 'H87', asset_id: a.id }];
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
		try {
			customers = (await get<Customer[]>(`/api/companies/${cid}/customers`)).sort((a, b) => a.name.localeCompare(b.name));
		} catch (e) {
			error = errorText(e);
		}
	});

	/** Fills a line from a catalogue item; the price only when the currencies match. */
	function pickItem(line: Line, id: string) {
		const item = catalogue.find((x) => x.id === id);
		if (!item) {
			line.item_id = undefined;
			return;
		}
		if (line.item_id !== item.id) line.lots = [];
		line.item_id = item.id;
		line.name = item.name;
		line.description = item.description || item.name;
		line.item_type = item.item_type;
		line.unit_code = item.unit_code;
		// A margin-scheme line stays in N with its purchase price; a self-billed one is never AE (we buy).
		if (!flags[MARGIN] && !(selfBilled && item.tax_category === 'AE')) {
			line.tax_category = item.tax_category;
			line.exemption_code = item.tax_category === 'E' ? item.exemption_code : undefined;
		}
		line.hs_code = item.item_type === 'S' ? undefined : item.hs_code;
		if (item.currency === inv.currency) line.unit_price = item.price;
		onCategory(line);
	}

	const totals = $derived(computeTotals(inv.lines, [], inv.exchange_rate, inv.currency));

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
		let m: Pick<LookupMatch, 'item_id' | 'lot'> | undefined;
		try {
			m = (await get<{ matches: LookupMatch[] }>(`/api/companies/${cid}/stock/lookup?code=${encodeURIComponent(raw)}`)).matches[0];
		} catch {
			// No stock access: the catalogue's own barcodes and SKUs still work.
			const it = catalogue.find((x) => x.barcode === raw || x.sku === raw);
			m = it && { item_id: it.id, lot: null };
		}
		if (!m || !catalogue.some((x) => x.id === m!.item_id)) return void toast(t('pos.not_found', { code: raw }), 'err');
		const { item_id, lot } = m;
		code = '';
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
			if (lots.length > Number(line.quantity)) line.quantity = String(lots.length);
			return;
		}
		if (!fresh) line.quantity = String(Number(line.quantity) + 1);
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
	const askLocation = $derived(
		(locs?.locations.filter((l) => !l.archived).length ?? 0) > 1 && inv.lines.some((l) => catalogue.find((i) => i.id === l.item_id)?.track_stock)
	);
	const flags = $derived(inv.transaction_flags.split('').map((c) => c === '1'));
	// Margin scheme (3) and agent billing (6) have their own section; a self-billed invoice may only be a summary
	// or a continuous supply.
	const MARGIN = 2;
	const AGENT = 5;
	const generalFlags = $derived(TX_FLAGS.map((f, i) => ({ f, i })).filter(({ i }) => (selfBilled ? i === 3 || i === 4 : i !== MARGIN && i !== AGENT)));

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

	function onIssueDate() {
		if (dueAuto && !isCredit && isDate(inv.issue_date)) {
			inv.due_date = addDays(inv.issue_date, app.company?.profile.payment_terms_days ?? 30);
		}
	}

	function onCategory(line: Line) {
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
			supply_date:
				inv.supply_date && (!isDate(inv.supply_date) || inv.supply_date >= inv.issue_date) ? 'invalid_date' : null,
			currency: /^[A-Z]{3}$/.test(inv.currency) ? null : 'invalid',
			exchange_rate: inv.currency !== 'AED' ? decimal(inv.exchange_rate, 6) : null,
			period_start: flags[3] && !inv.period_start ? 'required' : null,
			period_end: flags[3] && !inv.period_end ? 'required' : null,
			lines: inv.lines.length ? null : 'min_one_line',
			principal_id: flags[AGENT] && !inv.principal_id ? 'required' : null
		};
		if (isCredit && inv.credit_note) {
			e['credit_note.original_number'] =
				inv.credit_note.reason_code !== 'VD' && !inv.credit_note.original_number?.trim() ? 'required' : null;
		}
		if (isDebit && inv.debit_note) {
			e['debit_note.original_number'] = inv.debit_note.original_number?.trim() ? null : 'required';
			e['debit_note.original_issue_date'] = isDate(inv.debit_note.original_issue_date ?? '') ? null : 'invalid_date';
		}
		inv.lines.forEach((l, i) => {
			const p = `lines.${i}.`;
			e[p + 'description'] = l.description.trim() ? null : 'required';
			e[p + 'quantity'] = lineQuantity(l.quantity, !!l.deposit_id);
			e[p + 'unit_price'] = decimal(l.unit_price, 4);
			e[p + 'discount_percent'] =
				decimal(l.discount_percent, 4, false) ?? (Number(l.discount_percent ?? 0) > 100 ? 'out_of_range' : null);
			// PINT AE asks goods for an HS code; a consumer's simplified tax invoice is no e-invoice (docs/POS.md).
			e[p + 'hs_code'] = l.item_type !== 'S' && !l.hs_code?.trim() && !consumerBuyer ? 'required' : null;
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
			due_date: opt(inv.due_date),
			exchange_rate: inv.currency === 'AED' ? undefined : opt(inv.exchange_rate),
			purchase_order: opt(inv.purchase_order),
			buyer_reference: opt(inv.buyer_reference),
			period_start: opt(inv.period_start),
			period_end: opt(inv.period_end),
			notes: opt(inv.notes),
			terms: opt(inv.terms),
			credit_note: isCredit && inv.credit_note
				? { ...inv.credit_note, original_number: opt(inv.credit_note.original_number), original_issue_date: opt(inv.credit_note.original_issue_date), reason: opt(inv.credit_note.reason) }
				: undefined,
			debit_note: isDebit && inv.debit_note
				? { ...inv.debit_note, original_number: opt(inv.debit_note.original_number), original_issue_date: opt(inv.debit_note.original_issue_date), reason: opt(inv.debit_note.reason) }
				: undefined,
			// A credit or debit note counts in the period of its own date (Decree-Law Art. 62(1), 63).
			supply_date: isDebit || isCredit ? undefined : opt(inv.supply_date),
			emirate: inv.emirate || undefined,
			lines: inv.lines.map((l) => ({
				...l,
				description: l.description.trim(),
				name: opt(l.name),
				hs_code: l.item_type === 'S' ? undefined : opt(l.hs_code),
				quantity: l.quantity.trim(),
				unit_price: l.unit_price.trim(),
				discount_percent: opt(l.discount_percent),
				gtin: opt(l.gtin),
				purchase_price: l.tax_category === 'N' ? opt(l.purchase_price) : undefined,
				lots: withLots(l) && l.lots?.length ? trimLots(l.lots, l.quantity) : undefined
			})),
			principal_id: flags[AGENT] ? inv.principal_id || undefined : undefined,
			// A self-billed invoice is the supplier's document: the company's sales fields are not on it.
			custom_fields: inv.kind === 'self_billed' ? {} : inv.custom_fields
		};
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) {
			error = t('common.fix_errors');
			return;
		}
		busy = true;
		error = '';
		try {
			if (onsave) await onsave(payload());
			else {
				// Against the version loaded: another member's save since is refused (409), not overwritten.
				const saved = invoice
					? await put<Invoice>(`/api/companies/${cid}/invoices/${invoice.id}`, { ...payload(), updated_at: invoice.updated_at })
					: await post<Invoice>(`/api/companies/${cid}/invoices`, payload());
				toast(t('ed.saved'));
				await goto(`/c/${cid}/invoices/${saved.id}`);
			}
		} catch (err) {
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	function customerCreated(c: Customer) {
		customers = [...customers, c].sort((a, b) => a.name.localeCompare(b.name));
		inv.customer_id = c.id;
		newCustomerOpen = false;
	}

	const opts = <T extends string>(values: readonly T[], prefix: string) => values.map((v) => ({ value: v, label: tc(prefix, v) }));
	const currencyOpts = CURRENCIES.map((c) => ({ value: c, label: c }));
	const lineErr = (i: number, f: string) => errors[`lines.${i}.${f}`];
</script>

<form class="editor" onsubmit={save} novalidate>
	<div class="main stack loose">
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

		<section class="card stack">
			<div class="cust">
				<div class="grow">
					<Field
						id="inv-customer"
						label={selfBilled ? t('sb.supplier') : t('ed.customer')}
						bind:value={inv.customer_id}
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
				<Field id="inv-issue" label={mode === 'template' ? t('rec.start') : t('ed.issue_date')} type="date" bind:value={inv.issue_date} error={errors.issue_date} oninput={onIssueDate} />
				{#if !isCredit && mode !== 'template'}
					<Field id="inv-due" label={mode === 'quote' ? t('sq.valid_until') : mode === 'order' ? t('so.deliver_by') : t('ed.due_date')} type="date" bind:value={inv.due_date} error={errors.due_date} oninput={() => (dueAuto = false)} />
				{/if}
				{#if mode === 'invoice' && !isDebit && !isCredit}
					<Field id="inv-supply" label={t('ed.supply_date')} type="date" bind:value={inv.supply_date} optional hint={t('ed.supply_hint')} error={errors.supply_date} />
				{/if}
				<Field id="inv-currency" label={t('ed.currency')} bind:value={inv.currency} options={currencyOpts} error={errors.currency} />
				{#if inv.currency !== 'AED'}
					{#if isCredit}
						<Field id="inv-fx" label={t('ed.exchange_rate')} bind:value={inv.exchange_rate} inputmode="decimal" dir="ltr" hint={t('ed.exchange_hint', { cur: inv.currency })} error={errors.exchange_rate} />
					{:else}
						<!-- The Central Bank's rate on the date of supply (docs/FX-RATES.md); a credit note keeps its invoice's. -->
						<FxRate {cid} id="inv-fx" label={t('ed.exchange_rate')} currency={inv.currency} date={inv.supply_date || inv.issue_date} bind:value={inv.exchange_rate} error={errors.exchange_rate} />
					{/if}
				{/if}
				<Field id="inv-pm" label={t('ed.payment_means')} bind:value={inv.payment_means} options={opts(PAYMENT_MEANS, 'pm')} />
				{#if askLocation}
					<Field
						id="inv-loc"
						label={isCredit ? t('stk.return_location') : mode === 'order' ? t('so.ships_from') : t('stk.sale_location')}
						bind:value={inv.location_id}
						options={locs!.locations.filter((l) => !l.archived || l.id === inv.location_id).map((l) => ({ value: l.id, label: l.name || t('stk.main') }))}
						error={errors.location_id}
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
						optional={inv.credit_note.reason_code === 'VD'}
						dir="ltr"
						error={errors['credit_note.original_number']}
					/>
					<Field id="cn-date" label={t('cn.original_date')} type="date" bind:value={inv.credit_note.original_issue_date} optional error={errors['credit_note.original_issue_date']} />
				</div>
				<Field id="cn-text" label={t('cn.reason')} bind:value={inv.credit_note.reason} optional />
			</section>
		{/if}

		{#if isDebit && inv.debit_note}
			<section class="card stack">
				<h2>{t('dn.section')}</h2>
				<p class="small muted">{t('dn.hint')}</p>
				<div class="grid c3">
					<Field id="dn-reason" label={t('dn.reason_code')} bind:value={inv.debit_note.reason_code} options={opts(DEBIT_REASONS, 'cr')} />
					<Field id="dn-number" label={t('dn.original_number')} bind:value={inv.debit_note.original_number} dir="ltr" error={errors['debit_note.original_number']} />
					<Field id="dn-date" label={t('dn.original_date')} type="date" bind:value={inv.debit_note.original_issue_date} error={errors['debit_note.original_issue_date']} />
				</div>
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
									onchange={() => line.lots?.length && (line.lots = trimLots(line.lots, line.quantity))}
								/>
								{#if lineErr(i, 'quantity')}<span class="err">{tc('v', lineErr(i, 'quantity'))}</span>{/if}
							</div>
							<div class="field">
								<label for="l{i}-unit">{t('line.unit')}</label>
								<select id="l{i}-unit" bind:value={line.unit_code}>
									{#each UNIT_CODES as u (u)}<option value={u}>{tc('unit', u)}</option>{/each}
								</select>
							</div>
							<div class="field">
								<label for="l{i}-price">{t('line.unit_price')}</label>
								<input id="l{i}-price" bind:value={line.unit_price} inputmode="decimal" dir="ltr" placeholder="0.00" aria-invalid={!!lineErr(i, 'unit_price')} />
								{#if lineErr(i, 'unit_price')}<span class="err">{tc('v', lineErr(i, 'unit_price'))}</span>{/if}
							</div>
							<div class="field">
								<label for="l{i}-disc">{t('line.discount')}</label>
								<input id="l{i}-disc" bind:value={line.discount_percent} inputmode="decimal" dir="ltr" placeholder="0" aria-invalid={!!lineErr(i, 'discount_percent')} />
								{#if lineErr(i, 'discount_percent')}<span class="err">{tc('v', lineErr(i, 'discount_percent'))}</span>{/if}
							</div>
							{#if line.tax_category === 'N'}
								<div class="field">
									<label for="l{i}-cost">{t('mg.purchase_price')}</label>
									<input id="l{i}-cost" bind:value={line.purchase_price} inputmode="decimal" dir="ltr" placeholder="0.00" title={t('mg.purchase_hint')} aria-invalid={!!lineErr(i, 'purchase_price')} />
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
								<select id="l{i}-type" bind:value={line.item_type}>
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
							{#if line.item_type !== 'S'}
								<div class="field">
									<label for="l{i}-hs">{t('line.hs_code')}</label>
									<input id="l{i}-hs" bind:value={line.hs_code} inputmode="numeric" dir="ltr" aria-invalid={!!lineErr(i, 'hs_code')} />
									{#if lineErr(i, 'hs_code')}<span class="err">{tc('v', lineErr(i, 'hs_code'))}</span>{/if}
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
									bind:value={() => line.lots ?? [], (v) => (line.lots = v)}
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

		{#if inv.kind !== 'self_billed'}
			<section class="card"><CustomFields {cid} record="sales" bind:values={inv.custom_fields} {errors} fresh={!invoice} idp="inv-cf" /></section>
		{/if}

		<details class="card more">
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
				{#if flags[3]}
					<div class="grid c2">
						<Field id="inv-ps" label={t('ed.period_start')} type="date" bind:value={inv.period_start} error={errors.period_start} />
						<Field id="inv-pe" label={t('ed.period_end')} type="date" bind:value={inv.period_end} error={errors.period_end} />
					</div>
				{/if}
				<div class="grid c2">
					<Field id="inv-po" label={t('ed.po')} bind:value={inv.purchase_order} optional dir="ltr" />
					<Field id="inv-br" label={t('ed.buyer_ref')} bind:value={inv.buyer_reference} optional dir="ltr" />
				</div>
				<Field id="inv-terms" label={t('ed.terms')} bind:value={inv.terms} optional />
				<Field id="inv-notes" label={t('ed.notes')} type="textarea" bind:value={inv.notes} optional rows={3} />
			</div>
		</details>
	</div>

	<aside class="side">
		<div class="card totals stack tight" aria-live="polite">
			{#if flags[MARGIN]}
				<!-- The buyer sees only the total (Executive Regulation Art. 29(7)); the VAT on the margin is ours to pay. -->
				<div class="row between small"><span class="muted">{t('mg.vat')}</span><span class="num">{money(totals.margin_vat, inv.currency)}</span></div>
				<hr class="divider detail" style="margin: 4px 0" />
				<div class="row between total"><span>{t('p.total_margin')}</span><span class="num">{money(totals.tax_inclusive, inv.currency)}</span></div>
			{:else}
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
			{/if}
			{#if inv.currency !== 'AED'}
				<div class="row between small"><span class="muted">{t('tot.aed_vat')}</span><span class="num">{money(flags[MARGIN] ? totals.margin_vat_aed : totals.tax_total_aed)}</span></div>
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
	.line-grid .wide {
		grid-column: 1 / -1;
	}
	.line-grid label {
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
	.line-lots {
		margin-block-start: 10px;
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
</style>
