<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { ApiError, post } from '#lib/api.ts';
	import { logout } from '#lib/auth.ts';
	import { app, errorText, loadMe, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, lastDay } from '#lib/format.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import type { Role } from '#lib/types.ts';

	type Preview = { company_name: string; email: string; role: Role; invited_by: string; expires_at: string; valid_until?: string | null; auditor?: boolean };

	let token = $state('');
	let preview = $state<Preview | null>(null);
	let phase = $state<'loading' | 'missing' | 'invalid' | 'failed' | 'ready'>('loading');
	let busy = $state(false);
	let error = $state('');

	onMount(async () => {
		// The token travels in the URL fragment, so it never reaches server logs or Referer headers.
		const fromHash = location.hash.slice(1);
		if (fromHash) {
			sessionStorage.setItem('invite_token', fromHash);
			history.replaceState(history.state, '', '/invite');
		}
		token = fromHash || sessionStorage.getItem('invite_token') || '';
		if (!token) return (phase = 'missing');
		await open();
	});

	async function open() {
		phase = 'loading';
		error = '';
		try {
			preview = await post<Preview>('/api/invitations/preview', { token });
		} catch (e) {
			// Only an unknown or expired invitation (404) ends the link; a network or server failure keeps it to retry.
			if (e instanceof ApiError && e.status === 404) {
				sessionStorage.removeItem('invite_token');
				return (phase = 'invalid');
			}
			error = errorText(e);
			return (phase = 'failed');
		}
		phase = 'ready';
		try {
			await loadMe();
		} catch {
			/* not signed in: offer sign-in / registration below */
		}
	}

	const sameUser = $derived(!!app.me && !!preview && app.me.user.email.toLowerCase() === preview.email.toLowerCase());

	async function accept() {
		busy = true;
		error = '';
		try {
			const { company_id } = await post<{ company_id: string }>('/api/invitations/accept', { token });
			sessionStorage.removeItem('invite_token');
			await loadMe();
			toast(t('invp.accepted', { company: preview!.company_name }));
			await goto(`/c/${company_id}`, { replaceState: true });
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('invp.title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('invp.title')}>
	<div class="stack" aria-live="polite">
		{#if phase === 'loading'}
			<p class="muted">{t('common.loading')}</p>
		{:else if phase === 'missing'}
			<div class="alert warn">{t('invp.missing')}</div>
		{:else if phase === 'invalid'}
			<div class="alert danger">{t('invp.invalid')}</div>
		{:else if phase === 'failed'}
			<div class="alert danger row between wrap" role="alert">{error}<button class="btn sm" onclick={open}>{t('common.retry')}</button></div>
		{:else if preview}
			<p>
				{t('invp.body', {
					inviter: preview.invited_by,
					email: preview.email,
					company: preview.company_name,
					role: tc('role', preview.role)
				})}
			</p>
			{#if preview.auditor || preview.valid_until}
				<p class="row">
					{#if preview.auditor}<span class="badge info">{t('ig.badge_auditor')}</span>{/if}
					{#if preview.valid_until}<span class="badge">{t('ig.badge_until', { date: date(lastDay(preview.valid_until)) })}</span>{/if}
				</p>
				{#if preview.auditor}<p class="small muted">{t('ig.auditor_hint')}</p>{/if}
			{/if}
			<p class="small muted">{t('invp.expires', { date: date(preview.expires_at) })}</p>
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

			{#if sameUser}
				<button class="btn primary block" onclick={accept} disabled={busy}>{t('invp.accept')}</button>
			{:else if app.me}
				<div class="alert warn">{t('invp.wrong_account', { current: app.me.user.email, email: preview.email })}</div>
				<button class="btn block" onclick={logout}>{t('nav.logout')}</button>
			{:else}
				<p class="muted">{t('invp.login_first', { email: preview.email })}</p>
				<div class="grid c2">
					<a class="btn primary" href="/register">{t('auth.create_account')}</a>
					<a class="btn" href="/login">{t('auth.sign_in')}</a>
				</div>
			{/if}
		{/if}
	</div>
</AuthShell>
