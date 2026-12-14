<script lang="ts">
	// Accounting: reports, journal, chart of accounts, fixed assets and the accounting basis.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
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

	type Tab = 'reports' | 'custom' | 'budgets' | 'journal' | 'accounts' | 'assets' | 'close' | 'settings';
	const TABS: Tab[] = ['reports', 'custom', 'budgets', 'journal', 'accounts', 'assets', 'close', 'settings'];
	const cid = $derived(page.params.cid!);
	let tab = $state<Tab>(TABS.includes(page.url.searchParams.get('tab') as Tab) ? (page.url.searchParams.get('tab') as Tab) : 'reports');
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
</script>

<svelte:head><title>{t('lg.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('lg.title')}</h1>
			<p class="muted small">{t('lg.subtitle')}</p>
		</div>
	</div>
	<div class="tabs" role="tablist">
		{#each TABS as x (x)}
			<button role="tab" aria-selected={tab === x} onclick={() => (tab = x)}>{t(`lg.tab.${x}`)}</button>
		{/each}
	</div>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !settings}
		<div class="skeleton" style="height: 320px"></div>
	{:else if tab === 'reports'}
		<Reports {cid} {accounts} basis={settings.basis} />
	{:else if tab === 'custom'}
		<CustomReports {cid} />
	{:else if tab === 'budgets'}
		<Budgets {cid} {accounts} basis={settings.basis} />
	{:else if tab === 'close'}
		<CloseChecklist {cid} onchange={() => load(cid)} />
	{:else if tab === 'journal'}
		<Journal {cid} {accounts} />
	{:else if tab === 'accounts' || tab === 'settings'}
		<Accounts {cid} {accounts} basis={settings.basis} limit={settings.cash_basis_limit} mode={tab === 'accounts' ? 'chart' : 'settings'} onchange={() => load(cid)} />
		{#if tab === 'settings'}
			<CloseBooks {cid} closed={settings.books_closed_until} onchange={() => load(cid)} />
			<FxRevaluation {cid} />
			<AdjustingEntries {cid} on={settings.adjusting_entries_only} onchange={() => load(cid)} />
		{/if}
		{#key settings}<History {cid} kind="ledger_settings" id={cid} />{/key}
	{:else}
		<FixedAssets {cid} {accounts} adjusting={settings.adjusting_entries_only} />
	{/if}
</div>
