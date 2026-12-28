<script lang="ts">
	// Recruitment (docs/PEOPLE.md): job positions, the applicant pipeline (stages, notes, interviews with email
	// invitations, rating, offer), hiring into an employee profile, rejection, and the public careers page with
	// its privacy settings (UAE PDPL). Owners and admins only.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { del, get, getBlob, post, put } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, today } from '#lib/format.ts';
	import { dataUrl, stageName } from '#lib/crm.ts';
	import { blankPay, byStage, CONTRACT_TYPES, payBody, stageId, type Applicant, type Careers, type Job, type PeopleSettings, type Person } from '#lib/people.ts';
	import type { Member } from '#lib/types.ts';
	import Field from '#lib/components/Field.svelte';
	import CountrySelect from '#lib/components/CountrySelect.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import CustomFields from '#lib/components/CustomFields.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';
	import PayTerms from '#lib/components/PayTerms.svelte';

	type Tab = 'pipeline' | 'jobs' | 'careers';
	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}`);
	const rec = $derived(`${base}/recruitment`);
	let tab = $state<Tab>((page.url.searchParams.get('tab') as Tab) || 'pipeline');
	const tabs = $derived<{ id: Tab; label: string }[]>([
		{ id: 'pipeline', label: t('rcr.tab_pipeline') },
		{ id: 'jobs', label: t('rcr.tab_jobs') },
		{ id: 'careers', label: t('rcr.tab_careers') }
	]);
	const write = $derived(canWrite('people'));

	let error = $state('');
	let applicants = $state<Applicant[] | null>(null);
	let jobs = $state<Job[] | null>(null);
	let settings = $state<PeopleSettings | null>(null);
	let careers = $state<Careers | null>(null);
	let members = $state<Member[]>([]);
	let busy = $state('');
	let jobFilter = $state('');
	let showClosed = $state(false);

	async function load<T>(path: string, set: (v: T) => void) {
		try {
			set(await get<T>(`${base}${path}`));
		} catch (e) {
			error = errorText(e);
		}
	}
	const reload = () => load<Applicant[]>('/recruitment/applicants', (v) => (applicants = v));
	$effect(() => {
		const current = tab;
		cid;
		if (!isAdmin()) return;
		untrack(() => {
			if (!applicants) reload();
			if (!jobs) load<Job[]>('/recruitment/jobs', (v) => (jobs = v));
			if (!settings) load<PeopleSettings>('/people/settings', (v) => (settings = v));
			if (!members.length) load<{ members: Member[] }>('/members', (v) => (members = v.members));
			if (current === 'careers') load<Careers>('/recruitment/careers', (v) => (careers = v));
		});
	});
	const jobTitle = (id: string | null) => jobs?.find((j) => j.id === id)?.title ?? '';
	const visible = $derived((applicants ?? []).filter((a) => !jobFilter || a.job_id === jobFilter));
	const columns = $derived(byStage(visible, settings?.stages ?? []));
	const closed = $derived(visible.filter((a) => a.status !== 'active'));
	const stars = (n: number | null) => (n ? '★'.repeat(n) + '☆'.repeat(5 - n) : '');

	// --- An applicant ----------------------------------------------------------------------------------------
	let current = $state<Applicant | null>(null);
	let form = $state<Applicant & { offer: NonNullable<Applicant['offer']> }>({} as never);
	let open = $state(false);
	let errors = $state<Record<string, string>>({});
	let cvFile = $state<File | null>(null);

	function show(a: Applicant) {
		if (a.id !== current?.id) note = ''; // half a note on someone else
		current = a;
		form = { ...a, offer: { ...(a.offer ?? {}) } };
		errors = {};
		open = true;
	}
	async function openApplicant(id: string) {
		try {
			show(await get<Applicant>(`${rec}/applicants/${id}`));
		} catch (e) {
			toastError(e);
		}
	}
	// A deep link from a file linked to an applicant: `?open={id}`.
	$effect(() => {
		const id = page.url.searchParams.get('open');
		if (id && isAdmin()) untrack(() => openApplicant(id));
	});
	function newApplicant() {
		current = null;
		cvFile = null;
		form = { name: '', email: '', phone: '', job_id: jobFilter || null, stage: settings?.stages[0]?.id ?? '', rating: null, offer: {} } as never;
		errors = {};
		open = true;
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = 'save';
		errors = {};
		try {
			const offer = Object.values(form.offer).some(Boolean) ? form.offer : null;
			const body = { name: form.name, email: form.email, phone: form.phone, message: form.message, job_id: form.job_id || null, stage: form.stage, rating: form.rating ? Number(form.rating) : null, offer };
			const saved = current
				? await put<Applicant>(`${rec}/applicants/${current.id}`, { ...body, updated_at: current.updated_at })
				: await post<Applicant>(`${rec}/applicants`, { ...body, ...(cvFile ? { cv: await dataUrl(cvFile), cv_name: cvFile.name } : {}) });
			show(saved);
			toast(t('rcr.saved'));
			reload();
		} catch (err) {
			const id = current?.id;
			if (id && (await changedMeanwhile(err, async () => show(await get<Applicant>(`${rec}/applicants/${id}`))))) return;
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function downloadCv() {
		if (!current) return;
		try {
			const a = document.createElement('a');
			a.href = URL.createObjectURL(await getBlob(`${rec}/applicants/${current.id}/cv`));
			a.download = current.cv_name || 'cv';
			a.click();
			setTimeout(() => URL.revokeObjectURL(a.href), 1000);
		} catch (e) {
			toastError(e);
		}
	}

	let note = $state('');
	async function addNote() {
		if (!current || !note.trim()) return;
		if (busy) return;
		busy = 'note';
		try {
			show(await post<Applicant>(`${rec}/applicants/${current.id}/notes`, { text: note }));
			note = '';
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	let interview = $state({ at: '', minutes: '45', location: '', interviewers: [] as string[], notify: true });
	let ivErrors = $state<Record<string, string>>({});
	async function schedule(e: SubmitEvent) {
		e.preventDefault();
		if (!current) return;
		busy = 'interview';
		ivErrors = {};
		try {
			const r = await post<Applicant & { emailed?: number }>(`${rec}/applicants/${current.id}/interviews`, { ...interview, minutes: Number(interview.minutes) });
			show(r);
			toast(interview.notify && r.emailed ? t('rcr.interview_sent', { n: r.emailed }) : t('rcr.interview_saved'));
			interview = { at: '', minutes: '45', location: '', interviewers: [], notify: true };
			reload();
		} catch (err) {
			ivErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// Reject, with an optional email; hire into a prefilled employee profile (People); erase on request.
	let rejectOpen = $state(false);
	let reject = $state({ notify: true, message: '' });
	async function doReject(e: SubmitEvent) {
		e.preventDefault();
		if (!current) return;
		if (busy) return;
		busy = 'reject';
		try {
			show(await post<Applicant>(`${rec}/applicants/${current.id}/reject`, reject));
			rejectOpen = false;
			toast(t('rcr.rejected'));
			reload();
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	let hireOpen = $state(false);
	let hire = $state<Partial<Person>>({});
	let hireErrors = $state<Record<string, string>>({});
	// The pay terms, for members who may change pay (docs/PEOPLE.md "Adding an employee").
	const payWrite = $derived(canWrite('payroll'));
	let hirePay = $state(blankPay());
	let hirePartTime = $state(false);
	function startHire() {
		if (!current) return;
		const job = jobs?.find((j) => j.id === current!.job_id);
		hire = { name: current.name, nationality: '', joining_date: current.offer?.start_date || today(), designation: job?.title ?? '', department: job?.department ?? '', custom_fields: {} };
		hirePay = blankPay();
		hirePartTime = job?.contract_type === 'part_time';
		hireErrors = {};
		hireOpen = true;
	}
	async function doHire(e: SubmitEvent) {
		e.preventDefault();
		if (!current) return;
		busy = 'hire';
		hireErrors = {};
		try {
			const r = await post<{ applicant: Applicant; employee: Person }>(`${rec}/applicants/${current.id}/hire`, { ...hire, ...(payWrite ? payBody(hirePay) : {}) });
			hireOpen = false;
			open = false;
			toast(payWrite ? t('rcr.hired') : t('hx.pay_by_payroll'));
			reload();
			goto(`/c/${cid}/people?open=${r.employee.id}`);
		} catch (err) {
			hireErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function erase() {
		if (!current || !(await ask({ title: t('rcr.erase_title'), body: t('rcr.erase_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${rec}/applicants/${current.id}`);
			open = false;
			toast(t('rcr.erased'));
			reload();
		} catch (e) {
			toastError(e);
		}
	}

	// --- Positions ---------------------------------------------------------------------------------------------
	let job = $state<Job>({ title: '', status: 'open' });
	let jobOpen = $state(false);
	let jobErrors = $state<Record<string, string>>({});
	function editJob(j: Job | null) {
		job = j ? { ...j } : { title: '', status: 'open', contract_type: 'full_time' };
		jobErrors = {};
		jobOpen = true;
	}
	async function saveJob(e: SubmitEvent) {
		e.preventDefault();
		busy = 'job';
		jobErrors = {};
		try {
			const { id, ...body } = job;
			const saved = id ? await put<Job>(`${rec}/jobs/${id}`, body) : await post<Job>(`${rec}/jobs`, body);
			jobs = id ? (jobs ?? []).map((x) => (x.id === id ? saved : x)) : [...(jobs ?? []), saved];
			jobOpen = false;
			toast(t('rcr.job_saved'));
		} catch (err) {
			const { id } = job;
			if (id && (await changedMeanwhile(err, async () => ((jobs = await get<Job[]>(`${rec}/jobs`)), editJob(present(jobs as (Job & { id: string })[], id)))))) return;
			jobErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}
	async function deleteJob() {
		if (!job.id || !(await ask({ title: t('rcr.job_delete'), body: t('rcr.job_delete_body'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`${rec}/jobs/${job.id}`);
			jobs = (jobs ?? []).filter((x) => x.id !== job.id);
			jobOpen = false;
		} catch (e) {
			toastError(e);
		}
	}

	// --- Careers page and privacy ------------------------------------------------------------------------------
	async function setCareers(on: boolean) {
		busy = 'careers';
		try {
			careers = on ? await post<Careers>(`${rec}/careers`) : await del<Careers>(`${rec}/careers`);
			toast(on ? t('rcr.careers_published') : t('rcr.careers_offline'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
	async function copyLink() {
		if (!careers?.url) return;
		await navigator.clipboard.writeText(careers.url);
		toast(t('common.copied'));
	}
	let newStage = $state('');
	let setErrors = $state<Record<string, string>>({});
	async function saveSettings(e: SubmitEvent) {
		e.preventDefault();
		if (!settings) return;
		busy = 'settings';
		setErrors = {};
		try {
			settings = await put<PeopleSettings>(`${base}/people/settings`, { ...settings, retention_days: Number(settings.retention_days) });
			toast(t('rcr.settings_saved'));
		} catch (err) {
			setErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}
	function addStage() {
		if (!settings || !newStage.trim()) return;
		settings.stages = [...settings.stages, { id: stageId(newStage, settings.stages.map((s) => s.id)), name: newStage.trim() }];
		newStage = '';
	}
	function moveStage(i: number, step: number) {
		if (!settings) return;
		const list = [...settings.stages];
		[list[i], list[i + step]] = [list[i + step]!, list[i]!];
		settings.stages = list;
	}

	const jobOptions = $derived([{ value: '', label: t('rcr.no_job') }, ...(jobs ?? []).map((j) => ({ value: j.id!, label: j.title }))]);
	const stageOptions = $derived((settings?.stages ?? []).map((s) => ({ value: s.id, label: stageName(s, 'rcr') })));
	const contractOptions = $derived([{ value: '', label: '—' }, ...CONTRACT_TYPES.map((c) => ({ value: c, label: tc('hrct', c) }))]);
	const statusTone = { active: 'info', hired: 'ok', rejected: '' } as const;
</script>

<svelte:head><title>{t('rcr.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('rcr.title')}</h1>
			<p class="muted small">{t('rcr.intro')}</p>
		</div>
		{#if isAdmin() && write}
			{#if tab === 'pipeline'}<button class="btn primary" onclick={newApplicant}><Icon name="plus" size={18} />{t('rcr.new_applicant')}</button>{/if}
			{#if tab === 'jobs'}<button class="btn primary" onclick={() => editJob(null)}><Icon name="plus" size={18} />{t('rcr.new_job')}</button>{/if}
		{/if}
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

		{#if tab === 'pipeline'}
			<div class="row between">
				<div class="filter"><Field id="rec-filter" label={t('rcr.f_job')} bind:value={jobFilter} options={[{ value: '', label: t('rcr.all_jobs') }, ...jobOptions.slice(1)]} /></div>
				<label class="check small"><input type="checkbox" bind:checked={showClosed} />{t('rcr.show_closed', { n: closed.length })}</label>
			</div>
			{#if !applicants || !settings}
				<div class="skeleton" style="height: 240px; margin-top: 16px"></div>
			{:else if !visible.length}
				<section class="card empty"><h3>{t('rcr.empty')}</h3><p>{t('rcr.empty_sub')}</p></section>
			{:else}
				<div class="board" role="list" aria-label={t('rcr.tab_pipeline')}>
					{#each settings.stages as s (s.id)}
						{@const list = columns.get(s.id) ?? []}
						<section class="column" role="listitem" aria-labelledby="col-{s.id}">
							<header><h2 id="col-{s.id}" class="strong">{stageName(s, 'rcr')}</h2><span class="small muted">{list.length}</span></header>
							<ul class="cards">
								{#each list as a (a.id)}
									<li>
										<button type="button" class="applicant" onclick={() => openApplicant(a.id)}>
											<span class="strong">{a.name}</span>
											{#if a.job_id}<span class="small muted">{jobTitle(a.job_id)}</span>{/if}
											{#if a.rating}<span class="stars" aria-label={t('rcr.rating_n', { n: a.rating })}>{stars(a.rating)}</span>{/if}
											{#if a.next_interview}<span class="small"><Icon name="clock" size={14} /> {dateTime(a.next_interview)}</span>{/if}
										</button>
									</li>
								{/each}
							</ul>
						</section>
					{/each}
				</div>
				{#if showClosed && closed.length}
					<section class="card flush" style="margin-top: 16px">
						<ul class="list">
							{#each closed as a (a.id)}
								<li>
									<button type="button" class="list-item item" onclick={() => openApplicant(a.id)}>
										<span class="grow stack tight"><span class="strong">{a.name}</span><span class="small muted">{jobTitle(a.job_id)}{#if a.decided_at}{' · '}{date(a.decided_at)}{/if}</span></span>
										<span class="badge {statusTone[a.status]}">{tc('rcrst', a.status)}</span>
									</button>
								</li>
							{/each}
						</ul>
					</section>
				{/if}
			{/if}
		{:else if tab === 'jobs'}
			<section class="card flush" aria-live="polite">
				{#if !jobs}
					<div class="stack pad"><div class="skeleton" style="height: 48px"></div></div>
				{:else if !jobs.length}
					<div class="empty"><h3>{t('rcr.jobs_empty')}</h3><p>{t('rcr.jobs_empty_sub')}</p></div>
				{:else}
					<ul class="list">
						{#each jobs as j (j.id)}
							{@const n = (applicants ?? []).filter((a) => a.job_id === j.id && a.status === 'active').length}
							<li>
								<button type="button" class="list-item item" onclick={() => editJob(j)}>
									<span class="grow stack tight"><span class="strong">{j.title}</span><span class="small muted">{[j.department, j.location, j.contract_type ? tc('hrct', j.contract_type) : ''].filter(Boolean).join(' · ')}</span></span>
									<span class="stack tight end"><span class="badge {j.status === 'open' ? 'ok' : ''}">{tc('rcrjob', j.status)}</span><span class="small muted">{t('rcr.applicants_n', { n })}</span></span>
									<Icon name="chevron" size={18} />
								</button>
							</li>
						{/each}
					</ul>
				{/if}
			</section>
		{:else}
			<div class="stack">
				<section class="card stack">
					<h2 class="section-title">{t('rcr.careers_title')}</h2>
					<p class="small muted">{t('rcr.careers_intro')}</p>
					{#if !careers}
						<div class="skeleton" style="height: 60px"></div>
					{:else if careers.enabled && careers.active}
						<div class="row">
							<input class="grow mono" readonly value={careers.url} aria-label={t('rcr.careers_link')} dir="ltr" />
							<button type="button" class="btn" onclick={copyLink}><Icon name="copy" size={18} />{t('common.copy')}</button>
							<a class="btn ghost" href={careers.url} target="_blank" rel="noopener">{t('rcr.open')}</a>
						</div>
						<p class="small muted">{t('rcr.careers_live', { n: (jobs ?? []).filter((j) => j.status === 'open').length })}</p>
						{#if write}<div class="row end"><button class="btn ghost danger" onclick={() => setCareers(false)} disabled={!!busy}>{t('rcr.unpublish')}</button></div>{/if}
					{:else if write}
						<div class="row end"><button class="btn primary" onclick={() => setCareers(true)} disabled={!!busy}><Icon name="globe" size={18} />{careers.enabled ? t('rcr.republish') : t('rcr.publish')}</button></div>
					{/if}
				</section>
				<form class="card stack" onsubmit={saveSettings} novalidate>
					{#if settings}
						<h2 class="section-title">{t('rcr.privacy_title')}</h2>
						<div class="grid c2">
							<Field id="rec-retention" label={t('rcr.f_retention')} type="number" min="30" max="1095" bind:value={settings.retention_days} hint={t('rcr.f_retention_hint')} error={setErrors.retention_days} />
						</div>
						<p class="small muted">{t('rcr.privacy_hint')}</p>
						<h2 class="section-title">{t('rcr.stages_title')}</h2>
						<ol class="list stages">
							{#each settings.stages as s, i (s.id)}
								<li class="row">
									<span class="muted num">{i + 1}</span>
									<input class="grow" aria-label={t('rcr.stage_name')} value={stageName(s, 'rcr')} onchange={(e) => (s.name = e.currentTarget.value)} />
									<button type="button" class="btn sm ghost icon" aria-label={t('rcr.move_up')} disabled={i === 0} onclick={() => moveStage(i, -1)}>↑</button>
									<button type="button" class="btn sm ghost icon" aria-label={t('rcr.move_down')} disabled={i === settings.stages.length - 1} onclick={() => moveStage(i, 1)}>↓</button>
									<button type="button" class="btn sm ghost icon" aria-label={t('common.delete')} disabled={settings.stages.length <= 2} onclick={() => settings && (settings.stages = settings.stages.filter((x) => x.id !== s.id))}><Icon name="x" size={16} /></button>
								</li>
							{/each}
						</ol>
						{#if setErrors.stages}<span class="err" role="alert">{tc('v', setErrors.stages)}</span>{/if}
						<div class="row add-row">
							<input class="grow" placeholder={t('rcr.new_stage')} aria-label={t('rcr.new_stage')} bind:value={newStage} onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), addStage())} />
							<button type="button" class="btn sm" onclick={addStage}>{t('hr.add')}</button>
						</div>
						<p class="small muted">{t('rcr.stages_hint')}</p>
						{#if write}<div class="row end"><button class="btn primary" type="submit" disabled={!!busy}>{t('common.save')}</button></div>{/if}
					{:else}
						<div class="skeleton" style="height: 160px"></div>
					{/if}
				</form>
			</div>
		{/if}
	{/if}
</div>

<Modal bind:open title={current ? current.name : t('rcr.new_applicant')} wide>
	<div class="stack">
		{#if current}
			<div class="row between">
				<span class="row"><span class="badge {statusTone[current.status]}">{tc('rcrst', current.status)}</span><span class="small muted">{tc('rcrsrc', current.source)} · {date(current.created_at)}</span></span>
				{#if current.has_cv}<button type="button" class="btn sm" onclick={downloadCv}><Icon name="download" size={16} />{t('rcr.cv')}</button>{/if}
			</div>
			{#if current.message}<blockquote class="message">{current.message}</blockquote>{/if}
			{#if current.consent_at}<p class="small muted">{t('rcr.consent_at', { date: dateTime(current.consent_at) })}</p>{/if}
		{/if}
		<form class="stack" onsubmit={save} novalidate>
			<div class="grid c2">
				<Field id="ap-name" label={t('rcr.f_name')} bind:value={form.name} error={errors.name} />
				<Field id="ap-email" label={t('rcr.f_email')} type="email" bind:value={form.email} optional dir="ltr" error={errors.email} />
				<Field id="ap-phone" label={t('rcr.f_phone')} type="tel" bind:value={form.phone} optional dir="ltr" error={errors.phone} />
				<Field id="ap-job" label={t('rcr.f_job')} bind:value={form.job_id} options={jobOptions} error={errors.job_id} />
				<Field id="ap-stage" label={t('rcr.f_stage')} bind:value={form.stage} options={stageOptions} error={errors.stage} />
				<Field id="ap-rating" label={t('rcr.f_rating')} bind:value={form.rating} options={[{ value: '', label: '—' }, ...[1, 2, 3, 4, 5].map((n) => ({ value: n, label: stars(n) }))]} error={errors.rating} />
			</div>
			<span class="section-title">{t('rcr.offer')}</span>
			<div class="grid c3">
				<Field id="ap-start" label={t('rcr.f_start')} type="date" bind:value={form.offer.start_date} optional error={errors['offer.start_date']} />
				<Field id="ap-salary" label={t('rcr.f_salary')} bind:value={form.offer.salary} optional inputmode="decimal" dir="ltr" error={errors['offer.salary']} />
				<Field id="ap-onote" field="offer.note" label={t('rcr.f_offer_note')} bind:value={form.offer.note} optional error={errors['offer.note']} />
			</div>
			{#if !current}
				<label class="stack tight small" for="ap-cv">
					<span>{t('rcr.cv')} <span class="muted">({t('common.optional')})</span></span>
					<input id="ap-cv" type="file" accept="application/pdf,image/png,image/jpeg" onchange={(e) => (cvFile = (e.currentTarget as HTMLInputElement).files?.[0] ?? null)} />
					{#if errors.cv}<span class="err" role="alert">{tc('v', errors.cv)}</span>{/if}
				</label>
			{/if}
			{#if write && (!current || current.status === 'active')}<div class="row end"><button class="btn primary" type="submit" disabled={!!busy}>{t('common.save')}</button></div>{/if}
		</form>

		{#if current}
			<section class="stack tight">
				<span class="section-title">{t('rcr.interviews')}</span>
				<ul class="list">
					{#each current.interviews ?? [] as iv, i (i)}
						<li class="row between small">
							<span><Icon name="clock" size={14} /> {dateTime(iv.at)} · {t('rcr.minutes', { n: iv.minutes })}{#if iv.location}{' · '}{iv.location}{/if}</span>
							<span class="muted">{iv.interviewers.map((u) => members.find((m) => m.user_id === u)?.name ?? '').filter(Boolean).join(', ')}</span>
						</li>
					{:else}
						<li class="small muted">{t('rcr.no_interviews')}</li>
					{/each}
				</ul>
				{#if write && current.status === 'active'}
					<form class="card inset stack" onsubmit={schedule} novalidate>
						<div class="grid c3">
							<Field id="iv-at" label={t('rcr.f_when')} type="datetime-local" bind:value={interview.at} hint={t('rcr.f_when_hint')} error={ivErrors.at} />
							<Field id="iv-min" label={t('rcr.f_minutes')} type="number" min="5" max="480" bind:value={interview.minutes} error={ivErrors.minutes} />
							<Field id="iv-loc" label={t('rcr.f_location')} bind:value={interview.location} optional error={ivErrors.location} />
						</div>
						<fieldset class="stack tight">
							<legend class="small">{t('rcr.f_interviewers')}</legend>
							<div class="row">
								{#each members.filter((m) => m.role !== 'employee' && m.role !== 'cashier') as m (m.user_id)}
									<label class="check small chip"><input type="checkbox" value={m.user_id} bind:group={interview.interviewers} />{m.name}</label>
								{/each}
							</div>
							{#if ivErrors.interviewers}<span class="err" role="alert">{tc('v', ivErrors.interviewers)}</span>{/if}
						</fieldset>
						<div class="row between">
							<label class="check small"><input type="checkbox" bind:checked={interview.notify} />{t('rcr.notify_interview')}</label>
							<button class="btn" type="submit" disabled={!!busy}><Icon name="send" size={18} />{t('rcr.schedule')}</button>
						</div>
					</form>
				{/if}
			</section>

			<section class="stack tight">
				<span class="section-title">{t('rcr.notes')}</span>
				<ul class="list">
					{#each current.notes ?? [] as n, i (i)}
						<li class="stack tight note"><span class="small muted">{n.by} · {dateTime(n.at)}</span><span class="pre">{n.text}</span></li>
					{:else}
						<li class="small muted">{t('rcr.no_notes')}</li>
					{/each}
				</ul>
				{#if write}
					<div class="row add-row">
						<input class="grow" placeholder={t('rcr.add_note')} aria-label={t('rcr.add_note')} bind:value={note} onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), addNote())} />
						<button type="button" class="btn sm" disabled={!!busy} onclick={addNote}>{t('hr.add')}</button>
					</div>
				{/if}
			</section>

			<LinkedFiles {cid} kind="applicant" id={current.id} />

			{#if write}
				<div class="row between">
					<button type="button" class="btn ghost danger" onclick={erase}><Icon name="trash" size={18} />{t('rcr.erase')}</button>
					{#if current.status === 'active'}
						<span class="row">
							<button type="button" class="btn" onclick={() => ((reject = { notify: !!current?.email, message: '' }), (rejectOpen = true))}>{t('rcr.reject')}</button>
							<button type="button" class="btn primary" onclick={startHire}><Icon name="check" size={18} />{t('rcr.hire')}</button>
						</span>
					{:else if current.employee_id}
						<a class="btn" href="/c/{cid}/people?open={current.employee_id}"><Icon name="user" size={18} />{t('rcr.open_profile')}</a>
					{/if}
				</div>
			{/if}
		{/if}
	</div>
</Modal>

<Modal bind:open={rejectOpen} title={t('rcr.reject_title')}>
	<form class="stack" onsubmit={doReject}>
		<label class="check"><input type="checkbox" bind:checked={reject.notify} disabled={!current?.email} />{t('rcr.notify_reject')}</label>
		{#if reject.notify}<Field id="rej-msg" label={t('rcr.f_reject_message')} type="textarea" bind:value={reject.message} optional hint={t('rcr.f_reject_message_hint')} />{/if}
		<p class="small muted">{t('rcr.reject_hint', { n: settings?.retention_days ?? 180 })}</p>
		<div class="row end"><button type="button" class="btn" onclick={() => (rejectOpen = false)}>{t('common.cancel')}</button><button class="btn primary" type="submit" disabled={!!busy}>{t('rcr.reject')}</button></div>
	</form>
</Modal>

<Modal bind:open={hireOpen} title={t('rcr.hire_title')}>
	<form class="stack" onsubmit={doHire} novalidate>
		<p class="small muted">{payWrite ? t('hx.hire_hint_pay') : t('rcr.hire_hint')}</p>
		<div class="grid c2">
			<Field id="hire-name" label={t('hr.f_name')} bind:value={hire.name} error={hireErrors.name} />
			<CountrySelect id="hire-nat" label={t('hr.f_nationality')} bind:value={hire.nationality} error={hireErrors.nationality} />
			<Field id="hire-title" field="designation" label={t('hr.f_designation')} bind:value={hire.designation} optional error={hireErrors.designation} />
			<Field id="hire-dept" field="department" label={t('hr.f_department')} bind:value={hire.department} optional error={hireErrors.department} />
			<Field id="hire-join" label={t('hr.f_joining')} type="date" bind:value={hire.joining_date} error={hireErrors.joining_date} />
		</div>
		<CustomFields {cid} record="employee" bind:values={hire.custom_fields} errors={hireErrors} fresh idp="hire-cf" />
		{#if payWrite}
			<span class="section-title">{t('hx.pay_step')}</span>
			<PayTerms bind:terms={hirePay} errors={hireErrors} partTime={hirePartTime} offer={current?.offer?.salary ?? null} idp="hire-pay" />
		{/if}
		<div class="row end"><button type="button" class="btn" onclick={() => (hireOpen = false)}>{t('common.cancel')}</button><button class="btn primary" type="submit" disabled={!!busy}>{t('rcr.hire')}</button></div>
	</form>
</Modal>

<Modal bind:open={jobOpen} title={job.id ? t('rcr.edit_job') : t('rcr.new_job')} wide>
	<form class="stack" onsubmit={saveJob} novalidate>
		<div class="grid c2">
			<Field id="job-title" label={t('rcr.f_title')} bind:value={job.title} error={jobErrors.title} />
			<Field id="job-status" label={t('rcr.f_status')} bind:value={job.status} options={['draft', 'open', 'closed'].map((s) => ({ value: s, label: tc('rcrjob', s) }))} hint={t('rcr.f_status_hint')} error={jobErrors.status} />
			<Field id="job-dept" field="department" label={t('hr.f_department')} bind:value={job.department} optional error={jobErrors.department} />
			<Field id="job-loc" label={t('rcr.f_location')} bind:value={job.location} optional error={jobErrors.location} />
			<Field id="job-type" label={t('hr.f_contract_type')} bind:value={job.contract_type} options={contractOptions} error={jobErrors.contract_type} />
		</div>
		<Field id="job-desc" label={t('rcr.f_description')} type="textarea" rows={6} bind:value={job.description} optional error={jobErrors.description} />
		<div class="row between">
			{#if job.id}<button type="button" class="btn ghost danger" onclick={deleteJob}><Icon name="trash" size={18} />{t('common.delete')}</button>{:else}<span></span>{/if}
			<span class="row"><button type="button" class="btn" onclick={() => (jobOpen = false)}>{t('common.cancel')}</button><button class="btn primary" type="submit" disabled={!!busy || !write}>{t('common.save')}</button></span>
		</div>
	</form>
</Modal>

<style>
	.pad {
		padding: var(--s2);
	}
	.filter {
		min-width: 220px;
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
	.board {
		display: grid;
		grid-auto-flow: column;
		grid-auto-columns: minmax(220px, 1fr);
		gap: var(--s2);
		overflow-x: auto;
		padding-block-end: var(--s1);
		scroll-snap-type: x mandatory;
		margin-block-start: var(--s2);
	}
	.column {
		display: flex;
		flex-direction: column;
		gap: var(--s1);
		min-height: 180px;
		padding: var(--s1);
		border-radius: var(--radius);
		background: var(--surface-2);
		scroll-snap-align: start;
	}
	.column header {
		display: flex;
		justify-content: space-between;
		align-items: baseline;
		padding: var(--s1);
		border-block-start: 3px solid var(--border-strong);
	}
	.column h2 {
		font-size: 1rem;
		margin: 0;
	}
	.cards {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--s1);
	}
	.applicant {
		display: flex;
		flex-direction: column;
		gap: 4px;
		width: 100%;
		padding: var(--s2);
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		background: var(--surface);
		color: inherit;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.applicant:hover,
	.applicant:focus-visible {
		border-color: var(--accent);
	}
	.stars {
		color: var(--warn, #b7791f);
		letter-spacing: 1px;
	}
	.message {
		margin: 0;
		padding: var(--s2);
		border-inline-start: 3px solid var(--border-strong);
		background: var(--surface-2);
		border-radius: var(--radius-sm);
		white-space: pre-wrap;
	}
	.inset {
		background: none;
		border: 1px solid var(--border);
		box-shadow: none;
	}
	.chip {
		padding-inline: 10px;
		border: 1px solid var(--border);
		border-radius: 999px;
	}
	.pre {
		white-space: pre-wrap;
	}
	.note {
		padding-block: var(--s1);
	}
	.stages li,
	.add-row {
		flex-wrap: nowrap;
	}
	.stages li {
		padding-block: 6px;
		gap: var(--s1);
	}
	.stages input,
	.add-row input {
		min-width: 0;
	}
	.stages .num {
		width: 1.5em;
		text-align: center;
	}
</style>
