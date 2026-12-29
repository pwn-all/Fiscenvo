<script lang="ts">
	// The EX200 excise return: the boxes (including stockpiling and other deductible tax) and the
	// declarations behind them, as they are filed on EmaraTax.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, num } from '#lib/format.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import { get } from '#lib/api.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import type { ExciseFigures, Stockpile } from '#lib/excise.ts';

	let {
		cid,
		start,
		stockpile = $bindable(),
		ex,
		editable,
		adj = $bindable(),
		adjErrors
	}: { cid: string; start: string; stockpile: Stockpile[]; ex: ExciseFigures; editable: boolean; adj: Record<string, string>; adjErrors: Record<string, string> } = $props();

	let goods = $state<{ value: string; label: string }[]>([]);
	$effect(() => {
		goods = [];
		if (!editable) return;
		// Reopening an approved return keeps this component mounted.
		let active = true;
		get<{ id: string; name: string; excise?: object | null; track_stock?: boolean }[]>(`/api/companies/${cid}/items`).then(
			(rows) => {
				if (active) goods = rows.filter((x) => x.excise && x.track_stock).map((x) => ({ value: x.id, label: x.name }));
			},
			(error) => { if (active) toastError(error); }
		);
		return () => { active = false; };
	});
	function addStockpile() {
		adj['5'] = adj['5_value'] = '0';
		stockpile.push({ item_id: '', date: start, previous_duty: '0', excluded: '0', audited: false, reason: '' });
	}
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
							{#if b.box === '5' && editable && !stockpile.length}
								<input class="adj" aria-label="{t('ex.value_entered')} 5" inputmode="decimal" dir="ltr" bind:value={adj['5_value']} aria-invalid={!!adjErrors['5_value']} />
								{#if adjErrors['5_value']}<span class="err block">{tc('v', adjErrors['5_value'])}</span>{/if}
							{:else if b.box === '8'}
								—
							{:else}
								{money(b.value)}
							{/if}
						</td>
						<td class="num">
							{#if ((b.box === '5' && !stockpile.length) || b.box === '7') && editable}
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

{#if editable || ex.declarations.stockpile?.length}
<section class="card stack" id="stockpile">
	<h2>{t('vg.stock')}</h2>
	<p class="hint">{t('vg.stock_hint')}</p>
	{#if editable}
		{#each stockpile as r, i (i)}
			<fieldset class="stack stockpile">
				<div class="grid c2">
					<Picker id="stock-item-{i}" label={t('ex.col_item')} bind:value={r.item_id} options={goods} error={r.item_id && adjErrors['stockpile.item_id'] === 'required' ? undefined : adjErrors['stockpile.item_id']} />
					<Field id="stock-date-{i}" type="date" label={t('vg.change')} bind:value={r.date} error={adjErrors['stockpile.date']} />
					<Field id="stock-old-{i}" inputmode="decimal" dir="ltr" label={t('vg.previous')} bind:value={r.previous_duty} error={adjErrors['stockpile.previous_duty']} />
					<Field id="stock-excluded-{i}" inputmode="decimal" dir="ltr" label={t('vg.excluded')} bind:value={r.excluded} error={adjErrors['stockpile.excluded']} />
				</div>
				<label class="check"><input type="checkbox" bind:checked={r.audited} /><span>{t('vg.audit')}</span></label>
				<Field id="stock-note-{i}" label={t('vg.reason')} bind:value={r.reason} error={adjErrors['stockpile.reason']} />
				<div><button type="button" class="btn sm" onclick={() => stockpile.splice(i, 1)}>{t('common.delete')}</button></div>
			</fieldset>
		{/each}
		<div><button type="button" class="btn" onclick={addStockpile}>{t('vg.add')}</button></div>
	{/if}
	{#each ex.declarations.stockpile ?? [] as l, i (i)}
		<div class="stack tight">
			<strong>{l.item_name} · {tc('ex.cat', l.kind)}</strong>
			<span class="small muted">{t('vg.history', { stock: num(l.on_hand), acquired: num(l.acquired), sold: num(l.sold), average: num(l.average_stock) })}</span>
			<span>{t('vg.result', { units: num(l.quantity), value: money(l.value), tax: money(l.tax) })}</span>
		</div>
	{/each}
	{#each ex.stockpile_categories ?? [] as total (total.category)}
		<div class="row wrap between strong">
			<span>EX203D · {tc('ex.cat', total.category)}</span>
			<span>{money(total.value)} · {t('ex.col_tax')} {money(total.tax)}</span>
		</div>
	{/each}
</section>
{/if}
<section class="card stack">
	<h2>{t('ex.declarations')}</h2>
	<div class="tabs seg scroll" role="tablist" aria-label={t('ex.declarations')}>
		{#each DECLS as k (k)}
			{@const n = ex.declarations[k].length}
			<button role="tab" aria-selected={decl === k} onclick={() => (decl = k)}>{t(`ex.decl.${k}`)}{#if n}{' '}<span class="badge">{n}</span>{/if}</button>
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
								<td class="mono" dir="ltr">{m.zone}{#if m.other_zone}{' → '}{m.other_zone}{/if}</td>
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
									{tc('ex.kind', l.kind)}{#if l.zone}{' · '}<span class="mono" dir="ltr">{l.zone}</span>{/if}
									{#if l.reference}{' · '}{#if href}<a href={href}>{l.reference}</a>{:else}{l.reference}{/if}{/if}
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
	/* One item of the EX203D schedule per block, divided like list rows. */
	.stockpile {
		padding-block-end: var(--s2);
		border-block-end: 1px solid var(--border);
	}
</style>
