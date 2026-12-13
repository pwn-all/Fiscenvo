<script lang="ts">
	// Tells whether a return file (VAT, Excise, Corporate Tax) is still exactly as it was exported (its seal, docs/TAX-FILING.md "Return files").
	import { post } from '#lib/api.ts';
	import { dataUrl } from '#lib/crm.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	type Result = { format: string; status: 'unchanged' | 'changed' | 'unknown_key' | 'unsigned' };
	let result = $state<(Result & { name: string }) | null>(null);
	let busy = $state(false);

	async function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		busy = true;
		result = null;
		try {
			const r = await post<Result>(`/api/companies/${cid}/filings/check-file`, { file: await dataUrl(file) });
			result = { ...r, name: file.name };
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}
	const tone = (s: Result['status']) => (s === 'unchanged' ? 'ok' : s === 'changed' ? 'danger' : 'warn');
</script>

<section class="card stack">
	<div class="stack tight">
		<div class="row"><Icon name="shield" size={22} /><h2>{t('rf.title')}</h2></div>
		<p class="small muted">{t('rf.sub')}</p>
	</div>
	<div class="row">
		<label class="btn" aria-disabled={busy}>
			<Icon name="upload" size={18} />{t('rf.pick')}
			<input class="sr-only" type="file" accept=".json,.csv,.xlsx,.xml,.pdf" onchange={pick} disabled={busy} />
		</label>
		{#if result}<span class="small">{result.name}</span>{/if}
	</div>
	{#if result}
		<div class="alert {tone(result.status)}" role="status" aria-live="polite">{tc('rf.status', result.status, { format: result.format.toUpperCase() })}</div>
	{/if}
</section>

<style>
	label.btn {
		cursor: pointer;
	}
</style>
