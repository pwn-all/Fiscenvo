<script lang="ts">
	// Qualifying Free Zone Person part of a CT return: the de minimis test, the 0% / 9% split, the
	// classification rules and every revenue document with its class (docs/CORPORATE-TAX.md).
	// Nothing is assumed: unclassified revenue is shown and counts as non-qualifying.
	import { untrack } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { accountName, type Account } from '#lib/ledger.ts';
	import { QFZP_CLASSES, QFZP_CONDITIONS, QFZP_RULE_KINDS, type Classification, type QfzpClass, type QfzpResult, type QfzpRule } from '#lib/ct.ts';
	import type { CtProfile, Customer } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		start,
		q,
		editable,
		onchange,
		conditions = $bindable(),
		onanswer
	}: {
		cid: string;
		start: string;
		q: QfzpResult;
		editable: boolean;
		onchange: () => void;
		/** This return's answers to the other conditions (saved with the return through `onanswer`). */
		conditions: Record<string, boolean> | undefined;
		onanswer: () => void;
	} = $props();

	function answer(c: string, met: boolean) {
		conditions = { ...(conditions ?? {}), [c]: met };
		onanswer();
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

	async function classify(id: string, value: string) {
		busy = true;
		try {
			docs = await put<Classification>(`${base}/filings/ct/${start}/classification`, { qfzp: { [id]: value || null } });
			onchange();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	const shown = $derived((docs?.revenue ?? []).filter((l) => !onlyOpen || l.class === null));
	const tone = (c: QfzpClass | null) => (c === 'qualifying' ? 'ok' : c === null ? 'warn' : 'info');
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
					<label class="check"><input type="radio" name="qz-{c}" checked={conditions?.[c] === true} disabled={!editable} onchange={() => answer(c, true)} /><span>{t('qz.cond_met')}</span></label>
					<label class="check"><input type="radio" name="qz-{c}" checked={conditions?.[c] === false} disabled={!editable} onchange={() => answer(c, false)} /><span>{t('qz.cond_failed')}</span></label>
				</span>
			</li>
		{/each}
	</ul>

	<dl class="qz">
		<dt>{t('qz.qualifying')}</dt><dd class="num">{money(q.qualifying)}</dd>
		<dt>{t('qz.non_qualifying')}</dt><dd class="num">{money(q.non_qualifying)}</dd>
		{#if Number(q.unclassified)}<dt class="warn">{t('qz.unclassified')}</dt><dd class="num warn">{money(q.unclassified)}</dd>{/if}
		{#if Number(q.excluded)}<dt>{t('qz.excluded')}</dt><dd class="num">{money(q.excluded)}</dd>{/if}
	</dl>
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
									<select aria-label={t('qz.class_label')} value={l.by === 'document' ? (l.class ?? '') : ''} disabled={busy} onchange={(e) => classify(l.id!, e.currentTarget.value)}>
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
</style>
