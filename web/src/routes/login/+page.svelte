<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { get } from '#lib/api.ts';
	import { afterAuth } from '#lib/auth.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import SignInForm from '#lib/components/SignInForm.svelte';

	const reason = page.url.searchParams.get('reason');
	// Password reset by email only exists when the server has SMTP configured.
	let emailReset = $state(false);
	onMount(() => {
		get<{ email?: boolean }>('/api/health').then((h) => (emailReset = !!h.email), () => {});
	});
</script>

<svelte:head><title>{t('auth.login_title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('auth.login_title')} sub={t('auth.login_sub')}>
	<SignInForm {reason} onsignedin={() => afterAuth()}>
		{#snippet links()}
			<span class="row small links">
				{#if emailReset}<a href="/forgot">{t('auth.forgot')}</a>{/if}
				<a href="/recover">{t('auth.use_recovery')}</a>
			</span>
		{/snippet}
	</SignInForm>

	{#snippet footer()}
		{t('auth.no_account')} <a href="/register">{t('auth.create_account')}</a>
	{/snippet}
</AuthShell>

<style>
	.links {
		gap: var(--s2);
	}
</style>
