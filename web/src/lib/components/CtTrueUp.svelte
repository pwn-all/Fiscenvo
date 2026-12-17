<script lang="ts">
	// Loans whose final settlement in this period trued up interest of earlier Tax Periods (docs/FACILITIES.md): the share
	// of each earlier period, and what voluntary disclosures naming the loan moved back there, which this return takes out.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { TrueUp } from '#lib/types.ts';

	let { cid, trued }: { cid: string; trued: { excluded: string; loans: TrueUp[] } } = $props();
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('ctx.trued_title')}</h2>
		<p class="small muted">{t('ctx.trued_hint')}</p>
	</div>
	{#each trued.loans as l (l.loan)}
		<div class="stack tight">
			<strong>{t('ctx.trued_loan', { name: l.name, date: date(l.date), amount: money(l.amount) })}</strong>
			<ul class="list">
				{#each l.periods as p (p.start)}
					<li class="row between wrap">
						<span class="stack tight">
							<a href="/c/{cid}/tax/ct/{p.start}">{t('ctx.trued_period', { date: date(p.start) })}</a>
							<span class="small muted">
								{tc('fstatus', p.status ?? 'open')}{#if p.tax_impact}{' · '}{t('cte.impact', { amount: money(p.tax_impact) })}{/if}{#if Number(p.disclosed ?? 0)}{' · '}{t('ctx.trued_disclosed', { amount: money(p.disclosed ?? '0') })}{/if}
							</span>
						</span>
						<span class="row">
							<span class="num">{money(p.amount)}</span>
							{#if p.status === 'filed' && Number(p.disclosed ?? 0) < Number(p.amount)}
								<a class="btn sm" href="/c/{cid}/tax/disclosures/new?kind=ct&start={p.start}&loan={l.loan}&amount={p.amount}">{t('vd.prepare')}</a>
							{/if}
						</span>
					</li>
				{/each}
			</ul>
		</div>
	{/each}
	<p class="row between strong"><span>{t('ctx.trued_excluded')}</span><span class="num">{money(trued.excluded)}</span></p>
</section>
