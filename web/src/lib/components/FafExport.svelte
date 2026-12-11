<script lang="ts">
	// FTA Audit File: pick a period, check that it reconciles, download the file.
	import { downloadBlob, get } from '#lib/api.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, today } from '#lib/format.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	type Part = { lines: number; ok: boolean } & Record<string, string | number | boolean>;
	type Problem = { line: number; field: string; error: string };
	type FileCheck = { ok: boolean; problems: number; errors: Problem[] };
	type Summary = { supplies: Part; purchases: Part; ledger: Part; file: FileCheck; ok: boolean; warnings: string[] };

	let { cid }: { cid: string } = $props();

	// Default to the last full calendar quarter.
	const [y, m] = today().split('-').map(Number) as [number, number];
	const q = Math.floor((m - 1) / 3) * 3; // months before this quarter
	const start = new Date(Date.UTC(y, q - 3, 1));
	const end = new Date(Date.UTC(y, q, 0));
	let from = $state(start.toISOString().slice(0, 10));
	let to = $state(end.toISOString().slice(0, 10));
	let summary = $state<Summary | null>(null);
	let busy = $state(false);

	const query = $derived(`?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`);

	async function check() {
		busy = true;
		try {
			summary = await get<Summary>(`/api/companies/${cid}/faf/check${query}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function download() {
		busy = true;
		try {
			const res = await get<{ name: string; content: string; summary: Summary }>(`/api/companies/${cid}/faf${query}`);
			summary = res.summary;
			downloadBlob(new Blob([res.content], { type: 'text/csv;charset=utf-8' }), res.name);
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	const rows = $derived(
		summary
			? [
					{ key: 'supplies', part: summary.supplies, figures: [['faf.vat', summary.supplies.vat], ['faf.return_vat', summary.supplies.return_vat]] },
					{ key: 'purchases', part: summary.purchases, figures: [['faf.recoverable', summary.purchases.recoverable_vat], ['faf.return_recoverable', summary.purchases.return_recoverable_vat]] },
					{ key: 'ledger', part: summary.ledger, figures: [['faf.debit', summary.ledger.debit], ['faf.credit', summary.ledger.credit]] }
				]
			: []
	);
</script>

<section class="card stack">
	<div class="stack tight">
		<div class="row"><Icon name="file" size={22} /><h2>{t('faf.title')}</h2></div>
		<p class="small muted">{t('faf.sub')}</p>
	</div>
	<div class="row end-items">
		<div class="grow"><Field id="faf-from" label={t('faf.from')} type="date" bind:value={from} oninput={() => (summary = null)} /></div>
		<div class="grow"><Field id="faf-to" label={t('faf.to')} type="date" bind:value={to} oninput={() => (summary = null)} /></div>
		<button type="button" class="btn" onclick={check} disabled={busy || !from || !to}>{t('faf.check')}</button>
		<button type="button" class="btn primary" onclick={download} disabled={busy || !from || !to}><Icon name="download" size={18} />{t('faf.download')}</button>
	</div>
	{#if summary}
		<div class="stack tight" role="status" aria-live="polite">
			{#if !summary.file.ok}
				<div class="alert danger" role="alert">{t('faf.invalid')}</div>
			{:else}
				<div class="alert {summary.ok ? 'ok' : 'warn'}">{summary.ok ? t('faf.reconciles') : t('faf.mismatch')}</div>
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
				<li>
					<span class="stack tight">
						<span class="strong">{t('faf.file')}</span>
						<span class="small muted">{t('faf.file_hint')}</span>
					</span>
					<span class="badge {summary.file.ok ? 'ok' : 'danger'}">{summary.file.ok ? t('faf.ok') : t('faf.differs')}</span>
				</li>
			</ul>
			{#if summary.file.errors.length}
				<ul class="problems small">
					{#each summary.file.errors as p (`${p.line}-${p.field}`)}
						<li><span class="muted">{t('faf.line', { n: p.line })}</span> · <code dir="ltr">{p.field}</code>: {tc('faf.err', p.error)}</li>
					{/each}
					{#if summary.file.problems > summary.file.errors.length}<li class="muted">{t('faf.more_problems', { n: summary.file.problems - summary.file.errors.length })}</li>{/if}
				</ul>
			{/if}
			{#each summary.warnings as w (w)}<p class="small muted">⚠ {tc('faf.warn', w)}</p>{/each}
		</div>
	{/if}
</section>

<style>
	.end-items {
		align-items: flex-end;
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
