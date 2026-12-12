<script lang="ts">
	// Share a file or a folder by link (docs/FILES.md "Links"): expiry and an optional password.
	import { post } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toastError } from '#lib/state.svelte.ts';
	import type { PublicLink } from '#lib/files.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import LinkReady from './LinkReady.svelte';
	import Icon from './Icon.svelte';

	let { path, intro, onmade }: { path: string; intro: string; onmade?: (l: PublicLink) => void } = $props();

	let days = $state('30');
	let password = $state('');
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	let made = $state<PublicLink | null>(null);
	const options = [
		{ value: '7', label: t('fl.days', { n: 7 }) },
		{ value: '30', label: t('fl.days', { n: 30 }) },
		{ value: '90', label: t('fl.days', { n: 90 }) },
		{ value: '365', label: t('fl.year') }
	];

	async function create(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		try {
			made = await post<PublicLink>(path, { days: Number(days), password: password || null });
			onmade?.(made);
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

{#if made}
	<LinkReady url={made.url ?? ''} />
{:else}
	<form class="stack" onsubmit={create}>
		<p class="small muted">{intro}</p>
		<Picker id="share-days" label={t('fl.expires_in')} bind:value={days} {options} />
		<Field id="share-password" label={t('fl.password')} type="password" bind:value={password} autocomplete="new-password" hint={t('fl.password_hint')} error={errors.password} />
		<div class="row end">
			<button class="btn primary" disabled={busy}><Icon name="link" size={18} />{t('fl.create_link')}</button>
		</div>
	</form>
{/if}
