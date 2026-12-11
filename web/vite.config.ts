import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vite';

export default defineConfig({
	plugins: [
		sveltekit({
			// SPA: every unknown path is served index.html by the Rust server.
			adapter: adapter({ pages: 'build', assets: 'build', fallback: 'index.html' })
		})
	],
	// Fonts stay files: the CSP allows font-src 'self' only, not data: URIs.
	build: { assetsInlineLimit: (file) => (file.endsWith('.woff2') ? false : undefined) },
	server: {
		// ws: the call media stream (/api/calls/stream) is a WebSocket.
		proxy: { '/api': { target: 'http://127.0.0.1:8080', ws: true } }
	}
});
