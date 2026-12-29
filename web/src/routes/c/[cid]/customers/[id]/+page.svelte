<script lang="ts">
	// One customer: timeline (notes, calls, meetings, emails and what happened in sales), deals, tasks and contracts.
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { del, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, canWrite, errorText, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import type { Customer } from '#lib/types.ts';
	import { dealStage, stageName, type Contract, type CrmSettings, type Deal, type Member, type Task, type TimelineEvent } from '#lib/crm.ts';
	import CustomerForm from '#lib/components/CustomerForm.svelte';
	import DealForm from '#lib/components/DealForm.svelte';
	import TaskForm from '#lib/components/TaskForm.svelte';
	import ContractForm from '#lib/components/ContractForm.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon, { type IconName } from '#lib/components/Icon.svelte';
	import CallPanel from '#lib/components/CallPanel.svelte';
	import PluginActions from '#lib/components/PluginActions.svelte';
	import History from '#lib/components/History.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import CustomValues from '#lib/components/CustomValues.svelte';
	import CustomerPortal from '#lib/components/CustomerPortal.svelte';
	import AccountStatement from '#lib/components/AccountStatement.svelte';
	import CustomerMandates from '#lib/components/CustomerMandates.svelte';
	import VirtualAccount from '#lib/components/VirtualAccount.svelte';

	type Tab = 'timeline' | 'statement' | 'deals' | 'tasks' | 'contracts' | 'calls' | 'portal';
	const TABS: Tab[] = ['timeline', 'statement', 'deals', 'tasks', 'contracts', 'calls', 'portal'];
	const NOTE_KINDS = ['note', 'call', 'meeting', 'email'] as const;
	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const initialTab = page.url.searchParams.get('tab') as Tab | null;
	let tab = $state<Tab>(initialTab && TABS.includes(initialTab) ? initialTab : 'timeline');

	let customer = $state<Customer | null>(null);
	let events = $state<TimelineEvent[]>([]);
	let deals = $state<Deal[]>([]);
	let tasks = $state<Task[]>([]);
	let contracts = $state<Contract[]>([]);
	let settings = $state<CrmSettings | null>(null);
	let members = $state<Member[]>([]);
	let customers = $state<{ id: string; name: string }[]>([]);
	let error = $state('');

	let kind = $state<(typeof NOTE_KINDS)[number]>('note');
	let text = $state('');
	let posting = $state(false);
	let editingNote = $state<string | null>(null);
	let editText = $state('');

	let editOpen = $state(false);
	let dealOpen = $state(false);
	let editingDeal = $state<Deal | null>(null);
	let taskOpen = $state(false);
	let editingTask = $state<Task | null>(null);
	let contractOpen = $state(false);
	let editingContract = $state<Contract | null>(null);

	async function load(cidv: string, idv: string) {
		error = '';
		try {
			const base = `/api/companies/${cidv}`;
			// Without the CRM area the customer's card shows no timeline, deals, tasks or contracts.
			const crm = level('crm') !== 'none';
			const [c, e, d, tk, ct, s, m, all] = await Promise.all([
				get<Customer>(`${base}/customers/${idv}`),
				crm ? get<TimelineEvent[]>(`${base}/customers/${idv}/timeline`) : [],
				crm ? get<Deal[]>(`${base}/crm/deals?customer_id=${idv}`) : [],
				crm ? get<Task[]>(`${base}/crm/tasks?scope=all&include_done=true&customer_id=${idv}`) : [],
				crm ? get<Contract[]>(`${base}/contracts?customer_id=${idv}`) : [],
				crm ? get<CrmSettings>(`${base}/crm/settings`) : { stages: [], private_notes: false },
				get<{ members: Member[] }>(`${base}/members`),
				get<Customer[]>(`${base}/customers`)
			]);
			customer = c;
			events = e;
			deals = d;
			tasks = tk;
			contracts = ct;
			settings = s;
			members = m.members;
			customers = all.map((x) => ({ id: x.id, name: x.name })).sort((a, b) => a.name.localeCompare(b.name));
		} catch (err) {
			error = errorText(err);
		}
	}
	$effect(() => {
		const [a, b] = [cid, id];
		untrack(() => {
			customer = null;
			[text, editingNote] = ['', null]; // half a note on someone else
			load(a, b);
		});
	});
	const refresh = () => load(cid, id);

	const icons: Record<string, IconName> = {
		note: 'edit',
		call: 'chat',
		meeting: 'users',
		email: 'send',
		deal_created: 'kanban',
		deal_stage: 'kanban',
		invoice_issued: 'file',
		credit_note_issued: 'file',
		payment: 'bank',
		refund: 'bank',
		quote_created: 'clipboard',
		quote_sent: 'clipboard',
		quote_accepted: 'approve',
		contract: 'book',
		sent_statement: 'send',
		sent_dunning: 'send',
		sent_whatsapp: 'chat'
	};
	const isNote = (e: TimelineEvent) => (NOTE_KINDS as readonly string[]).includes(e.type);
	const canEdit = (e: TimelineEvent) => canWrite() && (isAdmin() || e.author_id === app.me?.user.id);

	async function addNote(e: SubmitEvent) {
		e.preventDefault();
		if (!text.trim()) return;
		posting = true;
		try {
			await post(`/api/companies/${cid}/crm/notes`, { customer_id: id, kind, text });
			text = '';
			toast(t('crm.note_saved'));
			events = await get<TimelineEvent[]>(`/api/companies/${cid}/customers/${id}/timeline`);
		} catch (err) {
			toastError(err);
		} finally {
			posting = false;
		}
	}

	async function saveNote(e: TimelineEvent) {
		try {
			await put(`/api/companies/${cid}/crm/notes/${e.id}`, { text: editText });
			e.text = editText;
			editingNote = null;
		} catch (err) {
			toastError(err);
		}
	}

	async function removeNote(e: TimelineEvent) {
		if (!(await ask({ title: t('crm.delete_note'), body: t('trash.confirm_body'), confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/crm/notes/${e.id}`);
			events = events.filter((x) => x !== e);
			toast(t('trash.moved'));
		} catch (err) {
			toastError(err);
		}
	}

	async function removeCustomer() {
		const open = customer?.open_documents ? `${t('cust.delete_open', { n: customer.open_documents })} ` : '';
		if (!(await ask({ title: t('cust.delete_title'), body: `${open}${t('cust.delete_body')}`, confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/customers/${id}`);
			toast(t('cust.deleted'));
			await goto(`/c/${cid}/customers`);
		} catch (err) {
			toastError(err);
		}
	}

	async function toggleTask(x: Task) {
		try {
			const saved = await put<Task>(`/api/companies/${cid}/crm/tasks/${x.id}`, { ...x, done: !x.done });
			tasks = tasks.map((y) => (y.id === x.id ? saved : y));
		} catch (err) {
			if (await changedMeanwhile(err, refresh)) return;
			toastError(err);
		}
	}

	function label(e: TimelineEvent): string {
		if (isNote(e)) return tc('crm.note', e.type);
		const stage = settings?.stages.find((s) => s.name === e.stage);
		return tc('crm.ev', e.type, { title: e.title ?? '', stage: stage ? stageName(stage) : (e.stage ?? '') });
	}
</script>

<svelte:head><title>{customer?.name ?? t('cust.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<a class="small back" href="/c/{cid}/customers"><Icon name="chevron" size={16} />{t('crm.back_customers')}</a>
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !customer || !settings}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 60px"></div>{/each}</div>
	{:else}
		<div class="page-head">
			<div class="stack tight">
				<h1>{customer.name}</h1>
				<p class="muted small">
					{tc('kind', customer.kind)}{#if customer.trn}{' · '}TRN <span class="mono">{customer.trn}</span>{/if}{#if customer.address.city}{' · '}{customer.address.city}{/if}
				</p>
				{#if customer.credit_hold || customer.dunning_pause}
					<p class="row badges">
						{#if customer.credit_hold}<span class="badge danger">{t('rcv.on_hold')}</span>{/if}
						{#if customer.dunning_pause}<span class="badge warn">{customer.dunning_pause.until ? t('rcv.paused_until', { date: date(customer.dunning_pause.until) }) : t('rcv.paused')}</span>{/if}
					</p>
				{/if}
			</div>
			{#if canWrite()}
				<div class="row">
					<button class="btn" onclick={() => (editOpen = true)}><Icon name="edit" size={18} />{t('cust.edit')}</button>
					<button class="btn" onclick={() => ((editingTask = null), (taskOpen = true))}><Icon name="plus" size={18} />{t('crm.new_task')}</button>
					<PluginActions {cid} context="customer" recordId={customer.id} />
					<button class="btn primary" onclick={() => ((editingDeal = null), (dealOpen = true))}><Icon name="plus" size={18} />{t('crm.new_deal')}</button>
				</div>
			{/if}
		</div>

		{#each customer.overpaid ?? [] as o (o.invoice_id)}
			<p class="alert info small" style="margin-bottom: 12px">
				<a href="/c/{cid}/invoices/{o.invoice_id}">{t('cust.overpaid', { amount: money(o.amount, o.currency), number: o.number ?? '' })}</a>
			</p>
		{/each}

		{#key customer.updated_at}<div class="cf"><CustomValues {cid} object="customer" id={customer.id} values={customer.custom_fields} /></div>{/key}

		<div class="tabs seg" role="tablist" aria-label={customer.name}>
			{#each TABS.filter((x) => x !== 'portal' || canWrite()) as x (x)}
				<button role="tab" aria-selected={tab === x} onclick={() => (tab = x)}>
					{x === 'calls' ? t('call.tab') : x === 'portal' ? t('portal.tab') : x === 'statement' ? t('rcv.statement') : t(`crm.tab_${x}`)}
					{#if x === 'deals' && deals.length}<span class="count">{deals.length}</span>{/if}
					{#if x === 'tasks' && tasks.some((y) => !y.done)}<span class="count">{tasks.filter((y) => !y.done).length}</span>{/if}
					{#if x === 'contracts' && contracts.length}<span class="count">{contracts.length}</span>{/if}
				</button>
			{/each}
		</div>

		{#if tab === 'timeline'}
			{#if canWrite()}
				<form class="card stack compose" onsubmit={addNote}>
					<div class="tabs seg" role="radiogroup" aria-label={t('crm.compose')}>
						{#each NOTE_KINDS as k (k)}
							<button type="button" role="radio" aria-checked={kind === k} onclick={() => (kind = k)}>{tc('crm.note', k)}</button>
						{/each}
					</div>
					<label class="sr-only" for="note-text">{t('crm.compose')}</label>
					<textarea id="note-text" rows="3" placeholder={t('crm.compose_placeholder')} bind:value={text} maxlength={10000}></textarea>
					<div class="row end"><button class="btn primary" type="submit" disabled={posting || !text.trim()}>{t('crm.add')}</button></div>
				</form>
			{/if}
			{#if !events.length}
				<p class="muted small">{t('crm.empty_timeline')}</p>
			{:else}
				<ol class="timeline">
					{#each events as e (e.type + e.id + e.at + (e.payment_id ?? ''))}
						<li class="event" class:note={isNote(e)}>
							<span class="dot" aria-hidden="true"><Icon name={icons[e.type] ?? 'file'} size={16} /></span>
							<div class="stack tight grow body">
								<div class="row between">
									<span class="strong">{#if e.link}<a href={e.link}>{label(e)}</a>{:else}{label(e)}{/if}</span>
									<time class="small muted" datetime={e.at}>{e.at.length > 10 ? dateTime(e.at) : date(e.at)}</time>
								</div>
								{#if isNote(e)}
									{#if editingNote === e.id}
										<label class="sr-only" for="edit-{e.id}">{t('common.edit')}</label>
										<textarea id="edit-{e.id}" rows="3" bind:value={editText}></textarea>
										<div class="row end">
											<button type="button" class="btn sm ghost" onclick={() => (editingNote = null)}>{t('common.cancel')}</button>
											<button type="button" class="btn sm primary" disabled={!editText.trim()} onclick={() => saveNote(e)}>{t('common.save')}</button>
										</div>
									{:else}
										<p class="text">{e.text}</p>
										<div class="row between small muted">
											<span>{e.author ?? ''}</span>
											{#if canEdit(e)}
												<span class="row">
													<button type="button" class="btn ghost sm icon" aria-label={t('common.edit')} onclick={() => ((editingNote = e.id), (editText = e.text ?? ''))}><Icon name="edit" size={16} /></button>
													<button type="button" class="btn ghost sm icon" aria-label={t('trash.move')} onclick={() => removeNote(e)}><Icon name="trash" size={16} /></button>
												</span>
											{/if}
										</div>
									{/if}
								{:else if e.type.startsWith('sent_')}
									<span class="small muted">{e.title ?? ''}{#if e.delivery}{' '}<span class="badge" class:danger={e.delivery === 'failed'}>{t(`rcv.wa_${e.delivery}`)}</span>{:else if e.ok === false}{' '}<span class="badge danger">{t('mail.failed')}</span>{/if}</span>
								{:else if e.amount}
									<span class="small muted row between">
										<span class="num">{money(e.amount, e.currency ?? 'AED')}</span>
										{#if e.type === 'payment' && canWrite()}<a class="small" href="/c/{cid}/justify?invoice={e.id}&payment={e.payment_id}">{t('crm.justify')}</a>{/if}
									</span>
								{/if}
							</div>
						</li>
					{/each}
				</ol>
			{/if}
		{:else if tab === 'deals'}
			{#if !deals.length}
				<section class="card empty"><h3>{t('crm.empty_deals')}</h3><p>{t('crm.empty_deals_sub')}</p></section>
			{:else}
				<section class="card flush">
					<ul class="list">
						{#each deals as d (d.id)}
							<li>
								<button type="button" class="list-item item" onclick={() => ((editingDeal = d), (dealOpen = true))}>
									<span class="grow stack tight">
										<span class="strong">{d.title}</span>
										<span class="small muted">{money(d.value, d.currency)}{#if d.expected_close}{' · '}{date(d.expected_close)}{/if}{#if d.owner_name}{' · '}{d.owner_name}{/if}</span>
									</span>
									<span class="badge" class:ok={d.stage_kind === 'won'} class:danger={d.stage_kind === 'lost'}>{dealStage(d)}</span>
								</button>
							</li>
						{/each}
					</ul>
				</section>
			{/if}
		{:else if tab === 'tasks'}
			{#if !tasks.length}
				<section class="card empty"><h3>{t('crm.empty_tasks')}</h3><p>{t('crm.empty_tasks_sub')}</p></section>
			{:else}
				<section class="card flush">
					<ul class="list">
						{#each tasks as x (x.id)}
							<li class="list-item task">
								<input type="checkbox" checked={x.done} disabled={!canWrite()} aria-label={t('crm.task_done_label', { title: x.title })} onchange={() => toggleTask(x)} />
								<button type="button" class="grow stack tight item" onclick={() => ((editingTask = x), (taskOpen = true))}>
									<span class="strong" class:done={x.done}>{x.title}</span>
									<span class="small muted">{#if x.due_at}{t('crm.due', { date: dateTime(x.due_at) })}{:else if x.due_date}{t('crm.due', { date: date(x.due_date) })}{/if}{#if x.assignee_name}{' · '}{x.assignee_name}{/if}</span>
								</button>
								{#if x.overdue}<span class="badge danger">{t('crm.overdue')}</span>{/if}
							</li>
						{/each}
					</ul>
				</section>
			{/if}
		{:else if tab === 'calls'}
			<CallPanel {cid} {customer} onchange={refresh} />
		{:else if tab === 'statement'}
			{#if level('bank') !== 'none'}<VirtualAccount {cid} customerId={customer.id} name={customer.legal_name ?? customer.name} />{/if}
			<AccountStatement {cid} customerId={customer.id} email={customer.email ?? null} credit={customer.credit ?? null} />
			{#if level('bank') !== 'none'}<CustomerMandates {cid} {customer} />{/if}
		{:else if tab === 'portal'}
			{#if canWrite()}<CustomerPortal {cid} customerId={customer.id} customerEmail={customer.email ?? null} />{/if}
		{:else}
			{#if canWrite()}
				<div class="row end"><button class="btn" onclick={() => ((editingContract = null), (contractOpen = true))}><Icon name="upload" size={18} />{t('ctr.upload')}</button></div>
			{/if}
			{#if !contracts.length}
				<section class="card empty"><h3>{t('ctr.empty')}</h3><p>{t('ctr.empty_sub')}</p></section>
			{:else}
				<section class="card flush">
					<ul class="list">
						{#each contracts as c (c.id)}
							<li>
								<button type="button" class="list-item item" onclick={() => ((editingContract = c), (contractOpen = true))}>
									<Icon name="file" size={20} />
									<span class="grow stack tight">
										<span class="strong">{c.title}</span>
										<span class="small muted">{c.filename}{#if c.term_end}{' · '}{t('ctr.until', { date: date(c.term_end) })}{/if}</span>
									</span>
									{#if c.suggestion}<span class="badge info">AI</span>{/if}
									<span class="badge" class:ok={c.state === 'active'} class:warn={c.state === 'expired'}>{tc('ctr.status', c.state)}</span>
								</button>
							</li>
						{/each}
					</ul>
				</section>
			{/if}
		{/if}
		<LinkedFiles {cid} kind="customer" id={customer.id} />
		<History {cid} kind="customers" id={customer.id} />
	{/if}
</div>

{#if customer && settings}
	<Modal bind:open={editOpen} title={t('cust.edit')} wide>
		{#if editOpen}
			{#key customer.updated_at}<CustomerForm
				{cid}
				{customer}
				onreload={async () => (customer = await get<Customer>(`/api/companies/${cid}/customers/${id}`))}
				onsaved={(c) => {
					customer = c;
					editOpen = false;
					toast(t('cust.saved'));
				}}
				oncancel={() => (editOpen = false)}
				ondelete={removeCustomer}
			/>{/key}
		{/if}
	</Modal>

	<Modal bind:open={dealOpen} title={editingDeal ? editingDeal.title : t('crm.new_deal')} wide>
		{#if dealOpen}
			<DealForm
				{cid}
				deal={editingDeal}
				{settings}
				{members}
				{customers}
				customerId={id}
				onsaved={() => {
					dealOpen = false;
					toast(t('crm.deal_saved'));
					refresh();
				}}
				ondeleted={() => ((dealOpen = false), refresh())}
			/>
		{/if}
	</Modal>

	<Modal bind:open={taskOpen} title={editingTask ? t('crm.edit_task') : t('crm.new_task')} wide>
		{#if taskOpen}
			<TaskForm
				{cid}
				task={editingTask}
				{members}
				{customers}
				{deals}
				customerId={id}
				onsaved={() => {
					taskOpen = false;
					toast(t('crm.task_saved'));
					refresh();
				}}
				ondeleted={() => ((taskOpen = false), refresh())}
			/>
		{/if}
	</Modal>

	<Modal bind:open={contractOpen} title={editingContract ? editingContract.title : t('ctr.upload')} wide>
		{#if contractOpen}
			{#key editingContract}
				<ContractForm
					{cid}
					contract={editingContract}
					{customers}
					customerId={id}
					onsaved={(c) => {
						const fresh = !contracts.some((x) => x.id === c.id);
						contracts = fresh ? [c, ...contracts] : contracts.map((x) => (x.id === c.id ? c : x));
						editingContract = c;
						contractOpen = fresh || !!c.suggestion;
						if (fresh) refresh();
					}}
					ondeleted={() => ((contractOpen = false), refresh())}
				/>
			{/key}
		{/if}
	</Modal>
{/if}

<style>
	.badges {
		gap: 6px;
		flex-wrap: wrap;
		margin: 0;
	}
	.cf:not(:empty) {
		margin-block-end: var(--s2);
	}
	.back {
		display: inline-flex;
		align-items: center;
		gap: 4px;
		margin-block-end: var(--s2);
	}
	.back :global(svg) {
		transform: scaleX(-1);
	}
	:global([dir='rtl']) .back :global(svg) {
		transform: none;
	}
	.tabs {
		margin-block-end: var(--s2);
	}
	.count {
		margin-inline-start: 6px;
		font-size: 0.8em;
		opacity: 0.7;
	}
	.compose {
		margin-block-end: var(--s3);
	}
	.compose .tabs {
		margin: 0;
	}
	.compose .tabs [aria-checked='true'] {
		background: var(--pill);
		color: var(--pill-text);
	}
	.compose textarea {
		width: 100%;
	}
	.timeline {
		list-style: none;
		margin: 0;
		padding: 0;
		position: relative;
	}
	.timeline::before {
		content: '';
		position: absolute;
		inset-block: 0;
		inset-inline-start: 15px;
		width: 2px;
		background: var(--border-strong);
	}
	.event {
		position: relative;
		display: flex;
		gap: var(--s2);
		padding-block: var(--s1);
	}
	.dot {
		position: relative;
		display: grid;
		place-items: center;
		flex: none;
		width: 32px;
		height: 32px;
		border-radius: 50%;
		background: var(--surface-2);
		border: 1px solid var(--border-strong);
	}
	.event.note .dot {
		background: var(--accent-soft);
		color: var(--accent);
	}
	.body {
		min-width: 0;
		padding: var(--s1) var(--s2);
		border-radius: var(--radius-sm);
	}
	.event.note .body {
		background: var(--surface);
		border: 1px solid var(--border);
	}
	.text {
		margin: 0;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.body textarea {
		width: 100%;
	}
	.item {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.list-item.item:hover {
		background: var(--surface-2);
	}
	.task {
		gap: var(--s2);
	}
	.task input {
		width: 20px;
		height: 20px;
		flex: none;
	}
	.done {
		text-decoration: line-through;
		opacity: 0.6;
	}
</style>
