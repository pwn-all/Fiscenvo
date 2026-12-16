<script lang="ts">
	// App-wide: confirm the email address. It blocks creating a company or joining a team, and shows before any
	// company (and its bell) exists, so it stays a strip; suggestions such as adding a passkey are in the bell.
	import { post } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { app, toast, toastError } from '#lib/state.svelte.ts';
	import Icon from './Icon.svelte';

	let sending = $state(false);
	const user = $derived(app.me?.user);
	const unverified = $derived(!!user && user.email_verified === false);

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
</script>

{#if unverified}
	<div class="banner warn no-print" role="status">
		<Icon name="alert" size={18} />
		<span class="grow">{t('ev.banner', { email: user?.email ?? '' })}</span>
		<button class="btn sm" onclick={resend} disabled={sending}>{t('ev.resend')}</button>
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
		background: var(--warn-soft);
		font-size: 0.9rem;
		animation: rise 0.4s var(--ease) both;
	}
	:global([dir='rtl']) .banner {
		padding: 10px 18px 10px 12px;
	}
	.banner > :global(svg) {
		color: var(--warn);
	}
	.grow {
		min-width: 200px;
	}
</style>
