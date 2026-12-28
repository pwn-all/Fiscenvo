<script lang="ts">
	import { onMount } from 'svelte';
	import { ApiError, get, post, put } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';

	type Hit = { id: string; kind: string; name: string | null; listed_name: string | null; listed_born: string | null; alias: string | null; alias_low: boolean; status: string; deadline: string | null; reason: string | null; revision: string; cleared: { listed_name: string; reason: string | null }[] };

	let { cid }: { cid: string } = $props();
	let version = $state('');
	let file = $state<File | null>(null);
	let hits = $state<Hit[]>([]);
	// Screening is on, but this server holds no list for the company (after a restore).
	let missing = $state(false);
	// When the list was loaded, if that was before every name and date of birth on it was read.
	let outdated = $state('');
	let reason = $state('');
	let busy = $state(false);

	async function load() {
		const list = await get<{ enabled: boolean; loaded: boolean; complete: boolean; loaded_at: string | null }>(`/api/companies/${cid}/screening/lists`);
		missing = list.enabled && !list.loaded;
		outdated = list.enabled && !list.complete ? (list.loaded_at ?? '') : '';
		hits = await get<Hit[]>(`/api/companies/${cid}/screening/hits`);
	}
	onMount(() => load().catch(toastError));

	function read(f: File): Promise<string> {
		return new Promise((resolve, reject) => {
			const r = new FileReader();
			r.onload = () => resolve(String(r.result));
			r.onerror = () => reject(r.error);
			r.readAsDataURL(f);
		});
	}

	async function upload(e: SubmitEvent) {
		e.preventDefault();
		if (!file) return;
		busy = true;
		try {
			await post(`/api/companies/${cid}/screening/lists`, { version: version.trim(), filename: file.name, file: await read(file) });
			version = '';
			file = null;
			await load();
			toast(t('scr.load'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function decide({ id, revision }: Hit, decision: 'false_positive' | 'confirmed') {
		busy = true;
		try {
			const { status } = await put<{ status: string | null }>(`/api/companies/${cid}/screening/hits/${id}`, { decision, reason: reason.trim(), revision });
			reason = '';
			await load();
			if (status === 'potential') toast(t('scr.next'));
		} catch (err) {
			toastError(err);
			if (err instanceof ApiError && err.error === 'screening_changed') await load().catch(toastError);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card stack">
	<h2>{t('scr.title')}</h2>
	<p class="small muted">{t('scr.sub')}</p>
	{#if missing}<div class="alert warn" role="status">{t('scr.reload')}</div>{/if}
	{#if outdated}<div class="alert warn" role="status">{t('scr.outdated', { date: dateTime(outdated) })}</div>{/if}
	<form class="stack" onsubmit={upload}>
		<Field id="scr-version" label={t('scr.version')} bind:value={version} dir="ltr" />
		<label class="stack tight">
			<span class="small">{t('scr.file')}</span>
			<input type="file" accept=".xml,.xlsx,application/xml" onchange={(e) => (file = (e.target as HTMLInputElement).files?.[0] ?? null)} />
		</label>
		<div class="row end"><button class="btn primary" type="submit" disabled={busy || !file}>{t('scr.load')}</button></div>
	</form>
	<h3>{t('scr.hits')}</h3>
	{#if !hits.length}
		<p class="muted">{t('scr.none')}</p>
	{:else}
		<Field id="scr-reason" label={t('scr.reason')} bind:value={reason} />
		<ul class="list">
			{#each hits as h (h.id)}
				<li class="row between wrap hit">
					<span class="stack tiny">
						<span><strong>{h.name ?? '—'}</strong> · {tc('scr.kind', h.kind)} · {tc('scr.status', h.status)}{#if h.deadline}{' · '}<bdi>{date(h.deadline)}</bdi>{/if}</span>
						{#if h.listed_name}<span class="small muted">{t('scr.listed', { name: h.listed_name })}{#if h.listed_born}{' · '}{t('scr.born', { when: h.listed_born })}{/if}{#if h.alias}{' · '}{t(h.alias_low ? 'scr.alias_low' : 'scr.alias', { name: h.alias })}{/if}</span>{/if}
						{#each h.cleared as c, i (i)}<span class="small muted">{t('scr.cleared', { name: c.listed_name, reason: c.reason ?? '' })}</span>{/each}
					</span>
					<span class="row">
						<button class="btn sm" type="button" disabled={busy} onclick={() => decide(h, 'false_positive')}>{t('scr.clear')}</button>
						<button class="btn sm danger" type="button" disabled={busy} onclick={() => decide(h, 'confirmed')}>{t('scr.confirm')}</button>
					</span>
				</li>
			{/each}
		</ul>
	{/if}
</section>

<style>
	.hit {
		padding-block: 12px;
	}
</style>
