<script lang="ts">
	// The app language, each name written in its own language.
	import { applyLocale, i18n, LOCALES, t, type Locale } from '#lib/i18n/index.svelte.ts';
	import Icon from './Icon.svelte';
	let { compact = false }: { compact?: boolean } = $props();
</script>

<label class="lang" class:compact>
	<Icon name="globe" size={18} />
	<span class="sr-only">{t('nav.language')}</span>
	<select value={i18n.locale} onchange={(e) => applyLocale(e.currentTarget.value as Locale)}>
		{#each LOCALES as l (l)}<option value={l} lang={l}>{t(`lang.${l}`)}</option>{/each}
	</select>
</label>

<style>
	.lang {
		position: relative;
		display: inline-flex;
		align-items: center;
		gap: 6px;
		color: var(--muted);
	}
	.lang :global(svg) {
		position: absolute;
		inset-inline-start: 12px;
		pointer-events: none;
	}
	select {
		width: auto;
		min-height: 40px;
		padding-block: 6px;
		padding-inline: 38px 36px;
		border-radius: 999px;
		background-color: transparent;
		font-size: 0.9rem;
	}
	select:hover {
		background-color: var(--surface-2);
	}
	.compact select {
		min-height: 36px;
		font-size: 0.85rem;
	}
</style>
