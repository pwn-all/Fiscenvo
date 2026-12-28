<script lang="ts">
	// Employee self-service (docs/PEOPLE.md): the member's own HR record, linked to their login by HR. They
	// update their contacts and upload renewed documents, which HR approves; they never see anyone else.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { downloadBlob, getBlob, get, post, put, ApiError } from '#lib/api.ts';
	import { errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, monthLabel } from '#lib/format.ts';
	import { dataUrl } from '#lib/crm.ts';
	import { expiryTone, KINDS, type Contact, type Doc, type Person } from '#lib/people.ts';
	import Field from '#lib/components/Field.svelte';
	import Picker from '#lib/components/Picker.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/people/me`);
	let me = $state<Person | null>(null);
	let status = $state<'loading' | 'ready' | 'none' | 'error'>('loading');
	let error = $state('');
	let contact = $state<Contact>({});
	let errors = $state<Record<string, string>>({});
	let busy = $state('');

	async function load() {
		try {
			me = await get<Person>(base);
			contact = { ...me.personal };
			status = 'ready';
		} catch (e) {
			if (e instanceof ApiError && e.error === 'no_profile') status = 'none';
			else ((error = errorText(e)), (status = 'error'));
		}
	}
	$effect(() => {
		cid;
		untrack(load);
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = 'save';
		errors = {};
		try {
			me = await put<Person>(base, { ...contact, updated_at: me?.updated_at });
			toast(t('hr.me_saved'));
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
			if (err instanceof ApiError && err.error === 'employee_changed') await load(); // what is saved now
		} finally {
			busy = '';
		}
	}

	const blank = () => ({ kind: 'residence_visa', number: '', issued_on: '', expires_on: '', file: null as File | null });
	let doc = $state(blank());
	let docErrors = $state<Record<string, string>>({});
	let fileInput = $state<HTMLInputElement>();
	async function upload(e: SubmitEvent) {
		e.preventDefault();
		busy = 'doc';
		docErrors = {};
		try {
			const { file, ...rest } = doc;
			await post<Doc>(`${base}/documents`, { ...rest, ...(file ? { file: await dataUrl(file), filename: file.name } : {}) });
			doc = blank();
			if (fileInput) fileInput.value = '';
			toast(t('hr.me_uploaded'));
			await load();
		} catch (err) {
			docErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function view(d: Doc) {
		try {
			const url = URL.createObjectURL(await getBlob(`${base}/documents/${d.id}/file`));
			window.open(url, '_blank', 'noopener');
			setTimeout(() => URL.revokeObjectURL(url), 60_000);
		} catch (e) {
			toastError(e);
		}
	}
	const shown = $derived((me?.documents ?? []).filter((d) => d.status !== 'replaced'));

	// Payslips and certificates (docs/PEOPLE.md "Self-service"): their own only.
	async function download(path: string, name: string) {
		try {
			downloadBlob(await getBlob(`${base}/${path}`), name);
		} catch (e) {
			toastError(e);
		}
	}
	let ask = $state({ kind: 'salary', addressee: '' });
	let askErrors = $state<Record<string, string>>({});
	async function requestCertificate(e: SubmitEvent) {
		e.preventDefault();
		busy = 'cert';
		askErrors = {};
		try {
			await post(`${base}/certificates`, { kind: ask.kind, addressee: ask.addressee.trim() || null });
			ask = { kind: 'salary', addressee: '' };
			toast(t('hx.requested'));
			await load();
		} catch (err) {
			askErrors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}
	const certTone = { requested: 'info', issued: 'ok', rejected: 'danger' } as const;
</script>

<svelte:head><title>{t('hr.me_title')} · {t('app.name')}</title></svelte:head>

<div class="page narrow">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('hr.me_title')}</h1>
			<p class="muted small">{t('hr.me_intro')}</p>
		</div>
	</div>

	{#if status === 'loading'}
		<div class="skeleton" style="height: 240px"></div>
	{:else if status === 'none'}
		<section class="card empty"><h3>{t('hr.me_none')}</h3><p>{t('hr.me_none_sub')}</p></section>
	{:else if status === 'error'}
		<div class="alert danger" role="alert">{error}</div>
	{:else if me}
		<div class="stack">
			<section class="card stack">
				<div class="row">
					<span class="avatar" aria-hidden="true">{me.name.slice(0, 1).toUpperCase()}</span>
					<div class="stack tight grow">
						<span class="strong">{me.name}</span>
						<span class="small muted">{[me.designation, me.department].filter(Boolean).join(' · ')}</span>
					</div>
				</div>
				<dl class="facts">
					{#if me.manager_name}<dt>{t('hr.f_manager')}</dt><dd>{me.manager_name}</dd>{/if}
					<dt>{t('hr.f_joining')}</dt><dd>{date(me.joining_date)}</dd>
					{#if me.contract_type}<dt>{t('hr.f_contract_type')}</dt><dd>{tc('hrct', me.contract_type)}</dd>{/if}
					{#if me.probation_end}<dt>{t('hr.f_probation_end')}</dt><dd>{date(me.probation_end)}</dd>{/if}
					{#if me.notice_days}<dt>{t('hr.f_notice_days')}</dt><dd>{me.notice_days}</dd>{/if}
					{#if me.work_email}<dt>{t('hr.f_work_email')}</dt><dd dir="ltr">{me.work_email}</dd>{/if}
				</dl>
				<p class="small muted">{t('hr.me_hr_fields')}</p>
			</section>

			<section class="card stack" aria-labelledby="me-slips">
				<h2 id="me-slips" class="section-title">{t('hx.my_payslips')}</h2>
				<ul class="list">
					{#each me.payslips ?? [] as p (p.run_id)}
						<li class="row doc">
							<span class="grow stack tight">
								<span class="strong">{p.kind === 'settlement' ? t('stl.title') : `${monthLabel(p.month)} ${p.month.slice(0, 4)}`}</span>
								<span class="small muted">{t('prl.net')}: {money(p.net)}{#if p.paid_on}{' · '}{t('prl.paid_on', { date: date(p.paid_on) })}{/if}</span>
							</span>
							<button type="button" class="btn sm ghost" onclick={() => download(`payslips/${p.run_id}`, `payslip-${p.month}.pdf`)} aria-label="{t('hx.payslip')} · {p.month}"><Icon name="download" size={16} />{t('hx.payslip')}</button>
						</li>
					{:else}
						<li class="small muted">{t('hx.no_payslips')}</li>
					{/each}
				</ul>
			</section>

			<section class="card stack" aria-labelledby="me-certs">
				<h2 id="me-certs" class="section-title">{t('hx.my_certificates')}</h2>
				{#if me.certificates?.length}
					<ul class="list">
						{#each me.certificates as c (c.id)}
							<li class="row doc">
								<span class="grow stack tight">
									<span class="strong">{t(`hx.cert_${c.kind}`)}{#if c.number}{' · '}<span class="mono">{c.kind === 'salary' ? 'SAL' : 'EXP'}-{String(c.number).padStart(4, '0')}</span>{/if}</span>
									<span class="small muted">{#if c.addressee}<bdi>{t('hx.to', { name: c.addressee })}</bdi>{' · '}{/if}<bdi>{date(c.issued_at ?? c.requested_at ?? '')}</bdi>{#if c.status === 'rejected' && c.note}{' · '}{c.note}{/if}</span>
								</span>
								<span class="badge {certTone[c.status]}">{t(`hx.cert_status_${c.status}`)}</span>
								{#if c.status === 'issued' && c.downloadable}<button type="button" class="btn sm ghost" onclick={() => download(`certificates/${c.id}`, `${c.kind}-certificate.pdf`)} aria-label={t('hx.download_certificate')}><Icon name="download" size={16} /></button>{/if}
							</li>
						{/each}
					</ul>
				{/if}
				<form class="card inset stack" onsubmit={requestCertificate} novalidate>
					<span class="section-title">{t('hx.request')}</span>
					<div class="grid c2">
						<Picker id="me-cert-kind" label={t('hx.cert_kind')} value={ask.kind} options={[{ value: 'salary', label: t('hx.cert_salary') }, { value: 'experience', label: t('hx.cert_experience') }]} onchange={(v) => (ask.kind = v)} />
						<Field id="me-cert-to" label={t('hx.addressee')} bind:value={ask.addressee} optional hint={t('hx.addressee_hint')} error={askErrors.addressee} />
					</div>
					<p class="small muted">{t('hx.request_hint')}</p>
					<div class="row end"><button class="btn" type="submit" disabled={!!busy}><Icon name="send" size={18} />{t('hx.request_send')}</button></div>
				</form>
			</section>

			<form class="card stack" onsubmit={save} novalidate>
				<h2 class="section-title">{t('hr.sec_my_contacts')}</h2>
				<div class="grid c2">
					<Field id="me-email" label={t('hr.f_personal_email')} type="email" bind:value={contact.email} optional dir="ltr" error={errors.email} />
					<Field id="me-phone" label={t('hr.f_personal_phone')} type="tel" bind:value={contact.phone} optional dir="ltr" error={errors.phone} />
					<Field id="me-addr" label={t('hr.f_address')} bind:value={contact.address} optional error={errors.address} />
					<Field id="me-ename" label={t('hr.f_emergency_name')} bind:value={contact.emergency_name} optional error={errors.emergency_name} />
					<Field id="me-erel" label={t('hr.f_emergency_relation')} bind:value={contact.emergency_relation} optional error={errors.emergency_relation} />
					<Field id="me-ephone" label={t('hr.f_emergency_phone')} type="tel" bind:value={contact.emergency_phone} optional dir="ltr" error={errors.emergency_phone} />
				</div>
				<div class="row end"><button class="btn primary" type="submit" disabled={!!busy}>{t('common.save')}</button></div>
			</form>

			<section class="card stack">
				<h2 class="section-title">{t('hr.sec_my_documents')}</h2>
				<ul class="list">
					{#each shown as d (d.id)}
						<li class="row doc">
							<span class="grow stack tight">
								<span class="strong">{tc('hrdoc', d.kind)}</span>
								<span class="small muted">{#if d.number}<span dir="ltr">{d.number}</span>{' · '}{/if}{d.expires_on ? t('hr.expires', { date: date(d.expires_on) }) : t('hr.no_expiry')}{#if d.status === 'rejected' && d.note}{' · '}{d.note}{/if}</span>
							</span>
							{#if d.status === 'current'}<span class="badge {expiryTone(d.days_left)}">{d.days_left === null || d.days_left > 60 ? tc('hrst', d.status) : d.days_left < 0 ? t('hr.expired') : t('hr.days_left', { n: d.days_left })}</span>{:else}<span class="badge {d.status === 'pending' ? 'info' : 'danger'}">{tc('hrst', d.status)}</span>{/if}
							{#if d.has_file}<button type="button" class="btn sm ghost" onclick={() => view(d)} aria-label={t('hr.view_file')}><Icon name="file" size={16} /></button>{/if}
						</li>
					{:else}
						<li class="small muted">{t('hr.no_documents')}</li>
					{/each}
				</ul>
				<form class="card inset stack" onsubmit={upload} novalidate>
					<span class="section-title">{t('hr.me_upload')}</span>
					<div class="grid c2">
						<Field id="me-kind" label={t('hr.f_kind')} bind:value={doc.kind} options={KINDS.map((k) => ({ value: k, label: tc('hrdoc', k) }))} error={docErrors.kind} />
						<Field id="me-number" label={t('hr.f_number')} bind:value={doc.number} optional dir="ltr" error={docErrors.number} />
						<Field id="me-issued" label={t('hr.f_issued')} type="date" bind:value={doc.issued_on} optional error={docErrors.issued_on} />
						<Field id="me-expires" label={t('hr.f_expires')} type="date" bind:value={doc.expires_on} optional error={docErrors.expires_on} />
					</div>
					<label class="stack tight small" for="me-file">
						<span>{t('hr.f_file')}</span>
						<input id="me-file" bind:this={fileInput} type="file" accept="application/pdf,image/png,image/jpeg,image/webp" onchange={(e) => (doc.file = (e.currentTarget as HTMLInputElement).files?.[0] ?? null)} />
						{#if docErrors.file}<span class="err" role="alert">{tc('v', docErrors.file)}</span>{/if}
					</label>
					<p class="small muted">{t('hr.me_upload_hint')}</p>
					<div class="row end"><button class="btn" type="submit" disabled={!!busy || !doc.file}><Icon name="upload" size={18} />{t('hr.me_send')}</button></div>
				</form>
			</section>
		</div>
	{/if}
</div>

<style>
	.avatar {
		display: grid;
		place-items: center;
		width: 52px;
		height: 52px;
		flex: none;
		border-radius: 16px;
		background: var(--surface-2);
		font-weight: 600;
		font-size: 1.2rem;
	}
	.facts {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 6px var(--s2);
		margin: 0;
	}
	.facts dt {
		color: var(--muted);
	}
	.facts dd {
		margin: 0;
	}
	.doc {
		padding-block: var(--s1);
	}
	.inset {
		background: none;
		border: 1px solid var(--border);
		box-shadow: none;
	}
</style>
