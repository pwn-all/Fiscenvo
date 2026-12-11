<script lang="ts">
	// Settings → AI, step 1: the company's AI switch. Switching on is an owner's or admin's decision with
	// an explicit responsibility consent; switching off cuts every AI app and token off this company.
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

	async function flip() {
		const enabled = !value.ai_enabled;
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

<div class="stack">
	<div class="toggle-row">
		<div class="grow stack tight">
			<span id="aisc-label" class="strong">{t('aisc.title')}</span>
			<span class="small muted">{value.ai_enabled ? t('aisc.on_intro') : t('aisc.off_intro')}</span>
		</div>
		<button
			type="button"
			role="switch"
			class="switch"
			aria-checked={value.ai_enabled}
			aria-labelledby="aisc-label"
			aria-describedby={consentErr ? 'aisc-err' : undefined}
			disabled={busy || !isAdmin()}
			onclick={flip}
		>
			<span class="knob"></span>
		</button>
	</div>
	{#if value.ai_enabled}
		{#if value.ai_enabled_by && value.ai_enabled_at}
			<p class="small muted">{t('aisc.enabled_by', { name: value.ai_enabled_by, date: date(value.ai_enabled_at) })}</p>
		{/if}
	{:else if isAdmin()}
		<label class="check consent">
			<input type="checkbox" bind:checked={consent} onchange={() => (consentErr = false)} />
			<span>{t('aisc.consent')}</span>
		</label>
		{#if consentErr}<span id="aisc-err" class="err" role="alert">{t('aisc.consent_required')}</span>{/if}
	{:else}
		<p class="small muted">{t('aisc.admin_only')}</p>
	{/if}
</div>

<style>
	.toggle-row {
		display: flex;
		align-items: center;
		gap: var(--s2);
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.strong {
		font-weight: 600;
	}
	.switch {
		position: relative;
		flex: none;
		width: 52px;
		height: 30px;
		padding: 0;
		border: 0;
		border-radius: 999px;
		background: var(--faint);
		cursor: pointer;
		transition: background 0.2s var(--ease);
	}
	.switch[aria-checked='true'] {
		background: var(--accent);
	}
	.switch:focus-visible {
		outline: none;
		box-shadow: 0 0 0 4px var(--accent-soft);
	}
	.switch:disabled {
		opacity: 0.6;
		cursor: default;
	}
	.knob {
		position: absolute;
		top: 3px;
		inset-inline-start: 3px;
		width: 24px;
		height: 24px;
		border-radius: 50%;
		background: #fff;
		box-shadow: 0 1px 3px rgb(0 0 0 / 0.25);
		transition: inset-inline-start 0.2s var(--ease);
	}
	.switch[aria-checked='true'] .knob {
		inset-inline-start: 25px;
	}
	@media (prefers-reduced-motion: reduce) {
		.switch,
		.knob {
			transition: none;
		}
	}
	.consent {
		align-items: flex-start;
	}
	.consent input {
		margin-block-start: 3px;
	}
</style>
