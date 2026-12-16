<script lang="ts">
	// Mandatory second factor: a session without one lands here and can do nothing else.
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { ApiError, post } from '#lib/api.ts';
	import { afterAuth, logout } from '#lib/auth.ts';
	import { app, errorText, fieldErrors, loadMe, toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { addPasskey, passkeyErrorText, passkeysAvailable } from '#lib/passkeys.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import Field from '#lib/components/Field.svelte';
	import CodeInput from '#lib/components/CodeInput.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Setup = { secret: string; otpauth_url: string; qr_svg: string };
	let ready = $state(false);
	let busy = $state(false);
	let error = $state('');
	let errs = $state<Record<string, string>>({});
	let password = $state('');
	let code = $state('');
	let setup = $state<Setup | null>(null);
	let codeBoxes = $state<ReturnType<typeof CodeInput>>();
	const canPasskey = passkeysAvailable();
	const user = $derived(app.me?.user);
	// A user who already has a factor must sign in with it; this page only enrols a first one.
	const hasFactor = $derived(!!user && (user.totp_enabled || (user.passkeys ?? 0) > 0));
	const qr = $derived(setup ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(setup.qr_svg)}` : '');
	const grouped = $derived(setup?.secret.replace(/(.{4})/g, '$1 ').trim() ?? '');

	onMount(async () => {
		try {
			const me = await loadMe();
			if (me.user.mfa || me.user.password_change_required) return afterAuth();
		} catch (e) {
			if (e instanceof ApiError && e.status === 401) return goto('/login', { replaceState: true });
			error = errorText(e);
		}
		ready = true;
	});

	async function done() {
		toast(t('mfa.done'));
		await afterAuth();
	}

	async function withPasskey() {
		busy = true;
		error = '';
		errs = {};
		try {
			await addPasskey(password, t('pk.default_name'));
			await done();
		} catch (e) {
			error = passkeyErrorText(e) ?? errorText(e);
			errs = fieldErrors(e);
		} finally {
			busy = false;
		}
	}

	async function startTotp() {
		busy = true;
		error = '';
		try {
			setup = await post<Setup>('/api/auth/totp/setup');
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = false;
		}
	}

	async function enableTotp(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		error = '';
		errs = {};
		try {
			await post('/api/auth/totp/enable', { secret: setup!.secret, code: code.trim(), password });
			await done();
		} catch (err) {
			errs = fieldErrors(err);
			if (!Object.keys(errs).length) error = errorText(err);
			if (errs.code) codeBoxes?.clear();
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('mfa.title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={hasFactor ? t('mfa.reauth_title') : t('mfa.title')} sub={hasFactor ? t('mfa.reauth_text') : t('mfa.sub')}>
	{#if !ready}
		<p class="muted" aria-live="polite">{t('common.loading')}</p>
	{:else if hasFactor}
		<button class="btn primary block" onclick={logout}>{t('mfa.reauth_button')}</button>
	{:else}
		<div class="stack">
			{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
			<Field
				id="mfa-password"
				label={t('auth.password')}
				type="password"
				bind:value={password}
				autocomplete="current-password"
				hint={t('mfa.password_hint')}
				error={errs.password}
			/>

			<section class="option stack tight" aria-labelledby="mfa-passkey">
				<div class="row between">
					<h2 id="mfa-passkey" class="row"><Icon name="key" size={18} />{t('mfa.passkey_title')}</h2>
					<span class="badge ok">{t('mfa.recommended')}</span>
				</div>
				<p class="small muted">{t('mfa.passkey_text')}</p>
				{#if canPasskey}
					<button class="btn primary block" onclick={withPasskey} disabled={busy || !password}>{t('mfa.passkey_add')}</button>
				{:else}
					<p class="small">{t('mfa.passkey_unavailable')}</p>
				{/if}
			</section>

			<section class="option stack tight" aria-labelledby="mfa-totp">
				<h2 id="mfa-totp" class="row"><Icon name="shield" size={18} />{t('mfa.totp_title')}</h2>
				<p class="small muted">{t('mfa.totp_text')}</p>
				{#if !setup}
					<button class="btn block" onclick={startTotp} disabled={busy}>{t('mfa.totp_start')}</button>
				{:else}
					<form class="stack tight" onsubmit={enableTotp} novalidate>
						<p class="small">{t('mfa.totp_scan')}</p>
						<img class="qr" src={qr} alt={t('mfa.totp_qr')} width="184" height="184" />
						<div class="stack tiny">
							<span class="small muted">{t('mfa.totp_key')}</span>
							<code class="secret" dir="ltr">{grouped}</code>
							<a class="small" href={setup.otpauth_url}>{t('mfa.totp_open')}</a>
						</div>
						<CodeInput id="mfa-code" label={t('auth.totp')} bind:value={code} bind:this={codeBoxes} error={errs.code} />
						<button class="btn primary block" type="submit" disabled={busy || !password || code.trim().length < 6}>
							{busy ? t('common.loading') : t('mfa.totp_confirm')}
						</button>
					</form>
				{/if}
			</section>
		</div>
	{/if}

	{#snippet footer()}
		<button class="btn ghost sm" onclick={logout}>{t('mfa.sign_out')}</button>
	{/snippet}
</AuthShell>

<style>
	.option {
		padding: var(--s2);
		border: 1px solid var(--border);
		border-radius: var(--radius);
	}
	h2 {
		font-size: 1rem;
		gap: 8px;
	}
	.qr {
		align-self: center;
		background: #fff;
		border-radius: 12px;
		padding: 8px;
	}
	.secret {
		font-size: 0.95rem;
		letter-spacing: 0.04em;
		overflow-wrap: anywhere;
	}
	.tiny {
		gap: 2px;
	}
</style>
