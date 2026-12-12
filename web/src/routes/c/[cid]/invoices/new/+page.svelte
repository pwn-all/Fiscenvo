<script lang="ts">
	import { page } from '$app/state';
	import { t } from '#lib/i18n/index.svelte.ts';
	import InvoiceEditor from '#lib/components/InvoiceEditor.svelte';

	const cid = $derived(page.params.cid!);
	const asked = $derived(page.url.searchParams.get('kind'));
	const kind = $derived(asked === 'credit_note' || asked === 'self_billed' ? asked : 'invoice');
	const title = $derived(kind === 'credit_note' ? t('ed.new_credit') : kind === 'self_billed' ? t('sb.new') : t('ed.new_invoice'));
</script>

<svelte:head><title>{title} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head"><h1>{title}</h1></div>
	{#key kind}<InvoiceEditor {cid} {kind} />{/key}
</div>
