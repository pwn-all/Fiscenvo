<script lang="ts" module>
	import type { IconName } from './Icon.svelte';
	export type Target = { href: string; label: string; en?: string; icon: IconName; section?: string };
</script>

<script lang="ts">
	// Quick search ("go to"): a combobox over the pages, settings tabs and "new …" actions the member reaches.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { search } from '#lib/quicksearch.ts';
	import Icon from './Icon.svelte';

	let {
		items,
		onpick,
		all = false,
		autofocus = false,
		query = $bindable('')
	}: { items: Target[]; onpick: (href: string) => void; /** List everything while the query is empty. */ all?: boolean; autofocus?: boolean; query?: string } = $props();

	const uid = $props.id();
	const shown = $derived(query.trim() || all ? search(items, query) : []);
	let active = $state(0);
	let list = $state<HTMLElement>();
	$effect(() => {
		void query;
		active = 0;
	});

	function key(e: KeyboardEvent) {
		if (!shown.length) return;
		if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
			e.preventDefault();
			active = (active + (e.key === 'ArrowDown' ? 1 : -1) + shown.length) % shown.length;
			list?.children[active]?.scrollIntoView({ block: 'nearest' });
		} else if (e.key === 'Enter') {
			e.preventDefault();
			onpick(shown[active]!.href);
		}
	}
</script>

<div>
	<!-- svelte-ignore a11y_autofocus -->
	<input
		type="search"
		role="combobox"
		aria-label={t('common.search')}
		aria-expanded={shown.length > 0}
		aria-controls="{uid}-list"
		aria-autocomplete="list"
		aria-activedescendant={shown.length ? `${uid}-${active}` : undefined}
		placeholder={t('nav.search_ph')}
		autocomplete="off"
		spellcheck="false"
		{autofocus}
		bind:value={query}
		onkeydown={key}
	/>
	{#if query.trim() || all}
		<!-- A fixed height in the palette: the dialog does not jump as the results change. -->
		<div class="results" class:all>
			<ul id="{uid}-list" role="listbox" aria-label={t('common.search')} bind:this={list}>
				{#each shown as h, i (h.href)}
					<!-- The keys work on the combobox field (aria-activedescendant), as the ARIA pattern has it. -->
					<!-- svelte-ignore a11y_click_events_have_key_events -->
					<li id="{uid}-{i}" role="option" tabindex="-1" aria-selected={i === active} onclick={() => onpick(h.href)} onpointermove={() => (active = i)}>
						<Icon name={h.icon} size={18} /><span class="grow">{h.label}</span>{#if h.section}<span class="small muted">{h.section}</span>{/if}
					</li>
				{/each}
			</ul>
			{#if !shown.length}<p class="muted none" role="status">{t('nav.search_none')}</p>{/if}
		</div>
	{/if}
</div>

<style>
	.results {
		max-height: min(400px, 55dvh);
		margin-block-start: 8px;
		overflow-y: auto;
	}
	.all {
		height: min(400px, 55dvh);
	}
	ul {
		margin: 0;
		padding: 0;
		list-style: none;
	}
	li {
		display: flex;
		align-items: center;
		gap: 12px;
		min-height: 44px;
		padding: 0 12px;
		border-radius: 12px;
		cursor: pointer;
	}
	li[aria-selected='true'] {
		background: var(--surface-2);
	}
	.none {
		padding: 12px;
	}
</style>
