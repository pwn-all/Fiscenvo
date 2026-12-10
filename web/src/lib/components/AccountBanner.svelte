<script lang="ts">
	// App-wide account prompts: confirm the email address; once after a password sign-in, add a passkey.
	import { page } from '$app/state';
	import { post } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { passkeysAvailable } from '#lib/passkeys.ts';
	import { app, toast, toastError } from '#lib/state.svelte.ts';
	import Icon from './Icon.svelte';

	let sending = $state(false);
	let hidden = $state(false);
	const user = $derived(app.me?.user);
	// Re-read when the signed-in user changes: the login page sets the flag just before loading `me`.
	const offer = $derived(!!user && !hidden && sessionStorage.getItem('offer_passkey') === '1' && localStorage.getItem('passkey_offer_dismissed') !== '1');
	const unverified = $derived(!!user && user.email_verified === false);
	const cid = $derived(page.params.cid ?? localStorage.getItem('last_company'));
	const showOffer = $derived(offer && !unverified && (user?.passkeys ?? 0) === 0 && !!cid && passkeysAvailable());

	async function resend() {
		sending = true;
		try {
			await post('/api/auth/verify-email/resend');
			toast(t('ev.sent'));
		} catch (e) {
			toastError(e);
		} finally {
			sending = false;
		}
	}

	function later() {
		localStorage.setItem('passkey_offer_dismissed', '1');
		sessionStorage.removeItem('offer_passkey');
		hidden = true;
	}
</script>

{#if unverified}
	<div class="banner warn no-print" role="status">
		<Icon name="alert" size={18} />
		<span class="grow">{t('ev.banner', { email: user?.email ?? '' })}</span>
		<button class="btn sm" onclick={resend} disabled={sending}>{t('ev.resend')}</button>
	</div>
{:else if showOffer}
	<div class="banner no-print" role="status">
		<Icon name="key" size={18} />
		<span class="grow"><strong>{t('pk.offer_title')}</strong> {t('pk.offer_body')}</span>
		<a class="btn sm primary" href="/c/{cid}/settings?tab=security" onclick={() => sessionStorage.removeItem('offer_passkey')}>{t('pk.add')}</a>
		<button class="btn sm ghost" onclick={later}>{t('pk.offer_later')}</button>
	</div>
{/if}

<style>
	.banner {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 10px 12px;
		margin: 12px auto 0;
		width: min(1240px, calc(100% - 32px));
		padding: 10px 12px 10px 18px;
		border-radius: var(--radius);
		background: var(--accent-soft);
		font-size: 0.9rem;
		animation: rise 0.4s var(--ease) both;
	}
	:global([dir='rtl']) .banner {
		padding: 10px 18px 10px 12px;
	}
	.banner.warn {
		background: var(--warn-soft);
	}
	.banner.warn > :global(svg) {
		color: var(--warn);
	}
	.grow {
		min-width: 200px;
	}
</style>
