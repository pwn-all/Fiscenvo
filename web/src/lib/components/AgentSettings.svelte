<script lang="ts">
	// Settings → Email server: the autonomous assistant. An owner or admin switches it on (AI must be on)
	// with consent, so AI outreach campaigns can run while nobody is signed in. Off destroys its key and
	// rotates the company key.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import type { AgentStatus } from '#lib/outreach.ts';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let data = $state<AgentStatus | null>(null);
	let consent = $state(false);
	let consentErr = $state(false);
	let busy = $state(false);
	const url = $derived(`/api/companies/${cid}/outreach/agent`);

	onMount(async () => {
		try {
			data = await get<AgentStatus>(url);
		} catch (e) {
			toastError(e);
		}
	});

	async function set(enabled: boolean) {
		if (enabled && !consent) {
			consentErr = true;
			return;
		}
		if (!enabled && !(await ask({ title: t('out.agent_off_title'), body: t('out.agent_off_body'), confirm: t('out.agent_off'), danger: true }))) return;
		busy = true;
		try {
			data = await put<AgentStatus>(url, { enabled, consent: enabled && consent });
			consent = false;
			consentErr = false;
			toast(t(enabled ? 'out.agent_turned_on' : 'out.agent_turned_off'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

{#if data && (data.available || data.enabled)}
	<section class="card stack" aria-labelledby="agent-title">
		<div class="row between">
			<h2 id="agent-title">{t('out.agent_title')}</h2>
			<span class="badge {data.enabled ? 'ok' : ''}">{t(data.enabled ? 'aisc.on' : 'aisc.off')}</span>
		</div>
		<p class="muted">{t('out.agent_intro')}</p>
		{#if data.enabled}
			{#if data.enabled_by && data.enabled_at}
				<p class="small muted">{t('aisc.enabled_by', { name: data.enabled_by, date: date(data.enabled_at) })}</p>
			{/if}
			<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('out.agent_security')}</span></p>
			<div class="row end"><button type="button" class="btn danger" onclick={() => set(false)} disabled={busy}>{t('out.agent_off')}</button></div>
		{:else if !data.ai_enabled}
			<p class="small muted">{t('out.agent_need_ai')}</p>
		{:else}
			<label class="check consent">
				<input type="checkbox" bind:checked={consent} onchange={() => (consentErr = false)} aria-describedby={consentErr ? 'agent-err' : undefined} />
				<span>{t('out.agent_consent')}</span>
			</label>
			{#if consentErr}<span id="agent-err" class="err" role="alert">{t('aisc.consent_required')}</span>{/if}
			<div class="row end"><button type="button" class="btn primary" onclick={() => set(true)} disabled={busy}>{t('out.agent_on')}</button></div>
		{/if}
	</section>
{:else if data}
	<section class="card stack tight" aria-labelledby="agent-title">
		<h2 id="agent-title">{t('out.agent_title')}</h2>
		<p class="small muted">{t('out.agent_unavailable')}</p>
	</section>
{/if}

<style>
	h2 {
		font-size: 1.15rem;
	}
	.consent {
		align-items: flex-start;
	}
	.consent input {
		margin-block-start: 3px;
	}
	.note {
		gap: 8px;
		align-items: flex-start;
		flex-wrap: nowrap;
	}
	.note span {
		flex: 1;
		min-width: 0;
	}
</style>
