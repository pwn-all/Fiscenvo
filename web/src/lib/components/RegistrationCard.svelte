<script lang="ts">
	// The VAT registration thresholds over the last 12 months (docs/TAX-FILING.md "Registration thresholds").
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { Registration } from '#lib/types.ts';

	let { r }: { r: Registration } = $props();
	const tone = { required: 'danger', expected: 'warn', voluntary: 'info', deregistration_due: 'warn' } as const;
</script>

<section class="card stack">
	<div class="row between wrap">
		<h2>{t('regt.title')}</h2>
		<span class="badge {r.status ? tone[r.status] : 'ok'}">{r.status ? t(`reg.st.${r.status}`, { date: date(r.apply_by ?? '') }) : t(r.supplies ? 'reg.st.none' : 'reg.st.group')}</span>
	</div>
	<p class="small muted">{t('reg.hint')}</p>
	{#if r.group}<p class="small">{t(`reg.group.${r.group}`)}</p>{/if}
	{#if r.supplies}
		<dl class="facts">
			<dt>{t('reg.supplies', { from: date(r.from ?? ''), to: date(r.to ?? '') })}</dt>
			<dd class="num">{money(r.supplies)}</dd>
			<dt>{t('reg.expenses')}</dt>
			<dd class="num">{money(r.expenses ?? '')}</dd>
			{#if !r.registered && r.since}
				<dt>{t('reg.since')}</dt>
				<dd>{date(r.since)}</dd>
			{/if}
			<dt>{t('reg.upcoming')}</dt>
			<dd class="num">{money(r.upcoming ?? '')}</dd>
			<dt>{t('reg.upcoming_expenses')}</dt>
			<dd class="num">{money(r.upcoming_expenses ?? '')}</dd>
		</dl>
	{/if}
	{#if r.status === 'required' || r.status === 'deregistration_due'}<p class="small">{t('reg.penalty')}</p>{/if}
</section>

<style>
	.facts {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto;
		gap: 6px var(--s2);
		margin: 0;
	}
	.facts dd {
		margin: 0;
		font-weight: 600;
	}
	.wrap {
		flex-wrap: wrap;
		gap: var(--s2);
	}
</style>
