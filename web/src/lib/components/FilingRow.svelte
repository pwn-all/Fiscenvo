<script lang="ts">
	// One VAT, Corporate Tax or excise period as a list row linking to its filing workspace.
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { FilingSummary } from '#lib/types.ts';
	import Icon from './Icon.svelte';

	let { cid, f, showKind = false }: { cid: string; f: FilingSummary; showKind?: boolean } = $props();

	const tone = { upcoming: '', current: 'info', due: 'warn', overdue: 'danger', done: 'ok' } as const;
	const left = $derived(
		f.state === 'done'
			? ''
			: f.days_left > 0
				? t('tx.days_left', { n: f.days_left })
				: f.days_left === 0
					? t('tx.due_today')
					: t('tx.days_overdue', { n: -f.days_left })
	);
</script>

<a class="list-item row" href="/c/{cid}/tax/{f.kind}/{f.period_start}">
	<span class="grow stack tight">
		<span class="strong">
			{#if showKind}{f.kind === 'vat' ? t('tx.vat_return') : f.kind === 'excise' ? t('tx.excise_return') : t('tx.ct_return')}{' · '}{/if}{t('tx.period', { from: date(f.reporting_start ?? f.period_start), to: date(f.reporting_end ?? f.period_end) })}
		</span>
		<span class="small muted">{t('tx.due', { date: date(f.due_date) })}{#if left}{' · '}<span class:late={f.days_left < 0}>{left}</span>{/if}{#if f.status === 'filed' && Number(f.outstanding)}{' · '}<span class="late">{t('fa.outstanding')}: {money(f.outstanding ?? '0')}</span>{/if}</span>
	</span>
	<span class="row tight-gap">
		<span class="badge {tone[f.state]}">{tc('fstate', f.state)}</span>
		{#if f.status !== 'open'}<span class="badge">{tc('fstatus', f.status)}</span>{/if}
	</span>
	<Icon name="chevron" size={18} />
</a>

<style>
	.late {
		color: var(--danger);
		font-weight: 600;
	}
	.tight-gap {
		gap: 6px;
		flex-wrap: wrap;
		justify-content: flex-end;
	}
	a.list-item {
		gap: var(--s2);
		color: inherit;
		text-decoration: none;
	}
</style>
