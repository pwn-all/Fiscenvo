<script lang="ts">
	// Settings → Services → the company's own OAuth apps for moving from Zoho Books, QuickBooks Online and
	// Xero (owners and admins). Without one, a move uses the server's app, if any. The client secret is
	// write-only. These apps have no call to test without a user signing in: the move itself checks them.
	// Self-contained (company id, on-done callback) so onboarding can embed it.
	import { onMount } from 'svelte';
	import { del, get, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import SetupCard from './SetupCard.svelte';

	type Source = 'zoho' | 'qbo' | 'xero';
	type App = { own: boolean; client_id: string | null; has_secret: boolean; instance: boolean };
	type Apps = { redirect_uri: string; apps: Record<Source, App> };
	const SOURCES: Source[] = ['zoho', 'qbo', 'xero'];

	let { cid, ondone }: { cid: string; ondone?: () => void } = $props();
	const url = $derived(`/api/companies/${cid}/migrate/apps`);
	let data = $state<Apps | null>(null);
	let source = $state<Source>('xero');
	let form = $state({ client_id: '', client_secret: '' });
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'remove'>('');
	let open = $state(false);

	const app = $derived(data?.apps[source] ?? null);

	function pick() {
		form = { client_id: data?.apps[source].client_id ?? '', client_secret: '' };
		errs = {};
	}

	onMount(async () => {
		try {
			data = await get<Apps>(url);
			pick();
		} catch (e) {
			toastError(e);
		}
	});

	const sourceOpts = $derived(
		SOURCES.map((s) => {
			const a = data?.apps[s];
			return {
				value: s,
				label: tc('mig.src', s),
				hint: a?.own ? (a.client_id ?? '') : t(a?.instance ? 'svc.mig.server' : 'svc.mig.none'),
				badge: a?.own ? t('svc.mig.own') : undefined,
				tone: 'ok' as const
			};
		})
	);

	async function save() {
		const e: Record<string, string> = {};
		if (!form.client_id.trim()) e.client_id = 'required';
		if (!form.client_secret.trim() && !(app?.has_secret && app.client_id === form.client_id.trim())) e.client_secret = 'required';
		errs = e;
		if (Object.keys(e).length) return;
		busy = 'save';
		try {
			data = await put<Apps>(`${url}/${source}`, { client_id: form.client_id.trim(), client_secret: form.client_secret.trim() });
			pick();
			toast(t('svc.saved'));
			ondone?.();
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!(await ask({ title: t('svc.mig.remove_title'), body: t('svc.mig.remove_body'), confirm: t('svc.remove'), danger: true }))) return;
		busy = 'remove';
		try {
			await del(`${url}/${source}`);
			data = await get<Apps>(url);
			pick();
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

	const owned = $derived(SOURCES.filter((s) => data?.apps[s].own));
	const status = $derived(
		!data
			? t('common.loading')
			: owned.length
				? t('svc.mig.status_own', { names: owned.map((s) => tc('mig.src', s)).join(', ') })
				: t(SOURCES.some((s) => data?.apps[s].instance) ? 'svc.mig.status_server' : 'svc.mig.status_none')
	);
</script>

<SetupCard id="svc-mig" icon="database" title={t('svc.mig.title')} {status} done={owned.length > 0} bind:open>
	<p class="muted">{t('svc.mig.intro')}</p>
	<Picker id="svc-mig-source" label={t('svc.mig.source')} bind:value={source} options={sourceOpts} onchange={pick} />
	{#if data}
		<div class="stack tight">
			<span class="label">{t('svc.mig.redirect')}</span>
			<div class="row copyable">
				<span class="mono grow" dir="ltr">{data.redirect_uri}</span>
				<button type="button" class="btn ghost sm" onclick={() => copy(data?.redirect_uri ?? '')} aria-label={t('common.copy')}><Icon name="copy" size={16} /></button>
			</div>
			<span class="small muted">{t('svc.mig.redirect_hint')}</span>
		</div>
	{/if}
	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			save();
		}}
	>
		<div class="grid c2">
			<Field id="svc-mig-id" label={t('svc.mig.client_id')} bind:value={form.client_id} dir="ltr" autocomplete="off" error={errs.client_id} />
			<Field
				id="svc-mig-secret"
				label={t('svc.mig.client_secret')}
				type="password"
				bind:value={form.client_secret}
				dir="ltr"
				autocomplete="new-password"
				hint={app?.has_secret && app.client_id === form.client_id.trim() ? t('svc.secret_kept') : undefined}
				error={errs.client_secret}
			/>
		</div>
		<p class="small muted">{t('svc.mig.no_test')}</p>
		<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('svc.secure_note')}</span></p>
		<div class="row between actions">
			<span class="row">{#if app?.own}<button type="button" class="btn ghost danger" onclick={remove} disabled={!!busy}>{t('svc.remove')}</button>{/if}</span>
			<button type="submit" class="btn primary" disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
		</div>
	</form>
</SetupCard>

<style>
	.copyable {
		gap: 8px;
		flex-wrap: nowrap;
		padding: 8px 8px 8px 14px;
		border-radius: 12px;
		background: var(--surface-2);
	}
	.copyable .mono {
		min-width: 0;
		overflow-wrap: anywhere;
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
