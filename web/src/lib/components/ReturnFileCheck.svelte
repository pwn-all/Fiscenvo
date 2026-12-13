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
		const files = [...(input.files ?? [])];
		input.value = '';
		// An FTA Audit File is checked with its `.seal` file, chosen with it.
		const sealFile = files.find((f) => f.name.toLowerCase().endsWith('.seal'));
		const file = files.find((f) => f !== sealFile);
		if (!file) return;
		busy = true;
		result = null;
		try {
			const body = { file: await dataUrl(file), seal: sealFile ? await sealFile.text() : undefined };
			const r = await post<Result>(`/api/companies/${cid}/filings/check-file`, body);
			result = { ...r, name: sealFile ? `${file.name} + ${sealFile.name}` : file.name };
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
			<input class="sr-only" type="file" accept=".json,.csv,.xlsx,.xml,.pdf,.seal" multiple onchange={pick} disabled={busy} />
		</label>
		{#if result}<span class="small">{result.name}</span>{/if}
	</div>
	{#if result}
		<div class="alert {tone(result.status)}" role="status" aria-live="polite">
			{result.format === 'faf' && result.status === 'unsigned' && !result.name.includes('.seal')
				? t('rf.faf_needs_seal')
				: tc('rf.status', result.status, { format: result.format === 'faf' ? 'FAF' : result.format.toUpperCase() })}
		</div>
	{/if}
</section>

<style>
	label.btn {
		cursor: pointer;
	}
</style>
