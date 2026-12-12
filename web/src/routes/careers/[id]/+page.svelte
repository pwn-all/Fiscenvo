<script lang="ts">
	// The public careers page (docs/PEOPLE.md): the open positions a company published, and an apply form. The
	// application is sealed by the server at once to the company's careers key; the CV must be a PDF or a
	// picture up to 3 MB. The consent text names the purpose and the retention period (UAE PDPL Art. 5, 6, 13).
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dataUrl } from '#lib/crm.ts';
	import type { CareersPage, Job } from '#lib/people.ts';
	import LangSwitch from '#lib/components/LangSwitch.svelte';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const CV_MAX = 3 * 1024 * 1024;
	let p = $state<CareersPage | null>(null);
	let problem = $state(false);
	let job = $state<(Job & { id: string }) | null>(null);
	let form = $state({ name: '', email: '', phone: '', message: '', consent: false, website: '' });
	let cv = $state<File | null>(null);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	let sent = $state(false);
	let failed = $state('');

	onMount(async () => {
		const res = await fetch(`/api/careers/${encodeURIComponent(page.params.id!)}`, { credentials: 'omit' }).catch(() => null);
		if (res?.ok) p = await res.json();
		else problem = true;
	});

	const brand = $derived(p?.brand_color && /^#[0-9a-f]{6}$/i.test(p.brand_color) ? p.brand_color : null);

	function choose(j: Job & { id: string }) {
		job = j;
		sent = false;
		errors = {};
		failed = '';
		queueMicrotask(() => document.getElementById('apply')?.scrollIntoView({ behavior: 'smooth' }));
	}

	async function apply(e: SubmitEvent) {
		e.preventDefault();
		if (!job) return;
		errors = {};
		failed = '';
		if (!cv) return void (errors = { cv: 'required' });
		if (cv.size > CV_MAX) return void (errors = { cv: 'too_large' });
		busy = true;
		try {
			const body = { ...form, job_id: job.id, cv: await dataUrl(cv), cv_name: cv.name, website: form.website || undefined };
			const res = await fetch(`/api/careers/${encodeURIComponent(page.params.id!)}/apply`, {
				method: 'POST',
				credentials: 'omit',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify(body)
			});
			if (res.ok) {
				sent = true;
				form = { name: '', email: '', phone: '', message: '', consent: false, website: '' };
				cv = null;
			} else {
				const err = await res.json().catch(() => ({}));
				if (err.fields) errors = err.fields;
				failed = res.status === 429 ? t('car.rate_limited') : err.fields ? '' : t('err.unknown');
			}
		} catch {
			failed = t('err.unknown');
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head>
	<title>{p ? t('car.title', { company: p.company }) : t('app.name')}</title>
	<meta name="referrer" content="no-referrer" />
</svelte:head>

<div class="careers" style:--brand={brand}>
	<header class="bar">
		<span class="strong">{p ? p.company : t('app.name')}</span>
		<LangSwitch compact />
	</header>

	{#if p}
		<main class="stack body">
			<section class="stack tight">
				<h1>{t('car.heading')}</h1>
				<p class="muted">{t('car.intro', { company: p.company })}</p>
			</section>

			{#if !p.jobs.length}
				<section class="card empty"><p>{t('car.none')}</p></section>
			{:else}
				<ul class="stack jobs">
					{#each p.jobs as j (j.id)}
						<li class="card stack tight" class:chosen={job?.id === j.id}>
							<div class="row between">
								<h2>{j.title}</h2>
								<button type="button" class="btn primary" onclick={() => choose(j)}>{t('car.apply')}</button>
							</div>
							<p class="small muted">{[j.department, j.location, j.contract_type ? tc('hrct', j.contract_type) : ''].filter(Boolean).join(' · ')}</p>
							{#if j.description}<p class="desc">{j.description}</p>{/if}
						</li>
					{/each}
				</ul>
			{/if}

			{#if job}
				<section class="card stack" id="apply">
					{#if sent}
						<div class="stack tight center-text" role="status">
							<Icon name="check" size={28} />
							<h2>{t('car.thanks')}</h2>
							<p class="muted">{t('car.thanks_sub', { company: p.company })}</p>
						</div>
					{:else}
						<h2>{t('car.apply_for', { title: job.title })}</h2>
						<form class="stack" onsubmit={apply} novalidate>
							<div class="grid c2">
								<Field id="car-name" label={t('car.f_name')} bind:value={form.name} autocomplete="name" error={errors.name} />
								<Field id="car-email" label={t('car.f_email')} type="email" bind:value={form.email} autocomplete="email" dir="ltr" error={errors.email} />
								<Field id="car-phone" label={t('car.f_phone')} type="tel" bind:value={form.phone} autocomplete="tel" optional dir="ltr" error={errors.phone} />
							</div>
							<Field id="car-msg" label={t('car.f_message')} type="textarea" rows={4} bind:value={form.message} optional error={errors.message} />
							<label class="stack tight small" for="car-cv">
								<span>{t('car.f_cv')}</span>
								<input id="car-cv" type="file" accept="application/pdf,image/png,image/jpeg" onchange={(e) => (cv = (e.currentTarget as HTMLInputElement).files?.[0] ?? null)} aria-describedby="car-cv-hint" />
								<span class="hint" id="car-cv-hint">{t('car.f_cv_hint')}</span>
								{#if errors.cv}<span class="err" role="alert">{tc('v', errors.cv)}</span>{/if}
							</label>
							<!-- A field people never see: a bot that fills it is thanked and nothing is kept. -->
							<div class="trap" aria-hidden="true"><label>Website <input tabindex="-1" autocomplete="off" bind:value={form.website} /></label></div>
							<label class="check consent">
								<input type="checkbox" bind:checked={form.consent} aria-invalid={!!errors.consent} />
								<span class="small">{t('car.consent', { company: p.company, n: p.retention_days })}</span>
							</label>
							{#if errors.consent}<span class="err" role="alert">{t('car.consent_required')}</span>{/if}
							{#if errors.job_id}<div class="alert danger" role="alert">{t('car.closed')}</div>{/if}
							{#if failed}<div class="alert danger" role="alert">{failed}</div>{/if}
							<div class="row end"><button class="btn primary" type="submit" disabled={busy}><Icon name="send" size={18} />{t('car.send')}</button></div>
						</form>
					{/if}
				</section>
			{/if}
			<footer class="small muted row"><Icon name="lock" size={14} />{t('car.secure')}</footer>
		</main>
	{:else if problem}
		<main class="center"><div class="card stack tight"><Icon name="alert" size={24} /><p>{t('car.gone')}</p></div></main>
	{:else}
		<main class="center"><p class="muted" aria-live="polite">{t('common.loading')}</p></main>
	{/if}
</div>

<style>
	.careers {
		min-height: 100dvh;
		display: flex;
		flex-direction: column;
		border-block-start: 4px solid var(--brand, var(--accent));
	}
	.bar {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--s2);
		padding: var(--s2) var(--s3);
	}
	.body {
		width: 100%;
		max-width: 860px;
		margin: 0 auto;
		padding: 0 var(--s2) var(--s4);
	}
	h1,
	h2 {
		margin: 0;
	}
	h2 {
		font-size: 1.15rem;
	}
	.jobs {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.chosen {
		border-color: var(--brand, var(--accent));
	}
	.desc {
		margin: 0;
		white-space: pre-wrap;
	}
	.trap {
		position: absolute;
		inset-inline-start: -10000px;
		width: 1px;
		height: 1px;
		overflow: hidden;
	}
	.consent {
		align-items: flex-start;
	}
	.consent input {
		margin-block-start: 4px;
	}
	.hint {
		color: var(--muted);
	}
	.err {
		color: var(--danger);
	}
	.center-text {
		align-items: center;
		text-align: center;
	}
	.center {
		flex: 1;
		display: grid;
		place-items: center;
		padding: var(--s3);
	}
	footer {
		gap: 6px;
	}
</style>
