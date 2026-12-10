<script lang="ts">
	// OAuth 2.1 consent: an AI assistant (MCP client) asks to act as the signed-in user, in the
	// companies they pick among those where AI is switched on.
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { ApiError, get, post } from '#lib/api.ts';
	import { rememberOAuthReturn } from '#lib/auth.ts';
	import { app, errorText, loadMe } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';

	type Scope = 'read' | 'write' | 'full';
	const q = page.url.searchParams;
	const req = {
		client_id: q.get('client_id') ?? '',
		redirect_uri: q.get('redirect_uri') ?? '',
		code_challenge: q.get('code_challenge') ?? '',
		code_challenge_method: q.get('code_challenge_method') ?? '',
		state: q.get('state') ?? undefined,
		resource: q.get('resource') ?? undefined
	};
	const requested = (q.get('scope') ?? '').split(/\s+/);
	let scope = $state<Scope>(requested.includes('full') ? 'full' : requested.includes('read') && !requested.includes('write') ? 'read' : 'write');
	let clientName = $state('');
	let issuer = '';
	let status = $state<'loading' | 'ready' | 'invalid' | 'busy'>('loading');
	let picked = $state<string[]>([]);
	let error = $state('');

	const companies = $derived((app.me?.companies ?? []).filter((c) => c.has_key && c.ai_enabled));
	const host = $derived.by(() => {
		try {
			return new URL(req.redirect_uri).host;
		} catch {
			return '';
		}
	});

	onMount(async () => {
		if (q.get('response_type') !== 'code' || req.code_challenge_method !== 'S256' || !req.code_challenge || !req.client_id || !host) {
			status = 'invalid';
			return;
		}
		try {
			const c = await get<{ client_name: string; redirect_ok: boolean; resource_ok: boolean; issuer: string }>(
				`/api/oauth/client?client_id=${encodeURIComponent(req.client_id)}&redirect_uri=${encodeURIComponent(req.redirect_uri)}` +
					(req.resource ? `&resource=${encodeURIComponent(req.resource)}` : '')
			);
			if (!c.redirect_ok) throw new Error('redirect');
			clientName = c.client_name;
			issuer = c.issuer;
			// RFC 8707: tokens are only for this server; the registered redirect learns why.
			if (!c.resource_ok) return void (location.href = errorRedirect('invalid_target'));
		} catch {
			status = 'invalid'; // never redirect to an unregistered address
			return;
		}
		// If the session is gone, sign-in brings the user back here.
		rememberOAuthReturn(location.pathname + location.search);
		try {
			await loadMe();
		} catch (e) {
			if (e instanceof ApiError && e.status === 401) await goto('/login');
			else error = errorText(e);
			return;
		}
		// No second factor yet: set one up first; the MFA page brings the user back here afterwards.
		if (!app.me?.user.mfa) return void goto('/mfa');
		sessionStorage.removeItem('oauth_return');
		const last = companies.find((c) => c.id === localStorage.getItem('last_company')) ?? companies[0];
		picked = last ? [last.id] : [];
		status = 'ready';
	});

	async function approve() {
		status = 'busy';
		error = '';
		try {
			const r = await post<{ redirect_to: string }>('/api/oauth/authorize', { ...req, scope, company_ids: picked });
			location.href = r.redirect_to;
		} catch (e) {
			error = errorText(e);
			status = 'ready';
		}
	}

	// Error responses carry `iss` too (RFC 9207), like the code response.
	function errorRedirect(error: string): string {
		const u = new URL(req.redirect_uri);
		u.searchParams.set('error', error);
		if (req.state) u.searchParams.set('state', req.state);
		u.searchParams.set('iss', issuer);
		return u.toString();
	}

	function deny() {
		location.href = errorRedirect('access_denied');
	}
</script>

<svelte:head><title>{t('oauth.title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('oauth.title')} sub={status === 'invalid' ? undefined : t('oauth.sub', { client: clientName || '…', user: app.me?.user.name ?? '…' })}>
	{#if status === 'invalid'}
		<div class="alert danger" role="alert">{t('oauth.invalid')}</div>
	{:else if status === 'loading'}
		<div class="skeleton" style="height: 160px"></div>
	{:else if !companies.length}
		<div class="alert warn" role="alert">{t('oauth.no_company')}</div>
	{:else}
		<div class="stack">
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
			<fieldset class="stack tight" aria-describedby="oauth-companies-hint">
				<legend class="label">{t('oauth.company')}</legend>
				{#each companies as c (c.id)}
					<label class="check"><input type="checkbox" value={c.id} bind:group={picked} /><span>{c.name}</span></label>
				{/each}
				<span id="oauth-companies-hint" class="small muted">{t('aisc.companies_hint')}</span>
			</fieldset>
			<fieldset class="stack tight">
				<legend class="label">{t('intg.scope')}</legend>
				{#each ['read', 'write', 'full'] as const as s (s)}
					<label class="check scope">
						<input type="radio" name="oauth-scope" value={s} bind:group={scope} />
						<span class="stack hint"><span>{t(`intg.scope.${s}`)}</span><span class="small muted">{t(`intg.scope_hint.${s}`)}</span></span>
					</label>
				{/each}
			</fieldset>
			{#if scope === 'full'}<div class="alert warn" role="status">{t('oauth.full_warning')}</div>{/if}
			<p class="small muted">{t('oauth.redirect', { host })}</p>
			<div class="row end">
				<button type="button" class="btn ghost" onclick={deny} disabled={status === 'busy'}>{t('oauth.deny')}</button>
				<button type="button" class="btn primary" onclick={approve} disabled={status === 'busy' || !picked.length}>
					{status === 'busy' ? t('common.loading') : t('oauth.approve')}
				</button>
			</div>
		</div>
	{/if}
</AuthShell>

<style>
	.scope {
		align-items: flex-start;
		padding-block: 4px;
	}
	.scope input {
		margin-block-start: 2px;
	}
	.hint {
		gap: 2px;
	}
</style>
