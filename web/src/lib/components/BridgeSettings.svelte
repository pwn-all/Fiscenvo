<script lang="ts">
	// Settings → Services → the company's own bank bridge (owners and admins). Without one, bank feeds use
	// the server's bridge, if any. The token is write-only; a public https address is required. The bridge
	// cannot change while banks are connected through it. Self-contained (company id, on-done callback) so
	// onboarding can embed it.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import SetupCard from './SetupCard.svelte';

	type Bridge = { own: boolean; url: string | null; has_token: boolean; instance: boolean; allowed: boolean };

	let { cid, ondone }: { cid: string; ondone?: () => void } = $props();
	const url = $derived(`/api/companies/${cid}/bank-feeds/bridge`);
	let current = $state<Bridge | null>(null);
	let form = $state({ url: '', token: '' });
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test' | 'remove'>('');
	let open = $state(false);

	function fill(b: Bridge) {
		current = b;
		form = { url: b.url ?? '', token: '' };
		errs = {};
	}

	onMount(async () => {
		try {
			fill(await get<Bridge>(url));
		} catch (e) {
			toastError(e);
		}
	});

	const kept = $derived(!!current?.has_token && current.url === form.url.trim().replace(/\/+$/, ''));

	async function save() {
		const e: Record<string, string> = {};
		if (!form.url.trim()) e.url = 'required';
		if (!form.token.trim() && !kept) e.token = 'required';
		errs = e;
		if (Object.keys(e).length) return;
		busy = 'save';
		try {
			fill(await put<Bridge>(url, { url: form.url.trim(), token: form.token.trim() }));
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
			const r = await post<{ providers: number }>(`${url}/test`);
			toast(t('svc.bridge.test_ok', { n: r.providers }));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!(await ask({ title: t('svc.bridge.remove_title'), body: t('svc.bridge.remove_body'), confirm: t('svc.remove'), danger: true }))) return;
		busy = 'remove';
		try {
			await del(url);
			fill(await get<Bridge>(url));
			toast(t('svc.removed'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const host = $derived.by(() => {
		try {
			return current?.url ? new URL(current.url).host : '';
		} catch {
			return current?.url ?? '';
		}
	});
	const status = $derived(
		!current
			? t('common.loading')
			: current.own
				? t('svc.bridge.status_own', { host })
				: t(current.instance ? 'svc.bridge.status_server' : 'svc.bridge.status_none')
	);
</script>

<SetupCard id="svc-bridge" icon="bank" title={t('svc.bridge.title')} {status} done={!!current?.own} bind:open>
	{#snippet actions()}
		{#if current?.own}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'test' ? t('common.loading') : t('svc.test')}</button>{/if}
	{/snippet}
	<p class="muted">{t('svc.bridge.intro')}</p>
	{#if current && !current.allowed}<div class="alert warn" role="status">{t('svc.residency')}</div>{/if}
	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			save();
		}}
	>
		<Field id="svc-bridge-url" label={t('svc.bridge.url')} type="url" bind:value={form.url} dir="ltr" autocomplete="off" placeholder="https://bank-bridge.example.ae" hint={t('svc.bridge.url_hint')} error={errs.url} />
		<Field
			id="svc-bridge-token"
			label={t('svc.bridge.token')}
			type="password"
			bind:value={form.token}
			dir="ltr"
			autocomplete="new-password"
			hint={kept ? t('svc.secret_kept') : t('svc.bridge.token_hint')}
			error={errs.token}
		/>
		<p class="small muted">{t('svc.bridge.connected_note')}</p>
		<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('svc.secure_note')}</span></p>
		<div class="row between actions">
			<span class="row">
				{#if current?.own}<button type="button" class="btn ghost danger" onclick={remove} disabled={!!busy}>{t('svc.remove')}</button>{/if}
				{#if current?.own}<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'test' ? t('common.loading') : t('svc.test')}</button>{/if}
			</span>
			<button type="submit" class="btn primary" disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
		</div>
	</form>
</SetupCard>

<style>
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
