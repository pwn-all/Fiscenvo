<script lang="ts">
	// Settings → Email server: the company's own SMTP server (owners and admins only). The password
	// is write-only: the server only says whether one is stored.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { app, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	type Smtp = {
		configured: boolean;
		host?: string;
		port?: number;
		security?: 'starttls' | 'tls';
		username?: string | null;
		has_password?: boolean;
		from_name?: string | null;
		from_email?: string;
		reply_to?: string | null;
	};

	let { cid }: { cid: string } = $props();
	const url = $derived(`/api/companies/${cid}/smtp`);
	let current = $state<Smtp | null>(null);
	let form = $state({ host: '', port: 587, security: 'starttls' as 'starttls' | 'tls', username: '', password: '', from_name: '', from_email: '', reply_to: '' });
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test' | 'remove'>('');

	function fill(s: Smtp) {
		current = s;
		if (!s.configured) return;
		form = {
			host: s.host ?? '',
			port: s.port ?? 587,
			security: s.security ?? 'starttls',
			username: s.username ?? '',
			password: '',
			from_name: s.from_name ?? '',
			from_email: s.from_email ?? '',
			reply_to: s.reply_to ?? ''
		};
	}

	onMount(async () => {
		try {
			fill(await get<Smtp>(url));
		} catch (e) {
			toastError(e);
		}
	});

	function pickSecurity(s: 'starttls' | 'tls') {
		if (form.port === (form.security === 'tls' ? 465 : 587)) form.port = s === 'tls' ? 465 : 587;
		form.security = s;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		errs = {};
		if (!form.host.trim()) errs.host = 'required';
		if (!form.from_email.trim()) errs.from_email = 'required';
		if (form.username.trim() && !form.password && !current?.has_password) errs.password = 'required';
		if (Object.keys(errs).length) return;
		busy = 'save';
		try {
			fill(await put<Smtp>(url, { ...form, port: Number(form.port) }));
			toast(t('smtp.saved'));
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function test() {
		busy = 'test';
		try {
			const r = await post<{ to: string }>(`${url}/test`);
			toast(t('smtp.test_sent', { email: r.to }));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!(await ask({ title: t('smtp.remove_title'), body: t('smtp.remove_body'), confirm: t('smtp.remove'), danger: true }))) return;
		busy = 'remove';
		try {
			await del(url);
			current = { configured: false };
			form = { host: '', port: 587, security: 'starttls', username: '', password: '', from_name: '', from_email: '', reply_to: '' };
			toast(t('smtp.removed'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}
</script>

<section class="card stack">
	<p class="muted">{t('smtp.intro')}</p>
	{#if !current}
		<div class="skeleton" style="height: 160px"></div>
	{:else}
		<div class="status row" class:on={current.configured}>
			<Icon name={current.configured ? 'check' : 'send'} size={18} />
			<span>
				{#if current.configured}{t('smtp.status_on', { host: current.host ?? '' })}
				{:else if app.me?.features?.email === false}{t('smtp.status_none')}
				{:else}{t('smtp.status_off')}{/if}
			</span>
		</div>
		<p class="small muted">{t('smtp.system_note')}</p>

		<form class="stack loose" onsubmit={save} novalidate>
			<fieldset class="stack">
				<legend>{t('smtp.server')}</legend>
				<div class="grid host">
					<Field id="smtp-host" label={t('smtp.host')} bind:value={form.host} dir="ltr" placeholder="smtp.example.ae" autocomplete="off" error={errs.host} />
					<Field id="smtp-port" label={t('smtp.port')} type="number" bind:value={form.port} dir="ltr" inputmode="numeric" min="1" max="65535" error={errs.port} />
				</div>
				<div class="stack tight" role="radiogroup" aria-labelledby="smtp-sec-label">
					<span id="smtp-sec-label" class="label">{t('smtp.security')}</span>
					{#each ['starttls', 'tls'] as const as s (s)}
						<label class="check"><input type="radio" name="smtp-security" value={s} checked={form.security === s} onchange={() => pickSecurity(s)} /><span>{tc('smtp.sec', s)}</span></label>
					{/each}
					{#if errs.security}<p class="error small">{tc('v', errs.security)}</p>{/if}
					<p class="small muted">{t('smtp.tls_note')}</p>
				</div>
			</fieldset>

			<fieldset class="stack">
				<legend>{t('smtp.auth')}</legend>
				<p class="small muted">{t('smtp.auth_hint')}</p>
				<div class="grid c2">
					<Field id="smtp-user" label={t('smtp.username')} bind:value={form.username} dir="ltr" autocomplete="off" error={errs.username} optional />
					<Field
						id="smtp-pass"
						label={t('smtp.password')}
						type="password"
						bind:value={form.password}
						dir="ltr"
						autocomplete="new-password"
						hint={current.has_password ? t('smtp.password_set') : undefined}
						error={errs.password}
						optional
					/>
				</div>
			</fieldset>

			<fieldset class="stack">
				<legend>{t('smtp.sender')}</legend>
				<div class="grid c2">
					<Field id="smtp-from" label={t('smtp.from_email')} type="email" bind:value={form.from_email} dir="ltr" placeholder="billing@example.ae" error={errs.from_email} />
					<Field id="smtp-from-name" label={t('smtp.from_name')} bind:value={form.from_name} hint={t('smtp.from_name_hint')} maxlength={100} error={errs.from_name} optional />
					<Field id="smtp-reply" label={t('smtp.reply_to')} type="email" bind:value={form.reply_to} dir="ltr" hint={t('smtp.reply_to_hint')} error={errs.reply_to} optional />
				</div>
			</fieldset>

			<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('smtp.secure_note')}</span></p>

			<div class="row end wrap">
				{#if current.configured}
					<button type="button" class="btn ghost danger" onclick={remove} disabled={!!busy}>{t('smtp.remove')}</button>
					<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="send" size={18} />{busy === 'test' ? t('common.loading') : t('smtp.test')}</button>
				{/if}
				<button type="submit" class="btn primary" disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}
</section>

<style>
	.status {
		gap: 8px;
		align-items: center;
		padding: 10px 14px;
		border-radius: 12px;
		background: var(--surface-2, rgba(127, 127, 127, 0.08));
	}
	.status.on {
		color: var(--ok, inherit);
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	legend {
		font-weight: 600;
		font-size: 1rem;
		margin-bottom: 6px;
	}
	.grid.host {
		display: grid;
		gap: 12px;
		grid-template-columns: minmax(0, 1fr) 120px;
	}
	.note {
		gap: 8px;
		align-items: flex-start;
		flex-wrap: nowrap;
	}
	.note span {
		flex: 1;
		min-width: 0;
	}
	.wrap {
		flex-wrap: wrap;
		gap: 8px;
	}
	@media (max-width: 560px) {
		.grid.host {
			grid-template-columns: minmax(0, 1fr) 96px;
		}
	}
</style>
