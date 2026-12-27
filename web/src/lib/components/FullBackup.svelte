<script lang="ts">
	// Full backup and restore (docs/BACKUP.md): encrypted zip parts made and restored by background jobs
	// that this page polls.
	import { onDestroy, onMount } from 'svelte';
	import { del, downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, fieldErrors, isOwner, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import PasswordMeter from './PasswordMeter.svelte';

	let { cid }: { cid: string } = $props();

	type Part = { n: number; size: number; name: string; downloaded: boolean };
	type Summary = {
		company: string;
		exported_at: string;
		parts: number;
		files: number;
		modules: Record<string, number>;
		excluded: Record<string, string[]>;
		plugins_skipped: number;
	};
	type Job = { id: string; kind: 'export' | 'restore'; status: string; expires_at: string; info: Record<string, any> };

	const base = $derived(`/api/companies/${cid}/backup`);
	const CHUNK = 4 * 1024 * 1024;
	const running = (j: Job | null) => !!j && ['running', 'checking', 'restoring'].includes(j.status);
	const size = (n: number) => (n >= 1e9 ? `${(n / 1e9).toFixed(1)} GB` : n >= 1e6 ? `${(n / 1e6).toFixed(1)} MB` : `${Math.ceil(n / 1e3)} KB`);
	// A code without its own text shows the server's message.
	const failure = (j: Job) => {
		const code = j.info.error ?? 'internal';
		const text = tc('bk.err', code, { detail: j.info.detail ?? '' });
		return text === code ? j.info.detail || t('bk.err.internal') : text;
	};

	let empty = $state(false);
	let exportJob = $state<Job | null>(null);
	let restoreJob = $state<Job | null>(null);
	let disposed = false;

	// Reset all settings forms, cached settings, the company profile and logo.
	function reloadSettings() {
		if (!disposed && app.company?.id === cid) window.location.replace(`/c/${cid}/settings?tab=data`);
	}

	onMount(async () => {
		try {
			const o = await get<{ empty: boolean; jobs: Job[] }>(base);
			empty = o.empty;
			exportJob = o.jobs.find((j) => j.kind === 'export') ?? null;
			restoreJob = o.jobs.find((j) => j.kind === 'restore' && j.status !== 'uploading') ?? null;
			// A restore may have finished while another settings tab was open.
			if (restoreJob?.status === 'restored') {
				const current = await get<{ profile_version: string }>(`/api/companies/${cid}`);
				if (app.company?.profile_version !== current.profile_version) return reloadSettings();
			}
			poll();
		} catch (e) {
			toastError(e);
		}
	});

	let timer: ReturnType<typeof setTimeout> | undefined;
	function poll() {
		clearTimeout(timer);
		if (!disposed && (running(exportJob) || running(restoreJob))) timer = setTimeout(refresh, 1500);
	}
	async function refresh() {
		try {
			if (running(exportJob)) exportJob = await get<Job>(`${base}/jobs/${exportJob!.id}`);
			if (running(restoreJob)) {
				restoreJob = await get<Job>(`${base}/jobs/${restoreJob!.id}`);
				if (restoreJob.status === 'restored') return reloadSettings();
			}
		} catch (e) {
			toastError(e);
		}
		poll();
	}
	onDestroy(() => {
		disposed = true;
		clearTimeout(timer);
	});

	// Export ---------------------------------------------------------------------------------------
	let partSize = $state('250');
	const sizeOpts = $derived([100, 250, 500, 1000].map((n) => ({ value: String(n), label: n >= 1000 ? t('bk.gb', { n: n / 1000 }) : t('bk.mb', { n }) })));

	/** 24 random characters in groups of six, without look-alike letters (about 118 bits). */
	function generate(): string {
		const abc = 'abcdefghjkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789';
		const r = crypto.getRandomValues(new Uint32Array(24));
		return Array.from(r, (x, i) => (i && i % 6 === 0 ? '-' : '') + abc[x % abc.length]).join('');
	}
	let zipPassword = $state(generate());
	let reveal = $state(false);
	let shown = $state<string | null>(null);
	let pwError = $state<string | null>(null);

	async function startExport() {
		pwError = zipPassword.length < 12 ? 'too_short' : null;
		if (pwError) return;
		const password = await ask({ title: t('bk.confirm_title'), body: t('bk.confirm_body'), confirm: t('bk.start'), password: true });
		if (!password) return;
		try {
			exportJob = await post<Job>(`${base}/export`, { password, zip_password: zipPassword, part_size_mb: Number(partSize) });
			shown = zipPassword;
			zipPassword = generate();
			reveal = false;
			poll();
		} catch (e) {
			pwError = fieldErrors(e).zip_password ?? null;
			if (!pwError) toastError(e);
		}
	}

	async function copyShown() {
		await navigator.clipboard.writeText(shown ?? '');
		toast(t('common.copied'));
	}

	/** Parts being downloaded: a second click would fetch the same part again. */
	let downloading = $state<number[]>([]);
	// shortcut: a part is fetched whole into a Blob (requests are signed, so no plain link); browsers keep big
	// Blobs on disk, but a 1 GB part needs that much free space. Stream to a file (File System Access API) if
	// that becomes a problem.
	async function downloadPart(p: Part) {
		const job = exportJob!;
		downloading = [...downloading, p.n];
		try {
			const part = await getBlob(`${base}/jobs/${job.id}/parts/${p.n}`);
			downloadBlob(part, p.name);
			// Only now, with all of it here, does the server delete its copy.
			await post(`${base}/jobs/${job.id}/parts/${p.n}/received`, { size: part.size });
		} catch (e) {
			toastError(e);
		} finally {
			downloading = downloading.filter((n) => n !== p.n);
		}
		exportJob = await get<Job>(`${base}/jobs/${job.id}`).catch(() => null);
	}

	async function newExport() {
		if (exportJob) await del(`${base}/jobs/${exportJob.id}`).catch(() => {});
		exportJob = null;
		shown = null;
	}

	// Restore --------------------------------------------------------------------------------------
	let files = $state<File[]>([]);
	/** Files already uploaded to this restore, by name, size and date, and the number the server knows them by. */
	let sent = new Map<string, number>();
	const keyOf = (f: File) => `${f.name}:${f.size}:${f.lastModified}`;
	let restorePassword = $state('');
	let uploadPct = $state<number | null>(null);
	let busy = $state(false);
	const total = $derived(files.reduce((a, f) => a + f.size, 0));
	const summary = $derived((restoreJob?.info.summary ?? null) as Summary | null);

	function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		files = [...(input.files ?? [])];
		input.value = '';
	}

	const base64 = (blob: Blob) =>
		new Promise<string>((resolve, reject) => {
			const r = new FileReader();
			r.onload = () => resolve(String(r.result).split(',')[1] ?? '');
			r.onerror = () => reject(r.error);
			r.readAsDataURL(blob);
		});

	async function check() {
		busy = true;
		try {
			// A new upload unless every file sent to this one is still chosen: a file left out (or one sent before
			// the page was reloaded) would stay in it and spoil the check.
			const picked = new Set(files.map(keyOf));
			if (!restoreJob || ['restored', 'checking', 'restoring'].includes(restoreJob.status) || !sent.size || [...sent.keys()].some((k) => !picked.has(k))) {
				if (restoreJob && !running(restoreJob) && restoreJob.status !== 'restored') await del(`${base}/jobs/${restoreJob.id}`).catch(() => {});
				restoreJob = await post<Job>(`${base}/restore`);
				sent = new Map();
			}
			const id = restoreJob.id;
			const todo = files.filter((f) => !sent.has(keyOf(f)));
			const bytes = Math.max(1, todo.reduce((a, f) => a + f.size, 0));
			let done = 0;
			let slot = Math.max(0, ...sent.values());
			uploadPct = 0;
			for (const f of todo) {
				slot += 1;
				for (let seq = 0, at = 0; at < f.size; seq++, at += CHUNK) {
					await post(`${base}/jobs/${id}/chunks`, { file: slot, seq, data: await base64(f.slice(at, at + CHUNK)) });
					done += Math.min(CHUNK, f.size - at);
					uploadPct = Math.round((done * 100) / bytes);
				}
				sent.set(keyOf(f), slot);
			}
			uploadPct = null;
			restoreJob = await post<Job>(`${base}/jobs/${id}/run`, { password: restorePassword, dry_run: true });
			poll();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
			uploadPct = null;
		}
	}

	async function restore() {
		if (!restoreJob || !(await ask({ title: t('bk.restore_confirm_title'), body: t('bk.restore_confirm_body'), confirm: t('bk.restore') }))) return;
		try {
			restoreJob = await post<Job>(`${base}/jobs/${restoreJob.id}/run`, { password: restorePassword, dry_run: false });
			poll();
		} catch (e) {
			toastError(e);
		}
	}

	async function startOver() {
		if (restoreJob) await del(`${base}/jobs/${restoreJob.id}`).catch(() => {});
		restoreJob = null;
		files = [];
		sent = new Map();
		restorePassword = '';
	}
</script>

<section class="card stack" aria-labelledby="bk-export">
	<h2 id="bk-export">{t('bk.export_title')}</h2>
	<p class="small muted">{t('bk.export_sub')}</p>
	<p class="small muted">{t('bk.left_out')}</p>

	{#if shown}
		<div class="alert warn stack tight" role="status">
			<p class="strong">{t('bk.save_password')}</p>
			<div class="row">
				<code class="secret" dir="ltr">{shown}</code>
				<button type="button" class="btn sm" onclick={copyShown}><Icon name="copy" size={16} />{t('common.copy')}</button>
				<button type="button" class="btn sm ghost" onclick={() => (shown = null)}>{t('bk.saved')}</button>
			</div>
		</div>
	{/if}

	{#if exportJob && running(exportJob)}
		<p role="status" aria-live="polite">{t('bk.running', { done: exportJob.info.tables_done ?? 0, total: exportJob.info.tables ?? '…', rows: exportJob.info.rows ?? 0 })}</p>
		<div class="bar" aria-hidden="true"><span style="inline-size: {((exportJob.info.tables_done ?? 0) * 100) / (exportJob.info.tables || 1)}%"></span></div>
	{:else if exportJob?.status === 'ready'}
		{@const parts = (exportJob.info.parts ?? []) as Part[]}
		<p role="status">{t('bk.ready', { n: parts.length })}</p>
		<ul class="parts">
			{#each parts as p (p.n)}
				<li class="row">
					<Icon name="lock" size={18} />
					<span class="grow"><span class="strong">{t('bk.part', { n: p.n, total: parts.length })}</span> <span class="small muted" dir="ltr">{p.name} · {size(p.size)}</span></span>
					{#if p.downloaded}
						<span class="badge ok" title={t('bk.part_gone')}>{t('bk.downloaded')}</span>
					{:else}
						<button type="button" class="btn sm primary" onclick={() => downloadPart(p)} disabled={downloading.includes(p.n)}><Icon name="download" size={16} />{t('common.download')}</button>
					{/if}
				</li>
			{/each}
		</ul>
		<div class="row between">
			<span class="small muted">{t('bk.expires', { time: dateTime(exportJob.expires_at) })}</span>
			<button type="button" class="btn" onclick={newExport}>{t('bk.again')}</button>
		</div>
	{:else}
		{#if exportJob?.status === 'failed'}<p class="err" role="alert"><bdi>{failure(exportJob)}</bdi></p>{/if}
		<div class="grid c2">
			<Picker id="bk-size" label={t('bk.part_size')} bind:value={partSize} options={sizeOpts} hint={t('bk.part_hint')} />
			<div class="stack tight">
				<Field id="bk-password" label={t('bk.password')} type={reveal ? 'text' : 'password'} bind:value={zipPassword} autocomplete="new-password" dir="ltr" error={pwError} hint={t('bk.password_hint')} />
				<PasswordMeter password={zipPassword} />
				<div class="row">
					<button type="button" class="btn sm ghost" onclick={() => (reveal = !reveal)}>{reveal ? t('bk.hide') : t('bk.show')}</button>
					<button type="button" class="btn sm ghost" onclick={() => ((zipPassword = generate()), (reveal = true))}><Icon name="refresh" size={16} />{t('bk.generate')}</button>
				</div>
			</div>
		</div>
		<div class="row end"><button type="button" class="btn primary" onclick={startExport}><Icon name="database" size={18} />{t('bk.start')}</button></div>
	{/if}
</section>

<section class="card stack" aria-labelledby="bk-restore">
	<h2 id="bk-restore">{t('bk.restore_title')}</h2>
	<p class="small muted">{t('bk.restore_sub')}</p>
	{#if !isOwner()}
		<p class="alert">{t('bk.owner_only')}</p>
	{:else if restoreJob?.status === 'restored'}
		<p class="alert ok" role="status">{t('bk.restored', { n: restoreJob.info.restored ?? 0, files: restoreJob.info.files ?? 0 })}</p>
		<div class="row end"><a class="btn primary" href="/c/{cid}" data-sveltekit-reload>{t('bk.open')}</a></div>
	{:else if !empty && !running(restoreJob)}
		<p class="alert warn">{t('bk.not_empty')}</p>
	{:else if restoreJob && running(restoreJob)}
		<p role="status" aria-live="polite">{restoreJob.status === 'checking' ? t('bk.checking') : t('bk.restoring', { pct: restoreJob.info.progress ?? 0 })}</p>
		<div class="bar" aria-hidden="true"><span style="inline-size: {restoreJob.status === 'checking' ? 30 : (restoreJob.info.progress ?? 0)}%"></span></div>
	{:else if restoreJob?.status === 'checked' && summary}
		<div class="stack tight">
			<h3 class="section-title">{t('bk.summary_title', { company: summary.company })}</h3>
			<p class="small muted">{t('bk.summary_meta', { date: date(summary.exported_at), parts: summary.parts, files: summary.files })}</p>
		</div>
		<div class="table-wrap">
			<table class="table">
				<thead><tr><th>{t('bk.module')}</th><th class="num">{t('bk.records')}</th></tr></thead>
				<tbody>
					{#each Object.entries(summary.modules).filter(([, n]) => n > 0) as [m, n] (m)}
						<tr><td>{tc('bk.mod', m)}</td><td class="num">{n}</td></tr>
					{/each}
				</tbody>
			</table>
		</div>
		<div class="stack tight">
			<p class="strong small">{t('bk.skipped_title')}</p>
			<ul class="small muted skipped">
				{#each Object.keys(summary.excluded) as g (g)}<li>{tc('bk.group', g)}</li>{/each}
			</ul>
			{#if summary.plugins_skipped}<p class="small">{t('bk.plugins_skipped', { n: summary.plugins_skipped })}</p>{/if}
		</div>
		<!-- Asked here too: after a reload the page no longer holds it. -->
		<Field id="bk-restore-password" label={t('bk.restore_password')} type="password" bind:value={restorePassword} autocomplete="off" dir="ltr" />
		<div class="row end">
			<button type="button" class="btn" onclick={startOver}>{t('bk.start_over')}</button>
			<button type="button" class="btn primary" onclick={restore} disabled={!restorePassword}><Icon name="upload" size={18} />{t('bk.restore')}</button>
		</div>
	{:else}
		{#if restoreJob?.status === 'failed'}<p class="err" role="alert">{failure(restoreJob)}</p>{/if}
		<div class="row">
			<label class="btn">
				<Icon name="upload" size={18} />{t('bk.pick')}
				<input class="sr-only" type="file" accept=".zip,application/zip" multiple onchange={pick} />
			</label>
			{#if files.length}<span class="small">{t('bk.picked', { n: files.length, size: size(total) })}</span>{:else}<span class="small muted">{t('bk.any_order')}</span>{/if}
		</div>
		<Field id="bk-restore-password" label={t('bk.restore_password')} type="password" bind:value={restorePassword} autocomplete="off" dir="ltr" />
		{#if uploadPct !== null}
			<p role="status" aria-live="polite">{t('bk.uploading', { pct: uploadPct })}</p>
			<div class="bar" aria-hidden="true"><span style="inline-size: {uploadPct}%"></span></div>
		{/if}
		<div class="row end">
			{#if restoreJob}<button type="button" class="btn" onclick={startOver} disabled={busy}>{t('bk.start_over')}</button>{/if}
			<button type="button" class="btn primary" onclick={check} disabled={busy || !files.length || !restorePassword}>{t('bk.check')}</button>
		</div>
	{/if}
</section>

<style>
	label.btn {
		cursor: pointer;
	}
	.secret {
		font-size: 1rem;
		padding: 6px 10px;
		border-radius: 6px;
		background: var(--surface-2);
		border: 1px solid var(--border);
		word-break: break-all;
		user-select: all;
	}
	.bar {
		block-size: 6px;
		border-radius: 3px;
		background: var(--border);
		overflow: hidden;
	}
	.bar span {
		display: block;
		block-size: 100%;
		background: var(--accent);
		transition: inline-size 0.3s;
	}
	.parts {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 8px;
	}
	.parts li {
		flex-wrap: wrap;
		padding-block: 6px;
		border-block-end: 1px solid var(--border);
	}
	.grow {
		flex: 1;
		min-inline-size: 12rem;
		overflow-wrap: anywhere;
	}
	.skipped {
		margin: 0;
		padding-inline-start: 18px;
	}
</style>
