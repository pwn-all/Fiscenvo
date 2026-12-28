<script lang="ts">
	// Import a payroll register from another payroll system: upload, map, check, import (a draft run).
	import { get, post, put } from '#lib/api.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, today } from '#lib/format.ts';
	import { autoMap, columnCells, dateOrder, INVALID_CELL, mapPayroll, parseCsv, readText, readXlsx, SYNONYMS, type Csv, type DateFormat, type Mapping } from '#lib/importers.ts';
	import type { ImportPreset, PayrollImportReport, PayrollSettings, Run } from '#lib/payroll.ts';
	import DateOrder from './DateOrder.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';

	let { cid, open = $bindable(false), onimported }: { cid: string; open: boolean; onimported: (run: Run) => void } = $props();

	const base = $derived(`/api/companies/${cid}`);
	const fields = Object.keys(SYNONYMS.payroll);
	// Details needed to create someone the register names but the company does not have yet.
	const CREATE = ['person_id', 'routing_code', 'nationality', 'joining_date', 'monthly_gross'] as const;

	let month = $state(today().slice(0, 7));
	// The order of the dates a person chose, where no date in the file proves it.
	let dateAnswer = $state<DateFormat | ''>('');
	let presets = $state<ImportPreset[]>([]);
	let presetIndex = $state(-1);
	let presetName = $state('');
	let file = $state<(Csv & { name: string }) | null>(null);
	let mapping = $state<Mapping>({});
	let fixes = $state<Record<number, Record<string, string>>>({});
	let report = $state<PayrollImportReport | null>(null);
	let createUnknown = $state(false);
	let busy = $state(false);
	let fileError = $state('');

	$effect(() => {
		if (!open) return;
		get<PayrollSettings>(`${base}/payroll/settings`).then(
			(s) => (presets = s.import_presets ?? []),
			() => (presets = [])
		);
	});

	function applyPreset() {
		if (!file) return;
		const p = presets[presetIndex];
		if (!p) return void (mapping = autoMap(file.headers, 'payroll'));
		mapping = Object.fromEntries(fields.map((f) => [f, p.columns[f] ? file!.headers.indexOf(p.columns[f]!) : -1]));
	}

	async function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const picked = input.files?.[0];
		input.value = '';
		if (!picked) return;
		fileError = '';
		report = null;
		file = null;
		fixes = {};
		createUnknown = false; // said of the people of another file
		try {
			const xlsx = /\.xlsx$/i.test(picked.name);
			const parsed = xlsx ? await readXlsx(await picked.arrayBuffer()) : parseCsv(await readText(picked));
			if (!parsed.headers.length || !parsed.rows.length) throw new Error('empty');
			file = { ...parsed, name: picked.name };
			dateAnswer = '';
			applyPreset();
		} catch (err) {
			file = null;
			fileError = err instanceof Error && err.message === 'empty' ? t('pim.empty') : t('pim.bad_file');
		}
	}

	const order = $derived(dateOrder(file ? columnCells(file.rows, ['start', 'end', 'joining_date'].map((f) => mapping[f] ?? -1)) : []));
	const dateFmt = $derived(order.proven ?? dateAnswer);
	const undated = $derived(!!order.sample && !dateFmt);
	const rows = $derived(file ? file.rows.map((r, i) => ({ ...mapPayroll(r.cells, mapping, dateFmt), ...(fixes[i] ?? {}) })) : []);
	const columnOpts = $derived([{ value: -1, label: '—' }, ...(file?.headers ?? []).map((h, i) => ({ value: i, label: h || `#${i + 1}` }))]);
	const presetOpts = $derived([{ value: -1, label: t('pim.preset_auto') }, ...presets.map((p, i) => ({ value: i, label: p.name }))]);
	const lineOf = (row: number) => file?.rows[row]?.line ?? row + 2;
	const NUMBERS = ['basic', 'housing', 'transport', 'other_allowances', 'overtime', 'deductions', 'net', 'employer_costs', 'leave_days'];
	/** Cells no number could be read from, named by their row before anything is sent. */
	const unread = $derived(
		rows.flatMap((r, i) => NUMBERS.filter((f) => (r as Record<string, unknown>)[f] === INVALID_CELL).map((f) => t(f === 'leave_days' ? 'pim.whole_days' : 'pim.no_number', { line: lineOf(i), field: fieldLabel(f) })))
	);
	const locked = $derived(!!report?.existing_run && !report.replaces_draft);
	const ready = $derived(!!report && report.problems === 0 && !locked && (report.new_employees === 0 || createUnknown));

	async function savePreset() {
		if (!file || !presetName.trim()) return;
		const columns = Object.fromEntries(fields.filter((f) => mapping[f]! >= 0).map((f) => [f, file!.headers[mapping[f]!]!]));
		const next = [...presets.filter((p) => p.name !== presetName.trim()), { name: presetName.trim(), columns, date_format: dateFmt }];
		try {
			presets = (await put<{ presets: ImportPreset[] }>(`${base}/payroll/import-presets`, { presets: next })).presets;
			presetIndex = presets.findIndex((p) => p.name === presetName.trim());
			presetName = '';
			toast(t('pim.preset_saved'));
		} catch (e) {
			toastError(e);
		}
	}

	async function check() {
		busy = true;
		try {
			const request = { month, rows, dry_run: true };
			const preview = await post<PayrollImportReport>(`${base}/payroll/import`, request);
			if (month === request.month && rows === request.rows) report = preview;
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function run() {
		if (!report || !ready || report.expected_run.month !== month) return;
		busy = true;
		try {
			const res = await post<{ run: Run; new_employees: number }>(`${base}/payroll/import`, { month, rows, expected_run: report.expected_run, create_unknown: createUnknown });
			toast(t('pim.imported'));
			open = false;
			file = null;
			report = null;
			onimported(res.run);
		} catch (e) {
			toastError(e);
			await check(); // show what changed since the check
		} finally {
			busy = false;
		}
	}

	const fieldLabel = (f: string) => tc('pim.field', f.replace(/^employee\./, ''));
	// Somebody who left before the month may be hired again: a new joining date makes the row a new employee.
	const left = (errors: Record<string, string>) => errors.employee === 'not_active';
	const needs = (errors: Record<string, string>) => CREATE.filter((f) => `employee.${f}` in errors || (f === 'joining_date' && left(errors)));
	function fix(i: number, f: string, value: string) {
		const row = { ...(fixes[i] ?? {}), [f]: f === 'nationality' ? value.toUpperCase() : value.trim() };
		if (!row[f]) delete row[f]; // an emptied field is not sent (amounts must be numbers)
		fixes = { ...fixes, [i]: row };
	}
</script>

<Modal bind:open title={t('pim.title')} wide>
	<div class="stack">
		<p class="small muted">{t('pim.intro')}</p>
		<div class="grid c3">
			<Field id="pim-month" label={t('prl.month')} type="month" bind:value={month} oninput={() => (report = null)} />
			<Field id="pim-preset" label={t('pim.preset')} bind:value={presetIndex} options={presetOpts} oninput={() => (applyPreset(), (report = null))} />
		</div>
		<div class="row">
			<label class="btn">
				<Icon name="upload" size={18} />{t('pim.pick')}
				<input class="sr-only" type="file" accept=".csv,.xlsx,text/csv,application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" onchange={pick} />
			</label>
			{#if file}<span class="small">{t('io.rows', { name: file.name, n: file.rows.length })}</span>{/if}
		</div>
		{#if fileError}<p class="err" role="alert">{fileError}</p>{/if}

		{#if file}
			<h3 class="section-title">{t('io.mapping')}</h3>
			<div class="grid c3">
				{#each fields as f (f)}
					<Field id="pim-map-{f}" label={fieldLabel(f)} bind:value={mapping[f]} options={columnOpts} oninput={() => (report = null)} />
				{/each}
			</div>
			<DateOrder id="pim-date" {order} bind:value={dateAnswer} app={presets[presetIndex]?.name} usual={(presets[presetIndex]?.date_format || undefined) as DateFormat | undefined} oninput={() => (report = null)} />
			<div class="row end-items">
				<div class="grow"><Field id="pim-preset-name" label={t('pim.preset_name')} bind:value={presetName} maxlength={60} optional /></div>
				<button type="button" class="btn" onclick={savePreset} disabled={!presetName.trim()}>{t('pim.save_preset')}</button>
			</div>

			{#if report}
				<div class="stack tight" role="status" aria-live="polite">
					{#if locked}
						<div class="alert danger">{t('pim.locked')}</div>
					{:else if report.replaces_draft}
						<div class="alert warn">{t('pim.replaces')}</div>
					{/if}
					<p class="strong">
						{report.problems ? t('pim.problems', { n: report.problems }) : t('pim.ready', { n: report.totals.employees, net: money(report.totals.net) })}
					</p>
				</div>
				<div class="table-wrap">
					<table>
						<thead>
							<tr><th>#</th><th>{t('pim.field.name')}</th><th>{t('pim.matched')}</th><th class="num">{t('pim.gross')}</th><th class="num">{t('pim.field.net')}</th><th>{t('pim.issues')}</th></tr>
						</thead>
						<tbody>
							{#each report.rows as r (r.row)}
								<tr class:bad={Object.keys(r.errors).length > 0}>
									<td class="muted">{lineOf(r.row)}</td>
									<td dir="auto">{r.name}</td>
									<td><span class="badge {r.match === 'unknown' ? 'danger' : r.match === 'new' ? 'info' : 'ok'}">{tc('pim.match', r.match)}</span></td>
									<td class="num">{money(r.gross)}</td>
									<td class="num">{money(r.net)}</td>
									<td class="issues">
										{#if Object.keys(r.errors).length}
											<span class="small">{Object.entries(r.errors).map(([f, code]) => `${fieldLabel(f)}: ${tc('v', code)}`).join(' · ')}</span>
											{#if left(r.errors)}<br /><span class="small muted">{t('pim.hired_again')}</span>{/if}
											{#if needs(r.errors).length}
												<div class="fixes">
													{#each needs(r.errors) as f (f)}
														<Field
															id="pim-fix-{r.row}-{f}"
															label={fieldLabel(f)}
															type={f === 'joining_date' ? 'date' : 'text'}
															inputmode={f === 'monthly_gross' ? 'decimal' : undefined}
															bind:value={() => fixes[r.row]?.[f] ?? '', (v: string) => fix(r.row, f, v)}
														/>
													{/each}
												</div>
											{/if}
										{/if}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
				{#if report.new_employees > 0}
					<label class="check"><input type="checkbox" bind:checked={createUnknown} /><span>{t('pim.create_unknown', { n: report.new_employees })}</span></label>
				{/if}
			{/if}

			{#if unread.length}
				<div class="alert danger" role="alert">
					<ul class="plain">
						{#each unread.slice(0, 20) as line (line)}<li>{line}</li>{/each}
						{#if unread.length > 20}<li>{t('io.more_rates', { n: unread.length - 20 })}</li>{/if}
					</ul>
				</div>
			{/if}
			<div class="row end">
				<button type="button" class="btn" onclick={check} disabled={busy || !month || undated || unread.length > 0}>{t('io.check')}</button>
				{#if report}
					<button type="button" class="btn primary" onclick={run} disabled={busy || !ready || undated}>{t('pim.import_n', { n: report.totals.employees })}</button>
				{/if}
			</div>
		{/if}
		{#if !file && !fileError}<p class="small muted">{t('pim.formats')}</p>{/if}
	</div>
</Modal>

<style>
	label.btn {
		cursor: pointer;
	}
	.end-items {
		align-items: flex-end;
	}
	.table-wrap {
		overflow-x: auto;
	}
	table {
		width: 100%;
		border-collapse: collapse;
		font-size: 0.85rem;
	}
	th,
	td {
		padding: 6px 8px;
		border-block-end: 1px solid var(--border);
		text-align: start;
		vertical-align: top;
	}
	th {
		color: var(--muted);
		font-weight: 550;
	}
	.num {
		text-align: end;
		white-space: nowrap;
	}
	tr.bad td:first-child {
		box-shadow: inset 3px 0 0 var(--danger, #e5484d);
	}
	.issues {
		min-width: 220px;
	}
	.fixes {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
		gap: 8px;
		margin-block-start: 6px;
	}
</style>
