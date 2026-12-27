// AI phone calls (docs/CALLS.md): types, and the audio side of a test call in the browser. A test call
// speaks the same Media Streams protocol as a phone line: 20 ms frames of 8 kHz G.711 µ-law, base64.

/** `languages`: ISO 639 codes the company's realtime model can hold a call in. */
export type CallInfo = { ai: boolean; phone: boolean; realtime: boolean; languages: string[]; hours: { start: number; end: number }; max_minutes: number };
export type CallStatus = 'queued' | 'ringing' | 'in_progress' | 'completed' | 'busy' | 'no_answer' | 'failed' | 'canceled';
export type CallRow = {
	id: string;
	customer_id: string | null;
	provider: 'twilio' | 'browser';
	status: CallStatus;
	outcome: string | null;
	created_at: string;
	started_at: string | null;
	ended_at: string | null;
	duration: number | null;
};
export type Said = { who: 'customer' | 'assistant'; text: string };
export type CallDetail = CallRow & {
	phone: string;
	goal: string;
	language: string;
	customer_name: string;
	transcript: Said[];
	/** Each line in the caller's app language, when the call was held in another one. */
	translation: string[] | null;
	ui_language: string;
	summary: string;
	next_step: string | null;
};

/** G.711 µ-law byte → linear 16-bit sample. */
export function ulawToPcm(u: number): number {
	u = ~u & 0xff;
	const t = (((u & 0x0f) << 3) + 0x84) << ((u & 0x70) >> 4);
	return u & 0x80 ? 0x84 - t : t - 0x84;
}

/** Linear 16-bit sample → G.711 µ-law byte. */
export function pcmToUlaw(s: number): number {
	const sign = s < 0 ? 0x80 : 0;
	let v = Math.min(Math.abs(Math.round(s)), 32635) + 0x84;
	let exp = 7;
	for (let mask = 0x4000; (v & mask) === 0 && exp > 0; mask >>= 1) exp--;
	const mantissa = (v >> (exp + 3)) & 0x0f;
	return ~(sign | (exp << 4) | mantissa) & 0xff;
}

/** Turns microphone samples at any rate into 8 kHz by averaging (enough for speech). Keeps the
 *  fractional position between chunks, so 44.1 kHz works as well as 48 kHz. */
export class Downsampler {
	private pos = 0;
	private acc = 0;
	private n = 0;
	private ratio: number;
	constructor(ratio: number) {
		this.ratio = ratio;
	}
	push(input: ArrayLike<number>): number[] {
		const out: number[] = [];
		for (let i = 0; i < input.length; i++) {
			this.acc += input[i];
			this.n++;
			if (++this.pos >= this.ratio) {
				out.push(this.acc / this.n);
				this.acc = this.n = 0;
				this.pos -= this.ratio;
			}
		}
		return out;
	}
}

/** Float samples (-1…1) → µ-law bytes. */
export const encodeUlaw = (f: ArrayLike<number>) => Uint8Array.from(Array.from(f, (x) => pcmToUlaw(Math.max(-1, Math.min(1, x)) * 32767)));
/** µ-law bytes → float samples. */
export const decodeUlaw = (b: Uint8Array) => Float32Array.from(b, (u) => ulawToPcm(u) / 32768);

const toB64 = (b: Uint8Array) => btoa(String.fromCharCode(...b));
const fromB64 = (s: string) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

export type StreamEvent = { event: string; who?: Said['who']; text?: string; name?: string; media?: { payload: string } };

/** A test call: the member's microphone plays the customer, the assistant answers through the speakers. */
export class BrowserCall {
	private onEvent: (e: StreamEvent) => void;
	private onEnd: () => void;
	private ctx: AudioContext;
	private ws: WebSocket | null = null;
	private mic: MediaStream | null = null;
	private node: ScriptProcessorNode | null = null;
	private playing: AudioBufferSourceNode[] = [];
	private next = 0;
	private pending: number[] = [];
	private closed = false;

	/** Create it in the click handler: browsers only start audio after a user gesture. */
	constructor(onEvent: (e: StreamEvent) => void, onEnd: () => void) {
		this.onEvent = onEvent;
		this.onEnd = onEnd;
		this.ctx = new AudioContext();
	}

	/** The microphone first: a refusal then leaves no call waiting on the server. */
	async openMic() {
		this.mic = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
		await this.ctx.resume();
	}

	start(stream: string, token: string) {
		const url = `${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}${stream}`;
		const ws = (this.ws = new WebSocket(url));
		const send = (v: object) => ws.readyState === WebSocket.OPEN && ws.send(JSON.stringify(v));
		ws.onopen = () => {
			send({ event: 'connected', protocol: 'Call', version: '1.0.0' });
			send({ event: 'start', streamSid: 'browser', start: { streamSid: 'browser', customParameters: { t: token } } });
			const down = new Downsampler(this.ctx.sampleRate / 8000);
			const source = this.ctx.createMediaStreamSource(this.mic!);
			// shortcut: ScriptProcessorNode is deprecated but needs no extra module (CSP); move to an AudioWorklet if Chrome drops it.
			this.node = this.ctx.createScriptProcessor(2048, 1, 1);
			this.node.onaudioprocess = (e) => {
				this.pending.push(...down.push(e.inputBuffer.getChannelData(0)));
				while (this.pending.length >= 160) send({ event: 'media', streamSid: 'browser', media: { payload: toB64(encodeUlaw(this.pending.splice(0, 160))) } });
			};
			source.connect(this.node);
			this.node.connect(this.ctx.destination); // outputs silence; a processor only runs when connected
		};
		ws.onmessage = (m) => {
			const v = JSON.parse(m.data as string) as StreamEvent;
			if (v.event === 'media' && v.media) this.play(fromB64(v.media.payload));
			else if (v.event === 'clear') this.clear();
			this.onEvent(v);
		};
		ws.onclose = () => this.close();
	}

	private play(ulaw: Uint8Array) {
		const pcm = decodeUlaw(ulaw);
		const buf = this.ctx.createBuffer(1, pcm.length, 8000);
		buf.copyToChannel(pcm, 0);
		const src = this.ctx.createBufferSource();
		src.buffer = buf;
		src.connect(this.ctx.destination);
		const at = Math.max(this.ctx.currentTime + 0.05, this.next);
		src.start(at);
		this.next = at + buf.duration;
		this.playing.push(src);
		src.onended = () => (this.playing = this.playing.filter((s) => s !== src));
	}

	/** The person spoke over the assistant: drop what is queued to play. */
	private clear() {
		for (const s of this.playing) s.stop();
		this.playing = [];
		this.next = 0;
	}

	hangUp() {
		if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify({ event: 'stop', streamSid: 'browser' }));
		this.close();
	}

	private close() {
		if (this.closed) return;
		this.closed = true;
		this.ws?.close();
		this.node?.disconnect();
		this.mic?.getTracks().forEach((t) => t.stop());
		void this.ctx.close();
		this.onEnd();
	}
}
