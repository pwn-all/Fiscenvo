<script lang="ts">
	import { applyLocale, i18n, t } from '#lib/i18n/index.svelte.ts';
	import Icon from './Icon.svelte';
	let { compact = false }: { compact?: boolean } = $props();
	const other = $derived(i18n.locale === 'en' ? 'ar' : 'en');
</script>

<button
	type="button"
	class="btn ghost {compact ? 'sm' : ''}"
	lang={other}
	aria-label="{t('nav.language')}: {t(`lang.${other}`)}"
	onclick={() => applyLocale(other)}
>
	<Icon name="globe" size={18} />
	{t(`lang.${other}`)}
</button>
