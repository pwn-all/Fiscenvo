<script lang="ts">
	import { untrack } from 'svelte';
	import { downloadBlob, getBlob, post } from '#lib/api.ts';
	import { canWrite, errorText, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { seesAll } from '#lib/access.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { asTyped, decimalInput } from '#lib/calc.ts';
	import { date, money, today } from '#lib/format.ts';
	import { autoMap, columnCells, dateOrder, INVALID_CELL, mapCustomer, mapExpense, paidUnsaid, parseCsv, readText, SYNONYMS, type Csv, type DateFormat, type ImportKind, type Mapping } from '#lib/importers.ts';
	import type { ImportResult } from '#lib/types.ts';
	import { customColumns, loadFields, type FieldDef } from '#lib/custom.ts';
	import DateOrder from './DateOrder.svelte';
	import Field from './Field.svelte';
	import FullBackup from './FullBackup.svelte';
	import Icon from './Icon.svelte';
	import MigrateWizard from './MigrateWizard.svelte';
	import OpeningItems from './OpeningItems.svelte';

	let { cid }: { cid: string } = $props();
	const MAX_ROWS = 5000;
	// Whole-company copies need a view of every area (`access::route_scope`): an export reads, the rest needs the
	// settings area in full.
	const exporter = $derived(canWrite() && seesAll(level, isAdmin()));
	const writer = $derived(exporter && level('settings') === 'full');
	const admin = $derived(isAdmin() && writer);

	// Export -------------------------------------------------------------------------------------
	async function exportCsv(entity: 'customers' | 'invoices' | 'expenses') {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/export/${entity}.csv`), `${entity}-${today()}.csv`);
		} catch (e) {
			toastError(e);
		}
	}

	const pickText = (input: HTMLInputElement) => {
		const file = input.files?.[0];
		input.value = '';
		return file ? readText(file).then((text) => ({ name: file.name, text })) : null;
	};

	const created = (r: ImportResult) => Object.values(r.created).reduce((a, n) => a + (n ?? 0), 0);

	// Restore from a JSON backup made by an earlier version (the full backup is FullBackup.svelte) ------
	let backupFile = $state<{ name: string; data: unknown } | null>(null);
	let backupResult = $state<ImportResult | null>(null);
	let backupError = $state('');
	let busy = $state(false);

	async function importBackup(dryRun: boolean) {
		if (!backupFile) return;
		busy = true;
		try {
			backupResult = await post<ImportResult>(`/api/companies/${cid}/import/backup`, { backup: backupFile.data, dry_run: dryRun });
			if (!dryRun) {
				toast(t('io.imported', { n: created(backupResult) }));
				backupFile = null;
			}
		} catch (e) {
			backupResult = null;
			backupError = errorText(e);
		} finally {
			busy = false;
		}
	}

	async function pickBackup(e: Event) {
		const picked = await pickText(e.currentTarget as HTMLInputElement);
		if (!picked) return;
		backupError = '';
		backupResult = null;
		try {
			const data = JSON.parse(picked.text);
			if (data?.format !== 'fiscenvo/backup') throw new Error();
			backupFile = { name: picked.name, data };
			await importBackup(true);
		} catch {
			backupFile = null;
			backupError = t('io.bad_backup');
		}
	}

	// CSV from other apps --------------------------------------------------------------------------
	type Preset = 'zoho' | 'quickbooks' | 'xero' | 'other';
	// Typical date layout of each app's export: said when the file itself does not show its own.
	const PRESET_DATES: Partial<Record<Preset, DateFormat>> = { quickbooks: 'MDY', xero: 'DMY' };
	let kind = $state<ImportKind>('customers');
	let preset = $state<Preset>('zoho');
	let dateAnswer = $state<DateFormat | ''>('');
	// Whether the purchases that do not say it are paid already: asked once per file.
	let paidAnswer = $state<'paid' | 'owed' | ''>('');
	let csv = $state<(Csv & { name: string }) | null>(null);
	let mapping = $state<Mapping>({});
	let csvResult = $state<ImportResult | null>(null);
	let csvError = $state('');
	// Rows the check flagged as possible duplicates that the user confirmed are other documents.
	let allowed = $state<number[]>([]);

	async function pickCsv(e: Event) {
		const picked = await pickText(e.currentTarget as HTMLInputElement);
		if (!picked) return;
		csvError = '';
		csvResult = null;
		const parsed = parseCsv(picked.text);
		if (!parsed.headers.length || !parsed.rows.length) {
			csv = null;
			csvError = t('io.empty_csv');
			return;
		}
		csv = { ...parsed, name: picked.name };
		dateAnswer = '';
		paidAnswer = '';
		mapping = autoMap(parsed.headers, kind);
	}

	// Re-map when the data type changes.
	$effect(() => {
		const k = kind;
		untrack(() => {
			csvResult = null;
			if (csv) mapping = autoMap(csv.headers, k);
		});
	});
	const order = $derived(dateOrder(csv && kind === 'expenses' ? columnCells(csv.rows, ['date', 'supply_date', 'due_date', 'paid_at', 'received_on', 'vat_date'].map((f) => mapping[f] ?? -1)) : []));
	const dateFmt = $derived(order.proven ?? dateAnswer);
	const unsaid = $derived(csv && kind === 'expenses' ? csv.rows.filter((r) => paidUnsaid(r.cells, mapping)).length : 0);
	const unanswered = $derived((!!order.sample && !dateFmt) || (unsaid > 0 && !paidAnswer));

	const fields = $derived(Object.keys(SYNONYMS[kind]));
	// Columns named cf_<key> or after a custom field's label fill that field (docs/CUSTOMIZATION.md).
	let defs = $state<FieldDef[]>([]);
	$effect(() => {
		const c = cid;
		untrack(() => loadFields(c).then((d) => (defs = d), () => {}));
	});
	const custom = $derived(csv ? customColumns(csv.headers, defs, kind === 'customers' ? 'customer' : 'purchase') : []);
	const withCustom = <T,>(row: T, cells: string[]) => {
		const values = Object.fromEntries(custom.filter((c) => cells[c.index]?.trim()).map((c) => [c.key, c.type === 'number' ? decimalInput(asTyped(cells[c.index]!)) : cells[c.index]!.trim()]));
		return Object.keys(values).length ? { ...row, custom_fields: values } : row;
	};
	const columnOpts = $derived([{ value: -1, label: '—' }, ...(csv?.headers ?? []).map((h, i) => ({ value: i, label: h || `#${i + 1}` }))]);
	const rows = $derived(
		csv ? csv.rows.map((r) => withCustom(kind === 'customers' ? mapCustomer(r.cells, mapping) : mapExpense(r.cells, mapping, dateFmt, paidAnswer === 'owed'), r.cells)) : []
	);
	const preview = $derived(rows.slice(0, 10) as Record<string, any>[]);
	const lineOf = (row: number) => csv?.rows[row]?.line ?? row + 2;

	async function runCsv(dryRun: boolean) {
		if (!csv) return;
		if (rows.length > MAX_ROWS) return (csvError = t('io.too_many', { n: MAX_ROWS }));
		busy = true;
		try {
			// The check always lists every possible duplicate; only the import sends the confirmed ones.
			const allow_duplicates = dryRun ? [] : allowed;
			const sent = rows;
			const result = await post<ImportResult>(`/api/companies/${cid}/import/${kind}`, { rows: sent, dry_run: dryRun, allow_duplicates });
			// A decimal that cannot be read fails before the usual field checks.
			for (const issue of result.errors) {
				const row = sent[issue.row];
				if (issue.fields._ === 'invalid' && row && 'net_amount' in row) {
					for (const key of ['net_amount', 'vat_amount', 'exchange_rate', 'import_value', 'recoverable_percent'] as const) {
						if (row[key] === INVALID_CELL) {
							delete issue.fields._;
							issue.fields[key] = 'invalid';
						}
					}
				}
			}
			csvResult = result;
			allowed = [];
			if (!dryRun) {
				toast(t('io.imported', { n: created(csvResult) }));
				csv = null;
			}
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	const presets = $derived((['zoho', 'quickbooks', 'xero', 'other'] as const).map((p) => ({ value: p, label: tc('io.preset', p) })));
	const kinds = $derived((['customers', 'expenses'] as const).map((k) => ({ value: k, label: tc('io.kind', k) })));
	const previewCols = $derived(
		kind === 'customers'
			? ['name', 'legal_name', ...['legal_name_ar'].filter((f) => mapping[f] >= 0), 'trn', ...['tin'].filter((f) => mapping[f] >= 0), 'email', 'city', 'country']
			: [
				'date', 'supplier_name', 'document_number', 'credit_note', 'net_amount', 'vat_amount', 'treatment', 'category', 'due_date', 'paid',
				...['open', 'paid_at', 'paid_rate', 'payment_method', 'applied', 'currency', 'exchange_rate', 'import_value', 'customs', 'permit_no', 'supply_date', 'received_on', 'vat_date', 'recoverable_percent', 'attribution', 'intended_payment_method', 'paid_in_cash'].filter((f) => mapping[f] >= 0)
			]
	);
	function cell(r: Record<string, any>, k: string) {
		if (k === 'credit_note') {
			if (typeof r.credit_note !== 'boolean') return t('v.invalid');
			return r.credit_note ? t('exp.credit_note') : r.debit_note ? t('io.field.debit_note') : t('io.purchase');
		}
		// What a balance leaves is worked out by the check, with the document's VAT and all its lines.
		if (k === 'paid') return r.paid ?? (r.open !== undefined ? '' : r.due_date || r.owed ? '0.00' : t('io.paid_full'));
		return k === 'city' || k === 'country' ? (r.address?.[k] ?? '') : (r[k] ?? '');
	}
	const rowAt = (i: number) => (rows[i] ?? {}) as Record<string, any>;
	const toImport = $derived(csvResult ? created(csvResult) + allowed.length : 0);
</script>

{#snippet result(r: ImportResult, line: (row: number) => number)}
	<div class="stack tight" role="status">
		<p class="strong">
			{r.dry_run ? t('io.dry_summary', { n: created(r), skipped: r.skipped, errors: r.errors.length }) : t('io.summary', { n: created(r), skipped: r.skipped, errors: r.errors.length })}
		</p>
		{#if Object.keys(r.created).length > 1}
			<p class="small muted">{Object.entries(r.created).map(([k, n]) => `${tc('io.kind', k)}: ${n}`).join(' · ')}</p>
		{/if}
		{#if r.errors.length}
			<ul class="errors small">
				{#each r.errors.slice(0, 50) as e}
					<li>
						{#if e.section && Object.keys(r.created).length > 1}{tc('io.kind', e.section)}{' · '}{/if}
						<span class="strong">{t('io.line', { n: line(e.row) })}</span>
						<bdi>{Object.entries(e.fields).map(([f, code]) => f === '_' ? tc('v', code) : `${tc('io.field', f.replace(/^address\./, ''))}: ${tc('v', code)}`).join(' · ')}</bdi>
					</li>
				{/each}
			</ul>
			{#if r.errors.length > 50}<p class="small muted">{t('io.more_errors', { n: r.errors.length - 50 })}</p>{/if}
		{/if}
	</div>
{/snippet}

<div class="stack loose">
	{#if !writer}<div class="alert">{t('set.read_only')}</div>{/if}

	{#if admin}<FullBackup {cid} />{/if}

	{#if exporter}
		<section class="card stack">
			<h2>{t('io.export')}</h2>
			<p class="small muted">{t('io.export_sub')}</p>
			<div class="row">
				{#each ['customers', 'invoices', 'expenses'] as const as x (x)}
					<button class="btn" onclick={() => exportCsv(x)}><Icon name="download" size={18} />{tc('io.csv', x)}</button>
				{/each}
			</div>
		</section>
	{/if}

	{#if admin}<MigrateWizard {cid} />{/if}
	{#if admin}{#key cid}<OpeningItems {cid} />{/key}{/if}

	{#if admin}
		<details class="card">
			<summary class="strong">{t('bk.legacy_title')}</summary>
			<div class="stack">
				<p class="small muted">{t('io.restore_sub')}</p>
				<div class="row">
					<label class="btn">
						<Icon name="upload" size={18} />{t('io.pick_backup')}
						<input class="sr-only" type="file" accept="application/json,.json" onchange={pickBackup} />
					</label>
					{#if backupFile}<span class="small">{backupFile.name}</span>{/if}
				</div>
				{#if backupError}<p class="err" role="alert"><bdi>{backupError}</bdi></p>{/if}
				{#if backupResult}
					{@render result(backupResult, (row) => row + 1)}
					{#if backupResult.dry_run && backupFile && created(backupResult)}
						<div class="row end"><button class="btn primary" onclick={() => importBackup(false)} disabled={busy}>{t('io.confirm')}</button></div>
					{/if}
				{/if}
			</div>
		</details>
	{/if}

	{#if writer}
		<section class="card stack">
			<h2>{t('io.csv_import')}</h2>
			<p class="small muted">{t('io.csv_sub')}</p>
			<div class="grid c3">
				<Field id="io-kind" label={t('io.what')} bind:value={kind} options={kinds} />
				<Field id="io-preset" label={t('io.source')} bind:value={preset} options={presets} />
			</div>
			<div class="row">
				<label class="btn">
					<Icon name="upload" size={18} />{t('io.pick_csv')}
					<input class="sr-only" type="file" accept=".csv,text/csv" onchange={pickCsv} />
				</label>
				{#if csv}<span class="small">{t('io.rows', { name: csv.name, n: csv.rows.length })}</span>{/if}
			</div>
			{#if csvError}<p class="err" role="alert">{csvError}</p>{/if}

			{#if csv}
				<h3 class="section-title">{t('io.mapping')}</h3>
				<div class="grid c3">
					{#each fields as f (kind + f)}
						<Field id="io-map-{f}" label={tc('io.field', f)} bind:value={mapping[f]} options={columnOpts} oninput={() => (csvResult = null)} />
					{/each}
				</div>

				<DateOrder id="io-date" {order} bind:value={dateAnswer} app={tc('io.preset', preset)} usual={PRESET_DATES[preset]} oninput={() => (csvResult = null)} />
				{#if unsaid}
					<div aria-live="polite">
						<Field
							id="io-paid"
							label={t('io.paid_label')}
							bind:value={paidAnswer}
							options={[{ value: 'paid', label: t('io.paid_yes') }, { value: 'owed', label: t('io.paid_no') }]}
							placeholder={t('io.date_choose')}
							error={paidAnswer ? null : t('io.paid_ask', { n: unsaid })}
							oninput={() => (csvResult = null)}
						/>
					</div>
				{/if}

				<h3 class="section-title">{t('io.preview')}</h3>
				<div class="table-wrap">
					<table>
						<thead><tr><th>#</th>{#each previewCols as c (c)}<th>{tc('io.field', c)}</th>{/each}</tr></thead>
						<tbody>
							{#each preview as r, i (i)}
								<tr><td class="muted">{lineOf(i)}</td>{#each previewCols as c (c)}<td dir="auto">{cell(r, c)}</td>{/each}</tr>
							{/each}
						</tbody>
					</table>
				</div>

				{#if csvResult}{@render result(csvResult, lineOf)}{/if}
				{#if csvResult?.dry_run && csvResult.rates?.length}
					<div class="stack tight">
						<p class="strong">{t('io.rates_title')}</p>
						<ul class="errors small">
							{#each csvResult.rates.slice(0, 50) as r (r.row)}
								<li><span class="strong">{t('io.line', { n: lineOf(r.row) })}</span> <bdi>{t('io.rate_used', { currency: r.currency, rate: r.rate, date: date(r.date) })}</bdi></li>
							{/each}
						</ul>
						{#if csvResult.rates.length > 50}<p class="small muted">{t('io.more_rates', { n: csvResult.rates.length - 50 })}</p>{/if}
					</div>
				{/if}
				{#if csvResult?.dry_run && csvResult.applied?.length}
					<div class="stack tight">
						<p class="strong">{t('io.applied_title')}</p>
						<p class="small muted">{t('io.applied_hint')}</p>
						<ul class="errors small">
							{#each csvResult.applied.slice(0, 50) as a (a.row)}
								<li><span class="strong">{t('io.line', { n: lineOf(a.row) })}</span> <bdi>{rowAt(a.row).supplier_name} · {money(a.amount, a.currency)}</bdi></li>
							{/each}
						</ul>
						{#if csvResult.applied.length > 50}<p class="small muted">{t('io.more_errors', { n: csvResult.applied.length - 50 })}</p>{/if}
					</div>
				{/if}
				{#if csvResult?.dry_run && csvResult.duplicates?.length}
					<fieldset class="stack tight">
						<legend class="strong">{t('io.dup_title')}</legend>
						<p class="small muted">{t('io.dup_hint')}</p>
						<ul class="dups small">
							{#each csvResult.duplicates as d (d.row)}
								<li>
									<label>
										<input
											type="checkbox"
											checked={allowed.includes(d.row)}
											onchange={(e) => (allowed = e.currentTarget.checked ? [...allowed, d.row] : allowed.filter((r) => r !== d.row))}
										/>
										<span class="strong">{t('io.line', { n: lineOf(d.row) })}</span>
										<span dir="auto">{rowAt(d.row).supplier_name} · {rowAt(d.row).document_number || `${rowAt(d.row).net_amount ?? ''} ${rowAt(d.row).currency ?? 'AED'}`}</span>
										<span class="muted">· {d.date ? t('io.dup_existing', { date: date(d.date) }) : t('io.dup_row', { n: lineOf(d.of_row ?? 0) })}</span>
									</label>
								</li>
							{/each}
						</ul>
					</fieldset>
				{/if}
				<div class="row end">
					<button class="btn" onclick={() => runCsv(true)} disabled={busy || unanswered}>{t('io.check')}</button>
					{#if csvResult?.dry_run && toImport}
						<button class="btn primary" onclick={() => runCsv(false)} disabled={busy || unanswered}>{t('io.confirm_n', { n: toImport })}</button>
					{/if}
				</div>
			{/if}
		</section>
	{/if}
</div>

<style>
	label.btn,
	summary {
		cursor: pointer;
	}
	fieldset {
		border: 0;
		margin: 0;
		padding: 0;
	}
	.dups {
		list-style: none;
		margin: 0;
		padding: 0;
		max-height: 260px;
		overflow-y: auto;
	}
	.dups label {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--s1);
		cursor: pointer;
	}
	.errors {
		margin: 0;
		padding-inline-start: 18px;
		max-height: 260px;
		overflow-y: auto;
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
	}
	td {
		white-space: nowrap;
	}
	th {
		text-wrap: balance;
		color: var(--muted);
		font-weight: 550;
	}
</style>
