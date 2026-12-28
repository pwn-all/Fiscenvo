<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Recurring } from '#lib/sales.ts';
	import RecurringForm from '#lib/components/RecurringForm.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	let existing = $state<Recurring | null>(null);
	let error = $state('');

	async function load() {
		existing = await get<Recurring>(`/api/companies/${cid}/recurring/${id}`);
	}
	$effect(() => {
		void [cid, id];
		untrack(() => load().catch((e) => (error = errorText(e))));
	});
</script>

<svelte:head><title>{t('rec.edit')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/recurring/{id}" class="small"><span class="back-arrow">←</span> {existing?.name ?? t('rec.title')}</a>
			<h1>{t('rec.edit')}</h1>
		</div>
	</div>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !existing}
		<div class="skeleton" style="height: 320px"></div>
	{:else}
		{#key existing.updated_at}<RecurringForm {cid} {existing} onreload={load} />{/key}
	{/if}
</div>
