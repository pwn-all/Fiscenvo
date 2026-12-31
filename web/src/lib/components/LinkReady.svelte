<script lang="ts">
	// A public link just made (a share, a signature request, a document request): the link to copy, and whether it
	// was emailed.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { toast } from '#lib/state.svelte.ts';
	import Icon from './Icon.svelte';

	let { url, emailed, email }: { url: string; emailed?: boolean; email?: string | null } = $props();

	async function copy() {
		await navigator.clipboard.writeText(url);
		toast(t('fl.copied'));
	}
</script>

<div class="stack tight ready" role="status">
	<span class="row strong"><Icon name="check" size={18} />{t('fl.link_ready')}</span>
	<div class="row nowrap">
		<input class="grow mono" readonly value={url} aria-label={t('fl.link_ready')} onfocus={(e) => e.currentTarget.select()} dir="ltr" />
		<button type="button" class="btn sm" onclick={copy}><Icon name="copy" size={16} />{t('fl.copy')}</button>
	</div>
	{#if emailed && email}<p class="small muted">{t('fl.emailed', { email })}</p>{:else if emailed === false}<p class="small muted">{t('fl.not_emailed')}</p>{/if}
	<p class="small muted">{t('fl.link_note')}</p>
</div>

<style>
	.ready {
		padding: var(--s2);
		border-radius: var(--radius);
		border: 1px solid var(--ok, var(--border));
	}
	.nowrap {
		flex-wrap: nowrap;
	}
	input {
		min-width: 0;
		font-size: 0.82rem;
	}
</style>
