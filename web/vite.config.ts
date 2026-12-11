import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig, type Plugin } from 'vite';

// The languages loaded on demand (src/lib/i18n/locales): the service worker caches their chunks on first
// use instead of installing all of them. It is built after the client, so the list is known by then.
function onDemandChunks(): Plugin {
	const id = 'virtual:on-demand-chunks';
	let files: string[] = [];
	return {
		name: 'on-demand-chunks',
		resolveId: (source) => (source === id ? `\0${id}` : undefined),
		load: (source) => (source === `\0${id}` ? `export default ${JSON.stringify(files)};` : undefined),
		generateBundle(_, bundle) {
			if (this.environment.name !== 'client') return;
			files = Object.values(bundle)
				.filter((c) => c.type === 'chunk' && /\/src\/lib\/i18n\/locales\/[^/]+\.ts$/.test(c.facadeModuleId ?? ''))
				.map((c) => c.fileName);
		}
	};
}

export default defineConfig({
	plugins: [
		sveltekit({
			// SPA: every unknown path is served index.html by the Rust server.
			adapter: adapter({ pages: 'build', assets: 'build', fallback: 'index.html' })
		}),
		onDemandChunks()
	],
	// Fonts stay files: the CSP allows font-src 'self' only, not data: URIs.
	build: { assetsInlineLimit: (file) => (file.endsWith('.woff2') ? false : undefined) },
	server: {
		// ws: the call media stream (/api/calls/stream) is a WebSocket.
		proxy: { '/api': { target: 'http://127.0.0.1:8080', ws: true } }
	}
});
