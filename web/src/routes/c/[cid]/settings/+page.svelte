<script lang="ts">
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { del, forgetLogo, get, logoUrl, post, put } from '#lib/api.ts';
	import { logout } from '#lib/auth.ts';
	import { emptyProfile, normalizeProfile, profileErrors, validateStep } from '#lib/profile.ts';
	import { allowed, app, errorText, fieldErrors, isAdmin, isEmployee, loadMe, residency, toast, toastError } from '#lib/state.svelte.ts';
	import { applyLocale, i18n, intlLocale, LOCALES, t, tc, type Locale } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { clean, isDate, length } from '#lib/validators.ts';
	import { type Company, type CompanyProfile, type EinvoicingSettings, type FilingProvider, type PaymentSettings, type Session, type TaxSettings } from '#lib/types.ts';
	import Field from '#lib/components/Field.svelte';
	import StepLegal from '#lib/components/StepLegal.svelte';
	import StepTax from '#lib/components/StepTax.svelte';
	import StepAddress from '#lib/components/StepAddress.svelte';
	import StepBranding from '#lib/components/StepBranding.svelte';
	import LogoPicker from '#lib/components/LogoPicker.svelte';
	import PasswordMeter from '#lib/components/PasswordMeter.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import ImportExport from '#lib/components/ImportExport.svelte';
	import PasskeysCard from '#lib/components/PasskeysCard.svelte';
	import Integrations from '#lib/components/Integrations.svelte';
	import Webhooks from '#lib/components/Webhooks.svelte';
	import CtProfileCard from '#lib/components/CtProfileCard.svelte';
	import AiSetup from '#lib/components/AiSetup.svelte';
	import Pager from '#lib/components/Pager.svelte';
	import SecurityEvents from '#lib/components/SecurityEvents.svelte';
	import { paginate } from '#lib/paging.ts';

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

	type Build = { version: string; commit: string; built: string; official: boolean; binary_sha256: string | null };
	type Tab = 'company' | 'einvoicing' | 'email' | 'payments' | 'tax' | 'ai' | 'packs' | 'integrations' | 'services' | 'plugins' | 'data' | 'security' | 'preferences';
	const cid = $derived(page.params.cid!);
	// An employee has only their own security settings and preferences here.
	let tab = $state<Tab>(isEmployee() ? (page.url.searchParams.get('tab') === 'preferences' ? 'preferences' : 'security') : (page.url.searchParams.get('tab') as Tab) || 'company');
	let tabBar = $state<HTMLElement>();
	// The bar scrolls sideways on narrow screens: keep the open tab in sight.
	$effect(() => {
		void tab;
		requestAnimationFrame(() => tabBar?.querySelector('[aria-selected="true"]')?.scrollIntoView({ inline: 'nearest', block: 'nearest' }));
	});

	// Company profile ------------------------------------------------------------------
	let profile = $state<CompanyProfile>({ ...emptyProfile(), ...structuredClone($state.snapshot(app.company?.profile) ?? {}) });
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
			app.company = await put<Company>(`/api/companies/${cid}`, { profile: normalizeProfile(profile) });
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

	// E-invoicing ----------------------------------------------------------------------
	let einv = $state<EinvoicingSettings | null>(null);
	let endpoint = $state('');
	let apiKey = $state('');
	let einvErrs = $state<Record<string, string>>({});

	async function loadEinv() {
		try {
			einv = await get<EinvoicingSettings>(`/api/companies/${cid}/einvoicing`);
			endpoint = einv.endpoint_url ?? '';
		} catch (e) {
			toastError(e);
		}
	}

	async function saveEinv(e: SubmitEvent) {
		e.preventDefault();
		if (!einv) return;
		einvErrs = einv.provider === 'http' && !/^https:\/\//.test(endpoint.trim()) ? { endpoint_url: 'invalid_url' } : {};
		if (Object.keys(einvErrs).length) return;
		try {
			einv = await put<EinvoicingSettings>(`/api/companies/${cid}/einvoicing`, {
				provider: einv.provider,
				endpoint_url: einv.provider === 'http' ? endpoint.trim() : undefined,
				api_key: apiKey ? apiKey : undefined
			});
			apiKey = '';
			toast(t('einv.saved'));
		} catch (err) {
			einvErrs = fieldErrors(err);
			toastError(err);
		}
	}

	// Online payments (Stripe) ----------------------------------------------------------------
	let paySet = $state<PaymentSettings | null>(null);
	let stripeKey = $state('');
	let payErrs = $state<Record<string, string>>({});

	async function loadPayments() {
		try {
			paySet = await get<PaymentSettings>(`/api/companies/${cid}/payment-settings`);
		} catch (e) {
			toastError(e);
		}
	}

	async function savePayments(e: SubmitEvent) {
		e.preventDefault();
		if (!paySet) return;
		const key = stripeKey.trim();
		payErrs = paySet.provider === 'stripe' && !paySet.has_secret_key && !key ? { secret_key: 'required' } : {};
		if (key && !/^(sk|rk)_(test|live)_/.test(key)) payErrs = { secret_key: 'invalid' };
		if (Object.keys(payErrs).length) return;
		try {
			paySet = await put<PaymentSettings>(`/api/companies/${cid}/payment-settings`, { provider: paySet.provider, secret_key: key || undefined });
			stripeKey = '';
			toast(t('paym.saved'));
		} catch (err) {
			payErrs = fieldErrors(err);
			toastError(err);
		}
	}

	// Tax calendar and filing integrator ---------------------------------------------------
	let tax = $state<TaxSettings | null>(null);
	let taxErrs = $state<Record<string, string>>({});
	let fprov = $state<FilingProvider | null>(null);
	let fprovEndpoint = $state('');
	let fprovKey = $state('');
	let fprovErrs = $state<Record<string, string>>({});

	async function loadTax() {
		try {
			[tax, fprov] = await Promise.all([
				get<TaxSettings>(`/api/companies/${cid}/tax-settings`),
				get<FilingProvider>(`/api/companies/${cid}/filing-provider`)
			]);
			if (!tax.vat_first_period_start) tax.vat_first_period_start = `${new Date().getFullYear()}-01-01`;
			fprovEndpoint = fprov.endpoint_url ?? '';
		} catch (e) {
			toastError(e);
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
				ct_year_end_month: Number(tax.ct_year_end_month),
				reminders: tax.reminders,
				ct_first_period_start: tax.ct_first_period_start || null,
				ct_first_period_end: tax.ct_first_period_end || null
			});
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
				api_key: fprovKey ? fprovKey : undefined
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
		try {
			if (enabled) await post('/api/auth/totp/disable', { code: totpCode.trim(), password: totpPassword });
			else await post('/api/auth/totp/enable', { secret: totpSetup!.secret, code: totpCode.trim(), password: totpPassword });
			totpSetup = null;
			totpCode = '';
			totpPassword = '';
			await loadMe();
			toast(enabled ? t('sec.totp_disabled') : t('sec.totp_enabled'));
		} catch (err) {
			toastError(err);
		}
	}

	async function loadSessions() {
		try {
			sessions = await get<Session[]>('/api/auth/sessions');
		} catch (e) {
			toastError(e);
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
		if (tab === 'einvoicing' && !einv) loadEinv();
		if (tab === 'payments' && !paySet) loadPayments();
		if (tab === 'tax' && !tax) loadTax();
		if (tab === 'security' && !sessions) loadSessions();
	});

	const everyTab = $derived<{ id: Tab; label: string }[]>([
		{ id: 'company', label: t('set.tab_company') },
		{ id: 'einvoicing', label: t('set.tab_einvoicing') },
		...(isAdmin() ? [{ id: 'email' as const, label: t('smtp.tab') }] : []),
		{ id: 'payments', label: t('set.tab_payments') },
		{ id: 'tax', label: t('set.tab_tax') },
		{ id: 'ai', label: t('set.tab_ai') },
		...(isAdmin() ? [{ id: 'packs' as const, label: t('mp.tab') }] : []),
		{ id: 'integrations', label: t('intg.tab') },
		...(isAdmin() ? [{ id: 'services' as const, label: t('svc.tab') }] : []),
		...(isAdmin() ? [{ id: 'plugins' as const, label: t('plg.tab') }] : []),
		{ id: 'data', label: t('set.tab_data') },
		{ id: 'security', label: t('set.tab_security') },
		{ id: 'preferences', label: t('set.tab_preferences') }
	]);
	const tabs = $derived(isEmployee() ? everyTab.filter((x) => x.id === 'security' || x.id === 'preferences') : everyTab);
	const providers = $derived((['none', 'sandbox', 'http'] as const).map((p) => ({ value: p, label: tc('prov', p) })));
	const monthOpts = $derived(
		Array.from({ length: 12 }, (_, i) => ({
			value: i + 1,
			label: new Intl.DateTimeFormat(intlLocale(), { month: 'long', timeZone: 'UTC' }).format(new Date(Date.UTC(2026, i, 15)))
		}))
	);
	const periodOpts = $derived([
		{ value: 3, label: t('ts.quarterly') },
		{ value: 1, label: t('ts.monthly') }
	]);
	const peppolId = $derived(app.company?.profile.tin ? `0235:${app.company.profile.tin}` : null);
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
		{#if !isAdmin()}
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
		<section class="card stack">
			<p class="muted">{t('einv.intro')}</p>
			{#if peppolId}<p class="small">{t('einv.peppol_id', { id: peppolId })}</p>{/if}
			{#if !einv}
				<div class="skeleton" style="height: 120px"></div>
			{:else}
				<form class="stack" onsubmit={saveEinv} novalidate>
					<fieldset class="stack tight" disabled={!isAdmin()}>
						<legend class="label">{t('einv.provider')}</legend>
						{#each providers as p (p.value)}
							<label class="check"><input type="radio" name="provider" value={p.value} bind:group={einv.provider} /><span>{p.label}</span></label>
						{/each}
					</fieldset>
					{#if einv.provider === 'http'}
						<div class="grid c2">
							<Field id="einv-endpoint" label={t('einv.endpoint')} type="url" bind:value={endpoint} dir="ltr" placeholder="https://" hint={residency.mode === 'ae' ? t('res.endpoint_hint') : undefined} error={einvErrs.endpoint_url} disabled={!isAdmin()} />
							<Field
								id="einv-key"
								label={t('einv.api_key')}
								type="password"
								bind:value={apiKey}
								autocomplete="off"
								dir="ltr"
								hint={einv.has_api_key ? t('einv.api_key_set') : undefined}
								error={einvErrs.api_key}
								disabled={!isAdmin()}
							/>
						</div>
					{/if}
					{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
				</form>
			{/if}
		</section>
	{:else if tab === 'payments'}
		<section class="card stack">
			<p class="muted">{t('paym.intro')}</p>
			{#if !paySet}
				<div class="skeleton" style="height: 120px"></div>
			{:else}
				<form class="stack" onsubmit={savePayments} novalidate>
					<fieldset class="stack tight" disabled={!isAdmin()}>
						<legend class="label">{t('paym.provider')}</legend>
						{#each ['none', 'stripe'] as const as p (p)}
							{@const off = p !== 'none' && !allowed(p)}
							<label class="check"><input type="radio" name="pay-provider" value={p} bind:group={paySet.provider} disabled={off} /><span>{tc('payprov', p)}{#if off}<span class="muted">{` · ${t('res.blocked')}`}</span>{/if}</span></label>
						{/each}
						{#if !allowed('stripe')}<p class="small muted">{t('res.note')}</p>{/if}
						{#if payErrs.provider}<span class="err" role="alert">{tc('v', payErrs.provider)}</span>{/if}
					</fieldset>
					{#if paySet.provider === 'stripe'}
						<div class="row">
							{#if paySet.mode}<span class="badge {paySet.mode === 'live' ? 'ok' : 'warn'}">{tc('paymode', paySet.mode)}</span>{/if}
						</div>
						<Field
							id="pay-key"
							label={t('paym.secret_key')}
							type="password"
							bind:value={stripeKey}
							autocomplete="off"
							dir="ltr"
							placeholder="rk_live_…"
							hint={paySet.has_secret_key ? t('einv.api_key_set') : t('paym.key_hint')}
							error={payErrs.secret_key}
							disabled={!isAdmin()}
						/>
						<p class="small muted">{t('paym.guidance')}</p>
						{#if paySet.has_secret_key}<p class="small muted">{paySet.on_demand ? t('paym.on_demand') : t('paym.links')}</p>{/if}
					{/if}
					{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
				</form>
			{/if}
		</section>
	{:else if tab === 'tax'}
		{#if !tax || !fprov}
			<div class="skeleton" style="height: 240px"></div>
		{:else}
			<div class="stack loose">
				<section class="card stack">
					<p class="muted">{t('ts.intro')}</p>
					<form class="stack" onsubmit={saveTax} novalidate>
						<fieldset class="stack" disabled={!isAdmin()}>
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
								<Field id="ts-ct" label={t('ts.ct_year_end')} bind:value={tax.ct_year_end_month} options={monthOpts} hint={t('ts.ct_year_end_hint')} error={taxErrs.ct_year_end_month} />
							</div>
							<div class="grid c2">
								<Field id="ts-ct-first-start" label={t('ts.ct_first_start')} type="date" bind:value={tax.ct_first_period_start as string} optional error={taxErrs.ct_first_period_start} />
								<Field id="ts-ct-first-end" label={t('ts.ct_first_end')} type="date" bind:value={tax.ct_first_period_end as string} optional hint={t('ts.ct_first_hint')} error={taxErrs.ct_first_period_end} />
							</div>
							<label class="check"><input type="checkbox" bind:checked={tax.reminders} /><span>{t('ts.reminders')}</span></label>
							{#if app.me?.features && !app.me.features.email}<p class="small muted">{t('ts.no_email')}</p>{/if}
						</fieldset>
						{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
					</form>
				</section>
				<History {cid} kind="tax_settings" id={cid} />
				<CtProfileCard {cid} />
				<History {cid} kind="ct_profiles" id={cid} />
				<section class="card stack">
					<h2>{t('ts.provider')}</h2>
					<p class="small muted">{t('ts.provider_hint')}</p>
					<form class="stack" onsubmit={saveFprov} novalidate>
						<fieldset class="stack tight" disabled={!isAdmin()}>
							{#each ['manual', 'http'] as const as p (p)}
								<label class="check"><input type="radio" name="fprov" value={p} bind:group={fprov.provider} /><span>{tc('fprov', p)}</span></label>
							{/each}
						</fieldset>
						{#if fprov.provider === 'http'}
							<div class="grid c2">
								<Field id="fprov-endpoint" label={t('einv.endpoint')} type="url" bind:value={fprovEndpoint} dir="ltr" placeholder="https://" hint={residency.mode === 'ae' ? t('res.endpoint_hint') : undefined} error={fprovErrs.endpoint_url} disabled={!isAdmin()} />
								<Field
									id="fprov-key"
									label={t('einv.api_key')}
									type="password"
									bind:value={fprovKey}
									autocomplete="off"
									dir="ltr"
									hint={fprov.has_api_key ? t('einv.api_key_set') : undefined}
									error={fprovErrs.api_key}
									disabled={!isAdmin()}
								/>
							</div>
						{/if}
						{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
					</form>
				</section>
			</div>
		{/if}
	{:else if tab === 'ai'}
		<AiSetup {cid} />
	{:else if tab === 'email'}
		{#if isAdmin()}
			<div class="stack loose">
				<SmtpSettings {cid} />
				<MailboxSettings {cid} />
				<AgentSettings {cid} />
			</div>
		{:else}<div class="alert">{t('smtp.admin_only')}</div>{/if}
	{:else if tab === 'packs'}
		{#if isAdmin()}<ReportPacks {cid} />{:else}<div class="alert">{t('mp.admin_only')}</div>{/if}
	{:else if tab === 'integrations'}
		<div class="stack loose">
			<Integrations {cid} />
			{#if isAdmin()}<Webhooks {cid} />{/if}
		</div>
	{:else if tab === 'services'}
		{#if isAdmin()}
			<div class="stack loose">
				<p class="muted">{t('svc.intro')}</p>
				<PhoneSettings {cid} />
				<MessengerBots {cid} />
				<MigrationApps {cid} />
				<BridgeSettings {cid} />
			</div>
		{:else}<div class="alert">{t('svc.admin_only')}</div>{/if}
	{:else if tab === 'plugins'}
		{#if isAdmin()}<PluginsSettings {cid} />{:else}<div class="alert">{t('plg.admin_only')}</div>{/if}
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
							<Field id="totp-code" label={t('auth.totp')} bind:value={totpCode} inputmode="numeric" autocomplete="one-time-code" maxlength={6} dir="ltr" />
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
				{#if !sessions}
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
		</section>
		<!-- Which build runs: only the vendor's signed release is the official product (docs/RELEASES.md). -->
		{#await get<{ build: Build }>('/api/health') then { build }}
			<section class="card stack" aria-labelledby="about-title">
				<div class="row between">
					<h2 id="about-title">{t('about.title')}</h2>
					<span class="badge {build.official ? 'ok' : 'warn'}">{t(build.official ? 'about.official' : 'about.community')}</span>
				</div>
				<p>{t('about.version', { v: build.version })}</p>
				<p class="muted">{t(build.official ? 'about.official_hint' : 'about.community_hint')}</p>
				<dl class="kv small">
					<dt>{t('about.commit')}</dt><dd class:mono={!!build.commit}>{build.commit || t('about.unknown')}</dd>
					<dt>{t('about.built')}</dt><dd>{build.built ? dateTime(build.built) : t('about.unknown')}</dd>
					<dt>{t('about.checksum')}</dt><dd class:mono={!!build.binary_sha256}>{build.binary_sha256 ?? t('about.unknown')}</dd>
				</dl>
				<a href="https://github.com/pwn-all/Fiscenvo/blob/main/docs/RELEASES.md" target="_blank" rel="noopener noreferrer">{t('about.verify')}</a>
			</section>
		{/await}
	{/if}
</div>

<style>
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
	@media (min-width: 640px) {
		.save-bar {
			bottom: var(--s2);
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
