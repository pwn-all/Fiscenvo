<script lang="ts">
	// Floating AI assistant: chats are stored (encrypted) on the server for 90 days.
	import { tick } from 'svelte';
	import { ApiError, del, endUnanswered, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { i18n, intlLocale, t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { formatMessage } from '#lib/chat.ts';
	import { safeUrl } from '#lib/validators.ts';
	import { lightDismiss } from '#lib/dismiss.ts';
	import type { AiSettings, Chat, ChatSummary } from '#lib/types.ts';
	import { browserRecognizer, loadPrefs, recognize, savePrefs, speak, startRecording, stopSpeaking, transcribe, type VoiceInfo } from '#lib/voice.ts';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();

	const MAX = 4000;
	let el: HTMLDialogElement;
	let list = $state<HTMLElement | null>(null);
	let input = $state<HTMLTextAreaElement | null>(null);
	let view = $state<'chat' | 'history'>('chat');
	let ready = $state<boolean | null>(null); // AI configured?
	let chat = $state<Chat | null>(null);
	let history = $state<ChatSummary[] | null>(null);
	let text = $state('');
	let pending = $state<string | null>(null); // the user message being answered
	let error = $state('');
	let deciding = $state<string | null>(null); // prepared action being confirmed or cancelled

	// Voice ------------------------------------------------------------------------------------
	let voice = $state<VoiceInfo | null>(null);
	let prefs = $state(loadPrefs());
	let rec = $state<'idle' | 'recording' | 'transcribing'>('idle');
	let level = $state(0);
	let elapsed = $state(0);
	let handsFree = $state<null | 'listening' | 'thinking' | 'speaking'>(null);
	let heard = $state(''); // live transcript in hands-free mode
	let speaking = $state(false);
	let voiceError = $state('');
	let capturing: { stop(): void; cancel(): void } | null = null;
	const lang = $derived<'en' | 'ar'>(i18n.locale === 'ar' ? 'ar' : 'en');
	// Which engine captures speech here: the company's cloud engine, or the browser's recogniser.
	const engine = $derived.by(() => {
		if (!voice || voice.engine === 'off') return null;
		if (voice.engine === 'browser') return prefs.browserStt && browserRecognizer() ? 'browser' : null;
		return typeof MediaRecorder !== 'undefined' && !!navigator.mediaDevices ? 'cloud' : null;
	});
	const canSpeak = $derived((voice && voice.speaker !== 'browser') || typeof speechSynthesis !== 'undefined');

	// The draft and the chat stay in the component, so a tap outside loses nothing.
	$effect(() => lightDismiss(el, () => el.close()));

	async function open() {
		el.showModal();
		if (ready === null) {
			try {
				const ai = await get<AiSettings & { voice?: VoiceInfo }>(`/api/companies/${cid}/ai`);
				ready = ai.ai_enabled && ai.provider !== 'none' && ai.has_api_key && ai.consent;
				voice = ai.voice ?? null;
			} catch {
				ready = false;
			}
		}
		await focusInput();
	}

	function micError(e: unknown): string {
		const name = e instanceof DOMException ? e.name : '';
		if (name === 'NotAllowedError' || name === 'SecurityError' || (e instanceof Error && e.message === 'not-allowed')) return t('voice.mic_denied');
		if (name === 'NotFoundError' || (e instanceof Error && e.message === 'unsupported')) return t('voice.unsupported');
		if (e instanceof ApiError && e.fields.audio) return t('voice.not_understood');
		return errorText(e);
	}

	/** Listens once. Resolves with the words, '' when nothing was recognised, null when stopped or silent. */
	async function capture(handsfree: boolean, onWords: (words: string) => void): Promise<string | null> {
		voiceError = '';
		stopSpeaking();
		elapsed = 0;
		const timer = setInterval(() => elapsed++, 1000);
		try {
			if (engine === 'browser') {
				const r = recognize(lang, onWords);
				capturing = r;
				rec = 'recording';
				return (await r.done) || null;
			}
			const r = await startRecording({ onLevel: (l) => (level = l), silenceMs: handsfree ? 1300 : undefined, idleMs: handsfree ? 15_000 : undefined });
			capturing = r;
			rec = 'recording';
			const audio = await r.done;
			if (!audio) return null;
			rec = 'transcribing';
			const words = (await transcribe(cid, audio, lang)).trim();
			onWords(words);
			return words;
		} catch (e) {
			voiceError = micError(e);
			return null;
		} finally {
			clearInterval(timer);
			capturing = null;
			rec = 'idle';
			level = 0;
		}
	}

	async function dictate() {
		if (rec === 'recording') return capturing?.stop();
		if (rec !== 'idle' || pending) return;
		const before = text.trim();
		const join = (words: string) => (before && words ? `${before} ${words}` : before || words);
		const words = await capture(false, (w) => (text = join(w)));
		if (words === null) return;
		if (!words) return void (voiceError = t('voice.not_understood'));
		text = join(words);
		if (prefs.autoSend) send();
		else focusInput();
	}

	// Tap to toggle, or hold and release; the keyboard toggles through click.
	let fromPointer = false;
	let pressStarted = false;
	let pressedAt = 0;
	function micDown(e: PointerEvent) {
		if (e.button !== 0) return;
		fromPointer = true;
		pressStarted = rec === 'idle';
		pressedAt = Date.now();
		if (pressStarted) dictate();
	}
	function micUp() {
		if (pressStarted && rec === 'recording' && Date.now() - pressedAt > 400) capturing?.stop();
	}
	function micClick() {
		if (!fromPointer) return void dictate();
		fromPointer = false;
		if (!pressStarted && rec === 'recording') capturing?.stop();
	}

	async function say(reply: string) {
		speaking = true;
		try {
			await speak(cid, reply, lang, voice?.speaker ?? 'browser', prefs.voiceURI);
		} finally {
			speaking = false;
		}
	}

	async function startHandsFree() {
		if (!engine || handsFree) return;
		handsFree = 'listening';
		while (handsFree) {
			handsFree = 'listening';
			heard = '';
			const words = await capture(true, (w) => (heard = w));
			if (!handsFree) break;
			if (words === null) {
				if (!voiceError) toast(t('voice.idle_end'));
				break;
			}
			if (!words) continue;
			handsFree = 'thinking';
			const reply = await send(words);
			if (!handsFree || !reply) break;
			handsFree = 'speaking';
			await say(reply);
		}
		handsFree = null;
		heard = '';
	}

	function stopVoice() {
		handsFree = null;
		capturing?.cancel();
		stopSpeaking();
	}

	function toggleSpeak() {
		prefs.speak = !prefs.speak;
		savePrefs(prefs);
		if (!prefs.speak) stopSpeaking();
	}

	async function focusInput() {
		await tick();
		input?.focus();
	}

	async function scrollDown() {
		await tick();
		list?.scrollTo({ top: list.scrollHeight });
	}

	/** Sends a message; resolves with the assistant's reply text (null on failure). */
	async function send(message = text): Promise<string | null> {
		message = message.trim();
		if (!message || pending) return null;
		pending = message;
		error = '';
		text = '';
		let reply: string | null = null;
		scrollDown();
		try {
			chat = chat
				? await post<Chat>(`/api/companies/${cid}/chats/${chat.id}/messages`, { message })
				: await post<Chat>(`/api/companies/${cid}/chats`, { message });
			history = null; // titles and order changed
			const last = chat.messages.at(-1);
			reply = last?.role === 'assistant' ? last.text : null;
			if (reply && prefs.speak && !handsFree) say(reply);
		} catch (e) {
			if (e instanceof ApiError && e.error === 'ai_not_configured') ready = false;
			error = errorText(e);
			text = message; // keep it for a retry
		} finally {
			pending = null;
			scrollDown();
			if (!handsFree) focusInput();
		}
		return reply;
	}

	/** Confirm or cancel an action the assistant prepared (issue, submit, delete, approve). */
	async function decide(action: string, confirm: boolean) {
		if (!chat || deciding) return;
		deciding = action;
		try {
			chat = await post<Chat>(`/api/companies/${cid}/chats/${chat.id}/actions/${action}`, { confirm });
			scrollDown();
		} catch (e) {
			toastError(e);
			if (e instanceof ApiError && e.error === 'saved_before') await openChat(chat.id); // as it was decided first
		} finally {
			deciding = null;
		}
	}

	function onKey(e: KeyboardEvent) {
		if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
			e.preventDefault();
			send();
		}
	}

	function newChat() {
		chat = null;
		error = '';
		view = 'chat';
		focusInput();
	}

	async function showHistory() {
		view = view === 'history' ? 'chat' : 'history';
		if (view === 'history' && !history) {
			try {
				history = await get<ChatSummary[]>(`/api/companies/${cid}/chats`);
			} catch (e) {
				toastError(e);
				view = 'chat';
			}
		}
	}

	async function openChat(id: string) {
		endUnanswered((w) => w.at.includes(`/chats/${id}/`)); // the chat shows itself what was done
		try {
			chat = await get<Chat>(`/api/companies/${cid}/chats/${id}`);
			view = 'chat';
			error = '';
			scrollDown();
		} catch (e) {
			toastError(e);
		}
	}

	async function removeChat(c: ChatSummary) {
		const ok = await ask({ title: t('chat.delete_title'), body: t('chat.delete_body'), confirm: t('common.delete'), danger: true });
		if (!ok) return;
		try {
			await del(`/api/companies/${cid}/chats/${c.id}`);
			history = (history ?? []).filter((h) => h.id !== c.id);
			if (chat?.id === c.id) chat = null;
			toast(t('chat.deleted'));
		} catch (e) {
			toastError(e);
		}
	}

	function ago(iso: string): string {
		const s = (Date.parse(iso) - Date.now()) / 1000;
		const rtf = new Intl.RelativeTimeFormat(intlLocale(), { numeric: 'auto' });
		for (const [unit, size] of [['day', 86400], ['hour', 3600], ['minute', 60]] as const) {
			if (Math.abs(s) >= size) return rtf.format(Math.round(s / size), unit);
		}
		return rtf.format(0, 'minute');
	}

	const suggestions = $derived([t('chat.s1'), t('chat.s2'), t('chat.s3'), t('chat.s4')]);

	const MIC = 'M12 15a3 3 0 0 0 3-3V6a3 3 0 0 0-6 0v6a3 3 0 0 0 3 3zM19 11a7 7 0 0 1-14 0M12 18v3M8 21h8';
	const STOP = 'M7 7h10v10H7z';
	const SPEAKER = 'M11 5 6 9H3v6h3l5 4zM15.5 8.5a5 5 0 0 1 0 7M18.5 5.5a9 9 0 0 1 0 13';
	const SPEAKER_OFF = 'M11 5 6 9H3v6h3l5 4zM22 9l-6 6M16 9l6 6';
	const HEADSET = 'M3 18v-6a9 9 0 0 1 18 0v6M21 19a2 2 0 0 1-2 2h-1v-6h3zM3 19a2 2 0 0 0 2 2h1v-6H3z';
</script>

<!-- Voice glyphs (stroke icons in the Icon style). -->
{#snippet glyph(d: string, size: number)}
	<svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path {d} /></svg>
{/snippet}

<button type="button" class="fab no-print" aria-label={t('chat.open')} aria-haspopup="dialog" onclick={open}>
	<Icon name="chat" size={26} />
</button>

<!-- Native modal <dialog>: focus trap, Esc to close, inert page behind. -->
<dialog
	bind:this={el}
	class="panel"
	aria-labelledby="chat-title"
	onclose={stopVoice}
	oncancel={(e) => {
		// Esc first stops listening or speaking; a second Esc closes the chat.
		if (rec === 'recording' || handsFree || speaking) {
			e.preventDefault();
			stopVoice();
		}
	}}
>
	<header data-handle>
		<h2 id="chat-title">{t('chat.title')}</h2>
		<div class="row tools">
			<button type="button" class="btn ghost sm" onclick={newChat} disabled={!!pending}><Icon name="plus" size={16} />{t('chat.new')}</button>
			<button type="button" class="btn ghost sm" aria-pressed={view === 'history'} onclick={showHistory}>{t('chat.history')}</button>
			<button type="button" class="btn ghost icon" aria-label={t('common.close')} onclick={() => el.close()}><Icon name="x" /></button>
		</div>
	</header>

	{#if ready === false}
		<div class="body stack setup">
			<Icon name="chat" size={36} />
			<h3>{t('chat.setup_title')}</h3>
			<p class="muted">{t('chat.setup_body')}</p>
			{#if isAdmin()}
				<a class="btn primary" href="/c/{cid}/settings?tab=ai" onclick={() => el.close()}>{t('chat.setup_link')}</a>
			{:else}
				<p class="small muted">{t('chat.setup_ask')}</p>
			{/if}
		</div>
	{:else if view === 'history'}
		<div class="body">
			{#if !history}
				<div class="skeleton" style="height: 120px"></div>
			{:else if !history.length}
				<p class="muted">{t('chat.empty_history')}</p>
			{:else}
				<ul class="history">
					{#each history as h (h.id)}
						<li>
							<button type="button" class="item" onclick={() => openChat(h.id)}>
								<span class="strong ellipsis" dir="auto">{h.title}</span>
								<span class="small muted">{ago(h.updated_at)} · {t('chat.deleted_on', { date: date(h.expires_at) })}</span>
							</button>
							<button type="button" class="btn ghost icon sm" aria-label={t('chat.delete')} onclick={() => removeChat(h)}><Icon name="trash" size={16} /></button>
						</li>
					{/each}
				</ul>
			{/if}
		</div>
	{:else}
		<div class="body messages" bind:this={list} aria-live="polite">
			<!-- Where the conversation goes, as the chat's first message rather than a footer under the input. -->
			<div class="msg assistant notice"><div class="bubble small muted">{t('chat.privacy')}{#if engine === 'browser'}{' '}{t('voice.browser_note')}{/if}</div></div>
			{#if !chat && !pending}
				<div class="stack hello">
					<h3>{t('chat.hello')}</h3>
					<p class="small muted">{t('chat.hello_sub')}</p>
					<div class="stack tight">
						{#each suggestions as s (s)}
							<button type="button" class="btn suggestion" onclick={() => send(s)} disabled={ready === null}>{s}</button>
						{/each}
					</div>
				</div>
			{/if}
			{#each chat?.messages ?? [] as m, i (i)}
				<div class="msg {m.role}">
					<div class="bubble" dir="auto">
						{#each formatMessage(m.text) as line, j (j)}
							<span class="line">{#each line as seg, k (k)}{#if seg.bold}<strong>{seg.text}</strong>{:else}{seg.text}{/if}{/each}</span>
						{/each}
					</div>
					{#each m.actions ?? [] as a, k (k)}
						<div class="action {a.ok ? 'ok' : 'fail'}">
							<span aria-label={a.ok ? t('chat.ok') : t('chat.failed')}>{a.ok ? '✓' : '✗'}</span>
							<span class="grow">{a.summary}</span>
							{#if a.link}<a class="btn sm" href={safeUrl(a.link)} onclick={() => el.close()}>{t('chat.open_link')}</a>{/if}
						</div>
					{/each}
					{#each m.pending ?? [] as p (p.id)}
						<div class="action confirm" class:done={p.state !== 'pending'} role="group" aria-label={t('intg.needs_confirmation')}>
							<Icon name="alert" size={16} />
							<span class="grow">{p.summary}</span>
							{#if p.state === 'pending'}
								<span class="row">
									<button type="button" class="btn ghost sm" onclick={() => decide(p.id, false)} disabled={!!deciding}>{t('common.cancel')}</button>
									<button type="button" class="btn primary sm" onclick={() => decide(p.id, true)} disabled={!!deciding}>
										{deciding === p.id ? t('common.loading') : t('common.confirm')}
									</button>
								</span>
							{:else}
								<span class="badge {p.state === 'confirmed' ? 'ok' : ''}">{p.state === 'confirmed' ? t('intg.confirmed') : t('intg.cancelled')}</span>
							{/if}
						</div>
					{/each}
				</div>
			{/each}
			{#if pending}
				<div class="msg user"><div class="bubble" dir="auto">{pending}</div></div>
				<div class="msg assistant"><div class="bubble typing" role="status"><span class="dots" aria-hidden="true"><i></i><i></i><i></i></span>{t('chat.thinking')}</div></div>
			{/if}
			{#if error}<p class="err" role="alert">{error}</p>{/if}
		</div>

		<form class="composer" onsubmit={(e) => (e.preventDefault(), send())}>
			{#if handsFree}
				<div class="handsfree" role="status" aria-live="polite">
					<div class="orb" class:live={handsFree === 'listening'} class:browser={engine === 'browser'} style="--level: {level}">
						{@render glyph(handsFree === 'speaking' ? SPEAKER : MIC, 34)}
					</div>
					<p class="strong">
						{handsFree === 'listening' ? (rec === 'transcribing' ? t('voice.transcribing') : t('voice.listening')) : handsFree === 'thinking' ? t('chat.thinking') : t('voice.speaking')}
					</p>
					{#if heard}<p class="small heard" dir="auto">{heard}</p>{/if}
					<p class="small muted">{t('voice.handsfree_hint')}</p>
					<button type="button" class="btn danger solid stop" onclick={stopVoice}>{t('voice.handsfree_stop')}</button>
				</div>
			{:else}
				<textarea
					bind:this={input}
					bind:value={text}
					rows="2"
					maxlength={MAX}
					dir="auto"
					placeholder={t('chat.placeholder')}
					aria-label={t('chat.placeholder')}
					onkeydown={onKey}
					disabled={ready === null}
				></textarea>
				<div class="row between">
					{#if rec === 'recording'}
						<span class="small rec" role="status"><i aria-hidden="true"></i>{t('voice.listening')} {elapsed}s</span>
					{:else if rec === 'transcribing'}
						<span class="small muted" role="status">{t('voice.transcribing')}</span>
					{:else}
						<span class="small muted" aria-hidden="true">{text.length}/{MAX}</span>
					{/if}
					<div class="row voice-tools">
						{#if rec === 'recording'}
							<button type="button" class="btn ghost icon sm" aria-label={t('voice.cancel')} title={t('voice.cancel')} onclick={() => capturing?.cancel()}><Icon name="x" size={16} /></button>
						{:else}
							{#if canSpeak}
								<button type="button" class="btn ghost icon sm" aria-pressed={prefs.speak} aria-label={t('voice.speak_toggle')} title={t('voice.speak_toggle')} onclick={toggleSpeak}>
									{@render glyph(prefs.speak ? SPEAKER : SPEAKER_OFF, 18)}
								</button>
							{/if}
							{#if engine}
								<button type="button" class="btn ghost icon sm" aria-label={t('voice.handsfree_start')} title={t('voice.handsfree')} onclick={startHandsFree} disabled={!!pending || ready !== true}>
									{@render glyph(HEADSET, 18)}
								</button>
							{/if}
						{/if}
						{#if engine}
							<button
								type="button"
								class="mic"
								class:on={rec === 'recording'}
								class:browser={engine === 'browser'}
								style="--level: {level}"
								aria-pressed={rec === 'recording'}
								aria-label={rec === 'recording' ? t('voice.stop') : t('voice.start_label')}
								title={rec === 'recording' ? t('voice.stop') : t('voice.start')}
								disabled={!!pending || rec === 'transcribing' || ready !== true}
								onpointerdown={micDown}
								onpointerup={micUp}
								onpointercancel={micUp}
								onclick={micClick}
							>
								{@render glyph(rec === 'recording' ? STOP : MIC, 18)}
							</button>
						{/if}
						<button type="submit" class="btn primary sm" disabled={!text.trim() || !!pending || rec !== 'idle'}><Icon name="send" size={16} />{t('chat.send')}</button>
					</div>
				</div>
				{#if voiceError}<p class="err small" role="alert">{voiceError}</p>{/if}
			{/if}
		</form>
	{/if}
</dialog>

<style>
	.fab {
		position: fixed;
		z-index: 25;
		inset-inline-end: 20px;
		inset-block-end: 20px;
		width: 56px;
		height: 56px;
		display: grid;
		place-items: center;
		border: 0;
		border-radius: 50%;
		background: var(--accent);
		color: var(--accent-contrast);
		box-shadow: 0 8px 24px color-mix(in srgb, var(--accent) 40%, transparent);
		cursor: pointer;
	}
	.fab:hover {
		filter: brightness(1.05);
	}
	@media (max-width: 639px) {
		/* Above the bottom tab bar. */
		.fab {
			inset-block-end: calc(96px + env(safe-area-inset-bottom));
			inset-inline-end: 14px;
			width: 52px;
			height: 52px;
		}
	}
	/* The invoice editor's sticky checkout bar owns the bottom edge on smaller screens. */
	@media (max-width: 1099px) {
		:global(body:has(form.editor > .side)) .fab {
			display: none;
		}
	}

	.panel {
		margin: 0;
		inset: auto;
		inset-inline-end: 20px;
		inset-block-end: 20px;
		width: min(420px, calc(100vw - 40px));
		height: min(680px, calc(100dvh - 40px));
		max-width: none;
		max-height: none;
		padding: 0;
		border: 1px solid var(--border);
		border-radius: 16px;
		background: var(--surface);
		color: var(--text);
		box-shadow: 0 20px 60px rgb(0 0 0 / 0.25);
		overflow: hidden;
	}
	.panel[open] {
		display: flex;
		flex-direction: column;
	}
	.panel::backdrop {
		background: rgb(9 9 11 / 0.2);
	}
	@media (max-width: 639px) {
		/* A bottom sheet with backdrop left above it to tap; swipe its header down to close. */
		.panel {
			inset: auto 0 0;
			width: 100vw;
			height: 88dvh;
			border-radius: 16px 16px 0 0;
			border: 0;
		}
		.panel::backdrop {
			background: rgb(9 9 11 / 0.45);
		}
	}
	header {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		padding: 10px 10px 10px var(--s3);
		border-block-end: 1px solid var(--border);
	}
	/* On phones the header is the handle to swipe the sheet down. */
	@media (max-width: 639px) {
		header {
			position: relative;
			padding-block-start: 18px;
			touch-action: none;
		}
		header::before {
			content: '';
			position: absolute;
			top: 6px;
			inset-inline-start: calc(50% - 20px);
			width: 40px;
			height: 5px;
			border-radius: 3px;
			background: var(--surface-3);
		}
	}
	header h2 {
		font-size: 1.05rem;
	}
	.tools {
		gap: 2px;
	}
	.body {
		flex: 1;
		overflow-y: auto;
		padding: var(--s2) var(--s3);
	}
	.setup {
		align-items: center;
		justify-content: center;
		text-align: center;
	}
	.messages {
		display: flex;
		flex-direction: column;
		gap: 10px;
	}
	.hello {
		margin-block: auto;
	}
	.suggestion {
		justify-content: flex-start;
		text-align: start;
		white-space: normal;
		height: auto;
		padding-block: 8px;
	}
	.msg {
		display: flex;
		flex-direction: column;
		gap: 6px;
		max-width: 88%;
	}
	.msg.user {
		align-self: flex-end;
		align-items: flex-end;
	}
	.msg.assistant {
		align-self: flex-start;
	}
	.bubble {
		padding: 9px 12px;
		border-radius: 14px;
		background: var(--subtle, color-mix(in srgb, var(--text) 6%, transparent));
		overflow-wrap: anywhere;
		line-height: 1.45;
	}
	.user .bubble {
		background: var(--accent);
		color: var(--accent-contrast);
		white-space: pre-wrap;
	}
	.line {
		display: block;
		min-height: 1.2em;
	}
	.action {
		display: flex;
		align-items: center;
		gap: 8px;
		padding: 8px 10px;
		border: 1px solid var(--border);
		border-radius: 10px;
		font-size: 0.9rem;
	}
	.action.ok > span:first-child {
		color: var(--ok, #0e7c66);
		font-weight: 700;
	}
	.action.fail > span:first-child {
		color: var(--danger, #b42318);
		font-weight: 700;
	}
	.action.confirm {
		flex-wrap: wrap;
		border-color: color-mix(in srgb, var(--warn) 45%, transparent);
		background: var(--warn-soft);
	}
	.action.confirm > :global(svg) {
		color: var(--warn);
		flex: none;
	}
	/* Everything a confirmation does is readable: a long address or text wraps, never runs out of the card. */
	.action.confirm > .grow {
		min-width: 0;
		overflow-wrap: anywhere;
	}
	.action.confirm.done {
		background: none;
		border-color: var(--border);
	}
	.typing {
		display: flex;
		align-items: center;
		gap: 8px;
		color: var(--muted);
	}
	.dots {
		display: inline-flex;
		gap: 3px;
	}
	.dots i {
		width: 6px;
		height: 6px;
		border-radius: 50%;
		background: currentColor;
		animation: blink 1.2s infinite ease-in-out;
	}
	.dots i:nth-child(2) {
		animation-delay: 0.2s;
	}
	.dots i:nth-child(3) {
		animation-delay: 0.4s;
	}
	@keyframes blink {
		0%,
		80%,
		100% {
			opacity: 0.25;
		}
		40% {
			opacity: 1;
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.dots i {
			animation: none;
		}
	}
	.composer {
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: 10px var(--s3) calc(10px + env(safe-area-inset-bottom));
		border-block-start: 1px solid var(--border);
	}
	.composer textarea {
		resize: none;
		min-height: 52px;
		max-height: 160px;
	}
	.notice .bubble {
		background: transparent;
		border: 1px dashed var(--border-strong);
	}
	.voice-tools {
		flex-wrap: nowrap;
		gap: 4px;
	}
	/* Microphone: a soft ring follows the voice level while recording. */
	.mic {
		position: relative;
		display: grid;
		place-items: center;
		width: 36px;
		height: 36px;
		border: 0;
		border-radius: 50%;
		background: var(--surface-2);
		color: var(--text);
		cursor: pointer;
		touch-action: none;
		user-select: none;
		-webkit-touch-callout: none;
		transition: background 0.2s var(--ease), color 0.2s var(--ease);
	}
	.mic:disabled {
		opacity: 0.5;
		cursor: not-allowed;
	}
	.mic.on {
		background: var(--danger);
		color: var(--ink);
	}
	.mic::before,
	.orb::before {
		content: '';
		position: absolute;
		inset: -4px;
		border-radius: 50%;
		background: color-mix(in srgb, var(--danger) 28%, transparent);
		transform: scale(calc(1 + var(--level, 0) * 0.9));
		opacity: 0;
		transition: transform 0.08s linear, opacity 0.2s var(--ease);
		pointer-events: none;
	}
	.mic.on::before {
		opacity: 1;
	}
	.mic.on.browser::before,
	.orb.live.browser::before {
		animation: breathe 1.4s ease-in-out infinite;
	}
	@keyframes breathe {
		50% {
			transform: scale(1.35);
		}
	}
	.rec {
		display: inline-flex;
		align-items: center;
		gap: 6px;
		color: var(--danger);
		font-variant-numeric: tabular-nums;
	}
	.rec i {
		width: 8px;
		height: 8px;
		border-radius: 50%;
		background: currentColor;
	}
	/* Hands-free conversation: one big target, readable from arm's length. */
	.handsfree {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 8px;
		padding: var(--s2) 0 4px;
		text-align: center;
	}
	.orb {
		position: relative;
		display: grid;
		place-items: center;
		width: 88px;
		height: 88px;
		margin-block-end: 6px;
		border-radius: 50%;
		background: var(--accent);
		color: var(--accent-contrast);
	}
	.orb::before {
		inset: -10px;
		background: var(--accent-soft);
		transform: scale(calc(1 + var(--level, 0) * 0.5));
	}
	.orb.live::before {
		opacity: 1;
	}
	.heard {
		max-width: 100%;
		overflow-wrap: anywhere;
	}
	.handsfree .stop {
		min-width: 160px;
		min-height: 52px;
		margin-block-start: 6px;
		font-size: 1.05rem;
	}
	@media (prefers-reduced-motion: reduce) {
		.mic::before,
		.orb::before {
			transform: none !important;
			animation: none !important;
		}
	}
	.history {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.history li {
		display: flex;
		align-items: center;
		gap: 6px;
		border-block-end: 1px solid var(--border);
	}
	.item {
		flex: 1;
		min-width: 0;
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 2px;
		padding: 10px 4px;
		text-align: start;
		font: inherit;
		color: inherit;
		background: none;
		border: 0;
		cursor: pointer;
	}
	.ellipsis {
		max-width: 100%;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	@media print {
		.fab,
		.panel {
			display: none !important;
		}
	}
</style>
