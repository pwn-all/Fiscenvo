<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { post } from '#lib/api.ts';
	import { toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { InvoiceInput } from '#lib/types.ts';
	import type { Quote } from '#lib/sales.ts';
	import InvoiceEditor from '#lib/components/InvoiceEditor.svelte';

	const cid = $derived(page.params.cid!);

	async function save(input: InvoiceInput) {
		const q = await post<Quote>(`/api/companies/${cid}/quotes`, input);
		toast(t('sq.saved'));
		await goto(`/c/${cid}/quotes/${q.id}`);
	}
</script>

<svelte:head><title>{t('sq.new')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/quotes" class="small"><span class="back-arrow">←</span> {t('sq.title')}</a>
			<h1>{t('sq.new')}</h1>
		</div>
	</div>
	<InvoiceEditor {cid} mode="quote" onsave={save} />
</div>
