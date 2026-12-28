<script lang="ts">
	import { untrack } from 'svelte';
	import { previewRequests } from '#lib/files.ts';
	import { page } from '$app/state';
	import { ApiError, del, get, getBlob, post, put } from '#lib/api.ts';
	import { readReceipt, ReceiptError } from '#lib/receipts/reader.ts';
	import { statedPages } from '#lib/receipts/parse.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import type { AiSettings, DocumentItem, DocumentStatus, Expense, ExpenseInput } from '#lib/types.ts';
	import ExpenseForm from '#lib/components/ExpenseForm.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const MAX_BYTES = 5 * 1024 * 1024;
	const MAX_SIDE = 2000;

	const cid = $derived(page.params.cid!);
	let items = $state<DocumentItem[] | null>(null);
	let error = $state('');
	let aiEnabled = $state(false);
	let filter = $state<'all' | DocumentStatus>('all');
	let thumbs = $state<Record<string, string>>({});
	type Job = { name: string; state: 'waiting' | 'uploading' | 'parsing' | 'done' | 'error'; error?: string };
	let jobs = $state<Job[]>([]);
	let dragging = $state(false);

	const startPreview = previewRequests();
	let inbox = 0;
	$effect(() => {
		const id = cid;
		const current = ++inbox;
		untrack(() => {
			items = null;
			load(id, current);
			get<AiSettings>(`/api/companies/${id}/ai`).then((s) => (aiEnabled = s.ai_enabled && s.provider !== 'none'), () => {});
		});
		return () => {
			inbox++;
			open = false;
			reviewing = null;
			clearPreview();
			Object.values(thumbs).forEach((url) => URL.revokeObjectURL(url));
			thumbs = {};
		};
	});

	async function load(id: string, current: number) {
		error = '';
		try {
			const list = await get<DocumentItem[]>(`/api/companies/${id}/documents`);
			if (inbox !== current) return;
			items = list;
			loadThumbs(list);
			// Sent here from Files ("create an expense"): open it for review.
			const want = items.find((d) => d.id === page.url.searchParams.get('review'));
			if (want) review(want);
		} catch (e) {
			if (inbox === current) error = errorText(e);
		}
	}

	// shortcut: thumbnails are fetched one by one for the first 60 images; paginate if inboxes grow large.
	async function loadThumbs(list: DocumentItem[]) {
		const current = inbox;
		for (const d of list.filter((d) => d.mime.startsWith('image/') && !thumbs[d.id]).slice(0, 60)) {
			try {
				const blob = await getBlob(`/api/companies/${cid}/documents/${d.id}/file`);
				if (inbox !== current) return;
				thumbs[d.id] ??= URL.createObjectURL(blob);
			} catch {
				/* thumbnail is optional */
			}
		}
	}
	const readDataUrl = (blob: Blob) =>
		new Promise<string>((resolve, reject) => {
			const r = new FileReader();
			r.onload = () => resolve(String(r.result));
			r.onerror = () => reject(r.error);
			r.readAsDataURL(blob);
		});

	/** Photos are redrawn as JPEG (max 2000 px): smaller uploads, and EXIF/GPS metadata is dropped. */
	async function prepare(file: File): Promise<{ filename: string; file: string }> {
		if (file.type === 'application/pdf') {
			if (file.size > MAX_BYTES) throw new Error(t('v.file_too_large'));
			return { filename: file.name, file: await readDataUrl(file) };
		}
		if (!file.type.startsWith('image/')) throw new Error(t('v.invalid_file'));
		let bmp: ImageBitmap;
		try {
			bmp = await createImageBitmap(file);
		} catch {
			throw new Error(t('doc.unreadable_image'));
		}
		const scale = Math.min(1, MAX_SIDE / Math.max(bmp.width, bmp.height));
		const canvas = document.createElement('canvas');
		canvas.width = Math.round(bmp.width * scale);
		canvas.height = Math.round(bmp.height * scale);
		canvas.getContext('2d')!.drawImage(bmp, 0, 0, canvas.width, canvas.height);
		bmp.close();
		const dataUrl = canvas.toDataURL('image/jpeg', 0.85);
		if (dataUrl.length * 0.75 > MAX_BYTES) throw new Error(t('v.file_too_large'));
		return { filename: file.name.replace(/\.[^.]+$/, '') + '.jpg', file: dataUrl };
	}

	function dataUrlToBlob(dataUrl: string): Blob {
		const [head, b64] = dataUrl.split(',');
		const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
		return new Blob([bytes], { type: head.slice(5, head.indexOf(';')) });
	}

	/** Reads an image on this device and stores the validated result on the document; `pages` were photographed. */
	async function readLocal(doc: DocumentItem, blob: Blob, pages = 1): Promise<DocumentItem> {
		const res = await readReceipt(blob);
		// "Page 1 of 3" on a document of fewer pages: possibly incomplete (FTA Decision 4/2026 Art. 2).
		const stated = statedPages(res.text);
		const issues = stated && stated > pages ? [...res.issues, 'pages_missing' as const] : res.issues;
		const notes = issues.map((i) => t(`rcpt.issue.${i}`)).join(' ');
		return put<DocumentItem>(`/api/companies/${cid}/documents/${doc.id}/parsed`, { raw: { ...res.raw, notes }, engine: res.engine });
	}

	async function upload(files: File[]) {
		if (!files.length || !canWrite()) return;
		const start = jobs.length;
		jobs.push(...files.map((f) => ({ name: f.name, state: 'waiting' as const })));
		for (const [i, f] of files.entries()) {
			const job = jobs[start + i];
			try {
				job.state = 'uploading';
				const prepared = await prepare(f);
				let doc = await post<DocumentItem>(`/api/companies/${cid}/documents`, prepared);
				items = [doc, ...(items ?? [])];
				loadThumbs([doc]);
				if (aiEnabled) {
					job.state = 'parsing';
					doc = await post<DocumentItem>(`/api/companies/${cid}/documents/${doc.id}/parse`);
					replace(doc);
				} else if (doc.mime.startsWith('image/')) {
					// No cloud AI: read the photo on this device. A failed read leaves the document for manual entry.
					job.state = 'parsing';
					try {
						replace(await readLocal(doc, dataUrlToBlob(prepared.file)));
					} catch {
						/* reviewed manually */
					}
				}
				job.state = 'done';
			} catch (e) {
				job.state = 'error';
				job.error = e instanceof ApiError ? errorText(e) : (e as Error).message;
			}
		}
	}

	// Photographed page by page --------------------------------------------------------------------
	// `id`: the same photo can be taken twice, so it cannot key the list.
	type Page = { id: number; name: string; dataUrl: string };
	let pageSeq = 0;
	let scanOpen = $state(false);
	let scanPages = $state<Page[]>([]);
	let scanBusy = $state(false);
	let scanError = $state('');

	async function addPages(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const files = [...(input.files ?? [])];
		input.value = '';
		scanError = '';
		for (const f of files) {
			try {
				if (f.type === 'application/pdf') throw new Error(t('v.invalid_file'));
				const p = await prepare(f);
				scanPages.push({ id: ++pageSeq, name: p.filename, dataUrl: p.file });
			} catch (err) {
				scanError = (err as Error).message;
			}
		}
	}

	function movePage(i: number, by: number) {
		const j = i + by;
		if (j < 0 || j >= scanPages.length) return;
		[scanPages[i], scanPages[j]] = [scanPages[j], scanPages[i]];
	}

	/** One PDF of every page, in this order (the server assembles it); read like any upload. */
	async function saveScan() {
		if (!scanPages.length) return;
		scanBusy = true;
		scanError = '';
		try {
			let doc = await post<DocumentItem>(`/api/companies/${cid}/documents`, { filename: scanPages[0].name, pages: scanPages.map((p) => p.dataUrl) });
			items = [doc, ...(items ?? [])];
			const first = scanPages[0].dataUrl;
			const count = scanPages.length;
			scanPages = [];
			scanOpen = false;
			if (aiEnabled) {
				doc = await post<DocumentItem>(`/api/companies/${cid}/documents/${doc.id}/parse`);
				replace(doc);
			} else {
				replace(await readLocal(doc, dataUrlToBlob(first), count).catch(() => doc));
			}
		} catch (err) {
			scanError = err instanceof ApiError ? errorText(err) : (err as Error).message;
		} finally {
			scanBusy = false;
		}
	}

	function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const files = [...(input.files ?? [])];
		input.value = '';
		upload(files);
	}

	function replace(doc: DocumentItem) {
		const list = items ?? [];
		const i = list.findIndex((x) => x.id === doc.id);
		items = i >= 0 ? list.with(i, doc) : [doc, ...list];
		if (reviewing?.id === doc.id) reviewing = doc;
	}

	// Review --------------------------------------------------------------------------------------
	let reviewing = $state<DocumentItem | null>(null);
	let open = $state(false);
	let previewUrl = $state<string | null>(null);
	let parsing = $state(false);

	function clearPreview() {
		// Thumbnails belong to the list. Only release URLs created for the preview itself.
		if (previewUrl && !Object.values(thumbs).includes(previewUrl)) URL.revokeObjectURL(previewUrl);
		previewUrl = null;
	}

	async function review(doc: DocumentItem) {
		const current = startPreview(doc.id);
		clearPreview();
		reviewing = doc;
		open = true;
		previewUrl = thumbs[doc.id] ?? null;
		if (previewUrl) return;
		try {
			const blob = await getBlob(`/api/companies/${cid}/documents/${doc.id}/file`);
			if (open && current(reviewing?.id)) previewUrl = URL.createObjectURL(blob);
		} catch (e) {
			if (open && current(reviewing?.id)) toastError(e);
		}
	}

	async function parseLocal(doc: DocumentItem) {
		parsing = true;
		try {
			const blob = await getBlob(`/api/companies/${cid}/documents/${doc.id}/file`);
			replace(await readLocal(doc, blob));
		} catch (e) {
			if (e instanceof ReceiptError) toast(t(e.code === 'pdf_unsupported' ? 'rcpt.pdf_unsupported' : 'rcpt.failed'), 'err');
			else toastError(e);
		} finally {
			parsing = false;
		}
	}

	async function parse(doc: DocumentItem) {
		parsing = true;
		try {
			replace(await post<DocumentItem>(`/api/companies/${cid}/documents/${doc.id}/parse`));
		} catch (e) {
			if (e instanceof ApiError && e.error === 'ai_not_configured') toast(t('err.ai_not_configured'), 'err');
			else toastError(e);
		} finally {
			parsing = false;
		}
	}

	async function convert(doc: DocumentItem, body: ExpenseInput): Promise<Expense> {
		const path = `/api/companies/${cid}/documents/${doc.id}`;
		try {
			const res = await post<{ document: DocumentItem; expense: Expense }>(`${path}/convert`, { expense: body });
			replace(res.document);
			return res.expense;
		} catch (e) {
			// Someone else saved it meanwhile: their purchase is shown in place of the form.
			if (e instanceof ApiError && e.error === 'conflict') await get<DocumentItem>(path).then(replace, () => {});
			throw e;
		}
	}

	async function remove(doc: DocumentItem) {
		if (!(await ask({ title: t('doc.trash_title'), body: t('trash.confirm_body'), confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/documents/${doc.id}`);
			items = (items ?? []).filter((x) => x.id !== doc.id);
			open = false;
			toast(t('trash.moved'));
		} catch (e) {
			toastError(e);
		}
	}

	const shown = $derived((items ?? []).filter((d) => filter === 'all' || d.status === filter));
	const filters: ('all' | DocumentStatus)[] = ['all', 'new', 'parsed', 'failed', 'converted'];
	const badge: Record<DocumentStatus, string> = { new: 'info', parsed: 'accent', failed: 'danger', converted: 'ok' };
	const size = (n: number) => (n > 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`);
	const activeJobs = $derived(jobs.filter((j) => j.state === 'uploading' || j.state === 'parsing' || j.state === 'waiting').length);
</script>

<svelte:head><title>{t('doc.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('doc.title')}</h1>
			<p class="muted small">{aiEnabled ? t('doc.sub_ai') : t('doc.sub')}</p>
		</div>
	</div>

	{#if canWrite()}
		<div
			class="card drop"
			class:dragging
			role="region"
			aria-label={t('doc.drop')}
			ondragover={(e) => {
				e.preventDefault();
				dragging = true;
			}}
			ondragleave={() => (dragging = false)}
			ondrop={(e) => {
				e.preventDefault();
				dragging = false;
				upload([...(e.dataTransfer?.files ?? [])]);
			}}
		>
			<Icon name="upload" size={28} />
			<p>{t('doc.drop')}</p>
			<div class="row">
				<label class="btn primary">
					<Icon name="upload" size={18} />{t('doc.upload')}
					<input class="sr-only" type="file" multiple accept="image/*,application/pdf" onchange={pick} />
				</label>
				<label class="btn camera">
					<Icon name="camera" size={18} />{t('doc.photo')}
					<input class="sr-only" type="file" accept="image/*" capture="environment" onchange={pick} />
				</label>
				<button type="button" class="btn" onclick={() => (scanOpen = true)}><Icon name="file" size={18} />{t('scan.pages')}</button>
			</div>
			<p class="small muted">{t('doc.hint')}</p>
			{#if !aiEnabled}<p class="small muted">{t('doc.no_ai')} <a href="/c/{cid}/settings?tab=ai">{t('exp.ai_setup')}</a></p>{/if}
		</div>

		{#if jobs.length}
			<div class="card stack tight jobs" aria-live="polite">
				{#if activeJobs}<p class="small strong">{t('doc.progress', { done: jobs.length - activeJobs, total: jobs.length })}</p>{/if}
				{#each jobs as j, i (i)}
					<div class="row between small">
						<span class="name" dir="auto">{j.name}</span>
						<span class={j.state === 'error' ? 'err' : 'muted'}>{j.state === 'error' ? j.error : tc('doc.job', j.state)}</span>
					</div>
				{/each}
				{#if !activeJobs}<button class="btn sm ghost" onclick={() => (jobs = [])}>{t('doc.clear')}</button>{/if}
			</div>
		{/if}
	{/if}

	<div class="tabs" role="tablist">
		{#each filters as f (f)}
			<button role="tab" aria-selected={filter === f} onclick={() => (filter = f)}>{f === 'all' ? t('common.all') : tc('doc.status', f)}</button>
		{/each}
	</div>

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 56px"></div>{/each}</div>
		{:else if !shown.length}
			<div class="empty">
				<h3>{t('doc.empty')}</h3>
				<p>{t('doc.empty_sub')}</p>
			</div>
		{:else}
			<ul class="list">
				{#each shown as d (d.id)}
					<li>
						<button type="button" class="list-item item" onclick={() => review(d)}>
							<span class="thumb" aria-hidden="true">
								{#if thumbs[d.id]}<img src={thumbs[d.id]} alt="" />{:else}<Icon name="file" size={24} />{/if}
							</span>
							<span class="grow stack tight">
								<span class="strong name" dir="auto">{d.parsed?.suggestion.supplier_name ?? d.filename}</span>
								<span class="small muted">{d.filename} · {size(d.size)} · {dateTime(d.created_at)}</span>
								<span class="row badges">
									<span class="badge {badge[d.status]}">{tc('doc.status', d.status)}</span>
									{#if d.parsed}<span class="badge">{t('exp.confidence', { level: tc('conf', d.parsed.confidence) })}</span>{/if}
									{#if d.pages}<span class="badge">{t('scan.count', { n: d.pages })}</span>{/if}
								</span>
							</span>
							<Icon name="chevron" size={18} />
						</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<Modal bind:open={scanOpen} title={t('scan.title')}>
	<div class="stack">
		<p class="small muted">{t('scan.hint')}</p>
		{#if scanPages.length}
			<ol class="list pages">
				{#each scanPages as p, i (p.id)}
					<li class="row between page-row">
						<span class="row">
							<img class="page-thumb" src={p.dataUrl} alt={t('scan.page', { n: i + 1 })} />
							<span class="strong">{t('scan.page', { n: i + 1 })}</span>
						</span>
						<span class="row tight">
							<button type="button" class="btn sm ghost" onclick={() => movePage(i, -1)} disabled={i === 0} aria-label={t('scan.up')} title={t('scan.up')}>↑</button>
							<button type="button" class="btn sm ghost" onclick={() => movePage(i, 1)} disabled={i === scanPages.length - 1} aria-label={t('scan.down')} title={t('scan.down')}>↓</button>
							<button type="button" class="btn sm ghost" onclick={() => scanPages.splice(i, 1)} aria-label={t('scan.remove')} title={t('scan.remove')}><Icon name="trash" size={16} /></button>
						</span>
					</li>
				{/each}
			</ol>
		{/if}
		{#if scanError}<p class="err" role="alert">{scanError}</p>{/if}
		<div class="row between wrap">
			<label class="btn">
				<Icon name="camera" size={18} />{t('scan.add')}
				<input class="sr-only" type="file" accept="image/*" capture="environment" multiple onchange={addPages} />
			</label>
			<button type="button" class="btn primary" onclick={saveScan} disabled={scanBusy || !scanPages.length}>
				{scanBusy ? t('common.loading') : scanPages.length ? `${t('scan.save')} · ${t('scan.count', { n: scanPages.length })}` : t('scan.save')}
			</button>
		</div>
	</div>
</Modal>

<Modal bind:open title={t('doc.review')} wide onclose={() => { reviewing = null; clearPreview(); }}>
	{#if reviewing}
		{@const doc = reviewing}
		<div class="review">
			<div class="preview stack tight">
				{#if doc.mime.startsWith('image/') && previewUrl}
					<a href={previewUrl} target="_blank" rel="noopener"><img src={previewUrl} alt={doc.filename} /></a>
				{:else if doc.mime === 'application/pdf' && previewUrl}
					<iframe class="pdf-frame" src={previewUrl} title={doc.filename}></iframe>
				{:else}
					<div class="pdf"><Icon name="file" size={48} /><span class="small">{doc.filename}</span></div>
				{/if}
				{#if previewUrl}<a class="btn sm" href={previewUrl} target="_blank" rel="noopener" download={doc.filename}><Icon name="download" size={16} />{t('doc.open_file')}</a>{/if}
				{#if doc.error}<p class="err" role="alert">{doc.error}</p>{/if}
				{#if doc.parsed?.notes}<p class="small muted">{doc.parsed.notes}</p>{/if}
				{#if canWrite() && doc.status !== 'converted'}
					<div class="row wrap">
						{#if doc.mime.startsWith('image/')}
							<button class="btn sm" onclick={() => parseLocal(doc)} disabled={parsing}>
								<Icon name="camera" size={16} />{parsing ? t('rcpt.scanning') : t('rcpt.read_device')}
							</button>
						{/if}
						{#if aiEnabled}
							<button class="btn sm" onclick={() => parse(doc)} disabled={parsing}>
								<Icon name="search" size={16} />{parsing ? t('exp.scanning') : doc.parsed ? t('doc.reparse') : t('doc.parse')}
							</button>
						{/if}
						<button class="btn sm danger" onclick={() => remove(doc)}><Icon name="trash" size={16} />{t('trash.move')}</button>
					</div>
				{/if}
			</div>
			<div class="form">
				{#if doc.status === 'converted'}
					<div class="alert">{t('doc.already_converted')}</div>
					{#if doc.expense_id}<a class="btn" href="/c/{cid}/expenses?open={doc.expense_id}">{t('doc.open_expense')}</a>{/if}
				{:else if canWrite()}
					<p class="small muted">{doc.parsed ? t('doc.check_ai') : t('doc.fill_manually')}</p>
					{#key doc.id + (doc.parsed?.at ?? '')}
						<ExpenseForm
							{cid}
							prefill={doc.parsed?.suggestion}
							save={(body) => convert(doc, body)}
							onsaved={(e) => {
								open = false;
								toast(t('doc.converted', { supplier: e.supplier_name }));
							}}
							oncancel={() => (open = false)}
						/>
					{/key}
				{/if}
			</div>
		</div>
	{/if}
</Modal>

<style>
	.drop {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--s1);
		padding: var(--s3) var(--s2);
		margin-block-end: var(--s2);
		text-align: center;
		border: 2px dashed var(--border);
		color: var(--muted);
	}
	.drop.dragging {
		border-color: var(--accent);
		background: var(--accent-soft);
	}
	.drop p {
		margin: 0;
	}
	label.btn {
		cursor: pointer;
	}
	.camera {
		display: none;
	}
	@media (pointer: coarse) {
		.camera {
			display: inline-flex;
		}
	}
	.jobs {
		margin-block-end: var(--s2);
	}
	.name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		min-width: 0;
	}
	.tabs {
		margin-block-end: var(--s2);
	}
	.item {
		width: 100%;
		background: none;
		border: 0;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.thumb {
		display: grid;
		place-items: center;
		width: 56px;
		height: 56px;
		flex: none;
		overflow: hidden;
		border-radius: 8px;
		border: 1px solid var(--border);
		background: var(--surface-2);
		color: var(--muted);
	}
	.thumb img {
		width: 100%;
		height: 100%;
		object-fit: cover;
	}
	.badges {
		gap: 6px;
	}
	.review {
		display: grid;
		gap: var(--s3);
	}
	@media (min-width: 900px) {
		.review {
			grid-template-columns: minmax(0, 2fr) minmax(0, 3fr);
		}
	}
	.preview img {
		width: 100%;
		max-height: 70vh;
		object-fit: contain;
		border-radius: var(--radius);
		border: 1px solid var(--border);
		background: var(--surface-2);
	}
	.pdf-frame {
		width: 100%;
		min-height: 460px;
		border: 1px solid var(--border);
		border-radius: var(--radius);
		background: white;
	}
	.pdf {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--s1);
		padding: var(--s4) var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
		color: var(--muted);
	}
	.pages {
		max-height: 50vh;
		overflow-y: auto;
	}
	.page-row {
		padding-block: 6px;
		gap: var(--s1);
	}
	.page-thumb {
		width: 48px;
		height: 64px;
		object-fit: cover;
		border-radius: 6px;
		border: 1px solid var(--border);
	}
</style>
