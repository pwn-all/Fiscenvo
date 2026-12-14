<script lang="ts">
	// The pension section of the employee form (docs/PAYROLL.md "Pensions"): the fund, the day first insured (it
	// picks the cohort's rates), the home scheme's rates for a GCC national, the contribution salary.
	import { intlLocale, t } from '#lib/i18n/index.svelte.ts';
	import type { Pension, PensionScheme } from '#lib/payroll.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';

	let { pension = $bindable(), nationality, errors = {} }: { pension: Pension | null | undefined; nationality: string; errors?: Record<string, string> } = $props();

	const GCC = ['SA', 'KW', 'BH', 'OM', 'QA'];
	const COMPONENTS = ['basic', 'housing', 'transport', 'other_allowances'] as const;
	const region = (code: string) => new Intl.DisplayNames([intlLocale()], { type: 'region' }).of(code) ?? code;
	const schemes = $derived([
		{ value: '', label: t('pen.none'), hint: t('pen.none_hint') },
		{ value: 'gpssa', label: t('pen.gpssa'), hint: t('pen.gpssa_hint') },
		{ value: 'adpf', label: t('pen.adpf'), hint: t('pen.adpf_hint') },
		{ value: 'gcc', label: t('pen.gcc'), hint: t('pen.gcc_hint') }
	]);
	const scheme = $derived(pension?.scheme ?? '');
	// A national without a scheme is the usual mistake: say so where it is set.
	const expected = $derived(!pension && (nationality === 'AE' || GCC.includes(nationality)));

	function choose(v: string) {
		if (!v) pension = null;
		else pension = { ...(pension ?? { registered_on: '' }), scheme: v as PensionScheme, country: v === 'gcc' ? (pension?.country ?? (GCC.includes(nationality) ? nationality : undefined)) : undefined };
	}
	function toggle(c: string, on: boolean) {
		if (!pension) return;
		const now = pension.components?.length ? pension.components : [...COMPONENTS];
		pension.components = on ? [...new Set([...now, c])] : now.filter((x) => x !== c);
	}
	const has = (c: string) => !pension?.components?.length || pension.components.includes(c);
</script>

<span class="section-title">{t('pen.title')}</span>
<Picker id="emp-pen" label={t('pen.scheme')} value={scheme} options={schemes} onchange={choose} error={errors['pension.scheme']} />
{#if expected}<p class="small muted" role="note">{t('pen.expected')}</p>{/if}
{#if pension}
	<div class="grid c2">
		<Field id="emp-pen-since" label={t('pen.registered_on')} type="date" bind:value={pension.registered_on} hint={t('pen.registered_on_hint')} error={errors['pension.registered_on']} />
		<Field id="emp-pen-no" label={t('pen.number')} bind:value={pension.number} optional dir="ltr" error={errors['pension.number']} />
		{#if pension.scheme === 'gcc'}
			<Picker id="emp-pen-country" label={t('pen.country')} value={pension.country ?? ''} options={GCC.map((c) => ({ value: c, label: region(c) }))} onchange={(c) => pension && (pension.country = c)} error={errors['pension.country']} />
		{/if}
	</div>
	<div class="grid c3">
		<Field id="emp-pen-ee" label={t('pen.employee_rate')} bind:value={pension.employee_rate} inputmode="decimal" dir="ltr" optional={pension.scheme !== 'gcc'} error={errors['pension.employee_rate']} />
		<Field id="emp-pen-er" label={t('pen.employer_rate')} bind:value={pension.employer_rate} inputmode="decimal" dir="ltr" optional={pension.scheme !== 'gcc'} error={errors['pension.employer_rate']} />
		<Field id="emp-pen-gov" label={t('pen.government_rate')} bind:value={pension.government_rate} inputmode="decimal" dir="ltr" optional error={errors['pension.government_rate']} />
	</div>
	<p class="small muted">{pension.scheme === 'gcc' ? t('pen.gcc_rates_hint') : t('pen.rates_hint')}</p>
	<Field id="emp-pen-salary" label={t('pen.salary')} bind:value={pension.salary} inputmode="decimal" dir="ltr" optional hint={t('pen.salary_hint')} error={errors['pension.salary']} />
	{#if !pension.salary}
		<fieldset class="components">
			<legend class="small">{t('pen.components')}</legend>
			<div class="row wrap">
				{#each COMPONENTS as c (c)}
					<label class="check"><input type="checkbox" checked={has(c)} onchange={(e) => toggle(c, e.currentTarget.checked)} /><span>{t(`pen.c_${c}`)}</span></label>
				{/each}
			</div>
		</fieldset>
	{/if}
	<label class="check"><input type="checkbox" bind:checked={pension.gratuity} /><span>{t('pen.gratuity')}</span></label>
{/if}

<style>
	.components {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.components legend {
		margin-block-end: 6px;
		color: var(--muted);
	}
	.wrap {
		flex-wrap: wrap;
		gap: var(--s1) var(--s2);
	}
</style>
