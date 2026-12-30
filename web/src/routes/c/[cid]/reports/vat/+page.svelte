<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, today } from '#lib/format.ts';
	import { quarterStart } from '#lib/dates.ts';
	import type { VatReport } from '#lib/types.ts';
	import Field from '#lib/components/Field.svelte';

	const cid = $derived(page.params.cid!);
	// Default to the current calendar quarter (the usual UAE VAT period), both ends from the UAE day.
	const day = today();
	let from = $state(quarterStart(day));
	let to = $state(day);
	let report = $state<VatReport | null>(null);
	let error = $state('');
	let busy = $state(false);

	const last = latest();
	async function run(e?: SubmitEvent) {
		e?.preventDefault();
		busy = true;
		error = '';
		try {
			report = await last(get<VatReport>(`/api/companies/${cid}/reports/vat?${new URLSearchParams({ from, to })}`));
		} catch (err) {
			error = errorText(err);
		} finally {
			busy = false;
		}
	}

	onMount(() => run());
</script>

<svelte:head><title>{t('rep.vat_title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('rep.vat_title')}</h1>
			<p class="muted small">{t('rep.sub')}</p>
		</div>
	</div>

	<form class="card row filters" onsubmit={run}>
		<Field id="rep-from" label={t('common.from')} type="date" bind:value={from} />
		<Field id="rep-to" label={t('common.to')} type="date" bind:value={to} />
		<button class="btn primary" type="submit" disabled={busy}>{t('rep.run')}</button>
	</form>

	<div aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if report}
			<div class="stack loose">
				{#if report.internal_vat.length}
					<div class="alert warn">{t('vr.internal_vat')} {report.internal_vat.join(', ')}</div>
				{/if}
				<section class="card flush">
					{#if report.rows.length}
						<div class="table-wrap">
							<table class="table">
								<thead>
									<tr>
										<th>{t('rep.category')}</th>
										<th class="num">{t('rep.rate')}</th>
										<th class="num">{t('rep.documents')}</th>
										<th class="num">{t('rep.taxable')}</th>
										<th class="num">{t('rep.tax')}</th>
									</tr>
								</thead>
								<tbody>
									{#each report.rows as r (r.category + r.rate)}
										<tr>
											<td>{tc('tax', r.category)}</td>
											<td class="num">{r.rate === null ? '—' : `${r.rate}%`}</td>
											<td class="num">{r.documents}</td>
											<td class="num">{money(r.taxable_aed)}</td>
											<td class="num">{money(r.tax_aed)}</td>
										</tr>
									{/each}
									<tr class="strong">
										<td colspan="3">{t('rep.total')}</td>
										<td class="num">{money(report.totals.taxable_aed)}</td>
										<td class="num">{money(report.totals.tax_aed)}</td>
									</tr>
								</tbody>
							</table>
						</div>
					{:else}
						<div class="empty"><h3>{t('rep.empty')}</h3></div>
					{/if}
				</section>

				<section class="card stack">
					<h2>{t('rep.boxes')}</h2>
					<dl class="boxes">
						<!-- One row per emirate of the establishments that made the supplies (VAT 201 boxes 1a–1g). -->
						{#each report.boxes.box1_by_emirate?.length ? report.boxes.box1_by_emirate : [{ emirate: report.emirate, ...report.boxes.box1_standard }] as b (b.emirate)}
							<dt>{t('rep.box1', { emirate: tc('emirate', b.emirate) })}</dt>
							<dd class="num">{money(b.taxable)} · {t('tot.vat')} {money(b.vat)}</dd>
						{/each}
						<dt>{t('rep.box4')}</dt>
						<dd class="num">{money(report.boxes.box4_zero)}</dd>
						<dt>{t('rep.box5')}</dt>
						<dd class="num">{money(report.boxes.box5_exempt)}</dd>
						<dt>{t('rep.reverse_charge')}</dt>
						<dd class="num">{money(report.boxes.reverse_charge)}</dd>
						<dt>{t('rep.out_of_scope')}</dt>
						<dd class="num">{money(report.boxes.out_of_scope)}</dd>
					</dl>
					<p class="small muted">{t('rep.disclaimer')}</p>
				</section>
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
	.boxes {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 10px var(--s2);
		margin: 0;
	}
	.boxes dt {
		color: var(--muted);
	}
	.boxes dd {
		margin: 0;
	}
	@media (max-width: 639px) {
		.boxes {
			grid-template-columns: 1fr;
			gap: 2px;
		}
		.boxes dd {
			text-align: start;
			white-space: normal; /* the VAT below the amount where both do not fit */
			margin-block-end: 10px;
		}
	}
</style>
