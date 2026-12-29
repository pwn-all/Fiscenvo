<script lang="ts">
	// Setting attendance up (docs/ATTENDANCE.md): the rules the law leaves to the company, work schedules, the
	// calendar (public holidays confirmed each year, days off, short days, Ramadan hours, events) and who clocks as
	// which employee on which schedule.
	import { untrack } from 'svelte';
	import { ApiError, get, put } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { holidayName } from '#lib/holidays.ts';
	import { date, hijri } from '#lib/format.ts';
	import { hm, weekdays, type CalException, type Holiday, type Person, type Schedule, type Settings } from '#lib/attendance.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Modal from './Modal.svelte';
	import SetupCard from './SetupCard.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/attendance`);
	let s = $state<Settings | null>(null);
	let members = $state<{ user_id: string; name: string }[]>([]);
	let error = $state('');
	let busy = $state(false);
	let errors = $state<Record<string, string>>({});
	let opened = $state({ rules: false, schedules: false, calendar: false, people: false });

	async function load() {
		try {
			const loaded = await get<Settings>(`${base}/settings`);
			members = (await get<{ members: { user_id: string; name: string }[] }>(`/api/companies/${cid}/members`)).members;
			opened = { rules: !loaded.policy.annual_leave_days, schedules: !loaded.schedules.length, calendar: false, people: false };
			s = loaded;
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(load);
	});
	const writable = $derived(canWrite('attendance'));

	async function save(message = t('att.saved')) {
		if (!s) return false;
		busy = true;
		errors = {};
		try {
			s = await put<Settings>(`${base}/settings`, { version: s.version, policy: s.policy, schedules: s.schedules, exceptions: s.exceptions });
			toast(message);
			return true;
		} catch (e) {
			errors = fieldErrors(e);
			toastError(e);
			return false;
		} finally {
			busy = false;
		}
	}

	// --- Rules -----------------------------------------------------------------------------------
	const RATES = ['overtime', 'night', 'rest_day', 'holiday'] as const;
	const counting = $derived([
		{ value: 'calendar', label: t('att.counting.calendar'), hint: t('att.counting.calendar_hint') },
		{ value: 'working', label: t('att.counting.working'), hint: t('att.counting.working_hint') }
	]);
	const bases = $derived([
		{ value: 'basic', label: t('att.basis.basic'), hint: t('att.basis.basic_hint') },
		{ value: 'fixed', label: t('att.basis.fixed'), hint: t('att.basis.fixed_hint') }
	]);
	const restPay = $derived([
		{ value: 'pay', label: t('att.rest.pay'), hint: t('att.rest.pay_hint') },
		{ value: 'off', label: t('att.rest.off'), hint: t('att.rest.off_hint') }
	]);

	// --- Schedules -------------------------------------------------------------------------------
	const names = $derived(weekdays(intlLocale()));
	const workday = () => ({ start: '08:00', end: '17:00', break_minutes: 60 });
	function addSchedule() {
		s!.schedules.push({ name: '', days: [workday(), workday(), workday(), workday(), workday(), null, null], shifts: false });
		opened.schedules = true;
	}
	const weekly = (x: Schedule) =>
		x.days.reduce((sum, d) => {
			if (!d?.start || !d.end) return sum;
			const [a, b] = [d.start, d.end].map((v) => Number(v.slice(0, 2)) * 60 + Number(v.slice(3, 5))) as [number, number];
			return sum + Math.max(0, (b > a ? b - a : b + 1440 - a) - Number(d.break_minutes || 0));
		}, 0);

	// --- Calendar --------------------------------------------------------------------------------
	const kinds = $derived((['holiday', 'day_off', 'short_day', 'ramadan', 'event'] as const).map((k) => ({ value: k, label: t(`att.exc.${k}`), hint: t(`att.exc_hint.${k}`) })));
	let excOpen = $state(false);
	let exc = $state<CalException>({ kind: 'day_off', name: '', from: '', to: '', employees: [], extra: false });
	let excIndex = $state(-1);
	function editException(i: number) {
		excIndex = i;
		exc = i >= 0 ? structuredClone($state.snapshot(s!.exceptions[i]!)) : { kind: 'day_off', name: '', from: '', to: '', employees: [], extra: false, hours: null, start: null, end: null };
		excOpen = true;
	}
	async function saveException(e: SubmitEvent) {
		e.preventDefault();
		const before = $state.snapshot(s!.exceptions);
		const x = { ...exc, to: exc.to || exc.from, hours: exc.kind === 'short_day' || exc.kind === 'ramadan' ? exc.hours || null : null };
		if (excIndex >= 0) s!.exceptions[excIndex] = x;
		else s!.exceptions.push(x);
		if (await save()) excOpen = false;
		else s!.exceptions = before;
	}
	async function removeException(i: number) {
		const before = $state.snapshot(s!.exceptions);
		s!.exceptions.splice(i, 1);
		if (!(await save())) s!.exceptions = before;
	}
	const sorted = $derived((s?.exceptions ?? []).map((x, i) => ({ x, i })).sort((a, b) => b.x.from.localeCompare(a.x.from)));
	const who = (x: CalException) => (x.employees.length ? x.employees.map((id) => s?.people.find((p) => p.employee_id === id)?.name ?? '?').join(', ') : t('att.everyone'));

	let holOpen = $state(false);
	let year = $state(String(new Date().getFullYear() + (new Date().getMonth() >= 10 ? 1 : 0)));
	let holidays = $state<(Holiday & { pick: boolean })[]>([]);
	const last = latest();
	async function suggest() {
		try {
			const r = await last(get<{ holidays: Holiday[] }>(`${base}/holidays?year=${year}`));
			const have = (h: Holiday) => s!.exceptions.some((x) => x.name === h.name && x.from.slice(0, 4) === h.from.slice(0, 4));
			holidays = r.holidays.map((h) => ({ ...h, pick: !have(h) }));
			holOpen = true;
		} catch (e) {
			toastError(e);
		}
	}
	async function confirmHolidays() {
		const before = $state.snapshot(s!.exceptions);
		for (const h of holidays.filter((x) => x.pick)) s!.exceptions.push({ kind: h.kind, name: h.name, from: h.from, to: h.to || h.from, employees: [], extra: false });
		if (await save(t('att.holidays_added'))) holOpen = false;
		else s!.exceptions = before;
	}

	// --- People ----------------------------------------------------------------------------------
	let personErrors = $state<Record<string, Record<string, string>>>({});
	async function savePerson(p: Person) {
		busy = true;
		try {
			const r = await put<Settings>(`${base}/people/${p.employee_id}`, { ...p, probation_end: p.probation_end || null, annual_adjustment: p.annual_adjustment || '0' });
			s = r;
			personErrors[p.employee_id] = {};
			toast(t('att.person_saved', { name: p.name }));
		} catch (e) {
			personErrors[p.employee_id] = fieldErrors(e);
			toastError(e);
			// Changed here or in People since: what is saved now, to change again.
			if (e instanceof ApiError && e.error === 'employee_changed') {
				const now = (await get<Settings>(`${base}/settings`).catch(() => null))?.people.find((x) => x.employee_id === p.employee_id);
				if (now) Object.assign(p, now);
			}
		} finally {
			busy = false;
		}
	}
	const memberOptions = $derived([{ value: '', label: t('att.no_member') }, ...members.map((m) => ({ value: m.user_id, label: m.name }))]);
	const scheduleOptions = $derived([{ value: '', label: t('att.default_schedule') }, ...(s?.schedules ?? []).filter((x) => x.id).map((x) => ({ value: x.id!, label: x.name }))]);
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !s}
	<div class="skeleton" style="height: 260px"></div>
{:else}
	{@const st = s}
	<div class="stack">
		<SetupCard id="att-rules" icon="sliders" title={t('att.rules')} status={st.policy.annual_leave_days ? t('att.rules_done', { counting: t(`att.counting.${st.policy.annual_leave_days}`) }) : t('att.rules_todo')} done={!!st.policy.annual_leave_days} bind:open={opened.rules}>
			<form class="stack" onsubmit={(e) => { e.preventDefault(); save(); }} novalidate>
				<Picker id="att-counting" field="policy.annual_leave_days" label={t('att.counting.label')} value={st.policy.annual_leave_days ?? ''} placeholder={t('att.choose')} options={counting} onchange={(v) => (st.policy.annual_leave_days = v as 'calendar' | 'working')} error={errors['policy.annual_leave_days']} />
				<div class="grid c2">
					<Field id="att-grace" label={t('att.grace')} type="number" min="0" max="120" bind:value={st.policy.grace_minutes} hint={t('att.grace_hint')} error={errors['policy.grace_minutes']} />
					<Picker id="att-basis" label={t('att.basis.label')} bind:value={st.policy.rates.basis} options={bases} />
				</div>
				<span class="section-title">{t('att.rates')}</span>
				<p class="small muted">{t('att.rates_hint')}</p>
				<div class="grid c2">
					{#each RATES as k (k)}
						<Field id="att-rate-{k}" label={t(`att.rate.${k}`)} inputmode="decimal" dir="ltr" bind:value={st.policy.rates[k]} hint={t('att.rate_min', { n: st.minimum[k] })} error={errors[`policy.rates.${k}`] ? tc('att.rate_err', errors[`policy.rates.${k}`]) : undefined} />
					{/each}
				</div>
				<Picker id="att-restpay" label={t('att.rest.label')} value={st.policy.rates.pay_rest_days ? 'pay' : 'off'} options={restPay} onchange={(v) => (st.policy.rates.pay_rest_days = v === 'pay')} />
				<label class="check"><input type="checkbox" bind:checked={st.policy.record_network} />{t('att.record_network')}</label>
				<p class="small muted">{t('att.record_network_hint')}</p>
				{#if writable}<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button></div>{/if}
			</form>
		</SetupCard>

		<SetupCard id="att-schedules" icon="clock" title={t('att.schedules')} status={st.schedules.length ? t('att.schedules_n', { n: st.schedules.length }) : t('att.schedules_todo')} done={st.schedules.length > 0} bind:open={opened.schedules}>
			<div class="stack">
				<p class="small muted">{t('att.schedules_hint')}</p>
				{#each st.schedules as x, i (x.id ?? i)}
					<fieldset class="sched stack">
						<div class="row">
							<div class="grow"><Field id="sch-{i}-name" label={t('att.schedule_name')} bind:value={x.name} error={errors[`schedules.${i}.name`]} /></div>
							<label class="check"><input type="checkbox" bind:checked={x.shifts} />{t('att.shift_work')}</label>
						</div>
						<div class="week">
							{#each x.days as d, di (di)}
								<div class="wd" class:off={!d}>
									<label class="check"><input type="checkbox" checked={!!d} onchange={(e) => (x.days[di] = e.currentTarget.checked ? workday() : null)} /><span class="strong">{names[di]}</span></label>
									{#if d}
										<input type="time" aria-label="{names[di]} · {t('att.starts')}" bind:value={d.start} />
										<input type="time" aria-label="{names[di]} · {t('att.ends')}" bind:value={d.end} />
										<input type="number" min="0" max="240" class="brk" aria-label="{names[di]} · {t('att.break_min')}" bind:value={d.break_minutes} />
										<span class="small muted">{t('att.break_min')}</span>
									{:else}
										<span class="small muted">{t('att.kind.rest')}</span>
									{/if}
									{#if errors[`schedules.${i}.days.${di}`]}<span class="err small">{tc('err', errors[`schedules.${i}.days.${di}`])}</span>{/if}
								</div>
							{/each}
						</div>
						<p class="small">{t('att.weekly', { hours: hm(weekly(x)) })}
							{#if weekly(x) > 48 * 60 || x.days.some((d) => d && weekly({ ...x, days: [d] }) > 8 * 60)} <span class="badge warn">{t('att.over_legal')}</span>{/if}
							{#if x.days.some((d) => d && weekly({ ...x, days: [d] }) > 5 * 60 && Number(d.break_minutes) < 60)} <span class="badge warn">{t('att.short_break')}</span>{/if}
						</p>
						{#if writable && st.schedules.length > 1}<button type="button" class="btn ghost sm danger" onclick={() => st.schedules.splice(i, 1)}><Icon name="trash" size={14} />{t('att.remove_schedule')}</button>{/if}
					</fieldset>
				{/each}
				{#if writable}
					<div class="row between">
						<button type="button" class="btn" onclick={addSchedule}><Icon name="plus" size={18} />{t('att.add_schedule')}</button>
						<button type="button" class="btn primary" disabled={busy} onclick={() => save()}>{t('common.save')}</button>
					</div>
				{/if}
			</div>
		</SetupCard>

		<SetupCard id="att-calendar" icon="book" title={t('att.calendar')} status={t('att.calendar_n', { n: st.exceptions.length })} done={st.exceptions.some((x) => x.kind === 'holiday')} bind:open={opened.calendar}>
			<div class="stack">
				<p class="small muted">{t('att.calendar_hint')}</p>
				{#if writable}
					<div class="row">
						<button type="button" class="btn" onclick={() => editException(-1)}><Icon name="plus" size={18} />{t('att.add_exception')}</button>
						<span class="row"><label class="sr-only" for="att-year">{t('att.year')}</label><input id="att-year" class="year" type="number" min="2020" max="2100" bind:value={year} /><button type="button" class="btn" onclick={suggest}><Icon name="globe" size={18} />{t('att.uae_holidays')}</button></span>
					</div>
				{/if}
				<ul class="list">
					{#each sorted as { x, i } (x.id ?? `${x.name}${i}`)}
						<li class="list-item">
							<span class="badge {x.kind === 'holiday' ? 'info' : x.kind === 'ramadan' ? 'accent' : ''}">{t(`att.exc.${x.kind}`)}</span>
							<span class="grow stack tight">
								<span class="strong">{holidayName(x.name)}</span>
								<span class="small muted">{date(x.from)}{#if x.to !== x.from}{' – '}{date(x.to)}{/if} · {who(x)}{#if x.kind === 'short_day'}{' · '}{t('att.hours_n', { n: x.hours ?? '' })}{/if}{#if x.kind === 'event'}{' · '}<span dir="ltr">{x.start}–{x.end}</span>{#if x.extra}{' · '}{t('att.extra_time')}{/if}{/if}</span>
							</span>
							{#if writable}
								<button type="button" class="btn ghost sm icon" aria-label={t('common.edit')} onclick={() => editException(i)}><Icon name="edit" size={16} /></button>
								<button type="button" class="btn ghost sm icon" aria-label={t('common.delete')} onclick={() => removeException(i)}><Icon name="trash" size={16} /></button>
							{/if}
						</li>
					{:else}
						<li class="empty small muted">{t('att.no_exceptions')}</li>
					{/each}
				</ul>
			</div>
		</SetupCard>

		<SetupCard id="att-people" icon="users" title={t('att.people')} status={t('att.people_n', { n: st.people.filter((p) => p.user_id).length, total: st.people.length })} done={st.people.some((p) => p.user_id)} bind:open={opened.people}>
			<div class="stack">
				<p class="small muted">{t('att.people_hint')}</p>
				{#if !st.people.length}<p class="small">{t('att.no_people_sub')} <a href="/c/{cid}/payroll?tab=employees">{t('att.to_payroll')}</a></p>{/if}
				{#each st.people as p (p.employee_id)}
					{@const pe = personErrors[p.employee_id] ?? {}}
					<fieldset class="person stack">
						<legend class="strong">{p.name}{#if p.department}{' '}<span class="small muted">· {p.department}</span>{/if}</legend>
						<div class="grid c2">
							<Picker id="pp-{p.employee_id}-user" label={t('att.signs_in_as')} value={p.user_id ?? ''} options={memberOptions} onchange={(v) => (p.user_id = v || null)} error={pe.user_id} />
							<Picker id="pp-{p.employee_id}-sched" label={t('att.schedule')} value={p.schedule_id ?? ''} options={scheduleOptions} onchange={(v) => (p.schedule_id = v || null)} error={pe.schedule_id} />
							<Field id="pp-{p.employee_id}-prob" label={t('att.probation_end')} type="date" bind:value={p.probation_end} optional hint={!p.probation_end && p.people_probation_end ? t('att.probation_people', { date: date(p.people_probation_end) }) : t('att.probation_hint')} error={pe.probation_end} />
							<Field id="pp-{p.employee_id}-adj" label={t('att.adjustment')} inputmode="decimal" dir="ltr" bind:value={p.annual_adjustment} hint={t('att.adjustment_hint')} error={pe.annual_adjustment} />
						</div>
						<label class="check"><input type="checkbox" bind:checked={p.overtime_exempt} />{t('att.exempt')}</label>
						{#if writable}<div class="row end"><button type="button" class="btn sm" disabled={busy} onclick={() => savePerson(p)}>{t('common.save')}</button></div>{/if}
					</fieldset>
				{/each}
			</div>
		</SetupCard>
	</div>

	<Modal bind:open={excOpen} title={excIndex >= 0 ? t('att.edit_exception') : t('att.add_exception')}>
		<form class="stack" onsubmit={saveException} novalidate>
			<Picker id="exc-kind" label={t('att.exc_kind')} bind:value={exc.kind} options={kinds} />
			<Field id="exc-name" label={t('att.exc_name')} bind:value={exc.name} />
			<div class="grid c2">
				<Field id="exc-from" label={t('att.from')} type="date" bind:value={exc.from} />
				<Field id="exc-to" label={t('att.to')} type="date" bind:value={exc.to} optional />
			</div>
			{#if exc.kind === 'short_day'}
				<Field id="exc-hours" label={t('att.short_hours')} inputmode="decimal" dir="ltr" bind:value={exc.hours} />
			{:else if exc.kind === 'ramadan'}
				<Field id="exc-hours" label={t('att.ramadan_less')} inputmode="decimal" dir="ltr" bind:value={exc.hours} optional hint={t('att.ramadan_hint')} />
			{:else if exc.kind === 'event'}
				<div class="grid c2">
					<Field id="exc-start" label={t('att.starts')} type="time" bind:value={exc.start} />
					<Field id="exc-end" label={t('att.ends')} type="time" bind:value={exc.end} />
				</div>
				<label class="check"><input type="checkbox" bind:checked={exc.extra} />{t('att.extra_label')}</label>
			{/if}
			<fieldset class="stack tight">
				<legend class="label">{t('att.applies_to')}</legend>
				<p class="small muted">{t('att.applies_hint')}</p>
				<div class="pick">
					{#each s.people as p (p.employee_id)}
						<label class="check"><input type="checkbox" checked={exc.employees.includes(p.employee_id)} onchange={(e) => (exc.employees = e.currentTarget.checked ? [...exc.employees, p.employee_id] : exc.employees.filter((x) => x !== p.employee_id))} />{p.name}</label>
					{/each}
				</div>
			</fieldset>
			{#if Object.keys(errors).some((k) => k.startsWith('exceptions'))}<p class="err">{t('att.exception_invalid')}</p>{/if}
			<div class="row end">
				<button type="button" class="btn" onclick={() => (excOpen = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy || !exc.name || !exc.from}>{t('common.save')}</button>
			</div>
		</form>
	</Modal>

	<Modal bind:open={holOpen} title={t('att.holidays_title', { year })}>
		<div class="stack">
			<p class="small muted">{t('att.holidays_hint')}</p>
			{#each holidays as h, i (h.name + i)}
				<div class="hol">
					<label class="check"><input type="checkbox" bind:checked={h.pick} /><span class="strong">{holidayName(h.name)}</span>{#if h.moon}<span class="badge warn">{t('att.moon')}</span>{/if}</label>
					{#if h.moon && hijri(h.from)}<span class="small muted">{hijri(h.from)}</span>{/if}
					<div class="row">
						<input type="date" aria-label="{holidayName(h.name)} · {t('att.from')}" bind:value={h.from} />
						<input type="date" aria-label="{holidayName(h.name)} · {t('att.to')}" bind:value={h.to} />
					</div>
				</div>
			{/each}
			{#if holidays.length < 3}<p class="small">{t('att.holidays_unknown')}</p>{/if}
			<div class="row end">
				<button type="button" class="btn" onclick={() => (holOpen = false)}>{t('common.cancel')}</button>
				<button type="button" class="btn primary" disabled={busy || !holidays.some((h) => h.pick)} onclick={confirmHolidays}><Icon name="check" size={18} />{t('att.confirm_holidays')}</button>
			</div>
		</div>
	</Modal>
{/if}

<style>
	fieldset {
		border: 0;
		margin: 0;
		padding: 0;
		min-width: 0;
	}
	.sched,
	.person {
		padding: var(--s2);
		border-radius: 18px;
		border: 1px solid var(--border);
	}
	.person legend {
		float: inline-start;
		width: 100%;
		margin-block-end: var(--s1);
	}
	.week {
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	.wd {
		display: grid;
		grid-template-columns: minmax(90px, 1fr) auto auto auto auto;
		align-items: center;
		gap: 8px;
	}
	.wd.off {
		grid-template-columns: minmax(90px, 1fr) 4fr;
	}
	.wd input[type='time'] {
		width: auto;
		min-width: 0;
	}
	.brk {
		width: 72px;
	}
	.year {
		width: 96px;
	}
	.pick {
		display: flex;
		flex-wrap: wrap;
		gap: 0 var(--s2);
	}
	.hol {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: var(--s1);
		padding-block: 6px;
		border-block-end: 1px solid var(--border);
	}
	.hol input {
		width: auto;
	}
	@media (max-width: 639px) {
		.wd {
			grid-template-columns: 1fr 1fr;
		}
		.wd > .check {
			grid-column: 1 / -1;
		}
		.wd.off {
			grid-template-columns: 1fr auto;
		}
		.wd.off > .check {
			grid-column: auto;
		}
	}
</style>
