<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { get, put } from '#lib/api.ts';
	import { errorText, toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Invoice, InvoiceInput } from '#lib/types.ts';
	import type { Quote } from '#lib/sales.ts';
	import InvoiceEditor from '#lib/components/InvoiceEditor.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	let quote = $state<Quote | null>(null);
	let error = $state('');

	$effect(() => {
		const path = `/api/companies/${cid}/quotes/${id}`;
		untrack(async () => {
			try {
				quote = await get<Quote>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	async function save(input: InvoiceInput) {
		if (!quote || quote.id !== id) return;
		await put<Quote>(`/api/companies/${cid}/quotes/${id}`, { ...input, updated_at: quote.updated_at });
		toast(t('sq.saved'));
		await goto(`/c/${cid}/quotes/${id}`);
	}
</script>

<svelte:head><title>{t('sq.edit')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/quotes/{id}" class="small"><span class="back-arrow">←</span> {quote?.number ?? t('sq.title')}</a>
			<h1>{t('sq.edit')}</h1>
		</div>
	</div>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !quote}
		<div class="skeleton" style="height: 320px"></div>
	{:else if !['draft', 'sent', 'expired'].includes(quote.status)}
		<div class="alert warn">{t('sq.locked')}</div>
	{:else}
		<InvoiceEditor {cid} invoice={quote as unknown as Invoice} mode="quote" onsave={save} />
	{/if}
</div>
