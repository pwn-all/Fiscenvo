<script lang="ts">
	// Items at or below a reorder point, grouped by preferred supplier; the chosen ones become draft
	// purchase orders (one per supplier and delivery location).
	import { onMount } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money, num } from '#lib/format.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { bySupplier, locName, type Location, type Suggestion } from '#lib/inventory.ts';
	import type { PoSummary, Supplier } from '#lib/purchasing.ts';
	import Icon from './Icon.svelte';

	let { cid, locations }: { cid: string; locations: Location[] } = $props();

	type Row = Suggestion & { pick: boolean; qty: string };
	let rows = $state<Row[] | null>(null);
	let error = $state('');
	let busy = $state(false);
	let made = $state<PoSummary[]>([]);
	let suppliers = $state<Supplier[]>([]);
	// The supplier typed for items without a preferred one.
	let other = $state('');

	async function load() {
		error = '';
		try {
			const list = (await get<{ suggestions: Suggestion[] }>(`/api/companies/${cid}/stock/reorder`)).suggestions;
			rows = list.map((s) => ({ ...s, pick: Number(s.quantity) > 0, qty: Number(s.quantity) > 0 ? s.quantity : '' }));
		} catch (e) {
			error = errorText(e);
		}
	}

	onMount(() => {
		load();
		if (canWrite()) get<Supplier[]>(`/api/companies/${cid}/purchase-orders/suppliers`).then((x) => (suppliers = x), () => {});
	});

	const groups = $derived(bySupplier(rows ?? []) as { key: string; supplier: Supplier | null; lines: Row[] }[]);
	const chosen = $derived((rows ?? []).filter((r) => r.pick && (r.supplier || other.trim())));
	const valid = $derived(chosen.every((r) => isDecimal(r.qty, 4) && Number(r.qty) > 0));

	async function order() {
		busy = true;
		const typed = suppliers.find((s) => s.name.toLowerCase() === other.trim().toLowerCase()) ?? { name: other.trim(), country: 'AE' };
		try {
			const res = await post<{ purchase_orders: PoSummary[] }>(`/api/companies/${cid}/stock/reorder/orders`, {
				lines: chosen.map((r) => ({ item_id: r.item_id, location_id: r.location_id, quantity: r.qty.trim(), supplier: r.supplier ? undefined : typed }))
			});
			made = res.purchase_orders;
			toast(t('stk.orders_made', { n: made.length }));
			await load();
		} catch (e) {
			if (Object.keys(fieldErrors(e)).some((k) => k.endsWith('.supplier'))) toast(t('stk.need_supplier'), 'err');
			else toastError(e);
		} finally {
			busy = false;
		}
	}

	const where = (r: Suggestion) => (r.location_id ? locName(locations, r.location_id, t('stk.main')) : t('stk.all_locations'));
</script>

<div class="stack loose">
	{#if made.length}
		<div class="alert ok stack tight" role="status">
			<span>{t('stk.orders_made', { n: made.length })}</span>
			<span class="row">
				{#each made as p (p.id)}<a class="btn sm" href="/c/{cid}/purchase-orders/{p.id}">{p.number} · {p.supplier_name}</a>{/each}
			</span>
		</div>
	{/if}

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !rows}
		<div class="skeleton" style="height: 120px"></div>
	{:else if !rows.length}
		<section class="card empty">
			<h3>{t('stk.reorder_none')}</h3>
			<p>{t('stk.reorder_none_sub')}</p>
		</section>
	{:else}
		{#each groups as g (g.key)}
			<section class="card stack">
				<div class="row between">
					<h2 class="h3">{g.supplier?.name ?? t('stk.no_supplier')}</h2>
					{#if g.supplier?.email}<span class="small muted">{g.supplier.email}</span>{/if}
				</div>
				{#if !g.supplier && canWrite()}
					<div class="field">
						<label for="stk-other">{t('stk.order_from')}</label>
						<input id="stk-other" list="stk-suppliers" autocomplete="off" bind:value={other} placeholder={t('stk.order_from_hint')} />
						<datalist id="stk-suppliers">{#each suppliers as s (s.trn ?? s.name)}<option value={s.name}></option>{/each}</datalist>
					</div>
				{/if}
				<div class="table-wrap">
					<table class="table">
						<thead>
							<tr>
								{#if canWrite()}<th class="pick"><span class="sr-only">{t('stk.order')}</span></th>{/if}
								<th>{t('stk.item')}</th>
								<th>{t('stk.location')}</th>
								<th class="num">{t('stk.on_hand')}</th>
								<th class="num">{t('so.reserved')}</th>
								<th class="num">{t('stk.on_order')}</th>
								<th class="num">{t('stk.reorder_point')}</th>
								<th class="num">{t('stk.to_order')}</th>
							</tr>
						</thead>
						<tbody>
							{#each g.lines as r (r.item_id + (r.location_id ?? ''))}
								<tr>
									{#if canWrite()}
										<td class="pick"><input type="checkbox" bind:checked={r.pick} aria-label={t('stk.order_item', { name: r.name })} /></td>
									{/if}
									<td><span class="stack tiny"><a href="/c/{cid}/items?open={r.item_id}&tab=stock">{r.name}</a><span class="small muted">{money(r.unit_cost)}</span>
					{#if r.daily_demand}
						<span class="small">{t('fa.demand')} {num(r.daily_demand)}</span>
						{#if r.order_by}<strong class="small">{t('fa.order')} {date(r.order_by)}</strong>{/if}
						{#if r.stock_out}<span class="small muted">{t('fa.out')} {date(r.stock_out)}</span>{/if}
					{/if}</span></td>
									<td>{where(r)}</td>
									<td class="num warn-text">{num(r.on_hand)}</td>
									<td class="num">{num(r.reserved)}</td>
									<td class="num">{num(r.on_order)}</td>
									<td class="num">{num(r.level)}</td>
									<td class="num">
										{#if canWrite()}
											<input class="qty" inputmode="decimal" dir="ltr" bind:value={r.qty} disabled={!r.pick} aria-label={t('stk.to_order')} aria-invalid={r.pick && !(isDecimal(r.qty, 4) && Number(r.qty) > 0)} />
										{:else}{num(r.quantity)}{/if}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			</section>
		{/each}
		{#if canWrite()}
			<div class="row end">
				<span class="small muted">{t('stk.order_hint')}</span>
				<button type="button" class="btn primary" disabled={busy || !chosen.length || !valid} onclick={order}><Icon name="cart" size={18} />{t('stk.create_orders')}</button>
			</div>
		{/if}
	{/if}
</div>

<style>
	.pick {
		width: 1%;
	}
	.qty {
		width: 7rem;
		text-align: end;
	}
	.warn-text {
		color: var(--warn);
	}
	.stack.tiny {
		gap: 2px;
	}
	.h3 {
		font-size: 1rem;
		margin: 0;
	}
</style>
