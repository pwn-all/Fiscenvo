<script lang="ts">
	import { t } from '#lib/i18n/index.svelte.ts';

	let {
		value = $bindable(null),
		preview = null,
		onchange
	}: { value?: string | null; preview?: string | null; onchange?: (dataUrl: string | null) => void } = $props();

	const MAX_BYTES = 512 * 1024;
	let error = $state('');
	let input: HTMLInputElement;
	const shown = $derived(value ?? preview);

	// Re-encode through a canvas: caps size at 512 px and drops EXIF/metadata. SVG is refused (script risk).
	async function pick(e: Event) {
		error = '';
		const file = (e.target as HTMLInputElement).files?.[0];
		input.value = '';
		if (!file) return;
		if (!['image/png', 'image/jpeg', 'image/webp'].includes(file.type)) return (error = t('v.invalid_image'));
		try {
			const bmp = await createImageBitmap(file);
			const scale = Math.min(1, 512 / Math.max(bmp.width, bmp.height));
			const canvas = document.createElement('canvas');
			canvas.width = Math.round(bmp.width * scale);
			canvas.height = Math.round(bmp.height * scale);
			canvas.getContext('2d')!.drawImage(bmp, 0, 0, canvas.width, canvas.height);
			let url = canvas.toDataURL('image/png');
			if (url.length * 0.75 > MAX_BYTES) url = canvas.toDataURL('image/webp', 0.9);
			if (url.length * 0.75 > MAX_BYTES) return (error = t('v.image_too_large'));
			value = url;
			onchange?.(url);
		} catch {
			error = t('v.invalid_image');
		}
	}

	function remove() {
		value = null;
		onchange?.(null);
	}
</script>

<div class="logo">
	<div class="preview" aria-hidden={!shown}>
		{#if shown}<img src={shown} alt={t('f.logo')} />{:else}<span class="muted small">{t('f.logo')}</span>{/if}
	</div>
	<div class="stack tight">
		<div class="row">
			<label class="btn sm">
				{shown ? t('logo.change') : t('logo.choose')}
				<input bind:this={input} class="sr-only" type="file" accept="image/png,image/jpeg,image/webp" onchange={pick} />
			</label>
			{#if shown}<button type="button" class="btn sm ghost" onclick={remove}>{t('logo.remove')}</button>{/if}
		</div>
		<span class="hint">{t('h.logo')}</span>
		{#if error}<span class="err" role="alert">{error}</span>{/if}
	</div>
</div>

<style>
	.logo {
		display: flex;
		align-items: center;
		gap: var(--s2);
	}
	.preview {
		width: 88px;
		height: 88px;
		flex: none;
		display: grid;
		place-items: center;
		border: 1px dashed var(--border-strong);
		border-radius: var(--radius);
		background: var(--surface-2);
		overflow: hidden;
	}
	img {
		max-width: 100%;
		max-height: 100%;
		object-fit: contain;
	}
	label.btn:focus-within {
		outline: 2px solid var(--accent);
		outline-offset: 2px;
	}
</style>
