<script lang="ts">
	// Settings → Integrations → Webhooks (owners and admins): endpoints that get thin, signed events.
	// The signing secret is shown once, when the endpoint is created.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';

	type Endpoint = { id: string; url: string; description: string; events: string[]; active: boolean; paused_reason: string | null; failures: number };
	type Delivery = { id: string; type: string; state: string; attempts: number; last_status: number | null; last_error: string | null; duration_ms: number | null; created_at: string };
	type List = { enabled: boolean; events: string[]; endpoints: Endpoint[] };

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/webhooks`);
	let data = $state<List | null>(null);
	let form = $state({ url: '', description: '', events: [] as string[] });
	let errs = $state<Record<string, string>>({});
	let busy = $state('');
	let secret = $state<string | null>(null);
	let open = $state<string | null>(null); // endpoint whose deliveries are shown
	let log = $state<Delivery[]>([]);

	async function load() {
		try {
			data = await get<List>(base);
		} catch (e) {
			toastError(e);
		}
	}
	onMount(load);

	async function create(e: SubmitEvent) {
		e.preventDefault();
		errs = {};
		if (!form.url.trim()) errs.url = 'required';
		if (!form.events.length) errs.events = 'required';
		if (Object.keys(errs).length) return;
		busy = 'create';
		try {
			const r = await post<{ endpoint: Endpoint; secret: string }>(base, form);
			secret = r.secret;
			form = { url: '', description: '', events: [] };
			await load();
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function setActive(ep: Endpoint, active: boolean) {
		busy = ep.id;
		try {
			await put(`${base}/${ep.id}`, { active });
			await load();
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove(ep: Endpoint) {
		if (!(await ask({ title: t('wh.delete_title'), body: t('wh.delete_body'), confirm: t('wh.delete'), danger: true }))) return;
		try {
			await del(`${base}/${ep.id}`);
			toast(t('wh.deleted'));
			if (open === ep.id) open = null;
			await load();
		} catch (err) {
			toastError(err);
		}
	}

	async function test(ep: Endpoint) {
		busy = ep.id;
		try {
			const r = await post<{ ok: boolean; status: number | null; error: string | null }>(`${base}/${ep.id}/test`);
			if (r.ok) toast(t('wh.test_ok', { status: String(r.status ?? '') }));
			else toast(t('wh.test_failed', { error: r.error ?? '' }), 'err');
			if (open === ep.id) await showLog(ep.id);
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function showLog(id: string) {
		try {
			log = await get<Delivery[]>(`${base}/${id}/deliveries`);
			open = id;
		} catch (err) {
			toastError(err);
		}
	}

	async function redeliver(ep: string, d: Delivery) {
		if (busy) return;
		busy = d.id;
		try {
			await post(`${base}/${ep}/deliveries/${d.id}/redeliver`);
			toast(t('wh.redelivered'));
			await showLog(ep);
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function copy(text: string) {
		await navigator.clipboard.writeText(text);
		toast(t('common.copied'));
	}
</script>

<section class="card stack" aria-labelledby="wh-title">
	<h2 id="wh-title">{t('wh.title')}</h2>
	<p class="muted">{t('wh.intro')}</p>
	{#if !data}
		<div class="skeleton" style="height: 120px"></div>
	{:else if !data.enabled}
		<div class="alert" role="status">{t('wh.disabled')}</div>
	{:else}
		{#if !data.endpoints.length}<p class="small muted">{t('wh.none')}</p>{/if}
		<ul class="endpoints stack">
			{#each data.endpoints as ep (ep.id)}
				<li class="endpoint stack tight">
					<div class="row wrap between">
						<div class="stack tiny grow">
							<code class="url" dir="ltr">{ep.url}</code>
							{#if ep.description}<span class="small muted">{ep.description}</span>{/if}
						</div>
						<span class="badge {ep.active ? 'ok' : 'warn'}">{ep.active ? t('wh.active') : ep.paused_reason === 'failing' ? t('wh.paused_failing') : t('wh.paused')}</span>
					</div>
					<div class="small muted" dir="ltr">{ep.events.join(', ')}</div>
					<div class="row wrap">
						<button type="button" class="btn sm" onclick={() => test(ep)} disabled={busy === ep.id || !ep.active}><Icon name="send" size={16} />{t('wh.test')}</button>
						<button type="button" class="btn ghost sm" onclick={() => (open === ep.id ? (open = null) : showLog(ep.id))} aria-expanded={open === ep.id}>{t('wh.deliveries')}</button>
						<button type="button" class="btn ghost sm" onclick={() => setActive(ep, !ep.active)} disabled={busy === ep.id}>{ep.active ? t('wh.pause') : t('wh.resume')}</button>
						<button type="button" class="btn ghost sm danger" onclick={() => remove(ep)}><Icon name="trash" size={16} />{t('wh.delete')}</button>
					</div>
					{#if open === ep.id}
						{#if !log.length}
							<p class="small muted">{t('wh.no_deliveries')}</p>
						{:else}
							<ul class="log">
								{#each log as d (d.id)}
									<li class="row wrap between small">
										<span dir="ltr"><code>{d.type}</code> · {dateTime(d.created_at)}</span>
										<span class="row">
											<span class="badge {d.state === 'delivered' ? 'ok' : d.state === 'failed' ? 'danger' : 'warn'}">{tc('wh.state', d.state)}</span>
											<span class="muted" dir="ltr">{d.last_status ?? d.last_error ?? ''}{d.duration_ms != null ? ` · ${d.duration_ms} ms` : ''}</span>
											{#if d.attempts > 1}<span class="muted">{t('wh.attempts', { count: String(d.attempts) })}</span>{/if}
											{#if d.state !== 'delivering'}<button type="button" class="btn ghost sm" disabled={!!busy} onclick={() => redeliver(ep.id, d)}>{t('wh.redeliver')}</button>{/if}
										</span>
									</li>
								{/each}
							</ul>
						{/if}
					{/if}
				</li>
			{/each}
		</ul>
		<form class="stack" onsubmit={create} novalidate>
			<h3>{t('wh.add')}</h3>
			<Field id="wh-url" label={t('wh.url')} type="url" bind:value={form.url} dir="ltr" placeholder="https://" hint={t('wh.url_hint')} error={errs.url} />
			<Field id="wh-desc" label={t('wh.description')} bind:value={form.description} maxlength={200} optional />
			<fieldset class="stack tight">
				<legend class="label">{t('wh.events')}</legend>
				<div class="events">
					{#each data.events as ev (ev)}
						<label class="check"><input type="checkbox" value={ev} bind:group={form.events} /><code dir="ltr">{ev}</code></label>
					{/each}
				</div>
				{#if errs.events}<p class="error small" role="alert">{tc('v', errs.events)}</p>{/if}
			</fieldset>
			<div class="row end"><button class="btn primary" type="submit" disabled={busy === 'create'}><Icon name="plus" size={18} />{t('wh.create')}</button></div>
		</form>
		<p class="small muted">{t('wh.docs')}</p>
	{/if}
</section>

<Modal open={secret !== null} title={t('wh.secret_title')} onclose={() => (secret = null)}>
	<div class="stack">
		<div class="alert warn">{t('wh.secret_body')}</div>
		<code class="secret" dir="ltr">{secret}</code>
		<div class="row end">
			<button type="button" class="btn" onclick={() => copy(secret ?? '')}><Icon name="copy" size={18} />{t('common.copy')}</button>
			<button type="button" class="btn primary" onclick={() => (secret = null)}>{t('wh.done')}</button>
		</div>
	</div>
</Modal>

<style>
	.endpoints,
	.log {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.endpoint {
		border: 1px solid var(--border);
		border-radius: 14px;
		padding: 12px 14px;
	}
	.url,
	.secret {
		overflow-wrap: anywhere;
	}
	.secret {
		display: block;
		padding: 10px 12px;
		border-radius: 10px;
		background: var(--surface-2, rgba(127, 127, 127, 0.12));
	}
	.events {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
		gap: 6px 14px;
	}
	.log li {
		padding: 6px 0;
		border-top: 1px solid var(--border);
		gap: 8px;
	}
</style>
