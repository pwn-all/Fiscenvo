<script lang="ts">
	import '../app.css';
	import type { Snippet } from 'svelte';
	import { onMount } from 'svelte';
	import { onNavigate } from '$app/navigation';
	import { applyLocale, t } from '#lib/i18n/index.svelte.ts';
	import { startTheme } from '#lib/theme.svelte.ts';
	import { app, loadResidency, toast } from '#lib/state.svelte.ts';
	import Toasts from '#lib/components/Toasts.svelte';
	import ConfirmHost from '#lib/components/ConfirmHost.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import AccountBanner from '#lib/components/AccountBanner.svelte';
	import SignInAgain from '#lib/components/SignInAgain.svelte';
	import { signedInElsewhere } from '#lib/auth.ts';
	import { signedOut } from '#lib/dialog.svelte.ts';
	import { askBeforeLeaving, noteEdit } from '#lib/unsaved.ts';
	import { decimalInput, normalizeDigits, unclearAmount } from '#lib/calc.ts';

	let { children }: { children: Snippet } = $props();

	startTheme(); // app.html painted it already; this follows the device and the choice from here on

	askBeforeLeaving();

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

	// Every decimal field: "2,000.00" and "2000,00" become "2000.00" when the value is committed (leaving the field or
	// Enter), so the person sees how it was understood and the server receives the same.
	function commitDecimal(e: Event) {
		const el = e.target;
		if (!(el instanceof HTMLInputElement) || el.inputMode !== 'decimal') return;
		if (e instanceof KeyboardEvent && e.key !== 'Enter') return;
		if (unclearAmount(el.value)) {
			const typed = normalizeDigits(el.value).trim();
			toast(t('form.unclear_amount', { typed, whole: typed.replace(',', ''), part: typed.replace(',', '.') }), 'err');
		}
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

<svelte:window onstorage={signedInElsewhere} />
<svelte:document onfocusoutcapture={commitDecimal} onkeydowncapture={commitDecimal} oninputcapture={noteEdit} onchangecapture={noteEdit} />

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
