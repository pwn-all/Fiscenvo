<script lang="ts">
	// Settings → AI: what the in-app assistant may do with critical actions.
	import { get, put } from '#lib/api.ts';
	import { isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import Picker from './Picker.svelte';

	// `plain`: inside a setup step, which has its own heading.
	let { cid, plain = false }: { cid: string; plain?: boolean } = $props();

	type Autonomy = 'prepare' | 'ask' | 'auto';
	const MODES: Autonomy[] = ['prepare', 'ask', 'auto'];
	let value = $state<Autonomy | null>(null);
	const opts = $derived(MODES.map((m) => ({ value: m, label: t(`intg.autonomy.${m}`), hint: t(`intg.autonomy_hint.${m}`) })));

	$effect(() => {
		get<{ autonomy: Autonomy }>(`/api/companies/${cid}/ai/autonomy`).then((r) => (value = r.autonomy), toastError);
	});

	async function choose(v: string) {
		const mode = v as Autonomy;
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

<section class="stack" class:card={!plain}>
	<div class="stack tight">
		{#if !plain}<h2>{t('intg.autonomy')}</h2>{/if}
		<p class="small muted">{t('intg.autonomy_intro')}</p>
	</div>
	{#if value}
		<Picker id="ai-autonomy" label={t('intg.autonomy')} {value} options={opts} disabled={!isAdmin()} onchange={choose} />
		{#if value === 'auto'}<div class="alert warn" role="status">{t('aiset.auto_warning')}</div>{/if}
	{:else}
		<div class="skeleton" style="height: 120px"></div>
	{/if}
</section>
