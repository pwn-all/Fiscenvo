<script lang="ts">
	// Purchases and how they were paid (docs/TAX-FILING.md "Cash payments"): the value paid in cash against the limit of
	// AED 100,000 per supply and AED 1,000,000 in 12 months (Executive Regulation Art. 54(3); MD 256/2026), and the
	// records that show the method of payment (Art. 4(3)).
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { downloadBlob, get, getBlob } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { quarterStart } from '#lib/dates.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Row = {
		id: string;
		date: string;
		supplier_name: string;
		supplier_trn: string | null;
		document_number: string | null;
		value_aed: string;
		vat_aed: string;
		recovered_vat_aed: string;
		cash_aed: string;
		currency: string;
		/** How it was paid, as the server's evidence text (`paid`, for files) has it. */
		how:
			| { payments: { date: string; method: string; amount: string; cash_funded?: boolean; reference?: string | null; account?: string | null }[]; open: string; intended?: string | null }
			| { method: string; in_cash?: boolean; paid_at?: string | null; account?: string | null };
		status: '' | 'cash' | 'part_cash' | 'over_limit';
	};
	type Report = {
		rows: Row[];
		totals: { value_aed: string; cash_aed: string; blocked_vat_aed: string };
		year: { from: string; to: string; cash_aed: string; limit: string; over: boolean };
	};

	const cid = $derived(page.params.cid!);
	// The current quarter, both ends from the UAE day.
	const day = today();
	let from = $state(quarterStart(day));
	let to = $state(day);
	let onlyCash = $state(true);
	let report = $state<Report | null>(null);
	let error = $state('');
	let busy = $state(false);

	const query = (format?: string) => new URLSearchParams({ from, to, ...(format ? { format } : {}) });
	const last = latest();
	async function run(e?: SubmitEvent) {
		e?.preventDefault();
		busy = true;
		error = '';
		try {
			report = await last(get<Report>(`/api/companies/${cid}/reports/cash-purchases?${query()}`));
		} catch (err) {
			error = errorText(err);
		} finally {
			busy = false;
		}
	}
	async function download(format: 'csv' | 'xlsx' | 'pdf') {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/reports/cash-purchases?${query(format)}`), `cash-purchases-${from}-${to}.${format}`);
		} catch (err) {
			toastError(err);
		}
	}
	onMount(() => run());

	const rows = $derived((report?.rows ?? []).filter((r) => !onlyCash || r.status));
	const used = $derived(report ? Math.min(100, (Number(report.year.cash_aed) / Number(report.year.limit)) * 100) : 0);
	const tone = { over_limit: 'danger', part_cash: 'warn', cash: 'info', '': '' } as const;
</script>

<svelte:head><title>{t('cash.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<a class="small back" href="/c/{cid}/tax"><span class="back-arrow">←</span> {t('nav.tax')}</a>
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('cash.title')}</h1>
			<p class="muted small">{t('cash.sub')}</p>
		</div>
	</div>

	<form class="card row filters" onsubmit={run}>
		<Field id="cash-from" label={t('common.from')} type="date" bind:value={from} />
		<Field id="cash-to" label={t('common.to')} type="date" bind:value={to} />
		<button class="btn primary" type="submit" disabled={busy}>{t('rep.run')}</button>
	</form>

	<div aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if report}
			<div class="stack loose">
				<section class="card stack">
					<div class="row between wrap">
						<div class="stack tight">
							<span class="muted small">{t('cash.year', { from: date(report.year.from), to: date(report.year.to) })}</span>
							<span class="big">{money(report.year.cash_aed)}</span>
						</div>
						<span class="badge {report.year.over ? 'danger' : 'ok'}">{report.year.over ? t('cash.year_over') : t('cash.year_under')}</span>
					</div>
					<div class="meter" role="meter" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(used)} aria-label={t('cash.year_limit', { limit: money(report.year.limit) })}>
						<span class:over={report.year.over} style="inline-size: {used}%"></span>
					</div>
					<p class="small muted">{t('cash.year_limit', { limit: money(report.year.limit) })}</p>
					{#if Number(report.totals.blocked_vat_aed)}<p class="small">{t('cash.blocked_total', { amount: money(report.totals.blocked_vat_aed) })}</p>{/if}
				</section>

				<section class="card flush">
					<div class="row between wrap pad">
						<label class="check"><input type="checkbox" bind:checked={onlyCash} /><span>{t('cash.only_cash')}</span></label>
						<div class="row">
							<button class="btn sm ghost" type="button" onclick={() => download('csv')}><Icon name="download" size={16} />CSV</button>
							<button class="btn sm ghost" type="button" onclick={() => download('xlsx')}><Icon name="download" size={16} />XLSX</button>
							<button class="btn sm ghost" type="button" onclick={() => download('pdf')}><Icon name="download" size={16} />PDF</button>
						</div>
					</div>
					{#if rows.length}
						<div class="table-wrap">
							<table class="table">
								<thead>
									<tr>
										<th>{t('cash.col_date')}</th>
										<th>{t('cash.col_supplier')}</th>
										<th class="num">{t('cash.col_value')}</th>
										<th class="num">{t('cash.col_cash')}</th>
										<th class="num">{t('cash.col_vat')}</th>
										<th>{t('cash.col_paid')}</th>
									</tr>
								</thead>
								<tbody>
									{#each rows as r (r.id)}
										<tr>
											<td class="nowrap">{date(r.date)}</td>
											<td>
												<a href="/c/{cid}/expenses?open={r.id}">{r.supplier_name}</a>
												{#if r.document_number}<span class="small muted block">{r.document_number}</span>{/if}
												{#if r.status}<span class="badge {tone[r.status]}">{tc('cash.status', r.status)}</span>{/if}
											</td>
											<td class="num">{money(r.value_aed)}</td>
											<td class="num">{money(r.cash_aed)}</td>
											<td class="num">{money(r.recovered_vat_aed)}<span class="small muted block">{t('cash.of_vat', { amount: money(r.vat_aed) })}</span></td>
											<td class="small paid">
												{#if 'payments' in r.how}
													{#each r.how.payments as p, i (i)}
														<span class="block">{date(p.date)} · {tc('pay.method', p.method)}{#if p.cash_funded}{' ('}{t('pay.method.cash')}){/if} · {money(p.amount, r.currency)}{#if p.reference}{' · '}<bdi>{p.reference}</bdi>{/if}{#if p.account}{' · '}<bdi>{p.account}</bdi>{/if}</span>
													{/each}
													{#if Number(r.how.open) > 0}
														<span class="block muted">{t('cash.open', { amount: money(r.how.open, r.currency) })}{#if r.how.intended}{' · '}{tc('pay.method', r.how.intended)}{/if}</span>
													{/if}
												{:else}
													{tc('lg.method', r.how.method)}{#if r.how.in_cash}{' · '}{t('cash.paid_in_cash')}{/if}{#if r.how.paid_at}{' · '}{date(r.how.paid_at)}{/if}{#if r.how.account}{' · '}<bdi>{r.how.account}</bdi>{/if}
												{/if}
											</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{:else}
						<div class="empty"><h3>{onlyCash ? t('cash.none') : t('rep.empty')}</h3></div>
					{/if}
				</section>
				<p class="small muted">{t('cash.disclaimer')}</p>
			</div>
		{/if}
	</div>
</div>

<style>
	.filters {
		align-items: flex-end;
		margin-block-end: var(--s3);
		gap: var(--s2);
	}
	.filters :global(.field) {
		flex: 1 1 160px;
	}
	.pad {
		padding: var(--s2);
		gap: var(--s1);
	}
	.meter {
		block-size: 8px;
		border-radius: 999px;
		background: var(--surface-3);
		overflow: hidden;
	}
	.meter span {
		display: block;
		block-size: 100%;
		background: var(--accent);
	}
	.meter span.over {
		background: var(--danger);
	}
	.paid {
		min-inline-size: 14rem;
		text-align: start;
	}
	.nowrap {
		white-space: nowrap;
	}
	.block {
		display: block;
	}
	.big {
		font-size: 1.6rem;
		font-weight: 700;
	}
</style>
