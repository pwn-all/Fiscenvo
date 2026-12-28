<script lang="ts">
	// Import one marketplace settlement report: the report, its columns, its row types, then what will be
	// booked (from the server) and the booking. The file never leaves the device: only the mapped rows do.
	import { post } from '#lib/api.ts';
	import { sumAmounts } from '#lib/calc.ts';
	import { errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date as day, money, today } from '#lib/format.ts';
	import { columnCells, dateOrder, mapSettlement, normDecimal, parseCsv, presetKind, readText, readXlsx, ROW_KINDS, SETTLEMENT_KINDS, settlementMapping, type Csv, type Marketplace, type SettlementMapping, type SettlementPayout } from '#lib/importers.ts';
	import { MARKETPLACES, settlementForm, presetsFor, restoreMapping, saveMapping, soldBefore, type ImportBody, type RefundedOrder, type Overview, type Settlement, type SettlementPlan } from '#lib/marketplaces.ts';
	import { lacking } from '#lib/validators.ts';
	import DateOrder from './DateOrder.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';
	import Picker from './Picker.svelte';
	import Stepper from './Stepper.svelte';

	let { cid, open = $bindable(false), overview, onbooked }: { cid: string; open: boolean; overview: Overview; onbooked: (s: Settlement) => void } = $props();

	const base = $derived(`/api/companies/${cid}/marketplaces`);
	const STEPS = ['mkt.step.report', 'mkt.step.columns', 'mkt.step.types', 'mkt.step.check'] as const;
	let step = $state(1);
	let marketplace = $state<Marketplace>('noon');
	let preset = $state('noon_statement');
	let file = $state.raw<(Csv & { name: string }) | null>(null);
	let fileError = $state('');
	let remembered = $state(false);
	let mapping = $state<SettlementMapping>(settlementMapping([], ''));
	// Check step
	let supplierName = $state('');
	let supplierTrn = $state('');
	let form = $state(settlementForm());
	let ordersInvoiced = $state(false);
	let payouts = $state<SettlementPayout[]>([]);
	let payoutErrs = $state<Record<string, string>>({});
	let plan = $state<SettlementPlan | null>(null);
	let planError = $state('');
	// Refunds the last check asked about: were they sold before the VAT registration?
	let asked = $state<RefundedOrder[]>([]);
	let busy = $state(false);

	const profile = $derived(overview.profiles[marketplace]);
	const plugin = $derived(marketplace === 'amazon' && overview.amazon_plugin);
	const order = $derived(dateOrder(file ? columnCells(file.rows, [...mapping.date, mapping.payout_date]) : []));
	const read = $derived({ ...mapping, date_format: order.proven ?? mapping.date_format });
	const mapped = $derived(file ? mapSettlement(file, read, preset) : null);
	const feeCredit = $derived(Number(sumAmounts((mapped?.rows ?? []).filter((r) => r.kind === 'fee_vat').map((r) => r.amount))) > 0);
	const feeOptions = $derived(overview.settlements.filter((s) => s.status === 'booked' && s.marketplace === marketplace)
		.flatMap((s) => s.documents.filter((d) => d.kind === 'expense' && !!d.id && Number(d.vat) > 0)
			.map((d) => ({ value: d.id!, label: [day(d.date), s.supplier_name, s.fee_invoice, s.reference, money(d.total)].filter(Boolean).join(' · ') })))
		// One fee invoice can be paid by several settlements.
		.filter((o, i, all) => all.findIndex((x) => x.value === o.value) === i));
	const net = $derived(mapped ? sumAmounts(mapped.rows.map((r) => r.amount)) : '0.00');

	function reset() {
		step = 1;
		file = null;
		fileError = '';
		plan = null;
		planError = '';
		asked = [];
		form = settlementForm();
	}
	$effect(() => {
		if (!open) reset();
	});

	function pickMarketplace(m: string) {
		form = settlementForm();
		marketplace = m as Marketplace;
		preset = presetsFor(marketplace)[0]!;
		if (file) applyMapping();
	}

	/** The mapping of the last report of this marketplace when the file has its columns, else the format's. */
	function applyMapping() {
		if (!file) return;
		const saved = profile?.mapping;
		const restored = saved && saved.preset === preset ? restoreMapping(saved, file.headers) : null;
		remembered = !!restored;
		mapping = restored ?? { ...settlementMapping(file.headers, preset), date_format: '' }; // the file or the person says it
	}

	async function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const picked = input.files?.[0];
		input.value = '';
		if (!picked) return;
		form = settlementForm();
		const selection = form;
		file = null;
		fileError = '';
		remembered = false;
		changed();
		try {
			const parsed = /\.xlsx$/i.test(picked.name) ? await readXlsx(await picked.arrayBuffer()) : parseCsv(await readText(picked));
			if (selection !== form) return;
			if (!parsed.headers.length || !parsed.rows.length) throw new Error('empty');
			file = { ...parsed, name: picked.name };
			applyMapping();
		} catch (err) {
			if (selection !== form) return;
			file = null;
			fileError = err instanceof Error && err.message === 'empty' ? t('mkt.empty_file') : t('mkt.bad_file');
		}
	}

	// --- Columns -------------------------------------------------------------------------------------
	const columnOpts = $derived([{ value: -1, label: '—' }, ...(file?.headers ?? []).map((h, i) => ({ value: i, label: h || `#${i + 1}` }))]);
	const amountKinds = $derived([...SETTLEMENT_KINDS, 'type' as const].map((k) => ({ value: k, label: tc('mkt.kind', k) })));
	const rowKinds = $derived(ROW_KINDS.map((k) => ({ value: k, label: tc('mkt.kind', k) })));
	// Two date columns and up to three type columns, edited as fixed slots.
	const slot = (list: number[], i: number) => list[i] ?? -1;
	const setSlot = (list: number[], i: number, v: number) => {
		const next = [...list];
		next[i] = Number(v);
		return next.filter((x, n) => x >= 0 || n < i).filter((x) => x >= 0);
	};
	function changed() {
		plan = null;
		planError = '';
		payoutErrs = {};
	}

	// --- Check ---------------------------------------------------------------------------------------
	function enterCheck() {
		supplierName = profile?.supplier_name ?? '';
		supplierTrn = profile?.supplier_trn ?? '';
		ordersInvoiced = plugin || !!profile?.orders_invoiced;
		const found = mapped?.payouts ?? [];
		const lastDay = mapped?.rows.reduce((d, r) => (r.date > d ? r.date : d), '') || today();
		// No payout in the report: the net it pays, on its last day, to start from.
		payouts = found.length ? found.map((p) => ({ ...p })) : Number(net) > 0 ? [{ date: lastDay, amount: net }] : [];
		step = 4;
		check();
	}

	function body(): ImportBody {
		return {
			marketplace,
			reference: mapped?.reference,
			rows: mapped?.rows ?? [],
			payouts: payouts.map((p) => ({ ...p, amount: normDecimal(p.amount) ?? p.amount })),
			fee_invoice: form.feeInvoice.trim() || undefined,
			fee_expense_id: feeCredit && form.feeExpense ? form.feeExpense : undefined,
			supplier_name: supplierName.trim() || undefined,
			supplier_trn: supplierTrn.replace(/\s/g, '') || undefined,
			orders_invoiced: ordersInvoiced,
			overlap_ok: form.overlapOk,
			allow_duplicate: form.otherDocument,
			before_registration: soldBefore(asked, form.sold),
			mapping: file ? saveMapping(read, file.headers, preset) : undefined
		};
	}

	function explain(e: unknown): string {
		const fields = Object.entries(fieldErrors(e));
		if (fields.some(([f]) => /^rows\.\d+\.emirate$/.test(f))) return t('mkt.destination_required');
		return fields.length
			? fields.map(([f, code]) => f === 'rows' ? tc('v', code) : `${f === 'fee_expense_id' ? t('mkt.fee_expense') : f}: ${tc('v', code)}`).join(' · ')
			: errorText(e);
	}

	/** The payouts to send: a row without an amount or a reference goes, any other needs its date and amount. */
	function payoutsComplete() {
		payouts = payouts.filter((p) => (p.amount.trim() ? Number(normDecimal(p.amount) ?? p.amount) !== 0 : !!p.reference?.trim()));
		payoutErrs = lacking('payouts', payouts, 'date', 'amount');
		if (!Object.keys(payoutErrs).length) return true;
		plan = null;
		planError = t('common.fix_errors');
		return false;
	}

	async function check() {
		if (!payoutsComplete()) return;
		const checking = form;
		const request = body();
		const current = () => checking === form && JSON.stringify(request) === JSON.stringify(body());
		busy = true;
		planError = '';
		try {
			const result = await post<SettlementPlan>(`${base}/preview`, request);
			if (current()) {
				plan = result;
				asked = result.refunds_to_date;
			}
		} catch (e) {
			if (!current()) return;
			plan = null;
			planError = explain(e);
		} finally {
			busy = false;
		}
	}

	async function book() {
		busy = true;
		try {
			const res = await post<{ duplicate: boolean; settlement: Settlement }>(`${base}/import`, body());
			toast(t(res.duplicate ? 'mkt.already' : 'mkt.booked'));
			open = false;
			onbooked(res.settlement);
		} catch (e) {
			planError = explain(e);
			await check();
			planError ||= explain(e);
		} finally {
			busy = false;
		}
	}

	const locked = $derived((plan?.warnings ?? []).filter((w) => w.startsWith('period_locked:')));
	const bookedAlready = $derived(plan?.duplicate?.status === 'booked');
	const answered = $derived(!asked.length || !!plan?.duplicate || !!soldBefore(asked, form.sold));
	const ready = $derived(!!plan && answered && !locked.length && !bookedAlready && (!plan.overlaps.length || form.overlapOk || !!plan.duplicate) && (!plan.fee_document || plan.fee_document.pays));
	const warning = (w: string) => (w.startsWith('period_locked:') ? t('mkt.w.period_locked', { date: day(w.slice(14)) }) : tc('mkt.w', w));
	const canNext = $derived(step === 1 ? !!file : step === 2 ? mapping.date.length > 0 && mapping.amounts.length > 0 && !!mapped?.rows.length && (!order.sample || !!read.date_format) : true);
	function jump(n: number) {
		if (n === 4) return enterCheck();
		if (n <= step || canNext) step = n;
	}
</script>

<Modal bind:open title={t('mkt.import')} wide>
	<div class="stack">
		<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step, disabled: i + 1 > step && !(i === step && canNext) }))} current={step} onpick={jump} />

		{#if step === 1}
			<div class="grid c2">
				<Picker
					id="mkt-marketplace"
					label={t('mkt.marketplace')}
					value={marketplace}
					options={MARKETPLACES.map((m) => ({ value: m, label: t(`mkt.m.${m}`), hint: t(`mkt.m.${m}_hint`) }))}
					onchange={pickMarketplace}
				/>
				<Field
					id="mkt-preset"
					label={t('mkt.format')}
					bind:value={preset}
					options={presetsFor(marketplace).map((p) => ({ value: p, label: tc('mkt.preset', p || 'custom') }))}
					oninput={() => applyMapping()}
				/>
			</div>
			<p class="small muted">{t(`mkt.where.${marketplace}`)}</p>
			{#if marketplace === 'noon'}<div class="alert warn small">{t('mkt.unverified')}</div>{/if}
			<div class="row">
				<label class="btn">
					<Icon name="upload" size={18} />{t('mkt.pick')}
					<input class="sr-only" type="file" accept=".csv,.txt,.tsv,.xlsx,text/csv,text/plain,text/tab-separated-values,application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" onchange={pick} />
				</label>
				{#if file}<span class="small">{t('mkt.rows', { name: file.name, n: file.rows.length })}</span>{:else}<span class="small muted">{t('mkt.formats')}</span>{/if}
			</div>
			{#if fileError}<p class="err" role="alert">{fileError}</p>{/if}
			{#if remembered}<p class="small muted">{t('mkt.remembered', { name: t(`mkt.m.${marketplace}`) })}</p>{/if}
		{:else if step === 2 && file}
			<div class="grid c3">
				<Field id="mkt-date" label={t('mkt.col.date')} bind:value={() => slot(mapping.date, 0), (v) => ((mapping.date = setSlot(mapping.date, 0, v)), changed())} options={columnOpts} />
				<Field id="mkt-date2" label={t('mkt.col.date2')} bind:value={() => slot(mapping.date, 1), (v) => ((mapping.date = setSlot(mapping.date, 1, v)), changed())} options={columnOpts} />
				<DateOrder id="mkt-date-fmt" label={t('mkt.date_format')} {order} bind:value={mapping.date_format} oninput={changed} />
				<Field id="mkt-order" label={t('mkt.col.order')} bind:value={mapping.order} options={columnOpts} oninput={changed} />
				<Field id="mkt-emirate" label={t('mkt.col.emirate')} bind:value={mapping.emirate} options={columnOpts} oninput={changed} />
				<Field id="mkt-reference" label={t('mkt.col.reference')} bind:value={mapping.reference} options={columnOpts} oninput={changed} />
				<Field id="mkt-currency" label={t('mkt.col.currency')} bind:value={mapping.currency} options={columnOpts} oninput={changed} />
				<Field id="mkt-payout" label={t('mkt.col.payout')} bind:value={mapping.payout} options={columnOpts} oninput={changed} />
				<Field id="mkt-payout-date" label={t('mkt.col.payout_date')} bind:value={mapping.payout_date} options={columnOpts} oninput={changed} />
				{#each [0, 1, 2] as i (i)}
					<Field
						id="mkt-type-{i}"
						label={t(i ? 'mkt.col.type_more' : 'mkt.col.type')}
						bind:value={() => slot(mapping.type, i), (v) => ((mapping.type = setSlot(mapping.type, i, v)), changed())}
						options={columnOpts}
					/>
				{/each}
			</div>
			<h3 class="section-title">{t('mkt.amounts')}</h3>
			<p class="small muted">{t('mkt.amounts_hint')}</p>
			<ul class="stack tight plain">
				{#each mapping.amounts as a, i (i)}
					<li class="row amount">
						<div class="grow"><Field id="mkt-amount-{i}" label={t('mkt.column')} bind:value={a.col} options={columnOpts} oninput={changed} /></div>
						<div class="grow"><Field id="mkt-amount-kind-{i}" label={t('mkt.what')} bind:value={a.kind} options={amountKinds} oninput={changed} /></div>
						<button type="button" class="btn ghost icon" aria-label={t('mkt.remove')} onclick={() => ((mapping.amounts = mapping.amounts.filter((_, n) => n !== i)), changed())}><Icon name="trash" size={18} /></button>
					</li>
				{/each}
			</ul>
			<div class="row">
				<button type="button" class="btn sm" onclick={() => ((mapping.amounts = [...mapping.amounts, { col: -1, kind: 'sale' }]), changed())}><Icon name="plus" size={16} />{t('mkt.add_amount')}</button>
			</div>
			<label class="check"><input type="checkbox" bind:checked={mapping.fees_positive} onchange={changed} /><span>{t('mkt.fees_positive')}</span></label>
			{@render problems()}
		{:else if step === 3 && mapped}
			{#if !mapping.type.length}
				<p class="muted">{t('mkt.no_types')}</p>
			{:else}
				<p class="small muted">{t('mkt.types_intro')}</p>
				<div class="table-wrap">
					<table class="table">
						<thead><tr><th>{t('mkt.type')}</th><th class="num">{t('mkt.count')}</th><th class="num">{t('mkt.total')}</th><th>{t('mkt.kind.type')}</th></tr></thead>
						<tbody>
							{#each mapped.types as ty (ty.key)}
								<tr>
									<td dir="auto">{ty.key || t('mkt.no_type')}</td>
									<td class="num">{ty.count}</td>
									<td class="num">{money(ty.total)}</td>
									<td>
										<select
											aria-label={ty.key || t('mkt.no_type')}
											value={mapping.kinds[ty.key] ?? presetKind(ty.key, preset)}
											onchange={(e) => ((mapping.kinds = { ...mapping.kinds, [ty.key]: e.currentTarget.value as never }), changed())}
										>
											{#each rowKinds as k (k.value)}<option value={k.value}>{k.label}</option>{/each}
										</select>
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
			{@render problems()}
		{:else if step === 4}
			<div class="grid c3">
				<Field id="mkt-supplier" label={t('mkt.supplier')} bind:value={supplierName} hint={t('mkt.supplier_hint')} maxlength={200} oninput={changed} />
				<Field id="mkt-trn" label={t('mkt.supplier_trn')} bind:value={supplierTrn} inputmode="numeric" maxlength={20} optional oninput={changed} />
				<Field id="mkt-fee-invoice" label={t('mkt.fee_invoice')} bind:value={form.feeInvoice} maxlength={100} optional oninput={() => ((form.otherDocument = false), changed())} />
			</div>
			{#if feeCredit}
				<Picker id="mkt-fee-expense" label={t('mkt.fee_expense')} bind:value={form.feeExpense} options={feeOptions} onchange={changed} />
				<p class="small muted" dir="auto">{t('mkt.fee_expense_hint')}</p>
			{:else}
				<p class="small muted">{t('mkt.fee_invoice_hint')}</p>
			{/if}
			<label class="check">
				<input type="checkbox" bind:checked={ordersInvoiced} disabled={plugin} onchange={changed} />
				<span class="stack tight"><span>{t('mkt.orders_invoiced')}</span><span class="small muted">{plugin ? t('mkt.plugin_on') : t('mkt.orders_invoiced_hint')}</span></span>
			</label>

			<h3 class="section-title">{t('mkt.payouts')}</h3>
			<p class="small muted">{t('mkt.payouts_hint')}</p>
			<ul class="stack tight plain">
				{#each payouts as p, i (i)}
					<li class="row amount">
						<div class="grow"><Field id="mkt-pay-date-{i}" label={t('mkt.payout_date')} type="date" bind:value={p.date} oninput={changed} error={payoutErrs[`payouts.${i}.date`]} /></div>
						<div class="grow"><Field id="mkt-pay-amount-{i}" label={t('mkt.payout_amount')} inputmode="decimal" bind:value={p.amount} oninput={changed} error={payoutErrs[`payouts.${i}.amount`]} /></div>
						<div class="grow"><Field id="mkt-pay-ref-{i}" label={t('mkt.payout_ref')} bind:value={p.reference} optional maxlength={100} oninput={changed} /></div>
						<button type="button" class="btn ghost icon" aria-label={t('mkt.remove')} onclick={() => ((payouts = payouts.filter((_, n) => n !== i)), changed())}><Icon name="trash" size={18} /></button>
					</li>
				{/each}
			</ul>
			<div class="row">
				<button type="button" class="btn sm" onclick={() => ((payouts = [...payouts, { date: today(), amount: '' }]), changed())}><Icon name="plus" size={16} />{t('mkt.add_payout')}</button>
			</div>

			{#if planError}<div class="alert danger" role="alert" dir="auto">{planError}</div>{/if}
			{#if plan}
				<section class="card plan stack" aria-live="polite">
					<div class="row between">
						<h3 class="card-title">{t('mkt.will_book')}</h3>
						<span class="small muted">{day(plan.start)} – {day(plan.end)} · {t('mkt.lines_n', { n: plan.rows, orders: plan.orders })}</span>
					</div>
					{#if plan.duplicate}
						<div class="alert {bookedAlready ? 'ok' : 'warn'}">{t(bookedAlready ? 'mkt.duplicate' : 'mkt.duplicate_open')}</div>
					{:else if plan.overlaps.length}
						<div class="alert warn stack tight">
							<span>{t('mkt.overlap', { periods: plan.overlaps.map((o) => `${o.reference ?? ''} ${day(o.start)} – ${day(o.end)}`.trim()).join(', ') })}</span>
							<label class="check"><input type="checkbox" bind:checked={form.overlapOk} /><span>{t('mkt.overlap_ok')}</span></label>
						</div>
					{/if}
					{#if plan.fee_document?.pays}
						<div class="alert small">{t('mkt.fee_recorded_pays', { date: day(plan.fee_document.date) })}</div>
					{:else if plan.fee_document || form.otherDocument}
						<div class="alert warn stack tight">
							{#if plan.fee_document}<span>{t('mkt.fee_recorded', { date: day(plan.fee_document.date), open: money(plan.fee_document.open) })}</span>{/if}
							<label class="check"><input type="checkbox" bind:checked={form.otherDocument} disabled={busy} onchange={check} /><span>{t('mkt.fee_other_document')}</span></label>
						</div>
					{/if}
					{#if asked.length && !plan.duplicate}
						<div class="alert warn stack tight">
							<span id="mkt-sold">{t('mkt.sold_before')}</span>
							<ul class="stack tight plain">
								{#each asked as r (r.order)}
									{@const name = r.date ? `${t('mkt.sold_no_order')} · ${day(r.date)}` : r.order}
									<li class="row between">
										<span class="grow"><bdi>{name}</bdi> · {money(r.amount)}</span>
										<select class="sold" aria-describedby="mkt-sold" aria-label={name} disabled={busy} bind:value={() => form.sold[r.order] ?? '', (v) => (form.sold[r.order] = v)} onchange={() => soldBefore(asked, form.sold) && check()}>
											<option value="">{t('common.select')}</option>
											<option value="before">{t('mkt.sold.before')}</option>
											<option value="after">{t('mkt.sold.after')}</option>
										</select>
									</li>
								{/each}
							</ul>
							{#if !answered}<div><button type="button" class="btn sm" disabled={busy} onclick={() => { for (const r of asked) form.sold[r.order] ||= 'after'; check(); }}>{t('mkt.sold_rest_after')}</button></div>{/if}
						</div>
					{/if}
					{#each plan.warnings.filter((w) => w !== 'no_payout' || !payouts.length) as w (w)}
						<div class="alert {w.startsWith('period_locked') ? 'danger' : 'warn'} small">{warning(w)}</div>
					{/each}
					<ul class="list">
						{#each plan.documents as doc, i (i)}
							<li class="list-item">
								<Icon name={doc.kind.startsWith('expense') ? 'receipt' : 'file'} size={18} />
								<span class="grow stack tight">
									<span class="strong">{tc('mkt.doc', doc.kind)}</span>
									<span class="small muted">
										{day(doc.date)}{#if doc.emirate}{' · '}{tc('emirate', doc.emirate)}{/if}{#if doc.kind.startsWith('expense')}{' · '}{t('mkt.fee_vat')} {money(doc.vat)} · {plan.recoverable ? t('mkt.vat_recoverable') : t('mkt.vat_cost')}{/if}
									</span>
								</span>
								<span class="num strong">{money(doc.total)}</span>
							</li>
						{/each}
						{#if plan.payments.length}
							<li class="list-item"><Icon name="check" size={18} /><span class="grow">{t('mkt.payments_n', { n: plan.payments.length })}</span><span class="num strong">{money(sumAmounts(plan.payments.map((p) => p.amount)))}</span></li>
						{/if}
					</ul>
					<dl class="sums">
						<dt>{t('mkt.sales')}</dt><dd class="num">{money(plan.sales)}</dd>
						<dt>{t('mkt.refunds')}</dt><dd class="num">{money(plan.refunds)}</dd>
						<dt>{t('mkt.fees')}</dt><dd class="num">{money(plan.fees)}</dd>
						<dt>{t('mkt.fee_vat')}</dt><dd class="num">{money(plan.fee_vat)}</dd>
						{#if Number(plan.other)}<dt>{t('mkt.other')}</dt><dd class="num">{money(plan.other)}</dd>{/if}
						{#if Number(plan.unbooked)}<dt>{t('mkt.unbooked')}</dt><dd class="num">{money(plan.unbooked)}</dd>{/if}
						<dt>{t('mkt.payout_total')}</dt><dd class="num">{money(sumAmounts(plan.payouts.map((p) => p.amount)))}</dd>
						<dt class="strong">{t('mkt.left')}</dt><dd class="num strong">{money(plan.left)}</dd>
					</dl>
					{#if Number(plan.left)}<p class="small muted">{t('mkt.left_hint')}</p>{/if}
				</section>
			{/if}
		{/if}

		<div class="row between">
			{#if step > 1}<button type="button" class="btn ghost" onclick={() => (step -= 1)} disabled={busy}>{t('mkt.back')}</button>{:else}<span></span>{/if}
			{#if step < 3}
				<button type="button" class="btn primary" disabled={!canNext} onclick={() => (step += 1)}>{t('mkt.next')}</button>
			{:else if step === 3}
				<button type="button" class="btn primary" onclick={enterCheck}>{t('mkt.next')}</button>
			{:else if !plan}
				<button type="button" class="btn primary" disabled={busy} onclick={check}>{t('mkt.check')}</button>
			{:else}
				<button type="button" class="btn primary" disabled={busy || !ready} onclick={book}>{t(plan.duplicate ? 'mkt.finish' : 'mkt.book')}</button>
			{/if}
		</div>
	</div>
</Modal>

{#snippet problems()}
	{#if mapped?.problems.length}
		<details class="alert warn small">
			<summary>{t('mkt.problems', { n: mapped.problems.length })}</summary>
			<ul>
				{#each mapped.problems.slice(0, 20) as p}<li>{t('mkt.line', { n: p.line })}: {tc('mkt.problem', p.error)}</li>{/each}
			</ul>
		</details>
	{/if}
{/snippet}

<style>
	label.btn {
		cursor: pointer;
	}
	.plain {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.amount {
		align-items: flex-end;
	}
	.sums {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 4px 16px;
		margin: 0;
	}
	.sums dd {
		margin: 0;
	}
	select {
		width: 100%;
	}
	select.sold {
		width: auto;
	}
</style>
