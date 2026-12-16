<script lang="ts">
	import { authenticate, afterAuth } from '#lib/auth.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { clean, isEmail, length } from '#lib/validators.ts';
	import AuthShell from '#lib/components/AuthShell.svelte';
	import Field from '#lib/components/Field.svelte';
	import PasswordMeter from '#lib/components/PasswordMeter.svelte';

	let name = $state('');
	let email = $state('');
	let password = $state('');
	let repeat = $state('');
	let busy = $state(false);
	let error = $state('');
	let errors = $state<Record<string, string>>({});
	let touched = $state(false);

	const validate = () =>
		clean({
			name: length(name, 2, 100),
			email: !email.trim() ? 'required' : isEmail(email.trim()) ? null : 'invalid_email',
			password: length(password, 12, 256),
			repeat: repeat === password ? null : 'password_mismatch'
		});

	$effect(() => {
		if (touched) errors = validate();
	});

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		touched = true;
		errors = validate();
		if (Object.keys(errors).length) return;
		busy = true;
		error = '';
		try {
			// On a local install, everyone after its first account signs up with their invitation.
			const invitation = sessionStorage.getItem('invite_token') || undefined;
			await authenticate('/api/auth/register', { name: name.trim(), email: email.trim(), password, invitation });
			await afterAuth('/onboarding');
		} catch (err) {
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('auth.register_title')} · {t('app.name')}</title></svelte:head>

<AuthShell title={t('auth.register_title')} sub={t('auth.register_sub')}>
	<form class="stack" onsubmit={submit} novalidate>
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
		<Field id="name" label={t('auth.name')} bind:value={name} autocomplete="name" error={errors.name} />
		<Field id="email" label={t('auth.email')} type="email" bind:value={email} autocomplete="email" inputmode="email" error={errors.email} />
		<div class="stack tight">
			<Field
				id="password"
				label={t('auth.password')}
				type="password"
				bind:value={password}
				autocomplete="new-password"
				hint={t('auth.password_hint')}
				error={errors.password}
			/>
			<PasswordMeter {password} />
		</div>
		<Field id="repeat" label={t('auth.password_repeat')} type="password" bind:value={repeat} autocomplete="new-password" error={errors.repeat} />
		<button class="btn primary block" type="submit" disabled={busy}>
			{busy ? t('common.loading') : t('auth.create_account')}
		</button>
		<p class="hint">{t('auth.device_note')}</p>
	</form>

	{#snippet footer()}
		{t('auth.have_account')} <a href="/login">{t('auth.sign_in')}</a>
	{/snippet}
</AuthShell>
