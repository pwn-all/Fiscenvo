<script lang="ts">
	// Statement import: file → preview (CSV column mapping, duplicates, warnings) → import.
	import { post } from '#lib/api.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import type { BankAccount, BankPreview, CsvMapping, ImportResult } from '#lib/bank.ts';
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
	const headers = $derived(preview ? (preview.headers.length ? preview.headers : (preview.sample[Number(headerRow)] ?? [])) : []);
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
			description,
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

	async function load(withMapping: boolean) {
		error = '';
		busy = true;
		try {
			preview = await post<BankPreview>(`/api/companies/${cid}/bank/accounts/${account}/preview`, {
				content,
				mapping: withMapping ? mapping() : undefined
			});
			if (!withMapping) setMapping(preview.mapping);
		} catch (e) {
			const f = fieldErrors(e);
			error = f.content ? tc('v', f.content) : errorText(e);
		} finally {
			busy = false;
		}
	}

	async function pick(file: File | undefined) {
		if (!file) return;
		filename = file.name;
		content = await file.text();
		await load(false);
	}

	async function doImport() {
		busy = true;
		error = '';
		try {
			const body = { content, filename, mapping: preview?.format === 'csv' ? mapping() : undefined };
			const r = await post<ImportResult>(`/api/companies/${cid}/bank/accounts/${account}/import`, body);
			onimported(r, account);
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
			<span class="small">{t('bank.preview_counts', { new: preview.new, dup: preview.duplicates })}</span>
		</div>
		{#each preview.warnings as w (w)}<div class="alert warn" role="status">{tc('bank.warn', w)}</div>{/each}
		{#if preview.errors.length && preview.errors[0].problem !== 'mapping_required'}
			<p class="small muted">{t('bank.rows_skipped', { n: preview.errors.length })}</p>
		{/if}

		{#if preview.format === 'csv'}
			<details class="mapping" open={!preview.mapping || preview.lines.length === 0}>
				<summary class="strong">{t('bank.mapping')}</summary>
				<p class="small muted">{t('bank.mapping_hint')}</p>
				<div class="grid c3">
					<Field id="bi-hr" label={t('bank.col.header_row')} type="number" min="0" bind:value={headerRow} />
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

		<div class="table-wrap preview">
			<table class="table">
				<thead>
					<tr><th>{t('bank.col.date')}</th><th>{t('bank.col.description')}</th><th class="num">{t('bank.balance')}</th><th class="num">{t('bank.col.amount')}</th></tr>
				</thead>
				<tbody>
					{#each preview.lines.slice(0, 100) as l, i (i)}
						<tr class:dup={l.duplicate}>
							<td class="nowrap">{date(l.date)}</td>
							<td>
								<span>{l.description}</span>
								{#if l.duplicate}<span class="badge">{t('bank.duplicate')}</span>{/if}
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

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	<div class="row end">
		{#if preview}
			<button type="button" class="btn ghost" onclick={() => (preview = null)}>{t('common.back')}</button>
			<button type="button" class="btn primary" onclick={doImport} disabled={busy || !preview.new}>
				{t('bank.do_import', { n: preview.new })}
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
	.nowrap {
		white-space: nowrap;
	}
	.block {
		display: block;
	}
</style>
