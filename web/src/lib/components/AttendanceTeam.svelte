<script lang="ts">
	// Managers' today (docs/ATTENDANCE.md): who is in, on a break, out or away, and the edit and leave requests
	// waiting for a decision. Nobody but the owner decides on their own (the server refuses it).
	import { untrack } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { hm, uaeTime, type Punch, type Team } from '#lib/attendance.ts';
	import Field from './Field.svelte';
	import LeaveMoved from './LeaveMoved.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/attendance`);
	let team = $state<Team | null>(null);
	let error = $state('');
	let busy = $state(false);

	async function load() {
		try {
			team = await get<Team>(`${base}/team`);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(load);
	});

	const tone: Record<string, string> = { in: 'ok', break: 'warn', out: '', leave: 'info', rest: '', holiday: 'info', day_off: 'info' };
	const span = (p: Punch[]) => `${uaeTime(p[0]?.at)}–${uaeTime(p.findLast((x) => x.kind === 'out')?.at) || '…'}`;
	const inNow = $derived(team?.people.filter((p) => p.state === 'in' || p.state === 'break').length ?? 0);

	async function decide(path: string, approve: boolean, comment?: string, request_at?: string) {
		busy = true;
		try {
			team = await post<Team>(`${base}/${path}/${approve ? 'approve' : 'reject'}`, { comment: comment ?? null, request_at });
			toast(approve ? t('att.approved_toast') : t('att.rejected_toast'));
			return true;
		} catch (e) {
			rejectErr = fieldErrors(e).comment ?? '';
			toastError(e);
			return false;
		} finally {
			busy = false;
		}
	}

	let rejectOpen = $state(false);
	let rejectPath = $state('');
	let reason = $state('');
	let rejectErr = $state('');
	let rejectAt = $state<string>();
	function askReject(path: string, at?: string) {
		rejectAt = at;
		rejectPath = path;
		reason = '';
		rejectErr = '';
		rejectOpen = true;
	}
	async function sendReject(e: SubmitEvent) {
		e.preventDefault();
		if (await decide(rejectPath, false, reason, rejectAt)) rejectOpen = false;
	}
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !team}
	<div class="skeleton" style="height: 220px"></div>
{:else}
	<div class="stack loose">
		<LeaveMoved moved={team.moved} />
		<section class="card flush" aria-labelledby="att-who">
			<div class="row between pad">
				<h2 id="att-who" class="card-title">{t('att.who_in')}</h2>
				<span class="row"><span class="badge ok">{t('att.in_now', { n: inNow })}</span><button type="button" class="btn ghost sm icon" aria-label={t('att.refresh')} onclick={load}><Icon name="refresh" size={16} /></button></span>
			</div>
			{#if !team.people.length}
				<div class="empty"><h3>{t('att.no_people')}</h3><p>{t('att.no_people_sub')}</p></div>
			{:else}
				<ul class="list">
					{#each team.people as p (p.employee_id)}
						<li class="list-item">
							<span class="avatar" aria-hidden="true">{p.name.slice(0, 1).toUpperCase()}</span>
							<span class="grow stack tight">
								<span class="strong">{p.name}</span>
								<span class="small muted">
									{#if p.plan.kind === 'work'}<span dir="ltr">{uaeTime(p.plan.start)}–{uaeTime(p.plan.end)}</span>{:else}{p.plan.label ?? t(`att.kind.${p.plan.kind}`)}{/if}{#if p.department}{' · '}{p.department}{/if}
								</span>
							</span>
							<span class="stack tight end">
								<span class="badge {tone[p.state]}">{t(`att.state.${p.state}`)}{#if p.since}{' · '}{uaeTime(p.since)}{/if}</span>
								<span class="small muted num">{hm(p.line.worked)}{#if p.line.late}{' · '}{t('att.late', { m: p.line.late })}{/if}</span>
							</span>
							{#if p.forgotten}<span class="badge warn">{t('att.missing_out')}</span>{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<section class="card stack" aria-labelledby="att-wait">
			<h2 id="att-wait" class="card-title">{t('att.waiting')}</h2>
			{#if !team.requests.length && !team.leave.length}
				<p class="small muted">{t('att.nothing_waiting')}</p>
			{/if}
			{#each team.requests as r (r.id)}
				<article class="item">
					<div class="row between">
						<span class="strong">{r.name} · {date(r.day)}</span>
						<span class="badge info">{t('att.edit_request')}</span>
					</div>
					<p class="small">
						{#if r.punches.length}<span class="muted" dir="ltr">{span(r.punches)}</span>{' → '}{/if}<span class="strong" dir="ltr">{span(r.request?.punches ?? [])}</span>
						{#each (r.request?.punches ?? []).filter((x) => x.kind === 'break_start') as b (b.at)}{' · '}{t('att.break_at', { time: uaeTime(b.at) })}{/each}
					</p>
					<p class="small muted">“{r.request?.reason}”</p>
					{#if canWrite('attendance')}
						<div class="row">
							<button type="button" class="btn sm primary" disabled={busy} onclick={() => decide(`shifts/${r.id}`, true, undefined, r.request?.at)}><Icon name="check" size={14} />{t('att.approve')}</button>
							<button type="button" class="btn sm ghost danger" disabled={busy} onclick={() => askReject(`shifts/${r.id}`, r.request?.at)}><Icon name="x" size={14} />{t('att.reject')}</button>
						</div>
					{/if}
				</article>
			{/each}
			{#each team.leave as l (l.id)}
				<article class="item">
					<div class="row between">
						<span class="strong">{l.name} · {t(`att.leave.${l.kind}`)}</span>
						<span class="badge warn">{t('att.days_n', { n: l.days })}</span>
					</div>
					<p class="small">{date(l.from)}{#if l.to !== l.from}{' – '}{date(l.to)}{/if}{#if l.note}{' · '}<span class="muted">“{l.note}”</span>{/if}</p>
					{#if canWrite('attendance')}
						<div class="row">
							<button type="button" class="btn sm primary" disabled={busy} onclick={() => decide(`leave/${l.id}`, true)}><Icon name="check" size={14} />{t('att.approve')}</button>
							<button type="button" class="btn sm ghost danger" disabled={busy} onclick={() => askReject(`leave/${l.id}`)}><Icon name="x" size={14} />{t('att.reject')}</button>
						</div>
					{/if}
				</article>
			{/each}
		</section>
	</div>

	<Modal bind:open={rejectOpen} title={t('att.reject')}>
		<form class="stack" onsubmit={sendReject} novalidate>
			<Field id="att-reject" label={t('att.reject_reason')} type="textarea" rows={3} bind:value={reason} error={rejectErr} />
			<div class="row end">
				<button type="button" class="btn" onclick={() => (rejectOpen = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn danger" disabled={busy}>{t('att.reject')}</button>
			</div>
		</form>
	</Modal>
{/if}

<style>
	.pad {
		padding: var(--s2) var(--s2) 0;
	}
	.end {
		align-items: flex-end;
	}
	.avatar {
		display: grid;
		place-items: center;
		width: 40px;
		height: 40px;
		flex: none;
		border-radius: 14px;
		background: var(--surface-2);
		font-weight: 600;
	}
	.item {
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: 12px 14px;
		border-radius: 16px;
		background: var(--surface-2);
	}
	.item p {
		margin: 0;
	}
</style>
