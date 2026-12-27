<script lang="ts">
	// Collecting an issued invoice by direct debit (docs/DIRECT-DEBITS.md): asking for it in one payment or in
	// instalments under the customer's active mandate (accountants up; the approval rule may hold it), sending what is
	// due after a confirmation that names the connection a sandbox or live (owners and admins), and the bank's answers.
	import { untrack } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { askedFrom, atBank, debitCounts, dueOn, dueTotal, plan, type DdCollection, type DdOverview, type Mandate } from '#lib/directdebits.ts';
	import { uaeToday } from '#lib/dates.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';

	let {
		cid,
		invoice,
		onchange
	}: { cid: string; invoice: { id: string; customer_id?: string | null; currency: string; totals: { due: string }; due_later?: Record<string, string>; customer?: { name?: string } | null }; onchange?: () => void } = $props();
	const base = $derived(`/api/companies/${cid}/direct-debits`);
	let o = $state<DdOverview | null>(null);
	let list = $state<DdCollection[]>([]);
	let mandates = $state<Mandate[]>([]);
	let busy = $state('');

	async function load() {
		try {
			const customer = invoice.customer_id;
			[o, list, mandates] = await Promise.all([
				get<DdOverview>(base),
				get<DdCollection[]>(`${base}/collections?invoice_id=${invoice.id}`),
				customer ? get<Mandate[]>(`${base}/mandates?customer_id=${customer}`) : Promise.resolve([])
			]);
		} catch (e) {
			toastError(e);
		}
	}
	$effect(() => {
		invoice.id;
		invoice.totals.due;
		untrack(load);
	});

	const ready = $derived(!!o?.settings.enabled && !!o.route);
	// The collection account collects in its own currency only (`409 other_currency`).
	const sameCurrency = $derived(o?.route?.currency === invoice.currency);
	// Only those the collection account's bank can collect under now (its provider and sandbox or live).
	const active = $derived(sameCurrency ? mandates.filter((m) => m.status === 'active' && m.currency === invoice.currency && m.collectable) : []);
	const open = $derived(list.some((c) => c.status === 'pending_approval' || c.status === 'approved'));
	const owedFrom = $derived(askedFrom(invoice, uaeToday()));
	const owed = $derived(!!owedFrom);

	// --- Asking to collect -----------------------------------------------------------------------------------------
	let asking = $state(false);
	let mandateId = $state('');
	let today = $state(uaeToday());
	let first = $state('');
	let errs = $state<Record<string, string>>({});
	const mandate = $derived(active.find((m) => m.id === mandateId));
	const earliest = $derived([mandate?.start_date ?? '', owedFrom ?? '', today].reduce((a, b) => (a > b ? a : b)));
	const total = $derived(dueOn(invoice, first > earliest ? first : earliest));
	const counts = $derived(mandate ? debitCounts(total, mandate) : []);
	const several = $derived(counts.filter((n) => n > 1));
	let how = $state('once');
	let count = $state(1);
	const instalments = $derived(mandate && first >= earliest ? plan(total, how === 'once' ? 1 : count, first, mandate) : []);

	function resetPlan() {
		first = earliest;
		how = counts.includes(1) ? 'once' : 'plan';
		count = several[0];
		errs = {};
	}

	function startAsk() {
		today = uaeToday();
		mandateId = active[0]?.id ?? '';
		resetPlan();
		asking = true;
	}

	async function request() {
		busy = 'ask';
		try {
			await post(`${base}/collections`, { invoice_id: invoice.id, mandate_id: mandateId, instalments });
			asking = false;
			toast(t('ddb.requested_toast'));
			await load();
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// --- Sending, checking, cancelling ----------------------------------------------------------------------------
	let confirming = $state<DdCollection | null>(null);
	let confirmOpen = $state(false);
	const mandateOf = (c: DdCollection) => mandates.find((m) => m.id === c.mandate_id);
	// The connection of the collection's own account (the setting may have moved since): the one the bank call uses.
	const routeOf = (c: DdCollection) => o?.accounts.find((a) => a.id === c.account_id) ?? null;

	async function send() {
		const route = confirming && routeOf(confirming);
		if (!confirming || !route) return;
		const index = confirming.instalments.findIndex((i) => i.due);
		if (index < 0) return;
		busy = confirming.id;
		try {
			await post(`${base}/collections/${confirming.id}/send`, {
				live: !route.sandbox,
				instalment: index + 1,
				amount: confirming.instalments[index].amount
			});
			toast(t('ddb.sent_toast'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
			confirmOpen = false;
			await load();
			onchange?.();
		}
	}

	async function act(c: DdCollection, verb: 'status' | 'cancel') {
		if (verb === 'cancel' && !(await ask({ title: t('ddb.cancel'), body: t('ddb.cancel_body'), confirm: t('ddb.cancel'), danger: true }))) return;
		busy = c.id;
		try {
			await post(`${base}/collections/${c.id}/${verb}`);
			toast(t(verb === 'status' ? 'ddb.checked_toast' : 'ddb.cancelled_toast'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
			await load();
			onchange?.();
		}
	}

	const stBadge: Record<string, string> = { paid: 'ok', pending: 'info', unknown: 'warn', not_sent: 'warn', bounced: 'danger', rejected: 'danger', scheduled: '', cancelled: '' };
	const csBadge: Record<string, string> = { pending_approval: 'warn', approved: 'info', done: 'ok', rejected: 'danger', cancelled: '' };
</script>

{#if o && (list.length || (ready && owed))}
	<section class="card stack tight" aria-labelledby="dd-title">
		<div class="row between wrap">
			<h2 id="dd-title">{t('ddb.title')}</h2>
			{#if o.route}<span class="badge {o.route.sandbox ? 'warn' : 'ok'}">{o.route.sandbox ? t('ddb.sandbox') : t('ddb.live')}</span>{/if}
		</div>
		{#each list as c (c.id)}
			<div class="stack tight collection">
				<div class="row between wrap">
					<span class="badge {csBadge[c.status] ?? ''}">{tc('ddb.cs', c.status)}</span>
					<span class="num strong">{money(c.total, c.currency)}</span>
				</div>
				{#if c.status === 'pending_approval'}
					<p class="small muted">{t('ddb.waiting_approval')} <a href="/c/{cid}/approvals?tab=documents">{t('ddb.open_approvals')}</a></p>
				{:else if c.status === 'rejected' && c.approval?.decision}
					<p class="small">{t('ddb.rejected_by', { name: c.approval.decision.by_name })}{#if c.approval.decision.comment}: “{c.approval.decision.comment}”{/if}</p>
				{/if}
				<ul class="list plain">
					{#each c.instalments as i, n (n)}
						<li class="stack tight inst">
							<!-- The amount keeps its line; the status wraps under the date in a narrow column. -->
							<div class="line">
								<span class="row wrap tight-row">
									<span class="small">{date(i.date)}</span>
									<span class="badge {stBadge[i.status] ?? ''}">{tc('ddb.st', i.status)}</span>
								</span>
								<span class="num">{money(i.amount, c.currency)}</span>
							</div>
							{#if i.reason}<span class="small muted">{t('ddb.reason', { code: i.reason })}</span>{/if}
							{#if i.not_recorded === 'already_recorded'}<p class="small warn-text">{t('ddb.already_recorded')}</p>
							{:else if i.not_recorded}<p class="small err">{t('ddb.not_recorded', { code: i.not_recorded })}</p>{/if}
						</li>
					{/each}
				</ul>
				{#if c.instalments.some((i) => i.status === 'unknown' || i.status === 'not_sent')}<p class="alert warn small">{t('ddb.unknown_hint')}</p>{/if}
				{#if c.instalments.some((i) => i.status === 'bounced' || i.status === 'rejected')}<p class="small muted">{t('ddb.bounced_hint')}</p>{/if}
				<!-- Why an instalment due cannot go now: what sending it would answer (switched off, no route, expired mandate). -->
				{#if c.send_blocked}<p class="small muted">{c.send_blocked === 'direct_debits_off' ? t('ddb.off_send') : tc('err', c.send_blocked)}</p>{/if}
				{#if atBank(c)}<p class="small muted">{t('ddb.paused_note')}</p>{/if}
				{#if c.sent_by_name || c.checked_at}
					<p class="small muted">
						{#if c.sent_by_name}{t('ddb.sent_by', { name: c.sent_by_name })}{/if}{#if c.sent_by_name && c.checked_at}{' · '}{/if}{#if c.checked_at}{t('ddb.checked', { date: dateTime(c.checked_at) })}{/if}
					</p>
				{/if}
				<div class="row wrap">
					{#if c.can_send && routeOf(c)}
						<button class="btn sm primary" onclick={() => ((confirming = c), (confirmOpen = true))} disabled={!!busy}>{t('ddb.send_bank')}</button>
					{/if}
					{#if canWrite() && atBank(c)}<button class="btn sm" onclick={() => act(c, 'status')} disabled={!!busy}>{t('ddb.check')}</button>{/if}
					{#if canWrite() && c.can_cancel}<button class="btn sm ghost danger" onclick={() => act(c, 'cancel')} disabled={!!busy}>{t('ddb.cancel')}</button>{/if}
				</div>
			</div>
		{/each}
		{#if ready && owed && !open && canWrite()}
			{#if !sameCurrency}
				<p class="small muted">{t('ddb.account_currency', { account: o.route?.name ?? '', currency: o.route?.currency ?? '' })}</p>
			{:else if active.length}
				<p class="small muted">{t('ddb.collect_intro', { customer: invoice.customer?.name ?? active[0].payer.name })}</p>
				<div class="row"><button class="btn" onclick={startAsk}>{t('ddb.collect')}</button></div>
			{:else if mandates.some((m) => m.status === 'active' && m.currency === invoice.currency)}
				<p class="small muted">{t('ddb.other_bank')}</p>
			{:else}
				<p class="small muted">{t('ddb.no_mandate')}</p>
			{/if}
		{/if}
	</section>
{/if}

<Modal bind:open={asking} title={t('ddb.collect')}>
	<div class="stack">
		{#if active.length > 1}
			<Field id="dd-mandate" label={t('ddb.mandate')} bind:value={mandateId} oninput={resetPlan} error={errs.mandate_id} options={active.map((m) => ({ value: m.id, label: `${m.payer.name} · ${m.payer.iban}` }))} />
		{/if}
		{#if !counts.length}
			<div class="alert warn small" role="status">
				{#if mandate}
					<strong>{t(mandate.amount_type === 'fixed' ? 'ddb.fixed_amount' : 'ddb.max_amount')} · {money(mandate.max_amount, mandate.currency)}</strong>
					{#if mandate.min_amount}<br />{t('ddb.min_amount')} · {money(mandate.min_amount, mandate.currency)}{/if}
					<br />
				{/if}
				{t('ddb.no_split')}
			</div>
		{:else}
			<div class="tabs" role="tablist" aria-label={t('ddb.how')}>
				{#each ['once', 'plan'] as h (h)}
					<button type="button" role="tab" aria-selected={how === h} disabled={h === 'once' ? !counts.includes(1) : !several.length} onclick={() => (how = h)}>{tc('ddb.how', h)}</button>
				{/each}
			</div>
			<div class="grid2">
				{#if how === 'plan'}
					<Field id="dd-count" label={t('ddb.count')} bind:value={count} options={several.map((n) => ({ value: n, label: String(n) }))} />
				{/if}
				<Field id="dd-first" field="instalments.0.date" label={t('ddb.first_date')} type="date" bind:value={first} min={earliest} max={mandate?.expiry_date ?? undefined} error={errs['instalments.0.date']} />
			</div>
			{#if !instalments.length}
				<p class="alert warn small" role="status">{t('ddb.outside_dates')}</p>
			{/if}
		{/if}
		<ul class="list plain">
			{#each instalments as i, n (n)}
				<li class="row between inst">
					<span class="small">{date(i.date)}</span>
					<span class="num">{money(i.amount, invoice.currency)}</span>
				</li>
				{#if errs[`instalments.${n}.amount`] || errs[`instalments.${n}.date`]}
					<li class="small err" role="alert">{tc('v', errs[`instalments.${n}.amount`] ?? errs[`instalments.${n}.date`])}</li>
				{/if}
			{/each}
		</ul>
		{#if errs.instalments}<p class="small err" role="alert">{tc('v', errs.instalments)}</p>{/if}
		<div class="row end">
			<button class="btn ghost" type="button" onclick={() => (asking = false)}>{t('common.cancel')}</button>
			<button class="btn primary" type="button" onclick={request} disabled={!!busy || !instalments.length}>{t('ddb.request')}</button>
		</div>
	</div>
</Modal>

<Modal bind:open={confirmOpen} title={confirming ? t('ddb.confirm_title', { amount: money(dueTotal(confirming), confirming.currency) }) : ''}>
	{@const route = confirming && routeOf(confirming)}
	{#if confirming && route}
		{@const m = mandateOf(confirming)}
		<div class="stack">
			<p class="row wrap">
				<span class="badge {route.sandbox ? 'warn' : 'danger'}">{route.sandbox ? t('ddb.sandbox') : t('ddb.live')}</span>
				<span class="small">{route.sandbox ? t('ddb.sandbox_note') : t('ddb.live_note')}</span>
			</p>
			<p class="small">{t('ddb.confirm_body', { bank: route.provider_name, payer: m?.payer.name ?? '', mandate: m?.mandate_reference ?? '' })}</p>
			<div class="row end">
				<button class="btn ghost" type="button" onclick={() => (confirmOpen = false)}>{t('common.cancel')}</button>
				<button class="btn primary" type="button" onclick={send} disabled={!!busy}>{t('ddb.confirm')}</button>
			</div>
		</div>
	{/if}
</Modal>

<style>
	.collection + .collection {
		border-block-start: 1px solid var(--border);
		padding-block-start: var(--s2);
	}
	.inst {
		padding-block: 4px;
	}
	.line {
		display: flex;
		justify-content: space-between;
		align-items: baseline;
		gap: var(--s2);
	}
	.line > :first-child {
		min-width: 0;
	}
	.line .num {
		white-space: nowrap;
	}
	.tight-row {
		gap: 6px;
	}
	.warn-text {
		color: var(--warn);
	}
	.tabs button:disabled {
		opacity: 0.55;
		cursor: not-allowed;
	}
	.grid2 {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
		gap: var(--s2) var(--s3);
	}
</style>
