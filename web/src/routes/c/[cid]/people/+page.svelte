<script lang="ts">
	// People (HR, docs/PEOPLE.md): employee profiles without the pay, the org chart, UAE documents with expiry
	// dates and uploads to approve, onboarding/offboarding checklists and assets. Owners and admins only.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { del, downloadBlob, get, getBlob, post, postBlob, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, hijri, money, today } from '#lib/format.ts';
	import { dataUrl } from '#lib/crm.ts';
	import { ASSET_KINDS, blankPay, blankPerson, CONTRACT_TYPES, expiryTone, KINDS, payBody, reminderDays, withoutIloe, type Certificate, type Doc, type Emiratisation, type OrgNode, type PeopleSettings, type Person, type Task } from '#lib/people.ts';
	import { EMIRATES, type Member } from '#lib/types.ts';
	import Field from '#lib/components/Field.svelte';
	import CountrySelect from '#lib/components/CountrySelect.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import PayTerms from '#lib/components/PayTerms.svelte';
	import Stepper from '#lib/components/Stepper.svelte';

	type Tab = 'employees' | 'chart' | 'documents' | 'settings';
	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}`);
	let tab = $state<Tab>((page.url.searchParams.get('tab') as Tab) || 'employees');
	const tabs = $derived<{ id: Tab; label: string }[]>([
		{ id: 'employees', label: t('hr.tab_employees') },
		{ id: 'chart', label: t('hr.tab_chart') },
		{ id: 'documents', label: t('hr.tab_documents') },
		{ id: 'settings', label: t('hr.tab_settings') }
	]);
	const write = $derived(canWrite('people'));
	// Pay is Payroll's: only members who may change it set a new employee's pay here; the others see who does.
	const payWrite = $derived(canWrite('payroll'));
	const seesPay = $derived(level('payroll') !== 'none');

	let error = $state('');
	let people = $state<Person[] | null>(null);
	let chart = $state<OrgNode[] | null>(null);
	let docs = $state<Doc[] | null>(null);
	let settings = $state<PeopleSettings | null>(null);
	let members = $state<Member[]>([]);
	let busy = $state('');

	async function load<T>(path: string, set: (v: T) => void) {
		try {
			set(await get<T>(`${base}${path}`));
		} catch (e) {
			error = errorText(e);
		}
	}
	const reloadPeople = () => load<Person[]>('/people', (v) => (people = v));
	$effect(() => {
		const current = tab;
		cid;
		if (!isAdmin()) return;
		untrack(() => {
			if (!people) reloadPeople();
			if (!members.length) load<{ members: Member[] }>('/members', (v) => (members = v.members));
			if (!settings) load<PeopleSettings>('/people/settings', (v) => ((settings = v), (daysText = v.reminder_days.join(', '))));
			if (current === 'chart') load<{ roots: OrgNode[] }>('/people/org-chart', (v) => (chart = v.roots));
			if (current === 'documents') load<Doc[]>('/people/documents', (v) => (docs = v));
			// Emiratisation counts nationals by their wage: for those who reach payroll too.
			if (current === 'employees' && level('payroll') !== 'none') loadEmiratisation();
		});
	});
	const firstStage = $derived(settings?.reminder_days[0] ?? 60);
	const left = (p: Person) => !!p.end_date && p.end_date < today();
	const nameOf = (id: string | null | undefined) => people?.find((p) => p.id === id)?.name ?? '';

	// --- The profile ---------------------------------------------------------------------------------------
	let person = $state<Person>(blankPerson(today()));
	let open = $state(false);
	let section = $state<'profile' | 'documents' | 'checklist' | 'certificates'>('profile');
	let errors = $state<Record<string, string>>({});
	// A new employee: the person and job, then the pay (step 2, for those who may change pay).
	let step = $state(1);
	let pay = $state(blankPay());
	const adding = $derived(!person.id && payWrite);

	async function edit(p: Person | null) {
		errors = {};
		section = 'profile';
		step = 1;
		newTask = { onboarding: '', offboarding: '' };
		if (!p) {
			person = blankPerson(today());
			pay = blankPay();
			return void (open = true);
		}
		try {
			const got = await get<Person>(`${base}/people/${p.id}`);
			person = { ...got, custom_fields: got.custom_fields ?? {}, certificate_requests: people?.find((x) => x.id === p.id)?.certificate_requests };
			open = true;
		} catch (e) {
			toastError(e);
		}
	}
	// A deep link from the bell or the expiry report: `?open={id}`.
	$effect(() => {
		const id = page.url.searchParams.get('open') ?? page.url.searchParams.get('person');
		if (id && isAdmin()) untrack(() => edit({ id } as Person));
	});

	async function save(e?: SubmitEvent) {
		e?.preventDefault();
		if (adding && step === 1) return void (step = 2);
		busy = 'save';
		errors = {};
		try {
			const { id, documents, payroll_ready, off_payroll, ...body } = person;
			void documents, void payroll_ready, void off_payroll;
			const saved = id ? await put<Person>(`${base}/people/${id}`, body) : await post<Person>(`${base}/people`, { ...body, ...(adding ? payBody(pay) : {}) });
			person = { ...saved, documents: person.documents ?? [] };
			toast(id || payWrite ? t('hr.saved') : t('hx.pay_by_payroll'));
			chart = null;
			reloadPeople();
		} catch (err) {
			errors = fieldErrors(err);
			if (Object.keys(errors).some((k) => k.startsWith('checklist') || k.startsWith('assets'))) section = 'checklist';
			else if (Object.keys(errors).length) section = 'profile';
			if (adding) step = Object.keys(errors).some((k) => !k.startsWith('pay.') && k !== 'off_payroll') ? 1 : 2;
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!person.id || !(await ask({ title: t('hr.delete_title'), body: t('hr.delete_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${base}/people/${person.id}`);
			open = false;
			toast(t('hr.deleted'));
			reloadPeople();
		} catch (e) {
			toastError(e);
		}
	}

	// Checklists: the standard UAE steps, added in the user's language; the settlement step links to Payroll.
	const STANDARD = { onboarding: 7, offboarding: 6 } as const;
	function addStandard(kind: Task['kind']) {
		const steps = Array.from({ length: STANDARD[kind] }, (_, i) => ({ kind, title: t(`hr.std_${kind}_${i + 1}` as 'hr.std_onboarding_1'), done: false, settlement: kind === 'offboarding' && i === STANDARD[kind] - 1 }));
		person.checklist = [...person.checklist, ...steps.filter((s) => !person.checklist.some((x) => x.kind === kind && x.title === s.title))];
	}
	let newTask = $state<Record<Task['kind'], string>>({ onboarding: '', offboarding: '' });
	function addTask(kind: Task['kind']) {
		if (!newTask[kind].trim()) return;
		person.checklist = [...person.checklist, { kind, title: newTask[kind].trim(), done: false }];
		newTask[kind] = '';
	}
	const settlementHref = $derived(`/c/${cid}/payroll?tab=runs&settle=${person.id}&last_day=${person.end_date || today()}`);

	// --- Documents -------------------------------------------------------------------------------------------
	const blankDoc = () => ({ kind: 'passport', number: '', issued_on: '', expires_on: '', note: '', file: null as File | null });
	let doc = $state(blankDoc());
	let docErrors = $state<Record<string, string>>({});

	async function addDoc(e: SubmitEvent) {
		e.preventDefault();
		if (!person.id) return;
		busy = 'doc';
		docErrors = {};
		try {
			const { file, ...rest } = doc;
			const body = { ...rest, ...(file ? { file: await dataUrl(file), filename: file.name } : {}) };
			const added = await post<Doc>(`${base}/people/${person.id}/documents`, body);
			person.documents = [added, ...(person.documents ?? []).map((d) => (d.kind === added.kind && d.kind !== 'other' && d.status === 'current' ? { ...d, status: 'replaced' as const } : d))];
			doc = blankDoc();
			docs = null;
			toast(t('hr.doc_added'));
		} catch (err) {
			docErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function viewFile(d: Doc) {
		try {
			const url = URL.createObjectURL(await getBlob(`${base}/people/documents/${d.id}/file`));
			window.open(url, '_blank', 'noopener');
			setTimeout(() => URL.revokeObjectURL(url), 60_000);
		} catch (e) {
			toastError(e);
		}
	}

	// Refusing an upload asks for the reason, which the employee sees.
	let rejecting = $state<Doc | null>(null);
	let rejectNote = $state('');
	async function decide(d: Doc, approve: boolean, note = '') {
		try {
			await post(`${base}/people/documents/${d.id}/${approve ? 'approve' : 'reject'}`, approve ? {} : { note });
			rejecting = null;
			toast(approve ? t('hr.doc_approved') : t('hr.doc_rejected'));
			docs = null;
			load<Doc[]>('/people/documents', (v) => (docs = v));
			if (open && person.id) person = await get<Person>(`${base}/people/${person.id}`);
		} catch (e) {
			toastError(e);
		}
	}

	async function removeDoc(d: Doc) {
		if (!(await ask({ title: t('hr.doc_delete'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${base}/people/documents/${d.id}`);
			person.documents = (person.documents ?? []).filter((x) => x.id !== d.id);
			docs = null;
		} catch (e) {
			toastError(e);
		}
	}

	// --- Certificates (docs/PAYROLL.md "Payslips and certificates"): issued here, asked for in self-service ------
	let certs = $state<Certificate[] | null>(null);
	let issue = $state({ kind: 'salary', addressee: '' });
	let certErrors = $state<Record<string, string>>({});
	async function openCertificates() {
		section = 'certificates';
		certs = null;
		await load<Certificate[]>(`/people/${person.id}/certificates`, (v) => (certs = v));
	}
	async function issueCertificate(kind: string, addressee: string, request?: Certificate) {
		busy = 'cert';
		certErrors = {};
		try {
			const blob = await postBlob(`${base}/people/${person.id}/certificates`, { kind, addressee: addressee.trim() || null, request_id: request?.id ?? null });
			downloadBlob(blob, `${kind}-certificate.pdf`);
			toast(t('hx.issued'));
			issue = { kind: 'salary', addressee: '' };
			await openCertificates();
			reloadPeople();
		} catch (e) {
			certErrors = fieldErrors(e);
			toastError(e);
		} finally {
			busy = '';
		}
	}
	let refusing = $state<Certificate | null>(null);
	let refuseNote = $state('');
	async function refuse() {
		if (!refusing) return;
		try {
			await post(`${base}/people/${person.id}/certificates/${refusing.id}/reject`, { note: refuseNote.trim() || null });
			refusing = null;
			toast(t('hx.refused'));
			await openCertificates();
			reloadPeople();
		} catch (e) {
			toastError(e);
		}
	}
	const certTone = { requested: 'info', issued: 'ok', rejected: 'danger' } as const;

	// --- Emiratisation (MoHRE targets) ---------------------------------------------------------------------------
	let emiratisation = $state<Emiratisation | null>(null);
	const loadEmiratisation = () => load<Emiratisation>('/people/emiratisation', (v) => (emiratisation = v));

	// --- Expiry report ---------------------------------------------------------------------------------------
	let within = $state('60');
	const pending = $derived((docs ?? []).filter((d) => d.status === 'pending'));
	const expiring = $derived((docs ?? []).filter((d) => d.status === 'current' && d.days_left !== null && (within === 'all' || d.days_left <= Number(within))));
	// Every employee needs unemployment insurance (Federal Decree-Law No. 13 of 2022).
	const uninsured = $derived(docs && people ? withoutIloe(people, docs, today()) : []);

	// --- Settings ---------------------------------------------------------------------------------------------
	let daysText = $state('60, 30, 7');
	let setErrors = $state<Record<string, string>>({});
	async function saveSettings(e: SubmitEvent) {
		e.preventDefault();
		if (!settings) return;
		busy = 'settings';
		setErrors = {};
		try {
			const emiratisationSettings = { ...settings.emiratisation, band: settings.emiratisation.band || null, fine: settings.emiratisation.fine || null };
			settings = await put<PeopleSettings>(`${base}/people/settings`, { ...settings, reminder_days: reminderDays(daysText), emiratisation: emiratisationSettings });
			emiratisation = null;
			daysText = settings.reminder_days.join(', ');
			toast(t('hr.settings_saved'));
		} catch (err) {
			setErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const kindOptions = $derived(KINDS.map((k) => ({ value: k, label: tc('hrdoc', k) })));
	const contractOptions = $derived([{ value: '', label: '—' }, ...CONTRACT_TYPES.map((c) => ({ value: c, label: tc('hrct', c) }))]);
	const managerOptions = $derived([{ value: '', label: t('hr.no_manager') }, ...(people ?? []).filter((p) => p.id !== person.id && !left(p)).map((p) => ({ value: p.id!, label: p.name }))]);
	const loginOptions = $derived([{ value: '', label: t('hr.no_login') }, ...members.map((m) => ({ value: m.user_id, label: `${m.name} · ${tc('role', m.role)}` }))]);
	const daysBadge = (d: Doc) => (d.days_left === null ? '' : d.days_left < 0 ? t('hr.expired_ago', { n: -d.days_left }) : t('hr.days_left', { n: d.days_left }));
</script>

{#snippet docRow(d: Doc, withName: boolean)}
	<li class="doc">
		<span class="grow stack tight">
			<span class="strong">{tc('hrdoc', d.kind)}{#if withName}{' · '}<button type="button" class="linkish" onclick={() => edit({ id: d.employee_id } as Person)}>{d.employee_name}</button>{/if}</span>
			<span class="small muted">
				{#if d.number}<span class="mono" dir="ltr">{d.number}</span>{' · '}{/if}{#if d.expires_on}{t('hr.expires', { date: date(d.expires_on) })}{#if !withName && hijri(d.expires_on)}{' · '}{hijri(d.expires_on)}{/if}{:else}{t('hr.no_expiry')}{/if}
				{#if d.status === 'pending'}{' · '}{t('hr.uploaded_by', { name: d.added_by })}{/if}
				{#if d.status === 'rejected' && d.note}{' · '}{d.note}{/if}
			</span>
		</span>
		<span class="row end">
			{#if d.status === 'pending'}<span class="badge info">{tc('hrst', d.status)}</span>{:else if d.status !== 'current'}<span class="badge">{tc('hrst', d.status)}</span>{:else if d.days_left !== null}<span class="badge {expiryTone(d.days_left, firstStage)}">{daysBadge(d)}</span>{/if}
			{#if d.has_file}<button type="button" class="btn sm ghost" onclick={() => viewFile(d)} aria-label={t('hr.view_file')}><Icon name="file" size={16} /></button>{/if}
			{#if write && d.status === 'pending'}
				<button type="button" class="btn sm" onclick={() => decide(d, true)}><Icon name="check" size={16} />{t('hr.approve')}</button>
				<button type="button" class="btn sm ghost" onclick={() => ((rejecting = d), (rejectNote = ''))}>{t('hr.reject')}</button>
			{:else if write && !withName}
				<button type="button" class="btn sm ghost" onclick={() => removeDoc(d)} aria-label={t('common.delete')}><Icon name="trash" size={16} /></button>
			{/if}
		</span>
	</li>
{/snippet}

{#snippet node(n: OrgNode)}
	<li>
		<button type="button" class="org-card" onclick={() => edit({ id: n.id } as Person)}>
			<span class="avatar" aria-hidden="true">{n.name.slice(0, 1).toUpperCase()}</span>
			<span class="stack tight">
				<span class="strong">{n.name}</span>
				<span class="small muted">{[n.designation, n.department].filter(Boolean).join(' · ')}</span>
			</span>
		</button>
		{#if n.reports.length}<ul class="org">{#each n.reports as r (r.id)}{@render node(r)}{/each}</ul>{/if}
	</li>
{/snippet}

<svelte:head><title>{t('hr.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('hr.title')}</h1>
			<p class="muted small">{t('hr.intro')}</p>
		</div>
		{#if isAdmin() && write && tab === 'employees'}<button class="btn primary" onclick={() => edit(null)}><Icon name="plus" size={18} />{t('hr.new')}</button>{/if}
	</div>

	{#if !isAdmin()}
		<div class="alert" role="status">{t('hr.admins_only')}</div>
	{:else}
		<div class="tabs" role="tablist">
			{#each tabs as x (x.id)}
				<button role="tab" aria-selected={tab === x.id} onclick={() => (tab = x.id)}>{x.label}</button>
			{/each}
		</div>
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

		{#if tab === 'employees'}
			{#if emiratisation}
				{@const em = emiratisation}
				<section class="card stack tight emirati" aria-labelledby="hr-emirati">
					<h2 id="hr-emirati" class="section-title">{t('hx.emiratisation')}</h2>
					{#if em.applies}
						<dl class="facts">
							<dt>{t('hx.deadline')}</dt><dd>{date(em.deadline)} <span class="badge {em.shortfall ? 'warn' : 'ok'}">{em.shortfall ? t('hx.short', { n: em.shortfall }) : t('hx.on_target')}</span></dd>
							{#if em.rate}<dt>{t('hx.share')}</dt><dd><span dir="ltr">{em.rate}% × {em.skilled}</span></dd>{/if}
							<dt>{t('hx.required')}</dt><dd>{em.target}</dd>
							<dt>{t('hx.counted')}</dt><dd><span dir="ltr">{em.counted} / {em.emiratis}</span></dd>
							{#if em.shortfall}<dt>{t('hx.fine')}</dt><dd>{money(em.fine)}</dd>{/if}
						</dl>
						{#if em.not_counted.length}<p class="small muted">{em.not_counted.map((x) => `${x.name} (${t(`hx.reason_${x.reason}`)})`).join(', ')}</p>{/if}
					{:else}
						<p class="small muted">{t('hx.no_target', { n: em.employees })}</p>
					{/if}
				</section>
			{/if}
			<section class="card flush" aria-live="polite">
				{#if !people}
					<div class="stack pad">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 48px"></div>{/each}</div>
				{:else if !people.length}
					<div class="empty"><h3>{t('hr.empty')}</h3><p>{t('hr.empty_sub')}</p></div>
				{:else}
					<ul class="list">
						{#each people as p (p.id)}
							<li>
								<button type="button" class="list-item item" onclick={() => edit(p)}>
									<span class="avatar" aria-hidden="true">{p.name.slice(0, 1).toUpperCase()}</span>
									<span class="grow stack tight">
										<span class="strong">{p.name}</span>
										<span class="small muted">{[p.designation, p.department, p.manager_id ? t('hr.reports_to', { name: nameOf(p.manager_id) }) : ''].filter(Boolean).join(' · ')}</span>
									</span>
									<span class="row end">
										{#if p.certificate_requests}<span class="badge info">{t('hx.cert_requests', { n: p.certificate_requests })}</span>{/if}
										{#if p.pay_changes_on}<span class="badge info">{t('hr.pay_changes_badge', { date: date(p.pay_changes_on) })}</span>{/if}
										{#if p.user_id}<span class="badge" title={t('hr.login_linked')}><Icon name="user" size={14} /></span>{/if}
										{#if p.off_payroll}<span class="badge">{t('hx.pay_off')}</span>{:else if !p.payroll_ready && !left(p)}<span class="badge {seesPay ? 'warn' : 'info'}">{t('hr.pay_missing')}</span>{/if}
										<span class="badge {left(p) ? '' : 'ok'}">{left(p) ? t('hr.left') : t('hr.active')}</span>
									</span>
									<Icon name="chevron" size={18} />
								</button>
							</li>
						{/each}
					</ul>
				{/if}
			</section>
		{:else if tab === 'chart'}
			<section class="card" aria-live="polite">
				{#if !chart}
					<div class="skeleton" style="height: 160px"></div>
				{:else if !chart.length}
					<p class="empty">{t('hr.empty')}</p>
				{:else}
					<ul class="org root">{#each chart as n (n.id)}{@render node(n)}{/each}</ul>
				{/if}
			</section>
		{:else if tab === 'documents'}
			<div class="stack">
				{#if pending.length}
					<section class="card stack">
						<h2 class="section-title">{t('hr.pending_title', { n: pending.length })}</h2>
						<ul class="list">{#each pending as d (d.id)}{@render docRow(d, true)}{/each}</ul>
					</section>
				{/if}
				{#if docs && uninsured.length}
					<section class="card stack" aria-labelledby="hr-iloe">
						<h2 id="hr-iloe" class="section-title">{t('hx.no_iloe', { n: uninsured.length })}</h2>
						<p class="small muted">{t('hx.no_iloe_hint')}</p>
						<ul class="list">
							{#each uninsured as u (u.id)}
								<li class="doc"><button type="button" class="linkish" onclick={() => edit(u)}>{u.name}</button></li>
							{/each}
						</ul>
					</section>
				{/if}
				<section class="card stack">
					<div class="row between">
						<h2 class="section-title">{t('hr.expiring_title')}</h2>
						<div class="within">
							<Field id="hr-within" label={t('hr.within')} bind:value={within} options={[30, 60, 90].map((n) => ({ value: String(n), label: t('hr.within_days', { n }) })).concat([{ value: 'all', label: t('hr.within_all') }])} />
						</div>
					</div>
					<p class="small muted">{t('hr.expiring_hint')}</p>
					{#if !docs}
						<div class="skeleton" style="height: 120px"></div>
					{:else if !expiring.length}
						<p class="empty">{t('hr.expiring_empty')}</p>
					{:else}
						<ul class="list">{#each expiring as d (d.id)}{@render docRow(d, true)}{/each}</ul>
					{/if}
				</section>
			</div>
		{:else}
			<form class="card stack" onsubmit={saveSettings} novalidate>
				{#if !settings}
					<div class="skeleton" style="height: 160px"></div>
				{:else}
					<h2 class="section-title">{t('hr.reminders_title')}</h2>
					<div class="grid c2">
						<Field id="hr-days" label={t('hr.f_reminder_days')} bind:value={daysText} inputmode="numeric" dir="ltr" hint={t('hr.f_reminder_days_hint')} error={setErrors.reminder_days} />
					</div>
					<p class="small muted">{t('hr.reminders_hint')}</p>
					<h2 class="section-title">{t('hx.emiratisation')}</h2>
					<div class="grid c2">
						<Picker
							id="hr-band"
							label={t('hx.band')}
							value={settings.emiratisation.band ?? ''}
							options={[
								{ value: '', label: t('hx.band_auto') },
								{ value: 'large', label: t('hx.band_large') },
								{ value: 'small', label: t('hx.band_small') }
							]}
							onchange={(v) => settings && (settings.emiratisation.band = (v || null) as 'large' | 'small' | null)}
							hint={t('hx.band_hint')}
						/>
						<Field id="hr-fine" label={t('hx.fine_setting')} bind:value={settings.emiratisation.fine} optional inputmode="decimal" dir="ltr" hint={t('hx.fine_hint')} error={setErrors['emiratisation.fine']} />
					</div>
					<label class="check"><input type="checkbox" bind:checked={settings.emiratisation.listed_sector} /><span>{t('hx.listed_sector')}</span></label>
					<p class="small muted">{t('hx.emiratisation_hint')}</p>
					<div class="row end"><button class="btn primary" type="submit" disabled={!!busy || !write}>{t('common.save')}</button></div>
				{/if}
			</form>
		{/if}
	{/if}
</div>

<Modal bind:open title={person.id ? person.name || t('hr.edit') : t('hr.new')} wide>
	<div class="stack">
		{#if person.id}
			<div class="tabs" role="tablist">
				<button role="tab" aria-selected={section === 'profile'} onclick={() => (section = 'profile')}>{t('hr.sec_profile')}</button>
				<button role="tab" aria-selected={section === 'documents'} onclick={() => (section = 'documents')}>{t('hr.sec_documents')}{#if person.documents?.some((d) => d.status === 'pending')}{' '}<span class="badge info">{person.documents.filter((d) => d.status === 'pending').length}</span>{/if}</button>
				<button role="tab" aria-selected={section === 'checklist'} onclick={() => (section = 'checklist')}>{t('hr.sec_checklist')}</button>
				{#if level('payroll') !== 'none'}<button role="tab" aria-selected={section === 'certificates'} onclick={openCertificates}>{t('hx.certificates')}{#if person.certificate_requests}{' '}<span class="badge info">{person.certificate_requests}</span>{/if}</button>{/if}
			</div>
		{/if}

		{#if section === 'certificates' && person.id}
			{#if !certs}
				<div class="skeleton" style="height: 96px"></div>
			{:else}
				<ul class="list">
					{#each certs as c (c.id)}
						<li class="doc">
							<span class="grow stack tight">
								<span class="strong">{t(`hx.cert_${c.kind}`)}{#if c.number}{' · '}<span class="mono">{c.kind === 'salary' ? 'SAL' : 'EXP'}-{String(c.number).padStart(4, '0')}</span>{/if}</span>
								<span class="small muted">{#if c.addressee}<bdi>{t('hx.to', { name: c.addressee })}</bdi>{' · '}{/if}<bdi>{date(c.issued_at ?? c.requested_at ?? '')}</bdi>{#if c.issued_by}{' · '}{c.issued_by}{/if}{#if c.status === 'rejected' && c.note}{' · '}{c.note}{/if}</span>
							</span>
							<span class="row end">
								<span class="badge {certTone[c.status]}">{t(`hx.cert_status_${c.status}`)}</span>
								{#if write && c.status === 'requested'}
									<button type="button" class="btn sm" disabled={!!busy} onclick={() => issueCertificate(c.kind, c.addressee ?? '', c)}><Icon name="check" size={16} />{t('hx.issue')}</button>
									<button type="button" class="btn sm ghost" onclick={() => ((refusing = c), (refuseNote = ''))}>{t('hr.reject')}</button>
								{/if}
							</span>
						</li>
					{:else}
						<li class="muted small">{t('hx.no_certificates')}</li>
					{/each}
				</ul>
				{#if write}
					<form class="card stack inset" onsubmit={(e) => (e.preventDefault(), issueCertificate(issue.kind, issue.addressee))} novalidate>
						<span class="section-title">{t('hx.issue_new')}</span>
						<div class="grid c2">
							<Picker id="cert-kind" label={t('hx.cert_kind')} value={issue.kind} options={[{ value: 'salary', label: t('hx.cert_salary') }, { value: 'experience', label: t('hx.cert_experience') }]} onchange={(v) => (issue.kind = v)} />
							<Field id="cert-to" field="addressee" label={t('hx.addressee')} bind:value={issue.addressee} optional hint={t('hx.addressee_hint')} error={certErrors.addressee} />
						</div>
						<p class="small muted">{t('hx.issue_hint')}</p>
						<div class="row end"><button class="btn" type="submit" disabled={!!busy}><Icon name="file" size={18} />{t('hx.issue')}</button></div>
					</form>
				{/if}
			{/if}
		{:else if section === 'documents' && person.id}
			<ul class="list">
				{#each person.documents ?? [] as d (d.id)}{@render docRow(d, false)}{:else}<li class="muted small">{t('hr.no_documents')}</li>{/each}
			</ul>
			{#if write}
				<form class="card stack inset" onsubmit={addDoc} novalidate>
					<span class="section-title">{t('hr.add_document')}</span>
					<div class="grid c2">
						<Field id="doc-kind" label={t('hr.f_kind')} bind:value={doc.kind} options={kindOptions} error={docErrors.kind} />
						<Field id="doc-number" label={t('hr.f_number')} bind:value={doc.number} optional dir="ltr" error={docErrors.number} />
						<Field id="doc-issued" label={t('hr.f_issued')} type="date" bind:value={doc.issued_on} optional error={docErrors.issued_on} />
						<Field id="doc-expires" label={t('hr.f_expires')} type="date" bind:value={doc.expires_on} optional error={docErrors.expires_on} />
					</div>
					<label class="stack tight small" for="doc-file">
						<span>{t('hr.f_file')} <span class="muted">({t('common.optional')})</span></span>
						<input id="doc-file" type="file" accept="application/pdf,image/png,image/jpeg,image/webp" onchange={(e) => (doc.file = (e.currentTarget as HTMLInputElement).files?.[0] ?? null)} />
						{#if docErrors.file}<span class="err" role="alert">{tc('v', docErrors.file)}</span>{/if}
					</label>
					<p class="small muted">{t('hr.why_documents')}</p>
					<div class="row end"><button class="btn" type="submit" disabled={!!busy}><Icon name="upload" size={18} />{t('hr.add_document')}</button></div>
				</form>
			{/if}
			<LinkedFiles {cid} kind="employee" id={person.id} />
		{:else if section === 'checklist' && person.id}
			{#each ['onboarding', 'offboarding'] as const as kind (kind)}
				<section class="stack tight">
					<div class="row between">
						<span class="section-title">{t(`hr.${kind}`)}</span>
						{#if write}<button type="button" class="btn sm ghost" onclick={() => addStandard(kind)}><Icon name="plus" size={16} />{t('hr.add_standard')}</button>{/if}
					</div>
					<ul class="list tasks">
						{#each person.checklist as task, i (i)}
							{#if task.kind === kind}
								<li class="row" class:settle={task.settlement}>
									<label class="check grow"><input type="checkbox" bind:checked={task.done} disabled={!write} /><span class:done={task.done}>{task.title}</span></label>
									{#if task.settlement && level('payroll') !== 'none'}<a class="btn sm" href={settlementHref}><Icon name="wallet" size={16} />{t('hr.settlement_link')}</a>{/if}
									{#if write}<button type="button" class="btn sm ghost" aria-label={t('common.delete')} onclick={() => (person.checklist = person.checklist.filter((_, k) => k !== i))}><Icon name="x" size={16} /></button>{/if}
								</li>
							{/if}
						{/each}
					</ul>
					{#if write}
						<div class="row add-row">
							<input class="grow" aria-label={t('hr.new_task')} placeholder={t('hr.new_task')} bind:value={newTask[kind]} onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), addTask(kind))} />
							<button type="button" class="btn sm" onclick={() => addTask(kind)}>{t('hr.add')}</button>
						</div>
					{/if}
					{#if kind === 'offboarding'}<p class="small muted">{t('hr.settlement_hint')}</p>{/if}
				</section>
			{/each}
			<section class="stack tight">
				<div class="row between">
					<span class="section-title">{t('hr.assets')}</span>
					{#if write}<button type="button" class="btn sm ghost" onclick={() => (person.assets = [...person.assets, { kind: 'laptop', description: '', assigned_on: today() }])}><Icon name="plus" size={16} />{t('hr.add_asset')}</button>{/if}
				</div>
				{#each person.assets as a, i (i)}
					<div class="card inset asset">
						<div class="grid c3">
							<Field id="as-kind-{i}" label={t('hr.f_asset_kind')} bind:value={a.kind} options={ASSET_KINDS.map((k) => ({ value: k, label: tc('hrasset', k) }))} />
							<Field id="as-desc-{i}" label={t('hr.f_asset_desc')} bind:value={a.description} error={errors[`assets.${i}.description`]} />
							<Field id="as-serial-{i}" label={t('hr.f_serial')} bind:value={a.serial} optional dir="ltr" />
							<Field id="as-given-{i}" label={t('hr.f_assigned')} type="date" bind:value={a.assigned_on} optional />
							<Field id="as-back-{i}" field={`assets.${i}.returned_on`} label={t('hr.f_returned')} type="date" bind:value={a.returned_on} optional error={errors[`assets.${i}.returned_on`]} />
						</div>
						{#if write}<div class="row end"><button type="button" class="btn sm ghost danger" onclick={() => (person.assets = person.assets.filter((_, k) => k !== i))}><Icon name="trash" size={16} />{t('common.delete')}</button></div>{/if}
					</div>
				{:else}
					<p class="small muted">{t('hr.no_assets')}</p>
				{/each}
			</section>
			{#if write}<div class="row end"><button type="button" class="btn primary" onclick={() => save()} disabled={!!busy}>{t('common.save')}</button></div>{/if}
		{:else}
			<form class="stack" onsubmit={save} novalidate>
				{#if adding}<Stepper steps={[{ label: t('hx.person_step'), done: step > 1 }, { label: t('hx.pay_step') }]} current={step} onpick={(n) => (step = Math.min(n, step))} />{/if}
				{#if person.id && !person.payroll_ready && !person.off_payroll && !left(person)}
					{#if seesPay}
						<div class="alert warn row between wrap" role="status"><span>{t('hx.pay_missing_alert')}</span>{#if payWrite}<a class="btn sm" href="/c/{cid}/payroll?tab=employees&employee={person.id}">{t('hx.set_pay')}</a>{/if}</div>
					{:else}
						<div class="alert" role="status">{t('hx.pay_by_payroll')}</div>
					{/if}
				{/if}
				{#if person.pay_changes_on}
					<div class="alert row between wrap" role="status"><span>{t('hr.pay_changes', { date: date(person.pay_changes_on) })}</span><a class="btn sm" href="/c/{cid}/payroll?tab=employees&employee={person.id}">{t('hr.pay_open')}</a></div>
				{/if}
				{#if adding && step === 2}
				<PayTerms bind:terms={pay} {errors} partTime={person.contract_type === 'part_time'} idp="hr-pay" />
				{:else}
				<span class="section-title">{t('hr.sec_identity')}</span>
				<div class="grid c2">
					<Field id="hr-name" field="name" label={t('hr.f_name')} bind:value={person.name} error={errors.name} />
					<CountrySelect id="hr-nat" label={t('hr.f_nationality')} bind:value={person.nationality} error={errors.nationality} />
					<Field id="hr-eid" field="emirates_id" label={t('hr.f_emirates_id')} bind:value={person.emirates_id} optional inputmode="numeric" dir="ltr" placeholder="784-XXXX-XXXXXXX-X" error={errors.emirates_id} />
					<Field id="hr-pid" field="person_id" label={t('hr.f_person_id')} bind:value={person.person_id} optional inputmode="numeric" dir="ltr" hint={t('hr.f_person_id_hint')} error={errors.person_id} />
				</div>
				<span class="section-title">{t('hr.sec_job')}</span>
				<div class="grid c2">
					<Field id="hr-title" field="designation" label={t('hr.f_designation')} bind:value={person.designation} optional error={errors.designation} />
					<Field id="hr-dept" field="department" label={t('hr.f_department')} bind:value={person.department} optional error={errors.department} />
					<Field id="hr-manager" label={t('hr.f_manager')} bind:value={person.manager_id} options={managerOptions} error={errors.manager_id} />
					<Field id="hr-ctype" field="contract_type" label={t('hr.f_contract_type')} bind:value={person.contract_type} options={contractOptions} error={errors.contract_type} />
					<Field id="hr-join" label={t('hr.f_joining')} type="date" bind:value={person.joining_date} error={errors.joining_date} />
					<Field id="hr-cend" field="contract_end" label={t('hr.f_contract_end')} type="date" bind:value={person.contract_end} optional error={errors.contract_end} />
					<Field id="hr-prob" label={t('hr.f_probation_end')} type="date" bind:value={person.probation_end} optional hint={t('hr.f_probation_hint')} error={errors.probation_end} />
					<Field id="hr-notice" label={t('hr.f_notice_days')} type="number" min="30" max="90" bind:value={person.notice_days} optional hint={t('hr.f_notice_hint')} error={errors.notice_days} />
					<Field id="hr-end" field="end_date" label={t('hr.f_end')} type="date" bind:value={person.end_date} optional hint={t('hr.f_end_hint')} error={errors.end_date} />
				</div>
				<label class="check"><input type="checkbox" bind:checked={person.skilled} /><span>{t('hx.skilled')}</span></label>
				<p class="small muted">{t('hx.skilled_hint')}</p>
				<span class="section-title">{t('ctx.work_location')}</span>
				<p class="small muted">{t('ctx.work_location_hint')}</p>
				{#each person.work_locations ?? [] as w, i (i)}
					<div class="row loc">
						<Field id="hr-wl-from-{i}" label={t('ctx.wl_from')} type="date" bind:value={w.from} error={errors[`work_locations.${i}.from`]} />
						<Field id="hr-wl-em-{i}" field={`work_locations.${i}.emirate`} label={t('ctx.wl_emirate')} bind:value={w.emirate} options={EMIRATES.map((e) => ({ value: e, label: tc('emirate', e) }))} error={errors[`work_locations.${i}.emirate`]} />
						<label class="check"><input type="checkbox" bind:checked={w.free_zone} /><span>{t('ctx.wl_free_zone')}</span></label>
						<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (person.work_locations = (person.work_locations ?? []).filter((_, n) => n !== i))}><Icon name="trash" size={18} /></button>
					</div>
				{/each}
				<div><button type="button" class="btn sm" onclick={() => (person.work_locations = [...(person.work_locations ?? []), { from: person.joining_date, emirate: 'DXB', free_zone: false }])}><Icon name="plus" size={16} />{t('ctx.wl_add')}</button></div>
				<span class="section-title">{t('hr.sec_contacts')}</span>
				<div class="grid c2">
					<Field id="hr-wemail" field="work_email" label={t('hr.f_work_email')} type="email" bind:value={person.work_email} optional dir="ltr" error={errors.work_email} />
					<Field id="hr-wphone" field="work_phone" label={t('hr.f_work_phone')} type="tel" bind:value={person.work_phone} optional dir="ltr" error={errors.work_phone} />
					<Field id="hr-pemail" field="personal.email" label={t('hr.f_personal_email')} type="email" bind:value={person.personal.email} optional dir="ltr" error={errors['personal.email']} />
					<Field id="hr-pphone" field="personal.phone" label={t('hr.f_personal_phone')} type="tel" bind:value={person.personal.phone} optional dir="ltr" error={errors['personal.phone']} />
					<Field id="hr-addr" field="personal.address" label={t('hr.f_address')} bind:value={person.personal.address} optional error={errors['personal.address']} />
					<Field id="hr-ename" field="personal.emergency_name" label={t('hr.f_emergency_name')} bind:value={person.personal.emergency_name} optional error={errors['personal.emergency_name']} />
					<Field id="hr-erel" label={t('hr.f_emergency_relation')} bind:value={person.personal.emergency_relation} optional />
					<Field id="hr-ephone" field="personal.emergency_phone" label={t('hr.f_emergency_phone')} type="tel" bind:value={person.personal.emergency_phone} optional dir="ltr" error={errors['personal.emergency_phone']} />
				</div>
				<CustomFields {cid} record="employee" bind:values={person.custom_fields} {errors} fresh={!person.id} idp="hr-cf" />
				<span class="section-title">{t('hr.sec_login')}</span>
				<Field id="hr-login" field="user_id" label={t('hr.f_login')} bind:value={person.user_id} options={loginOptions} hint={t('hr.f_login_hint')} error={errors.user_id} />
				{/if}
				{#if write}
					<div class="row between">
						{#if person.id}<button type="button" class="btn ghost danger" onclick={remove}><Icon name="trash" size={18} />{t('common.delete')}</button>{:else if adding && step === 2}<button type="button" class="btn" onclick={() => (step = 1)}>{t('common.back')}</button>{:else}<span></span>{/if}
						<span class="row">
							<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
							<button type="submit" class="btn primary" disabled={!!busy}>{adding && step === 1 ? t('common.next') : t('common.save')}</button>
						</span>
					</div>
				{/if}
			</form>
		{/if}
	</div>
</Modal>

<Modal open={!!refusing} title={t('hx.refuse_title')} onclose={() => (refusing = null)}>
	<form class="stack" onsubmit={(e) => (e.preventDefault(), refuse())}>
		<Field id="hr-refuse-note" label={t('hr.reject_reason')} type="textarea" bind:value={refuseNote} optional />
		<div class="row end">
			<button type="button" class="btn" onclick={() => (refusing = null)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary">{t('hr.reject')}</button>
		</div>
	</form>
</Modal>

<Modal open={!!rejecting} title={t('hr.reject_title')} onclose={() => (rejecting = null)}>
	<form class="stack" onsubmit={(e) => (e.preventDefault(), rejecting && decide(rejecting, false, rejectNote))}>
		<Field id="hr-reject-note" label={t('hr.reject_reason')} type="textarea" bind:value={rejectNote} optional />
		<div class="row end">
			<button type="button" class="btn" onclick={() => (rejecting = null)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary">{t('hr.reject')}</button>
		</div>
	</form>
</Modal>

<style>
	.loc {
		align-items: flex-end;
		gap: var(--s1);
	}
	.loc > :global(.field) {
		flex: 1;
		min-inline-size: 140px;
	}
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
	.doc {
		display: flex;
		align-items: center;
		gap: var(--s2);
		flex-wrap: wrap;
		padding-block: var(--s1);
	}
	.linkish {
		border: 0;
		background: none;
		padding: 0;
		font: inherit;
		color: var(--accent);
		cursor: pointer;
	}
	.within {
		min-width: 160px;
	}
	.emirati {
		margin-block-end: var(--s2);
	}
	.facts {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 4px var(--s2);
		margin: 0;
	}
	.facts dt {
		color: var(--muted);
	}
	.facts dd {
		margin: 0;
	}
	.inset {
		background: none;
		border: 1px solid var(--border);
		box-shadow: none;
	}
	.add-row {
		flex-wrap: nowrap;
	}
	.tasks li {
		align-items: center;
		flex-wrap: nowrap;
	}
	.tasks .check {
		min-width: 0;
		flex: 1 1 12rem;
	}
	/* The settlement step's link to Payroll goes under its title on a phone. */
	.tasks li.settle {
		flex-wrap: wrap;
	}
	.done {
		text-decoration: line-through;
		color: var(--muted);
	}
	.org {
		list-style: none;
		margin: 0;
		padding-inline-start: var(--s3);
		border-inline-start: 2px solid var(--border);
		display: flex;
		flex-direction: column;
		gap: var(--s1);
	}
	.org.root {
		padding-inline-start: 0;
		border: 0;
	}
	.org li > .org {
		margin-block-start: var(--s1);
		margin-inline-start: 22px;
	}
	.org-card {
		display: flex;
		align-items: center;
		gap: var(--s2);
		padding: var(--s1) var(--s2);
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		background: var(--surface);
		color: inherit;
		font: inherit;
		text-align: start;
		cursor: pointer;
		max-width: 420px;
		width: 100%;
	}
	.org-card:hover,
	.org-card:focus-visible {
		border-color: var(--accent);
	}
	.org-card .avatar {
		width: 36px;
		height: 36px;
		border-radius: 12px;
	}
</style>
