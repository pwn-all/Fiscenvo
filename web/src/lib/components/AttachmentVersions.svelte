<script lang="ts">
	// Every file a purchase has had (docs/FILES.md "Purchase files"): replaced or removed files stay, with their
	// SHA-256, who added them and when. Loaded when opened.
	import { get, getBlob } from '#lib/api.ts';
	import { dateTime } from '#lib/format.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import type { AttachmentVersion } from '#lib/types.ts';

	let { cid, id }: { cid: string; id: string } = $props();
	let versions = $state<AttachmentVersion[] | null>(null);
	const base = $derived(`/api/companies/${cid}/expenses/${id}/attachments`);

	async function load(e: Event) {
		if (!(e.currentTarget as HTMLDetailsElement).open) return;
		try {
			versions = await get<AttachmentVersion[]>(base);
		} catch (err) {
			toastError(err);
		}
	}

	async function open(v: AttachmentVersion) {
		try {
			const url = URL.createObjectURL(await getBlob(`${base}/${v.version}`));
			window.open(url, '_blank', 'noopener');
			setTimeout(() => URL.revokeObjectURL(url), 60_000);
		} catch (err) {
			toastError(err);
		}
	}
</script>

<details class="card versions" ontoggle={load}>
	<summary class="strong">{t('afv.title')}</summary>
	<div class="stack tight body">
		<p class="small muted">{t('afv.hint')}</p>
		{#if !versions}
			<div class="skeleton" style="height: 48px"></div>
		{:else}
			<ol class="list">
				{#each [...versions].reverse() as v (v.version)}
					<li class="row between wrap ver">
						<span class="stack tight">
							<span class="row tight wrap">
								<span class="strong">{t('afv.version', { n: v.version })}</span>
								{#if v.current}<span class="badge ok">{t('afv.current')}</span>{/if}
								{#if v.pages}<span class="badge">{t('afv.pages', { n: v.pages })}</span>{/if}
								<span class="small muted">{v.type}</span>
							</span>
							<span class="small muted">{t('afv.added', { name: v.added_by ?? t('afv.someone'), date: dateTime(v.added_at) })}</span>
							{#if v.removed_at}<span class="small muted">{t('afv.removed', { name: v.removed_by ?? t('afv.someone'), date: dateTime(v.removed_at) })}</span>{/if}
							<code class="small hash" dir="ltr">sha256 {v.sha256}</code>
						</span>
						<button type="button" class="btn sm ghost" onclick={() => open(v)}>{t('afv.open')}</button>
					</li>
				{/each}
			</ol>
		{/if}
	</div>
</details>

<style>
	.versions {
		margin-block-start: var(--s3);
	}
	summary {
		cursor: pointer;
	}
	.body {
		margin-block-start: var(--s2);
	}
	.ver {
		padding-block: 8px;
		gap: var(--s1);
	}
	.hash {
		overflow-wrap: anywhere;
		color: var(--muted);
	}
</style>
