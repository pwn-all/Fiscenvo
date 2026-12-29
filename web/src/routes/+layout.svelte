<script lang="ts">
	import '../app.css';
	import type { Snippet } from 'svelte';
	import { onMount } from 'svelte';
	import { onNavigate } from '$app/navigation';
	import { page } from '$app/state';
	import { applyLocale, t } from '#lib/i18n/index.svelte.ts';
	import { startTheme } from '#lib/theme.svelte.ts';
	import { app, loadResidency, toast } from '#lib/state.svelte.ts';
	import Toasts from '#lib/components/Toasts.svelte';
	import ConfirmHost from '#lib/components/ConfirmHost.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import AccountBanner from '#lib/components/AccountBanner.svelte';
	import SignInAgain from '#lib/components/SignInAgain.svelte';
	import { signedInElsewhere } from '#lib/auth.ts';
	import { dialog, signedOut } from '#lib/dialog.svelte.ts';
	import { noteFocus } from '#lib/focus.ts';
	import { askBeforeLeaving, noteEdit } from '#lib/unsaved.ts';
	import { amountReadings, asTyped, decimalInput, unclearAmount } from '#lib/calc.ts';

	let { children }: { children: Snippet } = $props();

	startTheme(); // app.html painted it already; this follows the device and the choice from here on

	askBeforeLeaving();

	// Route changes animate with the View Transitions API where the browser has it.
	onNavigate((nav) => {
		if (!document.startViewTransition || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
		if (nav.from?.url.pathname === nav.to?.url.pathname) return; // query-only changes stay instant
		return new Promise((resolve) => {
			const change = document.startViewTransition(async () => {
				resolve();
				await nav.complete.catch(() => {}); // another navigation took over
			});
			change.ready.catch(() => {}); // the next page came before this one was drawn
		});
	});

	// Every decimal field: "2,000.00" and "2000,00" become "2000.00" when the value is committed (leaving the field or
	// Enter), so the person sees how it was understood and the server receives the same. What a person changed is read as
	// typed (`asTyped`), what the app put there is not.
	const changed = new WeakSet<EventTarget>();
	function commitDecimal(e: Event) {
		const el = e.target;
		if (!(el instanceof HTMLInputElement) || (el.inputMode !== 'decimal' && !el.dataset.decimal) || el.type === 'number') return;
		const enter = e instanceof KeyboardEvent;
		if (enter && e.key !== 'Enter') return;
		const typed = changed.delete(el);
		const v = decimalInput(typed ? asTyped(el.value) : el.value);
		if ((typed || enter) && unclearAmount(v)) toast(t('form.unclear_amount', amountReadings(v)), 'err');
		if (v === el.value) return;
		el.value = v;
		el.dispatchEvent(new Event('input', { bubbles: true }));
	}
	function edited(e: Event) {
		if (e.isTrusted && e.target) changed.add(e.target);
		noteEdit(e);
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

<svelte:window onstorage={signedInElsewhere} />
<svelte:document onfocusincapture={(e) => noteFocus(e, !!(dialog.current || signedOut.reason))} onfocusoutcapture={commitDecimal} onkeydowncapture={commitDecimal} oninputcapture={edited} onchangecapture={(e) => (commitDecimal(e), noteEdit(e))} />

<!-- The till sells without the network and says so itself: the banner would cover its buttons. -->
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
{#if signedOut.reason}<SignInAgain />{/if}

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
