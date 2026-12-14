<script lang="ts">
	// Opt-in AML profile. Cases stay on this server; the pack is a file, not a filing to goAML.
	import { page } from '$app/state';
	import { get, put } from '#lib/api.ts';
	import { downloadBlob, getBlob } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { errorText, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import Field from '#lib/components/Field.svelte';

	type Settings = { profile: string; window_days: number; enabled_on: string | null };
	type Case = { id: string; name: string | null; report_kind: string; status: string; due_on: string; goaml_ref: string | null };

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/aml`);
	let settings = $state<Settings | null>(null);
	let profile = $state('none');
	let enabled = $state('');
	let cases = $state<Case[] | null>(null);
	let evidence = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	const profiles = ['none', 'dpms', 'broker'];

	async function load() {
		try {
			const [s, list] = await Promise.all([get<Settings>(`${base}/settings`), get<Case[]>(`${base}/cases`)]);
			settings = s;
			profile = s.profile;
			enabled = s.enabled_on ?? '';
			cases = list;
			error = '';
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		cid;
		load();
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		try {
			settings = await put<Settings>(`${base}/settings`, { profile, enabled_on: enabled || null });
			toast(t('aml.save'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function file(c: Case) {
		busy = true;
		try {
			await put(`${base}/cases/${c.id}`, { status: 'filed', evidence: (evidence[c.id] ?? '').trim() });
			await load();
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function pack(c: Case, kind: 'pack' | 'goaml.xml') {
		try {
			const ext = kind === 'pack' ? 'csv' : 'xml';
			downloadBlob(await getBlob(`${base}/cases/${c.id}/${kind}`), `aml-${c.id}.${ext}`);
		} catch (err) {
			toastError(err);
		}
	}
</script>

<svelte:head><title>{t('aml.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('aml.title')}</h1>
			<p class="muted small">{t('aml.sub')}</p>
		</div>
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	{#if isAdmin()}
		<form class="card stack" onsubmit={save}>
			<Field id="aml-profile" label={t('aml.profile')} bind:value={profile} options={profiles.map((p) => ({ value: p, label: tc('aml.profile', p) }))} />
			<Field id="aml-from" label={t('aml.enabled')} type="date" bind:value={enabled} />
			<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{t('aml.save')}</button></div>
		</form>
	{:else if settings}
		<p class="card">{tc('aml.profile', settings.profile)}{#if settings.enabled_on} · <bdi>{date(settings.enabled_on)}</bdi>{/if}</p>
	{/if}

	<section class="card stack">
		<h2>{t('aml.cases')}</h2>
		<p class="small muted">{t('aml.pack_note')}</p>
		{#if !cases}
			<div class="skeleton" style="height: 80px"></div>
		{:else if !cases.length}
			<p class="muted">{t('aml.empty')}</p>
		{:else}
			<ul class="list">
				{#each cases as c (c.id)}
					<li class="stack tight">
						<div class="row between wrap">
							<span>{#if c.name}<strong>{c.name}</strong>{' · '}{/if}{tc('aml.kind', c.report_kind)} · {tc('aml.status', c.status)}</span>
							<span>{date(c.due_on)}</span>
						</div>
						<div class="row wrap">
							<button class="btn sm" type="button" onclick={() => pack(c, 'goaml.xml')}>XML</button>
							<button class="btn sm" type="button" onclick={() => pack(c, 'pack')}>{t('aml.pack')}</button>
						</div>
						{#if c.status !== 'filed' && isAdmin()}
							<label class="stack tight">
								<span class="small">{t('aml.evidence')}</span>
								<input bind:value={evidence[c.id]} />
							</label>
							<div class="row end"><button class="btn sm primary" type="button" disabled={busy} onclick={() => file(c)}>{t('aml.file')}</button></div>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>
