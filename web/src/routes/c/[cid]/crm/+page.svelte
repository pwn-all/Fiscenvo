<script lang="ts">
	// CRM: the pipeline board (drag or arrow keys), the deals list, tasks and contracts (customers and suppliers).
	import { tick, untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { latest } from '#lib/latest.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { dealStage, neighbour, stageName, storedName, totals, type Contract, type CrmSettings, type Deal, type Member, type Stage, type Task } from '#lib/crm.ts';
	import DealForm from '#lib/components/DealForm.svelte';
	import TaskForm from '#lib/components/TaskForm.svelte';
	import ContractForm from '#lib/components/ContractForm.svelte';
	import CrmImport from '#lib/components/CrmImport.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Tab = 'pipeline' | 'deals' | 'tasks' | 'contracts';
	const TABS: Tab[] = ['pipeline', 'deals', 'tasks', 'contracts'];
	const cid = $derived(page.params.cid!);
	const initialTab = page.url.searchParams.get('tab') as Tab | null;
	let tab = $state<Tab>(initialTab && TABS.includes(initialTab) ? initialTab : 'pipeline');
	let settings = $state<CrmSettings | null>(null);
	let deals = $state<Deal[]>([]);
	let members = $state<Member[]>([]);
	let customers = $state<{ id: string; name: string }[]>([]);
	let tasks = $state<Task[] | null>(null);
	let contracts = $state<Contract[] | null>(null);
	let error = $state('');
	let scope = $state<'mine' | 'all'>('mine');
	let showDone = $state(false);
	let party = $state<'all' | 'customer' | 'supplier'>('all');
	let stageFilter = $state('');

	let dealOpen = $state(false);
	let editingDeal = $state<Deal | null>(null);
	let taskOpen = $state(false);
	let editingTask = $state<Task | null>(null);
	let contractOpen = $state(false);
	let editingContract = $state<Contract | null>(null);
	let stagesOpen = $state(false);
	let draft = $state<CrmSettings | null>(null);
	let stageErrors = $state<Record<string, string>>({});
	// Back from Salesforce (/crm/import/callback) with the connection to resume.
	const resumeImport = page.url.searchParams.get('import');
	let importOpen = $state(!!resumeImport);

	let dragging = $state<string | null>(null);
	let over = $state<string | null>(null);
	let announce = $state('');

	async function load(id: string) {
		error = '';
		try {
			const [s, d, m, c] = await Promise.all([
				get<CrmSettings>(`/api/companies/${id}/crm/settings`),
				get<Deal[]>(`/api/companies/${id}/crm/deals`),
				get<{ members: Member[] }>(`/api/companies/${id}/members`),
				// Without the sales area deals and tasks are kept without picking a customer.
				level('sales') === 'none' ? [] : get<{ id: string; name: string }[]>(`/api/companies/${id}/customers`)
			]);
			settings = s;
			deals = d;
			members = m.members;
			customers = c.map((x) => ({ id: x.id, name: x.name })).sort((a, b) => a.name.localeCompare(b.name));
		} catch (e) {
			error = errorText(e);
		}
	}

	const last = latest();
	async function loadTasks() {
		try {
			tasks = await last(get<Task[]>(`/api/companies/${cid}/crm/tasks?scope=${scope}&include_done=${showDone}`));
		} catch (e) {
			toastError(e);
		}
	}

	async function loadContracts() {
		try {
			contracts = await get<Contract[]>(`/api/companies/${cid}/contracts`);
		} catch (e) {
			toastError(e);
		}
	}

	$effect(() => {
		const id = cid;
		untrack(async () => {
			settings = null;
			await load(id);
			const deep = page.url.searchParams.get('deal');
			const found = deep ? deals.find((d) => d.id === deep) : null;
			if (found) openDeal(found);
		});
	});
	$effect(() => {
		// Reload when the filters change or the tab is first opened.
		if (tab === 'tasks') {
			void scope;
			void showDone;
			untrack(loadTasks);
		}
	});
	$effect(() => {
		if (tab === 'contracts' && !contracts) untrack(loadContracts);
	});
	// A task link (from the notification bell) opens that task, also when the page is already open.
	$effect(() => {
		const want = page.url.searchParams.get('task');
		if (want)
			untrack(async () => {
				tab = 'tasks';
				await loadTasks();
				const found = tasks?.find((x) => x.id === want);
				if (found) openTask(found);
			});
	});

	// A contract link (from Files) opens that contract.
	$effect(() => {
		const want = page.url.searchParams.get('contract');
		if (want)
			untrack(async () => {
				tab = 'contracts';
				await loadContracts();
				const found = contracts?.find((x) => x.id === want);
				if (found) openContract(found);
			});
	});

	const byStage = $derived(
		new Map((settings?.stages ?? []).map((s) => [s.id, deals.filter((d) => d.stage === s.id).sort((a, b) => (a.expected_close ?? '9').localeCompare(b.expected_close ?? '9'))]))
	);
	const open = $derived(deals.filter((d) => d.stage_kind === 'open'));
	const won = $derived(deals.filter((d) => d.stage_kind === 'won'));
	const listed = $derived(deals.filter((d) => !stageFilter || d.stage === stageFilter).sort((a, b) => b.created_at.localeCompare(a.created_at)));
	const shownContracts = $derived((contracts ?? []).filter((c) => party === 'all' || c.party === party));
	const sum = (list: Deal[], key: 'value' | 'weighted_value') => totals(list, key).map((x) => money(x.amount, x.currency)).join(' + ') || money('0');

	function openDeal(d: Deal | null) {
		editingDeal = d;
		dealOpen = true;
	}

	function dealSaved(d: Deal) {
		const i = deals.findIndex((x) => x.id === d.id);
		deals = i >= 0 ? deals.with(i, d) : [...deals, d];
		dealOpen = false;
		toast(t('crm.deal_saved'));
	}

	function dealDeleted() {
		deals = deals.filter((x) => x.id !== editingDeal?.id);
		dealOpen = false;
	}

	async function move(id: string, stage: Stage, refocus = false) {
		const i = deals.findIndex((d) => d.id === id);
		const before = deals[i];
		if (!before || before.stage === stage.id) return;
		deals = deals.with(i, { ...before, stage: stage.id, stage_name: stage.name, stage_kind: stage.kind });
		announce = t('crm.deal_moved', { stage: stageName(stage) });
		if (refocus) {
			await tick();
			document.getElementById(`deal-${id}`)?.focus();
		}
		try {
			const saved = await post<Deal>(`/api/companies/${cid}/crm/deals/${id}/stage`, { stage: stage.id });
			deals = deals.map((d) => (d.id === id ? saved : d));
		} catch (e) {
			deals = deals.map((d) => (d.id === id ? before : d));
			toastError(e);
		}
	}

	function cardKeys(e: KeyboardEvent, d: Deal) {
		if (!canWrite() || !settings || (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight')) return;
		e.preventDefault();
		// Columns run right-to-left in Arabic, so the arrow follows what the user sees.
		const forward = (e.key === 'ArrowRight') === (i18n.locale !== 'ar');
		const next = neighbour(settings.stages, d.stage, forward ? 1 : -1);
		if (next) move(d.id, next, true);
	}

	function drop(e: DragEvent, stage: Stage) {
		e.preventDefault();
		const id = dragging ?? e.dataTransfer?.getData('text/plain');
		dragging = null;
		over = null;
		if (id) move(id, stage);
	}

	function openTask(x: Task | null) {
		editingTask = x;
		taskOpen = true;
	}

	function taskSaved() {
		taskOpen = false;
		toast(t('crm.task_saved'));
		loadTasks();
	}

	async function toggleTask(x: Task) {
		try {
			const saved = await put<Task>(`/api/companies/${cid}/crm/tasks/${x.id}`, { ...x, done: !x.done });
			tasks = (tasks ?? []).map((y) => (y.id === x.id ? saved : y)).filter((y) => showDone || !y.done);
		} catch (e) {
			if (await changedMeanwhile(e, loadTasks)) return;
			toastError(e);
		}
	}

	function openContract(c: Contract | null) {
		editingContract = c;
		contractOpen = true;
	}

	function contractSaved(c: Contract) {
		const list = contracts ?? [];
		const i = list.findIndex((x) => x.id === c.id);
		contracts = i >= 0 ? list.with(i, c) : [c, ...list];
		// A fresh upload stays open so the terms can be filled in (or read by AI).
		editingContract = c;
		contractOpen = i < 0 || !!c.suggestion;
	}

	function editStages() {
		draft = settings && { ...settings, stages: settings.stages.map((s) => ({ ...s, name: stageName(s) })) };
		stageErrors = {};
		stagesOpen = true;
	}

	function addStage() {
		if (!draft) return;
		const n = draft.stages.length + 1;
		draft.stages.splice(Math.max(0, draft.stages.findIndex((s) => s.kind !== 'open')), 0, { id: `stage_${Date.now().toString(36)}`, name: `${t('crm.f_stage')} ${n}`, probability: 50, kind: 'open' });
	}

	function shift(i: number, by: number) {
		if (!draft) return;
		const [s] = draft.stages.splice(i, 1);
		draft.stages.splice(i + by, 0, s!);
	}

	async function saveStages(e: SubmitEvent) {
		e.preventDefault();
		if (!draft) return;
		try {
			settings = await put<CrmSettings>(`/api/companies/${cid}/crm/settings`, { ...draft, stages: draft.stages.map((s) => ({ ...s, name: storedName(s), probability: Number(s.probability) })) });
			stagesOpen = false;
			toast(t('crm.settings_saved'));
			await load(cid);
		} catch (err) {
			stageErrors = fieldErrors(err);
			if (!Object.keys(stageErrors).length) toastError(err);
		}
	}
</script>

<svelte:head><title>{t('crm.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('crm.title')}</h1>
			<p class="muted small">{t('crm.sub')}</p>
		</div>
		<div class="row">
			{#if level('sales') !== 'none'}<a class="btn" href="/c/{cid}/crm/campaigns"><Icon name="send" size={18} />{t('out.open')}</a>{/if}
			{#if canWrite()}<button class="btn" onclick={() => (importOpen = true)}><Icon name="upload" size={18} />{t('crmi.open')}</button>{/if}
			{#if isAdmin() && settings}<button class="btn" onclick={editStages}><Icon name="sliders" size={18} />{t('crm.stages')}</button>{/if}
			{#if canWrite()}
				{#if tab === 'tasks'}
					<button class="btn primary" onclick={() => openTask(null)}><Icon name="plus" size={18} />{t('crm.new_task')}</button>
				{:else if tab === 'contracts'}
					<button class="btn primary" onclick={() => openContract(null)}><Icon name="upload" size={18} />{t('ctr.upload')}</button>
				{:else}
					<button class="btn primary" onclick={() => openDeal(null)} disabled={!settings}><Icon name="plus" size={18} />{t('crm.new_deal')}</button>
				{/if}
			{/if}
		</div>
	</div>

	<div class="row filters">
		<div class="tabs seg" role="tablist" aria-label={t('crm.title')}>
			{#each TABS as x (x)}
				<button role="tab" aria-selected={tab === x} onclick={() => (tab = x)}>{t(`crm.tab_${x}`)}</button>
			{/each}
		</div>
		{#if tab === 'tasks'}
			<div class="tabs seg" role="tablist" aria-label={t('crm.tab_tasks')}>
				<button role="tab" aria-selected={scope === 'mine'} onclick={() => (scope = 'mine')}>{t('crm.tasks_mine')}</button>
				<button role="tab" aria-selected={scope === 'all'} onclick={() => (scope = 'all')}>{t('crm.tasks_all')}</button>
			</div>
			<label class="check small"><input type="checkbox" bind:checked={showDone} /><span>{t('crm.show_done')}</span></label>
		{:else if tab === 'contracts'}
			<div class="tabs seg" role="tablist" aria-label={t('crm.tab_contracts')}>
				<button role="tab" aria-selected={party === 'all'} onclick={() => (party = 'all')}>{t('common.all')}</button>
				<button role="tab" aria-selected={party === 'customer'} onclick={() => (party = 'customer')}>{t('ctr.filter_customers')}</button>
				<button role="tab" aria-selected={party === 'supplier'} onclick={() => (party = 'supplier')}>{t('ctr.filter_suppliers')}</button>
			</div>
		{/if}
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !settings}
		<div class="grid c2">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 180px"></div>{/each}</div>
	{:else if tab === 'pipeline' || tab === 'deals'}
		<div class="grid kpis">
			<div class="kpi"><span class="small muted">{t('crm.open_value')}</span><span class="value">{sum(open, 'value')}</span></div>
			<div class="kpi"><span class="small muted">{t('crm.weighted')}</span><span class="value">{sum(open, 'weighted_value')}</span></div>
			<div class="kpi"><span class="small muted">{t('crm.won_value')}</span><span class="value">{sum(won, 'value')}</span></div>
		</div>

		{#if !deals.length}
			<section class="card empty">
				<h3>{t('crm.empty_deals')}</h3>
				<p>{t('crm.empty_deals_sub')}</p>
				{#if canWrite()}<div class="row" style="justify-content: center; margin-top: 16px"><button class="btn primary" onclick={() => openDeal(null)}><Icon name="plus" size={18} />{t('crm.new_deal')}</button></div>{/if}
			</section>
		{:else if tab === 'pipeline'}
			{#if canWrite()}<p class="small muted" id="board-hint">{t('crm.board_hint')}</p>{/if}
			<div class="board" role="list" aria-label={t('crm.board')}>
				{#each settings.stages as s (s.id)}
					{@const list = byStage.get(s.id) ?? []}
					<section
						class="column {s.kind}"
						class:over={over === s.id}
						role="listitem"
						aria-labelledby="col-{s.id}"
						data-stage={s.id}
						ondragover={(e) => {
							if (!dragging) return;
							e.preventDefault();
							over = s.id;
						}}
						ondragleave={() => over === s.id && (over = null)}
						ondrop={(e) => drop(e, s)}
					>
						<header>
							<h2 id="col-{s.id}" class="strong">{stageName(s)}</h2>
							<span class="small muted">{list.length} · {sum(list, 'value')}</span>
						</header>
						<ul class="cards">
							{#each list as d (d.id)}
								<li>
									<button
										id="deal-{d.id}"
										type="button"
										class="deal"
										class:dragging={dragging === d.id}
										draggable={canWrite()}
										aria-describedby={canWrite() ? 'board-hint' : undefined}
										aria-label="{d.title}, {dealStage(d)}"
										ondragstart={(e) => {
											dragging = d.id;
											e.dataTransfer?.setData('text/plain', d.id);
											if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move';
										}}
										ondragend={() => ((dragging = null), (over = null))}
										onclick={() => openDeal(d)}
										onkeydown={(e) => cardKeys(e, d)}
									>
										<span class="strong title">{d.title}</span>
										{#if d.customer_name}<span class="small muted">{d.customer_name}</span>{/if}
										<span class="row between small">
											<span class="num">{money(d.value, d.currency)}</span>
											{#if d.stage_kind === 'open'}<span class="muted">{d.probability}%</span>{/if}
										</span>
										{#if d.expected_close || d.owner_name}
											<span class="small muted">{[d.expected_close ? date(d.expected_close) : '', d.owner_name ?? ''].filter(Boolean).join(' · ')}</span>
										{/if}
									</button>
								</li>
							{:else}
								<li class="drop small muted" aria-hidden="true">{t('crm.drop_here')}</li>
							{/each}
						</ul>
					</section>
				{/each}
			</div>
			<p class="sr-only" aria-live="polite">{announce}</p>
		{:else}
			<div class="row filters">
				<Field id="deal-stage-filter" label={t('crm.f_stage')} bind:value={stageFilter} options={[{ value: '', label: t('common.all') }, ...settings.stages.map((s) => ({ value: s.id, label: stageName(s) }))]} />
			</div>
			<div class="card flush">
				<div class="table-wrap">
					<table class="table">
						<thead>
							<tr>
								<th>{t('crm.f_title')}</th>
								<th>{t('crm.f_customer')}</th>
								<th>{t('crm.f_stage')}</th>
								<th class="num">{t('crm.f_value')}</th>
								<th class="num">{t('crm.weighted')}</th>
								<th>{t('crm.f_expected_close')}</th>
								<th>{t('crm.f_owner')}</th>
							</tr>
						</thead>
						<tbody>
							{#each listed as d (d.id)}
								<tr class="link" onclick={() => openDeal(d)}>
									<td><button type="button" class="linkish strong" onclick={(e) => (e.stopPropagation(), openDeal(d))}>{d.title}</button></td>
									<td>{d.customer_name ?? ''}</td>
									<td><span class="badge" class:ok={d.stage_kind === 'won'} class:danger={d.stage_kind === 'lost'}>{dealStage(d)}</span></td>
									<td class="num">{money(d.value, d.currency)}</td>
									<td class="num">{money(d.weighted_value, d.currency)}</td>
									<td>{date(d.expected_close)}</td>
									<td>{d.owner_name ?? ''}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			</div>
		{/if}
	{:else if tab === 'tasks'}
		{#if !tasks}
			<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
		{:else if !tasks.length}
			<section class="card empty">
				<h3>{t('crm.empty_tasks')}</h3>
				<p>{t('crm.empty_tasks_sub')}</p>
			</section>
		{:else}
			<section class="card flush">
				<ul class="list">
					{#each tasks as x (x.id)}
						<li class="list-item task">
							<input type="checkbox" checked={x.done} disabled={!canWrite()} aria-label={t('crm.task_done_label', { title: x.title })} onchange={() => toggleTask(x)} />
							<button type="button" class="grow stack tight linkish" onclick={() => openTask(x)}>
								<span class="strong" class:done={x.done}>{x.title}</span>
								<span class="small muted">
									{#if x.due_at}{t('crm.due', { date: dateTime(x.due_at) })}{:else if x.due_date}{t('crm.due', { date: date(x.due_date) })}{/if}
									{#if x.assignee_name}{' · '}{x.assignee_name}{/if}
									{#if x.customer_id}{' · '}{customers.find((c) => c.id === x.customer_id)?.name ?? ''}{/if}
									{#if x.deal_id}{' · '}{deals.find((d) => d.id === x.deal_id)?.title ?? ''}{/if}
								</span>
							</button>
							{#if x.overdue}<span class="badge danger">{t('crm.overdue')}</span>{/if}
						</li>
					{/each}
				</ul>
			</section>
		{/if}
	{:else if !contracts}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
	{:else if !shownContracts.length}
		<section class="card empty">
			<h3>{t('ctr.empty')}</h3>
			<p>{t('ctr.empty_sub')}</p>
		</section>
	{:else}
		<section class="card flush">
			<ul class="list">
				{#each shownContracts as c (c.id)}
					<li>
						<button type="button" class="list-item linkish wide" onclick={() => openContract(c)}>
							<Icon name="file" size={20} />
							<span class="grow stack tight">
								<span class="strong">{c.title}</span>
								<span class="small muted">
									{c.party === 'customer' ? (c.customer_name ?? '') : (c.supplier_name ?? '')} · {tc('ctr.party', c.party)}{#if c.term_end}{' · '}{t('ctr.until', { date: date(c.term_end) })}{/if}
								</span>
							</span>
							{#if c.suggestion}<span class="badge info">AI</span>{/if}
							<span class="badge" class:ok={c.state === 'active'} class:warn={c.state === 'expired'}>{tc('ctr.status', c.state)}</span>
						</button>
					</li>
				{/each}
			</ul>
		</section>
	{/if}
</div>

<CrmImport {cid} bind:open={importOpen} resume={resumeImport} onimported={() => (load(cid), (tasks = null), tab === 'tasks' && loadTasks())} />

<Modal bind:open={dealOpen} title={editingDeal ? editingDeal.title : t('crm.new_deal')} wide>
	{#if dealOpen && settings}
		{#key editingDeal}
			<DealForm {cid} deal={editingDeal} {settings} {members} {customers} onsaved={dealSaved} ondeleted={dealDeleted} />
		{/key}
	{/if}
</Modal>

<Modal bind:open={taskOpen} title={editingTask ? t('crm.edit_task') : t('crm.new_task')} wide>
	{#if taskOpen}
		{#key editingTask}
			<TaskForm {cid} task={editingTask} {members} {customers} {deals} onsaved={taskSaved} ondeleted={() => ((taskOpen = false), loadTasks())} />
		{/key}
	{/if}
</Modal>

<Modal bind:open={contractOpen} title={editingContract ? editingContract.title : t('ctr.upload')} wide>
	{#if contractOpen}
		{#key editingContract}
			<ContractForm
				{cid}
				contract={editingContract}
				{customers}
				onsaved={contractSaved}
				ondeleted={() => {
					contracts = (contracts ?? []).filter((x) => x.id !== editingContract?.id);
					contractOpen = false;
				}}
			/>
		{/key}
	{/if}
</Modal>

<Modal bind:open={stagesOpen} title={t('crm.stages')} wide>
	{#if stagesOpen && draft}
		<form class="stack" onsubmit={saveStages} novalidate>
			<p class="small muted">{t('crm.stages_sub')}</p>
			{#if stageErrors.stages}<div class="alert danger" role="alert">{tc('v', stageErrors.stages)}</div>{/if}
			{#each draft.stages as s, i (s.id)}
				<div class="row stage">
					<Field id="st-name-{i}" label={t('crm.stage_name')} bind:value={s.name} error={stageErrors[`stages.${i}.name`]} maxlength={60} />
					<Field id="st-prob-{i}" label={t('crm.stage_probability')} bind:value={s.probability} type="number" min="0" max="100" error={stageErrors[`stages.${i}.probability`]} />
					<Field id="st-kind-{i}" label={t('crm.stage_kind')} bind:value={s.kind} options={['open', 'won', 'lost'].map((k) => ({ value: k, label: tc('crm.kind', k) }))} />
					<div class="row tools">
						<button type="button" class="btn ghost icon sm" aria-label="{t('crm.move_up')}: {s.name}" disabled={i === 0} onclick={() => shift(i, -1)}><span aria-hidden="true">↑</span></button>
						<button type="button" class="btn ghost icon sm" aria-label="{t('crm.move_down')}: {s.name}" disabled={i === draft.stages.length - 1} onclick={() => shift(i, 1)}><span aria-hidden="true">↓</span></button>
						<button type="button" class="btn ghost icon sm" aria-label="{t('crm.remove_stage')}: {s.name}" onclick={() => draft!.stages.splice(i, 1)}><Icon name="trash" size={16} /></button>
					</div>
				</div>
			{/each}
			<div><button type="button" class="btn sm" onclick={addStage} disabled={draft.stages.length >= 20}><Icon name="plus" size={16} />{t('crm.add_stage')}</button></div>
			<label class="check"><input type="checkbox" bind:checked={draft.private_notes} /><span>{t('crm.private_notes')}</span></label>
			<p class="small muted">{t('crm.private_notes_hint')}</p>
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (stagesOpen = false)}>{t('common.cancel')}</button>
				<button class="btn primary" type="submit">{t('common.save')}</button>
			</div>
		</form>
	{/if}
</Modal>

<style>
	.filters {
		margin-block-end: var(--s2);
		gap: var(--s2);
		align-items: flex-end;
	}
	.filters .tabs {
		margin: 0;
	}
	.check.small {
		min-height: 0;
	}
	.board {
		display: grid;
		grid-auto-flow: column;
		grid-auto-columns: minmax(240px, 1fr);
		gap: var(--s2);
		overflow-x: auto;
		padding-block-end: var(--s1);
		scroll-snap-type: x mandatory;
		margin-block-start: var(--s2);
	}
	.column {
		display: flex;
		flex-direction: column;
		gap: var(--s1);
		min-height: 200px;
		padding: var(--s1);
		border-radius: var(--radius);
		background: var(--surface-2);
		border: 2px dashed transparent;
		scroll-snap-align: start;
		transition: border-color 0.15s var(--ease);
	}
	.column.over {
		border-color: var(--accent);
	}
	.column header {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: var(--s1);
		border-block-start: 3px solid var(--border-strong);
	}
	.column.won header {
		border-block-start-color: var(--ok);
	}
	.column.lost header {
		border-block-start-color: var(--danger);
	}
	.column h2 {
		font-size: 1rem;
		margin: 0;
	}
	.cards {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--s1);
		flex: 1;
	}
	.deal {
		display: flex;
		flex-direction: column;
		gap: 4px;
		width: 100%;
		padding: var(--s2);
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		background: var(--surface);
		color: inherit;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.deal[draggable='true'] {
		cursor: grab;
	}
	.deal:hover,
	.deal:focus-visible {
		border-color: var(--accent);
	}
	.deal.dragging {
		opacity: 0.5;
	}
	.deal .title {
		overflow-wrap: anywhere;
	}
	.drop {
		padding: var(--s2);
		text-align: center;
		border: 1px dashed var(--border-strong);
		border-radius: var(--radius-sm);
	}
	.linkish {
		border: 0;
		background: none;
		padding: 0;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.linkish.wide {
		width: 100%;
		padding: var(--s2);
	}
	.linkish.wide:hover {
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
	.stage {
		align-items: flex-end;
		flex-wrap: nowrap;
		gap: var(--s1);
	}
	.stage > :global(.field) {
		flex: 1;
		min-width: 0;
	}
	.tools {
		flex: none;
		gap: 2px;
		padding-block-end: 6px;
	}
	@media (max-width: 639px) {
		.board {
			grid-auto-columns: 82%;
		}
		.stage {
			flex-wrap: wrap;
		}
	}
</style>
