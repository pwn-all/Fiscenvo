<script lang="ts">
	// Qualifying Free Zone Person part of a CT return: the de minimis test, the 0% / 9% split, the
	// classification rules and every revenue document with its class (docs/CORPORATE-TAX.md).
	// Nothing is assumed: unclassified revenue is shown and counts as non-qualifying.
	import { untrack } from 'svelte';
	import { downloadBlob, get, getBlob, put } from '#lib/api.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { accountName, type Account } from '#lib/ledger.ts';
	import { QFZP_CLASSES, QFZP_CONDITIONS, QFZP_RULE_KINDS, type Classification, type QfzpClass, type QfzpResult, type QfzpRule, type QfzpSchedule } from '#lib/ct.ts';
	import type { CtInputs, CtProfile, Customer } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		start,
		q,
		schedule,
		editable,
		onchange,
		inputs = $bindable(),
		onanswer,
		errors = {},
		ready = async () => true
	}: {
		cid: string;
		start: string;
		q: QfzpResult;
		/** The Free Zone schedule (12.1.11-12.1.39), absent on returns approved before it existed. */
		schedule?: QfzpSchedule;
		editable: boolean;
		onchange: () => void;
		/** This return's inputs: the answers to the other conditions, the IP assets, the costs (saved through `onanswer`). */
		inputs: CtInputs;
		onanswer: () => void;
		/** The return's field errors (`ct.ip_assets.<i>.<field>`). */
		errors?: Record<string, string>;
		/** Saves the return's pending edits first (`false`: not saved): a classification reloads the return. */
		ready?: () => Promise<boolean>;
	} = $props();

	function answer(c: string, met: boolean) {
		inputs.qfzp_conditions = { ...(inputs.qfzp_conditions ?? {}), [c]: met };
		onanswer();
	}
	// An answer as the server reads it: its own, else the earlier one it was part of, else the return's audit answer.
	function answerOf(c: string): boolean | undefined {
		const a = inputs.qfzp_conditions ?? {};
		if (a[c] !== undefined) return a[c];
		if (c.startsWith('adequate_')) return a.substance;
		if (c === 'tp_documentation') return a.transfer_pricing;
		if (c === 'audited_accounts') return inputs.audited ?? undefined;
		return undefined;
	}
	const ips = $derived(inputs.ip_assets ?? []);
	async function evidence(format: 'csv' | 'xlsx' | 'pdf') {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/filings/ct/${start}/qfzp-evidence?format=${format}`), `qfzp-evidence-${start}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	const LIMIT_ROWS = 200;
	let rules = $state<QfzpRule[]>([]);
	let docs = $state<Classification | null>(null);
	let customers = $state<Customer[]>([]);
	let items = $state<{ id: string; name: string }[]>([]);
	let accounts = $state<Account[]>([]);
	let onlyOpen = $state(false);
	let draft = $state<QfzpRule>({ by: 'customer', key: '', class: 'qualifying' });
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);

	const base = $derived(`/api/companies/${cid}`);
	async function loadDocs() {
		docs = await get<Classification>(`${base}/filings/ct/${start}/classification`);
	}
	$effect(() => {
		const b = base;
		untrack(async () => {
			try {
				const [p] = await Promise.all([get<CtProfile>(`${b}/ct-profile`), loadDocs()]);
				rules = p.qfzp_rules;
				[customers, items, accounts] = await Promise.all([
					get<Customer[]>(`${b}/customers`),
					get<{ id: string; name: string }[]>(`${b}/items`),
					get<Account[]>(`${b}/ledger/accounts`)
				]);
			} catch (e) {
				toastError(e);
			}
		});
	});

	const keyOptions = $derived.by(() => {
		switch (draft.by) {
			case 'customer':
				return customers.map((c) => ({ value: c.id, label: c.name }));
			case 'item':
				return items.map((i) => ({ value: i.id, label: i.name }));
			case 'item_type':
				return ['G', 'S', 'B'].map((k) => ({ value: k, label: tc('qz.item_type', k) }));
			default:
				return accounts.filter((a) => a.type === 'income').map((a) => ({ value: a.code, label: `${a.code} ${accountName(a)}` }));
		}
	});
	function keyLabel(r: QfzpRule): string {
		if (r.by === 'customer') return customers.find((c) => c.id === r.key)?.name ?? r.key;
		if (r.by === 'item') return items.find((i) => i.id === r.key)?.name ?? r.key;
		if (r.by === 'item_type') return tc('qz.item_type', r.key);
		const a = accounts.find((x) => x.code === r.key);
		return a ? `${a.code} ${accountName(a)}` : r.key;
	}

	async function saveRules(next: QfzpRule[]) {
		if (!(await ready())) return;
		busy = true;
		errs = {};
		try {
			rules = (await put<CtProfile>(`${base}/ct-profile/qfzp-rules`, { rules: next })).qfzp_rules;
			draft = { ...draft, key: '' };
			toast(t('qz.rules_saved'));
			await loadDocs();
			onchange();
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
		} finally {
			busy = false;
		}
	}

	/** `select`'s choice for document `id`, else (the return's edits not saved, or refused) its choice back to `was`. */
	async function classify(id: string, select: HTMLSelectElement, was: string) {
		if (await ready()) {
			busy = true;
			try {
				docs = await put<Classification>(`${base}/filings/ct/${start}/classification`, { qfzp: { [id]: select.value || null } });
				onchange();
				return;
			} catch (e) {
				toastError(e);
			} finally {
				busy = false;
			}
		}
		select.value = was;
	}

	const shown = $derived((docs?.revenue ?? []).filter((l) => !onlyOpen || l.class === null));
	const tone = (c: QfzpClass | null) => (c === 'qualifying' || c === 'qualifying_ip' ? 'ok' : c === null ? 'warn' : 'info');
	const classOptions = [{ value: '', label: t('qz.from_rules') }, ...QFZP_CLASSES.map((c) => ({ value: c, label: tc('qz.class', c) }))];
</script>

<section class="card stack">
	<div class="card-title"><h2>{t('qz.title')}</h2></div>
	<p class="small muted">{t('qz.intro_excluded')}</p>

	<div class="row between">
		<span class="label">{t('qz.de_minimis')}</span>
		<span class="badge {q.de_minimis_met ? 'ok' : 'danger'}">{q.de_minimis_met ? t('qz.met') : t('qz.breached')}</span>
	</div>
	<p class="small">{t('qz.de_minimis_line', { amount: money(q.de_minimis_revenue), limit: money(q.de_minimis_limit), total: money(q.total_revenue) })}</p>
	{#if q.status_lost_from}
		<div class="alert danger" role="alert">{t('qz.status_lost', { from: date(q.status_lost_from), until: date(q.status_lost_until ?? ''), reason: tc('qz.reason', q.status_lost_reason ?? 'de_minimis') })}</div>
	{:else if !q.de_minimis_met}
		<div class="alert danger" role="alert">{t('qz.lost', { date: q.status_lost_until ?? '' })}</div>
	{/if}

	<h3>{t('qz.conditions')}</h3>
	<p class="small muted">{t('qz.conditions_hint')}</p>
	<ul class="list conds">
		{#each QFZP_CONDITIONS as c (c)}
			<li class="cond">
				<span class="grow">{tc('qz.cond', c)}</span>
				<span class="row yn" role="radiogroup" aria-label={tc('qz.cond', c)}>
					<label class="check"><input type="radio" name="qz-{c}" checked={answerOf(c) === true} disabled={!editable} onchange={() => answer(c, true)} /><span>{t('qz.cond_met')}</span></label>
					<label class="check"><input type="radio" name="qz-{c}" checked={answerOf(c) === false} disabled={!editable} onchange={() => answer(c, false)} /><span>{t('qz.cond_failed')}</span></label>
				</span>
			</li>
		{/each}
	</ul>

	<dl class="qz">
		<dt>{t('qz.qualifying')}</dt><dd class="num">{money(q.qualifying)}</dd>
		<dt>{t('qz.non_qualifying')}</dt><dd class="num">{money(q.non_qualifying)}</dd>
		{#if Number(q.unclassified)}<dt class="warn">{t('qz.unclassified')}</dt><dd class="num warn">{money(q.unclassified)}</dd>{/if}
		{#if Number(q.excluded)}<dt>{t('qz.excluded')}</dt><dd class="num">{money(q.excluded)}</dd>{/if}
		{#if Number(q.ip_revenue ?? 0)}<dt>{t('ctx.ip_revenue')}</dt><dd class="num">{money(q.ip_revenue!)}</dd><dt class="muted">{t('ctx.ip_qualifying')}</dt><dd class="num muted">{money(q.ip_qualifying ?? '0')}</dd>{/if}
	</dl>

	<h3>{t('ctx.ip_title')}</h3>
	<p class="small muted">{t('ctx.ip_hint')}</p>
	{#each ips as a, i (i)}
		<div class="iprow">
			<Field id="ip-n-{i}" label={t('ctx.ip_name')} bind:value={a.name} maxlength={200} readonly={!editable} error={errors[`ct.ip_assets.${i}.name`]} />
			<Field id="ip-i-{i}" label={t('ctx.ip_income')} bind:value={a.overall_income} inputmode="decimal" dir="ltr" readonly={!editable} error={errors[`ct.ip_assets.${i}.overall_income`]} />
			<Field id="ip-q-{i}" label={t('ctx.ip_qe')} bind:value={a.qualifying_expenditure} inputmode="decimal" dir="ltr" readonly={!editable} error={errors[`ct.ip_assets.${i}.qualifying_expenditure`]} />
			<Field id="ip-o-{i}" label={t('ctx.ip_oe')} bind:value={a.overall_expenditure} inputmode="decimal" dir="ltr" readonly={!editable} error={errors[`ct.ip_assets.${i}.overall_expenditure`]} />
		</div>
		<div class="row between">
			<label class="check"><input type="checkbox" bind:checked={a.records_kept} disabled={!editable} /><span>{t('ctx.ip_records')}</span></label>
			{#if editable}<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (inputs.ip_assets = ips.filter((_, j) => j !== i))}><Icon name="trash" size={18} /></button>{/if}
		</div>
		{#if q.ip_assets?.[i]}<p class="small muted">{t('ctx.ip_result', { uplift: money(q.ip_assets[i].uplift), qualifying: money(q.ip_assets[i].qualifying_income), excess: money(q.ip_assets[i].excess) })}</p>{/if}
	{/each}
	{#if editable}
		<div class="row">
			<button type="button" class="btn sm" onclick={() => (inputs.ip_assets = [...ips, { name: '', overall_income: '', qualifying_expenditure: '', overall_expenditure: '', records_kept: false }])}><Icon name="plus" size={16} />{t('ctx.ip_add')}</button>
			{#if ips.length}<button type="button" class="btn sm primary" onclick={onanswer}>{t('fw.save')}</button>{/if}
		</div>
	{/if}

	{#if schedule}
		<h3>{t('ctx.sch_title')}</h3>
		<p class="small muted">{t('ctx.sch_intro')}</p>
		{#if schedule.aup_due}
			<div class="alert warn stack tight">
				<span>{t('ctx.aup_due', { date: date(schedule.aup_due) })}</span>
				<span class="row nowrap">
					{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
						<button class="btn sm ghost" onclick={() => evidence(f)}><Icon name="download" size={16} />{t('ctx.aup_evidence')} {f.toUpperCase()}</button>
					{/each}
				</span>
			</div>
		{/if}
		<dl class="qz">
			<dt>{t('ctx.sch_fzp')}</dt><dd class="num">{money(schedule.fzp_revenue)}</dd>
			<dt>{t('ctx.sch_non_fzp')}</dt><dd class="num">{money(schedule.non_fzp_qualifying)}</dd>
			<dt>{t('ctx.sch_nq_other')}</dt><dd class="num">{money(schedule.non_qualifying_other)}</dd>
			<dt>{t('ctx.sch_nq_nb')}</dt><dd class="num">{money(schedule.non_qualifying_not_beneficial)}</dd>
			<dt>{t('ctx.sch_ip')}</dt><dd class="num">{money(schedule.qualifying_ip)}</dd>
			<dt>{t('ctx.sch_activities')}</dt><dd class="end">{schedule.activities.length ? schedule.activities.map((a) => tc('ctx.activity', a)).join(', ') : '—'}</dd>
			<dt>{t('ctx.sch_fte')}</dt><dd class="num">{schedule.fte}</dd>
			<dt>{t('ctx.sch_fte_fz')}</dt><dd class="num">{schedule.fte_free_zone}</dd>
			<dt>{t('ctx.sch_all_fz')}</dt><dd class="num">{schedule.all_in_free_zone === null ? '—' : schedule.all_in_free_zone ? t('common.yes') : t('common.no')}</dd>
			<dt>{t('ctx.sch_opex')}</dt><dd class="num">{money(schedule.opex)}</dd>
			<dt>{t('ctx.sch_capex')}</dt><dd class="num">{money(schedule.capex)}</dd>
		</dl>
		<p class="small muted">{schedule.costs_by === 'manual' ? t('ctx.sch_costs_manual') : t('ctx.sch_costs_share')}</p>
		{#if editable}
			<div class="grid c2">
				<Field id="qz-opex" label={t('ctx.sch_opex_own')} bind:value={inputs.qfzp_opex as string} optional inputmode="decimal" dir="ltr" />
				<Field id="qz-capex" label={t('ctx.sch_capex_own')} bind:value={inputs.qfzp_capex as string} optional inputmode="decimal" dir="ltr" />
			</div>
		{/if}
		<h3>{t('ctx.sch_outsourcing')}</h3>
		{#if schedule.outsourcing.length}
			<div class="table-wrap">
				<table class="table">
					<thead><tr><th>{t('ctx.sch_provider')}</th><th>{t('ctx.ct_trn')}</th><th class="num">{t('ctx.sch_spend')}</th><th class="num">{t('ctx.provider_fte')}</th><th>{t('ctx.supervised_short')}</th></tr></thead>
					<tbody>
						{#each schedule.outsourcing as o (o.name)}
							<tr>
								<td><span class="strong">{o.name}</span>{#if o.address}<span class="small muted block">{o.address}</span>{/if}</td>
								<td><bdi>{o.ct_trn ?? '—'}</bdi></td>
								<td class="num">{money(o.spend)}</td>
								<td class="num">{o.fte ?? '—'}</td>
								<td>{o.supervised ? t('common.yes') : t('common.no')}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else}
			<p class="small muted">{t('ctx.sch_outsourcing_none')}</p>
		{/if}
		<h3>{t('ctx.sch_emirates')}</h3>
		{#if schedule.emirates.length}
			<div class="table-wrap">
				<table class="table">
					<thead><tr><th>{t('ctx.wl_emirate')}</th><th class="num">{t('ctx.sch_ebitda')}</th><th class="num">{t('ctx.sch_salaries')}</th></tr></thead>
					<tbody>
						{#each schedule.emirates as e (e.emirate)}
							<tr><td>{tc('emirate', e.emirate)}</td><td class="num">{money(e.ebitda)}</td><td class="num">{e.salaries === null ? '—' : money(e.salaries)}</td></tr>
						{/each}
					</tbody>
				</table>
			</div>
			<p class="small muted">{t('ctx.sch_emirates_hint')}</p>
		{/if}
	{/if}
	{#if q.tax !== null}
		<dl class="qz result">
			<dt>{t('qz.share', { pct: q.non_qualifying_share })}</dt><dd></dd>
			<dt>{t('qz.taxable_excluded')}</dt><dd class="num">{money(q.taxable_non_qualifying)}</dd>
			<dt class="strong">{t('qz.tax')}</dt><dd class="num strong">{money(q.tax)}</dd>
		</dl>
		<p class="small muted">{tc('qz.allocation', q.allocation)}</p>
	{/if}

	<h3>{t('qz.rules')}</h3>
	<p class="small muted">{t('qz.rules_hint')}</p>
	{#if rules.length}
		<ul class="list">
			{#each rules as r, i (r.by + r.key)}
				<li class="row between rule">
					<span class="grow">{tc('qz.by', r.by)}: <strong>{keyLabel(r)}</strong></span>
					<span class="badge {tone(r.class)}">{tc('qz.class', r.class)}</span>
					{#if canWrite()}
						<button class="btn ghost icon" aria-label={t('common.delete')} disabled={busy} onclick={() => saveRules(rules.filter((_, j) => j !== i))}><Icon name="trash" size={18} /></button>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
	{#if canWrite()}
		<div class="grid add">
			<Field id="qz-by" label={t('qz.by')} bind:value={draft.by} options={QFZP_RULE_KINDS.map((k) => ({ value: k, label: tc('qz.by', k) }))} />
			<Field id="qz-key" label={t('qz.key')} bind:value={draft.key} options={[{ value: '', label: '—' }, ...keyOptions]} error={errs[`rules.${rules.length}.key`]} />
			<Field id="qz-class" label={t('qz.class_label')} bind:value={draft.class} options={QFZP_CLASSES.map((c) => ({ value: c, label: tc('qz.class', c) }))} />
			<button class="btn" disabled={busy || !draft.key} onclick={() => saveRules([...rules, { ...draft }])}><Icon name="plus" size={18} />{t('qz.add_rule')}</button>
		</div>
	{/if}

	<div class="row between">
		<h3>{t('qz.documents')}</h3>
		<label class="check"><input type="checkbox" bind:checked={onlyOpen} /><span>{t('qz.only_unclassified')}</span></label>
	</div>
	{#if !docs}
		<div class="skeleton" style="height: 120px"></div>
	{:else if !shown.length}
		<p class="small muted">{t('qz.no_revenue')}</p>
	{:else}
		<div class="table-wrap">
			<table class="table docs">
				<thead>
					<tr>
						<th>{t('tp.documents')}</th>
						<th class="num">{t('tp.amount')}</th>
						<th>{t('qz.decided_by')}</th>
						<th>{t('qz.class_label')}</th>
					</tr>
				</thead>
				<tbody>
					{#each shown.slice(0, LIMIT_ROWS) as l, i (i)}
						<tr>
							<td>
								<span class="strong">{l.reference || tc('tp.source', l.source)}</span>
								{#if l.customer}<span class="small muted block">{l.customer}</span>{/if}
							</td>
							<td class="num">{money(l.amount)}</td>
							<td><span class="badge {tone(l.class)}">{l.class ? tc('qz.class', l.class) : t('qz.class_none')}</span> <span class="small muted">{tc('qz.by', l.by)}</span></td>
							<td>
								{#if editable && canWrite() && l.id}
									<select aria-label={t('qz.class_label')} value={l.by === 'document' ? (l.class ?? '') : ''} disabled={busy} onchange={(e) => classify(l.id!, e.currentTarget, l.by === 'document' ? (l.class ?? '') : '')}>
										{#each classOptions as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
									</select>
								{/if}
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		{#if shown.length > LIMIT_ROWS}<p class="small muted">{t('qz.first_rows', { n: LIMIT_ROWS })}</p>{/if}
	{/if}
	{#if !editable}<p class="small muted">{t('tp.locked')}</p>{/if}
</section>

<style>
	.qz {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 8px var(--s2);
		margin: 0;
	}
	.qz :global(dd) {
		margin: 0;
	}
	.result {
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.warn {
		color: var(--warn);
	}
	.rule {
		gap: var(--s1);
		padding-block: 8px;
	}
	.cond {
		display: grid;
		grid-template-columns: 1fr auto;
		align-items: center;
		gap: var(--s2);
		padding-block: 8px;
	}
	.yn {
		gap: var(--s2);
		flex-wrap: nowrap;
	}
	@media (max-width: 639px) {
		.cond {
			grid-template-columns: 1fr;
			gap: 6px;
		}
	}
	.add {
		grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
		align-items: end;
	}
	.docs {
		min-width: 560px;
	}
	.docs select {
		min-height: 36px;
	}
	.block {
		display: block;
	}
	h3 {
		margin-block-start: var(--s1);
	}
	.end {
		text-align: end;
	}
	.iprow {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
		align-items: end;
		gap: var(--s1);
	}
	.nowrap {
		flex-wrap: wrap;
	}
</style>
