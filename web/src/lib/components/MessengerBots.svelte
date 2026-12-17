<script lang="ts">
	// Settings → Services → the company's own Telegram bot and WhatsApp number (owners and admins). Without
	// one, members link chats through the server's bot, if any. Tokens and secrets are write-only; the server
	// wraps them under its MESSENGER_KEY, so without that key this explains that the operator must set it.
	// Self-contained (company id, on-done callback) so onboarding can embed it.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';

	type Platform = 'telegram' | 'whatsapp';
	type Bot = { templates?: Record<string, string>; id: string; usable: boolean; username?: string; phone_number_id?: string; number?: string; verify_token?: string; webhook_url?: string };
	type Bots = { server_key: boolean; instance: Record<Platform, boolean>; telegram: Bot | null; whatsapp: Bot | null };

	let { cid, ondone }: { cid: string; ondone?: () => void } = $props();
	const url = $derived(`/api/companies/${cid}/messengers/bots`);
	let bots = $state<Bots | null>(null);
	let platform = $state<Platform>('telegram');
	let form = $state({ token: '', phone_number_id: '', access_token: '', app_secret: '' });
	const fields = ['reminder_en', 'reminder_ar', 'statement_en', 'statement_ar'] as const;
	let templates = $state<Record<string, string>>({});
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test' | 'remove'>('');
	let open = $state(false);

	const bot = $derived(bots?.[platform] ?? null);
	const name = (p: Platform) => t(`msg.platform.${p}`);

	function reset() {
		form = { token: '', phone_number_id: bots?.whatsapp?.phone_number_id ?? '', access_token: '', app_secret: '' };
		templates = { ...bots?.whatsapp?.templates };
		errs = {};
	}

	async function load() {
		try {
			bots = await get<Bots>(url);
			reset();
		} catch (e) {
			toastError(e);
		}
	}
	onMount(load);

	const platformOpts = $derived(
		(['telegram', 'whatsapp'] as const).map((p) => {
			const own = bots?.[p];
			return {
				value: p,
				label: name(p),
				hint: own?.username ? `@${own.username}` : own?.number ? `+${own.number}` : t(bots?.instance[p] ? 'svc.bots.server' : 'svc.bots.none'),
				badge: own ? t('svc.bots.own') : undefined,
				tone: (own?.usable === false ? 'warn' : 'ok') as 'ok' | 'warn'
			};
		})
	);

	async function save() {
		const e: Record<string, string> = {};
		const kept = bot?.usable && platform === 'whatsapp' && bot.phone_number_id === form.phone_number_id.trim();
		if (platform === 'telegram' && !form.token.trim()) e.token = 'required';
		if (platform === 'whatsapp') {
			if (!form.phone_number_id.trim()) e.phone_number_id = 'required';
			if (!kept && !form.access_token.trim()) e.access_token = 'required';
			if (!kept && !form.app_secret.trim()) e.app_secret = 'required';
		}
		errs = e;
		if (Object.keys(e).length) return;
		busy = 'save';
		try {
			const payload = platform === 'telegram' ? { token: form.token.trim() } : { phone_number_id: form.phone_number_id.trim(), access_token: form.access_token.trim(), app_secret: form.app_secret.trim(), templates };
			bots = await put<Bots>(`${url}/${platform}`, payload);
			reset();
			toast(t('svc.saved'));
			ondone?.();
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
			await post(`${url}/${platform}/test`);
			toast(t('svc.test_ok'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!(await ask({ title: t('svc.bots.remove_title'), body: t('svc.bots.remove_body'), confirm: t('svc.remove'), danger: true }))) return;
		busy = 'remove';
		try {
			await del(`${url}/${platform}`);
			await load();
			toast(t('svc.removed'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function copy(text: string) {
		try {
			await navigator.clipboard.writeText(text);
			toast(t('common.copied'));
		} catch (e) {
			toastError(e);
		}
	}

	const owned = $derived((['telegram', 'whatsapp'] as const).filter((p) => bots?.[p]));
	const status = $derived(
		!bots
			? t('common.loading')
			: owned.length
				? t('svc.bots.status_own', { names: owned.map(name).join(', ') })
				: t(bots.instance.telegram || bots.instance.whatsapp ? 'svc.bots.status_server' : 'svc.bots.status_none')
	);
</script>

<SetupCard id="svc-bots" icon="chat" title={t('svc.bots.title')} {status} done={owned.length > 0} bind:open>
	<p class="muted">{t('svc.bots.intro')}</p>
	{#if bots && !bots.server_key}
		<div class="alert warn" role="status">{t('svc.bots.no_key')}</div>
	{/if}
	<Picker id="svc-bots-platform" label={t('svc.bots.platform')} bind:value={platform} options={platformOpts} onchange={reset} />

	{#if bot && !bot.usable}
		<div class="alert warn" role="status">{t('svc.bots.unusable')}</div>
	{:else if bot}
		<dl class="review">
			{#if platform === 'telegram'}
				<dt>{t('svc.bots.own')}</dt><dd class="mono" dir="ltr">@{bot.username}</dd>
			{:else}
				<dt>{t('svc.bots.own')}</dt><dd class="mono" dir="ltr">+{bot.number}</dd>
			{/if}
			<dt>{t('svc.bots.webhook')}</dt>
			<dd class="row copyable">
				<span class="mono grow" dir="ltr">{bot.webhook_url}</span>
				{#if platform === 'whatsapp'}<button type="button" class="btn ghost sm" onclick={() => copy(bot.webhook_url ?? '')} aria-label={t('common.copy')}><Icon name="copy" size={16} /></button>{/if}
			</dd>
			{#if platform === 'whatsapp'}
				<dt>{t('svc.bots.verify_token')}</dt>
				<dd class="row copyable">
					<span class="mono grow" dir="ltr">{bot.verify_token}</span>
					<button type="button" class="btn ghost sm" onclick={() => copy(bot.verify_token ?? '')} aria-label={t('common.copy')}><Icon name="copy" size={16} /></button>
				</dd>
			{/if}
		</dl>
		<p class="small muted">{t(platform === 'telegram' ? 'svc.bots.tg_webhook_hint' : 'svc.bots.wa_webhook_hint')}</p>
	{/if}

	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			save();
		}}
	>
		<fieldset class="stack" disabled={!bots?.server_key}>
			{#if platform === 'telegram'}
				<Field id="svc-tg-token" label={t('svc.bots.tg_token')} type="password" bind:value={form.token} dir="ltr" autocomplete="new-password" placeholder="123456:ABC…" hint={t('svc.bots.tg_token_hint')} error={errs.token} />
			{:else}
				<Field id="svc-wa-phone" label={t('svc.bots.wa_phone_id')} bind:value={form.phone_number_id} dir="ltr" inputmode="numeric" autocomplete="off" hint={t('svc.bots.wa_phone_id_hint')} error={errs.phone_number_id} />
				<div class="grid c2">
					<Field
						id="svc-wa-token"
						label={t('svc.bots.wa_token')}
						type="password"
						bind:value={form.access_token}
						dir="ltr"
						autocomplete="new-password"
						hint={bot?.usable && bot.phone_number_id === form.phone_number_id.trim() ? t('svc.secret_kept') : t('svc.bots.wa_token_hint')}
						error={errs.access_token}
					/>
					<Field
						id="svc-wa-secret"
						label={t('svc.bots.wa_secret')}
						type="password"
						bind:value={form.app_secret}
						dir="ltr"
						autocomplete="new-password"
						hint={bot?.usable && bot.phone_number_id === form.phone_number_id.trim() ? t('svc.secret_kept') : t('svc.bots.wa_secret_hint')}
						error={errs.app_secret}
					/>
				</div>
				<h4>{t('rcv.wa_templates')}</h4>
				<p class="small muted">{t('rcv.wa_hint')}</p>
				<div class="grid c2">
					{#each fields as field (field)}
						<Field id={'wa-' + field} field="templates" label={t(`rcv.${field}`)} bind:value={templates[field]} optional dir="ltr" maxlength={512} error={errs.templates} />
					{/each}
				</div>
			{/if}
		</fieldset>
		<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('svc.secure_note')}</span></p>
		<div class="row between actions">
			<span class="row">
				{#if bot}<button type="button" class="btn ghost danger" onclick={remove} disabled={!!busy}>{t('svc.remove')}</button>{/if}
				{#if bot?.usable}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'test' ? t('common.loading') : t('svc.test')}</button>{/if}
			</span>
			<button type="submit" class="btn primary" disabled={!!busy || !bots?.server_key}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
		</div>
	</form>
</SetupCard>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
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
	.copyable {
		gap: 8px;
		flex-wrap: nowrap;
	}
	.copyable .mono {
		min-width: 0;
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
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
</style>
