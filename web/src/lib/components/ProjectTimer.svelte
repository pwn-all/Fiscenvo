<script lang="ts">
	// The member's timer. It lives on the server, so it keeps running across reloads and devices.
	import { onDestroy, onMount } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { formatDuration, type Timer } from '#lib/projects.ts';
	import Icon from './Icon.svelte';

	let { cid, projects, projectId = '', onchange }: { cid: string; projects: { id: string; name: string }[]; projectId?: string; onchange?: () => void } =
		$props();

	let running = $state<Timer['running']>(null);
	let pick = $state('');
	let task = $state('');
	let busy = $state(false);
	let now = $state(Date.now());
	const tick = setInterval(() => (now = Date.now()), 1000);
	onDestroy(() => clearInterval(tick));

	onMount(async () => {
		pick = projectId || projects[0]?.id || '';
		try {
			running = (await get<Timer>(`/api/companies/${cid}/timer`)).running;
		} catch (e) {
			toastError(e);
		}
	});

	const elapsed = $derived.by(() => {
		if (!running?.running_since) return '0:00:00';
		const s = Math.max(0, Math.floor((now - Date.parse(running.running_since)) / 1000));
		return `${Math.floor(s / 3600)}:${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`;
	});

	async function start() {
		if (!pick) return;
		busy = true;
		try {
			const r = await post<Timer>(`/api/companies/${cid}/timer`, { project_id: pick, task: task.trim() || null });
			running = r.running;
			if (r.stopped) toast(t('pj.timer_saved', { time: formatDuration(r.stopped.minutes) }));
			task = '';
			onchange?.();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function stop() {
		busy = true;
		try {
			const r = await post<Timer>(`/api/companies/${cid}/timer/stop`);
			running = null;
			if (r.stopped) toast(t('pj.timer_saved', { time: formatDuration(r.stopped.minutes) }));
			onchange?.();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card timer" class:on={!!running} aria-label={t('pj.timer')}>
	{#if running}
		<span class="dot" aria-hidden="true"></span>
		<div class="grow stack tiny">
			<span class="strong">{t('pj.running_on', { project: running.project_name ?? '' })}</span>
			{#if running.task}<span class="small muted">{running.task}</span>{/if}
		</div>
		<span class="clock num" aria-live="off">{elapsed}</span>
		<button class="btn primary" onclick={stop} disabled={busy}><Icon name="check" size={18} />{t('pj.stop')}</button>
	{:else if projects.length}
		<div class="grow row fields">
			<label class="sr-only" for="timer-project">{t('pj.project')}</label>
			<select id="timer-project" bind:value={pick}>
				{#each projects as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
			</select>
			<label class="sr-only" for="timer-task">{t('pj.task')}</label>
			<input id="timer-task" class="grow" placeholder={t('pj.task')} bind:value={task} onkeydown={(e) => e.key === 'Enter' && start()} />
		</div>
		<button class="btn primary" onclick={start} disabled={busy || !pick} title={t('pj.timer_hint')}>
			<svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 4.5v15l12-7.5z" /></svg>{t('pj.start')}
		</button>
	{:else}
		<p class="small muted">{t('pj.no_active')}</p>
	{/if}
</section>

<style>
	.timer {
		display: flex;
		align-items: center;
		gap: var(--s2);
		flex-wrap: wrap;
		margin-block-end: var(--s2);
		transition: background 0.3s var(--ease);
	}
	.timer.on {
		background: var(--accent-soft);
	}
	.fields {
		gap: var(--s1);
		min-width: 0;
	}
	.fields select {
		width: auto;
		flex: 0 1 260px;
	}
	.fields input {
		width: auto;
		flex: 1 1 140px;
	}
	.dot {
		width: 10px;
		height: 10px;
		border-radius: 50%;
		background: var(--accent);
		animation: pulse 1.6s ease-in-out infinite;
	}
	@keyframes pulse {
		50% {
			opacity: 0.3;
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.dot {
			animation: none;
		}
	}
	.clock {
		font-size: 1.5rem;
		letter-spacing: -0.02em;
		font-variant-numeric: tabular-nums;
	}
	.stack.tiny {
		gap: 2px;
	}
	@media (max-width: 639px) {
		.fields {
			flex-basis: 100%;
		}
		.fields select {
			flex: 1 1 100%;
		}
		.timer > .btn {
			flex: 1;
		}
	}
</style>
