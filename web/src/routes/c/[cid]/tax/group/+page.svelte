<script lang="ts">
	// Tax Group: a parent and its 95% subsidiaries file one Corporate Tax return (docs/CORPORATE-TAX.md).
	// Defined on one of the user's consolidation groups; needs the Owner role in every member.
	import { untrack } from 'svelte';
	import { ApiError, del, downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { uaeToday } from '#lib/dates.ts';
	import { decimalInput, sumAmounts } from '#lib/calc.ts';
	import Modal from '#lib/components/Modal.svelte';
	import type { Group } from '#lib/reporting.ts';
	import { memberRow, periodLoader, reliefCompanies, trueUpNotes, trueUpShare, type GroupDisclosureView, type PreGroupingHint, type TaxGroupDef, type TaxGroupReport } from '#lib/ct.ts';
	import { page } from '$app/state';
	import DisclosureAssessment from '#lib/components/DisclosureAssessment.svelte';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import CtEmaraTax from '#lib/components/CtEmaraTax.svelte';

	const cid = $derived(page.params.cid!);
	let groups = $state<Group[] | null>(null);
	let selected = $state('');
	let start = $state('');
	let periods = $state<TaxGroupReport['periods']>([]);
	let loaded = $state<TaxGroupReport | null>(null);
	const report = $derived(loaded?.group.id === selected && loaded.period.start === start ? loaded : null);
	let error = $state('');
	const loading = $derived(!report && !error);
	const group = $derived(groups?.find((g) => g.id === selected) ?? null);
	// Returns marked filed: the group's dates keep covering them, and it is not removed while there are any.
	const filed = $derived(group?.tax_group?.filed ?? []);
	const companyName = (id: string) => app.me?.companies.find((c) => c.id === id)?.name ?? id;
	// A member that has left the group since keeps its line in a filed return, without the group's name for it.
	const memberName = (m: { company: string; name: string | null }) => m.name ?? companyName(m.company);

	async function loadGroups() {
		error = '';
		try {
			groups = await get<Group[]>('/api/groups');
			if (!groups.some((g) => g.id === selected)) selected = (groups.find((g) => g.tax_group) ?? groups[0])?.id ?? '';
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		untrack(loadGroups);
	});

	const readReport = periodLoader<TaxGroupReport>(
		(r) => {
			loaded = r;
			if (r) {
				start = r.period.start;
				periods = r.periods;
			}
		},
		(e) => { error = errorText(e); }
	);
	function loadReport(s: string) {
		const id = group?.tax_group ? group.id : '';
		start = s;
		filing = null;
		vd = null;
		vdChecked = '';
		error = '';
		return readReport(id ? () => get<TaxGroupReport>(`/api/groups/${id}/corporate-tax${s ? `?start=${s}` : ''}`) : null);
	}
	// Another group, or a Tax Group set up or removed, starts from its latest period; a group reloaded after a change
	// (`changed`) keeps the period shown.
	const gid = $derived(group?.id ?? '');
	const hasTg = $derived(!!group?.tax_group);
	$effect(() => {
		void [gid, hasTg];
		periods = [];
		setup = false;
		untrack(() => loadReport(''));
	});
	/** After the group changed (a return marked filed or taken back, its dates): its definition and the period again. */
	async function changed(s = start) {
		await loadGroups();
		if (group?.tax_group) await loadReport(s);
	}
	/** Shows why `e` refused a change; a group changed meanwhile (`409 group_changed`) is shown as it is now. */
	function refused(e: unknown) {
		toastError(e);
		if (e instanceof ApiError && e.error === 'group_changed') changed();
	}

	// --- Setup ------------------------------------------------------------------------------------
	const steps = ['parent', 'ownership', 'period'] as const;
	let step = $state(0);
	let setup = $state(false);
	let election = $state({ option: '', from: '', accounts: '', approved_ref: '' });
	let draft = $state<TaxGroupDef & { joined_on: Record<string, string> }>({ joined_on: {}, parent: '', effective_from: '', effective_to: '', ownership: {}, pre_grouping_losses: {} });
	let errs = $state<Record<string, string>>({});
	function openSetup() {
		const g = group!;
		const tg = g.tax_group;
		const r = tg?.realisation;
		election = { option: r?.option ?? '', from: r?.from ?? '', accounts: r?.accounts.join(', ') ?? '', approved_ref: r?.approved_ref ?? '' };
		draft = {
			parent: tg?.parent ?? g.companies[0],
			effective_from: tg?.effective_from ?? '',
			effective_to: tg?.effective_to ?? '',
			joined_on: { ...tg?.joined_on },
			ownership: Object.fromEntries(g.companies.map((c) => [c, tg?.ownership[c] ?? ''])),
			pre_grouping_losses: Object.fromEntries(g.companies.map((c) => [c, tg?.pre_grouping_losses[c] ?? '']))
		};
		errs = {};
		pre = {};
		preInflight = {};
		preFailed = {};
		inflightPromises.clear();
		for (const k of Object.keys(asked)) asked[k] = (asked[k] ?? 0) + 1;
		for (const k of Object.keys(preFor)) delete preFor[k];
		for (const k of Object.keys(autoFilled)) delete autoFilled[k];
		step = 0;
		setup = true;
		for (const id of g.companies) void prefill(id, !tg);
	}
	const candidates = $derived(app.me?.companies.filter((c) => c.role === 'owner' && !group?.companies.includes(c.id)) ?? []);
	const added = $derived(Object.keys(draft.joined_on).filter((id) => !group?.companies.includes(id)).sort());
	const members = $derived([...(group?.companies ?? []), ...added]);
	const subsidiaries = $derived(members.filter((c) => c !== draft.parent));
	/** Of each member: whether it was in the group before, the app's latest figure of its unused losses on its joining
	 * or effective date, and any cessation pre-grouping warning. */
	let pre = $state<Record<string, PreGroupingHint>>({});
	/** Effective date each member's current `pre` hint was fetched for. */
	const preFor: Record<string, string> = {};
	/** The latest request of each company: an earlier answer arriving later is not the one for its date now. */
	const asked: Record<string, number> = {};
	/** Active pre-grouping hint requests by member id, used to disable Save until date refreshes settle. */
	let preInflight = $state<Record<string, number>>({});
	const inflightPromises = new Map<string, Promise<void>>();
	/** Members whose latest pre-grouping autofill refresh failed for the current effective date. */
	let preFailed = $state<Record<string, boolean>>({});
	let saving = $state(false);
	const preBusy = $derived(Object.keys(preInflight).length > 0);
	/** The last value `prefill` itself wrote into `draft.pre_grouping_losses[id]` with the date it was fetched for,
	 * so manually entered or saved amounts stay untouched while stale autofilled values clear on date changes. */
	const autoFilled: Record<string, { value: string; on: string }> = {};
	function prefill(id: string, fill = true): Promise<void> | undefined {
		const g = group;
		if (!g) return;
		const on = draft.joined_on[id] || draft.effective_from;
		if (preFor[id] !== undefined && preFor[id] !== on) {
			delete pre[id];
			delete preFor[id];
		}
		const prev = autoFilled[id];
		if (prev && prev.on !== on) {
			const typed = draft.pre_grouping_losses[id]?.trim() ?? '';
			if (typed === prev.value) draft.pre_grouping_losses[id] = '';
			delete autoFilled[id];
		}
		delete preFailed[id];
		if (on && !/^\d{4}-\d{2}-\d{2}$/.test(on)) {
			asked[id] = (asked[id] ?? 0) + 1;
			delete preInflight[id];
			inflightPromises.delete(id);
			return;
		}
		const n = (asked[id] = (asked[id] ?? 0) + 1);
		preInflight[id] = n;
		const p = (async () => {
			try {
				const r = await get<PreGroupingHint>(`/api/groups/${g.id}/tax-group/pre-grouping?company=${id}${on ? `&joined_on=${on}` : ''}`);
				if (asked[id] !== n || !setup || g !== group || !members.includes(id)) return;
				pre[id] = r;
				preFor[id] = on;
				delete preFailed[id];
				if (!fill) return;
				// The figure offered fills the field until the user types another; a day with none offered empties it again.
				const typed = draft.pre_grouping_losses[id]?.trim() ?? '';
				if (!typed || (id in autoFilled && typed === autoFilled[id].value)) {
					const next = r.amount ?? '';
					draft.pre_grouping_losses[id] = next;
					autoFilled[id] = { value: next, on };
				}
			} catch {
				if (asked[id] !== n || !setup || g !== group || !members.includes(id)) return;
				// A failed refresh clears any stale autofill above and asks confirmation before saving without a figure.
				if (fill) preFailed[id] = true;
			} finally {
				if (preInflight[id] === n) {
					delete preInflight[id];
					inflightPromises.delete(id);
				}
			}
		})();
		inflightPromises.set(id, p);
		return p;
	}
	function refreshFounding() {
		for (const id of members) {
			if (!draft.joined_on[id]) void prefill(id, !group?.tax_group);
		}
	}
	const foundingCeased = $derived(members.some((c) => !!pre[c]?.ceased_pre_grouping));
	/** A figure is declared for a company admitted again whose joining day is set or moved here (`put_tax_group`). */
	const needsFigure = (id: string) => !!pre[id]?.admitted_again && (added.includes(id) || draft.joined_on[id] !== group?.tax_group?.joined_on?.[id]);
	function preHint(id: string): string | undefined {
		const p = pre[id];
		if (!p) return undefined;
		const from = p.source && p.amount !== null
			? t(p.source === 'own_return' ? 'tg.pre_grouping_from_own' : 'tg.pre_grouping_from_group', { amount: money(p.amount), from: date(p.period_start!), to: date(p.period_end!) })
			: '';
		return [
			p.admitted_again ? t('tg.pre_grouping_again') : '',
			from,
			p.ceased_pre_grouping ? t('chk.ct_tax_group_ceased_pre_grouping') : ''
		].filter(Boolean).join(' ') || undefined;
	}
	function selectMember(id: string, selected: boolean) {
		if (selected) {
			draft.joined_on[id] = '';
			draft.ownership[id] = '';
			draft.pre_grouping_losses[id] = '';
			void prefill(id);
		} else {
			asked[id] = (asked[id] ?? 0) + 1;
			delete draft.joined_on[id];
			delete draft.ownership[id];
			delete draft.pre_grouping_losses[id];
			delete pre[id];
			delete preFor[id];
			delete preInflight[id];
			delete preFailed[id];
			inflightPromises.delete(id);
			delete autoFilled[id];
		}
	}
	const conditionErrors = $derived(
		Object.entries(errs)
			.filter(([k]) => k.startsWith('companies.'))
			.map(([k, v]) => `${companyName(members[Number(k.split('.')[1])] ?? '')}: ${tc('v', v)}`)
	);
	async function save() {
		if (!group || saving) return;
		saving = true;
		try {
			while (inflightPromises.size > 0) {
				await Promise.all([...inflightPromises.values()]);
			}
			if (!setup || !group) return;
			const unresolved = members.some((id) => preFailed[id] && !draft.pre_grouping_losses[id]?.trim());
			if (
				unresolved &&
				!(await ask({ title: t('tg.pre_grouping_failed_title'), body: t('tg.pre_grouping_failed_body'), confirm: t('tg.save') }))
			) {
				return;
			}
			if (!setup || !group) return;
			errs = {};
			const clean = (m: Record<string, string>) =>
				Object.fromEntries(
					Object.entries(m)
						.filter(([, v]) => v?.trim())
						.map(([id, v]) => [id, decimalInput(v).trim()])
				);
			const body = {
				parent: draft.parent,
				effective_from: draft.effective_from,
				effective_to: draft.effective_to || null,
				joined_on: Object.fromEntries(subsidiaries.filter((c) => added.includes(c) || draft.joined_on[c]).map((c) => [c, draft.joined_on[c]])),
				ownership: clean(draft.ownership),
				pre_grouping_losses: clean(draft.pre_grouping_losses),
				realisation: election.option
					? { ...election, from: election.from || draft.effective_from, accounts: election.accounts.split(/[\s,،]+/u).filter(Boolean) }
					: null,
				revision: group.revision
			};
			const had = hasTg;
			await put(`/api/groups/${group.id}/tax-group`, body);
			toast(t('tg.saved'));
			setup = false;
			// New dates may leave the period shown out: the latest one.
			if (had) await changed('');
			else await loadGroups();
		} catch (e) {
			errs = fieldErrors(e);
			const keys = Object.keys(errs);
			// Why a figure is asked for, under its field.
			for (const k of keys) if (k.startsWith('tax_group.pre_grouping_losses.')) void prefill(k.split('.')[2]);
			step = keys.some((k) => k.includes('ownership') || k.includes('pre_grouping') || k.includes('joined_on') || k.startsWith('companies')) ? 1 : keys.some((k) => k.includes('effective') || k.startsWith('realisation.')) ? 2 : 0;
			if (e instanceof ApiError && e.error === 'group_changed') setup = false;
			refused(e);
		} finally {
			saving = false;
		}
	}
	async function remove() {
		const g = group;
		if (!g || !(await ask({ title: t('tg.remove_confirm'), body: g.name, confirm: t('tg.remove'), danger: true })) || g !== group) return;
		try {
			await del(`/api/groups/${g.id}/tax-group`);
			toast(t('tg.removed'));
			await loadGroups();
		} catch (e) {
			toastError(e);
		}
	}

	async function exportAs(format: 'csv' | 'xlsx' | 'pdf') {
		const r = report;
		if (!r) return;
		try {
			downloadBlob(await getBlob(`/api/groups/${r.group.id}/corporate-tax?start=${r.period.start}&format=${format}`), `tax-group-${r.period.start}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}
	// --- A group return marked filed: its figures and what it carries forward are kept (CT Law Art. 42) ----------
	let filing = $state<{ filed_on: string; reference: string } | null>(null);
	let fileErrs = $state<Record<string, string>>({});
	async function markFiled(e: SubmitEvent) {
		e.preventDefault();
		const r = report;
		if (!r || r.filed || !filing) return;
		fileErrs = {};
		try {
			// The figures shown are those filed (`409 group_changed` once the group or its books moved them).
			const body = { start: r.period.start, filed_on: filing.filed_on, reference: filing.reference.trim() || null, revision: r.revision };
			await post(`/api/groups/${r.group.id}/corporate-tax/filed`, body);
			filing = null;
			toast(t('ctx.tg_filed_toast'));
			await changed();
		} catch (err) {
			fileErrs = fieldErrors(err);
			if (err instanceof ApiError && err.error === 'group_changed') filing = null;
			refused(err);
		}
	}
	async function unfile() {
		const r = report;
		if (!r?.filed || r.disclosures?.length) return;
		const body = `${r.group.name} · ${date(r.period.start)} – ${date(r.period.end)}. ${t('ctx.tg_unfile_body')}`;
		if (!(await ask({ title: t('ctx.tg_unfile_title'), body, confirm: t('ctx.tg_unfile') })) || r !== report) return;
		try {
			await del(`/api/groups/${r.group.id}/corporate-tax/filed?start=${r.period.start}&revision=${encodeURIComponent(group?.revision ?? '')}`);
			await changed();
		} catch (e) {
			refused(e);
		}
	}

	// --- Transfers with a company that left the group (CT Law Art. 42(9)-(10)) ----------------------------------
	const leaving = $derived((report?.members ?? []).flatMap((m) => m.transfers ?? []));
	const due = $derived(report?.transfers_due ?? []);
	const dueNow = $derived(due.filter((x) => !x.kept_out));
	const relievable = $derived(
		report && (!report.filed || due.length) && group?.tax_group
			? reliefCompanies([...leaving, ...due], report.members.map((m) => m.company), group.tax_group.parent, group.tax_group.effective_to === report.period.end)
			: []
	);
	const reliefKept = $derived(group?.tax_group?.relief_kept ?? []);
	async function keepRelief(id: string, kept: boolean) {
		const g = group;
		if (!g?.tax_group || saving) return;
		saving = true;
		try {
			const relief_kept = kept ? [...reliefKept, id] : reliefKept.filter((c) => c !== id);
			await put(`/api/groups/${g.id}/tax-group`, { ...g.tax_group, relief_kept, revision: g.revision });
			await changed();
		} catch (e) {
			refused(e);
		} finally {
			saving = false;
		}
	}

	// --- A voluntary disclosure of a filed group return: worked out, then recorded as submitted (TPL Art. 10) ------
	type VdRow = { company: string; amount: string; revenue: string; note: string };
	let assessment = $state<ReturnType<typeof DisclosureAssessment>>();
	let vd = $state<{ rows: VdRow[]; transfers: boolean; reason: string; aware_on: string; audit_notified: boolean; submitted_on: string; reference: string; view: GroupDisclosureView | null } | null>(null);
	let vdErrs = $state<Record<string, string>>({});
	let vdBusy = $state(false);
	// The request the shown figures were worked out for (all but the reference): only that one is recorded, any other is
	// worked out again first.
	let vdChecked = $state('');
	const vdKey = $derived(vd ? JSON.stringify({ ...vd, view: undefined, reference: undefined }) : '');
	function openDisclosure(rows: { company: string; amount: string; revenue?: string }[] = [{ company: group?.tax_group?.parent ?? '', amount: '' }]) {
		vd = { rows: rows.map((x) => ({ ...x, revenue: x.revenue ?? '', note: '' })), transfers: false, reason: '', aware_on: uaeToday(), audit_notified: false, submitted_on: uaeToday(), reference: '', view: null };
		vdErrs = {};
	}
	async function disclose(e: SubmitEvent, record: boolean) {
		e.preventDefault();
		const r = report;
		if (!vd || !r?.filed) return;
		vdErrs = {};
		vdBusy = true;
		const key = vdKey;
		// Recorded only as previewed: the preview's revision goes back (`409 changed` once the figures differ).
		const revision = record ? vd.view?.revision : undefined;
		const body = { ...vd, tax_assessment: record ? assessment?.answer() : undefined, start: r.period.start, view: undefined, revision, rows: vd.rows.map((r) => ({ ...r, amount: decimalInput(r.amount).trim() || '0', revenue: decimalInput(r.revenue).trim() || '0', note: r.note.trim() })) };
		try {
			const view = await post<GroupDisclosureView>(`/api/groups/${r.group.id}/corporate-tax/disclosures${record ? '' : '?preview=true'}`, body);
			if (r !== report) return;
			if (!record) {
				if (!vd || vdKey !== key) return; // the form changed while this was worked out: not its figures
				vd.view = view;
				// A submission day the server could not take (before the awareness day, ahead of today) is worked out as
				// today: shown as such, and not recordable until a valid day is worked out.
				vdChecked = view.submitted_on === body.submitted_on ? key : '';
				if (body.submitted_on && !view.submitted_on) vdErrs.submitted_on = 'out_of_range';
			} else {
				vd = null;
				toast(t('tg.vd_recorded'));
				await changed();
			}
		} catch (err) {
			if (r !== report) return;
			if (record && err instanceof ApiError && err.error === 'group_changed') {
				// The group or this disclosure's figures changed since the preview: both shown again, to review.
				toastError(err);
				vdChecked = '';
				vdBusy = false;
				await loadGroups();
				await disclose(e, false);
				return;
			}
			vdErrs = fieldErrors(err);
			if (vd && Object.keys(vdErrs).some((k) => !['reference', 'submitted_on', 'assessed_payable', 'tax_assessment'].includes(k))) vd.view = null;
			toastError(err);
		} finally {
			vdBusy = false;
		}
	}
	const vdLines = (x: GroupDisclosureView) =>
		[
			['ct.pnl_revenue', x.before.revenue, x.after.revenue],
			['ct.income_before_losses', x.before.income_before_losses, x.after.income_before_losses],
			['ct.loss.used', x.before.losses.used, x.after.losses.used],
			['tg.of_which_pre', x.before.ct_result.pre_grouping_used, x.after.ct_result.pre_grouping_used],
			['ct.loss.created', x.before.losses.created, x.after.losses.created],
			['ct.loss.carried_forward', x.before.losses.carried_forward, x.after.losses.carried_forward],
			['ct.taxable_income', x.before.taxable_income, x.after.taxable_income],
			['ct.tax_due', x.before.tax_due, x.after.tax_due],
			['ct.payable', x.before.payable, x.after.payable]
		] as const;

	// --- Tax Losses moved between two companies of the group (CT Law Art. 38) ------------------------------------
	type Transfer = { from: string; to: string; amount: string; ownership: string; owner?: string; held_since?: string };
	// Empty: the current Tax Period, which the server names.
	let ltStart = $state('');
	let transfers = $state<Transfer[]>([]);
	let lt = $state({ from: '', to: '', amount: '', ownership: '100', owner: '', held_since: '', confirmed: false });
	let ltErrs = $state<Record<string, string>>({});
	const readTransfers = periodLoader<Transfer[]>(
		(rows) => { transfers = rows ?? []; },
		toastError
	);
	$effect(() => {
		const id = !group?.tax_group && group?.id;
		const s = ltStart;
		void readTransfers(id && /^(\d{4}-\d{2}-\d{2})?$/.test(s)
			? async () => {
				const r = await get<{ period_start: string; transfers: Transfer[] }>(`/api/groups/${id}/loss-transfers${s ? `?start=${s}` : ''}`);
				if (!s && !ltStart && id === selected) ltStart = r.period_start;
				return r.transfers;
			}
			: null);
	});
	async function transfer(e?: SubmitEvent, body?: Record<string, unknown>) {
		e?.preventDefault();
		const id = selected;
		const period = ltStart;
		ltErrs = {};
		try {
			const sent = body ?? { ...lt, amount: decimalInput(lt.amount), ownership: decimalInput(lt.ownership), period_start: ltStart };
			const rows = (await put<{ transfers: Transfer[] }>(`/api/groups/${id}/loss-transfers`, sent)).transfers;
			if (id !== selected || period !== ltStart) return;
			void readTransfers(null);
			transfers = rows;
			lt = { ...lt, amount: '', owner: '', held_since: '', confirmed: false };
			toast(t('ctx.lt_saved'));
		} catch (err) {
			ltErrs = fieldErrors(err);
			toastError(err);
		}
	}

	async function takeBack(x: Transfer) {
		const id = selected;
		const period = ltStart;
		const line = t('ctx.lt_line', { from: companyName(x.from), to: companyName(x.to), amount: money(x.amount), pct: x.ownership });
		if (!(await ask({ title: t('ctx.lt_remove'), body: line, confirm: t('ctx.lt_remove'), danger: true }))) return;
		if (id === selected && period === ltStart && transfers.includes(x))
			await transfer(undefined, { from: x.from, to: x.to, period_start: period, amount: '0', ownership: x.ownership, confirmed: true });
	}

	const carried = $derived(sumAmounts((report?.result.losses_after ?? []).map((l) => l.amount)));
</script>

<svelte:head><title>{t('tg.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<a class="small back" href="/c/{cid}/tax"><span class="back-arrow">←</span> {t('nav.tax')}</a>
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('tg.title')}</h1>
			<p class="muted small">{t('tg.sub')}</p>
		</div>
	</div>

	<div class="stack loose">
		{#if error}
			<div class="alert danger row between wrap" role="alert">
				{error}
				<button class="btn sm" onclick={() => group?.tax_group ? loadReport(start) : loadGroups()}>{t('common.retry')}</button>
			</div>
		{/if}
		{#if !groups}
			<div class="skeleton" style="height: 240px"></div>
		{:else if !groups.length}
			<section class="card stack empty">
				<Icon name="building" size={32} />
				<p class="muted">{t('tg.no_groups')}</p>
				<div><a class="btn primary" href="/c/{cid}/group">{t('tg.open_groups')}</a></div>
			</section>
		{:else}
			<div class="row between wrap">
				<div class="pick">
					<Field id="tg-group" label={t('tg.group')} bind:value={selected} options={groups.map((g) => ({ value: g.id, label: g.name }))} />
				</div>
				{#if group?.tax_group && !setup}
					<div class="row wrap">
						{#if periods.length}
							<Field id="tg-period" label={t('tp.period')} bind:value={() => start, (s) => { void loadReport(s); }} options={periods.map((p) => ({ value: p.start, label: `${date(p.start)} – ${date(p.end)}${p.filed ? ` · ${t('fstatus.filed')}` : ''}` }))} />
						{/if}
					</div>
				{/if}
			</div>

			{#if group && (!group.tax_group || setup)}
				<section class="card stack">
					<h2>{t('tg.setup_title')}</h2>
					<p class="small muted">{t('tg.setup_intro')}</p>
					{#if !setup}
						<p>{t('tg.none_yet')}</p>
						<div><button class="btn primary" onclick={openSetup}>{t('tg.setup_title')}</button></div>
					{:else}
						<ol class="stepper">
							{#each steps as s, i (s)}
								<li class:done={i < step} class:current={i === step}>
									<span class="dot">{#if i < step}<Icon name="check" size={14} />{:else}{i + 1}{/if}</span><span>{tc('tg.step', s)}</span>
								</li>
							{/each}
						</ol>
						{#if conditionErrors.length}
							<div class="alert danger stack tight" role="alert">
								<strong>{t('tg.conditions_failed')}</strong>
								{#each conditionErrors as c (c)}<span>{c}</span>{/each}
							</div>
						{/if}
						{#if step === 0}
							<Field id="tg-parent" label={t('tg.parent')} bind:value={draft.parent} options={group.companies.map((c) => ({ value: c, label: companyName(c) }))} error={errs['tax_group.parent']} />
						{:else if step === 1}
							{#if candidates.length}
								<fieldset class="stack tight">
									<legend>{t('tg.add_members')}</legend>
									<p class="small muted">{t('tg.join_hint')}</p>
									{#each candidates as c (c.id)}
										<label class="row"><input type="checkbox" checked={added.includes(c.id)} disabled={members.length >= 20 && !added.includes(c.id)} onchange={(e) => selectMember(c.id, e.currentTarget.checked)} />{c.name}</label>
									{/each}
								</fieldset>
							{/if}
							<p class="small muted">{t('tg.ownership_hint')}</p>
							{#each subsidiaries as c (c)}
								{#if !filed.length || c in draft.joined_on}
									<Field id="tg-join-{c}" label={t('tg.joined_on', { name: companyName(c) })} type="date" bind:value={draft.joined_on[c]} optional={!added.includes(c)} min={draft.effective_from} error={errs[`tax_group.joined_on.${c}`]} oninput={() => prefill(c)} />
								{/if}
								<Field id="tg-own-{c}" label={t('tg.ownership', { name: companyName(c) })} bind:value={draft.ownership[c]} inputmode="decimal" dir="ltr" error={errs[`tax_group.ownership.${c}`]} />
							{/each}
							<p class="small muted">{t('tg.pre_grouping_hint')}</p>
							<div class="grid c2">
								{#each members as c (c)}
									<Field id="tg-pre-{c}" label={t('tg.pre_grouping', { name: companyName(c) })} bind:value={draft.pre_grouping_losses[c]} inputmode="decimal" dir="ltr" optional={!needsFigure(c)} hint={preHint(c)} error={errs[`tax_group.pre_grouping_losses.${c}`]} oninput={() => { delete preFailed[c]; }} />
								{/each}
							</div>
						{:else}
							<div class="grid c2">
								<Field id="tg-from" label={t('tg.effective_from')} type="date" bind:value={draft.effective_from} max={filed[0]?.start} error={errs['tax_group.effective_from']} oninput={refreshFounding} />
								<Field id="tg-to" label={t('tg.effective_to')} type="date" bind:value={draft.effective_to} optional min={filed.at(-1)?.end} error={errs['tax_group.effective_to']} />
							</div>
							{#if foundingCeased}
								<div class="alert warn" role="status">{t('chk.ct_tax_group_ceased_pre_grouping')}</div>
							{/if}
							<Field id="tg-election" label={t('ctx.realisation_option')} bind:value={election.option}
								hint={t('tg.realisation_hint')} error={errs['realisation.option']}
								options={[{ value: '', label: t('ctx.realisation.none') }, ...['fair_value', 'capital_account', ...(group.tax_group?.realisation ? ['withdrawn'] : [])].map((o) => ({ value: o, label: tc('ctx.realisation', o) }))]} />
							{#if election.option}
								<div class="grid c2">
									<Field id="tg-election-start" type="date" label={t('ctx.realisation_from')} bind:value={election.from} optional hint={t('tg.realisation_from_hint')} error={errs['realisation.from']} />
									<Field id="tg-election-approval" label={t('ctx.realisation_ref')} bind:value={election.approved_ref} optional={election.option !== 'withdrawn'} hint={t('ctx.realisation_ref_hint')} error={errs['realisation.approved_ref']} />
								</div>
								{#if election.option !== 'withdrawn'}
									<Field id="tg-election-accounts" label={t('ctx.realisation_accounts')} bind:value={election.accounts} optional dir="ltr" hint={t('tg.realisation_accounts_hint')} error={Object.entries(errs).find(([key]) => key.startsWith('realisation.accounts'))?.[1]} />
								{/if}
							{/if}
							{#if filed.length}<p class="small muted">{t('tg.filed_cover', { periods: filed.map((p) => `${date(p.start)} – ${date(p.end)}`).join(', ') })}</p>{/if}
						{/if}
						<div class="row between">
							<button class="btn ghost" onclick={() => (step === 0 ? (setup = false) : step--)}>{step === 0 ? t('common.cancel') : t('tg.back')}</button>
							{#if step < steps.length - 1}
								<button class="btn primary" onclick={() => step++}>{t('tg.next')}</button>
							{:else}
								<button class="btn primary" onclick={save} disabled={preBusy || saving}>{t('tg.save')}</button>
							{/if}
						</div>
					{/if}
				</section>
			{:else if group?.tax_group}
				{#if report}
					{#if report.conditions.length}
						<div class="alert danger stack tight" role="alert">
							<strong>{t('tg.conditions_failed')}</strong>
							{#each report.conditions as c (c.company + c.code)}<span>{companyName(c.company)}: {tc('v', c.code)}</span>{/each}
						</div>
					{/if}
					{#if report.no_trn.length}<div class="alert warn">{t('tg.no_trn', { names: report.no_trn.map(companyName).join(', ') })}</div>{/if}
					{#each report.mismatches as m, i (i)}
						<div class="alert warn">{t('tg.mismatch', { seller: report.members[m.seller]?.name ?? '', buyer: report.members[m.buyer]?.name ?? '', amount: money(m.difference) })}</div>
					{/each}
					{#if report.result.warnings.includes('sbr_available')}<div class="alert">{t('tg.sbr_available')}</div>{/if}
					{#if report.losses_changed?.length}<div class="alert warn" role="status">{t('tg.losses_changed', { periods: report.losses_changed.map(date).join(', ') })}</div>{/if}
					{#each report.interest_trued_up ?? [] as x (x.company + x.loan)}
						<div class="alert warn stack tight" role="status">
							<span>{t('tg.trued_up', { name: companyName(x.company), amount: money(x.amount), periods: x.periods.map((p) => `${date(p.start)}: ${money(p.amount)} (${t(trueUpShare(p))})`).join(', ') })}</span>
							{#each trueUpNotes([x]) as k (k)}<span>{t(k)}</span>{/each}
						</div>
					{/each}
					{#each report.pre_grouping_changed ?? [] as x (x.company)}
						<div class="alert warn" role="status">{t('tg.pre_grouping_changed', { name: companyName(x.company), amount: money(x.corrected), declared: money(x.declared) })}</div>
					{/each}
					{#each report.pre_grouping_filed ?? [] as x (x.company)}
						<div class="alert warn" role="status">{t('tg.pre_grouping_filed', { name: companyName(x.company), from: date(x.period_start), filed: money(x.filed), declared: money(x.declared) })}</div>
					{/each}
					{#if report.members.some((m) => m.transfers_unknown)}<div class="alert warn" role="status">{t(report.filed && group.tax_group.effective_to === report.period.end ? 'tg.transfers_unknown_filed' : 'tg.transfers_unknown')}</div>{/if}
					{#if dueNow.length}<div class="alert warn" role="status">{t('tg.transfers_due', { amount: money(sumAmounts(dueNow.map((x) => x.amount))) })}{#if report.disclosures?.some((x) => x.transfers == null)}{' '}{t('tg.transfers_due_disclosed')}{/if}</div>{/if}
					{#if report.transfers_disclosed}<div class="alert warn" role="status">{t('tg.transfers_disclosed')}</div>{/if}
					{#if report.books_changed?.length || report.books_anew}
						{@const anew = report.books_anew}
						<div class="alert warn stack tight" role="status">
							{#if report.books_changed?.length}<span>{t('tg.books_changed')}</span>{/if}
							{#each report.books_changed ?? [] as x (x.company)}<span>{companyName(x.company)}: {money(x.amount)}{#if x.revenue}{' · '}{t('ct.pnl_revenue')}: {money(x.revenue)}{/if}</span>{/each}
							{#if anew}<span>{t('tg.books_anew', { income: money(anew.taxable_income), tax: money(anew.payable), losses: money(anew.losses), interest: money(anew.interest) })}</span>
							{:else if !vd}<span><button class="btn sm" onclick={() => openDisclosure(report.books_changed)}><Icon name="edit" size={16} />{t('vd.prepare')}</button></span>{/if}
						</div>
					{/if}
					{#each report.participation_clawbacks ?? [] as x (x.company + x.holding)}
						<div class="alert warn" role="status">{companyName(x.company)}, {x.holding}: {t('chk.ct_participation_clawback')}</div>
					{/each}
					{#each report.participation_unrealised ?? [] as x (x.company + x.holding)}
						<div class="alert warn" role="status">{companyName(x.company)}, {x.holding}: {t('tg.participation_unrealised')}</div>
					{/each}
				{/if}

				<section class="card flush" class:dim={loading} aria-busy={loading}>
					<div class="head row between wrap">
						<h2>{group.name}{#if report}{' · '}{date(report.period.start)} – {date(report.period.end)}{/if}</h2>
						<span class="row">
							{#if report?.filed}
								<span class="badge ok">{t('ctx.tg_filed_on', { date: date(report.filed.filed_on), ref: report.filed.reference ?? '—' })}</span>
								<!-- A return with a voluntary disclosure stays filed (`unfile_period`: 409 disclosed). -->
								{#if !report.disclosures?.length}<button class="btn sm ghost" onclick={unfile}>{t('ctx.tg_unfile')}</button>{/if}
							{:else if report && report.period.end < uaeToday()}
								<button class="btn sm" onclick={() => (filing = { filed_on: uaeToday(), reference: '' })}><Icon name="check" size={16} />{t('fw.mark_filed')}</button>
							{/if}
							{#each ['csv', 'xlsx', 'pdf'] as const as f (f)}
								<button class="btn sm ghost" onclick={() => exportAs(f)} disabled={!report}><Icon name="download" size={16} />{f.toUpperCase()}</button>
							{/each}
						</span>
					</div>
					{#if report}
						<div class="table-wrap">
							<table class="table members">
								<thead>
									<tr>
										<th>{t('tg.member')}</th>
										<th class="num">{t('tg.accounting_income')}</th>
										<th class="num">{t('tg.adjustments')}</th>
										<th class="num">{t('tg.eliminated')}</th>
										<th class="num">{t('tg.contribution')}</th>
										<th class="num">{t('tg.pre_used')}</th>
									</tr>
								</thead>
								<tbody>
									{#each report.members as m (m.company)}
										<tr>
											<td>
												<span class="strong">{memberName(m)}</span>
												{#if Number(m.pre_grouping_available) && m.pre_grouping_continuity === false}
													<div class="small">{t('tg.member_loss_failed')}</div>
												{:else if Number(m.pre_grouping_available) && m.attributable_income}
													<div class="small muted">{t('tg.attributable_income', { amount: money(m.attributable_income) })}</div>
												{/if}
												{#if Number(m.basis_change)}<div class="small muted">{t('tg.basis_change', { amount: money(m.basis_change) })}</div>{/if}
												{#if m.parent}<span class="badge accent">{t('tg.parent_badge')}</span>{:else if m.ownership}<span class="small muted">{m.ownership}%</span>{/if}
											</td>
											<td class="num">{money(m.accounting_income)}</td>
											<td class="num">{money(memberRow(m).adjustments)}</td>
											<td class="num">{Number(memberRow(m).removed) ? money(memberRow(m).removed) : ''}</td>
											<td class="num strong">{money(m.contribution)}</td>
											<td class="num">{Number(m.pre_grouping_used) ? money(m.pre_grouping_used) : ''}</td>
										</tr>
									{/each}
									<tr class="total">
										<td>{t('tg.total')}</td>
										<td colspan="3"></td>
										<td class="num">{money(report.result.income_before_losses)}</td>
										<td class="num">{money(report.result.pre_grouping_used)}</td>
									</tr>
								</tbody>
							</table>
						</div>
						{#if leaving.length || due.length}
							<div class="pad stack tight">
								<h3>{t('tg.transfers_title')}</h3>
								<p class="small muted">{t('tg.transfers_hint')}</p>
								<ul class="list">
									{#each [...leaving, ...due] as x, i (i)}
										<li class="row between wrap">
											<span class="stack tight grow">
												<span>{t('tg.transfer_line', { kind: tc('tg.transfer_kind', x.kind), seller: x.seller_name, buyer: x.buyer_name, number: x.number, date: date(x.date) })}</span>
												{#if x.kept_out}<span class="small muted">{tc('tg.transfer_out', x.kept_out)}</span>{/if}
											</span>
											<span class="num" class:muted={!!x.kept_out}>{money(x.amount)}</span>
										</li>
									{/each}
								</ul>
								{#each relievable as c (c.id)}
									<label class="check"><input type="checkbox" checked={reliefKept.includes(c.id)} disabled={saving} onchange={(e) => keepRelief(c.id, e.currentTarget.checked)} /><span>{t('tg.transfer_relief', { name: c.name })}</span></label>
								{/each}
							</div>
						{/if}
						<div class="pad stack">
							<h3>{t('tg.result')}</h3>
							<dl class="ct">
								<dt>{t('tg.income_before_losses')}</dt><dd class="num">{money(report.result.income_before_losses)}</dd>
								<dt>{t('tg.losses_used')}</dt><dd class="num"><span dir="ltr">− {money(report.result.losses_used)}</span></dd>
								{#if Number(report.result.pre_grouping_used)}<dt class="muted">{t('tg.of_which_pre')}</dt><dd class="num muted">{money(report.result.pre_grouping_used)}</dd>{/if}
								{#if Number(report.result.loss_created)}<dt>{t('tg.loss_created')}</dt><dd class="num">{money(report.result.loss_created)}</dd>{/if}
								<dt>{t('tg.carried')}</dt><dd class="num">{money(carried)}</dd>
								<dt>{t('tg.taxable_income')}</dt><dd class="num">{money(report.result.taxable_income)}</dd>
								<dt>{t('tg.band')}</dt><dd class="num">{money(report.result.zero_rate_band)}</dd>
								<dt>{t('tg.tax')}</dt><dd class="num">{money(report.result.tax)}</dd>
								{#if Number(report.result.foreign_tax_credit)}<dt>{t('tg.ftc')}</dt><dd class="num"><span dir="ltr">− {money(report.result.foreign_tax_credit)}</span></dd>{/if}
								{#if Number(report.result.rd_tax_credit ?? 0)}<dt>{t('rd.less')}</dt><dd class="num"><span dir="ltr">− {money(report.result.rd_tax_credit!)}</span></dd>{/if}
								<dt class="strong">{t('tg.payable')}</dt><dd class="num big">{money(report.result.payable)}</dd>
							</dl>
							<p class="small muted">{t('tg.how')} {t('fw.disclaimer_ct')}</p>
						</div>
					{:else if !error}
						<div class="skeleton" style="height: 240px"></div>
					{/if}
				</section>
				{#if report?.filed}
					<section class="card stack">
						<div class="row between wrap">
							<h2>{t('vd.title')}</h2>
							<button class="btn sm" onclick={() => openDisclosure()}><Icon name="edit" size={16} />{t('vd.prepare')}</button>
						</div>
						<p class="small muted">{t('tg.vd_hint')}</p>
						{#if report.disclosures?.length}
							<ul class="list">
								{#each report.disclosures as x, i (i)}
									<li class="stack tight">
										<span class="row between wrap"><strong dir="ltr">{x.reference}</strong><span class="small muted">{t('vd.submitted_on')}: {date(x.submitted_on ?? '')}</span></span>
										<span class="small">{t('vd.difference')}: <span class="num">{money(x.difference)}</span> · {t('vd.penalty')}: <span class="num">{money(x.penalty.amount)}</span> · {t('ct.loss.carried_forward')}: <span class="num">{money(x.after.losses.carried_forward)}</span></span>
										<span class="small muted">{x.reason}</span>
										{#if x.rd_overused?.length}
											<div class="alert warn small" role="status">{t('vd.rd_overused', { periods: x.rd_overused.map((o) => `${date(o.period_start)} (${money(o.amount)})`).join(', ') })}</div>
										{/if}
									</li>
								{/each}
							</ul>
							<p class="small muted">{t('err.disclosed')}</p>
						{:else}
							<p class="small muted">{t('vd.none')}</p>
						{/if}
					</section>
				{/if}
				{#if report?.schedule && report.tax_summary}
					<CtEmaraTax schedule={report.schedule} summary={report.tax_summary} audit={{ required: !!report.audit?.required, reasons: report.audit?.required ? ['tax_group'] : [], audited: report.audit?.audited }} />
				{/if}
				<div class="row wrap">
					<button class="btn" onclick={openSetup}><Icon name="edit" size={18} />{t('tg.edit')}</button>
					<button class="btn ghost" onclick={remove} disabled={filed.length > 0} aria-describedby={filed.length ? 'tg-remove-filed' : undefined}><Icon name="trash" size={18} />{t('tg.remove')}</button>
				</div>
				{#if filed.length}<p id="tg-remove-filed" class="small muted">{t('tg.remove_filed')}</p>{/if}
			{/if}
			{#if group && !group.tax_group}
				<section class="card stack">
					<h2>{t('ctx.lt_title')}</h2>
					<p class="small muted">{t('ctx.lt_intro')}</p>
					<div class="pick"><Field id="lt-start" label={t('ctx.lt_period')} type="date" bind:value={ltStart} hint={t('ctx.lt_period_hint')} error={ltErrs.period_start} /></div>
					{#if transfers.length}
						<ul class="list">
							{#each transfers as x (x.from + x.to)}
								<li class="row between">
									<span class="grow">{t('ctx.lt_line', { from: companyName(x.from), to: companyName(x.to), amount: money(x.amount), pct: x.ownership })}{#if x.owner}{' · '}{x.owner} · {x.held_since}{/if}</span>
									<button class="btn sm ghost" onclick={() => takeBack(x)}>{t('ctx.lt_remove')}</button>
								</li>
							{/each}
						</ul>
					{:else}
						<p class="small muted">{t('ctx.lt_none')}</p>
					{/if}
					<form class="stack" onsubmit={transfer} novalidate>
						<div class="grid c2">
							<Field id="lt-from" label={t('ctx.lt_from_label')} bind:value={lt.from} options={[{ value: '', label: '—' }, ...group.companies.map((c) => ({ value: c, label: companyName(c) }))]} error={ltErrs.from} />
							<Field id="lt-to" label={t('ctx.lt_to_label')} bind:value={lt.to} options={[{ value: '', label: '—' }, ...group.companies.filter((c) => c !== lt.from).map((c) => ({ value: c, label: companyName(c) }))]} error={ltErrs.to} />
							<Field id="lt-amount" label={t('ctx.lt_amount')} bind:value={lt.amount} inputmode="decimal" dir="ltr" hint={t('ctx.lt_amount_hint')} error={ltErrs.amount} />
							<Field id="lt-owner" label={t('ctx.lt_owner')} bind:value={lt.owner} error={ltErrs.owner} />
							<Field id="lt-since" label={t('ctx.lt_since')} type="date" bind:value={lt.held_since} hint={t('ctx.lt_since_hint')} error={ltErrs.held_since} />
							<Field id="lt-own" label={t('ctx.lt_ownership')} bind:value={lt.ownership} inputmode="decimal" dir="ltr" hint={t('ctx.lt_ownership_hint')} error={ltErrs.ownership} />
						</div>
						<label class="check"><input type="checkbox" bind:checked={lt.confirmed} /><span>{t('ctx.lt_confirm')}</span></label>
						{#if ltErrs.confirmed}<span class="err" role="alert">{tc('v', ltErrs.confirmed)}</span>{/if}
						<div class="row end"><button class="btn primary" type="submit" disabled={!lt.from || !lt.to || !lt.amount}>{t('ctx.lt_submit')}</button></div>
					</form>
				</section>
			{/if}
		{/if}
	</div>
</div>

<Modal open={!!filing} onclose={() => (filing = null)} title={t('fw.mark_filed')}>
	{#if filing}
		<form class="stack" onsubmit={markFiled} novalidate>
			<p class="small muted">{t('ctx.tg_mark_hint')}</p>
			<Field id="tg-filed-on" label={t('ctx.tg_filed_date')} type="date" bind:value={filing.filed_on} error={fileErrs.filed_on} />
			<Field id="tg-filed-ref" label={t('ctx.tg_reference')} bind:value={filing.reference} optional maxlength={60} dir="ltr" error={fileErrs.reference} />
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (filing = null)}>{t('common.cancel')}</button>
				<button class="btn primary" type="submit">{t('fw.mark_filed')}</button>
			</div>
		</form>
	{/if}
</Modal>

<Modal open={!!vd} onclose={() => (vd = null)} title={t('vd.new_title')}>
	{#if vd && !vd.view}
		<form class="stack" onsubmit={(e) => disclose(e, false)} novalidate>
			<p class="small muted">{t('tg.vd_rows_hint')}</p>
			{#each vd.rows as r, i (i)}
				<div class="stack tight vd-row">
					<div class="grid c2">
						<Field id="tgvd-co-{i}" label={t('tg.member')} bind:value={r.company} options={(report?.members ?? []).map((m) => ({ value: m.company, label: memberName(m) }))} error={vdErrs[`rows.${i}.company`]} />
						<Field id="tgvd-amount-{i}" label={t('tg.vd_amount')} bind:value={r.amount} inputmode="decimal" dir="ltr" error={vdErrs[`rows.${i}.amount`]} />
					</div>
					<Field id="tgvd-revenue-{i}" label={t('cte.revenue')} bind:value={r.revenue} inputmode="decimal" dir="ltr" optional hint={t('cte.revenue_hint')} error={vdErrs[`rows.${i}.revenue`]} />
					<Field id="tgvd-note-{i}" label={t('vd.note')} bind:value={r.note} optional maxlength={300} error={vdErrs[`rows.${i}.note`]} />
					{#if vd.rows.length > 1}<div><button type="button" class="btn sm ghost" onclick={() => vd!.rows.splice(i, 1)}>{t('common.delete')}</button></div>{/if}
				</div>
			{/each}
			{#if vdErrs.rows}<span class="err" role="alert">{tc('v', vdErrs.rows)}</span>{/if}
			<div><button type="button" class="btn sm" onclick={() => vd!.rows.push({ company: group?.tax_group?.parent ?? '', amount: '', revenue: '', note: '' })}>{t('tg.vd_add')}</button></div>
			{#if dueNow.length}
				<label class="check"><input type="checkbox" bind:checked={vd.transfers} /><span>{t('tg.vd_transfers', { amount: money(sumAmounts(dueNow.map((x) => x.amount))) })}</span></label>
				{#if vdErrs.transfers}<span class="err" role="alert">{tc('v', vdErrs.transfers)}</span>{/if}
			{/if}
			<Field id="tgvd-reason" label={t('vd.reason')} type="textarea" rows={3} bind:value={vd.reason} maxlength={2000} error={vdErrs.reason} />
			<Field id="tgvd-aware" label={t('vd.aware_on')} type="date" bind:value={vd.aware_on} error={vdErrs.aware_on} />
			<label class="check"><input type="checkbox" bind:checked={vd.audit_notified} /><span>{t('vd.audit')}</span></label>
			<p class="small muted">{t('vd.audit_hint')}</p>
			<div class="row end">
				<button type="button" class="btn ghost" onclick={() => (vd = null)}>{t('common.cancel')}</button>
				<button class="btn primary" type="submit" disabled={vdBusy}>{vdBusy ? t('common.loading') : t('tg.vd_check')}</button>
			</div>
		</form>
	{:else if vd?.view}
		{@const x = vd.view}
		<form class="stack" onsubmit={(e) => disclose(e, vdKey === vdChecked)} novalidate>
			<div class="vd-grid">
				<span class="blank"></span><span class="small muted num">{t('vd.before')}</span><span class="small muted num">{t('vd.after')}</span>
				{#each vdLines(x) as [key, before, after] (key)}
					<span class="lbl">{t(key)}</span><span class="num">{money(before)}</span><span class="num">{money(after)}</span>
				{/each}
			</div>
			<dl class="ct">
				<dt class="strong">{t('vd.difference')}</dt><dd class="num strong">{money(x.difference)}</dd>
				{#if x.deadline}<dt>{t('vd.deadline')}</dt><dd>{date(x.deadline)}</dd>{/if}
				<dt>{t('vd.penalty')}</dt><dd>{t('vd.penalty_line', { months: x.penalty.months, audit: x.penalty.audit ? t('vd.penalty_audit') : '', amount: money(x.penalty.amount) })}</dd>
			</dl>
			<p class="small">{tc('vd.route', x.route)}</p>
			{#if x.rd_overused?.length}
				<div class="alert warn" role="status">{t('vd.rd_overused', { periods: x.rd_overused.map((o) => `${date(o.period_start)} (${money(o.amount)})`).join(', ') })}</div>
			{/if}
			<p class="small muted">{t('tg.vd_books')}</p>
			<div class="grid c2">
				{#if x.assessment_required}
					<DisclosureAssessment bind:this={assessment} errors={vdErrs} />
				{/if}
				<Field id="tgvd-ref" label={t('vd.reference')} bind:value={vd.reference} maxlength={60} dir="ltr" error={vdErrs.reference} />
				<Field id="tgvd-on" label={t('vd.submitted_on')} type="date" bind:value={vd.submitted_on} error={vdErrs.submitted_on} />
			</div>
			<div class="row between wrap">
				<button type="button" class="btn ghost" onclick={() => (vd!.view = null)}>{t('tg.vd_edit')}</button>
				<button class="btn primary" type="submit" disabled={vdBusy || (vdKey === vdChecked && x.route === 'time_barred')}>{vdBusy ? t('common.loading') : vdKey === vdChecked ? t('vd.submit') : t('tg.vd_check')}</button>
			</div>
		</form>
	{/if}
</Modal>

<style>
	.vd-row {
		padding-block-end: var(--s2);
		border-block-end: 1px solid var(--border);
	}
	.vd-grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto auto;
		gap: 8px var(--s2);
		align-items: baseline;
	}
	.vd-grid .num {
		white-space: nowrap;
	}
	/* Narrow: each label on its own line above its two amounts. */
	@media (max-width: 560px) {
		.vd-grid {
			grid-template-columns: 1fr 1fr;
		}
		.vd-grid .blank {
			display: none;
		}
		.vd-grid .lbl {
			grid-column: 1 / -1;
			margin-block-start: 6px;
		}
	}
	.back {
		display: inline-block;
		margin-block-end: var(--s2);
	}
	.wrap {
		flex-wrap: wrap;
	}
	.pick {
		min-inline-size: 220px;
		max-inline-size: 320px;
	}
	.err {
		color: var(--danger);
		font-size: 0.86rem;
	}
	.empty {
		align-items: flex-start;
	}
	.head {
		padding: var(--s3) var(--s3) var(--s2);
	}
	.pad {
		padding: 0 var(--s3) var(--s3);
	}
	.members {
		min-width: 680px;
	}
	.members td:first-child {
		min-inline-size: 200px;
	}
	.members .badge {
		margin-inline-start: 6px;
	}
	.total td {
		font-weight: 650;
		border-block-start: 2px solid var(--border-strong);
	}
	/* A long word of a label breaks before a figure leaves the box. */
	.ct {
		display: grid;
		grid-template-columns: minmax(0, 1fr) fit-content(65%);
		gap: 8px var(--s2);
		margin: 0;
		padding: var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
	}
	.ct :global(dt) {
		overflow-wrap: anywhere;
	}
	.ct :global(dd) {
		margin: 0;
	}
	.big {
		font-size: 1.6rem;
		letter-spacing: -0.02em;
	}
	.dim {
		opacity: 0.6;
		transition: opacity 0.2s;
	}
	.stepper {
		display: flex;
		gap: var(--s1);
		list-style: none;
		margin: 0;
		padding: 0;
		overflow-x: auto;
	}
	.stepper li {
		display: flex;
		align-items: center;
		gap: 8px;
		flex: 1;
		min-width: max-content;
		padding: 8px 12px;
		border-radius: var(--radius);
		background: var(--surface-2);
		color: var(--muted);
		font-weight: 550;
		font-size: 0.875rem;
	}
	.stepper .dot {
		display: inline-grid;
		place-items: center;
		width: 22px;
		height: 22px;
		border-radius: 50%;
		border: 1.5px solid currentColor;
		font-size: 0.75rem;
	}
	.stepper .done {
		color: var(--ok);
	}
	.stepper .current {
		background: var(--accent-soft);
		color: var(--accent);
	}
</style>
