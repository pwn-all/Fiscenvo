<script lang="ts">
	import { t } from '#lib/i18n/index.svelte.ts';
	import { money, date } from '#lib/format.ts';
	import type { ProviderBalance } from '#lib/bank.ts';
	let { balance: b }: { balance: ProviderBalance } = $props();
</script>

<span class="small cmp" class:muted={b.ok}>
	{#if b.provider && b.date}
		<span>{date(b.date)}</span> · <span>{t('mny.cmp_provider', { amount: money(b.provider, b.currency) })}</span> ·
		<span>{t('mny.cmp_book', { amount: money(b.book, b.currency) })}</span> ·
		<span>{t('mny.cmp_difference', { amount: money(b.difference, b.currency) })}</span>
	{:else}
		{t('mny.no_balance')}
	{/if}
</span>

<style>
	/* Lines break between the figures, never inside one. */
	.cmp span {
		white-space: nowrap;
	}
</style>
