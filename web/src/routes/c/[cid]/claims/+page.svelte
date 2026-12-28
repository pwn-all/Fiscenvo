<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { ApiError, del, get, post, put, seen } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, fieldErrors, isAdmin, isOwner, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, monthLabel } from '#lib/format.ts';
	import type { AiSettings } from '#lib/types.ts';
	import type { Run, RunSummary } from '#lib/payroll.ts';
	import { CLAIM_TONE, type Claim, type ClaimReceipt } from '#lib/claims.ts';
	import Field from '#lib/components/Field.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import ReceiptForm from '#lib/components/ReceiptForm.svelte';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/claims`);
	let list = $state<Claim[] | null>(null);
	let error = $state('');
	let aiEnabled = $state(false);

	async function load() {
		error = '';
		try {
			list = await get<Claim[]>(base);
			const want = page.url.searchParams.get('open'); // links in emails and the bank panel
			const hit = want && list.find((c) => c.id === want);
			if (hit) show(hit);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(() => {
			list = null;
			load();
			get<AiSettings>(`/api/companies/${cid}/ai`).then((s) => (aiEnabled = s.ai_enabled && s.provider !== 'none'), () => {});
		});
	});

	const toDecide = $derived((list ?? []).filter((c) => c.can_decide));
	const mine = $derived((list ?? []).filter((c) => c.mine));
	const others = $derived((list ?? []).filter((c) => !c.mine && !c.can_decide));

	// --- One claim: receipts, decisions, reimbursement (one modal, one view at a time) -------------
	let current = $state<Claim | null>(null);
	let open = $state(false);
	let view = $state<'claim' | 'receipt' | 'reject'>('claim');
	let receipt = $state<ClaimReceipt | null>(null);
	let formKey = $state(0);
	let title = $state('');
	let busy = $state(false);
	let reason = $state('');
	let reasonErr = $state('');
	const editable = $derived(!!current && current.mine && (current.status === 'draft' || current.status === 'rejected'));

	function show(c: Claim) {
		current = c;
		title = c.title;
		view = 'claim';
		open = true;
		runs = null;
		if (isAdmin() && c.status === 'approved') loadRuns();
	}
	function replace(c: Claim) {
		const all = list ?? [];
		const i = all.findIndex((x) => x.id === c.id);
		list = i >= 0 ? all.with(i, c) : [c, ...all];
		current = c;
		if (isAdmin() && c.status === 'approved' && !runs) loadRuns(); // approved just now: how it can be paid
	}
	async function run(fn: () => Promise<Claim | void>, message?: string) {
		busy = true;
		try {
			const c = await fn();
			if (c) replace(c);
			if (message) toast(message);
			return true;
		} catch (e) {
			toastError(e);
			return false;
		} finally {
			busy = false;
		}
	}

	const newClaim = () =>
		run(async () => {
			const c = await post<Claim>(base, {});
			show(c);
			return c;
		});
	const saveTitle = () => current && title !== current.title && run(() => put<Claim>(`${base}/${current!.id}`, { title }), t('ecl.saved_toast'));
	const submit = () => current && run(() => post<Claim>(`${base}/${current!.id}/submit`), t('ecl.submitted_toast'));
	function approve() {
		const claim = current;
		if (!claim) return;
		const path = `${base}/${claim.id}/approve`;
		return run(async () => {
			let approved: Claim;
			try {
				approved = await post<Claim>(path, { updated_at: claim.updated_at });
			} catch (e) {
				if (!(e instanceof ApiError && e.error === 'duplicate' && Array.isArray(e.data.duplicates))) throw e;
				const allow_duplicates: string[] = [];
				for (const id of e.data.duplicates) {
					const r = claim.receipts.find((r) => r.id === id);
					if (!r) throw e;
					const body = `${r.supplier_name} · ${r.document_number} · ${money(r.amount, r.currency)}. ${t('ecl.duplicate_receipt')}`;
					if (!(await ask({ title: t('exp.duplicate_title'), body, confirm: t('exp.duplicate_confirm') }))) return;
					allow_duplicates.push(r.id);
				}
				approved = await post<Claim>(path, { updated_at: claim.updated_at, allow_duplicates });
			}
			toast(t('ecl.approved_toast'));
			return approved;
		});
	}

	async function remove() {
		const version = seen(current);
		if (!current || !(await ask({ title: t('ecl.delete_title'), body: t('ecl.delete_body'), confirm: t('common.delete'), danger: true }))) return;
		const id = current.id;
		if (await run(() => del(`${base}/${id}${version}`), t('ecl.deleted'))) {
			list = (list ?? []).filter((c) => c.id !== id);
			open = false;
		}
	}
	async function reject(e: SubmitEvent) {
		e.preventDefault();
		if (!current) return;
		busy = true;
		try {
			replace(await post<Claim>(`${base}/${current.id}/reject`, { updated_at: current.updated_at, comment: reason }));
			toast(t('ecl.rejected_toast'));
			view = 'claim';
		} catch (err) {
			reasonErr = fieldErrors(err).comment ?? '';
			if (!reasonErr) toastError(err);
		} finally {
			busy = false;
		}
	}

	/** An approval given by mistake: the purchases leave the books and the claim is its owner's again. */
	async function reopen() {
		if (!current) return;
		const claim = current;
		const comment = await ask({
			title: t('ecl.reopen'),
			body: t('ecl.reopen_body', { name: claim.claimant_name ?? '' }),
			confirm: t('ecl.reopen'),
			danger: true,
			reason: t('ecl.reject_reason')
		});
		if (typeof comment !== 'string') return;
		busy = true;
		try {
			replace(await post<Claim>(`${base}/${claim.id}/reopen`, { updated_at: claim.updated_at, comment }));
			toast(t('ecl.reopened_toast'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	function editReceipt(r: ClaimReceipt | null) {
		receipt = r;
		formKey++;
		view = 'receipt';
	}
	async function removeReceipt() {
		if (!current || !receipt) return;
		const path = `${base}/${current.id}/receipts/${receipt.id}`;
		if (await run(() => del<Claim>(path))) view = 'claim';
	}

	// --- Reimbursement with a draft payroll run (admins) -------------------------------------------
	let runs = $state<RunSummary[] | null>(null);
	let runId = $state('');
	let runDetail = $state<Run | null>(null);
	let employeeId = $state('');
	let payErr = $state<Record<string, string>>({});
	async function loadRuns() {
		try {
			runs = (await get<RunSummary[]>(`/api/companies/${cid}/payroll/runs`)).filter((r) => r.status === 'draft');
			runId = current?.payroll_run_id ?? runs.at(-1)?.id ?? '';
			await loadRun();
		} catch {
			runs = [];
		}
	}
	async function loadRun() {
		runDetail = runId ? await get<Run>(`/api/companies/${cid}/payroll/runs/${runId}`) : null;
		const byName = runDetail?.lines.find((l) => l.name.trim().toLowerCase() === current?.claimant_name?.trim().toLowerCase());
		employeeId = current?.employee_id ?? byName?.employee_id ?? '';
	}
	async function setRun(payWith: boolean) {
		if (!current) return;
		payErr = {};
		busy = true;
		try {
			replace(await put<Claim>(`${base}/${current.id}/payroll`, payWith ? { run_id: runId, employee_id: employeeId || null } : { run_id: null }));
			toast(t('ecl.saved_toast'));
		} catch (e) {
			payErr = fieldErrors(e);
			if (!Object.keys(payErr).length) toastError(e);
		} finally {
			busy = false;
		}
	}
	const runOptions = $derived((runs ?? []).map((r) => ({ value: r.id, label: `${monthLabel(r.month)} ${r.month.slice(0, 4)}`, hint: t('prl.employees_count', { n: r.employees }) })));
	const employeeOptions = $derived((runDetail?.lines ?? []).map((l) => ({ value: l.employee_id, label: l.name })));
	const runMonth = $derived.by(() => {
		const r = runs?.find((x) => x.id === current?.payroll_run_id);
		return r ? `${monthLabel(r.month)} ${r.month.slice(0, 4)}` : '';
	});
	const heading = (c: Claim) => c.title || t('ecl.untitled');
</script>

<svelte:head><title>{t('ecl.title')} · {t('app.name')}</title></svelte:head>

{#snippet row(c: Claim)}
	<li>
		<button type="button" class="entry" onclick={() => show(c)}>
			<span class="grow stack tight">
				<span class="row between">
					<span class="strong">{heading(c)}</span>
					<span class="num strong">{money(c.total_aed)}</span>
				</span>
				<span class="row between wrap meta">
					<span class="small muted"><span class="mono">{c.number}</span> · {t('ecl.receipts_n', { n: c.receipts.length })}{#if !c.mine && c.claimant_name}{' · '}{t('ecl.by', { name: c.claimant_name })}{/if}</span>
					<span class="badge {CLAIM_TONE[c.status]}">{tc('ecls', c.status)}</span>
				</span>
			</span>
		</button>
	</li>
{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('ecl.title')}</h1>
			<p class="muted small">{t('ecl.intro')}</p>
		</div>
		<button class="btn primary" onclick={newClaim} disabled={busy}><Icon name="plus" size={18} />{t('ecl.new')}</button>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !list}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 96px"></div>{/each}</div>
	{:else}
		<div class="stack">
			{#if isAdmin()}
				<section class="card stack" aria-live="polite">
					<div class="card-title"><h2>{t('ecl.to_approve')}</h2>{#if toDecide.length}<span class="badge warn">{toDecide.length}</span>{/if}</div>
					{#if toDecide.length}
						<ul class="list plain">{#each toDecide as c (c.id)}{@render row(c)}{/each}</ul>
					{:else}
						<p class="small muted">{t('ecl.queue_empty')}</p>
					{/if}
				</section>
			{/if}
			<section class="card stack">
				<h2>{t('ecl.mine')}</h2>
				{#if mine.length}
					<ul class="list plain">{#each mine as c (c.id)}{@render row(c)}{/each}</ul>
				{:else}
					<div class="empty slim">
						<Icon name="wallet" size={28} />
						<h3>{t('ecl.empty')}</h3>
						<p>{t('ecl.empty_sub')}</p>
					</div>
				{/if}
			</section>
			{#if others.length}
				<section class="card stack">
					<h2>{t('ecl.others')}</h2>
					<ul class="list plain">{#each others as c (c.id)}{@render row(c)}{/each}</ul>
				</section>
			{/if}
		</div>
	{/if}
</div>

<Modal bind:open title={current ? (view === 'receipt' ? t('ecl.receipt') : `${current.number} · ${heading(current)}`) : ''} wide>
	{#if current && view === 'receipt'}
		{#key formKey}
			<ReceiptForm
				{cid}
				claimId={current.id}
				{receipt}
				{aiEnabled}
				readOnly={!editable}
				onsaved={(c) => {
					replace(c);
					view = 'claim';
				}}
				oncancel={() => (view = 'claim')}
				ondelete={receipt ? removeReceipt : undefined}
			/>
		{/key}
	{:else if current && view === 'reject'}
		<form class="stack" onsubmit={reject} novalidate>
			<p class="small muted">{current.claimant_name} · {money(current.total_aed)}</p>
			<Field id="ecl-reason" label={t('ecl.reject_reason')} type="textarea" rows={3} bind:value={reason} error={reasonErr} />
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (view = 'claim')}>{t('common.cancel')}</button>
				<button class="btn danger" type="submit" disabled={busy}>{t('ecl.reject')}</button>
			</div>
		</form>
	{:else if current}
		{@const c = current}
		<div class="stack">
			<div class="row between wrap">
				<span class="badge {CLAIM_TONE[c.status]}">{tc('ecls', c.status)}</span>
				{#if !c.mine && c.claimant_name}<span class="small muted">{t('ecl.by', { name: c.claimant_name })}</span>{/if}
			</div>
			{#if c.status === 'submitted' && c.mine}<div class="alert warn">{t('ecl.pending_banner')}</div>{/if}
			{#if c.status === 'rejected'}<div class="alert danger">{t('ecl.rejected_banner', { name: c.decision?.by_name ?? '', comment: c.decision?.comment ?? '' })}</div>{/if}
			{#if c.status === 'approved'}<div class="alert info">{t('ecl.approved_banner', { name: c.decision?.by_name ?? '' })}</div>{/if}
			{#if c.reimbursement}
				<div class="alert ok">{t(c.reimbursement.via === 'bank' ? 'ecl.reimbursed_bank' : 'ecl.reimbursed_payroll', { date: date(c.reimbursement.date) })}</div>
			{/if}

			{#if editable}
				<div class="row title">
					<div class="grow"><Field id="ecl-title" label={t('ecl.name')} hint={t('ecl.name_hint')} bind:value={title} onblur={saveTitle} optional /></div>
				</div>
			{/if}

			<ul class="list plain receipts">
				{#each c.receipts as r (r.id)}
					<li>
						<button type="button" class="entry" onclick={() => editReceipt(r)}>
							<Icon name={r.has_file ? 'camera' : 'receipt'} size={18} />
							<span class="grow stack tight">
								<span class="row between">
									<span class="strong">{r.supplier_name}</span>
									<span class="num">{money(r.amount, r.currency)}</span>
								</span>
								<span class="row between wrap meta">
									<span class="small muted">{date(r.date)} · {tc('cat', r.category)}{#if r.notes}{' · '}{r.notes}{/if}</span>
									{#if r.treatment}<span class="badge">{t(`ecl.treatment.${r.treatment}`)}</span>{/if}
									{#if r.treatment || Number(r.vat_amount) > 0}
										<span class="badge {r.vat_recoverable ? 'ok' : ''}">{r.vat_recoverable ? t('ecl.vat_yes') : t('ecl.vat_no')}</span>
									{/if}
								</span>
							</span>
						</button>
					</li>
				{:else}
					<li class="small muted">{t('ecl.no_receipts')}</li>
				{/each}
			</ul>
			{#if editable}
				<div><button class="btn" onclick={() => editReceipt(null)}><Icon name="camera" size={18} />{t('ecl.add_receipt')}</button></div>
			{/if}

			<div class="row between total">
				<span class="strong">{t('ecl.total')}</span>
				<span class="num strong">{money(c.total_aed)}</span>
			</div>

			{#if c.status === 'approved' && isAdmin()}
				<section class="card soft stack tight">
					<h3>{t('ecl.pay_title')}</h3>
					{#if c.payroll_run_id}
						{#if runMonth}
							<p class="small">{t('ecl.in_run', { month: runMonth })}</p>
							<div><button class="btn sm" onclick={() => setRun(false)} disabled={busy}>{t('ecl.remove_from_run')}</button></div>
						{:else if runDetail?.id === c.payroll_run_id}
							<p class="small">{t('ecl.pay_bank')}</p>
						{/if}
					{:else}
						<p class="small">{t('ecl.pay_bank')}</p>
						<span class="label">{t('ecl.pay_payroll')}</span>
						<p class="small muted">{t('ecl.pay_payroll_hint')}</p>
						{#if runs === null}
							<div class="skeleton" style="height: 44px"></div>
						{:else if !runs.length}
							<p class="small muted">{t('ecl.no_draft_runs')} <a href="/c/{cid}/payroll">{t('nav.payroll')}</a></p>
						{:else}
							<div class="grid c2">
								<Picker id="ecl-run" label={t('ecl.run')} bind:value={runId} options={runOptions} onchange={loadRun} error={payErr.run_id} />
								<Picker id="ecl-emp" label={t('ecl.employee')} bind:value={employeeId} options={employeeOptions} error={payErr.employee_id} />
							</div>
							<div class="row end"><button class="btn" onclick={() => setRun(true)} disabled={busy || !runId || !employeeId}><Icon name="wallet" size={18} />{t('ecl.add_to_run')}</button></div>
						{/if}
					{/if}
				</section>
			{/if}

			<div class="row between wrap">
				{#if editable}
					<button class="btn ghost danger" onclick={remove} disabled={busy}><Icon name="trash" size={18} />{t('ecl.delete')}</button>
					<button class="btn primary" onclick={submit} disabled={busy || !c.receipts.length}><Icon name="send" size={18} />{t('ecl.submit')}</button>
				{:else if c.status === 'submitted' && c.can_decide}
					<button
						class="btn ghost danger"
						onclick={() => {
							reason = '';
							reasonErr = '';
							view = 'reject';
						}}
						disabled={busy}>{t('ecl.reject')}</button
					>
					<button class="btn primary" onclick={approve} disabled={busy}><Icon name="check" size={18} />{t('ecl.approve')}</button>
				{:else if c.status === 'approved' && isAdmin() && (!c.mine || isOwner())}
					<button class="btn ghost danger" onclick={reopen} disabled={busy}>{t('ecl.reopen')}</button>
				{:else if c.status === 'submitted' && c.mine && isAdmin()}
					<span class="small muted">{t('ecl.own')}</span>
				{/if}
			</div>
		</div>
	{/if}
</Modal>

<style>
	.plain {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.entry {
		display: flex;
		align-items: center;
		gap: var(--s2);
		width: 100%;
		padding: var(--s1) 0;
		background: none;
		border: 0;
		color: inherit;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	li + li {
		border-block-start: 1px solid var(--border);
	}
	.entry:hover .strong {
		color: var(--accent);
	}
	.meta {
		gap: 4px var(--s1);
	}
	.receipts {
		border-block: 1px solid var(--border);
	}
	.total {
		font-size: 1.05rem;
	}
	.soft {
		background: var(--accent-soft);
		border-color: transparent;
	}
	.slim {
		padding: var(--s2);
		color: var(--muted);
	}
</style>
