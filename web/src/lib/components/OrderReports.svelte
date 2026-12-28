<script lang="ts">
	// Sales order reports: open orders, the order backlog (ordered, not delivered) and deliveries not invoiced
	// yet with their VAT deadline; CSV/XLSX/PDF through the server's export.
	import { downloadBlob, get, getBlob } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, num, today } from '#lib/format.ts';
	import { REPORT_VIEWS, type Report, type ReportView } from '#lib/orders.ts';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let view = $state<ReportView>('open');
	let data = $state<Report | null>(null);
	let error = $state('');
	let busy = $state('');

	const path = (format?: string) => `/api/companies/${cid}/sales-orders/report?view=${view}${format ? `&format=${format}` : ''}`;

	const last = latest();
	$effect(() => {
		const p = path();
		data = null;
		error = '';
		last(get<Report>(p)).then(
			(r) => (data = r),
			(e) => (error = errorText(e))
		);
	});

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		busy = format;
		try {
			downloadBlob(await getBlob(path(format)), `${view}-${today()}.${format}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	const s = (v: unknown) => (v == null ? '' : String(v));
	const link = (r: Record<string, unknown>) => (view === 'uninvoiced' ? `/c/${cid}/deliveries/${s(r.delivery_id)}` : `/c/${cid}/orders/${s(r.order_id)}`);
</script>

<div class="stack">
	<div class="row between wrap">
		<div class="tabs seg" role="tablist" aria-label={t('so.tab_reports')}>
			{#each REPORT_VIEWS as v (v)}
				<button role="tab" aria-selected={view === v} onclick={() => (view = v)}>{tc('so.report', v)}</button>
			{/each}
		</div>
		<div class="row exports">
			{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
				<button type="button" class="btn sm" disabled={!!busy} onclick={() => exportAs(f)}><Icon name="download" size={16} />{f.toUpperCase()}</button>
			{/each}
		</div>
	</div>
	<p class="small muted">{tc('so.report_hint', view)}</p>

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !data}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 36px"></div>{/each}</div>
		{:else if !data.rows.length}
			<div class="empty"><p>{t('so.report_empty')}</p></div>
		{:else}
			<div class="table-wrap">
				<table class="table">
					<thead>
						{#if view === 'open'}
							<tr><th>{t('so.number')}</th><th>{t('sq.customer')}</th><th>{t('sq.date')}</th><th>{t('so.deliver_by')}</th><th>{t('so.col_delivered')}</th><th>{t('so.col_invoiced')}</th><th class="num">{t('sq.total')}</th></tr>
						{:else if view === 'backlog'}
							<tr><th>{t('so.number')}</th><th>{t('sq.customer')}</th><th>{t('so.item')}</th><th class="num">{t('so.ordered')}</th><th class="num">{t('so.delivered_col')}</th><th class="num">{t('so.to_deliver')}</th><th class="num">{t('so.value')}</th></tr>
						{:else if view === 'progress'}
							<tr><th>{t('so.number')}</th><th>{t('sq.customer')}</th><th class="num">{t('prog.value')}</th><th class="num">{t('prog.certified')}</th><th class="num">{t('prog.to_bill')}</th><th class="num">{t('prog.retention_held')}</th><th class="num">{t('prog.advance_left')}</th></tr>
						{:else}
							<tr><th>{t('dlv.number')}</th><th>{t('sq.customer')}</th><th>{t('so.item')}</th><th class="num">{t('dlv.quantity')}</th><th>{t('dlv.date')}</th><th>{t('so.deadline')}</th></tr>
						{/if}
					</thead>
					<tbody>
						{#each data.rows as r, i (i)}
							<tr>
								{#if view === 'open'}
									<td><a class="mono strong" href={link(r)}>{s(r.number)}</a></td>
									<td>{s(r.customer_name)}</td>
									<td class="nowrap">{date(s(r.issue_date))}</td>
									<td class="nowrap">{date(s(r.delivery_date))}</td>
									<td>{r.delivered ? tc('so.delivered', s(r.delivered)) : '—'}</td>
									<td>{tc('so.invoiced', s(r.invoiced))}</td>
									<td class="num nowrap">{money(s(r.total), s(r.currency))}</td>
								{:else if view === 'backlog'}
									<td><a class="mono strong" href={link(r)}>{s(r.number)}</a></td>
									<td>{s(r.customer_name)}</td>
									<td>{s(r.description)}</td>
									<td class="num">{num(s(r.ordered))}</td>
									<td class="num">{num(s(r.delivered))}</td>
									<td class="num strong">{num(s(r.to_deliver))} <span class="muted small">{tc('unit', s(r.unit_code))}</span></td>
									<td class="num nowrap">{money(s(r.value), s(r.currency))}</td>
								{:else if view === 'progress'}
									<td><a class="mono strong" href={link(r)}>{s(r.number)}</a></td>
									<td>{s(r.customer_name)}</td>
									<td class="num nowrap">{money(s(r.value), s(r.currency))}</td>
									<td class="num nowrap">{money(s(r.certified), s(r.currency))} <span class="small muted">{num(s(r.percent), 2)}%</span></td>
									<td class="num nowrap">{money(s(r.to_bill), s(r.currency))}</td>
									<td class="num nowrap strong">{money(s(r.retention_held), s(r.currency))}</td>
									<td class="num nowrap">{money(s(r.advance_left), s(r.currency))}</td>
								{:else}
									<td><a class="mono strong" href={link(r)}>{s(r.number)}</a>{#if r.order_number}<div class="small muted mono">{s(r.order_number)}</div>{/if}</td>
									<td>{s(r.customer_name)}</td>
									<td>{s(r.description)}</td>
									<td class="num">{num(s(r.quantity))} <span class="muted small">{tc('unit', s(r.unit_code))}</span></td>
									<td class="nowrap">{date(s(r.date))}</td>
									<td class="nowrap">
										{date(s(r.deadline))}
										{#if Number(r.days_late) > 0}<span class="badge danger">{t('so.days_late', { n: s(r.days_late) })}</span>{/if}
									</td>
								{/if}
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			{#if view !== 'uninvoiced'}
				<p class="row between total small"><span class="muted">{tc('so.report_total', view)}</span><span class="num strong">{money(data.total_aed)}</span></p>
			{/if}
		{/if}
	</section>
</div>

<style>
	.wrap {
		flex-wrap: wrap;
		align-items: center;
		gap: var(--s1);
	}
	.wrap .tabs {
		margin: 0;
	}
	.exports {
		gap: 6px;
	}
	.nowrap {
		white-space: nowrap;
	}
	.total {
		padding: 12px 16px;
		margin: 0;
		border-block-start: 1px solid var(--border);
	}
</style>
