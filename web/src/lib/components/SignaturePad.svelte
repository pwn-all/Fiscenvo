<script lang="ts">
	// Draw a signature with a finger, pen or mouse; `value` is a PNG data URL ('' while empty).
	let { value = $bindable(''), label }: { value: string; label: string } = $props();
	let canvas: HTMLCanvasElement;
	let drawing = false;

	function ctx() {
		const c = canvas.getContext('2d')!;
		c.lineWidth = 2.2;
		c.lineCap = 'round';
		c.lineJoin = 'round';
		c.strokeStyle = '#18181b';
		return c;
	}
	function point(e: PointerEvent) {
		const r = canvas.getBoundingClientRect();
		return [((e.clientX - r.left) * canvas.width) / r.width, ((e.clientY - r.top) * canvas.height) / r.height] as const;
	}
	function down(e: PointerEvent) {
		drawing = true;
		canvas.setPointerCapture(e.pointerId);
		const c = ctx();
		c.beginPath();
		c.moveTo(...point(e));
	}
	function move(e: PointerEvent) {
		if (!drawing) return;
		const c = ctx();
		c.lineTo(...point(e));
		c.stroke();
	}
	function up() {
		if (!drawing) return;
		drawing = false;
		value = canvas.toDataURL('image/png');
	}
	export function clear() {
		canvas.getContext('2d')!.clearRect(0, 0, canvas.width, canvas.height);
		value = '';
	}
</script>

<canvas
	bind:this={canvas}
	width="560"
	height="200"
	aria-label={label}
	onpointerdown={down}
	onpointermove={move}
	onpointerup={up}
	onpointercancel={up}
></canvas>

<style>
	canvas {
		display: block;
		width: 100%;
		aspect-ratio: 560 / 200;
		background: white;
		border: 1px dashed var(--border-strong, var(--border));
		border-radius: var(--radius);
		touch-action: none;
		cursor: crosshair;
	}
</style>
