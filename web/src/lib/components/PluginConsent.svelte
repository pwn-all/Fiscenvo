<script lang="ts">
	// Install / update consent (docs/PLUGINS.md "Installing"): who published the package, then one unticked box per
	// permission and per site. Required ones must be ticked; an unverified publisher needs an owner and the
	// "I understand the risks" box. A host template asks for the one site it may call. Nothing is stored until Install.
	import { post } from '#lib/api.ts';
	import { isolated } from '#lib/format.ts';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { comboLive, concreteGrant, consentList, hostSuffix, initialGrant, loc, missingRequired, namedLabel, type Inspection, type Install } from '#lib/plugins.ts';
	import { fieldErrors, isOwner, toast, toastError } from '#lib/state.svelte.ts';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';
	import PluginPermissions, { permText } from './PluginPermissions.svelte';

	let {
		cid,
		ins = $bindable(),
		pkg,
		oninstalled
	}: { cid: string; ins: Inspection | null; pkg: unknown; oninstalled: (i: Install) => void } = $props();

	let granted = $state<string[]>([]);
	let hosts = $state<Record<string, string>>({});
	let accept = $state(false);
	let busy = $state(false);
	let error = $state('');

	const list = $derived(ins ? consentList(ins) : []);
	const owner = $derived(isOwner());
	const missing = $derived(missingRequired(list, granted));
	const grant = $derived(concreteGrant(granted, hosts));
	const canInstall = $derived(!!ins && !busy && !missing.length && grant !== null && (ins.verified || (owner && accept)));

	$effect(() => {
		if (!ins) return;
		granted = initialGrant(ins, consentList(ins));
		const before = ins.installed?.granted ?? [];
		hosts = Object.fromEntries(ins.permissions.filter((p) => hostSuffix(p.id) !== null).map((p) => [p.id, namedLabel(p.id, before)]));
		accept = false;
		error = '';
	});

	async function install() {
		if (!ins || !canInstall) return;
		busy = true;
		error = '';
		try {
			const res = await post<Install>(`/api/companies/${cid}/plugins`, { package: pkg, granted: grant, accept_risks: ins.verified ? undefined : accept });
			toast(t(ins.installed ? 'plg.updated' : 'plg.installed', { name: res.name }));
			ins = null;
			oninstalled(res);
		} catch (e) {
			const f = fieldErrors(e).granted;
			if (f) error = tc('v', f);
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<Modal open={ins !== null} title={ins ? t(ins.installed ? 'plg.update_title' : 'plg.install_title', { name: ins.manifest.name }) : ''} wide onclose={() => (ins = null)}>
	{#if ins}
		<div class="stack">
			<div class="stack tight">
				<p class="small muted">
					{ins.installed ? t('plg.update_from', { from: isolated(ins.installed.version), to: isolated(ins.manifest.version) }) : t('plg.version', { version: isolated(ins.manifest.version) })}
				</p>
				{#if ins.manifest.description}<p>{loc(ins.manifest.description, i18n.locale)}</p>{/if}
			</div>

			<section class="stack tight" aria-label={t('plg.publisher')}>
				{#if ins.verified}
					<div class="alert ok row">
						<Icon name="shield" size={18} />
						<span class="grow"><strong>{ins.publisher.name}</strong> · {t('plg.verified_note')}</span>
					</div>
				{:else}
					<div class="alert danger warning" role="alert">
						<p><span class="bang" aria-hidden="true">(!)</span> <strong>{t('plg.warn_title')}</strong> {t('plg.warn_body')}</p>
						<p class="small"><strong>{t('plg.claims', { publisher: ins.publisher.name })}</strong></p>
					</div>
					{#if owner}
						<label class="check"><input type="checkbox" bind:checked={accept} /><span class="strong">{t('plg.accept_risks')}</span></label>
					{:else}
						<p class="err">{t('plg.owner_only_unverified')}</p>
					{/if}
				{/if}
				<dl class="kv small">
					<dt>{t('plg.key')}</dt>
					<dd class="mono" dir="ltr">{ins.publisher.key}</dd>
					<dt>{t('plg.fingerprint')}</dt>
					<dd class="mono" dir="ltr">{ins.package_hash}</dd>
				</dl>
			</section>

			<section class="stack tight">
				<h3>{t('plg.permissions')}</h3>
				{#if list.length}
					<p class="small muted">{t('plg.permissions_hint')}</p>
					<PluginPermissions id="consent" items={list} bind:granted bind:hosts added={ins.added} {owner} />
				{:else}
					<p class="small muted">{t('plg.no_perms')}</p>
				{/if}
				{#if ins.removed.length}
					<div class="alert">
						<strong>{t('plg.removed_title')}</strong>
						<ul>{#each ins.removed as id (id)}<li><s>{permText(id)}</s></li>{/each}</ul>
					</div>
				{/if}
				{#each ins.combos as c (c.code)}
					{@const live = comboLive(c, granted)}
					{@const known = tc('plg.combo', c.code)}
					<div class="alert {live ? 'danger' : 'warn'}" role={live ? 'alert' : undefined}>
						<strong><Icon name="alert" size={16} /> {t('plg.combo_title')}</strong>
						<p>{known === c.code ? t('plg.combo_generic', { list: c.permissions.map(permText).join(' + ') }) : known}</p>
						{#if live}<p class="small">{t('plg.combo_live')}</p>{/if}
					</div>
				{/each}
				{#if !owner && list.some((p) => p.critical)}<p class="small muted">{t('plg.critical_owner')}</p>{/if}
			</section>

			{#if missing.length}<p class="small err" id="consent-missing">{t('plg.missing_required')}</p>{/if}
			{#if error}<p class="err" role="alert">{error}</p>{/if}
			<div class="row end">
				<button type="button" class="btn" onclick={() => (ins = null)}>{t('common.cancel')}</button>
				<button type="button" class="btn primary" onclick={install} disabled={!canInstall} aria-describedby={missing.length ? 'consent-missing' : undefined}>
					{busy ? t('common.loading') : ins.installed ? t('plg.update') : t('plg.install')}
				</button>
			</div>
		</div>
	{/if}
</Modal>

<style>
	.warning {
		border: 1px solid var(--danger);
		display: grid;
		gap: 8px;
	}
	.warning p {
		margin: 0;
	}
	.bang {
		display: inline-grid;
		place-items: center;
		min-width: 1.6em;
		padding: 0 4px;
		border-radius: 999px;
		background: var(--danger);
		color: var(--ink);
		font-weight: 700;
	}
	.kv {
		margin: 0;
		display: grid;
		gap: 2px;
	}
	.kv dt {
		color: var(--muted);
	}
	.kv dd {
		margin: 0 0 6px;
		overflow-wrap: anywhere;
	}
	ul {
		margin: 4px 0 0;
		padding-inline-start: 20px;
	}
	.alert p {
		margin: 4px 0 0;
	}
	.strong {
		font-weight: 600;
	}
</style>
