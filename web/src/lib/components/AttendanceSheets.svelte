<script lang="ts">
	// Monthly timesheets (docs/ATTENDANCE.md): each employee's expected, worked and overtime hours, absences and
	// leave; a manager corrects shifts (with a reason), then approves a month that has ended. The report exports
	// to CSV or Excel; overtime cost is in it only for members who reach payroll.
	import { untrack } from 'svelte';
	import { get, getBlob, downloadBlob, post, put } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, monthLabel, today } from '#lib/format.ts';
	import { hm, punchesFrom, shiftMonth, timesOf, uaeTime, type SheetMonth, type SheetRow, type Shift, type Totals } from '#lib/attendance.ts';
	import Field from './Field.svelte';
	import ShiftBreaks from './ShiftBreaks.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/attendance`);
	let month = $state(shiftMonth(today().slice(0, 7), -1));
	let rows = $state<SheetRow[] | null>(null);
	let closed = $state(false);
	let error = $state('');
	let busy = $state(false);

	const [last, lastDetail] = [latest(), latest()];
	async function load() {
		rows = null;
		try {
			const r = await last(get<{ employees: SheetRow[]; closed: boolean }>(`${base}/timesheets?month=${month}`));
			rows = r.employees;
			closed = r.closed;
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		month;
		untrack(load);
	});

	const extra = (x: Totals) => x.overtime + x.night + x.rest_day + x.holiday;

	async function exportAs(format: 'csv' | 'xlsx') {
		try {
			downloadBlob(await getBlob(`${base}/report?from=${month}&to=${month}&format=${format}`), `attendance-${month}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	// --- One employee's month --------------------------------------------------------------------
	type Detail = { employee: { id: string; name: string }; month: string; closed: boolean; sheet: SheetMonth; shifts: Shift[]; deleted_shifts: Shift[] };
	let detail = $state<Detail | null>(null);
	let open = $state(false);
	async function show(id: string) {
		const [at, of] = [base, month];
		try {
			const got = await lastDetail(get<Detail>(`${at}/timesheets/${id}?month=${of}`));
			if (at !== base || of !== month) return; // another month is on the page now
			detail = got;
			open = true;
		} catch (e) {
			toastError(e);
		}
	}
	async function decide(kind: 'approve' | 'reopen') {
		if (!detail) return;
		busy = true;
		try {
			detail = await post<Detail>(`${base}/timesheets/${detail.employee.id}/${kind}`, { month: detail.month });
			toast(kind === 'approve' ? t('att.sheet_approved') : t('att.sheet_reopened'));
			load();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	let fixOpen = $state(false);
	let fix = $state({ id: '' as string | null, date: '', ...timesOf([]), original: [] as Shift['punches'], reason: '' });
	let fixErrors = $state<Record<string, string>>({});
	function edit(day: string, s?: Shift) {
		const original = s?.punches ?? [];
		fix = { id: s?.id ?? null, date: day, ...timesOf(original), original, reason: '' };
		fixErrors = {};
		fixOpen = true;
	}
	async function save(e: SubmitEvent, remove = false) {
		e.preventDefault();
		if (!detail) return;
		busy = true;
		fixErrors = {};
		try {
			// No clock-out leaves the shift open (clocked in on the employee's behalf).
			const punches = remove ? [] : punchesFrom(fix.date, fix, fix.original);
			const body = { employee_id: detail.employee.id, date: fix.date, punches, reason: fix.reason };
			if (fix.id) await put(`${base}/shifts/${fix.id}`, body);
			else await post(`${base}/shifts`, body);
			fixOpen = false;
			toast(t('att.corrected'));
			await show(detail.employee.id);
			load();
		} catch (err) {
			fixErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}
	const shiftsOn = (day: string) => detail?.shifts.filter((s) => s.day === day) ?? [];
	const writable = $derived(canWrite('attendance'));
</script>

<div class="stack">
	<div class="card row between">
		<div class="row">
			<button type="button" class="btn icon sm prev" aria-label={t('att.prev_month')} onclick={() => (month = shiftMonth(month, -1))}><Icon name="chevron" size={16} /></button>
			<span class="strong">{monthLabel(month)} {month.slice(0, 4)}</span>
			<button type="button" class="btn icon sm next" aria-label={t('att.next_month')} disabled={month >= today().slice(0, 7)} onclick={() => (month = shiftMonth(month, 1))}><Icon name="chevron" size={16} /></button>
		</div>
		<div class="row">
			<button type="button" class="btn sm" onclick={() => exportAs('csv')}><Icon name="download" size={16} />CSV</button>
			<button type="button" class="btn sm" onclick={() => exportAs('xlsx')}><Icon name="download" size={16} />Excel</button>
		</div>
	</div>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	<section class="card flush" aria-live="polite">
		{#if !rows}
			<div class="skeleton" style="height: 160px"></div>
		{:else if !rows.length}
			<div class="empty"><h3>{t('att.no_people')}</h3><p>{t('att.no_people_sub')}</p></div>
		{:else}
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr>
							<th>{t('att.employee')}</th>
							<th class="num">{t('att.t.expected')}</th>
							<th class="num">{t('att.t.worked')}</th>
							<th class="num">{t('att.t.overtime')}</th>
							<th class="num">{t('att.t.absent')}</th>
							<th class="num">{t('att.t.leave')}</th>
							<th>{t('att.status_h')}</th>
						</tr>
					</thead>
					<tbody>
						{#each rows as r (r.employee_id)}
							<tr class="click" onclick={() => show(r.employee_id)}>
								<td><button type="button" class="link" onclick={(e) => { e.stopPropagation(); show(r.employee_id); }}>{r.name}</button>{#if r.department}<br /><span class="small muted">{r.department}</span>{/if}</td>
								<td class="num">{hm(r.totals.expected)}</td>
								<td class="num">{hm(r.totals.worked)}</td>
								<td class="num">{hm(extra(r.totals))}</td>
								<td class="num">{r.totals.absent_days}</td>
								<td class="num">{r.totals.paid_leave_days + r.totals.half_pay_days + r.totals.unpaid_leave_days}</td>
								<td>
									<span class="badge {r.status === 'approved' ? 'ok' : ''}">{t(r.status === 'approved' ? 'att.approved' : 'att.open')}</span>
									{#if r.totals.pending || r.totals.missing_out}<span class="badge warn">{t('att.to_check')}</span>{/if}
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</section>
	<p class="small muted">{closed ? t('att.sheets_hint') : t('att.sheets_open_hint')}</p>
</div>

<Modal bind:open title={detail ? `${detail.employee.name} · ${monthLabel(detail.month)} ${detail.month.slice(0, 4)}` : ''} wide>
	{#if detail}
		{@const tt = detail.sheet.totals}
		<div class="stack">
			<div class="grid kpis">
				<div><span class="small muted">{t('att.t.worked')}</span><span class="strong value" dir="ltr">{hm(tt.worked)} / {hm(tt.expected)}</span></div>
				<div><span class="small muted">{t('att.t.overtime')}</span><span class="strong value">{hm(tt.overtime)}</span>{#if tt.night}<span class="small muted">{t('att.t.night')} {hm(tt.night)}</span>{/if}</div>
				<div><span class="small muted">{t('att.t.rest_holiday')}</span><span class="strong value">{hm(tt.rest_day + tt.holiday)}</span></div>
				<div><span class="small muted">{t('att.t.absent')}</span><span class="strong value">{tt.absent_days}</span><span class="small muted">{t('att.t.late_early', { late: tt.late, early: tt.early })}</span></div>
				<div><span class="small muted">{t('att.t.leave')}</span><span class="strong value">{tt.paid_leave_days} · {tt.half_pay_days} · {tt.unpaid_leave_days}</span><span class="small muted">{t('att.t.leave_split')}</span></div>
			</div>
			{#if tt.over_daily_cap}<div class="alert warn">{t('att.over_cap', { n: tt.over_daily_cap })}</div>{/if}
			{#if detail.sheet.overtime_exempt}<div class="alert">{t('att.exempt_note')}</div>{/if}
			<div class="table-wrap">
				<table class="table days">
					<thead>
						<tr><th>{t('att.date')}</th><th>{t('att.shifts')}</th><th class="num">{t('att.t.worked')}</th><th class="num">{t('att.t.overtime')}</th><th></th></tr>
					</thead>
					<tbody>
						{#each detail.sheet.days as d (d.date)}
							<tr class:muted-row={d.kind !== 'work' && !d.worked}>
								<td><span class="strong">{date(d.date)}</span><br /><span class="small muted">{d.leave ? t(`att.leave.${d.leave}`) : (d.label ?? t(`att.kind.${d.kind}`))}</span></td>
								<td class="small">
									{#each shiftsOn(d.date) as s (s.id)}
										<button type="button" class="link" dir="ltr" disabled={!writable || detail.sheet.status === 'approved'} onclick={() => edit(d.date, s)}>{uaeTime(s.punches[0]?.at)}–{uaeTime(s.punches.findLast((p) => p.kind === 'out')?.at) || '…'}</button>{' '}
									{/each}
									{#if d.absent}<span class="badge danger">{t('att.absent')}</span>{/if}
									{#if d.missing_out}<span class="badge warn">{t('att.missing_out')}</span>{/if}
									{#if d.pending}<span class="badge info">{t('att.pending')}</span>{/if}
									{#if d.late}<span class="badge warn">{t('att.late', { m: d.late })}</span>{/if}
									{#if d.early}<span class="badge warn">{t('att.early', { m: d.early })}</span>{/if}
								</td>
								<td class="num" dir="ltr">{hm(d.worked)}{#if d.expected}{' / '}{hm(d.expected)}{/if}</td>
								<td class="num">{#if d.overtime + d.night + d.rest_day + d.holiday}+{hm(d.overtime + d.night + d.rest_day + d.holiday)}{/if}</td>
								<td>{#if writable && detail.sheet.status !== 'approved'}<button type="button" class="btn ghost sm icon" aria-label={t('att.add_shift_on', { date: date(d.date) })} onclick={() => edit(d.date)}><Icon name="plus" size={16} /></button>{/if}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			{#if detail.deleted_shifts?.length}
				<details class="card soft">
					<summary>{t('att.deleted_shifts', { n: detail.deleted_shifts.length })}</summary>
					{#each detail.deleted_shifts as shift (shift.id)}
						<h3>{date(shift.day)}</h3>
						<ol class="stack tight">
							{#each shift.history as change}
								<li>
									<strong>{tc('att.change', change.what)}</strong> · {change.by_name} · {dateTime(change.at)}
									{#if change.reason}<div dir="auto">{change.reason}</div>{/if}
									{#if change.before.length}
										<div class="small muted">{t('att.before_change')} <bdi dir="ltr">{change.before.map((p) => uaeTime(p.at)).join(' · ')}</bdi></div>
									{/if}
								</li>
							{/each}
						</ol>
					{/each}
				</details>
			{/if}
			{#if writable}
				<div class="row between">
					{#if detail.sheet.status === 'approved'}
						<span class="small muted">{t('att.approved_by', { name: detail.sheet.approved_by ?? '' })}</span>
						<button type="button" class="btn" disabled={busy} onclick={() => decide('reopen')}>{t('att.reopen')}</button>
					{:else}
						<span class="small muted">{detail.closed ? t('att.approve_hint') : t('att.sheets_open_hint')}</span>
						<button type="button" class="btn primary" disabled={busy || !detail.closed} onclick={() => decide('approve')}><Icon name="check" size={18} />{t('att.approve_month')}</button>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
</Modal>

<Modal bind:open={fixOpen} title={fix.id ? t('att.correct_shift', { date: date(fix.date) }) : t('att.add_shift_on', { date: date(fix.date) })}>
	<form class="stack" onsubmit={(e) => save(e)} novalidate>
		<div class="grid c2">
			<Field id="cor-in" label={t('att.action.in')} type="time" bind:value={fix.in} />
			<Field id="cor-out" label={t('att.action.out')} type="time" bind:value={fix.out} optional hint={t('att.out_empty_hint')} />
		</div>
		<ShiftBreaks idp="cor" bind:breaks={fix.breaks} />
		{#if fixErrors.punches}<p class="err">{tc('att.punch_err', fixErrors.punches)}</p>{/if}
		<Field id="cor-reason" label={t('att.reason')} type="textarea" rows={2} bind:value={fix.reason} error={fixErrors.reason} hint={t('att.reason_hint')} />
		<div class="row between">
			{#if fix.id}<button type="button" class="btn ghost danger" disabled={busy || !fix.reason.trim()} onclick={(e) => save(e as unknown as SubmitEvent, true)}><Icon name="trash" size={18} />{t('att.delete_shift')}</button>{:else}<span></span>{/if}
			<span class="row">
				<button type="button" class="btn" onclick={() => (fixOpen = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy || !fix.in}>{t('common.save')}</button>
			</span>
		</div>
	</form>
</Modal>

<style>
	.value {
		font-size: 1.3rem;
		font-variant-numeric: tabular-nums;
	}
	.kpis > div {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding: 12px 14px;
		border-radius: 16px;
		background: var(--surface-2);
	}
	.click {
		cursor: pointer;
	}
	.link {
		border: 0;
		padding: 0;
		background: none;
		font: inherit;
		color: var(--accent);
		cursor: pointer;
	}
	.link:disabled {
		color: inherit;
		cursor: default;
	}
	.muted-row td {
		color: var(--muted);
	}
	.days td {
		vertical-align: top;
	}
	.prev :global(svg),
	:global([dir='rtl']) .next :global(svg) {
		transform: scaleX(-1);
	}
	:global([dir='rtl']) .prev :global(svg) {
		transform: none;
	}
</style>
