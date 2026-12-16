<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { get, post } from '#lib/api.ts';
	import { emptyProfile, normalizeProfile, profileErrors, stepOf, validateStep } from '#lib/profile.ts';
	import { app, errorText, fieldErrors, isAdmin, loadMe } from '#lib/state.svelte.ts';
	import { isStep } from '#lib/setup.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { Company, CompanyProfile } from '#lib/types.ts';
	import Mark from '#lib/components/Mark.svelte';
	import LangSwitch from '#lib/components/LangSwitch.svelte';
	import StepLegal from '#lib/components/StepLegal.svelte';
	import StepTax from '#lib/components/StepTax.svelte';
	import StepAddress from '#lib/components/StepAddress.svelte';
	import StepBranding from '#lib/components/StepBranding.svelte';
	import RecoveryKit from '#lib/components/RecoveryKit.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Stepper from '#lib/components/Stepper.svelte';
	import SetupServices from '#lib/components/SetupServices.svelte';

	const DRAFT = 'wizard_draft';
	// Steps 1–5 create the company; the last, "Set up services", follows the recovery key (owners and admins,
	// also reached from the bell's "Finish setting up" as /onboarding?company=…; `&step=…` opens one step).
	const STEPS = ['wiz.step1', 'wiz.step2', 'wiz.step3', 'wiz.step4', 'wiz.step5', 'onb.step'] as const;
	const setupCid = $derived(page.url.searchParams.get('company'));
	const focusStep = $derived.by(() => {
		const s = page.url.searchParams.get('step');
		return isStep(s) ? s : null;
	});
	let servicesReady = $state(false);

	let profile = $state<CompanyProfile>(emptyProfile());
	let logo = $state<string | null>(null);
	let step = $state(1);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	let error = $state('');
	let created = $state<{ company: Company; recovery_key: string } | null>(null);
	let heading = $state<HTMLElement>();

	onMount(() => {
		loadMe().catch(() => {}); // 401 redirects to /login inside api()
		if (setupCid) return;
		try {
			const saved = JSON.parse(sessionStorage.getItem(DRAFT) ?? 'null');
			if (saved) {
				profile = { ...emptyProfile(), ...saved.profile };
				logo = saved.logo ?? null;
				step = saved.step ?? 1;
			}
		} catch {
			/* corrupt draft: start over */
		}
	});

	// Draft survives reloads within this tab only (sessionStorage), never the recovery key.
	$effect(() => {
		if (!created && !setupCid) sessionStorage.setItem(DRAFT, JSON.stringify({ profile, logo, step }));
	});

	$effect(() => {
		const id = setupCid;
		if (id) untrack(() => openServices(id));
	});

	async function openServices(id: string) {
		servicesReady = false;
		try {
			if (app.company?.id !== id) app.company = await get<Company>(`/api/companies/${id}`);
			if (!isAdmin()) return void goto(`/c/${id}`, { replaceState: true });
			servicesReady = true;
		} catch (e) {
			error = errorText(e);
		}
	}

	// After a failed "Next", re-validate as the user types so fixed fields clear immediately.
	let attempted = $state(false);
	$effect(() => {
		if (attempted) errors = validateStep(step, profile);
	});

	function go(n: number) {
		step = n;
		attempted = false;
		errors = {};
		heading?.focus();
		scrollTo({ top: 0 });
	}

	function next() {
		errors = validateStep(step, profile);
		attempted = Object.keys(errors).length > 0;
		if (attempted) return;
		go(step + 1);
	}

	async function create() {
		for (let s = 1; s <= 4; s++) {
			const e = validateStep(s, profile);
			if (Object.keys(e).length) {
				go(s);
				errors = e;
				return;
			}
		}
		busy = true;
		error = '';
		try {
			created = await post<{ company: Company; recovery_key: string }>('/api/companies', {
				profile: normalizeProfile(profile),
				logo: logo ?? undefined,
				// A registrant starts with corrections by adjusting entries only (FTA checklist 2.23); Services can turn it off.
				adjusting_entries_only: profile.vat_registered
			});
			sessionStorage.removeItem(DRAFT);
		} catch (e) {
			error = errorText(e);
			const fields = profileErrors(fieldErrors(e));
			const first = Object.keys(fields)[0];
			if (first) {
				go(stepOf(first));
				errors = fields;
			}
		} finally {
			busy = false;
		}
	}

	async function finish() {
		await loadMe();
		app.company = created!.company;
		await goto(`/onboarding?company=${created!.company.id}`, { replaceState: true });
	}

	type Row = [string, string | undefined];
	const review = $derived<{ title: string; step: number; rows: Row[] }[]>([
		{
			title: t('wiz.step1'),
			step: 1,
			rows: [
				[t('f.legal_name'), profile.legal_name],
				[t('f.legal_name_ar'), profile.legal_name_ar],
				[t('f.trade_name'), profile.trade_name],
				[t('f.legal_form'), tc('legal_form', profile.legal_form)],
				[tc('legal_id_type', profile.legal_id_type), profile.legal_id],
				[t('f.legal_id_authority'), profile.legal_id_authority]
			]
		},
		{
			title: t('wiz.step2'),
			step: 2,
			rows: [
				[t('f.vat_registered'), profile.vat_registered ? t('common.yes') : t('common.no')],
				[t('onb.corrections.title'), profile.vat_registered ? t('common.yes') : t('common.no')],
				[t('f.trn'), profile.trn],
				[t('f.tin'), profile.tin],
				[t('f.ct_trn'), profile.ct_trn],
				[t('f.lei'), profile.lei],
				[t('f.duns'), profile.duns]
			]
		},
		{
			title: t('wiz.step3'),
			step: 3,
			rows: [
				[
					t('cust.address'),
					[profile.address.building, profile.address.street, profile.address.city, tc('emirate', profile.address.emirate), profile.address.country]
						.filter(Boolean)
						.join(', ')
				],
				[t('f.phone'), profile.phone],
				[t('f.email'), profile.email],
				[t('f.website'), profile.website]
			]
		},
		{
			title: t('wiz.step4'),
			step: 4,
			rows: [
				[t('f.invoice_prefix'), profile.invoice_prefix],
				[t('f.payment_terms_days'), String(profile.payment_terms_days)],
				[t('f.iban'), profile.bank?.iban]
			]
		}
	]);
</script>

<svelte:head><title>{t('wiz.title')} · {t('app.name')}</title></svelte:head>

<div class="wrap">
	<header class="top row between">
		<span class="row brand"><Mark size={28} /><strong>{t('app.name')}</strong></span>
		<LangSwitch compact />
	</header>

	<main class="page narrow">
		{#if setupCid}
			<div class="stack tight intro"><h1>{t('wiz.title')}</h1></div>
			<div class="progress">
				<Stepper steps={STEPS.map((key) => ({ label: t(key), done: true, disabled: true }))} current={STEPS.length} onpick={() => {}} />
			</div>
			{#if servicesReady}
				<SetupServices cid={setupCid} focus={focusStep} onfinish={() => goto(`/c/${setupCid}`)} />
			{:else if error}
				<div class="alert danger" role="alert">{error}</div>
			{:else}
				<div class="skeleton" style="height: 320px"></div>
			{/if}
		{:else if created}
			<div class="card">
				<RecoveryKit recoveryKey={created.recovery_key} companyName={profile.legal_name} oncontinue={finish} />
			</div>
		{:else}
			<div class="stack tight intro">
				<h1 tabindex="-1" bind:this={heading}>{t('wiz.title')}</h1>
				<p class="muted">{t('wiz.sub')}</p>
			</div>

			<div class="progress">
				<Stepper steps={STEPS.map((key, i) => ({ label: t(key), done: i + 1 < step, disabled: i + 1 > step }))} current={step} onpick={go} />
			</div>

			<form
				class="card stack loose"
				novalidate
				onsubmit={(e) => {
					e.preventDefault();
					if (step < 5) next();
					else create();
				}}
			>
				<h2>{t(STEPS[step - 1])}</h2>
				{#if Object.keys(errors).length}<div class="alert danger" role="alert">{t('common.fix_errors')}</div>{/if}
				{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

				{#if step === 1}
					<StepLegal bind:profile {errors} />
				{:else if step === 2}
					<StepTax bind:profile {errors} />
				{:else if step === 3}
					<StepAddress bind:profile {errors} />
				{:else if step === 4}
					<StepBranding bind:profile bind:logo {errors} />
				{:else}
					<div class="stack">
						{#if logo}<img class="logo" src={logo} alt={t('f.logo')} />{/if}
						{#each review as section (section.step)}
							<section class="review">
								<div class="row between">
									<h3>{section.title}</h3>
									<button type="button" class="btn ghost sm" onclick={() => go(section.step)}><Icon name="edit" size={16} />{t('common.edit')}</button>
								</div>
								<dl>
									{#each section.rows.filter((r) => r[1]) as [k, v] (k)}
										<dt>{k}</dt>
										<dd>{v}</dd>
									{/each}
								</dl>
							</section>
						{/each}
						<div class="alert row"><Icon name="lock" size={18} /><span class="grow">{t('wiz.keys_note')}</span></div>
					</div>
				{/if}

				<div class="row between actions">
					{#if step > 1}
						<button type="button" class="btn" onclick={() => go(step - 1)}>{t('common.back')}</button>
					{:else}<span></span>{/if}
					<button type="submit" class="btn primary" disabled={busy}>
						{#if step < 5}{t('common.next')}{:else if busy}{t('wiz.creating')}{:else}{t('wiz.create')}{/if}
					</button>
				</div>
			</form>
		{/if}
	</main>
</div>

<style>
	.top {
		padding: var(--s2);
	}
	.brand {
		gap: 10px;
	}
	.intro {
		margin-block-end: var(--s3);
	}
	h1:focus {
		outline: none;
	}
	.progress {
		margin-block-end: var(--s2);
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	.review {
		padding-block: var(--s2);
		border-block-end: 1px solid var(--border);
	}
	dl {
		display: grid;
		grid-template-columns: minmax(120px, 40%) 1fr;
		gap: 6px 16px;
		margin: var(--s1) 0 0;
		font-size: 0.92rem;
	}
	dt {
		color: var(--muted);
	}
	dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	.logo {
		max-width: 120px;
		max-height: 80px;
		object-fit: contain;
	}
</style>
