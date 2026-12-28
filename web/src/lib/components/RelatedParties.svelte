<script lang="ts">
	// Related parties and connected persons, and the transfer pricing disclosure of a CT period
	// (docs/CORPORATE-TAX.md). Tags live in the CT profile; document types and manual lines in the return.
	import { untrack } from 'svelte';
	import { ApiError, downloadBlob, get, getBlob, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { sameCtVersion, classificationVersion, periodLoader, TP_BASES, TP_METHODS, TP_TYPES, type Classification, type Party, type TpManual, type TpSchedule, type TpValue } from '#lib/ct.ts';
	import type { CtProfile, Customer, Filing, FilingSummary } from '#lib/types.ts';
	import Field from './Field.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid, periods }: { cid: string; periods: FilingSummary[] } = $props();
	const base = $derived(`/api/companies/${cid}`);

	let parties = $state<Party[] | null>(null);
	let customers = $state<Customer[]>([]);
	let start = $state('');
	type Loaded = { url: string; filing: Filing; classification: Classification };
	let loaded = $state<Loaded | null>(null);
	let loadError = $state('');
	const current = $derived(loaded?.url === base && loaded.filing.period_start === start && loaded.classification.period_start === start ? loaded : null);
	const docs = $derived(current?.classification ?? null);
	const schedule: TpSchedule | null = $derived(current?.filing.ct?.transfer_pricing ?? null);
	const documentation = $derived(current?.filing.ct?.tp_documentation ?? null);
	let busy = $state(false);

	$effect(() => {
		const b = base;
		untrack(async () => {
			try {
				const [p, c] = await Promise.all([get<CtProfile>(`${b}/ct-profile`), get<Customer[]>(`${b}/customers`)]);
				if (base !== b) return;
				parties = p.related_parties;
				customers = c;
			} catch (e) {
				toastError(e);
			}
		});
	});
	$effect(() => {
		if (!start && periods.length) start = periods[0].period_start;
	});
	const readPeriod = periodLoader<Loaded>(
		(r) => { loaded = r; },
		(e) => { loadError = errorText(e); }
	);
	function loadPeriod(s: string) {
		const url = base;
		loadError = '';
		valueKey = null;
		return readPeriod(s ? async () => {
			const path = `${url}/filings/ct/${s}`;
			const [filing, classification] = await Promise.all([get<Filing>(path), get<Classification>(`${path}/classification`)]);
			if (filing.period_start !== s || !sameCtVersion(filing, classification)) throw new ApiError(409, 'filing_changed', '');
			return { url, filing, classification };
		} : null);
	}
	$effect(() => {
		const s = start;
		base;
		untrack(() => {
			manual = { party: '', type: 'interest', income: false, amount: '', description: '' };
			direction = 'expenditure';
			manualErr = '';
			void loadPeriod(s);
		});
	});

	const scheduleName = (id: string) => schedule?.parties?.find((p) => p.id === id)?.name ?? partyName(id);
	const partyName = (id: string) => parties?.find((p) => p.id === id)?.name ?? t('rp.unknown');
	const editable = $derived(canWrite() && !!classificationVersion(docs, start));

	// --- Tags ------------------------------------------------------------------------------------
	let editing = $state<number | null>(null);
	let draft = $state<Party>(blank());
	let errs = $state<Record<string, string>>({});
	function blank(): Party {
		return { name: '', customer_id: null, trn: '', tin: '', country: 'AE', related_party: true, connected_person: false, basis: 'ownership', related_parties: [] };
	}
	// The other saved parties a Connected Person can be linked to (its Related Parties).
	const linkable = $derived((parties ?? []).filter((p) => p.id && p.id !== draft.id));
	function link(id: string, on: boolean) {
		const now = draft.related_parties ?? [];
		draft.related_parties = on ? [...now, id] : now.filter((x) => x !== id);
	}

	// --- What a schedule row records: method, arm's length or market value, evidence -----------------------
	let valueKey = $state<string | null>(null);
	let value = $state<TpValue>({});
	let valueRow = $state<{ income: boolean; expenditure: boolean; asset: boolean }>({ income: true, expenditure: true, asset: false });
	function openValue(key: string, income: boolean, expenditure: boolean, asset = false) {
		const v = docs?.tp_values?.[key] ?? {};
		value = { method: v.method ?? '', method_other: v.method_other ?? '', market_income: v.market_income ?? '', market_expenditure: v.market_expenditure ?? '', evidence: v.evidence ?? '', downward_approved: !!v.downward_approved, seller_taxed: !!v.seller_taxed };
		valueRow = { income, expenditure, asset: asset || !!v.seller_taxed };
		valueKey = key;
	}
	async function saveValue(e: SubmitEvent) {
		e.preventDefault();
		const blankish = (x?: string | null) => (x?.trim() ? x.trim() : null);
		const v = {
			method: blankish(value.method),
			method_other: value.method === 'other' ? blankish(value.method_other) : null,
			market_income: blankish(value.market_income) ? decimalInput(value.market_income!) : null,
			market_expenditure: blankish(value.market_expenditure) ? decimalInput(value.market_expenditure!) : null,
			evidence: blankish(value.evidence),
			downward_approved: !!value.downward_approved,
			seller_taxed: !!value.seller_taxed
		};
		const empty = !v.method && !v.market_income && !v.market_expenditure && !v.evidence;
		if (valueKey) await classify({ tp_values: { [valueKey]: empty ? null : v } });
	}
	const recorded = (key: string) => docs?.tp_values?.[key];
	let customerPick = $state('');
	function open(i: number | null) {
		draft = i === null ? blank() : { ...parties![i], trn: parties![i].trn ?? '', tin: parties![i].tin ?? '' };
		customerPick = draft.customer_id ?? '';
		errs = {};
		editing = i ?? -1;
	}
	/** Picking a customer fills the name and TRN the form needs, unless typed: those of a customer picked before are not. */
	function pickCustomer() {
		const brings = (id?: string | null) => {
			const c = customers.find((x) => x.id === id);
			return { name: c?.legal_name || c?.name || '', trn: c?.trn ?? '' };
		};
		const [was, now] = [brings(draft.customer_id), brings(customerPick)];
		draft.customer_id = customerPick || null;
		if (!draft.name || draft.name === was.name) draft.name = now.name;
		if (!draft.trn || draft.trn === was.trn) draft.trn = now.trn;
	}
	async function saveParties(next: Party[], index: number) {
		busy = true;
		errs = {};
		try {
			const body = next.map((p) => ({ ...p, trn: p.trn || null, tin: p.tin || null, customer_id: p.customer_id || null }));
			parties = (await put<CtProfile>(`${base}/ct-profile/related-parties`, { parties: body })).related_parties;
			editing = null;
			toast(t('rp.saved'));
			await loadPeriod(start);
		} catch (e) {
			// Errors come back as parties.<index>.<field>; show those of the party being edited.
			const prefix = `parties.${index}.`;
			errs = Object.fromEntries(Object.entries(fieldErrors(e)).filter(([k]) => k.startsWith(prefix)).map(([k, v]) => [k.slice(prefix.length), v]));
			toastError(e);
		} finally {
			busy = false;
		}
	}
	function submit(e: SubmitEvent) {
		e.preventDefault();
		const list = [...(parties ?? [])];
		const i = editing === -1 || editing === null ? list.length : editing;
		list[i] = { ...draft };
		saveParties(list, i);
	}
	async function remove(i: number) {
		if (!(await ask({ title: t('rp.delete_confirm'), body: parties![i].name, confirm: t('common.delete'), danger: true }))) return;
		// A Connected Person linked to it loses the link: the server refuses links to parties that are not there.
		const gone = parties![i].id;
		saveParties(
			parties!.filter((_, j) => j !== i).map((p) => ({ ...p, related_parties: (p.related_parties ?? []).filter((x) => x !== gone) })),
			-1
		);
	}

	// --- Document types and manual lines ---------------------------------------------------------
	async function classify(body: Record<string, unknown>) {
		const expected = classificationVersion(docs, start);
		const shown = current;
		if (busy || !canWrite() || !shown || !expected) return false;
		busy = true;
		try {
			const path = `${shown.url}/filings/ct/${expected.period_start}`;
			await put<Classification>(`${path}/classification`, { ...body, expected });
			if (shown !== current) return false;
			await loadPeriod(expected.period_start);
			return current?.url === shown.url && start === expected.period_start;
		} catch (e) {
			if (shown === current && e instanceof ApiError && e.error === 'filing_changed') await loadPeriod(expected.period_start);
			toastError(e);
			return false;
		} finally {
			busy = false;
		}
	}
	let manual = $state<TpManual>({ party: '', type: 'interest', income: false, amount: '', description: '' });
	let direction = $state<'income' | 'expenditure'>('expenditure');
	let manualErr = $state('');
	async function addManual(e: SubmitEvent) {
		e.preventDefault();
		manualErr = isDecimal(decimalInput(manual.amount), 2, false) ? '' : 'invalid_decimal';
		if (manualErr || !manual.party || !docs) return;
		if (await classify({ tp_manual: [...docs.tp_manual, { ...manual, amount: decimalInput(manual.amount), income: direction === 'income' }] })) {
			manual = { ...manual, amount: '', description: '' };
		}
	}

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf', what: 'transfer-pricing' | 'local-file' = 'transfer-pricing') {
		if (!docs) return;
		const period = docs.period_start;
		try {
			downloadBlob(await getBlob(`${base}/filings/ct/${period}/${what}?format=${format}`), `${what === 'local-file' ? 'tp-local-file' : 'tp-disclosure'}-${period}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}
	const typeOptions = TP_TYPES.map((k) => ({ value: k, label: tc('tp.type', k) }));
	const fmt = (n: string) => Number(n).toLocaleString('en-AE');
</script>

<div class="stack loose">
	<section class="card stack">
		<div class="card-title">
			<h2>{t('rp.title')}</h2>
			{#if canWrite()}<button class="btn sm" onclick={() => open(null)}><Icon name="plus" size={16} />{t('rp.add')}</button>{/if}
		</div>
		<p class="small muted">{t('rp.intro')}</p>
		{#if !parties}
			<div class="skeleton" style="height: 80px"></div>
		{:else if !parties.length}
			<p class="muted">{t('rp.none')}</p>
		{:else}
			<ul class="list">
				{#each parties as p, i (p.id)}
					<li class="row between party">
						<span class="stack tight grow">
							<span class="strong">{p.name}</span>
							<span class="row tags">
								{#if p.related_party}<span class="badge accent">{t('rp.related_party')}</span>{/if}
								{#if p.connected_person}<span class="badge info">{t('rp.connected_person')}</span>{/if}
								<span class="small muted">{tc('rp.basis', p.basis)} · {p.country}{#if p.trn}{' · '}<bdi>{p.trn}</bdi>{/if}{#if p.related_parties?.length}{' · '}{t('ctx.rp_with', { names: p.related_parties.map(partyName).join(', ') })}{/if}</span>
							</span>
						</span>
						{#if canWrite()}
							<span class="row nowrap">
								<button class="btn ghost icon" aria-label={t('common.edit')} onclick={() => open(i)}><Icon name="edit" size={18} /></button>
								<button class="btn ghost icon" aria-label={t('common.delete')} disabled={busy} onclick={() => remove(i)}><Icon name="trash" size={18} /></button>
							</span>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>

	<section class="card stack">
		<div class="card-title">
			<h2>{t('tp.title')}</h2>
			{#if schedule}
				<span class="row">
					{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
						<button class="btn sm ghost" onclick={() => exportAs(f)}><Icon name="download" size={16} />{f.toUpperCase()}</button>
					{/each}
				</span>
			{/if}
		</div>
		<p class="small muted">{t('tp.intro')}</p>
		{#if !periods.length}
			<p class="muted">{t('tp.no_periods')}</p>
		{:else}
			<div class="period">
				<Field id="tp-period" label={t('tp.period')} bind:value={start} options={periods.map((p) => ({ value: p.period_start, label: `${date(p.period_start)} – ${date(p.period_end)}` }))} />
			</div>
			{#if loadError}
				<div class="alert danger row between wrap" role="alert">
					{loadError}
					<button class="btn sm" onclick={() => loadPeriod(start)}>{t('common.retry')}</button>
				</div>
			{:else if !schedule || !docs}
				<div class="skeleton" style="height: 160px"></div>
			{:else}
				{#if docs.tp_ambiguous?.length}
					<div class="alert warn" role="alert">{t('chk.ct_tp_ambiguous_party')} ({docs.tp_ambiguous.length})</div>
				{/if}
				<div class="alert {schedule.related_required ? 'warn' : ''}">
					<strong>{t('tp.related_total', { amount: money(schedule.related_total) })}</strong> ·
					{schedule.related_required
						? t('tp.related_required', { limit: fmt(schedule.total_threshold), per_type: fmt(schedule.type_threshold) })
						: t('tp.related_not_required', { limit: fmt(schedule.total_threshold) })}
				</div>
				<div class="alert {schedule.connected_required ? 'warn' : ''}">
					{schedule.connected_required ? t('tp.connected_required', { limit: fmt(schedule.connected_threshold) }) : t('tp.connected_not_required', { limit: fmt(schedule.connected_threshold) })}
				</div>
				{#if schedule.related_total_market}<p class="small">{t('ctx.tp_market_total', { amount: money(schedule.related_total_market) })}</p>{/if}
				{#if Number(schedule.upward ?? 0) || Number(schedule.downward ?? 0) || Number(schedule.downward_pending ?? 0)}
					<p class="small">{t('ctx.tp_adjustments', { up: money(schedule.upward ?? '0'), down: money(schedule.downward ?? '0'), pending: money(schedule.downward_pending ?? '0') })}</p>
				{/if}
				{#if Number(schedule.applied?.upward ?? 0) || Number(schedule.applied?.downward ?? 0)}
					<p class="small">{t('ctx.tp_applied', { up: money(schedule.applied!.upward), down: money(schedule.applied!.downward) })}</p>
				{/if}
				<div class="alert {documentation ? 'warn' : ''} stack tight">
					<span>{documentation ? tc('ctx.tp_doc', documentation) : t('ctx.tp_doc_none')}</span>
					<span class="row">
						{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
							<button class="btn sm ghost" onclick={() => exportAs(f, 'local-file')}><Icon name="download" size={16} />{t('ctx.tp_local_file')} {f.toUpperCase()}</button>
						{/each}
					</span>
				</div>

				{#if schedule.rows.length || schedule.connected.length}
					<div class="table-wrap">
						<table class="table sched">
							<thead>
								<tr>
									<th>{t('tp.party')}</th>
									<th>{t('tp.type')}</th>
									<th class="num">{t('tp.income')}</th>
									<th class="num">{t('tp.expenditure')}</th>
									<th>{t('tp.disclose')}</th>
									<th>{t('ctx.tp_value')}</th>
								</tr>
							</thead>
							<tbody>
								{#each schedule.rows as r, i (i)}
									{@const key = `${r.party}:${r.type}`}
									<tr>
										<td>{scheduleName(r.party)}</td>
										<td>{tc('tp.type', r.type)}</td>
										<td class="num">{money(r.income)}</td>
										<td class="num">{money(r.expenditure)}</td>
										<td>{#if r.disclose}<span class="badge warn">{t('common.yes')}</span>{:else}<span class="muted">{t('common.no')}</span>{/if}</td>
										<td>
											{#if r.type !== 'dividends'}
												{#if recorded(key)?.method}<span class="small">{tc('ctx.method', recorded(key)!.method!)}</span>{/if}
												{#if Number(r.upward ?? 0)}<span class="small block over">{t('ctx.tp_up', { amount: money(r.upward!) })}</span>{/if}
												{#if Number(r.downward ?? 0)}<span class="small block">{t(r.recorded?.downward_approved ? 'ctx.tp_down_ok' : 'ctx.tp_down', { amount: money(r.downward!) })}</span>{/if}
												{#if Number(r.unconfirmed ?? 0)}<span class="small block over">{t('ctx.tp_unconfirmed', { amount: money(r.unconfirmed!) })}</span>{/if}
												{#if editable}<button class="linkish small" onclick={() => openValue(key, Number(r.income) !== 0, Number(r.expenditure) !== 0, (r.type === 'assets' && Number(r.expenditure) !== 0) || !!Number(r.unconfirmed ?? 0))}>{recorded(key) ? t('common.edit') : t('ctx.tp_record')}</button>{/if}
											{/if}
										</td>
									</tr>
								{/each}
								{#if schedule.connected.length}
									<tr class="group"><th colspan="6">{t('tp.connected_title')}</th></tr>
									{#each schedule.connected as c (`${c.party}:${c.type ?? ''}`)}
										{@const key = c.type ? `${c.party}:${c.type}:connected` : `${c.party}:connected`}
										<tr>
											<td>{scheduleName(c.party)}{#if Number(c.related ?? 0)}<span class="small muted block">{t('ctx.tp_with_related', { amount: money(c.related!) })}</span>{/if}</td>
											<td>{c.type ? tc('tp.type', c.type) : t('tp.value')}</td>
											<td class="num"></td>
											<td class="num">{money(c.own_payment ?? c.value)}</td>
											<td>{#if c.disclose}<span class="badge warn">{t('common.yes')}</span>{:else}<span class="muted">{t('common.no')}</span>{/if}</td>
											<td>
												{#if Number(c.upward ?? 0)}<span class="small block over">{t('ctx.tp_up', { amount: money(c.upward!) })}</span>{/if}
												{#if editable}<button class="linkish small" onclick={() => openValue(key, false, true)}>{recorded(key) ? t('common.edit') : t('ctx.tp_record_market')}</button>{/if}
											</td>
										</tr>
									{/each}
								{/if}
							</tbody>
						</table>
					</div>
				{:else}
					<p class="muted">{t('tp.rows_none')}</p>
				{/if}
				<p class="small muted">{t('tp.adviser')}</p>

				<h3>{t('tp.documents')}</h3>
				<p class="small muted">{t('tp.documents_hint')}</p>
				{#if !editable}<p class="small muted">{t('tp.locked')}</p>{/if}
				{#if docs.related.some((x) => x.source !== 'manual')}
					<div class="table-wrap">
						<table class="table docs">
							<thead>
								<tr>
									<th>{t('tp.documents')}</th>
									<th>{t('tp.party')}</th>
									<th class="num">{t('tp.amount')}</th>
									<th>{t('tp.type')}</th>
								</tr>
							</thead>
							<tbody>
								{#each docs.related.filter((x) => x.source !== 'manual') as x, i (i)}
									<tr>
										<td>
											<span class="strong">{tc('tp.source', x.source)} {x.reference}</span>
											{#if x.date}<span class="small muted block">{date(x.date)}</span>{/if}
										</td>
										<td>{partyName(x.party)}</td>
										<td class="num">{x.income ? '' : '−'}{money(x.amount)}</td>
										<td>
											{#if editable && x.id}
												<select aria-label={t('tp.type')} value={x.type} disabled={busy} onchange={(e) => classify({ tp: { [x.id!]: e.currentTarget.value } })}>
													{#each typeOptions as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
												</select>
											{:else}
												{tc('tp.type', x.type)}
											{/if}
											<span class="small muted block">{tc('tp.by', x.by)}{#if editable && x.by === 'document'}{' · '}<button class="linkish" onclick={() => classify({ tp: { [x.id!]: null } })}>{t('tp.reset')}</button>{/if}</span>
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{/if}

				<h3>{t('tp.manual')}</h3>
				<p class="small muted">{t('tp.manual_hint')}</p>
				{#if docs.tp_manual.length}
					<ul class="list">
						{#each docs.tp_manual as m, i (i)}
							<li class="row between party">
								<span class="grow">{partyName(m.party)} · {tc('tp.type', m.type)} · {m.income ? t('tp.direction.income') : t('tp.direction.expenditure')}{#if m.description}{' · '}{m.description}{/if}</span>
								<span class="num strong">{money(m.amount)}</span>
								{#if editable}
									<button class="btn ghost icon" aria-label={t('common.delete')} disabled={busy} onclick={() => classify({ tp_manual: docs!.tp_manual.filter((_, j) => j !== i) })}><Icon name="trash" size={18} /></button>
								{/if}
							</li>
						{/each}
					</ul>
				{/if}
				{#if editable && parties?.length}
					<form class="grid add" onsubmit={addManual} novalidate>
						<Field id="tpm-party" label={t('tp.party')} bind:value={manual.party} options={[{ value: '', label: '—' }, ...parties.map((p) => ({ value: p.id!, label: p.name }))]} />
						<Field id="tpm-type" label={t('tp.type')} bind:value={manual.type} options={typeOptions} />
						<Field id="tpm-dir" label={t('tp.direction')} bind:value={direction} options={['income', 'expenditure'].map((d) => ({ value: d, label: tc('tp.direction', d) }))} />
						<Field id="tpm-amount" label={t('tp.amount')} bind:value={manual.amount} inputmode="decimal" dir="ltr" error={manualErr} />
						<Field id="tpm-desc" label={t('tp.description')} bind:value={manual.description} maxlength={200} optional />
						<button class="btn" type="submit" disabled={busy || !manual.party}><Icon name="plus" size={18} />{t('tp.add_manual')}</button>
					</form>
				{/if}
			{/if}
		{/if}
	</section>
</div>

<Modal open={editing !== null} onclose={() => (editing = null)} title={editing === -1 ? t('rp.add') : t('rp.edit')}>
	<form class="stack" onsubmit={submit} novalidate>
		<Field
			id="rp-customer"
			label={t('rp.customer')}
			bind:value={customerPick}
			options={[{ value: '', label: t('rp.customer_none') }, ...customers.map((c) => ({ value: c.id, label: c.name }))]}
			oninput={pickCustomer}
			error={errs.customer_id}
		/>
		<Field id="rp-name" label={t('rp.name')} hint={t('rp.name_hint')} bind:value={draft.name} error={errs.name} maxlength={200} />
		<div class="grid c2">
			<Field id="rp-trn" label={t('rp.trn')} bind:value={draft.trn} dir="ltr" inputmode="numeric" error={errs.trn} optional />
			<Field id="rp-tin" label={t('rp.tin')} bind:value={draft.tin} dir="ltr" error={errs.tin} optional />
		</div>
		<CountrySelect id="rp-country" label={t('rp.country')} bind:value={draft.country} error={errs.country} />
		<div class="stack tight">
			<label class="check"><input type="checkbox" bind:checked={draft.related_party} /><span>{t('rp.related_party')}</span></label>
			<label class="check"><input type="checkbox" bind:checked={draft.connected_person} /><span>{t('rp.connected_person')}</span></label>
			{#if draft.connected_person}<p class="small muted">{t('ctx.officer_hint')}</p>{/if}
			{#if errs.related_party}<span class="err" role="alert">{tc('v', errs.related_party)}</span>{/if}
		</div>
		<Field id="rp-basis" label={t('rp.basis')} bind:value={draft.basis} options={TP_BASES.map((b) => ({ value: b, label: tc('rp.basis', b) }))} error={errs.basis} />
		{#if draft.connected_person && linkable.length}
			<fieldset class="stack tight">
				<legend class="strong small">{t('ctx.rp_links')}</legend>
				<p class="small muted">{t('ctx.rp_links_hint')}</p>
				{#each linkable as o (o.id)}
					<label class="check"><input type="checkbox" checked={draft.related_parties?.includes(o.id!)} onchange={(e) => link(o.id!, e.currentTarget.checked)} /><span>{o.name}</span></label>
				{/each}
				{#if errs.related_parties}<span class="err" role="alert">{tc('v', errs.related_parties)}</span>{/if}
			</fieldset>
		{/if}
		<fieldset class="stack tight">
			<legend class="strong small">{t('ctx.rp_local')}</legend>
			<label class="check"><input type="checkbox" bind:checked={draft.exempt} /><span>{t('ctx.rp_exempt')}</span></label>
			<label class="check"><input type="checkbox" bind:checked={draft.sbr} /><span>{t('ctx.rp_sbr')}</span></label>
			<label class="check"><input type="checkbox" bind:checked={draft.other_rate} /><span>{t('ctx.rp_other_rate')}</span></label>
			{#if draft.country !== 'AE' || draft.same_rate_uae_pe}
				<label class="check"><input type="checkbox" bind:checked={draft.same_rate_uae_pe} /><span>{t('ctx.rp_uae_pe')}</span></label>
			{/if}
			<label class="check"><input type="checkbox" bind:checked={draft.independent} /><span>{t('ctx.rp_independent')}</span></label>
		</fieldset>
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (editing = null)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<Modal open={valueKey !== null} onclose={() => (valueKey = null)} title={t('ctx.tp_value_title')}>
	<form class="stack" onsubmit={saveValue} novalidate>
		<p class="small muted">{t('ctx.tp_value_hint')}</p>
		{#if !valueKey?.endsWith(':connected')}
			<Field id="tpv-method" label={t('ctx.tp_method')} bind:value={value.method as string} options={[{ value: '', label: '—' }, ...TP_METHODS.map((m) => ({ value: m, label: tc('ctx.method', m) }))]} />
			{#if value.method === 'other'}<Field id="tpv-other" label={t('ctx.tp_method_other')} bind:value={value.method_other as string} maxlength={200} />{/if}
		{/if}
		<div class={valueRow.income && valueRow.expenditure ? 'grid c2' : 'stack'}>
			{#if valueRow.income}<Field id="tpv-mi" label={t('ctx.tp_market_income')} bind:value={value.market_income as string} optional inputmode="decimal" dir="ltr" />{/if}
			{#if valueRow.expenditure}<Field id="tpv-me" label={valueKey?.endsWith(':connected') ? t('ctx.tp_market_value') : t('ctx.tp_market_expenditure')} bind:value={value.market_expenditure as string} optional inputmode="decimal" dir="ltr" />{/if}
		</div>
		<Field id="tpv-ev" label={t('ctx.tp_evidence')} bind:value={value.evidence as string} optional maxlength={300} />
		{#if !valueKey?.endsWith(':connected')}
			<label class="check"><input type="checkbox" bind:checked={value.downward_approved} /><span>{t('ctx.tp_down_approved')}</span></label>
			{#if valueRow.asset}<label class="check"><input type="checkbox" bind:checked={value.seller_taxed} /><span>{t('ctx.tp_seller_taxed')}</span></label>{/if}
		{/if}
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (valueKey = null)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<style>
	.over {
		color: var(--warn);
	}
	.party {
		gap: var(--s1);
		padding-block: 10px;
	}
	.tags {
		gap: 6px;
		flex-wrap: wrap;
	}
	.nowrap {
		flex-wrap: nowrap;
	}
	/* The export buttons go under a long title on a phone. */
	.card-title {
		flex-wrap: wrap;
	}
	.period {
		max-width: 320px;
	}
	.sched,
	.docs {
		min-width: 640px;
	}
	.sched .group th {
		background: var(--surface-2);
		text-transform: none;
		letter-spacing: 0;
	}
	.docs select {
		min-height: 36px;
	}
	.block {
		display: block;
	}
	.add {
		grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
		align-items: end;
	}
	.linkish {
		background: none;
		border: 0;
		padding: 0;
		color: var(--accent);
		cursor: pointer;
		font: inherit;
	}
	.err {
		color: var(--danger);
		font-size: 0.86rem;
	}
	h3 {
		margin-block-start: var(--s1);
	}
</style>
