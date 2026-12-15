<script lang="ts">
	// Settings → E-invoicing, "Apply provider status at once" (docs/E-INVOICING.md "Status webhooks"): the owner's grant
	// that lets the server check an e-invoice the moment Flick or A-Cube says it changed. Admins see it and the address.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { errorText, fieldErrors, isOwner, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	type Hook = { available: boolean; on: boolean; has_secret: boolean; url: string | null };
	let { cid, provider }: { cid: string; provider: 'flick' | 'acube' } = $props();
	let hook = $state<Hook | null>(null);
	let secret = $state('');
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);
	let failed = $state('');
	const path = $derived(`/api/companies/${cid}/einvoicing/webhook`);

	onMount(load);
	async function load() {
		failed = '';
		try {
			hook = await get<Hook>(path);
		} catch (e) {
			failed = errorText(e);
		}
	}

	/** `box`: the switch, set back to what is saved when the change is refused. */
	async function save(on: boolean, withSecret = false, box?: HTMLInputElement) {
		busy = true;
		errs = {};
		try {
			hook = await put<Hook>(path, { on, secret: withSecret ? secret.trim() : undefined });
			secret = '';
			toast(withSecret ? t('common.saved') : t(on ? 'asp.hook.on_done' : 'asp.hook.off_done'));
		} catch (e) {
			if (box && hook) box.checked = hook.on;
			errs = fieldErrors(e);
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function copy() {
		await navigator.clipboard.writeText(hook?.url ?? '');
		toast(t('common.copied'));
	}
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('asp.hook.title')}</h2>
		<p class="small muted">{t('asp.hook.intro')}</p>
	</div>
	{#if !hook && failed}
		<div class="alert danger row between wrap" role="alert">{failed}<button class="btn sm" onclick={load}>{t('common.retry')}</button></div>
	{:else if !hook}
		<div class="skeleton" style="height: 64px"></div>
	{:else if !hook.available}
		<div class="alert warn" role="status">{t('asp.hook.unavailable')}</div>
	{:else}
		<label class="check top">
			<input type="checkbox" checked={hook.on} disabled={!isOwner() || busy} onchange={(e) => save(e.currentTarget.checked, false, e.currentTarget)} aria-describedby="hook-grant" />
			<span class="stack tight">
				<span>{t('asp.hook.switch')}</span>
				<span id="hook-grant" class="small muted">{t('asp.hook.grant')}</span>
			</span>
		</label>
		{#if !isOwner()}<p class="small muted">{t('asp.hook.owner_only')}</p>{/if}
		{#if hook.on}
			{#if hook.url}
				<div class="stack tight">
					<span class="strong small">{t('asp.hook.url')}</span>
					<div class="row nowrap">
						<input class="grow mono" readonly value={hook.url} aria-label={t('asp.hook.url')} onfocus={(e) => e.currentTarget.select()} dir="ltr" />
						<button type="button" class="btn sm" onclick={copy}><Icon name="copy" size={16} />{t('common.copy')}</button>
					</div>
					<p class="small muted">{provider === 'flick' ? t('asp.hook.url_flick') : t('asp.hook.url_acube', { header: 'X-Auth-Token' })}</p>
				</div>
			{/if}
			{#if !hook.has_secret}<div class="alert warn" role="status">{t('asp.hook.no_secret')}</div>{/if}
			{#if isOwner()}
				<form
					class="stack"
					novalidate
					onsubmit={(e) => {
						e.preventDefault();
						if (secret.trim()) save(true, true);
					}}
				>
					<Field
						id="hook-secret"
						label={provider === 'flick' ? t('asp.hook.secret_flick') : t('asp.hook.secret_acube')}
						type="password"
						bind:value={secret}
						autocomplete="new-password"
						dir="ltr"
						hint={hook.has_secret ? t('svc.secret_kept') : provider === 'flick' ? t('asp.hook.secret_flick_hint') : t('asp.hook.secret_acube_hint')}
						error={errs.secret}
					/>
					<div class="row">
						<button class="btn" type="submit" disabled={busy || !secret.trim()}>{t('asp.hook.save_secret')}</button>
					</div>
				</form>
			{/if}
		{/if}
	{/if}
</section>

<style>
	.top {
		align-items: flex-start;
	}
	.nowrap {
		flex-wrap: nowrap;
	}
	input.mono {
		min-width: 0;
		font-size: 0.82rem;
	}
</style>
