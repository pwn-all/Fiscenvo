<script lang="ts">
	import Icon from '#lib/components/Icon.svelte';
	import PayrollLeftOut from '#lib/components/PayrollLeftOut.svelte';
	// Accounting: reports, journal, chart of accounts, fixed assets and the accounting basis.
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import Leases from '#lib/components/ledger/Leases.svelte';
	import { get, put } from '#lib/api.ts';
	import { errorText, isAdmin, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Account, LedgerSettings } from '#lib/ledger.ts';
	import Reports from '#lib/components/ledger/Reports.svelte';
	import Journal from '#lib/components/ledger/Journal.svelte';
	import Accounts from '#lib/components/ledger/Accounts.svelte';
	import FixedAssets from '#lib/components/ledger/FixedAssets.svelte';
	import CloseBooks from '#lib/components/ledger/CloseBooks.svelte';
	import AdjustingEntries from '#lib/components/ledger/AdjustingEntries.svelte';
	import FxRevaluation from '#lib/components/ledger/FxRevaluation.svelte';
	import History from '#lib/components/History.svelte';
	import Budgets from '#lib/components/ledger/Budgets.svelte';
	import CustomReports from '#lib/components/CustomReports.svelte';
	import CloseChecklist from '#lib/components/ledger/CloseChecklist.svelte';
	import Dimensions from '#lib/components/ledger/Dimensions.svelte';

	type Tab = 'reports' | 'custom' | 'budgets' | 'journal' | 'accounts' | 'assets' | 'leases' | 'close' | 'settings';
	const TABS: Tab[] = ['reports', 'custom', 'budgets', 'journal', 'accounts', 'assets', 'leases', 'close', 'settings'];
	const cid = $derived(page.params.cid!);
	// The address names the tab: a check of the close opens another one, and leaving unsaved tasks asks first.
	const named = $derived(page.url.searchParams.get('tab') as Tab);
	const tab = $derived<Tab>(TABS.includes(named) ? named : 'reports');
	const show = (x: Tab) => goto(`?tab=${x}`, { replace: true, reset: false });
	let settings = $state<LedgerSettings | null>(null);
	let accounts = $state<Account[]>([]);
	let error = $state('');

	async function load(id: string) {
		try {
			[settings, accounts] = await Promise.all([get<LedgerSettings>(`/api/companies/${id}/ledger/settings`), get<Account[]>(`/api/companies/${id}/ledger/accounts`)]);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});
	async function framework(e: Event) {
		const box = e.currentTarget as HTMLInputElement;
		try { await put(`/api/companies/${cid}/ledger/settings`, { framework: box.checked ? 'ifrs' : 'sme' }); await load(cid); }
		catch (e) { box.checked = !box.checked; toastError(e); }
	}
</script>

<svelte:head><title>{t('lg.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('lg.title')}</h1>
			<p class="muted small">{t('lg.subtitle')}</p>
		</div>
		<a class="btn" href="/c/{cid}/reports/forecast"><Icon name="chart" size={18} />{t('fc.title')}</a>
	</div>
	<PayrollLeftOut />
	<div class="tabs" role="tablist">
		{#each TABS.filter(x=>x!=='leases'||settings?.framework==='ifrs') as x (x)}
			<button role="tab" aria-selected={tab === x} onclick={() => show(x)}>{t(`lg.tab.${x}`)}</button>
		{/each}
	</div>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !settings}
		<div class="skeleton" style="height: 320px"></div>
	{:else if tab === 'reports'}
		<Reports {cid} {accounts} basis={settings.basis} yearStart={settings.financial_year.start} />
	{:else if tab === 'custom'}
		<CustomReports {cid} />
	{:else if tab === 'budgets'}
		<Budgets {cid} {accounts} basis={settings.basis} yearStart={settings.financial_year.start} starts={settings.budget_starts} />
	{:else if tab === 'close'}
		<CloseChecklist {cid} onchange={() => load(cid)} />
	{:else if tab === 'journal'}
		<Journal {cid} {accounts} yearStart={settings.financial_year.start} />
	{:else if tab === 'accounts' || tab === 'settings'}
		<Accounts {cid} {accounts} basis={settings.basis} limit={settings.cash_basis_limit} mode={tab === 'accounts' ? 'chart' : 'settings'} onchange={() => load(cid)} />
		{#if tab === 'settings'}
			<section class="card stack">
				<label class="check"><input type="checkbox" checked={settings.framework==='ifrs'} disabled={!isAdmin()} onchange={framework}/><span>{t('fa.ifrs')}</span></label>
				<p class="small muted">{t('fa.framework')}</p>
			</section>
			<Dimensions {cid} />
			<CloseBooks {cid} closed={settings.books_closed_until} onchange={() => load(cid)} />
			<FxRevaluation {cid} />
			<AdjustingEntries {cid} on={settings.adjusting_entries_only} onchange={() => load(cid)} />
		{/if}
		{#key settings}<History {cid} kind="ledger_settings" id={cid} />{/key}
	{:else if tab==='leases' && settings.framework==='ifrs'}
		<Leases {cid}/>
	{:else}
		<FixedAssets {cid} {accounts} adjusting={settings.adjusting_entries_only} yearStart={settings.financial_year.start} />
	{/if}
</div>
