<script lang="ts">
	// Settings → Email server → receiving: the mailbox where replies to outreach emails arrive (IMAP over
	// TLS, owners and admins only), set up step by step. The password is write-only: the server only says
	// whether one is stored.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { MAIL_PRESETS, preset, presetOf } from '#lib/mailpresets.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';

	// `kind` "bills": the mailbox for bills (docs/PURCHASING.md "Bills by email"), with its allow-list of senders.
	type Result = { messages: number; documents: number; einvoices: number; ignored: number; refused: string[]; error?: string };
	type Mailbox = {
		configured: boolean;
		host?: string;
		port?: number;
		username?: string;
		folder?: string;
		has_password?: boolean;
		senders?: string[];
		state?: { checked_at: string | null; last_result: Result | null } | null;
	};
	const blank = () => ({ host: '', port: 993, username: '', password: '', folder: 'INBOX', senders: '' });

	let { cid, kind = 'outreach' }: { cid: string; kind?: 'outreach' | 'bills' } = $props();
	const bills = $derived(kind === 'bills');
	// Both mailboxes can be open on one page: their fields need their own ids.
	const idp = $derived(bills ? 'bmb' : 'mb');
	const url = $derived(bills ? `/api/companies/${cid}/smtp/bills-mailbox` : `/api/companies/${cid}/outreach/mailbox`);
	let current = $state<Mailbox | null>(null);
	let form = $state(blank());
	let provider = $state('');
	let editServer = $state(false);
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test' | 'remove' | 'check'>('');
	let open = $state(false);
	let step = $state(1);

	const STEPS = ['smtpw.step_server', 'smtpw.step_auth', 'smtpw.step_check'] as const;
	const FIELD_STEP: Record<string, number> = { host: 1, port: 1, username: 2, password: 2, folder: 3 };

	function fill(m: Mailbox) {
		current = m;
		form = m.configured
			? { host: m.host ?? '', port: m.port ?? 993, username: m.username ?? '', password: '', folder: m.folder ?? 'INBOX', senders: (m.senders ?? []).join('\n') }
			: blank();
		provider = presetOf(m.host) ?? '';
		editServer = provider === 'other';
	}

	let failed = $state('');
	async function load() {
		failed = '';
		try {
			fill(await get<Mailbox>(url));
		} catch (e) {
			failed = errorText(e);
		}
	}
	onMount(load);

	const providerOpts = $derived(
		MAIL_PRESETS.map((p) => ({
			value: p.id,
			label: tc('mailp', p.id),
			hint: p.imap === null ? t('mailp.no_imap') : p.imap ? p.imap.host : t('mailp.other_hint'),
			disabled: p.imap === null
		}))
	);

	function pickProvider(id: string) {
		const p = preset(id);
		if (p.imap) form = { ...form, ...p.imap };
		editServer = !p.imap;
		errs = {};
	}

	function check(n: number): Record<string, string> {
		const e: Record<string, string> = {};
		if (n === 1) {
			if (!provider) e.provider = 'required';
			if (!form.host.trim()) e.host = 'required';
			const port = Number(form.port);
			if (!Number.isInteger(port) || port < 1 || port > 65535) e.port = 'invalid';
		}
		if (n === 2) {
			if (!form.username.trim()) e.username = 'required';
			if (!form.password && !current?.has_password) e.password = 'required';
		}
		if (n === 3 && !form.folder.trim()) e.folder = 'required';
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
		go(step + 1);
		return true;
	}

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
			const senders = form.senders.split(/[\s,;]+/).filter(Boolean);
			fill(await put<Mailbox>(url, { ...form, port: Number(form.port), password: form.password || null, senders: bills ? senders : undefined }));
			toast(t('out.mb_saved'));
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
			const r = await post<{ messages: number }>(`${url}/test`);
			toast(t('out.mb_test_ok', { n: r.messages }));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!(await ask({ title: t('out.mb_remove_title'), body: t('out.mb_remove_body'), confirm: t('out.mb_remove'), danger: true }))) return;
		busy = 'remove';
		try {
			await del(url);
			fill({ configured: false });
			open = false;
			step = 1;
			toast(t('out.mb_removed'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// What the last read of the mailbox for bills brought (counts and reasons only).
	const summary = (r: Result) =>
		r.error
			? t('wf.mail.error', { code: r.error })
			: t('wf.mail.result', { messages: r.messages, documents: r.documents, einvoices: r.einvoices }) +
				(r.refused.length ? ` ${t('wf.mail.refused', { list: r.refused.map((x) => tc('wf.mail.reason', x)).join(', ') })}` : '');
	async function checkNow() {
		busy = 'check';
		try {
			const r = await post<Result>(`/api/companies/${cid}/inbound/mailbox/fetch`);
			toast(summary(r));
			fill(await get<Mailbox>(url));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const status = $derived(
		!current
			? failed || t('common.loading')
			: current.configured
				? t('out.mb_status_on', { user: current.username ?? '', host: current.host ?? '' }) +
					(bills && current.state?.last_result ? ` · ${summary(current.state.last_result)}` : '')
				: bills
					? t('wf.mail.status_off')
					: t('out.mb_status_off')
	);
</script>

<SetupCard id={bills ? 'bmb' : 'mb'} icon="inbox" title={bills ? t('wf.mail.title') : t('mbw.title')} {status} done={!!current?.configured} bind:open>
	{#snippet actions()}
		{#if !current && failed}<button type="button" class="btn sm" onclick={load}>{t('common.retry')}</button>{/if}
		{#if current?.configured}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="inbox" size={18} />{busy === 'test' ? t('common.loading') : t('out.mb_test')}</button>{/if}
		{#if bills && current?.configured}<button type="button" class="btn" onclick={checkNow} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'check' ? t('common.loading') : t('wf.mail.check')}</button>{/if}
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
			<p class="muted">{bills ? t('wf.mail.intro') : t('out.mb_intro')}</p>
			<Picker id="{idp}-provider" label={t('mailp.provider')} bind:value={provider} options={providerOpts} placeholder={t('mailp.choose')} error={errs.provider} onchange={pickProvider} />
			{#if provider}
				{#if !editServer}
					<div class="summary row">
						<Icon name="lock" size={16} />
						<span class="grow mono" dir="ltr">{form.host} · {form.port} · TLS</span>
						<button type="button" class="btn ghost sm" onclick={() => (editServer = true)}><Icon name="edit" size={16} />{t('common.edit')}</button>
					</div>
					{#if provider === 'zoho'}<p class="small muted">{t('mailp.zoho_region')}</p>{/if}
				{:else}
					<div class="grid host">
						<Field id="{idp}-host" label={t('out.mb_host')} bind:value={form.host} dir="ltr" placeholder="imap.example.ae" autocomplete="off" error={errs.host} />
						<Field id="{idp}-port" label={t('out.mb_port')} type="number" bind:value={form.port} dir="ltr" inputmode="numeric" min="1" max="65535" error={errs.port} />
					</div>
				{/if}
			{/if}
			<p class="small muted">{t('mailp.microsoft_imap')}</p>
		{:else if step === 2}
			{#if provider && provider !== 'other'}<p class="small muted">{tc('mailp.auth', provider)}</p>{/if}
			<div class="grid c2">
				<Field id="{idp}-user" label={t('out.mb_username')} bind:value={form.username} dir="ltr" autocomplete="off" placeholder="billing@example.ae" error={errs.username} />
				<Field
					id="{idp}-pass"
					label={t('out.mb_password')}
					type="password"
					bind:value={form.password}
					dir="ltr"
					autocomplete="new-password"
					hint={current?.has_password ? t('out.mb_password_set') : undefined}
					error={errs.password}
				/>
			</div>
		{:else}
			<Field id="{idp}-folder" label={t('out.mb_folder')} bind:value={form.folder} dir="ltr" hint={t('mbw.folder_hint')} error={errs.folder} />
			{#if bills}
				<Field id="{idp}-senders" label={t('wf.mail.senders')} type="textarea" rows={3} bind:value={form.senders} dir="ltr" hint={t('wf.mail.senders_hint')} optional error={errs.senders ?? Object.entries(errs).find(([k]) => k.startsWith('senders.'))?.[1]} />
			{/if}
			<dl class="review">
				<dt>{t('mailp.provider')}</dt><dd>{tc('mailp', provider || 'other')}</dd>
				<dt>{t('smtp.server')}</dt><dd class="mono" dir="ltr">{form.host}:{form.port} · TLS</dd>
				<dt>{t('out.mb_username')}</dt><dd class="mono" dir="ltr">{form.username}</dd>
			</dl>
			<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('out.mb_tls_note')}</span></p>
		{/if}

		<div class="row between actions">
			<span class="row">
				{#if step > 1}<button type="button" class="btn" onclick={() => go(step - 1)}>{t('common.back')}</button>{/if}
				{#if step === STEPS.length && current?.configured}<button type="button" class="btn ghost danger" onclick={remove} disabled={!!busy}>{t('out.mb_remove')}</button>{/if}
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
		padding: 10px;
		padding-inline-start: 16px;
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
