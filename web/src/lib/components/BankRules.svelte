<script lang="ts">
	// Bank rules (docs/BANK.md "Rules"): tests on the text, reference, counterparty and amount (all or any), the
	// accounts they apply to and a priority; a line posted to an account, split across several (by percent, a fixed
	// amount or the rest) or made a purchase. Tried on the last 90 days before saving.
	import { untrack } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { EXPENSE_CATEGORIES, EXPENSE_TREATMENTS } from '#lib/types.ts';
	import { unchosenVat, type BankOverview, type BankRule, type RuleCondition } from '#lib/bank.ts';
	import { accountName } from '#lib/ledger.ts';
	import type { Dims } from '#lib/dimensions.ts';
	import Field from './Field.svelte';
	import DimsPicker from './DimsPicker.svelte';
	import Icon from './Icon.svelte';
	import Amount from './Amount.svelte';
	import History from './History.svelte';

	let { cid, overview }: { cid: string; overview: BankOverview } = $props();
	const api = $derived(`/api/companies/${cid}/bank/rules`);
	type SplitRow = { account: string; how: 'percent' | 'amount' | 'rest'; value: string; vat: string; dims: Dims };
	type Form = {
		contains: string;
		direction: string;
		conditions: RuleCondition[];
		any: boolean;
		account_ids: string[];
		priority: string;
		action: 'post' | 'split' | 'expense';
		account: string;
		vat: string;
		dims: Dims;
		splits: SplitRow[];
		supplier: string;
		category: string;
		treatment: string;
		auto: boolean;
	};
	const blank = (): Form => ({
		contains: '',
		direction: 'any',
		conditions: [],
		any: false,
		account_ids: [],
		priority: '0',
		action: 'post',
		account: '',
		vat: 'out_of_scope',
		dims: {},
		splits: [],
		supplier: '',
		category: 'other',
		treatment: 'standard',
		auto: true
	});
	let rules = $state<BankRule[]>([]);
	let form = $state<Form>(blank());
	let editing = $state<BankRule | null>(null);
	let errors = $state<Record<string, string>>({});
	let tried = $state<{ matched: number; lines: { id: string; date: string; amount: string; currency?: string; description: string; status: string; refused?: string | null }[] } | null>(null);
	let open = $state(false);
	const FIELDS = ['text', 'description', 'reference', 'counterparty', 'amount'] as const;
	const opsOf = (field: string) => (field === 'amount' ? ['equals', 'between'] : ['contains', 'equals', 'starts_with', 'ends_with']);
	const accounts = $derived(overview.accounts.filter((a) => !a.archived));
	const ledgerName = (code?: string | null) => {
		const a = overview.ledger_accounts.find((x) => x.code === code);
		return a ? `${a.code} · ${accountName(a)}` : (code ?? '');
	};
	const postable = $derived(overview.ledger_accounts.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` })));

	$effect(() => {
		const url = api;
		untrack(async () => {
			try {
				rules = await get<BankRule[]>(url);
			} catch (e) {
				toastError(e);
			}
		});
	});

	function body() {
		const f = form;
		const base = {
			contains: f.contains.trim(),
			direction: f.direction,
			conditions: f.conditions.map((c) => ({ ...c, value: c.field === 'amount' ? decimalInput(c.value) : c.value, to: c.op === 'between' ? decimalInput(c.to ?? '') : undefined })),
			any: f.any,
			account_ids: f.account_ids,
			priority: Number(f.priority) || 0,
			auto: f.auto
		};
		if (f.action === 'post') return { ...base, account: f.account, vat: /^4/.test(f.account) ? f.vat : undefined, dims: f.dims };
		if (f.action === 'split')
			return {
				...base,
				splits: f.splits.map((s) => ({
					account: s.account,
					percent: s.how === 'percent' ? decimalInput(s.value) : undefined,
					amount: s.how === 'amount' ? decimalInput(s.value) : undefined,
					vat: /^4/.test(s.account) ? s.vat : undefined,
					dims: s.dims
				}))
			};
		// Linked to a supplier's record (made by a tool, say), it stays so while the supplier is the same.
		const was = editing;
		return { ...base, supplier: f.supplier, supplier_id: f.supplier === was?.supplier ? was.supplier_id : undefined, category: f.category, treatment: f.treatment };
	}

	/** What only the person can say, before anything is asked of the server. */
	function complete() {
		errors = form.action === 'split' ? unchosenVat(form.splits) : {};
		return !Object.keys(errors).length;
	}

	async function test() {
		if (!complete()) return;
		try {
			tried = await post(`${api}/test`, body());
			errors = {};
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		}
	}

	let busy = $state(false);
	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (busy || !complete()) return;
		busy = true;
		try {
			if (editing) await put(`${api}/${editing.id}`, { ...body(), updated_at: editing.updated_at });
			else await post(api, body());
			rules = await get<BankRule[]>(api);
			toast(t('bank.rule_saved'));
			close();
		} catch (err) {
			const id = editing?.id;
			if (id && (await changedMeanwhile(err, async () => ((rules = await get<BankRule[]>(api)), edit(present(rules, id)))))) return;
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	function edit(r: BankRule | null) {
		editing = r;
		form = r
			? {
					contains: r.contains,
					direction: r.direction,
					conditions: (r.conditions ?? []).map((c) => ({ ...c })),
					any: !!r.any,
					account_ids: [...(r.account_ids ?? [])],
					priority: String(r.priority ?? 0),
					action: r.splits?.length ? 'split' : r.account ? 'post' : 'expense',
					account: r.account ?? '',
					vat: r.vat ?? 'exempt',
					dims: { ...(r.dims ?? {}) },
					splits: (r.splits ?? []).map((s) => ({ account: s.account, how: s.percent ? 'percent' : s.amount ? 'amount' : 'rest', value: s.percent ?? s.amount ?? '', vat: s.vat ?? 'exempt', dims: { ...(s.dims ?? {}) } })),
					supplier: r.supplier ?? '',
					category: r.category ?? 'other',
					treatment: r.treatment ?? 'standard',
					auto: r.auto
				}
			: blank();
		if (form.action === 'split' && !form.splits.length) form.splits = [];
		errors = {};
		tried = null;
		open = true;
	}

	function close() {
		open = false;
		editing = null;
		form = blank();
		tried = null;
	}

	async function remove(r: BankRule) {
		try {
			await del(`${api}/${r.id}`);
			rules = rules.filter((x) => x.id !== r.id);
			toast(t('bank.rule_deleted'));
		} catch (err) {
			toastError(err);
		}
	}

	const tests = (r: BankRule) =>
		[r.contains ? t('tr.rule_contains', { text: r.contains }) : null, ...(r.conditions ?? []).map((c) => t('tr.rule_test', { field: tc('tr.field', c.field), op: tc('tr.op', c.op), value: c.op === 'between' ? `${c.value}–${c.to}` : c.value }))]
			.filter(Boolean)
			.join(r.any ? ` ${t('tr.or')} ` : ` ${t('tr.and')} `);
	const action = (r: BankRule) =>
		r.splits?.length
			? r.splits.map((s) => `${ledgerName(s.account)} ${s.percent ? `${s.percent}%` : s.amount ? s.amount : t('tr.rest')}`).join(' + ')
			: r.account
				? ledgerName(r.account)
				: t('bank.rule.summary_expense', { text: '', supplier: r.supplier ?? '', category: tc('cat', r.category ?? '') });
</script>

<div class="stack">
	<p class="small muted">{t('tr.rules_sub')}</p>
	{#if !rules.length}
		<p class="muted">{t('bank.no_rules')}</p>
	{:else}
		<ul class="list">
			{#each rules as r (r.id)}
				<li class="stack tight rule">
					<span class="row between">
						<span class="stack tiny">
							<span>{tests(r)} → {action(r)}</span>
							<span class="row">
								<span class="badge">{tc('bank.dir', r.direction)}</span>
								{#if r.priority}<span class="badge info">{t('tr.priority_n', { n: r.priority })}</span>{/if}
								{#if r.account_ids?.length}<span class="badge">{t('tr.accounts_n', { n: r.account_ids.length })}</span>{/if}
								{#if r.auto}<span class="badge ok">{t('bank.rule.auto')}</span>{/if}
							</span>
						</span>
						{#if canWrite()}
							<span class="row">
								<button class="btn ghost icon sm" aria-label={t('common.edit')} onclick={() => edit(r)}><Icon name="edit" size={16} /></button>
								<button class="btn ghost icon sm" aria-label={t('common.delete')} onclick={() => remove(r)}><Icon name="trash" size={16} /></button>
							</span>
						{/if}
					</span>
					<History {cid} kind="bank_rules" id={r.id} />
				</li>
			{/each}
		</ul>
	{/if}

	{#if canWrite() && !open}
		<div><button class="btn primary" onclick={() => edit(null)}><Icon name="plus" size={18} />{t('bank.add_rule')}</button></div>
	{/if}

	{#if open}
		<form class="stack add-rule" onsubmit={save} novalidate>
			<h3>{editing ? t('tr.edit_rule') : t('bank.add_rule')}</h3>
			<span class="label">{t('tr.when')}</span>
			<div class="grid c2">
				<Field id="rl-contains" label={t('bank.rule.contains')} bind:value={form.contains} optional={!!form.conditions.length} error={errors.contains} />
				<Field id="rl-dir" label={t('bank.rule.direction')} bind:value={form.direction} options={['any', 'in', 'out'].map((d) => ({ value: d, label: tc('bank.dir', d) }))} error={errors.direction} />
			</div>
			{#each form.conditions as c, i (i)}
				<div class="cond">
					<Field id="rl-f-{i}" label={t('tr.field_label')} bind:value={c.field} options={FIELDS.map((f) => ({ value: f, label: tc('tr.field', f) }))} oninput={() => (c.op = opsOf(c.field)[0])} />
					<Field id="rl-o-{i}" label={t('tr.op_label')} bind:value={c.op} options={opsOf(c.field).map((o) => ({ value: o, label: tc('tr.op', o) }))} />
					<Field id="rl-v-{i}" field={`conditions.${i}`} label={c.op === 'between' ? t('tr.from') : t('tr.value')} bind:value={c.value} inputmode={c.field === 'amount' ? 'decimal' : undefined} error={errors[`conditions.${i}`]} />
					{#if c.op === 'between'}<Field id="rl-t-{i}" label={t('tr.to')} bind:value={c.to} inputmode="decimal" />{/if}
					<button type="button" class="btn ghost icon sm" aria-label={t('common.delete')} onclick={() => form.conditions.splice(i, 1)}><Icon name="trash" size={16} /></button>
				</div>
			{/each}
			<div class="row between">
				<button type="button" class="btn sm ghost" disabled={form.conditions.length >= 10} onclick={() => form.conditions.push({ field: 'amount', op: 'between', value: '', to: '' })}><Icon name="plus" size={16} />{t('tr.add_condition')}</button>
				{#if form.conditions.length + (form.contains.trim() ? 1 : 0) > 1}
					<label class="check"><input type="checkbox" bind:checked={form.any} /><span>{t('tr.match_any')}</span></label>
				{/if}
			</div>
			{#if accounts.length > 1}
				<fieldset class="scope">
					<legend class="label">{t('tr.scope')}</legend>
					{#each accounts as a (a.id)}
						<label class="check"><input type="checkbox" checked={form.account_ids.includes(a.id)} onchange={(e) => (form.account_ids = (e.currentTarget as HTMLInputElement).checked ? [...form.account_ids, a.id] : form.account_ids.filter((x) => x !== a.id))} /><span>{a.name}</span></label>
					{/each}
					<span class="hint">{t('tr.scope_hint')}</span>
				</fieldset>
			{/if}

			<div class="grid c2">
				<Field
					id="rl-action"
					label={t('bank.rule.action')}
					bind:value={form.action}
					options={[{ value: 'post', label: t('bank.rule.post') }, { value: 'split', label: t('tr.rule_split') }, { value: 'expense', label: t('bank.rule.expense') }]}
					oninput={() => form.action === 'split' && !form.splits.length && (form.splits = [{ account: '', how: 'rest', value: '', vat: '', dims: {} }, { account: '7100', how: 'percent', value: '', vat: '', dims: {} }])}
				/>
				<Field id="rl-priority" label={t('tr.priority')} bind:value={form.priority} type="number" step="1" hint={t('tr.priority_hint')} error={errors.priority} />
			</div>
			{#if form.action === 'post'}
				<Field id="rl-account" label={t('bank.account')} bind:value={form.account} options={[{ value: '', label: t('common.select') }, ...postable]} error={errors.account} />
				{#if /^4/.test(form.account)}<Field id="rl-vat" label={t('bank.income_vat')} bind:value={form.vat} options={(['out_of_scope', 'exempt', 'zero'] as const).map((v) => ({ value: v, label: tc('bank.income_vat', v) }))} error={errors.vat} />{/if}
				<div class="cond"><DimsPicker {cid} id="rl-dims" bind:value={form.dims} error={errors.dims} /></div>
			{:else if form.action === 'split'}
				{#each form.splits as s, i (i)}
					<div class="cond">
						<Field id="rl-s-a-{i}" field={`splits.${i}.account`} label={t('bank.account')} bind:value={s.account} options={[{ value: '', label: t('common.select') }, ...postable]} error={errors[`splits.${i}.account`]} />
						<Field id="rl-s-h-{i}" label={t('tr.split_how')} bind:value={s.how} options={(['percent', 'amount', 'rest'] as const).map((h) => ({ value: h, label: tc('tr.how', h) }))} />
						{#if s.how !== 'rest'}<Field id="rl-s-v-{i}" field={`splits.${i}.${s.how}`} label={s.how === 'percent' ? '%' : t('tr.amount')} bind:value={s.value} inputmode="decimal" dir="ltr" error={errors[`splits.${i}.percent`] ?? errors[`splits.${i}.amount`]} />{/if}
						{#if /^4/.test(s.account)}<Field id="rl-s-vat-{i}" field={`splits.${i}.vat`} label={t('bank.income_vat')} bind:value={s.vat} options={[{ value: '', label: t('common.select') }, ...(['out_of_scope', 'exempt', 'zero'] as const).map((v) => ({ value: v, label: tc('bank.income_vat', v) }))]} error={errors[`splits.${i}.vat`]} />{/if}
						<DimsPicker {cid} id="rl-s-d-{i}" field={`splits.${i}.dims`} bind:value={s.dims} error={errors[`splits.${i}.dims`]} />
						<button type="button" class="btn ghost icon sm" aria-label={t('common.delete')} disabled={form.splits.length <= 2} onclick={() => form.splits.splice(i, 1)}><Icon name="trash" size={16} /></button>
					</div>
				{/each}
				<div class="row between">
					<button type="button" class="btn sm ghost" disabled={form.splits.length >= 10} onclick={() => form.splits.push({ account: '', how: 'percent', value: '', vat: '', dims: {} })}><Icon name="plus" size={16} />{t('tr.add_split')}</button>
					{#if errors.splits}<span class="small err">{tc('v', errors.splits)}</span>{:else}<span class="hint">{t('tr.split_rule_hint')}</span>{/if}
				</div>
			{:else}
				<div class="grid c3">
					<Field id="rl-sup" label={t('bank.rule.supplier')} bind:value={form.supplier} error={errors.supplier} />
					<Field id="rl-cat" label={t('bank.rule.category')} bind:value={form.category} options={EXPENSE_CATEGORIES.map((c) => ({ value: c, label: tc('cat', c) }))} error={errors.category} />
					<Field id="rl-treat" label={t('bank.rule.treatment')} bind:value={form.treatment} options={EXPENSE_TREATMENTS.map((c) => ({ value: c, label: tc('treat', c) }))} error={errors.treatment} />
				</div>
			{/if}
			<label class="check"><input type="checkbox" bind:checked={form.auto} /><span>{t('bank.rule.auto')}</span></label>

			{#if tried}
				<div class="card-inner stack tight" role="status">
					<span class="strong">{t('tr.tried', { n: tried.matched })}</span>
					<ul class="list">
						{#each tried.lines.slice(0, 8) as l (l.id)}
							<li class="row between small"><span class="ellipsis" dir="auto">{date(l.date)} · {l.description}</span><span class="row">{#if l.refused}<span class="badge danger">{tc('v', l.refused)}</span>{/if}<span class="badge">{tc('bank.status', l.status)}</span><Amount value={l.amount} currency={l.currency ?? 'AED'} signed /></span></li>
						{/each}
					</ul>
				</div>
			{/if}
			<div class="row between">
				<button type="button" class="btn" onclick={test}><Icon name="search" size={16} />{t('tr.try_rule')}</button>
				<div class="row">
					<button type="button" class="btn ghost" onclick={close}>{t('common.cancel')}</button>
					<button type="submit" class="btn primary" disabled={busy}>{t('common.save')}</button>
				</div>
			</div>
		</form>
	{/if}
</div>

<style>
	.rule {
		padding: 10px 0;
	}
	.stack.tiny {
		gap: 2px;
		min-width: 0;
	}
	.add-rule,
	.card-inner {
		padding: var(--s2);
		border-radius: var(--radius);
		border: 1px solid var(--border);
	}
	.cond {
		display: flex;
		flex-wrap: wrap;
		gap: 8px;
		align-items: flex-end;
	}
	.cond > :global(.field) {
		flex: 1 1 140px;
	}
	.scope {
		display: flex;
		flex-wrap: wrap;
		gap: 6px 16px;
		border: 0;
		padding: 0;
		margin: 0;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		min-width: 0;
	}
	.err {
		color: var(--danger);
	}
</style>
