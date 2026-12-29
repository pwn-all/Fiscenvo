<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { app, canWrite, errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, num } from '#lib/format.ts';
	import type { Item, ItemDetail, StockSummary } from '#lib/items.ts';
	import ItemForm from '#lib/components/ItemForm.svelte';
	import ItemStock from '#lib/components/ItemStock.svelte';
	import ItemAi from '#lib/components/ItemAi.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import History from '#lib/components/History.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	const aiOn = $derived(!!app.me?.companies.find((c) => c.id === cid)?.ai_enabled);
	let items = $state<Item[] | null>(null);
	let stock = $state<StockSummary | null>(null);
	let error = $state('');
	let q = $state('');
	let kind = $state<'all' | 'goods' | 'services'>('all');
	let archived = $state(false);

	let creating = $state(false);
	let aiOpen = $state(false);
	let detail = $state<ItemDetail | null>(null);
	let detailOpen = $state(false);
	let reads = $state(0);
	let tab = $state<'details' | 'stock'>('details');
	/** A form under the Stock tab is open. */
	let writing = $state(false);

	const last = latest();
	async function load(id: string, arch: boolean) {
		error = '';
		try {
			[items, stock] = await last(Promise.all([
				get<Item[]>(`/api/companies/${id}/items${arch ? '?archived=true' : ''}`),
				get<StockSummary>(`/api/companies/${id}/stock`)
			]));
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		const id = cid;
		const arch = archived;
		untrack(async () => {
			items = null;
			await load(id, arch);
			const want = page.url.searchParams.get('open'); // links from the assistant
			if (want) open(want, page.url.searchParams.get('tab') === 'stock' ? 'stock' : 'details');
			else if (page.url.searchParams.has('new') && canWrite()) creating = true;
		});
	});

	const shown = $derived(
		(items ?? []).filter(
			(i) =>
				(kind === 'all' || (kind === 'services' ? i.item_type === 'S' : i.item_type !== 'S')) &&
				`${i.name} ${i.sku ?? ''} ${i.barcode ?? ''} ${i.description ?? ''}`.toLowerCase().includes(q.trim().toLowerCase())
		)
	);

	async function open(id: string, startTab: 'details' | 'stock' = 'details') {
		try {
			detail = await get<ItemDetail>(`/api/companies/${cid}/items/${id}`);
			writing = false;
			tab = startTab === 'stock' && detail.track_stock ? 'stock' : 'details';
			detailOpen = true;
		} catch (e) {
			toastError(e);
		}
	}

	function upsert(i: Item) {
		const list = items ?? [];
		const at = list.findIndex((x) => x.id === i.id);
		const keep = i.archived === archived;
		items = at >= 0 ? (keep ? list.with(at, i) : list.toSpliced(at, 1)) : keep ? [...list, i] : list;
	}

	function created(i: Item) {
		creating = false;
		upsert(i);
		toast(t('items.saved'));
	}

	/** The item's form starts again from `now`, unless another item was opened meanwhile. */
	const renew = (now: ItemDetail) => void (detail?.id === now.id && ((detail = now), reads++));
	async function saved(i: Item) {
		upsert(i);
		toast(t('items.saved'));
		// A receipt begun under the other tab waits to be finished.
		if (writing && i.track_stock) {
			tab = 'stock';
			renew(i as ItemDetail); // an edit answers with all of it
		} else detailOpen = false;
		stock = await get<StockSummary>(`/api/companies/${cid}/stock`).catch(() => stock);
	}

	function aiSaved(list: Item[]) {
		aiOpen = false;
		list.forEach(upsert);
		toast(t('items.saved_n', { n: list.length }));
	}

	async function stockChanged(d: ItemDetail) {
		if (detail?.id === d.id) detail = d;
		upsert(d);
		stock = await get<StockSummary>(`/api/companies/${cid}/stock`).catch(() => stock);
	}

	const initials = (s: string) => s.split(/\s+/).filter(Boolean).slice(0, 2).map((w) => w[0]!.toUpperCase()).join('');
</script>

<svelte:head><title>{t('items.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('items.title')}</h1>
			<p class="muted small">{t('items.sub')}</p>
		</div>
		{#if canWrite()}
			<div class="row">
				<a class="btn" href="/c/{cid}/items/price-lists"><Icon name="sliders" size={18} />{t('pl.title')}</a>
				{#if aiOn}<button class="btn" onclick={() => (aiOpen = true)}><Icon name="chat" size={18} />{t('items.add_ai')}</button>{/if}
				<button class="btn primary" onclick={() => (creating = true)}><Icon name="plus" size={18} />{t('items.new')}</button>
			</div>
		{/if}
	</div>

	{#if stock && stock.items.length}
		<div class="row summary">
			<a class="chip" href="/c/{cid}/inventory">{t('items.total_value', { amount: money(stock.total_value) })} · {t('stk.title')}</a>
			{#if stock.low_stock.length}
				<button type="button" class="chip warn" onclick={() => open(stock!.low_stock[0]!.id, 'stock')}>
					<Icon name="alert" size={14} />{t('items.low_n', { n: stock.low_stock.length })} · {stock.low_stock.map((l) => l.name).slice(0, 3).join(', ')}
				</button>
			{/if}
		</div>
	{/if}

	<div class="row filters">
		<input class="grow search" type="search" placeholder={t('items.search')} aria-label={t('items.search')} bind:value={q} />
		<div class="tabs seg" role="tablist" aria-label={t('items.type')}>
			{#each [['all', t('items.all')], ['goods', t('items.goods')], ['services', t('items.services')]] as [k, label] (k)}
				<button role="tab" aria-selected={kind === k} onclick={() => (kind = k as typeof kind)}>{label}</button>
			{/each}
		</div>
		<label class="check small"><input type="checkbox" bind:checked={archived} /><span>{t('items.archived')}</span></label>
	</div>

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 52px"></div>{/each}</div>
		{:else if !items.length}
			<div class="empty">
				<h3>{t('items.empty')}</h3>
				<p>{t('items.empty_sub')}</p>
				{#if canWrite() && !archived}
					<div class="row" style="justify-content: center; margin-top: 16px">
						{#if aiOn}<button class="btn" onclick={() => (aiOpen = true)}><Icon name="chat" size={18} />{t('items.add_ai')}</button>{/if}
						<button class="btn primary" onclick={() => (creating = true)}><Icon name="plus" size={18} />{t('items.new')}</button>
					</div>
				{/if}
			</div>
		{:else if !shown.length}
			<p class="empty">{t('items.none_found')}</p>
		{:else}
			<ul class="list">
				{#each shown as i (i.id)}
					<li class="fade-in">
						<button type="button" class="list-item row-btn" onclick={() => open(i.id)}>
							<span class="mono-icon" class:svc={i.item_type === 'S'} aria-hidden="true">{initials(i.name)}</span>
							<span class="grow stack tiny">
								<span class="strong name" dir="auto">{i.name}</span>
								<span class="small muted">
									{tc('item', i.item_type)}{#if i.sku}{' · '}<span class="mono">{i.sku}</span>{/if}{' · '}{tc('tax', i.tax_category)}
								</span>
							</span>
							<span class="stack tiny end">
								<span class="strong">{money(i.price, i.currency)}</span>
								<span class="small muted">{t('items.per_unit', { unit: tc('unit', i.unit_code) })}</span>
							</span>
							{#if i.stock}
								<span class="stack tiny end">
									<span class="badge {i.stock.low ? 'warn' : ''}" title={t('items.on_hand')}>{num(i.stock.on_hand)}</span>
									{#if Number(i.stock.reserved ?? 0) > 0}<span class="small muted nowrap">{t('so.available_n', { n: num(i.stock.available ?? '0') })}</span>{/if}
								</span>
							{/if}
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<Modal bind:open={creating} title={t('items.new')} wide>
	<ItemForm {cid} onsaved={created} oncancel={() => (creating = false)} />
</Modal>

<Modal bind:open={aiOpen} title={t('items.ai_title')} wide>
	<ItemAi {cid} onsaved={aiSaved} />
</Modal>

<Modal bind:open={detailOpen} title={detail?.name ?? ''} wide>
	{#if detail}
		{#if detail.track_stock}
			<div class="tabs seg" role="tablist">
				<button role="tab" aria-selected={tab === 'details'} onclick={() => (tab = 'details')}>{t('items.tab_details')}</button>
				<button role="tab" aria-selected={tab === 'stock'} onclick={() => (tab = 'stock')}>{t('items.tab_stock')}</button>
			</div>
		{/if}
		{@const onStock = tab === 'stock' && detail.track_stock}
		<!-- Hidden, not taken away, under the other tab: each keeps what was typed. -->
		{#if detail.track_stock}<div hidden={!onStock}><ItemStock {cid} item={detail} onchange={stockChanged} bind:writing /></div>{/if}
		{#if canWrite()}
			<div hidden={onStock}>
				{#key `${detail.id} ${reads}`}<ItemForm {cid} item={detail} onreload={async () => renew(await get<ItemDetail>(`/api/companies/${cid}/items/${detail!.id}`))} onsaved={saved} oncancel={() => (detailOpen = false)} />{/key}
			</div>
		{:else if !onStock}
			<dl class="facts">
				<dt>{t('items.type')}</dt><dd>{tc('item', detail.item_type)}</dd>
				<dt>{t('items.price')}</dt><dd>{money(detail.price, detail.currency)} · {t('items.per_unit', { unit: tc('unit', detail.unit_code) })}</dd>
				<dt>{t('items.vat')}</dt><dd>{tc('tax', detail.tax_category)}</dd>
				{#if detail.sku}<dt>{t('items.sku')}</dt><dd class="mono">{detail.sku}</dd>{/if}
				{#if detail.hs_code}<dt>{t('items.hs_code')}</dt><dd class="mono">{detail.hs_code}</dd>{/if}
				{#if detail.service_code}<dt>{t('pv.service_code')}</dt><dd class="mono">{detail.service_code}</dd>{/if}
				{#if detail.description}<dt>{t('items.description')}</dt><dd>{detail.description}</dd>{/if}
			</dl>
		{/if}
		{#if !onStock}{#key detail.id}<History {cid} kind="items" id={detail.id} />{/key}{/if}
	{/if}
</Modal>

<style>
	.nowrap {
		white-space: nowrap;
	}
	.summary {
		margin-block-end: var(--s2);
	}
	.chip {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		min-height: 32px;
		padding: 0 14px;
		border: 0;
		border-radius: 999px;
		background: var(--surface);
		color: var(--muted);
		font: inherit;
		font-size: 0.85rem;
	}
	button.chip {
		cursor: pointer;
	}
	.chip.warn {
		background: var(--warn-soft);
		color: var(--text);
	}
	.chip.warn :global(svg) {
		color: var(--warn);
	}
	.filters {
		margin-block-end: var(--s2);
		gap: var(--s2);
	}
	.search {
		min-width: 200px;
	}
	.filters .tabs {
		margin: 0;
	}
	.check.small {
		min-height: 0;
	}
	.row-btn {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.row-btn:hover {
		background: var(--surface-2);
	}
	.mono-icon {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		flex: none;
		border-radius: 14px;
		background: linear-gradient(150deg, #d9eeff, #8ec5f7);
		color: var(--ink);
		font-weight: 600;
		font-size: 0.85rem;
	}
	.mono-icon.svc {
		background: var(--surface-2);
		color: var(--text);
	}
	.name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.stack.tiny {
		gap: 2px;
	}
	.end {
		align-items: flex-end;
		text-align: end;
		white-space: nowrap;
	}
	.facts {
		display: grid;
		grid-template-columns: auto 1fr;
		gap: 8px 16px;
		margin: 0;
	}
	.facts dt {
		color: var(--muted);
	}
	.facts dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	@media (max-width: 639px) {
		.filters .tabs {
			width: 100%;
		}
	}
</style>
