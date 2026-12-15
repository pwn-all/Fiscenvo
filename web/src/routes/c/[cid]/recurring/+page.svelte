<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post } from '#lib/api.ts';
	import { canWrite, errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { RecurringSummary } from '#lib/sales.ts';
	import Icon from '#lib/components/Icon.svelte';
	import ReceivablesSettings from '#lib/components/ReceivablesSettings.svelte';
	import RecurringSchedules from '#lib/components/RecurringSchedules.svelte';

	const cid = $derived(page.params.cid!);
	// Invoices (Sales), bills (Purchases) and journals (Accounting) repeat alike (B090).
	type Kind = 'invoice' | 'bill' | 'journal';
	const asked = page.url.searchParams.get('kind');
	let kind = $state<Kind>(asked === 'bill' || asked === 'journal' ? asked : 'invoice');
	let items = $state<RecurringSummary[] | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);

	async function load(id: string) {
		try {
			items = await get<RecurringSummary[]>(`/api/companies/${id}/recurring`);
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		const id = cid;
		if (kind !== 'invoice') return;
		untrack(() => {
			items = null;
			load(id);
		});
	});

	async function runNow() {
		busy = 'run';
		try {
			const r = await post<{ sales?: { recurring?: { created: number } } }>(`/api/companies/${cid}/automation/run`);
			toast(t('rec.ran', { n: r.sales?.recurring?.created ?? 0 }));
			await load(cid);
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	const phase = (r: RecurringSummary) => (r.last_error ? 'attention' : r.paused ? 'paused' : r.next_run ? 'active' : 'ended');
	const stateClass: Record<string, string> = { attention: 'danger', paused: 'warn', active: 'ok', ended: '' };
	const stateLabel = (s: string) => t(s === 'attention' ? 'rec.attention' : s === 'paused' ? 'rec.paused' : s === 'active' ? 'rec.active' : 'rec.ended');
	const repeats = (r: RecurringSummary) => tc('recf', r.frequency) + (r.interval > 1 ? ` · ${t('rec.every_n', { n: r.interval })}` : '');
	const href = (r: RecurringSummary) => `/c/${cid}/recurring/${r.id}`;
</script>

<svelte:head><title>{t('rec.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			{#if kind === 'invoice'}<a href="/c/{cid}/quotes" class="small"><span class="back-arrow">←</span> {t('sq.title')}</a>{/if}
			<h1>{kind === 'invoice' ? t('rec.title') : kind === 'bill' ? t('wf.rec.title_bills') : t('wf.rec.title_journals')}</h1>
			{#if kind === 'invoice'}<p class="muted small">{t('rec.intro')}</p>{/if}
		</div>
		{#if canWrite() && kind === 'invoice'}
			<div class="row">
				<a class="btn" href="/c/{cid}/reports/subscriptions"><Icon name="chart" size={18} />{t('sub.report_title')}</a>
				<button class="btn" onclick={runNow} disabled={!!busy}><Icon name="refresh" size={18} />{t('rec.run_now')}</button>
				<a class="btn primary" href="/c/{cid}/recurring/new"><Icon name="plus" size={18} />{t('rec.new')}</a>
			</div>
		{/if}
	</div>

	<div class="tabs" role="tablist">
		{#each ['invoice', 'bill', 'journal'] as const as k (k)}
			<button role="tab" aria-selected={kind === k} onclick={() => (kind = k)}>{t(k === 'invoice' ? 'wf.rec.invoices' : k === 'bill' ? 'wf.rec.bills' : 'wf.rec.journals')}</button>
		{/each}
	</div>

	{#if kind !== 'invoice'}
		{#key kind}<RecurringSchedules {cid} {kind} />{/key}
	{:else}
	<div class="stack loose">
		<section class="card flush" aria-live="polite">
			{#if error}
				<div class="alert danger" role="alert">{error}</div>
			{:else if !items}
				<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
			{:else if items.length}
				<ul class="list">
					{#each items as r (r.id)}
						<li>
							<a class="list-item" href={href(r)}>
								<div class="grow stack tight">
									<div class="row between">
										<span class="strong">{r.name}</span>
										<span class="num strong">{money(r.total, r.currency)}</span>
									</div>
									<div class="row between small muted">
										<span>{repeats(r)}{r.next_run ? ` · ${t('rec.next')}: ${date(r.next_run)}` : ''} · {t('rec.runs', { n: r.runs })}</span>
										<span class="row">
											{#if r.auto_send}<span class="badge info"><Icon name="send" size={12} /></span>{/if}
											<span class="badge {stateClass[phase(r)]}">{stateLabel(phase(r))}</span>
										</span>
									</div>
								</div>
								<Icon name="chevron" size={18} />
							</a>
						</li>
					{/each}
				</ul>
			{:else}
				<div class="empty">
					<h3>{t('rec.empty')}</h3>
					<p>{t('rec.empty_sub')}</p>
					{#if canWrite()}<a class="btn primary" style="margin-top: 16px" href="/c/{cid}/recurring/new"><Icon name="plus" size={18} />{t('rec.new')}</a>{/if}
				</div>
			{/if}
		</section>

		<ReceivablesSettings {cid} />
	</div>
	{/if}
</div>

<style>
	.tabs {
		margin-block-end: var(--s2);
	}
</style>
