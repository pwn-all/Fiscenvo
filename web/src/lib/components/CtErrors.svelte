<script lang="ts">
	// Errors of earlier Tax Periods corrected in this Corporate Tax return (fields 9.5.1-9.5.4; docs/CORPORATE-TAX.md
	// "Errors of earlier periods"): the server works out what each adds to taxable income and tests its tax impact against AED 10,000.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { money } from '#lib/format.ts';
	import Field from './Field.svelte';

	type Row = { period: string; increase: string; revenue?: string; description: string };
	let {
		rows = $bindable(),
		errors,
		editable,
		addable = true,
		impacts
	}: { rows: Row[]; errors: Record<string, string>; editable: boolean; addable?: boolean; impacts: { period: string; increase: string; tax_impact: string | null; loss_unused?: string }[] } = $props();
	const err = (i: number, f: string) => errors[`ct_errors.${i}.${f}`];
	const impact = (p: string) => impacts.find((x) => x.period === p);
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('cte.title')}</h2>
		<p class="small muted">{t('cte.hint')}</p>
	</div>
	{#each rows as r, i (i)}
		{@const effect = impact(r.period)}
		<div class="grid c2 row-item">
			<Field id="cte-period-{i}" label={t('cte.period')} type="date" bind:value={r.period} readonly={!editable} error={err(i, 'period')} />
			<Field id="cte-increase-{i}" label={t('cte.increase')} bind:value={r.increase} inputmode="decimal" readonly={!editable} error={err(i, 'increase')} />
			<Field id="cte-revenue-{i}" label={t('cte.revenue')} hint={t('cte.revenue_hint')} bind:value={r.revenue as string} inputmode="decimal" readonly={!editable} error={err(i, 'revenue')} />
			<Field id="cte-desc-{i}" label={t('cte.description')} bind:value={r.description} maxlength={300} readonly={!editable} error={err(i, 'description')} />
			{#if effect?.tax_impact || editable}
				<div class="row between span2">
					<span class="small muted">{#if effect?.tax_impact}{t('cte.period_effect', { amount: money(effect.tax_impact), increase: money(effect.increase) })}{/if}{#if effect?.loss_unused}{' · '}{t('cte.loss_unused', { amount: money(effect.loss_unused) })}{/if}</span>
					{#if editable}<button type="button" class="btn ghost sm" onclick={() => (rows = rows.filter((_, k) => k !== i))}>{t('cte.remove')}</button>{/if}
				</div>
			{/if}
		</div>
	{/each}
	{#if editable && addable}
		<div><button type="button" class="btn" onclick={() => (rows = [...rows, { period: '', increase: '', description: '' }])}>{t('cte.add')}</button></div>
	{/if}
</section>

<style>
	.row-item {
		padding-block-end: var(--s2);
		border-block-end: 1px solid var(--border);
	}
	.span2 {
		grid-column: 1 / -1;
	}
</style>
