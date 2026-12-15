<script lang="ts">
	import { page } from '$app/state';
	import { t } from '#lib/i18n/index.svelte.ts';
	import RecurringForm from '#lib/components/RecurringForm.svelte';

	const cid = $derived(page.params.cid!);
</script>

<svelte:head><title>{t('rec.new')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/recurring" class="small"><span class="back-arrow">←</span> {t('rec.title')}</a>
			<h1>{t('rec.new')}</h1>
		</div>
	</div>
	<RecurringForm {cid} />
</div>
