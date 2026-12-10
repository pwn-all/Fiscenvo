<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { get } from '#lib/api.ts';
	import { canWrite, errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { PO_STATUSES, PO_TONE, type PoStatus, type PoSummary } from '#lib/purchasing.ts';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	let items = $state<PoSummary[] | null>(null);
	let error = $state('');
	let q = $state('');
	let filter = $state<'all' | PoStatus>('all');

	$effect(() => {
		const path = `/api/companies/${cid}/purchase-orders`;
		untrack(async () => {
			items = null;
			try {
				items = await get<PoSummary[]>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	const shown = $derived(
		(items ?? []).filter(
			(i) => (filter === 'all' || i.status === filter) && `${i.number} ${i.supplier_name}`.toLowerCase().includes(q.trim().toLowerCase())
		)
	);
	const href = (i: PoSummary) => `/c/${cid}/purchase-orders/${i.id}`;
</script>

<svelte:head><title>{t('po.title')} · {t('app.name')}</title></svelte:head>

{#snippet badge(s: PoStatus)}<span class="badge {PO_TONE[s]}">{tc('pos', s)}</span>{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('po.title')}</h1>
			<p class="muted small">{t('po.intro')}</p>
		</div>
		{#if canWrite()}<a class="btn primary" href="/c/{cid}/purchase-orders/new"><Icon name="plus" size={18} />{t('po.new')}</a>{/if}
	</div>

	<div class="row filters">
		<div class="search grow">
			<Icon name="search" size={18} />
			<input type="search" placeholder={t('po.search')} aria-label={t('po.search')} bind:value={q} />
		</div>
		<select aria-label={t('po.status')} bind:value={filter} class="status">
			<option value="all">{t('po.all')}</option>
			{#each PO_STATUSES as s (s)}<option value={s}>{tc('pos', s)}</option>{/each}
		</select>
	</div>

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
		{:else if shown.length}
			<div class="table-wrap wide">
				<table class="table">
					<thead>
						<tr>
							<th>{t('po.number')}</th>
							<th>{t('po.supplier')}</th>
							<th>{t('po.date')}</th>
							<th>{t('po.expected')}</th>
							<th class="num">{t('po.total')}</th>
							<th>{t('po.status')}</th>
						</tr>
					</thead>
					<tbody>
						{#each shown as i (i.id)}
							<tr class="link" onclick={() => goto(href(i))}>
								<td><a href={href(i)} class="strong mono">{i.number}</a></td>
								<td>{i.supplier_name}</td>
								<td>{date(i.issue_date)}</td>
								<td>{date(i.expected_date)}</td>
								<td class="num">{money(i.total, i.currency)}</td>
								<td>{@render badge(i.status)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			<ul class="list narrow">
				{#each shown as i (i.id)}
					<li>
						<a class="list-item" href={href(i)}>
							<div class="grow stack tight">
								<div class="row between">
									<span class="strong">{i.supplier_name}</span>
									<span class="num strong">{money(i.total, i.currency)}</span>
								</div>
								<div class="row between small muted">
									<span class="mono">{i.number} · {date(i.issue_date)}</span>
									{@render badge(i.status)}
								</div>
							</div>
							<Icon name="chevron" size={18} />
						</a>
					</li>
				{/each}
			</ul>
		{:else}
			<div class="empty">
				<h3>{items.length ? t('inv.empty_filtered') : t('po.empty')}</h3>
				{#if !items.length}<p>{t('po.empty_sub')}</p>{/if}
				{#if !items.length && canWrite()}
					<a class="btn primary" style="margin-top: 16px" href="/c/{cid}/purchase-orders/new"><Icon name="plus" size={18} />{t('po.new')}</a>
				{/if}
			</div>
		{/if}
	</section>
</div>

<style>
	.filters {
		margin-block-end: var(--s2);
		gap: var(--s1);
	}
	.search {
		position: relative;
		display: flex;
		align-items: center;
	}
	.search :global(svg) {
		position: absolute;
		inset-inline-start: 12px;
		color: var(--faint);
		pointer-events: none;
	}
	.search input {
		padding-inline-start: 40px;
	}
	.status {
		width: auto;
		min-width: 160px;
	}
	.narrow {
		display: block;
	}
	.wide {
		display: none;
	}
	@media (min-width: 720px) {
		.narrow {
			display: none;
		}
		.wide {
			display: block;
		}
	}
</style>
