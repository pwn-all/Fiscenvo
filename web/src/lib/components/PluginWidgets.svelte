<script lang="ts">
	// Dashboard widgets from plugins: a number, a short list or a small table, each under its plugin's name.
	import { untrack } from 'svelte';
	import { get } from '#lib/api.ts';
	import { i18n, t } from '#lib/i18n/index.svelte.ts';
	import { loc, widgetKind, type Table, type Widget } from '#lib/plugins.ts';

	// `refresh` changes after a plugin action ran, so counters and lists show its effect.
	let { cid, refresh = 0 }: { cid: string; refresh?: number } = $props();
	let widgets = $state<Widget[]>([]);

	$effect(() => {
		const path = `/api/companies/${cid}/plugins/widgets`;
		void refresh;
		// A widget is a bonus: a failure (no plugins, plugins off) shows nothing.
		untrack(() => get<Widget[]>(path).then((w) => (widgets = w), () => (widgets = [])));
	});
</script>

{#if widgets.length}
	<div class="widgets">
		{#each widgets as w (w.install + w.widget)}
			{@const kind = widgetKind(w.data)}
			<section class="card stack tight">
				<div class="stack tiny">
					<h2>{loc(w.title, i18n.locale)}</h2>
					<span class="small muted">{t('plg.widget_by', { name: w.plugin })}</span>
				</div>
				{#if kind === 'list'}
					<ul class="small">{#each (w.data as string[]).slice(0, 10) as x, i (i)}<li>{x}</li>{/each}</ul>
				{:else if kind === 'table'}
					{@const tb = w.data as Table}
					<div class="table-wrap">
						<table class="table small">
							<thead><tr>{#each tb.columns as c, i (i)}<th>{c}</th>{/each}</tr></thead>
							<tbody>{#each tb.rows.slice(0, 10) as row, i (i)}<tr>{#each row as cell, j (j)}<td>{cell ?? ''}</td>{/each}</tr>{/each}</tbody>
						</table>
					</div>
				{:else}
					{@const d = w.data as number | string | { value: number | string; caption?: string }}
					<p class="big">{typeof d === 'object' ? d.value : d}</p>
					{#if typeof d === 'object' && d.caption}<p class="small muted">{d.caption}</p>{/if}
				{/if}
			</section>
		{/each}
	</div>
{/if}

<style>
	.widgets {
		display: grid;
		gap: var(--s2);
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 280px), 1fr));
		margin-block-start: var(--s2);
	}
	.tiny {
		gap: 2px;
	}
	h2 {
		font-size: 1rem;
	}
	.big {
		margin: 0;
		font-size: 2rem;
		font-weight: 600;
		overflow-wrap: anywhere;
	}
	ul {
		margin: 0;
		padding-inline-start: 18px;
	}
	.table th,
	.table td {
		padding: 8px;
	}
</style>
