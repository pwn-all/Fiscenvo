<script lang="ts">
	// Settings → Integrations: the assistant in Telegram and WhatsApp. An owner or admin switches it on for
	// the company (AI must be on) with consent; each member then links their own chat with a one-time code.
	// Hidden when the server has no bot configured, unless it is on or chats are linked: those can still be
	// disconnected and switched off after an operator removes a bot.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import Icon from './Icon.svelte';

	type PlatformId = 'telegram' | 'whatsapp';
	type Platform = { id: PlatformId; configured: boolean; allowed: boolean };
	type Link = { id: string; platform: PlatformId; user_name: string; mine: boolean; linked_at: string | null };
	type Overview = {
		enabled: boolean;
		enabled_by: string | null;
		enabled_at: string | null;
		ai_enabled: boolean;
		can_manage: boolean;
		platforms: Platform[];
		links: Link[];
	};
	type Pending = { platform: PlatformId; url: string; code: string; qr_svg: string; expires_in_minutes: number };

	let { cid }: { cid: string } = $props();
	let data = $state<Overview | null>(null);
	let pending = $state<Pending | null>(null);
	let consent = $state(false);
	let consentErr = $state(false);
	let busy = $state(false);

	const base = $derived(`/api/companies/${cid}/messengers`);
	const configured = $derived(data?.platforms.filter((p) => p.configured) ?? []);
	const qr = $derived(pending ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(pending.qr_svg)}` : '');
	const platformName = (p: PlatformId) => t(`msg.platform.${p}`);

	async function load() {
		try {
			data = await get<Overview>(base);
		} catch (e) {
			toastError(e);
		}
	}
	onMount(load);

	async function set(enabled: boolean) {
		if (enabled && !consent) {
			consentErr = true;
			return;
		}
		if (!enabled && !(await ask({ title: t('msg.off_title'), body: t('msg.off_body'), confirm: t('msg.turn_off'), danger: true }))) return;
		busy = true;
		try {
			data = await put<Overview>(`${base}/enabled`, { enabled, consent: enabled && consent });
			consent = false;
			consentErr = false;
			pending = null;
			toast(t(enabled ? 'msg.turned_on' : 'msg.turned_off'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function connect(p: Platform) {
		busy = true;
		try {
			pending = await post<Pending>(`${base}/links`, { platform: p.id });
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function revoke(l: Link) {
		const body = t('msg.revoke_body', { platform: platformName(l.platform) });
		if (!(await ask({ title: t('msg.revoke_title'), body, confirm: t('msg.revoke'), danger: true }))) return;
		try {
			await del(`${base}/links/${l.id}`);
			toast(t('msg.revoked'));
			await load();
		} catch (e) {
			toastError(e);
		}
	}
</script>

{#if data && (configured.length || data.enabled || data.links.length)}
	<section class="card stack" aria-labelledby="msg-title">
		<div class="row between">
			<h2 id="msg-title">{t('msg.title')}</h2>
			<span class="badge {data.enabled ? 'ok' : ''}">{t(data.enabled ? 'aisc.on' : 'aisc.off')}</span>
		</div>
		{#if !data.ai_enabled}
			<p class="muted">{t('msg.need_ai')}</p>
		{:else if !data.enabled}
			<p class="muted">{t('msg.off_intro')}</p>
			{#if data.can_manage}
				<label class="check consent">
					<input type="checkbox" bind:checked={consent} onchange={() => (consentErr = false)} aria-describedby={consentErr ? 'msg-err' : undefined} />
					<span>{t('msg.consent')}</span>
				</label>
				{#if consentErr}<span id="msg-err" class="err" role="alert">{t('aisc.consent_required')}</span>{/if}
				<div class="row end"><button type="button" class="btn primary" onclick={() => set(true)} disabled={busy}>{t('msg.turn_on')}</button></div>
			{:else}
				<p class="small muted">{t('msg.admin_only')}</p>
			{/if}
		{:else}
			{#if configured.length}<p class="muted">{t('msg.on_intro')}</p>{/if}
			{#if data.enabled_by && data.enabled_at}
				<p class="small muted">{t('aisc.enabled_by', { name: data.enabled_by, date: date(data.enabled_at) })}</p>
			{/if}
			{#if configured.length}
				<div class="row wrap">
					{#each configured as p (p.id)}
						<button type="button" class="btn" onclick={() => connect(p)} disabled={busy || !p.allowed}>
							<Icon name="chat" size={18} />{t('msg.connect', { platform: platformName(p.id) })}
						</button>
					{/each}
				</div>
			{:else}
				<p class="small muted">{t('msg.no_bot')}</p>
			{/if}
			{#if configured.some((p) => !p.allowed)}<p class="small muted">{t('msg.residency')}</p>{/if}

			{#if pending}
				<div class="stack link-card" role="status">
					<h3>{t('msg.scan_title', { platform: platformName(pending.platform) })}</h3>
					<div class="row wrap link-body">
						<img src={qr} width="180" height="180" alt={t('msg.qr_alt', { platform: platformName(pending.platform) })} />
						<div class="stack tight">
							<p>{t(`msg.steps.${pending.platform}`)}</p>
							<a class="btn primary" href={pending.url} target="_blank" rel="noopener noreferrer">{t('msg.open', { platform: platformName(pending.platform) })}</a>
							<p class="small muted">{t('msg.code_hint', { code: pending.code, minutes: String(pending.expires_in_minutes) })}</p>
						</div>
					</div>
					<div class="row end"><button type="button" class="btn ghost" onclick={() => ((pending = null), load())}>{t('intg.done')}</button></div>
				</div>
			{/if}

			<h3>{t('msg.links')}</h3>
			{#if !data.links.length}
				<p class="small muted">{t('msg.no_links')}</p>
			{:else}
				<ul class="links stack tight">
					{#each data.links as l (l.id)}
						<li class="row between">
							<span class="stack tiny">
								<span class="strong">{platformName(l.platform)}</span>
								<span class="small muted">
									{#if !l.mine}{t('intg.by', { name: l.user_name })}{' · '}{/if}{l.linked_at ? t('msg.linked_on', { date: date(l.linked_at) }) : ''}
								</span>
							</span>
							<button type="button" class="btn sm danger" onclick={() => revoke(l)}>{t('msg.revoke')}</button>
						</li>
					{/each}
				</ul>
			{/if}
			<p class="small muted">{t('msg.security_note')}</p>
			{#if data.can_manage}
				<div class="row end"><button type="button" class="btn danger" onclick={() => set(false)} disabled={busy}>{t('msg.turn_off')}</button></div>
			{/if}
		{/if}
	</section>
{/if}

<style>
	.consent {
		align-items: flex-start;
	}
	.consent input {
		margin-block-start: 3px;
	}
	.link-card {
		border: 1px solid var(--border);
		border-radius: var(--radius);
		padding: var(--s3);
	}
	.link-body {
		align-items: center;
		gap: 16px;
	}
	.link-body img {
		background: #fff;
		border-radius: 12px;
		padding: 8px;
	}
	.links {
		list-style: none;
		margin: 0;
		padding: 0;
	}
</style>
