<script lang="ts">
	// One file of Files (docs/FILES.md): preview, details, links to records, versions, its public links, and the
	// actions: share, request a signature, create an expense, archive, delete.
	import { onDestroy, untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { ApiError, del, downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, today } from '#lib/format.ts';
	import {
		LINK_KINDS,
		linkState,
		parseTags,
		previewable,
		readDataUrl,
		recordHref,
		seesLink,
		signedBy,
		size,
		folderOption,
		tree,
		uploadProblem,
		type FileDetail,
		type FileItem,
		type Folder,
		type LinkKind,
		type PublicLink,
		type RecordLink
	} from '#lib/files.ts';
	import Field from './Field.svelte';
	import CustomFields from './CustomFields.svelte';
	import CustomValues from './CustomValues.svelte';
	import type { Values } from '#lib/custom.ts';
	import ShareForm from './ShareForm.svelte';
	import LinkReady from './LinkReady.svelte';
	import Icon from './Icon.svelte';

	let { cid, id, folders, onchange, ondeleted }: { cid: string; id: string; folders: Folder[]; onchange: (f: FileItem) => void; ondeleted: (id: string) => void } = $props();

	const base = $derived(`/api/companies/${cid}/files/${id}`);
	let file = $state<FileDetail | null>(null);
	let preview = $state<string | null>(null);
	let error = $state('');
	let panel = $state<'share' | 'sign' | null>(null);

	// The form.
	let name = $state('');
	let folderId = $state('');
	let tags = $state('');
	let docDate = $state('');
	let expires = $state('');
	let description = $state('');
	let links = $state<RecordLink[]>([]);
	let custom = $state<Values>({});
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	$effect(() => {
		const url = base;
		untrack(() => load(url));
	});

	let generation = 0;
	let previewVersion = $state('');
	let requestedVersion = $state('');

	function clearPreview() {
		if (preview) URL.revokeObjectURL(preview);
		preview = null;
		previewVersion = '';
	}

	async function load(url: string) {
		const request = ++generation;
		error = '';
		if (file?.id !== id) {
			file = null;
			panel = null;
			clearPreview();
		}
		try {
			const f = await get<FileDetail>(url);
			if (request !== generation || url !== base) return;
			set(f);
			if (previewable(f.mime) && previewVersion !== f.version_id) {
				const blob = await getBlob(`${url}/content?version=${f.version_id}`);
				if (request !== generation || url !== base || file?.version_id !== f.version_id) return;
				clearPreview();
				preview = URL.createObjectURL(blob);
				previewVersion = f.version_id;
			}
		} catch (e) {
			if (request === generation && url === base) error = e instanceof ApiError ? e.message : String(e);
		}
	}
	onDestroy(() => {
		generation++;
		clearPreview();
	});

	function set(f: FileDetail) {
		if (file?.version_id !== f.version_id) {
			clearPreview();
			if (panel === 'sign') panel = null;
		}
		file = f;
		name = f.name;
		folderId = f.folder_id ?? '';
		tags = f.tags.join(', ');
		docDate = f.date ?? '';
		expires = f.expires_on ?? '';
		description = f.description ?? '';
		links = f.links;
		custom = { ...(f.custom_fields ?? {}) };
	}

	const places = $derived([
		{ value: '', label: t('fl.top_level') },
		...tree(folders).filter((f) => f.can_write || f.id === file?.folder_id).map((f) => folderOption(f, t('fl.managed')))
	]);

	async function save(patch: Partial<{ archived: boolean; links: RecordLink[] }> = {}) {
		if (!file) return;
		busy = true;
		errors = {};
		const body = {
			name,
			folder_id: folderId || null,
			tags: parseTags(tags),
			date: docDate || null,
			// Empty clears the expiry; the server keeps it when the field is left out.
			expires_on: expires,
			description: description || null,
			archived: patch.archived ?? file.archived,
			links: (patch.links ?? links).map((l) => ({ kind: l.kind, id: l.id })),
			custom_fields: $state.snapshot(custom),
			updated_at: file.updated_at
		};
		try {
			const saved = await put<FileItem>(base, body);
			set({ ...file, ...saved });
			onchange(saved);
			toast(t('fl.saved'));
		} catch (e) {
			if (await changedMeanwhile(e, () => load(base))) return;
			if (e instanceof ApiError && e.error === 'retention' && file.keep_until) toast(t('fl.keep_until', { date: date(file.keep_until) }), 'err');
			else {
				errors = fieldErrors(e);
				if (!Object.keys(errors).length) toastError(e);
			}
		} finally {
			busy = false;
		}
	}

	// Links to records ------------------------------------------------------------------------------------
	type Rec = { id: string; label: string };
	type Raw = Record<string, unknown> & { id: string };
	// A supplier check is linked from its own card (SupplierChecks), never chosen here.
	const SOURCES: Partial<Record<LinkKind, [string, (x: Raw) => string]>> = {
		customer: ['customers', (c) => String(c.name)],
		invoice: ['invoices', (i) => `${i.number ?? date(String(i.issue_date))} · ${i.customer_name ?? ''}`],
		sales_order: ['sales-orders', (o) => `${o.number} · ${o.customer_name ?? ''}`],
		delivery_note: ['delivery-notes', (n) => `${n.number} · ${n.customer_name ?? ''}`],
		expense: ['expenses', (e) => `${e.supplier_name} · ${date(String(e.date))}`],
		supplier: ['suppliers', (x) => String(x.name)],
		employee: ['people', (e) => String(e.name)],
		applicant: ['recruitment/applicants', (a) => String(a.name)],
		project: ['projects', (p) => String(p.name)],
		deal: ['crm/deals', (d) => String(d.title)],
		contract: ['contracts', (c) => String(c.title)],
		journal: ['ledger/journals', (j) => `${date(String(j.date))} · ${j.memo}`],
		fixed_asset: ['ledger/fixed-assets', (a) => String(a.name)],
		bank_facility: ['bank/facilities', (f) => String(f.name)],
		purchase_order: ['purchase-orders', (p) => `${p.number} · ${p.supplier_name ?? ''}`],
		payment_batch: ['payment-batches', (b) => String(b.number)],
		payroll_run: ['payroll/runs', (r) => String(r.month)]
	};
	const kinds = $derived(LINK_KINDS.filter((k) => SOURCES[k] && seesLink(k, level, isAdmin())));
	let kind = $state<LinkKind | ''>('');
	let record = $state('');
	let records = $state<Rec[]>([]);
	$effect(() => {
		const k = kind;
		record = '';
		records = [];
		const source = k && SOURCES[k];
		if (!source) return;
		untrack(async () => {
			const [path, label] = source;
			try {
				const r = await get<Raw[] | { projects?: Raw[]; batches?: Raw[] }>(`/api/companies/${cid}/${path}`);
				// Suppliers of orders without a profile yet have no id: nothing to link.
				const list = Array.isArray(r) ? r : (r.projects ?? r.batches ?? []);
				if (kind === k) records = list.filter((x) => x.id).map((x) => ({ id: x.id, label: label(x) }));
			} catch (e) {
				toastError(e);
			}
		});
	});
	function addLink() {
		const r = records.find((x) => x.id === record);
		if (!r || !kind || links.some((l) => l.kind === kind && l.id === r.id)) return;
		const next = [...links, { kind, id: r.id, label: r.label }];
		kind = '';
		save({ links: next });
	}
	const removeLink = (l: RecordLink) => save({ links: links.filter((x) => !(x.kind === l.kind && x.id === l.id)) });

	// Versions ---------------------------------------------------------------------------------------------
	async function newVersion(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const f = input.files?.[0];
		input.value = '';
		if (!f || !file) return;
		const problem = uploadProblem(f.name, f.size);
		if (problem) return toast(tc('v', problem), 'err');
		if (busy) return;
		// Who was asked to sign still sees the text this version replaces.
		const asked = file.public_links.filter((l) => l.kind === 'signature' && linkState(l) === 'open');
		const answer = asked.length
			? await ask({
					title: t('fl.end_sign_title'),
					body: t('fl.end_sign_body', { names: asked.map((l) => l.recipient ?? '—').join(', ') }),
					confirm: t('fl.end_sign'),
					other: t('fl.keep_sign')
				})
			: 'other';
		if (!answer || !file) return;
		busy = true;
		try {
			const saved = await post<FileDetail>(`${base}/versions`, { filename: f.name, file: await readDataUrl(f), end_signatures: answer === true });
			set({ ...file, ...saved });
			onchange(saved);
			toast(t('fl.version_added'));
			if (previewable(saved.mime)) load(base);
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}
	async function download(version?: { id: string; filename: string }) {
		if (!file) return;
		try {
			const current = file;
			const blob = await getBlob(`${base}/content?version=${version?.id ?? current.version_id}`);
			downloadBlob(blob, version?.filename || current.history.find((v) => v.id === current.version_id)?.filename || current.name);
		} catch (e) {
			toastError(e);
		}
	}

	// Actions ----------------------------------------------------------------------------------------------
	async function remove() {
		if (!file) return;
		if (!(await ask({ title: t('fl.trash_title'), body: t('trash.confirm_body'), confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(base);
			ondeleted(file.id);
			toast(t('trash.moved'));
		} catch (e) {
			toastError(e);
		}
	}
	async function toExpense() {
		if (busy) return;
		busy = true;
		try {
			const doc = await post<{ id: string }>(`${base}/expense`);
			goto(`/c/${cid}/documents?review=${doc.id}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
	async function revoke(l: PublicLink) {
		if (!(await ask({ title: t('fl.revoke_title'), body: t('fl.revoke_body'), confirm: t('fl.revoke'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/files/links/${l.id}`);
			toast(t('fl.revoked'));
			load(base);
		} catch (e) {
			toastError(e);
		}
	}
	async function copy(url: string | null) {
		if (!url) return;
		await navigator.clipboard.writeText(url);
		toast(t('fl.copied'));
	}

	// The signature request.
	let signer = $state('');
	let signerEmail = $state('');
	let signMessage = $state('');
	let signSend = $state(true);
	let signMethod = $state<'simple' | 'uaepass'>('simple');
	let signErrors = $state<Record<string, string>>({});
	let signed = $state<(PublicLink & { emailed?: boolean }) | null>(null);
	async function requestSignature(e: SubmitEvent) {
		e.preventDefault();
		if (!requestedVersion || requestedVersion !== file?.version_id || requestedVersion !== previewVersion) return;
		signErrors = {};
		if (busy) return;
		busy = true;
		try {
			signed = await post<PublicLink & { emailed?: boolean }>(`${base}/signature`, { version_id: requestedVersion, name: signer, email: signerEmail || null, message: signMessage || null, send: signSend, method: signMethod });
			load(base);
		} catch (err) {
			if (err instanceof ApiError && err.error === 'version_changed') {
				panel = null;
				toast(t('fl.version_changed'), 'err');
				void load(base);
				return;
			}
			signErrors = fieldErrors(err);
			if (!Object.keys(signErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
	const purchases = $derived(level('purchases') === 'full');
	// Still kept by its folder's retention: the server refuses to delete it.
	const kept = $derived(!!file?.keep_until && file.keep_until >= today());
	const currentFolder = $derived(folders.find((folder) => folder.id === file?.folder_id));
	const stateTone: Record<string, string> = { open: 'info', received: 'ok', accepted: 'accent', signed: 'ok', revoked: '', expired: 'warn' };
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !file}
	<div class="stack" aria-busy="true"><div class="skeleton" style="height: 320px"></div></div>
{:else}
	{@const f = file}
	<div class="detail">
		<div class="preview stack tight">
			{#if preview && f.mime.startsWith('image/')}
				<img src={preview} alt={f.name} />
			{:else if preview}
				<iframe src={preview} title={f.name}></iframe>
			{:else}
				<div class="none"><Icon name="file" size={48} /><span class="small">{t('fl.no_preview')}</span></div>
			{/if}
			<div class="row">
				<button class="btn sm" onclick={() => download()}><Icon name="download" size={16} />{t('fl.download')}</button>
				<span class="small muted"><bdi>{size(f.size)}</bdi>{' · '}<bdi>{dateTime(f.updated_at)}</bdi></span>
			</div>
			{#if f.keep_until}<p class="small muted"><Icon name="clock" size={14} /> {t('fl.keep_until', { date: date(f.keep_until) })}</p>{/if}
		</div>

		<div class="side stack">
			{#if f.can_write}
				<div class="row actions">
					<button class="btn sm" class:primary={panel === 'share'} onclick={() => (panel = panel === 'share' ? null : 'share')}><Icon name="link" size={16} />{t('fl.share')}</button>
					{#if previewable(f.mime)}
						<button class="btn sm" disabled={previewVersion !== f.version_id} class:primary={panel === 'sign'} onclick={() => ((requestedVersion = previewVersion), (panel = panel === 'sign' ? null : 'sign'), (signed = null))}><Icon name="pen" size={16} />{t('fl.sign')}</button>
						{#if purchases}<button class="btn sm" disabled={busy} onclick={toExpense} title={t('fl.to_expense_hint')}><Icon name="receipt" size={16} />{t('fl.to_expense')}</button>{/if}
					{/if}
					<button class="btn sm ghost" onclick={() => save({ archived: !f.archived })}><Icon name="box" size={16} />{f.archived ? t('fl.unarchive') : t('fl.archive')}</button>
					<button class="btn sm ghost danger" onclick={remove} disabled={kept} title={kept ? t('fl.keep_until', { date: date(f.keep_until) }) : undefined}><Icon name="trash" size={16} />{t('trash.move')}</button>
				</div>
			{/if}

			{#if panel === 'share'}
				<section class="panel">
					<h3>{t('fl.share')}</h3>
					<ShareForm path="{base}/share" intro={t('fl.share_intro', { name: f.name })} onmade={() => load(base)} />
				</section>
			{:else if panel === 'sign'}
				<section class="panel stack">
					<h3>{t('fl.sign')}</h3>
					{#if signed}
						<LinkReady url={signed.url ?? ''} emailed={signSend ? signed.emailed : undefined} email={signed.email} />
					{:else}
						{#if signMethod === 'simple'}
							<p class="small muted">{t('fl.sign_intro')}</p>
							<p class="small law">{t('fl.sign_law')}</p>
						{/if}
						<form class="stack" onsubmit={requestSignature}>
							<div class="grid c2">
								<Field id="sign-name" label={t('fl.signer_name')} bind:value={signer} maxlength={200} error={signErrors.name} />
								<Field id="sign-email" label={t('fl.signer_email')} type="email" bind:value={signerEmail} error={signErrors.email} optional={!signSend} />
							</div>
							<Field id="sign-message" label={t('fl.message')} type="textarea" bind:value={signMessage} maxlength={2000} />
							{#if f.mime === 'application/pdf'}
								<Field
									id="sign-method"
									label={t('fl.sign_method')}
									bind:value={signMethod}
									options={(['simple', 'uaepass'] as const).map((m) => ({ value: m, label: t(`fl.sign_method.${m}`) }))}
									hint={signMethod === 'uaepass' ? t('fl.sign_method.uaepass_hint') : undefined}
								/>
							{/if}
							<label class="row check"><input type="checkbox" bind:checked={signSend} />{t('fl.send_email')}</label>
							<div class="row end"><button class="btn primary" disabled={busy}><Icon name="send" size={18} />{t('fl.sign')}</button></div>
						</form>
					{/if}
				</section>
			{/if}

			<form
				class="stack"
				onsubmit={(e) => {
					e.preventDefault();
					save();
				}}
			>
				{#if f.archived}<span class="badge">{t('fl.archived')}</span>{/if}
				<Field id="file-name" label={t('fl.name')} bind:value={name} maxlength={200} readonly={!f.can_write} error={errors.name} />
				<div class="grid c2">
					{#if currentFolder?.managed_archive && kept}
						<div class="stack tight" id="file-folder">
							<span class="row small muted">{t('fl.folder')} <span class="badge info"><bdi>{t('fl.managed')}</bdi></span></span>
							<bdi>{currentFolder.name}</bdi>
						</div>
					{:else}
						<Field id="file-folder" label={t('fl.folder')} bind:value={folderId} options={places} disabled={!f.can_write || (kept && !currentFolder)} error={errors.folder_id} />
					{/if}
					<Field id="file-date" label={t('fl.date')} type="date" bind:value={docDate} readonly={!f.can_write} hint={t('fl.date_hint')} error={errors.date} />
				</div>
				<Field id="file-expires" label={t('fl.expires_on')} type="date" bind:value={expires} readonly={!f.can_write} error={errors.expires_on} />
				<Field id="file-tags" label={t('fl.tags')} bind:value={tags} readonly={!f.can_write} hint={t('fl.tags_hint')} error={errors.tags} />
				<Field id="file-description" label={t('fl.description')} type="textarea" bind:value={description} readonly={!f.can_write} maxlength={2000} error={errors.description} />
				{#if f.can_write}<CustomFields {cid} record="file" bind:values={custom} {errors} idp="file-cf" />{:else}<CustomValues {cid} object="file" id={f.id} values={f.custom_fields} />{/if}
				{#if f.can_write}<div class="row end"><button class="btn primary" disabled={busy}>{t('common.save')}</button></div>{/if}
			</form>

			<section class="stack tight">
				<h3>{t('fl.links')}</h3>
				{#if links.length}
					<div class="row chips">
						{#each links as l (l.kind + l.id)}
							<span class="chip">
								<a href={recordHref(cid, l)}><span class="muted">{tc('fl.kind', l.kind)}</span> {l.label}</a>
								{#if f.can_write}<button type="button" class="x" aria-label={t('fl.remove_link', { label: l.label })} onclick={() => removeLink(l)}><Icon name="x" size={14} /></button>{/if}
							</span>
						{/each}
					</div>
				{:else}
					<p class="small muted">{t('fl.no_links')}</p>
				{/if}
				{#if f.can_write && kinds.length}
					<div class="row add">
						<select bind:value={kind} aria-label={t('fl.record_type')}>
							<option value="">{t('fl.add_link')}</option>
							{#each kinds as k (k)}<option value={k}>{tc('fl.kind', k)}</option>{/each}
						</select>
						{#if kind}
							<select class="grow" bind:value={record} aria-label={t('fl.record')}>
								<option value="" disabled>{t('fl.record')}</option>
								{#each records as r (r.id)}<option value={r.id}>{r.label}</option>{/each}
							</select>
							<button type="button" class="btn sm" disabled={!record} onclick={addLink}><Icon name="link" size={16} />{t('fl.link')}</button>
						{/if}
					</div>
				{/if}
			</section>

			<section class="stack tight">
				<div class="row between">
					<h3>{t('fl.history')}</h3>
					{#if f.can_write}
						<label class="btn sm"><Icon name="upload" size={16} />{t('fl.new_version')}<input class="sr-only" type="file" disabled={busy} onchange={newVersion} /></label>
					{/if}
				</div>
				<ul class="list versions">
					{#each f.history as v, i (v.id)}
						<li class="row between">
							<span class="stack tight grow">
								<span class="strong name">{v.filename}{#if i === 0}{' '}<span class="badge ok">{t('fl.current')}</span>{/if}</span>
								<span class="small muted"><bdi>{dateTime(v.created_at)}</bdi>{' · '}{v.uploaded_by}{' · '}<bdi>{size(v.size)}</bdi></span>
								{#if v.signature}
									{@const by = signedBy(v.signature)}
									{@const hash = v.signature.sha256.slice(0, 16) + '…'}
									{@const of = f.history.find((x) => x.id === v.signature?.version_id)}
									<span class="small"><span class="badge accent"><Icon name="pen" size={12} />{t('fl.signed_by', { name: by.name, date: dateTime(by.at) })}</span></span>
									{#if of}<span class="small">{t('fl.signs_version', { name: of.filename, date: dateTime(of.created_at) })}</span>{/if}
									<span class="small muted mono">{#if v.signature.method === 'uaepass'}{t(v.signature.environment === 'production' ? 'fl.evidence_uaepass' : 'fl.evidence_uaepass_test', { hash })}{:else}{t('fl.evidence', { typed: v.signature.typed_name, ip: v.signature.ip ?? '—', hash })}{/if}</span>
								{/if}
							</span>
							<button class="btn sm icon ghost" aria-label="{t('fl.download')} {v.filename}" onclick={() => download(v)}><Icon name="download" size={16} /></button>
						</li>
					{/each}
				</ul>
			</section>

			{#if f.public_links.length}
				<section class="stack tight">
					<h3>{t('fl.public_links')}</h3>
					<ul class="list">
						{#each f.public_links as l (l.id)}
							{@const st = linkState(l)}
							<li class="row between">
								<span class="stack tight grow">
									<span class="row">
										<span class="badge">{l.kind === 'signature' ? t('fl.kind_signature') : t('fl.kind_share')}</span>
										<span class="badge {stateTone[st]}">{tc('fl.state', st === 'open' && l.kind === 'share' ? 'active' : st)}</span>
										{#if l.has_password}<span class="badge" title={t('fl.protected')}><Icon name="lock" size={12} /></span>{/if}
									</span>
									<span class="small muted">
										{l.recipient ?? l.requested_by}{' · '}<bdi>{dateTime(l.created_at)}</bdi>{#if l.kind === 'share'}{' · '}{t('fl.downloads', { n: l.uses })}{/if}{#if l.expires_at && st === 'open'}{' · '}{t('fl.expires', { date: date(l.expires_at) })}{/if}
									</span>
								</span>
								{#if st === 'open'}
									{#if l.url}<button class="btn sm icon ghost" aria-label={t('fl.copy')} onclick={() => copy(l.url)}><Icon name="copy" size={16} /></button>{/if}
									{#if f.can_write}<button class="btn sm ghost" onclick={() => revoke(l)}>{t('fl.revoke')}</button>{/if}
								{/if}
							</li>
						{/each}
					</ul>
				</section>
			{/if}
		</div>
	</div>
{/if}

<style>
	.detail {
		display: grid;
		gap: var(--s3);
	}
	@media (min-width: 960px) {
		.detail {
			grid-template-columns: minmax(0, 5fr) minmax(0, 6fr);
			align-items: start;
		}
		.preview {
			position: sticky;
			top: 0;
		}
	}
	.preview img,
	.preview iframe,
	.none {
		width: 100%;
		border-radius: var(--radius);
		border: 1px solid var(--border);
		background: var(--surface-2);
	}
	.preview img {
		max-height: 70vh;
		object-fit: contain;
	}
	.preview iframe {
		min-height: 520px;
		background: white;
	}
	.none {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--s1);
		padding: var(--s4) var(--s2);
		color: var(--muted);
		text-align: center;
	}
	h3 {
		font-size: 1rem;
		margin: 0;
	}
	.actions {
		gap: 6px;
	}
	.panel {
		padding: var(--s2);
		border: 1px solid var(--border);
		border-radius: var(--radius);
	}
	.law {
		padding: 10px 12px;
		border-inline-start: 3px solid var(--warn);
		background: var(--surface);
		border-radius: var(--radius-sm);
	}
	.chips {
		gap: 6px;
	}
	.chip {
		display: inline-flex;
		align-items: center;
		gap: 4px;
		padding: 4px 6px 4px 12px;
		border-radius: 999px;
		border: 1px solid var(--border);
		background: var(--surface-2);
		font-size: 0.86rem;
	}
	.chip .x {
		display: grid;
		place-items: center;
		width: 24px;
		height: 24px;
		border: 0;
		border-radius: 50%;
		background: none;
		color: var(--muted);
		cursor: pointer;
	}
	.chip .x:hover {
		background: var(--surface);
		color: var(--text);
	}
	.add select {
		min-height: 40px;
		border-radius: var(--radius-sm);
		border: 1px solid var(--border);
		background: var(--surface);
		color: var(--text);
		padding: 0 10px;
		max-width: 100%;
	}
	.versions li,
	.list li {
		padding: 10px 0;
		border-block-end: 1px solid var(--border);
	}
	.list {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.name {
		overflow-wrap: anywhere;
	}
	label.btn {
		cursor: pointer;
	}
	.check {
		gap: 8px;
	}
</style>
