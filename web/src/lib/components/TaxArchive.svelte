<script lang="ts">
	// Tax → Archive: the audit files, return files and audit trails kept at filing and at closing (docs/FILES.md "Tax
	// archive"), and how the configuration stands against the FTA's software requirements.
	import { onMount } from 'svelte';
	import { get } from '#lib/api.ts';
	import { ARCHIVE_YEARS } from '#lib/files.ts';
	import { isAdmin, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import Icon from './Icon.svelte';

	type FileItem = { id: string; name: string; size: number; versions: number };
	type Archive = { folder_id: string; retention_years: number | null; periods: { folder_id: string; name: string; files: FileItem[] }[] } | null;
	type Readiness = { items: { key: string; ok: boolean; href: string }[]; conforming: boolean; build: { product: string } };
	let { cid }: { cid: string } = $props();
	let archive = $state<Archive | undefined>(undefined);
	let ready = $state<Readiness | null>(null);
	onMount(async () => {
		archive = await get<Archive>(`/api/companies/${cid}/filings/archive`).catch((e) => {
			toastError(e);
			return null;
		});
		if (isAdmin()) ready = await get<Readiness>(`/api/companies/${cid}/certification`).catch(() => null);
	});
</script>

<section class="card stack">
	<div class="row between wrap">
		<div class="stack tight grow">
			<h2>{t('arc.title')}</h2>
			<p class="small muted">{t('arc.hint', { years: archive?.retention_years ?? ARCHIVE_YEARS })}</p>
		</div>
		{#if archive}<a class="btn" href="/c/{cid}/files?folder={archive.folder_id}"><Icon name="folder" size={18} />{t('arc.open_files')}</a>{/if}
	</div>
	{#if archive === undefined}
		<div class="skeleton" style="height: 80px"></div>
	{:else if !archive?.periods.length}
		<p class="muted">{t('arc.none')}</p>
	{:else}
		<ul class="list periods">
			{#each archive.periods as p (p.folder_id)}
				<li class="stack tight">
					<span class="strong">{p.name}</span>
					<ul class="files">
						{#each p.files as f (f.id)}
							<li><a href="/c/{cid}/files?folder={p.folder_id}&file={f.id}" dir="ltr">{f.name}</a></li>
						{/each}
					</ul>
				</li>
			{/each}
		</ul>
	{/if}
</section>

{#if ready}
	<section class="card stack">
		<div class="row between wrap">
			<div class="stack tight grow">
				<h2>{t('cert.title')}</h2>
				<p class="small muted">{t('cert.hint')} <span dir="ltr">{ready.build.product}</span></p>
			</div>
			<span class="badge {ready.conforming ? 'ok' : 'warn'}">{ready.conforming ? t('cert.conforming') : t('cert.not_conforming')}</span>
		</div>
		<ul class="list">
			{#each ready.items as i (i.key)}
				<li class="row between item">
					<span class="row tight-gap"><span class="mark" class:ok={i.ok} aria-hidden="true"><Icon name={i.ok ? 'check' : 'alert'} size={16} /></span>{tc('cert', i.key)}</span>
					{#if i.ok}<span class="badge ok">{t('cert.ok')}</span>{:else}<a class="btn sm" href={i.href}>{t('cert.not')}</a>{/if}
				</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	.periods > li {
		padding-block: var(--s1);
		border-block-end: 1px solid var(--border);
	}
	.files {
		margin: 0;
		padding-inline-start: var(--s3);
		font-size: 0.9rem;
		overflow-wrap: anywhere;
	}
	.item {
		padding-block: 6px;
		gap: var(--s2);
	}
	.tight-gap {
		gap: 8px;
		align-items: center;
	}
	.mark {
		color: var(--warn);
		display: inline-flex;
	}
	.mark.ok {
		color: var(--ok);
	}
	.wrap {
		flex-wrap: wrap;
		gap: var(--s2);
	}
</style>
