<script lang="ts">
	// The EX200 excise return: the boxes (stockpiling and other deductible tax entered by the user) and the
	// declarations behind them, as they are filed on EmaraTax.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, num } from '#lib/format.ts';
	import type { ExciseFigures } from '#lib/excise.ts';

	let {
		cid,
		ex,
		editable,
		adj = $bindable(),
		adjErrors
	}: { cid: string; ex: ExciseFigures; editable: boolean; adj: Record<string, string>; adjErrors: Record<string, string> } = $props();

	const DECLS = ['imports', 'production', 'releases', 'deductible', 'zone_movements'] as const;
	let decl = $state<(typeof DECLS)[number]>('imports');
	const payable = $derived(Number(ex.payable));
	const lines = $derived(decl === 'zone_movements' ? [] : ex.declarations[decl]);
	const sourceHref = (source: string, id: string) =>
		source === 'invoice' ? `/c/${cid}/invoices/${id}` : source === 'transfer' ? `/c/${cid}/inventory?tab=transfers&open=${id}` : null;
</script>

<section class="card stack">
	<div class="row between">
		<div class="stack tight">
			<span class="muted small">{payable < 0 ? t('ex.carried') : t('ex.payable')}</span>
			<span class="big">{money(String(Math.abs(payable)))}</span>
		</div>
		{#if ex.excise_trn}<span class="small muted mono" dir="ltr">TRN {ex.excise_trn}</span>{/if}
	</div>
	<p class="small muted">{t('ex.disclaimer')}</p>
</section>

<section class="card flush">
	<div class="table-wrap">
		<table class="table boxes">
			<thead>
				<tr>
					<th>{t('ex.col_box')}</th>
					<th class="num">{t('ex.col_value')}</th>
					<th class="num">{t('ex.col_tax')}</th>
				</tr>
			</thead>
			<tbody>
				{#each ex.boxes as b (b.box)}
					<tr class:total={b.box === '6' || b.box === '8'}>
						<td>
							<span class="boxno">{b.box}</span>{tc('ex.box', b.box)}
							{#if b.box === '5'}<span class="hint block">{t('ex.box5_hint')}</span>{/if}
							{#if b.box === '7'}<span class="hint block">{t('ex.box7_hint')}</span>{/if}
						</td>
						<td class="num">
							{#if b.box === '5' && editable}
								<input class="adj" aria-label="{t('ex.value_entered')} 5" inputmode="decimal" dir="ltr" bind:value={adj['5_value']} aria-invalid={!!adjErrors['5_value']} />
								{#if adjErrors['5_value']}<span class="err block">{tc('v', adjErrors['5_value'])}</span>{/if}
							{:else if b.box === '8'}
								—
							{:else}
								{money(b.value)}
							{/if}
						</td>
						<td class="num">
							{#if (b.box === '5' || b.box === '7') && editable}
								{#if b.box === '7'}<span class="small muted block">{money(String(Number(b.tax) - Number(b.adjustment ?? 0)))} +</span>{/if}
								<input class="adj" aria-label="{t('ex.tax_entered')} {b.box}" inputmode="decimal" dir="ltr" bind:value={adj[b.box]} aria-invalid={!!adjErrors[b.box]} />
								{#if adjErrors[b.box]}<span class="err block">{tc('v', adjErrors[b.box])}</span>{/if}
							{:else}
								{money(b.tax)}
							{/if}
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
</section>

<section class="card stack">
	<h2>{t('ex.declarations')}</h2>
	<div class="tabs seg scroll" role="tablist" aria-label={t('ex.declarations')}>
		{#each DECLS as k (k)}
			{@const n = ex.declarations[k].length}
			<button role="tab" aria-selected={decl === k} onclick={() => (decl = k)}>{t(`ex.decl.${k}`)}{#if n} <span class="badge">{n}</span>{/if}</button>
		{/each}
	</div>
	{#if decl === 'zone_movements'}
		{#if ex.declarations.zone_movements.length}
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr>
							<th>{t('ex.col_date')}</th>
							<th>{t('ex.col_zone')}</th>
							<th>{t('ex.col_movement')}</th>
							<th>{t('ex.col_item')}</th>
							<th class="num">{t('ex.col_price')}</th>
							<th class="num">{t('ex.col_qty')}</th>
						</tr>
					</thead>
					<tbody>
						{#each ex.declarations.zone_movements as m, i (i)}
							<tr>
								<td>{date(m.date)}</td>
								<td class="mono" dir="ltr">{m.zone}{#if m.other_zone} → {m.other_zone}{/if}</td>
								<td>{tc('ex.mv', m.movement)}{#if m.reference}<span class="block small muted">{m.reference}</span>{/if}</td>
								<td>{m.item_name}<span class="block small muted mono" dir="ltr">{m.item_code}</span></td>
								<td class="num">{money(m.designated_price)}</td>
								<td class="num">{num(m.quantity)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else}
			<p class="muted small">{t('ex.decl_none')}</p>
		{/if}
	{:else if lines.length}
		<div class="table-wrap">
			<table class="table">
				<thead>
					<tr>
						<th>{t('ex.col_date')}</th>
						<th>{t('ex.col_item')}</th>
						<th class="num">{t('ex.col_price')}</th>
						<th class="num">{t('ex.col_qty')}</th>
						<th class="num">{t('ex.col_value')}</th>
						<th class="num">{t('ex.col_tax')}</th>
					</tr>
				</thead>
				<tbody>
					{#each lines as l, i (i)}
						{@const href = sourceHref(l.source, l.source_id)}
						<tr>
							<td>
								{date(l.date)}
								<span class="block small muted">
									{tc('ex.kind', l.kind)}{#if l.zone} · <span class="mono" dir="ltr">{l.zone}</span>{/if}
									{#if l.reference} · {#if href}<a href={href}>{l.reference}</a>{:else}{l.reference}{/if}{/if}
								</span>
							</td>
							<td>{l.item_name}<span class="block small muted mono" dir="ltr">{l.item_code}</span></td>
							<td class="num">{money(l.designated_price)}</td>
							<td class="num">{num(l.quantity)}</td>
							<td class="num">{money(l.value)}</td>
							<td class="num">{money(l.tax)}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{:else}
		<p class="muted small">{t('ex.decl_none')}</p>
	{/if}
</section>

<style>
	.big {
		font-size: 1.6rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
	}
	.boxes {
		min-width: 600px;
	}
	.boxes td:first-child {
		min-width: 280px;
	}
	.boxes td,
	.boxes th {
		vertical-align: top;
	}
	.boxes .total td {
		font-weight: 650;
	}
	.boxno {
		display: inline-block;
		min-width: 2.4em;
		font-weight: 650;
		color: var(--muted);
		font-variant-numeric: tabular-nums;
	}
	.adj {
		width: 9em;
		min-height: 36px;
		text-align: end;
	}
	.block {
		display: block;
	}
	.scroll {
		overflow-x: auto;
		max-width: 100%;
	}
</style>
