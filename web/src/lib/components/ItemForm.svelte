<script lang="ts">
	// Create or edit a catalogue item. The server repeats every check.
	import { onMount } from 'svelte';
	import { wholeInput } from '#lib/calc.ts';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { app, errorText, fieldErrors, level } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { accountName } from '#lib/ledger.ts';
	import { clean, isDecimal, length } from '#lib/validators.ts';
	import { CURRENCIES, EXEMPTION_CODES, ITEM_TYPES, TAX_CATEGORIES, UNIT_CODES } from '#lib/types.ts';
	import { emptyItem, hsDigits, type Item, type ItemData, type Tracking } from '#lib/items.ts';
	import type { Supplier } from '#lib/purchasing.ts';
	import type { Locations } from '#lib/inventory.ts';
	import type { FileItem } from '#lib/files.ts';
	import { CONTENT_CATEGORIES, EXCISE_CATEGORIES, STAMP_CATEGORIES, type ExciseItem, type ExciseProfile } from '#lib/excise.ts';
	import Picker from './Picker.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import CustomFields from './CustomFields.svelte';
	import DimsPicker from './DimsPicker.svelte';

	const TRACKING: Tracking[] = ['none', 'batch', 'serial'];

	let {
		cid,
		item = null,
		onsaved,
		oncancel,
		onreload
	}: { cid: string; item?: Item | null; onsaved: (i: Item) => void; oncancel?: () => void; onreload?: () => Promise<unknown> } = $props();

	const initial = (): ItemData => {
		if (!item) return emptyItem(app.company?.profile.vat_registered ?? true);
		// Only the editable fields: the detail view also carries stock and movements (reactive proxies).
		const s = $state.snapshot(item);
		return {
			name: s.name,
			description: s.description,
			sku: s.sku,
			item_type: s.item_type,
			unit_code: s.unit_code,
			price: s.price,
			currency: s.currency,
			tax_category: s.tax_category,
			exemption_code: s.exemption_code,
			hs_code: s.hs_code,
			service_code: s.service_code,
			cost: s.cost,
			track_stock: s.track_stock,
			reorder_level: s.reorder_level,
			reorder_quantity: s.reorder_quantity,
			reorder: s.reorder ?? [],
			supplier: s.supplier,
			excise: s.excise,
			archived: s.archived,
			category: s.category,
			barcode: s.barcode,
			tracking: s.tracking ?? 'none',
			components: s.components ?? [],
			weight: s.weight ?? '',
			tourist_refund_excluded: !!s.tourist_refund_excluded,
			custom_fields: { ...s.custom_fields },
			sales_account: s.sales_account ?? null,
			purchase_account: s.purchase_account ?? null,
			dims: { ...s.dims }
		};
	};
	let d = $state<ItemData>(initial());
	// The version the form starts from: a stock movement beside it brings the item again, with what others saved meanwhile.
	// svelte-ignore state_referenced_locally
	const version = item?.updated_at;
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	let locs = $state<Locations | null>(null);
	// svelte-ignore state_referenced_locally
	let lead = $state(String(item?.lead_time_days ?? ''));
	// svelte-ignore state_referenced_locally
	let safety = $state(String(item?.safety_days ?? ''));
	let suppliers = $state<Supplier[]>([]);
	let excise = $state<ExciseProfile | null>(null);
	let reports = $state<FileItem[]>([]);
	let catalogue = $state<Item[]>([]);
	// The chart's income and expense accounts (B116), for members who keep the books.
	let ledgerAccounts = $state<{ code: string; name: string; type: string }[]>([]);
	// svelte-ignore state_referenced_locally
	let isExcise = $state(!!d.excise);
	// svelte-ignore state_referenced_locally
	let x = $state<ExciseItem>(d.excise ?? { category: 'cigarettes', retail_price: '', stamps: true });
	// svelte-ignore state_referenced_locally
	let supplierName = $state(d.supplier?.name ?? '');
	// svelte-ignore state_referenced_locally
	let supplierEmail = $state(d.supplier?.email ?? '');

	onMount(() => {
		get<Locations>(`/api/companies/${cid}/stock/locations`).then((l) => (locs = l), () => {});
		get<Supplier[]>(`/api/companies/${cid}/purchase-orders/suppliers`).then((x) => (suppliers = x), () => {});
		get<ExciseProfile>(`/api/companies/${cid}/excise/settings`).then((p) => (excise = p), () => {});
		get<Item[]>(`/api/companies/${cid}/items`).then((x) => (catalogue = x), () => {});
		if (level('accounting') !== 'none')
			get<{ code: string; name: string; type: string }[]>(`/api/companies/${cid}/ledger/accounts`).then((x) => (ledgerAccounts = x), () => {});
	});
	const many = $derived((locs?.locations.length ?? 0) > 1);

	/** The preferred supplier: left as it is, it keeps what the item holds of it; a known one brings its TRN, country and address. */
	function preferred(): Supplier | null {
		const name = supplierName.trim();
		if (!name) return null;
		const known = (d.supplier?.name === name ? d.supplier : null) ?? suppliers.find((x) => x.name.toLowerCase() === name.toLowerCase());
		return { ...(known ?? { country: 'AE' }), name, email: supplierEmail.trim() || known?.email || null };
	}
	function supplierPicked() {
		const known = suppliers.find((x) => x.name.toLowerCase() === supplierName.trim().toLowerCase());
		if (known?.email && !supplierEmail.trim()) supplierEmail = known.email;
	}

	const dec = (v: string | null | undefined) => (!v?.trim() ? null : isDecimal(v, 4) ? null : 'invalid_decimal');
	const showExcise = $derived(d.item_type !== 'S' && (!!excise?.registered || !!item?.excise));
	const drink = $derived(x.category === 'sweetened' || x.category === 'carbonated');
	// A lower sugar band needs the FTA-accepted laboratory report, kept in Files (CD 197/2025 Art. 13(4)).
	$effect(() => {
		if (isExcise && drink)
			get<FileItem[]>(`/api/companies/${cid}/files?all=true`).then(
				(list) => (reports = list),
				() => {}
			);
	});
	const categoryOpts = EXCISE_CATEGORIES.map((c) => ({ value: c, label: tc('ex.cat', c), hint: tc('ex.cath', c) }));
	function pickCategory(c: string) {
		x.category = c as ExciseItem['category'];
		x.stamps = STAMP_CATEGORIES.includes(x.category) && (c === 'cigarettes' || x.stamps);
	}
	const opt = (v?: string | null) => (v && v.trim() ? v.trim() : undefined);

	// Kits and bills of materials: stock items, never excise goods (their tax events are per item); a kit's
	// components carry no batches or serials, since selling the kit picks them without asking.
	const kitExcise = $derived(isExcise && showExcise);
	const componentOpts = $derived(
		catalogue
			.filter((c) => c.track_stock && !c.excise && !c.archived && c.id !== item?.id && (d.track_stock || !c.tracking || c.tracking === 'none'))
			.map((c) => ({ value: c.id, label: `${c.name}${c.sku ? ` · ${c.sku}` : ''} (${tc('unit', c.unit_code)})` }))
	);
	const trackingOpts = $derived(TRACKING.map((v) => ({ value: v, label: t(`lot.tr.${v}`), hint: t(`lot.trh.${v}`) })));

	function validate() {
		const hs = hsDigits(d.hs_code);
		return clean({
			name: length(d.name, 1, 200),
			sku: length(d.sku, 1, 64, false),
			category: length(d.category, 1, 60, false),
			barcode: d.barcode?.trim() && !/^[\x21-\x7e]{1,64}$/.test(d.barcode.trim()) ? 'invalid' : null,
			price: dec(d.price),
			cost: dec(d.cost),
			lead: lead && !wholeInput(lead, 9999) ? 'out_of_range' : null,
			safety: safety && !wholeInput(safety, 9999) ? 'out_of_range' : null,
			reorder_level: dec(d.reorder_level),
			reorder_quantity: dec(d.reorder_quantity),
			...Object.fromEntries((d.item_type !== 'S' && d.track_stock ? (d.reorder ?? []) : []).flatMap((r, i) => [[`reorder.${i}.location_id`, r.location_id ? null : 'required'], [`reorder.${i}.level`, dec(r.level) ?? (r.level?.trim() ? null : 'required')], [`reorder.${i}.quantity`, dec(r.quantity)]])),
			hs_code: hs && !/^\d{4,12}$/.test(hs) ? 'invalid' : null,
			weight: dec(d.weight),
			...Object.fromEntries(
				(d.components ?? []).flatMap((c, i) => [
					[`components.${i}.item_id`, c.item_id ? null : 'required'],
					[`components.${i}.quantity`, !c.quantity?.trim() ? 'required' : isDecimal(c.quantity, 4) && Number(c.quantity) > 0 ? null : 'invalid_decimal']
				])
			),
			exemption_code: d.tax_category === 'E' && !d.exemption_code ? 'required' : null,
			...(isExcise && showExcise
				? {
						'excise.retail_price': !x.retail_price?.trim() ? 'required' : dec(x.retail_price),
						'excise.standard_price': dec(x.standard_price),
						'excise.content': CONTENT_CATEGORIES.includes(x.category) && !x.content?.trim() ? 'required' : dec(x.content),
						'excise.volume_l': drink && !x.volume_l?.trim() ? 'required' : dec(x.volume_l),
						'excise.sugar_g': dec(x.sugar_g)
					}
				: {})
		});
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) return;
		const goods = d.item_type !== 'S';
		const body: ItemData = {
			...d,
			name: d.name.trim(),
			description: opt(d.description),
			sku: opt(d.sku),
			category: opt(d.category),
			barcode: opt(d.barcode),
			price: d.price?.trim() || '0',
			hs_code: goods ? hsDigits(d.hs_code) || undefined : undefined,
			service_code: d.item_type === 'G' ? undefined : opt(d.service_code),
			cost: opt(d.cost),
			exemption_code: d.tax_category === 'E' ? d.exemption_code : undefined,
			track_stock: goods && d.track_stock,
			lead_time_days: goods && d.track_stock && lead ? Number(wholeInput(lead, 9999)) : undefined,
			safety_days: goods && d.track_stock && safety ? Number(wholeInput(safety, 9999)) : undefined,
			reorder_level: goods && d.track_stock ? opt(d.reorder_level) : undefined,
			reorder_quantity: goods && d.track_stock ? opt(d.reorder_quantity) : undefined,
			reorder: goods && d.track_stock ? (d.reorder ?? []).map((r) => ({ ...r, level: r.level.trim(), quantity: opt(r.quantity) })) : [],
			tracking: goods && d.track_stock ? (d.tracking ?? 'none') : 'none',
			components: goods && !kitExcise ? (d.components ?? []).map((c) => ({ item_id: c.item_id, quantity: c.quantity.trim() })) : [],
			weight: goods ? (opt(d.weight) ?? null) : null,
			tourist_refund_excluded: goods && !!d.tourist_refund_excluded,
			supplier: preferred(),
			excise:
				goods && isExcise && showExcise
					? {
							category: x.category,
							retail_price: x.retail_price.trim(),
							standard_price: opt(x.standard_price ?? undefined) ?? null,
							content: CONTENT_CATEGORIES.includes(x.category) ? (opt(x.content ?? undefined) ?? null) : null,
							volume_l: drink ? (opt(x.volume_l ?? undefined) ?? null) : null,
							sugar_g: drink ? (opt(x.sugar_g ?? undefined) ?? null) : null,
							lab_report: drink ? x.lab_report : null,
							stamps: x.stamps
						}
					: null
		};
		// Excise goods track stock: their excise events are stock movements.
		if (body.excise) body.track_stock = true;
		busy = true;
		error = '';
		try {
			// An edit names the version it started from: a change someone saved meanwhile is refused, not overwritten.
			const edit = item && { ...body, updated_at: version };
			onsaved(item ? await put<Item>(`/api/companies/${cid}/items/${item.id}`, edit) : await post<Item>(`/api/companies/${cid}/items`, body));
		} catch (err) {
			if (item && onreload && (await changedMeanwhile(err, onreload))) return;
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="stack loose" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	<div class="grid c2">
		<div class="span2"><Field id="it-name" label={t('items.name')} bind:value={d.name} maxlength={200} error={errors.name} /></div>
		<Field id="it-type" label={t('items.type')} bind:value={d.item_type} options={ITEM_TYPES.map((v) => ({ value: v, label: tc('item', v) }))} error={errors.item_type} />
		<Field id="it-sku" label={t('items.sku')} bind:value={d.sku} optional dir="ltr" maxlength={64} error={errors.sku} />
		<Field id="it-price" label={t('items.price')} bind:value={d.price} inputmode="decimal" dir="ltr" placeholder="0.00" error={errors.price} />
		<div class="grid c2 tight">
			<Field id="it-currency" label={t('items.currency')} bind:value={d.currency} options={CURRENCIES.map((c) => ({ value: c, label: c }))} />
			<Field id="it-unit" label={t('items.unit')} bind:value={d.unit_code} options={UNIT_CODES.map((u) => ({ value: u, label: tc('unit', u) }))} error={errors.unit_code} />
		</div>
		<Field id="it-tax" label={t('items.vat')} bind:value={d.tax_category} options={TAX_CATEGORIES.map((c) => ({ value: c, label: tc('tax', c) }))} error={errors.tax_category} />
		{#if d.tax_category === 'E'}
			<Field id="it-ex" label={t('items.exemption')} bind:value={d.exemption_code} options={EXEMPTION_CODES.map((c) => ({ value: c, label: tc('ex', c) }))} error={errors.exemption_code} />
		{/if}
		{#if d.item_type !== 'S'}
			<Field id="it-hs" label={t('items.hs_code')} bind:value={d.hs_code} optional inputmode="numeric" dir="ltr" hint={t('items.hs_hint')} error={errors.hs_code} />
		{/if}
		{#if d.item_type !== 'G'}
			<Field id="it-sac" field="service_code" label={t('pv.service_code')} bind:value={d.service_code} optional dir="ltr" maxlength={50} hint={t('pv.service_code_hint')} error={errors.service_code} />
		{/if}
		<div class="span2">
			<Field id="it-desc" label={t('items.description')} type="textarea" rows={2} bind:value={d.description} optional maxlength={1000} hint={t('items.description_hint')} error={errors.description} />
		</div>
		<Field id="it-cost" label={t('items.cost')} bind:value={d.cost} optional inputmode="decimal" dir="ltr" hint={t('items.cost_hint')} error={errors.cost} />
		<Field id="it-category" label={t('items.category')} bind:value={d.category} optional maxlength={60} hint={t('items.category_hint')} error={errors.category} />
		<Field id="it-barcode" label={t('items.barcode')} bind:value={d.barcode} optional dir="ltr" maxlength={64} hint={t('items.barcode_hint')} error={errors.barcode} />
		{#if d.item_type !== 'S'}
			<Field id="it-weight" label={t('lot.weight')} bind:value={d.weight} optional inputmode="decimal" dir="ltr" hint={t('lot.weight_hint')} error={errors.weight} />
		{/if}
		{#if ledgerAccounts.length}
			<Field id="it-sales-account" label={t('dim.sales_account')} bind:value={() => d.sales_account ?? '', (v) => (d.sales_account = v || null)} options={[{ value: '', label: t('dim.account_default') }, ...ledgerAccounts.filter((a) => a.type === 'income' && a.code !== '4000').map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))]} error={errors.sales_account} />
			<Field id="it-purchase-account" label={t('dim.purchase_account')} bind:value={() => d.purchase_account ?? '', (v) => (d.purchase_account = v || null)} options={[{ value: '', label: t('dim.purchase_default') }, ...ledgerAccounts.filter((a) => a.type === 'expense').map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))]} hint={t('dim.accounts_hint')} error={errors.purchase_account} />
		{/if}
		<DimsPicker {cid} id="it-dims" bind:value={d.dims} error={errors.dims} />
	</div>

	{#if d.item_type !== 'S'}
		<label class="check">
			<input type="checkbox" bind:checked={d.tourist_refund_excluded} />
			<span class="stack tiny"><span>{t('tf.excluded')}</span><span class="hint">{t('tf.excluded_hint')}</span></span>
		</label>
		<fieldset class="stack tight">
			<label class="check">
				<input type="checkbox" bind:checked={d.track_stock} />
				<span class="stack tiny"><span>{t('items.track_stock')}</span><span class="hint">{t('items.track_hint')}</span></span>
			</label>
			{#if errors.track_stock}<span class="err" role="alert">{tc('v', errors.track_stock)}</span>{/if}
			{#if d.track_stock}
				<Picker id="it-tracking" label={t('lot.tracking')} value={d.tracking ?? 'none'} options={trackingOpts} onchange={(v) => (d.tracking = v as Tracking)} error={errors.tracking} />
				<div class="grid c2">
					<Field id="it-lead" label={t('fa.lead')} bind:value={lead} optional inputmode="numeric" dir="ltr" error={errors.lead} placeholder={String(preferred()?.lead_time_days ?? '')} />
					<Field id="it-safety" label={t('fa.safety')} bind:value={safety} optional inputmode="numeric" dir="ltr" error={errors.safety} placeholder={String(preferred()?.safety_days ?? '')} />
					<Field id="it-reorder" label={t('items.reorder_level')} bind:value={d.reorder_level} optional inputmode="decimal" dir="ltr" error={errors.reorder_level} hint={d.reorder?.length ? t('stk.overall_replaced') : undefined} />
					<Field id="it-reorder-qty" label={t('stk.reorder_quantity')} bind:value={d.reorder_quantity} optional inputmode="decimal" dir="ltr" hint={t('stk.reorder_quantity_hint')} error={errors.reorder_quantity} />
				</div>
				{#if many}
					<div class="stack tight">
						<span class="small muted">{t('stk.reorder_by_location')}</span>
						{#each d.reorder ?? [] as r, i (i)}
							<div class="row rule">
								<div class="grow">
									<Field id="it-rl-{i}" field={`reorder.${i}.location_id`} label={t('stk.location')} bind:value={r.location_id} options={locs!.locations.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))} error={errors[`reorder.${i}.location_id`]} />
								</div>
								<div class="num-in"><Field id="it-rv-{i}" field={`reorder.${i}.level`} label={t('stk.reorder_point')} bind:value={r.level} inputmode="decimal" dir="ltr" error={errors[`reorder.${i}.level`]} /></div>
								<div class="num-in"><Field id="it-rq-{i}" field={`reorder.${i}.quantity`} label={t('stk.reorder_quantity')} bind:value={r.quantity} optional inputmode="decimal" dir="ltr" error={errors[`reorder.${i}.quantity`]} /></div>
								<button type="button" class="btn ghost sm" aria-label={t('stk.remove_line')} onclick={() => d.reorder!.splice(i, 1)}><Icon name="trash" size={16} /></button>
							</div>
						{/each}
						<div>
							<button type="button" class="btn sm" onclick={() => (d.reorder = [...(d.reorder ?? []), { location_id: locs!.locations.find((l) => !d.reorder?.some((x) => x.location_id === l.id))?.id ?? '', level: '' }])}>
								<Icon name="plus" size={16} />{t('stk.add_rule')}
							</button>
						</div>
					</div>
				{/if}
			{/if}
		</fieldset>
		<fieldset class="stack tight">
			<legend class="small muted">{t(d.track_stock ? 'lot.bom' : 'lot.kit')}</legend>
			{#if kitExcise}
				<span class="hint">{t('lot.no_excise_kit')}</span>
			{:else}
				<span class="hint">{t(d.track_stock ? 'lot.bom_hint' : 'lot.kit_hint')}</span>
				{#each d.components ?? [] as c, i (i)}
					<div class="row rule">
						<div class="grow">
							<Field id="it-comp-{i}" label={t('lot.component')} bind:value={c.item_id} options={[{ value: '', label: '—' }, ...componentOpts]} error={errors[`components.${i}.item_id`]} />
						</div>
						<div class="num-in"><Field id="it-cq-{i}" field={`components.${i}.quantity`} label={t('lot.per_unit')} bind:value={c.quantity} inputmode="decimal" dir="ltr" error={errors[`components.${i}.quantity`]} /></div>
						<button type="button" class="btn ghost sm" aria-label={t('stk.remove_line')} onclick={() => d.components!.splice(i, 1)}><Icon name="trash" size={16} /></button>
					</div>
				{/each}
				{#if errors.components}<span class="err" role="alert">{tc('v', errors.components)}</span>{/if}
				<div>
					<button type="button" class="btn sm" onclick={() => (d.components = [...(d.components ?? []), { item_id: '', quantity: '1' }])}><Icon name="plus" size={16} />{t('lot.add_component')}</button>
				</div>
			{/if}
		</fieldset>
		<fieldset class="stack tight">
			<legend class="small muted">{t('stk.supplier')}</legend>
			<div class="grid c2">
				<div class="field">
					<label for="it-sup">{t('stk.supplier_name')} <span class="opt">({t('common.optional')})</span></label>
					<input id="it-sup" list="it-suppliers" autocomplete="off" maxlength="200" bind:value={supplierName} onchange={supplierPicked} aria-invalid={!!errors['supplier.name']} />
					<datalist id="it-suppliers">{#each suppliers as x (x.trn ?? x.name)}<option value={x.name}></option>{/each}</datalist>
				</div>
				<Field id="it-sup-email" label={t('stk.supplier_email')} type="email" bind:value={supplierEmail} optional dir="ltr" error={errors['supplier.email']} />
			</div>
			<span class="hint">{t('stk.supplier_hint')}</span>
		</fieldset>
		{#if showExcise}
			<fieldset class="stack tight">
				<legend class="small muted">{t('ex.item_legend')}</legend>
				<label class="check">
					<input type="checkbox" bind:checked={isExcise} />
					<span class="stack tiny"><span>{t('ex.item_is')}</span><span class="hint">{t('ex.item_hint')}</span></span>
				</label>
				{#if isExcise}
					<Picker id="it-ex-cat" label={t('ex.category')} value={x.category} options={categoryOpts} onchange={pickCategory} error={errors['excise.category']} />
					<div class="grid c2">
						<Field id="it-ex-drp" label={t('ex.retail_price')} bind:value={x.retail_price} inputmode="decimal" dir="ltr" hint={t('ex.retail_price_hint')} error={errors['excise.retail_price']} />
						<Field id="it-ex-std" label={t('ex.standard_price')} bind:value={x.standard_price} optional inputmode="decimal" dir="ltr" hint={t('ex.standard_price_hint')} error={errors['excise.standard_price']} />
						{#if CONTENT_CATEGORIES.includes(x.category)}
							<Field id="it-ex-content" label={t('ex.content')} bind:value={x.content} inputmode="decimal" dir="ltr" hint={t('ex.content_hint')} error={errors['excise.content']} />
						{/if}
						{#if drink}
							<Field id="it-ex-vol" label={t('ex.volume_l')} bind:value={x.volume_l} inputmode="decimal" dir="ltr" placeholder="0.33" hint={t('ex.volume_hint')} error={errors['excise.volume_l']} />
							<Field id="it-ex-sugar" label={t('ex.sugar_g')} bind:value={x.sugar_g} optional inputmode="decimal" dir="ltr" hint={t('vg.sugar')} error={errors['excise.sugar_g']} />
						{/if}
					</div>
					{#if drink}
						<Picker
							id="it-lab"
							label={t('vg.lab')}
							value={x.lab_report?.file_id ?? ''}
							options={[{ value: '', label: t('common.none') }, ...reports.map((r) => ({ value: r.id, label: r.name }))]}
							onchange={(id) => {
								const r = reports.find((r) => r.id === id);
								x.lab_report = r ? { file_id: id, version_id: r.version_id, accepted_on: '', accredited: false } : null;
							}}
							error={errors['excise.lab_report']}
						/>
						{#if x.lab_report}
							<div class="grid c2">
								<Field id="it-accepted" type="date" label={t('vg.accepted')} bind:value={x.lab_report.accepted_on} />
							</div>
							<label class="check"><input type="checkbox" bind:checked={x.lab_report.accredited} /><span>{t('vg.accredited')}</span></label>
						{/if}
					{/if}
					<label class="check">
						<input type="checkbox" bind:checked={x.stamps} />
						<span class="stack tiny"><span>{t('ex.stamps')}</span><span class="hint">{t('ex.stamps_hint')}</span></span>
					</label>
				{/if}
			</fieldset>
		{/if}
	{/if}

	<CustomFields {cid} record="item" bind:values={d.custom_fields} {errors} fresh={!item} idp="it-cf" />

	<div class="row between">
		{#if item}
			<label class="check"><input type="checkbox" bind:checked={d.archived} /><span>{t('items.archive')}</span></label>
		{:else}<span></span>{/if}
		<div class="row">
			{#if oncancel}<button type="button" class="btn" onclick={oncancel}>{t('common.cancel')}</button>{/if}
			<button type="submit" class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
		</div>
	</div>
</form>

<style>
	.grid.tight {
		gap: var(--s1);
	}
	.rule {
		align-items: flex-end;
		gap: var(--s1);
	}
	.num-in {
		width: 8rem;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.stack.tiny {
		gap: 2px;
	}
</style>
