<script lang="ts">
	// Settings → AI, step by step: 1 switch AI on, 2 provider, model and key (checked with the provider),
	// 3 voice, 4 what the assistant may do. A refused key (expired, revoked, out of credit) shows on top.
	import { slide } from 'svelte/transition';
	import { get, post, put } from '#lib/api.ts';
	import { allowed, fieldErrors, isAdmin, residency, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { AI_DEFAULT_MODELS, AI_PROVIDERS, type AiModel, type AiSettings } from '#lib/types.ts';
	import type { VoiceInfo } from '#lib/voice.ts';
	import AiSwitch from './AiSwitch.svelte';
	import AutonomySetting from './AutonomySetting.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';
	import Stepper from './Stepper.svelte';
	import VoiceSettings from './VoiceSettings.svelte';

	type Provider = AiSettings['provider'];
	type Check = { ok: boolean; problem?: 'key_rejected' | 'no_credit' | 'error'; message?: string; model?: string; balance?: { currency: string; amount: string; available: boolean } | null };
	type Ai = AiSettings & { voice?: VoiceInfo; key_alert?: { kind: 'key_rejected' | 'no_credit'; at: string } | null };

	let { cid }: { cid: string } = $props();
	const url = $derived(`/api/companies/${cid}/ai`);
	let ai = $state<Ai | null>(null);
	let aiKey = $state('');
	let voiceKey = $state('');
	let errs = $state<Record<string, string>>({});
	let step = $state(1);
	let busy = $state<'' | 'save' | 'check'>('');
	let checked = $state<Check | null>(null);
	// The saved key's check (with its saved model), shown with the alert: the form may hold other settings.
	let savedCheck = $state<Check | null>(null);
	let saveAnyway = $state(false);
	// The provider the stored key belongs to (the form's provider differs until saved).
	let savedProvider = $state<Provider | null>(null);
	const keyStored = $derived(!!ai?.has_api_key && savedProvider === ai.provider);

	const OTHER = '__other__';
	let modelSel = $state('');
	const STEPS = ['aiset.step_on', 'aiset.step_provider', 'aiset.step_voice', 'aiset.step_rights'] as const;
	// Low enough to top up before the receipts of a busy week stop.
	const LOW_BALANCE = 2;

	const configured = $derived(!!ai && ai.provider !== 'none' && ai.has_api_key && ai.consent);
	const catalogFor = (p: Provider): AiModel[] => (p === 'none' ? [] : (ai?.catalog?.[p] ?? []));
	const economyFor = (p: Exclude<Provider, 'none'>) => catalogFor(p).find((m) => m.tier === 'economy')?.id ?? AI_DEFAULT_MODELS[p];

	$effect(() => {
		get<Ai>(url).then((v) => {
			ai = v;
			savedProvider = v.provider;
			syncModelSel();
			step = !v.ai_enabled ? 1 : 2;
		}, toastError);
	});

	function syncModelSel() {
		if (!ai) return;
		modelSel = catalogFor(ai.provider).some((m) => m.id === ai!.model) ? ai.model : OTHER;
	}

	// Switching provider starts from that provider's economy model and forgets the last check.
	function pickProvider(v: string) {
		if (!ai) return;
		const p = v as Provider;
		ai.provider = p;
		if (p !== 'none') ai.model = economyFor(p);
		syncModelSel();
		aiKey = ''; // a key typed for one provider is never sent to another
		checked = null;
		saveAnyway = false;
		errs = {};
	}

	function pickModel(v: string) {
		if (ai && v !== OTHER) ai.model = v;
		checked = null;
	}

	const providerOpts = $derived(
		AI_PROVIDERS.map((p) => {
			const off = p !== 'none' && !allowed(p);
			return {
				value: p,
				label: tc('aiprov', p),
				hint: tc('aiset.prov_hint', p),
				badge: off ? t('res.blocked') : p === 'deepseek' ? t('aiset.badge_cn') : undefined,
				tone: off ? ('danger' as const) : ('warn' as const),
				disabled: off
			};
		})
	);
	const price = (m: AiModel) => (m.input_per_mtok !== null && m.output_per_mtok !== null ? ` · ${t('ai.price', { in: m.input_per_mtok, out: m.output_per_mtok })}` : '');
	const modelOpts = $derived(
		ai
			? [
					...catalogFor(ai.provider).map((m) => ({
						value: m.id,
						label: m.id,
						hint: `${tc('aitier', m.tier)}${price(m)}`,
						badge: m.tier === 'economy' ? t('aiset.recommended') : undefined,
						tone: 'ok' as const
					})),
					{ value: OTHER, label: t('ai.other_model'), hint: t('aiset.other_model_hint') }
				]
			: []
	);
	// Unknown (custom) models are treated as possibly expensive.
	const pricey = $derived(!!ai && ai.provider !== 'none' && catalogFor(ai.provider).find((m) => m.id === ai!.model)?.tier !== 'economy');
	const keyFormatOk = (k: string) => !/\s/.test(k.trim()) && k.trim().length >= 20;

	// The alert is about the saved key: check that one, whatever the form shows now.
	async function checkSaved() {
		if (!ai || !savedProvider || savedProvider === 'none') return;
		busy = 'check';
		try {
			// Without a model the server checks the saved one.
			savedCheck = await post<Check>(`${url}/check`, { provider: savedProvider });
			if (savedCheck.ok) {
				ai.key_alert = null;
				toast(t('aiset.key_ok', { model: savedCheck.model ?? '' }));
			}
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function checkKey(): Promise<Check | null> {
		if (!ai || ai.provider === 'none') return null;
		const key = aiKey.trim();
		if (key && !keyFormatOk(key)) {
			errs = { ...errs, api_key: 'invalid' };
			return null;
		}
		busy = 'check';
		try {
			checked = await post<Check>(`${url}/check`, { provider: ai.provider, model: ai.model.trim(), api_key: key || undefined });
			// A passing check of the stored key clears the alert on the server.
			if (checked.ok && !key) ai.key_alert = null;
			return checked;
		} catch (e) {
			errs = { ...errs, ...fieldErrors(e) };
			toastError(e);
			return null;
		} finally {
			busy = '';
		}
	}

	async function save(goNext: boolean) {
		if (!ai) return;
		errs = {};
		if (ai.provider !== 'none') {
			if (!ai.model.trim()) errs.model = 'required';
			if (!aiKey.trim() && !keyStored) errs.api_key = 'required';
			else if (aiKey.trim() && !keyFormatOk(aiKey)) errs.api_key = 'invalid';
			if (!ai.consent) errs.consent = 'consent_required';
		}
		// Step 2's fields are saved from step 3 too: show their errors where they can be fixed.
		if (Object.keys(errs).some((k) => k !== 'consent' || ai!.provider !== 'none')) return void (step = 2);
		// A new key is checked first; a failed check needs a second, deliberate press.
		if (ai.provider !== 'none' && aiKey.trim() && !saveAnyway) {
			const c = await checkKey();
			if (!c) return void (step = 2);
			if (!c.ok) {
				saveAnyway = true;
				step = 2;
				return;
			}
		}
		busy = 'save';
		try {
			const v = ai.voice;
			ai = await put<Ai>(url, {
				provider: ai.provider,
				model: ai.model.trim(),
				api_key: aiKey.trim() || undefined,
				consent: ai.consent,
				voice: v && { input: v.input, output: v.output, model: v.model?.trim() || undefined, voice: v.voice?.trim() || undefined, api_key: voiceKey || undefined }
			});
			savedProvider = ai.provider;
			savedCheck = null;
			syncModelSel();
			aiKey = '';
			voiceKey = '';
			saveAnyway = false;
			toast(t('ai.saved'));
			if (goNext) step += 1;
		} catch (err) {
			errs = fieldErrors(err);
			step = Object.keys(errs).some((k) => k.startsWith('voice.')) || (errs.consent && ai.provider === 'none') ? 3 : 2;
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const balanceLow = $derived(!!checked?.balance && (!checked.balance.available || Number(checked.balance.amount) < LOW_BALANCE));
	const stepsView = $derived(
		STEPS.map((k, i) => ({
			label: t(k),
			done: i === 0 ? !!ai?.ai_enabled : configured && !ai?.key_alert,
			disabled: i > 0 && !ai?.ai_enabled
		}))
	);
</script>

<section class="card stack loose" aria-labelledby="aiset-title">
	<div class="stack tight">
		<h2 id="aiset-title">{t('aiset.title')}</h2>
		<p class="muted">{t('aiset.intro')}</p>
	</div>

	{#if !ai}
		<div class="skeleton" style="height: 200px"></div>
	{:else}
		{#if ai.key_alert}
			<div class="alert {ai.key_alert.kind === 'no_credit' ? 'warn' : 'danger'} row alert-row" role="alert">
				<Icon name="alert" size={18} />
				<span class="grow stack tight">
					<span>{tc('aiset.alert', ai.key_alert.kind, { date: dateTime(ai.key_alert.at), provider: tc('aiprov', savedProvider ?? ai.provider) })}</span>
					{#if savedCheck && !savedCheck.ok}
						<span class="small">{tc('aiset.problem', savedCheck.problem ?? 'error')}{#if savedCheck.problem === 'error' && savedCheck.message}{' '}<span dir="auto">{savedCheck.message}</span>{/if}</span>
					{/if}
				</span>
				{#if isAdmin()}<button type="button" class="btn sm" onclick={() => ((step = 2), checkSaved())} disabled={!!busy}>{t('aiset.check_again')}</button>{/if}
			</div>
		{/if}

		<Stepper steps={stepsView} current={step} onpick={(n) => (step = n)} />

		{#if step === 1}
			<AiSwitch {cid} value={ai} onchange={(v) => ((ai = { ...ai!, ...v }), v.ai_enabled && (step = 2))} />
			<div class="row end actions">
				<button type="button" class="btn primary" disabled={!ai.ai_enabled} onclick={() => (step = 2)}>{t('common.next')}</button>
			</div>
		{:else if step === 2}
			<form
				class="stack"
				novalidate
				onsubmit={(e) => {
					e.preventDefault();
					save(true);
				}}
			>
				<p class="small muted">{t('ai.intro')}</p>
				<fieldset class="stack" disabled={!isAdmin()}>
					<Picker id="ai-provider" label={t('aiset.provider')} value={ai.provider} options={providerOpts} error={errs.provider} onchange={pickProvider} />
					{#if residency.mode === 'ae'}<p class="small muted">{t('res.note')}</p>{/if}
					{#if ai.provider !== 'none'}
						<div class="stack" transition:slide={{ duration: 180 }}>
							<Picker id="ai-model" label={t('ai.model')} bind:value={modelSel} options={modelOpts} error={modelSel === OTHER ? undefined : errs.model} onchange={pickModel} />
							{#if modelSel === OTHER}
								<Field id="ai-model-id" label={t('ai.other_model')} bind:value={ai.model} dir="ltr" error={errs.model} oninput={() => (checked = null)} />
							{/if}
							{#if pricey}<div class="alert warn" role="status">{t('ai.cost_warning')}</div>{/if}

							<div class="key">
								<Field
									id="ai-key"
									label={t('ai.api_key')}
									type="password"
									bind:value={aiKey}
									autocomplete="off"
									dir="ltr"
									placeholder={keyStored ? '••••••••••••' : tc('aiset.key_placeholder', ai.provider)}
									hint={keyStored ? t('aiset.key_stored') : tc('aiset.key_where', ai.provider)}
									error={errs.api_key}
									oninput={() => ((checked = null), (saveAnyway = false), (errs = { ...errs, api_key: '' }))}
								/>
								<button type="button" class="btn" onclick={checkKey} disabled={!!busy || (!aiKey.trim() && !keyStored)}>
									<Icon name="key" size={18} />{busy === 'check' ? t('aiset.checking') : t('aiset.check')}
								</button>
							</div>

							{#if checked}
								<div class="result {checked.ok ? (balanceLow ? 'warn' : 'ok') : checked.problem === 'no_credit' ? 'warn' : 'danger'}" role="status" transition:slide={{ duration: 150 }}>
									<Icon name={checked.ok && !balanceLow ? 'check' : 'alert'} size={18} />
									<span class="grow stack tight">
										<span class="strong">{checked.ok ? t('aiset.key_ok', { model: checked.model ?? ai.model }) : tc('aiset.problem', checked.problem ?? 'error')}</span>
										{#if checked.balance}
											<span class="small">{t('aiset.balance', { amount: checked.balance.amount, currency: checked.balance.currency })}{#if balanceLow}{' · '}{t('aiset.balance_low')}{/if}</span>
										{/if}
										{#if checked.problem === 'error' && checked.message}<span class="small msg" dir="auto">{checked.message}</span>{/if}
									</span>
								</div>
							{/if}

							<label class="check consent"><input type="checkbox" bind:checked={ai.consent} /><span>{t('ai.consent')}</span></label>
							{#if errs.consent}<span class="err" role="alert">{t('ai.consent_required')}</span>{/if}
							<p class="small muted">{t('ai.audit_note')}</p>
						</div>
					{/if}
				</fieldset>
				<div class="row between actions">
					<button type="button" class="btn" onclick={() => (step = 1)}>{t('common.back')}</button>
					{#if isAdmin()}
						<button type="submit" class="btn primary" disabled={!!busy}>
							{busy === 'save' ? t('common.loading') : saveAnyway ? t('aiset.save_anyway') : t('aiset.save_next')}
						</button>
					{:else}
						<button type="button" class="btn primary" onclick={() => (step = 3)}>{t('common.next')}</button>
					{/if}
				</div>
			</form>
		{:else if step === 3}
			<form
				class="stack"
				novalidate
				onsubmit={(e) => {
					e.preventDefault();
					save(true);
				}}
			>
				{#if ai.voice}<VoiceSettings bind:voice={ai.voice} bind:apiKey={voiceKey} aiProvider={ai.provider} errors={errs} disabled={!isAdmin()} />{/if}
				{#if ai.provider === 'none' && ai.voice && (['openai', 'xai', 'google'].includes(ai.voice.input) || ai.voice.output !== 'browser')}
					<!-- Cloud speech sends recordings to a provider: the same consent as for a provider of step 2. -->
					<label class="check consent"><input type="checkbox" bind:checked={ai.consent} disabled={!isAdmin()} /><span>{t('ai.consent')}</span></label>
					{#if errs.consent}<span class="err" role="alert">{t('ai.consent_required')}</span>{/if}
				{/if}
				<div class="row between actions">
					<button type="button" class="btn" onclick={() => (step = 2)}>{t('common.back')}</button>
					{#if isAdmin()}
						<button type="submit" class="btn primary" disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('aiset.save_next')}</button>
					{:else}
						<button type="button" class="btn primary" onclick={() => (step = 4)}>{t('common.next')}</button>
					{/if}
				</div>
			</form>
		{:else}
			<AutonomySetting {cid} plain />
			<div class="row between actions">
				<button type="button" class="btn" onclick={() => (step = 3)}>{t('common.back')}</button>
				<button type="button" class="btn primary" onclick={() => ((step = 1), toast(t('aiset.done')))}>{t('aiset.finish')}</button>
			</div>
		{/if}
	{/if}
</section>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
		min-width: 0;
	}
	.alert-row {
		gap: 10px;
		flex-wrap: nowrap;
		align-items: flex-start;
	}
	.key {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto;
		gap: var(--s1);
		align-items: start;
	}
	.key .btn {
		margin-block-start: 27px;
	}
	@media (max-width: 560px) {
		.key {
			grid-template-columns: 1fr;
		}
		.key .btn {
			margin-block-start: 0;
		}
	}
	.result {
		display: flex;
		gap: 10px;
		align-items: flex-start;
		padding: 12px 16px;
		border-radius: 14px;
	}
	.result.ok {
		background: var(--ok-soft);
		color: var(--ok);
	}
	.result.warn {
		background: var(--warn-soft);
		color: var(--warn);
	}
	.result.danger {
		background: var(--danger-soft);
		color: var(--danger);
	}
	.result .strong {
		font-weight: 600;
	}
	.msg {
		color: var(--muted);
		overflow-wrap: anywhere;
	}
	.consent {
		align-items: flex-start;
		min-height: 0;
	}
	.consent input {
		margin-block-start: 3px;
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
</style>
