// Voice for the assistant (voice.ts) and the audio of a test call in the browser (calls.ts).
import { beforeEach, mock, test } from 'node:test';
import assert from 'node:assert/strict';
import { browser, failed, server } from '../../scripts/test-browser.mjs';

browser();
const voice = await import('./voice.ts');
const { BrowserCall, encodeUlaw } = await import('./calls.ts');
const { residency } = await import('./state.svelte.ts');

const track = () => ({ stopped: false, stop() { this.stopped = true; } });
let mic: { getTracks(): ReturnType<typeof track>[] };
/** Loudness the microphone hears (0…1), and the clock of the animation frames. */
let loudness = 0;
let now = 0;
let frame: (() => void) | undefined;
const contexts: AudioCtx[] = [];

class AudioCtx {
	closed = false;
	currentTime = 10;
	sampleRate = 16_000;
	destination = 'speakers';
	played: { at: number; stopped: boolean; onended?: () => void; buffer?: { duration: number; samples?: Float32Array } }[] = [];
	processor: { onaudioprocess?: (e: object) => void; disconnected?: boolean } | undefined;
	constructor() { contexts.push(this); }
	createAnalyser() { return { fftSize: 0, getFloatTimeDomainData: (b: Float32Array) => b.fill(loudness) }; }
	createMediaStreamSource() { return { connect() {} }; }
	createScriptProcessor() { return (this.processor = { connect() {}, disconnect() { this.disconnected = true; } } as never); }
	createBuffer(_c: number, length: number, rate: number) {
		const b = { duration: length / rate, samples: undefined as Float32Array | undefined, copyToChannel: (s: Float32Array) => void (b.samples = s) };
		return b;
	}
	createBufferSource() {
		const s = { at: 0, stopped: false, connect() {}, start(at: number) { this.at = at; }, stop() { this.stopped = true; } };
		this.played.push(s);
		return s;
	}
	async resume() {}
	async close() { this.closed = true; }
}
class Recorder {
	static isTypeSupported = (m: string) => m === 'audio/mp4';
	state = 'inactive';
	mimeType: string;
	ondataavailable!: (e: { data: Blob }) => void;
	onstop!: () => void;
	constructor(_s: unknown, o?: { mimeType: string }) { this.mimeType = o?.mimeType ?? ''; }
	start() { this.state = 'recording'; }
	stop() {
		this.state = 'inactive';
		this.ondataavailable({ data: new Blob(['sound']) });
		this.ondataavailable({ data: new Blob([]) });
		this.onstop();
	}
}

beforeEach(() => {
	const t = track();
	mic = { getTracks: () => [t] };
	[loudness, now, frame] = [0, 0, undefined];
	contexts.length = 0;
	browser({
		AudioContext: AudioCtx,
		MediaRecorder: Recorder,
		performance: { now: () => now },
		requestAnimationFrame: (f: () => void) => ((frame = f), 1),
		cancelAnimationFrame: () => void (frame = undefined),
		navigator: { mediaDevices: { getUserMedia: async () => mic } },
		speechSynthesis: undefined,
		SpeechRecognition: undefined
	});
	residency.mode = 'off';
});
/** Lets `ms` pass at a loudness, a frame every 50 ms. */
function hear(level: number, ms: number) {
	loudness = level;
	for (const end = now + ms; now < end && frame; ) {
		now += 50;
		const f = frame;
		frame = undefined;
		f();
	}
}

test('Voice choices are kept on this device', () => {
	const usual = { autoSend: true, speak: false, voiceURI: '', browserStt: true };
	assert.deepEqual(voice.loadPrefs(), usual);
	voice.savePrefs({ ...usual, speak: true });
	assert.equal(voice.loadPrefs().speak, true);
	localStorage.setItem('voice_prefs', '{');
	assert.deepEqual(voice.loadPrefs(), usual);
});

test('A recording gives its audio when stopped, nothing when cancelled, and lets the microphone go', async () => {
	const levels: number[] = [];
	const rec = await voice.startRecording({ onLevel: (l) => levels.push(l) });
	hear(0.1, 200);
	rec.stop();
	const blob = await rec.done;
	assert.deepEqual([blob!.type, blob!.size], ['audio/mp4', 5]);
	assert.ok(Math.abs(levels[0] - 0.8) < 0.001);
	assert.equal(levels.at(-1), 0);
	assert.deepEqual([mic.getTracks()[0].stopped, contexts[0].closed], [true, true]);
	rec.stop();
	const cancelled = await voice.startRecording({});
	cancelled.cancel();
	assert.equal(await cancelled.done, null);
});

test('Hands-free: it ends at the silence after speech, gives up when nothing is said, and stops after two minutes', async () => {
	const spoken = await voice.startRecording({ silenceMs: 1000, idleMs: 3000 });
	hear(0.001, 500);
	hear(0.2, 800);
	hear(0.001, 900);
	assert.ok(frame, 'a pause is not the end');
	hear(0.001, 300);
	assert.equal(frame, undefined);
	assert.equal((await spoken.done)!.size, 5);

	const silent = await voice.startRecording({ silenceMs: 1000, idleMs: 3000 });
	hear(0.001, 3100);
	assert.equal(await silent.done, null);

	const mute = await voice.startRecording({ silenceMs: 1000 });
	hear(0.001, 500);
	mute.stop();
	assert.equal(await mute.done, null, 'no speech is sent anywhere');

	const long = await voice.startRecording({});
	const start = now;
	hear(0.2, 200_000);
	assert.ok(await long.done);
	assert.equal(now - start, voice.MAX_MS + 50);
});

test('Audio is written down by the server, as a data URL with its language', async () => {
	const reader = (fail: boolean) => class {
		result = '';
		error = new Error('unreadable');
		onload = () => {};
		onerror = () => {};
		readAsDataURL(b: Blob) {
			this.result = `data:${b.type};base64,AA==`;
			queueMicrotask(() => (fail ? this.onerror() : this.onload()));
		}
	};
	browser({ FileReader: reader(false) });
	const sent = server(() => ({ text: 'مرحبا' }));
	assert.equal(await voice.transcribe('c1', new Blob(['x'], { type: 'audio/webm' }), 'ar'), 'مرحبا');
	assert.deepEqual([sent[0].path, sent[0].json], ['/api/companies/c1/voice/transcribe', { audio: 'data:audio/webm;base64,AA==', language: 'ar' }]);
	browser({ FileReader: reader(true) });
	await assert.rejects(voice.transcribe('c1', new Blob([]), 'en'), { message: 'unreadable' });
});

test('The browser’s own recognition gives the text as it comes; data residency forbids it', async () => {
	let r!: Rec;
	class Rec {
		lang = '';
		onresult!: (e: object) => void;
		onerror!: (e: object) => void;
		onend!: () => void;
		constructor() { r = this; }
		start() {}
		stop() { this.onend(); }
		abort() { this.onerror({ error: 'aborted' }); this.onend(); }
	}
	await assert.rejects(voice.recognize('en', () => {}).done, { message: 'unsupported' });
	browser({ webkitSpeechRecognition: Rec });
	const heard: string[] = [];
	const say = (...parts: string[]) => r.onresult({ results: parts.map((transcript) => [{ transcript }]) });
	const one = voice.recognize('ar', (t) => heard.push(t));
	assert.equal(r.lang, 'ar-AE');
	say('two ');
	say('two ', 'invoices ');
	one.stop();
	assert.deepEqual([await one.done, heard], ['two invoices', ['two ', 'two invoices ']]);
	const two = voice.recognize('en', () => {});
	say('never mind');
	two.cancel();
	assert.equal(await two.done, '');
	const three = voice.recognize('en', () => {});
	r.onerror({ error: 'not-allowed' });
	await assert.rejects(three.done, { message: 'not-allowed' });
	residency.mode = 'ae';
	assert.equal(voice.browserRecognizer(), null);
});

/** The device's voices; `silent` ones never say they have finished. */
function synthesis(silent = false) {
	const s = {
		spoken: [] as { text: string; lang: string; voice: { voiceURI: string } | null; onend?: () => void }[],
		cancelled: 0,
		voices: [
			{ voiceURI: 'cloud', lang: 'en-US', localService: false },
			{ voiceURI: 'local', lang: 'en-GB', localService: true },
			{ voiceURI: 'mine', lang: 'EN-au', localService: false },
			{ voiceURI: 'arabic', lang: 'ar-SA', localService: false }
		],
		getVoices: () => s.voices,
		cancel: () => void s.cancelled++,
		speak(u: (typeof s.spoken)[number]) {
			s.spoken.push(u);
			if (!silent) queueMicrotask(() => u.onend?.());
		}
	};
	browser({ speechSynthesis: s, SpeechSynthesisUtterance: class { text: string; constructor(text: string) { this.text = text; } } });
	return s;
}

test('Replies are read with the voice chosen, else one on the device; residency keeps text off cloud voices', async () => {
	await voice.speak('c1', 'Hello', 'en', 'browser', '');
	assert.deepEqual(voice.voicesFor('en'), []);
	const s = synthesis();
	await voice.speak('c1', 'Hello', 'en', 'browser', 'mine');
	await voice.speak('c1', 'Hello', 'en', 'browser', 'gone');
	assert.deepEqual(s.spoken.map((u) => [u.text, u.lang, u.voice?.voiceURI]), [['Hello', 'en-US', 'mine'], ['Hello', 'en-US', 'local']]);
	await voice.speak('c1', '  ', 'en', 'browser', '');
	assert.equal(s.spoken.length, 2);
	residency.mode = 'ae';
	assert.deepEqual(voice.voicesFor('en').map((v) => v.voiceURI), ['local']);
	await voice.speak('c1', 'مرحبا', 'ar', 'browser', '');
	assert.equal(s.spoken.length, 2, 'the only Arabic voice is a cloud one');
});

test('A device voice that never finishes does not hold the conversation', async () => {
	const s = synthesis(true);
	mock.timers.enable({ apis: ['setTimeout'] });
	const done = voice.speak('c1', 'Hello', 'en', 'browser', '');
	mock.timers.tick(4000 + 5 * 120);
	await done;
	assert.equal(s.cancelled, 2);
	mock.timers.reset();
});

test('A cloud voice plays the server’s audio, can be stopped, and falls back to the device', async () => {
	const s = synthesis();
	const players: { src: string; paused: boolean; onended?: () => void; onpause?: () => void }[] = [];
	browser({
		speechSynthesis: s,
		Audio: class {
			paused = false;
			onpause?: () => void;
			src: string;
			constructor(src: string) { this.src = src; players.push(this); }
			async play() {}
			pause() { this.paused = true; this.onpause?.(); }
		}
	});
	const revoked = mock.method(URL, 'revokeObjectURL');
	const sent = server(() => ({ audio: 'data:audio/mpeg;base64,AAEC' }));
	const played = () => new Promise((r) => setTimeout(r, 20));
	const first = voice.speak('c1', 'Total: **5**', 'en', 'xai', '');
	await played();
	players[0].onended!();
	await first;
	assert.equal(sent[0].path, '/api/companies/c1/voice/speak');
	assert.equal(sent[0].json.language, 'en');
	assert.ok(!sent[0].json.text.includes('*'), 'no Markdown is read aloud');
	assert.equal(revoked.mock.callCount(), 1);
	const second = voice.speak('c1', 'More', 'en', 'google', '');
	await played();
	voice.stopSpeaking();
	await second;
	assert.deepEqual([players[1].paused, revoked.mock.callCount(), s.spoken.length], [true, 2, 0]);
	server(failed);
	await voice.speak('c1', 'Again', 'en', 'xai', '');
	assert.equal(s.spoken[0].text, 'Again');
	mock.restoreAll();
});

// --- A test call --------------------------------------------------------------------------------------------------

class Socket {
	static OPEN = 1;
	static last: Socket;
	readyState = 1;
	sent: { event: string; start?: object; media?: { payload: string } }[] = [];
	onopen!: () => void;
	onmessage!: (m: { data: string }) => void;
	onclose!: () => void;
	url: string;
	constructor(url: string) { this.url = url; Socket.last = this; }
	send(s: string) { this.sent.push(JSON.parse(s)); }
	close() { this.readyState = 3; this.onclose(); }
	get(v: object) { this.onmessage({ data: JSON.stringify(v) }); }
}

test('A test call streams the microphone in 20 ms frames and plays the assistant without gaps', async () => {
	browser({ WebSocket: Socket, navigator });
	const events: string[] = [];
	let ended = 0;
	const call = new BrowserCall((e) => events.push(e.event), () => ended++);
	await call.openMic();
	call.start('/api/calls/stream', 'tok');
	const ws = Socket.last;
	assert.equal(ws.url, 'wss://app.test/api/calls/stream');
	ws.onopen();
	assert.deepEqual(ws.sent.map((m) => m.event), ['connected', 'start']);
	assert.deepEqual(ws.sent[1].start, { streamSid: 'browser', customParameters: { t: 'tok' } });
	const ctx = contexts[0];
	const speak = (n: number) => ctx.processor!.onaudioprocess!({ inputBuffer: { getChannelData: () => new Float32Array(n).fill(0.5) } });
	speak(300); // 16 kHz: 150 samples at 8 kHz, short of a frame
	assert.equal(ws.sent.length, 2);
	speak(400);
	assert.deepEqual(ws.sent.slice(2).map((m) => Buffer.from(m.media!.payload, 'base64').length), [160, 160]);

	const payload = Buffer.from(encodeUlaw(new Float32Array(160).fill(0.25))).toString('base64');
	ws.get({ event: 'media', media: { payload } });
	ws.get({ event: 'media', media: { payload } });
	assert.deepEqual(ctx.played.map((p) => Number(p.at.toFixed(3))), [10.05, 10.07]);
	assert.ok(Math.abs(ctx.played[0].buffer!.samples![0] - 0.25) < 0.01);
	ctx.played[0].onended!();
	ws.get({ event: 'clear' }); // the person spoke over the assistant
	assert.deepEqual(ctx.played.map((p) => p.stopped), [false, true]);
	ws.get({ event: 'transcript', who: 'customer', text: 'Hi' });
	assert.deepEqual(events, ['media', 'media', 'clear', 'transcript']);

	call.hangUp();
	assert.equal(ws.sent.at(-1)!.event, 'stop');
	assert.deepEqual([ended, ctx.closed, ctx.processor!.disconnected, mic.getTracks()[0].stopped], [1, true, true, true]);
	call.hangUp();
	assert.equal(ended, 1);
});

test('A call given up before it started still lets the microphone go', async () => {
	let ended = 0;
	const call = new BrowserCall(() => {}, () => ended++);
	await call.openMic();
	call.hangUp();
	assert.deepEqual([ended, mic.getTracks()[0].stopped], [1, true]);
});
