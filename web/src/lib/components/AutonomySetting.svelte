<script lang="ts">
	// Settings → AI assistant: what the in-app assistant may do with critical actions.
	import { get, put } from '#lib/api.ts';
	import { isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';

	let { cid }: { cid: string } = $props();

	type Autonomy = 'prepare' | 'ask' | 'auto';
	const MODES: Autonomy[] = ['prepare', 'ask', 'auto'];
	let value = $state<Autonomy | null>(null);

	$effect(() => {
		get<{ autonomy: Autonomy }>(`/api/companies/${cid}/ai/autonomy`).then((r) => (value = r.autonomy), toastError);
	});

	async function choose(mode: Autonomy) {
		const previous = value;
		value = mode;
		try {
			await put(`/api/companies/${cid}/ai/autonomy`, { autonomy: mode });
			toast(t('intg.autonomy_saved'));
		} catch (e) {
			value = previous;
			toastError(e);
		}
	}
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('intg.autonomy')}</h2>
		<p class="small muted">{t('intg.autonomy_intro')}</p>
	</div>
	{#if value}
		<fieldset class="stack tight" disabled={!isAdmin()}>
			<legend class="sr-only">{t('intg.autonomy')}</legend>
			{#each MODES as m (m)}
				<label class="check mode">
					<input type="radio" name="ai-autonomy" value={m} checked={value === m} onchange={() => choose(m)} />
					<span class="stack hint"><span>{t(`intg.autonomy.${m}`)}</span><span class="small muted">{t(`intg.autonomy_hint.${m}`)}</span></span>
				</label>
			{/each}
		</fieldset>
		{#if value === 'auto'}<div class="alert warn" role="status">{t('intg.autonomy_hint.auto')}</div>{/if}
	{:else}
		<div class="skeleton" style="height: 120px"></div>
	{/if}
</section>

<style>
	section {
		margin-block-start: var(--s3);
	}
	.mode {
		align-items: flex-start;
		padding-block: 6px;
	}
	.mode input {
		margin-block-start: 2px;
	}
	.hint {
		gap: 2px;
	}
</style>
