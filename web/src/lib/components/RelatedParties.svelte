<script lang="ts">
	// Related parties and connected persons, and the transfer pricing disclosure of a CT period
	// (docs/CORPORATE-TAX.md). Tags live in the CT profile; document types and manual lines in the return.
	import { untrack } from 'svelte';
	import { downloadBlob, get, getBlob, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { TP_BASES, TP_TYPES, type Classification, type Party, type TpManual, type TpSchedule } from '#lib/ct.ts';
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
	let schedule = $state<TpSchedule | null>(null);
	let docs = $state<Classification | null>(null);
	let busy = $state(false);

	$effect(() => {
		const b = base;
		untrack(async () => {
			try {
				const [p, c] = await Promise.all([get<CtProfile>(`${b}/ct-profile`), get<Customer[]>(`${b}/customers`)]);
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
	async function loadPeriod(s: string) {
		if (!s) return;
		try {
			const [f, c] = await Promise.all([get<Filing>(`${base}/filings/ct/${s}`), get<Classification>(`${base}/filings/ct/${s}/classification`)]);
			if (s !== start) return;
			schedule = f.ct?.transfer_pricing ?? null;
			docs = c;
		} catch (e) {
			toastError(e);
		}
	}
	$effect(() => {
		const s = start;
		untrack(() => loadPeriod(s));
	});

	const partyName = (id: string) => parties?.find((p) => p.id === id)?.name ?? t('rp.unknown');
	const editable = $derived(canWrite() && !!docs && (docs.status === 'open' || docs.status === 'in_review'));

	// --- Tags ------------------------------------------------------------------------------------
	let editing = $state<number | null>(null);
	let draft = $state<Party>(blank());
	let errs = $state<Record<string, string>>({});
	function blank(): Party {
		return { name: '', customer_id: null, trn: '', tin: '', country: 'AE', related_party: true, connected_person: false, basis: 'ownership' };
	}
	let customerPick = $state('');
	function open(i: number | null) {
		draft = i === null ? blank() : { ...parties![i], trn: parties![i].trn ?? '', tin: parties![i].tin ?? '' };
		customerPick = draft.customer_id ?? '';
		errs = {};
		editing = i ?? -1;
	}
	/** Picking a customer fills the name and TRN the form needs, unless already typed. */
	function pickCustomer() {
		const c = customers.find((x) => x.id === customerPick);
		draft.customer_id = customerPick || null;
		if (c) {
			draft.name ||= c.legal_name || c.name;
			draft.trn ||= c.trn ?? '';
		}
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
		saveParties(parties!.filter((_, j) => j !== i), -1);
	}

	// --- Document types and manual lines ---------------------------------------------------------
	async function classify(body: Record<string, unknown>) {
		busy = true;
		try {
			docs = await put<Classification>(`${base}/filings/ct/${start}/classification`, body);
			schedule = (await get<Filing>(`${base}/filings/ct/${start}`)).ct?.transfer_pricing ?? null;
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}
	let manual = $state<TpManual>({ party: '', type: 'interest', income: false, amount: '', description: '' });
	let direction = $state<'income' | 'expenditure'>('expenditure');
	let manualErr = $state('');
	function addManual(e: SubmitEvent) {
		e.preventDefault();
		manualErr = isDecimal(manual.amount, 2, false) ? '' : 'invalid_decimal';
		if (manualErr || !manual.party || !docs) return;
		classify({ tp_manual: [...docs.tp_manual, { ...manual, income: direction === 'income' }] });
		manual = { ...manual, amount: '', description: '' };
	}

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		try {
			downloadBlob(await getBlob(`${base}/filings/ct/${start}/transfer-pricing?format=${format}`), `tp-disclosure-${start}.${format}`);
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
								<span class="small muted">{tc('rp.basis', p.basis)} · {p.country}{#if p.trn} · <bdi>{p.trn}</bdi>{/if}</span>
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
				<span class="row nowrap">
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
			{#if !schedule || !docs}
				<div class="skeleton" style="height: 160px"></div>
			{:else}
				<div class="alert {schedule.related_required ? 'warn' : ''}">
					<strong>{t('tp.related_total', { amount: money(schedule.related_total) })}</strong> ·
					{schedule.related_required
						? t('tp.related_required', { limit: fmt(schedule.total_threshold), per_type: fmt(schedule.type_threshold) })
						: t('tp.related_not_required', { limit: fmt(schedule.total_threshold) })}
				</div>
				<div class="alert {schedule.connected_required ? 'warn' : ''}">
					{schedule.connected_required ? t('tp.connected_required', { limit: fmt(schedule.connected_threshold) }) : t('tp.connected_not_required', { limit: fmt(schedule.connected_threshold) })}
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
								</tr>
							</thead>
							<tbody>
								{#each schedule.rows as r, i (i)}
									<tr>
										<td>{partyName(r.party)}</td>
										<td>{tc('tp.type', r.type)}</td>
										<td class="num">{money(r.income)}</td>
										<td class="num">{money(r.expenditure)}</td>
										<td>{#if r.disclose}<span class="badge warn">{t('common.yes')}</span>{:else}<span class="muted">{t('common.no')}</span>{/if}</td>
									</tr>
								{/each}
								{#if schedule.connected.length}
									<tr class="group"><th colspan="5">{t('tp.connected_title')}</th></tr>
									{#each schedule.connected as c (c.party)}
										<tr>
											<td>{partyName(c.party)}</td>
											<td>{t('tp.value')}</td>
											<td class="num"></td>
											<td class="num">{money(c.value)}</td>
											<td>{#if c.disclose}<span class="badge warn">{t('common.yes')}</span>{:else}<span class="muted">{t('common.no')}</span>{/if}</td>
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
											<span class="small muted block">{tc('tp.by', x.by)}{#if editable && x.by === 'document'} · <button class="linkish" onclick={() => classify({ tp: { [x.id!]: null } })}>{t('tp.reset')}</button>{/if}</span>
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
								<span class="grow">{partyName(m.party)} · {tc('tp.type', m.type)} · {m.income ? t('tp.direction.income') : t('tp.direction.expenditure')}{#if m.description} · {m.description}{/if}</span>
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
			{#if errs.related_party}<span class="err" role="alert">{tc('v', errs.related_party)}</span>{/if}
		</div>
		<Field id="rp-basis" label={t('rp.basis')} bind:value={draft.basis} options={TP_BASES.map((b) => ({ value: b, label: tc('rp.basis', b) }))} error={errs.basis} />
		<div class="row end">
			<button type="button" class="btn ghost" onclick={() => (editing = null)}>{t('common.cancel')}</button>
			<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
		</div>
	</form>
</Modal>

<style>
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
	.period {
		max-width: 320px;
	}
	.sched,
	.docs {
		min-width: 560px;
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
