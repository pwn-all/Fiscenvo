<script lang="ts">
	// Manual journal entries (never deleted, only reversed) and the full list of postings.
	import { untrack } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { sumAmounts } from '#lib/calc.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { ACCEPT, readDataUrl, seesLink, uploadProblem } from '#lib/files.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money, today } from '#lib/format.ts';
	import { paginate } from '#lib/paging.ts';
	import { journalDraft } from '#lib/journal.ts';
	import { accountName, type Account, type Journal, type Posting } from '#lib/ledger.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Pager from '#lib/components/Pager.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import DimsPicker from '#lib/components/DimsPicker.svelte';
	import { dimensionsOf } from '#lib/dimensions.ts';

	let { cid, accounts, yearStart }: { cid: string; accounts: Account[]; yearStart: string } = $props();
	const base = $derived(`/api/companies/${cid}/ledger`);

	let view = $state<'manual' | 'all'>('manual');
	let journals = $state<Journal[] | null>(null);
	let postings = $state<Posting[] | null>(null);
	let error = $state({ manual: '', all: '' }); // each view shows its own
	let from = $state(untrack(() => yearStart));
	let to = $state(today());
	let page = $state(1);
	let size = $state(25);

	const names = $derived(new Map(accounts.map((a) => [a.code, accountName(a)])));
	const accountOptions = $derived([{ value: '', label: t('lg.pick_account') }, ...accounts.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))]);

	async function loadJournals() {
		try {
			journals = await get<Journal[]>(`${base}/journals`);
			error.manual = '';
		} catch (e) {
			error.manual = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(loadJournals);
	});
	let seq = 0; // the dates chosen last win, whichever answer comes last
	$effect(() => {
		if (view !== 'all') return;
		const q = `${base}/postings?from=${from}&to=${to}`;
		const n = ++seq;
		untrack(async () => {
			[error.all, postings] = ['', null];
			try {
				const got = await get<Posting[]>(q);
				if (n !== seq) return;
				[postings, page] = [got, 1];
			} catch (e) {
				if (n === seq) error.all = errorText(e);
			}
		});
	});
	const shown = $derived.by(() => {
		const list = postings ?? [];
		const { start, end } = paginate(list.length, page, size);
		return list.slice().reverse().slice(start, end);
	});

	// New entry ------------------------------------------------------------------------------
	let open = $state(false);
	let form = $state(journalDraft(today()));
	// Tracking dimensions in use (B115): each line may name values (an accrual in a branch).
	let withDims = $state(false);
	$effect(() => {
		dimensionsOf(cid).then((d) => (withDims = d.some((x) => !x.archived)));
	});
	// Supporting documents uploaded with a new entry and linked to it (docs/FILES.md "Links to records").
	let docsOf = $state<string | null>(null);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	const sum = (k: 'debit' | 'credit') => form.lines.reduce((s, l) => s + Math.round(Number(l[k] || 0) * 100), 0);
	const diff = $derived(sum('debit') - sum('credit'));
	const ok = $derived(diff === 0 && sum('debit') > 0 && form.lines.every((l) => l.account && (Number(l.debit) > 0) !== (Number(l.credit) > 0)));

	// Income or costs against retained earnings alone: a closing entry, which the books do not need (`ct_closing_entries`).
	const closes = $derived.by(() => {
		const of = (code: string) => accounts.find((a) => a.code === code);
		const result = (code: string) => ['income', 'expense'].includes(of(code)?.type ?? '');
		const earnings = (code: string) => of(code)?.subtype === 'retained_earnings' && code !== '3200';
		const codes = form.lines.map((l) => l.account).filter(Boolean);
		return codes.some(result) && codes.some(earnings) && codes.every((c) => result(c) || earnings(c));
	});

	function newEntry(j?: Journal, date = today()) {
		form = journalDraft(date, j);
		errors = {};
		open = true;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!(await dateIsRight(form.date))) return;
		busy = true;
		errors = {};
		const { attach } = form;
		try {
			const saved = await post<{ id: string; approval?: string | null }>(`${base}/journals`, {
				date: form.date,
				memo: form.memo,
				reference: form.reference || undefined,
				lines: form.lines.map((l) => ({ account: l.account, debit: l.debit || '0', credit: l.credit || '0', dims: l.dims }))
			});
			open = false;
			form.attach = [];
			toast(saved.approval === 'pending' ? t('wf.journal_submitted') : t('lg.journal_saved'));
			for (const f of attach) {
				const problem = uploadProblem(f.name, f.size);
				if (problem) toast(`${f.name}: ${tc('v', problem)}`, 'err');
				else await post(`/api/companies/${cid}/files`, { filename: f.name, file: await readDataUrl(f), links: [{ kind: 'journal', id: saved.id }] }).catch(toastError);
			}
			await loadJournals();
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	// `reenter`: then opens a corrected copy of it to save (docs/LEDGER.md "Corrections by adjusting entries").
	async function reverse(j: Journal, reenter = false) {
		// An accrual is reversed on the first day of the next period, not on the day it is typed.
		const date = { label: t('lg.reverse_date'), value: j.date > today() ? j.date : today(), min: j.date };
		const on = reenter
			? await ask({ title: t('lg.reenter_title'), body: t('lg.reenter_body', { memo: j.memo }), confirm: t('lg.reenter'), date })
			: await ask({ title: t('lg.reverse_title'), body: t('lg.reverse_body', { memo: j.memo }), confirm: t('lg.reverse'), date });
		if (typeof on !== 'string') return;
		try {
			const result = await post<{ approval?: string | null }>(`${base}/journals/${j.id}/reverse`, { date: on });
			const pending = result.approval === 'pending';
			toast(pending ? t('wf.journal_submitted') : t('lg.reversed_done'));
			await loadJournals();
			if (reenter && !pending) newEntry(j, on);
		} catch (e) {
			return toastError(e);
		}
	}
	const total = (j: Journal) => sumAmounts(j.lines.map((l) => l.debit));
</script>

<div class="stack">
	<div class="row between">
		<div class="tabs" role="tablist">
			<button role="tab" aria-selected={view === 'manual'} onclick={() => (view = 'manual')}>{t('lg.journal.manual')}</button>
			<button role="tab" aria-selected={view === 'all'} onclick={() => (view = 'all')}>{t('lg.journal.all')}</button>
		</div>
		<div class="row">
			<a class="btn ghost" href="/c/{cid}/recurring?kind=journal"><Icon name="repeat" size={18} />{t('wf.rec.title_journals')}</a>
			{#if canWrite()}<button class="btn primary" onclick={() => newEntry()}><Icon name="plus" size={18} />{t('lg.journal.new')}</button>{/if}
		</div>
	</div>
	{#if error[view]}<div class="alert danger" role="alert">{error[view]}</div>{/if}

	{#if view === 'manual'}
		<p class="small muted">{t('lg.journal.hint')}</p>
		{#if !journals}
			<div class="skeleton" style="height: 160px"></div>
		{:else if !journals.length}
			<div class="card empty"><h3>{t('lg.journal.empty')}</h3><p>{t('lg.journal.empty_sub')}</p></div>
		{:else}
			<ul class="card flush list">
				{#each journals as j (j.id)}
					<li class="entry">
						<div class="row between">
							<div class="stack tiny">
								<span class="strong">{j.memo}</span>
								<span class="small muted">{date(j.date)}{#if j.reference}{' · '}{j.reference}{/if}</span>
							</div>
							<div class="row">
								{#if j.reverses}<span class="badge info">{t('lg.reversal')}</span>{/if}
								{#if j.reversed}<span class="badge">{t('lg.reversed')}</span>{/if}
								{#if j.reversal_pending && j.posted !== false}
									<a class="badge warn" href="/c/{cid}/approvals?tab=documents">{t('lg.reversal')} · {t('wf.journal_pending')}</a>
								{/if}
								{#if j.posted === false}
									<a class="badge {j.approval?.status === 'rejected' ? 'danger' : 'warn'}" href="/c/{cid}/approvals?tab=documents">{j.approval?.status === 'rejected' ? t('wf.journal_rejected') : t('wf.journal_pending')}</a>
								{/if}
								<span class="strong num">{money(total(j))}</span>
								{#if canWrite() && !j.reversal_pending && !j.reverses && j.posted !== false}
									{#if j.reversed}
										<button class="btn sm ghost" onclick={() => newEntry(j)}>{t('common.copy')}</button>
									{:else}
										<button class="btn sm ghost" onclick={() => reverse(j)}>{t('lg.reverse')}</button>
										<button class="btn sm ghost" onclick={() => reverse(j, true)}>{t('lg.reenter')}</button>
									{/if}
								{/if}
								{#if seesLink('journal', level, isAdmin())}
									<button class="btn sm ghost icon" aria-label={t('fl.card')} aria-expanded={docsOf === j.id} onclick={() => (docsOf = docsOf === j.id ? null : j.id)}><Icon name="folder" size={16} /></button>
								{/if}
							</div>
						</div>
						<table class="lines">
							<tbody>
								{#each j.lines as l, i (i)}
									<tr><td><span class="code">{l.account}</span>{names.get(l.account) ?? l.account}</td><td class="num">{Number(l.debit) ? money(l.debit) : ''}</td><td class="num">{Number(l.credit) ? money(l.credit) : ''}</td></tr>
								{/each}
							</tbody>
						</table>
						{#if docsOf === j.id}<LinkedFiles {cid} kind="journal" id={j.id} />{/if}
					</li>
				{/each}
			</ul>
		{/if}
	{:else}
		<div class="filters">
			<Field id="pj-from" label={t('lg.from')} type="date" bind:value={from} />
			<Field id="pj-to" label={t('lg.to')} type="date" bind:value={to} />
		</div>
		{#if !postings}
			{#if !error.all}<div class="skeleton" style="height: 200px"></div>{/if}
		{:else}
			<ul class="card flush list">
				{#each shown as p, i (i)}
					<li class="entry">
						<div class="row between">
							<div class="stack tiny">
								<span><span class="badge">{tc('lg.src', p.source)}</span> <span class="strong">{p.reference}</span></span>
								<span class="small muted">{date(p.date)} · {p.memo}</span>
							</div>
						</div>
						<table class="lines">
							<tbody>
								{#each p.lines as l, k (k)}
									<tr><td><span class="code">{l.account}</span>{names.get(l.account) ?? l.account}</td><td class="num">{Number(l.debit) ? money(l.debit) : ''}</td><td class="num">{Number(l.credit) ? money(l.credit) : ''}</td></tr>
								{/each}
							</tbody>
						</table>
					</li>
				{:else}
					<li class="entry muted">{t('lg.no_postings')}</li>
				{/each}
			</ul>
			<Pager total={postings.length} bind:page bind:size storageKey="ledger_postings_size" />
		{/if}
	{/if}
</div>

<Modal bind:open title={t('lg.journal.new')} wide>
	<form class="stack" onsubmit={save} novalidate>
		<div class="grid c3">
			<Field id="je-date" label={t('lg.date')} type="date" bind:value={form.date} error={errors.date} />
			<Field id="je-ref" label={t('lg.reference')} bind:value={form.reference} optional error={errors.reference} />
			<Field id="je-memo" label={t('lg.memo')} bind:value={form.memo} error={errors.memo} />
		</div>
		<div class="stack tight">
			{#each form.lines as l, i (i)}
				<div class="jl">
					<Field id="je-acc-{i}" label={t('lg.account')} bind:value={l.account} options={accountOptions} error={errors[`lines.${i}.account`]} />
					<Field id="je-dr-{i}" field={`lines.${i}.debit`} label={t('lg.debit')} bind:value={l.debit} inputmode="decimal" dir="ltr" error={errors[`lines.${i}.debit`]} oninput={() => Number(l.debit) && (l.credit = '')} />
					<Field id="je-cr-{i}" label={t('lg.credit')} bind:value={l.credit} inputmode="decimal" dir="ltr" error={errors[`lines.${i}.credit`]} oninput={() => Number(l.credit) && (l.debit = '')} />
					<button type="button" class="btn ghost icon" aria-label={t('lg.remove_line')} disabled={form.lines.length <= 2} onclick={() => form.lines.splice(i, 1)}><Icon name="trash" size={18} /></button>
				</div>
				{#if withDims && (/^[4-9]/.test(l.account) || Object.keys(l.dims ?? {}).length)}
					<div class="jl-dims"><DimsPicker {cid} id="je-dims-{i}" bind:value={l.dims} required={/^[4-9]/.test(l.account) ? 'journals' : undefined} error={errors[`lines.${i}.dims`]} /></div>
				{/if}
			{/each}
			<button type="button" class="btn sm" style="align-self: flex-start" onclick={() => form.lines.push({ account: '', debit: '', credit: '' })}><Icon name="plus" size={16} />{t('lg.add_line')}</button>
		</div>
		<div class="totals">
			<span>{t('lg.debit')} <strong>{money((sum('debit') / 100).toFixed(2))}</strong></span>
			<span>{t('lg.credit')} <strong>{money((sum('credit') / 100).toFixed(2))}</strong></span>
			<span class="badge {diff === 0 ? 'ok' : 'warn'}">{diff === 0 ? t('lg.bs.balanced') : t('lg.difference', { amount: money((Math.abs(diff) / 100).toFixed(2)) })}</span>
		</div>
		{#if closes}<div class="alert warn" role="status">{t('lg.journal.closing')}</div>{/if}
		{#if errors.lines}<p class="err" role="alert">{t(`err.${errors.lines}` as never)}</p>{/if}
		{#if seesLink('journal', level, isAdmin()) && canWrite('files')}
			<label class="btn sm attach"><Icon name="upload" size={16} />{form.attach.length ? t('tr.attached_n', { n: form.attach.length }) : t('fl.attach')}<input class="sr-only" type="file" multiple accept={ACCEPT} onchange={(e) => (form.attach = [...((e.currentTarget as HTMLInputElement).files ?? [])])} /></label>
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button class="btn primary" disabled={!ok || busy}>{busy ? t('common.loading') : t('lg.post')}</button>
		</div>
	</form>
</Modal>

<style>
	.attach {
		align-self: flex-start;
	}
	.filters {
		display: grid;
		gap: var(--s2);
		grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
		max-width: 520px;
	}
	.entry {
		padding: 14px var(--s3);
	}
	.stack.tiny {
		gap: 2px;
	}
	.lines {
		width: 100%;
		margin-block-start: 8px;
		border-collapse: collapse;
		font-size: 0.88rem;
	}
	.lines td {
		padding: 3px 0;
		color: var(--muted);
	}
	.lines .num {
		width: 9rem;
		text-align: end;
	}
	.code {
		display: inline-block;
		min-width: 3.4em;
		font-variant-numeric: tabular-nums;
	}
	.jl {
		display: grid;
		grid-template-columns: minmax(0, 2fr) minmax(0, 1fr) minmax(0, 1fr) auto;
		gap: var(--s1);
		align-items: end;
	}
	.jl-dims {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
		gap: var(--s1);
		padding-inline-start: var(--s2);
		border-inline-start: 2px solid var(--border);
		margin-block-end: var(--s1);
	}
	.totals {
		display: flex;
		flex-wrap: wrap;
		gap: var(--s2);
		align-items: center;
		justify-content: flex-end;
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
