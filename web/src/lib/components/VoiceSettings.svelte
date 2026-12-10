<script lang="ts">
	// Voice options in Settings → AI assistant: company-wide engines (admins) and this device's
	// personal choices (everyone, stored locally).
	import { onMount } from 'svelte';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { loadPrefs, savePrefs, voicesFor, type VoiceInfo } from '#lib/voice.ts';
	import { allowed, residency } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';

	let {
		voice = $bindable(),
		apiKey = $bindable(''),
		aiProvider,
		errors = {},
		disabled = false
	}: { voice: VoiceInfo; apiKey: string; aiProvider: string; errors?: Record<string, string>; disabled?: boolean } = $props();

	const CLOUD = ['openai', 'xai', 'google'];
	const INPUTS = ['auto', 'openai', 'xai', 'google', 'browser', 'off'] as const;
	const DEFAULT_MODEL: Record<string, string> = { openai: 'gpt-transcribe', xai: 'grok-voice-transcribe-2.0', google: 'gemini-3.5-flash-lite' };
	const DEFAULT_VOICE: Record<string, string> = { xai: 'eve', google: 'Kore' };
	const cloud = $derived(voice.input === 'auto' ? (CLOUD.includes(aiProvider) ? aiProvider : null) : CLOUD.includes(voice.input) ? voice.input : null);
	const ownKey = $derived(CLOUD.includes(voice.input) && voice.input !== aiProvider);
	const browserStt = $derived(voice.input === 'browser' || (voice.input === 'auto' && !cloud));

	let prefs = $state(loadPrefs());
	let deviceVoices = $state<SpeechSynthesisVoice[]>([]);
	const lang = $derived<'en' | 'ar'>(i18n.locale === 'ar' ? 'ar' : 'en');
	onMount(() => {
		if (typeof speechSynthesis === 'undefined') return;
		const load = () => (deviceVoices = voicesFor(lang));
		load();
		speechSynthesis.addEventListener('voiceschanged', load);
		return () => speechSynthesis.removeEventListener('voiceschanged', load);
	});
	const keep = () => savePrefs(prefs);

	// Data residency: cloud engines outside the UAE, and browser recognition (it uploads the audio), are off.
	const blocked = (v: string) => (v === 'browser' ? residency.mode !== 'off' : CLOUD.includes(v) && !allowed(v));

	function pickInput(v: VoiceInfo['input']) {
		voice.input = v;
		voice.model = ''; // a model id belongs to one provider: the server picks the default
	}
</script>

<section class="stack voice">
	<div class="stack tight">
		<h3>{t('voice.title')}</h3>
		<p class="small muted">{t('voice.intro')}</p>
	</div>

	<fieldset class="stack tight" {disabled}>
		<legend class="label">{t('voice.input')}</legend>
		{#each INPUTS as v (v)}
			<label class="check"><input type="radio" name="voice-input" value={v} checked={voice.input === v} onchange={() => pickInput(v)} disabled={blocked(v)} /><span>{tc('vin', v)}{#if blocked(v)}<span class="muted">{` · ${t('res.blocked')}`}</span>{/if}</span></label>
		{/each}
		{#if errors['voice.input']}<span class="err" role="alert">{tc('v', errors['voice.input'])}</span>{/if}
	</fieldset>
	{#if cloud}
		<div class="grid c2">
			<Field id="voice-model" label={t('voice.model')} bind:value={voice.model} dir="ltr" placeholder={DEFAULT_MODEL[cloud]} hint={t('voice.model_hint', { model: DEFAULT_MODEL[cloud]! })} error={errors['voice.model']} {disabled} optional />
			{#if ownKey}
				<Field
					id="voice-key"
					label={t('voice.api_key')}
					type="password"
					bind:value={apiKey}
					autocomplete="off"
					dir="ltr"
					hint={voice.has_api_key ? t('einv.api_key_set') : t('voice.api_key_hint')}
					error={errors['voice.api_key']}
					{disabled}
				/>
			{/if}
		</div>
	{:else if browserStt && residency.mode === 'off'}
		<p class="small muted">{t('voice.browser_privacy')}</p>
	{/if}

	<fieldset class="stack tight" {disabled}>
		<legend class="label">{t('voice.output')}</legend>
		{#each ['browser', 'xai', 'google'] as const as v (v)}
			<label class="check"><input type="radio" name="voice-output" value={v} bind:group={voice.output} onchange={() => (voice.voice = '')} disabled={v !== 'browser' && blocked(v)} /><span>{tc('vout', v)}{#if v !== 'browser' && blocked(v)}<span class="muted">{` · ${t('res.blocked')}`}</span>{/if}</span></label>
		{/each}
		{#if errors['voice.output']}<span class="err" role="alert">{tc('v', errors['voice.output'])}</span>{/if}
	</fieldset>
	{#if voice.output !== 'browser'}
		<Field id="voice-voice" label={t('voice.voice')} bind:value={voice.voice} dir="ltr" placeholder={DEFAULT_VOICE[voice.output]} hint={t(voice.output === 'google' ? 'voice.voice_hint_google' : 'voice.voice_hint')} {disabled} optional />
	{/if}

	<!-- Personal choices: never disabled, stored on this device only. -->
	<fieldset class="stack tight device">
		<legend class="label">{t('voice.device')}</legend>
		<label class="check"><input type="checkbox" bind:checked={prefs.autoSend} onchange={keep} /><span>{t('voice.auto_send')}</span></label>
		<label class="check"><input type="checkbox" bind:checked={prefs.speak} onchange={keep} /><span>{t('voice.speak')}</span></label>
		{#if deviceVoices.length}
			<Field
				id="voice-device"
				label={t('voice.device_voice')}
				bind:value={prefs.voiceURI}
				oninput={keep}
				options={[{ value: '', label: t('voice.default_voice') }, ...deviceVoices.map((v) => ({ value: v.voiceURI, label: `${v.name} (${v.lang})` }))]}
			/>
		{/if}
		{#if residency.mode === 'off'}
			<label class="check"><input type="checkbox" bind:checked={prefs.browserStt} onchange={keep} /><span>{t('voice.browser_stt')}</span></label>
		{/if}
	</fieldset>
</section>

<style>
	.voice {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	.device {
		padding-block-start: var(--s1);
	}
</style>
