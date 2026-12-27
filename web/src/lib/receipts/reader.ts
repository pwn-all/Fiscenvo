// Reads a receipt photo entirely on this device:
//   1. Tesseract.js OCR (WebAssembly, Apache-2.0) in a Web Worker, with self-hosted models (/ocr/);
//   2. if Chrome's built-in model (Gemini Nano, Prompt API) is already available, it structures the
//      photo + OCR text into JSON; otherwise our rule-based UAE parser does;
//   3. every field is then validated like manual input.
// Nothing is uploaded. The cloud AI providers remain an explicit, separate option.
import { decimalInput } from '../calc.ts';
import { parseReceiptText, toSuggestion, type RawReceipt, type ReceiptSuggestion } from './parse.ts';

export type Engine = 'ocr' | 'gemini-nano';
export type ReadResult = ReceiptSuggestion & { engine: Engine; text: string; raw: RawReceipt };
export type Progress = (stage: 'loading' | 'reading' | 'understanding', ratio: number) => void;

export class ReceiptError extends Error {
	code: 'pdf_unsupported' | 'not_image' | 'ocr_failed';
	constructor(code: 'pdf_unsupported' | 'not_image' | 'ocr_failed') {
		super(code);
		this.code = code;
	}
}

// One OCR worker per page, shut down after a minute of inactivity to free memory.
type TWorker = import('tesseract.js').Worker;
let worker: Promise<TWorker> | null = null;
let idle: ReturnType<typeof setTimeout> | undefined;
let onProgress: Progress | undefined;

function getWorker(): Promise<TWorker> {
	clearTimeout(idle);
	worker ??= import('tesseract.js').then(({ createWorker }) =>
		createWorker('eng', 1, {
			workerPath: '/ocr/worker.min.js',
			corePath: '/ocr/core',
			langPath: '/ocr/lang',
			workerBlobURL: false, // CSP: no blob: workers
			gzip: true,
			cacheMethod: 'none', // the service worker caches /ocr/ instead of IndexedDB
			logger: (m: { status: string; progress: number }) =>
				onProgress?.(m.status === 'recognizing text' ? 'reading' : 'loading', m.progress ?? 0)
		})
	).catch((e) => {
		worker = null; // the next receipt tries again
		throw e;
	});
	return worker;
}

function releaseLater() {
	clearTimeout(idle);
	idle = setTimeout(async () => {
		const w = worker;
		worker = null;
		(await w)?.terminate();
	}, 60_000);
}

/** Scales to an OCR-friendly size and boosts contrast (grey, stretched histogram). */
async function prepare(image: Blob): Promise<HTMLCanvasElement> {
	const bitmap = await createImageBitmap(image);
	const longest = Math.max(bitmap.width, bitmap.height);
	const scale = longest > 2400 ? 2400 / longest : longest < 1200 ? 1600 / longest : 1;
	const canvas = document.createElement('canvas');
	canvas.width = Math.round(bitmap.width * scale);
	canvas.height = Math.round(bitmap.height * scale);
	const ctx = canvas.getContext('2d', { willReadFrequently: true })!;
	ctx.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
	bitmap.close();
	const img = ctx.getImageData(0, 0, canvas.width, canvas.height);
	const px = img.data;
	const hist = new Uint32Array(256);
	for (let i = 0; i < px.length; i += 4) {
		const g = (px[i] * 299 + px[i + 1] * 587 + px[i + 2] * 114) / 1000;
		px[i] = g;
		hist[g | 0]++;
	}
	// Ignore the darkest/lightest 1% so a shadow or flash glare does not flatten the stretch.
	const total = px.length / 4;
	let lo = 0;
	let hi = 255;
	for (let acc = 0; lo < 255 && (acc += hist[lo]) < total * 0.01; lo++);
	for (let acc = 0; hi > 0 && (acc += hist[hi]) < total * 0.01; hi--);
	const span = Math.max(hi - lo, 1);
	for (let i = 0; i < px.length; i += 4) {
		const v = Math.max(0, Math.min(255, ((px[i] - lo) * 255) / span));
		px[i] = px[i + 1] = px[i + 2] = v;
	}
	ctx.putImageData(img, 0, 0);
	return canvas;
}

const NANO_SCHEMA = {
	type: 'object',
	additionalProperties: false,
	required: ['supplier_name', 'supplier_trn', 'document_number', 'date', 'description', 'currency', 'net_amount', 'vat_amount', 'total_amount', 'category'],
	properties: {
		supplier_name: { type: 'string' },
		supplier_trn: { type: 'string', description: '15-digit UAE TRN of the seller, or empty' },
		document_number: { type: 'string' },
		date: { type: 'string', description: 'YYYY-MM-DD or empty' },
		description: { type: 'string', description: 'what was bought, max 80 characters' },
		currency: { type: 'string', description: 'ISO 4217, e.g. AED' },
		net_amount: { type: 'string', description: 'total excluding VAT, plain decimal like 1050.00, or empty' },
		vat_amount: { type: 'string' },
		total_amount: { type: 'string' },
		category: {
			type: 'string',
			enum: ['cost_of_sales', 'rent', 'utilities', 'salaries', 'travel', 'entertainment', 'vehicles', 'professional_fees', 'software', 'marketing', 'office', 'bank_charges', 'other', 'employee_benefits']
		}
	}
} as const;

const NANO_PROMPT =
	'Read this UAE purchase receipt or tax invoice. Copy values exactly as printed and use an empty string for anything you cannot read; never guess a TRN or an amount. The OCR text below may contain recognition errors.';

type LanguageModelApi = {
	availability(o: object): Promise<string>;
	create(o: object): Promise<{ prompt(input: unknown, o?: object): Promise<string>; destroy?(): void }>;
};

/** Chrome's built-in model, only when already downloaded: we never trigger a multi-GB download. */
export async function readWithNano(image: Blob, ocrText: string): Promise<Partial<RawReceipt> | null> {
	const LM = (globalThis as { LanguageModel?: LanguageModelApi }).LanguageModel;
	if (!LM?.availability) return null;
	const options = {
		expectedInputs: [{ type: 'text', languages: ['en'] }, { type: 'image' }],
		expectedOutputs: [{ type: 'text', languages: ['en'] }]
	};
	try {
		if ((await LM.availability(options)) !== 'available') return null;
		const session = await LM.create(options);
		let timer: ReturnType<typeof setTimeout> | undefined;
		try {
			const answer = session.prompt(
				[{ role: 'user', content: [{ type: 'text', value: `${NANO_PROMPT}\n\nOCR text:\n${ocrText.slice(0, 4000)}` }, { type: 'image', value: image }] }],
				{ responseConstraint: NANO_SCHEMA, omitResponseConstraintInput: true }
			);
			const timeout = new Promise<never>((_, reject) => (timer = setTimeout(() => reject(new Error('timeout')), 60_000)));
			const parsed = JSON.parse(await Promise.race([answer, timeout])) as Record<string, string>;
			return Object.fromEntries(Object.entries(parsed).filter(([, v]) => typeof v === 'string' && v.trim() !== '')) as Partial<RawReceipt>;
		} finally {
			clearTimeout(timer);
			session.destroy?.();
		}
	} catch {
		return null; // any problem with the experimental API: fall back to the rule-based parser
	}
}

/** Model values win field by field when they validate; amounts only when they add up. */
export function merge(rules: RawReceipt, model: Partial<RawReceipt> | null): RawReceipt {
	if (!model) return rules;
	const ok = toSuggestion(model).suggestion;
	const out: RawReceipt = { ...rules, issues: [...rules.issues] };
	for (const k of ['supplier_name', 'supplier_trn', 'document_number', 'date', 'description', 'currency', 'category'] as const) {
		if (ok[k]) (out as Record<string, unknown>)[k] = ok[k];
	}
	const [n, v, t] = [ok.net_amount, ok.vat_amount, model.total_amount].map((x) => (x ? Math.round(+decimalInput(String(x)) * 100) : NaN));
	if (!Number.isNaN(n) && !Number.isNaN(v) && !Number.isNaN(t) && Math.abs(n + v - t) <= 2) {
		[out.net_amount, out.vat_amount, out.total_amount] = [n, v, t].map((c) => (c / 100).toFixed(2));
		out.issues = out.issues.filter((i) => i !== 'totals_mismatch' && i !== 'total_missing' && i !== 'vat_derived');
	}
	if (ok.supplier_trn) out.issues = out.issues.filter((i) => i !== 'trn_missing');
	if (ok.date) out.issues = out.issues.filter((i) => i !== 'date_missing');
	if (out.total_amount && rules.total_amount === out.total_amount && out.confidence === 'medium') out.confidence = 'high';
	return out;
}

export async function readReceipt(file: Blob, progress?: Progress, today?: string): Promise<ReadResult> {
	if (file.type === 'application/pdf') throw new ReceiptError('pdf_unsupported');
	if (!file.type.startsWith('image/')) throw new ReceiptError('not_image');
	onProgress = progress;
	let text: string;
	try {
		progress?.('loading', 0);
		const [w, canvas] = await Promise.all([getWorker(), prepare(file)]);
		text = (await w.recognize(canvas)).data.text;
	} catch {
		throw new ReceiptError('ocr_failed');
	} finally {
		onProgress = undefined;
		releaseLater();
	}
	progress?.('understanding', 1);
	const rules = parseReceiptText(text, today);
	const model = await readWithNano(file, text);
	const raw = merge(rules, model);
	return { ...toSuggestion(raw), engine: model ? 'gemini-nano' : 'ocr', text, raw };
}
