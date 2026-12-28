<script lang="ts">
	import '../app.css';
	import type { Snippet } from 'svelte';
	import { onMount } from 'svelte';
	import { onNavigate } from '$app/navigation';
	import { page } from '$app/state';
	import { applyLocale, t } from '#lib/i18n/index.svelte.ts';
	import { startTheme } from '#lib/theme.svelte.ts';
	import { app, loadResidency } from '#lib/state.svelte.ts';
	import Toasts from '#lib/components/Toasts.svelte';
	import ConfirmHost from '#lib/components/ConfirmHost.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import AccountBanner from '#lib/components/AccountBanner.svelte';
	import { decimalInput } from '#lib/calc.ts';

	let { children }: { children: Snippet } = $props();

	startTheme(); // app.html painted it already; this follows the device and the choice from here on

	// Route changes animate with the View Transitions API where the browser has it.
	onNavigate((nav) => {
		if (!document.startViewTransition || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
		if (nav.from?.url.pathname === nav.to?.url.pathname) return; // query-only changes stay instant
		return new Promise((resolve) => {
			const change = document.startViewTransition(async () => {
				resolve();
				await nav.complete;
			});
			change.ready.catch(() => {}); // the next page came before this one was drawn
		});
	});

	// Every decimal field: "2,000.00" becomes "2000.00" when the value is committed (leaving the field or Enter),
	// so the bound state and what the server receives agree with the live totals.
	function commitDecimal(e: Event) {
		const el = e.target;
		if (!(el instanceof HTMLInputElement) || el.inputMode !== 'decimal') return;
		if (e instanceof KeyboardEvent && e.key !== 'Enter') return;
		const v = decimalInput(el.value);
		if (v === el.value) return;
		el.value = v;
		el.dispatchEvent(new Event('input', { bubbles: true }));
	}

	onMount(() => {
		applyLocale();
		loadResidency();
		const update = () => (app.online = navigator.onLine);
		addEventListener('online', update);
		addEventListener('offline', update);
		return () => {
			removeEventListener('online', update);
			removeEventListener('offline', update);
		};
	});
</script>

<svelte:document onfocusoutcapture={commitDecimal} onkeydowncapture={commitDecimal} />

<!-- The till keeps selling and says so itself: the banner would cover its buttons. -->
{#if !app.online && page.route.id !== '/c/[cid]/pos'}
	<div class="offline no-print" role="status">
		<Icon name="offline" size={18} />
		{t('offline.banner')}
	</div>
{/if}

<AccountBanner />

{@render children()}

<Toasts />
<ConfirmHost />

<style>
	.offline {
		position: sticky;
		top: 0;
		z-index: 60;
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 8px;
		padding: 8px 16px;
		background: var(--warn-soft);
		color: var(--warn);
		font-size: 0.875rem;
		font-weight: 550;
		backdrop-filter: blur(8px);
	}
</style>
