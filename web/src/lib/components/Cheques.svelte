<script lang="ts">
	// The cheque register (docs/BANK.md "Cheques"): cheques received and issued, post-dated ones by the month they fall
	// due, and each cheque's life: deposited, cleared, bounced, partly paid, returned, replaced, cancelled. A cheque
	// settles its invoices or bills while it is held; the bank gets the money when it clears, never before its date.
	import { ask } from '#lib/dialog.svelte.ts';
	import { askDuplicate } from '#lib/duplicate.ts';
	import { untrack } from 'svelte';
	import { downloadBlob, get, post, postBlob, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { date, dateTime, money, today } from '#lib/format.ts';
	import { addMonths } from '#lib/notices.ts';
	import { decimalInput, sumAmounts } from '#lib/calc.ts';
	import { CURRENCIES, type Customer, type Expense, type InvoiceSummary } from '#lib/types.ts';
	import type { BankAccount } from '#lib/bank.ts';
	import { actions, chequeTotals, collected, type Cheque, type ChequeBook, type ChequeList } from '#lib/cheques.ts';
	import type { Supplier } from '#lib/suppliers.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';
	import Amount from './Amount.svelte';
	import ChequeBooks from './ChequeBooks.svelte';

	let { cid, accounts, open: openId = null }: { cid: string; accounts: BankAccount[]; open?: string | null } = $props();
	const base = $derived(`/api/companies/${cid}`);
	let list = $state<ChequeList | null>(null);
	let error = $state('');
	let direction = $state<'in' | 'out'>('in');
	let show = $state<'open' | 'all'>('open');
	const OPEN = ['held', 'in_hand', 'deposited', 'partly_paid', 'issued', 'bounced'];
	// Waiting for a date: not a guarantee (held) and not bounced.
	const DATED = ['in_hand', 'deposited', 'partly_paid', 'issued'];
	const banks = $derived(accounts.filter((a) => a.kind !== 'card' && a.kind !== 'clearing' && !a.archived));

	async function load() {
		try {
			list = await get<ChequeList>(`${base}/cheques`);
			if (openId && !current) {
				const c = list.items.find((x) => x.id === openId);
				if (c) view(c);
			}
		} catch (e) {
			error = String(e);
		}
	}
	$effect(() => {
		void cid;
		untrack(load);
	});

	const shown = $derived((list?.items ?? []).filter((c) => c.direction === direction && (show === 'all' || OPEN.includes(c.status))));
	// The maturity calendar: cheques by the month of their date.
	const months = $derived.by(() => {
		const m = new Map<string, Cheque[]>();
		for (const c of shown) m.set(c.cheque_date.slice(0, 7), [...(m.get(c.cheque_date.slice(0, 7)) ?? []), c]);
		return [...m.entries()];
	});
	const side = $derived(list ? (direction === 'in' ? list.summary.received : list.summary.issued) : null);
	const tone: Record<string, string> = { held: '', in_hand: 'info', deposited: 'info', issued: 'info', cleared: 'ok', partly_paid: 'warn', bounced: 'danger', returned: '', replaced: '', cancelled: '' };
	/** "November 2026" in the member's language: a maturity calendar's month. */
	const monthOf = (ym: string) => new Intl.DateTimeFormat(intlLocale(), { month: 'long', year: 'numeric', timeZone: 'UTC' }).format(new Date(`${ym}-15T12:00:00Z`));
	const when = (c: Cheque) =>
		c.days === 0 ? t('chq.today') : c.days === 1 ? t('chq.tomorrow') : c.days === -1 ? t('chq.yesterday') : c.days > 0 ? t('chq.in_days', { n: c.days }) : t('chq.days_ago', { n: -c.days });

	// --- Record a cheque (or a schedule of them) ------------------------------------------------------------
	let recordOpen = $state(false);
	let customers = $state<Customer[]>([]);
	let suppliers = $state<Supplier[]>([]);
	let docs = $state<{ id: string; label: string; open: string; contact: string | null; currency: string }[]>([]);
	let books = $state<ChequeBook[]>([]);
	let form = $state(blank());
	let pick = $state<Record<string, string>>({});
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	function blank() {
		return { contact: '', party: '', number: '', bank: '', amount: '', currency: 'AED', date: today(), cheque_date: today(), security: false, account: '', book: '', several: false, count: '4', every: '3', memo: '' };
	}

	async function startRecord() {
		form = blank();
		form.account = banks[0]?.id ?? '';
		(pick = {}), (errors = {});
		recordOpen = true;
		try {
			if (direction === 'in') {
				customers = await get<Customer[]>(`${base}/customers`);
				const inv = await get<InvoiceSummary[]>(`${base}/invoices`);
				docs = inv
					.filter((i) => i.kind === 'invoice' && i.status === 'issued' && Number(i.due) > 0)
					.map((i) => ({ id: i.id, label: `${i.number} · ${date(i.issue_date)}`, open: i.due, contact: i.customer_id ?? null, currency: i.currency }));
			} else {
				suppliers = (await get<Supplier[]>(`${base}/suppliers`)).filter((s) => s.id);
				const bills = await get<Expense[]>(`${base}/expenses`);
				docs = bills
					.filter((b) => b.due_date && !b.credit_note && !b.approval && Number(b.open_balance ?? 0) > 0)
					.map((b) => ({ id: b.id!, label: `${b.supplier_name} · ${b.document_number ?? date(b.date)}`, open: b.open_balance ?? '0', contact: b.supplier_id ?? null, currency: b.currency }));
				books = (await get<{ items: ChequeBook[] }>(`${base}/bank/cheque-books`)).items;
			}
		} catch (e) {
			toastError(e);
		}
	}

	const contacts = $derived(direction === 'in' ? customers.map((c) => ({ value: c.id, label: c.name })) : suppliers.map((s) => ({ value: s.id!, label: s.name })));
	const account = $derived(banks.find((a) => a.id === form.account));
	const currency = $derived(direction === 'out' ? (account?.currency ?? 'AED') : form.currency);
	const candidates = $derived(docs.filter((d) => d.currency === currency && (!form.contact || !d.contact || d.contact === form.contact)));
	const accountBooks = $derived(books.filter((b) => b.account_id === form.account && b.next));

	function toggle(id: string, open: string) {
		if (pick[id] !== undefined) {
			const { [id]: _, ...rest } = pick;
			pick = rest;
			return;
		}
		const used = Object.values(pick).reduce((n, x) => n + Number(decimalInput(x) || 0), 0);
		const left = Math.max(0, Number(decimalInput(form.amount) || 0) - used);
		pick = { ...pick, [id]: String(Math.min(Number(open), left || Number(open)).toFixed(2)) };
	}

	async function record(e: SubmitEvent) {
		e.preventDefault();
		errors = {};
		if (direction === 'in' && form.cheque_date && addMonths(form.cheque_date, 6) < form.date && !(await ask({ title: t('chq.stale'), body: t('chq.late') }))) return;
		if (!(await dateIsRight(form.date)) || !(await dateIsRight(form.cheque_date))) return;
		const amount = decimalInput(form.amount).trim();
		const party = form.party.trim() || contacts.find((c) => c.value === form.contact)?.label || '';
		const body = {
			direction,
			number: form.number.trim() || undefined,
			bank: form.bank.trim() || undefined,
			party: party || undefined,
			contact_id: form.contact || undefined,
			amount,
			currency,
			date: form.date,
			cheque_date: form.cheque_date,
			security: form.security,
			memo: form.memo.trim() || undefined,
			account_id: direction === 'out' ? form.account : undefined,
			book_id: direction === 'out' && form.book ? form.book : undefined,
			links: form.security ? [] : Object.entries(pick).map(([id, a]) => ({ id, amount: form.several ? undefined : decimalInput(a) }))
		};
		busy = true;
		try {
			const saved = await askDuplicate(
				(allow_duplicate) =>
					form.several
						? post<Cheque | Cheque[]>(`${base}/cheques/schedule`, { ...body, allow_duplicate, count: Number(form.count), every_months: Number(form.every) })
						: post<Cheque | Cheque[]>(`${base}/cheques`, { ...body, allow_duplicate }),
				t('chq.duplicate')
			);
			if (!saved) return;
			toast(t('chq.recorded'));
			recordOpen = false;
			await load();
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	// --- One cheque --------------------------------------------------------------------------------------
	let current = $state<Cheque | null>(null);
	let detailOpen = $state(false);
	let action = $state('');
	let act = $state({ date: today(), account: '', reason: '', amount: '', number: '', cheque_date: today() });
	let actErrors = $state<Record<string, string>>({});

	function view(c: Cheque) {
		current = c;
		action = '';
		detailOpen = true;
	}

	function begin(a: string) {
		const c = current!;
		action = a;
		actErrors = {};
		const day = c.cheque_date > today() ? c.cheque_date : today();
		act = { date: day, account: c.account_id ?? banks.find((b) => b.currency === c.currency)?.id ?? '', reason: '', amount: '', number: '', cheque_date: today() };
		// A correction starts from the cheque as it is: what is left alone stays.
		if (a === 'edit') [act.number, act.cheque_date] = [c.number, c.cheque_date];
		if (a === 'allocate') startAllocate(c);
	}

	async function startAllocate(c: Cheque) {
		form = { ...blank(), contact: c.contact_id ?? '', amount: c.amount, currency: c.currency, account: c.account_id ?? '' };
		pick = {};
		direction = c.direction;
		await startRecordDocs(c);
	}

	async function startRecordDocs(c: Cheque) {
		try {
			if (c.direction === 'in') {
				const inv = await get<InvoiceSummary[]>(`${base}/invoices`);
				docs = inv.filter((i) => i.kind === 'invoice' && i.status === 'issued' && Number(i.due) > 0).map((i) => ({ id: i.id, label: `${i.number} · ${date(i.issue_date)}`, open: i.due, contact: i.customer_id ?? null, currency: i.currency }));
			} else {
				const bills = await get<Expense[]>(`${base}/expenses`);
				docs = bills.filter((b) => b.due_date && !b.credit_note && Number(b.open_balance ?? 0) > 0).map((b) => ({ id: b.id!, label: `${b.supplier_name} · ${b.document_number ?? date(b.date)}`, open: b.open_balance ?? '0', contact: b.supplier_id ?? null, currency: b.currency }));
			}
		} catch (e) {
			toastError(e);
		}
	}

	async function submitAction(e: SubmitEvent) {
		e.preventDefault();
		const c = current!;
		actErrors = {};
		if (action === 'edit' && c.direction === 'in' && act.cheque_date && addMonths(act.cheque_date, 6) < c.date && !(await ask({ title: t('chq.stale'), body: t('chq.late') }))) return;
		if (!(await dateIsRight(action === 'edit' ? null : act.date)) || !(await dateIsRight(act.cheque_date, c.cheque_date))) return;
		busy = true;
		try {
			let saved: Cheque;
			if (action === 'replace') {
				const body = { number: act.number.trim() || undefined, cheque_date: act.cheque_date, date: act.date, updated_at: c.updated_at };
				const made = await askDuplicate((allow_duplicate) => post<Cheque>(`${base}/cheques/${c.id}/replace`, { ...body, allow_duplicate }), t('chq.duplicate'));
				if (!made) return;
				saved = made;
			} else if (action === 'edit') {
				saved = await put<Cheque>(`${base}/cheques/${c.id}`, { number: act.number.trim() || undefined, cheque_date: act.cheque_date, updated_at: c.updated_at });
			} else {
				const body: Record<string, unknown> = { date: act.date, reason: act.reason.trim() || undefined, updated_at: c.updated_at };
				if (['deposit', 'clear'].includes(action)) body.account_id = act.account || undefined;
				if (action === 'partial') body.amount = decimalInput(act.amount).trim();
				if (action === 'allocate') body.links = Object.entries(pick).map(([id, a]) => ({ id, amount: decimalInput(a) }));
				saved = await post<Cheque>(`${base}/cheques/${c.id}/${action}`, body);
			}
			toast(tc('chq.done', action));
			await load();
			current = list?.items.find((x) => x.id === saved.id) ?? saved;
			action = '';
		} catch (err) {
			if (await changedMeanwhile(err, async () => (view(await get<Cheque>(`${base}/cheques/${c.id}`)), action === 'edit' && begin('edit')))) return;
			actErrors = fieldErrors(err);
			if (!Object.keys(actErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function print(c: Cheque) {
		let reason: string | undefined;
		if (c.printed > 0) {
			reason = window.prompt(t('chq.reprint_reason')) ?? undefined;
			if (!reason?.trim()) return;
		}
		try {
			downloadBlob(await postBlob(`${base}/cheques/print`, { ids: [c.id], reprint_reason: reason }), `cheque-${c.number}.pdf`);
			await load();
			current = list?.items.find((x) => x.id === c.id) ?? c;
		} catch (e) {
			toastError(e);
		}
	}

	let booksOpen = $state(false);
</script>

<div class="stack">
	<div class="toolbar row between wrap">
		<div class="tabs" role="tablist">
			<button role="tab" aria-selected={direction === 'in'} onclick={() => (direction = 'in')}>{t('chq.received')}</button>
			<button role="tab" aria-selected={direction === 'out'} onclick={() => (direction = 'out')}>{t('chq.issued')}</button>
		</div>
		<div class="row wrap">
			<label class="row small"><input type="checkbox" checked={show === 'all'} onchange={(e) => (show = e.currentTarget.checked ? 'all' : 'open')} />{t('chq.show_all')}</label>
			{#if canWrite()}
				<button class="btn" onclick={() => (booksOpen = true)}><Icon name="book" size={18} />{t('chq.books')}</button>
				<button class="btn primary" onclick={startRecord}><Icon name="plus" size={18} />{direction === 'in' ? t('chq.record_in') : t('chq.record_out')}</button>
			{/if}
		</div>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !list}
		<div class="skeleton" style="height: 120px"></div>
	{:else}
		{#if side}
			<div class="grid c4 summary">
				<div class="card tight stack">
					<span class="small muted">{direction === 'in' ? t('chq.in_hand') : t('chq.outstanding')}</span>
					{#each side.currencies as group (group.currency)}<span class="strong"><Amount currency={group.currency} value={group.amount} /></span>{:else}—{/each}
					<span class="small muted">{t('chq.count', { n: side.count })}</span>
				</div>
				<div class="card tight stack">
					<span class="small muted">{t('chq.due_week')}</span>
					{#each side.currencies as group (group.currency)}<span class="strong"><Amount currency={group.currency} value={sumAmounts([group.buckets.due, group.buckets.week])} /></span>{:else}—{/each}
					<span class="small muted">{direction === 'in' ? t('chq.to_deposit') : t('chq.to_fund')}</span>
				</div>
				<div class="card tight stack">
					<span class="small muted">{t('chq.later')}</span>
					{#each side.currencies as group (group.currency)}<span class="strong"><Amount currency={group.currency} value={sumAmounts([group.buckets.month, group.buckets.later])} /></span>{:else}—{/each}
					<span class="small muted">{t('chq.later_hint')}</span>
				</div>
				<div class="card tight stack">
					<span class="small muted">{t('chq.attention')}</span>
					<span class="row wrap">
						<span class="badge {side.bounced ? 'danger' : 'ok'}">{t('chq.bounced_n', { n: side.bounced })}</span>
						{#if direction === 'in'}<span class="badge {side.stale ? 'warn' : 'ok'}">{t('chq.stale_n', { n: side.stale })}</span>{/if}
					</span>
				</div>
			</div>
			{#if side.currencies.length && direction === 'in'}
				<p class="small muted">{t('chq.by_bank')}: {side.currencies.flatMap((group) => group.by_bank.map((b) => `${b.key || '—'} ${money(b.amount, group.currency)} (${b.count})`)).join(' · ')}</p>
			{/if}
		{/if}

		<section class="card flush" aria-live="polite">
			{#if !shown.length}
				<div class="empty">
					<h3>{direction === 'in' ? t('chq.empty_in') : t('chq.empty_out')}</h3>
					<p>{t('chq.empty_sub')}</p>
				</div>
			{:else}
				{#each months as [month, items] (month)}
					<div class="month row between">
						<span class="strong">{monthOf(month)}</span>
						<span class="small muted">{chequeTotals(items).map((g) => money(g.amount, g.currency)).join(' · ')}</span>
					</div>
					<ul class="list">
						{#each items as c (c.id)}
							<li>
								<button type="button" class="list-item line" onclick={() => view(c)}>
									<span class="when small muted">{date(c.cheque_date)}</span>
									<span class="grow stack tiny">
										<span class="strong ellipsis" dir="auto">{c.party} · <span class="mono">{c.number}</span></span>
										<span class="small muted ellipsis" dir="auto">{[c.bank, c.security ? t('chq.security') : c.links.map((l) => l.label).join(', ') || t('chq.unallocated')].filter(Boolean).join(' · ')}</span>
									</span>
									<span class="stack tiny end">
										<span class="badge {tone[c.status] ?? ''}">{tc('chq.status', c.status)}</span>
										{#if DATED.includes(c.status)}<span class="small muted">{c.stale ? t('chq.stale') : when(c)}</span>{/if}
									</span>
									<span class="num amt"><Amount value={collected(c) ?? c.amount} currency={c.currency} /></span>
								</button>
							</li>
						{/each}
					</ul>
				{/each}
			{/if}
		</section>
	{/if}
</div>

<Modal bind:open={recordOpen} title={direction === 'in' ? t('chq.record_in') : t('chq.record_out')} wide>
	<form class="stack" onsubmit={record} novalidate>
		<p class="hint">{direction === 'in' ? t('chq.record_in_hint') : t('chq.record_out_hint')}</p>
		<div class="grid c2">
			<Field id="chq-contact" label={direction === 'in' ? t('chq.customer') : t('chq.supplier')} bind:value={form.contact} optional options={[{ value: '', label: t('chq.other_party') }, ...contacts]} />
			<Field id="chq-party" label={direction === 'in' ? t('chq.drawer') : t('chq.payee')} bind:value={form.party} optional error={errors.party} hint={t('chq.party_hint')} />
			{#if direction === 'out'}
				<Field id="chq-account" label={t('chq.drawn_on')} bind:value={form.account} error={errors.account_id} options={banks.map((a) => ({ value: a.id, label: `${a.name} · ${a.currency}` }))} />
				<Field id="chq-book" label={t('chq.book')} bind:value={form.book} optional error={errors.book_id} options={[{ value: '', label: t('chq.no_book') }, ...accountBooks.map((b) => ({ value: b.id, label: t('chq.book_next', { next: b.next ?? '', left: b.left }) }))]} />
			{/if}
			{#if direction === 'in' || !form.book}
				<Field id="chq-number" label={form.several ? t('chq.first_number') : t('chq.number')} bind:value={form.number} dir="ltr" error={errors.number} />
			{/if}
			{#if direction === 'in'}<Field id="chq-bank" label={t('chq.bank')} bind:value={form.bank} optional error={errors.bank} />{/if}
			<Field id="chq-amount" label={form.several ? t('chq.amount_each') : t('chq.amount')} bind:value={form.amount} inputmode="decimal" dir="ltr" error={errors.amount} />
			{#if direction === 'in'}<Field id="chq-currency" label={t('chq.currency')} bind:value={form.currency} options={CURRENCIES.map((c) => ({ value: c, label: c }))} />{/if}
			<Field id="chq-date" label={direction === 'in' ? t('chq.received_on') : t('chq.issued_on')} type="date" bind:value={form.date} error={errors.date} />
			<Field id="chq-cdate" field="cheque_date" label={form.several ? t('chq.first_date') : t('chq.cheque_date')} type="date" bind:value={form.cheque_date} error={errors.cheque_date} hint={t('chq.cheque_date_hint')} />
		</div>
		<label class="row small"><input type="checkbox" bind:checked={form.several} />{t('chq.several')}</label>
		{#if form.several}
			<div class="grid c2">
				<Field id="chq-count" label={t('chq.count_label')} bind:value={form.count} inputmode="numeric" error={errors.count} />
				<Field id="chq-every" label={t('chq.every')} bind:value={form.every} options={[1, 2, 3, 4, 6, 12].map((n) => ({ value: String(n), label: t('chq.every_n', { n }) }))} error={errors.every_months} />
			</div>
		{/if}
		{#if direction === 'in'}<label class="row small"><input type="checkbox" bind:checked={form.security} />{t('chq.security_label')}</label>{/if}
		{#if !form.security}
			<div class="stack tight">
				<strong>{direction === 'in' ? t('chq.settles_invoices') : t('chq.settles_bills')}</strong>
				{#if candidates.length}
					<ul class="list">
						{#each candidates as d (d.id)}
							<li class="row between wrap pick">
								<label class="row grow"><input type="checkbox" checked={pick[d.id] !== undefined} onchange={() => toggle(d.id, d.open)} disabled={form.several && Object.keys(pick).length > 0 && pick[d.id] === undefined} />{d.label} · <span class="muted">{t('chq.open', { amount: money(d.open, d.currency) })}</span></label>
								{#if pick[d.id] !== undefined && !form.several}<input class="alloc" aria-label={t('chq.allocated')} inputmode="decimal" dir="ltr" bind:value={pick[d.id]} />{/if}
							</li>
						{/each}
					</ul>
				{:else}
					<p class="small muted">{t('chq.nothing_open')}</p>
				{/if}
				{#if errors.links}<p class="error small">{tc('v', errors.links)}</p>{/if}
				<p class="hint">{form.several ? t('chq.several_hint') : t('chq.allocate_hint')}</p>
			</div>
		{/if}
		<Field id="chq-memo" label={t('chq.memo')} bind:value={form.memo} optional />
		<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{busy ? t('common.loading') : t('chq.save')}</button></div>
	</form>
</Modal>

<Modal bind:open={detailOpen} title={current ? `${t('chq.cheque')} ${current.number}` : ''} wide>
	{#if current}
		{@const c = current}
		<div class="stack">
			<div class="row between wrap">
				<div class="stack tiny">
					<span class="strong">{c.party}</span>
					<span class="small muted">{[c.bank, `${c.direction === 'in' ? t('chq.received_on') : t('chq.issued_on')} ${date(c.date)}`].filter(Boolean).join(' · ')}</span>
				</div>
				<div class="stack tiny end">
					<span class="strong"><Amount value={c.amount} currency={c.currency} /></span>
					<span class="badge {tone[c.status] ?? ''}">{tc('chq.status', c.status)}</span>
				</div>
			</div>
			<dl class="facts">
				<dt>{t('chq.cheque_date')}</dt><dd>{date(c.cheque_date)}{#if DATED.includes(c.status)}{' · '}{c.stale ? t('chq.stale') : when(c)}{/if}</dd>
				{#if collected(c)}<dt>{t('chq.paid_by_drawee')}</dt><dd>{money(collected(c), c.currency)}</dd>{/if}
				{#if c.residual}<dt>{t('chq.residual')}</dt><dd>{money(c.residual, c.currency)}</dd>{/if}
				{#if c.deposited_on}<dt>{t('chq.deposited_on')}</dt><dd>{date(c.deposited_on)}</dd>{/if}
				{#if c.cleared}<dt>{t('chq.cleared_on')}</dt><dd>{date(c.cleared.date)} · {c.cleared.line ? t('chq.by_line') : t('chq.by_hand')}</dd>{/if}
				{#if c.memo}<dt>{t('chq.memo')}</dt><dd>{c.memo}</dd>{/if}
				<dt>{c.direction === 'in' ? t('chq.settles_invoices') : t('chq.settles_bills')}</dt>
				<dd>
					{#if c.security}{t('chq.security')}{:else if !c.links.length}{t('chq.unallocated')}{/if}
					{#each c.links as l (l.id)}
						<a href={l.kind === 'invoice' ? `/c/${cid}/invoices/${l.id}` : `/c/${cid}/expenses?open=${l.id}`}>{l.label}</a> {money(l.amount, c.currency)}<br />
					{/each}
				</dd>
				{#if c.replaces}<dt>{t('chq.replaces')}</dt><dd><button class="linkish" type="button" onclick={() => { const o = list?.items.find((x) => x.id === c.replaces); if (o) view(o); }}>{list?.items.find((x) => x.id === c.replaces)?.number}</button></dd>{/if}
				{#if c.replaced_by}<dt>{t('chq.replaced_by')}</dt><dd><button class="linkish" type="button" onclick={() => { const o = list?.items.find((x) => x.id === c.replaced_by); if (o) view(o); }}>{list?.items.find((x) => x.id === c.replaced_by)?.number}</button></dd>{/if}
			</dl>

			{#if canWrite() && !action}
				<div class="row wrap">
					{#each actions(c) as a (a)}
						<button class="btn sm" class:danger={a === 'bounce'} type="button" onclick={() => begin(a)}>{tc('chq.action', a)}</button>
					{/each}
					{#if ['held', 'in_hand', 'deposited', 'issued'].includes(c.status)}<button class="btn sm ghost" type="button" onclick={() => begin('edit')}>{tc('chq.action', 'edit')}</button>{/if}
					{#if c.direction === 'out' && c.status === 'issued'}<button class="btn sm" type="button" onclick={() => print(c)}><Icon name="printer" size={16} />{c.printed ? t('chq.reprint') : t('chq.print')}</button>{/if}
				</div>
			{/if}

			{#if action}
				<form class="card-inner stack tight" onsubmit={submitAction} novalidate>
					<strong>{tc('chq.action', action)}</strong>
					<p class="hint">{tc('chq.action_hint', action)}</p>
					<div class="grid c2">
						{#if action !== 'edit'}<Field id="act-date" label={t('chq.on')} type="date" bind:value={act.date} error={actErrors.date} />{/if}
						{#if action === 'deposit' || action === 'clear'}
							<Field id="act-account" label={t('chq.account')} bind:value={act.account} error={actErrors.account_id} options={banks.filter((a) => a.currency === c.currency).map((a) => ({ value: a.id, label: a.name }))} />
						{/if}
						{#if action === 'partial'}<Field id="act-amount" label={t('chq.paid_by_drawee')} bind:value={act.amount} inputmode="decimal" dir="ltr" error={actErrors.amount} />{/if}
						{#if ['bounce', 'return', 'cancel'].includes(action)}<Field id="act-reason" label={t('chq.reason')} bind:value={act.reason} optional error={actErrors.reason} />{/if}
						{#if action === 'replace' || action === 'edit'}
							<Field id="act-number" label={t('chq.number')} bind:value={act.number} dir="ltr" optional={action === 'edit'} error={actErrors.number} />
							<Field id="act-cdate" field="cheque_date" label={t('chq.cheque_date')} type="date" bind:value={act.cheque_date} error={actErrors.cheque_date} />
						{/if}
					</div>
					{#if action === 'allocate'}
						<ul class="list">
							{#each docs.filter((d) => d.currency === c.currency && (!c.contact_id || !d.contact || d.contact === c.contact_id)) as d (d.id)}
								<li class="row between wrap pick">
									<label class="row grow"><input type="checkbox" checked={pick[d.id] !== undefined} onchange={() => { form.amount = c.amount; toggle(d.id, d.open); }} />{d.label} · <span class="muted">{t('chq.open', { amount: money(d.open, d.currency) })}</span></label>
									{#if pick[d.id] !== undefined}<input class="alloc" aria-label={t('chq.allocated')} inputmode="decimal" dir="ltr" bind:value={pick[d.id]} />{/if}
								</li>
							{/each}
						</ul>
						{#if actErrors.links}<p class="error small">{tc('v', actErrors.links)}</p>{/if}
					{/if}
					<div class="row end">
						<button class="btn ghost" type="button" onclick={() => (action = '')}>{t('common.cancel')}</button>
						<button class="btn primary" class:danger={action === 'bounce'} type="submit" disabled={busy}>{busy ? t('common.loading') : tc('chq.action', action)}</button>
					</div>
				</form>
			{/if}

			<details>
				<summary class="small">{t('chq.history')}</summary>
				<ul class="list">
					{#each c.history as h, i (i)}
						<li class="row between wrap hist">
							<span>{tc('chq.event', h.status)}{#if h.amount}{' · '}{money(h.amount, c.currency)}{/if}{#if h.reason}{' · '}<span class="muted">{h.reason}</span>{/if}</span>
							<span class="small muted">{date(h.date)} · {h.by} · {dateTime(h.at)}</span>
						</li>
					{/each}
				</ul>
			</details>
		</div>
	{/if}
</Modal>

{#if booksOpen}<ChequeBooks {cid} accounts={banks} bind:open={booksOpen} />{/if}

<style>
	.summary {
		gap: var(--s2);
	}
	.month {
		padding: var(--s2) var(--s2);
		background: var(--surface-2);
		border-block: 1px solid var(--border);
	}
	@media (min-width: 640px) {
		.month {
			padding-inline: 28px;
		}
	}
	.line {
		inline-size: 100%;
		background: none;
		border: 0;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.line:hover {
		background: var(--surface-2);
	}
	.when {
		min-inline-size: 6.5rem;
	}
	.amt {
		min-inline-size: 7rem;
		text-align: end;
	}
	.end {
		align-items: flex-end;
		text-align: end;
	}
	.pick {
		padding-block: var(--s1);
		gap: var(--s2);
	}
	.alloc {
		inline-size: 9rem;
		text-align: end;
	}
	.facts {
		display: grid;
		grid-template-columns: minmax(8rem, auto) 1fr;
		gap: var(--s1) var(--s3);
		margin: 0;
	}
	.facts dt {
		color: var(--muted);
	}
	.facts dd {
		margin: 0;
	}
	.hist {
		padding-block: var(--s1);
		gap: var(--s1) var(--s2);
	}
	.linkish {
		background: none;
		border: 0;
		padding: 0;
		color: var(--accent);
		cursor: pointer;
		font: inherit;
	}
	@media (max-width: 640px) {
		.summary {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
		.when {
			display: none;
		}
		.amt {
			min-inline-size: 5.5rem;
		}
	}
</style>
