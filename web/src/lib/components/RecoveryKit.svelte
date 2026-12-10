<script lang="ts">
	import { t } from '#lib/i18n/index.svelte.ts';
	import { downloadBlob } from '#lib/api.ts';
	import { toast } from '#lib/state.svelte.ts';
	import Icon from './Icon.svelte';

	let {
		recoveryKey,
		companyName,
		oncontinue,
		continueLabel
	}: { recoveryKey: string; companyName: string; oncontinue: () => void; continueLabel?: string } = $props();

	let ack = $state(false);

	function download() {
		const text = [
			t('rk.file_title'),
			'',
			`${t('rk.file_company')}: ${companyName}`,
			`${t('rk.file_created')}: ${new Date().toISOString()}`,
			'',
			recoveryKey,
			'',
			t('rk.file_warning'),
			''
		].join('\n');
		downloadBlob(new Blob([text], { type: 'text/plain;charset=utf-8' }), `recovery-key-${companyName.replace(/[^\w-]+/g, '_')}.txt`);
	}

	async function copy() {
		await navigator.clipboard.writeText(recoveryKey);
		toast(t('common.copied'));
	}
</script>

<div class="stack">
	<div class="row"><Icon name="key" size={22} /><h2>{t('rk.title')}</h2></div>
	<p>{t('rk.body')}</p>
	<p class="muted small">{t('rk.tips')}</p>
	<div class="secret" aria-label={t('auth.recovery_key')}>{recoveryKey}</div>
	<div class="row">
		<button type="button" class="btn" onclick={download}><Icon name="download" size={18} />{t('rk.download')}</button>
		<button type="button" class="btn" onclick={copy}><Icon name="copy" size={18} />{t('common.copy')}</button>
	</div>
	<label class="check">
		<input type="checkbox" bind:checked={ack} />
		<span>{t('rk.ack')}</span>
	</label>
	<button type="button" class="btn primary" disabled={!ack} onclick={oncontinue}>{continueLabel ?? t('rk.continue')}</button>
</div>
