<script lang="ts">
	import { t } from '#lib/i18n/index.svelte.ts';
	import { decimalInput } from '#lib/calc.ts';
	import Field from './Field.svelte';

	let { errors }: { errors: Record<string, string> } = $props();
	let issued = $state('');
	let payable = $state('');

	export function answer() {
		if (!issued) return undefined;
		return { issued: issued === 'yes', payable: issued === 'yes' ? decimalInput(payable).trim() || undefined : undefined };
	}
</script>

<Field id="vd-assessment" label={t('vd.tax_assessment')} bind:value={issued} placeholder="—"
	options={[{ value: 'yes', label: t('common.yes') }, { value: 'no', label: t('common.no') }]} error={errors.tax_assessment} />
{#if issued === 'yes'}
	<Field id="vd-assessed-payable" label={t('vd.assessed_payable')} bind:value={payable} inputmode="decimal" error={errors.assessed_payable} />
{/if}
