<script lang="ts">
	// A leaver's final settlement (docs/PAYROLL.md "Final settlement"): who, the last working day and why, notice
	// either way, leave not taken, the ticket home, other amounts owed. Gratuity, leave pay and the loans left are
	// worked out by the server; the result is a draft run approved and paid like any other.
	import { untrack } from 'svelte';
	import { ApiError, post } from '#lib/api.ts';
	import { fieldErrors, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { lacking } from '#lib/validators.ts';
	import { date, today } from '#lib/format.ts';
	import { typedDeductions, type Deduction, type Employee, type Run, type SettlementReason } from '#lib/payroll.ts';
	import DeductionRows from './DeductionRows.svelte';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Picker from './Picker.svelte';

	let {
		cid,
		employees,
		open = $bindable(),
		preset = null,
		oncreated
	}: { cid: string; employees: Employee[]; open: boolean; preset?: { employee_id: string; last_day?: string } | null; oncreated: (r: Run) => void } = $props();

	const blank = (employee_id = '', last_day = today()) => ({ employee_id, last_day, reason: 'resignation' as SettlementReason, known_on: '', notice_days: '0', notice_by_worker: false, leave_days: '', ticket: '', salary_days: '0', timesheets: true });
	let form = $state(blank());
	let deductions = $state<Deduction[]>([]);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	// Entitlements are one leaver's own: opening the form or naming another employee starts them anew.
	function start(e?: Employee, last_day?: string) {
		form = blank(e?.id, last_day || e?.end_date || undefined);
		deductions = [];
		errors = {};
	}
	// On opening: the leaver People's offboarding named (once the employees are read), and their last working day.
	let started = false;
	$effect(() => {
		const [shown, e] = [open, employees.find((x) => x.id === preset?.employee_id)];
		untrack(() => {
			if (shown && (!started || (e && !form.employee_id))) start(e, preset?.last_day);
			started = shown;
		});
	});
	const reasons = $derived(
		(['resignation', 'termination', 'contract_expiry', 'dismissal', 'death'] as const).map((r) => ({ value: r, label: t(`stl.r_${r}`), hint: t(`stl.r_${r}_hint`) }))
	);
	const people = $derived(employees.filter((e) => e.payroll_ready).map((e) => ({ value: e.id, label: e.name, hint: e.end_date ? t('stl.leaves_on', { date: e.end_date }) : (e.designation ?? undefined) })));
	const difc = $derived(employees.find((e) => e.id === form.employee_id)?.eos?.scheme === 'dews');
	const dismissed = $derived(form.reason === 'dismissal');

	async function create(e: SubmitEvent) {
		e.preventDefault();
		deductions = typedDeductions(deductions);
		errors = lacking('deductions', deductions, 'amount');
		if (Object.keys(errors).length) return;
		busy = true;
		try {
			const body = {
				employee_id: form.employee_id,
				last_day: form.last_day,
				reason: form.reason,
				known_on: form.reason === 'death' ? form.known_on || undefined : undefined,
				notice_days: Number(form.notice_days || 0),
				notice_by_worker: form.notice_by_worker,
				leave_days: form.leave_days || undefined,
				ticket: dismissed ? undefined : form.ticket || undefined,
				salary_days: Number(form.salary_days || 0),
				without_timesheets: !form.timesheets,
				deductions
			};
			const run = await post<Run>(`/api/companies/${cid}/payroll/settlements`, body);
			open = false;
			oncreated(run);
		} catch (err) {
			errors = fieldErrors(err);
			// Days the month's pay run counted already: the server's message names them.
			const days = err instanceof ApiError && err.error === 'salary_paid_by_run' ? err.message.match(/\d{4}-\d\d-\d\d/g) : null;
			if (days?.length === 2) return void (errors = { salary_days: t('v.paid_by_run', { from: date(days[0]), to: date(days[1]) }) });
			toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<Modal bind:open title={t('stl.new')}>
	<form class="stack" onsubmit={create} novalidate>
		<p class="small muted">{t('stl.intro')}</p>
		<Picker id="stl-emp" label={t('prl.employee')} value={form.employee_id} options={people} onchange={(id) => id !== form.employee_id && start(employees.find((x) => x.id === id))} error={errors.employee_id} />
		<div class="grid c2">
			<Field id="stl-last" label={t('prl.f_end')} type="date" bind:value={form.last_day} hint={form.reason === 'death' ? undefined : t('stl.due_hint')} error={errors.last_day} />
			<Picker id="stl-reason" label={t('stl.reason')} value={form.reason} options={reasons} onchange={(r) => (form.reason = r as SettlementReason)} error={errors.reason} />
			{#if form.reason === 'death'}
				<Field id="stl-known" label={t('stl.known_on')} type="date" optional bind:value={form.known_on} hint={t('stl.known_hint')} error={errors.known_on} />
			{/if}
		</div>
		<span class="section-title">{t('stl.entitlements')}</span>
		<div class="grid c2">
			<Field id="stl-notice" label={t('stl.notice_days')} type="number" min="0" max="90" bind:value={form.notice_days} hint={t('stl.notice_hint')} error={errors.notice_days} />
			<Field id="stl-leave" label={t('stl.leave_days')} bind:value={form.leave_days} inputmode="decimal" dir="ltr" optional hint={difc ? t('stl.leave_hint_difc') : t('stl.leave_hint')} error={errors.leave_days} />
			<Field id="stl-ticket" label={t('stl.ticket')} bind:value={form.ticket} inputmode="decimal" dir="ltr" optional disabled={dismissed} hint={dismissed ? t('stl.ticket_dismissal') : t('stl.ticket_hint')} error={errors.ticket} />
			<Field id="stl-days" label={t('stl.salary_days')} type="number" min="0" max="31" bind:value={form.salary_days} hint={t('stl.salary_days_hint')} error={errors.salary_days} />
		</div>
		<label class="check"><input type="checkbox" bind:checked={form.timesheets} /><span>{t('stl.timesheets')}</span></label>
		<label class="check"><input type="checkbox" bind:checked={form.notice_by_worker} /><span>{t('stl.notice_by_worker')}</span></label>
		<span class="section-title">{t('stl.owed')}</span>
		<p class="small muted">{t('stl.owed_hint')}</p>
		<DeductionRows bind:items={deductions} kinds={['other', 'damage', 'overpayment', 'penalty', 'iloe_fine']} idp="stl-ded" {errors} prefix="deductions." />
		{#if errors.deductions}<p class="err small" role="alert">{t(`v.${errors.deductions}` as 'v.exceeds_pay')}</p>{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy || !form.employee_id}>{t('stl.create')}</button>
		</div>
	</form>
</Modal>

<style>
	.end {
		justify-content: flex-end;
	}
	.err {
		color: var(--danger);
	}
</style>
