<script lang="ts">
	// VAT registers (docs/TAX-FILING.md "Registers"): bad debts written off and recovered, exports and their evidence, the
	// profit margin scheme's stock book and tax-free tags, for a date range; CSV, XLSX or PDF from the server.
	import { page } from '$app/state';
	import { downloadBlob, get, getBlob } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { errorText, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Kind = 'bad_debts' | 'exports' | 'margin' | 'tax_free';
	type Register = { kind: Kind; from: string; to: string; columns: string[]; rows: string[][] };
	const KINDS: Kind[] = ['bad_debts', 'exports', 'margin', 'tax_free'];

	const cid = $derived(page.params.cid!);
	const asked = page.url.searchParams.get('kind') as Kind | null;
	let kind = $state<Kind>(asked && KINDS.includes(asked) ? asked : 'bad_debts');
	let from = $state(`${today().slice(0, 4)}-01-01`);
	let to = $state(today());
	let data = $state<Register | null>(null);
	let error = $state('');
	let busy = $state('');

	const path = (format?: string) =>
		`/api/companies/${cid}/reports/vat-registers/${kind}?${new URLSearchParams({ from, to, ...(format ? { format } : {}) })}`;

	const last = latest();
	$effect(() => {
		const p = path();
		data = null;
		error = '';
		last(get<Register>(p)).then(
			(r) => (data = r),
			(e) => (error = errorText(e))
		);
	});

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		busy = format;
		try {
			downloadBlob(await getBlob(path(format)), `vat-register-${kind}-${from}-${to}.${format}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	const DATES = ['date', 'supplied', 'deadline', 'exported_on', 'notified_on', 'bought', 'sold'];
	const LABELLED = ['event', 'status'];
	const cell = (key: string, v: string) =>
		!v ? '—' : key.endsWith('_aed') ? money(v) : DATES.includes(key) ? date(v) : LABELLED.includes(key) ? tc('vreg.value', v) : v;
	const numeric = (key: string) => key.endsWith('_aed');
	const tone: Record<string, string> = { overdue: 'danger', open: 'warn', evidenced: 'ok', charged: 'info', on_hand: 'info', sold: 'ok', typed: 'warn' };
</script>

<svelte:head><title>{t('vreg.title')} · {t('app.name')}</title></svelte:head>

<div class="page stack">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('vreg.title')}</h1>
			<p class="muted small">{t('vreg.sub')}</p>
		</div>
	</div>

	<div class="row between wrap">
		<div class="tabs seg" role="tablist" aria-label={t('vreg.title')}>
			{#each KINDS as k (k)}
				<button role="tab" aria-selected={kind === k} onclick={() => (kind = k)}>{tc('vreg.kind', k)}</button>
			{/each}
		</div>
		<div class="row exports">
			{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
				<button type="button" class="btn sm" disabled={!!busy} onclick={() => exportAs(f)}><Icon name="download" size={16} />{f.toUpperCase()}</button>
			{/each}
		</div>
	</div>
	<div class="card row filters">
		<Field id="vreg-from" label={t('common.from')} type="date" bind:value={from} />
		<Field id="vreg-to" label={t('common.to')} type="date" bind:value={to} />
	</div>
	<p class="small muted">{tc('vreg.hint', kind)}</p>

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !data}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 36px"></div>{/each}</div>
		{:else if !data.rows.length}
			<div class="empty"><p>{t('vreg.empty')}</p></div>
		{:else}
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr>{#each data.columns as c (c)}<th class:num={numeric(c)}>{tc('vreg.col', c)}</th>{/each}</tr>
					</thead>
					<tbody>
						{#each data.rows as r, i (i)}
							<tr>
								{#each data.columns as c, j (c)}
									<td class:num={numeric(c)} class:nowrap={numeric(c) || DATES.includes(c) || c === 'invoice'}>
										{#if LABELLED.includes(c) && r[j]}<span class="badge {tone[r[j]] ?? ''}">{cell(c, r[j])}</span>{:else}{cell(c, r[j])}{/if}
									</td>
								{/each}
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</section>
</div>

<style>
	.filters {
		gap: var(--s2);
		align-items: flex-end;
		flex-wrap: wrap;
	}
	.exports {
		gap: var(--s1);
	}
	.nowrap {
		white-space: nowrap;
	}
</style>
