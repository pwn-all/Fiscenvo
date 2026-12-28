<script lang="ts">
	// A delivery note without a sales order (goods sent on approval, samples, a delivery before the paperwork):
	// customer, date, where the goods leave from and what goes out. No prices: invoicing it takes catalogue prices.
	import { onMount } from 'svelte';
	import { get } from '#lib/api.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { today } from '#lib/format.ts';
	import { isDate, isDecimal } from '#lib/validators.ts';
	import { UNIT_CODES, type Customer } from '#lib/types.ts';
	import type { Item, LotLine } from '#lib/items.ts';
	import type { Values } from '#lib/custom.ts';
	import type { Locations } from '#lib/inventory.ts';
	import type { Delivery } from '#lib/orders.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import LotsEditor from './LotsEditor.svelte';
	import CustomFields from './CustomFields.svelte';

	type FormLine = { item_id: string; description: string; quantity: string; unit_code: string; lots: LotLine[] };
	let { cid, note = null, onsave }: { cid: string; note?: Delivery | null; onsave: (body: object) => Promise<void> } = $props();

	const blank = (): FormLine => ({ item_id: '', description: '', quantity: '1', unit_code: 'H87', lots: [] });
	const initial = () => ({
		customer_id: note?.customer_id ?? '',
		date: note?.date ?? today(),
		location_id: note?.location_id ?? '',
		purchase_order: note?.purchase_order ?? '',
		notes: note?.notes ?? '',
		lines: note ? note.lines.map((l) => ({ item_id: l.item_id ?? '', description: l.description, quantity: l.quantity, unit_code: l.unit_code, lots: l.lots ?? [] })) : [blank()],
		custom_fields: { ...(note?.custom_fields ?? {}) } as Values
	});
	let form = $state(initial());
	let customers = $state<Customer[]>([]);
	let goods = $state<Item[]>([]);
	let locs = $state<Locations | null>(null);
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);

	onMount(async () => {
		get<Item[]>(`/api/companies/${cid}/items`).then((l) => (goods = l.filter((i) => i.item_type !== 'S')), () => {});
		get<Locations>(`/api/companies/${cid}/stock/locations`).then((l) => {
			locs = l;
			form.location_id ||= l.default_location_id;
		}, () => {});
		try {
			customers = (await get<Customer[]>(`/api/companies/${cid}/customers`)).sort((a, b) => a.name.localeCompare(b.name));
		} catch (e) {
			error = errorText(e);
		}
	});

	function pick(l: FormLine, id: string) {
		if (l.item_id !== id) l.lots = []; // another item's batches
		l.item_id = id;
		const item = goods.find((g) => g.id === id);
		if (item) {
			l.description = item.description || item.name;
			l.unit_code = item.unit_code;
		}
	}

	const activeLocs = $derived(locs?.locations.filter((l) => !l.archived || l.id === form.location_id) ?? []);
	// Batches, serials and bins to take (the rest of a batch line first expiry first out when the goods leave).
	const bins = $derived(locs?.locations.find((l) => l.id === form.location_id)?.bins ?? []);
	const stockOf = (l: FormLine) => goods.find((g) => g.id === l.item_id && g.track_stock);
	const lotsFor = (l: FormLine) => {
		const g = stockOf(l);
		return !!g && ((g.tracking ?? 'none') !== 'none' || bins.length > 0) && Number(l.quantity) > 0;
	};

	function validate() {
		const e: Record<string, string> = {};
		if (!form.customer_id) e.customer_id = 'required';
		if (!isDate(form.date)) e.date = 'invalid_date';
		if (!form.lines.length) e.lines = 'min_one_line';
		form.lines.forEach((l, i) => {
			if (!l.description.trim()) e[`lines.${i}.description`] = 'required';
			if (!isDecimal(l.quantity, 4) || Number(l.quantity) <= 0) e[`lines.${i}.quantity`] = 'out_of_range';
		});
		return e;
	}

	async function submit(ev: SubmitEvent) {
		ev.preventDefault();
		errors = validate();
		if (Object.keys(errors).length) {
			error = t('common.fix_errors');
			return;
		}
		if (!(await dateIsRight(form.date, note?.date))) return;
		busy = true;
		error = '';
		try {
			await onsave({
				customer_id: form.customer_id,
				date: form.date,
				location_id: form.location_id || undefined,
				purchase_order: form.purchase_order.trim() || undefined,
				notes: form.notes.trim() || undefined,
				lines: form.lines.map((l) => ({ item_id: l.item_id || undefined, description: l.description.trim(), quantity: l.quantity.trim(), unit_code: l.unit_code, lots: $state.snapshot(lotsFor(l) ? l.lots : []) })),
				custom_fields: $state.snapshot(form.custom_fields)
			});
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
	<section class="card stack">
		<Field
			id="dl-customer"
			label={t('ed.customer')}
			bind:value={form.customer_id}
			options={customers.map((c) => ({ value: c.id, label: c.trn ? `${c.name} · ${c.trn}` : c.name }))}
			placeholder={t('ed.choose_customer')}
			error={errors.customer_id}
		/>
		<div class="grid c3">
			<Field id="dl-date" label={t('dlv.date')} type="date" bind:value={form.date} error={errors.date} />
			{#if activeLocs.length > 1}
				<Field id="dl-loc" label={t('so.ships_from')} bind:value={form.location_id} options={activeLocs.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))} error={errors.location_id} />
			{/if}
			<Field id="dl-po" label={t('ed.po')} bind:value={form.purchase_order} optional dir="ltr" />
		</div>
	</section>

	<section class="card stack">
		<h2>{t('dlv.goods')}</h2>
		{#if errors.lines}<p class="err" role="alert">{tc('v', errors.lines)}</p>{/if}
		<ol class="lines">
			{#each form.lines as l, i (i)}
				<li class="stack tight">
					<div class="row between">
						<span class="small muted">#{i + 1}</span>
						<button type="button" class="btn ghost sm" disabled={form.lines.length === 1} onclick={() => form.lines.splice(i, 1)} aria-label={t('common.delete')}><Icon name="trash" size={16} /></button>
					</div>
					<div class="grid line">
						{#if goods.length}
							<label class="field">
								<span class="label">{t('dlv.item')}</span>
								<select value={l.item_id} onchange={(e) => pick(l, e.currentTarget.value)}>
									<option value="">{t('dlv.free_text')}</option>
									{#each goods as g (g.id)}<option value={g.id}>{g.name}{g.sku ? ` · ${g.sku}` : ''}</option>{/each}
								</select>
							</label>
						{/if}
						<Field id="dl-d{i}" field={`lines.${i}.description`} label={t('p.description')} bind:value={l.description} error={errors[`lines.${i}.description`]} />
						<Field id="dl-q{i}" field={`lines.${i}.quantity`} label={t('dlv.quantity')} bind:value={l.quantity} inputmode="decimal" dir="ltr" error={errors[`lines.${i}.quantity`]} />
						<label class="field">
							<span class="label">{t('dlv.unit')}</span>
							<select bind:value={l.unit_code}>{#each UNIT_CODES as u (u)}<option value={u}>{tc('unit', u)}</option>{/each}</select>
						</label>
					</div>
					{#if lotsFor(l)}
						<LotsEditor
							{cid}
							id="dl-lots-{i}"
							item_id={l.item_id}
							tracking={stockOf(l)!.tracking ?? 'none'}
							direction="out"
							{bins}
							quantity={l.quantity}
							bind:value={l.lots}
							location_id={form.location_id || undefined}
							date={form.date}
							{errors}
							prefix="lines.{i}.lots"
						/>
					{/if}
				</li>
			{/each}
		</ol>
		<div><button type="button" class="btn" onclick={() => form.lines.push(blank())}><Icon name="plus" size={18} />{t('ed.add_line')}</button></div>
	</section>

	<section class="card stack">
		<CustomFields {cid} record="delivery" bind:values={form.custom_fields} {errors} fresh={!note} idp="dl-cf" />
		<Field id="dl-notes" label={t('ed.notes')} type="textarea" bind:value={form.notes} optional rows={3} />
		<p class="small muted">{t('dlv.not_invoice_hint')}</p>
		<div class="row end"><button class="btn primary" disabled={busy}>{busy ? t('common.loading') : t('dlv.save')}</button></div>
	</section>
</form>

<style>
	.lines {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: var(--s2);
	}
	.lines li {
		border-block-end: 1px solid var(--border);
		padding-block-end: var(--s2);
	}
	.line {
		grid-template-columns: 1fr;
		gap: var(--s1);
	}
	@media (min-width: 720px) {
		.line {
			grid-template-columns: 1.2fr 2fr 0.7fr 0.8fr;
		}
	}
	.field {
		margin: 0;
	}
	.end {
		justify-content: flex-end;
	}
	.err {
		color: var(--danger);
		margin: 0;
	}
</style>
