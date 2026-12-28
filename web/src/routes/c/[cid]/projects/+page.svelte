<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { canWrite, errorText, level, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, num } from '#lib/format.ts';
	import type { Member, Project, ProjectDetail, ProjectList, Timesheet as Sheet } from '#lib/projects.ts';
	import ProjectForm from '#lib/components/ProjectForm.svelte';
	import ProjectTimer from '#lib/components/ProjectTimer.svelte';
	import Timesheet from '#lib/components/Timesheet.svelte';
	import TimeEntryForm from '#lib/components/TimeEntryForm.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	// Projects show their invoices and expenses (`access::route_scope`): without sales and purchases a member
	// keeps time tracking only, with the active projects' names the timesheet gives.
	const books = level('sales') !== 'none' && level('purchases') !== 'none';
	let projects = $state<Project[] | null>(null);
	let names = $state<{ id: string; name: string }[] | null>(null);
	let members = $state<Member[]>([]);
	let error = $state('');
	let closed = $state(false);
	let tab = $state<'projects' | 'timesheet'>(!books || page.url.searchParams.get('tab') === 'timesheet' ? 'timesheet' : 'projects');
	let creating = $state(false);
	let logging = $state(false);
	let version = $state(0);

	async function load(id: string) {
		error = '';
		try {
			if (books) ({ projects, members } = await get<ProjectList>(`/api/companies/${id}/projects`));
			else names = (await get<Sheet>(`/api/companies/${id}/timesheet`)).projects;
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const id = cid;
		untrack(async () => {
			projects = null;
			await load(id);
			if (page.url.searchParams.has('new') && canWrite() && books) creating = true;
		});
	});

	const active = $derived((projects ?? []).filter((p) => p.status === 'active'));
	const picks = $derived(books ? projects && active.map((p) => ({ id: p.id, name: p.name })) : names);
	const shown = $derived((projects ?? []).filter((p) => closed || p.status === 'active'));
	const changed = () => {
		version++;
		load(cid);
	};

	function created(p: ProjectDetail) {
		creating = false;
		toast(t('pj.saved'));
		goto(`/c/${cid}/projects/${p.id}`);
	}

	const pct = (v: string | null) => Math.min(100, Number(v ?? 0));
</script>

<svelte:head><title>{t('pj.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('pj.title')}</h1>
			<p class="muted small">{t('pj.sub')}</p>
		</div>
		<div class="row">
			{#if picks?.length}<button class="btn" onclick={() => (logging = true)}><Icon name="plus" size={18} />{t('pj.log_time')}</button>{/if}
			{#if canWrite() && books}<button class="btn primary" onclick={() => (creating = true)}><Icon name="plus" size={18} />{t('pj.new')}</button>{/if}
		</div>
	</div>

	{#if picks}
		<ProjectTimer {cid} projects={picks} onchange={changed} />
	{/if}

	{#if books}
		<div class="row filters">
			<div class="tabs seg" role="tablist" aria-label={t('pj.title')}>
				<button role="tab" aria-selected={tab === 'projects'} onclick={() => (tab = 'projects')}>{t('pj.tab_projects')}</button>
				<button role="tab" aria-selected={tab === 'timesheet'} onclick={() => (tab = 'timesheet')}>{t('pj.tab_timesheet')}</button>
			</div>
			{#if tab === 'projects'}<label class="check small"><input type="checkbox" bind:checked={closed} /><span>{t('pj.show_closed')}</span></label>{/if}
		</div>
	{/if}

	{#if tab === 'timesheet'}
		<Timesheet {cid} {version} />
	{:else if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !projects}
		<div class="grid c2">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 180px"></div>{/each}</div>
	{:else if !shown.length}
		<section class="card empty">
			<h3>{t('pj.empty')}</h3>
			<p>{t('pj.empty_sub')}</p>
			{#if canWrite()}<div class="row" style="justify-content: center; margin-top: 16px"><button class="btn primary" onclick={() => (creating = true)}><Icon name="plus" size={18} />{t('pj.new')}</button></div>{/if}
		</section>
	{:else}
		<div class="grid c2 cards">
			{#each shown as p (p.id)}
				<a class="card project fade-in" href="/c/{cid}/projects/{p.id}">
					<div class="row between">
						<span class="stack tiny grow">
							<span class="strong name" dir="auto">{p.name}</span>
							<span class="small muted">{p.customer_name ?? t('pj.customer_none')} · {tc('pj.billing', p.billing)}</span>
						</span>
						{#if p.status !== 'active'}<span class="badge">{tc('pj.status', p.status)}</span>{/if}
					</div>
					<div class="facts">
						<span class="stack tiny"><span class="small muted">{t('pj.hours')}</span><span class="value">{num(p.figures.hours, 2)}</span></span>
						<span class="stack tiny"><span class="small muted">{t('pj.unbilled_work')}</span><span class="value">{money(p.figures.unbilled_time, p.currency)}</span></span>
						<span class="stack tiny"><span class="small muted">{t('pj.revenue')}</span><span class="value">{money(p.figures.revenue)}</span></span>
					</div>
					{#if p.budget_hours}
						<div class="stack tiny">
							<span class="row between small muted"><span>{t('pj.budget')}</span><span>{t('pj.used_of', { used: num(p.figures.hours, 2), budget: t('pj.h', { n: num(p.budget_hours, 2) }) })}</span></span>
							<span class="bar" class:over={Number(p.figures.hours_used_percent) > 100}><span style="width: {pct(p.figures.hours_used_percent)}%"></span></span>
						</div>
					{:else if p.budget_amount}
						<div class="stack tiny">
							<span class="row between small muted"><span>{t('pj.budget')}</span><span>{t('pj.used_of', { used: p.figures.used_amount === null ? '—' : money(p.figures.used_amount), budget: money(p.budget_amount) })}</span></span>
							<span class="bar" class:over={Number(p.figures.amount_used_percent) > 100}><span style="width: {pct(p.figures.amount_used_percent)}%"></span></span>
						</div>
					{/if}
				</a>
			{/each}
		</div>
	{/if}
</div>

<Modal bind:open={creating} title={t('pj.new')} wide>
	{#if creating}<ProjectForm {cid} {members} onsaved={created} oncancel={() => (creating = false)} />{/if}
</Modal>

<Modal bind:open={logging} title={t('pj.log_time')}>
	{#if logging}<TimeEntryForm {cid} projects={picks ?? []} onsaved={() => ((logging = false), changed())} />{/if}
</Modal>

<style>
	.filters {
		margin-block-end: var(--s2);
		gap: var(--s2);
	}
	.filters .tabs {
		margin: 0;
	}
	.check.small {
		min-height: 0;
	}
	.project {
		display: flex;
		flex-direction: column;
		gap: var(--s2);
		color: inherit;
		text-decoration: none;
		transition:
			transform 0.25s var(--ease),
			box-shadow 0.25s var(--ease);
	}
	.project:hover {
		transform: translateY(-2px);
		text-decoration: none;
	}
	.name {
		font-size: 1.1rem;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.stack.tiny {
		gap: 2px;
	}
	.facts {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: var(--s1);
	}
	.value {
		font-size: 1.15rem;
		letter-spacing: -0.02em;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.bar {
		display: block;
		height: 8px;
		border-radius: 999px;
		background: var(--surface-2);
		overflow: hidden;
	}
	.bar > span {
		display: block;
		height: 100%;
		border-radius: 999px;
		background: var(--accent);
		transition: width 0.6s var(--ease);
	}
	.bar.over > span {
		background: var(--warn);
	}
</style>
