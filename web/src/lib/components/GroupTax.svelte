<script lang="ts">
	// A consolidation group's VAT group registration, step by step (owners of every member; docs/TAX-FILING.md
	// "VAT groups"), and the intercompany reconciliation with purchase drafts for the buyer (docs/CONSOLIDATION.md).
	import { get, post, put } from '#lib/api.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money, date } from '#lib/format.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import SetupCard from './SetupCard.svelte';
	import Stepper from './Stepper.svelte';
	import type { GroupReport } from '#lib/reporting.ts';

	let { data, owner }: { data: GroupReport; owner: boolean } = $props();
	type Member = { company: string; joined: string; left: string | null; fta_set?: boolean };
	type Registration = { representative: string; trn: string; members: Member[] };
	type Pair = { seller: number; buyer: number };
	type Reconciliation = {
		balances: (Pair & { receivable: string; payable: string; difference: string })[];
		documents: (Pair & { number: string; credit: boolean; sale?: string; purchase?: string; draft?: string; sent?: boolean; sales_aed?: string; purchases_aed?: string })[];
	};
	const base = $derived(`/api/groups/${data.group.id}`);
	const options = $derived(data.columns.map((c) => ({ value: c.id, label: c.name })));
	const nameOf = (id: string) => options.find((o) => o.value === id)?.label ?? '';

	let stored = $state<Registration | null>(null);
	let loaded = $state(false);
	let open = $state(false);
	let step = $state(1);
	let form = $state<Registration>({ representative: '', trn: '', members: [] });
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);

	const copy = (r: Registration): Registration => ({ ...r, members: r.members.map((m) => ({ ...m, left: m.left ?? '' })) });
	// A company added to the group after the registration joins it later: a new member to date.
	const withNew = (r: Registration): Registration => ({
		...r,
		members: [...r.members, ...options.filter((o) => !r.members.some((m) => m.company === o.value)).map((o) => ({ company: o.value, joined: '', left: '' }))]
	});
	const was = (id: string) => stored?.members.find((m) => m.company === id);

	async function loadVat() {
		try {
			stored = await get<Registration | null>(base + '/vat-group');
			loaded = true;
		} catch (e) {
			toastError(e);
		}
	}
	$effect(() => {
		if (owner) loadVat();
	});
	$effect(() => {
		if (open && loaded) {
			form = stored ? withNew(copy(stored)) : { representative: options[0]?.value ?? '', trn: '', members: options.map((o) => ({ company: o.value, joined: '', left: '' })) };
			step = 1;
			errs = {};
		}
	});

	async function save() {
		// The registration, its representative and each member's dates are kept as recorded (vat_group.rs `put`).
		if (!(await ask({ title: t('vg.confirm_q'), body: t('vg.confirm_body', { trn: form.trn.trim(), name: nameOf(form.representative) }), confirm: t('common.save') }))) return;
		busy = true;
		errs = {};
		try {
			const body = { ...form, trn: form.trn.trim(), members: form.members.map((m) => ({ ...m, left: m.left || null })) };
			stored = await put<Registration>(base + '/vat-group', body);
			form = copy(stored);
			toast(t('common.saved'));
			open = false;
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
			if (errs.trn || errs.representative) step = 1;
		} finally {
			busy = false;
		}
	}
	const memberErr = (id: string, field: string) => errs[`members.${id}.${field}`];

	let trade = $state<Reconciliation>();
	async function reconcile(sale?: string) {
		busy = true;
		try {
			if (sale) {
				await post(`${base}/intercompany/${sale}/mirror`, {});
				toast(t('vg.mirrored'));
			}
			trade = await get<Reconciliation>(`${base}/intercompany?as_of=${data.to}`);
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

{#if owner && loaded}
	<SetupCard
		id="vat-group"
		icon="building"
		title={t('vg.title')}
		status={stored ? t('vg.registered', { trn: stored.trn, name: nameOf(stored.representative) }) : t('vg.not_registered')}
		done={!!stored}
		bind:open
	>
		{#snippet actions()}
			{#if stored}<a class="btn" href="/c/{stored.representative}/tax">{t('vg.open')}</a>{/if}
		{/snippet}
		<Stepper steps={[{ label: t('vg.step_group'), done: step > 1 }, { label: t('vg.step_members') }]} current={step} onpick={(n) => (step = n)} />
		{#if step === 1}
			<p class="muted small">{t('vg.description')}</p>
			<div class="grid c2">
				<Field id="vg-rep" label={t('vg.rep')} bind:value={form.representative} {options} disabled={!!stored} error={errs.representative} hint={t('vg.rep_hint')} />
				<Field id="vg-trn" label={t('vg.trn')} bind:value={form.trn} maxlength={15} inputmode="numeric" dir="ltr" disabled={!!stored} error={errs.trn} hint={t('vg.trn_hint')} />
			</div>
			<div class="row end">
				<button type="button" class="btn primary" onclick={() => (step = 2)}>{t('common.next')}</button>
			</div>
		{:else}
			<p class="muted small">{t('vg.dates_hint')}</p>
			{#if errs.members}<div class="alert danger" role="alert">{tc('v', errs.members)}</div>{/if}
			{#each form.members as m, i (m.company)}
				<fieldset class="stack tight member">
					<legend class="strong">{nameOf(m.company)}{#if m.company === form.representative}<span class="muted">{' · '}{t('vg.rep')}</span>{/if}</legend>
					<div class="grid c2">
						<Field id="vg-join-{i}" label={t('vg.join')} type="date" bind:value={m.joined} disabled={!!was(m.company)} error={memberErr(m.company, 'joined')} />
						<Field id="vg-leave-{i}" label={t('vg.leave')} type="date" bind:value={m.left} optional disabled={!!was(m.company)?.left} error={memberErr(m.company, 'left')} />
					</div>
					{#if m.company !== form.representative}
						<label class="check">
							<input type="checkbox" bind:checked={m.fta_set} disabled={!!was(m.company)?.left} aria-describedby="vg-fta-{i}" />
							<span class="stack tight">{t('vg.fta_set')}<span class="hint" id="vg-fta-{i}">{t('vg.fta_set_hint')}</span></span>
						</label>
					{/if}
					{#each ['tin', 'calendar', 'fta_set'] as k (k)}
						{#if memberErr(m.company, k)}<p class="err" role="alert">{tc('v', memberErr(m.company, k))}</p>{/if}
					{/each}
				</fieldset>
			{/each}
			<div class="row between">
				<button type="button" class="btn ghost" onclick={() => (step = 1)}>{t('common.back')}</button>
				<button type="button" class="btn primary" onclick={save} disabled={busy}>{t('common.save')}</button>
			</div>
		{/if}
	</SetupCard>
{/if}

<details class="card" id="intercompany" ontoggle={(e) => { if (e.currentTarget.open && !trade) reconcile(); }}>
	<summary class="strong">{t('vg.trade')} · {date(data.to)}</summary>
	{#if trade}
		<div class="stack trade">
			<p class="muted small">{t('vg.trade_hint')}</p>
			{#each trade.balances as b (`${b.seller}-${b.buyer}`)}
				<div class="row between wrap pair">
					<strong class="row">{options[b.seller]?.label}<Icon name="chevron" size={14} />{options[b.buyer]?.label}</strong>
					<span class="small">{t('vg.ar')} {money(b.receivable)} · {t('vg.ap')} {money(b.payable)}</span>
					<span class="badge {Number(b.difference) ? 'warn' : 'ok'}">{Number(b.difference) ? money(b.difference) : t('vg.matched')}</span>
				</div>
			{/each}
			<ul class="list">
				{#each trade.documents as d, i (i)}
					<li class="row between wrap doc">
						<div class="stack tight">
							<strong><span dir="ltr">{d.number}</span>{#if d.credit}{' · '}{t('vg.credit')}{/if}</strong>
							<span class="small">{options[d.seller]?.label} · {d.sales_aed ? money(d.sales_aed) : t('vg.no_sale')}</span>
							<span class="small">{options[d.buyer]?.label} · {d.purchases_aed ? money(d.purchases_aed) : d.draft ? t('vg.drafted') : t('vg.no_bill')}</span>
						</div>
						{#if d.draft}
							<a class="btn sm" href="/c/{options[d.buyer]?.value}/purchases?open={d.draft}">{t('vg.review')}</a>
						{:else if d.sale && !d.purchase && !d.sent}
							<button class="btn sm" disabled={busy} onclick={() => reconcile(d.sale)}>{t('vg.mirror')}</button>
						{/if}
					</li>
				{:else}
					<li class="muted small">{t('vg.no_trade')}</li>
				{/each}
			</ul>
		</div>
	{/if}
</details>

<style>
	summary {
		cursor: pointer;
		min-height: 24px;
	}
	.trade {
		margin-block-start: var(--s2);
	}
	.member legend {
		padding: 0;
		margin-block-end: var(--s1);
	}
	.pair,
	.doc {
		gap: var(--s1) var(--s2);
		padding-block: var(--s1);
	}
</style>
