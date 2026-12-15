<script lang="ts">
	// Public page of a file link (docs/FILES.md "Links"): a shared file or folder, a document to accept (a simple
	// electronic signature), or a document requested. The key is in the URL fragment, which the browser never
	// sends; the page decrypts what it shows and encrypts what it sends with it.
	import { onDestroy, onMount } from 'svelte';
	import { page } from '$app/state';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import { downloadBlob } from '#lib/api.ts';
	import { accept, ACCEPT, fileOf, link, LinkError, openLink, previewable, sha256Hex, size, uaepassBack, uaepassKey, upload, uploadProblem, type Link, type OpenLink, type SentFile } from '#lib/files.ts';
	import LangSwitch from '#lib/components/LangSwitch.svelte';
	import Icon from '#lib/components/Icon.svelte';

	let l = $state<Link | null>(null);
	let opened = $state<OpenLink | null>(null);
	let problem = $state<LinkError['code'] | 'error' | null>(null);
	let password = $state('');
	let wrong = $state(false);
	let busy = $state(false);

	async function load() {
		if (!l) return;
		busy = true;
		try {
			opened = await openLink(l);
			problem = null;
			if (opened.page.kind === 'signature') showDocument(opened.page.files[0]!);
		} catch (e) {
			const code = e instanceof LinkError ? e.code : 'error';
			wrong = code === 'wrong_password';
			problem = code === 'wrong_password' ? 'password' : code;
		} finally {
			busy = false;
		}
	}

	// Back from UAE PASS (`finish_callback_url` is this page, without the key): the key kept for this tab, the
	// status passed on to the server, and the address made the link again.
	let uaepassStatus = $state<string | null>(null);
	onMount(async () => {
		const q = new URLSearchParams(location.search);
		const back = q.get('status') && q.get('signer_process_id');
		const fragment = location.hash.slice(1) || (back ? (sessionStorage.getItem(uaepassKey(page.params.id!)) ?? '') : '');
		try {
			l = await link(page.params.id!, fragment);
		} catch {
			return void (problem = 'bad');
		}
		if (back) {
			history.replaceState(null, '', `${location.pathname}#${fragment}`);
			try {
				uaepassStatus = await uaepassBack(l, q.get('status')!, q.get('signer_process_id')!);
				if (uaepassStatus === 'accepted') sessionStorage.removeItem(uaepassKey(page.params.id!));
			} catch (e) {
				if (!(e instanceof LinkError && e.code === 'signed')) uaepassStatus = 'error';
			}
		}
		load();
	});

	function toUaepass(url: string) {
		sessionStorage.setItem(uaepassKey(page.params.id!), location.hash.slice(1));
		location.href = url;
	}

	function unlock(e: SubmitEvent) {
		e.preventDefault();
		if (!l || !password) return;
		l.password = password;
		load();
	}

	// Shares and the signature's document.
	let previews = $state<Record<string, string>>({});
	let hash = $state('');
	onDestroy(() => Object.values(previews).forEach((u) => URL.revokeObjectURL(u)));
	async function blobOf(f: SentFile): Promise<Blob> {
		return fileOf(l!, f);
	}
	async function showDocument(f: SentFile) {
		try {
			const blob = await blobOf(f);
			hash = await sha256Hex(blob);
			previews[f.item] = URL.createObjectURL(blob);
		} catch {
			problem = 'error';
		}
	}
	async function preview(f: SentFile) {
		if (previews[f.item]) return void (previews = Object.fromEntries(Object.entries(previews).filter(([k]) => k !== f.item)));
		previews[f.item] = URL.createObjectURL(await blobOf(f));
	}
	async function download(f: SentFile) {
		try {
			downloadBlob(await blobOf(f), f.name);
		} catch {
			problem = 'error';
		}
	}

	// Signature.
	let typed = $state('');
	let agreed = $state(false);
	let acceptedAt = $state<string | null>(null);
	async function sign(e: SubmitEvent) {
		e.preventDefault();
		if (!l || !typed.trim() || !agreed || !hash) return;
		busy = true;
		try {
			acceptedAt = await accept(l, typed.trim(), hash);
		} catch (err) {
			if (err instanceof LinkError && err.code === 'signed') opened = opened && { ...opened, status: 'accepted' };
			else problem = err instanceof LinkError ? err.code : 'error';
		} finally {
			busy = false;
		}
	}

	// Request.
	type Sent = { name: string; state: 'sending' | 'done' | 'error'; error?: string };
	let sent = $state<Sent[]>([]);
	let dragging = $state(false);
	async function send(list: File[]) {
		if (!l || !opened) return;
		for (const f of list) {
			const row: Sent = { name: f.name, state: 'sending' };
			sent.push(row);
			const item = sent[sent.length - 1]!;
			const bad = uploadProblem(f.name, f.size);
			if (bad) {
				item.state = 'error';
				item.error = tc('v', bad);
				continue;
			}
			try {
				opened.uploads = await upload(l, f);
				item.state = 'done';
			} catch (e) {
				item.state = 'error';
				item.error = e instanceof LinkError && e.code === 'full' ? t('fl.pub.full') : t('err.unknown');
			}
		}
	}
	function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const list = [...(input.files ?? [])];
		input.value = '';
		send(list);
	}

	const company = $derived(opened?.page.company ?? '');
</script>

<svelte:head>
	<title>{company || t('app.name')}</title>
	<meta name="robots" content="noindex, nofollow" />
	<meta name="referrer" content="no-referrer" />
</svelte:head>

<div class="shell">
	<header class="bar">
		<span class="row strong"><Icon name="folder" size={20} />{company ? t('fl.pub.from', { company }) : t('app.name')}</span>
		<LangSwitch compact />
	</header>

	<main class="center">
		{#if problem === 'password'}
			<form class="card stack narrow" onsubmit={unlock}>
				<span class="row"><Icon name="lock" size={22} /><h1 class="h2">{t('fl.pub.password_title')}</h1></span>
				<label class="stack tight" for="link-password">{t('fl.pub.password')}</label>
				<input id="link-password" type="password" bind:value={password} autocomplete="off" aria-invalid={wrong} aria-describedby={wrong ? 'pw-err' : undefined} />
				{#if wrong}<p id="pw-err" class="err small" role="alert">{t('fl.pub.wrong_password')}</p>{/if}
				<button class="btn primary" disabled={busy || !password}>{t('fl.pub.open')}</button>
			</form>
		{:else if problem}
			<div class="card stack tight narrow msg">
				<Icon name="alert" size={24} />
				<p>{problem === 'gone' ? t('fl.pub.gone') : problem === 'bad' ? t('fl.pub.bad') : problem === 'busy' ? t('fl.pub.busy') : t('err.unknown')}</p>
			</div>
		{:else if !opened}
			<p class="muted" aria-live="polite">{t('fl.pub.loading')}</p>
		{:else if opened.page.kind === 'share'}
			{@const p = opened.page}
			<section class="card stack wide">
				<h1 class="h2">{t('fl.pub.shared', { company: p.company, name: p.name })}</h1>
				{#if opened.expires_at}<p class="small muted">{t('fl.expires', { date: date(opened.expires_at) })}</p>{/if}
				<ul class="list">
					{#each p.files as f (f.item)}
						<li class="stack tight">
							<div class="row between">
								<span class="row grow"><Icon name="file" size={20} /><span class="strong name">{f.name}</span><span class="small muted">{size(f.size)}</span></span>
								<span class="row">
									{#if previewable(f.mime)}<button class="btn sm ghost" aria-expanded={!!previews[f.item]} onclick={() => preview(f)}>{t('fl.pub.preview')}</button>{/if}
									<button class="btn sm" onclick={() => download(f)}><Icon name="download" size={16} />{t('fl.download')}</button>
								</span>
							</div>
							{#if previews[f.item]}
								{#if f.mime.startsWith('image/')}<img class="doc" src={previews[f.item]} alt={f.name} />{:else}<iframe class="doc" src={previews[f.item]} title={f.name}></iframe>{/if}
							{/if}
						</li>
					{/each}
				</ul>
				<p class="small muted secure"><Icon name="lock" size={14} />{t('fl.pub.secure')}</p>
			</section>
		{:else if opened.page.kind === 'signature'}
			{@const p = opened.page}
			{@const f = p.files[0]!}
			<section class="card stack wide">
				<h1 class="h2">{t('fl.pub.sign_title', { company: p.company, name: p.name })}</h1>
				<p class="small muted">{t('fl.pub.sign_for', { name: p.signer })}</p>
				{#if p.message}<p class="message" dir="auto">{p.message}</p>{/if}
				{#if previews[f.item]}
					{#if f.mime.startsWith('image/')}<img class="doc" src={previews[f.item]} alt={f.name} />{:else}<iframe class="doc" src={previews[f.item]} title={f.name}></iframe>{/if}
				{:else}
					<div class="skeleton" style="height: 360px"></div>
				{/if}
				<div class="row"><button class="btn sm" onclick={() => download(f)}><Icon name="download" size={16} />{t('fl.download')}</button></div>
				{#if acceptedAt}
					<div class="alert ok" role="status">{t('fl.pub.accepted', { date: dateTime(acceptedAt), company: p.company })}</div>
				{:else if opened.status !== 'open'}
					<div class="alert ok" role="status">{p.uaepass_url ? t('fl.pub.uaepass_done', { company: p.company }) : t('fl.pub.already', { date: dateTime(opened.done_at) })}</div>
				{:else if p.uaepass_url}
					{#if uaepassStatus && uaepassStatus !== 'accepted'}<div class="alert warn" role="alert">{t('fl.pub.uaepass_not_done')}</div>{/if}
					<p class="small muted">{t('fl.pub.uaepass_note')}</p>
					<div class="row end"><button class="btn primary" onclick={() => toUaepass(p.uaepass_url!)}><Icon name="pen" size={18} />{t('fl.pub.uaepass_sign')}</button></div>
				{:else}
					<form class="stack" onsubmit={sign}>
						<label class="stack tight" for="typed">{t('fl.pub.typed')}</label>
						<input id="typed" bind:value={typed} autocomplete="name" maxlength="200" />
						<label class="row check"><input type="checkbox" bind:checked={agreed} />{t('fl.pub.agree')}</label>
						<p class="small muted">{t('fl.pub.sign_note')}</p>
						<div class="row end"><button class="btn primary" disabled={busy || !typed.trim() || !agreed || !hash}><Icon name="pen" size={18} />{t('fl.pub.accept')}</button></div>
					</form>
				{/if}
			</section>
		{:else}
			{@const p = opened.page}
			<section class="card stack wide">
				<h1 class="h2">{t('fl.pub.request_title', { company: p.company, title: p.title })}</h1>
				{#if p.due_date}<p class="strong">{t('fl.pub.due', { date: date(p.due_date) })}</p>{/if}
				{#if p.message}<p class="message" dir="auto">{p.message}</p>{/if}
				{#if opened.uploads < p.max_files}
					<div
						class="drop"
						class:dragging
						role="region"
						aria-label={t('fl.drop')}
						ondragover={(e) => {
							e.preventDefault();
							dragging = true;
						}}
						ondragleave={() => (dragging = false)}
						ondrop={(e) => {
							e.preventDefault();
							dragging = false;
							send([...(e.dataTransfer?.files ?? [])]);
						}}
					>
						<Icon name="upload" size={28} />
						<p>{t('fl.drop')}</p>
						<label class="btn primary"><Icon name="upload" size={18} />{t('fl.choose')}<input class="sr-only" type="file" multiple accept={ACCEPT} onchange={pick} /></label>
						<p class="small muted">{t('fl.pub.upload_hint')}</p>
					</div>
				{:else}
					<div class="alert" role="status">{t('fl.pub.full')}</div>
				{/if}
				{#if sent.length}
					<ul class="list" aria-live="polite">
						{#each sent as s, i (i)}
							<li class="row between small">
								<span class="name">{s.name}</span>
								<span class={s.state === 'error' ? 'err' : 'muted'}>{s.state === 'done' ? t('fl.job.done') : s.state === 'error' ? s.error : t('fl.job.uploading')}</span>
							</li>
						{/each}
					</ul>
				{/if}
				<p class="small muted">{t('fl.pub.received', { n: opened.uploads, max: p.max_files })}</p>
				<p class="small muted secure"><Icon name="lock" size={14} />{t('fl.pub.secure')}</p>
			</section>
		{/if}
	</main>
</div>

<style>
	.shell {
		min-height: 100dvh;
		display: flex;
		flex-direction: column;
	}
	.bar {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--s2);
		padding: var(--s2) var(--s3);
	}
	.center {
		flex: 1;
		display: grid;
		place-items: start center;
		padding: var(--s2) var(--s2) var(--s4);
	}
	.narrow {
		width: min(440px, 100%);
		margin-block-start: 10vh;
	}
	.wide {
		width: min(880px, 100%);
	}
	.msg {
		align-items: center;
		text-align: center;
	}
	.h2 {
		font-size: 1.35rem;
		margin: 0;
	}
	.message {
		padding: 12px 14px;
		border-inline-start: 3px solid var(--accent);
		background: var(--surface-2);
		border-radius: var(--radius-sm);
		white-space: pre-wrap;
	}
	.doc {
		width: 100%;
		min-height: 420px;
		max-height: 75vh;
		object-fit: contain;
		border: 1px solid var(--border);
		border-radius: var(--radius);
		background: white;
	}
	.list {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.list li {
		padding: 10px 0;
		border-block-end: 1px solid var(--border);
	}
	.name {
		overflow-wrap: anywhere;
	}
	input:not([type='checkbox']) {
		min-height: 44px;
		padding: 0 14px;
		border-radius: var(--radius-sm);
		border: 1px solid var(--border);
		background: var(--surface);
		color: var(--text);
		font: inherit;
	}
	.check {
		gap: 8px;
	}
	.drop {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--s1);
		padding: var(--s4) var(--s2);
		text-align: center;
		border: 2px dashed var(--border);
		border-radius: var(--radius-lg);
		color: var(--muted);
	}
	.drop.dragging {
		border-color: var(--accent);
		background: var(--accent-soft);
	}
	label.btn {
		cursor: pointer;
	}
	.secure {
		display: flex;
		align-items: center;
		gap: 6px;
	}
	.err {
		color: var(--danger);
	}
</style>
