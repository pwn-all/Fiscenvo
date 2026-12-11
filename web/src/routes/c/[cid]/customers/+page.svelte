<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { canWrite, errorText, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { Customer } from '#lib/types.ts';
	import CustomerForm from '#lib/components/CustomerForm.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	let items = $state<Customer[] | null>(null);
	let error = $state('');
	let q = $state('');
	let open = $state(false);

	$effect(() => {
		const id = cid;
		untrack(async () => {
			items = null;
			try {
				items = await get<Customer[]>(`/api/companies/${id}/customers`);
				if (page.url.searchParams.has('new') && canWrite()) open = true; // dashboard quick action
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	const shown = $derived(
		(items ?? [])
			.filter((c) => `${c.name} ${c.legal_name ?? ''} ${c.trn ?? ''} ${c.email ?? ''}`.toLowerCase().includes(q.trim().toLowerCase()))
			.sort((a, b) => a.name.localeCompare(b.name))
	);

	function saved(c: Customer) {
		const list = items ?? [];
		const i = list.findIndex((x) => x.id === c.id);
		items = i >= 0 ? list.with(i, c) : [...list, c];
		open = false;
		toast(t('cust.saved'));
	}
</script>

<svelte:head><title>{t('cust.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<h1>{t('cust.title')}</h1>
		{#if canWrite()}<button class="btn primary" onclick={() => (open = true)}><Icon name="plus" size={18} />{t('cust.new')}</button>{/if}
	</div>

	{#if items?.length}
		<div class="search" style="margin-bottom: 16px">
			<input type="search" placeholder={t('cust.search')} aria-label={t('cust.search')} bind:value={q} />
		</div>
	{/if}

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
		{:else if !items.length}
			<div class="empty">
				<h3>{t('cust.empty')}</h3>
				<p>{t('cust.empty_sub')}</p>
				{#if canWrite()}<button class="btn primary" style="margin-top: 16px" onclick={() => (open = true)}><Icon name="plus" size={18} />{t('cust.new')}</button>{/if}
			</div>
		{:else}
			<ul class="list">
				{#each shown as c (c.id)}
					<li>
						<a class="list-item item" href="/c/{cid}/customers/{c.id}">
							<span class="avatar" aria-hidden="true">{c.name.slice(0, 1).toUpperCase()}</span>
							<span class="grow stack tight">
								<span class="strong">{c.name}</span>
								<span class="small muted">
									{tc('kind', c.kind)}{#if c.trn} · TRN <span class="mono">{c.trn}</span>{/if}{#if c.address.city} · {c.address.city}{/if}
								</span>
							</span>
							<Icon name="chevron" size={18} />
						</a>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<Modal bind:open title={t('cust.new')} wide>
	{#if open}<CustomerForm {cid} onsaved={saved} oncancel={() => (open = false)} />{/if}
</Modal>

<style>
	.item {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.item:hover {
		background: var(--surface-2);
		text-decoration: none;
	}
	.avatar {
		display: grid;
		place-items: center;
		width: 40px;
		height: 40px;
		border-radius: 50%;
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 650;
		flex: none;
	}
	.item :global(svg) {
		color: var(--faint);
	}
</style>
