<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { get } from '#lib/api.ts';
	import { canWrite, errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { FILL_TONE, ORDER_TONE, type Fill, type OrderStatus, type OrderSummary } from '#lib/orders.ts';
	import Icon from '#lib/components/Icon.svelte';
	import OrderReports from '#lib/components/OrderReports.svelte';

	const cid = $derived(page.params.cid!);
	let tab = $state<'orders' | 'reports'>(page.url.searchParams.get('tab') === 'reports' ? 'reports' : 'orders');
	let items = $state<OrderSummary[] | null>(null);
	let error = $state('');
	let q = $state('');
	let filter = $state<'all' | 'open' | 'to_invoice' | OrderStatus>('open');

	$effect(() => {
		const path = `/api/companies/${cid}/sales-orders`;
		untrack(async () => {
			items = null;
			try {
				items = await get<OrderSummary[]>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	const keep = (i: OrderSummary) =>
		filter === 'all' ||
		(filter === 'open' ? i.status === 'draft' || i.status === 'confirmed' : filter === 'to_invoice' ? i.to_invoice : i.status === filter);
	const shown = $derived(
		(items ?? []).filter((i) => keep(i) && `${i.number} ${i.customer_name}`.toLowerCase().includes(q.trim().toLowerCase()))
	);
	const statuses: OrderStatus[] = ['draft', 'confirmed', 'closed', 'cancelled'];
	const href = (i: OrderSummary) => `/c/${cid}/orders/${i.id}`;
</script>

<svelte:head><title>{t('so.title')} · {t('app.name')}</title></svelte:head>

{#snippet fill(kind: 'delivered' | 'invoiced', f: Fill | null)}
	{#if f}<span class="badge {FILL_TONE[f]}">{tc(`so.${kind}`, f)}</span>{:else}<span class="muted small">—</span>{/if}
{/snippet}

{#snippet status(i: OrderSummary)}
	<span class="row tight-row">
		<span class="badge {ORDER_TONE[i.status]}">{tc('sos', i.status)}</span>
		{#if i.overdue}<span class="badge danger" title={t('so.deadline_hint')}><Icon name="alert" size={12} />{t('so.vat_late')}</span>{/if}
	</span>
{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('so.title')}</h1>
			<p class="muted small">{t('so.intro')}</p>
		</div>
		<div class="row">
			<a class="btn" href="/c/{cid}/deliveries"><Icon name="box" size={18} />{t('dlv.title')}</a>
			{#if canWrite()}<a class="btn primary" href="/c/{cid}/orders/new"><Icon name="plus" size={18} />{t('so.new')}</a>{/if}
		</div>
	</div>

	<div class="tabs seg" role="tablist" aria-label={t('so.title')}>
		<button role="tab" aria-selected={tab === 'orders'} onclick={() => (tab = 'orders')}>{t('so.tab_orders')}</button>
		<button role="tab" aria-selected={tab === 'reports'} onclick={() => (tab = 'reports')}>{t('so.tab_reports')}</button>
	</div>

	{#if tab === 'reports'}
		<OrderReports {cid} />
	{:else}
		<div class="row filters">
			<div class="search grow">
				<Icon name="search" size={18} />
				<input type="search" placeholder={t('inv.search')} aria-label={t('inv.search')} bind:value={q} />
			</div>
			<select aria-label={t('so.status')} bind:value={filter} class="status">
				<option value="open">{t('so.f_open')}</option>
				<option value="to_invoice">{t('so.f_to_invoice')}</option>
				<option value="all">{t('so.f_all')}</option>
				{#each statuses as s (s)}<option value={s}>{tc('sos', s)}</option>{/each}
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
								<th>{t('so.number')}</th>
								<th>{t('sq.customer')}</th>
								<th>{t('sq.date')}</th>
								<th>{t('so.deliver_by')}</th>
								<th class="num">{t('sq.total')}</th>
								<th>{t('so.col_delivered')}</th>
								<th>{t('so.col_invoiced')}</th>
								<th>{t('so.status')}</th>
							</tr>
						</thead>
						<tbody>
							{#each shown as i (i.id)}
								<tr class="link" onclick={() => goto(href(i))}>
									<td class="nowrap"><a href={href(i)} class="strong mono">{i.number}</a></td>
									<td>{i.customer_name}</td>
									<td class="nowrap">{date(i.issue_date)}</td>
									<td class="nowrap">{date(i.delivery_date)}</td>
									<td class="num nowrap">{money(i.total, i.currency)}</td>
									<td>{@render fill('delivered', i.delivered)}</td>
									<td>{@render fill('invoiced', i.invoiced)}</td>
									<td>{@render status(i)}</td>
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
										<span class="strong">{i.customer_name}</span>
										<span class="num strong">{money(i.total, i.currency)}</span>
									</div>
									<div class="row between small muted">
										<span class="mono">{i.number} · {date(i.issue_date)}</span>
										{@render status(i)}
									</div>
									<div class="row small">{@render fill('delivered', i.delivered)}{@render fill('invoiced', i.invoiced)}</div>
								</div>
								<Icon name="chevron" size={18} />
							</a>
						</li>
					{/each}
				</ul>
			{:else}
				<div class="empty">
					<h3>{items.length ? t('inv.empty_filtered') : t('so.empty')}</h3>
					{#if !items.length}<p>{t('so.empty_sub')}</p>{/if}
					{#if !items.length && canWrite()}
						<a class="btn primary" style="margin-top: 16px" href="/c/{cid}/orders/new"><Icon name="plus" size={18} />{t('so.new')}</a>
					{/if}
				</div>
			{/if}
		</section>
	{/if}
</div>

<style>
	.tabs {
		margin-block-end: var(--s2);
	}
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
		min-width: 180px;
	}
	.nowrap {
		white-space: nowrap;
	}
	.tight-row {
		gap: 4px;
		flex-wrap: wrap;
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
