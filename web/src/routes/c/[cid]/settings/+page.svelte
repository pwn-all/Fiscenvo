<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { del, forgetLogo, get, logoUrl, post, put } from '#lib/api.ts';
	import { logout } from '#lib/auth.ts';
	import { emptyProfile, normalizeProfile, profileErrors, validateStep } from '#lib/profile.ts';
	import { app, errorText, fieldErrors, isAdmin, isEmployee, level, loadMe, residency, toast, toastError } from '#lib/state.svelte.ts';
	import { applyLocale, i18n, intlLocale, LOCALES, t, tc, type Locale } from '#lib/i18n/index.svelte.ts';
	import { dateTime, isolated, today } from '#lib/format.ts';
	import { clean, isDate, length } from '#lib/validators.ts';
	import { type Company, type CompanyProfile, type FilingProvider, type Session, type TaxSettings } from '#lib/types.ts';
	import { filingInstalled, type FilingPlugin } from '#lib/plugins.ts';
	import Field from '#lib/components/Field.svelte';
	import CodeInput from '#lib/components/CodeInput.svelte';
	import { setTheme, ui } from '#lib/theme.svelte.ts';
	import { THEME_CHOICES } from '#lib/theme.ts';
	import StepLegal from '#lib/components/StepLegal.svelte';
	import StepTax from '#lib/components/StepTax.svelte';
	import VatGroupGrant from '#lib/components/VatGroupGrant.svelte';
	import StepAddress from '#lib/components/StepAddress.svelte';
	import StepBranding from '#lib/components/StepBranding.svelte';
	import { useDirhamSign } from '#lib/format.ts';
	import LogoPicker from '#lib/components/LogoPicker.svelte';
	import PasswordMeter from '#lib/components/PasswordMeter.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import ImportExport from '#lib/components/ImportExport.svelte';
	import PasskeysCard from '#lib/components/PasskeysCard.svelte';
	import Integrations from '#lib/components/Integrations.svelte';
	import Webhooks from '#lib/components/Webhooks.svelte';
	import CtProfileCard from '#lib/components/CtProfileCard.svelte';
	import ParticipationsCard from '#lib/components/ParticipationsCard.svelte';
	import VatRecoverySettings from '#lib/components/VatRecoverySettings.svelte';
	import VerificationPolicy from '#lib/components/VerificationPolicy.svelte';
	import PublicHolidays from '#lib/components/PublicHolidays.svelte';
	import AiSetup from '#lib/components/AiSetup.svelte';
	import Pager from '#lib/components/Pager.svelte';
	import SecurityEvents from '#lib/components/SecurityEvents.svelte';
	import { paginate } from '#lib/paging.ts';
	import { seesAll } from '#lib/access.ts';
	import { settingsTabs, type Tab } from '#lib/settings.ts';

	import SmtpSettings from '#lib/components/SmtpSettings.svelte';
	import AgentSettings from '#lib/components/AgentSettings.svelte';
	import MailboxSettings from '#lib/components/MailboxSettings.svelte';
	import ReportPacks from '#lib/components/ReportPacks.svelte';
	import PluginsSettings from '#lib/components/PluginsSettings.svelte';
	import History from '#lib/components/History.svelte';
	import PhoneSettings from '#lib/components/PhoneSettings.svelte';
	import MessengerBots from '#lib/components/MessengerBots.svelte';
	import MigrationApps from '#lib/components/MigrationApps.svelte';
	import BridgeSettings from '#lib/components/BridgeSettings.svelte';
	import FxSettings from '#lib/components/FxSettings.svelte';
	import EinvoicingSetup from '#lib/components/EinvoicingSetup.svelte';
	import PaymentsSetup from '#lib/components/PaymentsSetup.svelte';
	import DirectDebitSettings from '#lib/components/DirectDebitSettings.svelte';
	import LocalAccess from '#lib/components/LocalAccess.svelte';
	import CustomFieldsSettings from '#lib/components/CustomFieldsSettings.svelte';
	import AutomationRules from '#lib/components/AutomationRules.svelte';
	import ReceivablesSettings from '#lib/components/ReceivablesSettings.svelte';
	import ScreeningSettings from '#lib/components/ScreeningSettings.svelte';
	import UaepassSettings from '#lib/components/UaepassSettings.svelte';

	type Build = { version: string; commit: string; built: string; official: boolean; binary_sha256: string | null };
	const cid = $derived(page.params.cid!);
	// Company settings need the settings area (docs/SECURITY-MODEL.md "Access per area"); the tax tab, the tax area.
	const manage = $derived(isAdmin() && level('settings') === 'full');
	const manageTax = $derived(isAdmin() && level('tax') === 'full');
	// Management packs span every area, as custom reports do.
	const managePacks = $derived(manage && seesAll(level, true));
	// An employee, or a member without the settings area, has only their own security settings and preferences here.
	const personal = isEmployee() || level('settings') === 'none';
	const asked = page.url.searchParams.get('tab') as Tab | null;
	let tab = $state<Tab>(personal ? (asked === 'preferences' ? 'preferences' : 'security') : asked && (asked !== 'tax' || level('tax') !== 'none') ? asked : 'company');
	let tabBar = $state<HTMLElement>();
	// The bar scrolls sideways on narrow screens: keep the open tab in sight.
	$effect(() => {
		void tab;
		requestAnimationFrame(() => tabBar?.querySelector('[aria-selected="true"]')?.scrollIntoView({ inline: 'nearest', block: 'nearest' }));
	});

	// Company profile ------------------------------------------------------------------
	let profile = $state<CompanyProfile>({ ...emptyProfile(), ...structuredClone($state.snapshot(app.company?.profile) ?? {}) });
	let profileVersion = app.company?.profile_version;
	let profileErrs = $state<Record<string, string>>({});
	let savingProfile = $state(false);
	let logoPreview = $state<string | null>(null);

	onMount(async () => {
		// Deep links such as the licence reminder (#co-licence_expiry) land on the field, ready to edit.
		const target = location.hash.length > 1 ? document.getElementById(decodeURIComponent(location.hash.slice(1))) : null;
		if (target) requestAnimationFrame(() => (target.scrollIntoView({ block: 'center' }), target.focus()));
		if (app.me?.companies.find((c) => c.id === cid)?.has_logo) logoPreview = await logoUrl(cid);
	});

	async function saveProfile(e: SubmitEvent) {
		e.preventDefault();
		profileErrs = {};
		for (const s of [1, 2, 3, 4]) Object.assign(profileErrs, validateStep(s, profile));
		if (Object.keys(profileErrs).length) return toast(t('common.fix_errors'), 'err');
		savingProfile = true;
		try {
			app.company = await put<Company>(`/api/companies/${cid}`, { profile: normalizeProfile(profile), profile_version: profileVersion });
			profileVersion = app.company.profile_version;
			useDirhamSign(!!app.company.profile.dirham_sign);
			await loadMe();
			toast(t('set.company_saved'));
		} catch (err) {
			profileErrs = profileErrors(fieldErrors(err));
			toastError(err);
		} finally {
			savingProfile = false;
		}
	}

	async function saveLogo(dataUrl: string | null) {
		try {
			await put(`/api/companies/${cid}/logo`, { logo: dataUrl });
			forgetLogo(cid);
			await loadMe();
			logoPreview = dataUrl ? await logoUrl(cid, true) : null;
			toast(t('logo.saved'));
		} catch (e) {
			toastError(e);
		}
	}

	// Tax calendar and filing integrator ---------------------------------------------------
	let tax = $state<TaxSettings | null>(null);
	let taxErrs = $state<Record<string, string>>({});
	let yearEnd = $state(12);
	let transitionStart = $state('');
	let transitionEnd = $state('');
	const changingYear = $derived(tax?.configured && Number(tax.ct_year_end_month) !== yearEnd);

	let fprov = $state<FilingProvider | null>(null);
	let integrators = $state<FilingPlugin[]>([]);
	let fprovEndpoint = $state('');
	let fprovKey = $state('');
	let fprovErrs = $state<Record<string, string>>({});
	// Filing plugins granted `tax.file` (docs/PLUGINS.md), and one chosen before that cannot file now, as its id.
	const fprovPlugins = $derived([
		...integrators.map((p) => ({ value: `plugin:${p.install}` as const, label: t('fprov.plugin', { name: p.name }) })),
		...(fprov?.provider.startsWith('plugin:') && !filingInstalled(fprov.provider, integrators) ? [{ value: fprov.provider, label: fprov.provider }] : [])
	]);

	let taxFailed = $state('');
	async function loadTax() {
		taxFailed = '';
		try {
			[tax, fprov, integrators] = await Promise.all([
				get<TaxSettings>(`/api/companies/${cid}/tax-settings`),
				get<FilingProvider>(`/api/companies/${cid}/filing-provider`),
				get<FilingPlugin[]>(`/api/companies/${cid}/plugins/providers?kind=filing`).catch(() => [])
			]);
			yearEnd = Number(tax.ct_year_end_month);
			transitionStart = transitionEnd = '';
			if (!tax.vat_first_period_start) tax.vat_first_period_start = `${today().slice(0, 4)}-01-01`;
			fprovEndpoint = fprov.endpoint_url ?? '';
		} catch (e) {
			taxFailed = errorText(e);
		}
	}

	async function saveTax(e: SubmitEvent) {
		e.preventDefault();
		if (!tax) return;
		taxErrs = isDate(tax.vat_first_period_start) ? {} : { vat_first_period_start: 'invalid_date' };
		if (Object.keys(taxErrs).length) return;
		try {
			tax = await put<TaxSettings>(`/api/companies/${cid}/tax-settings`, {
				vat_period_months: Number(tax.vat_period_months),
				vat_first_period_start: tax.vat_first_period_start,
				vat_first_period_end: tax.vat_first_period_end || '',
				vat_final_period_end: tax.vat_final_period_end || '',
				vat_changes: (tax.vat_changes ?? []).map((c) => ({ start: c.start, months: Number(c.months), end: c.end || null })),
				ct_year_end_month: Number(tax.ct_year_end_month),
				reminders: tax.reminders,
				ct_first_period_start: tax.ct_first_period_start || '',
				ct_uae_formation: !!tax.ct_uae_formation,
				ct_first_period_end: tax.ct_first_period_end || '',
				ct_transition_period_start: changingYear ? transitionStart || null : null,
				ct_transition_period_end: changingYear ? transitionEnd || null : null,
				tourist_refund_scheme: !!tax.tourist_refund_scheme,
				rc_declarations: tax.rc_declarations ?? 'refuse',
				defer_unverified_vat: !!tax.defer_unverified_vat
			});
			yearEnd = Number(tax.ct_year_end_month);
			transitionStart = transitionEnd = '';
			toast(t('ts.saved'));
		} catch (err) {
			taxErrs = fieldErrors(err);
			toastError(err);
		}
	}

	async function saveFprov(e: SubmitEvent) {
		e.preventDefault();
		if (!fprov) return;
		fprovErrs = fprov.provider === 'http' && !/^https:\/\//.test(fprovEndpoint.trim()) ? { endpoint_url: 'invalid_url' } : {};
		if (Object.keys(fprovErrs).length) return;
		try {
			fprov = await put<FilingProvider>(`/api/companies/${cid}/filing-provider`, {
				provider: fprov.provider,
				endpoint_url: fprov.provider === 'http' ? fprovEndpoint.trim() : undefined,
				api_key: fprov.provider === 'http' && fprovKey ? fprovKey : undefined
			});
			fprovKey = '';
			toast(t('ts.provider_saved'));
		} catch (err) {
			fprovErrs = fieldErrors(err);
			toastError(err);
		}
	}

	// Security ------------------------------------------------------------------------
	let pw = $state({ current: '', next: '', repeat: '' });
	let pwErrs = $state<Record<string, string>>({});
	let totpSetup = $state<{ secret: string; otpauth_url: string } | null>(null);
	let totpCode = $state('');
	let totpPassword = $state('');
	let totpErr = $state<string | null>(null);
	let totpBoxes = $state<ReturnType<typeof CodeInput>>();
	let sessions = $state<Session[] | null>(null);
	const SESSIONS_SIZE_KEY = 'sessions_page_size';
	let sessionsPage = $state(1);
	let sessionsSize = $state([10, 25, 50].includes(Number(localStorage.getItem(SESSIONS_SIZE_KEY))) ? Number(localStorage.getItem(SESSIONS_SIZE_KEY)) : 10);
	const sessionsSlice = $derived.by(() => {
		const { start, end } = paginate(sessions?.length ?? 0, sessionsPage, sessionsSize);
		return (sessions ?? []).slice(start, end);
	});

	async function changePassword(e: SubmitEvent) {
		e.preventDefault();
		pwErrs = clean({
			current_password: length(pw.current, 1, 256),
			new_password: length(pw.next, 12, 256),
			repeat: pw.next === pw.repeat ? null : 'password_mismatch'
		});
		if (Object.keys(pwErrs).length) return;
		try {
			await post('/api/auth/password', { current_password: pw.current, new_password: pw.next });
			pw = { current: '', next: '', repeat: '' };
			toast(t('sec.password_changed'));
			loadSessions();
		} catch (err) {
			pwErrs = fieldErrors(err);
			toastError(err);
		}
	}

	async function startTotp() {
		try {
			totpSetup = await post<{ secret: string; otpauth_url: string }>('/api/auth/totp/setup');
		} catch (e) {
			toastError(e);
		}
	}

	async function toggleTotp(e: SubmitEvent) {
		e.preventDefault();
		const enabled = app.me?.user.totp_enabled;
		totpErr = null;
		try {
			if (enabled) await post('/api/auth/totp/disable', { code: totpCode.trim(), password: totpPassword });
			else await post('/api/auth/totp/enable', { secret: totpSetup!.secret, code: totpCode.trim(), password: totpPassword });
			totpSetup = null;
			totpCode = '';
			totpPassword = '';
			await loadMe();
			toast(enabled ? t('sec.totp_disabled') : t('sec.totp_enabled'));
		} catch (err) {
			totpErr = fieldErrors(err).code ?? null;
			if (totpErr) totpBoxes?.clear();
			else toastError(err);
		}
	}

	let sessionsFailed = $state('');
	async function loadSessions() {
		sessionsFailed = '';
		try {
			sessions = await get<Session[]>('/api/auth/sessions');
		} catch (e) {
			sessionsFailed = errorText(e);
		}
	}

	async function revokeSession(s: Session) {
		if (s.current) return logout();
		try {
			await del(`/api/auth/sessions/${s.id}`);
			sessions = (sessions ?? []).filter((x) => x.id !== s.id);
			toast(t('sec.revoked'));
		} catch (e) {
			toastError(e);
		}
	}

	$effect(() => {
		if (tab === 'tax' && !tax) loadTax();
		if (tab === 'security' && !sessions) loadSessions();
	});

	const tabs = $derived(settingsTabs());
	const monthOpts = $derived(
		Array.from({ length: 12 }, (_, i) => ({
			value: i + 1,
			label: new Intl.DateTimeFormat(intlLocale(), { month: 'long', timeZone: 'UTC' }).format(new Date(Date.UTC(2026, i, 15)))
		}))
	);
	const periodOpts = $derived([
		{ value: 3, label: t('ts.quarterly') },
		{ value: 1, label: t('ts.monthly') },
		{ value: 12, label: t('vg.annual') }
	]);
	// MFA is mandatory: the authenticator app cannot go while it is the only second factor.
	const totpIsLast = $derived(!!app.me?.user.totp_enabled && (app.me?.user.passkeys ?? 0) === 0);
	const groupedSecret = $derived(totpSetup?.secret.replace(/(.{4})/g, '$1 ').trim() ?? '');
</script>

<svelte:head><title>{t('set.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="row">
			<h1>{t('set.title')}</h1>
			{#if residency.mode === 'ae'}<span class="badge ok" title={t('res.note')}><Icon name="globe" size={14} />{t('res.badge')}</span>{/if}
		</div>
		{#if !isEmployee()}<a class="btn ghost" href="/c/{cid}/trash"><Icon name="trash" size={18} />{t('nav.trash')}</a>{/if}
	</div>

	<div class="tabs" role="tablist" bind:this={tabBar}>
		{#each tabs as x (x.id)}
			<button role="tab" aria-selected={tab === x.id} onclick={() => (tab = x.id)}>{x.label}</button>
		{/each}
	</div>

	{#if tab === 'company'}
		{#if !manage}
			<div class="alert">{t('set.read_only')}</div>
		{:else}
			<form class="stack loose" onsubmit={saveProfile} novalidate>
				<section class="card stack">
					<h2>{t('f.logo')}</h2>
					<LogoPicker preview={logoPreview} onchange={saveLogo} />
				</section>
				<section class="card stack"><h2>{t('wiz.step1')}</h2><StepLegal bind:profile errors={profileErrs} /></section>
				<section class="card stack"><h2>{t('wiz.step2')}</h2><StepTax bind:profile errors={profileErrs} /></section>
				<section class="card stack"><h2>{t('wiz.step3')}</h2><StepAddress bind:profile errors={profileErrs} /></section>
				<section class="card stack"><h2>{t('wiz.step4')}</h2><StepBranding bind:profile withLogo={false} errors={profileErrs} /></section>
				<div class="row end save-bar">
					<button type="submit" class="btn primary" disabled={savingProfile}>{savingProfile ? t('common.loading') : t('common.save')}</button>
				</div>
			</form>
			<History {cid} kind="companies" id={cid} />
		{/if}
	{:else if tab === 'einvoicing'}
		<div class="stack loose"><EinvoicingSetup {cid} /></div>
	{:else if tab === 'payments'}
		<!-- Getting paid: payment reminders, monthly statements and credit control (also under Sales → Recurring invoices). -->
		<div class="stack loose">
			<PaymentsSetup {cid} />
			{#if level('sales') !== 'none'}<ReceivablesSettings {cid} />{/if}
			{#if level('sales') !== 'none' && level('bank') !== 'none'}<DirectDebitSettings {cid} />{/if}
		</div>
	{:else if tab === 'tax'}
		{#if taxFailed}
			<div class="alert danger row between wrap" role="alert">{taxFailed}<button class="btn sm" onclick={loadTax}>{t('common.retry')}</button></div>
		{:else if !tax || !fprov}
			<div class="skeleton" style="height: 240px"></div>
		{:else}
			<div class="stack loose">
				<section class="card stack">
					<p class="muted">{t('ts.intro')}</p>
					<form class="stack" onsubmit={saveTax} novalidate>
						<fieldset class="stack" disabled={!manageTax}>
							<div class="grid c2">
								<Field id="ts-period" label={t('ts.vat_period')} bind:value={tax.vat_period_months} options={periodOpts} />
								<Field
									id="ts-first"
									label={t('ts.first_period')}
									type="date"
									bind:value={tax.vat_first_period_start}
									hint={t('ts.first_period_hint')}
									error={taxErrs.vat_first_period_start}
								/>
								<Field id="ts-first-end" label={t('vg.first')} type="date" optional bind:value={tax.vat_first_period_end} hint={t('vg.first_hint')} error={taxErrs.vat_first_period_end} />
								<Field id="ts-final" label={t('vg.final')} type="date" optional bind:value={tax.vat_final_period_end} hint={t('vg.final_hint')} error={taxErrs.vat_final_period_end} />
							</div>
							<fieldset class="stack">
								<legend class="strong">{t('vpc.title')}</legend>
								<p class="small muted">{t('vpc.hint')}</p>
								{#each tax.vat_changes ?? [] as c, i (c)}
									<div class="grid c2">
										<Field id="ts-vpc-{i}-start" label={t('vpc.start')} type="date" bind:value={c.start} error={taxErrs[`vat_changes.${i}.start`]} />
										<Field id="ts-vpc-{i}-months" label={t('vpc.months')} bind:value={c.months} options={periodOpts} error={taxErrs[`vat_changes.${i}.months`]} />
										<Field id="ts-vpc-{i}-end" label={t('vpc.end')} type="date" optional bind:value={c.end} hint={t('vpc.end_hint')} error={taxErrs[`vat_changes.${i}.end`]} />
										<div class="row end"><button type="button" class="btn ghost sm" onclick={() => tax!.vat_changes!.splice(i, 1)}><Icon name="trash" size={16} />{t('vpc.remove')}</button></div>
									</div>
								{/each}
								{#if taxErrs.vat_changes || (!tax.vat_changes?.length && taxErrs['vat_changes.0.start'])}<p class="small err" role="alert">{tc('v', taxErrs.vat_changes ?? taxErrs['vat_changes.0.start'])}</p>{/if}
								<div class="row"><button type="button" class="btn sm" onclick={() => (tax!.vat_changes = [...(tax!.vat_changes ?? []), { start: '', months: 3, end: '' }])}><Icon name="plus" size={16} />{t('vpc.add')}</button></div>
							</fieldset>
							<div class="grid c2">
								<Field id="ts-ct" label={t('ts.ct_year_end')} bind:value={tax.ct_year_end_month} options={monthOpts} hint={t('ts.ct_year_end_hint')} error={taxErrs.ct_year_end_month} />
							</div>
							<div class="grid c2">
								<Field id="ts-ct-first-start" label={t('ts.ct_first_start')} type="date" bind:value={tax.ct_first_period_start as string} optional error={taxErrs.ct_first_period_start} />
								<Field id="ts-ct-first-end" label={t('ts.ct_first_end')} type="date" bind:value={tax.ct_first_period_end as string} optional hint={t('ts.ct_first_hint')} error={taxErrs.ct_first_period_end} />
							</div>
							{#if tax.ct_first_period_start && tax.ct_first_period_start >= '2023-06-01' && tax.ct_first_period_end && tax.ct_first_period_end <= '2024-02-29'}
								<label class="check"><input type="checkbox" bind:checked={tax.ct_uae_formation} /><span>{t('ctx.uae_formation')}</span></label>
							{/if}
							{#each tax.ct_transitions ?? [] as period (period.start)}
								<p class="small muted">{t('ts.ct_transition_saved')} <bdi>{period.start} – {period.end}</bdi></p>
							{/each}
							{#if changingYear}
								<p class="small muted">{t('ts.ct_transition_hint')}</p>
								<div class="grid c2">
									<Field id="ts-ct-transition-start" label={t('ts.ct_transition_start')} type="date" bind:value={transitionStart} error={taxErrs.ct_transition_period_start} />
									<Field id="ts-ct-transition-end" label={t('ts.ct_transition_end')} type="date" bind:value={transitionEnd} error={taxErrs.ct_transition_period_end} />
								</div>
							{/if}
							<label class="check"><input type="checkbox" bind:checked={tax.reminders} /><span>{t('ts.reminders')}</span></label>
							<label class="check">
								<input type="checkbox" bind:checked={tax.tourist_refund_scheme} aria-describedby="ts-tourist-hint" />
								<span class="stack tight">{t('ts.tourist_refunds')}<span class="hint" id="ts-tourist-hint">{t('ts.tourist_refunds_hint')}</span></span>
							</label>
							<label class="check">
								<input type="checkbox" bind:checked={tax.defer_unverified_vat} disabled={tax.defer_set_by_group} aria-describedby="ts-defer-hint" />
								<span class="stack tight">{t('def.setting')}<span class="hint" id="ts-defer-hint">{t(tax.defer_set_by_group ? 'def.setting_group' : 'def.setting_hint')}</span></span>
							</label>
							<Field
								id="ts-rc"
								label={t('rcd.policy')}
								bind:value={() => tax!.rc_declarations ?? 'refuse', (v) => (tax!.rc_declarations = v)}
								options={[{ value: 'refuse', label: t('rcd.policy.refuse') }, { value: 'warn', label: t('rcd.policy.warn') }]}
								hint={t('rcd.policy_hint')}
								error={taxErrs.rc_declarations}
							/>
							{#if app.me?.features && !app.me.features.email}<p class="small muted">{t('ts.no_email')}</p>{/if}
						</fieldset>
						{#if manageTax}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
					</form>
				</section>
				<VatGroupGrant {cid} />
				<PublicHolidays {cid} manage={manageTax} />
				<VatRecoverySettings {cid} />
				<History {cid} kind="tax_settings" id={cid} />
				<VerificationPolicy {cid} />
				<History {cid} kind="supplier_check_settings" id={cid} />
				<CtProfileCard {cid} />
				<ParticipationsCard {cid} />
				<History {cid} kind="ct_profiles" id={cid} />
				<section class="card stack">
					<h2>{t('ts.provider')}</h2>
					<p class="small muted">{t('ts.provider_hint')}</p>
					<form class="stack" onsubmit={saveFprov} novalidate>
						<fieldset class="stack tight" disabled={!manageTax}>
							{#each ['manual', 'http'] as const as p (p)}
								<label class="check"><input type="radio" name="fprov" value={p} bind:group={fprov.provider} /><span>{tc('fprov', p)}</span></label>
							{/each}
							{#each fprovPlugins as p (p.value)}
								<label class="check"><input type="radio" name="fprov" value={p.value} bind:group={fprov.provider} /><span>{p.label}</span></label>
							{/each}
						</fieldset>
						{#if manageTax && fprov.provider.startsWith('plugin:') && !filingInstalled(fprov.provider, integrators)}
							<p class="alert warn">{t('plg.filing_unavailable')}</p>
						{/if}
						{#if fprov.provider === 'http'}
							<div class="grid c2">
								<Field id="fprov-endpoint" label={t('einv.endpoint')} type="url" bind:value={fprovEndpoint} dir="ltr" placeholder="https://" hint={residency.mode === 'ae' ? t('res.endpoint_hint') : undefined} error={fprovErrs.endpoint_url} disabled={!manageTax} />
								<Field
									id="fprov-key"
									label={t('einv.api_key')}
									type="password"
									bind:value={fprovKey}
									autocomplete="off"
									dir="ltr"
									hint={fprov.has_api_key ? t('einv.api_key_set') : undefined}
									error={fprovErrs.api_key}
									disabled={!manageTax}
								/>
							</div>
						{/if}
						{#if manageTax}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
					</form>
				</section>
			</div>
		{/if}
	{:else if tab === 'ai'}
		<AiSetup {cid} />
	{:else if tab === 'email'}
		{#if manage}
			<div class="stack loose">
				<SmtpSettings {cid} />
				<MailboxSettings {cid} />
				<MailboxSettings {cid} kind="bills" />
				<AgentSettings {cid} />
			</div>
		{:else}<div class="alert">{t('smtp.admin_only')}</div>{/if}
	{:else if tab === 'packs'}
		{#if managePacks}<ReportPacks {cid} />{:else}<div class="alert">{t('mp.admin_only')}</div>{/if}
	{:else if tab === 'customize'}
		<div class="stack loose">
			<section class="stack" aria-labelledby="cz-fields">
				<h2 id="cz-fields">{t('cf.title')}</h2>
				<p class="muted">{t('cf.intro')}</p>
				<CustomFieldsSettings {cid} />
			</section>
			<section class="stack" aria-labelledby="cz-rules">
				<h2 id="cz-rules">{t('rl.title')}</h2>
				<p class="muted">{t('rl.intro')}</p>
				<AutomationRules {cid} />
			</section>
		</div>
	{:else if tab === 'integrations'}
		<div class="stack loose">
			<Integrations {cid} />
			{#if manage}<Webhooks {cid} />{/if}
		</div>
	{:else if tab === 'services'}
		{#if manage}
			<div class="stack loose">
				<p class="muted">{t('svc.intro')}</p>
				<PhoneSettings {cid} />
				<MessengerBots {cid} />
				<MigrationApps {cid} />
				<BridgeSettings {cid} />
				<FxSettings {cid} />
				<UaepassSettings {cid} />
			</div>
		{:else}<div class="alert">{t('svc.admin_only')}</div>{/if}
	{:else if tab === 'compliance'}
		{#if manage}
			<div class="stack loose">
				<ScreeningSettings {cid} />
			</div>
		{:else}<div class="alert">{t('svc.admin_only')}</div>{/if}
	{:else if tab === 'plugins'}
		{#if manage}<PluginsSettings {cid} />{:else}<div class="alert">{t('plg.admin_only')}</div>{/if}
	{:else if tab === 'security'}
		<div class="stack loose">
			<section class="card stack">
				<h2>{t('sec.password')}</h2>
				<form class="stack" onsubmit={changePassword} novalidate>
					<input type="email" class="sr-only" autocomplete="username" value={app.me?.user.email ?? ''} readonly tabindex="-1" aria-hidden="true" />
					<Field id="pw-current" label={t('sec.current')} type="password" bind:value={pw.current} autocomplete="current-password" error={pwErrs.current_password} />
					<div class="grid c2">
						<div class="stack tight">
							<Field id="pw-new" label={t('sec.new')} type="password" bind:value={pw.next} autocomplete="new-password" hint={t('auth.password_hint')} error={pwErrs.new_password} />
							<PasswordMeter password={pw.next} />
						</div>
						<Field id="pw-repeat" label={t('sec.repeat')} type="password" bind:value={pw.repeat} autocomplete="new-password" error={pwErrs.repeat} />
					</div>
					<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>
				</form>
			</section>

			<PasskeysCard />

			<section class="card stack">
				<div class="row between">
					<h2>{t('sec.totp')}</h2>
					<span class="badge {app.me?.user.totp_enabled ? 'ok' : ''}">{app.me?.user.totp_enabled ? t('sec.totp_on') : t('sec.totp_off')}</span>
				</div>
				{#if !app.me?.user.totp_enabled && !totpSetup}
					<div><button class="btn" onclick={startTotp}><Icon name="shield" size={18} />{t('sec.totp_setup')}</button></div>
				{:else}
					<form class="stack" onsubmit={toggleTotp} novalidate>
						{#if totpSetup}
							<p class="small">{t('sec.totp_instructions')}</p>
							<div class="secret">{groupedSecret}</div>
							<a class="small" href={totpSetup.otpauth_url}>{t('sec.totp_link')}</a>
						{/if}
						{#if totpIsLast}<p class="small muted">{t('mfa.last_factor_hint')}</p>{/if}
						<div class="grid c2">
							<CodeInput id="totp-code" label={t('auth.totp')} bind:value={totpCode} bind:this={totpBoxes} error={totpErr} />
							<Field id="totp-pw" label={t('auth.password')} type="password" bind:value={totpPassword} autocomplete="current-password" />
						</div>
						<div class="row end">
							<button
								class="btn {app.me?.user.totp_enabled ? 'danger' : 'primary'}"
								type="submit"
								disabled={totpCode.length < 6 || !totpPassword || totpIsLast}
							>
								{app.me?.user.totp_enabled ? t('sec.totp_disable') : t('sec.totp_enable')}
							</button>
						</div>
					</form>
				{/if}
			</section>

			<section class="card stack">
				<div class="stack tight">
					<h2>{t('sec.sessions')}</h2>
					<p class="small muted">{t('sec.sessions_hint')}</p>
				</div>
				{#if sessionsFailed}
					<div class="alert danger row between wrap" role="alert">{sessionsFailed}<button class="btn sm" onclick={loadSessions}>{t('common.retry')}</button></div>
				{:else if !sessions}
					<div class="skeleton" style="height: 80px"></div>
				{:else}
					<ul class="list">
						{#each sessionsSlice as s (s.id)}
							<li class="row between session">
								<span class="stack tight grow">
									<span class="strong ua">{s.user_agent}</span>
									<span class="small muted">
										{#if s.current}<span class="badge ok">{t('sec.this_device')}</span>{/if}
										<span class="mono">{s.ip}</span> · {t('sec.started', { date: dateTime(s.created_at) })} · {t('sec.last_seen', { date: dateTime(s.last_seen_at) })}
									</span>
								</span>
								<button class="btn sm {s.current ? '' : 'danger'}" onclick={() => revokeSession(s)}>{t('sec.revoke')}</button>
							</li>
						{/each}
					</ul>
					<Pager total={sessions.length} bind:page={sessionsPage} bind:size={sessionsSize} storageKey={SESSIONS_SIZE_KEY} />
				{/if}
			</section>

			<SecurityEvents />
		</div>
	{:else if tab === 'data'}
		<ImportExport {cid} />
	{:else}
		<section class="card stack">
			<fieldset class="stack tight">
				<legend class="label">{t('nav.language')}</legend>
				{#each LOCALES as l (l)}
					<label class="check" lang={l}>
						<input type="radio" name="lang" checked={i18n.locale === l} onchange={() => applyLocale(l as Locale)} />
						<span>{t(`lang.${l}`)}</span>
					</label>
				{/each}
			</fieldset>
			<fieldset class="stack tight">
				<legend class="label">{t('theme.title')}</legend>
				{#each THEME_CHOICES as c (c)}
					<label class="check">
						<input type="radio" name="theme" checked={ui.choice === c} onchange={() => setTheme(c)} />
						<span>{t(`theme.${c}`)}</span>
					</label>
				{/each}
			</fieldset>
		</section>
		<!-- Fiscenvo on the user's own computer: who may open it (nothing shows on a server). -->
		<LocalAccess />
		<!-- Which build runs: only the vendor's signed release is the official product (docs/RELEASES.md). -->
		{#await get<{ build: Build }>('/api/health') then { build }}
			<section class="card stack" aria-labelledby="about-title">
				<div class="row between">
					<h2 id="about-title">{t('about.title')}</h2>
					<span class="badge {build.official ? 'ok' : 'warn'}">{t(build.official ? 'about.official' : 'about.community')}</span>
				</div>
				<p>{t('about.version', { v: isolated(build.version) })}</p>
				<p class="muted">{t(build.official ? 'about.official_hint' : 'about.community_hint')}</p>
				<dl class="kv small">
					<dt>{t('about.commit')}</dt><dd class:mono={!!build.commit}>{build.commit || t('about.unknown')}</dd>
					<dt>{t('about.built')}</dt><dd>{build.built ? dateTime(build.built) : t('about.unknown')}</dd>
					<dt>{t('about.checksum')}</dt><dd class:mono={!!build.binary_sha256}>{build.binary_sha256 ?? t('about.unknown')}</dd>
				</dl>
				<a href="https://github.com/pwn-all/Fiscenvo/blob/main/docs/RELEASES.md" target="_blank" rel="noopener noreferrer">{t('about.verify')}</a>
			</section>
		{/await}
		<!-- The public half of the key that signs return files, for checking them offline (B162). -->
		{#await get<{ key_id: string; public_key: string }>('/api/seal-key') then key}
			<section class="card stack" aria-labelledby="seal-title">
				<h2 id="seal-title">{t('ig.seal_title')}</h2>
				<p class="muted small">{t('ig.seal_hint')}</p>
				<dl class="kv small">
					<dt>{t('ig.seal_id')}</dt><dd class="mono">{key.key_id}</dd>
					<dt>{t('ig.seal_key')}</dt><dd class="mono seal-key" dir="ltr">{key.public_key}</dd>
				</dl>
				<div><button class="btn sm" type="button" onclick={() => navigator.clipboard.writeText(key.public_key).then(() => toast(t('common.copied')))}><Icon name="copy" size={16} />{t('common.copy')}</button></div>
			</section>
		{/await}
	{/if}
</div>

<style>
	.seal-key {
		overflow-wrap: anywhere;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.save-bar {
		position: sticky;
		bottom: calc(80px + env(safe-area-inset-bottom));
		padding: var(--s1);
		border-radius: var(--radius);
		background: color-mix(in srgb, var(--bg) 85%, transparent);
		backdrop-filter: blur(8px);
	}
	:global(body:has(.fab)) .save-bar {
		padding-inline-end: 72px;
	}
	@media (min-width: 640px) {
		.save-bar {
			bottom: var(--s2);
		}
	}
	/* Leave room for the floating assistant until it fits outside the page. */
	@media (max-width: 1359px) {
		.save-bar {
			padding-inline-end: 72px;
		}
	}
	.session {
		padding-block: 12px;
		gap: var(--s2);
		flex-wrap: nowrap;
	}
	.kv {
		margin: 0;
	}
	.kv dt {
		color: var(--muted);
	}
	.kv dd {
		margin: 2px 0 10px;
	}
	.ua {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		max-width: 60ch;
		font-size: 0.9rem;
	}
</style>
