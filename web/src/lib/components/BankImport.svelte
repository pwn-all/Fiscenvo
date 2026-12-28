<script lang="ts">
	// Statement import: file → preview (CSV column mapping, duplicates, warnings) → import.
	import { ApiError, post } from '#lib/api.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { readText } from '#lib/importers.ts';
	import { brings, reviewedImport, type BankAccount, type BankImportReview, type BankPreview, type CsvMapping, type ImportResult } from '#lib/bank.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Amount from './Amount.svelte';

	let {
		cid,
		accounts,
		accountId,
		onimported,
		oncancel
	}: { cid: string; accounts: BankAccount[]; accountId: string; onimported: (r: ImportResult, accountId: string) => void; oncancel: () => void } = $props();

	// Read once: the parent remounts the wizard each time it opens.
	const initialAccount = () => accountId || accounts[0]?.id || '';
	let account = $state(initialAccount());
	let filename = $state('');
	let content = $state('');
	let preview = $state<BankPreview | null>(null);
	let reviewed = $state.raw<BankImportReview | null>(null);
	let error = $state('');
	let busy = $state(false);
	let dragging = $state(false);

	const ROLES = ['date', 'amount', 'debit', 'credit', 'balance', 'reference', 'counterparty'] as const;
	type Role = (typeof ROLES)[number];
	let cols = $state<Record<Role, string>>({ date: '', amount: '', debit: '', credit: '', balance: '', reference: '', counterparty: '' });
	let description = $state<number[]>([]);
	let headerRow = $state('0');
	let dateFormat = $state('auto');
	let decimalComma = $state(false);

	const currency = $derived(accounts.find((a) => a.id === account)?.currency ?? 'AED');
	const headers = $derived(preview?.sample[Number(headerRow)] ?? preview?.headers ?? []);
	// The file's first rows by what they say (the server leaves blank ones out); the one it found may come later.
	const headerRows = $derived([
		...(preview?.sample ?? []).map((row, i) => ({ value: String(i), label: `${i + 1}. ${row.filter(Boolean).join(' · ')}` })),
		...(preview && !preview.sample[Number(headerRow)] ? [{ value: headerRow, label: `${Number(headerRow) + 1}. ${preview.headers.join(' · ')}` }] : [])
	]);
	const colOptions = $derived([{ value: '', label: '—' }, ...headers.map((h, i) => ({ value: String(i), label: h || `#${i + 1}` }))]);

	function setMapping(m: CsvMapping | null) {
		for (const r of ROLES) cols[r] = m?.[r] != null ? String(m[r]) : '';
		description = m?.description ?? [];
		headerRow = String(m?.header_row ?? 0);
		dateFormat = m?.date_format ?? 'auto';
		decimalComma = m?.decimal_comma ?? false;
	}

	function mapping(): CsvMapping {
		const n = (v: string) => (v === '' ? null : Number(v));
		return {
			header_row: Number(headerRow) || 0,
			date: n(cols.date),
			description: [...description],
			amount: n(cols.amount),
			debit: n(cols.debit),
			credit: n(cols.credit),
			balance: n(cols.balance),
			reference: n(cols.reference),
			counterparty: n(cols.counterparty),
			date_format: dateFormat,
			decimal_comma: decimalComma
		};
	}

	function inputs(options: CsvMapping | undefined): BankImportReview {
		return { account, content, filename, mapping: options, expected_currency: currency };
	}

	const ready = $derived(reviewedImport(reviewed, inputs(preview?.format === 'csv' ? mapping() : undefined)));

	async function load(withMapping: boolean) {
		const request = inputs(withMapping ? mapping() : undefined);
		reviewed = null;
		error = '';
		busy = true;
		try {
			const result = await post<BankPreview>(`/api/companies/${cid}/bank/accounts/${request.account}/preview`, {
				content: request.content,
				expected_currency: request.expected_currency,
				mapping: request.mapping
			});
			preview = result;
			if (!withMapping) {
				setMapping(result.mapping);
				if (result.format === 'csv') request.mapping = mapping();
			}
			reviewed = request;
		} catch (e) {
			const f = fieldErrors(e);
			error = f.content ? tc('v', f.content) + (e instanceof ApiError && e.data.mixed ? ` (${e.data.mixed})` : '') : errorText(e);
		} finally {
			busy = false;
		}
	}

	async function pick(file: File | undefined) {
		if (!file || busy) return;
		busy = true;
		try {
			filename = file.name;
			content = await readText(file);
			await load(false);
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = false;
		}
	}

	async function doImport() {
		if (!ready || !preview || !brings(preview) || busy) return;
		const { account: destination, ...body } = ready;
		busy = true;
		error = '';
		try {
			const r = await post<ImportResult>(`/api/companies/${cid}/bank/accounts/${destination}/import`, body);
			onimported(r, destination);
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = false;
		}
	}

	function toggleDescription(i: number) {
		description = description.includes(i) ? description.filter((x) => x !== i) : [...description, i].sort((a, b) => a - b);
	}
</script>

<div class="stack">
	{#if !preview}
		<Field
			id="bi-account"
			disabled={busy}
			label={t('bank.account')}
			bind:value={account}
			options={accounts.map((a) => ({ value: a.id, label: `${a.name} · ${a.currency}` }))}
		/>
		<label
			class="drop"
			class:dragging
			ondragover={(e) => {
				e.preventDefault();
				dragging = true;
			}}
			ondragleave={() => (dragging = false)}
			ondrop={(e) => {
				e.preventDefault();
				dragging = false;
				pick(e.dataTransfer?.files[0]);
			}}
		>
			<Icon name="upload" size={28} />
			<span class="strong">{busy ? t('common.loading') : t('bank.drop')}</span>
			<span class="small muted">{t('bank.file_hint')}</span>
			<span class="btn sm">{t('bank.choose_file')}</span>
			<input
				type="file"
				disabled={busy}
				class="sr-only"
				accept=".csv,.txt,.sta,.940,.mt940,.xml,.ofx,.qfx,.qif,text/csv,text/plain,application/xml,text/xml"
				onchange={(e) => pick(e.currentTarget.files?.[0])}
			/>
		</label>
	{:else}
		<div class="row between">
			<span class="row">
				<span class="badge accent">{tc('bank.format', preview.format)}</span>
				<span class="small muted">{filename}</span>
			</span>
			{#if ready}<span class="small">{t('bank.preview_counts', { new: preview.new, dup: preview.duplicates })}{preview.corrections ? ` · ${t('bank.corrections', { n: preview.corrections })}` : ''}{preview.identified ? ` · ${t('bank.identified', { n: preview.identified })}` : ''}</span>{/if}
		</div>
		{#if ready}
			{#each preview.warnings as w}<div class="alert warn" role="status">{tc('bank.warn', w)}</div>{/each}
			{#if preview.errors.length && preview.errors[0].problem !== 'mapping_required'}
				<div class="alert warn" role="status">{t('bank.rows_skipped', { n: preview.errors.length })}</div>
			{/if}
		{:else if !busy}
			<p class="alert warn" role="status">{t('bank.preview_stale')}</p>
		{/if}

		{#if preview.format === 'csv'}
			<details class="mapping" open={!preview.mapping || preview.lines.length === 0}>
				<summary class="strong">{t('bank.mapping')}</summary>
				<p class="small muted">{t('bank.mapping_hint')}</p>
				<div class="grid c3">
					<Field id="bi-hr" label={t('bank.col.header_row')} bind:value={headerRow} options={headerRows} />
					{#each ROLES as r (r)}
						<Field id="bi-{r}" label={tc('bank.col', r)} bind:value={cols[r]} options={colOptions} />
					{/each}
					<Field
						id="bi-df"
						label={t('bank.date_format')}
						bind:value={dateFormat}
						options={['auto', 'dmy', 'mdy', 'ymd'].map((f) => ({ value: f, label: tc('bank.df', f) }))}
					/>
				</div>
				<fieldset class="stack tight">
					<legend class="label">{t('bank.col.description')}</legend>
					<div class="row">
						{#each headers as h, i (i)}
							<label class="chip"><input type="checkbox" checked={description.includes(i)} onchange={() => toggleDescription(i)} />{h || `#${i + 1}`}</label>
						{/each}
					</div>
				</fieldset>
				<div class="row between">
					<label class="check"><input type="checkbox" bind:checked={decimalComma} /><span>{t('bank.decimal_comma')}</span></label>
					<button type="button" class="btn sm" onclick={() => load(true)} disabled={busy}><Icon name="refresh" size={16} />{t('bank.refresh')}</button>
				</div>
			</details>
		{/if}

		{#if ready}
			<div class="table-wrap preview">
				<table class="table compact">
					<thead>
						<tr><th class="date-col">{t('bank.col.date')}</th><th>{t('bank.col.description')}</th><th class="num">{t('bank.balance')}</th><th class="num">{t('bank.col.amount')}</th></tr>
					</thead>
					<tbody>
						{#each preview.lines.slice(0, 100) as l, i (i)}
							<tr class:dup={l.duplicate}>
								<td class="date-col">{date(l.date)}</td>
								<td class="description">
									<time class="inline-date small muted" datetime={l.date}>{date(l.date)}</time>
									<span>{l.description}</span>
									{#if l.duplicate}<span class="badge">{t('bank.duplicate')}</span>{:else if l.correction}<span class="badge warn">{tc('bank.correction', l.correction)}</span>{/if}
									{#if l.counterparty || l.reference}<span class="small muted block">{[l.counterparty, l.reference].filter(Boolean).join(' · ')}</span>{/if}
								</td>
								<td class="num small muted">{l.balance ?? ''}</td>
								<td class="num" class:in={Number(l.amount) > 0}><Amount value={l.amount} {currency} signed /></td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	{/if}

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	<div class="row end">
		{#if preview}
			<button type="button" class="btn ghost" disabled={busy} onclick={() => { preview = null; reviewed = null; }}>{t('common.back')}</button>
			<button type="button" class="btn primary" onclick={doImport} disabled={busy || !ready || !brings(preview)}>
				{ready && preview.new ? t('bank.do_import', { n: preview.new }) : t('bank.import')}
			</button>
		{:else}
			<button type="button" class="btn ghost" onclick={oncancel}>{t('common.cancel')}</button>
		{/if}
	</div>
</div>

<style>
	.drop {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 8px;
		padding: var(--s4) var(--s2);
		border: 2px dashed var(--border-strong);
		border-radius: var(--radius);
		text-align: center;
		cursor: pointer;
		transition: border-color 0.2s var(--ease), background 0.2s var(--ease);
	}
	.drop:hover,
	.drop.dragging {
		border-color: var(--accent);
		background: var(--accent-soft);
	}
	.mapping {
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.mapping summary {
		cursor: pointer;
		margin-block-end: var(--s1);
	}
	.chip {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		padding: 4px 10px;
		border-radius: 999px;
		background: var(--surface-3);
		font-size: 0.85rem;
		cursor: pointer;
	}
	.chip input {
		width: 16px;
		height: 16px;
	}
	.preview {
		max-height: 340px;
		overflow: auto;
		border-radius: var(--radius);
		border: 1px solid var(--border);
	}
	.dup {
		opacity: 0.5;
	}
	.in {
		color: var(--ok);
	}
	.description {
		overflow-wrap: anywhere;
	}
	.date-col {
		white-space: nowrap;
	}
	.inline-date {
		display: none;
	}
	@media (max-width: 639px) {
		.date-col {
			display: none;
		}
		.inline-date {
			display: block;
		}
	}
	.block {
		display: block;
	}
</style>
