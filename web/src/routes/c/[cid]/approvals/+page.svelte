<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post, put } from '#lib/api.ts';
	import { errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import {
		decideUrl,
		recordHref,
		type ApprovalQueue,
		type ApprovalRequest,
		type ApprovalSettings,
		type QueuedExpense,
		type RequestQueue,
		type Rule
	} from '#lib/purchasing.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import History from '#lib/components/History.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import { overCredit } from '#lib/overcredit.ts';
	import { changedMeanwhile } from '#lib/changed.ts';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}`);
	let q = $state<ApprovalQueue | null>(null);
	let docs = $state<RequestQueue | null>(null);
	let error = $state('');
	let tab = $state<'expenses' | 'documents'>(page.url.searchParams.get('tab') === 'documents' ? 'documents' : 'expenses');
	let rules = $state<{ enabled: boolean; threshold_aed: string }>({ enabled: false, threshold_aed: '' });
	let ruleErrs = $state<Record<string, string>>({});
	let busy = $state('');

	const KINDS = ['invoices', 'credit_notes', 'purchase_orders', 'journals', 'direct_debits'] as const;
	type DocRules = Record<(typeof KINDS)[number], { enabled: boolean; threshold_aed: string }> & {
		bill_on: 'ordered' | 'received';
		qty: string;
		price: string;
	};
	let other = $state<DocRules | null>(null);

	function fill(s: ApprovalSettings) {
		const r = (x?: Rule) => ({ enabled: !!x?.enabled, threshold_aed: x?.threshold_aed ?? '' });
		other = {
			invoices: r(s.invoices),
			credit_notes: r(s.credit_notes),
			purchase_orders: r(s.purchase_orders),
			journals: r(s.journals),
			direct_debits: r(s.direct_debits),
			bill_on: s.matching?.bill_on ?? 'ordered',
			qty: s.matching?.quantity_tolerance_pct ?? '0',
			price: s.matching?.price_tolerance_pct ?? '0'
		};
	}

	async function load() {
		try {
			[q, docs] = await Promise.all([get<ApprovalQueue>(`${base}/expense-approvals`), get<RequestQueue>(`${base}/approvals`)]);
			q.settings = docs.settings;
			rules = { enabled: q.settings.enabled, threshold_aed: q.settings.threshold_aed ?? '' };
			fill(docs.settings);
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		cid;
		untrack(() => {
			q = null;
			load();
		});
	});

	async function saveRules(e: SubmitEvent) {
		e.preventDefault();
		ruleErrs = {};
		try {
			const s = await put<ApprovalSettings>(`${base}/expense-approvals/settings`, {
				updated_at: q?.settings.updated_at,
				enabled: rules.enabled,
				threshold_aed: rules.threshold_aed.trim() || null
			});
			if (q) q.settings = s;
			if (docs) docs.settings = s;
			toast(t('apr.saved'));
		} catch (err) {
			ruleErrs = fieldErrors(err);
			toastError(err);
		}
	}

	async function saveOther(e: SubmitEvent) {
		e.preventDefault();
		if (!other || !q) return;
		ruleErrs = {};
		const r = (x: { enabled: boolean; threshold_aed: string }) => ({ enabled: x.enabled, threshold_aed: x.threshold_aed.trim() || null });
		try {
			const s = await put<ApprovalSettings>(`${base}/approvals/settings`, {
				updated_at: q.settings.updated_at,
				enabled: q.settings.enabled,
				threshold_aed: q.settings.threshold_aed ?? null,
				invoices: r(other.invoices),
				credit_notes: r(other.credit_notes),
				purchase_orders: r(other.purchase_orders),
				journals: r(other.journals),
				direct_debits: r(other.direct_debits),
				matching: { bill_on: other.bill_on, quantity_tolerance_pct: other.qty.trim() || '0', price_tolerance_pct: other.price.trim() || '0' }
			});
			q.settings = s;
			if (docs) docs.settings = s;
			fill(s);
			toast(t('wf.saved'));
		} catch (err) {
			ruleErrs = fieldErrors(err);
			toastError(err);
		}
	}

	async function approve(x: QueuedExpense) {
		busy = x.id;
		try {
			await post(`${base}/expenses/${x.id}/approve`, { updated_at: x.updated_at });
			toast(t('apr.approved_toast'));
			await load();
		} catch (e) {
			if (await changedMeanwhile(e, load)) return;
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function approveDoc(r: ApprovalRequest) {
		busy = r.id;
		try {
			// Approving issues an invoice: past its customer's credit the approver may go ahead with a reason.
			const prompt = { title: t('rcv.override_title'), reason: t('rcv.override_reason'), confirm: t('wf.approve') };
			const done = await overCredit((reason) => post(decideUrl(cid, r, 'approve'), { updated_at: r.updated_at, credit_override_reason: reason }), isAdmin(), prompt);
			if (!done) return;
			toast(t('wf.approved_toast'));
			await load();
		} catch (e) {
			if (await changedMeanwhile(e, load)) return;
			toastError(e);
		} finally {
			busy = '';
		}
	}

	// Rejecting needs a reason, for an expense or a document alike.
	let rejecting = $state<{ url: string; label: string; amount: string; updated_at: string; doc: boolean } | null>(null);
	let rejectOpen = $state(false);
	let reason = $state('');
	let reasonErr = $state('');
	function startReject(x: QueuedExpense) {
		rejecting = { url: `${base}/expenses/${x.id}/reject`, label: x.supplier_name, amount: x.totals.total_aed, updated_at: x.updated_at, doc: false };
		reason = '';
		reasonErr = '';
		rejectOpen = true;
	}
	function startRejectDoc(r: ApprovalRequest) {
		rejecting = { url: decideUrl(cid, r, 'reject'), label: r.label, amount: r.amount_aed, updated_at: r.updated_at, doc: true };
		reason = '';
		reasonErr = '';
		rejectOpen = true;
	}
	async function reject(e: SubmitEvent) {
		e.preventDefault();
		if (!rejecting) return;
		busy = rejecting.url;
		try {
			await post(rejecting.url, { comment: reason, updated_at: rejecting.updated_at });
			rejectOpen = false;
			toast(t(rejecting.doc ? 'wf.rejected_toast' : 'apr.rejected_toast'));
			await load();
		} catch (err) {
			if (await changedMeanwhile(err, () => ((rejectOpen = false), load()))) return;
			reasonErr = fieldErrors(err).comment ?? '';
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const pendingDocs = $derived(docs?.requests.filter((r) => r.status === 'pending') ?? []);
	const rejectedDocs = $derived(docs?.requests.filter((r) => r.status === 'rejected') ?? []);
	const variance = (v: NonNullable<ApprovalRequest['variances']>[number]) =>
		t(`wf.var.${v.kind}` as 'wf.var.quantity', { expected: v.kind === 'quantity' ? v.expected : money(v.expected), actual: v.kind === 'quantity' ? v.actual : money(v.actual) });
</script>

<svelte:head><title>{t('apr.title')} · {t('app.name')}</title></svelte:head>

{#snippet row(x: QueuedExpense, pending: boolean)}
	<li class="entry">
		<div class="grow stack tight">
			<div class="row between">
				<a class="strong" href="/c/{cid}/expenses?open={x.id}">{x.supplier_name}</a>
				<span class="num strong">{money(x.totals.total_aed)}</span>
			</div>
			<span class="small muted">{date(x.date)} · {x.description}{#if x.submitted_by_name}{' · '}{t('apr.by', { name: x.submitted_by_name })}{/if}</span>
			{#if !pending && x.decision?.comment}<span class="small">“{x.decision.comment}” — {x.decision.by_name}</span>{/if}
		</div>
		{#if pending}
			{#if x.can_decide}
				<div class="row decide">
					<button class="btn sm ghost danger" onclick={() => startReject(x)} disabled={busy === x.id}>{t('apr.reject')}</button>
					<button class="btn sm primary" onclick={() => approve(x)} disabled={busy === x.id}><Icon name="check" size={16} />{t('apr.approve')}</button>
				</div>
			{:else if isAdmin()}
				<span class="small muted own">{t('apr.own')}</span>
			{/if}
		{:else}
			<a class="btn sm" href="/c/{cid}/expenses?open={x.id}">{t('apr.open')}</a>
		{/if}
	</li>
{/snippet}

{#snippet docRow(r: ApprovalRequest)}
	<li class="entry">
		<div class="grow stack tight">
			<div class="row between">
				<span class="row tight-row">
					<span class="badge {r.kind === 'bill' ? 'warn' : 'info'}">{tc('wf.kind', r.kind)}</span>
					<a class="strong" href={recordHref(cid, r)}>{r.label}</a>
				</span>
				<span class="num strong">{money(r.amount_aed)}</span>
			</div>
			<span class="small muted">{date(r.created_at)}{#if r.submitted_by_name}{' · '}{t('apr.by', { name: r.submitted_by_name })}{/if}</span>
			{#if r.kind === 'bill' && !r.variances?.length}<span class="small" dir="auto">{t('wf.revised')}</span>{/if}
			{#each r.variances ?? [] as v, i (i)}<span class="small warn-text">{variance(v)}</span>{/each}
			{#if r.credit_override_reason}<span class="small warn-text">{t('wf.credit_override', { reason: r.credit_override_reason })}</span>{/if}
			{#if r.status === 'rejected' && r.decision?.comment}<span class="small">“{r.decision.comment}” — {r.decision.by_name}</span>{/if}
		</div>
		{#if r.can_decide && (r.status === 'pending' || r.kind === 'bill')}
			<div class="row decide">
				{#if r.status === 'pending'}
					<button class="btn sm ghost danger" onclick={() => startRejectDoc(r)} disabled={busy === r.id}>{r.kind === 'bill' ? t('wf.keep_held') : t('wf.reject')}</button>
				{/if}
				<button class="btn sm primary" onclick={() => approveDoc(r)} disabled={busy === r.id}><Icon name="check" size={16} />{r.kind === 'bill' ? t('wf.release') : t('wf.approve')}</button>
			</div>
		{:else if r.status === 'pending' && isAdmin()}
			<span class="small muted own">{t('wf.own')}</span>
		{:else}
			<a class="btn sm" href={recordHref(cid, r)}>{t('apr.open')}</a>
		{/if}
	</li>
{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('apr.title')}</h1>
			<p class="muted small">{t('apr.intro')}</p>
		</div>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !q || !docs}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 120px"></div>{/each}</div>
	{:else}
		<div class="tabs" role="tablist">
			<button role="tab" aria-selected={tab === 'expenses'} onclick={() => (tab = 'expenses')}>
				{t('wf.expenses')}{#if q.pending.length}<span class="badge warn">{q.pending.length}</span>{/if}
			</button>
			<button role="tab" aria-selected={tab === 'documents'} onclick={() => (tab = 'documents')}>
				{t('wf.documents')}{#if pendingDocs.length}<span class="badge warn">{pendingDocs.length}</span>{/if}
			</button>
		</div>
		<div class="layout">
			{#if tab === 'expenses'}
				<div class="stack">
					<section class="card stack" aria-live="polite">
						<div class="card-title"><h2>{t('apr.pending')}</h2>{#if q.pending.length}<span class="badge warn">{q.pending.length}</span>{/if}</div>
						{#if !q.settings.enabled && !q.pending.length}<p class="small muted">{t('apr.off')}</p>{/if}
						{#if q.pending.length}
							<ul class="list plain">{#each q.pending as x (x.id)}{@render row(x, true)}{/each}</ul>
						{:else}
							<div class="empty slim"><Icon name="approve" size={28} /><p>{t('apr.empty')}</p></div>
						{/if}
					</section>
					{#if q.rejected.length}
						<section class="card stack">
							<h2>{t('apr.rejected')}</h2>
							<ul class="list plain">{#each q.rejected as x (x.id)}{@render row(x, false)}{/each}</ul>
						</section>
					{/if}
				</div>
				{#if isAdmin()}
					<div class="stack">
						<form class="card stack" onsubmit={saveRules} novalidate>
							<h2>{t('apr.settings')}</h2>
							<label class="check"><input type="checkbox" bind:checked={rules.enabled} /><span>{t('apr.enabled')}</span></label>
							<p class="small muted">{t('apr.enabled_hint')}</p>
							{#if rules.enabled}
								<Field id="apr-threshold" label={t('apr.threshold')} hint={t('apr.threshold_hint')} bind:value={rules.threshold_aed} error={ruleErrs.threshold_aed} inputmode="decimal" dir="ltr" optional />
							{/if}
							<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>
						</form>
						<History {cid} kind="purchasing_settings" id={cid} />
					</div>
				{/if}
			{:else}
				<div class="stack">
					<section class="card stack" aria-live="polite">
						<div class="card-title"><h2>{t('wf.docs')}</h2>{#if pendingDocs.length}<span class="badge warn">{pendingDocs.length}</span>{/if}</div>
						<p class="small muted">{t('wf.docs_hint')}</p>
						{#if pendingDocs.length}
							<ul class="list plain">{#each pendingDocs as r (r.id)}{@render docRow(r)}{/each}</ul>
						{:else}
							<div class="empty slim"><Icon name="approve" size={28} /><p>{t('wf.docs_empty')}</p></div>
						{/if}
					</section>
					{#if rejectedDocs.length}
						<section class="card stack">
							<h2>{t('wf.docs_rejected')}</h2>
							<ul class="list plain">{#each rejectedDocs as r (r.id)}{@render docRow(r)}{/each}</ul>
						</section>
					{/if}
				</div>
				{#if isAdmin() && other}
					<form class="card stack" onsubmit={saveOther} novalidate>
						<h2>{t('wf.rules')}</h2>
						<p class="small muted">{t('wf.rules_hint')}</p>
						{#each KINDS as k (k)}
							<div class="stack tight rule">
								<label class="check"><input type="checkbox" bind:checked={other[k].enabled} /><span>{t(`wf.rule.${k}` as 'wf.rule.invoices')}</span></label>
								{#if other[k].enabled}
									<Field id="wf-{k}" label={t('wf.threshold')} bind:value={other[k].threshold_aed} error={ruleErrs[`${k}.threshold_aed`]} inputmode="decimal" dir="ltr" optional />
								{/if}
							</div>
						{/each}
						<h3>{t('wf.matching')}</h3>
						<p class="small muted">{t('wf.matching_hint')}</p>
						<Field
							id="wf-bill-on"
							label={t('wf.bill_on')}
							bind:value={other.bill_on}
							options={[
								{ value: 'ordered', label: t('wf.bill_on.ordered') },
								{ value: 'received', label: t('wf.bill_on.received') }
							]}
						/>
						<div class="grid c2">
							<Field id="wf-qty" label={t('wf.qty_tol')} bind:value={other.qty} error={ruleErrs['matching.quantity_tolerance_pct']} inputmode="decimal" dir="ltr" />
							<Field id="wf-price" label={t('wf.price_tol')} bind:value={other.price} error={ruleErrs['matching.price_tolerance_pct']} inputmode="decimal" dir="ltr" />
						</div>
						<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>
					</form>
				{/if}
			{/if}
		</div>
	{/if}
</div>

<Modal bind:open={rejectOpen} title={rejecting?.doc ? t('wf.reject_title') : t('apr.reject_title')}>
	<form class="stack" onsubmit={reject} novalidate>
		{#if rejecting}<p class="small muted">{rejecting.label} · {money(rejecting.amount)}</p>{/if}
		<Field id="apr-reason" label={rejecting?.doc ? t('wf.reject_reason') : t('apr.reject_reason')} type="textarea" rows={3} bind:value={reason} error={reasonErr} />
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (rejectOpen = false)}>{t('common.cancel')}</button>
			<button class="btn danger" type="submit" disabled={!!busy}>{t('apr.reject')}</button>
		</div>
	</form>
</Modal>

<style>
	.tabs {
		margin-block-end: var(--s2);
	}
	.tabs .badge {
		margin-inline-start: 6px;
	}
	.layout {
		display: grid;
		gap: var(--s3);
		grid-template-columns: minmax(0, 1fr);
		align-items: start;
	}
	@media (min-width: 1100px) {
		.layout {
			grid-template-columns: minmax(0, 1fr) 360px;
		}
	}
	.plain {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.entry {
		display: flex;
		align-items: center;
		gap: var(--s2);
		padding-block: var(--s1);
	}
	.entry + .entry {
		border-block-start: 1px solid var(--border);
	}
	.tight-row {
		gap: 8px;
		flex-wrap: wrap;
	}
	.warn-text {
		color: var(--warn);
	}
	.rule + .rule {
		padding-block-start: var(--s1);
		border-block-start: 1px solid var(--border);
	}
	.decide {
		flex: none;
		gap: 8px;
	}
	.own {
		max-width: 180px;
		text-align: end;
	}
	.slim {
		padding: var(--s2);
		color: var(--muted);
	}
	@media (max-width: 639px) {
		.entry {
			flex-direction: column;
			align-items: stretch;
		}
		.decide {
			justify-content: flex-end;
		}
		.own {
			max-width: none;
			text-align: start;
		}
	}
</style>
