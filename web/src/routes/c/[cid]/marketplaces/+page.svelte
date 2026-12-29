<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { canWrite, errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { Overview, Settlement, SettlementDoc } from '#lib/marketplaces.ts';
	import Icon from '#lib/components/Icon.svelte';
	import MarketplaceImport from '#lib/components/MarketplaceImport.svelte';

	const cid = $derived(page.params.cid!);
	let overview = $state<Overview | null>(null);
	let error = $state('');
	let importing = $state(false);

	async function load() {
		error = '';
		try {
			overview = await get<Overview>(`/api/companies/${cid}/marketplaces`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(() => {
			overview = null;
			load();
		});
	});

	const name = (s: Settlement) => (s.marketplace === 'other' ? s.supplier_name : t(`mkt.m.${s.marketplace}`));
	const href = (d: SettlementDoc) => (d.kind.startsWith('expense') ? `/c/${cid}/expenses?open=${d.id}` : `/c/${cid}/invoices/${d.id}`);
	const paidOut = (s: Settlement) => s.payouts.reduce((a, p) => a + Math.round(Number(p.amount) * 100), 0) / 100;
</script>

<svelte:head><title>{t('mkt.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('mkt.title')}</h1>
			<p class="muted small">{t('mkt.intro')}</p>
		</div>
		{#if canWrite() && overview}<button class="btn primary" onclick={() => (importing = true)}><Icon name="upload" size={18} />{t('mkt.import')}</button>{/if}
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !overview}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 96px"></div>{/each}</div>
	{:else if !overview.settlements.length}
		<section class="card empty">
			<h3>{t('mkt.empty')}</h3>
			<p>{t('mkt.empty_sub')}</p>
			{#if canWrite()}<button class="btn primary" style="margin-top: 16px" onclick={() => (importing = true)}><Icon name="upload" size={18} />{t('mkt.import')}</button>{/if}
		</section>
	{:else}
		<ul class="stack plain" aria-live="polite">
			{#each overview.settlements as s (s.id)}
				<li class="card stack tight">
					<div class="row between wrap">
						<div class="stack tight">
							<span class="strong"><Icon name="globe" size={16} /> {name(s)}{#if s.reference}{' · '}<span class="mono">{s.reference}</span>{/if}</span>
							<span class="small muted">{date(s.start)} – {date(s.end)} · {t('mkt.lines_n', { n: s.rows, orders: s.orders })}</span>
						</div>
						<div class="row wrap">
							{#if s.orders_mode}<span class="badge info">{t('mkt.orders_mode')}</span>{/if}
							<span class="badge {s.status === 'booked' ? 'ok' : 'warn'}">{tc('mkt.st', s.status)}</span>
						</div>
					</div>
					<dl class="figures">
						<div><dt>{t('mkt.sales')}</dt><dd class="num">{money(s.sales)}</dd></div>
						<div><dt>{t('mkt.refunds')}</dt><dd class="num">{money(s.refunds)}</dd></div>
						<div><dt>{t('mkt.fees')}</dt><dd class="num">{money(s.fees)}</dd></div>
						<div><dt>{t('mkt.payout_total')}</dt><dd class="num">{money(String(paidOut(s)))}</dd></div>
						<div><dt>{t('mkt.left')}</dt><dd class="num">{money(s.left)}</dd></div>
					</dl>
					<div class="row wrap">
						{#each s.payouts as p (p.id)}
							<span class="badge {p.bank_line ? 'ok' : ''}">
								{money(p.amount)} · {p.bank_line ? t('mkt.payout_matched', { date: date(p.bank_line.date) }) : t('mkt.payout_waiting')}
							</span>
						{:else}
							<span class="badge">{t('mkt.no_payouts')}</span>
						{/each}
					</div>
					{#if s.documents.length}
						<details>
							<summary class="small">{t('mkt.documents')} ({s.documents.length}{#if s.payments}{' + '}{s.payments}{/if})</summary>
							<ul class="list">
								{#each s.documents as d, i (i)}
									<li>
										{#if d.id}
											<a class="list-item" href={href(d)}>
												<Icon name={d.kind.startsWith('expense') ? 'receipt' : 'file'} size={18} />
												<span class="grow">{tc('mkt.doc', d.kind)}{#if d.number}{' '}<span class="mono">{d.number}</span>{/if} · {date(d.date)}</span>
												<span class="num">{money(d.total)}</span>
											</a>
										{:else}
											<span class="list-item muted">{tc('mkt.doc', d.kind)} · {date(d.date)}</span>
										{/if}
									</li>
								{/each}
							</ul>
						</details>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
</div>

{#if overview}<MarketplaceImport {cid} bind:open={importing} {overview} onbooked={() => load()} />{/if}

<style>
	.plain {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.wrap {
		flex-wrap: wrap;
	}
	.figures {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(130px, 1fr));
		gap: 8px 16px;
		margin: 0;
	}
	.figures dt {
		color: var(--muted);
		font-size: 0.8rem;
	}
	.figures dd {
		margin: 0;
		text-align: start;
	}
	details summary {
		cursor: pointer;
	}
</style>
