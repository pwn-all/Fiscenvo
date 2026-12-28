<script lang="ts">
	// Settings → E-invoicing (and the onboarding step): the mandate as it applies to the company (docs/E-INVOICING.md
	// "Your phase and go-live"): its phase and dates, the readiness checklist (MoF E-invoicing Guidelines App. 2) with
	// the data e-invoices still miss, and changes of registered data to report to the FTA and the provider.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Picker from './Picker.svelte';

	type Change = {
		id: string;
		changed_on: string;
		fields: string[];
		fta_confirmed_on?: string | null;
		asp_notified_on?: string | null;
		evidence?: string | null;
		fta_due?: string | null;
		asp_due?: string | null;
		open: boolean;
		exposure_aed?: string | null;
	};
	type Profile = {
		phase: 'auto' | 'government' | 'b2c_only';
		revenue_aed?: string | null;
		revenue_year_end?: string | null;
		evidence?: string | null;
		non_taxable_from?: string | null;
		vat_due_from?: string | null;
		voluntary_from?: string | null;
		pilot: boolean;
		asp_appointed_on?: string | null;
		emaratax_onboarded_on?: string | null;
		participant_confirmed: boolean;
		pint_rules: 'current' | 'legacy';
		changes: Change[];
	};
	type Scope = {
		phase: 'large' | 'standard' | 'government' | 'b2c_only' | 'non_taxable_individual';
		revenue?: { amount_aed: string; from?: string | null; to: string; source: string } | null;
		asp_by?: string | null;
		mandatory_from?: string | null;
		live_from?: string | null;
	};
	type Gap = { id: string; name: string; missing: string[] };
	type Readiness = { checklist: { item: string; done: boolean }[]; company: string[]; customers: Gap[]; items: Gap[] };

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}`);
	let scope = $state<Scope | null>(null);
	let changes = $state<Change[]>([]);
	let ready = $state<Readiness | null>(null);
	let form = $state({ phase: 'auto', nonTaxable: '', vatDue: '', revenue: '', yearEnd: '', evidence: '', voluntary: '', pilot: false, asp: '', emaratax: '', participant: false, pintRules: 'current' });
	// The PINT AE releases the server supports (`pint_ae::VERSIONS`): { current: '1.0.5', legacy: '1.0.4' }.
	let versions = $state<Record<string, string>>({});
	let errs = $state<Record<string, string>>({});
	let busy = $state('');
	let told = $state<Record<string, { fta: string; asp: string; evidence: string }>>({});

	function fill(r: { profile: Profile; scope: Scope; pint_versions: Record<string, string> }) {
		const p = r.profile;
		scope = r.scope;
		versions = r.pint_versions;
		changes = p.changes;
		form = {
			phase: p.phase,
			nonTaxable: p.non_taxable_from ?? '',
			vatDue: p.vat_due_from ?? '',
			revenue: p.revenue_aed ?? '',
			yearEnd: p.revenue_year_end ?? '',
			evidence: p.evidence ?? '',
			voluntary: p.voluntary_from ?? '',
			pilot: p.pilot,
			asp: p.asp_appointed_on ?? '',
			emaratax: p.emaratax_onboarded_on ?? '',
			participant: p.participant_confirmed,
			pintRules: p.pint_rules
		};
		told = Object.fromEntries(p.changes.map((c) => [c.id, { fta: c.fta_confirmed_on ?? '', asp: c.asp_notified_on ?? '', evidence: c.evidence ?? '' }]));
	}

	let failed = $state('');
	async function load() {
		try {
			const [p, r] = await Promise.all([get<{ profile: Profile; scope: Scope; pint_versions: Record<string, string> }>(`${base}/einvoicing/profile`), get<Readiness>(`${base}/einvoicing/readiness`)]);
			fill(p);
			ready = r;
			failed = '';
		} catch (e) {
			if (scope) toastError(e);
			else failed = errorText(e);
		}
	}
	onMount(load);

	const opt = (s: string) => s.trim() || undefined;
	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = 'save';
		try {
			const revenue = decimalInput(form.revenue).trim();
			const body = {
				phase: form.phase,
				non_taxable_from: form.phase === 'auto' ? opt(form.nonTaxable) : undefined,
				vat_due_from: form.phase === 'auto' && form.nonTaxable ? opt(form.vatDue) : undefined,
				revenue_aed: form.phase === 'auto' ? revenue || undefined : undefined,
				revenue_year_end: form.phase === 'auto' && revenue ? opt(form.yearEnd) : undefined,
				evidence: form.phase === 'auto' && revenue ? opt(form.evidence) : undefined,
				voluntary_from: opt(form.voluntary),
				pilot: !!opt(form.voluntary) && form.pilot,
				asp_appointed_on: opt(form.asp),
				emaratax_onboarded_on: opt(form.emaratax),
				participant_confirmed: form.participant,
				pint_rules: form.pintRules
			};
			fill(await put<{ profile: Profile; scope: Scope; pint_versions: Record<string, string> }>(`${base}/einvoicing/profile`, body));
			errs = {};
			toast(t('mnd.saved'));
			ready = await get<Readiness>(`${base}/einvoicing/readiness`);
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function record(c: Change) {
		const x = told[c.id];
		busy = c.id;
		try {
			const saved = await put<Change>(`${base}/einvoicing/changes/${c.id}`, { fta_confirmed_on: opt(x.fta), asp_notified_on: opt(x.asp), evidence: opt(x.evidence) });
			changes = changes.map((o) => (o.id === c.id ? saved : o));
			toast(t('mnd.chg.saved'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	const phases = $derived(
		(['auto', 'government', 'b2c_only'] as const).map((p) => ({ value: p, label: tc('mnd.phase', p), hint: t(`mnd.phase.${p}_hint`) }))
	);
	const releases = $derived(
		(['current', 'legacy'] as const).map((k) => ({ value: k, label: t(`pv.${k}`, { version: versions[k] ?? '' }), hint: t(`pv.${k}_hint`) }))
	);
	const missing = (g: string[]) => g.map((m) => tc('mnd.miss', m)).join(', ');
	const gaps = $derived(!!ready && (ready.company.length > 0 || ready.customers.length > 0 || ready.items.length > 0));
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('mnd.title')}</h2>
		<p class="small muted">{t('mnd.intro')}</p>
	</div>
	{#if failed}
		<div class="alert danger row between wrap" role="alert">{failed}<button class="btn sm" onclick={load}>{t('common.retry')}</button></div>
	{:else if !scope}
		<div class="skeleton" style="height: 96px"></div>
	{:else}
		<div class="facts">
			<div class="stack tight">
				<span class="label">{t('mnd.your_phase')}</span>
				<span class="strong">{tc('mnd.scope', scope.phase)}</span>
				{#if scope.revenue}
					<span class="small muted">
						{t('mnd.revenue_basis', {
							amount: money(scope.revenue.amount_aed),
							period: scope.revenue.from ? `${date(scope.revenue.from)} – ${date(scope.revenue.to)}` : date(scope.revenue.to),
							source: tc('mnd.source', scope.revenue.source)
						})}
					</span>
				{/if}
			</div>
			{#if scope.asp_by}<div class="stack tight"><span class="label">{t('mnd.asp_by')}</span><span class="strong">{date(scope.asp_by)}</span></div>{/if}
			{#if scope.mandatory_from}<div class="stack tight"><span class="label">{t('mnd.mandatory_from')}</span><span class="strong">{date(scope.mandatory_from)}</span></div>{/if}
			{#if scope.live_from && scope.live_from !== scope.mandatory_from}
				<div class="stack tight"><span class="label">{t('mnd.live_from')}</span><span class="strong">{date(scope.live_from)}</span></div>
			{/if}
		</div>

		<form class="stack" onsubmit={save} novalidate>
			<Picker id="mnd-phase" label={t('mnd.phase_label')} bind:value={form.phase} options={phases} error={errs.phase} disabled={!isAdmin()} />
			{#if form.phase === 'auto'}
				<fieldset class="stack tight" disabled={!isAdmin()}>
					<legend class="label">{t('mnd.revenue_title')}</legend>
					<Field id="mnd-natural" label={t('mnd.natural')} type="date" bind:value={form.nonTaxable} optional hint={t('mnd.natural_hint')} error={errs.non_taxable_from} />
					{#if form.nonTaxable}
						<Field id="mnd-vat-due" label={t('mnd.vat_due')} type="date" bind:value={form.vatDue} optional error={errs.vat_due_from} />
					{/if}
					<p class="hint">{t('mnd.revenue_hint')}</p>
					<div class="grid c3">
						<Field id="mnd-revenue" label={t('mnd.revenue_aed')} bind:value={form.revenue} inputmode="decimal" dir="ltr" optional error={errs.revenue_aed} />
						<Field id="mnd-year-end" label={t('mnd.revenue_year_end')} type="date" bind:value={form.yearEnd} optional={!form.revenue.trim()} error={errs.revenue_year_end} />
						<Field id="mnd-evidence" label={t('mnd.evidence')} bind:value={form.evidence} optional placeholder={t('mnd.evidence_ph')} error={errs.evidence} />
					</div>
				</fieldset>
			{/if}
			<fieldset class="stack tight" disabled={!isAdmin()}>
				<legend class="label">{t('mnd.onboarding')}</legend>
				<div class="grid c3">
					<Field id="mnd-voluntary" label={t('mnd.voluntary_from')} type="date" bind:value={form.voluntary} optional hint={t('mnd.voluntary_hint')} error={errs.voluntary_from} />
					<Field id="mnd-asp" label={t('mnd.asp_appointed_on')} type="date" bind:value={form.asp} optional error={errs.asp_appointed_on} />
					<Field id="mnd-emaratax" label={t('mnd.emaratax_onboarded_on')} type="date" bind:value={form.emaratax} optional error={errs.emaratax_onboarded_on} />
				</div>
				{#if form.voluntary}
					<label class="check"><input type="checkbox" bind:checked={form.pilot} /><span>{t('mnd.pilot')}</span></label>
				{/if}
				<label class="check"><input type="checkbox" bind:checked={form.participant} /><span>{t('mnd.participant_confirmed')}</span></label>
			</fieldset>
			<Picker id="mnd-pint" label={t('pv.title')} bind:value={form.pintRules} options={releases} hint={t('pv.intro')} error={errs.pint_rules} disabled={!isAdmin()} />
			{#if isAdmin()}
				<div class="row end actions">
					<button class="btn primary" type="submit" disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
				</div>
			{/if}
		</form>
	{/if}
</section>

{#if ready}
	<section class="card stack">
		<div class="stack tight">
			<h2>{t('mnd.ready.title')}</h2>
			<p class="small muted">{t('mnd.ready.intro')}</p>
		</div>
		<ul class="checklist">
			{#each ready.checklist as c (c.item)}
				<li class:done={c.done}>
					<span class="tick" aria-hidden="true"><Icon name={c.done ? 'check' : 'clock'} size={16} /></span>
					<span>{tc('mnd.ready', c.item)}</span>
					<span class="sr-only">{c.done ? t('mnd.ready.done') : t('mnd.ready.todo')}</span>
				</li>
			{/each}
		</ul>
		<h3>{t('mnd.gaps.title')}</h3>
		{#if !gaps}
			<p class="small"><span class="badge ok">{t('mnd.gaps.none')}</span></p>
		{:else}
			{#if ready.customers.some((c) => c.missing.includes('tin'))}<p class="small muted">{t('mnd.gaps.tin_hint')}</p>{/if}
			<ul class="gaps stack tight small">
				{#if ready.company.length}
					<li><a href="/c/{cid}/settings?tab=company">{t('mnd.gaps.company')}</a>: {missing(ready.company)}</li>
				{/if}
				{#each ready.customers.slice(0, 8) as c (c.id)}
					<li><a href="/c/{cid}/customers/{c.id}">{c.name}</a>: {missing(c.missing)}</li>
				{/each}
				{#if ready.customers.length > 8}<li class="muted">{t('mnd.gaps.more_customers', { n: ready.customers.length - 8 })}</li>{/if}
				{#each ready.items.slice(0, 8) as i (i.id)}
					<li><a href="/c/{cid}/items">{i.name}</a>: {missing(i.missing)}</li>
				{/each}
				{#if ready.items.length > 8}<li class="muted">{t('mnd.gaps.more_items', { n: ready.items.length - 8 })}</li>{/if}
			</ul>
		{/if}
	</section>
{/if}

{#if changes.length}
	<section class="card stack">
		<div class="stack tight">
			<h2>{t('mnd.chg.title')}</h2>
			<p class="small muted">{t('mnd.chg.intro')}</p>
		</div>
		<ul class="list changes">
			{#each changes as c (c.id)}
				<li class="stack tight">
					<div class="row between wrap">
						<span class="strong">{c.fields.map((f) => tc('mnd.fld', f)).join(', ')}</span>
						<span class="badge {c.open ? 'warn' : 'ok'}">{c.open ? t('mnd.chg.open') : t('mnd.chg.done')}</span>
					</div>
					<span class="small muted">
						{t('mnd.chg.changed_on', { date: date(c.changed_on) })}
						{#if c.fta_due && !c.fta_confirmed_on}{' · '}{t('mnd.chg.fta_due', { date: date(c.fta_due) })}{/if}
						{#if c.asp_due && !c.asp_notified_on}{' · '}{t('mnd.chg.asp_due', { date: date(c.asp_due) })}{/if}
					</span>
					{#if c.exposure_aed}<span class="small danger-text">{t('mnd.chg.exposure', { amount: money(c.exposure_aed) })}</span>{/if}
					{#if isAdmin() && told[c.id]}
						<div class="grid c3">
							<Field id="chg-fta-{c.id}" label={t('mnd.chg.fta_confirmed_on')} type="date" bind:value={told[c.id].fta} optional />
							<Field id="chg-asp-{c.id}" label={t('mnd.chg.asp_notified_on')} type="date" bind:value={told[c.id].asp} optional />
							<Field id="chg-ev-{c.id}" label={t('mnd.chg.evidence')} bind:value={told[c.id].evidence} optional />
						</div>
						<div class="row end"><button class="btn sm" onclick={() => record(c)} disabled={!!busy}>{busy === c.id ? t('common.loading') : t('common.save')}</button></div>
					{/if}
				</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	.facts {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
		gap: var(--s2);
		padding: var(--s2);
		border-radius: 14px;
		background: var(--surface-2);
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	.checklist {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
		gap: 8px 24px;
	}
	.checklist li {
		display: flex;
		align-items: center;
		gap: 10px;
		color: var(--muted);
	}
	.checklist li.done {
		color: inherit;
	}
	.tick {
		display: grid;
		place-items: center;
		width: 24px;
		height: 24px;
		flex: none;
		border-radius: 50%;
		background: var(--surface-2);
	}
	.done .tick {
		background: var(--ok-bg, var(--surface-2));
		color: var(--ok, inherit);
	}
	.gaps {
		margin: 0;
		padding-inline-start: 20px;
	}
	.changes li {
		padding-block: var(--s2);
	}
	.danger-text {
		color: var(--danger);
	}
</style>
