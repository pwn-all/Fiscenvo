<script lang="ts">
	// Purchase order editor (drafts only): supplier, dates, currency, lines from the catalogue or free text.
	import { onMount } from 'svelte';
	import { ApiError, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { trackEdits } from '#lib/dismiss.ts';
	import { guardUnsaved } from '#lib/unsaved.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { money, today } from '#lib/format.ts';
	import { catalogueCost, computeTotals } from '#lib/calc.ts';
	import type { Item } from '#lib/items.ts';
	import { UNIT_CODES, type Line } from '#lib/types.ts';
	import { namedSupplier, supplierCategory, type PoInput, type PoLine, type PurchaseOrder, type Supplier } from '#lib/purchasing.ts';
	import { fold, orderProfiles, type Supplier as Profile } from '#lib/suppliers.ts';
	import type { Locations } from '#lib/inventory.ts';
	import Field from './Field.svelte';
	import FxRate from './FxRate.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Icon from './Icon.svelte';
	import CustomFields from './CustomFields.svelte';

	let { cid, order = null, onsaved }: { cid: string; order?: PurchaseOrder | null; onsaved: (po: PurchaseOrder) => void } = $props();

	const blankLine = (): PoLine => ({ item_id: '', description: '', quantity: '1', unit_code: 'C62', unit_price: '', tax_category: 'S' });
	// svelte-ignore state_referenced_locally
	const start: PoInput = order
		? $state.snapshot({ supplier: order.supplier, supplier_id: order.supplier_id ?? '', issue_date: order.issue_date, expected_date: order.expected_date ?? '', currency: order.currency, exchange_rate: order.exchange_rate ?? '', lines: order.lines.map((l) => ({ ...l, item_id: l.item_id ?? '' })), notes: order.notes ?? '', location_id: order.location_id ?? '', custom_fields: { ...order.custom_fields } })
		: { supplier: { name: '', country: 'AE' }, supplier_id: '', issue_date: today(), expected_date: '', currency: 'AED', exchange_rate: '', lines: [blankLine()], notes: '', location_id: '', custom_fields: {} };
	let f = $state<PoInput>(start);
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);
	const edits = trackEdits(() => f);
	guardUnsaved(() => edits.edited);
	let catalogue = $state<Item[]>([]);
	let suppliers = $state<Supplier[]>([]);
	let profiles = $state<Profile[]>([]);
	const namesakes = $derived(profiles.filter((p) => p.id && f.supplier.name.trim() && fold(p.name) === fold(f.supplier.name)));
	let locs = $state<Locations | null>(null);

	onMount(() => {
		// A member who may not see the items types the lines; items that did not come are said, or stock would be left out.
		get<Item[]>(`/api/companies/${cid}/items`).then((x) => (catalogue = x), (e) => e instanceof ApiError && e.status === 0 && toastError(e));
		get<Supplier[]>(`/api/companies/${cid}/purchase-orders/suppliers`).then((x) => (suppliers = x), () => {});
		get<Profile[]>(`/api/companies/${cid}/suppliers`).then((x) => (profiles = x), () => {});
		get<Locations>(`/api/companies/${cid}/stock/locations`).then((l) => {
			locs = l;
			f.location_id ||= l.default_location_id;
		}, () => {});
	});

	// Picking a known supplier fills the rest of their details, in place of those of the one before.
	let named = start.supplier.name;
	function supplierPicked() {
		f.supplier = namedSupplier(suppliers, named, f.supplier);
		named = f.supplier.name;
		f.supplier_id = '';
	}

	function profilePicked() {
		const p = profiles.find((x) => x.id === f.supplier_id);
		if (p) f.supplier = { ...f.supplier, trn: p.trn ?? '', email: p.email ?? '', country: p.country };
	}

	const defaults = new WeakMap<PoLine, Item>();
	$effect(() => {
		const { currency, exchange_rate } = f;
		for (const line of f.lines) {
			const item = defaults.get(line);
			if (item) line.unit_price = catalogueCost(item.cost, currency, exchange_rate);
		}
	});

	function itemPicked(line: PoLine) {
		defaults.delete(line);
		const item = catalogue.find((i) => i.id === line.item_id);
		if (!item) return;
		defaults.set(line, item);
		line.description = item.description || item.name;
		line.unit_code = item.unit_code;
		line.unit_price = catalogueCost(item.cost, f.currency, f.exchange_rate);
		line.tax_category = item.tax_category === 'Z' || item.tax_category === 'E' || item.tax_category === 'O' ? item.tax_category : 'S';
	}

	const asLines = $derived(f.lines.map((l) => ({ quantity: l.quantity, unit_price: l.unit_price || '0', tax_category: supplierCategory(l.tax_category, f.supplier.country) }) as unknown as Line));
	const totals = $derived(computeTotals(asLines, [], f.exchange_rate ?? undefined, f.currency));
	const tracked = $derived(f.lines.some((l) => catalogue.find((i) => i.id === l.item_id)?.track_stock));

	async function save(e: SubmitEvent) {
		e.preventDefault();
		errs = {};
		if (!(await dateIsRight(f.issue_date, order?.issue_date))) return;
		busy = true;
		const blank = (v?: string | null) => (v && v.trim() ? v.trim() : null);
		const body: PoInput = {
			...f,
			supplier: { ...f.supplier, trn: blank(f.supplier.trn), email: blank(f.supplier.email), address: blank(f.supplier.address) },
			expected_date: blank(f.expected_date),
			exchange_rate: f.currency === 'AED' ? null : blank(f.exchange_rate),
			notes: blank(f.notes),
			location_id: tracked ? blank(f.location_id) : (order?.location_id ?? null), // not shown without a tracked item
			// A TRN typed since names another supplier than the one picked.
			supplier_id: orderProfiles(profiles, f.supplier).some((p) => p.id === f.supplier_id) ? f.supplier_id : null,
			lines: f.lines.map((l) => ({ ...l, item_id: l.item_id || null }))
		};
		try {
			const po = order
				? await put<PurchaseOrder>(`/api/companies/${cid}/purchase-orders/${order.id}`, { ...body, updated_at: order.updated_at })
				: await post<PurchaseOrder>(`/api/companies/${cid}/purchase-orders`, body);
			toast(t('po.saved'));
			edits.edited = false;
			onsaved(po);
		} catch (err) {
			// The page mounts the form anew on the order as it is now.
			if (order && (await changedMeanwhile(err, async () => onsaved(await get<PurchaseOrder>(`/api/companies/${cid}/purchase-orders/${order.id}`))))) return;
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="stack" onsubmit={save} {...edits.on} novalidate>
	<section class="card stack">
		<h2>{t('po.supplier')}</h2>
		<div class="grid c2">
			<div class="field">
				<label for="po-sup-name">{t('po.supplier_name')}</label>
				<input
					id="po-sup-name"
					list="po-suppliers"
					autocomplete="off"
					bind:value={f.supplier.name}
					aria-invalid={!!errs['supplier.name']}
					aria-describedby="po-sup-name-msg"
					onchange={supplierPicked}
				/>
				<datalist id="po-suppliers">{#each suppliers as s, i (i)}<option value={s.name}></option>{/each}</datalist>
				{#if errs['supplier.name']}
					<span class="err" id="po-sup-name-msg" role="alert">{tc('v', errs['supplier.name'])}</span>
				{:else}
					<span class="hint" id="po-sup-name-msg">{t('po.supplier_name_hint')}</span>
				{/if}
			</div>
			{#if namesakes.length > 1}
				<Field
					id="po-sup-profile"
					label={t('po.which_supplier')}
					hint={t('po.which_supplier_hint')}
					bind:value={f.supplier_id}
					options={[{ value: '', label: '—' }, ...namesakes.map((p) => ({ value: p.id!, label: p.trn ? `${p.name} · TRN ${p.trn}` : p.name }))]}
					error={errs.supplier_id}
					oninput={profilePicked}
				/>
			{/if}
			<Field id="po-sup-email" label={t('po.supplier_email')} type="email" bind:value={f.supplier.email} error={errs['supplier.email']} optional dir="ltr" />
			<Field id="po-sup-trn" label={t('po.supplier_trn')} bind:value={f.supplier.trn} error={errs['supplier.trn']} optional inputmode="numeric" dir="ltr" />
			<CountrySelect id="po-sup-country" label={t('po.supplier_country')} bind:value={f.supplier.country} error={errs['supplier.country']} />
		</div>
		<Field id="po-sup-address" label={t('po.supplier_address')} type="textarea" rows={2} bind:value={f.supplier.address} error={errs['supplier.address']} optional />
	</section>

	<section class="card stack">
		<div class="grid c4">
			<Field id="po-date" label={t('po.issue_date')} type="date" bind:value={f.issue_date} error={errs.issue_date} />
			<Field id="po-expected" label={t('po.expected_date')} type="date" bind:value={f.expected_date} error={errs.expected_date} optional />
			<Field id="po-currency" label={t('po.currency')} bind:value={f.currency} error={errs.currency} maxlength={3} dir="ltr" />
			{#if f.currency.trim().toUpperCase() !== 'AED'}
				<FxRate {cid} id="po-rate" label={t('po.exchange_rate')} currency={f.currency.trim().toUpperCase()} date={f.issue_date} bind:value={f.exchange_rate} error={errs.exchange_rate} />
			{/if}
			{#if tracked && (locs?.locations.filter((l) => !l.archived).length ?? 0) > 1}
				<Field
					id="po-loc"
					label={t('stk.deliver_to')}
					bind:value={f.location_id}
					options={locs!.locations.filter((l) => !l.archived || l.id === f.location_id).map((l) => ({ value: l.id, label: l.name || t('stk.main') }))}
					error={errs.location_id}
				/>
			{/if}
		</div>
	</section>

	<section class="card stack">
		<h2>{t('po.lines')}</h2>
		{#if errs.lines}<div class="alert danger" role="alert">{tc('v', errs.lines)}</div>{/if}
		{#each f.lines as line, i (i)}
			<div class="po-line">
				<div class="wide-sm">
					<Field
						id="po-item-{i}"
						label={t('po.item')}
						bind:value={line.item_id}
						options={[{ value: '', label: t('po.no_item') }, ...catalogue.filter((c) => !c.archived).map((c) => ({ value: c.id, label: c.name }))]}
						error={errs[`lines.${i}.item_id`]}
						oninput={() => itemPicked(line)}
					/>
				</div>
				<div class="wide-sm"><Field id="po-desc-{i}" label={t('po.description')} bind:value={line.description} error={errs[`lines.${i}.description`]} /></div>
				<Field id="po-qty-{i}" field={`lines.${i}.quantity`} label={t('po.qty')} bind:value={line.quantity} error={errs[`lines.${i}.quantity`]} inputmode="decimal" dir="ltr" />
				<Field
					id="po-unit-{i}"
					label={t('po.unit')}
					bind:value={line.unit_code}
					options={[...new Set([...UNIT_CODES, line.unit_code])].map((u) => ({ value: u, label: tc('unit', u) }))}
					error={errs[`lines.${i}.unit_code`]}
				/>
				<Field id="po-price-{i}" label={t('po.price')} bind:value={line.unit_price} oninput={() => defaults.delete(line)} error={errs[`lines.${i}.unit_price`]} inputmode="decimal" dir="ltr" />
				<div class="wide-sm">
					<Field
						id="po-vat-{i}" field={`lines.${i}.tax_category`}
						label={t('po.vat')}
						bind:value={line.tax_category}
						options={(['S', 'Z', 'E', 'O'] as const).map((c) => ({ value: c, label: tc('tax', supplierCategory(c, f.supplier.country)) }))}
						error={errs[`lines.${i}.tax_category`]}
					/>
				</div>
				<button type="button" class="btn ghost icon" aria-label={t('po.remove_line')} disabled={f.lines.length === 1} onclick={() => f.lines.splice(i, 1)}><Icon name="trash" size={18} /></button>
			</div>
		{/each}
		<div class="row between">
			<button type="button" class="btn sm" onclick={() => f.lines.push(blankLine())}><Icon name="plus" size={16} />{t('po.add_line')}</button>
			{#if tracked}<span class="small muted">{t('po.stock_hint')}</span>{/if}
		</div>
		<dl class="sums">
			<dt>{t('po.subtotal')}</dt><dd class="num">{money(totals.tax_exclusive, f.currency || 'AED')}</dd>
			<dt>{t('po.vat_total')}</dt><dd class="num">{money(totals.tax_total, f.currency || 'AED')}</dd>
			<dt class="strong">{t('po.grand_total')}</dt><dd class="num strong">{money(totals.tax_inclusive, f.currency || 'AED')}</dd>
		</dl>
	</section>

	<section class="card custom"><CustomFields {cid} record="purchase" bind:values={f.custom_fields} errors={errs} fresh={!order} idp="po-cf" /></section>

	<section class="card stack">
		<Field id="po-notes" label={t('po.notes')} hint={t('po.notes_hint')} type="textarea" rows={3} bind:value={f.notes} error={errs.notes} optional dir="auto" />
	</section>

	<div class="row end">
		<button class="btn primary" type="submit" disabled={busy}>{busy ? t('common.loading') : t('po.save')}</button>
	</div>
</form>

<style>
	.po-line {
		display: grid;
		grid-template-columns: minmax(140px, 1.2fr) minmax(160px, 2fr) 80px 110px 110px 190px auto;
		gap: var(--s1);
		align-items: end;
		padding-block-end: var(--s1);
		border-block-end: 1px solid var(--border);
	}
	.sums {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 6px var(--s2);
		margin: 0;
		margin-inline-start: auto;
		min-width: 260px;
	}
	.sums dd {
		margin: 0;
	}
	.custom:empty {
		display: none;
	}
	@media (max-width: 1023px) {
		.po-line {
			grid-template-columns: repeat(2, minmax(0, 1fr));
			grid-auto-flow: row dense;
		}
		.po-line > .btn {
			justify-self: end;
		}
		.po-line .wide-sm {
			grid-column: 1 / -1;
		}
	}
</style>
