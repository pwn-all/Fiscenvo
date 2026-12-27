// Reading a receipt photo on the device (reader.ts), with a stand-in for the recognition engine.
import { beforeEach, mock, test } from 'node:test';
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { browser } from '../../../scripts/test-browser.mjs';

const engine = { created: 0, terminated: 0, offline: false, text: '', seen: null as { width: number; height: number; pixels: Uint8ClampedArray } | null };
Object.assign(globalThis, {
	createWorker: async (_lang: string, _mode: number, o: { workerPath: string; logger(m: object): void }) => {
		engine.created++;
		if (engine.offline) throw new Error('/ocr/ cannot be loaded');
		assert.match(o.workerPath, /^\/ocr\//, 'served by the app itself');
		return {
			async recognize(c: NonNullable<typeof engine.seen>) {
				engine.seen = c;
				o.logger({ status: 'loading language', progress: 1 });
				o.logger({ status: 'recognizing text', progress: 0.5 });
				return { data: { text: engine.text } };
			},
			async terminate() { engine.terminated++; }
		};
	}
});
registerHooks({ resolve: (s, c, next) => (s === 'tesseract.js' ? { url: 'data:text/javascript,export const createWorker = globalThis.createWorker', shortCircuit: true } : next(s, c)) });
const { readReceipt } = await import('./reader.ts');

/** Photos are `width x height` of one grey per pixel, taken in turn from `greys`. */
let [width, height, greys] = [1300, 10, [100]];
beforeEach(() => {
	mock.timers.enable({ apis: ['setTimeout'] });
	[width, height, greys] = [1300, 10, [100]];
	Object.assign(engine, { created: 0, terminated: 0, offline: false, text: 'ACME TRADING LLC\nTRN 100123456700003\nTax Invoice INV-9\nDate 05/12/2026\nNet 100.00\nVAT 5% 5.00\nTotal AED 105.00' });
	browser({
		createImageBitmap: async (b: Blob) => {
			if (b.size === 0) throw new Error('not an image');
			return { width, height, close() {} };
		},
		document: {
			createElement: () => {
				const c = { width: 0, height: 0, pixels: new Uint8ClampedArray(), getContext: () => ({
					drawImage() {},
					getImageData: () => ({ data: Uint8ClampedArray.from({ length: c.width * c.height * 4 }, (_, i) => (i % 4 === 3 ? 255 : greys[(i >> 2) % greys.length])) }),
					putImageData: (d: { data: Uint8ClampedArray }) => (c.pixels = d.data)
				}) };
				return c;
			}
		}
	});
});
/** The recognition engine is put away a minute after the last receipt. */
const minuteLater = async () => {
	mock.timers.tick(60_000);
	await new Promise((r) => setImmediate(r));
	mock.timers.reset();
};
const photo = (content = 'x') => new Blob([content], { type: 'image/jpeg' });

test('A photo gives the supplier, date and amounts, with its progress, from one engine put away when idle', async () => {
	const stages: string[] = [];
	const r = await readReceipt(photo(), (stage, ratio) => stages.push(`${stage} ${ratio}`), '2026-12-10');
	assert.deepEqual([r.engine, r.suggestion.supplier_trn, r.suggestion.net_amount, r.suggestion.vat_amount, r.suggestion.date], ['ocr', '100123456700003', '100.00', '5.00', '2026-12-05']);
	assert.deepEqual(stages, ['loading 0', 'loading 1', 'reading 0.5', 'understanding 1']);
	await readReceipt(photo());
	assert.deepEqual([engine.created, engine.terminated], [1, 0]);
	await minuteLater();
	assert.equal(engine.terminated, 1);
});

test('A photo is brought to a size and contrast that can be read', async () => {
	greys = [60, 160];
	await readReceipt(photo());
	assert.deepEqual([engine.seen!.width, engine.seen!.height], [1300, 10]);
	assert.deepEqual([...engine.seen!.pixels.slice(0, 8)], [0, 0, 0, 255, 255, 255, 255, 255], 'greys stretched to black and white');
	[width, height] = [4800, 1000];
	await readReceipt(photo());
	assert.deepEqual([engine.seen!.width, engine.seen!.height], [2400, 500]);
	[width, height] = [800, 400];
	await readReceipt(photo());
	assert.deepEqual([engine.seen!.width, engine.seen!.height], [1600, 800]);
	await minuteLater();
});

test('A PDF, another file and a damaged photo are told apart', async () => {
	await assert.rejects(readReceipt(new Blob([], { type: 'application/pdf' })), { code: 'pdf_unsupported' });
	await assert.rejects(readReceipt(new Blob([], { type: 'text/plain' })), { code: 'not_image' });
	await assert.rejects(readReceipt(photo('')), { code: 'ocr_failed' });
	await minuteLater();
});

test('An engine that could not be loaded is loaded again for the next receipt', async () => {
	engine.offline = true;
	await assert.rejects(readReceipt(photo()), { code: 'ocr_failed' });
	engine.offline = false;
	assert.equal((await readReceipt(photo())).engine, 'ocr');
	assert.equal(engine.created, 2);
	await minuteLater();
});
