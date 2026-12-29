<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import ProviderBalance from '#lib/components/ProviderBalance.svelte';
	import { ApiError, del, get, post, put, getBlob, downloadBlob } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { bankPage } from '#lib/bank.ts';
	import { accountName } from '#lib/ledger.ts';
	import { equalDecimals } from '#lib/calc.ts';
	import { paginate } from '#lib/paging.ts';
	import { CURRENCIES, type AiSettings } from '#lib/types.ts';
	import type { BankAccount, BankBalances, BankImport, BankOverview, BankStatus, BankTx, ImportResult } from '#lib/bank.ts';
	import Field from '#lib/components/Field.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import FxRate from '#lib/components/FxRate.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import History from '#lib/components/History.svelte';
	import Pager from '#lib/components/Pager.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';
	import BankTotals from '#lib/components/BankBalances.svelte';
	import BankImportWizard from '#lib/components/BankImport.svelte';
	import BankReconcile from '#lib/components/BankReconcile.svelte';
	import PluginActions from '#lib/components/PluginActions.svelte';
	import BankFeeds from '#lib/components/BankFeeds.svelte';
	import BankRules from '#lib/components/BankRules.svelte';
	import BankEntry from '#lib/components/BankEntry.svelte';
	import CashCount from '#lib/components/CashCount.svelte';
	import BankStatement from '#lib/components/BankStatement.svelte';
	import Cheques from '#lib/components/Cheques.svelte';

	const cid = $derived(page.params.cid!);
	// Statement lines, or the cheque register (docs/BANK.md "Cheques"): `?view=cheques&cheque=<id>` opens one.
	const view = $derived(page.url.searchParams.get('view') === 'cheques' ? 'cheques' : 'lines');
	const show = (query: string) => goto(query, { replace: true, reset: false });
	$effect(() => {
		if (view === 'cheques') reconcileOpen = false; // a matched line's cheque
	});
	const api = $derived(`/api/companies/${cid}/bank`);
	let overview = $state<BankOverview | null>(null);
	let txs = $state<BankTx[] | null>(null);
	let imports = $state<BankImport[]>([]);
	let error = $state('');
	let aiEnabled = $state(false);
	// '' = all accounts; `?account=` (the dashboard's bank card) opens one with all its lines.
	let selected = $state(page.url.searchParams.get('account') ?? '');
	let status = $state<BankStatus | 'all'>(page.url.searchParams.has('account') ? 'all' : 'unmatched');
	let q = $state('');
	let pageNo = $state(1);
	const SIZE_KEY = 'bank_page_size';
	let size = $state([10, 25, 50].includes(Number(localStorage.getItem(SIZE_KEY))) ? Number(localStorage.getItem(SIZE_KEY)) : 25);
	let busy = $state(false);

	// Modals
	let accountOpen = $state(false);
	let editing = $state<BankAccount | null>(null);
	let form = $state({
		name: '',
		custodian: '',
		kind: 'bank',
		bank: '',
		iban: '',
		bic: '',
		currency: 'AED',
		exchange_rate: '',
		opening_balance: '0',
		opening_date: '',
		provider: 'stripe',
		fee_vat: 'reverse_charge',
		fee_tax_invoice: false
	});
	// Payment plugins a clearing account can hold money for (docs/BANK.md "Payment providers").
	let plugins = $state<{ install: string; name: string }[]>([]);
	let formErrors = $state<Record<string, string>>({});
	let importOpen = $state(false);
	let importKey = $state(0);
	let rulesOpen = $state(false);
	let current = $state<BankTx | null>(null);
	let reconcileOpen = $state(false);
	// Entries by hand, cash counts and reconciliation statements of the selected account (docs/BANK.md).
	let entryOpen = $state(false);
	let countOpen = $state(false);
	let statementOpen = $state(false);
	const chosen = $derived(overview?.accounts.find((a) => a.id === selected) ?? null);
	let balances = $state<BankBalances | null>(null);
	const held = $derived(new Map(balances?.accounts.map((a) => [a.id, a])));

	$effect(() => {
		const id = cid;
		untrack(() => {
			loadOverview();
			get<AiSettings>(`/api/companies/${id}/ai`).then((s) => (aiEnabled = s.ai_enabled && s.provider !== 'none'), () => {});
		});
	});

	async function payouts(a: BankAccount) {
		try {
			downloadBlob(await getBlob(`${api}/accounts?payouts=${a.id}`), `payouts-${a.ledger_code}.csv`);
		} catch (e) {
			toastError(e);
		}
	}

	async function loadOverview() {
		try {
			overview = await get<BankOverview>(`${api}/accounts`);
			get<BankBalances>(`${api}/balances`).then((b) => (balances = b), () => {}); // the figures of the dashboard's card
			imports = await get<BankImport[]>(`${api}/imports`);
		} catch (e) {
			error = errorText(e);
		}
	}

	let total = $state(0);
	let request = 0;
	type Results = { total: number; items: BankTx[] };

	$effect(() => {
		const line = page.url.searchParams.get('line');
		if (!line) return;
		let active = true;
		get<Results>(`${api}/transactions?line=${encodeURIComponent(line)}`).then((r) => {
			if (!active || !r.items[0]) return;
			open(r.items[0]);
			show('?'); // the same link opens it again
		}).catch((e) => { if (active) error = errorText(e); });
		return () => { active = false; };
	});

	const wanted = $derived(`${api}/transactions?${bankPage(selected, status, q, pageNo, size)}`);
	let shown = $state(''); // what the lines on the screen answer
	const stale = $derived(shown !== wanted); // another choice's lines, until its own come: not to be acted on
	$effect(() => {
		const url = wanted;
		const timer = setTimeout(() => loadTxs(url), q ? 180 : 0);
		return () => { clearTimeout(timer); request++; };
	});

	async function loadTxs(url = wanted) {
		const seq = ++request;
		try {
			const result = await get<Results>(url);
			if (seq !== request) return;
			total = result.total;
			const last = paginate(total, pageNo, size).page;
			if (last !== pageNo) pageNo = last;
			else [txs, shown] = [result.items, url];
		} catch (e) {
			if (seq === request) error = errorText(e);
		}
	}

	function filter(account: string, s: BankStatus | 'all') {
		if (selected === account && status === s && pageNo === 1) loadTxs();
		selected = account;
		status = s;
		pageNo = 1;
	}

	const accountsById = $derived(new Map((overview?.accounts ?? []).map((a) => [a.id, a])));
	// Archived accounts stay listed (their lines and history) but leave imports, matching and the totals.
	const active = $derived((overview?.accounts ?? []).filter((a) => !a.archived));
	const unmatchedTotal = $derived(active.reduce((n, a) => n + a.counts.unmatched, 0));

	// --- Accounts -----------------------------------------------------------------------------
	function editAccount(a: BankAccount | null) {
		editing = a;
		form = {
			name: a?.name ?? '',
			custodian: a?.custodian ?? '',
			kind: a?.kind ?? 'bank',
			bank: a?.bank ?? '',
			iban: a?.iban ?? '',
			bic: a?.bic ?? '',
			currency: a?.currency ?? 'AED',
			exchange_rate: a?.exchange_rate ?? '',
			opening_balance: a?.kind === 'card' ? owed(a.opening_balance) : (a?.opening_balance ?? '0'),
			opening_date: a?.opening_date ?? '',
			provider: a?.provider ?? 'stripe',
			fee_vat: a?.fee_vat ?? 'reverse_charge',
			fee_tax_invoice: a?.fee_tax_invoice ?? false
		};
		formErrors = {};
		accountOpen = true;
		if (isAdmin()) get<{ install: string; name: string }[]>(`/api/companies/${cid}/plugins/providers?kind=payment`).then((p) => (plugins = p)).catch(() => {});
	}

	/** A card's balance is negative while money is owed; the form asks what is owed, and back. */
	const owed = (balance: string) => (Number(balance) === 0 ? balance : balance.trim().startsWith('-') ? balance.trim().slice(1) : `-${balance.trim()}`);

	async function saveAccount(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		const clearing = form.kind === 'clearing';
		const body = {
			...form,
			custodian: form.kind === 'cash' ? form.custodian || undefined : undefined,
			opening_balance: form.kind === 'card' ? owed(form.opening_balance) : form.opening_balance,
			exchange_rate: form.currency === 'AED' ? undefined : form.exchange_rate,
			provider: clearing ? form.provider : undefined,
			fee_vat: clearing ? form.fee_vat : undefined,
			fee_tax_invoice: clearing && form.fee_vat === 'standard' && form.fee_tax_invoice
		};
		try {
			if (editing) await put(`${api}/accounts/${editing.id}`, { ...body, updated_at: editing.updated_at });
			else await post(`${api}/accounts`, body);
			accountOpen = false;
			toast(t('bank.account_saved'));
			loadOverview();
		} catch (err) {
			const id = editing?.id;
			if (id && (await changedMeanwhile(err, async () => (await loadOverview(), editAccount(present(overview?.accounts, id)))))) return;
			formErrors = fieldErrors(err);
			if (!Object.keys(formErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function deleteAccount() {
		if (!editing || !(await ask({ title: t('bank.delete_title'), body: t('bank.delete_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${api}/accounts/${editing.id}`);
			accountOpen = false;
			if (selected === editing.id) selected = '';
			toast(t('bank.account_deleted'));
			loadOverview();
			loadTxs();
		} catch (err) {
			// Lines kept for record retention keep the account: archiving is the way out.
			if (err instanceof ApiError && err.error === 'lines_kept') archiveAccount(true, t('err.lines_kept'));
			else toastError(err);
		}
	}

	async function archiveAccount(archived: boolean, body = t('bank.archive_body')) {
		if (!editing) return;
		if (editing.counts.unmatched) body += ' ' + t('bank.archive_unmatched', { n: editing.counts.unmatched });
		if (archived && !(await ask({ title: t('bank.archive_title'), body, confirm: t('bank.archive') }))) return;
		try {
			await post(`${api}/accounts/${editing.id}/archive`, { archived });
			accountOpen = false;
			toast(t(archived ? 'bank.account_archived' : 'bank.account_unarchived'));
			loadOverview();
			loadTxs();
		} catch (err) {
			toastError(err);
		}
	}

	// --- Import -------------------------------------------------------------------------------
	function openImport() {
		importKey++;
		importOpen = true;
	}

	function imported(r: ImportResult, account: string) {
		importOpen = false;
		const auto = r.automation ? r.automation.rules + r.automation.expenses + r.automation.invoices : 0;
		toast(!r.imported ? (r.corrected ? t('bank.corrections', { n: r.corrected }) : r.identified ? t('bank.identified', { n: r.identified }) : t('bank.nothing_new')) : auto ? t('bank.imported_auto', { n: r.imported, auto }) : t('bank.imported', { n: r.imported }));
		filter(account, 'unmatched');
		loadOverview();
	}

	async function undoImport(i: BankImport) {
		if (!(await ask({ title: t('bank.undo_import'), body: i.filename ?? '', confirm: t('bank.undo_import'), danger: true }))) return;
		try {
			await del(`${api}/imports/${i.id}`);
			toast(t('bank.import_undone'));
			loadOverview();
			loadTxs();
		} catch (err) {
			toastError(err);
		}
	}

	// --- Bulk ---------------------------------------------------------------------------------
	async function acceptClear() {
		busy = true;
		try {
			const r = await post<{ matched: number }>(`${api}/accept-suggestions`, { account_id: selected || undefined });
			toast(t('bank.accepted', { n: r.matched }));
			loadOverview();
			loadTxs();
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function applyRules() {
		busy = true;
		try {
			const r = await post<{ rules: number; expenses: number; invoices: number; refused?: unknown[] }>(`${api}/rules/apply`);
			toast(t('bank.rules_applied', { rules: r.rules ?? 0, expenses: r.expenses ?? 0, invoices: r.invoices ?? 0 }));
			if (r.refused?.length) toast(t('bank.rules_refused', { n: r.refused.length }), 'err');
			loadOverview();
			loadTxs();
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	// --- Rules --------------------------------------------------------------------------------
	function openRules() {
		rulesOpen = true;
	}

	const ledgerName = (code?: string | null) => {
		const a = overview?.ledger_accounts.find((x) => x.code === code);
		return a ? `${a.code} · ${accountName(a)}` : (code ?? '');
	};

	// --- Reconcile ----------------------------------------------------------------------------
	function open(x: BankTx) {
		current = x;
		reconcileOpen = true;
	}

	function changed(x: BankTx) {
		txs = (txs ?? []).map((y) => (y.id === x.id ? x : y));
		current = x;
		loadOverview();
		if (x.status !== 'unmatched') next();
		loadTxs();
	}

	/** The next line still to reconcile after the current one (in list order). */
	async function next() {
		const list = txs ?? [];
		const i = list.findIndex((y) => y.id === current?.id);
		const after = [...list.slice(i + 1), ...list.slice(0, Math.max(i, 0))].find((y) => y.status === 'unmatched');
		if (after) current = after;
		else if (status === 'all' || status === 'unmatched') {
			const id = current?.id;
			try {
				const r = await get<Results>(`${api}/transactions?${bankPage(selected, 'unmatched', q, 1, 2)}`);
				if (!reconcileOpen || current?.id !== id) return;
				const other = r.items.find((y) => y.id !== id);
				if (other) current = other;
				else reconcileOpen = false;
			} catch (e) {
				toastError(e);
			}
		} else reconcileOpen = false;
	}

	const STATUSES: (BankStatus | 'all')[] = ['unmatched', 'matched', 'categorised', 'ignored', 'all'];
	const statusTone: Record<BankStatus, string> = { unmatched: 'warn', matched: 'ok', categorised: 'info', ignored: '' };
</script>

<svelte:head><title>{t('bank.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('bank.title')}</h1>
			<p class="muted small">{t('bank.sub')}</p>
		</div>
		{#if canWrite()}
			<div class="row">
				<a class="btn" href="/c/{cid}/bank/facilities"><Icon name="chart" size={18} />{t('tr.f_title')}</a>
				<button class="btn" onclick={openRules}><Icon name="sliders" size={18} />{t('bank.rules')}</button>
				<button class="btn" onclick={() => editAccount(null)}><Icon name="plus" size={18} />{t('bank.add_account')}</button>
				{#if active.length}<button class="btn primary" onclick={openImport}><Icon name="upload" size={18} />{t('bank.import')}</button>{/if}
			</div>
		{/if}
	</div>

	{#if overview}<BankFeeds {cid} onsynced={() => (loadOverview(), loadTxs())} />{/if}

	<div class="tabs views" role="tablist" aria-label={t('bank.title')}>
		<button role="tab" aria-selected={view === 'lines'} onclick={() => show('?')}>{t('chq.view_lines')}</button>
		<button role="tab" aria-selected={view === 'cheques'} onclick={() => show('?view=cheques')}>{t('chq.view_cheques')}</button>
	</div>

	{#if view === 'cheques'}
		<Cheques {cid} accounts={overview?.accounts ?? []} open={page.url.searchParams.get('cheque')} />
	{:else if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !overview}
		<div class="grid c3">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 140px"></div>{/each}</div>
	{:else if !overview.accounts.length}
		<section class="card empty">
			<h3>{t('bank.no_accounts')}</h3>
			<p>{t('bank.no_accounts_sub')}</p>
			{#if canWrite()}<button class="btn primary" style="margin-top: 16px" onclick={() => editAccount(null)}><Icon name="plus" size={18} />{t('bank.add_account')}</button>{/if}
		</section>
	{:else}
		{#if balances?.accounts.length}<BankTotals {cid} data={balances} compact />{/if}
		<div class="accounts">
			{#each overview.accounts as a, i (a.id)}
				{@const now = held.get(a.id)}
				<div class="card acc rise" class:on={selected === a.id} style="--i: {i}">
					<button type="button" class="pick" aria-pressed={selected === a.id} onclick={() => filter(selected === a.id ? '' : a.id, status)}>
						<span class="row between">
							<span class="strong ellipsis" dir="auto">{a.name}</span>
							{#if a.archived}
								<span class="badge">{t('bank.archived')}</span>
							{:else}
								<span class="badge {a.counts.unmatched ? 'warn' : 'ok'}">{a.counts.unmatched ? t('bank.to_reconcile', { n: a.counts.unmatched }) : t('bank.all_done')}</span>
							{/if}
						</span>
						<span class="small muted ellipsis" dir="auto">{[a.kind === 'card' ? t('bank.card_badge') : a.kind === 'clearing' ? t('mny.badge_clearing') : a.kind === 'cash' ? t('tr.cash_badge') : null, a.custodian, a.bank, a.iban ? `•••• ${a.iban.slice(-4)}` : null, t('bank.ledger_code', { code: a.ledger_code })].filter(Boolean).join(' · ')}</span>
						{#if a.kind === 'card'}
							<!-- A card's balance is negative while purchases are owed: shown as what is owed. -->
							<span class="balance"><Amount value={String(-Number(now?.balance ?? a.balance))} currency={a.currency} /></span>
							<span class="small muted">{t('bank.card_owed')}</span>
						{:else}
							<span class="balance"><Amount value={now?.balance ?? a.balance} currency={a.currency} /></span>
						{/if}
						<span class="small muted">
							{#if a.statement_balance && a.statement_balance !== a.balance}{t('bank.statement_balance', { amount: money(a.statement_balance, a.currency) })}{' · '}{/if}
							{#if a.last_date}{t('bank.last_line', { date: date(a.last_date) })}{:else if now?.from_books && a.kind !== 'cash'}{t('dash.bank_from_books')}{/if}
						</span>
						{#if now?.books && !equalDecimals(now.books, now.balance_aed)}
							<span class="small muted">{t('dash.bank_books', { amount: money(a.kind === 'card' ? String(-Number(now.books)) : now.books) })}</span>
						{/if}
						{#if a.comparison}<ProviderBalance balance={a.comparison} />{/if}
					</button>
					{#if canWrite()}<button type="button" class="btn ghost icon sm edit" aria-label={t('bank.edit_account')} onclick={() => editAccount(a)}><Icon name="edit" size={16} /></button>{/if}
				</div>
			{/each}
		</div>

		{#if chosen && !chosen.archived && canWrite()}
			<div class="row chosen">
				<span class="strong">{chosen.name}</span>
				<button class="btn sm" onclick={() => (entryOpen = true)}><Icon name="plus" size={16} />{t('tr.new_entry')}</button>
				{#if chosen.kind === 'clearing' && chosen.provider !== 'pos' && canWrite() && level('sales') !== 'none'}
					<button class="btn sm" onclick={() => chosen && payouts(chosen)}>{t('mny.payouts')}</button>
				{/if}
				{#if chosen.kind === 'cash'}
					<button class="btn sm" onclick={() => (countOpen = true)}><Icon name="check" size={16} />{t('tr.count')}</button>
				{:else if chosen.currency === 'AED' && level('accounting') !== 'none'}
					<!-- The statement lists ledger entries: the accounting area too (docs/BANK.md). -->
					<button class="btn sm" onclick={() => (statementOpen = true)}><Icon name="file" size={16} />{t('tr.rec_open')}</button>
				{/if}
			</div>
		{/if}

		{#if chosen?.provider?.startsWith('plugin:') && canWrite() && level('sales') !== 'none'}
			<p class="small muted">{t('mny.payout_hint')}</p>
		{/if}
		<div class="toolbar">
			<div class="tabs" role="tablist">
				{#each STATUSES as s (s)}
					<button role="tab" aria-selected={status === s} onclick={() => filter(selected, s)}>
						{tc('bank.status', s)}{#if s === 'unmatched' && unmatchedTotal}{' '}<span class="count">{unmatchedTotal}</span>{/if}
					</button>
				{/each}
			</div>
			<div class="row grow end">
				<input class="search" type="search" placeholder={t('bank.search')} aria-label={t('bank.search')} bind:value={q} oninput={() => (pageNo = 1)} />
				{#if canWrite() && status === 'unmatched'}
					<button class="btn" disabled={busy} onclick={applyRules}>{t('bank.apply_rules')}</button>
					<button class="btn primary" disabled={busy || !unmatchedTotal} onclick={acceptClear}><Icon name="check" size={18} />{t('bank.accept_clear')}</button>
				{/if}
			</div>
		</div>

		<section class="card flush" aria-live="polite">
			{#if !txs || (stale && !txs.length)}
				<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 48px"></div>{/each}</div>
			{:else if !txs.length}
				<div class="empty"><h3>{t('bank.empty')}</h3><p>{chosen?.kind === 'cash' ? t('tr.float_empty') : t('bank.empty_sub')}</p></div>
			{:else}
				<ul class="list" class:stale inert={stale} aria-busy={stale}>
					{#each txs as x (x.id)}
						{@const a = accountsById.get(x.account_id)}
						<li>
							<button type="button" class="list-item line" onclick={() => open(x)}>
								<span class="when small muted">{date(x.date)}</span>
								<span class="grow stack tiny">
									<span class="desc" dir="auto">{x.description || '—'}</span>
									<span class="small muted ellipsis" dir="auto">
										{[!selected && a ? a.name : null, x.counterparty, x.reference].filter(Boolean).join(' · ')}
										{#if x.status === 'matched'}· {x.links.map((l) => l.label).join(', ')}{:else if x.status === 'categorised'}· {ledgerName(x.account)}{/if}
									</span>
								</span>
								{#if x.provisional}<span class="badge info notified" title={t('bn.provisional_hint')}>{t('bn.provisional')}</span>{/if}
								<span class="badge {statusTone[x.status]}">{tc('bank.status', x.status)}{#if x.by}{' · '}{tc('bank.by', x.by)}{/if}</span>
								<span class="num amt" class:in={Number(x.amount) > 0}><Amount value={x.amount} currency={a?.currency ?? 'AED'} signed /></span>
							</button>
						</li>
					{/each}
				</ul>
				<Pager {total} bind:page={pageNo} bind:size storageKey={SIZE_KEY} />
			{/if}
		</section>

		{#if imports.length && canWrite()}
			<details class="imports">
				<summary class="small muted">{t('bank.imports')}</summary>
				<ul class="list">
					{#each imports.slice(0, 20) as i (i.id)}
						<li class="row between imp">
							<span class="small">{t('bank.import_line', { file: i.filename || tc('bank.format', i.format), n: i.lines, date: date(i.created_at) })} · {accountsById.get(i.account_id)?.name ?? ''}</span>
							<button class="btn sm ghost danger" disabled={i.reconciled > 0} onclick={() => undoImport(i)}>{t('bank.undo_import')}</button>
						</li>
					{/each}
				</ul>
			</details>
		{/if}
	{/if}
</div>

<Modal bind:open={accountOpen} title={editing ? t('bank.edit_account') : t('bank.add_account')}>
	<form class="stack" onsubmit={saveAccount} novalidate>
		<Field id="ba-name" label={t('bank.account_name')} bind:value={form.name} error={formErrors.name} maxlength={100} />
		{#if !editing}
			<Picker
				id="ba-kind"
				label={t('bank.acct_kind')}
				bind:value={form.kind}
				options={[
					{ value: 'bank', label: t('bank.acct_bank'), hint: t('bank.acct_bank_hint') },
					{ value: 'card', label: t('bank.acct_card'), hint: t('bank.acct_card_hint') },
					{ value: 'cash', label: t('tr.acct_cash'), hint: t('tr.acct_cash_hint') },
					...(isAdmin() ? [{ value: 'clearing', label: t('mny.acct_clearing'), hint: t('mny.acct_clearing_hint') }] : [])
				]}
				error={formErrors.kind}
			/>
		{:else if editing.kind === 'card'}
			<p class="small muted">{t('bank.card_pay_hint')}</p>
		{/if}
		{#if form.kind === 'clearing'}
			<div class="grid c2">
				<Field
					id="ba-provider"
					label={t('mny.provider')}
					bind:value={form.provider}
					disabled={!!editing}
					options={[
						{ value: 'stripe', label: t('mny.provider.stripe') },
						{ value: 'pos', label: t('mny.provider.pos') },
						...plugins.map((p) => ({ value: `plugin:${p.install}`, label: t('mny.provider.plugin', { name: p.name }) })),
						...(editing?.provider?.startsWith('plugin:') && !plugins.some((p) => `plugin:${p.install}` === editing?.provider) ? [{ value: editing.provider, label: editing.provider }] : [])
					]}
					error={formErrors.provider}
				/>
				<Field
					id="ba-fee-vat"
					label={t('mny.fee_vat')}
					bind:value={form.fee_vat}
					options={(['reverse_charge', 'standard'] as const).map((v) => ({ value: v, label: t(`mny.fee_vat.${v}`) }))}
					error={formErrors.fee_vat}
				/>
			</div>
			<p class="small muted">{t('mny.fee_vat_hint')}</p>
			{#if form.fee_vat === 'standard'}
				<label class="row"><input type="checkbox" bind:checked={form.fee_tax_invoice} />{t('mny.fee_tax_invoice')}</label>
			{/if}
		{/if}
		{#if form.kind === 'cash'}
			<Field id="ba-custodian" label={t('tr.custodian')} bind:value={form.custodian} optional maxlength={100} hint={t('tr.custodian_hint')} error={formErrors.custodian} />
		{/if}
		<div class="grid c2">
			{#if form.kind !== 'cash'}<Field id="ba-bank" label={t('bank.bank_name')} bind:value={form.bank} optional error={formErrors.bank} />{/if}
			{#if form.kind === 'bank'}
				<Field id="ba-iban" label={t('bank.iban')} bind:value={form.iban} optional dir="ltr" error={formErrors.iban} />
				<Field id="ba-bic" label={t('bank.bic')} bind:value={form.bic} optional dir="ltr" hint={t('bank.bic_hint')} error={formErrors.bic} />
			{/if}
			{#if form.kind !== 'cash'}<Field id="ba-currency" label={t('bank.currency')} bind:value={form.currency} options={CURRENCIES.map((c) => ({ value: c, label: c }))} error={formErrors.currency} />{/if}
			{#if form.currency !== 'AED'}
				<FxRate {cid} id="ba-rate" label={t('bank.rate', { currency: form.currency })} currency={form.currency} date={form.opening_date} vat={false} bind:value={form.exchange_rate} error={formErrors.exchange_rate} />
			{/if}
			{#if form.kind !== 'cash'}<Field id="ba-ob" field="opening_balance" label={t(form.kind === 'card' ? 'bank.opening_owed' : 'bank.opening_balance')} bind:value={form.opening_balance} decimal inputmode={form.kind === 'bank' ? undefined : 'decimal'} dir="ltr" error={formErrors.opening_balance} />{/if}
			{#if form.kind === 'clearing'}
				<Field id="ba-od" field="opening_date" label={t('mny.since')} type="date" bind:value={form.opening_date} hint={t('mny.since_hint')} error={formErrors.opening_date} />
			{:else}
				<Field id="ba-od" field="opening_date" label={t('bank.opening_date')} type="date" bind:value={form.opening_date} optional error={formErrors.opening_date} />
			{/if}
		</div>
		{#if editing}<p class="small muted">{t('bank.ledger_code', { code: editing.ledger_code })}</p>{/if}
		<div class="row between">
			{#if editing && isAdmin()}
				<div class="row">
					<button type="button" class="btn danger" onclick={deleteAccount}><Icon name="trash" size={18} />{t('common.delete')}</button>
					<button type="button" class="btn ghost" onclick={() => archiveAccount(!editing?.archived)}>{t(editing.archived ? 'bank.unarchive' : 'bank.archive')}</button>
				</div>
			{:else}<span></span>{/if}
			<div class="row">
				<button type="button" class="btn ghost" onclick={() => (accountOpen = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy}>{t('common.save')}</button>
			</div>
		</div>
	</form>
</Modal>

<Modal bind:open={importOpen} title={t('bank.import')} wide>
	{#key importKey}
		{#if overview}
			<BankImportWizard {cid} accounts={active} accountId={active.some((a) => a.id === selected) ? selected : ''} onimported={imported} oncancel={() => (importOpen = false)} />
		{/if}
	{/key}
</Modal>

<Modal bind:open={rulesOpen} title={t('bank.rules')} wide>
	{#if overview && rulesOpen}<BankRules {cid} {overview} />{/if}
</Modal>

<Modal bind:open={entryOpen} title={t('tr.new_entry')}>
	{#if chosen && overview && entryOpen}
		<BankEntry
			{cid}
			account={chosen}
			accounts={overview.accounts}
			ledger={overview.ledger_accounts}
			onsaved={() => ((entryOpen = false), toast(t('tr.entry_saved')), loadOverview(), loadTxs())}
			oncancel={() => (entryOpen = false)}
		/>
	{/if}
</Modal>

<Modal bind:open={countOpen} title={t('tr.count')}>
	{#if chosen && countOpen}<CashCount {cid} account={chosen} ondone={() => ((countOpen = false), loadOverview(), loadTxs())} />{/if}
</Modal>

<Modal bind:open={statementOpen} title={t('tr.rec_title')} wide>
	{#if chosen && statementOpen}<BankStatement {cid} account={chosen} />{/if}
</Modal>

<Modal bind:open={reconcileOpen} title={t('bank.reconcile')} wide>
	{#if current && overview}
		{@const a = accountsById.get(current.account_id)}
		{#if a}
			<div class="row end"><PluginActions {cid} context="bank_line" recordId={current.id} /></div>
			{#key current.id + current.status}
				<BankReconcile {cid} tx={current} account={a} ledger={overview.ledger_accounts} {aiEnabled} onchange={changed} onnext={next} />
			{/key}
		{/if}
	{/if}
</Modal>

<style>
	.stale {
		opacity: 0.5;
	}
	.accounts {
		display: grid;
		gap: var(--s2);
		grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
		margin-block-end: var(--s3);
	}
	.acc {
		position: relative;
		padding: 0;
		transition: transform 0.3s var(--spring), border-color 0.2s var(--ease);
	}
	.acc:hover {
		transform: translateY(-2px);
	}
	.acc.on {
		border-color: var(--accent);
		box-shadow: 0 0 0 1px var(--accent);
	}
	.pick {
		display: flex;
		flex-direction: column;
		gap: 6px;
		width: 100%;
		padding: var(--s3);
		border: 0;
		border-radius: inherit;
		background: none;
		color: inherit;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.edit {
		position: absolute;
		inset-block-end: 12px;
		inset-inline-end: 12px;
	}
	.balance {
		font-size: clamp(1.5rem, 1.2rem + 1vw, 2rem);
		margin-block-start: 6px;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.toolbar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--s1) var(--s2);
		margin-block-end: var(--s2);
	}
	.toolbar .tabs {
		margin: 0;
	}
	.count {
		display: inline-grid;
		place-items: center;
		min-width: 20px;
		height: 20px;
		padding: 0 6px;
		margin-inline-start: 4px;
		border-radius: 999px;
		background: var(--warn-soft);
		color: var(--warn);
		font-size: 0.75rem;
	}
	.search {
		width: min(260px, 100%);
		min-height: 40px;
		border-radius: 999px;
	}
	.line {
		width: 100%;
		background: none;
		border: 0;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.when {
		width: 96px;
		flex: none;
	}
	.stack.tiny {
		gap: 2px;
		min-width: 0;
	}
	.desc {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.amt {
		min-width: 120px;
		font-weight: 600;
	}
	.in {
		color: var(--ok);
	}
	.imports {
		margin-block-start: var(--s3);
	}
	.imports summary {
		cursor: pointer;
		margin-block-end: var(--s1);
	}
	.imp {
		padding: 10px 0;
		flex-wrap: nowrap;
	}
	.chosen {
		gap: 8px;
		margin-block-end: var(--s2);
		flex-wrap: wrap;
	}
	@media (max-width: 639px) {
		.when {
			display: none;
		}
		.line .badge:not(.notified) {
			display: none;
		}
		.amt {
			min-width: 0;
			flex: none;
		}
		.search {
			width: 100%;
		}
	}
</style>
