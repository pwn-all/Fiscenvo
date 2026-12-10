<script lang="ts">
	let { size = 32 }: { size?: number } = $props();
</script>

<svg width={size} height={size} viewBox="0 0 64 64" aria-hidden="true">
	<rect width="64" height="64" rx="20" fill="var(--accent)" />
	<path d="M20 13h17l9 9v28a2 2 0 0 1-2 2H20a2 2 0 0 1-2-2V15a2 2 0 0 1 2-2z" fill="var(--accent-contrast)" />
	<path d="M37 13v9h9z" fill="var(--accent-contrast)" opacity=".65" />
	<path d="M25 36l5 5 10-11" stroke="var(--accent)" stroke-width="4" fill="none" stroke-linecap="round" stroke-linejoin="round" />
</svg>
