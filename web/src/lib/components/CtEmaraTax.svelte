<script lang="ts">
	// The Corporate Tax return as EmaraTax shows it (docs/CORPORATE-TAX.md "The return as EmaraTax shows it"): the
	// accounting schedule and the tax summary, lines 1-26, each amount with the whole dirhams to type in.
	import { intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, num } from '#lib/format.ts';
	import type { CtLine, CtSchedule, CtSummaryLine } from '#lib/types.ts';
	import Icon from './Icon.svelte';

	let {
		schedule,
		summary,
		audit,
		onexport
	}: {
		schedule: CtSchedule;
		summary: CtSummaryLine[];
		/** Audited statements required, and whether the return says they were. */
		audit: { required: boolean; reasons?: string[]; audited?: boolean | null; opinion?: string | null; auditor?: string | null };
		onexport?: (format: 'xlsx' | 'pdf') => void;
	} = $props();

	const SECTIONS = [
		['profit_or_loss', 'et.pl'],
		['comprehensive_income', 'et.oci'],
		['financial_position', 'et.sofp']
	] as const;
	// Totals EmaraTax works out from the lines above them.
	const TOTALS = new Set(['gross_profit', 'non_operating_expenses', 'net_interest', 'net_disposals', 'net_fx', 'net_profit', 'total_comprehensive_income', 'current_assets', 'non_current_assets', 'total_assets', 'total_liabilities', 'total_equity', 'total_equity_and_liabilities', 'before_losses', 'taxable_income', 'payable']);
	// Plain figures as EmaraTax has them: the amount to the fils, then whole dirhams ("—": a payroll total hidden).
	const exact = (a: string | null) => (a === null ? '—' : new Intl.NumberFormat(intlLocale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(Number(a)));
	const whole = (l: CtLine) => (l.aed === null ? '—' : num(l.aed, 0));
</script>

<section class="card stack et">
	<div class="card-title">
		<h2>{t('et.title')}</h2>
		{#if onexport}
			<div class="row">
				<button class="btn ghost sm" onclick={() => onexport('xlsx')}><Icon name="download" size={16} />XLSX</button>
				<button class="btn ghost sm" onclick={() => onexport('pdf')}><Icon name="download" size={16} />PDF</button>
			</div>
		{/if}
	</div>
	<p class="small muted">{t('et.hint')}</p>

	{#each SECTIONS as [key, title] (key)}
		{@const lines = schedule[key]}
		{#if lines}
			<h3>{t(title)}</h3>
			<div class="table-wrap">
				<table class="table">
					<thead><tr><th>{t('et.item')}</th><th class="num">{t('et.exact')}</th><th class="num">{t('et.aed')}</th></tr></thead>
					<tbody>
						{#each lines as l (l.key)}
							<tr class:strong={TOTALS.has(l.key)}><td>{tc('et', l.key)}</td><td class="num nowrap">{exact(l.amount)}</td><td class="num nowrap">{whole(l)}</td></tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	{/each}
	{#if !schedule.financial_position}<p class="small muted">{t('et.cash_basis')}</p>{/if}
	{#if schedule.intercompany_difference}<div class="alert warn">{t('et.difference', { amount: money(schedule.intercompany_difference) })}</div>{/if}

	<h3>{t('et.other')}</h3>
	<dl class="kv">
		<dt>{t('et.employees')}</dt><dd class="num">{schedule.employees}</dd>
		<dt>{t('et.ebitda')}</dt><dd class="num">{exact(schedule.ebitda.amount)} <span class="muted">· {whole(schedule.ebitda)}</span></dd>
		<dt>{t('et.audited')}</dt>
		<dd>
			{audit.audited === true ? t('common.yes') : audit.audited === false ? t('common.no') : '—'}{#if audit.audited && audit.opinion}{' · '}{tc('ctx.opinion', audit.opinion)}{/if}{#if audit.audited && audit.auditor}{' · '}<bdi>{audit.auditor}</bdi>{/if}
		</dd>
	</dl>
	{#if audit.required && audit.audited !== true}
		<div class="alert warn">{t('et.audit_required')}{#if audit.reasons?.length}{' ('}{audit.reasons.map((r) => tc('et.why', r)).join(' · ')}){/if}</div>
	{/if}

	<h3>{t('et.summary')}</h3>
	<div class="table-wrap">
		<table class="table">
			<thead><tr><th class="num">{t('et.line')}</th><th>{t('et.item')}</th><th class="num">{t('et.exact')}</th><th class="num">{t('et.aed')}</th></tr></thead>
			<tbody>
				{#each summary as l (l.line)}
					<tr class:strong={TOTALS.has(l.key)} class:quiet={Number(l.amount) === 0 && !TOTALS.has(l.key)}>
						<td class="num muted">{l.line}</td><td>{tc('et', l.key)}</td><td class="num nowrap">{exact(l.amount)}</td><td class="num nowrap">{whole(l)}</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
	<p class="small muted">{t('et.rounding')}</p>
</section>

<style>
	h3 {
		margin-block-start: var(--s1);
	}
	.strong td {
		font-weight: 600;
	}
	.quiet td {
		color: var(--muted);
	}
	.nowrap {
		white-space: nowrap;
	}
	.card-title {
		flex-wrap: wrap;
	}
	/* Both amount columns fit a phone's width: narrower cells, the item's label wraps. */
	@media (max-width: 639px) {
		.table {
			font-size: 0.85rem;
		}
		.table th,
		.table td {
			padding-inline: 6px;
		}
		/* Amounts as narrow as they are (their headings wrap): the label takes the rest. */
		.table .num {
			width: 1%;
		}
		.table th.num {
			white-space: normal;
		}
	}
	.kv {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 8px var(--s2);
		margin: 0;
	}
	.kv dd {
		margin: 0;
		text-align: end;
	}
</style>
