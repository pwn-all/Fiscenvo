<script lang="ts">
	// Create or edit a catalogue item. The server repeats every check.
	import { post, put } from '#lib/api.ts';
	import { app, errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { clean, isDecimal, length } from '#lib/validators.ts';
	import { CURRENCIES, EXEMPTION_CODES, ITEM_TYPES, TAX_CATEGORIES, UNIT_CODES } from '#lib/types.ts';
	import { emptyItem, hsDigits, type Item, type ItemData } from '#lib/items.ts';
	import Field from './Field.svelte';

	let {
		cid,
		item = null,
		onsaved,
		oncancel
	}: { cid: string; item?: Item | null; onsaved: (i: Item) => void; oncancel?: () => void } = $props();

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
			cost: s.cost,
			track_stock: s.track_stock,
			reorder_level: s.reorder_level,
			archived: s.archived,
			category: s.category,
			barcode: s.barcode
		};
	};
	let d = $state<ItemData>(initial());
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);

	const dec = (v: string | undefined) => (!v?.trim() ? null : isDecimal(v, 4) ? null : 'invalid_decimal');
	const opt = (v?: string) => (v && v.trim() ? v.trim() : undefined);

	function validate() {
		const hs = hsDigits(d.hs_code);
		return clean({
			name: length(d.name, 1, 200),
			sku: length(d.sku, 1, 64, false),
			category: length(d.category, 1, 60, false),
			barcode: d.barcode?.trim() && !/^[\x21-\x7e]{1,64}$/.test(d.barcode.trim()) ? 'invalid' : null,
			price: dec(d.price),
			cost: dec(d.cost),
			reorder_level: dec(d.reorder_level),
			hs_code: hs && !/^\d{4,12}$/.test(hs) ? 'invalid' : null,
			exemption_code: d.tax_category === 'E' && !d.exemption_code ? 'required' : null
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
			cost: opt(d.cost),
			exemption_code: d.tax_category === 'E' ? d.exemption_code : undefined,
			track_stock: goods && d.track_stock,
			reorder_level: goods && d.track_stock ? opt(d.reorder_level) : undefined
		};
		busy = true;
		error = '';
		try {
			onsaved(item ? await put<Item>(`/api/companies/${cid}/items/${item.id}`, body) : await post<Item>(`/api/companies/${cid}/items`, body));
		} catch (err) {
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
		<div class="span2">
			<Field id="it-desc" label={t('items.description')} type="textarea" rows={2} bind:value={d.description} optional maxlength={1000} hint={t('items.description_hint')} error={errors.description} />
		</div>
		<Field id="it-cost" label={t('items.cost')} bind:value={d.cost} optional inputmode="decimal" dir="ltr" hint={t('items.cost_hint')} error={errors.cost} />
		<Field id="it-category" label={t('items.category')} bind:value={d.category} optional maxlength={60} hint={t('items.category_hint')} error={errors.category} />
		<Field id="it-barcode" label={t('items.barcode')} bind:value={d.barcode} optional dir="ltr" maxlength={64} hint={t('items.barcode_hint')} error={errors.barcode} />
	</div>

	{#if d.item_type !== 'S'}
		<fieldset class="stack tight">
			<label class="check">
				<input type="checkbox" bind:checked={d.track_stock} />
				<span class="stack tiny"><span>{t('items.track_stock')}</span><span class="hint">{t('items.track_hint')}</span></span>
			</label>
			{#if errors.track_stock}<span class="err" role="alert">{tc('v', errors.track_stock)}</span>{/if}
			{#if d.track_stock}
				<div class="grid c2">
					<Field id="it-reorder" label={t('items.reorder_level')} bind:value={d.reorder_level} optional inputmode="decimal" dir="ltr" error={errors.reorder_level} />
				</div>
			{/if}
		</fieldset>
	{/if}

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
	.stack.tiny {
		gap: 2px;
	}
</style>
