<script lang="ts">
	import { t } from '#lib/i18n/index.svelte.ts';
	import { money } from '#lib/format.ts';
	import type { Bill, SupplierBill } from '#lib/suppliers.ts';

	let { bill: b }: { bill: Bill | SupplierBill } = $props();
</script>

<span class="stack tight" style="text-align: end">
	{#if b.original_amount != null}
		<span class="small muted">{t('sp.original')}</span>
		<span class="num strong">{money(b.original_amount, b.currency)}</span>
	{:else if b.state === 'paid' && Number(b.amount) > 0}
		<span class="num strong">{money(b.amount, b.currency)}</span>
	{/if}
	<span class="small muted">{t('sp.outstanding')}</span>
	<span class="num">{money(b.outstanding ?? (b.state === 'paid' ? '0' : b.amount), b.currency)}</span>
</span>
