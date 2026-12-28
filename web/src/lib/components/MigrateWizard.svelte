<script lang="ts">
	// Settings → Import / Export: move a company from Zoho Books, QuickBooks, Xero (OAuth) or Tally (XML)
	// at a cut-over date, plus the archive of settled documents (docs/MIGRATION.md). Owners and admins.
	import { onMount } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { accountName } from '#lib/ledger.ts';
	import { readText } from '#lib/importers.ts';
	import { date, money, today } from '#lib/format.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	type Source = 'zoho' | 'qbo' | 'xero' | 'tally';
	type Overview = {
		sources: Record<Source, boolean>;
		zoho_dcs: string[];
		current: { id: string; source: Source; status: string } | null;
		archived: number;
	};
	type Count = { count: number; amount: string };
	type Report = {
		organisation: string;
		accounts: { id: string; code: string | null; name: string; balance: string; suggested: string; target: string }[];
		taxes: { label: string; rate: string; suggested: string; target: string }[];
		chart: { code: string; name: string }[];
		counts: Record<string, number | Count>;
		checks: { debits: string; credits: string; receivables: { trial_balance: string; documents: string }; payables: { trial_balance: string; documents: string } };
		problems: { code: string; name?: string; customer?: string; count?: number; days?: number; numbers?: string[] }[];
		blocking: string[];
	};
	type Status = { id: string; source: Source; status: string; error: string | null; result: Record<string, number | Count> | null; report?: Report };

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/migrate`);
	let overview = $state<Overview | null>(null);
	let move = $state<Status | null>(null);
	let form = $state({ source: 'zoho' as Source, cutover: today(), zoho_dc: 'com', sandbox: false });
	let accounts = $state<Record<string, string>>({});
	let taxes = $state<Record<string, string>>({});
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);
	let archive = $state<Record<string, unknown>[] | null>(null);
	let query = $state('');
	let timer: ReturnType<typeof setTimeout> | undefined;

	const report = $derived(move?.report ?? null);
	const COUNTS = ['accounts_new', 'journal_lines', 'customers_new', 'items_new', 'invoices', 'credit_notes', 'bills', 'vendor_credits', 'archived', 'after_cutover', 'already_imported'];

	onMount(() => {
		load();
		return () => clearTimeout(timer);
	});

	async function load() {
		try {
			overview = await get<Overview>(base);
			if (overview.current) await refresh(overview.current.id);
		} catch (e) {
			toastError(e);
		}
	}

	async function refresh(id: string) {
		move = await get<Status>(`${base}/${id}`);
		if (move.report) adopt(move.report);
		clearTimeout(timer);
		if (move.status === 'fetching') timer = setTimeout(() => refresh(id), 2000);
	}

	function adopt(r: Report) {
		accounts = Object.fromEntries(r.accounts.map((a) => [a.id, a.target]));
		taxes = Object.fromEntries(r.taxes.map((x) => [x.label, x.target]));
	}

	async function start() {
		busy = true;
		errs = {};
		try {
			const started = await post<{ id: string; authorize_url: string | null }>(base, form);
			if (started.authorize_url) {
				// The provider sends the browser back to /migrate/callback, which finishes here.
				sessionStorage.setItem('migrate_return', JSON.stringify({ cid, id: started.id }));
				location.assign(started.authorize_url);
				return;
			}
			move = { id: started.id, source: form.source, status: 'upload', error: null, result: null };
		} catch (e) {
			errs = fieldErrors(e);
			if (!Object.keys(errs).length) toastError(e);
		} finally {
			busy = false;
		}
	}

	async function upload(input: HTMLInputElement) {
		const file = input.files?.[0];
		input.value = '';
		if (!file || !move) return;
		busy = true;
		try {
			move = await post<Status>(`${base}/${move.id}/tally`, { xml: await readText(file) });
			if (move.report) adopt(move.report);
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function check() {
		if (!move) return;
		busy = true;
		try {
			const r = await post<{ report: Report }>(`${base}/${move.id}/import`, { dry_run: true, accounts, taxes });
			move = { ...move, report: r.report };
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function run() {
		if (!move || !(await ask({ title: t('mig.confirm_title'), body: t('mig.confirm_body'), confirm: t('mig.import') }))) return;
		busy = true;
		try {
			await post(`${base}/${move.id}/import`, { accounts, taxes });
			toast(t('mig.done'));
			archive = null;
			await load(); // the archive count changed too
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function reset() {
		if (move) await del(`${base}/${move.id}`).catch(() => {});
		move = null;
	}

	const last = latest();
	async function search() {
		try {
			archive = await last(get<Record<string, unknown>[]>(`/api/companies/${cid}/archive?q=${encodeURIComponent(query)}`));
		} catch (e) {
			toastError(e);
		}
	}

	const countText = (k: string, v: number | Count | undefined) =>
		v === undefined ? '' : typeof v === 'number' ? String(v) : `${v.count} · ${money(v.amount)}`;
	const problem = ({ code, name = '', customer = '', count = 0, days = 0, numbers = [] }: Report['problems'][number]) => (code === 'customer_by_trn' ? t('ob.matched', { contact: name, customer }) : code.startsWith('trial_balance_unavailable') || ['tally_no_billwise', 'receivables_mismatch', 'payables_mismatch', 'rounding_difference', 'number_taken', 'document_without_vat', 'document_by_total', 'bill_due_by_terms'].includes(code) ? tc('mig.problem', code, { n: count, days, numbers: numbers.join(', ') + (count > numbers.length ? '…' : '') }) : t('mig.problem.other', { code }));
</script>

<section class="card stack" id="migrate">
	<h2>{t('mig.title')}</h2>
	<p class="small muted">{t('mig.intro')}</p>

	{#if !overview}
		<div class="skeleton" style="height: 120px"></div>
	{:else if !move || move.status === 'done' || move.status === 'failed'}
		{#if move?.status === 'done' && move.result}
			<div class="alert ok" role="status"><Icon name="check" size={18} />{t('mig.done')}</div>
		{:else if move?.status === 'failed'}
			<div class="alert danger" role="alert">{move.error === 'access_denied' ? t('mig.access_denied') : t('mig.failed', { error: move.error ?? '' })}</div>
		{/if}
		<p class="small">{t('mig.how')}</p>
		<fieldset class="stack tight">
			<legend class="label">{t('mig.source')}</legend>
			<div class="sources">
				{#each ['zoho', 'qbo', 'xero', 'tally'] as const as s (s)}
					{@const ready = overview.sources[s]}
					<label class="check source" class:off={!ready}>
						<input type="radio" name="mig-source" value={s} bind:group={form.source} disabled={!ready} />
						<span class="stack tight"><span>{tc('mig.src', s)}</span>{#if !ready}<span class="small muted">{t('mig.not_configured')}</span>{/if}</span>
					</label>
				{/each}
			</div>
			{#if Object.values(overview.sources).some((x) => !x)}<p class="small muted">{t('mig.not_configured_hint')}</p>{/if}
			{#if errs.source}<span class="err" role="alert">{tc('v', errs.source)}</span>{/if}
		</fieldset>
		<div class="grid c2">
			<Field id="mig-cutover" label={t('mig.cutover')} type="date" bind:value={form.cutover} hint={t('mig.cutover_hint')} error={errs.cutover} />
			{#if form.source === 'zoho'}
				<Field id="mig-dc" label={t('mig.zoho_dc')} bind:value={form.zoho_dc} options={overview.zoho_dcs.map((d) => ({ value: d, label: `zoho.${d}` }))} />
			{:else if form.source === 'qbo'}
				<label class="check"><input type="checkbox" bind:checked={form.sandbox} /><span>{t('mig.sandbox')}</span></label>
			{/if}
		</div>
		<div class="row end">
			<button class="btn primary" onclick={start} disabled={busy}>
				<Icon name={form.source === 'tally' ? 'upload' : 'globe'} size={18} />{form.source === 'tally' ? t('mig.upload') : t('mig.connect')}
			</button>
		</div>
	{:else if move.status === 'upload'}
		<p class="small muted">{t('mig.upload_hint')}</p>
		<label class="btn primary file">
			<Icon name="upload" size={18} />{t('mig.upload')}
			<input type="file" accept=".xml,text/xml,application/xml" onchange={(e) => upload(e.currentTarget)} disabled={busy} />
		</label>
		<button class="btn ghost sm" onclick={reset}>{t('mig.start_over')}</button>
	{:else if move.status === 'fetching' || move.status === 'connecting'}
		<div class="alert" role="status"><span class="spinner" aria-hidden="true"></span>{t('mig.fetching', { source: tc('mig.src', move.source) })}</div>
		<button class="btn ghost sm" onclick={reset}>{t('mig.start_over')}</button>
	{:else if report}
		<h3>{t('mig.report')}</h3>
		<p class="small muted">{t('mig.organisation', { name: report.organisation })}</p>
		<dl class="counts">
			{#each COUNTS as k (k)}
				<div><dt>{tc('mig.count', k)}</dt><dd>{countText(k, report.counts[k])}</dd></div>
			{/each}
		</dl>
		<h3>{t('mig.checks')}</h3>
		<ul class="small checks">
			<li>{t('mig.check.balance', { debits: money(report.checks.debits), credits: money(report.checks.credits) })}</li>
			<li>{t('mig.check.receivables', { tb: money(report.checks.receivables.trial_balance), docs: money(report.checks.receivables.documents) })}</li>
			<li>{t('mig.check.payables', { tb: money(report.checks.payables.trial_balance), docs: money(report.checks.payables.documents) })}</li>
		</ul>
		{#if report.problems.length}
			<div class="alert warn" role="status">
				<strong>{t('mig.problems')}</strong>
				<ul>{#each report.problems as p, i (i)}<li>{problem(p)}</li>{/each}</ul>
			</div>
		{/if}
		{#if report.blocking.length}
			<div class="alert danger" role="alert"><strong>{t('mig.blocking')}</strong><ul>{#each report.blocking as b, i (i)}<li dir="auto">{b}</li>{/each}</ul></div>
		{/if}

		{#if report.accounts.length}
			<h3>{t('mig.accounts')}</h3>
			<p class="small muted">{t('mig.accounts_hint')}</p>
			<div class="table-wrap">
				<table>
					<thead><tr><th>{t('mig.col.account', { source: tc('mig.src', move.source) })}</th><th class="num">{t('mig.col.balance')}</th><th>{t('mig.col.target')}</th></tr></thead>
					<tbody>
						{#each report.accounts as a (a.id)}
							<tr>
								<td dir="auto">{a.code ? `${a.code} · ` : ''}{a.name}</td>
								<td class="num">{money(a.balance)}</td>
								<td>
									<select aria-label={t('mig.col.target')} bind:value={accounts[a.id]}>
										<option value="new">{t('mig.new_account')}</option>
										{#each report.chart as c (c.code)}<option value={c.code}>{c.code} · {accountName(c)}</option>{/each}
									</select>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
		{#if report.taxes.length}
			<h3>{t('mig.taxes')}</h3>
			<p class="small muted">{t('mig.taxes_hint')}</p>
			<div class="taxes">
				{#each report.taxes as x (x.label)}
					<label class="row tax">
						<span dir="auto">{x.label || '—'}</span>
						<select bind:value={taxes[x.label]}>
							{#each ['S', 'Z', 'E', 'O'] as c (c)}<option value={c}>{tc('mig.cat', c)}</option>{/each}
						</select>
					</label>
				{/each}
			</div>
		{/if}
		<div class="row end">
			<button class="btn ghost" onclick={reset} disabled={busy}>{t('mig.start_over')}</button>
			<button class="btn" onclick={check} disabled={busy}><Icon name="refresh" size={18} />{t('mig.dry_run')}</button>
			<button class="btn primary" onclick={run} disabled={busy || report.blocking.length > 0}><Icon name="download" size={18} />{t('mig.import')}</button>
		</div>
	{/if}
</section>

{#if overview && (overview.archived > 0 || archive)}
	<section class="card stack">
		<h2>{t('mig.archive')}</h2>
		<p class="small muted">{t('mig.archive_hint')}</p>
		<form class="row" onsubmit={(e) => (e.preventDefault(), search())}>
			<Field id="mig-archive-q" label={t('mig.archive_search')} bind:value={query} />
			<button class="btn" type="submit"><Icon name="search" size={18} />{t('mig.archive_search')}</button>
		</form>
		{#if archive}
			{#if archive.length === 0}
				<p class="muted">{t('mig.archive_empty')}</p>
			{:else}
				<div class="table-wrap">
					<table>
						<tbody>
							{#each archive as d (d.id)}
								<tr>
									<td>{date(String(d.date))}</td>
									<td>{tc('mig.kind', String(d.kind))}</td>
									<td dir="auto">{d.number}</td>
									<td dir="auto">{d.contact}</td>
									<td class="num">{money(String(d.total), String(d.currency))}</td>
									<td class="small muted">{tc('mig.src', String(d.source))}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		{/if}
	</section>
{/if}

<style>
	.sources {
		display: grid;
		gap: 8px;
		grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
	}
	.source {
		padding: 10px 12px;
		border-radius: 12px;
		background: var(--surface-2, rgba(127, 127, 127, 0.08));
	}
	.source.off {
		opacity: 0.6;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.counts {
		display: grid;
		gap: 6px 16px;
		grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
		margin: 0;
	}
	.counts div {
		display: flex;
		justify-content: space-between;
		gap: 8px;
	}
	.counts dd {
		margin: 0;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
	}
	.checks {
		margin: 0;
		padding-inline-start: 18px;
	}
	.table-wrap {
		overflow-x: auto;
	}
	table {
		width: 100%;
		border-collapse: collapse;
	}
	td,
	th {
		padding: 6px 8px;
		text-align: start;
		border-bottom: 1px solid var(--line, rgba(127, 127, 127, 0.15));
	}
	.num {
		text-align: end;
		font-variant-numeric: tabular-nums;
	}
	select {
		min-width: 9rem; /* the code stays readable on phones; the table scrolls instead */
		max-width: 260px;
	}
	.taxes {
		display: grid;
		gap: 8px;
		grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
	}
	.tax {
		justify-content: space-between;
	}
	.file {
		position: relative;
		overflow: hidden;
		align-self: flex-start;
	}
	.file input {
		position: absolute;
		inset: 0;
		opacity: 0;
		cursor: pointer;
	}
	.spinner {
		display: inline-block;
		width: 14px;
		height: 14px;
		margin-inline-end: 8px;
		border: 2px solid currentColor;
		border-right-color: transparent;
		border-radius: 50%;
		animation: spin 0.8s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
</style>
