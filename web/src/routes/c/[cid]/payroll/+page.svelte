<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { ApiError, del, downloadBlob, get, getBlob, post, postBlob, put, seen } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, monthLabel, num, today } from '#lib/format.ts';
	import { fixedDeductions, fixedPay, needsPay, payFirstDay, pensionShare, typedDeductions, type Deduction, type DeductionKind, type Employee, type EmployeeInput, type Gratuity, type Loan, type PayrollBank, type Pay, type PayrollSettings, type Provisions, type Run, type RunSummary, type WpsCompliance } from '#lib/payroll.ts';
	import Field from '#lib/components/Field.svelte';
	import CountrySelect from '#lib/components/CountrySelect.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import PayrollImport from '#lib/components/PayrollImport.svelte';
	import { hm } from '#lib/attendance.ts';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import PensionFields from '#lib/components/PensionFields.svelte';
	import PayrollLoans from '#lib/components/PayrollLoans.svelte';
	import PayrollSettlement from '#lib/components/PayrollSettlement.svelte';
	import { badAmounts, decimalInput, sumAmounts } from '#lib/calc.ts';
	import { lacking } from '#lib/validators.ts';
	import DeductionRows from '#lib/components/DeductionRows.svelte';
	import History from '#lib/components/History.svelte';
	import DimsPicker from '#lib/components/DimsPicker.svelte';
	import IbanCheck from '#lib/components/IbanCheck.svelte';
	import PayrollBankSetup from '#lib/components/PayrollBankSetup.svelte';
	import PayrollBankRun from '#lib/components/PayrollBankRun.svelte';
	import PayrollMinistry from '#lib/components/PayrollMinistry.svelte';

	type Tab = 'runs' | 'employees' | 'loans' | 'gratuity' | 'wps' | 'settings';
	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}`);
	let tab = $state<Tab>((page.url.searchParams.get('tab') as Tab) || 'runs');
	const tabs = $derived<{ id: Tab; label: string }[]>([
		{ id: 'runs', label: t('prl.tab_runs') },
		{ id: 'employees', label: t('prl.tab_employees') },
		{ id: 'loans', label: t('loan.tab') },
		{ id: 'gratuity', label: t('hx.tab_provisions') },
		{ id: 'wps', label: t('wps.tab') },
		{ id: 'settings', label: t('prl.tab_settings') }
	]);

	let error = $state('');
	let runs = $state<RunSummary[] | null>(null);
	let employees = $state<Employee[] | null>(null);
	let gratuity = $state<Gratuity | null>(null);
	let settings = $state<PayrollSettings | null>(null);
	// Through the bank: what the bank connection offers (hidden otherwise) and the ministry's last answers.
	let bank = $state<PayrollBank | null>(null);
	const ministryLatest = $derived(bank?.features.includes('wps_status') ? bank.wps_status?.months.toSorted((a, b) => b.month.localeCompare(a.month))[0] : undefined);

	async function load<T>(path: string, set: (v: T) => void, last = latest()) {
		try {
			set(await last(get<T>(`${base}${path}`)));
		} catch (e) {
			error = errorText(e);
		}
	}
	// Every employee anew: an approval moves the first day of the next raise, a settlement sets the last working day.
	const lastEmployees = latest();
	const loadEmployees = () => load<Employee[]>('/employees', (v) => (employees = v), lastEmployees);
	$effect(() => {
		const current = tab;
		cid;
		if (!isAdmin()) return;
		untrack(() => {
			if (!bank) load<PayrollBank>('/payroll/bank', (v) => (bank = v));
			if (current === 'runs' && !runs) load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
			// The runs tab lists who a run would refuse (their pay is missing).
			if ((current === 'employees' || current === 'loans' || current === 'runs') && !employees) loadEmployees();
			if (current === 'gratuity') loadGratuity();
			if (current === 'wps') loadWps();
			if (current === 'settings' && !settings) load<PayrollSettings>('/payroll/settings', (v) => (settings = v));
		});
	});

	// --- Pay runs ---------------------------------------------------------------------------------
	let newMonth = $state(today().slice(0, 7));
	let run = $state<Run | null>(null);
	let runOpen = $state(false);
	let approvalError = $state('');
	let busy = $state('');
	let edits = $state<Record<string, { variable: string; arrears: string[]; leave_days: number; items: Deduction[]; encash: string; ticket: string }>>({});
	let savedEdits = $state('');
	const dirty = $derived(run?.status === 'draft' && JSON.stringify(edits) !== savedEdits);
	let openItems = $state<string | null>(null);
	let loanLabels = $state<Record<string, string>>({});
	// Approval refused for UAE nationals below the minimum wage: who, and the approver's reason to go ahead.
	let belowMinimum = $state<string[]>([]);
	let overrideReason = $state('');
	// A final settlement for a leaver, also opened from People's offboarding (`?settle=<employee>&last_day=`).
	let settleOpen = $state(!!page.url.searchParams.get('settle'));
	const settlePreset = page.url.searchParams.get('settle') ? { employee_id: page.url.searchParams.get('settle')!, last_day: page.url.searchParams.get('last_day') ?? undefined } : null;
	$effect(() => {
		if (settleOpen && isAdmin()) untrack(() => !employees && loadEmployees());
	});
	let lineErrors = $state<Record<string, string>>({});
	let paidOn = $state(today());
	let importOpen = $state(false);

	async function createRun(e: SubmitEvent) {
		e.preventDefault();
		busy = 'create';
		try {
			showRun(await post<Run>(`${base}/payroll/runs`, { month: newMonth }));
			runs = null;
			load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	function showRun(r: Run) {
		run = r;
		// A line saved before typed deductions has its total only: shown as one "other" deduction.
		const items = (l: Run['lines'][number]) => {
			const typed = l.deduction_items ?? [];
			const rest = Number(l.deductions) - typed.reduce((s, d) => s + Number(d.amount), 0) - Number(fixedDeductions(l));
			return rest > 0.004 ? [...typed, { kind: 'other' as const, amount: rest.toFixed(2), note: '' }] : typed.map((d) => ({ ...d }));
		};
		edits = Object.fromEntries(r.lines.map((l) => [l.employee_id, { variable: l.variable, arrears: (l.arrears ?? []).map((a) => a.month), leave_days: l.leave_days, items: items(l), encash: l.leave_encashment?.days ?? '', ticket: Number(l.air_ticket ?? 0) ? l.air_ticket! : '' }]));
		savedEdits = JSON.stringify(edits);
		skipped = [];
		lineErrors = {};
		belowMinimum = [];
		overrideReason = '';
		openItems = null;
		approvalError = '';
		runOpen = true;
		if (r.lines.some((l) => l.deduction_items?.some((d) => d.loan_id))) loadLoanLabels();
	}

	async function loadLoanLabels() {
		try {
			const loans = await get<Loan[]>(`${base}/payroll/loans`);
			loanLabels = Object.fromEntries(loans.map((l) => [l.id, `${date(l.date)} · ${t('loan.left', { amount: money(l.balance) })}`]));
		} catch {
			loanLabels = {};
		}
	}

	async function openRun(id: string) {
		try {
			showRun(await get<Run>(`${base}/payroll/runs/${id}`));
		} catch (e) {
			toastError(e);
		}
	}

	const runBody = () => ({
		updated_at: run!.updated_at,
		lines: run!.lines.map((l) => {
			const ed = edits[l.employee_id]!;
			return { employee_id: l.employee_id, variable: ed.variable || '0', arrears: ed.arrears, leave_days: Number(ed.leave_days || 0), deduction_items: ed.items.filter((d) => d.amount.trim()), leave_encashment_days: ed.encash || '0', air_ticket: ed.ticket || '0' };
		})
	});
	// The run as the edits would make it, worked out by the server without saving: the pension share, the limits on
	// deductions and the unpaid days change each other. Until its answer comes, no figure is shown.
	let previewed = $state<{ of: string; run: Run } | null>(null);
	const editsOf = $derived(run && dirty ? `${run.id} ${run.updated_at} ${JSON.stringify(edits)}` : '');
	const shown = $derived(dirty ? (previewed?.of === editsOf ? previewed.run : null) : run);
	$effect(() => {
		if (!dirty || !run) return;
		const [of, id, body] = [editsOf, run.id, runBody()];
		const timer = setTimeout(async () => {
			try {
				previewed = { of, run: await put<Run>(`${base}/payroll/runs/${id}`, { ...body, preview: true }) };
			} catch {
				previewed = null; // an amount half typed, or refused: saving names the reason
			}
		}, 400);
		return () => clearTimeout(timer);
	});
	const extrasOf = (l: Run['lines'][number]) => Number(l.leave_encashment?.amount ?? 0) + Number(l.air_ticket ?? 0);
	const hasPension = $derived(!!(shown ?? run)?.lines.some((l) => pensionShare(l) !== null));
	// Lines whose salary IBAN the bank did not confirm as the employee's: a warning before the WPS file goes out.
	const problems = $derived(Object.entries(run?.problems ?? {}).map(([field, code]) => ({ field, name: run!.lines[Number(field.split('.')[1])]?.name ?? '', code })));
	const ibanWarned = $derived((run?.iban_warnings ?? []).map((w) => run!.lines.find((l) => l.employee_id === w.employee_id)?.name).filter(Boolean));
	const DEDUCTION_KINDS: DeductionKind[] = ['other', 'absence', 'advance', 'loan', 'penalty', 'overpayment', 'damage', 'iloe_fine'];

	async function saveRun() {
		if (!run) return;
		// The rows shown are those sent, so an error lands on its row; one without its amount is asked for it, not left out.
		lineErrors = {};
		for (const [i, l] of run.lines.entries()) {
			const ed = edits[l.employee_id]!;
			ed.items = typedDeductions(ed.items);
			Object.assign(lineErrors, lacking(`lines.${i}.deduction_items`, ed.items, 'amount'));
		}
		if (Object.keys(lineErrors).length) {
			openItems = run.lines[Number(Object.keys(lineErrors)[0]!.split('.')[1])]!.employee_id;
			return toast(t('common.fix_errors'), 'err');
		}
		busy = 'save';
		try {
			showRun(await put<Run>(`${base}/payroll/runs/${run.id}`, runBody()));
			toast(t('prl.saved'));
			runs = null;
			load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
		} catch (e) {
			lineErrors = fieldErrors(e);
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function act(kind: 'approve' | 'paid' | 'delete', override = false) {
		if (!run) return;
		const reviewed = run;
		if (kind === 'approve' && dirty) return;
		if (kind === 'approve' && !override && !(await ask({ title: t('prl.approve_title'), body: `${t('prl.net')} ${money(reviewed.totals.net)}. ${t('prl.approve_body')}`, confirm: t('prl.approve') }))) return;
		if (kind === 'delete' && !(await ask({ title: t('prl.delete_run_title'), confirm: t('prl.delete_run'), danger: true }))) return;
		if (run !== reviewed || (kind === 'approve' && dirty)) return;
		approvalError = '';
		busy = kind;
		try {
			if (kind === 'delete') {
				await del(`${base}/payroll/runs/${run.id}${seen(reviewed)}`);
				runOpen = false;
				toast(t('prl.run_deleted'));
			} else {
				const body = kind === 'paid' ? { date: paidOn } : { updated_at: reviewed.updated_at, minimum_wage_override: override ? overrideReason : undefined };
				const r = await post<Run>(`${base}/payroll/runs/${run.id}/${kind}`, body);
				showRun(r);
				if (kind === 'approve') loadEmployees();
				toast(kind === 'approve' ? t('prl.approved') : t('prl.marked_paid'));
				if (r.warnings?.length) run.warnings = r.warnings;
			}
			runs = null;
			load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
		} catch (e) {
			if (e instanceof ApiError && e.error === 'draft_outdated') {
				await openRun(reviewed.id); // names who
				approvalError = t('prl.outdated_refused');
				return;
			}
			// UAE nationals below the minimum wage: name them, and ask for the reason to approve anyway.
			const fields = fieldErrors(e);
			const below = Object.entries(fields).filter(([, code]) => code === 'below_emirati_minimum_wage').map(([k]) => run?.lines[Number(k.split('.')[1])]?.name ?? '');
			if (kind === 'approve' && below.length) belowMinimum = below;
			else lineErrors = fields;
			if (kind === 'approve' && !Object.keys(fields).length) approvalError = errorText(e);
			else toastError(e);
		} finally {
			busy = '';
		}
	}

	async function downloadFile(path: string, filename: string) {
		try {
			downloadBlob(await getBlob(`${base}${path}`), filename);
		} catch (e) {
			toastError(e);
		}
	}

	async function certificate(employee: string) {
		if (busy) return;
		busy = 'certificate';
		try {
			downloadBlob(await postBlob(`${base}/people/${employee}/certificates`, { kind: 'experience' }), 'experience-certificate.pdf');
			toast(t('stl.certificate_issued'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
	const nameOf = (id: string) => run?.lines.find((l) => l.employee_id === id)?.name ?? '';

	/** "AED 10,000.00, AED 16,000.00 from 16 Dec 2026" */
	const payList = (pays: Pay[]) => pays.map((p) => (p.from ? t('prl.pay_from_day', { amount: money(fixedPay(p)), date: date(p.from) }) : money(fixedPay(p)))).join(', ');
	const lessOrMore = (x: string) => (x.startsWith('-') ? `+${money(x.slice(1))}` : `−${money(x)}`);
	const provisions = (a: Provisions) => (['gratuity', 'leave', 'ticket'] as const).filter((k) => Number(a[k] ?? 0)).map((k) => t(`prl.prov_${k}`, { amount: money(a[k]!) })).join(', ');

	// Bank details corrected after approval: the run takes them, the pay and the entries stay.
	async function renewDetails() {
		if (!run || !(await ask({ title: t('prl.renew_title'), body: t('prl.renew_body'), confirm: t('prl.renew') }))) return;
		busy = 'renew';
		try {
			showRun(await post<Run>(`${base}/payroll/runs/${run.id}/bank-details`, { updated_at: run.updated_at }));
			toast(t('prl.renewed'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	const refreshRuns = () => {
		runs = null;
		load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
	};

	// Wages of earlier months no run paid: into a line on the admin's click, never silently.
	const owed = $derived((run?.arrears ?? []).filter((x) => edits[x.employee_id] && !edits[x.employee_id]!.arrears.includes(x.month)));
	function addArrears(x: (typeof owed)[number]) {
		const ed = edits[x.employee_id]!;
		ed.variable = sumAmounts([decimalInput(ed.variable) || '0', x.amount]);
		ed.arrears.push(x.month);
	}
	// The staff, their insurance or their pay changed since the draft was made.
	const outdated = $derived(run?.outdated ?? []);
	const staffChanged = $derived(outdated.filter((x) => !x.why.startsWith('loan')));
	const loansChanged = $derived(outdated.filter((x) => x.why.startsWith('loan')));
	const refusing = $derived(staffChanged.some((x) => x.why !== 'pay'));
	async function redraft() {
		if (!run || dirty) return;
		busy = 'redraft';
		try {
			showRun(await post<Run>(`${base}/payroll/runs/${run.id}/redraft`, { updated_at: run.updated_at }));
			toast(t('prl.redrafted'));
			refreshRuns();
		} catch (e) {
			lineErrors = fieldErrors(e);
			approvalError = errorText(e);
			toastError(e);
		} finally {
			busy = '';
		}
	}

	// An approval or a payment made by mistake (docs/PAYROLL.md "Taking a run back").
	const runName = (r: Pick<RunSummary, 'kind' | 'month' | 'name'>) => (r.kind === 'settlement' ? `${t('stl.title')} · ${r.name ?? ''}` : `${t('prl.title')} · ${monthLabel(r.month)} ${r.month.slice(0, 4)}`);
	async function reopen() {
		if (!run) return;
		const r = run;
		const reason = await ask({ title: t('prl.reopen_title'), body: t(r.settlement ? 'prl.reopen_body_stl' : 'prl.reopen_body'), reason: t('prl.reopen_reason'), confirm: t('prl.reopen') });
		if (typeof reason !== 'string') return;
		busy = 'reopen';
		try {
			const send = (confirm: boolean) => post<Run>(`${base}/payroll/runs/${r.id}/reopen`, { updated_at: r.updated_at, reason, confirm });
			let back: Run;
			try {
				back = await send(false);
			} catch (e) {
				// Downloaded: the bank may pay with the file.
				if (!(e instanceof ApiError) || e.error !== 'file_downloaded') throw e;
				if (!(await ask({ title: t('prl.reopen_file_title'), body: t('prl.reopen_file_body'), confirm: t('prl.reopen_file_confirm'), danger: true }))) return;
				back = await send(true);
			}
			showRun(back);
			toast(t('prl.reopened'));
			loadEmployees();
			refreshRuns();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
	async function unpay() {
		if (!run || !(await ask({ title: t('prl.unpay_title'), body: t('prl.unpay_body'), confirm: t('prl.unpay') }))) return;
		busy = 'unpay';
		try {
			showRun(await del<Run>(`${base}/payroll/runs/${run.id}/paid`));
			toast(t('prl.unpaid'));
			refreshRuns();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	// Payslips (docs/PAYROLL.md "Payslips"): downloaded here, or emailed to each employee as an encrypted link.
	let skipped = $state<{ employee_id: string; name: string }[]>([]);
	async function sendPayslips() {
		if (!run || !(await ask({ title: t('hx.send_title'), body: t('hx.send_body'), confirm: t('hx.send') }))) return;
		busy = 'send';
		try {
			const r = await post<{ sent: number; skipped: { employee_id: string; name: string }[] }>(`${base}/payroll/runs/${run.id}/payslips/send`, {});
			skipped = r.skipped;
			toast(t('hx.sent', { n: r.sent }));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
	const hasScheme = $derived(!!run?.lines.some((l) => l.scheme));

	// Approved attendance timesheets: added to a line (or taken back out) on the admin's click, never silently.
	async function applyAttendance(ids: string[], remove = false) {
		if (!run || dirty) return;
		busy = 'attendance';
		try {
			showRun(await post<Run>(`${base}/payroll/runs/${run.id}/attendance`, { updated_at: run.updated_at, employee_ids: ids, remove }));
			toast(remove ? t('att.prl.removed') : t('att.prl.applied'));
		} catch (e) {
			lineErrors = fieldErrors(e);
			toastError(e);
		} finally {
			busy = '';
		}
	}
	const pending = $derived((run?.attendance ?? []).filter((a) => a.changed));

	async function downloadSif() {
		if (!run) return;
		const { id } = run;
		try {
			const f = await get<{ name: string; content: string }>(`${base}/payroll/runs/${id}/sif`);
			const a = document.createElement('a');
			a.href = URL.createObjectURL(new Blob([f.content], { type: 'text/plain' }));
			a.download = f.name;
			a.click();
			setTimeout(() => URL.revokeObjectURL(a.href), 1000);
			// The download is recorded on the run: its new version, which the next step sends back.
			const now = await get<Run>(`${base}/payroll/runs/${id}`);
			if (runOpen && run?.id === id) showRun(now);
		} catch (e) {
			toastError(e);
		}
	}

	// --- Employees --------------------------------------------------------------------------------
	const blank = (): EmployeeInput => ({
		name: '',
		person_id: '',
		nationality: '',
		joining_date: today(),
		routing_code: '',
		iban: '',
		basic: '',
		housing: '0',
		transport: '0',
		other_allowances: '0',
		custom_fields: {}
	});
	let emp = $state<EmployeeInput & { id?: string; updated_at?: string; iloe?: Employee['iloe'] }>(blank());
	let empOpen = $state(false);
	const attention = $derived(employees && newMonth ? needsPay(employees, newMonth) : []);
	// A deep link from People or the bell: `?employee={id}` opens their pay.
	let linked = page.url.searchParams.get('employee');
	$effect(() => {
		const e = linked && employees?.find((x) => x.id === linked);
		if (e) untrack(() => ((linked = null), editEmployee(e)));
	});
	let empErrors = $state<Record<string, string>>({});
	// Pay given for someone not on payroll is still checked: a refusal shows the section again, so it can be fixed.
	const payRefused = $derived(Object.keys(empErrors).some((k) => /^(basic|housing|transport|other_allowances|pay_from|routing_code|iban|pension|hours_per_week|eos|air_ticket)\b/.test(k)));
	// A contractual air ticket, kept as two plain fields while editing.
	let ticket = $state({ amount: '', every: '12' });
	// The employee as saved, and the first day typed for the pay in the form (undefined: the one offered).
	let saved = $state<Employee | undefined>();
	let payFrom = $state<string | undefined>();
	const firstDay = $derived(payFrom ?? payFirstDay(saved, emp));

	async function editEmployee(row: Employee | null) {
		let e = row;
		try {
			// As it is now: People edits the same person, and the list can be hours old.
			if (row) e = await get<Employee>(`${base}/employees/${row.id}`);
		} catch (err) {
			return toastError(err);
		}
		emp = e ? { ...e, custom_fields: { ...e.custom_fields }, pension: e.pension ? { ...e.pension, components: e.pension.components && [...e.pension.components] } : null, eos: e.eos ? { ...e.eos } : null } : blank();
		ticket = { amount: e?.air_ticket?.amount ?? '', every: String(e?.air_ticket?.every_months ?? 12) };
		saved = e ?? undefined;
		payFrom = undefined;
		empErrors = {};
		empOpen = true;
	}
	function setScheme(v: string) {
		// Only the savings scheme keeps the basic salary at enrolment (DEWS values the gratuity on the last one).
		emp.eos = v ? { scheme: v as 'dews' | 'savings', from: emp.eos?.from ?? (v === 'dews' ? '2020-02-01' : today()), basic: v === 'savings' ? (emp.eos?.basic ?? null) : null } : null;
	}

	const PAY_AMOUNTS = ['basic', 'housing', 'transport', 'other_allowances', 'amount', 'salary', 'hours_per_week', 'employee_rate', 'employer_rate', 'government_rate'];
	async function saveEmployee(ev: SubmitEvent) {
		ev.preventDefault();
		busy = 'emp';
		empErrors = {};
		try {
			const { id, ...body } = emp as EmployeeInput & { id?: string; fixed_monthly?: string; iloe?: unknown };
			body.pay_from = firstDay || null;
			delete (body as { fixed_monthly?: string }).fixed_monthly;
			delete body.iloe;
			body.air_ticket = ticket.amount.trim() ? { amount: ticket.amount.trim(), every_months: Number(ticket.every) || 12 } : null;
			body.hours_per_week = body.hours_per_week || null;
			empErrors = badAmounts({ ...body, custom_fields: null }, PAY_AMOUNTS);
			if (Object.keys(empErrors).length) return void toastError(new ApiError(422, 'validation_failed', '', empErrors));
			const saved = id ? await put<Employee>(`${base}/employees/${id}`, body) : await post<Employee>(`${base}/employees`, body);
			const list = employees ?? [];
			const i = list.findIndex((x) => x.id === saved.id);
			employees = (i >= 0 ? list.with(i, saved) : [...list, saved]).sort((a, b) => a.name.localeCompare(b.name));
			empOpen = false;
			toast(t('prl.employee_saved'));
		} catch (e) {
			empErrors = fieldErrors(e);
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function deleteEmployee() {
		if (!emp.id || !(await ask({ title: t('prl.delete_employee_title'), body: t('prl.delete_employee_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${base}/employees/${emp.id}`);
			employees = (employees ?? []).filter((x) => x.id !== emp.id);
			empOpen = false;
			toast(t('prl.employee_deleted'));
		} catch (e) {
			toastError(e);
		}
	}

	const left = (e: Employee) => !!e.end_date && e.end_date < today();

	// --- Gratuity and settings --------------------------------------------------------------------
	// People's offboarding links here with the last working day (final settlement).
	let asOf = $state(page.url.searchParams.get('as_of') || today());
	const lastGratuity = latest();
	function loadGratuity() {
		load<Gratuity>(`/payroll/gratuity?as_of=${asOf}`, (v) => (gratuity = v), lastGratuity);
	}

	// The WPS calendar: when each month's wages were due and paid (Ministerial Resolution 340/2026).
	let wpsYear = $state(today().slice(0, 4));
	let wps = $state<WpsCompliance | null>(null);
	const showMinistry = $derived(!!wps?.ministry_checked_at || !!bank?.features.includes('wps_status'));
	const lastWps = latest();
	function loadWps() {
		wps = null;
		load<WpsCompliance>(`/payroll/wps-compliance?year=${wpsYear}`, (v) => (wps = v), lastWps);
	}

	let setErrors = $state<Record<string, string>>({});
	async function saveSettings(e: SubmitEvent) {
		e.preventDefault();
		if (!settings) return;
		busy = 'settings';
		setErrors = {};
		try {
			settings = await put<PayrollSettings>(`${base}/payroll/settings`, settings);
			toast(t('prl.settings_saved'));
		} catch (err) {
			setErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const statusTone = { draft: '', approved: 'info', paid: 'ok' } as const;
	// Amounts in the run grid: plain numbers, the column headers say AED.
	const amt = (v: string | number) => new Intl.NumberFormat(intlLocale(), { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(Number(v));
</script>

{#snippet refused(id: string, field: string)}
	{#if lineErrors[field]}<br /><span class="small err" id="{id}-err">{tc('v', lineErrors[field])}</span>{/if}
{/snippet}

<svelte:head><title>{t('prl.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('prl.title')}</h1>
			<p class="muted small">{t('prl.intro')}</p>
			{#if ministryLatest}
				<p class="small">
					<button type="button" class="badge {ministryLatest.status === 'paid' ? 'ok' : 'warn'} chip" onclick={() => (tab = 'wps')}
						>{t('pbk.header', { month: `${monthLabel(ministryLatest.month)} ${ministryLatest.month.slice(0, 4)}`, status: tc('pbk.mst', ministryLatest.status) })}</button
					>
				</p>
			{/if}
		</div>
	</div>

	{#if !isAdmin()}
		<div class="alert" role="status">{t('prl.admins_only')}</div>
	{:else}
		<div class="tabs" role="tablist">
			{#each tabs as x (x.id)}
				<button role="tab" aria-selected={tab === x.id} onclick={() => (tab = x.id)}>{x.label}</button>
			{/each}
		</div>
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

		{#if tab === 'runs'}
			<div class="stack">
				<form class="card row new-run wrap" onsubmit={createRun}>
					<div class="grow"><Field id="prl-month" label={t('prl.month')} type="month" bind:value={newMonth} /></div>
					<button class="btn primary" type="submit" disabled={!!busy || !newMonth}><Icon name="plus" size={18} />{t('prl.new_run')}</button>
					<button class="btn" type="button" onclick={() => (importOpen = true)}><Icon name="upload" size={18} />{t('pim.open')}</button>
					<button class="btn" type="button" onclick={() => (settleOpen = true)}><Icon name="wallet" size={18} />{t('stl.new')}</button>
				</form>
				{#if attention.length}
					<section class="alert warn stack tight" aria-labelledby="prl-attention">
						<strong id="prl-attention">{t('hx.attention_title')}</strong>
						<span>{t('hx.attention_body')}</span>
						<span class="row wrap">{#each attention as e (e.id)}<button type="button" class="btn sm" onclick={() => editEmployee(e)}>{e.name}</button>{/each}</span>
					</section>
				{/if}
				<section class="card flush" aria-live="polite">
					{#if !runs}
						<div class="stack pad">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 48px"></div>{/each}</div>
					{:else if !runs.length}
						<div class="empty"><h3>{t('prl.runs_empty')}</h3><p>{t('prl.runs_empty_sub')}</p></div>
					{:else}
						<ul class="list">
							{#each runs as r (r.id)}
								<li>
									<button type="button" class="list-item item" onclick={() => openRun(r.id)}>
										<span class="grow stack tight">
											<span class="strong">{#if r.kind === 'settlement'}{t('stl.title')} · {r.name}{:else}{monthLabel(r.month)} {r.month.slice(0, 4)}{/if}</span>
											<span class="small muted">{#if r.kind === 'settlement'}{t('stl.due', { date: date(r.due_on) })}{:else}{t('prl.employees_count', { n: r.employees })}{/if}{#if r.source === 'imported'}{' · '}{t('pim.source')}{/if}{#if r.paid_on}{' · '}{t('prl.paid_on', { date: date(r.paid_on) })}{/if}</span>
										</span>
										<span class="stack tight end">
											<span class="strong num">{money(r.net)}</span>
											<span class="row tight">
												{#if r.late_days > 0}<span class="badge danger">{t('wps.late', { n: r.late_days })}</span>{:else if r.status !== 'paid' && r.due_on < today()}<span class="badge danger">{t('wps.overdue')}</span>{/if}
												<span class="badge {statusTone[r.status]}">{tc('prlst', r.status)}</span>
											</span>
										</span>
										<Icon name="chevron" size={18} />
									</button>
								</li>
							{/each}
						</ul>
					{/if}
				</section>
			</div>
		{:else if tab === 'employees'}
			<div class="stack">
				<div class="row between wrap"><p class="small muted grow">{t('hx.hr_in_people')}</p><button class="btn primary" onclick={() => editEmployee(null)}><Icon name="plus" size={18} />{t('prl.new_employee')}</button></div>
				<section class="card flush" aria-live="polite">
					{#if !employees}
						<div class="stack pad">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 48px"></div>{/each}</div>
					{:else if !employees.length}
						<div class="empty"><h3>{t('prl.employees_empty')}</h3><p>{t('prl.employees_empty_sub')}</p></div>
					{:else}
						<ul class="list">
							{#each employees as e (e.id)}
								<li>
									<button type="button" class="list-item item" onclick={() => editEmployee(e)}>
										<span class="avatar" aria-hidden="true">{e.name.slice(0, 1).toUpperCase()}</span>
										<span class="grow stack tight">
											<span class="strong">{e.name}</span>
											<span class="small muted">{e.designation ?? ''}{#if e.designation}{' · '}{/if}{t('prl.f_joining')}: {date(e.joining_date)}</span>
										</span>
										<span class="stack tight end">
											<span class="num">{money(e.fixed_monthly)}</span>
											{#if e.coming_pay}<span class="small muted">{t('prl.pay_from_day', { amount: money(e.coming_pay.fixed_monthly), date: date(e.coming_pay.from) })}</span>{/if}
											{#if e.off_payroll}<span class="badge">{t('hx.pay_off')}</span>{:else if !e.payroll_ready && !left(e)}<span class="badge warn">{t('hr.pay_missing')}</span>{:else}<span class="badge {left(e) ? '' : 'ok'}">{left(e) ? t('prl.left') : t('prl.active')}</span>{/if}
										</span>
										<Icon name="chevron" size={18} />
									</button>
								</li>
							{/each}
						</ul>
					{/if}
				</section>
			</div>
		{:else if tab === 'loans'}
			{#if employees}<PayrollLoans {cid} {employees} />{:else}<div class="skeleton" style="height: 120px"></div>{/if}
		{:else if tab === 'wps'}
			<div class="stack">
				<p class="small muted">{t('wps.intro')}</p>
				{#if bank}<PayrollMinistry
						{cid}
						{bank}
						onchange={(b) => {
							bank = b;
							loadWps();
						}}
					/>{/if}
				<form
					class="card row new-run"
					onsubmit={(e) => {
						e.preventDefault();
						loadWps();
					}}
				>
					<div class="grow"><Field id="wps-year" label={t('wps.year')} type="number" min="2020" max="2100" bind:value={wpsYear} /></div>
					<button class="btn" type="submit"><Icon name="refresh" size={18} />{t('prl.calculate')}</button>
				</form>
				<section class="card flush">
					{#if !wps}
						<div class="stack pad"><div class="skeleton" style="height: 120px"></div></div>
					{:else if !wps.months.length}
						<p class="empty">{t('wps.empty')}</p>
					{:else}
						<div class="table-wrap">
							<table class="table">
								<thead>
									<tr><th>{t('prl.month')}</th><th>{t('wps.due_on')}</th><th>{t('wps.paid_on')}</th><th>{t('wps.status')}</th>{#if showMinistry}<th>{t('pbk.ministry')}</th>{/if}<th class="num">{t('wps.under_85')}</th></tr>
								</thead>
								<tbody>
									{#each wps.months as m (m.month)}
										<tr>
											<td>
												{#if m.run_id}<button type="button" class="link" onclick={() => openRun(m.run_id!)}>{monthLabel(m.month)}</button>{:else}{monthLabel(m.month)}{/if}
												<br /><span class="small muted">{t('prl.employees_count', { n: m.employees })}</span>
											</td>
											<td>{date(m.due_on)}</td>
											<td>{m.paid_on ? date(m.paid_on) : '—'}</td>
											<td>
												{#if m.late_days}<span class="badge danger">{t('wps.late', { n: m.late_days })}</span>
												{:else if m.overdue_days > 0 && m.employees}<span class="badge danger">{t('wps.overdue_days', { n: m.overdue_days })}</span>
												{:else if m.paid_on && !m.missing && !Number(m.outstanding ?? 0)}<span class="badge ok">{t('wps.on_time')}</span>
												{:else if m.status}<span class="badge">{tc('prlst', m.status)}</span>
												{:else}<span class="muted">—</span>{/if}
												{#if m.missing}<br /><span class="small err">{t('wps.missing', { n: m.missing, amount: money(m.missing_amount) })}</span>{:else if m.paid_on && Number(m.outstanding ?? 0)}<br /><span class="small err">{t('wps.returned', { amount: money(m.outstanding!) })}</span>{/if}
											</td>
											{#if showMinistry}<td>{#if m.ministry}<span class="badge {m.ministry.status === 'paid' ? 'ok' : 'warn'}">{tc('pbk.mst', m.ministry.status)}</span>{#if m.ministry.date}<br /><span class="small muted">{date(m.ministry.date)}</span>{/if}{:else}<span class="muted">—</span>{/if}</td>{/if}
											<td class="num">{#if m.under_85.length}<span class="badge warn">{m.under_85.length}</span>{:else}0{/if}{#if m.wps_ratio && Number(m.wps_ratio) < 85}<br /><span class="small err">{t('wps.ratio', { pct: m.wps_ratio })}</span>{/if}</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{/if}
				</section>
				<p class="small muted">{t('wps.under_85_hint')}</p>
				{#if wps?.settlements.length}
					<section class="card flush" aria-labelledby="wps-stl">
						<span id="wps-stl" class="section-title pad">{t('wps.settlements')}</span>
						<ul class="list">
							{#each wps.settlements as x (x.run_id)}
								<li>
									<button type="button" class="list-item item" onclick={() => openRun(x.run_id)}>
										<span class="grow stack tight"><span class="strong">{x.name}</span><span class="small muted">{t('stl.due', { date: date(x.due_on) })}{#if x.paid_on}{' · '}{t('prl.paid_on', { date: date(x.paid_on) })}{/if}</span>{#if x.paid_on && Number(x.outstanding)}<span class="small err">{t('wps.returned', { amount: money(x.outstanding) })}</span>{/if}</span>
										{#if x.overdue_days}<span class="badge danger">{t('wps.overdue_days', { n: x.overdue_days })}</span>{:else if x.late_days}<span class="badge danger">{t('wps.late', { n: x.late_days })}</span>{:else}<span class="badge {statusTone[x.status]}">{tc('prlst', x.status)}</span>{/if}
									</button>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
			</div>
		{:else if tab === 'gratuity'}
			<div class="stack">
				<p class="small muted">{t('prl.gratuity_intro')}</p>
				<p class="small muted">{t('hx.provisions_intro')}</p>
				<form
					class="card row new-run"
					onsubmit={(e) => {
						e.preventDefault();
						loadGratuity();
					}}
				>
					<div class="grow"><Field id="prl-asof" label={t('prl.as_of')} type="date" bind:value={asOf} /></div>
					<button class="btn" type="submit"><Icon name="refresh" size={18} />{t('prl.calculate')}</button>
				</form>
				<section class="card flush">
					{#if !gratuity}
						<div class="stack pad"><div class="skeleton" style="height: 120px"></div></div>
					{:else if !gratuity.employees.length}
						<p class="empty">{t('prl.gratuity_empty')}</p>
					{:else}
						<div class="table-wrap">
							<table class="table provisions">
								<thead>
									<tr><th>{t('prl.employee')}</th><th class="num">{t('prl.years')}</th><th class="num">{t('prl.f_basic')}</th><th class="num">{t('prl.entitlement')}</th><th class="num">{t('prl.provision')}</th><th class="num">{t('hx.leave_provision')}</th><th class="num">{t('hx.ticket_provision')}</th></tr>
								</thead>
								<tbody>
									{#each gratuity.employees as g (g.employee_id)}
										<tr>
											<td>
												<span class="strong">{g.name}</span><br /><span class="small muted">{date(g.joining_date)}{#if g.end_date}{' – '}{date(g.end_date)}{/if}</span>
												{#if g.scheme}<br /><span class="small muted">{t(g.scheme === 'dews' ? 'hx.scheme_dews' : 'hx.scheme_savings')}: {money(g.scheme_contributions)}</span>{/if}
												{#if g.hours_ratio || g.temporary}<br /><span class="small muted">{g.temporary ? t('hx.temporary') : t('hx.part_time', { pct: Math.round(Number(g.hours_ratio) * 100) })}</span>{/if}
											</td>
											<td class="num">{g.years}</td>
											<td class="num">{money(g.basic)}</td>
											<td class="num">{#if g.settlement_id}<span class="badge ok">{t('stl.settled')}</span>{:else if (g.national || g.pension) && !Number(g.entitlement)}<span class="badge">{t('prl.national')}</span>{:else}{money(g.entitlement)}{/if}</td>
											<td class="num">{money(g.provision)}</td>
											<td class="num">{money(g.leave_provision)}{#if g.leave_days}<br /><span class="small muted">{t('hx.days', { n: g.leave_days })}</span>{/if}</td>
											<td class="num">{money(g.ticket_provision)}</td>
										</tr>
									{/each}
								</tbody>
								<tfoot>
									<tr><th colspan="3">{t('prl.total')}</th><th class="num">{money(gratuity.total_entitlement)}</th><th class="num">{money(gratuity.total_provision)}</th><th class="num">{money(gratuity.total_leave_provision)}</th><th class="num">{money(gratuity.total_ticket_provision)}</th></tr>
								</tfoot>
							</table>
						</div>
					{/if}
				</section>
			</div>
		{:else}
			<div class="stack">
			<form class="card stack" onsubmit={saveSettings} novalidate>
				{#if !settings}
					<div class="skeleton" style="height: 160px"></div>
				{:else}
					<div class="grid c2">
						<Field id="prl-employer" label={t('prl.f_employer_id')} bind:value={settings.employer_id} inputmode="numeric" dir="ltr" hint={t('prl.f_employer_id_hint')} error={setErrors.employer_id} />
						<Field id="prl-eroute" label={t('prl.f_employer_routing')} bind:value={settings.routing_code} inputmode="numeric" dir="ltr" hint={t('prl.f_employer_routing_hint')} error={setErrors.routing_code} />
						<Field id="prl-ref" label={t('prl.f_reference')} bind:value={settings.reference} optional dir="ltr" error={setErrors.reference} />
						<Field id="prl-acct" label={t('prl.f_payment_account')} bind:value={settings.payment_account} optional inputmode="numeric" dir="ltr" hint={t('prl.f_payment_account_hint')} error={setErrors.payment_account} />
					</div>
					<p class="small muted">{t('prl.sif_hint')}</p>
					<div class="stack tight">
						<label class="check"><input type="checkbox" bind:checked={settings.evp} />{t('prl.evp')}</label>
						<p class="small muted">{t('prl.evp_hint')}</p>
					</div>
					<div class="grid c2">
						<Field id="prl-fulltime" label={t('hx.full_time')} bind:value={settings.full_time_hours} optional inputmode="decimal" dir="ltr" hint={t('hx.full_time_hint')} error={setErrors.full_time_hours} />
						<Picker
							id="prl-leavebasis"
							label={t('hx.leave_basis')}
							value={settings.leave_salary_basis ?? 'basic'}
							options={[
								{ value: 'basic', label: t('prl.minimum_basic') },
								{ value: 'gross', label: t('prl.minimum_gross') }
							]}
							onchange={(v) => settings && (settings.leave_salary_basis = v as 'basic' | 'gross')}
							hint={t('hx.leave_basis_hint')}
						/>
					</div>
					<Picker
						id="prl-minwage"
						label={t('prl.minimum_basis')}
						value={settings.minimum_wage_basis ?? 'basic'}
						options={[
							{ value: 'basic', label: t('prl.minimum_basic') },
							{ value: 'gross', label: t('prl.minimum_gross') }
						]}
						onchange={(v) => settings && (settings.minimum_wage_basis = v as 'basic' | 'gross')}
						hint={t('prl.minimum_hint')}
					/>
					<div class="row end"><button class="btn primary" type="submit" disabled={!!busy}>{t('common.save')}</button></div>
				{/if}
			</form>
			{#if bank}<PayrollBankSetup {cid} {bank} onchange={(b) => (bank = b)} />{/if}
			</div>
		{/if}
	{/if}
</div>

<PayrollSettlement
	{cid}
	employees={employees ?? []}
	bind:open={settleOpen}
	preset={settlePreset}
	oncreated={(r) => {
		showRun(r);
		runs = null;
		load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
	}}
/>

<PayrollImport
	{cid}
	bind:open={importOpen}
	onimported={(r) => {
		showRun(r);
		runs = null;
		employees = null; // the import may have added people
		load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
	}}
/>

<Modal bind:open={runOpen} dirty={run?.status === 'draft' ? dirty || !!overrideReason : undefined} title={run ? (run.kind === 'settlement' ? `${t('stl.title')} · ${run.lines[0]?.name ?? ''}` : `${t('prl.title')} · ${monthLabel(run.month)} ${run.month.slice(0, 4)}`) : ''} wide>
	{#if run}
		<div class="stack">
			<div class="row between wrap">
				<span class="row tight">
					<span class="badge {statusTone[run.status]}">{tc('prlst', run.status)}</span>
					{#if run.late_days > 0}<span class="badge danger">{t('wps.late', { n: run.late_days })}</span>{:else if run.status !== 'paid'}<span class="badge {run.due_on < today() ? 'danger' : ''}">{t('wps.due', { date: date(run.due_on) })}</span>{/if}
				</span>
				{#if run.approved_by}<span class="small muted">{t('prl.approved_by', { name: run.approved_by, date: dateTime(run.approved_at) })}</span>{/if}
			</div>
			{#if run.settlement}
				{@const s = run.settlement}
				<section class="card soft stack tight" aria-labelledby="stl-head">
					<span id="stl-head" class="section-title">{t('stl.breakdown')}</span>
					<dl class="facts">
						<dt>{t('stl.reason')}</dt><dd>{t(`stl.r_${s.reason}`)} · {date(s.last_day)}</dd>
						<dt>{t('stl.gratuity', { years: s.years })}</dt><dd class="num">{money(s.gratuity)}</dd>
						<dt>
							{t('stl.leave_pay', { days: s.leave_days })}
							{#if s.leave_balance?.startsWith('-')}<br /><span class="small muted">{t('stl.leave_over', { n: num(s.leave_balance.slice(1)) })}</span>{/if}
						</dt>
						<dd class="num">{money(s.leave_pay)}</dd>
						{#if Number(s.notice_pay)}<dt>{t('stl.notice_pay', { days: s.notice_days })}</dt><dd class="num">{money(s.notice_pay)}</dd>{/if}
						{#if Number(s.ticket)}<dt>{t('stl.ticket')}</dt><dd class="num">{money(s.ticket)}</dd>{/if}
						{#if Number(s.salary)}<dt>{t('stl.salary', { days: s.salary_days })}</dt><dd class="num">{money(s.salary)}</dd>{/if}
						{#if Number(s.overtime ?? 0)}<dt>{t('stl.overtime', { months: (run.lines[0]?.attendance?.months ?? []).map((m) => `${monthLabel(m)} ${m.slice(0, 4)}`).join(', ') })}</dt><dd class="num">{money(s.overtime!)}</dd>{/if}
						{#each run.lines[0]?.arrears ?? [] as a (a.month)}<dt>{t('stl.arrears', { month: `${monthLabel(a.month)} ${a.month.slice(0, 4)}` })}</dt><dd class="num">{money(a.amount)}</dd>{/each}
						{#if run.lines[0] && (pensionShare(run.lines[0]) !== null || run.lines[0].pension_carried)}<dt>{t('pen.column')}</dt><dd class="num">{lessOrMore(fixedDeductions(run.lines[0]))}</dd>{/if}
						{#each run.lines[0]?.deduction_items ?? [] as d, k (k)}<dt>{d.note || tc('dedk', d.kind)}</dt><dd class="num">−{money(d.amount)}</dd>{/each}
						<dt class="strong">{t('prl.net')}</dt><dd class="num strong">{money(run.totals.net)}</dd>
					</dl>
					{#if run.status === 'draft' && run.lines[0]?.attendance}<p class="small muted">{t('stl.timesheets_taken')}</p>{/if}
					{#if s.unrecovered}<div class="alert warn" role="note">{t('stl.unrecovered', { amount: money(s.unrecovered) })}</div>{/if}
					{#if s.without_consent?.length}
						<div class="alert warn stack tight" role="note">
							{#each s.without_consent as d (d.loan_id)}<span>{t('stl.without_consent', { kind: t(d.kind === 'advance' ? 'loan.k_advance' : 'loan.k_loan'), amount: money(d.amount) })}</span>{/each}
							{#if run.status === 'draft'}<span class="small">{t('stl.without_consent_hint')}</span>{/if}
						</div>
					{/if}
					{#if s.undated_overpayment}<div class="alert warn" role="note">{t('stl.undated_overpayment', { amount: money(s.undated_overpayment) })}</div>{/if}
					<p class="small muted">{t(s.reason === 'death' ? 'stl.due_line_death' : 'stl.due_line', { date: date(run.due_on) })}</p>
					<div class="row wrap">
						<button class="btn sm" onclick={() => downloadFile(`/payroll/runs/${run!.id}/statement`, `final-settlement-${s.last_day}.pdf`)}><Icon name="download" size={16} />{t('stl.statement')}</button>
						{#if run.status !== 'draft'}<button class="btn sm" disabled={!!busy} onclick={() => certificate(s.employee_id)}><Icon name="file" size={16} />{t('stl.certificate')}</button>{/if}
					</div>
				</section>
			{/if}
			<div class="table-wrap" inert={!!busy}>
				<table class="table run">
					<thead>
						<tr>
							<th>{t('prl.employee')}</th>
							<th class="num">{t('prl.days')}</th>
							<th class="num">{t('prl.leave_days')}</th>
							<th class="num">{t('prl.fixed')} (AED)</th>
							<th class="num">{t('prl.variable')}</th>
							<th class="num">{t('prl.deductions')}</th>
							{#if hasPension}<th class="num">{t('pen.column')}</th>{/if}
							<th class="num">{t('prl.net')} (AED)</th>
						</tr>
					</thead>
					<tbody>
						{#each run.lines as l, i (l.employee_id)}
							{@const ed = edits[l.employee_id]!}
							{@const editable = run.status === 'draft' && run.kind === 'regular'}
							{@const p = shown?.lines[i]}
							<tr class:flagged={run.under_85.includes(l.employee_id)}>
								<td>
									<span class="strong">{l.name}</span>{#each l.arrears ?? [] as a (a.month)}{' '}<span class="badge info">{t('prl.arrears', { month: `${monthLabel(a.month)} ${a.month.slice(0, 4)}`, amount: money(a.amount) })}</span>{/each}{#if run.under_85.includes(l.employee_id)}{' '}<span class="badge warn" title={t('wps.under_85_line')}>&lt;85%</span>{/if}
									<br /><span class="small muted mono">{l.person_id}</span>
									{#if l.pay_parts?.length}<br /><span class="small muted pays">{t('prl.pay_changed', { pays: payList(l.pay_parts), amount: money((p ?? l).fixed_paid) })}</span>{/if}
								</td>
								<td class="num">{l.days}</td>
								{#if editable}
									<td class="num"><input id="lv-{i}" data-field="lines.{i}.leave_days" class="cell" type="number" min="0" max={l.days} inputmode="numeric" aria-label="{t('prl.leave_days')} · {l.name}" bind:value={ed.leave_days} aria-invalid={!!lineErrors[`lines.${i}.leave_days`]} aria-describedby="lv-{i}-err" />{@render refused(`lv-${i}`, `lines.${i}.leave_days`)}</td>
									<td class="num">{amt(l.fixed)}</td>
									<td class="num"><input id="vp-{i}" data-field="lines.{i}.variable" class="cell amount" inputmode="decimal" dir="ltr" aria-label="{t('prl.variable')} · {l.name}" bind:value={ed.variable} aria-invalid={!!lineErrors[`lines.${i}.variable`]} aria-describedby="vp-{i}-err" />{@render refused(`vp-${i}`, `lines.${i}.variable`)}{#if p && extrasOf(p)}<br /><span class="small muted" dir="ltr" title={t('hx.incl_extras_draft')}>+{amt(extrasOf(p))}</span>{/if}</td>
									<td class="num">
										<button type="button" class="btn sm ghost ded-toggle" aria-expanded={openItems === l.employee_id} aria-label="{t('prl.deductions')} · {l.name}" class:invalid={Object.keys(lineErrors).some((k) => k.startsWith(`lines.${i}.deduction`))} onclick={() => (openItems = openItems === l.employee_id ? null : l.employee_id)}>{p ? amt(p.deductions) : '…'}{#if ed.items.length}<span class="small muted"> ({ed.items.length})</span>{/if}</button>
									</td>
									{#if hasPension}<td class="num">{p ? (pensionShare(p) === null ? '—' : amt(pensionShare(p)!)) : '…'}</td>{/if}
									<td class="num strong">{p ? amt(p.net) : '…'}</td>
								{:else}
									<td class="num">{l.leave_days}</td>
									<td class="num">{amt(l.fixed_paid)}</td>
									<td class="num">{amt(l.variable)}{#if extrasOf(l)}<br /><span class="small muted" dir="ltr" title={t('hx.incl_extras')}>+{amt(extrasOf(l))}</span>{/if}</td>
									<td class="num">{amt(l.deductions)}</td>
									{#if hasPension}<td class="num">{pensionShare(l) === null ? '—' : amt(pensionShare(l)!)}</td>{/if}
									<td class="num strong">{amt(l.net)}</td>
								{/if}
							</tr>
							{#if editable && openItems === l.employee_id}
								<tr class="ded-row">
									<td colspan={hasPension ? 8 : 7}>
										<div class="stack tight">
											<DeductionRows bind:items={ed.items} kinds={DEDUCTION_KINDS} loans={loanLabels} idp="ded-{i}" errors={lineErrors} prefix="lines.{i}.deduction_items." />
											<div class="grid c2 extras">
												<Field id="enc-{i}" label={t('hx.encash_days')} bind:value={ed.encash} optional inputmode="decimal" dir="ltr" hint={t('hx.encash_hint')} error={lineErrors[`lines.${i}.leave_encashment_days`]} />
												<Field id="tkt-{i}" field={`lines.${i}.air_ticket`} label={t('hx.ticket_paid')} bind:value={ed.ticket} optional inputmode="decimal" dir="ltr" hint={t('hx.ticket_paid_hint')} error={lineErrors[`lines.${i}.air_ticket`]} />
											</div>
											{#if p?.pension}<p class="small muted">{t('pen.line', { scheme: p.pension.scheme, employee: amt(p.pension.employee), employer: amt(p.pension.employer), government: amt(p.pension.government) })}</p>{/if}
											{#if p?.pension_carried}<p class="small muted">{p.pension_carried.startsWith('-') ? t('pen.given_back', { amount: amt(p.pension_carried.slice(1)) }) : t('pen.carried', { amount: amt(p.pension_carried) })}</p>{/if}
											{#if lineErrors[`lines.${i}.deductions`]}<p class="err small" role="alert">{tc('v', lineErrors[`lines.${i}.deductions`])}</p>{/if}
										</div>
									</td>
								</tr>
							{/if}
						{/each}
					</tbody>
					<tfoot>
						<tr>
							<th colspan="6">{t('prl.total')}</th>
							{#if hasPension}<th class="num">{shown ? amt(shown.totals.pension_employee ?? '0') : '…'}</th>{/if}
							<th class="num">{shown ? amt(shown.totals.net) : '…'}</th>
						</tr>
					</tfoot>
				</table>
			</div>
			{#if run.kind === 'regular'}
				<div class="row between wrap mobile-net"><span>{t('prl.net')}</span><strong class="num">{shown ? money(shown.totals.net) : '…'}</strong></div>
			{/if}
			{#if run.status === 'draft' && run.kind === 'regular' && (run.attendance?.length || run.lines.some((l) => l.attendance))}
				<section class="stack tight" aria-labelledby="prl-att">
					<div class="row between">
						<span id="prl-att" class="section-title">{t('att.prl.title')}</span>
						{#if pending.length > 1}<button class="btn sm" disabled={!!busy || dirty} onclick={() => applyAttendance(pending.map((a) => a.employee_id))}>{t('att.prl.apply_all')}</button>{/if}
					</div>
					<ul class="list">
						{#each run.lines.filter((l) => l.attendance || run?.attendance?.some((a) => a.employee_id === l.employee_id)) as l (l.employee_id)}
							{@const s = run.attendance?.find((a) => a.employee_id === l.employee_id)?.suggested ?? l.attendance!}
							<li class="row between">
								<span class="stack tight">
									<span class="strong">{[l.name, s.months.map((m) => `${monthLabel(m)} ${m.slice(0, 4)}`).join(', ')].filter(Boolean).join(' · ')}</span>
									<span class="small muted">{t('att.prl.line', { hours: hm(s.overtime_minutes), overtime: amt(s.overtime), days: s.unpaid_days, half: s.half_pay_days, deduction: amt(s.deductions) })}</span>
									{#if s.overpaid}<span class="small muted">{t('att.prl.overpaid', { amount: amt(s.overpaid), days: s.overpaid_days ?? 0 })}</span>{/if}
									{#if s.unrecovered}<span class="small">{t('att.prl.unrecovered', { amount: amt(s.unrecovered) })}</span>{/if}
									{#if s.recounted?.length}<span class="small muted">{t('att.prl.recounted', { days: s.recounted.length })}{#if s.owed}{' '}{t('att.prl.owed', { amount: amt(s.owed) })}{/if}</span>{/if}
								</span>
								<span class="row">
									{#if l.attendance}<span class="badge ok">{t('att.prl.in_run')}</span>{/if}
									{#if pending.some((a) => a.employee_id === l.employee_id)}<button class="btn sm primary" disabled={!!busy || dirty} onclick={() => applyAttendance([l.employee_id])}>{l.attendance ? t('att.prl.update') : t('att.prl.apply')}</button>{/if}
									{#if l.attendance}<button class="btn sm ghost" disabled={!!busy || dirty} onclick={() => applyAttendance([l.employee_id], true)}>{t('att.prl.remove')}</button>{/if}
								</span>
							</li>
						{/each}
					</ul>
					<p class="small muted">{t('att.prl.hint')}</p>
				</section>
			{/if}
			{#if run.reimbursements?.length}
				<section class="stack tight">
					<span class="section-title">{t('ecl.prl.title')}</span>
					<ul class="list">
						{#each run.reimbursements as c (c.claim_id)}
							<li class="row between">
								<a href="/c/{cid}/claims?open={c.claim_id}"><span class="mono">{c.number}</span> · {run.lines.find((l) => l.employee_id === c.employee_id)?.name ?? c.claimant_name}</a>
								<span class="row"><span class="badge" class:ok={c.status === 'reimbursed'}>{t(`ecls.${c.status}`)}</span><span class="num">{amt(c.amount)}</span></span>
							</li>
						{/each}
						<li class="row between strong"><span>{t('ecl.prl.total')}</span><span class="num">{amt(run.totals.reimbursements ?? '0')}</span></li>
					</ul>
					<p class="small muted">{t('ecl.prl.hint')}</p>
				</section>
			{/if}
			{#if run.under_85.length}
				<div class="alert warn" role="status">
					<p>{t('wps.below_85', { names: run.under_85.map(nameOf).join(', ') })}</p>
					{#if run.wps_ratio && Number(run.wps_ratio) < 85}<p>{t('wps.run_below_85', { pct: run.wps_ratio })}</p>{/if}
				</div>
			{/if}
			{#if run.left_unpaid?.length}
				<div class="alert danger" role="status">{t('prl.left_unpaid', { names: run.left_unpaid.map((x) => `${x.name} (${money(x.amount)})`).join(', ') })}</div>
			{/if}
			{#if owed.length}
				<div class="alert warn stack tight" role="status">
					{#each owed as x (x.employee_id + x.month)}
						<span class="row between wrap"><span>{t('prl.arrears_due', { name: x.name, amount: money(x.amount), month: `${monthLabel(x.month)} ${x.month.slice(0, 4)}` })}</span><button type="button" class="btn sm" disabled={!!busy} onclick={() => addArrears(x)}>{t('prl.arrears_add')}</button></span>
					{/each}
				</div>
			{/if}
			{#if run.left_out?.length}
				<div class="alert warn" role="status">{t('prl.left_out', { names: run.left_out.map((x) => t('prl.left_out_name', { name: x.name, date: date(x.last_day) })).join(', ') })}</div>
			{/if}
			{#if outdated.length}
				<div class="alert warn stack tight" role="status">
					{#if staffChanged.length}<span>{t(refusing ? 'prl.outdated' : 'prl.outdated_pay')}</span>{/if}
					{#each staffChanged as x (x.employee_id)}<span class="small">{t(`prl.out_${x.why}`, { name: x.name })}</span>{/each}
					{#if loansChanged.length}<span>{t('prl.outdated_loan')}</span>{/if}
					{#each loansChanged as x, i (i)}<span class="small">{t(`prl.out_${x.why}`, { name: x.name, amount: money(x.amount!) })}</span>{/each}
					<div class="row"><button class="btn sm" onclick={redraft} disabled={!!busy || dirty}><Icon name="refresh" size={16} />{t('prl.redraft')}</button></div>
				</div>
			{/if}
			{#if run.taken_over}<div class="alert" role="status">{t('prl.taken_over', { amounts: provisions(run.taken_over) })}</div>{/if}
			{#if run.left_over}<div class="alert warn" role="status">{t('prl.left_over', { amounts: provisions(run.left_over) })}</div>{/if}
			{#if run.details_changed?.length}
				<div class="alert warn row between wrap" role="status">
					<span class="grow">{t('prl.details_changed', { names: run.details_changed.map(nameOf).join(', ') })}</span>
					<button class="btn sm" onclick={renewDetails} disabled={!!busy}><Icon name="refresh" size={16} />{t('prl.renew')}</button>
				</div>
			{/if}
			{#if dirty}<p class="alert warn small" role="status" dir="auto">{t('prl.unsaved')}</p>{/if}
			{#if problems.length && !dirty && !belowMinimum.length}
				<div class="alert warn stack tight" role="status">
					<strong>{t('prl.problems')}</strong>
					{#each problems as p (p.field)}<span>{p.name}: {tc('v', p.code)}</span>{/each}
				</div>
			{/if}
			{#if approvalError}<div class="alert danger" role="alert">{approvalError}</div>{/if}
			{#if belowMinimum.length}
				<div class="alert danger stack tight" role="alert">
					<p>{t('prl.below_minimum', { names: belowMinimum.join(', ') })}</p>
					<Field id="prl-override" label={t('prl.override_reason')} bind:value={overrideReason} hint={t('prl.override_hint')} />
					<div class="row end"><button class="btn danger" onclick={() => act('approve', true)} disabled={!!busy || dirty || overrideReason.trim().length < 3}>{t('prl.approve_anyway')}</button></div>
				</div>
			{/if}
			{#if run.minimum_wage_override}
				<p class="small muted">{t('prl.overridden', { name: run.minimum_wage_override.by, reason: run.minimum_wage_override.reason })}</p>
			{/if}
			{#if ibanWarned.length}<div class="alert warn small" role="status">{t('ibc.wps_warn', { names: ibanWarned.join(', ') })}</div>{/if}
			{#if run.status === 'draft'}
				<div class="row between">
					<button class="btn ghost danger" onclick={() => act('delete')} disabled={!!busy}><Icon name="trash" size={18} />{t('prl.delete_run')}</button>
					<span class="row">
						{#if run.kind === 'regular'}<button class="btn" onclick={saveRun} disabled={!!busy}>{t('prl.save')}</button>{/if}
						<button class="btn primary" onclick={() => act('approve')} disabled={!!busy || dirty}><Icon name="check" size={18} />{t('prl.approve')}</button>
					</span>
				</div>
			{:else}
				<div class="stack tight">
					<div class="row wrap">
						{#if !run.bank_file || run.bank_file.status === 'rejected'}<button class="btn primary" onclick={downloadSif}><Icon name="download" size={18} />{t('prl.download_sif')}</button>{/if}
						{#if hasPension}<button class="btn" onclick={() => downloadFile(`/payroll/runs/${run!.id}/pension`, `pension-contributions-${run!.month}.csv`)}><Icon name="download" size={18} />{t('pen.csv')}</button>{/if}
						{#if hasScheme}<button class="btn" onclick={() => downloadFile(`/payroll/runs/${run!.id}/scheme-contributions`, `eos-scheme-contributions-${run!.month}.csv`)}><Icon name="download" size={18} />{t('hx.scheme_csv')}</button>{/if}
					</div>
					{#if !run.bank_file || run.bank_file.status === 'rejected'}<p class="small muted">{t('prl.sif_hint')}</p>{/if}
					{#if bank}<PayrollBankRun
							{cid}
							{run}
							{bank}
							onchange={(f) => run && (run.bank_file = f)}
							onrefresh={() => {
								load<PayrollBank>('/payroll/bank', (v) => (bank = v));
								if (run) openRun(run.id);
							}}
						/>{/if}
					{#if hasPension}<p class="small muted">{t('pen.csv_hint', { employee: amt(run.totals.pension_employee ?? '0'), employer: amt(run.totals.pension_employer ?? '0'), government: amt(run.totals.pension_government ?? '0') })}</p>{/if}
				</div>
				<section class="stack tight" aria-labelledby="prl-slips">
					<div class="row between wrap">
						<span id="prl-slips" class="section-title">{t('hx.payslips')}</span>
						<button class="btn sm" onclick={sendPayslips} disabled={!!busy}><Icon name="send" size={16} />{t('hx.send')}</button>
					</div>
					<ul class="list slips">
						{#each run.lines as l (l.employee_id)}
							<li class="row between">
								<span class="stack tight"><span>{l.name}</span><span class="small muted">{t('prl.net')}: {money(l.net)}</span></span>
								<button class="btn sm ghost" onclick={() => downloadFile(`/payroll/runs/${run!.id}/payslips/${l.employee_id}`, `payslip-${run!.month}-${l.person_id}.pdf`)} aria-label="{t('hx.payslip')} · {l.name}"><Icon name="download" size={16} />{t('hx.payslip')}</button>
							</li>
						{/each}
					</ul>
					{#if skipped.length}<div class="alert warn" role="status">{t('hx.skipped', { names: skipped.map((x) => x.name).join(', ') })}</div>{/if}
					<p class="small muted">{t('hx.send_hint')}</p>
				</section>
				{#if run.status === 'approved'}
					<div class="row paid">
						<div class="grow"><Field id="prl-paid" label={t('pay.date')} type="date" bind:value={paidOn} /></div>
						<button class="btn" onclick={() => act('paid')} disabled={!!busy}>{t('prl.mark_paid')}</button>
					</div>
					{#if run.later_run}
						{@const later = run.later_run}
						<p class="small muted">{t('prl.reopen_later', { run: runName(later) })} <button type="button" class="link" onclick={() => openRun(later.id)}>{t('prl.open_run')}</button></p>
					{:else if !run.bank_file || run.bank_file.status === 'rejected'}
						<div class="row"><button class="btn ghost danger" onclick={reopen} disabled={!!busy}><Icon name="refresh" size={18} />{t('prl.reopen')}</button></div>
					{/if}
				{:else if run.paid_on}
					<p class="small">{t('prl.paid_on', { date: date(run.paid_on) })}</p>
					{#if run.bank_line}
						<p class="small muted">{t('prl.unpay_bank')}</p>
					{:else}
						<div class="row"><button class="btn ghost danger" onclick={unpay} disabled={!!busy}><Icon name="refresh" size={18} />{t('prl.unpay')}</button></div>
					{/if}
				{/if}
			{/if}
			{#if run.taken_back?.length}
				<section class="stack tight" aria-labelledby="prl-back">
					<span id="prl-back" class="section-title">{t('prl.taken_back_title')}</span>
					<ul class="list">
						{#each run.taken_back as b (b.at)}
							<li class="stack tight">
								<span>{t('prl.taken_back', { by: b.by, at: dateTime(b.at), reason: b.reason })}</span>
								<span class="small muted">{t('prl.approved_by', { name: b.approved_by ?? '', date: dateTime(b.approved_at ?? undefined) })} · {t('prl.net')}: {money(b.net)}{#if b.sif_at}{' · '}{t('prl.taken_back_file', { at: dateTime(b.sif_at) })}{/if}{#if b.slips_at}{' · '}{t('prl.taken_back_slips', { at: dateTime(b.slips_at) })}{/if}</span>
							</li>
						{/each}
					</ul>
				</section>
			{/if}
			{#key run.id}<LinkedFiles {cid} kind="payroll_run" id={run.id} />{/key}
			{#key run}<History {cid} kind="payroll_runs" id={run.id} />{/key}
		</div>
	{/if}
</Modal>

<Modal bind:open={empOpen} title={emp.id ? t('prl.edit_employee') : t('prl.new_employee')} wide>
	<form class="stack" onsubmit={saveEmployee} novalidate>
		<span class="section-title">{t('prl.section_identity')}</span>
		<div class="grid c2">
			<Field id="emp-name" label={t('prl.f_name')} bind:value={emp.name} error={empErrors.name} />
			<CountrySelect id="emp-nat" label={t('prl.f_nationality')} bind:value={emp.nationality} error={empErrors.nationality} />
			<Field id="emp-pid" field="person_id" label={t('prl.f_person_id')} bind:value={emp.person_id} inputmode="numeric" dir="ltr" hint={t('prl.f_person_id_hint')} error={empErrors.person_id} />
			<Field id="emp-eid" field="emirates_id" label={t('prl.f_emirates_id')} bind:value={emp.emirates_id} optional inputmode="numeric" dir="ltr" placeholder="784-XXXX-XXXXXXX-X" error={empErrors.emirates_id} />
		</div>
		<span class="section-title">{t('prl.section_employment')}</span>
		<div class="grid c2">
			<Field id="emp-title" field="designation" label={t('prl.f_designation')} bind:value={emp.designation} optional error={empErrors.designation} />
			<Field id="emp-dept" field="department" label={t('att.department')} bind:value={emp.department} optional error={empErrors.department} />
			<Field id="emp-join" label={t('prl.f_joining')} type="date" bind:value={emp.joining_date} error={empErrors.joining_date} />
			<Field id="emp-end" label={t('prl.f_end')} type="date" bind:value={emp.end_date} optional error={empErrors.end_date} />
			<DimsPicker {cid} id="emp-dims" bind:value={emp.dims} error={empErrors.dims} />
		</div>
		<span class="section-title">{t('prl.section_pay')}</span>
		<label class="check"><input type="checkbox" bind:checked={emp.off_payroll} /><span>{t('hx.off_payroll_check')}</span></label>
		{#if !emp.off_payroll || payRefused}
		<div class="grid c2">
			<Field id="emp-basic" field="basic" label={t('prl.f_basic')} bind:value={emp.basic} inputmode="decimal" dir="ltr" error={empErrors.basic} />
			<Field id="emp-housing" label={t('prl.f_housing')} bind:value={emp.housing} inputmode="decimal" dir="ltr" error={empErrors.housing} />
			<Field id="emp-transport" label={t('prl.f_transport')} bind:value={emp.transport} inputmode="decimal" dir="ltr" error={empErrors.transport} />
			<Field id="emp-other" label={t('prl.f_other')} bind:value={emp.other_allowances} inputmode="decimal" dir="ltr" error={empErrors.other_allowances} />
			{#if firstDay || payFrom !== undefined}
				<Field id="emp-payfrom" field="pay_from" label={t('prl.f_pay_from')} type="date" bind:value={() => firstDay, (v: string) => (payFrom = v)} hint={t('prl.f_pay_from_hint')} error={empErrors.pay_from} />
			{/if}
			{#if saved?.pay_before?.length}<p class="small muted">{t('prl.pay_so_far', { pays: payList([...saved.pay_before, { ...saved, from: saved.pay_from }]) })}</p>{/if}
			<Field id="emp-route" field="routing_code" label={t('prl.f_routing')} bind:value={emp.routing_code} inputmode="numeric" dir="ltr" hint={t('prl.f_routing_hint')} error={empErrors.routing_code} />
			<Field id="emp-iban" label={t('prl.f_iban')} bind:value={emp.iban} dir="ltr" error={empErrors.iban} />
		</div>
		<PensionFields bind:pension={emp.pension} nationality={emp.nationality} errors={empErrors} />
		<span class="section-title">{t('hx.section_terms')}</span>
		<div class="grid c2">
			<Field id="emp-hours" label={t('hx.hours')} bind:value={emp.hours_per_week} optional inputmode="decimal" dir="ltr" hint={t('hx.hours_hint')} error={empErrors.hours_per_week} />
			<Picker
				id="emp-scheme"
				label={t('hx.scheme')}
				value={emp.eos?.scheme ?? ''}
				options={[
					{ value: '', label: t('hx.scheme_none') },
					{ value: 'dews', label: t('hx.scheme_dews') },
					{ value: 'savings', label: t('hx.scheme_savings') }
				]}
				onchange={setScheme}
				hint={t('hx.scheme_hint')}
			/>
			{#if emp.eos}
				<Field id="emp-scheme-from" label={t('hx.scheme_from')} type="date" bind:value={emp.eos.from} error={empErrors['eos.from']} />
				{#if emp.eos.scheme === 'savings'}<Field id="emp-scheme-basic" field="eos.basic" label={t('hx.scheme_basic')} bind:value={emp.eos.basic} inputmode="decimal" dir="ltr" hint={t('hx.scheme_basic_hint')} error={empErrors['eos.basic']} />{/if}
			{/if}
			<Field id="emp-ticket" field="air_ticket.amount" label={t('hx.ticket')} bind:value={ticket.amount} optional inputmode="decimal" dir="ltr" hint={t('hx.ticket_hint')} error={empErrors['air_ticket.amount']} />
			{#if ticket.amount.trim()}<Field id="emp-ticket-every" label={t('hx.ticket_every')} type="number" min="1" max="60" bind:value={ticket.every} error={empErrors['air_ticket.every_months']} />{/if}
		</div>
		{#if emp.iloe}<p class="small muted">{t('hx.iloe_category', { category: emp.iloe.category, premium: money(emp.iloe.monthly_premium) })}</p>{/if}
		{/if}
		<Field id="emp-notes" label={t('prl.f_notes')} type="textarea" bind:value={emp.notes} optional error={empErrors.notes} />
		<CustomFields {cid} record="employee" bind:values={emp.custom_fields} errors={empErrors} fresh={!emp.id} idp="emp-cf" />
		<div class="row between">
			{#if emp.id}<button type="button" class="btn ghost danger" onclick={deleteEmployee}><Icon name="trash" size={18} />{t('common.delete')}</button>{:else}<span></span>{/if}
			<span class="row">
				<button type="button" class="btn" onclick={() => (empOpen = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={!!busy}>{t('common.save')}</button>
			</span>
		</div>
	</form>
	{#if emp.id}{#key emp.id}<div class="iban"><IbanCheck {cid} path="employees" id={emp.id} write /></div>{/key}{/if}
	{#if emp.id}<LinkedFiles {cid} kind="employee" id={emp.id} />{/if}
	{#if emp.id}<History {cid} kind="employees" id={emp.id} />{/if}
</Modal>

<style>
	.pad {
		padding: var(--s2);
	}
	.iban {
		margin-block: var(--s2);
	}
	.chip {
		border: 0;
		cursor: pointer;
		font: inherit;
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
	.end {
		align-items: flex-end;
	}
	.avatar {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		flex: none;
		border-radius: 14px;
		background: var(--surface-2);
		font-weight: 600;
	}
	.new-run,
	.paid {
		align-items: flex-end;
	}
	.cell {
		width: 72px;
		min-height: 38px;
		padding: 6px 10px;
		text-align: end;
	}
	.cell.amount {
		width: 112px;
	}
	@media (min-width: 800px) {
		.mobile-net {
			display: none;
		}
	}
	.run td {
		white-space: nowrap;
	}
	.run .pays {
		display: inline-block;
		max-width: 32ch;
		white-space: normal;
	}
	.run th {
		white-space: normal;
		vertical-align: bottom;
	}
	.run :is(th, td) {
		padding-inline: 8px;
	}
	tfoot th {
		color: var(--text);
		font-size: 0.95rem;
	}
	.ded-toggle {
		min-height: 38px;
		font-variant-numeric: tabular-nums;
	}
	.ded-toggle.invalid {
		outline: 2px solid var(--danger);
	}
	.ded-row td {
		background: var(--surface-2);
		white-space: normal;
	}
	.extras {
		margin-block-start: var(--s1);
	}
	/* The editor row sits on the input colour: its fields take the card's. */
	.ded-row :global(:is(input, select, textarea)) {
		background-color: var(--surface);
	}
	/* On a phone the table scrolls sideways: the names keep a readable width. */
	.provisions td:first-child {
		min-width: 13rem;
	}
	.slips li {
		align-items: center;
		padding-block: 4px;
	}
	/* On a phone the run table scrolls sideways: the editor stays in view. */
	.ded-row .stack {
		position: sticky;
		inset-inline-start: 0;
		max-width: min(100%, calc(100vw - 72px));
	}
	tr.flagged td:first-child {
		box-shadow: inset 3px 0 0 var(--warn, #d97706);
	}
	.facts {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 6px var(--s2);
		margin: 0;
	}
	.facts dd {
		margin: 0;
	}
	.wrap {
		flex-wrap: wrap;
	}
	.err {
		color: var(--danger);
	}
	.link {
		border: 0;
		background: none;
		padding: 0;
		color: var(--accent);
		font: inherit;
		cursor: pointer;
	}
</style>
