<script lang="ts">
	// Files (docs/FILES.md): folders, uploads, search, the files other modules keep, document requests and the
	// public links (shares and signatures).
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { ApiError, del, get, getBlob, post } from '#lib/api.ts';
	import { present } from '#lib/changed.ts';
	import { latest } from '#lib/latest.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, today } from '#lib/format.ts';
	import {
		ACCEPT,
		LINK_KINDS,
		seesLink,
		kindOf,
		linkState,
		previewable,
		readDataUrl,
		signedBy,
		size,
		tagsOf,
		trail,
		tree,
		uploadProblem,
		type Attachment,
		type FileItem,
		type Folder,
		type PublicLink
	} from '#lib/files.ts';
	import type { Member } from '#lib/types.ts';
	import Modal from '#lib/components/Modal.svelte';
	import Icon, { type IconName } from '#lib/components/Icon.svelte';
	import FileDetail from '#lib/components/FileDetail.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import type { Values } from '#lib/custom.ts';
	import FolderForm from '#lib/components/FolderForm.svelte';
	import RequestForm from '#lib/components/RequestForm.svelte';
	import ShareForm from '#lib/components/ShareForm.svelte';

	type Tab = 'files' | 'requests' | 'links' | 'expiring';
	const TABS: Tab[] = ['files', 'requests', 'links', 'expiring'];
	const cid = $derived(page.params.cid!);
	const api = $derived(`/api/companies/${cid}/files`);
	let tab = $state<Tab>((page.url.searchParams.get('tab') as Tab) || 'files');
	// The folder shown: a folder id, '' for the top level, 'records' for the files of other modules.
	let at = $state(page.url.searchParams.get('folder') ?? '');
	let folders = $state<Folder[]>([]);
	let files = $state<FileItem[] | null>(null);
	let everything = $state<FileItem[]>([]);
	let attachments = $state<Attachment[] | null>(null);
	let links = $state<PublicLink[] | null>(null);
	let members = $state<Member[]>([]);
	let error = $state('');

	// Search.
	let q = $state('');
	let tag = $state('');
	let linked = $state('');
	let from = $state('');
	let to = $state('');
	let archived = $state(false);
	let filtersOpen = $state(false);
	const searching = $derived(!!(q.trim() || tag || linked || from || to));

	$effect(() => {
		const id = cid;
		untrack(() => {
			loadFolders(id);
			get<{ members: Member[] }>(`/api/companies/${id}/members`).then((r) => (members = r.members), () => {});
			get<FileItem[]>(`/api/companies/${id}/files?all=true`).then((r) => (everything = r), () => {});
			const open = page.url.searchParams.get('file');
			if (open) show(open);
		});
	});
	$effect(() => {
		const params = new URLSearchParams();
		if (searching) {
			if (q.trim()) params.set('q', q.trim());
			if (tag) params.set('tag', tag);
			if (linked) params.set('link', linked);
			if (from) params.set('from', from);
			if (to) params.set('to', to);
		} else if (at && at !== 'records') params.set('folder', at);
		if (archived) params.set('archived', 'true');
		const query = params.toString();
		const where = at;
		if (tab !== 'files') return;
		untrack(() => (where === 'records' && !searching ? loadAttachments() : loadFiles(query)));
	});
	$effect(() => {
		if (tab !== 'files' && links === null) untrack(loadLinks);
	});

	async function loadFolders(id = cid) {
		try {
			folders = await get<Folder[]>(`/api/companies/${id}/files/folders`);
		} catch (e) {
			error = errorText(e);
		}
	}
	const newest = latest();
	let last = '';
	async function loadFiles(query: string) {
		last = query;
		try {
			files = await newest(get<FileItem[]>(`${api}?${query}`));
		} catch (e) {
			if (e instanceof ApiError && e.status === 404) return void (at = '');
			error = errorText(e);
		}
	}
	async function loadAttachments() {
		try {
			attachments = await get<Attachment[]>(`${api}/attachments`);
		} catch (e) {
			error = errorText(e);
		}
	}
	async function loadLinks() {
		try {
			links = await get<PublicLink[]>(`${api}/links`);
		} catch (e) {
			error = errorText(e);
		}
	}
	const reload = () => loadFiles(last);

	async function loadExpiring() {
		try {
			expiring = await get<FileItem[]>(`${api}/expiring`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		if (tab === 'expiring') untrack(loadExpiring);
	});
	function pickTab(next: Tab) {
		tab = next;
		const url = new URL(page.url.href);
		url.searchParams.set('tab', next);
		goto(url, { replaceState: true });
		if (next === 'expiring') loadExpiring();
	}
	function open(folder: string) {
		at = folder;
		q = tag = linked = from = to = '';
	}

	const here = $derived(folders.find((f) => f.id === at) ?? null);
	const crumbs = $derived(trail(folders, here?.id ?? null));
	const children = $derived(folders.filter((f) => (f.parent_id ?? '') === (here?.id ?? '')));
	const writable = $derived(canWrite('files') && (here ? here.can_write : true));
	const allTags = $derived(tagsOf(everything));

	// Uploads ----------------------------------------------------------------------------------------------
	type Job = { name: string; state: 'waiting' | 'uploading' | 'done' | 'error'; error?: string };
	let jobs = $state<Job[]>([]);
	// The file custom fields new uploads get (a required one must be filled before uploading).
	let uploadFields = $state<Values>({});
	let uploadErrors = $state<Record<string, string>>({});
	let expiresOn = $state('');
	let expiring = $state<FileItem[] | null>(null);
	// Files refused only for those fields wait here, so a drop is not lost: fill them in and send them again.
	let held = $state<File[]>([]);
	let dragging = $state(false);
	async function upload(list: File[]) {
		if (!list.length || !writable) return;
		const start = jobs.length;
		jobs.push(...list.map((f) => ({ name: f.name, state: 'waiting' as const })));
		for (const [i, f] of list.entries()) {
			const job = jobs[start + i]!;
			const problem = uploadProblem(f.name, f.size);
			if (problem) {
				job.state = 'error';
				job.error = tc('v', problem);
				continue;
			}
			try {
				job.state = 'uploading';
				const saved = await post<FileItem>(api, { folder_id: here?.id ?? null, filename: f.name, file: await readDataUrl(f), custom_fields: $state.snapshot(uploadFields), expires_on: expiresOn || null });
				uploadErrors = {};
				everything = [saved, ...everything];
				job.state = 'done';
			} catch (e) {
				job.state = 'error';
				job.error = errorText(e);
				const errs = fieldErrors(e);
				if (Object.keys(errs).some((k) => k.startsWith('custom_fields.'))) {
					uploadErrors = errs;
					held.push(f);
				}
			}
		}
		reload();
	}
	function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const list = [...(input.files ?? [])];
		input.value = '';
		upload(list);
	}
	const active = $derived(jobs.filter((j) => j.state === 'waiting' || j.state === 'uploading').length);

	// Modals -----------------------------------------------------------------------------------------------
	let detailOpen = $state(false);
	let detailId = $state<string | null>(null);
	function show(id: string) {
		detailId = id;
		detailOpen = true;
	}
	function changed(f: FileItem) {
		files = (files ?? []).map((x) => (x.id === f.id ? f : x)).filter((x) => searching || (x.folder_id ?? '') === (here?.id ?? ''));
		everything = everything.map((x) => (x.id === f.id ? f : x));
	}
	function deleted(id: string) {
		detailOpen = false;
		files = (files ?? []).filter((x) => x.id !== id);
		everything = everything.filter((x) => x.id !== id);
	}

	let folderOpen = $state(false);
	let editing = $state<Folder | null>(null);
	function newFolder() {
		editing = null;
		folderOpen = true;
	}
	function editFolder(f: Folder) {
		editing = f;
		folderOpen = true;
	}
	async function folderSaved(f: Folder) {
		folderOpen = false;
		toast(t('fl.folder_saved'));
		await loadFolders();
		if (!editing) at = f.id;
	}
	async function deleteFolder(f: Folder) {
		if (!(await ask({ title: t('fl.folder_trash_title'), body: t('trash.confirm_body'), confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(`${api}/folders/${f.id}`);
			toast(t('trash.moved'));
			at = f.parent_id ?? '';
			loadFolders();
		} catch (e) {
			toastError(e);
		}
	}
	let shareOpen = $state(false);
	let requestOpen = $state(false);

	// Files of other modules --------------------------------------------------------------------------------
	let viewing = $state<Attachment | null>(null);
	let viewUrl = $state<string | null>(null);
	async function view(a: Attachment) {
		viewing = a;
		if (viewUrl) URL.revokeObjectURL(viewUrl);
		viewUrl = null;
		try {
			viewUrl = URL.createObjectURL(await getBlob(a.content));
		} catch (e) {
			toastError(e);
		}
	}

	// Links -------------------------------------------------------------------------------------------------
	const requests = $derived((links ?? []).filter((l) => l.kind === 'request'));
	const forMe = $derived(requests.filter((l) => l.for_me && l.status === 'open' && !l.revoked && !l.expired));
	const shared = $derived((links ?? []).filter((l) => l.kind !== 'request'));
	function stateOf(l: PublicLink): string {
		const s = linkState(l);
		if (s === 'open' && l.kind === 'share') return 'active';
		return s === 'open' && l.kind === 'request' && l.due_date && l.due_date < today() ? 'overdue' : s;
	}
	const tone: Record<string, string> = { open: 'info', active: 'info', received: 'ok', accepted: 'accent', signed: 'ok', revoked: '', expired: 'warn', overdue: 'danger' };
	// A link still in use: a signed or accepted signature is done.
	const live = (l: PublicLink) => !l.revoked && !l.expired && !(l.kind === 'signature' && l.status !== 'open');
	async function revoke(l: PublicLink) {
		if (!(await ask({ title: t('fl.revoke_title'), body: t('fl.revoke_body'), confirm: t('fl.revoke'), danger: true }))) return;
		try {
			await del(`${api}/links/${l.id}`);
			toast(t('fl.revoked'));
			loadLinks();
		} catch (e) {
			toastError(e);
		}
	}
	async function copy(url: string | null) {
		if (!url) return;
		await navigator.clipboard.writeText(url);
		toast(t('fl.copied'));
	}
	const folderName = (id: string | null) => (id ? (folders.find((f) => f.id === id)?.path ?? '') : t('fl.top_level'));

	const icon: Record<ReturnType<typeof kindOf>, IconName> = { pdf: 'file', image: 'camera', doc: 'file', sheet: 'database', text: 'clipboard' };
	const sourceIcon: Record<Attachment['source'], IconName> = { expense: 'receipt', inbox: 'upload', contract: 'clipboard', employee_document: 'user' };
</script>

<svelte:head><title>{t('fl.title')} · {t('app.name')}</title></svelte:head>

<div class="page wide">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('fl.title')}</h1>
			<p class="muted small">{t('fl.sub')}</p>
		</div>
		{#if canWrite('files')}
			<div class="row">
				<button class="btn" onclick={() => (requestOpen = true)}><Icon name="inbox" size={18} />{t('fl.request')}</button>
				<button class="btn primary" onclick={newFolder}><Icon name="plus" size={18} />{t('fl.new_folder')}</button>
			</div>
		{/if}
	</div>

	<div class="tabs" role="tablist">
		{#each TABS as k (k)}
			<button role="tab" aria-selected={tab === k} onclick={() => pickTab(k)}>{tc('fl.tab', k)}{#if k === 'requests' && forMe.length}<span class="badge warn">{forMe.length}</span>{/if}</button>
		{/each}
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	{#if tab === 'expiring'}
		<section class="card stack">
			{#if !expiring}
				<div class="skeleton" style="height: 80px"></div>
			{:else if !expiring.length}
				<p class="muted">{t('fl.expiring_empty')}</p>
			{:else}
				<ul class="list">
					{#each expiring as f (f.id)}
						<li class="row between wrap"><span class="ellipsis" dir="auto">{f.name}</span><span>{f.expires_on ? date(f.expires_on) : ''}</span></li>
					{/each}
				</ul>
			{/if}
		</section>
	{:else if tab === 'files'}
		<div class="layout">
			<nav class="card flush folders" aria-label={t('fl.folders')}>
				<button type="button" class="folder" aria-current={at === '' && !searching ? 'true' : undefined} onclick={() => open('')}><Icon name="home" size={18} /><span class="grow">{t('fl.all')}</span></button>
				{#each tree(folders) as f (f.id)}
					<button type="button" class="folder" style:padding-inline-start="{14 + f.depth * 18}px" aria-current={at === f.id && !searching ? 'true' : undefined} onclick={() => open(f.id)}>
						<Icon name="folder" size={18} /><span class="grow ellipsis" dir="auto">{f.name}</span>
						{#if f.managed_archive && !f.parent_id}
							<span class="badge info"><bdi>{t('fl.managed')}</bdi></span>
						{:else}
							{#if f.area || f.members.length}<span title={t('fl.restricted')}><Icon name="lock" size={14} /></span>{/if}
							{#if f.retention_years}<span title={t('fl.kept_years', { n: f.retention_years })}><Icon name="clock" size={14} /></span>{/if}
						{/if}
					</button>
				{/each}
				<hr class="divider" />
				<button type="button" class="folder" aria-current={at === 'records' && !searching ? 'true' : undefined} onclick={() => open('records')}><Icon name="link" size={18} /><span class="grow">{t('fl.from_records')}</span></button>
			</nav>

			<section class="main stack">
				<div class="card stack tight search">
					<div class="row nowrap">
						<label class="grow searchbox">
							<Icon name="search" size={18} />
							<input type="search" bind:value={q} placeholder={t('fl.search')} aria-label={t('fl.search')} />
						</label>
						<button class="btn sm ghost" aria-label={t('fl.filters')} aria-expanded={filtersOpen} onclick={() => (filtersOpen = !filtersOpen)}><Icon name="sliders" size={16} /><span class="txt">{t('fl.filters')}</span></button>
					</div>
					{#if allTags.length}
						<div class="row tags">
							{#each allTags.slice(0, 12) as x (x)}
								<button type="button" class="tag" aria-pressed={tag === x} onclick={() => (tag = tag === x ? '' : x)}><bdi>#{x}</bdi></button>
							{/each}
						</div>
					{/if}
					{#if filtersOpen}
						<div class="grid c4 filters">
							<label class="stack tight small">{t('fl.linked')}
								<select bind:value={linked}>
									<option value="">{t('fl.any_record')}</option>
									{#each LINK_KINDS.filter((k) => seesLink(k, level, isAdmin())) as k (k)}<option value={k}>{tc('fl.kind', k)}</option>{/each}
								</select>
							</label>
							<label class="stack tight small">{t('fl.from')}<input type="date" bind:value={from} /></label>
							<label class="stack tight small">{t('fl.to')}<input type="date" bind:value={to} /></label>
							<label class="row small check"><input type="checkbox" bind:checked={archived} />{t('fl.show_archived')}</label>
						</div>
					{/if}
				</div>

				{#if at === 'records' && !searching}
					<div class="card flush">
						<p class="small muted pad">{t('fl.from_records_hint')}</p>
						{#if !attachments}
							<div class="stack pad">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 48px"></div>{/each}</div>
						{:else if !attachments.length}
							<div class="empty"><h3>{t('fl.empty')}</h3></div>
						{:else}
							<ul class="list">
								{#each attachments as a (a.source + a.id)}
									<li>
										<button type="button" class="list-item item" onclick={() => view(a)}>
											<span class="ico" aria-hidden="true"><Icon name={sourceIcon[a.source]} /></span>
											<span class="grow stack tight">
												<span class="strong ellipsis" dir="auto">{a.source === 'employee_document' && a.kind ? `${tc('hrdoc', a.kind)} · ${a.name.split(' · ').slice(1).join(' · ')}` : a.name}</span>
												<span class="small muted">{tc('fl.source', a.source)} · {date(a.date)}</span>
											</span>
											<Icon name="chevron" size={18} />
										</button>
									</li>
								{/each}
							</ul>
						{/if}
					</div>
				{:else}
					{#if !searching}
						<div class="row between crumbs">
							<nav class="row" aria-label={t('fl.folders')}>
								<button type="button" class="crumb" onclick={() => open('')}>{t('fl.all')}</button>
								{#each crumbs as c (c.id)}<span class="muted" aria-hidden="true">/</span><button type="button" class="crumb" onclick={() => open(c.id)}>{c.name}</button>{/each}
							</nav>
							{#if here}
								<div class="row">
									{#if here.area || here.members.length}<span class="badge"><Icon name="lock" size={12} />{t('fl.restricted')}</span>{/if}
									{#if here.managed_archive}<span class="badge info"><bdi>{t('fl.managed')}</bdi></span>{/if}
									{#if here.keep_years}<span class="badge info"><Icon name="clock" size={12} />{t('fl.kept_years', { n: here.keep_years })}</span>{/if}
									{#if here.can_write && canWrite('files')}
										<button class="btn sm ghost" aria-label={t('fl.share_folder')} onclick={() => (shareOpen = true)}><Icon name="link" size={16} /><span class="txt">{t('fl.share_folder')}</span></button>
										<button class="btn sm ghost icon" aria-label={t('fl.edit_folder')} onclick={() => editFolder(here!)}><Icon name="settings" size={16} /></button>
										{#if !here.managed_archive}<button class="btn sm ghost icon" aria-label={t('fl.delete_folder')} onclick={() => deleteFolder(here!)}><Icon name="trash" size={16} /></button>{/if}
									{/if}
								</div>
							{/if}
						</div>
					{/if}

					{#if writable && !searching}
						<div
							class="card drop"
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
								upload([...(e.dataTransfer?.files ?? [])]);
							}}
						>
							<Icon name="upload" size={24} />
							<p>{t('fl.drop')}</p>
							<label class="btn primary sm"><Icon name="upload" size={16} />{t('fl.choose')}<input class="sr-only" type="file" multiple accept={ACCEPT} onchange={pick} /></label>
							<p class="small muted">{t('fl.drop_hint')}</p>
							<label class="stack tight">
								<span class="small">{t('fl.expires_on')}</span>
								<input type="date" bind:value={expiresOn} />
							</label>
						</div>
						<CustomFields {cid} record="file" bind:values={uploadFields} errors={uploadErrors} fresh idp="up-cf" />
						{#if held.length}
							<div class="card row between" role="status">
								<span class="small">{t('fl.held', { n: held.length })}</span>
								<button class="btn sm primary" disabled={active > 0} onclick={() => upload(held.splice(0))}><Icon name="upload" size={16} />{t('fl.upload_held')}</button>
							</div>
						{/if}
						{#if jobs.length}
							<div class="card stack tight" aria-live="polite">
								{#if active}<p class="small strong">{t('fl.progress', { done: jobs.length - active, total: jobs.length })}</p>{/if}
								{#each jobs as j, i (i)}
									<div class="row between small"><span class="ellipsis" dir="auto">{j.name}</span><span class={j.state === 'error' ? 'err' : 'muted'}>{j.state === 'error' ? j.error : tc('fl.job', j.state)}</span></div>
								{/each}
								{#if !active}<button class="btn sm ghost" onclick={() => (jobs = [])}>{t('fl.clear')}</button>{/if}
							</div>
						{/if}
					{/if}

					<div class="card flush" aria-live="polite">
						{#if !files}
							<div class="stack pad">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 52px"></div>{/each}</div>
						{:else if !files.length && (searching || !children.length)}
							<div class="empty">
								<h3>{searching ? t('fl.no_results') : t('fl.empty')}</h3>
								<p>{searching ? t('fl.no_results_sub') : t('fl.empty_sub')}</p>
							</div>
						{:else}
							<ul class="list">
								{#if !searching}
									{#each children as c (c.id)}
										<li>
											<button type="button" class="list-item item" onclick={() => open(c.id)}>
												<span class="ico folder-ico" aria-hidden="true"><Icon name="folder" /></span>
												<span class="grow stack tight">
													<span class="strong ellipsis" dir="auto">{c.name}</span>
													<span class="row badges">
														{#if c.area || c.members.length}<span class="badge"><Icon name="lock" size={12} />{t('fl.restricted')}</span>{/if}
														{#if c.managed_archive}<span class="badge info"><bdi>{t('fl.managed')}</bdi></span>{/if}
														{#if c.keep_years}<span class="badge info">{t('fl.kept_years', { n: c.keep_years })}</span>{/if}
													</span>
												</span>
												<Icon name="chevron" size={18} />
											</button>
										</li>
									{/each}
								{/if}
								{#each files as f (f.id)}
									<li>
										<button type="button" class="list-item item" onclick={() => show(f.id)}>
											<span class="ico {kindOf(f.mime)}" aria-hidden="true"><Icon name={icon[kindOf(f.mime)]} /></span>
											<span class="grow stack tight">
												<span class="strong ellipsis" dir="auto">{f.name}</span>
												<span class="small muted">{#if searching && f.folder}<bdi>{f.folder}</bdi>{' · '}{/if}<bdi>{size(f.size)}</bdi>{' · '}<bdi>{date(f.date ?? f.updated_at)}</bdi>{#if f.versions > 1}{' · '}{t('fl.versions_n', { n: f.versions })}{/if}</span>
												{#if f.tags.length || f.links.length || f.archived}
													<span class="row badges">
														{#if f.archived}<span class="badge">{t('fl.archived')}</span>{/if}
														{#each f.tags as x (x)}<span class="badge accent"><bdi>#{x}</bdi></span>{/each}
														{#each f.links.slice(0, 3) as l (l.kind + l.id)}<span class="badge"><Icon name="link" size={12} />{l.label}</span>{/each}
													</span>
												{/if}
											</span>
											<Icon name="chevron" size={18} />
										</button>
									</li>
								{/each}
							</ul>
						{/if}
					</div>
				{/if}
			</section>
		</div>
	{:else if tab === 'requests'}
		<section class="stack">
			{#if forMe.length}
				<div class="card stack tight">
					<h2 class="h3">{t('fl.for_you')}</h2>
					<ul class="list">
						{#each forMe as l (l.id)}
							<li class="row between">
								<span class="stack tight grow"><span class="strong">{l.title}</span>{#if l.due_date}<span class="small muted">{t('fl.due_on', { date: date(l.due_date) })} · {t('fl.by', { name: l.requested_by })}</span>{/if}</span>
								<a class="btn sm primary" href={l.url} target="_blank" rel="noopener"><Icon name="upload" size={16} />{t('fl.upload_now')}</a>
							</li>
						{/each}
					</ul>
				</div>
			{/if}
			<div class="card flush">
				{#if !links}
					<div class="stack pad">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 56px"></div>{/each}</div>
				{:else if !requests.length}
					<div class="empty">
						<h3>{t('fl.req_empty')}</h3>
						<p>{t('fl.req_empty_sub')}</p>
						{#if canWrite('files')}<button class="btn primary" onclick={() => (requestOpen = true)}><Icon name="inbox" size={18} />{t('fl.request')}</button>{/if}
					</div>
				{:else}
					<ul class="list">
						{#each requests as l (l.id)}
							{@const s = stateOf(l)}
							<li class="list-item">
								<span class="ico" aria-hidden="true"><Icon name="inbox" /></span>
								<span class="grow stack tight">
									<span class="strong ellipsis" dir="auto">{l.title}</span>
									<span class="small muted">{l.recipient}{#if l.email}{' · '}<bdi>{l.email}</bdi>{/if}{#if l.due_date}{' · '}{t('fl.due_on', { date: date(l.due_date) })}{/if}{' · '}{folderName(l.folder_id)}</span>
									<span class="row badges">
										<span class="badge {tone[s]}">{tc('fl.state', s)}</span>
										{#if l.uses}<span class="badge">{t('fl.uploads_n', { n: l.uses })}</span>{/if}
										<span class="small muted">{t('fl.by', { name: l.requested_by })} · {dateTime(l.created_at)}</span>
									</span>
								</span>
								{#if !l.revoked && !l.expired}
									{#if l.url}<button class="btn sm icon ghost" aria-label={t('fl.copy')} onclick={() => copy(l.url)}><Icon name="copy" size={16} /></button>{/if}
									{#if l.can_write}<button class="btn sm ghost" onclick={() => revoke(l)}>{t('fl.revoke')}</button>{/if}
								{/if}
							</li>
						{/each}
					</ul>
				{/if}
			</div>
		</section>
	{:else}
		<div class="card flush">
			{#if !links}
				<div class="stack pad">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 56px"></div>{/each}</div>
			{:else if !shared.length}
				<div class="empty">
					<h3>{t('fl.links_empty')}</h3>
					<p>{t('fl.links_empty_sub')}</p>
				</div>
			{:else}
				<ul class="list">
					{#each shared as l (l.id)}
						{@const s = stateOf(l)}
						<li class="list-item">
							<span class="ico" aria-hidden="true"><Icon name={l.kind === 'signature' ? 'pen' : l.folder_id ? 'folder' : 'link'} /></span>
							<span class="grow stack tight">
								{#if l.file_id}<button type="button" class="linkish strong ellipsis" dir="auto" onclick={() => show(l.file_id!)}>{l.file_name}</button>{:else}<span class="strong ellipsis" dir="auto">{folderName(l.folder_id)}</span>{/if}
								<span class="row badges">
									<span class="badge">{l.kind === 'signature' ? t('fl.kind_signature') : l.folder_id ? t('fl.kind_folder') : t('fl.kind_share')}</span>
									<span class="badge {tone[s]}">{tc('fl.state', s)}</span>
									{#if l.has_password}<span class="badge"><Icon name="lock" size={12} />{t('fl.protected')}</span>{/if}
								</span>
								<span class="small muted">
									{#if l.kind === 'signature'}{l.recipient}{#if l.evidence}{' · '}{t('fl.signed_by', { name: signedBy(l.evidence).name, date: dateTime(signedBy(l.evidence).at) })}{/if}{:else}{t('fl.downloads', { n: l.uses })}{/if}{#if l.expires_at && (s === 'active' || s === 'open' || s === 'expired')}{' · '}{t('fl.expires', { date: date(l.expires_at) })}{/if}{' · '}{t('fl.by', { name: l.requested_by })}
								</span>
							</span>
							{#if live(l)}
								{#if l.url}<button class="btn sm icon ghost" aria-label={t('fl.copy')} onclick={() => copy(l.url)}><Icon name="copy" size={16} /></button>{/if}
								{#if l.can_write}<button class="btn sm ghost" onclick={() => revoke(l)}>{t('fl.revoke')}</button>{/if}
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</div>
	{/if}
</div>

<Modal bind:open={detailOpen} title={t('fl.details')} wide onclose={() => (detailId = null)}>
	{#if detailId}
		{#key detailId}<FileDetail {cid} id={detailId} {folders} onchange={changed} ondeleted={deleted} />{/key}
	{/if}
</Modal>

<Modal bind:open={folderOpen} title={editing ? t('fl.edit_folder') : t('fl.new_folder')}>
	{#key `${editing?.id} ${editing?.updated_at}`}<FolderForm {cid} folder={editing} {folders} parent={here?.id ?? null} {members} onsaved={folderSaved} onreload={async () => (await loadFolders(), (editing = present(folders, editing!.id)))} />{/key}
</Modal>

<Modal bind:open={shareOpen} title={t('fl.share_folder')}>
	{#if here}{#key here.id}<ShareForm path="{api}/folders/{here.id}/share" intro={t('fl.share_folder_intro', { name: here.name })} onmade={() => (links = null)} />{/key}{/if}
</Modal>

<Modal bind:open={requestOpen} title={t('fl.request')}>
	{#if requestOpen}<RequestForm {cid} {folders} {members} folderId={here?.id ?? null} onmade={() => (links = null)} />{/if}
</Modal>

<Modal open={!!viewing} title={viewing?.name ?? ''} wide onclose={() => (viewing = null)}>
	{#if viewing}
		<div class="stack">
			{#if viewUrl && viewing.mime.startsWith('image/')}
				<img class="viewer" src={viewUrl} alt={viewing.name} />
			{:else if viewUrl && previewable(viewing.mime)}
				<iframe class="viewer" src={viewUrl} title={viewing.name}></iframe>
			{:else if viewUrl}
				<a class="btn" href={viewUrl} download={viewing.name}><Icon name="download" size={18} />{t('fl.download')}</a>
			{/if}
			<div class="row end"><a class="btn" href={viewing.record}><Icon name="arrow" size={18} />{t('fl.open_record')}</a></div>
		</div>
	{/if}
</Modal>

<style>
	.layout {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: var(--s2);
		align-items: start;
	}
	@media (min-width: 900px) {
		.layout {
			grid-template-columns: 260px minmax(0, 1fr);
		}
		.folders {
			position: sticky;
			top: 96px;
		}
	}
	.folders {
		display: flex;
		flex-direction: column;
		padding: 8px;
		gap: 2px;
		max-height: calc(100dvh - 140px);
		overflow-y: auto;
	}
	@media (max-width: 899px) {
		.folders {
			flex-direction: row;
			overflow-x: auto;
			max-height: none;
		}
		.folders .folder {
			flex: none;
			padding-inline-start: 14px !important;
		}
		.folders .divider {
			display: none;
		}
	}
	.folder {
		display: flex;
		align-items: center;
		gap: 10px;
		min-height: 42px;
		padding: 0 14px;
		border: 0;
		border-radius: 12px;
		background: none;
		color: var(--text);
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.folder:hover {
		background: var(--surface-2);
	}
	.folder[aria-current='true'] {
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 600;
	}
	.divider {
		margin: 6px 0;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		min-width: 0;
	}
	.searchbox {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 0 14px;
		min-height: 44px;
		border: 1px solid var(--border);
		border-radius: 999px;
		background: var(--surface);
		color: var(--muted);
	}
	.searchbox input {
		flex: 1;
		min-width: 0;
		border: 0;
		outline: 0;
		background: none;
		color: var(--text);
		font: inherit;
	}
	.nowrap {
		flex-wrap: nowrap;
	}
	.tags {
		gap: 6px;
	}
	.tag {
		padding: 4px 10px;
		border-radius: 999px;
		border: 1px solid var(--border);
		background: var(--surface);
		color: var(--muted);
		font: inherit;
		font-size: 0.82rem;
		cursor: pointer;
	}
	.tag[aria-pressed='true'] {
		border-color: var(--accent);
		background: var(--accent-soft);
		color: var(--accent);
	}
	.filters select,
	.filters input[type='date'] {
		min-height: 40px;
		border-radius: var(--radius-sm);
		border: 1px solid var(--border);
		background: var(--surface);
		color: var(--text);
		padding: 0 10px;
	}
	.check {
		gap: 8px;
		align-self: end;
		min-height: 40px;
	}
	.crumbs nav {
		gap: 6px;
	}
	.crumb,
	.linkish {
		border: 0;
		background: none;
		padding: 2px 4px;
		font: inherit;
		color: var(--accent);
		cursor: pointer;
		text-align: start;
	}
	.drop {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--s1);
		padding: var(--s3) var(--s2);
		text-align: center;
		border: 2px dashed var(--border);
		box-shadow: none;
		color: var(--muted);
	}
	.drop.dragging {
		border-color: var(--accent);
		background: var(--accent-soft);
	}
	label.btn {
		cursor: pointer;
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
	.ico {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		flex: none;
		border-radius: 12px;
		background: var(--surface-2);
		color: var(--muted);
	}
	.ico.pdf {
		color: var(--danger);
	}
	.ico.image {
		color: var(--info);
	}
	.ico.sheet {
		color: var(--ok);
	}
	.folder-ico {
		color: var(--accent);
		background: var(--accent-soft);
	}
	.badges {
		gap: 6px;
	}
	.pad {
		padding: var(--s2);
	}
	.err {
		color: var(--danger);
	}
	.h3 {
		font-size: 1.05rem;
	}
	.viewer {
		width: 100%;
		max-height: 72vh;
		min-height: 420px;
		object-fit: contain;
		border: 1px solid var(--border);
		border-radius: var(--radius);
		background: white;
	}
	@media (max-width: 640px) {
		.txt {
			display: none;
		}
	}
</style>
