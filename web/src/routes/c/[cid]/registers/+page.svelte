<script lang="ts">
	// Shareholders and beneficial owners (Cabinet Decision 109/2023). Owners and admins edit; the row is sealed.
	import { page } from '$app/state';
	import { get, put } from '#lib/api.ts';
	import { latest } from '#lib/latest.ts';
	import { downloadBlob, getBlob } from '#lib/api.ts';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, today } from '#lib/format.ts';
	import { errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { lacking } from '#lib/validators.ts';
	import Field from '#lib/components/Field.svelte';

	type Person = {
		name: string; kind: string; percent: string; control?: boolean; senior?: boolean;
		owners?: Person[]; represented?: Person;
		nationality?: string; birth?: string; birth_place?: string; address?: string;
		id_number?: string; id_country?: string; id_issued?: string; id_expiry?: string;
	};
	type Held = { id: string; effective_on: string; ended_on: string | null; person: Person };
	type Owner = { name: string; percent: string; basis: string; complete: boolean };
	type Saved = { effective_on: string; due_on: string; beneficial: Owner[]; warn: boolean; filing: boolean };

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/registers`);
	const blank = (): Person => ({ name: '', kind: 'natural', percent: '', control: false, senior: false, owners: [] });
	let people = $state<Held[] | null>(null);
	let owners = $state<Owner[] | null>(null);
	let warn = $state(false);
	let unexplained = $state<{ name: string; percent: string }[]>([]);
	let rows = $state<Person[]>([blank()]);
	let effective = $state(today());
	let asOf = $state('');
	let jurisdiction = $state('mainland');
	let endError = $state('');
	let dissolvedOn = $state('');
	let savedEnd = $state('');
	let saved = $state<Saved | null>(null);
	let error = $state('');
	let busy = $state(false);

	const kinds = ['mainland', 'difc', 'adgm', 'financial_free_zone', 'government'];

	const last = latest();
	async function load() {
		try {
			const q = asOf ? `?as_of=${asOf}` : '';
			const [list, cfg, bos] = await last(Promise.all([
				get<{ people: Held[] }>(`${base}/shareholders${q}`),
				get<{ jurisdiction: string; dissolved_on?: string | null }>(`${base}/settings`),
				get<{ beneficial: Owner[]; warn: boolean; unexplained: { name: string; percent: string }[] }>(`${base}/beneficial${q}`)
			]));
			people = list.people;
			owners = bos.beneficial;
			warn = bos.warn;
			unexplained = bos.unexplained;
			jurisdiction = cfg.jurisdiction || 'mainland';
			endError = '';
			dissolvedOn = savedEnd = cfg.dissolved_on ?? '';
			// A change starts from the register in force: edit what moved rather than typing everyone again.
			if (!asOf) rows = list.people.length ? list.people.map((p) => ({ ...blank(), ...p.person, percent: String(p.person.percent), owners: (p.person.owners ?? []).map((o) => ({ ...blank(), ...o, percent: String(o.percent) })) })) : [blank()];
			error = '';
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		cid;
		load();
	});

	async function saveSettings() {
		busy = true;
		try {
			endError = '';
			await put(`${base}/settings`, {
				jurisdiction,
				dissolved_on: dissolvedOn === savedEnd ? undefined : dissolvedOn || null
			});
			toast(t('reg.save_settings'));
			await load();
		} catch (e) {
			endError = fieldErrors(e).dissolved_on ?? '';
			if (!endError) toastError(e);
		} finally {
			busy = false;
		}
	}

	/** Whether anything was entered for a person: a row left as it was added goes; any other is saved or asked for its name. */
	const typed = (p: Person): boolean =>
		Object.entries(p).some(([k, v]) => (k === 'owners' ? (v as Person[]).some(typed) : k !== 'kind' && (typeof v === 'string' ? !!v.trim() : !!v)));
	let errors = $state<Record<string, string>>({});

	const clean = (p: Person): Person => ({
		...p,
		id_number: p.id_number?.trim() || undefined,
		name: p.name.trim(),
		kind: p.kind,
		percent: p.percent,
		control: !!p.control,
		senior: !!p.senior,
		owners: p.kind === 'legal' ? (p.owners ?? []).map(clean) : []
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		rows = rows.filter(typed);
		for (const r of rows) r.owners = (r.owners ?? []).filter(typed);
		const people = rows.map(clean);
		errors = { ...lacking('people', people, 'name'), ...Object.assign({}, ...people.map((r, i) => lacking(`people.${i}.owners`, r.owners!, 'name'))) };
		if (!rows.length) rows = [blank()];
		if (Object.keys(errors).length) return toast(t('common.fix_errors'), 'err');
		busy = true;
		try {
			const next = await put<Saved>(`${base}/shareholders`, { effective_on: effective, people });
			saved = next;
			toast(t('reg.save'));
			await load();
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function exp(format: 'pdf' | 'xlsx') {
		const q = new URLSearchParams({ format, lang: i18n.locale === 'ar' ? 'ar' : 'en' });
		if (asOf) q.set('as_of', asOf);
		try {
			downloadBlob(await getBlob(`${base}/export?${q}`), `register-${asOf || 'current'}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}
</script>

{#snippet particulars(person: Person, prefix: string, path: string, withId = false)}
	<details class="stack tight" open={!!(errors[`${path}.id_country`] || (withId && errors[`${path}.id_number`]))}>
		<summary>{t('reg.details')}</summary>
		<div class="grid c2">
			<Field id="{prefix}-nationality" label={t('reg.nationality')} bind:value={person.nationality} maxlength={100} />
			<Field id="{prefix}-birth" label={t('reg.birth')} bind:value={person.birth} type="date" />
			<Field id="{prefix}-birth_place" label={t('reg.birth_place')} bind:value={person.birth_place} maxlength={200} />
			<Field id="{prefix}-address" label={t('reg.address')} bind:value={person.address} maxlength={500} />
			<!-- Shareholders and owners have the ID beside their name; only the represented person enters it here. -->
			{#if withId}<Field id="{prefix}-id_number" label={t('reg.id_number')} bind:value={person.id_number} maxlength={50} dir="ltr" error={errors[`${path}.id_number`]} />{/if}
			<Field id="{prefix}-id_country" label={t('reg.id_country')} bind:value={person.id_country} maxlength={100} error={errors[`${path}.id_country`]} />
			<Field id="{prefix}-id_issued" label={t('reg.id_issued')} bind:value={person.id_issued} type="date" />
			<Field id="{prefix}-id_expiry" label={t('reg.id_expiry')} bind:value={person.id_expiry} type="date" />
		</div>
	</details>
{/snippet}

<svelte:head><title>{t('reg.title')} · {t('app.name')}</title></svelte:head>

<div class="page stack">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('reg.title')}</h1>
			<p class="muted small">{t('reg.sub')}</p>
		</div>
		<div class="row wrap">
			<button class="btn" type="button" onclick={() => exp('pdf')}>{t('reg.export')} PDF</button>
			<button class="btn" type="button" onclick={() => exp('xlsx')}>{t('reg.export')} XLSX</button>
		</div>
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	<section class="card stack">
		<div class="grid c2">
			<Field id="reg-asof" label={t('reg.as_of')} type="date" bind:value={asOf} />
			<Field id="reg-jur" label={t('reg.jurisdiction')} bind:value={jurisdiction} options={kinds.map((k) => ({ value: k, label: tc('reg.jurisdiction', k) }))} />
			<Field id="reg-end" label={t('reg.end')} type="date" optional bind:value={dissolvedOn} max={today()} error={endError} hint={t('reg.end_hint')} />
		</div>
		<div class="row end">
			<button class="btn" type="button" onclick={load}>{t('reg.as_of')}</button>
			<button class="btn" type="button" disabled={busy} onclick={saveSettings}>{t('reg.save_settings')}</button>
		</div>
	</section>

	{#if saved}
		<div class="alert {saved.filing ? 'warn' : 'ok'}" role="status">
			{#if saved.filing}{t('reg.filing_due', { date: date(saved.due_on) })}{:else}{t('reg.exempt')}{/if}
		</div>
	{/if}
	{#if warn}<div class="alert warn" role="status">{t('reg.warn')}</div>{/if}

	<section class="card stack">
		<h2>{t('reg.owners')}</h2>
		{#if owners?.some((owner) => !owner.complete)}<p class="alert warn" dir="auto">{t('reg.incomplete')}</p>{/if}
		{#each unexplained as u (u.name)}<p class="alert warn" dir="auto">{t('reg.unexplained', { name: u.name, percent: u.percent })}</p>{/each}
		<p class="muted small" dir="auto">{t('reg.summary')}</p>
		{#if !owners}
			<div class="skeleton" style="height: 48px"></div>
		{:else if !owners.length}
			<p class="muted">{t('reg.owners_empty')}</p>
		{:else}
			<ul class="list">
				{#each owners as b, index (index)}
					<li class="row between wrap"><span>{b.name}</span><span><bdi dir="ltr">{b.percent}%</bdi> · {tc('reg.basis', b.basis)}</span></li>
				{/each}
			</ul>
		{/if}
	</section>

	<section class="card stack">
		<h2>{t('reg.title')}</h2>
		{#if !people}
			<div class="skeleton" style="height: 80px"></div>
		{:else if !people.length}
			<p class="muted">{t('reg.empty')}</p>
		{:else}
			<ul class="list">
				{#each people as p (p.id)}
					<li class="row between wrap">
						<span>{p.person.name} <span class="badge">{tc('reg.kind', p.person.kind)}</span></span>
						<span><bdi dir="ltr">{p.person.percent}%</bdi> · <bdi>{date(p.effective_on)}</bdi></span>
					</li>
				{/each}
			</ul>
		{/if}
	</section>

	<form class="card stack" onsubmit={save}>
		<Field id="reg-effective" label={t('reg.effective')} type="date" bind:value={effective} max={savedEnd || undefined} />
		<p class="small muted">{t('reg.id_hint')}</p>
		{#each rows as row, i (i)}
			<fieldset class="stack tight person">
				<div class="grid c2">
					<Field id="reg-name-{i}" label={t('reg.name')} bind:value={row.name} error={errors[`people.${i}.name`]} />
					<Field id="reg-id-{i}" label={t('reg.id_number')} bind:value={row.id_number} maxlength={50} dir="ltr" error={errors[`people.${i}.id_number`]} />
					<Field id="reg-kind-{i}" label={t('reg.kind')} bind:value={row.kind} options={[{ value: 'natural', label: t('reg.kind.natural') }, { value: 'legal', label: t('reg.kind.legal') }]} />
					<Field id="reg-pct-{i}" label={t('reg.percent')} bind:value={row.percent} dir="ltr" inputmode="decimal" />
				</div>
				{#if row.kind === 'natural'}
					<div class="row wrap">
						<label class="check"><input type="checkbox" bind:checked={row.control} />{t('reg.control')}</label>
						<label class="check"><input type="checkbox" bind:checked={row.senior} />{t('reg.senior')}</label>
					</div>
					{@render particulars(row, `reg-${i}`, `people.${i}`)}
				{:else}
					<div class="grid c2"><Field id="reg-{i}-id_country" label={t('reg.id_country')} bind:value={row.id_country} maxlength={100} error={errors[`people.${i}.id_country`]} optional /></div>
					<div class="stack tight owners">
						<span class="small muted">{t('reg.owners_of', { name: row.name || t('reg.kind.legal') })}</span>
						{#each row.owners ?? [] as o, j (j)}
							<div class="grid c2">
								<Field id="reg-o-name-{i}-{j}" label={t('reg.name')} bind:value={o.name} error={errors[`people.${i}.owners.${j}.name`]} />
								<Field id="reg-o-id-{i}-{j}" label={t('reg.id_number')} bind:value={o.id_number} maxlength={50} dir="ltr" error={errors[`people.${i}.owners.${j}.id_number`]} />
								<Field id="reg-o-kind-{i}-{j}" label={t('reg.kind')} bind:value={o.kind} options={[{ value: 'natural', label: t('reg.kind.natural') }, { value: 'legal', label: t('reg.kind.legal') }]} />
								<Field id="reg-o-pct-{i}-{j}" label={t('reg.percent')} bind:value={o.percent} dir="ltr" inputmode="decimal" />
								{#if o.kind === 'legal'}<Field id="reg-o-{i}-{j}-id_country" label={t('reg.id_country')} bind:value={o.id_country} maxlength={100} error={errors[`people.${i}.owners.${j}.id_country`]} optional />{/if}
							</div>
							{#if o.kind === 'natural'}{@render particulars(o, `reg-o-${i}-${j}`, `people.${i}.owners.${j}`)}{/if}
						{/each}
						<div><button class="btn sm" type="button" onclick={() => (row.owners = [...(row.owners ?? []), blank()])}>{t('reg.add_owner')}</button></div>
					</div>
				{/if}
				{#if row.represented?.kind === 'natural'}
					<div class="stack tight"><strong>{row.represented.name}</strong>{@render particulars(row.represented, `reg-rep-${i}`, `people.${i}.represented.0`, true)}</div>
				{/if}
				{#if rows.length > 1}
					<div class="row end"><button class="btn sm" type="button" onclick={() => (rows = rows.filter((_, k) => k !== i))}>{t('reg.remove')}</button></div>
				{/if}
			</fieldset>
		{/each}
		<div class="row between wrap">
			<button class="btn" type="button" onclick={() => (rows = [...rows, blank()])}>{t('reg.add')}</button>
			<button class="btn primary" type="submit" disabled={busy}>{t('reg.save')}</button>
		</div>
	</form>
</div>

<style>
	.page-head {
		margin-block-end: 0;
	}
	@media (max-width: 639px) {
		.page {
			padding-block-end: calc(var(--s5) + var(--s2));
		}
	}
	.person {
		border: 0;
		padding: 0;
		margin: 0;
		padding-block-end: 12px;
		border-block-end: 1px solid var(--border);
	}
	.owners {
		padding-inline-start: 16px;
		border-inline-start: 2px solid var(--border-strong);
	}
</style>
