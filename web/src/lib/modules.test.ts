import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync } from 'node:fs';

// Also puts the modules no other test imports into the coverage table (`npm run coverage`).
test('Every library module loads outside a browser', async () => {
	const files = (readdirSync(new URL('.', import.meta.url), { recursive: true }) as string[]).filter((f) => f.endsWith('.ts') && !f.endsWith('.test.ts'));
	assert.ok(files.length > 60);
	for (const file of files) await import(new URL(file, import.meta.url).href);
});
