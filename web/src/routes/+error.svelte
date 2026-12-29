<script lang="ts">
	import { page } from '$app/state';
	import { t } from '#lib/i18n/index.svelte.ts';
	const missing = $derived(page.status === 404);
	const title = $derived(missing ? t('common.missing_title') : t('common.error_title'));
</script>

<svelte:head><title>{title}</title></svelte:head>

<div class="page narrow stack">
	<h1>{title}</h1>
	{#if missing}<p class="muted">{t('common.missing_body')}</p>{/if}
	<div class="row">
		<a class="btn primary" href="/">{t('common.home')}</a>
		{#if !missing}<button type="button" class="btn" onclick={() => location.reload()}>{t('common.retry')}</button>{/if}
	</div>
</div>
