<script lang="ts">
	// Saved custom reports of the company (docs/REPORTS.md): open one to run, export or change it.
	import { untrack } from 'svelte';
	import { get } from '#lib/api.ts';
	import { canWrite, errorText, isAdmin } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { fieldLabel, type SavedReport } from '#lib/reports.ts';
	import Icon from '#lib/components/Icon.svelte';

	let { cid }: { cid: string } = $props();
	let reports = $state<SavedReport[] | null>(null);
	let error = $state('');

	async function load(id: string) {
		try {
			reports = await get<SavedReport[]>(`/api/companies/${id}/custom-reports`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});

	const grouping = (r: SavedReport) => (r.group_by ? (r.group_by === 'month' || r.group_by === 'quarter' ? tc('rb.group', r.group_by) : fieldLabel(r.group_by)) : '');
</script>

<div class="stack">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !reports}
		<div class="skeleton" style="height: 200px"></div>
	{:else if !reports.length}
		<section class="card empty stack">
			<Icon name="chart" size={28} />
			<h3>{t('rb.none_title')}</h3>
			<p class="muted">{t('rb.none_body')}</p>
			{#if canWrite()}<div><a class="btn primary" href="/c/{cid}/reports/new"><Icon name="plus" size={18} />{t('rb.new')}</a></div>{/if}
		</section>
	{:else}
		<div class="row between wrap">
			<p class="muted small grow">{t('rb.subtitle')}</p>
			<div class="row wrap">
				{#if isAdmin()}<a class="btn ghost" href="/c/{cid}/settings?tab=packs"><Icon name="send" size={18} />{t('rb.packs_link')}</a>{/if}
				{#if canWrite()}<a class="btn primary" href="/c/{cid}/reports/new"><Icon name="plus" size={18} />{t('rb.new')}</a>{/if}
			</div>
		</div>
		<section class="card flush">
			<ul class="list">
				{#each reports as r (r.id)}
					<li>
						<a class="list-item" href="/c/{cid}/reports/{r.id}">
							<span class="ico" aria-hidden="true"><Icon name={r.chart ? 'chart' : 'book'} size={18} /></span>
							<span class="stack tight grow text">
								<strong class="ellipsis" dir="auto">{r.name}</strong>
								<span class="small muted">
									{tc('rb.src', r.source)}{#if r.group_by}{' · '}{t('rb.group_by')} {grouping(r)}{/if} · {t('rb.updated', { date: dateTime(r.updated_at) })}
								</span>
							</span>
							<Icon name="chevron" size={18} />
						</a>
					</li>
				{/each}
			</ul>
		</section>
	{/if}
</div>

<style>
	.ico {
		display: grid;
		place-items: center;
		flex: none;
		width: 36px;
		height: 36px;
		border-radius: 50%;
		background: var(--surface-2);
		color: var(--muted);
	}
	.text {
		min-width: 0;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
</style>
