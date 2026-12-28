<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post } from '#lib/api.ts';
	import { canWrite, errorText, level, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { money } from '#lib/format.ts';
	import type { InvoiceKind, InvoiceSummary } from '#lib/types.ts';
	import InvoiceList from '#lib/components/InvoiceList.svelte';
	import CustomFilters from '#lib/components/CustomFilters.svelte';
	import { INVOICE_FILTERS, listTotals } from '#lib/sales.ts';
	import { linkNames, listFields, loadFields, passes, type FieldDef } from '#lib/custom.ts';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	const asked = page.url.searchParams.get('kind');
	let kind = $state<InvoiceKind>(asked === 'credit_note' || (asked === 'self_billed' && level('purchases') !== 'none') ? asked : 'invoice');
	let items = $state<InvoiceSummary[] | null>(null);
	let error = $state('');
	let q = $state('');
	// `?filter=`, `?from=` and `?to=` open the list so (the close checklist's drafts of its period).
	let filter = $state(INVOICE_FILTERS.find((f) => f === page.url.searchParams.get('filter')) ?? 'all');
	let from = $state(page.url.searchParams.get('from') ?? '');
	let to = $state(page.url.searchParams.get('to') ?? '');
	// Custom fields shown as columns, with filters for choices and yes/no (docs/CUSTOMIZATION.md).
	let listed = $state<FieldDef[]>([]);
	let custom = $state<Record<string, string>>({});
	let names = $state<Record<string, string>>({});

	let seq = 0; // the tab chosen last wins, whichever answer comes last
	async function load(id: string, k: string) {
		const n = ++seq;
		try {
			const got = await get<InvoiceSummary[]>(`/api/companies/${id}/invoices?kind=${k}`);
			if (n !== seq) return;
			items = got;
			const fields = k === 'self_billed' ? [] : listFields(await loadFields(id).catch(() => []), 'sales');
			const linked = await linkNames(id, fields);
			if (n === seq) [listed, names] = [fields, linked];
		} catch (e) {
			if (n === seq) error = errorText(e);
		}
	}

	$effect(() => {
		const id = cid;
		const k = kind;
		untrack(() => {
			items = null;
			listed = []; // the fields of the list before, and their filters
			error = '';
			load(id, k);
		});
	});

	// Record card payments made through payment links since the last visit (best effort).
	$effect(() => {
		const id = cid;
		untrack(() =>
			post<{ recorded: number }>(`/api/companies/${id}/payments/sync`).then(
				(r) => {
					if (r.recorded > 0) {
						toast(t('olp.synced', { n: r.recorded }));
						load(id, kind);
					}
				},
				() => {}
			)
		);
	});

	const shown = $derived(
		(items ?? []).filter((i) => {
			const text = q.trim().toLowerCase();
			if (text && !`${i.number ?? ''} ${i.customer_name}`.toLowerCase().includes(text)) return false;
			if ((from && i.issue_date < from) || (to && i.issue_date > to)) return false;
			if (!passes(i.custom_fields, custom, listed)) return false;
			switch (filter) {
				case 'draft':
					return i.status === 'draft';
				case 'unpaid':
					// Written off as a bad debt: no longer asked for.
					return i.status === 'issued' && i.payment_status !== 'paid' && i.payment_status !== 'written_off';
				case 'overdue':
					return i.status === 'issued' && i.overdue && i.payment_status !== 'paid';
				case 'paid':
					return i.status === 'issued' && i.payment_status === 'paid';
				case 'einvoice_send':
					return sendable(i);
				case 'einvoice_late':
					return einvoice(i) && !!i.einvoice_late;
				case 'einvoice_refused':
					return einvoice(i) && ['rejected', 'failed'].includes(i.einvoice_status);
				default:
					return true;
			}
		})
	);

	// Drafts are no sales yet: added up only when they alone are listed.
	const counted = $derived(filter === 'draft' ? shown : shown.filter((i) => i.status === 'issued'));

	// E-invoices (docs/E-INVOICING.md "Transmission"): issued, not to a consumer, not brought over from another app, not
	// excluded (MD 243/2025 Art. 4; sent voluntarily, it is one again), not a sale our customer raised (it transmits it).
	const einvoice = (i: InvoiceSummary) =>
		i.status === 'issued' && !i.b2c && !i.imported_cutover && !i.einvoice_excluded && !i.raised_by_buyer;

	// What is left to do about e-invoices and the penalties at stake (Cabinet Decision 173/2026), with the e-invoice filters.
	type Worklist = { live_from: string | null; counts: Record<'to_send' | 'late' | 'refused' | 'unconfirmed', number>; exposure: { total_aed: string } };
	let worklist = $state<Worklist | null>(null);
	const loadWorklist = (id: string) => get<Worklist>(`/api/companies/${id}/einvoices/worklist`).then((w) => (worklist = w), () => (worklist = null));
	$effect(() => {
		const id = cid;
		if (!filter.startsWith('einvoice_')) return;
		untrack(() => loadWorklist(id));
	});
	/** Not sent yet, waiting in the queue, or only validated in a sandbox or test service. */
	const sendable = (i: InvoiceSummary) =>
		einvoice(i) && (['not_sent', 'queued'].includes(i.einvoice_status) || ((i.einvoice_env ?? 'live') !== 'live' && !['rejected', 'failed'].includes(i.einvoice_status)));
	let sending = $state(false);
	async function sendAll() {
		const ids = shown.filter(sendable).map((i) => i.id);
		const ok = await ask({ title: t('einv.submit_all', { n: ids.length }), body: t('einv.submit_all_body'), confirm: t('einv.submit_all', { n: ids.length }) });
		if (!ok) return;
		sending = true;
		let [sent, failed] = [0, 0];
		try {
			for (let at = 0; at < ids.length; at += 100) {
				const r = await post<{ results: { id: string; status?: string; error?: string }[] }>(`/api/companies/${cid}/einvoices/submit`, { ids: ids.slice(at, at + 100) });
				sent += r.results.filter((x) => x.status).length;
				failed += r.results.filter((x) => x.error).length;
			}
			toast(t('einv.submit_all_done', { sent, failed }), failed ? 'err' : undefined);
		} catch (e) {
			toastError(e);
		} finally {
			sending = false;
			load(cid, kind);
			loadWorklist(cid);
		}
	}

	const filters = $derived([
		{ value: 'all', label: t('common.all') },
		{ value: 'draft', label: t('status.draft') },
		{ value: 'unpaid', label: t('pay.unpaid') },
		{ value: 'overdue', label: t('inv.overdue') },
		{ value: 'paid', label: t('pay.paid') },
		{ value: 'einvoice_send', label: t('einv.f_to_send') },
		{ value: 'einvoice_late', label: t('mnd.f_late') },
		{ value: 'einvoice_refused', label: t('einv.f_refused') }
	]);
</script>

<svelte:head><title>{t('inv.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<h1>{t('inv.title')}</h1>
		{#if canWrite()}
			<div class="row">
				{#if kind === 'self_billed'}
					<!-- A self-billed invoice is a purchase too (docs/SECURITY-MODEL.md "Access per area"). -->
					{#if level('purchases') === 'full'}<a class="btn primary" href="/c/{cid}/invoices/new?kind=self_billed"><Icon name="plus" size={18} />{t('sb.new')}</a>{/if}
				{:else}
					<a class="btn" href="/c/{cid}/invoices/new?kind=credit_note">{t('inv.new_credit')}</a>
					<a class="btn primary" href="/c/{cid}/invoices/new"><Icon name="plus" size={18} />{t('inv.new')}</a>
				{/if}
			</div>
		{/if}
	</div>

	<div class="tabs" role="tablist">
		<button role="tab" aria-selected={kind === 'invoice'} onclick={() => (kind = 'invoice')}>{t('inv.tab_invoices')}</button>
		<button role="tab" aria-selected={kind === 'credit_note'} onclick={() => (kind = 'credit_note')}>{t('inv.tab_credit')}</button>
		{#if level('purchases') !== 'none'}<button role="tab" aria-selected={kind === 'self_billed'} onclick={() => (kind = 'self_billed')}>{t('sb.tab')}</button>{/if}
	</div>

	<div class="row filters">
		<div class="search grow">
			<Icon name="search" size={18} />
			<input type="search" placeholder={t('inv.search')} aria-label={t('inv.search')} bind:value={q} />
		</div>
		<select aria-label={t('inv.status_filter')} bind:value={filter} class="status">
			{#each filters as f (f.value)}<option value={f.value}>{f.label}</option>{/each}
		</select>
		<label class="day small">{t('common.from')}<input type="date" bind:value={from} max={to || undefined} /></label>
		<label class="day small">{t('common.to')}<input type="date" bind:value={to} min={from || undefined} /></label>
		<CustomFilters fields={listed} bind:filter={custom} />
		{#if filter === 'einvoice_send' && canWrite() && shown.length}
			<button class="btn primary" onclick={sendAll} disabled={sending}><Icon name="send" size={18} />{sending ? t('common.loading') : t('einv.submit_all', { n: shown.length })}</button>
		{/if}
	</div>

	{#if worklist?.live_from && filter.startsWith('einvoice_')}
		<section class="card worklist" aria-label={t('mnd.worklist')}>
			{#each ['to_send', 'late', 'refused', 'unconfirmed'] as const as k (k)}
				<div class="stack tight"><span class="label">{tc('mnd.state', k)}</span><span class="strong value">{worklist.counts[k]}</span></div>
			{/each}
			<div class="stack tight">
				<span class="label">{t('mnd.exposure')}</span>
				<span class="strong value" class:danger-text={worklist.exposure.total_aed !== '0.00'}>{money(worklist.exposure.total_aed)}</span>
			</div>
		</section>
	{/if}

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3, 4, 5] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
		{:else if shown.length}
			<InvoiceList items={shown} {cid} fields={listed} {names} />
			<div class="sums small">
				<span class="muted">{filter === 'draft' ? `${t('status.draft')}: ${counted.length}` : t('inv.counted', { n: counted.length })}{#if counted.length < shown.length}{' · '}{t('inv.drafts_left_out')}{/if}</span>
				{#each listTotals(counted) as s (s.currency)}
					<span>{t('col.total')} <strong class="num">{money(s.total, s.currency)}</strong> · {t('col.due')} <strong class="num">{money(s.due, s.currency)}</strong></span>
				{/each}
			</div>
		{:else}
			<div class="empty">
				<h3>{items.length ? t('inv.empty_filtered') : kind === 'self_billed' ? t('sb.empty') : t('inv.empty')}</h3>
				{#if !items.length && kind === 'self_billed'}<p class="small muted">{t('sb.intro')}</p>{/if}
				{#if !items.length && canWrite()}
					<a class="btn primary" style="margin-top: 16px" href="/c/{cid}/invoices/new{kind === 'invoice' ? '' : `?kind=${kind}`}">
						<Icon name="plus" size={18} />{kind === 'credit_note' ? t('inv.new_credit') : kind === 'self_billed' ? t('sb.new') : t('inv.new')}
					</a>
				{/if}
			</div>
		{/if}
	</section>
</div>

<style>
	.filters {
		margin-block-end: var(--s2);
		gap: var(--s1);
	}
	.search {
		position: relative;
		display: flex;
		align-items: center;
	}
	.search :global(svg) {
		position: absolute;
		inset-inline-start: 12px;
		color: var(--faint);
		pointer-events: none;
	}
	.search input {
		padding-inline-start: 40px;
	}
	.status {
		width: auto;
		min-width: 160px;
	}
	.day {
		display: flex;
		align-items: center;
		gap: 6px;
	}
	.day input {
		width: auto;
	}
	.sums {
		display: flex;
		flex-direction: column;
		align-items: flex-end;
		gap: 4px;
		padding: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	.worklist {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(130px, 1fr));
		gap: var(--s2);
		margin-block-end: var(--s2);
	}
	.worklist .value {
		font-size: 1.25rem;
		font-variant-numeric: tabular-nums;
	}
	.danger-text {
		color: var(--danger);
	}
</style>
