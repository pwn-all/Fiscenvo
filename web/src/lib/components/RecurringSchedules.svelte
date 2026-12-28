<script lang="ts">
	// Recurring bills (Purchases) and recurring journals (Accounting): the schedules, their runs, and a form to set one
	// up step by step (docs/PURCHASING.md "Recurring bills", docs/LEDGER.md "Recurring journals").
	import { untrack } from 'svelte';
	import { del, get, post, put, seen } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { latest } from '#lib/latest.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { EXPENSE_CATEGORIES, EXPENSE_TREATMENTS, type ExpenseInput } from '#lib/types.ts';
	import { firstDate, resumeIsRight, scheduleBill, type Makes } from '#lib/schedules.ts';
	import { accountName, type Account } from '#lib/ledger.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';

	let { cid, kind }: { cid: string; kind: 'bill' | 'journal' } = $props();
	const url = $derived(kind === 'bill' ? `/api/companies/${cid}/recurring-bills` : `/api/companies/${cid}/ledger/recurring-journals`);

	type Line = { account: string; debit: string; credit: string; dims?: Record<string, string> };
	type Schedule = {
		id: string;
		updated_at?: string;
		name: string;
		frequency: string;
		interval: number;
		next_run: string | null;
		paused: boolean;
		runs: number;
		currency: string;
		total: string;
		book: boolean;
		reverse: boolean;
		supplier_name?: string | null;
		memo?: string | null;
		last_error?: string | null;
		start_date?: string;
		end_date?: string | null;
		max_runs?: number | null;
		bill?: Partial<ExpenseInput>;
		journal?: { memo: string; reference?: string | null; lines: Line[] };
		upcoming?: string[];
		history?: { run_date: string; document_id: string | null; number: string | null; status: string | null }[];
	};
	let list = $state<Schedule[] | null>(null);
	let error = $state('');
	let accounts = $state<Account[]>([]);

	const last = latest();
	async function load() {
		try {
			list = await last(get<Schedule[]>(url));
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		url;
		untrack(() => {
			list = null;
			load();
		});
	});

	// --- The form -------------------------------------------------------------------------------------------
	const blankLines = (): Line[] => [
		{ account: '', debit: '', credit: '' },
		{ account: '', debit: '', credit: '' }
	];
	const blank = () => ({
		name: '',
		frequency: 'monthly',
		interval: '1',
		start_date: today(),
		end_date: '',
		max_runs: '',
		supplier_name: '',
		supplier_trn: '',
		description: '',
		category: 'rent',
		currency: 'AED',
		net_amount: '',
		vat_amount: '',
		treatment: 'standard',
		book: false,
		memo: '',
		reverse: false,
		lines: blankLines()
	});
	let form = $state(blank());
	let editing = $state<Schedule | null>(null);
	let open = $state(false);
	let errs = $state<Record<string, string>>({});
	let busy = $state('');

	const accountOptions = $derived([{ value: '', label: t('lg.pick_account') }, ...accounts.filter((a) => !['1300', '2100'].includes(a.code)).map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))]);
	const frequencies = $derived(['weekly', 'monthly', 'quarterly', 'yearly'].map((f) => ({ value: f, label: tc('recf', f) })));
	const categories = $derived(EXPENSE_CATEGORIES.filter((c) => c !== 'supplier_advance').map((c) => ({ value: c, label: tc('cat', c) })));
	const treatments = $derived(EXPENSE_TREATMENTS.map((c) => ({ value: c, label: tc('treat', c) })));

	async function edit(s: Schedule | null) {
		errs = {};
		editing = s;
		if (kind === 'journal' && !accounts.length) accounts = await get<Account[]>(`/api/companies/${cid}/ledger/accounts`).catch(() => []);
		if (!s) {
			form = blank();
		} else {
			const b = s.bill ?? {};
			const j = s.journal;
			form = {
				...blank(),
				name: s.name,
				frequency: s.frequency,
				interval: String(s.interval),
				start_date: s.start_date ?? today(),
				end_date: s.end_date ?? '',
				max_runs: s.max_runs ? String(s.max_runs) : '',
				supplier_name: b.supplier_name ?? '',
				supplier_trn: b.supplier_trn ?? '',
				description: b.description ?? '',
				category: b.category ?? 'rent',
				currency: b.currency ?? 'AED',
				net_amount: b.net_amount ?? '',
				vat_amount: b.vat_amount ?? '',
				treatment: b.treatment ?? 'standard',
				book: s.book,
				memo: j?.memo ?? '',
				reverse: s.reverse,
				lines: j ? j.lines.map((l) => ({ ...l, debit: Number(l.debit) ? l.debit : '', credit: Number(l.credit) ? l.credit : '' })) : blankLines()
			};
		}
		open = true;
	}

	/** A bill of several lines, which this form does not show: their amounts, VAT and categories are theirs. */
	const several = $derived((editing?.bill?.lines?.length ?? 0) > 1);
	const makes = (s: { book: boolean; reverse: boolean }): Makes => (kind === 'bill' ? (s.book ? 'booked' : 'expected') : s.reverse ? 'reversed' : 'posted');
	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (busy) return;
		busy = 'save';
		errs = {};
		const f = form;
		const schedule = { frequency: f.frequency, interval: Number(f.interval) || 1, end_date: f.end_date || null, max_runs: f.max_runs ? Number(f.max_runs) : null };
		const start = await firstDate({ ...schedule, start_date: f.start_date }, makes(f), editing);
		if (!start) return void (busy = '');
		const body = {
			name: f.name.trim(),
			...schedule,
			start_date: start,
			...(kind === 'bill'
				? {
						book: f.book,
						bill: scheduleBill(editing?.bill, {
							supplier_name: f.supplier_name.trim(),
							supplier_trn: f.supplier_trn.trim() || undefined,
							description: f.description.trim(),
							category: f.category as ExpenseInput['category'],
							currency: f.currency.trim().toUpperCase() || 'AED',
							net_amount: f.net_amount.trim() || '0',
							vat_amount: f.vat_amount.trim() || '0',
							treatment: f.treatment as ExpenseInput['treatment']
						})
					}
				: {
						reverse: f.reverse,
						journal: { ...editing?.journal, memo: f.memo.trim(), lines: f.lines.map((l) => ({ ...l, debit: l.debit || '0', credit: l.credit || '0' })) }
					})
		};
		try {
			if (editing) await put(`${url}/${editing.id}`, { ...body, updated_at: editing.updated_at });
			else await post(url, body);
			open = false;
			toast(t('wf.rec.saved'));
			await load();
		} catch (err) {
			const id = editing?.id;
			if (id && (await changedMeanwhile(err, async () => edit(await get<Schedule>(`${url}/${id}`))))) return;
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// --- One schedule ---------------------------------------------------------------------------------------
	let shown = $state<Schedule | null>(null);
	let detailOpen = $state(false);
	async function show(s: Schedule) {
		try {
			shown = await get<Schedule>(`${url}/${s.id}`);
			detailOpen = true;
		} catch (e) {
			toastError(e);
		}
	}
	async function pause(paused: boolean) {
		if (!shown) return;
		const { id, updated_at } = shown;
		if (!paused && !(await resumeIsRight({ ...shown, start_date: shown.start_date ?? '' }, makes(shown)))) return;
		busy = 'pause';
		try {
			shown = await post<Schedule>(`${url}/${id}/pause`, { paused, updated_at });
			await load();
		} catch (e) {
			if (await changedMeanwhile(e, async () => (await load(), (shown = await get<Schedule>(`${url}/${id}`))))) return;
			toastError(e);
		} finally {
			busy = '';
		}
	}
	async function remove() {
		if (!shown) return;
		if (!(await ask({ title: t('rec.delete_title'), body: t('rec.delete_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${url}/${shown.id}${seen(shown)}`);
			detailOpen = false;
			toast(t('rec.deleted'));
			await load();
		} catch (e) {
			const id = shown.id;
			if (await changedMeanwhile(e, async () => (await load(), (shown = await get<Schedule>(`${url}/${id}`))))) return;
			toastError(e);
		}
	}

	const phase = (r: Schedule) => (r.last_error ? 'attention' : r.paused ? 'paused' : r.next_run ? 'active' : 'ended');
	const stateClass: Record<string, string> = { attention: 'danger', paused: 'warn', active: 'ok', ended: '' };
	const stateLabel = (s: string) => t(s === 'attention' ? 'rec.attention' : s === 'paused' ? 'rec.paused' : s === 'active' ? 'rec.active' : 'rec.ended');
	const repeats = (r: Schedule) => tc('recf', r.frequency) + (r.interval > 1 ? ` · ${t('rec.every_n', { n: r.interval })}` : '');
	const sum = (k: 'debit' | 'credit') => form.lines.reduce((s, l) => s + Math.round(Number(l[k] || 0) * 100), 0);
	const docHref = (h: { document_id: string | null }) =>
		!h.document_id ? null : kind === 'bill' ? `/c/${cid}/expenses?open=${h.document_id}` : `/c/${cid}/accounting?tab=journal`;
</script>

<div class="stack">
	<div class="row between">
		<p class="small muted grow">{kind === 'bill' ? t('wf.rec.bills_intro') : t('wf.rec.journals_intro')}</p>
		{#if canWrite()}
			<button class="btn primary" onclick={() => edit(null)}><Icon name="plus" size={18} />{kind === 'bill' ? t('wf.rec.new_bill') : t('wf.rec.new_journal')}</button>
		{/if}
	</div>
	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !list}
			<div class="stack" style="padding: 16px">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
		{:else if list.length}
			<ul class="list">
				{#each list as r (r.id)}
					<li>
						<button class="list-item" onclick={() => show(r)}>
							<div class="grow stack tight">
								<div class="row between">
									<span class="strong">{r.name}</span>
									<span class="num strong">{money(r.total, r.currency)}</span>
								</div>
								<div class="row between small muted">
									<span>{repeats(r)}{r.next_run ? ` · ${t('wf.rec.next', { date: date(r.next_run) })}` : ''} · {t('rec.runs', { n: r.runs })}</span>
									<span class="row">
										{#if kind === 'bill'}<span class="badge {r.book ? 'info' : ''}">{r.book ? t('wf.status.booked') : t('wf.status.expected')}</span>{/if}
										{#if kind === 'journal' && r.reverse}<span class="badge info">{t('lg.reversal')}</span>{/if}
										<span class="badge {stateClass[phase(r)]}">{stateLabel(phase(r))}</span>
									</span>
								</div>
							</div>
							<Icon name="chevron" size={18} />
						</button>
					</li>
				{/each}
			</ul>
		{:else}
			<div class="empty">
				<h3>{kind === 'bill' ? t('wf.rec.empty_bills') : t('wf.rec.empty_journals')}</h3>
				<p>{kind === 'bill' ? t('wf.rec.bills_intro') : t('wf.rec.journals_intro')}</p>
			</div>
		{/if}
	</section>
</div>

<Modal bind:open title={kind === 'bill' ? t('wf.rec.new_bill') : t('wf.rec.new_journal')} wide>
	<form class="stack" onsubmit={save} novalidate>
		<h3>{kind === 'bill' ? t('wf.rec.bill') : t('wf.rec.journal')}</h3>
		{#if kind === 'bill'}
			<div class="grid c2">
				<Field id="rs-supplier" label={t('wf.rec.supplier')} bind:value={form.supplier_name} error={errs['bill.supplier_name']} />
				<Field id="rs-trn" label={t('wf.rec.trn')} bind:value={form.supplier_trn} optional dir="ltr" error={errs['bill.supplier_trn']} />
			</div>
			<Field id="rs-desc" label={t('wf.rec.description')} bind:value={form.description} error={errs['bill.description']} />
			<div class="grid c2">
				<Field id="rs-cat" label={t('wf.rec.category')} bind:value={form.category} options={categories} disabled={several} hint={several ? t('wf.rec.several_lines', { n: editing?.bill?.lines?.length ?? 0 }) : undefined} error={errs['bill.category']} />
				<Field id="rs-treat" label={t('wf.rec.treatment')} bind:value={form.treatment} options={treatments} disabled={several} error={errs['bill.treatment']} />
			</div>
			<div class="grid c3">
				<Field id="rs-net" label={t('wf.rec.net')} bind:value={form.net_amount} disabled={several} inputmode="decimal" dir="ltr" error={errs['bill.net_amount']} />
				<Field id="rs-vat" label={t('wf.rec.vat')} bind:value={form.vat_amount} disabled={several} inputmode="decimal" dir="ltr" error={errs['bill.vat_amount']} />
				<Field id="rs-cur" label={t('wf.rec.currency')} bind:value={form.currency} disabled={several} dir="ltr" error={errs['bill.currency'] ?? errs['bill.exchange_rate']} />
			</div>
			<label class="check"><input type="checkbox" bind:checked={form.book} /><span>{t('wf.rec.book')}</span></label>
			<p class="small muted">{t('wf.rec.book_hint')}</p>
		{:else}
			<Field id="rs-memo" label={t('wf.rec.memo')} bind:value={form.memo} error={errs['journal.memo']} />
			<div class="stack tight">
				{#each form.lines as l, i (i)}
					<div class="jl">
						<Field id="rs-acc-{i}" label={t('lg.account')} bind:value={l.account} options={accountOptions} error={errs[`journal.lines.${i}.account`]} />
						<Field id="rs-dr-{i}" field={`journal.lines.${i}.debit`} label={t('lg.debit')} bind:value={l.debit} inputmode="decimal" dir="ltr" oninput={() => Number(l.debit) && (l.credit = '')} error={errs[`journal.lines.${i}.debit`]} />
						<Field id="rs-cr-{i}" label={t('lg.credit')} bind:value={l.credit} inputmode="decimal" dir="ltr" oninput={() => Number(l.credit) && (l.debit = '')} error={errs[`journal.lines.${i}.credit`]} />
						<button type="button" class="btn ghost icon" aria-label={t('lg.remove_line')} disabled={form.lines.length <= 2} onclick={() => form.lines.splice(i, 1)}><Icon name="trash" size={18} /></button>
					</div>
				{/each}
				<button type="button" class="btn sm" style="align-self: flex-start" onclick={() => form.lines.push({ account: '', debit: '', credit: '' })}><Icon name="plus" size={16} />{t('lg.add_line')}</button>
			</div>
			<p class="small {sum('debit') === sum('credit') && sum('debit') > 0 ? 'muted' : 'warn-text'}">
				{t('lg.debit')} {money((sum('debit') / 100).toFixed(2))} · {t('lg.credit')} {money((sum('credit') / 100).toFixed(2))} · {t('wf.rec.no_vat')}
			</p>
			{#if errs['journal.lines']}<p class="err" role="alert">{tc('v', errs['journal.lines'])}</p>{/if}
			<label class="check"><input type="checkbox" bind:checked={form.reverse} /><span>{t('wf.rec.reverse')}</span></label>
		{/if}
		<h3>{t('wf.rec.schedule')}</h3>
		<div class="grid c3">
			<Field id="rs-freq" label={t('wf.rec.frequency')} bind:value={form.frequency} options={frequencies} />
			<Field id="rs-int" label={t('wf.rec.interval')} bind:value={form.interval} inputmode="numeric" dir="ltr" error={errs.interval} />
			<Field id="rs-name" label={t('wf.rec.name')} bind:value={form.name} optional error={errs.name} />
		</div>
		<div class="grid c3">
			<Field id="rs-start" label={t('wf.rec.start')} type="date" bind:value={form.start_date} error={errs.start_date} />
			<Field id="rs-end" label={t('wf.rec.end')} type="date" bind:value={form.end_date} optional error={errs.end_date} />
			<Field id="rs-max" label={t('wf.rec.max_runs')} bind:value={form.max_runs} inputmode="numeric" dir="ltr" optional error={errs.max_runs} />
		</div>
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy === 'save'}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<Modal bind:open={detailOpen} title={shown?.name ?? ''} wide>
	{#if shown}
		<div class="stack">
			<div class="row between wrap">
				<span class="small muted">{money(shown.total, shown.currency)} · {repeats(shown)}</span>
				<span class="badge {stateClass[phase(shown)]}">{stateLabel(phase(shown))}</span>
			</div>
			{#if shown.last_error}<div class="alert danger" role="alert">{shown.last_error}</div>{/if}
			<div class="grid c2">
				<div class="stack tight">
					<h3>{t('wf.rec.upcoming')}</h3>
					{#if shown.upcoming?.length && !shown.paused}
						<ul class="dates">{#each shown.upcoming as d (d)}<li class="badge">{date(d)}</li>{/each}</ul>
					{:else}
						<p class="small muted">—</p>
					{/if}
				</div>
				<div class="stack tight">
					<h3>{t('wf.rec.history')}</h3>
					{#if shown.history?.length}
						<ul class="runs">
							{#each shown.history as h (h.run_date)}
								<li class="row between">
									{#if docHref(h)}<a href={docHref(h)}>{date(h.run_date)}</a>{:else}<span>{date(h.run_date)}</span>{/if}
									<span class="row">
										{#if h.number}<span class="small mono">{h.number}</span>{/if}
										{#if h.status}<span class="badge {h.status === 'booked' || h.status === 'posted' ? 'ok' : h.status === 'rejected' ? 'danger' : 'warn'}">{tc('wf.status', h.status)}</span>{/if}
									</span>
								</li>
							{/each}
						</ul>
					{:else}
						<p class="small muted">{t('wf.rec.no_runs')}</p>
					{/if}
				</div>
			</div>
			{#if canWrite()}
				<div class="row end wrap">
					<button class="btn danger ghost" onclick={remove}><Icon name="trash" size={18} />{t('rec.delete')}</button>
					<button class="btn" onclick={() => ((detailOpen = false), edit(shown))}><Icon name="edit" size={18} />{t('common.edit')}</button>
					{#if shown.paused}
						<button class="btn primary" onclick={() => pause(false)} disabled={!!busy}>{t('rec.resume')}</button>
					{:else if shown.next_run}
						<button class="btn" onclick={() => pause(true)} disabled={!!busy}>{t('rec.pause')}</button>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
</Modal>

<style>
	.list-item {
		width: 100%;
		text-align: start;
		background: none;
		border: 0;
		font: inherit;
		color: inherit;
		cursor: pointer;
	}
	.jl {
		display: grid;
		grid-template-columns: minmax(0, 2fr) minmax(0, 1fr) minmax(0, 1fr) auto;
		gap: var(--s1);
		align-items: end;
	}
	.dates,
	.runs {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
	}
	.runs {
		flex-direction: column;
	}
	.runs li + li {
		padding-block-start: 6px;
		border-block-start: 1px solid var(--border);
	}
	.wrap {
		flex-wrap: wrap;
		gap: 8px;
	}
	.warn-text {
		color: var(--warn);
	}
	@media (max-width: 639px) {
		.jl {
			grid-template-columns: 1fr 1fr auto;
		}
		.jl > :global(:first-child) {
			grid-column: 1 / -1;
		}
	}
</style>
