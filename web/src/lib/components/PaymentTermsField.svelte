<script lang="ts">
	// Payment terms of a customer or a supplier (docs/SUPPLIERS.md "Payment terms"): days to pay, optionally counted from
	// the end of the document's month. Empty days: no terms of its own (`value` null).
	import { wholeInput } from '#lib/calc.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { PaymentTerms } from '#lib/types.ts';
	import Field from './Field.svelte';

	let {
		id,
		value = $bindable(),
		hint,
		error,
		section = false
	}: { id: string; value: PaymentTerms | null | undefined; hint: string; error?: string | null; section?: boolean } = $props();

	// svelte-ignore state_referenced_locally
	let days = $state(value ? String(value.days) : '');
	// svelte-ignore state_referenced_locally
	let eom = $state(value?.end_of_month ?? false);
	$effect(() => {
		const n = wholeInput(days, 999);
		value = n ? { days: Number(n), end_of_month: eom } : null;
	});
</script>

<fieldset class="terms stack tight">
	<legend class={section ? 'section-title' : 'label'}>{t('terms.label')}</legend>
	<div class="row wrap">
		<div class="days"><Field id="{id}-days" label={t('terms.days')} bind:value={days} inputmode="numeric" maxlength={3} dir="ltr" optional {error} /></div>
		<label class="check"><input type="checkbox" bind:checked={eom} disabled={!days.trim()} /><span>{t('terms.eom')}</span></label>
	</div>
	<span class="hint">{hint}</span>
</fieldset>

<style>
	.terms {
		border: 0;
		padding: 0;
		margin: 0;
		min-width: 0;
	}
	legend {
		padding: 0;
	}
	.days {
		inline-size: 10rem;
	}
	.row {
		align-items: end;
		gap: var(--s1) var(--s3);
	}
</style>
