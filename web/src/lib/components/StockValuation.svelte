<script lang="ts">
	// Stock valuation as at a date, by location (weighted average cost, AED), with CSV/XLSX/PDF export.
	import { downloadBlob, get, getBlob } from '#lib/api.ts';
	import { equalDecimals } from '#lib/calc.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { money, num, today } from '#lib/format.ts';
	import { isDate } from '#lib/validators.ts';
	import { locName, type Location, type Valuation } from '#lib/inventory.ts';
	import type { StockSummary } from '#lib/items.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid, locations }: { cid: string; locations: Location[] } = $props();

	let at = $state(today());
	let location = $state('');
	let data = $state<Valuation | null>(null);
	let error = $state('');
	let busy = $state('');

	const query = (format?: string) => {
		const q = new URLSearchParams({ date: at });
		if (location) q.set('location', location);
		if (format) q.set('format', format);
		return `/api/companies/${cid}/stock/valuation?${q}`;
	};

	const last = latest();
	$effect(() => {
		if (!isDate(at)) return;
		const path = query();
		error = '';
		last(get<Valuation>(path)).then(
			(v) => (data = v),
			(e) => (error = errorText(e))
		);
	});

	// What confirmed sales orders hold back now (`/stock`): on hand, reserved and available.
	let reserved = $state<StockSummary['items']>([]);
	$effect(() => {
		get<StockSummary>(`/api/companies/${cid}/stock`).then(
			(s) => (reserved = s.items.filter((i) => Number(i.reserved ?? 0) > 0)),
			() => {}
		);
	});

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		busy = format;
		try {
			downloadBlob(await getBlob(query(format)), `stock-valuation-${at}.${format}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	const where = (id: string | null) => (id ? locName(locations, id, t('stk.main')) : t('stk.in_transit'));
</script>

<div class="stack loose">
	<div class="row filters">
		<Field id="val-date" label={t('stk.as_at')} type="date" bind:value={at} />
		<Field
			id="val-loc"
			label={t('stk.location')}
			bind:value={location}
			options={[{ value: '', label: t('stk.all_locations') }, ...locations.map((l) => ({ value: l.id, label: l.name || t('stk.main') }))]}
		/>
		<div class="row exports">
			{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
				<button type="button" class="btn sm" disabled={!!busy} onclick={() => exportAs(f)}><Icon name="download" size={16} />{f.toUpperCase()}</button>
			{/each}
		</div>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if data}
		<div class="figures">
			{#each data.locations as l (l.id)}
				<div class="fig"><span class="small muted">{where(l.id)}</span><span class="big">{money(l.value)}</span></div>
			{/each}
			{#if Number(data.in_transit) !== 0}
				<div class="fig"><span class="small muted">{t('stk.in_transit')}</span><span class="big">{money(data.in_transit)}</span></div>
			{/if}
			<div class="fig total"><span class="small muted">{t('stk.total_value')}</span><span class="big">{money(data.total_value)}</span></div>
		</div>

		<section class="card flush">
			{#if data.rows.length}
				<div class="table-wrap">
					<table class="table">
						<thead>
							<tr>
								<th>{t('stk.item')}</th>
								<th>{t('stk.location')}</th>
								<th class="num">{t('stk.quantity')}</th>
								<th class="num">{t('stk.average')}</th>
								<th class="num">{t('stk.value')}</th>
							</tr>
						</thead>
						<tbody>
							{#each data.rows as r, i (r.item_id + (r.location_id ?? '') + i)}
								<tr>
									<td><span class="stack tiny"><a href="/c/{cid}/items?open={r.item_id}">{r.name}</a>{#if r.sku}<span class="small muted mono">{r.sku}</span>{/if}</span></td>
									<td>{where(r.location_id)}</td>
									<td class="num">{num(r.quantity)}</td>
									<td class="num">{money(r.average)}</td>
									<td class="num">{money(r.value)}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{:else}
				<p class="empty">{t('stk.no_stock')}</p>
			{/if}
		</section>
		<p class="muted small">{t('stk.valuation_note')}</p>
		{#if data.ledger != null}
			<div class="card inset stack tight">
				<div class="row between"><span>{t('stk.ledger')}</span><span class="num strong">{money(data.ledger)}</span></div>
				{#if !equalDecimals(data.ledger, data.total_value)}
					<p class="small">{t('stk.ledger_differs', { amount: money(String(Math.abs(Number(data.ledger) - Number(data.total_value)))) })}</p>
				{/if}
			</div>
		{/if}
		{#if reserved.length && at === today()}
			<section class="card flush">
				<h2 class="pad">{t('so.reserved_title')}</h2>
				<div class="table-wrap">
					<table class="table">
						<thead><tr><th>{t('stk.item')}</th><th class="num">{t('items.on_hand')}</th><th class="num">{t('so.reserved')}</th><th class="num">{t('so.available')}</th></tr></thead>
						<tbody>
							{#each reserved as r (r.id)}
								<tr>
									<td><a href="/c/{cid}/items?open={r.id}">{r.name}</a></td>
									<td class="num">{num(r.on_hand)}</td>
									<td class="num">{num(r.reserved ?? '0')}</td>
									<td class="num strong" class:neg={Number(r.available) < 0}>{num(r.available ?? '0')}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			</section>
		{/if}
	{:else}
		<div class="skeleton" style="height: 120px"></div>
	{/if}
</div>

<style>
	.pad {
		padding: 16px 16px 0;
		margin: 0;
	}
	.neg {
		color: var(--warn);
	}
	.filters {
		align-items: flex-end;
		gap: var(--s2);
	}
	.exports {
		margin-inline-start: auto;
	}
	.figures {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 220px), 1fr));
		gap: var(--s1);
	}
	.fig {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface);
		min-width: 0;
	}
	.fig.total {
		background: var(--surface-2);
	}
	.big {
		font-size: 1.3rem;
		letter-spacing: -0.02em;
		overflow-wrap: anywhere;
	}
	.stack.tiny {
		gap: 2px;
	}
</style>
