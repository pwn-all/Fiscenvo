<script lang="ts">
	// The files of Files linked to one record (a contact, invoice, sales order, delivery note, expense, supplier,
	// employee, applicant, project, deal or contract): open them, or add one (uploaded to the top level of Files
	// and linked here). Hidden without access to Files and to every area of the record (`seesLink`).
	import { untrack } from 'svelte';
	import { downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { canWrite, errorText, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { ACCEPT, readDataUrl, seesLink, size, uploadProblem, type FileItem, type LinkKind } from '#lib/files.ts';
	import Icon from './Icon.svelte';

	let { cid, kind, id }: { cid: string; kind: LinkKind; id: string } = $props();

	let files = $state<FileItem[] | null>(null);
	let error = $state('');
	let busy = $state(false);
	const shown = $derived(seesLink(kind, level, isAdmin()));

	$effect(() => {
		const key = `${cid}/${kind}:${id}`;
		if (shown) untrack(() => load(key));
	});
	async function load(key = `${cid}/${kind}:${id}`) {
		try {
			const list = await get<FileItem[]>(`/api/companies/${cid}/files?link=${kind}:${id}`);
			if (key === `${cid}/${kind}:${id}`) files = list;
		} catch (e) {
			error = errorText(e);
		}
	}

	async function open(f: FileItem) {
		try {
			const blob = await getBlob(`/api/companies/${cid}/files/${f.id}/content`);
			if (f.mime === 'application/pdf' || f.mime.startsWith('image/')) {
				const url = URL.createObjectURL(blob);
				window.open(url, '_blank', 'noopener');
				setTimeout(() => URL.revokeObjectURL(url), 60_000);
			} else downloadBlob(blob, f.name);
		} catch (e) {
			toastError(e);
		}
	}

	async function add(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const list = [...(input.files ?? [])];
		input.value = '';
		busy = true;
		for (const f of list) {
			const problem = uploadProblem(f.name, f.size);
			if (problem) {
				toast(`${f.name}: ${tc('v', problem)}`, 'err');
				continue;
			}
			try {
				await post(`/api/companies/${cid}/files`, { filename: f.name, file: await readDataUrl(f), links: [{ kind, id }] });
				toast(t('fl.attached', { name: f.name }));
			} catch (err) {
				toastError(err);
			}
		}
		busy = false;
		load();
	}
</script>

{#if shown}
	<section class="card stack tight linked">
		<div class="row between">
			<h2 class="title"><Icon name="folder" size={20} />{t('fl.card')}</h2>
			{#if canWrite('files')}
				<label class="btn sm" aria-disabled={busy}><Icon name="upload" size={16} />{t('fl.attach')}<input class="sr-only" type="file" multiple accept={ACCEPT} onchange={add} disabled={busy} /></label>
			{/if}
		</div>
		{#if error}
			<p class="small err" role="alert">{error}</p>
		{:else if !files}
			<div class="skeleton" style="height: 40px"></div>
		{:else if !files.length}
			<p class="small muted">{t('fl.card_empty')}</p>
		{:else}
			<ul class="list">
				{#each files as f (f.id)}
					<li class="row between">
						<button type="button" class="name" onclick={() => open(f)}><Icon name="file" size={16} /><span>{f.name}</span></button>
						<span class="row small muted">{size(f.size)} · {date(f.date ?? f.updated_at)}<a class="btn sm icon ghost" href="/c/{cid}/files?file={f.id}" aria-label="{t('fl.open_in_files')}: {f.name}"><Icon name="arrow" size={16} /></a></span>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
{/if}

<style>
	.title {
		display: flex;
		align-items: center;
		gap: 8px;
		font-size: 1.1rem;
		margin: 0;
	}
	.list {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.list li {
		padding: 8px 0;
		border-block-end: 1px solid var(--border);
		gap: var(--s1);
	}
	.name {
		display: inline-flex;
		align-items: center;
		gap: 8px;
		border: 0;
		background: none;
		padding: 0;
		font: inherit;
		color: var(--accent);
		cursor: pointer;
		text-align: start;
		overflow-wrap: anywhere;
	}
	label.btn {
		cursor: pointer;
	}
	.err {
		color: var(--danger);
	}
</style>
