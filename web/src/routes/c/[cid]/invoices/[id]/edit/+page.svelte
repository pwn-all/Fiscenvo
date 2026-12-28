<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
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

	async function load() {
		const here = page.url.pathname;
		const found = await get<Invoice>(`/api/companies/${cid}/invoices/${id}`);
		if (page.url.pathname !== here) return;
		// Issued meanwhile (Back after issuing it, a bookmark): its own page, which Back then leaves too.
		if (found.status !== 'draft') return void (await goto(here.replace(/\/edit\/?$/, ''), { replaceState: true }));
		invoice = found;
	}
	$effect(() => {
		void [cid, id];
		untrack(() => load().catch((e) => (error = errorText(e))));
	});
</script>

<svelte:head><title>{t('ed.edit')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head"><h1>{t('ed.edit')}</h1></div>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !invoice}
		<div class="skeleton" style="height: 320px"></div>
	{:else}
		{#key invoice.updated_at}<InvoiceEditor {cid} {invoice} kind={invoice.kind} onreload={load} />{/key}
	{/if}
</div>
