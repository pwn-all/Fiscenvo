<script lang="ts">
	// Settings → Plugins (owners and admins): installed plugins and "Add plugin" (upload a .fpk, the server checks
	// its signature and publisher, then the consent dialog asks for each permission).
	import { onMount } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { isolated } from '#lib/format.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { Inspection, Install, Policy } from '#lib/plugins.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Icon from './Icon.svelte';
	import PluginConsent from './PluginConsent.svelte';

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/plugins`);
	let policy = $state<Policy | null>(null);
	let list = $state<Install[] | null>(null);
	let file = $state<HTMLInputElement>();
	let checking = $state(false);
	let busy = $state('');
	let ins = $state<Inspection | null>(null);
	let pkg = $state<unknown>(null);

	onMount(async () => {
		try {
			[policy, list] = await Promise.all([get<Policy>('/api/plugins/policy'), get<Install[]>(base)]);
		} catch (e) {
			toastError(e);
		}
	});

	async function pick() {
		const f = file?.files?.[0];
		if (file) file.value = ''; // the same file can be picked again after a cancel
		if (!f) return;
		let data: { manifest?: unknown; wasm?: unknown; signature?: unknown } | null = null;
		try {
			data = JSON.parse(await f.text());
		} catch {
			/* not JSON */
		}
		if (!data || typeof data.manifest !== 'string' || typeof data.wasm !== 'string' || typeof data.signature !== 'string') return toast(t('plg.bad_file'), 'err');
		checking = true;
		try {
			ins = await post<Inspection>(`${base}/inspect`, { package: data });
			pkg = data;
		} catch (e) {
			// A refused package (broken signature, not a module, bad manifest) is a field error on `package`.
			const code = fieldErrors(e).package;
			if (code) toast(tc('v', code), 'err');
			else toastError(e);
		} finally {
			checking = false;
		}
	}

	function installed(i: Install) {
		const all = list ?? [];
		const at = all.findIndex((x) => x.id === i.id);
		list = at >= 0 ? all.with(at, i) : [...all, i];
		pkg = null;
	}

	async function setEnabled(p: Install) {
		busy = p.id;
		try {
			installed(await put<Install>(`${base}/${p.id}/enabled`, { enabled: !p.enabled }));
			toast(t(p.enabled ? 'plg.turned_off' : 'plg.turned_on'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
</script>

<section class="card stack" aria-labelledby="plg-title">
	<div class="row between">
		<h2 id="plg-title">{t('plg.tab')}</h2>
		{#if policy && policy.policy !== 'off'}
			<button type="button" class="btn primary" onclick={() => file?.click()} disabled={checking}>
				<Icon name="upload" size={18} />{checking ? t('plg.checking') : t('plg.add')}
			</button>
			<input bind:this={file} type="file" accept=".fpk,application/json" class="sr-only" tabindex="-1" aria-hidden="true" onchange={pick} />
		{/if}
	</div>
	<p class="muted">{t('plg.intro')}</p>
	{#if policy?.policy === 'off'}<div class="alert" role="status">{t('plg.off')}</div>{/if}
	{#if policy?.policy === 'verified'}<p class="small muted">{t('plg.verified_only')}</p>{/if}
</section>

{#if !list}
	<div class="skeleton" style="height: 96px"></div>
{:else if !list.length}
	<p class="small muted empty">{t('plg.none')}</p>
{:else}
	<ul class="plugins stack">
		{#each list as p (p.id)}
			<li class="card">
				<div class="head">
					<span class="ico" class:bad={!p.verified} aria-hidden="true"><Icon name={p.verified ? 'box' : 'alert'} size={20} /></span>
					<div class="stack tight text">
						<h3><a href="/c/{cid}/settings/plugins/{p.id}">{p.name}</a></h3>
						<p class="small muted">{t(p.verified ? 'plg.by' : 'plg.claims', { publisher: p.publisher.name })} · {t('plg.version', { version: isolated(p.version) })}</p>
						<div class="row tags">
							{#if p.verified}
								<span class="badge ok"><Icon name="check" size={12} />{t('plg.verified')}</span>
							{:else}
								<span class="badge danger"><strong aria-hidden="true">(!)</strong>{t('plg.unverified')}</span>
							{/if}
							{#if p.pending.length}<span class="badge warn">{t('plg.pending_badge', { n: p.pending.length })}</span>{/if}
						</div>
					</div>
					<div class="row acts">
						<button
							type="button"
							role="switch"
							class="switch"
							aria-checked={p.enabled}
							aria-label="{t('plg.switch')}: {p.name}"
							disabled={busy === p.id}
							onclick={() => setEnabled(p)}
						>
							<span class="knob"></span>
						</button>
						<a class="btn sm" href="/c/{cid}/settings/plugins/{p.id}">{t('plg.open')}<Icon name="chevron" size={16} /></a>
					</div>
				</div>
			</li>
		{/each}
	</ul>
{/if}

<PluginConsent {cid} bind:ins {pkg} oninstalled={installed} />

<style>
	.plugins {
		list-style: none;
		margin: var(--s2) 0 0;
		padding: 0;
	}
	.empty {
		margin-block-start: var(--s2);
	}
	.head {
		display: grid;
		grid-template-columns: 44px minmax(0, 1fr) auto;
		align-items: center;
		gap: var(--s2);
	}
	@media (max-width: 560px) {
		.head {
			grid-template-columns: 44px minmax(0, 1fr);
		}
		.acts {
			grid-column: 1 / -1;
			justify-content: flex-end;
		}
	}
	.ico {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		border-radius: 50%;
		background: var(--surface-2);
		color: var(--muted);
	}
	.ico.bad {
		background: var(--danger-soft);
		color: var(--danger);
	}
	h3 a {
		color: inherit;
	}
	.text {
		gap: 4px;
	}
	.tags {
		gap: 6px;
	}
</style>
