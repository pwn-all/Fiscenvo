<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { t } from '#lib/i18n/index.svelte.ts';
	import PoForm from '#lib/components/PoForm.svelte';

	const cid = $derived(page.params.cid!);
</script>

<svelte:head><title>{t('po.new')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/purchase-orders" class="small"><span class="back-arrow">←</span> {t('po.title')}</a>
			<h1>{t('po.new')}</h1>
		</div>
	</div>
	<PoForm {cid} onsaved={(po) => goto(`/c/${cid}/purchase-orders/${po.id}`)} />
</div>
