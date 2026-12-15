<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { get } from '#lib/api.ts';
	import { canWrite, errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { DELIVERY_TONE, FILL_TONE, type DeliveryStatus, type DeliverySummary } from '#lib/orders.ts';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	let items = $state<DeliverySummary[] | null>(null);
	let error = $state('');
	let q = $state('');
	let filter = $state<'all' | 'to_invoice' | DeliveryStatus>(page.url.searchParams.get('filter') === 'to_invoice' ? 'to_invoice' : 'all');

	$effect(() => {
		const path = `/api/companies/${cid}/delivery-notes`;
		untrack(async () => {
			items = null;
			try {
				items = await get<DeliverySummary[]>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	const toInvoice = (i: DeliverySummary) => i.status === 'delivered' && i.invoiced !== 'full';
	const shown = $derived(
		(items ?? []).filter(
			(i) =>
				(filter === 'all' || (filter === 'to_invoice' ? toInvoice(i) : i.status === filter)) &&
				`${i.number} ${i.order_number ?? ''} ${i.customer_name}`.toLowerCase().includes(q.trim().toLowerCase())
		)
	);
	const statuses: DeliveryStatus[] = ['draft', 'delivered', 'cancelled'];
	const href = (i: DeliverySummary) => `/c/${cid}/deliveries/${i.id}`;
</script>

<svelte:head><title>{t('dlv.title')} · {t('app.name')}</title></svelte:head>

{#snippet badges(i: DeliverySummary)}
	<span class="row tight-row">
		<span class="badge {DELIVERY_TONE[i.status]}">{tc('dls', i.status)}</span>
		{#if i.status === 'delivered'}<span class="badge {FILL_TONE[i.invoiced]}">{tc('so.invoiced', i.invoiced)}</span>{/if}
		{#if i.overdue}<span class="badge danger" title={t('so.deadline_hint')}><Icon name="alert" size={12} />{t('so.vat_late')}</span>{/if}
	</span>
{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/orders" class="small"><span class="back-arrow">←</span> {t('so.title')}</a>
			<h1>{t('dlv.title')}</h1>
			<p class="muted small">{t('dlv.intro')}</p>
		</div>
		{#if canWrite()}<a class="btn primary" href="/c/{cid}/deliveries/new"><Icon name="plus" size={18} />{t('dlv.new')}</a>{/if}
	</div>

	<div class="row filters">
		<div class="search grow">
			<Icon name="search" size={18} />
			<input type="search" placeholder={t('inv.search')} aria-label={t('inv.search')} bind:value={q} />
		</div>
		<select aria-label={t('so.status')} bind:value={filter} class="status">
			<option value="all">{t('so.f_all')}</option>
			<option value="to_invoice">{t('so.f_to_invoice')}</option>
			{#each statuses as s (s)}<option value={s}>{tc('dls', s)}</option>{/each}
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
							<th>{t('dlv.number')}</th>
							<th>{t('sq.customer')}</th>
							<th>{t('dlv.order')}</th>
							<th>{t('dlv.date')}</th>
							<th>{t('so.deadline')}</th>
							<th>{t('so.status')}</th>
						</tr>
					</thead>
					<tbody>
						{#each shown as i (i.id)}
							<tr class="link" onclick={() => goto(href(i))}>
								<td class="nowrap"><a href={href(i)} class="strong mono">{i.number}</a></td>
								<td>{i.customer_name}</td>
								<td class="mono">{i.order_number ?? '—'}</td>
								<td>{date(i.date)}{#if i.received}<span class="small muted"> · {t('dlv.signed')}</span>{/if}</td>
								<td>{i.status === 'delivered' && i.invoiced !== 'full' ? date(i.deadline) : '—'}</td>
								<td>{@render badges(i)}</td>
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
									<span class="small mono muted">{i.order_number ?? ''}</span>
								</div>
								<div class="row between small muted">
									<span class="mono">{i.number} · {date(i.date)}</span>
									{@render badges(i)}
								</div>
							</div>
							<Icon name="chevron" size={18} />
						</a>
					</li>
				{/each}
			</ul>
		{:else}
			<div class="empty">
				<h3>{items.length ? t('inv.empty_filtered') : t('dlv.empty')}</h3>
				{#if !items.length}<p>{t('dlv.empty_sub')}</p>{/if}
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
