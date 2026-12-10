<script lang="ts">
	import '../app.css';
	import type { Snippet } from 'svelte';
	import { onMount } from 'svelte';
	import { onNavigate } from '$app/navigation';
	import { applyLocale, t } from '#lib/i18n/index.svelte.ts';
	import { applyTheme } from '#lib/theme.svelte.ts';
	import { app, loadResidency } from '#lib/state.svelte.ts';
	import Toasts from '#lib/components/Toasts.svelte';
	import ConfirmHost from '#lib/components/ConfirmHost.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import AccountBanner from '#lib/components/AccountBanner.svelte';

	let { children }: { children: Snippet } = $props();

	applyTheme(); // before the first paint of any page

	// Route changes animate with the View Transitions API where the browser has it.
	onNavigate((nav) => {
		if (!document.startViewTransition || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
		if (nav.from?.url.pathname === nav.to?.url.pathname) return; // query-only changes stay instant
		return new Promise((resolve) => {
			document.startViewTransition(async () => {
				resolve();
				await nav.complete;
			});
		});
	});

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

{#if !app.online}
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
