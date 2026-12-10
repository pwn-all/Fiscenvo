<script lang="ts">
	import { page } from '$app/state';
	import { t } from '#lib/i18n/index.svelte.ts';
	import InvoiceEditor from '#lib/components/InvoiceEditor.svelte';

	const cid = $derived(page.params.cid!);
	const kind = $derived(page.url.searchParams.get('kind') === 'credit_note' ? 'credit_note' : 'invoice');
	const title = $derived(kind === 'credit_note' ? t('ed.new_credit') : t('ed.new_invoice'));
</script>

<svelte:head><title>{title} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head"><h1>{title}</h1></div>
	{#key kind}<InvoiceEditor {cid} {kind} />{/key}
</div>
