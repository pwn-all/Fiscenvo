<script lang="ts">
	// Subscriptions' recurring revenue (docs/SALES.md "Subscriptions"): MRR and ARR at each month's end, and what moved
	// it in the month: new subscriptions, upgrades (expansion), downgrades (contraction) and cancellations (churn).
	import { page } from '$app/state';
	import { downloadBlob, get, getBlob } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money, monthLabel } from '#lib/format.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Month = { month: string; mrr: string; arr: string; new: string; expansion: string; contraction: string; churn: string; active: number };
	type Sub = { id: string; name: string; plan: string; mrr: string; ends: string | null };
	const cid = $derived(page.params.cid!);
	const now = new Date();
	const ym = (d: Date) => d.toISOString().slice(0, 7);
	let to = $state(ym(now));
	let from = $state(ym(new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth() - 11, 1))));
	let data = $state<{ months: Month[]; subscriptions: Sub[] } | null>(null);
	let error = $state('');
	let busy = $state('');
	const path = (format?: string) => `/api/companies/${cid}/reports/mrr?${new URLSearchParams({ from, to, ...(format ? { format } : {}) })}`;

	const newest = latest();
	$effect(() => {
		const p = path();
		data = null;
		error = '';
		newest(get<typeof data>(p)).then(
			(d) => (data = d),
			(e) => (error = errorText(e))
		);
	});
	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		busy = format;
		try {
			downloadBlob(await getBlob(path(format)), `mrr-${to}.${format}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
	const last = $derived(data?.months.at(-1));
	const signed = (v: string, minus = false) => (Number(v) ? money(minus ? `-${v}` : v) : '—');
</script>

<svelte:head><title>{t('sub.report_title')} · {t('app.name')}</title></svelte:head>

<div class="page stack">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/recurring" class="small"><span class="back-arrow">←</span> {t('rec.title')}</a>
			<h1>{t('sub.report_title')}</h1>
			<p class="muted small">{t('sub.report_intro')}</p>
		</div>
		<div class="row exports">
			{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
				<button type="button" class="btn sm" disabled={!!busy} onclick={() => exportAs(f)}><Icon name="download" size={16} />{f.toUpperCase()}</button>
			{/each}
		</div>
	</div>
	<div class="row wrap filters">
		<Field id="mrr-from" label={t('sub.from_month')} type="month" bind:value={from} />
		<Field id="mrr-to" label={t('sub.to_month')} type="month" bind:value={to} />
	</div>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !data}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 36px"></div>{/each}</div>
	{:else}
		{#if last}
			<section class="tiles">
				<div class="card tile"><span class="small muted">{t('sub.mrr_now')}</span><span class="num strong">{money(last.mrr)}</span></div>
				<div class="card tile"><span class="small muted">{t('sub.arr')}</span><span class="num strong">{money(last.arr)}</span></div>
				<div class="card tile"><span class="small muted">{t('sub.active')}</span><span class="num strong">{last.active}</span></div>
			</section>
		{/if}
		<section class="card flush">
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr>
							<th>{t('sub.month')}</th><th class="num">{t('sub.new')}</th><th class="num">{t('sub.expansion')}</th>
							<th class="num">{t('sub.contraction')}</th><th class="num">{t('sub.churn')}</th><th class="num">MRR</th><th class="num">ARR</th>
						</tr>
					</thead>
					<tbody>
						{#each data.months as m (m.month)}
							<tr>
								<td>{monthLabel(m.month)} {m.month.slice(0, 4)}</td>
								<td class="num">{signed(m.new)}</td>
								<td class="num">{signed(m.expansion)}</td>
								<td class="num">{signed(m.contraction, true)}</td>
								<td class="num">{signed(m.churn, true)}</td>
								<td class="num strong">{money(m.mrr)}</td>
								<td class="num">{money(m.arr)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		</section>
		<section class="card stack tight">
			<h2>{t('sub.list')}</h2>
			{#if !data.subscriptions.length}<p class="small muted">{t('sub.none')}</p>{/if}
			<ul class="list">
				{#each data.subscriptions as s (s.id)}
					<li class="list-item row between wrap">
						<a href="/c/{cid}/recurring/{s.id}" class="stack tight"><span class="strong">{s.name}</span><span class="small muted">{s.plan}</span></a>
						<span class="row">
							{#if s.ends}<span class="badge warn">{t('sub.ends', { date: date(s.ends) })}</span>{/if}
							<span class="num">{money(s.mrr)}</span>
						</span>
					</li>
				{/each}
			</ul>
		</section>
	{/if}
</div>

<style>
	.exports {
		gap: 6px;
	}
	.filters {
		gap: var(--s2);
	}
	.tiles {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
		gap: var(--s1);
	}
	.tile {
		display: flex;
		flex-direction: column;
		gap: 4px;
	}
</style>
