<script lang="ts">
	// CRM → Campaigns: AI outreach campaigns with their results, and the approvals queue (drafts that wait
	// for a person in approve mode: edit, approve or skip).
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiError, get, post } from '#lib/api.ts';
	import { canWrite, errorText, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import type { AgentStatus, Campaign, Message } from '#lib/outreach.ts';
	import CampaignForm from '#lib/components/CampaignForm.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Tab = 'campaigns' | 'approvals';
	const cid = $derived(page.params.cid!);
	let tab = $state<Tab>(page.url.searchParams.get('tab') === 'approvals' ? 'approvals' : 'campaigns');
	let campaigns = $state<Campaign[] | null>(null);
	let drafts = $state<Message[] | null>(null);
	let agent = $state<AgentStatus | null>(null);
	let error = $state('');
	let creating = $state(false);
	let running = $state(false);
	let edits = $state<Record<string, { subject: string; body: string }>>({});
	let deciding = $state('');

	async function load() {
		try {
			const [cs, ds] = await Promise.all([
				get<Campaign[]>(`/api/companies/${cid}/outreach/campaigns`),
				get<Message[]>(`/api/companies/${cid}/outreach/approvals`)
			]);
			// The editable copies first: the queue renders as soon as `drafts` is set.
			edits = Object.fromEntries(ds.map((m) => [m.id, { subject: m.subject ?? '', body: m.body }]));
			campaigns = cs;
			drafts = ds;
			if (isAdmin()) agent = await get<AgentStatus>(`/api/companies/${cid}/outreach/agent`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		void cid;
		untrack(load);
	});

	async function runNow() {
		running = true;
		try {
			const r = await post<{ replies: number; steps: number }>(`/api/companies/${cid}/outreach/run`);
			toast(t('out.ran', { replies: r.replies, steps: r.steps }));
			await load();
		} catch (e) {
			toastError(e);
		} finally {
			running = false;
		}
	}

	async function decide(m: Message, approve: boolean) {
		deciding = m.id;
		try {
			const url = `/api/companies/${cid}/outreach/messages/${m.id}/${approve ? 'approve' : 'skip'}`;
			const e = edits[m.id];
			await post(url, approve && m.channel === 'email' ? { subject: e.subject, body: e.body === m.body ? null : e.body } : {});
			toast(t(approve ? 'out.approved' : 'out.skipped'));
			await load();
		} catch (e) {
			toastError(e);
			// Out of date or decided elsewhere (409): the queue on screen is stale.
			if (e instanceof ApiError && e.status === 409) await load();
		} finally {
			deciding = '';
		}
	}

	function created(c: Campaign) {
		creating = false;
		toast(t('out.saved'));
		goto(`/c/${cid}/crm/campaigns/${c.id}`);
	}

	const badge = (s: Campaign['status']) => (s === 'active' ? 'ok' : s === 'paused' ? 'warn' : '');
</script>

<svelte:head><title>{t('out.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<a class="small back" href="/c/{cid}/crm"><Icon name="chevron" size={16} />{t('out.back')}</a>
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('out.title')}</h1>
			<p class="muted small">{t('out.sub')}</p>
		</div>
		<div class="row">
			{#if isAdmin()}
				<button class="btn" onclick={runNow} disabled={running}><Icon name="refresh" size={18} />{running ? t('common.loading') : t('out.run_now')}</button>
				<button class="btn primary" onclick={() => (creating = true)}><Icon name="plus" size={18} />{t('out.new')}</button>
			{/if}
		</div>
	</div>

	{#if agent && !agent.enabled}
		<div class="alert row between wrap">
			<span>{t('out.need_agent')}</span>
			<a class="btn" href="/c/{cid}/settings?tab=email">{t('out.need_agent_link')}</a>
		</div>
	{:else if agent && !agent.mailbox}
		<div class="alert">{t('out.no_mailbox')}</div>
	{/if}

	<div class="row filters">
		<div class="tabs seg" role="tablist" aria-label={t('out.title')}>
			<button role="tab" aria-selected={tab === 'campaigns'} onclick={() => (tab = 'campaigns')}>{t('out.tab_campaigns')}</button>
			<button role="tab" aria-selected={tab === 'approvals'} onclick={() => (tab = 'approvals')}>
				{t('out.tab_approvals')}{#if drafts?.length}<span class="count">{drafts.length}</span>{/if}
			</button>
		</div>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !campaigns || !drafts}
		<div class="stack">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 96px"></div>{/each}</div>
	{:else if tab === 'campaigns'}
		{#if !campaigns.length}
			<p class="card empty">{t('out.none')}</p>
		{:else}
			<ul class="list card flush">
				{#each campaigns as c (c.id)}
					<li>
						<a class="list-item row-btn" href="/c/{cid}/crm/campaigns/{c.id}">
							<span class="grow stack tight">
								<span class="strong">{c.name}</span>
								<span class="small muted">{tc('out.goal', c.goal)} · {tc('out.mode', c.mode)} · {t('out.targets_n', { n: c.results.targets })}</span>
							</span>
							<span class="stack tight end">
								<span class="badge {badge(c.status)}">{tc('out.status', c.status)}</span>
								<span class="small muted num">{t('out.conversion')} {c.results.conversion}%</span>
							</span>
						</a>
					</li>
				{/each}
			</ul>
		{/if}
	{:else if !drafts.length}
		<p class="card empty">{t('out.approvals_none')}</p>
	{:else}
		<div class="stack">
			{#each drafts as m (m.id)}
				<section class="card stack draft" aria-labelledby="d-{m.id}">
					<div class="row between wrap">
						<h2 id="d-{m.id}" class="h3 row"><Icon name={m.channel === 'email' ? 'send' : 'chat'} size={18} />{m.customer_name ?? ''}</h2>
						<span class="small muted">{t('out.in_campaign', { name: m.campaign_name ?? '' })} · {dateTime(m.created_at)}</span>
					</div>
					{#if m.channel === 'email'}
						<p class="small muted" dir="ltr">{t('out.to')}: {m.to ?? '—'}</p>
						<Field id="s-{m.id}" label={t('out.subject')} bind:value={edits[m.id].subject} maxlength={200} dir="auto" disabled={!canWrite()} />
						<Field id="b-{m.id}" label={t('out.body')} type="textarea" rows={10} bind:value={edits[m.id].body} dir="auto" disabled={!canWrite()} />
					{:else}
						<p class="small muted" dir="ltr">{m.to ?? '—'}</p>
						<p>{m.body}</p>
					{/if}
					{#if canWrite()}
						<div class="row end">
							<button class="btn ghost" onclick={() => decide(m, false)} disabled={!!deciding}>{t('out.skip')}</button>
							<button class="btn primary" onclick={() => decide(m, true)} disabled={!!deciding}>
								<Icon name="check" size={18} />{m.channel === 'email' ? t('out.approve') : t('out.approve_call')}
							</button>
						</div>
					{/if}
				</section>
			{/each}
		</div>
	{/if}
</div>

{#if creating}
	<Modal bind:open={creating} title={t('out.new')} wide>
		<CampaignForm {cid} onsaved={created} />
	</Modal>
{/if}

<style>
	.back {
		display: inline-flex;
		align-items: center;
		gap: 4px;
		margin-block-end: var(--s1);
		color: var(--muted);
	}
	.back :global(svg) {
		transform: scaleX(-1);
	}
	:global([dir='rtl']) .back :global(svg) {
		transform: none;
	}
	.filters {
		margin-block: var(--s2);
	}
	.count {
		margin-inline-start: 6px;
		padding: 0 7px;
		border-radius: 999px;
		background: var(--accent, #bce1ff);
		color: #050302;
		font-size: 0.8em;
	}
	.h3 {
		font-size: 1.05rem;
		gap: 8px;
		align-items: center;
		margin: 0;
	}
	.wrap {
		flex-wrap: wrap;
		gap: 8px;
	}
	.end {
		align-items: flex-end;
	}
</style>
