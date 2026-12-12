<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post } from '#lib/api.ts';
	import { canWrite, errorText, level, toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { InvoiceKind, InvoiceSummary } from '#lib/types.ts';
	import InvoiceList from '#lib/components/InvoiceList.svelte';
	import CustomFilters from '#lib/components/CustomFilters.svelte';
	import { linkNames, listFields, loadFields, passes, type FieldDef } from '#lib/custom.ts';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	const asked = page.url.searchParams.get('kind');
	let kind = $state<InvoiceKind>(asked === 'credit_note' || (asked === 'self_billed' && level('purchases') !== 'none') ? asked : 'invoice');
	let items = $state<InvoiceSummary[] | null>(null);
	let error = $state('');
	let q = $state('');
	let filter = $state<'all' | 'draft' | 'unpaid' | 'overdue' | 'paid'>('all');
	// Custom fields shown as columns, with filters for choices and yes/no (docs/CUSTOMIZATION.md).
	let listed = $state<FieldDef[]>([]);
	let custom = $state<Record<string, string>>({});
	let names = $state<Record<string, string>>({});

	async function load(id: string, k: string) {
		try {
			items = await get<InvoiceSummary[]>(`/api/companies/${id}/invoices?kind=${k}`);
			listed = k === 'self_billed' ? [] : listFields(await loadFields(id).catch(() => []), 'sales');
			names = await linkNames(id, listed);
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		const id = cid;
		const k = kind;
		untrack(() => {
			items = null;
			error = '';
			load(id, k);
		});
	});

	// Record card payments made through payment links since the last visit (best effort).
	$effect(() => {
		const id = cid;
		untrack(() =>
			post<{ recorded: number }>(`/api/companies/${id}/payments/sync`).then(
				(r) => {
					if (r.recorded > 0) {
						toast(t('olp.synced', { n: r.recorded }));
						load(id, kind);
					}
				},
				() => {}
			)
		);
	});

	const shown = $derived(
		(items ?? []).filter((i) => {
			const text = q.trim().toLowerCase();
			if (text && !`${i.number ?? ''} ${i.customer_name}`.toLowerCase().includes(text)) return false;
			if (!passes(i.custom_fields, custom)) return false;
			switch (filter) {
				case 'draft':
					return i.status === 'draft';
				case 'unpaid':
					return i.status === 'issued' && i.payment_status !== 'paid';
				case 'overdue':
					return i.status === 'issued' && i.overdue && i.payment_status !== 'paid';
				case 'paid':
					return i.status === 'issued' && i.payment_status === 'paid';
				default:
					return true;
			}
		})
	);

	const filters = $derived([
		{ value: 'all', label: t('common.all') },
		{ value: 'draft', label: t('status.draft') },
		{ value: 'unpaid', label: t('pay.unpaid') },
		{ value: 'overdue', label: t('inv.overdue') },
		{ value: 'paid', label: t('pay.paid') }
	]);
</script>

<svelte:head><title>{t('inv.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<h1>{t('inv.title')}</h1>
		{#if canWrite()}
			<div class="row">
				{#if kind === 'self_billed'}
					<!-- A self-billed invoice is a purchase too (docs/SECURITY-MODEL.md "Access per area"). -->
					{#if level('purchases') === 'full'}<a class="btn primary" href="/c/{cid}/invoices/new?kind=self_billed"><Icon name="plus" size={18} />{t('sb.new')}</a>{/if}
				{:else}
					<a class="btn" href="/c/{cid}/invoices/new?kind=credit_note">{t('inv.new_credit')}</a>
					<a class="btn primary" href="/c/{cid}/invoices/new"><Icon name="plus" size={18} />{t('inv.new')}</a>
				{/if}
			</div>
		{/if}
	</div>

	<div class="tabs" role="tablist">
		<button role="tab" aria-selected={kind === 'invoice'} onclick={() => (kind = 'invoice')}>{t('inv.tab_invoices')}</button>
		<button role="tab" aria-selected={kind === 'credit_note'} onclick={() => (kind = 'credit_note')}>{t('inv.tab_credit')}</button>
		{#if level('purchases') !== 'none'}<button role="tab" aria-selected={kind === 'self_billed'} onclick={() => (kind = 'self_billed')}>{t('sb.tab')}</button>{/if}
	</div>

	<div class="row filters">
		<div class="search grow">
			<Icon name="search" size={18} />
			<input type="search" placeholder={t('inv.search')} aria-label={t('inv.search')} bind:value={q} />
		</div>
		<select aria-label={t('inv.status_filter')} bind:value={filter} class="status">
			{#each filters as f (f.value)}<option value={f.value}>{f.label}</option>{/each}
		</select>
		<CustomFilters fields={listed} bind:filter={custom} />
	</div>

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3, 4, 5] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
		{:else if shown.length}
			<InvoiceList items={shown} {cid} fields={listed} {names} />
		{:else}
			<div class="empty">
				<h3>{items.length ? t('inv.empty_filtered') : kind === 'self_billed' ? t('sb.empty') : t('inv.empty')}</h3>
				{#if !items.length && kind === 'self_billed'}<p class="small muted">{t('sb.intro')}</p>{/if}
				{#if !items.length && canWrite()}
					<a class="btn primary" style="margin-top: 16px" href="/c/{cid}/invoices/new{kind === 'invoice' ? '' : `?kind=${kind}`}">
						<Icon name="plus" size={18} />{kind === 'credit_note' ? t('inv.new_credit') : kind === 'self_billed' ? t('sb.new') : t('inv.new')}
					</a>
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
</style>
