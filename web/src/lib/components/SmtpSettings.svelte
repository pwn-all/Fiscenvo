<script lang="ts">
	// Settings → Email server → sending: the company's own SMTP server (owners and admins only), set up
	// step by step. The password is write-only: the server only says whether one is stored.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { app, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { MAIL_PRESETS, preset, presetOf, type Security } from '#lib/mailpresets.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';

	type Smtp = {
		configured: boolean;
		host?: string;
		port?: number;
		security?: Security;
		username?: string | null;
		has_password?: boolean;
		from_name?: string | null;
		from_email?: string;
		reply_to?: string | null;
	};

	let { cid }: { cid: string } = $props();
	const url = $derived(`/api/companies/${cid}/smtp`);
	const blank = () => ({ host: '', port: 587, security: 'starttls' as Security, username: '', password: '', from_name: '', from_email: '', reply_to: '' });
	let current = $state<Smtp | null>(null);
	let form = $state(blank());
	let provider = $state('');
	let editServer = $state(false);
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test' | 'remove'>('');
	let open = $state(false);
	let step = $state(1);

	const STEPS = ['smtpw.step_server', 'smtpw.step_auth', 'smtpw.step_sender', 'smtpw.step_check'] as const;
	const FIELD_STEP: Record<string, number> = { host: 1, port: 1, security: 1, username: 2, password: 2, from_email: 3, from_name: 3, reply_to: 3 };

	function fill(s: Smtp) {
		current = s;
		form = s.configured
			? {
					host: s.host ?? '',
					port: s.port ?? 587,
					security: s.security ?? 'starttls',
					username: s.username ?? '',
					password: '',
					from_name: s.from_name ?? '',
					from_email: s.from_email ?? '',
					reply_to: s.reply_to ?? ''
				}
			: blank();
		provider = presetOf(s.host) ?? '';
		editServer = provider === 'other';
	}

	onMount(async () => {
		try {
			fill(await get<Smtp>(url));
		} catch (e) {
			toastError(e);
		}
	});

	const providerOpts = $derived(
		MAIL_PRESETS.map((p) => ({
			value: p.id,
			label: tc('mailp', p.id),
			hint: p.smtp ? p.smtp.host : t('mailp.other_hint'),
			badge: p.id === 'microsoft' ? t('mailp.admin_needed') : undefined,
			tone: 'warn' as const
		}))
	);
	const securityOpts = $derived((['starttls', 'tls'] as const).map((s) => ({ value: s, label: tc('smtp.sec', s) })));

	function pickProvider(id: string) {
		const p = preset(id);
		if (p.smtp) form = { ...form, ...p.smtp };
		editServer = !p.smtp;
		errs = {};
	}

	function pickSecurity(s: string) {
		const v = s as Security;
		if (form.port === (form.security === 'tls' ? 465 : 587)) form.port = v === 'tls' ? 465 : 587;
		form.security = v;
	}

	function check(n: number): Record<string, string> {
		const e: Record<string, string> = {};
		if (n === 1) {
			if (!provider) e.provider = 'required';
			if (!form.host.trim()) e.host = 'required';
			const port = Number(form.port);
			if (!Number.isInteger(port) || port < 1 || port > 65535) e.port = 'invalid';
		}
		if (n === 2 && form.username.trim() && !form.password && !current?.has_password) e.password = 'required';
		if (n === 3 && !form.from_email.trim()) e.from_email = 'required';
		return e;
	}

	function go(n: number) {
		errs = {};
		step = n;
	}

	function next() {
		errs = check(step);
		if (Object.keys(errs).length) {
			if (errs.host || errs.port) editServer = true;
			return false;
		}
		// The sender is most often the mailbox that signs in.
		if (step === 2 && !form.from_email && form.username.includes('@')) form.from_email = form.username.trim();
		go(step + 1);
		return true;
	}

	// Forward through the stepper only past steps that are filled in.
	function jump(n: number) {
		if (n <= step) return go(n);
		while (step < n && next());
	}

	async function save() {
		for (const n of [1, 2, 3]) {
			const e = check(n);
			if (Object.keys(e).length) {
				go(n);
				errs = e;
				return;
			}
		}
		busy = 'save';
		try {
			fill(await put<Smtp>(url, { ...form, port: Number(form.port) }));
			toast(t('smtp.saved'));
			open = false;
			step = 1;
		} catch (err) {
			errs = fieldErrors(err);
			const first = Object.keys(errs).map((k) => FIELD_STEP[k]).find(Boolean);
			if (first) {
				step = first;
				if (first === 1) editServer = true;
			}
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
			fill({ configured: false });
			open = false;
			step = 1;
			toast(t('smtp.removed'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const status = $derived(
		!current
			? t('common.loading')
			: current.configured
				? t('smtp.status_on', { host: current.host ?? '' })
				: app.me?.features?.email === false
					? t('smtp.status_none')
					: t('smtp.status_off')
	);
	const signInHint = $derived(provider && provider !== 'other' ? tc('mailp.auth', provider) : t('smtp.auth_hint'));
</script>

<SetupCard id="smtp" icon="send" title={t('smtpw.title')} {status} done={!!current?.configured} bind:open>
	{#snippet actions()}
		{#if current?.configured}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="send" size={18} />{busy === 'test' ? t('common.loading') : t('smtp.test')}</button>{/if}
	{/snippet}

	<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step }))} current={step} onpick={jump} />

	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			if (step < STEPS.length) next();
			else save();
		}}
	>
		{#if step === 1}
			<p class="muted">{t('smtp.intro')}</p>
			<Picker id="smtp-provider" label={t('mailp.provider')} bind:value={provider} options={providerOpts} placeholder={t('mailp.choose')} error={errs.provider} onchange={pickProvider} />
			{#if provider}
				{#if !editServer}
					<div class="summary row">
						<Icon name="lock" size={16} />
						<span class="grow mono" dir="ltr">{form.host} · {form.port} · {tc('smtp.sec_short', form.security)}</span>
						<button type="button" class="btn ghost sm" onclick={() => (editServer = true)}><Icon name="edit" size={16} />{t('common.edit')}</button>
					</div>
					{#if provider === 'zoho'}<p class="small muted">{t('mailp.zoho_region')}</p>{/if}
				{:else}
					<div class="grid host">
						<Field id="smtp-host" label={t('smtp.host')} bind:value={form.host} dir="ltr" placeholder="smtp.example.ae" autocomplete="off" error={errs.host} />
						<Field id="smtp-port" label={t('smtp.port')} type="number" bind:value={form.port} dir="ltr" inputmode="numeric" min="1" max="65535" error={errs.port} />
					</div>
					<Picker id="smtp-security" label={t('smtp.security')} value={form.security} options={securityOpts} error={errs.security} hint={t('smtp.tls_note')} onchange={pickSecurity} />
				{/if}
			{/if}
			<p class="small muted">{t('smtp.system_note')}</p>
		{:else if step === 2}
			<p class="small muted">{signInHint}</p>
			{#if provider === 'microsoft'}<div class="alert warn" role="status">{t('mailp.microsoft_smtp')}</div>{/if}
			<div class="grid c2">
				<Field id="smtp-user" label={t('smtp.username')} bind:value={form.username} dir="ltr" autocomplete="off" placeholder="billing@example.ae" error={errs.username} optional={provider === 'other'} />
				<Field
					id="smtp-pass"
					label={t('smtp.password')}
					type="password"
					bind:value={form.password}
					dir="ltr"
					autocomplete="new-password"
					hint={current?.has_password ? t('smtp.password_set') : undefined}
					error={errs.password}
					optional={provider === 'other'}
				/>
			</div>
		{:else if step === 3}
			<div class="grid c2">
				<Field id="smtp-from" label={t('smtp.from_email')} type="email" bind:value={form.from_email} dir="ltr" placeholder="billing@example.ae" error={errs.from_email} />
				<Field id="smtp-from-name" label={t('smtp.from_name')} bind:value={form.from_name} hint={t('smtp.from_name_hint')} maxlength={100} error={errs.from_name} optional />
				<Field id="smtp-reply" label={t('smtp.reply_to')} type="email" bind:value={form.reply_to} dir="ltr" hint={t('smtp.reply_to_hint')} error={errs.reply_to} optional />
			</div>
		{:else}
			<dl class="review">
				<dt>{t('mailp.provider')}</dt><dd>{tc('mailp', provider || 'other')}</dd>
				<dt>{t('smtp.server')}</dt><dd class="mono" dir="ltr">{form.host}:{form.port} · {tc('smtp.sec_short', form.security)}</dd>
				<dt>{t('smtp.username')}</dt><dd class="mono" dir="ltr">{form.username || '—'}</dd>
				<dt>{t('smtp.from_email')}</dt><dd>{#if form.from_name.trim()}<span dir="auto">{form.from_name}</span> <span class="mono" dir="ltr">&lt;{form.from_email}&gt;</span>{:else}<span class="mono" dir="ltr">{form.from_email}</span>{/if}</dd>
				{#if form.reply_to}<dt>{t('smtp.reply_to')}</dt><dd class="mono" dir="ltr">{form.reply_to}</dd>{/if}
			</dl>
			<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('smtp.secure_note')}</span></p>
			<p class="small muted">{t('smtpw.test_after')}</p>
		{/if}

		<div class="row between actions">
			<span class="row">
				{#if step > 1}<button type="button" class="btn" onclick={() => go(step - 1)}>{t('common.back')}</button>{/if}
				{#if step === STEPS.length && current?.configured}<button type="button" class="btn ghost danger" onclick={remove} disabled={!!busy}>{t('smtp.remove')}</button>{/if}
			</span>
			<button type="submit" class="btn primary" disabled={!!busy}>
				{#if step < STEPS.length}{t('common.next')}{:else if busy === 'save'}{t('common.loading')}{:else}{t('common.save')}{/if}
			</button>
		</div>
	</form>
</SetupCard>

<style>
	.summary {
		gap: 10px;
		padding: 10px 10px 10px 16px;
		border-radius: 14px;
		background: var(--surface-2);
		color: var(--muted);
		flex-wrap: nowrap;
	}
	.summary .mono {
		color: var(--text);
		overflow-wrap: anywhere;
	}
	.grid.host {
		display: grid;
		gap: var(--s2);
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
	.review {
		margin: 0;
	}
	.review dt {
		font-size: 0.86rem;
		color: var(--muted);
	}
	.review dd {
		margin: 2px 0 12px;
		overflow-wrap: anywhere;
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	@media (max-width: 560px) {
		.grid.host {
			grid-template-columns: minmax(0, 1fr) 96px;
		}
	}
</style>
