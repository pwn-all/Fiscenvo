<script lang="ts">
	// One installed plugin (owners and admins): its settings form (from the manifest), the permissions it holds,
	// new ones an update asks for, on/off, the kill switch for background work, webhook addresses and uninstall.
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { dateTime, isolated } from '#lib/format.ts';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { concreteGrant, describe, loc, type Install, type Policy } from '#lib/plugins.ts';
	import { errorText, fieldErrors, isAdmin, isOwner, toast, toastError } from '#lib/state.svelte.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import PluginPermissions from '#lib/components/PluginPermissions.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const base = $derived(`/api/companies/${cid}/plugins/${id}`);
	const back = $derived(`/c/${cid}/settings?tab=plugins`);

	let p = $state<Install | null>(null);
	let policy = $state<Policy | null>(null);
	let error = $state('');
	let busy = $state('');
	let values = $state<Record<string, unknown>>({});
	let secrets = $state<Record<string, string>>({});
	let errs = $state<Record<string, string>>({});
	let keep = $state<string[]>([]);
	let reOpen = $state(false);
	let accepting = $state<string[]>([]);
	let hosts = $state<Record<string, string>>({});

	function fill(next: Install) {
		p = next;
		values = Object.fromEntries(next.settings.filter((s) => s.type !== 'secret').map((s) => [s.key, s.value ?? (s.type === 'boolean' ? false : '')]));
		secrets = {};
		keep = [...next.granted];
	}

	$effect(() => {
		const path = base;
		untrack(async () => {
			p = null;
			error = '';
			try {
				const [ins, pol] = await Promise.all([get<Install>(path), get<Policy>('/api/plugins/policy')]);
				policy = pol;
				fill(ins);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	/** Run a call that returns the updated install. */
	async function act(label: string, fn: () => Promise<Install>, okText: string) {
		busy = label;
		errs = {};
		try {
			fill(await fn());
			toast(okText);
			return true;
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
			return false;
		} finally {
			busy = '';
		}
	}

	const catalog = $derived(policy?.catalog ?? []);
	const grantedItems = $derived((p?.granted ?? []).map((x) => describe(x, catalog)));
	const pendingItems = $derived((p?.pending ?? []).map((x) => describe(x, catalog)));
	const permsChanged = $derived(!!p && (keep.length !== p.granted.length || keep.some((x) => !p!.granted.includes(x))));

	function saveSettings(e: SubmitEvent) {
		e.preventDefault();
		// Secrets are write-only: an empty box keeps the stored one.
		const typed = Object.fromEntries(Object.entries(secrets).filter(([, v]) => v));
		act('settings', () => put<Install>(`${base}/settings`, { values, secrets: typed }), t('plg.settings_saved'));
	}

	// A host template among them is accepted as the one site typed for it.
	const acceptGrant = $derived(concreteGrant(accepting, hosts));

	async function accept() {
		if (!acceptGrant) return;
		const granted = [...p!.granted, ...acceptGrant];
		if (await act('perms', () => put<Install>(`${base}/permissions`, { granted }), t('plg.perms_saved'))) reOpen = false;
	}

	async function kill() {
		if (!(await ask({ title: t('plg.kill_title'), body: t('plg.kill_body'), confirm: t('plg.kill'), danger: true }))) return;
		act('kill', () => post<Install>(`${base}/kill`), t('plg.killed'));
	}

	async function uninstall() {
		if (!(await ask({ title: t('plg.uninstall_title', { name: p!.name }), body: t('plg.uninstall_body'), confirm: t('plg.uninstall'), danger: true }))) return;
		busy = 'delete';
		try {
			await del(base);
			toast(t('plg.uninstalled'));
			await goto(back);
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function copy(text: string) {
		await navigator.clipboard.writeText(text);
		toast(t('common.copied'));
	}
</script>

<svelte:head><title>{p?.name ?? t('plg.tab')} · {t('app.name')}</title></svelte:head>

<div class="page narrow">
	{#if !isAdmin()}
		<div class="alert">{t('plg.admin_only')}</div>
	{:else if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !p}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 120px"></div>{/each}</div>
	{:else}
		<div class="stack loose">
			<div class="page-head">
				<div class="stack tight">
					<a href={back} class="small"><span class="back-arrow">←</span> {t('plg.tab')}</a>
					<div class="row">
						<h1>{p.name}</h1>
						{#if p.verified}
							<span class="badge ok"><Icon name="check" size={12} />{t('plg.verified')}</span>
						{:else}
							<span class="badge danger"><strong aria-hidden="true">(!)</strong>{t('plg.unverified')}</span>
						{/if}
					</div>
					<p class="small muted">{t(p.verified ? 'plg.by' : 'plg.claims', { publisher: p.publisher.name })} · {t('plg.version', { version: isolated(p.version) })} · <code dir="ltr">{p.plugin_id}</code></p>
					{#if loc(p.description, i18n.locale)}<p class="muted">{loc(p.description, i18n.locale)}</p>{/if}
				</div>
			</div>

			{#if p.pending.length}
				<div class="alert warn row" role="status">
					<span class="grow"><strong>{t('plg.pending_title')}</strong> · {t('plg.pending_body', { version: isolated(p.version), n: p.pending.length })}</span>
					<button type="button" class="btn sm" onclick={() => ((accepting = []), (reOpen = true))}>{t('plg.review')}</button>
				</div>
			{/if}

			<section class="card stack">
				<div class="toggle-row">
					<div class="grow stack tight">
						<span id="plg-switch" class="strong">{t('plg.switch')}</span>
						<span class="small muted">{t('plg.switch_hint')}</span>
					</div>
					<button
						type="button"
						role="switch"
						class="switch"
						aria-checked={p.enabled}
						aria-labelledby="plg-switch"
						disabled={!!busy}
						onclick={() => act('enabled', () => put<Install>(`${base}/enabled`, { enabled: !p!.enabled }), t(p!.enabled ? 'plg.turned_off' : 'plg.turned_on'))}
					>
						<span class="knob"></span>
					</button>
				</div>
				<div class="row between">
					<div class="stack tight grow">
						<span class="strong">{t('plg.background')}</span>
						<span class="small muted">{policy && !policy.background ? t('plg.background_server_off') : p.background ? t('plg.background_on') : t('plg.background_off')}</span>
					</div>
					{#if p.background}
						<button type="button" class="btn danger" onclick={kill} disabled={!!busy}><Icon name="x" size={18} />{t('plg.kill')}</button>
					{/if}
				</div>
				{#if p.last_error}
					{@const e = p.last_error}
					<div class="alert {e.given_up ? 'danger' : 'warn'}" role="status">
						{t('plg.last_error', { job: `${tc('plg.job', e.kind)} ${e.name}`, date: dateTime(e.at), error: tc('plg.err', e.error) })}
						{#if e.given_up}{t('plg.given_up')}{/if}
					</div>
				{/if}
			</section>

			<section class="card stack" aria-labelledby="plg-settings">
				<h2 id="plg-settings">{t('plg.settings')}</h2>
				{#if !p.settings.length}
					<p class="small muted">{t('plg.no_settings')}</p>
				{:else}
					<form class="stack" onsubmit={saveSettings} novalidate>
						{#each p.settings as s (s.key)}
							{@const label = loc(s.label, i18n.locale) || s.key}
							{#if s.type === 'secret'}
								<Field
									id="ps-{s.key}"
									{label}
									type="password"
									bind:value={secrets[s.key]}
									autocomplete="off"
									dir="ltr"
									hint={s.set ? t('plg.secret_set') : t('plg.secret_unset')}
									error={errs[`secrets.${s.key}`]}
								/>
							{:else if s.type === 'boolean'}
								<label class="check"><input type="checkbox" bind:checked={values[s.key] as boolean} /><span>{label}</span></label>
							{:else if s.type === 'select'}
								<Picker
									id="ps-{s.key}"
									{label}
									bind:value={values[s.key] as string}
									options={(s.options ?? []).map((o) => ({ value: o, label: o }))}
									placeholder={t('common.select')}
									error={errs[`values.${s.key}`]}
								/>
							{:else}
								<Field
									id="ps-{s.key}"
									{label}
									type={s.type === 'number' ? 'number' : 'text'}
									bind:value={values[s.key]}
									inputmode={s.type === 'number' ? 'decimal' : undefined}
									error={errs[`values.${s.key}`]}
								/>
							{/if}
						{/each}
						<div class="row end"><button class="btn primary" type="submit" disabled={!!busy}>{t('common.save')}</button></div>
					</form>
				{/if}
			</section>

			<section class="card stack" aria-labelledby="plg-perms">
				<div class="stack tight">
					<h2 id="plg-perms">{t('plg.granted')}</h2>
					<p class="small muted">{t('plg.granted_hint')}</p>
				</div>
				{#if grantedItems.length}
					<PluginPermissions id="granted" items={grantedItems} bind:granted={keep} owner={isOwner()} />
					<div class="row end">
						<button
							class="btn primary"
							type="button"
							disabled={!!busy || !permsChanged}
							onclick={() => act('perms', () => put<Install>(`${base}/permissions`, { granted: keep }), t('plg.perms_saved'))}
						>
							{t('plg.save_perms')}
						</button>
					</div>
				{:else}
					<p class="small muted">{t('plg.none_granted')}</p>
				{/if}
			</section>

			{#if p.webhooks.length}
				<section class="card stack" aria-labelledby="plg-hooks">
					<div class="stack tight">
						<h2 id="plg-hooks">{t('plg.webhooks')}</h2>
						<p class="small muted">{t('plg.webhooks_hint')}</p>
					</div>
					{#each p.webhooks as w (w.name)}
						<div class="stack tight">
							<span class="label" dir="ltr">{w.name}</span>
							<div class="row hook">
								<input class="mono grow" readonly value={w.url} dir="ltr" aria-label={w.name} onfocus={(e) => e.currentTarget.select()} />
								<button type="button" class="btn sm" onclick={() => copy(w.url)}><Icon name="copy" size={16} />{t('common.copy')}</button>
							</div>
						</div>
					{/each}
				</section>
			{/if}

			<section class="card stack tight" aria-labelledby="plg-activity">
				<h2 id="plg-activity">{t('plg.activity')}</h2>
				<p class="small">
					{p.installed_by ? t('plg.installed_by', { date: dateTime(p.installed_at), name: p.installed_by }) : t('plg.installed_on', { date: dateTime(p.installed_at) })}
					· {t('plg.updated_on', { date: dateTime(p.updated_at) })}
				</p>
				<p class="small muted">{t('plg.audit_note')}</p>
			</section>

			<section class="card stack tight danger-zone" aria-labelledby="plg-danger">
				<h2 id="plg-danger">{t('plg.danger_zone')}</h2>
				<p class="small muted">{t('plg.uninstall_body')}</p>
				<div><button type="button" class="btn danger" onclick={uninstall} disabled={!!busy}><Icon name="trash" size={18} />{t('plg.uninstall')}</button></div>
			</section>
		</div>
	{/if}
</div>

{#if p}
	<Modal bind:open={reOpen} title={t('plg.reconsent_title', { name: p.name })} wide>
		<div class="stack">
			<p class="small muted">{t('plg.pending_body', { version: isolated(p.version), n: p.pending.length })}</p>
			<PluginPermissions id="pending" items={pendingItems} bind:granted={accepting} bind:hosts added={p.pending} owner={isOwner()} />
			{#if !isOwner() && pendingItems.some((x) => x.critical)}<p class="small muted">{t('plg.critical_owner')}</p>{/if}
			<div class="row end">
				<button type="button" class="btn" onclick={() => (reOpen = false)}>{t('common.cancel')}</button>
				<button type="button" class="btn primary" onclick={accept} disabled={!!busy || !accepting.length || !acceptGrant}>{t('plg.allow_selected')}</button>
			</div>
		</div>
	</Modal>
{/if}

<style>
	.toggle-row {
		display: flex;
		align-items: center;
		gap: var(--s2);
	}
	.strong {
		font-weight: 600;
	}
	.hook {
		flex-wrap: nowrap;
	}
	.hook input {
		min-width: 0;
	}
	.danger-zone {
		border: 1px solid var(--danger-soft);
	}
</style>
