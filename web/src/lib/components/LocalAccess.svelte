<script lang="ts" module>
	import { tc } from '#lib/i18n/index.svelte.ts';
	import type { PickerOption } from './Picker.svelte';

	export type Access = 'local' | 'network' | 'internet';
	type Network = { url: string; ip_url: string | null; page: string; page_qr_svg: string; fingerprint: string };

	/** The three answers to "who can open Fiscenvo" (also on the welcome screen). */
	export function accessOptions(safest: string): PickerOption[] {
		return (['local', 'network', 'internet'] as const).map((v) => ({
			value: v,
			label: tc('local.opt', v),
			hint: tc('local.hint', v),
			badge: v === 'local' ? safest : undefined,
			tone: 'ok' as const
		}));
	}
</script>

<script lang="ts">
	// Settings → Preferences: who can open this install (local mode only; nothing shows on a server). Only the
	// install's first account changes it, with its password; Fiscenvo then restarts at the new address.
	import { onMount } from 'svelte';
	import { ApiError, downloadBlob, get, getBlob, put } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';

	type Info = {
		access: Access;
		public_url: string | null;
		url: string;
		local_url: string;
		can_change: boolean;
		totp: boolean;
		data_dir: string | null;
		network: Network | null;
	};

	let info = $state<Info | null>(null);
	let access = $state<Access>('local');
	let publicUrl = $state('');
	let password = $state('');
	let errs = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	let moved = $state('');

	onMount(async () => {
		try {
			info = await get<Info>('/api/local/access');
			access = info.access;
			publicUrl = info.public_url ?? '';
		} catch (e) {
			if (!(e instanceof ApiError && e.status === 404)) error = errorText(e);
		}
	});

	// The install's certificate authority is made only when the owner looks at the network option.
	let askedNetwork = false;
	$effect(() => {
		if (access !== 'network' || !info?.can_change || info.network || askedNetwork) return;
		askedNetwork = true;
		get<Info>('/api/local/access?network=true').then(
			(fresh) => info && (info.network = fresh.network),
			(e) => (error = errorText(e))
		);
	});

	const options = $derived(accessOptions(t('local.safest')));
	// Addresses and paths stay left to right inside Arabic sentences (Unicode first-strong isolate).
	const iso = (s: string) => String.fromCharCode(0x2068) + s + String.fromCharCode(0x2069);
	const changed = $derived(!!info && (access !== info.access || (access === 'internet' && publicUrl.trim() !== (info.public_url ?? ''))));
	const qr = $derived(info?.network ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(info.network.page_qr_svg)}` : '');

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errs = {};
		error = '';
		try {
			const res = await put<{ url: string }>('/api/local/access', { access, public_url: publicUrl.trim(), password });
			password = '';
			moved = res.url;
			// The server restarts at the new address; this page's session belongs to the old one.
			setTimeout(() => location.assign(res.url), 4000);
		} catch (err) {
			errs = fieldErrors(err);
			if (!Object.keys(errs).length) error = errorText(err);
		} finally {
			busy = false;
		}
	}

	async function downloadCa() {
		try {
			downloadBlob(await getBlob('/api/local/ca.crt'), 'fiscenvo-ca.crt');
		} catch (e) {
			error = errorText(e);
		}
	}
</script>

{#snippet fingerprint(n: Network)}
	<div class="stack tight">
		<p class="small">{t('local.net_fp')}</p>
		<p class="mono fp" dir="ltr">{n.fingerprint}</p>
	</div>
{/snippet}

{#if info}
	<section class="card stack" aria-labelledby="local-title">
		<div class="row between">
			<h2 id="local-title">{t('local.title')}</h2>
			<span class="badge {info.access === 'local' ? 'ok' : 'warn'}">{tc('local.opt', info.access)}</span>
		</div>
		<p class="muted">{t('local.now', { url: iso(info.url) })}</p>
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

		{#if moved}
			<div class="alert ok" role="status">{t('local.moved', { url: iso(moved) })}</div>
		{:else if info.can_change}
			<form class="stack" onsubmit={save} novalidate>
				<Picker id="local-access" label={t('local.choice')} bind:value={access} {options} error={errs.access} />

				{#if access !== 'local'}
					<div class="alert warn stack tight" role="note">
						<strong>{t('local.warn_title')}</strong>
						<span>{t('local.warn')}</span>
						<span>{t('local.passkeys')}</span>
					</div>
				{/if}

				{#if access === 'network'}
					{#if info.network}
						{@const n = info.network}
						<p>{t('local.net_intro')}</p>
						<div class="stack tight">
							<p>{t('local.net_step1')}</p>
							<div><button type="button" class="btn" onclick={downloadCa}><Icon name="download" size={18} />{t('local.net_download')}</button></div>
							<p class="small muted">{t('local.net_os')}</p>
						</div>
						<div class="row step2">
							<img class="qr" src={qr} alt={t('local.net_qr')} width="140" height="140" />
							<p>{t('local.net_step2', { page: iso(n.page) })}</p>
						</div>
						{@render fingerprint(n)}
						{#if info.access !== 'network'}<p>{t('local.net_step3', { url: iso(n.url) })}</p>{/if}
						{#if n.ip_url}<p class="small muted">{t('local.net_ip', { ip: iso(n.ip_url) })}</p>{/if}
						<p class="small muted">{t('local.net_firewall')}</p>
					{:else}
						<div class="alert">{t('local.net_unavailable')}</div>
					{/if}
				{:else if access === 'internet'}
					<p>{t('local.inet_intro', { local: iso(info.local_url) })}</p>
					<Field
						id="local-url"
						label={t('local.url')}
						type="url"
						bind:value={publicUrl}
						hint={t('local.url_hint')}
						placeholder="https://"
						inputmode="url"
						dir="ltr"
						error={errs.public_url}
					/>
				{/if}

				{#if changed && !(access === 'network' && !info.network)}
					{#if !info.totp}<div class="alert warn" role="note">{t('err.totp_first')}</div>{/if}
					<Field id="local-password" label={t('local.password')} type="password" bind:value={password} autocomplete="current-password" error={errs.password} />
					<div><button class="btn primary" type="submit" disabled={busy || !password}>{busy ? t('common.loading') : t('local.save')}</button></div>
				{/if}
			</form>
		{:else}
			<p class="small muted">{t('local.owner_only')}</p>
			{#if info.network}{@render fingerprint(info.network)}{/if}
		{/if}

		{#if info.data_dir}<p class="small muted">{t('local.backup', { dir: iso(info.data_dir) })}</p>{/if}
	</section>
{/if}

<style>
	.fp {
		margin: 0;
		padding: 10px 12px;
		border-radius: var(--radius);
		background: var(--surface-2);
		font-size: 0.85rem;
		word-break: break-all;
	}
	.qr {
		flex: none;
		border-radius: 8px;
		background: #fff;
		padding: 6px;
	}
	.step2 {
		align-items: center;
		flex-wrap: wrap;
		gap: var(--s2);
	}
	.step2 p {
		flex: 1 1 16rem;
		margin: 0;
		word-break: break-word;
	}
</style>
