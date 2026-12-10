// Copies the on-device OCR engine and English model into static/ocr so they are served from our own
// origin (the CSP forbids CDNs). Runs before `dev` and `build`. Licences: tesseract.js and
// tesseract.js-core Apache-2.0, eng.traineddata (tessdata) Apache-2.0, packaged by @tesseract.js-data (MIT).
import { copyFileSync, mkdirSync, existsSync, statSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const nm = join(root, 'node_modules');
const out = join(root, 'static', 'ocr');
const files = [
	['tesseract.js/dist/worker.min.js', 'worker.min.js'],
	['tesseract.js-core/tesseract-core-lstm.wasm.js', 'core/tesseract-core-lstm.wasm.js'],
	['tesseract.js-core/tesseract-core-simd-lstm.wasm.js', 'core/tesseract-core-simd-lstm.wasm.js'],
	['tesseract.js-core/tesseract-core-relaxedsimd-lstm.wasm.js', 'core/tesseract-core-relaxedsimd-lstm.wasm.js'],
	['@tesseract.js-data/eng/4.0.0_best_int/eng.traineddata.gz', 'lang/eng.traineddata.gz']
];
for (const [from, to] of files) {
	const src = join(nm, from);
	const dst = join(out, to);
	mkdirSync(dirname(dst), { recursive: true });
	if (!existsSync(dst) || statSync(dst).size !== statSync(src).size) copyFileSync(src, dst);
}
console.log(`OCR assets ready in static/ocr (${files.length} files)`);
