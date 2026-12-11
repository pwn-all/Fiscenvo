<script lang="ts">
	// Camera barcode reading with the browser's own BarcodeDetector (Chrome on Android, Edge, Safari with the flag);
	// elsewhere, or when the camera is refused, the code is typed. The camera stops as soon as this closes.
	import { t } from '#lib/i18n/index.svelte.ts';

	let { onscan }: { onscan: (code: string) => void } = $props();

	type Detector = { detect: (v: HTMLVideoElement) => Promise<{ rawValue: string }[]> };
	const Ctor = typeof window !== 'undefined' ? (window as unknown as { BarcodeDetector?: new () => Detector }).BarcodeDetector : undefined;
	let video = $state<HTMLVideoElement>();
	let failed = $state(!Ctor);
	let code = $state('');

	$effect(() => {
		if (!Ctor || !video) return;
		const el = video;
		let stopped = false;
		let stream: MediaStream | null = null;
		let timer: ReturnType<typeof setTimeout>;
		(async () => {
			try {
				const detector = new Ctor();
				stream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: 'environment' }, audio: false });
				if (stopped) return;
				el.srcObject = stream;
				await el.play();
				const tick = async () => {
					if (stopped) return;
					const found = await detector.detect(el).catch(() => []);
					if (found[0]?.rawValue) return onscan(found[0].rawValue);
					timer = setTimeout(tick, 250);
				};
				tick();
			} catch {
				failed = true;
			}
		})();
		return () => {
			stopped = true;
			clearTimeout(timer);
			stream?.getTracks().forEach((tr) => tr.stop());
		};
	});

	function submit(e: SubmitEvent) {
		e.preventDefault();
		if (code.trim()) onscan(code.trim());
	}
</script>

<div class="stack">
	{#if failed}
		<p class="muted small">{Ctor ? t('pos.camera_error') : t('pos.camera_unsupported')}</p>
	{:else}
		<!-- svelte-ignore a11y_media_has_caption -->
		<video bind:this={video} playsinline muted></video>
	{/if}
	<form class="row" onsubmit={submit}>
		<input class="grow" bind:value={code} placeholder={t('pos.code')} aria-label={t('pos.code')} dir="ltr" autocomplete="off" />
		<button class="btn primary" type="submit" disabled={!code.trim()}>{t('pos.add')}</button>
	</form>
</div>

<style>
	video {
		width: 100%;
		max-height: 50vh;
		border-radius: var(--radius);
		background: #000;
		object-fit: cover;
	}
</style>
