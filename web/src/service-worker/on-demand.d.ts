// Paths of the chunks the service worker caches on first use (vite.config.ts).
declare module 'virtual:on-demand-chunks' {
	const files: string[];
	export default files;
}
