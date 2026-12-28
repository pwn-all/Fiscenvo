<script lang="ts">
	// FTA Audit File: pick a period, check that it reconciles, download the file.
	import { downloadBlob, get } from '#lib/api.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, today } from '#lib/format.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import VatAccountsCard from './VatAccountsCard.svelte';
	import type { Filing } from '#lib/types.ts';

	type Part = { lines: number; ok: boolean } & Record<string, string | number | boolean>;
	type Problem = { line: number; field: string; error: string };
	type FileCheck = { ok: boolean; problems: number; errors: Problem[] };
	// `file`: the VAT FAF read back against Appendix 5; `stock`: the Excise FAF's Stock File.
	type Summary = {
		supplies: Part;
		purchases: Part;
		ledger: Part;
		file?: FileCheck;
		stock?: Part;
		vat_accounts?: Filing['vat_accounts'];
		/** VAT: what the return has from the app before the cut-over, with no row in the file. */
		previous_app?: { supplies_net: string; supplies_vat: string; reverse_charge_vat: string; recoverable_vat: string };
		ok: boolean;
		warnings: string[];
	};

	// `excise`: the company is registered for excise and can also export the Excise Tax FAF (Appendix 6).
	let { cid, excise = false }: { cid: string; excise?: boolean } = $props();
	let tax = $state<'vat' | 'excise'>('vat');
	const path = $derived(tax === 'excise' ? 'faf/excise' : 'faf');

	// Default to the last full calendar quarter.
	const [y, m] = today().split('-').map(Number) as [number, number];
	const q = Math.floor((m - 1) / 3) * 3; // months before this quarter
	const start = new Date(Date.UTC(y, q - 3, 1));
	const end = new Date(Date.UTC(y, q, 0));
	let from = $state(start.toISOString().slice(0, 10));
	let to = $state(end.toISOString().slice(0, 10));
	let summary = $state<Summary | null>(null);
	let busy = $state(false);
	// The seal of the last download, saved as `<file>.seal` beside it (the FAF itself stays in the FTA format).
	let seal = $state<{ name: string; text: string } | null>(null);

	const query = $derived(`?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`);

	// Changing company, file type or dates invalidates both the visible result and in-flight work.
	let generation = 0;
	$effect(() => {
		void cid;
		void path;
		void query;
		summary = null;
		seal = null;
		busy = false;
		return () => { generation++; };
	});

	async function request<T>(url: string, accept: (v: T) => void) {
		const current = ++generation;
		busy = true;
		try {
			const result = await get<T>(url);
			if (generation === current) accept(result);
		} catch (e) {
			if (generation === current) toastError(e);
		} finally {
			if (generation === current) busy = false;
		}
	}

	function check() {
		return request<Summary>(`/api/companies/${cid}/${path}/check${query}`, (res) => { summary = res; });
	}

	type FileDownload = { name: string; content: string; seal: string };
	function save(res: FileDownload) {
		downloadBlob(new Blob([res.content], { type: 'text/csv;charset=utf-8' }), res.name);
		seal = { name: `${res.name}.seal`, text: res.seal };
	}

	function download() {
		return request<FileDownload & { summary: Summary }>(`/api/companies/${cid}/${path}${query}`, (res) => {
			summary = res.summary;
			save(res);
		});
	}

	function companion() {
		return request<FileDownload & { summary: { file: FileCheck } }>(`/api/companies/${cid}/faf/master-files${query}`, (res) => {
			save(res);
			if (!res.summary.file.ok) toastError(new Error(t('faf.invalid')));
		});
	}

	const reconciles = $derived(summary?.ok && summary.vat_accounts?.ok !== false);
	const previous = (vat?: string) => (vat === undefined ? [] : [['faf.previous_app', vat]]);
	const rows = $derived(
		summary?.stock && tax === 'excise'
			? [
					{ key: 'purchases', part: summary.purchases, figures: [['faf.excise_in_file', summary.purchases.excise], ['faf.return_excise', summary.purchases.return_excise]] },
					{ key: 'supplies', part: summary.supplies, figures: [['faf.excise_in_file', summary.supplies.excise], ['faf.return_excise', summary.supplies.return_excise]] },
					{ key: 'stock', part: summary.stock, figures: [] },
					{ key: 'ledger', part: summary.ledger, figures: [['faf.debit', summary.ledger.debit], ['faf.credit', summary.ledger.credit]] }
				]
			: summary
			? [
					{ key: 'supplies', part: summary.supplies, figures: [['faf.vat', summary.supplies.vat], ...previous(summary.previous_app?.supplies_vat), ['faf.return_vat', summary.supplies.return_vat]] },
					{ key: 'purchases', part: summary.purchases, figures: [['faf.recoverable', summary.purchases.recoverable_vat], ...previous(summary.previous_app?.recoverable_vat), ['faf.return_recoverable', summary.purchases.return_recoverable_vat]] },
					{ key: 'ledger', part: summary.ledger, figures: [['faf.debit', summary.ledger.debit], ['faf.credit', summary.ledger.credit]] }
				]
			: []
	);
</script>

<section class="card stack">
	<div class="stack tight">
		<div class="row"><Icon name="file" size={22} /><h2>{t('faf.title')}</h2></div>
		<p class="small muted">{tax === 'excise' ? t('faf.sub_excise') : t('faf.sub')}</p>
	</div>
	{#if excise}
		<div class="tabs seg" role="tablist" aria-label={t('faf.title')}>
			{#each ['vat', 'excise'] as const as k (k)}
				<button role="tab" aria-selected={tax === k} onclick={() => ((tax = k), (summary = null), (seal = null))}>{t(`faf.tax_${k}`)}</button>
			{/each}
		</div>
	{/if}
	<div class="row end-items">
		<div class="grow"><Field id="faf-from" label={t('faf.from')} type="date" bind:value={from} oninput={() => ((summary = null), (seal = null))} /></div>
		<div class="grow"><Field id="faf-to" label={t('faf.to')} type="date" bind:value={to} oninput={() => ((summary = null), (seal = null))} /></div>
		<button type="button" class="btn" onclick={check} disabled={busy || !from || !to}>{t('faf.check')}</button>
		<button type="button" class="btn primary" onclick={download} disabled={busy || !from || !to}><Icon name="download" size={18} />{t('faf.download')}</button>
	</div>
	{#if tax === 'vat'}
		<div class="row wrap">
			<button type="button" class="btn ghost" onclick={companion} disabled={busy || !from || !to}><Icon name="download" size={18} />{t('faf.companion')}</button>
			<span class="small muted grow">{t('faf.companion_hint')}</span>
		</div>
	{/if}
	{#if seal}
		<div class="row">
			<button type="button" class="btn" onclick={() => seal && downloadBlob(new Blob([seal.text], { type: 'text/plain' }), seal.name)}>
				<Icon name="shield" size={18} />{t('faf.seal')}
			</button>
			<span class="small muted grow">{t('faf.seal_hint')}</span>
		</div>
	{/if}
	{#if summary}
		<div class="stack tight" role="status" aria-live="polite">
			{#if summary.file && !summary.file.ok}
				<div class="alert danger" role="alert">{t('faf.invalid')}</div>
			{:else}
				<div class="alert {reconciles ? 'ok' : 'warn'}">{reconciles ? (tax === 'excise' ? t('faf.reconciles_excise') : t('faf.reconciles')) : t('faf.mismatch')}</div>
			{/if}
			<ul class="parts">
				{#each rows as r (r.key)}
					<li>
						<span class="stack tight">
							<span class="strong">{t(`faf.${r.key}` as 'faf.supplies')}</span>
							<span class="small muted">{t('faf.lines', { n: r.part.lines })}</span>
						</span>
						<span class="small figures">
							{#each r.figures as [label, value] (label)}<span>{t(label as 'faf.vat')}: <span class="num">{money(String(value))}</span></span>{/each}
						</span>
						<span class="badge {r.part.ok ? 'ok' : 'danger'}">{r.part.ok ? t('faf.ok') : t('faf.differs')}</span>
					</li>
				{/each}
				{#if summary.file}
					<li>
						<span class="stack tight">
							<span class="strong">{t('faf.file')}</span>
							<span class="small muted">{t('faf.file_hint')}</span>
						</span>
						<span class="badge {summary.file.ok ? 'ok' : 'danger'}">{summary.file.ok ? t('faf.ok') : t('faf.differs')}</span>
					</li>
				{/if}
			</ul>
			{#if summary.file?.errors.length}
				<ul class="problems small">
					{#each summary.file.errors as p}
						<li><span class="muted">{t('faf.line', { n: p.line })}</span> · <code dir="ltr">{p.field}</code>: {tc('faf.err', p.error)}</li>
					{/each}
					{#if summary.file.problems > summary.file.errors.length}<li class="muted">{t('faf.more_problems', { n: summary.file.problems - summary.file.errors.length })}</li>{/if}
				</ul>
			{/if}
			{#each summary.warnings as w (w)}<p class="small muted">⚠ {tc('faf.warn', w)}</p>{/each}
		</div>
	{/if}
</section>

{#if tax === 'vat' && summary?.vat_accounts}
	<VatAccountsCard accounts={summary.vat_accounts} />
{/if}

<style>
	.end-items {
		align-items: flex-end;
	}
	.wrap {
		flex-wrap: wrap;
	}
	.parts {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.parts li {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--s1) var(--s2);
		padding-block: var(--s1);
		border-block-end: 1px solid var(--border);
	}
	.parts li > :first-child {
		flex: 1 1 140px;
	}
	.figures {
		display: flex;
		flex-direction: column;
		align-items: flex-end;
	}
	.num {
		font-variant-numeric: tabular-nums;
	}
	.problems {
		margin: 0;
		padding-inline-start: var(--s3);
	}
</style>
