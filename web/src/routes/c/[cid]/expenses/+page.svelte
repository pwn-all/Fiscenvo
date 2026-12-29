<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiError, del, downloadBlob, get, getBlob, post, seen } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, money } from '#lib/format.ts';
	import type { AiSettings, Expense, ExpenseInput } from '#lib/types.ts';
	import { purchaseTotals } from '#lib/purchasing.ts';
	import { payeeOf, type Supplier } from '#lib/suppliers.ts';
	import ExpenseForm from '#lib/components/ExpenseForm.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import History from '#lib/components/History.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import PluginActions from '#lib/components/PluginActions.svelte';
	import PayeePicker from '#lib/components/PayeePicker.svelte';
	import BillPayments from '#lib/components/BillPayments.svelte';
	import OpeningVat from '#lib/components/OpeningVat.svelte';
	import OpeningDelete from '#lib/components/OpeningDelete.svelte';
	import SupplyCheck from '#lib/components/SupplyCheck.svelte';

	const cid = $derived(page.params.cid!);
	let items = $state<Expense[] | null>(null);
	let error = $state('');
	let from = $state('');
	let to = $state('');
	let editing = $state<Expense | null>(null);
	let prefill = $state<Partial<ExpenseInput>>();
	let open = $state(false);
	let aiEnabled = $state(false);
	let profiles = $state<Supplier[]>([]);
	// A bill (paid later by transfer or cheque) an admin may link to the supplier profile it is paid to.
	const payee = $derived(
		editing && isAdmin() && !editing.credit_note && !['cash', 'card', 'credit_card', 'employee', 'marketplace'].includes(editing.payment_method ?? '')
			? payeeOf(profiles, editing)
			: null
	);

	const last = latest();
	async function load() {
		error = '';
		try {
			const qs = new URLSearchParams(Object.entries({ from, to }).filter(([, v]) => v));
			items = await last(get<Expense[]>(`/api/companies/${cid}/expenses${qs.size ? `?${qs}` : ''}`));
		} catch (e) {
			error = errorText(e);
		}
	}

	/** The page's deep link, once: a filter reloads the list only, and the link leaves the address (a reload of the page
	 * does not start the same supplier advance again). */
	function openLinked() {
		const q = page.url.searchParams;
		// From tax checks: /expenses?open=<id>
		const hit = items?.find((e) => e.id === q.get('open'));
		if (hit) edit(hit);
		else if (q.has('new')) {
			// Dashboard quick action; the received-invoice inbox also starts the supplier advance it needs.
			const keys = ['category', 'treatment', 'vat_amount', 'supplier_name', 'supplier_trn', 'currency', 'net_amount', 'description'] as const;
			edit(null, Object.fromEntries(keys.filter((k) => q.get(k)).map((k) => [k, q.get(k)!])) as Partial<ExpenseInput>);
		}
		if (hit || q.has('new')) goto(page.url.pathname, { replace: true, shallow: true });
	}

	$effect(() => {
		cid;
		untrack(() => {
			items = null;
			load().then(openLinked);
			get<AiSettings>(`/api/companies/${cid}/ai`).then((s) => (aiEnabled = s.ai_enabled && s.provider !== 'none'), () => {});
		});
	});

	// An expected bill confirmed by the supplier's invoice (`POST /expenses/:id/confirm`).
	let confirmForm = $state({ number: '', date: '', received_on: '', due_date: '' });
	let confirmErrs = $state<Record<string, string>>({});
	let confirming = $state(false);
	async function confirmExpected(ev: SubmitEvent) {
		ev.preventDefault();
		if (!editing) return;
		if (!(await dateIsRight(confirmForm.date))) return;
		confirmErrs = {};
		if (confirming) return;
		confirming = true;
		try {
			await post<Expense>(`/api/companies/${cid}/expenses/${editing.id}/confirm`, {
				document_number: confirmForm.number,
				date: confirmForm.date || undefined,
				received_on: confirmForm.received_on || undefined,
				due_date: confirmForm.due_date || undefined,
				updated_at: editing.updated_at
			});
			toast(t('wf.confirmed_toast'));
			saved();
		} catch (err) {
			if (await changedMeanwhile(err, () => reopen(editing!.id!))) return;
			confirmErrs = fieldErrors(err);
			toastError(err);
		} finally {
			confirming = false;
		}
	}

	/** Opens an expense, or a new one (filled from `fill`, a deep link's fields). */
	function edit(e: Expense | null, fill?: Partial<ExpenseInput>) {
		editing = e;
		prefill = fill;
		correcting = false;
		confirmForm = { number: '', date: e?.date ?? '', received_on: '', due_date: '' };
		confirmErrs = {};
		open = true;
		get<Supplier[]>(`/api/companies/${cid}/suppliers`).then((l) => (profiles = l.filter((s) => s.id)), () => {});
	}

	async function purchaseVoucher(e: Expense) {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/expenses/${e.id}/voucher`), 'payment-voucher.pdf');
		} catch (err) {
			toastError(err);
		}
	}

	// After a write the list is asked for again: the dates chosen decide what it shows and adds up, and a credit, a reversal
	// or a confirmation changed other purchases too.
	function relinked(e: Expense) {
		editing = e;
		load();
	}

	function saved() {
		load();
		open = false;
		toast(t('exp.saved'));
	}

	/** The buyer's own purchase invoice of goods bought for the profit margin scheme (Art. 29(6)(b)), to have signed. */
	async function marginInvoice(e: Expense) {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/expenses/${e.id}/margin-purchase-invoice`), `margin-purchase-${e.document_number ?? e.id}.pdf`);
		} catch (err) {
			toastError(err);
		}
	}

	async function remove(e: Expense) {
		// One ever in the books (even if an edit sent it back for approval) is voided and kept (record keeping); one
		// that never reached them goes to the 30-day trash.
		const body = e.ever_booked || !e.approval ? t('exp.void_body') : t('exp.delete_body');
		if (!(await ask({ title: t('exp.delete_title'), body, confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/expenses/${e.id}${seen(e)}`);
			load();
			open = false;
			toast(t('exp.deleted'));
		} catch (err) {
			toastError(err);
		}
	}

	// Reverse and re-enter (docs/LEDGER.md "Corrections by adjusting entries"): the form opens a copy of the purchase,
	// and saving it reverses the purchase and enters the copy in one request.
	let correcting = $state(false);
	type Reversed = { reversed: Expense; replacement: Expense | null };
	async function correct(body: unknown): Promise<Expense> {
		const e = editing!;
		const send = (rematch: boolean) =>
			post<Reversed>(`/api/companies/${cid}/expenses/${e.id}/reverse`, { updated_at: e.updated_at, replacement: body, rematch: rematch || undefined });
		let r: Reversed;
		try {
			r = await send(false);
		} catch (err) {
			// A bank line paid it: the match can move to the corrected copy in the same step (B100).
			if (!(err instanceof ApiError && err.error === 'reconciled')) throw err;
			if (!(await ask({ title: t('exp.rematch'), body: t('exp.rematch_hint'), confirm: t('exp.reenter') }))) throw err;
			r = await send(true);
		}
		return r.replacement!; // the form then calls `saved`
	}
	async function reverseOnly(e: Expense) {
		if (!(await ask({ title: t('exp.reverse_title'), body: t('exp.reverse_body'), confirm: t('exp.reverse'), danger: true }))) return;
		try {
			await post<Reversed>(`/api/companies/${cid}/expenses/${e.id}/reverse`, { updated_at: e.updated_at });
			load();
			open = false;
			toast(t('exp.reversed_done'));
		} catch (err) {
			if (await changedMeanwhile(err, () => reopen(e.id!))) return;
			toastError(err);
		}
	}
	/** The purchase as it is now, after someone else's change. */
	async function reopen(id: string) {
		load();
		edit(await get<Expense>(`/api/companies/${cid}/expenses/${id}`));
	}
	/** Opens a linked purchase, which the list's dates may leave out. */
	async function openById(id: string) {
		try {
			edit(items?.find((x) => x.id === id) ?? (await get<Expense>(`/api/companies/${cid}/expenses/${id}`)));
		} catch (err) {
			toastError(err);
		}
	}

	const sums = $derived(purchaseTotals(items ?? []));
</script>

<svelte:head><title>{t('exp.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('exp.title')}</h1>
			<p class="muted small">{t('exp.sub')}</p>
		</div>
		{#if canWrite()}<button class="btn primary" onclick={() => edit(null)}><Icon name="plus" size={18} />{t('exp.new')}</button>{/if}
	</div>

	<form
		class="row filter"
		onsubmit={(e) => {
			e.preventDefault();
			load();
		}}
	>
		<Field id="exp-from" label={t('common.from')} type="date" bind:value={from} />
		<Field id="exp-to" label={t('common.to')} type="date" bind:value={to} />
		<button class="btn" type="submit">{t('exp.filter')}</button>
	</form>

	{#if items?.length}
		<div class="grid c2 totals">
			<div class="card kpi"><span class="muted small">{t('exp.total_net')}</span><span class="value">{money(sums.net)}</span><span class="small muted">{t('exp.count', { n: sums.count })}{#if sums.count < items.length}{' · '}{t('apr.excluded')}{/if}</span></div>
			<div class="card kpi"><span class="muted small">{t('exp.total_recoverable')}</span><span class="value">{money(sums.recoverable)}</span></div>
		</div>
	{/if}

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
		{:else if !items.length}
			<div class="empty">
				<h3>{t('exp.empty')}</h3>
				<p>{t('exp.empty_sub')}</p>
				{#if canWrite()}<button class="btn primary" style="margin-top: 16px" onclick={() => edit(null)}><Icon name="plus" size={18} />{t('exp.new')}</button>{/if}
			</div>
		{:else}
			<ul class="list">
				{#each items as e (e.id)}
					<li>
						<button type="button" class="list-item item" onclick={() => edit(e)}>
							<span class="grow stack tight">
								<span class="strong">{e.supplier_name}{#if e.locked}{' '}<Icon name="lock" size={14} />{/if}</span>
								<span class="small muted">{date(e.date)} · {e.description}</span>
								<span class="row badges">
									<span class="badge">{tc('cat', e.category)}</span>
									<span class="badge info">{tc('treat', e.treatment)}</span>
									{#if e.lines?.length}<span class="badge">{t('bill.lines_count', { n: e.lines.length })}</span>{/if}
									{#if e.approval}<span class="badge {e.approval === 'pending' ? 'warn' : e.approval === 'expected' ? 'info' : 'danger'}">{tc('aprs', e.approval)}</span>{/if}
									<!-- An expected bill is owed once the supplier's invoice confirms it. -->
									{#if e.due_date && Number(e.open_balance ?? 0) > 0 && e.approval !== 'expected'}
										<span class="badge {e.overdue ? 'danger' : 'warn'}">{e.overdue ? t('pay.overdue') : t('bill.badge_due', { date: date(e.due_date) })} · {t('bill.badge_open', { amount: money(e.open_balance, e.currency) })}</span>
									{/if}
									{#if e.reversal}<span class="badge">{t('exp.reversed_badge')}</span>{/if}
									{#if e.corrects}<span class="badge info">{t('exp.correction_badge')}</span>{/if}
								</span>
							</span>
							<span class="stack tight amounts">
								<span class="num strong">{money(e.totals.net_aed)}</span>
								{#if Number(e.totals.recoverable_vat_aed)}<span class="num small muted">+ {money(e.totals.recoverable_vat_aed)}</span>{/if}
							</span>
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<Modal bind:open title={!editing ? t('exp.new') : correcting ? t('exp.correct_title') : editing.locked || editing.reversal || !canWrite() ? t('exp.view') : t('exp.edit')} wide>
	{#if editing}
		<div class="row between wrap">
			<div class="row wrap">
				{#if editing.reversal}
					<span class="small muted">{t('exp.reversed_on', { date: date(editing.reversal.at) })}</span>
					{#if editing.reversal.replaced_by}<button class="btn sm ghost" onclick={() => openById(editing!.reversal!.replaced_by!)}>{t('exp.open_correction')}</button>{/if}
				{:else if editing.corrects}
					<button class="btn sm ghost" onclick={() => openById(editing!.corrects!)}>{t('exp.open_reversed')}</button>
				{/if}
				{#if editing.treatment === 'margin_goods' && !editing.supplier_trn && !editing.credit_note}
					<!-- Goods for the profit margin scheme bought from a person who is not registered (Executive Regulation Art. 29(6)(b)). -->
					<button class="btn sm ghost" onclick={() => marginInvoice(editing!)}>{t('mg.purchase_invoice')}</button>
				{/if}
				{#if editing.adjusting_only && !editing.imported_cutover && !correcting && canWrite() && !editing.locked}
					<button class="btn sm" onclick={() => (correcting = true)}>{t('exp.reenter')}</button>
					<button class="btn sm ghost" onclick={() => reverseOnly(editing!)}>{t('exp.reverse')}</button>
				{/if}
			</div>
			<PluginActions {cid} context="expense" recordId={editing.id} />
		</div>
	{/if}
	{#if editing?.approval === 'expected' && canWrite()}
		<!-- A recurring bill made before the supplier's invoice (B090): the invoice confirms it. -->
		<form class="card stack tight expected" onsubmit={confirmExpected} novalidate>
			<strong>{t('wf.expected')}</strong>
			<span class="small muted">{t('wf.expected_hint')}</span>
			<div class="grid c2">
				<Field id="xp-number" label={t('wf.confirm_number')} bind:value={confirmForm.number} dir="ltr" error={confirmErrs.document_number} />
				<Field id="xp-date" label={t('wf.confirm_date')} type="date" bind:value={confirmForm.date} error={confirmErrs.date} />
				<Field id="xp-received" label={t('wf.confirm_received')} type="date" bind:value={confirmForm.received_on} optional error={confirmErrs.received_on} />
				<Field id="xp-due" label={t('wf.confirm_due')} type="date" bind:value={confirmForm.due_date} optional hint={t('wf.confirm_due_hint')} error={confirmErrs.due_date} />
			</div>
			<!-- No rate is published for the day: typed on the bill below, saved, it is kept. -->
			{#if confirmErrs.exchange_rate}<p class="err small" role="alert">{t('ed.exchange_rate')}: {tc('v', confirmErrs.exchange_rate)}</p>{/if}
			<div class="row end"><button class="btn primary" type="submit" disabled={confirming}><Icon name="check" size={18} />{t('wf.confirm')}</button></div>
		</form>
	{/if}
	{#key [editing, correcting]}
		<ExpenseForm
			{cid}
			expense={editing}
			prefill={editing ? undefined : prefill}
			{aiEnabled}
			{correcting}
			{profiles}
			save={correcting ? correct : undefined}
			onsaved={saved}
			onreload={async () => edit(await get<Expense>(`/api/companies/${cid}/expenses/${editing!.id}`))}
			oncancel={() => (open = false)}
			ondelete={editing && canWrite() && !editing.locked && !editing.reversal && !editing.adjusting_only ? () => remove(editing!) : undefined}
		/>
		{#if editing?.imported_cutover && !editing.credit_note && editing.treatment === 'out_of_scope' && app.company?.profile.vat_registered && canWrite()}
			<OpeningVat bill path={`/api/companies/${cid}/expenses/${editing.id}`} total={editing.net_amount} currency={editing.currency} onchange={relinked} />
		{/if}
		{#if editing?.imported_cutover}<OpeningDelete {cid} doc={editing} ondeleted={() => ((open = false), load())} />{/if}
		{#if editing && !correcting && editing.open_balance !== undefined && !editing.approval && !editing.reversal}
			<BillPayments {cid} expense={editing} onchange={relinked} />
		{/if}
		{#if editing?.id && (editing.open_balance === undefined || editing.category === 'supplier_advance') && !correcting && !editing.approval && !editing.reversal && editing.payment_method !== 'employee' && editing.payment_method !== 'marketplace' && (editing.voucher || canWrite())}
			<!-- A purchase paid when bought: its payment voucher (docs/SALES.md "Vouchers"); numbered by a member who writes. -->
			<div class="card row between wrap">
				<span class="small muted">{t('vch.purchase_hint')}</span>
				<button class="btn sm" type="button" onclick={() => purchaseVoucher(editing!)}><Icon name="receipt" size={16} />{t('vch.payment')}</button>
			</div>
		{/if}
		{#if editing && !correcting && !editing.reversal}<SupplyCheck {cid} expense={editing} />{/if}
		{#if editing && payee && !payee.linked && payee.fits.length}
			<div class="card stack tight">
				<p class="small muted">{t('spay.payee_admin')}</p>
				<PayeePicker {cid} billId={editing.id} fits={payee.fits} onsaved={relinked} />
			</div>
		{/if}
		{#if editing}<History {cid} kind="expenses" id={editing.id} />{/if}
	{/key}
</Modal>

<style>
	.filter {
		align-items: flex-end;
		margin-block-end: var(--s2);
	}
	.totals {
		margin-block-end: var(--s2);
	}
	.item {
		width: 100%;
		background: none;
		border: 0;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.badges {
		gap: 6px;
	}
	.amounts {
		align-items: flex-end;
		text-align: end;
	}
	.expected {
		margin-block-end: var(--s2);
		border-inline-start: 3px solid var(--info, var(--accent));
	}
</style>
