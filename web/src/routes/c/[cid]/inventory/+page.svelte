<script lang="ts">
	// Inventory: stock by location and valuation, batches and expiry, reorder suggestions, transfers, counts,
	// assembly orders, landed costs and locations.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { errorText, level } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Item } from '#lib/items.ts';
	import type { Locations } from '#lib/inventory.ts';
	import StockValuation from '#lib/components/StockValuation.svelte';
	import StockReorder from '#lib/components/StockReorder.svelte';
	import StockTransfers from '#lib/components/StockTransfers.svelte';
	import StockCounts from '#lib/components/StockCounts.svelte';
	import StockLocations from '#lib/components/StockLocations.svelte';
	import StockLots from '#lib/components/StockLots.svelte';
	import StockAssemblies from '#lib/components/StockAssemblies.svelte';
	import LandedCosts from '#lib/components/LandedCosts.svelte';

	const TABS = ['stock', 'lots', 'reorder', 'transfers', 'counts', 'assemblies', 'landed', 'locations'] as const;
	type Tab = (typeof TABS)[number];
	const cid = $derived(page.params.cid!);
	const wanted = page.url.searchParams.get('tab') as Tab;
	let tab = $state<Tab>(TABS.includes(wanted) ? wanted : 'stock');
	let locs = $state<Locations | null>(null);
	let catalogue = $state<Item[]>([]);
	let error = $state('');

	async function load(id: string) {
		error = '';
		try {
			[locs, catalogue] = await Promise.all([get<Locations>(`/api/companies/${id}/stock/locations`), get<Item[]>(`/api/companies/${id}/items`)]);
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		const id = cid;
		untrack(() => {
			locs = null;
			load(id);
		});
	});

	const stockItems = $derived(catalogue.filter((i) => i.track_stock));
</script>

<svelte:head><title>{t('stk.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('stk.title')}</h1>
			<p class="muted small">{t('stk.sub')}</p>
		</div>
	</div>

	<div class="tabs" role="tablist">
		{#each TABS.filter((x) => x !== 'landed' || level('purchases') !== 'none') as x (x)}
			<button role="tab" aria-selected={tab === x} onclick={() => (tab = x)}>{t(`stk.tab_${x}`)}</button>
		{/each}
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !locs}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 52px"></div>{/each}</div>
	{:else if tab === 'stock'}
		<StockValuation {cid} locations={locs.locations} />
	{:else if tab === 'reorder'}
		<StockReorder {cid} locations={locs.locations} />
	{:else if tab === 'transfers'}
		<StockTransfers {cid} locations={locs.locations} items={stockItems} />
	{:else if tab === 'counts'}
		<StockCounts {cid} locations={locs.locations} items={stockItems} />
	{:else if tab === 'lots'}
		<StockLots {cid} locations={locs.locations} />
	{:else if tab === 'assemblies'}
		<StockAssemblies {cid} locations={locs.locations} items={stockItems} />
	{:else if tab === 'landed'}
		<LandedCosts {cid} locations={locs.locations} items={stockItems} />
	{:else}
		<StockLocations {cid} bind:locs />
	{/if}
</div>
