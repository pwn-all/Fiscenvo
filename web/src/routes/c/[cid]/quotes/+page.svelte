<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { get } from '#lib/api.ts';
	import { canWrite, errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { QuoteStatus, QuoteSummary } from '#lib/sales.ts';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	let items = $state<QuoteSummary[] | null>(null);
	let error = $state('');
	let q = $state('');
	let filter = $state<'all' | QuoteStatus>('all');

	$effect(() => {
		const path = `/api/companies/${cid}/quotes`;
		untrack(async () => {
			items = null;
			try {
				items = await get<QuoteSummary[]>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	const shown = $derived(
		(items ?? []).filter(
			(i) => (filter === 'all' || i.status === filter) && `${i.number} ${i.customer_name}`.toLowerCase().includes(q.trim().toLowerCase())
		)
	);
	const statuses: QuoteStatus[] = ['draft', 'sent', 'accepted', 'expired', 'declined', 'converted'];
	const href = (i: QuoteSummary) => `/c/${cid}/quotes/${i.id}`;
</script>

<svelte:head><title>{t('sq.title')} · {t('app.name')}</title></svelte:head>

{#snippet badge(s: QuoteStatus)}
	<span class="badge {({ draft: '', sent: 'info', accepted: 'ok', expired: 'warn', declined: 'danger', converted: 'accent' })[s]}">{tc('sqs', s)}</span>
{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('sq.title')}</h1>
			<p class="muted small">{t('sq.intro')}</p>
		</div>
		<div class="row">
			<a class="btn" href="/c/{cid}/recurring"><Icon name="refresh" size={18} />{t('sq.recurring')}</a>
			{#if canWrite()}<a class="btn primary" href="/c/{cid}/quotes/new"><Icon name="plus" size={18} />{t('sq.new')}</a>{/if}
		</div>
	</div>

	<div class="row filters">
		<div class="search grow">
			<Icon name="search" size={18} />
			<input type="search" placeholder={t('inv.search')} aria-label={t('inv.search')} bind:value={q} />
		</div>
		<select aria-label={t('sq.status')} bind:value={filter} class="status">
			<option value="all">{t('sq.all')}</option>
			{#each statuses as s (s)}<option value={s}>{tc('sqs', s)}</option>{/each}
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
							<th>{t('sq.number')}</th>
							<th>{t('sq.customer')}</th>
							<th>{t('sq.date')}</th>
							<th>{t('sq.valid_until')}</th>
							<th class="num">{t('sq.total')}</th>
							<th>{t('sq.status')}</th>
						</tr>
					</thead>
					<tbody>
						{#each shown as i (i.id)}
							<tr class="link" onclick={() => goto(href(i))}>
								<td><a href={href(i)} class="strong mono">{i.number}</a></td>
								<td>{i.customer_name}</td>
								<td>{date(i.issue_date)}</td>
								<td>{date(i.valid_until)}</td>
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
									<span class="strong">{i.customer_name}</span>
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
				<h3>{items.length ? t('inv.empty_filtered') : t('sq.empty')}</h3>
				{#if !items.length}<p>{t('sq.empty_sub')}</p>{/if}
				{#if !items.length && canWrite()}
					<a class="btn primary" style="margin-top: 16px" href="/c/{cid}/quotes/new"><Icon name="plus" size={18} />{t('sq.new')}</a>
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
