// Lets `node --test` run src/lib straight from its TypeScript (`npm test`, `npm run coverage`). The types are
// blanked out in place, so coverage counts the lines of the .ts files themselves. By amaro, the stripper inside Node,
// because Linux distributions build Node without it.
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { fileURLToPath } from 'node:url';
import { transformSync } from 'amaro';

const LIB = new URL('../src/lib/', import.meta.url).href;
const APP = new URL('./test-app.mjs', import.meta.url).href;

// Runes hold plain values here: what a module does is tested, not when Svelte draws it again.
globalThis.$state = Object.assign((value) => value, { raw: (value) => value });

registerHooks({
	resolve(specifier, context, next) {
		if (specifier.startsWith('$app/') || specifier === 'svelte') return { url: APP, format: 'module', shortCircuit: true };
		// Vite's imports without an extension ('./device', './state.svelte').
		if (specifier.startsWith('.') && !specifier.endsWith('.ts') && context.parentURL?.startsWith(LIB)) {
			const url = new URL(`${specifier}.ts`, context.parentURL);
			if (existsSync(url)) return { url: url.href, format: 'module', shortCircuit: true };
		}
		return next(specifier, context);
	},
	load(url, context, next) {
		if (!url.startsWith(LIB) || !url.endsWith('.ts')) return next(url, context);
		const { code } = transformSync(readFileSync(fileURLToPath(url), 'utf8'), { mode: 'strip-only', filename: url });
		return { format: 'module', source: code, shortCircuit: true };
	}
});
