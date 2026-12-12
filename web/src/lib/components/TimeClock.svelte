<script lang="ts">
	// The member's own time (docs/ATTENDANCE.md): one tap to clock in or out, today's plan and running total, the
	// month's days with corrections to ask for, and leave with its balances. The server answers only with the
	// member's own employee record.
	import { onDestroy, untrack } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, monthLabel } from '#lib/format.ts';
	import { hm, LEAVE_KINDS, ltr, nextActions, punchesFrom, shiftMonth, timesOf, uaeTime, workedSoFar, type DayLine, type Me, type PunchKind, type Shift } from '#lib/attendance.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/attendance/me`);

	let me = $state<Me | null>(null);
	let error = $state('');
	let month = $state('');
	let busy = $state(false);
	let note = $state('');
	let noteOpen = $state(false);
	let now = $state(Date.now());
	const tick = setInterval(() => (now = Date.now()), 15_000);
	onDestroy(() => clearInterval(tick));

	async function load(m = month) {
		try {
			me = await get<Me>(`${base}${m ? `?month=${m}` : ''}`);
			if (me.linked) month = me.month;
			error = '';
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(() => load(''));
	});

	const linked = $derived(me?.linked ? me : null);
	const current = $derived(linked && linked.now.slice(0, 7) === month);
	const running = $derived(linked?.open && !linked.open.forgotten ? linked.open : null);
	// Today's total ticks along while clocked in: today's finished shifts plus the running one.
	const workedToday = $derived.by(() => {
		if (!linked) return 0;
		const done = linked.today.line?.worked ?? 0;
		if (!running) return done;
		return done - workedSoFar(running.punches, Date.parse(linked.now)) + workedSoFar(running.punches, now);
	});
	const actions = $derived(nextActions(linked?.state ?? 'out'));

	async function punch(action: PunchKind) {
		busy = true;
		try {
			me = await post<Me>(`${base}/punch`, { action, note: note.trim() || null });
			month = linked?.month ?? month;
			note = '';
			noteOpen = false;
			toast(t(`att.done.${action}`));
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	// --- Asking for a correction -------------------------------------------------------------------
	let fixOpen = $state(false);
	let fix = $state({ shift_id: '' as string | null, date: '', in: '', break_start: '', break_end: '', out: '', reason: '' });
	let fixErrors = $state<Record<string, string>>({});
	function askFix(day: string, shift?: Shift) {
		fix = { shift_id: shift?.id ?? null, date: day, ...(shift ? timesOf(shift.request?.punches ?? shift.punches) : { in: '', break_start: '', break_end: '', out: '' }), reason: '' };
		fixErrors = {};
		fixOpen = true;
	}
	async function sendFix(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		fixErrors = {};
		try {
			const punches = punchesFrom(fix.date, { in: fix.in, break_start: fix.break_start || undefined, break_end: fix.break_end || undefined, out: fix.out });
			me = await post<Me>(`${base}/requests`, { shift_id: fix.shift_id, date: fix.date, punches, reason: fix.reason });
			fixOpen = false;
			toast(t('att.fix_sent'));
		} catch (err) {
			fixErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	// --- Leave ---------------------------------------------------------------------------------------
	let leaveOpen = $state(false);
	let leave = $state({ kind: 'annual', from: '', to: '', note: '' });
	let leaveErrors = $state<Record<string, string>>({});
	const kindOptions = $derived(LEAVE_KINDS.map((k) => ({ value: k, label: t(`att.leave.${k}`), hint: t(`att.leave_hint.${k}`) })));
	async function sendLeave(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		leaveErrors = {};
		try {
			me = await post<Me>(`${base}/leave`, { ...leave, to: leave.to || leave.from, note: leave.note.trim() || null });
			leaveOpen = false;
			toast(t('att.leave_sent'));
		} catch (err) {
			leaveErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}
	async function cancelLeave(id: string) {
		try {
			me = await del<Me>(`${base}/leave/${id}`);
			toast(t('att.leave_cancelled'));
		} catch (e) {
			toastError(e);
		}
	}

	const shown = (d: DayLine) => d.worked || d.expected || d.leave || d.absent || d.label || d.pending;
	const statusTone: Record<string, string> = { pending: 'warn', approved: 'ok', rejected: 'danger', cancelled: '' };
	const shiftOf = (day: string) => linked?.shifts.find((s) => s.day === day);
	const planText = $derived.by(() => {
		const p = linked?.today.plan;
		if (!p) return '';
		if (linked?.today.leave) return t('att.on_leave', { kind: t(`att.leave.${linked.today.leave}`) });
		if (p.kind !== 'work') return p.label ?? t(`att.kind.${p.kind}`);
		return t('att.plan_hours', { from: ltr(uaeTime(p.start)), to: ltr(uaeTime(p.end)), hours: ltr(hm(p.normal)) });
	});
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !me}
	<div class="stack"><div class="skeleton" style="height: 220px"></div><div class="skeleton" style="height: 160px"></div></div>
{:else if !linked}
	<div class="alert" role="status">{t('att.not_linked')}</div>
{:else}
	<div class="stack loose">
		<section class="card clock" class:on={linked.state === 'in'} class:paused={linked.state === 'break'} aria-labelledby="att-today">
			<div class="row between">
				<div class="stack tight">
					<h2 id="att-today" class="card-title">{t('att.today', { date: date(linked.now.slice(0, 10)) })}</h2>
					<span class="small muted">{planText}{#if linked.today.plan.reduced}{' · '}<span class="badge info">{t('att.reduced')}</span>{/if}</span>
				</div>
				<span class="badge {linked.state === 'in' ? 'ok' : linked.state === 'break' ? 'warn' : ''}">{t(`att.state.${linked.state}`)}</span>
			</div>
			{#each linked.today.plan.events as ev (ev.name + ev.start)}
				<p class="small"><Icon name="clock" size={14} /> {ev.name}: <span dir="ltr">{ev.start}–{ev.end}</span>{#if ev.extra}{' · '}{t('att.extra_time')}{/if}</p>
			{/each}
			{#if linked.open?.forgotten}
				<div class="alert warn" role="alert">
					<p>{t('att.forgotten', { date: date(linked.open.day) })}</p>
					<button type="button" class="btn sm" onclick={() => askFix(linked.open!.day, linked.open!)}>{t('att.ask_fix')}</button>
				</div>
			{:else if linked.remind}
				<div class="alert warn" role="status">{t('att.still_in')}</div>
			{/if}
			<div class="total">
				<span class="figure num" aria-live="polite">{hm(workedToday)}</span>
				<span class="small muted">
					{#if running}{t('att.since', { time: uaeTime(running.punches.at(-1)?.at) })}{:else}{t('att.worked_today')}{/if}
					{#if linked.today.plan.normal}{' · '}{t('att.of_normal', { hours: hm(linked.today.plan.required) })}{/if}
				</span>
			</div>
			<div class="actions">
				<button type="button" class="btn primary tap" onclick={() => punch(actions.main)} disabled={busy}>
					<Icon name={actions.main === 'in' ? 'clock' : actions.main === 'out' ? 'logout' : 'check'} size={22} />{t(`att.action.${actions.main}`)}
				</button>
				{#if actions.other}
					<button type="button" class="btn tap" onclick={() => punch(actions.other!)} disabled={busy}>{t(`att.action.${actions.other}`)}</button>
				{/if}
			</div>
			{#if noteOpen}
				<Field id="att-note" label={t('att.note')} bind:value={note} maxlength={200} hint={t('att.note_hint')} />
			{:else}
				<button type="button" class="btn ghost sm" onclick={() => (noteOpen = true)}><Icon name="edit" size={14} />{t('att.add_note')}</button>
			{/if}
			{#if linked.record_network}<p class="small muted">{t('att.network_hint')}</p>{/if}
		</section>

		<section class="card stack" aria-labelledby="att-month">
			<div class="row between">
				<h2 id="att-month" class="card-title">{t('att.my_month')}</h2>
				<div class="row">
					<button type="button" class="btn icon sm prev" aria-label={t('att.prev_month')} onclick={() => load(shiftMonth(month, -1))}><Icon name="chevron" size={16} /></button>
					<span class="strong">{monthLabel(month)} {month.slice(0, 4)}</span>
					<button type="button" class="btn icon sm next" aria-label={t('att.next_month')} disabled={current} onclick={() => load(shiftMonth(month, 1))}><Icon name="chevron" size={16} /></button>
				</div>
			</div>
			<div class="grid kpis">
				<div><span class="small muted">{t('att.t.worked')}</span><span class="strong value">{hm(linked.sheet.totals.worked)}</span></div>
				<div><span class="small muted">{t('att.t.expected')}</span><span class="strong value">{hm(linked.sheet.totals.expected)}</span></div>
				<div><span class="small muted">{t('att.t.overtime')}</span><span class="strong value">{hm(linked.sheet.totals.overtime + linked.sheet.totals.night + linked.sheet.totals.rest_day + linked.sheet.totals.holiday)}</span></div>
				<div><span class="small muted">{t('att.t.absent')}</span><span class="strong value">{linked.sheet.totals.absent_days}</span></div>
			</div>
			{#if linked.sheet.status === 'approved'}<p class="small"><span class="badge ok">{t('att.approved')}</span> {t('att.approved_by', { name: linked.sheet.approved_by ?? '' })}</p>{/if}
			<ul class="list days">
				{#each linked.sheet.days.filter(shown) as d (d.date)}
					{@const s = shiftOf(d.date)}
					<li class="list-item day">
						<span class="when"><span class="strong">{date(d.date)}</span><span class="small muted">{d.leave ? t(`att.leave.${d.leave}`) : (d.label ?? t(`att.kind.${d.kind}`))}</span></span>
						<span class="mid small">
							{#if d.first_in}<span dir="ltr">{uaeTime(d.first_in)}–{d.last_out ? uaeTime(d.last_out) : '…'}</span>{/if}
							{#if d.absent}<span class="badge danger">{t('att.absent')}</span>{/if}
							{#if d.missing_out}<span class="badge warn">{t('att.missing_out')}</span>{/if}
							{#if d.pending}<span class="badge info">{t('att.pending')}</span>{/if}
							{#if d.late}<span class="badge warn">{t('att.late', { m: d.late })}</span>{/if}
							{#if d.overtime + d.night + d.rest_day + d.holiday}<span class="badge accent">+{hm(d.overtime + d.night + d.rest_day + d.holiday)}</span>{/if}
						</span>
						<span class="num" dir="ltr">{hm(d.worked)}{#if d.expected}{' / '}{hm(d.expected)}{/if}</span>
						{#if linked.sheet.status !== 'approved' && d.date <= linked.now.slice(0, 10) && !(s && s.state !== 'out' && !s.forgotten)}
							<button type="button" class="btn ghost sm icon" aria-label={t('att.ask_fix_on', { date: date(d.date) })} title={t('att.ask_fix')} onclick={() => askFix(d.date, s)}><Icon name="edit" size={16} /></button>
						{:else}<span></span>{/if}
					</li>
				{:else}
					<li class="empty small muted">{t('att.no_days')}</li>
				{/each}
			</ul>
		</section>

		<section class="card stack" aria-labelledby="att-leave">
			<div class="row between">
				<h2 id="att-leave" class="card-title">{t('att.my_leave')}</h2>
				<button type="button" class="btn" onclick={() => { leave = { kind: 'annual', from: '', to: '', note: '' }; leaveErrors = {}; leaveOpen = true; }}><Icon name="plus" size={18} />{t('att.request_leave')}</button>
			</div>
			<div class="grid kpis">
				<div><span class="small muted">{t('att.annual_balance')}</span><span class="strong value">{linked.balances.annual.balance}</span><span class="small muted">{t('att.accrued', { n: linked.balances.annual.accrued })}</span></div>
				<div><span class="small muted">{t('att.annual_taken')}</span><span class="strong value">{linked.balances.annual.taken}</span>{#if linked.balances.annual.pending}<span class="small muted">{t('att.pending_n', { n: linked.balances.annual.pending })}</span>{/if}</div>
				<div><span class="small muted">{t('att.sick_used')}</span><span class="strong value" dir="ltr">{linked.balances.sick.full + linked.balances.sick.half + linked.balances.sick.unpaid} / 90</span><span class="small muted">{t('att.sick_split', { full: linked.balances.sick.full, half: linked.balances.sick.half })}</span></div>
			</div>
			{#if linked.leave.length}
				<ul class="list">
					{#each linked.leave as l (l.id)}
						<li class="list-item">
							<span class="grow stack tight">
								<span class="strong">{t(`att.leave.${l.kind}`)} · {t('att.days_n', { n: l.days })}</span>
								<span class="small muted">{date(l.from)}{#if l.to !== l.from}{' – '}{date(l.to)}{/if}{#if l.decision?.comment}{' · '}{l.decision.comment}{/if}</span>
							</span>
							<span class="badge {statusTone[l.status]}">{tc('att.status', l.status)}</span>
							{#if l.status === 'pending'}<button type="button" class="btn ghost sm" onclick={() => cancelLeave(l.id)}>{t('att.cancel')}</button>{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	</div>

	<Modal bind:open={fixOpen} title={t('att.fix_title', { date: date(fix.date) })}>
		<form class="stack" onsubmit={sendFix} novalidate>
			<p class="small muted">{t('att.fix_hint')}</p>
			{#if !fix.shift_id}<Field id="fix-date" label={t('att.date')} type="date" bind:value={fix.date} error={fixErrors.date} />{/if}
			<div class="grid c2">
				<Field id="fix-in" label={t('att.action.in')} type="time" bind:value={fix.in} />
				<Field id="fix-out" label={t('att.action.out')} type="time" bind:value={fix.out} />
				<Field id="fix-bs" label={t('att.action.break_start')} type="time" bind:value={fix.break_start} optional />
				<Field id="fix-be" label={t('att.action.break_end')} type="time" bind:value={fix.break_end} optional />
			</div>
			{#if fixErrors.punches}<p class="err">{tc('att.punch_err', fixErrors.punches)}</p>{/if}
			<Field id="fix-reason" label={t('att.reason')} type="textarea" rows={2} bind:value={fix.reason} error={fixErrors.reason} />
			<div class="row end">
				<button type="button" class="btn" onclick={() => (fixOpen = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy || !fix.in || !fix.out}>{t('att.send')}</button>
			</div>
		</form>
	</Modal>

	<Modal bind:open={leaveOpen} title={t('att.request_leave')}>
		<form class="stack" onsubmit={sendLeave} novalidate>
			<Picker id="leave-kind" label={t('att.leave_kind')} bind:value={leave.kind} options={kindOptions} error={leaveErrors.kind} />
			<div class="grid c2">
				<Field id="leave-from" label={t('att.from')} type="date" bind:value={leave.from} error={leaveErrors.from} />
				<Field id="leave-to" label={t('att.to')} type="date" bind:value={leave.to} optional error={leaveErrors.to} />
			</div>
			{#if leave.kind === 'annual'}<p class="small muted">{t(linked.annual_leave_days === 'working' ? 'att.counts_working' : 'att.counts_calendar')}</p>{/if}
			{#if leave.kind === 'sick'}<p class="small muted">{t('att.sick_note')}</p>{/if}
			<Field id="leave-note" label={t('att.note')} type="textarea" rows={2} bind:value={leave.note} optional error={leaveErrors.note} />
			<div class="row end">
				<button type="button" class="btn" onclick={() => (leaveOpen = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy || !leave.from}>{t('att.send')}</button>
			</div>
		</form>
	</Modal>
{/if}

<style>
	.value {
		font-size: 1.3rem;
		font-variant-numeric: tabular-nums;
	}
	.clock {
		display: flex;
		flex-direction: column;
		gap: var(--s2);
		transition: background 0.3s var(--ease);
	}
	.clock.on {
		background: var(--ok-soft);
	}
	.clock.paused {
		background: var(--warn-soft);
	}
	.clock p {
		margin: 0;
	}
	.total {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 4px;
		padding-block: var(--s2);
	}
	.figure {
		font-size: clamp(2.8rem, 12vw, 4rem);
		font-weight: 600;
		letter-spacing: -0.02em;
		line-height: 1;
	}
	.actions {
		display: grid;
		gap: var(--s1);
		grid-template-columns: 1fr;
	}
	.actions:has(> :nth-child(2)) {
		grid-template-columns: 2fr 1fr;
	}
	.tap {
		min-height: 60px;
		font-size: 1.05rem;
		justify-content: center;
	}
	.kpis > div {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: 12px 14px;
		border-radius: 16px;
		background: var(--surface-2);
	}
	.days {
		margin: 0;
	}
	.day {
		display: grid;
		grid-template-columns: minmax(120px, 170px) 1fr auto 40px;
		gap: 4px var(--s1);
	}
	.mid {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 4px 8px;
	}
	@media (max-width: 639px) {
		.day {
			grid-template-columns: 1fr auto 40px;
		}
		.mid {
			grid-column: 1 / -1;
			grid-row: 2;
		}
	}
	.when {
		display: flex;
		flex-direction: column;
		min-width: 120px;
	}
	/* The chevron points right (left in RTL): "previous" turns it to the start side. */
	.prev :global(svg),
	:global([dir='rtl']) .next :global(svg) {
		transform: scaleX(-1);
	}
	:global([dir='rtl']) .prev :global(svg) {
		transform: none;
	}
</style>
