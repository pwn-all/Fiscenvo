<script lang="ts">
	// Settings → Security: the user's passkeys (add, rename, remove).
	import { onMount } from 'svelte';
	import { api, del, get } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { date } from '#lib/format.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { addPasskey, passkeyErrorText, passkeysAvailable } from '#lib/passkeys.ts';
	import { app, loadMe, toast, toastError } from '#lib/state.svelte.ts';
	import Icon from './Icon.svelte';

	type Passkey = { id: string; name: string; created_at: string; last_used_at: string | null };
	let items = $state<Passkey[] | null>(null);
	let busy = $state(false);
	let editing = $state<string | null>(null);
	let draft = $state('');
	// MFA is mandatory: the last passkey stays unless an authenticator app is on.
	const lastFactor = $derived(items?.length === 1 && !app.me?.user.totp_enabled);

	const load = async () => (items = await get<Passkey[]>('/api/auth/passkeys').catch(() => []));
	onMount(load);

	async function add() {
		const password = await ask({ title: t('pk.password_title'), body: t('pk.password_body'), confirm: t('pk.continue'), password: true });
		if (typeof password !== 'string') return;
		busy = true;
		try {
			await addPasskey(password, t('pk.default_name'));
			toast(t('pk.added'));
			await Promise.all([load(), loadMe()]);
		} catch (e) {
			const text = passkeyErrorText(e);
			if (text === null) toastError(e);
			else if (text) toast(text, 'err');
		} finally {
			busy = false;
		}
	}

	async function rename(p: Passkey) {
		const name = draft.trim();
		editing = null;
		if (!name || name === p.name) return;
		try {
			await api('PATCH', `/api/auth/passkeys/${p.id}`, { name });
			p.name = name;
			toast(t('pk.renamed'));
		} catch (e) {
			toastError(e);
		}
	}

	async function remove(p: Passkey) {
		if (!(await ask({ title: t('pk.remove_title'), body: t('pk.remove_body'), confirm: t('pk.remove'), danger: true }))) return;
		try {
			await del(`/api/auth/passkeys/${p.id}`);
			items = (items ?? []).filter((x) => x.id !== p.id);
			toast(t('pk.removed'));
			await loadMe();
		} catch (e) {
			toastError(e);
		}
	}
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('pk.title')}</h2>
		<p class="small muted">{t('pk.hint')}</p>
	</div>
	{#if !items}
		<div class="skeleton" style="height: 56px"></div>
	{:else}
		{#if items.length}
			<ul class="list">
				{#each items as p (p.id)}
					<li class="row between item">
						<span class="row grow">
							<Icon name="key" />
							{#if editing === p.id}
								<form class="grow" onsubmit={(e) => (e.preventDefault(), rename(p))}>
									<!-- svelte-ignore a11y_autofocus -->
									<input aria-label={t('pk.name')} bind:value={draft} maxlength={60} autofocus onblur={() => rename(p)} />
								</form>
							{:else}
								<span class="stack tiny grow">
									<span class="strong">{p.name}</span>
									<span class="small muted">
										{t('pk.created', { date: date(p.created_at) })}{#if p.last_used_at}{' · '}{t('pk.last_used', { date: date(p.last_used_at) })}{/if}
									</span>
								</span>
							{/if}
						</span>
						<span class="row">
							<button class="btn sm ghost" onclick={() => ((editing = p.id), (draft = p.name))}>{t('pk.rename')}</button>
							<button class="btn sm danger" onclick={() => remove(p)} disabled={lastFactor} title={lastFactor ? t('mfa.last_factor_hint') : undefined}>
								{t('pk.remove')}
							</button>
						</span>
					</li>
				{/each}
			</ul>
			{#if lastFactor}<p class="small muted">{t('mfa.last_factor_hint')}</p>{/if}
		{:else}
			<p class="small muted">{t('pk.none')}</p>
		{/if}
		{#if passkeysAvailable()}
			<div><button class="btn" onclick={add} disabled={busy}><Icon name="plus" size={18} />{busy ? t('common.loading') : t('pk.add')}</button></div>
		{:else}
			<p class="small muted">{t('pk.err_unsupported')}</p>
		{/if}
	{/if}
</section>

<style>
	.item {
		padding-block: 10px;
	}
	.tiny {
		gap: 2px;
	}
</style>
