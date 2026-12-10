// Voice for the assistant: microphone recording with a live level and silence detection, cloud
// transcription through the server, the browser's own recognition as a fallback, and replies read
// aloud (on the device, or by xAI or Gemini through the server).
import { post } from './api.ts';
import { speakable } from './chat.ts';
import { residency } from './state.svelte.ts';

/** Company voice settings as returned with GET /ai. */
export type VoiceInfo = {
	input: 'auto' | 'browser' | 'openai' | 'xai' | 'google' | 'off';
	output: 'browser' | 'xai' | 'google';
	has_api_key: boolean;
	model: string;
	voice: string;
	/** Effective engines. */
	engine: 'openai' | 'xai' | 'google' | 'browser' | 'off';
	speaker: 'browser' | 'xai' | 'google';
};

/** Personal choices, kept on this device. */
export type VoicePrefs = { autoSend: boolean; speak: boolean; voiceURI: string; browserStt: boolean };
const PREFS = 'voice_prefs';
export function loadPrefs(): VoicePrefs {
	const base: VoicePrefs = { autoSend: true, speak: false, voiceURI: '', browserStt: true };
	try {
		return { ...base, ...JSON.parse(localStorage.getItem(PREFS) ?? '{}') };
	} catch {
		return base;
	}
}
export const savePrefs = (p: VoicePrefs) => localStorage.setItem(PREFS, JSON.stringify(p));

export const MAX_MS = 120_000;

// ---------------------------------------------------------------------------------------------
// Recording (cloud engines)
// ---------------------------------------------------------------------------------------------

export type RecordOptions = {
	onLevel?: (level: number) => void;
	/** Stop after this much silence once speech was heard (hands-free mode). */
	silenceMs?: number;
	/** Give up when nothing is said for this long (hands-free mode). */
	idleMs?: number;
};

/** One recording: `done` resolves with the audio, or null when cancelled or nothing was said. */
export class Recording {
	done: Promise<Blob | null>;
	private finish!: (keep: boolean) => void;

	constructor(stream: MediaStream, opts: RecordOptions) {
		const mime = ['audio/webm;codecs=opus', 'audio/webm', 'audio/mp4', 'audio/ogg'].find((m) => MediaRecorder.isTypeSupported?.(m));
		const rec = new MediaRecorder(stream, mime ? { mimeType: mime } : undefined);
		const chunks: Blob[] = [];
		rec.ondataavailable = (e) => e.data.size && chunks.push(e.data);
		const ctx = new AudioContext();
		const analyser = ctx.createAnalyser();
		analyser.fftSize = 1024;
		ctx.createMediaStreamSource(stream).connect(analyser);
		const buf = new Float32Array(analyser.fftSize);
		const started = performance.now();
		let floor = Infinity;
		let heard = false;
		let lastLoud = started;
		let raf = 0;
		let keep = true;

		const tick = () => {
			analyser.getFloatTimeDomainData(buf);
			const rms = Math.sqrt(buf.reduce((s, v) => s + v * v, 0) / buf.length);
			const now = performance.now();
			// Room noise = the quietest level heard, drifting up slowly so a fan or traffic does not count
			// as speech. A minimum, not a first-moments average: people often talk straight away.
			floor = Math.min(rms, floor + 0.0002);
			const loud = rms > Math.min(Math.max(0.015, floor * 3), 0.06);
			if (loud) {
				heard = heard || now - started >= 300;
				lastLoud = now;
			}
			opts.onLevel?.(Math.min(1, rms * 8));
			const silent = opts.silenceMs && heard && now - lastLoud > opts.silenceMs;
			const idle = opts.idleMs && !heard && now - started > opts.idleMs;
			if (now - started > MAX_MS || silent) return this.finish(true);
			if (idle) return this.finish(false);
			raf = requestAnimationFrame(tick);
		};

		this.done = new Promise((resolve) => {
			rec.onstop = () => {
				stream.getTracks().forEach((t) => t.stop());
				ctx.close();
				const blob = new Blob(chunks, { type: rec.mimeType || 'audio/webm' });
				// Hands-free: a recording with no speech in it is not sent anywhere.
				resolve(keep && blob.size > 0 && (heard || !opts.silenceMs) ? blob : null);
			};
		});
		this.finish = (k: boolean) => {
			if (rec.state === 'inactive') return;
			keep = k;
			cancelAnimationFrame(raf);
			opts.onLevel?.(0);
			rec.stop();
		};
		rec.start(250);
		raf = requestAnimationFrame(tick);
	}

	stop() {
		this.finish(true);
	}
	cancel() {
		this.finish(false);
	}
}

export async function startRecording(opts: RecordOptions): Promise<Recording> {
	const stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true } });
	return new Recording(stream, opts);
}

/** Server-side transcription (OpenAI or xAI through the company's key). */
export async function transcribe(cid: string, audio: Blob, language: 'en' | 'ar'): Promise<string> {
	const dataUrl = await new Promise<string>((resolve, reject) => {
		const r = new FileReader();
		r.onload = () => resolve(String(r.result));
		r.onerror = () => reject(r.error);
		r.readAsDataURL(audio);
	});
	return (await post<{ text: string }>(`/api/companies/${cid}/voice/transcribe`, { audio: dataUrl, language })).text;
}

// ---------------------------------------------------------------------------------------------
// Browser recognition (Web Speech API)
// ---------------------------------------------------------------------------------------------

type Recognizer = {
	lang: string;
	interimResults: boolean;
	continuous: boolean;
	onresult: ((e: { results: ArrayLike<ArrayLike<{ transcript: string }> & { isFinal: boolean }> }) => void) | null;
	onerror: ((e: { error: string }) => void) | null;
	onend: (() => void) | null;
	start(): void;
	stop(): void;
	abort(): void;
};
type RecognizerCtor = new () => Recognizer;

export function browserRecognizer(): RecognizerCtor | null {
	if (residency.mode !== 'off') return null; // it uploads the audio to the browser vendor's cloud
	const w =globalThis as { SpeechRecognition?: RecognizerCtor; webkitSpeechRecognition?: RecognizerCtor };
	return w.SpeechRecognition ?? w.webkitSpeechRecognition ?? null;
}

/** One utterance through the browser; it ends by itself after a pause. Resolves with the text. */
export function recognize(lang: 'en' | 'ar', onInterim: (text: string) => void): { done: Promise<string>; stop(): void; cancel(): void } {
	const Ctor = browserRecognizer();
	if (!Ctor) return { done: Promise.reject(new Error('unsupported')), stop() {}, cancel() {} };
	const r = new Ctor();
	r.lang = lang === 'ar' ? 'ar-AE' : 'en-US';
	r.interimResults = true;
	r.continuous = false;
	let text = '';
	let cancelled = false;
	const done = new Promise<string>((resolve, reject) => {
		r.onresult = (e) => {
			text = Array.from(e.results, (res) => res[0]?.transcript ?? '').join('');
			onInterim(text);
		};
		r.onerror = (e) => (e.error === 'no-speech' || e.error === 'aborted' ? undefined : reject(new Error(e.error)));
		r.onend = () => resolve(cancelled ? '' : text.trim());
	});
	r.start();
	return {
		done,
		stop: () => r.stop(),
		cancel: () => {
			cancelled = true;
			r.abort();
		}
	};
}

// ---------------------------------------------------------------------------------------------
// Speaking replies
// ---------------------------------------------------------------------------------------------

export function voicesFor(lang: 'en' | 'ar'): SpeechSynthesisVoice[] {
	if (typeof speechSynthesis === 'undefined') return [];
	// Network voices send the text to the vendor's cloud: data residency keeps the on-device ones.
	return speechSynthesis.getVoices().filter((v) => v.lang.toLowerCase().startsWith(lang) && (residency.mode === 'off' || v.localService));
}

let audio: HTMLAudioElement | null = null;

export function stopSpeaking() {
	if (typeof speechSynthesis !== 'undefined') speechSynthesis.cancel();
	if (audio) {
		audio.pause();
		URL.revokeObjectURL(audio.src);
		audio = null;
	}
}

/** Reads `text` aloud and resolves when finished (or stopped). */
export async function speak(cid: string, text: string, lang: 'en' | 'ar', speaker: VoiceInfo['speaker'], voiceURI: string): Promise<void> {
	stopSpeaking();
	text = speakable(text);
	if (!text) return;
	if (speaker !== 'browser') {
		try {
			const { audio: dataUrl } = await post<{ audio: string }>(`/api/companies/${cid}/voice/speak`, { text, language: lang });
			const bytes = Uint8Array.from(atob(dataUrl.slice(dataUrl.indexOf(',') + 1)), (c) => c.charCodeAt(0));
			const type = dataUrl.slice(5, dataUrl.indexOf(';')); // xAI sends MP3, Gemini WAV
			const a = new Audio(URL.createObjectURL(new Blob([bytes], { type })));
			audio = a;
			await new Promise<void>((resolve) => {
				a.onended = a.onerror = a.onpause = () => resolve();
				a.play().catch(() => resolve());
			});
			if (audio === a) stopSpeaking();
			return;
		} catch {
			// The device voice is the fallback whenever the cloud voice fails.
		}
	}
	if (typeof speechSynthesis === 'undefined') return;
	const u = new SpeechSynthesisUtterance(text);
	u.lang = lang === 'ar' ? 'ar-AE' : 'en-US';
	const voices = voicesFor(lang);
	if (residency.mode !== 'off' && !voices.length) return; // the default voice may be a network one
	u.voice = voices.find((v) => v.voiceURI === voiceURI) ?? voices.find((v) => v.localService) ?? voices[0] ?? null;
	await new Promise<void>((resolve) => {
		const done = () => (clearTimeout(timer), resolve());
		// Some engines never fire `end` (no voices installed, long text): stop waiting after an estimate.
		const timer = setTimeout(() => (speechSynthesis.cancel(), done()), 4000 + text.length * 120);
		u.onend = u.onerror = done;
		speechSynthesis.speak(u);
	});
}
