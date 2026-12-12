<script lang="ts">
	// How a VAT return shares out the input VAT of a partly exempt company, and the yearly correction it
	// carries (Executive Regulation Art. 55; docs/TAX-FILING.md "Partial exemption").
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { VatRecovery } from '#lib/types.ts';

	let { r }: { r: VatRecovery } = $props();
	const pct = (computed: boolean, p: string) => (computed ? `${Number(p)}%` : '—');
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('vr.section')}</h2>
		<p class="small muted">
			{t(`vr.method.${r.method}`)}{#if r.reference} · <span dir="ltr">{r.reference}</span>{/if}
			{#if r.method !== 'alternative'} · {t(`vr.basis.${r.basis}`)}{/if}
		</p>
	</div>
	<div class="table-wrap">
		<table class="table">
			<tbody>
				{#if r.basis === 'supplies' && r.supplies}
					<tr><td>{t('vr.taxable_supplies')}</td><td class="num">{money(r.supplies.taxable)}</td></tr>
					<tr><td>{t('vr.total_supplies')}</td><td class="num">{money(r.supplies.total)}</td></tr>
					{#if Number(r.supplies.capital_assets)}<tr><td>{t('vr.capital_assets')}</td><td class="num">{money(r.supplies.capital_assets)}</td></tr>{/if}
				{/if}
				<tr><td>{t('vr.taxable_input')}</td><td class="num">{money(r.input_tax.taxable)}</td></tr>
				<tr><td>{t('vr.exempt_input')}</td><td class="num">{money(r.input_tax.exempt)}</td></tr>
				<tr><td>{t('vr.residual_input')}</td><td class="num">{money(r.input_tax.residual)}</td></tr>
				<tr><td>{t('vr.percent_label')}</td><td class="num strong">{pct(r.computed, r.percent)}</td></tr>
				<tr class="total"><td>{t('vr.recovered')}</td><td class="num">{money(r.recoverable)}</td></tr>
			</tbody>
		</table>
	</div>
	{#if !r.computed && Number(r.input_tax.residual)}<p class="alert warn small">{t('vr.not_computed')}</p>{/if}

	{#if r.annual}
		{@const w = r.annual}
		<h3>{t('vr.annual', { from: date(w.year_start), to: date(w.year_end) })}</h3>
		<div class="table-wrap">
			<table class="table">
				<tbody>
					<tr><td>{t('vr.residual_input')}</td><td class="num">{money(w.input_tax.residual)}</td></tr>
					<tr><td>{t('vr.annual_recovered')}</td><td class="num">{money(w.recovered)}</td></tr>
					<tr><td>{t('vr.annual_recoverable', { percent: w.computed ? String(Number(w.percent)) : '—' })}</td><td class="num">{money(w.recoverable)}</td></tr>
					<tr class="total"><td>{t('vr.annual_adjustment')}</td><td class="num">{money(w.adjustment)}</td></tr>
				</tbody>
			</table>
		</div>
		<p class="small muted">{t('vr.actual_use')}</p>
	{/if}
</section>

<style>
	h3 {
		margin: 0;
		font-size: 1rem;
	}
	tr.total td {
		font-weight: 600;
	}
</style>
