<script lang="ts">
	// The practice view: every company of the signed-in person, with what needs attention.
	import { onMount } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import Icon from '#lib/components/Icon.svelte';

	type Due = { period_start: string; due_date: string; days_left: number; status: string; state: string } | null;
	type Row = {
		id: string;
		name: string;
		role: string;
		available: boolean;
		ai_enabled?: boolean;
		receivable?: string;
		overdue?: string;
		overdue_count?: number;
		draft_count?: number;
		tax_configured?: boolean;
		vat?: Due;
		ct?: Due;
		approvals?: number;
		last_bank_import?: string | null;
		excise?: Due;
		wps?: { due_date: string } | null;
		gpssa?: { due_date: string } | null;
	};
	type Job = { id: string; title: string; due_date: string | null; source: string; done: boolean; company: string };
	type View = { companies: Row[]; total: number; truncated: boolean };
	type Filter = 'all' | 'soon' | 'overdue' | 'review';
	type Sort = 'deadline' | 'overdue' | 'name';

	let view = $state<View | null>(null);
	let error = $state('');
	let filter = $state<Filter>('all');
	let sort = $state<Sort>('deadline');
	let board = $state<Job[] | null>(null);
	let boardKind = $state('all');
	let busy = $state(false);

	async function loadBoard() {
		const res = await get<{ companies: { name: string; available: boolean; tasks?: { id: string; title: string; due_date: string | null; source: string; done: boolean }[] }[] }>('/api/practice/board');
		board = res.companies.flatMap((c) => (c.tasks ?? []).map((task) => ({ ...task, company: c.name })));
	}

	onMount(async () => {
		try {
			view = await get<View>('/api/practice');
			await loadBoard();
		} catch (e) {
			error = errorText(e);
		}
	});

	async function createJobs() {
		const companies = (view?.companies ?? []).filter((c) => c.available).map((c) => c.id);
		if (!companies.length) return;
		busy = true;
		try {
			await post('/api/practice/jobs', { companies, kinds: JOBS });
			await loadBoard();
			toast(t('pr.jobs_done'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	const JOBS = ['vat', 'ct', 'excise', 'wps', 'gpssa', 'reconciliation', 'close', 'pack'];
	// `practice:<kind>:<period>`: the kind and the period the job is for.
	const jobOf = (j: Job) => (j.source ?? '').split(':');
	const shownJobs = $derived((board ?? []).filter((j) => boardKind === 'all' || jobOf(j)[1] === boardKind));

	const next = (r: Row): Due => [r.vat, r.ct].filter((d): d is NonNullable<Due> => !!d).sort((a, b) => a.due_date.localeCompare(b.due_date))[0] ?? null;
	const late = (r: Row) => [r.vat, r.ct].some((d) => d && d.days_left < 0);
	const owing = (r: Row) => Number(r.overdue ?? 0) > 0;
	const review = (r: Row) => (r.approvals ?? 0) > 0 || [r.vat, r.ct].some((d) => d?.status === 'in_review');
	const matches = (r: Row) =>
		filter === 'all' ||
		(filter === 'soon' && !!next(r) && next(r)!.days_left >= 0 && next(r)!.days_left <= 14) ||
		(filter === 'overdue' && (late(r) || owing(r))) ||
		(filter === 'review' && review(r));
	const rows = $derived(
		(view?.companies ?? []).filter(matches).sort((a, b) => {
			if (sort === 'name') return a.name.localeCompare(b.name);
			if (sort === 'overdue') return Number(b.overdue ?? 0) - Number(a.overdue ?? 0);
			return (next(a)?.due_date ?? '9999').localeCompare(next(b)?.due_date ?? '9999');
		})
	);
</script>

<svelte:head><title>{t('pr.title')} · {t('app.name')}</title></svelte:head>

{#snippet deadline(label: string, d: Due)}
	<div class="stack tiny">
		<span class="small muted">{label}</span>
		{#if d}
			<span class:late={d.days_left < 0}>
				{#if d.days_left < 0}{t('pr.overdue_since', { date: date(d.due_date) })}{:else}{t('pr.due_in', { date: date(d.due_date), days: String(d.days_left) })}{/if}
			</span>
		{:else}
			<span class="muted">—</span>
		{/if}
	</div>
{/snippet}

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('pr.title')}</h1>
			<p class="muted small">{t('pr.intro')}</p>
		</div>
	</div>

	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !view}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 110px"></div>{/each}</div>
	{:else}
		<div class="row wrap between controls">
			<div class="pills" role="radiogroup" aria-label={t('pr.title')}>
				{#each ['all', 'soon', 'overdue', 'review'] as const as f (f)}
					<button type="button" class="pill" class:on={filter === f} role="radio" aria-checked={filter === f} onclick={() => (filter = f)}>{tc('pr.filter', f)}</button>
				{/each}
			</div>
			<label class="row sort">
				<span class="small muted">{t('pr.sort')}</span>
				<select bind:value={sort}>
					{#each ['deadline', 'overdue', 'name'] as const as s (s)}<option value={s}>{tc('pr.sort', s)}</option>{/each}
				</select>
			</label>
		</div>
		{#if view.truncated}<p class="small muted">{t('pr.truncated')}</p>{/if}
		{#if !rows.length}<p class="muted">{t('pr.empty')}</p>{/if}
		<ul class="companies">
			{#each rows as r (r.id)}
				<li class="card stack tight">
					<div class="row between wrap">
						<a class="name row" href="/c/{r.id}"><Icon name="building" size={18} /><strong class="ellipsis">{r.name}</strong></a>
						<span class="row">
							<span class="badge">{tc('role', r.role)}</span>
							{#if r.ai_enabled}<span class="badge info">{t('pr.ai')}</span>{/if}
						</span>
					</div>
					{#if !r.available}
						<p class="small muted">{t('pr.unavailable')}</p>
					{:else}
						<div class="figures">
							{#if r.tax_configured}
								{@render deadline(t('pr.vat'), r.vat ?? null)}
								{@render deadline(t('pr.ct'), r.ct ?? null)}
							{:else}
								<div class="stack tiny"><span class="small muted">{t('pr.vat')}</span><span class="muted">{t('pr.no_calendar')}</span></div>
							{/if}
							<div class="stack tiny"><span class="small muted">{t('pr.receivable')}</span><span dir="ltr">{money(r.receivable)}</span></div>
							<div class="stack tiny">
								<span class="small muted">{t('pr.overdue')}</span>
								<span dir="ltr" class:late={owing(r)}>{money(r.overdue)}{#if r.overdue_count} · {r.overdue_count}{/if}</span>
							</div>
							<div class="stack tiny"><span class="small muted">{t('pr.drafts')}</span><span>{r.draft_count ?? 0}</span></div>
							{@render deadline(t('pr.excise'), r.excise ?? null)}
							<div class="stack tiny"><span class="small muted">{t('pr.wps')}</span><span>{r.wps?.due_date ? date(r.wps.due_date) : '—'}</span></div>
							<div class="stack tiny"><span class="small muted">{t('pr.gpssa')}</span><span>{r.gpssa?.due_date ? date(r.gpssa.due_date) : '—'}</span></div>
							{#if r.role === 'owner' || r.role === 'admin'}
								<div class="stack tiny"><span class="small muted">{t('pr.approvals')}</span><span class:late={(r.approvals ?? 0) > 0}>{r.approvals ?? 0}</span></div>
							{/if}
							<div class="stack tiny">
								<span class="small muted">{t('pr.last_import')}</span>
								<span>{r.last_bank_import ? dateTime(r.last_bank_import) : t('pr.never')}</span>
							</div>
						</div>
						<div class="row wrap links">
							<a class="btn ghost sm" href="/c/{r.id}/tax">{t('pr.vat')}</a>
							<a class="btn ghost sm" href="/c/{r.id}/invoices">{t('pr.receivable')}</a>
							{#if (r.approvals ?? 0) > 0}<a class="btn ghost sm" href="/c/{r.id}/approvals">{t('pr.approvals')}</a>{/if}
							<a class="btn sm" href="/c/{r.id}">{t('pr.open')}</a>
						</div>
					{/if}
				</li>
			{/each}
		</ul>
		<section class="stack board" aria-labelledby="pr-board">
			<div class="row between wrap">
				<h2 id="pr-board">{t('pr.board')}</h2>
				<button class="btn primary" type="button" disabled={busy} onclick={createJobs}>{t('pr.jobs')}</button>
			</div>
			<label class="row sort">
				<span class="small muted">{t('pr.board_kind')}</span>
				<select bind:value={boardKind}>
					{#each ['all', ...JOBS] as k (k)}
						<option value={k}>{k === 'all' ? tc('pr.filter', 'all') : tc('pr.job', k)}</option>
					{/each}
				</select>
			</label>
			{#if !shownJobs.length}
				<p class="muted">{t('pr.board_empty')}</p>
			{:else}
				<ul class="companies">
					{#each shownJobs as j (j.id)}
						<li class="card row between wrap">
							<span><strong>{j.company}</strong> · {jobOf(j)[1] ? tc('pr.job', jobOf(j)[1]) : j.title}</span>
							<span>{j.due_date ? date(j.due_date) : '—'}{#if j.done} · ✓{/if}</span>
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	{/if}
</div>

<style>
	.board {
		margin-block-start: 28px;
	}
	.controls {
		gap: 10px;
		margin-bottom: 12px;
	}
	.pills {
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
	}
	.pill {
		border: 1px solid var(--border);
		border-radius: 999px;
		padding: 6px 12px;
		background: transparent;
		color: inherit;
		cursor: pointer;
	}
	.pill.on {
		background: var(--accent, #c8e2ff);
		color: var(--on-accent, #000);
		border-color: transparent;
	}
	.sort {
		gap: 8px;
	}
	.companies {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 12px;
	}
	.name {
		gap: 8px;
		color: inherit;
		text-decoration: none;
		min-width: 0;
	}
	.figures {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
		gap: 10px 16px;
	}
	.late {
		color: var(--danger, #e5484d);
	}
	.links {
		gap: 6px;
	}
</style>
