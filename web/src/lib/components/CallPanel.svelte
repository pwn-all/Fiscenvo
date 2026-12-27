<script lang="ts">
	// AI calls with one customer: place a phone call or a test call in the browser, follow it live, and
	// read the transcript and summary afterwards (docs/CALLS.md).
	import { onDestroy, untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, poll, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { i18n, intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { BrowserCall, type CallDetail, type CallInfo, type CallRow, type Said } from '#lib/calls.ts';
	import type { Customer } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid, customer, onchange }: { cid: string; customer: Customer; onchange?: () => void } = $props();
	const base = $derived(`/api/companies/${cid}/calls`);

	let info = $state<CallInfo | null>(null);
	let calls = $state<CallRow[]>([]);
	let error = $state('');
	let errors = $state<Record<string, string>>({});
	let goal = $state(page.url.searchParams.get('goal') ?? '');
	let phone = $state(untrack(() => customer.phone ?? ''));
	let language = $state<string>(i18n.locale);
	let original = $state(false);
	let voicemail = $state('');
	let record = $state(false);
	let busy = $state(false);

	type Live = { id: string; provider: CallRow['provider']; status: string; lines: Said[]; tools: string[]; connecting: boolean };
	let live = $state<Live | null>(null);
	let browserCall: BrowserCall | null = null;
	let timer: ReturnType<typeof setInterval> | undefined;
	let open = $state<CallDetail | null>(null);

	async function load() {
		error = '';
		try {
			[info, calls] = await Promise.all([get<CallInfo>(`${base}/info`), get<CallRow[]>(`${base}?customer_id=${customer.id}`)]);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		void [cid, customer.id];
		untrack(load);
	});

	/** Follows a call until it has ended, then shows its transcript and summary. */
	function follow(id: string) {
		clearInterval(timer);
		timer = setInterval(async () => {
			try {
				const d = await poll<CallDetail>(`${base}/${id}`);
				if (live?.id === id && live.provider === 'twilio') live.status = d.status;
				if (d.ended_at) {
					clearInterval(timer);
					live = null;
					open = d;
					await load();
					onchange?.();
				}
			} catch {
				/* keep polling: the summary may still be written */
			}
		}, 1500);
	}

	async function callNow() {
		busy = true;
		errors = {};
		try {
			const body = { customer_id: customer.id, goal, phone, language, ui_language: i18n.locale, voicemail: voicemail.trim() || undefined, record };
			const { id } = await post<{ id: string }>(base, body);
			live = { id, provider: 'twilio', status: 'ringing', lines: [], tools: [], connecting: false };
			toast(t('call.placed', { phone }));
			follow(id);
		} catch (e) {
			errors = fieldErrors(e);
			if (!Object.keys(errors).length) toastError(e);
		} finally {
			busy = false;
		}
	}

	async function testCall() {
		busy = true;
		errors = {};
		// Created inside the click: audio may only start after a user gesture.
		const call = new BrowserCall(
			(e) => {
				if (!live) return;
				live.connecting = false;
				if (e.event === 'transcript' && e.who && e.text) live.lines.push({ who: e.who, text: e.text });
				if (e.event === 'tool' && e.name) live.tools.push(e.name);
			},
			() => {
				browserCall = null;
				if (live) follow(live.id);
			}
		);
		try {
			await call.openMic();
			// The page was left while the microphone prompt was open: release the mic, create nothing.
			if (destroyed) return call.hangUp();
			const r = await post<{ id: string; stream: string; token: string }>(`${base}/test`, { customer_id: customer.id, goal, language, ui_language: i18n.locale });
			if (destroyed) return call.hangUp();
			live = { id: r.id, provider: 'browser', status: 'in_progress', lines: [], tools: [], connecting: true };
			browserCall = call;
			call.start(r.stream, r.token);
		} catch (e) {
			call.hangUp();
			if (e instanceof DOMException && e.name === 'NotAllowedError') toast(t('call.mic_denied'), 'err');
			else {
				errors = fieldErrors(e);
				if (!Object.keys(errors).length) toastError(e);
			}
		} finally {
			busy = false;
		}
	}

	async function hangUp() {
		if (!live) return;
		if (browserCall) browserCall.hangUp();
		else await post(`${base}/${live.id}/hangup`).catch(toastError);
	}

	async function show(c: CallRow) {
		if (open?.id === c.id) return (open = null);
		try {
			open = await get<CallDetail>(`${base}/${c.id}`);
			// Translated for whoever placed the call: another member reading in another language starts on the original.
			original = !!open.translation && (open.ui_language || 'en') !== i18n.locale;
		} catch (e) {
			toastError(e);
		}
	}

	let destroyed = false;
	onDestroy(() => {
		destroyed = true;
		clearInterval(timer);
		browserCall?.hangUp();
	});

	// Language names in the app language; the app language and English first, then by name.
	const languageOpts = $derived.by(() => {
		const names = new Intl.DisplayNames([intlLocale()], { type: 'language' });
		const first = [i18n.locale, 'en', 'ar'];
		return (info?.languages ?? [])
			.map((c) => ({ value: c, label: names.of(c) ?? c, rank: first.includes(c) ? first.indexOf(c) : first.length }))
			.sort((a, b) => a.rank - b.rank || a.label.localeCompare(b.label, intlLocale()))
			.map(({ value, label }) => ({ value, label }));
	});
	$effect(() => {
		// Start in the app language when the model speaks it, otherwise English.
		if (info && !info.languages.includes(language)) language = info.languages.includes(i18n.locale) ? i18n.locale : 'en';
	});
	const duration = (s: number | null) => (s == null ? '' : t('call.duration', { min: Math.floor(s / 60), sec: s % 60 }));
	const ready = $derived(!!info?.realtime && !!goal.trim() && !live && !busy);
</script>

<div class="stack loose">
<section class="card stack">
	<div class="stack tight">
		<h2 class="row"><Icon name="phone" size={20} />{t('call.title')}</h2>
		<p class="muted small">{t('call.intro')}</p>
	</div>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	{#if info}
		{#if !info.ai}
			<div class="alert warn" role="status">{t('call.no_ai')}</div>
		{:else if !info.realtime}
			<div class="alert warn" role="status">{t('call.no_realtime')}</div>
		{/if}
		{#if !info.phone}<p class="small muted">{t('call.no_phone')}</p>{/if}

		{#if canWrite() && !live}
			<form class="stack" onsubmit={(e) => e.preventDefault()}>
				<Field id="call-goal" label={t('call.goal')} type="textarea" rows={2} bind:value={goal} maxlength={1000} placeholder={t('call.goal_placeholder')} error={errors.goal} />
				<div class="grid2">
					{#if info.phone}
						<Field id="call-phone" label={t('call.phone')} type="tel" bind:value={phone} dir="ltr" inputmode="tel" autocomplete="tel" hint={t('call.phone_hint')} error={errors.phone} />
					{/if}
					<Field id="call-lang" label={t('call.language')} bind:value={language} options={languageOpts} hint={t('call.language_hint')} error={errors.language} />
				</div>
				{#if info.phone}
					<Field id="call-vm" label={t('call.voicemail')} type="textarea" rows={2} bind:value={voicemail} optional maxlength={400} hint={t('call.voicemail_hint')} />
					<label class="check"><input type="checkbox" bind:checked={record} /><span>{t('call.record')}</span></label>
				{/if}
				<div class="row wrap">
					{#if info.phone}
						<button type="button" class="btn primary" disabled={!ready || !phone.trim()} onclick={callNow}><Icon name="phone" size={18} />{t('call.call_now')}</button>
					{/if}
					<button type="button" class="btn" class:primary={!info.phone} disabled={!ready} onclick={testCall}><Icon name="users" size={18} />{t('call.test')}</button>
				</div>
				<p class="small muted">{t('call.test_hint')}</p>
				{#if info.phone}<p class="small muted">{t('call.hours', { start: info.hours.start, end: info.hours.end })}</p>{/if}
			</form>
		{/if}
	{/if}

	{#if live}
		<div class="live stack" aria-live="polite">
			<div class="row between">
				<span class="row">
					<span class="badge danger">{t('call.live')}</span>
					<span class="small">{live.provider === 'browser' ? t('call.browser') : tc('call.status', live.status)}</span>
				</span>
				<button type="button" class="btn sm danger" onclick={hangUp}>{t('call.hang_up')}</button>
			</div>
			{#if live.provider === 'browser'}
				<p class="small muted">{live.connecting ? t('call.connecting') : t('call.listening')}</p>
			{/if}
			{#if live.tools.length}
				<div class="row wrap">{#each live.tools as name, i (i)}<span class="badge info">{t('call.used_tool', { name })}</span>{/each}</div>
			{/if}
			<ol class="lines">
				{#each live.lines as l, i (i)}
					<li class:me={l.who === 'customer'}><span class="small muted">{t(`call.who_${l.who}`)}</span><p dir="auto">{l.text}</p></li>
				{/each}
			</ol>
		</div>
	{/if}
</section>

<section class="card flush">
	<h3 class="pad">{t('call.history')}</h3>
	{#if !calls.length}
		<p class="muted small pad">{t('call.none')}</p>
	{:else}
		<ul class="list">
			{#each calls as c (c.id)}
				<li>
					<button type="button" class="list-item item" aria-expanded={open?.id === c.id} onclick={() => show(c)}>
						<Icon name={c.provider === 'browser' ? 'users' : 'phone'} size={20} />
						<span class="grow stack tight">
							<span class="strong">{c.provider === 'browser' ? t('call.browser') : t('call.phone_call')}</span>
							<span class="small muted">{dateTime(c.created_at)}{#if c.duration}{' · '}{duration(c.duration)}{/if}</span>
						</span>
						{#if c.outcome}<span class="badge" class:ok={c.outcome === 'promise_to_pay' || c.outcome === 'paid'} class:warn={c.outcome === 'opt_out' || c.outcome === 'dispute'}>{tc('call.outcome', c.outcome)}</span>{/if}
						{#if c.status !== 'completed' && c.status !== c.outcome}<span class="badge">{tc('call.status', c.status)}</span>{/if}
					</button>
					{#if open?.id === c.id}
						<div class="detail stack">
							{#if open.summary}
								<div class="stack tight"><span class="section-title">{t('call.summary')}</span><p dir="auto">{open.summary}</p></div>
							{/if}
							{#if open.next_step}
								<div class="stack tight"><span class="section-title">{t('call.next_step')}</span><p dir="auto">{open.next_step}</p></div>
							{/if}
							<div class="stack tight">
								<span class="section-title">{t('call.transcript')}</span>
								{#if !open.transcript.length}
									<p class="small muted">{t('call.no_transcript')}</p>
								{:else}
									{#if open.translation}
										<div class="row between">
											<span class="small muted">{original ? t('call.original_note') : t('call.translated_note', { language: new Intl.DisplayNames([intlLocale()], { type: 'language' }).of(open.ui_language || 'en') ?? open.ui_language })}</span>
											<button type="button" class="btn ghost sm" onclick={() => (original = !original)}>{original ? t('call.show_translation') : t('call.show_original')}</button>
										</div>
									{/if}
									<ol class="lines">
										{#each open.transcript as l, i (i)}
											<li class:me={l.who === 'customer'}><span class="small muted">{t(`call.who_${l.who}`)}</span><p dir="auto">{(!original && open.translation?.[i]) || l.text}</p></li>
										{/each}
									</ol>
								{/if}
							</div>
						</div>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
</section>
</div>

<style>
	.grid2 {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr));
		gap: var(--s2);
	}
	.check {
		display: flex;
		gap: var(--s1);
		align-items: center;
	}
	.check input {
		width: 20px;
		height: 20px;
		flex: none;
	}
	.wrap {
		flex-wrap: wrap;
	}
	.live {
		border: 1px solid var(--border-strong);
		border-radius: var(--radius-sm);
		padding: var(--s2);
	}
	/* Flush card (the list runs edge to edge): heading and text keep the padding of a normal card. */
	.pad {
		padding: var(--s3) var(--s2) var(--s1);
	}
	p.pad,
	.detail {
		padding: 0 var(--s2) var(--s3);
	}
	@media (min-width: 640px) {
		.pad {
			padding: var(--s3) 28px var(--s2);
		}
		p.pad,
		.detail {
			padding: 0 28px var(--s3);
		}
	}
	.item {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.list-item.item:hover {
		background: var(--surface-2);
	}
	.lines {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--s1);
	}
	.lines li {
		max-width: 85%;
		padding: var(--s1) 12px;
		border-radius: var(--radius-sm);
		background: var(--surface-2);
	}
	.lines li.me {
		align-self: flex-end;
		background: var(--accent-soft);
	}
	.lines p {
		margin: 0;
		overflow-wrap: anywhere;
	}
</style>
