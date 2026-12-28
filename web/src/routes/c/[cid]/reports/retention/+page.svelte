<script lang="ts">
	// Retention held on progress invoices (docs/SALES-ORDERS.md "Retention"): per invoice what customers withheld,
	// released, wrote off and still hold, aged by its next scheduled release; for retention left off the tax invoice,
	// the last day its VAT may wait (a year after the work, Decree-Law Art. 26(1)(d)).
	import { page } from '$app/state';
	import { downloadBlob, get, getBlob } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Row = {
		invoice_id: string;
		number: string;
		issue_date: string;
		customer_name: string;
		sales_order_id: string | null;
		vat: 'upfront' | 'on_release';
		currency: string;
		withheld: string; being_invoiced?: string;
		released: string;
		written_off: string;
		held: string;
		held_aed: string;
		due: string | null;
		days_overdue: number;
		age: string;
		vat_by: string | null;
	};
	type Report = { as_of: string; rows: Row[]; ages: Record<string, string>; total_aed: string };
	const AGES = ['not_due', '1_30', '31_90', '91_180', 'over_180'];

	const cid = $derived(page.params.cid!);
	let asOf = $state(today());
	let all = $state(false);
	let report = $state<Report | null>(null);
	let error = $state('');
	let busy = $state('');
	const query = (format?: string) => new URLSearchParams({ as_of: asOf, ...(all ? { all: 'true' } : {}), ...(format ? { format } : {}) });

	const last = latest();
	$effect(() => {
		const q = query().toString();
		report = null;
		error = '';
		last(get<Report>(`/api/companies/${cid}/reports/retention?${q}`)).then(
			(r) => (report = r),
			(e) => (error = errorText(e))
		);
	});

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		busy = format;
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/reports/retention?${query(format)}`), `retention-${asOf}.${format}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
	const soon = (d: string | null) => !!d && d <= new Date(Date.parse(asOf) + 30 * 864e5).toISOString().slice(0, 10);
</script>

<svelte:head><title>{t('ret.report_title')} · {t('app.name')}</title></svelte:head>

<div class="page stack">
	<div class="page-head">
		<div class="stack tight">
			<a href="/c/{cid}/orders" class="small"><span class="back-arrow">←</span> {t('so.title')}</a>
			<h1>{t('ret.report_title')}</h1>
			<p class="muted small">{t('ret.report_intro')}</p>
		</div>
		<div class="row exports">
			{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
				<button type="button" class="btn sm" disabled={!!busy} onclick={() => exportAs(f)}><Icon name="download" size={16} />{f.toUpperCase()}</button>
			{/each}
		</div>
	</div>

	<div class="row wrap filters">
		<Field id="ret-asof" label={t('ret.as_of')} type="date" bind:value={asOf} />
		<label class="check"><input type="checkbox" bind:checked={all} /><span>{t('ret.show_all')}</span></label>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !report}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 36px"></div>{/each}</div>
	{:else}
		<section class="ages" aria-label={t('ret.ages')}>
			{#each AGES as a (a)}
				<div class="card age">
					<span class="small muted">{tc('ret.age', a)}</span>
					<span class="num strong">{money(report.ages[a] ?? '0')}</span>
				</div>
			{/each}
			<div class="card age total">
				<span class="small muted">{t('ret.total_held')}</span>
				<span class="num strong">{money(report.total_aed)}</span>
			</div>
		</section>
		<section class="card flush">
			{#if !report.rows.length}
				<div class="empty"><p>{t('ret.empty')}</p></div>
			{:else}
				<div class="table-wrap">
					<table class="table">
						<thead>
							<tr>
								<th>{t('ret.invoice')}</th><th>{t('sq.customer')}</th><th>{t('ret.vat')}</th>
								<th class="num">{t('ret.withheld')}</th><th class="num">{t('ret.released')}</th><th class="num">{t('ret.held')}</th>
								<th>{t('ret.due')}</th><th>{t('ret.vat_by')}</th>
							</tr>
						</thead>
						<tbody>
							{#each report.rows as r (r.invoice_id)}
								<tr>
									<td class="nowrap"><a class="mono strong" href="/c/{cid}/invoices/{r.invoice_id}">{r.number}</a><div class="small muted">{date(r.issue_date)}</div></td>
									<td>{r.customer_name}</td>
									<td><span class="badge">{t(`ret.vat.${r.vat}`)}</span></td>
									<td class="num nowrap">{money(r.withheld, r.currency)}</td>
									<td class="num nowrap">{money(r.released, r.currency)}{#if Number(r.written_off) > 0}<div class="small muted">{t('ret.written_off')} {money(r.written_off, r.currency)}</div>{/if}</td>
									<td class="num nowrap strong">{money(r.held, r.currency)}{#if Number(r.being_invoiced ?? 0) > 0}<div class="small muted">{t('ret.being_invoiced')} {money(r.being_invoiced!, r.currency)}</div>{/if}</td>
									<td class="nowrap">
										{r.due ? date(r.due) : '—'}
										{#if r.days_overdue > 0}<span class="badge danger">{t('so.days_late', { n: String(r.days_overdue) })}</span>{/if}
									</td>
									<td class="nowrap">
										{#if r.vat_by}<span class="badge {soon(r.vat_by) ? 'warn' : ''}">{date(r.vat_by)}</span>{:else}—{/if}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		</section>
		<p class="small muted">{t('ret.vat_by_hint')}</p>
	{/if}
</div>

<style>
	.exports {
		gap: 6px;
	}
	.filters {
		align-items: flex-end;
		gap: var(--s2);
	}
	.ages {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
		gap: var(--s1);
	}
	.age {
		display: flex;
		flex-direction: column;
		gap: 4px;
	}
	.age.total {
		border-color: var(--accent, #0e7c66);
	}
	.nowrap {
		white-space: nowrap;
	}
</style>
