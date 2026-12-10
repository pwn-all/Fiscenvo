<script lang="ts">
	// Settings → AI assistant: the company's AI switch. Switching on is an owner's or admin's decision
	// with an explicit responsibility consent; switching off cuts every AI app and token off this company.
	import { put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { isAdmin, loadMe, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import type { AiSwitch } from '#lib/types.ts';

	let { cid, value, onchange }: { cid: string; value: AiSwitch; onchange: (v: AiSwitch) => void } = $props();

	let consent = $state(false);
	let consentErr = $state(false);
	let busy = $state(false);

	async function set(enabled: boolean) {
		if (enabled && !consent) {
			consentErr = true;
			return;
		}
		if (!enabled && !(await ask({ title: t('aisc.off_title'), body: t('aisc.off_body'), confirm: t('aisc.turn_off'), danger: true }))) return;
		busy = true;
		try {
			const v = await put<AiSwitch>(`/api/companies/${cid}/ai/enabled`, { enabled, consent: enabled && consent });
			consent = false;
			consentErr = false;
			onchange(v);
			toast(t(enabled ? 'aisc.turned_on' : 'aisc.turned_off'));
			loadMe().catch(() => {}); // the company list carries the flag too
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card stack" aria-labelledby="aisc-title">
	<div class="row between">
		<h2 id="aisc-title">{t('aisc.title')}</h2>
		<span class="badge {value.ai_enabled ? 'ok' : ''}">{t(value.ai_enabled ? 'aisc.on' : 'aisc.off')}</span>
	</div>
	{#if value.ai_enabled}
		<p class="muted">{t('aisc.on_intro')}</p>
		{#if value.ai_enabled_by && value.ai_enabled_at}
			<p class="small muted">{t('aisc.enabled_by', { name: value.ai_enabled_by, date: date(value.ai_enabled_at) })}</p>
		{/if}
		{#if isAdmin()}
			<div class="row end"><button type="button" class="btn danger" onclick={() => set(false)} disabled={busy}>{t('aisc.turn_off')}</button></div>
		{/if}
	{:else}
		<p class="muted">{t('aisc.off_intro')}</p>
		{#if isAdmin()}
			<label class="check consent">
				<input type="checkbox" bind:checked={consent} onchange={() => (consentErr = false)} aria-describedby={consentErr ? 'aisc-err' : undefined} />
				<span>{t('aisc.consent')}</span>
			</label>
			{#if consentErr}<span id="aisc-err" class="err" role="alert">{t('aisc.consent_required')}</span>{/if}
			<div class="row end"><button type="button" class="btn primary" onclick={() => set(true)} disabled={busy}>{t('aisc.turn_on')}</button></div>
		{:else}
			<p class="small muted">{t('aisc.admin_only')}</p>
		{/if}
	{/if}
</section>

<style>
	.consent {
		align-items: flex-start;
	}
	.consent input {
		margin-block-start: 3px;
	}
</style>
