<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { intlLocale, t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, monthLabel, today } from '#lib/format.ts';
	import type { Employee, EmployeeInput, Gratuity, PayrollSettings, Run, RunSummary } from '#lib/payroll.ts';
	import Field from '#lib/components/Field.svelte';
	import CountrySelect from '#lib/components/CountrySelect.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import PayrollImport from '#lib/components/PayrollImport.svelte';
	import { hm } from '#lib/attendance.ts';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';

	type Tab = 'runs' | 'employees' | 'gratuity' | 'settings';
	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}`);
	let tab = $state<Tab>((page.url.searchParams.get('tab') as Tab) || 'runs');
	const tabs = $derived<{ id: Tab; label: string }[]>([
		{ id: 'runs', label: t('prl.tab_runs') },
		{ id: 'employees', label: t('prl.tab_employees') },
		{ id: 'gratuity', label: t('prl.tab_gratuity') },
		{ id: 'settings', label: t('prl.tab_settings') }
	]);

	let error = $state('');
	let runs = $state<RunSummary[] | null>(null);
	let employees = $state<Employee[] | null>(null);
	let gratuity = $state<Gratuity | null>(null);
	let settings = $state<PayrollSettings | null>(null);

	async function load<T>(path: string, set: (v: T) => void) {
		try {
			set(await get<T>(`${base}${path}`));
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const current = tab;
		cid;
		if (!isAdmin()) return;
		untrack(() => {
			if (current === 'runs' && !runs) load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
			if (current === 'employees' && !employees) load<Employee[]>('/employees', (v) => (employees = v));
			if (current === 'gratuity') loadGratuity();
			if (current === 'settings' && !settings) load<PayrollSettings>('/payroll/settings', (v) => (settings = v));
		});
	});

	// --- Pay runs ---------------------------------------------------------------------------------
	let newMonth = $state(today().slice(0, 7));
	let run = $state<Run | null>(null);
	let runOpen = $state(false);
	let busy = $state('');
	let edits = $state<Record<string, { variable: string; deductions: string; leave_days: number }>>({});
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
		edits = Object.fromEntries(r.lines.map((l) => [l.employee_id, { variable: l.variable, deductions: l.deductions, leave_days: l.leave_days }]));
		lineErrors = {};
		runOpen = true;
	}

	async function openRun(id: string) {
		try {
			showRun(await get<Run>(`${base}/payroll/runs/${id}`));
		} catch (e) {
			toastError(e);
		}
	}

	/** Live preview of the server's formula: fixed pay pro rata to the month's calendar days (imported runs: as paid). */
	function preview(l: Run['lines'][number]) {
		const ed = edits[l.employee_id] ?? { variable: '0', deductions: '0', leave_days: 0 };
		const [y, m] = l.start.split('-').map(Number);
		const monthDays = new Date(Date.UTC(y!, m!, 0)).getUTCDate();
		const fixed = l.paid_fixed != null ? Number(l.paid_fixed) : Math.round((Number(l.fixed) * Math.max(0, l.days - Number(ed.leave_days || 0))) / monthDays * 100) / 100;
		return fixed + Number(ed.variable || 0) - Number(ed.deductions || 0);
	}
	const previewTotal = $derived(run ? run.lines.reduce((s, l) => s + preview(l), 0) : 0);

	async function saveRun() {
		if (!run) return;
		busy = 'save';
		lineErrors = {};
		try {
			const lines = run.lines.map((l) => ({ employee_id: l.employee_id, ...edits[l.employee_id], leave_days: Number(edits[l.employee_id]?.leave_days || 0) }));
			showRun(await put<Run>(`${base}/payroll/runs/${run.id}`, { lines }));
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

	async function act(kind: 'approve' | 'paid' | 'delete') {
		if (!run) return;
		if (kind === 'approve' && !(await ask({ title: t('prl.approve_title'), body: t('prl.approve_body'), confirm: t('prl.approve') }))) return;
		if (kind === 'delete' && !(await ask({ title: t('prl.delete_run_title'), confirm: t('prl.delete_run'), danger: true }))) return;
		busy = kind;
		try {
			if (kind === 'delete') {
				await del(`${base}/payroll/runs/${run.id}`);
				runOpen = false;
				toast(t('prl.run_deleted'));
			} else {
				showRun(await post<Run>(`${base}/payroll/runs/${run.id}/${kind}`, kind === 'paid' ? { date: paidOn } : {}));
				toast(kind === 'approve' ? t('prl.approved') : t('prl.marked_paid'));
			}
			runs = null;
			load<RunSummary[]>('/payroll/runs', (v) => (runs = v));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	// Approved attendance timesheets: added to a line (or taken back out) on the admin's click, never silently.
	async function applyAttendance(ids: string[], remove = false) {
		if (!run) return;
		busy = 'attendance';
		try {
			showRun(await post<Run>(`${base}/payroll/runs/${run.id}/attendance`, { employee_ids: ids, remove }));
			toast(remove ? t('att.prl.removed') : t('att.prl.applied'));
		} catch (e) {
			lineErrors = fieldErrors(e);
			toastError(e);
		} finally {
			busy = '';
		}
	}
	const pending = $derived(
		(run?.attendance ?? []).filter((a) => {
			const line = run?.lines.find((l) => l.employee_id === a.employee_id);
			return JSON.stringify(line?.attendance?.timesheets ?? []) !== JSON.stringify(a.suggested.timesheets);
		})
	);

	async function downloadSif() {
		if (!run) return;
		try {
			const f = await get<{ name: string; content: string }>(`${base}/payroll/runs/${run.id}/sif`);
			const a = document.createElement('a');
			a.href = URL.createObjectURL(new Blob([f.content], { type: 'text/plain' }));
			a.download = f.name;
			a.click();
			setTimeout(() => URL.revokeObjectURL(a.href), 1000);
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
	let emp = $state<EmployeeInput & { id?: string }>(blank());
	let empOpen = $state(false);
	let empErrors = $state<Record<string, string>>({});

	function editEmployee(e: Employee | null) {
		emp = e ? { ...e, custom_fields: { ...e.custom_fields } } : blank();
		empErrors = {};
		empOpen = true;
	}

	async function saveEmployee(ev: SubmitEvent) {
		ev.preventDefault();
		busy = 'emp';
		empErrors = {};
		try {
			const { id, ...body } = emp as EmployeeInput & { id?: string; fixed_monthly?: string };
			delete (body as { fixed_monthly?: string }).fixed_monthly;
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
	function loadGratuity() {
		load<Gratuity>(`/payroll/gratuity?as_of=${asOf}`, (v) => (gratuity = v));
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

<svelte:head><title>{t('prl.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('prl.title')}</h1>
			<p class="muted small">{t('prl.intro')}</p>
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
				<form class="card row new-run" onsubmit={createRun}>
					<div class="grow"><Field id="prl-month" label={t('prl.month')} type="month" bind:value={newMonth} /></div>
					<button class="btn primary" type="submit" disabled={!!busy || !newMonth}><Icon name="plus" size={18} />{t('prl.new_run')}</button>
					<button class="btn" type="button" onclick={() => (importOpen = true)}><Icon name="upload" size={18} />{t('pim.open')}</button>
				</form>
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
											<span class="strong">{monthLabel(r.month)} {r.month.slice(0, 4)}</span>
											<span class="small muted">{t('prl.employees_count', { n: r.employees })}{#if r.source === 'imported'}{' · '}{t('pim.source')}{/if}{#if r.paid_on}{' · '}{t('prl.paid_on', { date: date(r.paid_on) })}{/if}</span>
										</span>
										<span class="stack tight end">
											<span class="strong num">{money(r.net)}</span>
											<span class="badge {statusTone[r.status]}">{tc('prlst', r.status)}</span>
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
				<div class="row end"><button class="btn primary" onclick={() => editEmployee(null)}><Icon name="plus" size={18} />{t('prl.new_employee')}</button></div>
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
											<span class="small muted">{e.designation ?? ''}{#if e.designation} · {/if}{t('prl.f_joining')}: {date(e.joining_date)}</span>
										</span>
										<span class="stack tight end">
											<span class="num">{money(e.fixed_monthly)}</span>
											{#if !e.payroll_ready}<span class="badge info">{t('hr.pay_missing')}</span>{:else}<span class="badge {left(e) ? '' : 'ok'}">{left(e) ? t('prl.left') : t('prl.active')}</span>{/if}
										</span>
										<Icon name="chevron" size={18} />
									</button>
								</li>
							{/each}
						</ul>
					{/if}
				</section>
			</div>
		{:else if tab === 'gratuity'}
			<div class="stack">
				<p class="small muted">{t('prl.gratuity_intro')}</p>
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
							<table class="table">
								<thead>
									<tr><th>{t('prl.employee')}</th><th class="num">{t('prl.years')}</th><th class="num">{t('prl.f_basic')}</th><th class="num">{t('prl.entitlement')}</th><th class="num">{t('prl.provision')}</th></tr>
								</thead>
								<tbody>
									{#each gratuity.employees as g (g.employee_id)}
										<tr>
											<td><span class="strong">{g.name}</span><br /><span class="small muted">{date(g.joining_date)}{#if g.end_date} – {date(g.end_date)}{/if}</span></td>
											<td class="num">{g.years}</td>
											<td class="num">{money(g.basic)}</td>
											<td class="num">{#if g.national}<span class="badge">{t('prl.national')}</span>{:else}{money(g.entitlement)}{/if}</td>
											<td class="num">{money(g.provision)}</td>
										</tr>
									{/each}
								</tbody>
								<tfoot>
									<tr><th colspan="3">{t('prl.total')}</th><th class="num">{money(gratuity.total_entitlement)}</th><th class="num">{money(gratuity.total_provision)}</th></tr>
								</tfoot>
							</table>
						</div>
					{/if}
				</section>
			</div>
		{:else}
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
					<div class="row end"><button class="btn primary" type="submit" disabled={!!busy}>{t('common.save')}</button></div>
				{/if}
			</form>
		{/if}
	{/if}
</div>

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

<Modal bind:open={runOpen} title={run ? `${t('prl.title')} · ${monthLabel(run.month)} ${run.month.slice(0, 4)}` : ''} wide>
	{#if run}
		<div class="stack">
			<div class="row between">
				<span class="badge {statusTone[run.status]}">{tc('prlst', run.status)}</span>
				{#if run.approved_by}<span class="small muted">{t('prl.approved_by', { name: run.approved_by, date: dateTime(run.approved_at) })}</span>{/if}
			</div>
			<div class="table-wrap">
				<table class="table run">
					<thead>
						<tr>
							<th>{t('prl.employee')}</th>
							<th class="num">{t('prl.days')}</th>
							<th class="num">{t('prl.leave_days')}</th>
							<th class="num">{t('prl.fixed')} (AED)</th>
							<th class="num">{t('prl.variable')}</th>
							<th class="num">{t('prl.deductions')}</th>
							<th class="num">{t('prl.net')} (AED)</th>
						</tr>
					</thead>
					<tbody>
						{#each run.lines as l, i (l.employee_id)}
							{@const ed = edits[l.employee_id]!}
							<tr>
								<td><span class="strong">{l.name}</span><br /><span class="small muted mono">{l.person_id}</span></td>
								<td class="num">{l.days}</td>
								{#if run.status === 'draft'}
									<td class="num"><input class="cell" type="number" min="0" max={l.days} inputmode="numeric" aria-label="{t('prl.leave_days')} · {l.name}" bind:value={ed.leave_days} aria-invalid={!!lineErrors[`lines.${i}.leave_days`]} /></td>
									<td class="num">{amt(l.fixed)}</td>
									<td class="num"><input class="cell" inputmode="decimal" dir="ltr" aria-label="{t('prl.variable')} · {l.name}" bind:value={ed.variable} aria-invalid={!!lineErrors[`lines.${i}.variable`]} /></td>
									<td class="num"><input class="cell" inputmode="decimal" dir="ltr" aria-label="{t('prl.deductions')} · {l.name}" bind:value={ed.deductions} aria-invalid={!!lineErrors[`lines.${i}.deductions`]} /></td>
									<td class="num strong">{amt(preview(l))}</td>
								{:else}
									<td class="num">{l.leave_days}</td>
									<td class="num">{amt(l.fixed_paid)}</td>
									<td class="num">{amt(l.variable)}</td>
									<td class="num">{amt(l.deductions)}</td>
									<td class="num strong">{amt(l.net)}</td>
								{/if}
							</tr>
						{/each}
					</tbody>
					<tfoot>
						<tr>
							<th colspan="6">{t('prl.total')}</th>
							<th class="num">{amt(run.status === 'draft' ? previewTotal : run.totals.net)}</th>
						</tr>
					</tfoot>
				</table>
			</div>
			{#if run.status === 'draft' && (run.attendance?.length || run.lines.some((l) => l.attendance))}
				<section class="stack tight" aria-labelledby="prl-att">
					<div class="row between">
						<span id="prl-att" class="section-title">{t('att.prl.title')}</span>
						{#if pending.length > 1}<button class="btn sm" disabled={!!busy} onclick={() => applyAttendance(pending.map((a) => a.employee_id))}>{t('att.prl.apply_all')}</button>{/if}
					</div>
					<ul class="list">
						{#each run.lines.filter((l) => l.attendance || run?.attendance?.some((a) => a.employee_id === l.employee_id)) as l (l.employee_id)}
							{@const s = run.attendance?.find((a) => a.employee_id === l.employee_id)?.suggested ?? l.attendance!}
							<li class="row between">
								<span class="stack tight">
									<span class="strong">{l.name} · {s.months.map((m) => `${monthLabel(m)} ${m.slice(0, 4)}`).join(', ')}</span>
									<span class="small muted">{t('att.prl.line', { hours: hm(s.overtime_minutes), overtime: amt(s.overtime), days: s.unpaid_days, half: s.half_pay_days, deduction: amt(s.deductions) })}</span>
								</span>
								<span class="row">
									{#if l.attendance}<span class="badge ok">{t('att.prl.in_run')}</span>{/if}
									{#if pending.some((a) => a.employee_id === l.employee_id)}<button class="btn sm primary" disabled={!!busy} onclick={() => applyAttendance([l.employee_id])}>{l.attendance ? t('att.prl.update') : t('att.prl.apply')}</button>{/if}
									{#if l.attendance}<button class="btn sm ghost" disabled={!!busy} onclick={() => applyAttendance([l.employee_id], true)}>{t('att.prl.remove')}</button>{/if}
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
								<span class="num">{amt(c.amount)}</span>
							</li>
						{/each}
						<li class="row between strong"><span>{t('ecl.prl.total')}</span><span class="num">{amt(run.totals.reimbursements ?? '0')}</span></li>
					</ul>
					<p class="small muted">{t('ecl.prl.hint')}</p>
				</section>
			{/if}
			{#if run.status === 'draft'}
				<div class="row between">
					<button class="btn ghost danger" onclick={() => act('delete')} disabled={!!busy}><Icon name="trash" size={18} />{t('prl.delete_run')}</button>
					<span class="row">
						<button class="btn" onclick={saveRun} disabled={!!busy}>{t('prl.save')}</button>
						<button class="btn primary" onclick={() => act('approve')} disabled={!!busy}><Icon name="check" size={18} />{t('prl.approve')}</button>
					</span>
				</div>
			{:else}
				<div class="stack tight">
					<button class="btn primary" onclick={downloadSif}><Icon name="download" size={18} />{t('prl.download_sif')}</button>
					<p class="small muted">{t('prl.sif_hint')}</p>
				</div>
				{#if run.status === 'approved'}
					<div class="row paid">
						<div class="grow"><Field id="prl-paid" label={t('pay.date')} type="date" bind:value={paidOn} /></div>
						<button class="btn" onclick={() => act('paid')} disabled={!!busy}>{t('prl.mark_paid')}</button>
					</div>
				{:else if run.paid_on}
					<p class="small">{t('prl.paid_on', { date: date(run.paid_on) })}</p>
				{/if}
			{/if}
		</div>
	{/if}
</Modal>

<Modal bind:open={empOpen} title={emp.id ? t('prl.edit_employee') : t('prl.new_employee')} wide>
	<form class="stack" onsubmit={saveEmployee} novalidate>
		<span class="section-title">{t('prl.section_identity')}</span>
		<div class="grid c2">
			<Field id="emp-name" label={t('prl.f_name')} bind:value={emp.name} error={empErrors.name} />
			<CountrySelect id="emp-nat" label={t('prl.f_nationality')} bind:value={emp.nationality} error={empErrors.nationality} />
			<Field id="emp-pid" label={t('prl.f_person_id')} bind:value={emp.person_id} inputmode="numeric" dir="ltr" hint={t('prl.f_person_id_hint')} error={empErrors.person_id} />
			<Field id="emp-eid" label={t('prl.f_emirates_id')} bind:value={emp.emirates_id} optional inputmode="numeric" dir="ltr" placeholder="784-XXXX-XXXXXXX-X" error={empErrors.emirates_id} />
		</div>
		<span class="section-title">{t('prl.section_employment')}</span>
		<div class="grid c2">
			<Field id="emp-title" label={t('prl.f_designation')} bind:value={emp.designation} optional error={empErrors.designation} />
			<Field id="emp-dept" label={t('att.department')} bind:value={emp.department} optional error={empErrors.department} />
			<Field id="emp-join" label={t('prl.f_joining')} type="date" bind:value={emp.joining_date} error={empErrors.joining_date} />
			<Field id="emp-end" label={t('prl.f_end')} type="date" bind:value={emp.end_date} optional error={empErrors.end_date} />
		</div>
		<span class="section-title">{t('prl.section_pay')}</span>
		<div class="grid c2">
			<Field id="emp-basic" label={t('prl.f_basic')} bind:value={emp.basic} inputmode="decimal" dir="ltr" error={empErrors.basic} />
			<Field id="emp-housing" label={t('prl.f_housing')} bind:value={emp.housing} inputmode="decimal" dir="ltr" error={empErrors.housing} />
			<Field id="emp-transport" label={t('prl.f_transport')} bind:value={emp.transport} inputmode="decimal" dir="ltr" error={empErrors.transport} />
			<Field id="emp-other" label={t('prl.f_other')} bind:value={emp.other_allowances} inputmode="decimal" dir="ltr" error={empErrors.other_allowances} />
			<Field id="emp-route" label={t('prl.f_routing')} bind:value={emp.routing_code} inputmode="numeric" dir="ltr" hint={t('prl.f_routing_hint')} error={empErrors.routing_code} />
			<Field id="emp-iban" label={t('prl.f_iban')} bind:value={emp.iban} dir="ltr" error={empErrors.iban} />
		</div>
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
	{#if emp.id}<LinkedFiles {cid} kind="employee" id={emp.id} />{/if}
</Modal>

<style>
	.pad {
		padding: var(--s2);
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
		width: 84px;
		min-height: 38px;
		padding: 6px 10px;
		text-align: end;
	}
	.run td {
		white-space: nowrap;
	}
	.run :is(th, td) {
		padding-inline: 8px;
	}
	tfoot th {
		color: var(--text);
		font-size: 0.95rem;
	}
</style>
