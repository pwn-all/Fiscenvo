<script lang="ts">
	// Opening balances by customer and supplier (docs/MIGRATION.md "Open items from a spreadsheet"): the invoices and
	// bills still open at the cut-over, from a CSV or XLSX of the old app, step by step. They post nothing (the opening
	// journal holds them) and stay out of VAT; statements, ageing, reminders and later payments use them.
	import { ApiError, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { autoMap, columnCells, dateOrder, mapOpening, parseCsv, readText, readXlsx, SYNONYMS, type Csv, type DateFormat, type Mapping } from '#lib/importers.ts';
	import DateOrder from './DateOrder.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Stepper from './Stepper.svelte';

	let { cid }: { cid: string } = $props();
	type Report = {
		cutover: string;
		kind: string;
		new: number;
		customers_new: number;
		already: number;
		amount: string;
		/** Contacts found by TRN whose customer goes by another name. */
		matched?: { contact: string; customer: string | null }[];
		due_by_terms: { count: number; days: number };
		checks: { account: string; journal: string; documents: string; difference: string; matches: boolean };
	};

	let step = $state(1);
	let kind = $state<'invoices' | 'bills'>('invoices');
	let cutover = $state(today());
	let dateAnswer = $state<DateFormat | ''>('');
	let vat = $state<'' | 'included' | 'none'>('');
	let file = $state<(Csv & { name: string }) | null>(null);
	let mapping = $state<Mapping>({});
	let done = $state<Report | null>(null);
	let error = $state('');
	let rowErrors = $state<[string, string][]>([]);
	let busy = $state(false);
	/** The company's cut-over is another day than the one entered. */
	let otherCutover = $state(false);

	const fields = $derived(Object.keys(SYNONYMS.opening).filter((f) => kind === 'bills' || f !== 'vat_taken_back'));
	const columnOpts = $derived([{ value: -1, label: '—' }, ...(file?.headers ?? []).map((h, i) => ({ value: i, label: h || `#${i + 1}` }))]);
	const order = $derived(dateOrder(file ? columnCells(file.rows, [mapping.date ?? -1, mapping.due_date ?? -1]) : []));
	const dateFmt = $derived(order.proven ?? dateAnswer);
	const rows = $derived(file ? file.rows.map((r) => mapOpening(r.cells, mapping, dateFmt)) : []);
	// The VAT of the rows without it is asked, never guessed: a credit note or a bad debt gives it back later.
	const askVat = $derived(!!app.company?.profile.vat_registered && rows.some((r) => !r.vat));
	// A preview belongs to exactly one mapped request, including the company.
	// Replacing any input also invalidates a response still on its way.
	const request = $derived({ cid, body: { cutover, kind, vat: (askVat && vat) || undefined, rows } });
	let checked = $state.raw<{ request: typeof request; result: Report } | null>(null);
	const report = $derived(checked?.request === request ? checked.result : null);

	async function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const f = input.files?.[0];
		input.value = '';
		if (!f || busy) return;
		busy = true;
		error = '';
		done = null;
		rowErrors = [];
		checked = null;
		try {
			const parsed = /\.xlsx$/i.test(f.name) ? await readXlsx(await f.arrayBuffer()) : parseCsv(await readText(f));
			if (!parsed.headers.length || !parsed.rows.length) throw new Error(t('io.empty_csv'));
			file = { ...parsed, name: f.name };
			mapping = autoMap(parsed.headers, 'opening');
			dateAnswer = '';
			vat = '';
			step = 3;
		} catch (err) {
			file = null;
			error = err instanceof Error && err.message ? err.message : t('io.empty_csv');
		} finally {
			busy = false;
		}
	}

	/** A cut-over entered wrong the first time: the documents and the opening journal move to the day entered now. */
	async function changeCutover() {
		const to = cutover;
		const reason = await ask({ title: t('ob.change_cutover', { date: date(to) }), body: t('ob.change_cutover_body'), confirm: t('ob.change_cutover', { date: date(to) }), danger: true, reason: t('ob.reason') });
		if (typeof reason !== 'string') return;
		busy = true;
		try {
			await post(`/api/companies/${cid}/opening-items/cutover`, { cutover: to, reason });
			error = '';
			otherCutover = false;
			toast(t('ob.cutover_changed', { date: date(to) }));
		} catch (err) {
			error = errorText(err);
			if (fieldErrors(err).cutover) error = tc('ob.err', fieldErrors(err).cutover!);
		} finally {
			busy = false;
		}
	}

	async function send(path: 'preview' | 'import') {
		if (busy || (path === 'import' && !report)) return;
		const sent = request;
		if (path === 'preview') checked = null;
		error = '';
		otherCutover = false;
		rowErrors = rows.flatMap((row, i): [string, string][] =>
			row.credit === null
				? [[t('ob.row_field', { line: file?.rows[i]?.line ?? i + 2, field: t('ob.field.credit') }), 'invalid']]
				: []
		);
		if (rowErrors.length) return;
		busy = true;
		try {
			const r = await post<Report>(`/api/companies/${sent.cid}/opening-items/${path}`, sent.body);
			if (sent !== request) return;
			if (path === 'preview') {
				checked = { request: sent, result: r };
				step = 4;
			} else {
				done = r;
				checked = null;
				file = null;
				step = 1;
				toast(t('ob.imported', { n: r.new }));
			}
		} catch (err) {
			if (sent !== request) return;
			error = errorText(err);
			otherCutover = err instanceof ApiError && err.error === 'cutover_fixed';
			// Row problems point at the line of the file: rows.3.date → line 5 (the header is line 1).
			rowErrors = Object.entries(fieldErrors(err)).map(([k, v]) => {
				const m = k.match(/^rows\.(\d+)\.(.+)$/);
				return [m ? t('ob.row_field', { line: file?.rows[Number(m[1])]?.line ?? Number(m[1]) + 2, field: tc('ob.field', m[2]!) }) : tc('ob.field', k), v];
			});
		} finally {
			busy = false;
		}
	}

	const steps = $derived([
		{ label: t('ob.step_what'), done: step > 1, disabled: busy },
		{ label: t('ob.step_file'), done: !!file, disabled: busy || step < 2 },
		{ label: t('ob.step_columns'), done: step > 3, disabled: busy || !file },
		{ label: t('ob.step_check'), done: false, disabled: busy || !report }
	]);
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('ob.title')}</h2>
		<p class="small muted">{t('ob.intro')}</p>
	</div>
	<Stepper {steps} current={step} onpick={(n) => (step = n)} />
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	{#if otherCutover}<div class="row"><button class="btn sm" type="button" onclick={changeCutover} disabled={busy}>{t('ob.change_cutover', { date: date(cutover) })}</button></div>{/if}
	{#if rowErrors.length}
		<ul class="small errs">
			{#each rowErrors.slice(0, 20) as [where, code]}<li>{where}: {tc('ob.err', code)}</li>{/each}
		</ul>
	{/if}
	{#if done}
		<p class="alert ok small" role="status">{t('ob.done', { n: done.new, already: done.already, date: date(done.cutover) })}</p>
	{/if}

	{#if step === 1}
		<div class="grid c2">
			<Field
				id="ob-kind"
				label={t('ob.kind')}
				bind:value={kind}
				options={[
					{ value: 'invoices', label: t('ob.kind.invoices') },
					{ value: 'bills', label: t('ob.kind.bills') }
				]}
			/>
			<Field id="ob-cutover" label={t('ob.cutover')} type="date" bind:value={cutover} hint={t('ob.cutover_hint')} />
		</div>
		<p class="small muted">{t('mig.cutover_hint')}</p>
		<p class="small muted">{t('ob.journal_first')}</p>
		<div class="row end"><button class="btn primary" onclick={() => (step = 2)}>{t('common.next')}</button></div>
	{:else if step === 2}
		<p class="small muted">{t('ob.file_hint')}</p>
		<div class="row">
			<label class="btn primary">
				<Icon name="upload" size={18} />{t('ob.pick')}
				<input class="sr-only" type="file" accept=".csv,text/csv,.xlsx,application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" disabled={busy} onchange={pick} />
			</label>
			{#if file}<span class="small">{t('io.rows', { name: file.name, n: file.rows.length })}</span>{/if}
		</div>
	{:else if step === 3 && file}
		<div class="grid c3">
			{#each fields as f (f)}
				<Field id="ob-map-{f}" label={tc('ob.field', f)} bind:value={mapping[f]} options={columnOpts} disabled={busy} />
			{/each}
		</div>
		<DateOrder id="ob-date" {order} bind:value={dateAnswer} disabled={busy} />
		{#if askVat}
			<Field
				id="ob-vat"
				label={t('ob.vat')}
				bind:value={vat}
				options={[
					{ value: '', label: '—' },
					{ value: 'included', label: t('ob.vat.included') },
					{ value: 'none', label: t('ob.vat.none') }
				]}
				hint={t(kind === 'bills' ? 'ob.vat_hint_bills' : 'ob.vat_hint')}
				disabled={busy}
			/>
		{/if}
		<div class="table-wrap">
			<table class="table small">
				<thead><tr><th>{t('ob.field.number')}</th><th>{t('ob.field.contact')}</th><th>{t('ob.field.date')}</th><th>{t('ob.field.due_date')}</th><th class="num">{t('ob.field.vat')}</th><th class="num">{t('ob.field.open')}</th></tr></thead>
				<tbody>
					{#each rows.slice(0, 8) as r, i (i)}
						<tr>
							<td class="mono">{r.number}{#if r.credit === null}{' '}<span class="badge warn">{t('v.invalid')}</span>{:else if r.credit}{' '}<span class="badge">{t('ob.credit')}</span>{/if}</td>
							<td dir="auto">{r.contact}</td>
							<td>{r.date}</td>
							<td>{r.due_date ?? ''}</td>
							<td class="num">{r.vat ?? ''}</td>
							<td class="num">{r.open} {r.currency ?? 'AED'}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		<div class="row end"><button class="btn primary" onclick={() => send('preview')} disabled={busy || (!!order.sample && !dateFmt) || (askVat && !vat)}>{busy ? t('common.loading') : t('ob.check')}</button></div>
	{:else if step === 4 && report}
		<div class="stack tight">
			<p>{t('ob.preview', { n: report.new, customers: report.customers_new, already: report.already, amount: money(report.amount) })}</p>
			{#if report.due_by_terms.count}<p class="alert info small">{t('ob.due_by_terms', { n: report.due_by_terms.count, days: report.due_by_terms.days })}</p>{/if}
			<dl class="checks">
				<dt>{t('ob.journal', { code: report.checks.account, date: date(report.cutover) })}</dt>
				<dd class="num">{money(report.checks.journal)}</dd>
				<dt>{t('ob.documents')}</dt>
				<dd class="num">{money(report.checks.documents)}</dd>
				<dt>{t('ob.difference')}</dt>
				<dd class="num"><span class="badge {report.checks.matches ? 'ok' : 'warn'}">{money(report.checks.difference)}</span></dd>
			</dl>
			{#if !report.checks.matches}<p class="alert warn small">{t('ob.mismatch')}</p>{/if}
			{#if report.matched?.length}
				<ul class="alert warn small">{#each report.matched as m (m.contact)}<li>{t('ob.matched', { contact: m.contact, customer: m.customer ?? '' })}</li>{/each}</ul>
			{/if}
			<p class="small muted">{t('ob.safeguards')}</p>
		</div>
		<div class="row end">
			<button class="btn" disabled={busy} onclick={() => (step = 3)}>{t('common.back')}</button>
			<button class="btn primary" onclick={() => send('import')} disabled={busy || !report.new}>{busy ? t('common.loading') : t('ob.import', { n: report.new })}</button>
		</div>
	{/if}
</section>

<style>
	.errs {
		margin: 0;
		padding-inline-start: var(--s3);
		color: var(--danger);
	}
	.checks {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto;
		gap: 4px var(--s2);
		margin: 0;
		max-width: 520px;
	}
	.checks dd {
		margin: 0;
		text-align: end;
	}
</style>
