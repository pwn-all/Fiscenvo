<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Invoice } from '#lib/types.ts';
	import InvoiceEditor from '#lib/components/InvoiceEditor.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	let invoice = $state<Invoice | null>(null);
	let error = $state('');

	$effect(() => {
		const path = `/api/companies/${cid}/invoices/${id}`;
		untrack(async () => {
			try {
				invoice = await get<Invoice>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});
</script>

<svelte:head><title>{t('ed.edit')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head"><h1>{t('ed.edit')}</h1></div>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !invoice}
		<div class="skeleton" style="height: 320px"></div>
	{:else if invoice.status !== 'draft'}
		<div class="alert warn">{t('err.conflict')}</div>
	{:else}
		<InvoiceEditor {cid} {invoice} kind={invoice.kind} />
	{/if}
</div>
