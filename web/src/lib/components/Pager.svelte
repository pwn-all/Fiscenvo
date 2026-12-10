<script lang="ts">
	// Rows-per-page select + previous/next + compact page numbers. RTL-safe; the size is remembered.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { pageWindow, paginate } from '#lib/paging.ts';
	import Icon from './Icon.svelte';

	let {
		total,
		page = $bindable(1),
		size = $bindable(10),
		sizes = [10, 25, 50],
		storageKey
	}: { total: number; page: number; size: number; sizes?: number[]; storageKey?: string } = $props();

	const info = $derived(paginate(total, page, size));
	const pages = $derived(pageWindow(info.page, info.pages));

	function setSize(e: Event) {
		size = Number((e.currentTarget as HTMLSelectElement).value);
		page = 1;
		if (storageKey) localStorage.setItem(storageKey, String(size));
	}
</script>

<nav class="pager" aria-label={t('pager.label')}>
	<label class="rows small">
		<span>{t('pager.rows')}</span>
		<select value={size} onchange={setSize}>
			{#each sizes as s (s)}<option value={s}>{s}</option>{/each}
		</select>
	</label>
	<span class="small muted range" aria-live="polite">{t('pager.range', { from: total ? info.start + 1 : 0, to: info.end, total })}</span>
	<div class="row nums">
		<button type="button" class="btn ghost icon sm" aria-label={t('pager.prev')} disabled={info.page <= 1} onclick={() => (page = info.page - 1)}>
			<span class="flip prev"><Icon name="chevron" size={18} /></span>
		</button>
		{#each pages as n, i (i)}
			{#if n === null}
				<span class="gap" aria-hidden="true">…</span>
			{:else}
				<button
					type="button"
					class="btn sm num {n === info.page ? 'primary' : 'ghost'}"
					aria-label={t('pager.page', { n })}
					aria-current={n === info.page ? 'page' : undefined}
					onclick={() => (page = n)}>{n}</button
				>
			{/if}
		{/each}
		<button type="button" class="btn ghost icon sm" aria-label={t('pager.next')} disabled={info.page >= info.pages} onclick={() => (page = info.page + 1)}>
			<span class="flip"><Icon name="chevron" size={18} /></span>
		</button>
	</div>
</nav>

<style>
	.pager {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 8px 16px;
		padding: 12px 16px;
		border-block-start: 1px solid var(--border);
	}
	.rows {
		display: flex;
		align-items: center;
		gap: 8px;
	}
	.rows select {
		width: auto;
		min-height: 36px;
		padding-block: 4px;
	}
	.nums {
		gap: 2px;
	}
	.num {
		min-width: 36px;
		justify-content: center;
		font-variant-numeric: tabular-nums;
	}
	.gap {
		padding-inline: 4px;
		color: var(--muted);
	}
	.flip {
		display: inline-flex;
	}
	.prev {
		transform: scaleX(-1);
	}
	:global([dir='rtl']) .flip {
		transform: scaleX(-1);
	}
	:global([dir='rtl']) .flip.prev {
		transform: none;
	}
	@media (max-width: 639px) {
		.range {
			order: -1;
			width: 100%;
		}
	}
</style>
