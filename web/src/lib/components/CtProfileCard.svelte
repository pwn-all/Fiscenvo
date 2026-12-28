<script lang="ts">
	// Company Corporate Tax profile: facts the books cannot know (encrypted with the company key).
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { accountName, type Account } from '#lib/ledger.ts';
	import { EXEMPTION_CATEGORIES, type CtProfile, type Exemption } from '#lib/types.ts';
	import { QFZP_ACTIVITIES } from '#lib/ct.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { lacking, typedRows } from '#lib/validators.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let p = $state<CtProfile | null>(null);
	let errs = $state<Record<string, string>>({});
	// Kept while the box is unticked, so ticking it again brings the details back.
	let ex = $state<Exemption>({ category: 'f', applied_on: '', approved_ref: '', effective_from: '' });
	let accounts = $state<Account[]>([]);
	let pick = $state('');
	// The realisation basis election as edited: none, or an option with its first period and accounts.
	let election = $state<NonNullable<CtProfile['realisation']>>({ option: '', from: '', accounts: [] });
	let realPick = $state('');

	onMount(async () => {
		try {
			p = await get<CtProfile>(`/api/companies/${cid}/ct-profile`);
			p.interest_accounts ??= [];
			p.qfzp_activities ??= [];
			if (p.exemption) ex = { ...p.exemption };
			if (p.realisation) election = { ...p.realisation, accounts: [...p.realisation.accounts] };
		} catch (e) {
			toastError(e);
		}
		// Optional: members without the accounting area keep the profile without the account picker.
		get<Account[]>(`/api/companies/${cid}/ledger/accounts`).then((a) => (accounts = a), () => {});
	});

	// The interest roles (4150, 7150) at the company's codes of them.
	const roleAccounts = $derived(accounts.filter((a) => a.role === '4150' || a.role === '7150'));
	const taggable = $derived(accounts.filter((a) => (a.type === 'income' || a.type === 'expense') && !a.role && !p?.interest_accounts.includes(a.code)));
	const label = (code: string) => {
		const a = accounts.find((x) => x.code === code);
		return a ? `${a.code} ${accountName(a)}` : code;
	};

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!p) return;
		// A row left as it was added goes; one with something in it is asked to be complete, never left out.
		p.opening_losses = typedRows(p.opening_losses, 'origin_end', 'amount');
		p.history = typedRows(p.history, 'start', 'end', 'revenue');
		errs = { ...lacking('opening_losses', p.opening_losses, 'origin_end', 'amount'), ...lacking('history', p.history, 'start', 'end', 'revenue') };
		if (Object.keys(errs).length) return toast(t('common.fix_errors'), 'err');
		try {
			p = await put<CtProfile>(`/api/companies/${cid}/ct-profile`, {
				...p,
				exemption: p.exempt ? ex : null,
				mne_group_revenue: p.mne_member && p.mne_group_revenue ? decimalInput(String(p.mne_group_revenue)) : null,
				realisation: election.option ? election : null
			});
			p.interest_accounts ??= [];
			p.qfzp_activities ??= [];
			toast(t('ctp.saved'));
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		}
	}
</script>

<section class="card stack">
	<h2>{t('ctp.title')}</h2>
	<p class="small muted">{t('ctp.intro')}</p>
	{#if !p}
		<div class="skeleton" style="height: 160px"></div>
	{:else}
		<form class="stack" onsubmit={save} novalidate>
			<fieldset class="stack" disabled={!isAdmin()}>
				<div class="grid c2">
					<Field
						id="ctp-entity"
						label={t('ctp.entity')}
						bind:value={p.entity}
						options={[
							{ value: 'juridical', label: t('ctp.entity_juridical') },
							{ value: 'natural_person', label: t('ctp.entity_natural') }
						]}
					/>
					<Field
						id="ctp-basis"
						label={t('ctp.basis')}
						hint={t('ctp.basis_hint')}
						bind:value={p.basis}
						options={[
							{ value: 'accrual', label: t('ct.basis.accrual') },
							{ value: 'cash', label: t('ct.basis.cash') }
						]}
					/>
				</div>
				<div class="stack tight">
					<label class="check"><input type="checkbox" bind:checked={p.resident} /><span>{t('ctp.resident')}</span></label>
					<label class="check"><input type="checkbox" bind:checked={p.qualifying_free_zone} /><span>{t('ctp.qfzp')}</span></label>
					<label class="check"><input type="checkbox" bind:checked={p.mne_member} /><span>{t('ctp.mne')}</span></label>
					{#if p.mne_member}
						<div class="sub"><Field id="ctp-mne-rev" label={t('ctx.mne_revenue')} hint={t('ctx.mne_revenue_hint')} bind:value={p.mne_group_revenue as string} optional inputmode="decimal" dir="ltr" error={errs.mne_group_revenue} /></div>
					{/if}
					<label class="check"><input type="checkbox" bind:checked={p.exempt} /><span>{t('ctp.exempt')}</span></label>
					{#if p.entity !== 'natural_person'}
						<label class="check"><input type="checkbox" bind:checked={p.listed} /><span>{t('ctp.listed')}</span></label>
						<label class="check"><input type="checkbox" bind:checked={p.regulated} /><span>{t('ctp.regulated')}</span></label>
					{/if}
				</div>
				{#if p.exempt}
					<div class="sub stack">
						<div class="grid c2">
							<Field id="ctp-ex-cat" label={t('ctp.ex_category')} bind:value={ex.category} options={EXEMPTION_CATEGORIES.map((c) => ({ value: c, label: tc('ctp.ex_cat', c) }))} error={errs['exemption.category']} />
							<Field id="ctp-ex-ref" label={t('ctp.ex_ref')} bind:value={ex.approved_ref} optional maxlength={50} dir="ltr" error={errs['exemption.approved_ref']} />
							<Field id="ctp-ex-applied" label={t('ctp.ex_applied')} type="date" bind:value={ex.applied_on} optional error={errs['exemption.applied_on']} />
							<Field id="ctp-ex-from" label={t('ctp.ex_from')} type="date" bind:value={ex.effective_from} optional hint={t('ctp.ex_from_hint')} error={errs['exemption.effective_from']} />
						</div>
						<p class="small muted">{t('ctp.ex_duties')}</p>
					</div>
				{/if}

				{#if p.qualifying_free_zone}
					<span class="section-title">{t('ctx.activities')}</span>
					<p class="small muted">{t('ctx.activities_hint')}</p>
					<div class="acts">
						{#each QFZP_ACTIVITIES as a (a)}
							<label class="check">
								<input type="checkbox" checked={p.qfzp_activities?.includes(a)} onchange={(e) => (p!.qfzp_activities = e.currentTarget.checked ? [...(p!.qfzp_activities ?? []), a] : (p!.qfzp_activities ?? []).filter((x) => x !== a))} />
								<span>{tc('ctx.activity', a)}</span>
							</label>
						{/each}
					</div>
					{#if errs.qfzp_activities}<span class="err" role="alert">{tc('v', errs.qfzp_activities)}</span>{/if}
				{/if}

				<span class="section-title">{t('ctp.interest')}</span>
				<p class="small muted">
					{t('ctp.interest_hint')}
					{#if roleAccounts.length}{t('ctp.interest_roles', { accounts: roleAccounts.map((a) => label(a.code)).join(', ') })}{/if}
				</p>
				<label class="check"><input type="checkbox" bind:checked={p.bank_or_insurer} /><span>{t('ctp.bank_or_insurer')}</span></label>
				{#if p.interest_accounts.length}
					<ul class="tags row" aria-label={t('ctp.interest_accounts')}>
						{#each p.interest_accounts as code (code)}
							<li class="badge info">
								<span dir="auto">{label(code)}</span>
								{#if isAdmin()}<button type="button" class="btn ghost sm icon" aria-label={t('common.delete')} onclick={() => (p!.interest_accounts = p!.interest_accounts.filter((c) => c !== code))}><Icon name="x" size={14} /></button>{/if}
							</li>
						{/each}
					</ul>
				{/if}
				{#if taggable.length}
					<div class="row line">
						<Field id="ctp-int-acc" label={t('ctp.interest_account')} bind:value={pick} options={[{ value: '', label: '—' }, ...taggable.map((a) => ({ value: a.code, label: label(a.code) }))]} error={errs['interest_accounts']} />
						<button type="button" class="btn sm" disabled={!pick} onclick={() => ((p!.interest_accounts = [...p!.interest_accounts, pick]), (pick = ''))}><Icon name="plus" size={16} />{t('ctp.add_interest_account')}</button>
					</div>
				{/if}

				<span class="section-title">{t('ctx.realisation')}</span>
				<p class="small muted">{t('ctx.realisation_hint')}</p>
				<Field
					id="ctp-real"
					label={t('ctx.realisation_option')}
					bind:value={election.option}
					options={[{ value: '', label: t('ctx.realisation.none') }, ...[...(!p.bank_or_insurer ? ['fair_value'] : []), 'capital_account', ...(p.realisation ? ['withdrawn'] : [])].map((o) => ({ value: o, label: tc('ctx.realisation', o) }))]}
					error={errs['realisation.option']}
				/>
				{#if election.option}
					<div class="sub stack">
						<Field id="ctp-real-from" label={t('ctx.realisation_from')} type="date" bind:value={election.from} hint={t('ctx.realisation_from_hint')} error={errs['realisation.from']} />
						<Field id="ctp-real-ref" label={t('ctx.realisation_ref')} bind:value={election.approved_ref} hint={t('ctx.realisation_ref_hint')} optional={election.option !== 'withdrawn'} error={errs['realisation.approved_ref']} />
						{#if election.option !== 'withdrawn'}
						{#if election.accounts.length}
							<ul class="tags row" aria-label={t('ctx.realisation_accounts')}>
								{#each election.accounts as code (code)}
									<li class="badge info">
										<span dir="auto">{label(code)}</span>
										{#if isAdmin()}<button type="button" class="btn ghost sm icon" aria-label={t('common.delete')} onclick={() => (election.accounts = election.accounts.filter((c) => c !== code))}><Icon name="x" size={14} /></button>{/if}
									</li>
								{/each}
							</ul>
						{/if}
						{#if taggable.length}
							<div class="row line">
								<Field id="ctp-real-acc" label={t('ctx.realisation_account')} bind:value={realPick} options={[{ value: '', label: '—' }, ...taggable.filter((a) => !election.accounts.includes(a.code)).map((a) => ({ value: a.code, label: label(a.code) }))]} error={errs['realisation.accounts']} />
								<button type="button" class="btn sm" disabled={!realPick} onclick={() => ((election.accounts = [...election.accounts, realPick]), (realPick = ''))}><Icon name="plus" size={16} />{t('ctx.realisation_add')}</button>
							</div>
						{/if}
						<p class="small muted">{election.option === 'fair_value' ? t('ctx.realisation_fair_value_hint') : t('ctx.realisation_capital_hint')}</p>
						{/if}
					</div>
				{/if}

				<span class="section-title">{t('ctp.opening_losses')}</span>
				<p class="small muted">{t('ctp.opening_losses_hint')}</p>
				{#each p.opening_losses as l, i (i)}
					<div class="row line">
						<Field id="ctp-loss-end-{i}" label={t('ctp.loss_period_end')} type="date" bind:value={l.origin_end} error={errs[`opening_losses.${i}.origin_end`]} />
						<Field id="ctp-loss-amt-{i}" label={t('ctp.amount')} bind:value={l.amount} inputmode="decimal" dir="ltr" error={errs[`opening_losses.${i}.amount`]} />
						<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => p!.opening_losses.splice(i, 1)}><Icon name="trash" size={18} /></button>
					</div>
				{/each}
				<div><button type="button" class="btn sm" onclick={() => p!.opening_losses.push({ origin_end: '', amount: '' })}><Icon name="plus" size={16} />{t('ctp.add_loss')}</button></div>

				<span class="section-title">{t('ctp.history')}</span>
				<p class="small muted">{t('ctp.history_hint')}</p>
				{#each p.history as h, i (i)}
					<div class="row line">
						<Field id="ctp-h-start-{i}" label={t('ctp.period_start')} type="date" bind:value={h.start} error={errs[`history.${i}.start`]} />
						<Field id="ctp-h-end-{i}" label={t('ctp.period_end')} type="date" bind:value={h.end} error={errs[`history.${i}.end`]} />
						<Field id="ctp-h-rev-{i}" label={t('ctp.revenue')} bind:value={h.revenue} inputmode="decimal" dir="ltr" error={errs[`history.${i}.revenue`]} />
						<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => p!.history.splice(i, 1)}><Icon name="trash" size={18} /></button>
					</div>
				{/each}
				<div><button type="button" class="btn sm" onclick={() => p!.history.push({ start: '', end: '', revenue: '' })}><Icon name="plus" size={16} />{t('ctp.add_period')}</button></div>
			</fieldset>
			{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
		</form>
	{/if}
</section>

<style>
	.sub {
		padding-inline-start: var(--s3);
		border-inline-start: 2px solid var(--border);
	}
	.tags {
		list-style: none;
		margin: 0;
		padding: 0;
		flex-wrap: wrap;
		gap: 6px;
	}
	.tags .badge {
		display: inline-flex;
		align-items: center;
		gap: 4px;
	}
	.tags .btn {
		min-height: 24px;
		width: 24px;
	}
	.line {
		align-items: flex-end;
		flex-wrap: nowrap;
	}
	.acts {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
		gap: 6px var(--s2);
	}
	.err {
		color: var(--danger);
		font-size: 0.86rem;
	}
	.line > :global(.field) {
		flex: 1;
	}
	@media (max-width: 639px) {
		.line {
			flex-wrap: wrap;
		}
	}
</style>
