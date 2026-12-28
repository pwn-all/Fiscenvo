<script lang="ts">
	// Fixed asset register: manual assets and capitalised expenses, depreciation schedule, disposal, and the VAT
	// capital assets scheme (docs/TAX-FILING.md "Capital assets scheme").
	import { untrack } from 'svelte';
	import { decimalInput, sumAmounts } from '#lib/calc.ts';
	import { downloadBlob, getBlob, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { latest } from '#lib/latest.ts';
	import { isAdmin, canWrite, errorText, fieldErrors, level, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { accountName, type Account, type CapitalScheme, type AssetChange, type AssetClass, type FixedAsset } from '#lib/ledger.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import DimsPicker from '#lib/components/DimsPicker.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Amount from '#lib/components/Amount.svelte';
	import History from '#lib/components/History.svelte';
	import LinkedFiles from '#lib/components/LinkedFiles.svelte';

	// `adjusting`: corrections by adjusting entries only (docs/LEDGER.md): a posted asset keeps its acquisition and
	// depreciation, a disposal is recorded once, and a manual asset is corrected by reversing it and entering it again.
	let { cid, accounts, adjusting = false, yearStart }: { cid: string; accounts: Account[]; adjusting?: boolean; yearStart: string } = $props();
	const base = $derived(`/api/companies/${cid}/ledger/fixed-assets`);

	let classes = $state<AssetClass[]>([]);
	const classUrl = $derived(`/api/companies/${cid}/ledger/asset-classes`);
	let classOpen = $state(false);
	const methods = $derived(['straight_line', 'declining_balance', 'units_of_production'].map(value => ({ value, label: tc('fa', value) })));
	const newClass = () => ({ name: '', cost_account: '1500', accumulated_account: '1590', expense_account: '7200', impairment_account: '7900', method: 'straight_line', rate: '', total_units: '', useful_life_months: '36', intangible: false });
	let model = $state(newClass());
	const accountFields = ['cost_account', 'accumulated_account', 'expense_account', 'impairment_account'] as const;
	async function addClass(e: SubmitEvent) {
		e.preventDefault(); busy = true;
		try {
			await post(classUrl, { ...model, rate: decimalInput(model.rate) || null, total_units: decimalInput(model.total_units) || null, useful_life_months: Number(model.useful_life_months) });
			classes = await get<AssetClass[]>(classUrl); classOpen = false; model = newClass();
		} catch (e) { errors = fieldErrors(e); toastError(e); } finally { busy = false; }
	}
	const columns = ['opening', 'additions', 'disposals', 'depreciation', 'impairment', 'closing'] as const;
	let rows = $state<Record<string, string>[] | null>(null);
	let from = $state(untrack(() => yearStart));
	let to = $state(today());
	const last = latest();
	async function report(format = 'json') {
		const url = `${base}/roll-forward?from=${from}&to=${to}&format=${format}`;
		try {
			if (format === 'json') rows = (await last(get<{ rows: Record<string, string>[]; }>(url))).rows;
			else downloadBlob(await getBlob(url), `fixed-assets-${to}.${format}`);
		} catch (e) { toastError(e); }
	}
	const groups = ['production', 'impairments', 'partial_disposals'] as const;
	const metadata = ['tag', 'location', 'custodian'] as const;
	function terms(a: FixedAsset | null) {
		return {			class_id: a?.class_id ?? '', method: a?.method ?? '', rate: a?.rate ?? '', total_units: a?.total_units ?? '', in_use_from: a?.in_use_from ?? '', tag: a?.tag ?? '', location: a?.location ?? '', custodian: a?.custodian ?? '',
			production: $state.snapshot(a?.production ?? []), impairments: $state.snapshot(a?.impairments ?? []), partial_disposals: $state.snapshot(a?.partial_disposals ?? [])		};
	}
	let extra = $state(terms(null));
	const selected = $derived(classes.find(c => c.id === extra.class_id));
	let list = $state<FixedAsset[] | null>(null);
	let error = $state('');
	async function load() {
		try {
			[list, classes] = await Promise.all([get<FixedAsset[]>(base), get<AssetClass[]>(classUrl)]);
			if (rows) await report();
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(load);
	});
	const totals = $derived.by(() => {
		const held = (list ?? []).filter((a) => !a.reversal);
		return { cost: sumAmounts(held.map((a) => a.cost_held)), nbv: sumAmounts(held.map((a) => a.net_book_value)) };
	});

	// Add / edit ------------------------------------------------------------------------------
	type Form = { name: string; acquired: string; cost: string; residual: string; useful_life_months: string; paid_from: string; disposed: boolean; disposed_on: string; proceeds: string; notes: string; dims: Record<string, string>; cas: boolean; building: boolean; first_use: string; first_use_year: boolean; input_tax: string; initial_percent: string; uses: CapitalScheme['uses']; disposal: string; transferred: string; continues: string };
	let open = $state(false);
	let editing = $state<FixedAsset | null>(null);
	let f = $state<Form>(blank());
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	function blank(): Form {
		return { name: '', acquired: today(), cost: '', residual: '0', useful_life_months: '36', paid_from: '1010', disposed: false, disposed_on: today(), proceeds: '0', notes: '', dims: {}, ...scheme(null) };
	}
	function scheme(c: CapitalScheme | null | undefined) {
		return { cas: !!c, building: !!c?.building, first_use: c?.first_use ?? '', first_use_year: c?.first_use_year ?? !!c, input_tax: c?.input_tax ?? '', initial_percent: c?.initial_percent ?? '', uses: (c?.uses ?? []).map((u) => ({ ...u })), disposal: c?.disposal ?? '', transferred: c?.transferred ?? '', continues: c?.continues ? String(c.continues) : '' };
	}
	let correcting = $state(false);
	const frozen = $derived(adjusting && !!editing && !correcting);
	// With adjusting entries only, the entries already recorded stay; the next ones can be added (docs/LEDGER.md).
	const entered = (key: (typeof groups)[number]) => editing?.[key]?.length ?? 0;
	function edit(a: FixedAsset | null) {
		editing = a; extra = terms(a);
		correcting = false;
		f = a
			? {
					name: a.name,
					acquired: a.acquired,
					cost: a.cost,
					residual: a.residual,
					useful_life_months: String(a.useful_life_months),
					paid_from: a.paid_from ?? '1010',
					disposed: !!a.disposed,
					disposed_on: a.disposed ?? today(),
					proceeds: a.proceeds,
					notes: a.notes ?? '',
					dims: { ...(a.dims ?? {}) },
					...scheme(a.capital_scheme)
				}
			: blank();
		errors = {};
		open = true;
	}
	const fromExpense = $derived(editing?.source === 'expense');
	const sold = $derived(editing?.sale && !editing.sale.returned ? editing.sale : null);
	// Executive Regulation Art. 57(1): AED 5,000,000 or more excluding VAT, 5 years or more (10 for a building).
	const casCandidate = $derived(Number(f.cost) >= 5_000_000 && Number(f.useful_life_months) >= 60);
	const intervals = $derived(f.building ? 10 : 5);
	const attributions = $derived((['taxable', 'exempt', 'residual'] as const).map((v) => ({ value: v, label: t(`vr.attr.${v}`) })));

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		const values = (changes: AssetChange[]) => changes.map(c => ({ ...c, amount: decimalInput(c.amount) }));
		const body = {
			...extra, class_id: extra.class_id || null, rate: decimalInput(extra.rate) || null, total_units: decimalInput(extra.total_units) || null, in_use_from: extra.in_use_from || null,
			tag: extra.tag || null, location: extra.location || null, custodian: extra.custodian || null,
			production: values(extra.production), impairments: values(extra.impairments), partial_disposals: values(extra.partial_disposals),
			name: f.name,
			acquired: f.acquired,
			cost: f.cost,
			residual: f.residual || '0',
			useful_life_months: Number(f.useful_life_months),
			paid_from: f.paid_from,
			disposed: f.disposed && !sold ? f.disposed_on : undefined,
			proceeds: f.disposed && !sold ? f.proceeds || '0' : undefined,
			notes: f.notes || undefined,
			dims: f.dims,
			capital_scheme: f.cas
				? {
						building: f.building,
						first_use: f.first_use || null,
						first_use_year: f.first_use_year,
						input_tax: f.input_tax || null,
						initial_percent: f.initial_percent || null,
						uses: f.uses.filter((u) => u.year <= intervals),
						disposal: f.disposed ? f.disposal || null : null,
						transferred: f.transferred || null,
						continues: f.continues ? Number(f.continues) : null
					}
				: null
		};
		try {
			if (editing && correcting) await post(`${base}/${editing.id}/reverse`, { replacement: body, updated_at: editing.updated_at });
			else if (editing) await put(`${base}/${editing.id}`, { ...body, updated_at: editing.updated_at });
			else await post(base, body);
			open = false;
			toast(t('lg.asset_saved'));
			await load();
		} catch (err) {
			const id = editing?.id;
			if (id && (await changedMeanwhile(err, async () => (await load(), edit(present(list, id)))))) return;
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function reverseOnly(a: FixedAsset) {
		if (!(await ask({ title: t('lg.assets.reverse_title'), body: t('lg.assets.reverse_body'), confirm: t('lg.reverse'), danger: true }))) return;
		try {
			await post(`${base}/${a.id}/reverse`, { updated_at: a.updated_at });
			open = false;
			toast(t('lg.reversed_done'));
			await load();
		} catch (err) {
			if (await changedMeanwhile(err, async () => (await load(), edit(present(list, a.id))))) return;
			toastError(err);
		}
	}
</script>

<div class="stack">
	<div class="row between">
		<p class="small muted grow">{t('fa.hint')}</p>
		{#if isAdmin()}<button class="btn" onclick={()=>{classOpen=true;model=newClass();errors={}}}>{t('fa.newClass')}</button>{/if}
		<button class="btn" onclick={()=>rows?rows=null:report()}>{t('fa.roll')}</button>
		{#if canWrite()}<button class="btn primary" onclick={() => edit(null)}><Icon name="plus" size={18} />{t('lg.assets.new')}</button>{/if}
	</div>
	{#if rows}
	<section class="card stack">
		<h2 class="h3">{t('fa.roll')}</h2>
		<div class="row">
			<Field id="roll-from" type="date" label={t('fa.from')} bind:value={from}/>
			<Field id="roll-to" type="date" label={t('fa.to')} bind:value={to}/>
			<button class="btn" onclick={()=>report()}>{t('fa.refresh')}</button>
			{#each ['csv','xlsx','pdf'] as fmt}<button class="btn sm" onclick={()=>report(fmt)}>{fmt.toUpperCase()}</button>{/each}
		</div>
		{#if rows.length}
		<div class="table-wrap"><table class="table">
			<thead><tr><th>{t('fa.class')}</th>{#each columns as c}<th class="num">{t(`fa.${c}`)}</th>{/each}</tr></thead>
			<tbody>{#each rows as row}<tr><td>{row.name}</td>{#each columns as c}<td class="num">{money(row[c])}</td>{/each}</tr>{/each}</tbody>
		</table></div>
		{:else}<p class="muted">{t('lg.assets.empty')}</p>{/if}
	</section>
	{/if}
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	{#if !list}
		<div class="skeleton" style="height: 160px"></div>
	{:else if !list.length}
		<div class="card empty"><h3>{t('lg.assets.empty')}</h3><p>{t('lg.assets.empty_sub')}</p></div>
	{:else}
		<div class="stats">
			<div class="card stat"><span class="muted small">{t('lg.assets.cost')}</span><span class="value"><Amount value={totals.cost} /></span></div>
			<div class="card stat"><span class="muted small">{t('lg.assets.nbv')}</span><span class="value"><Amount value={totals.nbv} /></span></div>
		</div>
		<section class="card flush">
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr><th>{t('lg.assets.name')}</th><th>{t('lg.assets.acquired')}</th><th class="num">{t('lg.assets.cost')}</th><th class="num">{t('lg.assets.monthly')}</th><th class="num">{t('lg.assets.accumulated')}</th><th class="num">{t('lg.assets.nbv')}</th></tr>
					</thead>
					<tbody>
						{#each list as a (a.id)}
							<tr class="link" onclick={() => edit(a)}>
								<td>
									<button type="button" class="linkish strong" onclick={(e) => (e.stopPropagation(), edit(a))}>{a.name}</button>{#if a.class}<span class="badge">{a.class.name}</span>{/if}
									{#if a.source === 'expense'}<span class="badge info">{t('lg.assets.from_expense')}</span>{/if}
									{#if a.disposed}<span class="badge">{t('lg.assets.disposed_on', { date: date(a.disposed) })}</span>{/if}
									{#if a.reversal}<span class="badge">{t('lg.reversed')}</span>{/if}
									{#if a.corrects}<span class="badge info">{t('exp.correction_badge')}</span>{/if}
								</td>
								<td class="nowrap">{date(a.acquired)}</td>
								<td class="num">{money(a.cost)}</td>
								<td class="num">{money(a.monthly_depreciation)}</td>
								<td class="num">{money(a.accumulated_depreciation)}</td>
								<td class="num strong">{money(a.net_book_value)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		</section>
	{/if}
</div>

<Modal bind:open={classOpen} title={t('fa.newClass')} wide>
	<form class="stack" onsubmit={addClass}>
		<div class="grid c2">
			<Field id="class-name" label={t('fa.class')} bind:value={model.name} error={errors.name}/>
			<Field id="class-life" label={t('lg.assets.life')} inputmode="numeric" bind:value={model.useful_life_months} error={errors.useful_life_months}/>
			{#each accountFields as k,i}
				<Field id={'class-'+k} field={k} label={tc('fa', k)} bind:value={model[k]} options={accounts.filter(a=>a.type===(i<2?'asset':'expense') && (a.custom || a.code===newClass()[k])).map(a=>({value:a.code,label:a.code+' · '+accountName(a)}))} error={errors[k]}/>
			{/each}
			<Field id="class-method" label={t('fa.method')} options={methods} bind:value={model.method}/>
			{#if model.method==='declining_balance'}<Field id="class-rate" label={t('fa.rate')} inputmode="decimal" bind:value={model.rate} error={errors.rate}/>
			{:else if model.method==='units_of_production'}<Field id="class-units" label={t('fa.units')} inputmode="decimal" bind:value={model.total_units} error={errors.total_units}/>{/if}
		</div>
		<label class="check"><input type="checkbox" bind:checked={model.intangible}/>{t('fa.intangible')}</label>
		<div class="row end"><button class="btn primary" disabled={busy}>{t('common.save')}</button></div>
	</form>
</Modal>

<Modal bind:open title={editing ? editing.name : t('lg.assets.new')} wide>
	<form class="stack" onsubmit={save} novalidate>
		{#if editing?.reversal}<div class="alert">{t('exp.reversed_on', { date: date(editing.reversal.at) })}</div>
		{:else if correcting}<div class="alert warn">{t('lg.assets.correcting_banner')}</div>
		{:else if frozen}<div class="alert">{t('lg.assets.adjusting_banner')}</div>{/if}
		<fieldset class="stack" disabled={!canWrite() || !!editing?.reversal}>
			{#if fromExpense}<div class="alert">{t('lg.assets.expense_note')}</div>{/if}
			<div class="grid c2">
				<Field id="fa-class" label={t('fa.class')} bind:value={extra.class_id} disabled={frozen||fromExpense} options={[{value:'',label:t('fa.default')},...classes.map(c=>({value:c.id,label:c.name}))]} oninput={()=>queueMicrotask(()=>{if(selected)f.useful_life_months=String(selected.useful_life_months);extra.method=''})} error={errors.class_id}/>
				<Field id="fa-use" type="date" label={t('fa.use')} bind:value={extra.in_use_from} optional disabled={frozen} error={errors.in_use_from}/>
				<Field id="fa-name" label={t('lg.assets.name')} bind:value={f.name} error={errors.name} optional={fromExpense} disabled={frozen} />
				<Field id="fa-acquired" label={t('lg.assets.acquired')} type="date" bind:value={f.acquired} error={errors.acquired} readonly={fromExpense} disabled={frozen} />
				<Field id="fa-cost" label={t('lg.assets.cost')} bind:value={f.cost} inputmode="decimal" dir="ltr" error={errors.cost} readonly={fromExpense} disabled={frozen} />
				<Field id="fa-residual" label={t('lg.assets.residual')} bind:value={f.residual} inputmode="decimal" dir="ltr" error={errors.residual} hint={t('lg.assets.residual_hint')} disabled={frozen} />
				<Field id="fa-life" label={t('lg.assets.life')} bind:value={f.useful_life_months} inputmode="numeric" dir="ltr" error={errors.useful_life_months} readonly={fromExpense} disabled={frozen} />
				<DimsPicker {cid} id="fa-dims" bind:value={f.dims} error={errors.dims} />
				{#if !fromExpense}
					<Field id="fa-paid" label={t('lg.assets.paid_from')} bind:value={f.paid_from} options={accounts.map((a) => ({ value: a.code, label: `${a.code} · ${accountName(a)}` }))} error={errors.paid_from} disabled={frozen} />
				{/if}
			</div>
			<div class="grid c2">
				<Field id="fa-method" label={t('fa.method')} bind:value={extra.method} options={[{value:'',label:tc('fa', selected?.method||'straight_line')+' · '+t('fa.default')},...methods]} disabled={frozen} error={errors.method}/>
				{#if extra.method==='declining_balance'}<Field id="fa-rate" label={t('fa.rate')} bind:value={extra.rate} inputmode="decimal" disabled={frozen} error={errors.rate}/>
				{:else if extra.method==='units_of_production'}<Field id="fa-units" label={t('fa.units')} bind:value={extra.total_units} inputmode="decimal" disabled={frozen} error={errors.total_units}/>{/if}
			</div>
			<details><summary>{t('fa.details')}</summary>
				<div class="grid c3">{#each metadata as key}<Field id={'fa-'+key} label={t(`fa.${key}`)} optional bind:value={extra[key]} error={errors[key]}/>{/each}</div>
			</details>
			{#each groups as key}
				{#if key!=='production' || (extra.method||selected?.method)==='units_of_production' || extra.production.length}
					<div class="stack tight">
						<div class="row"><button class="btn sm" type="button" disabled={!!sold} onclick={()=>extra[key].push({date:today(),amount:''})}>+ {t(`fa.${key}`)}</button>
						{#if extra[key].length}<span class="small muted">{t(`fa.${key}Hint`)}</span>{/if}</div>
						{#each extra[key] as change,i}
							<div class="row">
								<Field id={key+i+'date'} type="date" label={t('items.date')} bind:value={change.date} disabled={frozen && i < entered(key)}/>
								<Field id={key+i+'amount'} label={t(`fa.${key}`)} bind:value={change.amount} inputmode="decimal" dir="ltr" disabled={frozen && i < entered(key)} error={errors[key]}/>
								<button class="btn sm" type="button" disabled={frozen && i < entered(key)} onclick={()=>extra[key].splice(i,1)}>{t('fa.remove')}</button>
							</div>
						{/each}
					</div>
				{/if}
			{/each}
			{#if sold}
				<!-- Sold on an invoice: the invoice holds the supply and its VAT, the register the disposal. -->
				<div class="alert">{t('lg.assets.sold_on', { date: date(sold.date), amount: money(sold.proceeds) })} <a href="/c/{cid}/invoices/{sold.invoice_id}">{t('lg.assets.open_invoice')}</a></div>
			{:else}
				<label class="check"><input type="checkbox" bind:checked={f.disposed} disabled={frozen && !!editing?.disposed} /><span>{t('lg.assets.dispose')}</span></label>
				{#if f.disposed}
					<div class="grid c2">
						<Field id="fa-disposed" label={t('lg.assets.disposed')} type="date" bind:value={f.disposed_on} error={errors.disposed} disabled={frozen && !!editing?.disposed} />
						<Field id="fa-proceeds" label={t('lg.assets.proceeds')} bind:value={f.proceeds} inputmode="decimal" dir="ltr" error={errors.proceeds} hint={t('lg.assets.proceeds_hint')} disabled={frozen && !!editing?.disposed} />
					</div>
				{/if}
				{#if editing && !editing.sale && !editing.disposed && level('accounting') === 'full'}<p class="small"><a href="/c/{cid}/invoices/new?asset={editing.id}">{t('lg.assets.sell')}</a></p>{/if}
			{/if}
			<label class="check"><input type="checkbox" bind:checked={f.cas} /><span>{t('vr.cas.on')}</span></label>
			{#if f.cas}
				<p class="small muted">{t('vr.cas.how')}</p>
				{#if !f.continues}
					<label class="check"><input type="checkbox" bind:checked={f.first_use_year} /><span>{t('vr.cas.first_use_year')}</span></label>
				{/if}
				<label class="check"><input type="checkbox" bind:checked={f.building} /><span>{t('vr.cas.building')}</span></label>
				<div class="grid c2">
					<Field id="fa-first-use" label={t('vr.cas.first_use')} type="date" bind:value={f.first_use} optional hint={t('vr.cas.first_use_hint')} error={errors['capital_scheme.first_use']} />
					<Field id="fa-w" field="capital_scheme.input_tax" label={t('vr.cas.input_tax')} bind:value={f.input_tax} inputmode="decimal" dir="ltr" optional={fromExpense} hint={fromExpense ? t('vr.cas.from_purchase') : undefined} error={errors['capital_scheme.input_tax']} />
					<Field id="fa-x" field="capital_scheme.initial_percent" label={t('vr.cas.initial_percent')} bind:value={f.initial_percent} inputmode="numeric" dir="ltr" maxlength={3} optional={fromExpense} hint={fromExpense ? t('vr.cas.x_hint') : undefined} error={errors['capital_scheme.initial_percent']} />
				</div>
				{#each f.uses as u, i (i)}
					<div class="row line">
						<Field id="fa-uy-{i}" field={`capital_scheme.uses.${i}.year`} label={t('vr.cas.from_year')} bind:value={u.year} options={Array.from({ length: intervals - 1 }, (_, k) => ({ value: k + 2, label: String(k + 2) }))} error={errors[`capital_scheme.uses.${i}.year`]} />
						<Field id="fa-ua-{i}" field={`capital_scheme.uses.${i}.attribution`} label={t('vr.cas.use')} bind:value={u.attribution} options={attributions} error={errors[`capital_scheme.uses.${i}.attribution`]} />
						<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => (f.uses = f.uses.filter((_, n) => n !== i))}><Icon name="trash" size={18} /></button>
					</div>
				{/each}
				<div><button type="button" class="btn" onclick={() => f.uses.push({ year: 2, attribution: 'exempt' })}><Icon name="plus" size={18} />{t('vr.cas.add_use')}</button></div>
				<div class="grid c2">
					<Field id="fa-transferred" label={t('vr.cas.transferred')} type="date" bind:value={f.transferred} optional hint={t('vr.cas.transferred_hint')} error={errors['capital_scheme.transferred']} />
					<Field id="fa-continues" label={t('vr.cas.continues')} bind:value={f.continues} options={[{ value: '', label: '—' }, ...Array.from({ length: intervals - 1 }, (_, k) => ({ value: String(k + 2), label: String(k + 2) }))]} hint={t('vr.cas.continues_hint')} error={errors['capital_scheme.continues']} />
				</div>
				{#if f.disposed && !f.transferred}
					<Field id="fa-disposal" label={t('vr.cas.disposal')} bind:value={f.disposal} options={[{ value: '', label: '—' }, ...(['taxable', 'exempt', 'non_business'] as const).map((v) => ({ value: v, label: t(`vr.cas.disposal.${v}`) }))]} error={errors['capital_scheme.disposal']} />
				{/if}
			{:else if casCandidate}
				<p class="alert small">{t('vr.cas.candidate')}</p>
			{/if}
			<Field id="fa-notes" label={t('exp.notes')} type="textarea" rows={2} bind:value={f.notes} optional error={errors.notes} />
		</fieldset>
		{#if editing?.schedule.length}
			<details>
				<summary class="strong">{t('lg.assets.schedule')}</summary>
				<div class="table-wrap schedule">
					<table class="table">
						<tbody>
							{#each editing.schedule as row}
								<tr><td>{date(row.date)}</td><td class="num">{money(row.amount)}</td></tr>
							{/each}
						</tbody>
					</table>
				</div>
			</details>
		{/if}
		<div class="row between wrap">
			<div class="row">
				{#if frozen && canWrite() && editing && !fromExpense && !editing.reversal}
					<button type="button" class="btn sm" onclick={() => (correcting = true)}>{t('exp.reenter')}</button>
					<button type="button" class="btn sm ghost" onclick={() => reverseOnly(editing!)}>{t('lg.reverse')}</button>
				{/if}
			</div>
			<div class="row">
				<button type="button" class="btn" onclick={() => (open = false)}>{canWrite() ? t('common.cancel') : t('common.close')}</button>
				{#if canWrite() && !editing?.reversal}<button class="btn primary" disabled={busy}>{busy ? t('common.loading') : correcting ? t('exp.reenter_save') : t('common.save')}</button>{/if}
			</div>
		</div>
	</form>
	{#if editing}{#key editing.id}<LinkedFiles {cid} kind="fixed_asset" id={editing.id} /><History {cid} kind="fixed_assets" id={editing.id} />{/key}{/if}
</Modal>

<style>
	.stats {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: var(--s2);
	}
	.stat {
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	.value {
		font-size: clamp(1.4rem, 1rem + 1.2vw, 2rem);
	}
	.nowrap {
		white-space: nowrap;
	}
	.linkish {
		border: 0;
		background: none;
		padding: 0;
		font: inherit;
		font-weight: 600;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.schedule {
		max-height: 260px;
		overflow-y: auto;
		margin-block-start: var(--s1);
	}
	details summary {
		cursor: pointer;
	}
	.line {
		align-items: flex-end;
		flex-wrap: wrap;
	}
</style>
