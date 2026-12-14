<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { app, canWrite, errorText, isAdmin } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { FilingsOverview } from '#lib/types.ts';
	import FilingRow from '#lib/components/FilingRow.svelte';
	import Notices from '#lib/components/Notices.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import FafExport from '#lib/components/FafExport.svelte';
	import ReturnFileCheck from '#lib/components/ReturnFileCheck.svelte';
	import RelatedParties from '#lib/components/RelatedParties.svelte';
	import ExciseSettings from '#lib/components/ExciseSettings.svelte';
	import ExciseStamps from '#lib/components/ExciseStamps.svelte';
	import type { ExciseProfile } from '#lib/excise.ts';
	import TaxAccount from '#lib/components/TaxAccount.svelte';
	import DisclosureList from '#lib/components/DisclosureList.svelte';
	import TaxArchive from '#lib/components/TaxArchive.svelte';
	import RegistrationCard from '#lib/components/RegistrationCard.svelte';

	const cid = $derived(page.params.cid!);
	let data = $state<FilingsOverview | null>(null);
	let error = $state('');
	const TABS = ['returns', 'account', 'disclosures', 'archive', 'related', 'excise'] as const;
	let tab = $state<(typeof TABS)[number]>(TABS.find((x) => x === page.url.searchParams.get('tab')) ?? 'returns');
	let excise = $state<ExciseProfile | null>(null);
	const multi = $derived((app.me?.companies.filter((c) => c.role === 'owner').length ?? 0) >= 2);

	$effect(() => {
		const id = cid;
		untrack(async () => {
			data = null;
			error = '';
			try {
				data = await get<FilingsOverview>(`/api/companies/${id}/filings`);
				excise = await get<ExciseProfile>(`/api/companies/${id}/excise/settings`).catch(() => null);
			} catch (e) {
				error = errorText(e);
			}
		});
	});
</script>

<svelte:head><title>{t('tx.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('tx.title')}</h1>
			<p class="muted small">{t('tx.sub')}</p>
		</div>
		<div class="row">
			{#if multi}<a class="btn" href="/c/{cid}/tax/group"><Icon name="building" size={18} />{t('tx.tax_group')}</a>{/if}
			<a class="btn" href="/c/{cid}/reports/vat"><Icon name="chart" size={18} />{t('tx.vat_summary')}</a>
			<a class="btn" href="/c/{cid}/reports/cash"><Icon name="chart" size={18} />{t('cash.title')}</a>
			<a class="btn" href="/c/{cid}/reports/vat-registers"><Icon name="file" size={18} />{t('vreg.title')}</a>
		</div>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !data}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 160px"></div>{/each}</div>
	{:else}
		<div class="stack loose">
			<Notices notices={data.notices ?? []} {cid} />
			<div class="tabs seg" role="tablist" aria-label={t('tx.title')}>
				<button role="tab" aria-selected={tab === 'returns'} onclick={() => (tab = 'returns')}>{t('tx.tab_returns')}</button>
				<button role="tab" aria-selected={tab === 'account'} onclick={() => (tab = 'account')}>{t('tx.tab_account')}</button>
				<button role="tab" aria-selected={tab === 'disclosures'} onclick={() => (tab = 'disclosures')}>{t('tx.tab_disclosures')}</button>
				<!-- The archive holds the audit trail: owners and admins only (docs/FILES.md "Tax archive"). -->
				{#if isAdmin()}<button role="tab" aria-selected={tab === 'archive'} onclick={() => (tab = 'archive')}>{t('tx.tab_archive')}</button>{/if}
				{#if data.configured}<button role="tab" aria-selected={tab === 'related'} onclick={() => (tab = 'related')}>{t('tx.tab_related')}</button>{/if}
				<button role="tab" aria-selected={tab === 'excise'} onclick={() => (tab = 'excise')}>{t('tx.tab_excise')}</button>
			</div>
			{#if tab === 'account'}
				<TaxAccount {cid} />
			{:else if tab === 'disclosures'}
				<DisclosureList {cid} />
			{:else if tab === 'archive'}
				<TaxArchive {cid} />
			{:else if tab === 'excise'}
				{#if excise}
					<ExciseSettings {cid} bind:profile={excise} />
					{#if excise.registered}<ExciseStamps {cid} />{/if}
				{/if}
			{:else if !data.configured}
				<section class="card stack">
					<div class="row"><Icon name="settings" size={22} /><h2>{t('tx.setup_title')}</h2></div>
					<p>{t('tx.setup_body')}</p>
					<div><a class="btn primary" href="/c/{cid}/settings?tab=tax">{t('tx.setup_cta')}</a></div>
				</section>
				{@render exciseReturns()}
			{:else if tab === 'related'}
				<RelatedParties {cid} periods={data.ct} />
			{:else}
				{#each [{ title: t('tx.vat_returns'), items: data.vat }, { title: t('tx.ct_returns'), items: data.ct }] as s (s.title)}
					<section class="card flush">
						<div class="card-title pad"><h2>{s.title}</h2></div>
						{#if s.items.length}
							<ul class="list">
								{#each s.items as f (f.kind + f.period_start)}<li><FilingRow {cid} {f} /></li>{/each}
							</ul>
						{:else}
							<p class="muted pad-b">{t('tx.none')}</p>
						{/if}
					</section>
				{/each}
				{@render exciseReturns()}
				{#if data.registration}<RegistrationCard r={data.registration} />{/if}
				{#if canWrite()}<FafExport {cid} excise={!!excise?.registered} />{/if}
				<ReturnFileCheck {cid} />
			{/if}
		</div>
	{/if}
</div>

{#snippet exciseReturns()}
	{#if data?.excise?.length}
		<section class="card flush">
			<div class="card-title pad"><h2>{t('tx.excise_returns')}</h2></div>
			<ul class="list">
				{#each data.excise as f (f.kind + f.period_start)}<li><FilingRow {cid} {f} /></li>{/each}
			</ul>
		</section>
	{/if}
{/snippet}

<style>
	.pad {
		padding: var(--s2) var(--s2) 0;
		margin-block-end: var(--s1);
	}
	.pad-b {
		padding: 0 var(--s2) var(--s2);
	}
	@media (min-width: 640px) {
		.pad {
			padding: var(--s3) var(--s3) 0;
		}
		.pad-b {
			padding: 0 var(--s3) var(--s3);
		}
	}
</style>
