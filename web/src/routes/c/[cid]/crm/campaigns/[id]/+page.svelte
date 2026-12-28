<script lang="ts">
	// One outreach campaign: status, results and conversion, its customers with their state and outcome,
	// and each customer's conversation (emails, replies, calls) with their contact rules.
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { del, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import type { Campaign, Contact, Conversation, Target } from '#lib/outreach.ts';
	import type { Deal } from '#lib/crm.ts';
	import CampaignForm from '#lib/components/CampaignForm.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	let c = $state<Campaign | null>(null);
	let error = $state('');
	let editing = $state(false);
	let busy = $state(false);
	let convo = $state<Conversation | null>(null);
	let convoOpen = $state(false);
	let adding = $state(false);
	let pick = $state<'customers' | 'deals'>('customers');
	let customers = $state<{ id: string; name: string }[]>([]);
	let deals = $state<Deal[]>([]);
	let chosen = $state<Record<string, boolean>>({});
	let search = $state('');

	const base = $derived(`/api/companies/${cid}/outreach`);

	async function load() {
		try {
			c = await get<Campaign>(`${base}/campaigns/${id}`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		void id;
		untrack(load);
	});

	async function setStatus(status: 'active' | 'paused' | 'ended') {
		const updated_at = c?.updated_at;
		if (status === 'ended' && !(await ask({ title: t('out.end_title'), body: t('out.end_body'), confirm: t('out.end'), danger: true }))) return;
		busy = true;
		try {
			await post(`${base}/campaigns/${id}/status`, { status, updated_at });
			await load();
		} catch (e) {
			if (await changedMeanwhile(e, load)) return;
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (!(await ask({ title: t('out.delete_title'), body: t('out.delete_body'), confirm: t('out.delete'), danger: true }))) return;
		try {
			await del(`${base}/campaigns/${id}`);
			toast(t('out.deleted'));
			goto(`/c/${cid}/crm/campaigns`);
		} catch (e) {
			toastError(e);
		}
	}

	async function openAdd() {
		chosen = {};
		search = '';
		adding = true;
		try {
			const [cs, ds] = await Promise.all([get<{ id: string; name: string }[]>(`/api/companies/${cid}/customers`), get<Deal[]>(`/api/companies/${cid}/crm/deals`)]);
			customers = cs;
			deals = ds.filter((d) => d.customer_id);
		} catch (e) {
			toastError(e);
		}
	}

	async function addTargets() {
		const ids = Object.keys(chosen).filter((k) => chosen[k]);
		const body = pick === 'customers' ? { customer_ids: ids } : { deal_ids: ids };
		busy = true;
		try {
			const r = await post<{ added: number }>(`${base}/campaigns/${id}/targets`, body);
			toast(t('out.added', { n: r.added }));
			adding = false;
			await load();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function openTarget(x: Target) {
		convoOpen = true;
		convo = null;
		try {
			convo = await get<Conversation>(`${base}/targets/${x.id}`);
		} catch (e) {
			toastError(e);
			convoOpen = false;
		}
	}

	async function saveContact(k: keyof Contact, v: boolean) {
		if (!convo) return;
		try {
			// Only the flag that changed: the server keeps the others (an opt-out that arrived meanwhile stays).
			convo.contact = await put<Contact>(`${base}/contacts/${convo.customer_id}`, { [k]: v });
			toast(t('out.contact_saved'));
		} catch (e) {
			toastError(e);
		}
	}

	const list = $derived(
		pick === 'customers'
			? customers.map((x) => ({ id: x.id, label: x.name }))
			: deals.map((d) => ({ id: d.id, label: `${d.title} · ${d.customer_name ?? ''}` }))
	);
	const shown = $derived(list.filter((x) => x.label.toLowerCase().includes(search.trim().toLowerCase())));
	const stateBadge = (s: Target['state']) => (s === 'done' ? 'ok' : s === 'replied' ? 'warn' : s === 'contacted' || s === 'outcome' ? 'info' : '');
	const errText = (code: string | null) => (code ? tc('out.err', code) : '');
	const replied = $derived(c ? (c.results.states.replied ?? 0) + Object.values(c.results.outcomes).reduce((a, b) => a + b, 0) : 0);
</script>

<svelte:head><title>{c?.name ?? t('out.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<a class="small back" href="/c/{cid}/crm/campaigns"><Icon name="chevron" size={16} />{t('out.back_list')}</a>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !c}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 120px"></div>{/each}</div>
	{:else}
		<div class="page-head">
			<div class="stack tight">
				<h1>{c.name}</h1>
				<p class="muted small">
					{tc('out.goal', c.goal)} · {tc('out.mode', c.mode)}
					<span class="badge {c.status === 'active' ? 'ok' : c.status === 'paused' ? 'warn' : ''}">{tc('out.status', c.status)}</span>
				</p>
			</div>
			{#if isAdmin()}
				<div class="row wrap">
					{#if c.status !== 'ended'}<button class="btn" onclick={() => (editing = true)}><Icon name="edit" size={18} />{t('common.edit')}</button>{/if}
					{#if c.status === 'draft' || c.status === 'paused'}
						<button class="btn primary" onclick={() => setStatus('active')} disabled={busy}><Icon name="send" size={18} />{c.status === 'draft' ? t('out.start') : t('out.resume')}</button>
					{:else if c.status === 'active'}
						<button class="btn" onclick={() => setStatus('paused')} disabled={busy}>{t('out.pause')}</button>
					{/if}
					{#if c.status !== 'ended' && c.status !== 'draft'}<button class="btn ghost danger" onclick={() => setStatus('ended')} disabled={busy}>{t('out.end')}</button>{/if}
					{#if c.status !== 'active'}<button class="btn ghost danger" onclick={remove}><Icon name="trash" size={16} />{t('out.delete')}</button>{/if}
				</div>
			{/if}
		</div>

		<div class="grid kpis">
			<div class="card kpi">
				<span class="muted small">{t('out.targets')}</span><span class="value num">{c.results.targets}</span>
				<span class="small muted">{t('out.contacted_n', { n: c.results.targets - (c.results.states.pending ?? 0) })}</span>
			</div>
			<div class="card kpi">
				<span class="muted small">{t('out.results')}</span><span class="value num">{c.results.converted}</span>
				<span class="small muted">{t('out.replied_n', { n: replied })}</span>
			</div>
			<div class="card kpi">
				<span class="muted small">{t('out.conversion')}</span><span class="value num">{c.results.conversion}%</span>
				<span class="small muted">{t('out.converted', { n: c.results.converted })}</span>
			</div>
		</div>

		{#if Object.keys(c.results.outcomes).length}
			<div class="row wrap outcomes">
				{#each Object.entries(c.results.outcomes) as [o, n] (o)}<span class="badge">{tc('out.outcome', o)} · {n}</span>{/each}
			</div>
		{/if}

		<section class="card flush">
			<div class="card-title pad row between">
				<h2>{t('out.targets')}</h2>
				{#if isAdmin() && c.status !== 'ended'}<button class="btn" onclick={openAdd}><Icon name="plus" size={18} />{t('out.add_targets')}</button>{/if}
			</div>
			{#if !c.targets?.length}
				<p class="empty">{t('out.no_targets')}</p>
			{:else}
				<ul class="list">
					{#each c.targets as x (x.id)}
						<li>
							<button type="button" class="list-item row-btn" onclick={() => openTarget(x)}>
								<span class="grow stack tight">
									<span class="strong">{x.customer_name ?? '—'}</span>
									<span class="small muted">
										{#if x.promised_date}{t('out.promised_on', { date: date(x.promised_date) })}
										{:else if x.summary}{x.summary}
										{:else if x.last_error}{errText(x.last_error)}
										{:else if x.next_at && x.state !== 'done'}{t('out.next_at', { when: dateTime(x.next_at) })}
										{:else if !x.next_at && x.state !== 'done' && c.mode === 'approve'}{t('out.waiting_approval')}{/if}
									</span>
								</span>
								<span class="stack tight end">
									<span class="badge {stateBadge(x.state)}">{tc('out.state', x.state)}</span>
									{#if x.outcome}<span class="small muted">{tc('out.outcome', x.outcome)}</span>{/if}
								</span>
							</button>
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	{/if}
</div>

{#if editing && c}
	<Modal bind:open={editing} title={t('out.edit')} wide>
		<CampaignForm
			{cid}
			campaign={c}
			onsaved={() => {
				editing = false;
				toast(t('out.saved'));
				load();
			}}
		/>
	</Modal>
{/if}

{#if adding}
	<Modal bind:open={adding} title={t('out.add_targets')}>
		<div class="stack">
			<div class="tabs seg" role="tablist" aria-label={t('out.add_targets')}>
				<button role="tab" aria-selected={pick === 'customers'} onclick={() => ((pick = 'customers'), (chosen = {}))}>{t('out.add_customers')}</button>
				<button role="tab" aria-selected={pick === 'deals'} onclick={() => ((pick = 'deals'), (chosen = {}))}>{t('out.add_deals')}</button>
			</div>
			<input type="search" placeholder={t('out.add_search')} aria-label={t('out.add_search')} bind:value={search} />
			<ul class="pick stack tight">
				{#each shown as x (x.id)}
					<li><label class="check"><input type="checkbox" bind:checked={chosen[x.id]} /><span>{x.label}</span></label></li>
				{/each}
			</ul>
			<div class="row end">
				<button class="btn primary" onclick={addTargets} disabled={busy || !Object.values(chosen).some(Boolean)}>{t('out.add_targets')}</button>
			</div>
		</div>
	</Modal>
{/if}

{#if convoOpen}
	<Modal bind:open={convoOpen} title={convo?.customer_name ?? t('out.conversation')} wide>
		{#if !convo}
			<div class="skeleton" style="height: 160px"></div>
		{:else}
			<div class="stack">
				<p class="small muted">
					<span class="badge">{tc('out.state', convo.state)}</span>
					{#if convo.outcome}{' '}<span class="badge">{tc('out.outcome', convo.outcome)}</span>{/if}
					{#if convo.promised_date}{' · '}{t('out.promised_on', { date: date(convo.promised_date) })}{/if}
				</p>
				{#if !convo.messages.length}
					<p class="muted">{t('out.no_messages')}</p>
				{:else}
					<ol class="thread stack">
						{#each convo.messages as m (m.id)}
							<li class="msg {m.direction}">
								<div class="row between wrap small muted">
									<span class="row icon-line"><Icon name={m.channel === 'email' ? 'send' : 'chat'} size={14} />{tc('out.dir', m.direction)} · {tc('out.channel', m.channel)}</span>
									<span>{tc('out.msg', m.status)} · {dateTime(m.created_at)}</span>
								</div>
								{#if m.subject}<p class="strong" dir="auto">{m.subject}</p>{/if}
								{#if m.channel === 'call'}
									<p>{m.body}</p>
									{#if m.error}<p class="small warn-text">{errText(m.error)}</p>{/if}
									{#if !m.call_id}<p class="small muted">{t('out.call_placeholder')}</p>{/if}
								{:else}
									<p class="body" dir="auto">{m.body}</p>
									{#if m.error && m.status !== 'sent'}<p class="small warn-text">{errText(m.error)}</p>{/if}
								{/if}
								{#if m.detail?.summary}<p class="small muted">{m.outcome ? `${tc('out.outcome', m.outcome)} · ` : ''}{m.detail.summary}</p>{/if}
							</li>
						{/each}
					</ol>
				{/if}
				<fieldset class="stack tight plain">
					<legend>{t('out.contact')}</legend>
					{#each ['do_not_contact', 'email_opt_out', 'dncr', 'call_consent', 'call_rejected'] as const as k (k)}
						<label class="check">
							<input type="checkbox" checked={convo.contact[k]} disabled={!isAdmin()} onchange={(e) => saveContact(k, e.currentTarget.checked)} />
							<span>{tc('out.c', k)}</span>
						</label>
					{/each}
				</fieldset>
			</div>
		{/if}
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
	.page-head p .badge {
		margin-inline-start: 6px;
	}
	.row-btn {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.row-btn:hover {
		background: var(--surface-2);
	}
	.kpis,
	.outcomes {
		margin-block-end: var(--s2);
	}
	.wrap {
		flex-wrap: wrap;
		gap: 8px;
	}
	.end {
		align-items: flex-end;
	}
	.pad {
		padding: var(--s2) var(--s2) 0;
	}
	@media (min-width: 640px) {
		.pad {
			padding: var(--s3) 28px 0;
		}
	}
	.pick {
		list-style: none;
		margin: 0;
		padding: 0;
		max-height: 50vh;
		overflow: auto;
	}
	.thread {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.msg {
		border: 1px solid var(--border);
		border-radius: 12px;
		padding: 10px 12px;
		max-width: 92%;
	}
	.msg.in {
		margin-inline-start: auto;
		background: var(--surface-2);
	}
	.msg p {
		margin: 4px 0 0;
	}
	.body {
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.icon-line {
		gap: 4px;
		align-items: center;
	}
	.warn-text {
		color: var(--warn, var(--danger));
	}
	.plain {
		border: 0;
		padding: 0;
		margin: 0;
		min-width: 0;
	}
	legend {
		font-weight: 600;
		margin-bottom: 6px;
	}
</style>
