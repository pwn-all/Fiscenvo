<script lang="ts">
	// The exception that lets a company recover input VAT on an employee benefit (Executive Regulation Art. 53(1)(c) as
	// amended by Cabinet Decision 149/2026; the cases of FTA Decision 17/2026). Without one the VAT is blocked.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { BENEFIT_EXCEPTIONS, POLICY_CASES, type EmployeeBenefit } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';

	let { id, value = $bindable(), disabled = false }: { id: string; value: EmployeeBenefit; disabled?: boolean } = $props();

	const exceptions = $derived(BENEFIT_EXCEPTIONS.map((e) => ({ value: e, label: t(`ben.ex.${e}`), hint: t(`ben.ex.${e}_hint`) })));
	const cases = $derived([{ value: '', label: t('common.none') }, ...POLICY_CASES.map((c) => ({ value: c, label: t(`ben.case.${c}`) }))]);
	let policyCase = $state(value.policy_case ?? '');
	let spouses = $state(String(value.spouses ?? 0));
	let children = $state(String(value.children ?? 0));
	$effect(() => {
		value.policy_case = (policyCase || null) as EmployeeBenefit['policy_case'];
		value.spouses = Math.min(Number(spouses) || 0, 4);
		value.children = Math.min(Number(children) || 0, 30);
	});
</script>

<div class="card soft stack tight">
	<strong>{t('ben.title')}</strong>
	<p class="small muted">{t('ben.intro')}</p>
	<Picker id="{id}-exception" label={t('ben.exception')} bind:value={value.exception} options={exceptions} {disabled} />
	{#if value.exception === 'contract_or_policy'}
		<div class="grid c2">
			<Field id="{id}-case" label={t('ben.case')} bind:value={policyCase} options={cases} {disabled} />
			<Field id="{id}-file" label={t('ben.policy_file')} bind:value={value.policy_file} optional hint={t('ben.policy_file_hint')} {disabled} />
		</div>
		<label class="check"><input type="checkbox" bind:checked={value.no_cash_alternative} {disabled} /><span>{t('ben.no_cash')}</span></label>
	{:else if value.exception === 'health_insurance'}
		<div class="grid c2">
			<Field id="{id}-spouses" label={t('ben.spouses')} bind:value={spouses} inputmode="numeric" dir="ltr" {disabled} />
			<Field id="{id}-children" label={t('ben.children')} bind:value={children} inputmode="numeric" dir="ltr" {disabled} />
		</div>
		<span class="hint">{t('ben.family_hint')}</span>
	{:else if value.exception === 'none'}
		<span class="hint">{t('ben.blocked')}</span>
	{/if}
</div>

<style>
	.soft {
		background: var(--accent-soft);
		border-color: transparent;
	}
</style>
