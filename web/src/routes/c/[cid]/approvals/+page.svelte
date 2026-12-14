<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post, put } from '#lib/api.ts';
	import { errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { ApprovalQueue, ApprovalSettings, QueuedExpense } from '#lib/purchasing.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import History from '#lib/components/History.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}`);
	let q = $state<ApprovalQueue | null>(null);
	let error = $state('');
	let rules = $state<{ enabled: boolean; threshold_aed: string }>({ enabled: false, threshold_aed: '' });
	let ruleErrs = $state<Record<string, string>>({});
	let busy = $state('');

	async function load() {
		try {
			q = await get<ApprovalQueue>(`${base}/expense-approvals`);
			rules = { enabled: q.settings.enabled, threshold_aed: q.settings.threshold_aed ?? '' };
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
				enabled: rules.enabled,
				threshold_aed: rules.threshold_aed.trim() || null
			});
			if (q) q.settings = s;
			toast(t('apr.saved'));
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
			toastError(e);
		} finally {
			busy = '';
		}
	}

	let rejecting = $state<QueuedExpense | null>(null);
	let rejectOpen = $state(false);
	let reason = $state('');
	let reasonErr = $state('');
	function startReject(x: QueuedExpense) {
		rejecting = x;
		reason = '';
		reasonErr = '';
		rejectOpen = true;
	}
	async function reject(e: SubmitEvent) {
		e.preventDefault();
		if (!rejecting) return;
		busy = rejecting.id;
		try {
			await post(`${base}/expenses/${rejecting.id}/reject`, { comment: reason, updated_at: rejecting.updated_at });
			rejectOpen = false;
			toast(t('apr.rejected_toast'));
			await load();
		} catch (err) {
			reasonErr = fieldErrors(err).comment ?? '';
			toastError(err);
		} finally {
			busy = '';
		}
	}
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

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('apr.title')}</h1>
			<p class="muted small">{t('apr.intro')}</p>
		</div>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !q}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 120px"></div>{/each}</div>
	{:else}
		<div class="layout">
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
			{/if}
		</div>
	{/if}
</div>

<Modal bind:open={rejectOpen} title={t('apr.reject_title')}>
	<form class="stack" onsubmit={reject} novalidate>
		{#if rejecting}<p class="small muted">{rejecting.supplier_name} · {money(rejecting.totals.total_aed)}</p>{/if}
		<Field id="apr-reason" label={t('apr.reject_reason')} type="textarea" rows={3} bind:value={reason} error={reasonErr} />
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (rejectOpen = false)}>{t('common.cancel')}</button>
			<button class="btn danger" type="submit" disabled={!!busy}>{t('apr.reject')}</button>
		</div>
	</form>
</Modal>

<style>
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
