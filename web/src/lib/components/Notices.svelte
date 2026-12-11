<script lang="ts">
	// Notices (regulatory deadlines from GET /filings, licence renewal). Each can be dismissed; the
	// choice is remembered per company on this device, keyed by notice so a new date shows again.
	// `compact`: one soft strip of pills (dashboard) instead of full-width alerts.
	import { fade } from 'svelte/transition';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import type { Notice } from '#lib/notices.ts';
	import Icon from './Icon.svelte';

	let { notices, cid, compact = false }: { notices: Notice[]; cid: string; compact?: boolean } = $props();

	const storeKey = $derived(`notices_dismissed:${cid}`);
	let dismissed = $state<string[]>(read());
	function read(): string[] {
		try {
			return JSON.parse(localStorage.getItem(`notices_dismissed:${cid}`) ?? '[]');
		} catch {
			return [];
		}
	}
	const id = (n: Notice) => n.key ?? `${n.code}:${n.date}`;
	const tone = (n: Notice) => n.tone ?? (n.code === 'einvoicing_golive' ? 'info' : 'warn');
	const shown = $derived(notices.filter((n) => !dismissed.includes(id(n))));

	function dismiss(n: Notice) {
		dismissed = [...dismissed, id(n)].slice(-50);
		localStorage.setItem(storeKey, JSON.stringify(dismissed));
	}
</script>

{#if shown.length}
	<ul class="notices" class:compact>
		{#each shown as n (id(n))}
			<li class="notice {tone(n)}" role="status" out:fade={{ duration: 180 }}>
				<Icon name={tone(n) === 'info' ? 'check' : 'alert'} size={16} />
				<span class="grow">{tc('notice', n.code, { date: date(n.date), n: n.n ?? 0 })}</span>
				{#if n.href}<a class="btn sm" href={n.href}>{n.cta ?? t('notice.update_date')}</a>{/if}
				<button type="button" class="close" aria-label={t('notice.dismiss')} title={t('notice.dismiss')} onclick={() => dismiss(n)}><Icon name="x" size={16} /></button>
			</li>
		{/each}
	</ul>
{/if}

<style>
	.notices {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}
	.notice {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 10px 10px 10px 16px;
		border-radius: var(--radius);
		background: var(--surface-2);
		font-size: 0.9rem;
	}
	:global([dir='rtl']) .notice {
		padding: 10px 16px 10px 10px;
	}
	.notice.warn {
		background: var(--warn-soft);
	}
	.notice.danger {
		background: var(--danger-soft);
	}
	.notice.warn > :global(svg:first-child) {
		color: var(--warn);
	}
	.notice.danger > :global(svg:first-child) {
		color: var(--danger);
	}
	.close {
		display: grid;
		place-items: center;
		flex: none;
		width: 32px;
		height: 32px;
		border: 0;
		border-radius: 50%;
		background: transparent;
		color: var(--muted);
		cursor: pointer;
		transition: background 0.15s var(--ease);
	}
	.close:hover {
		background: var(--surface-3);
		color: var(--text);
	}
	.compact {
		flex-direction: row;
		flex-wrap: wrap;
	}
	.compact .notice {
		padding-block: 4px;
		border-radius: 999px;
		background: var(--surface);
		border: 1px solid var(--border);
		color: var(--muted);
		font-size: 0.84rem;
	}
	.compact .notice.danger {
		color: var(--text);
		border-color: color-mix(in srgb, var(--danger) 45%, transparent);
	}
	.compact .notice.warn:has(.btn) {
		color: var(--text);
		border-color: color-mix(in srgb, var(--warn) 40%, transparent);
	}
	.compact .btn {
		min-height: 30px;
	}
	/* Phones: one row that scrolls sideways instead of half a screen of notices. */
	@media (max-width: 639px) {
		.compact {
			flex-wrap: nowrap;
			overflow-x: auto;
			scrollbar-width: none;
			scroll-snap-type: x mandatory;
		}
		.compact .notice {
			flex: none;
			flex-wrap: wrap;
			width: min(300px, 80vw);
			border-radius: 18px;
			padding-block: 8px;
			scroll-snap-align: start;
		}
	}
</style>
