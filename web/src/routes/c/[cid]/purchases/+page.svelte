<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { ApiError, del, downloadBlob, get, getBlob, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { readText } from '#lib/importers.ts';
	import { CURRENCIES, EXPENSE_CATEGORIES, EXPENSE_TREATMENTS } from '#lib/types.ts';
	import { convertChoices, keptForm, keptInput, needsReason, stillOffered, unreadable, type InboundDetail, type InboundParsed, type InboundSummary, type Kept } from '#lib/inbound.ts';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import KeptFields from '#lib/components/KeptFields.svelte';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}`);
	let items = $state<InboundSummary[] | null>(null);
	let error = $state('');
	let busy = $state('');
	let picker = $state<HTMLInputElement>();
	/** What the last fetch from the provider could not bring in (docs/INBOUND.md "From the provider"). */
	let problem = $state<{ error?: string; incomplete?: number; at: string } | null>(null);

	async function load() {
		try {
			items = await get<InboundSummary[]>(`${base}/inbound`);
			problem = (await get<{ problem: typeof problem }>(`${base}/inbound/fetch`)).problem;
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		cid;
		untrack(() => {
			items = null;
			load();
			if (isAdmin()) loadInbox();
			// A link to one received document (the group page's intercompany purchase drafts).
			const wanted = page.url.searchParams.get('open');
			if (wanted) openItem(wanted);
		});
	});

	/** `notice`: the document shown, which the provider did not give and this is the XML of. */
	async function upload(e: Event, notice?: string) {
		const files = Array.from((e.currentTarget as HTMLInputElement).files ?? []);
		(e.currentTarget as HTMLInputElement).value = '';
		busy = 'upload';
		try {
			let last: InboundDetail | null = null;
			for (const f of files) last = await post<InboundDetail>(`${base}/inbound`, { xml: await readText(f), filename: f.name, notice });
			await load();
			toast(t('inb.uploaded'));
			if (files.length === 1 && last) await openItem(last.id);
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	// --- Detail and conversion ----------------------------------------------------------------------
	let detail = $state<InboundDetail | null>(null);
	let open = $state(false);
	// `treatment` empty: line by line, as the document's VAT categories say.
	const blank = { order: '', advance_id: '', category: '', treatment: '', exchange_rate: '', customs: 'reverse_charge', import_value: '', currency: '', allow_duplicate: false, bill_po: true, confirm: '', replace: true };
	let conv = $state({ ...blank });
	/** The expected bill as it is shown: what `kept` was read from, and the version the conversion names. */
	let bill = $state.raw<InboundDetail['expected_bill']>(null);
	let kept = $state<Kept | null>(null);

	// Only the latest response can enable conversion: it is worked out from all that the form says.
	const previewUrl = $derived.by(() => {
		if (!open || !detail || detail.status !== 'ready') return '';
		const params = new URLSearchParams(convertChoices(conv, detail)).toString();
		return params && `${base}/inbound/${detail.id}?${params}`;
	});
	let refreshed = $state<{ url: string; data?: InboundDetail; error?: string }>();
	const preview = $derived(!previewUrl ? detail : refreshed?.url === previewUrl ? refreshed.data : undefined);
	/** What is shown until the preview is there: its checks count for a conversion only once they are known. */
	const shown = $derived(preview ?? refreshed?.data ?? detail);
	// What it matches follows the preview (its currency, a colleague's change): a choice no longer offered is taken back.
	$effect(() => {
		const p = preview;
		if (!p || p.status !== 'ready') return;
		untrack(() => {
			Object.assign(conv, stillOffered(conv, p));
			if (p.expected_bill?.id !== bill?.id || p.expected_bill?.updated_at !== bill?.updated_at) take(p.expected_bill);
		});
	});

	function take(b: InboundDetail['expected_bill']) {
		bill = b;
		kept = b ? keptForm(b.kept) : null;
		conv.replace = !b?.unsure;
	}
	$effect(() => {
		const url = previewUrl;
		if (!url) return;
		let current = true;
		// Not at every key while a rate or a value is typed.
		const timer = setTimeout(
			() =>
				get<InboundDetail>(url).then(
					(data) => { if (current) refreshed = { url, data }; },
					(e) => { if (current) refreshed = { url, error: errorText(e) }; }
				),
			250
		);
		return () => { current = false; clearTimeout(timer); };
	});

	function show(d: InboundDetail) {
		refreshed = undefined;
		detail = d;
		conv = { ...blank, exchange_rate: d.parsed?.exchange_rate ?? '' };
		take(d.expected_bill);
		open = true;
	}

	async function openItem(id: string) {
		try {
			show(await get<InboundDetail>(`${base}/inbound/${id}`));
		} catch (e) {
			toastError(e);
		}
	}

	// Record the supplier advance before booking an invoice that deducts it, including a fully prepaid one.
	function advanceHref(p: InboundParsed) {
		const q = new URLSearchParams({ new: '', category: 'supplier_advance', treatment: 'out_of_scope', vat_amount: '0', supplier_name: p.supplier.name, currency: p.currency, net_amount: p.prepaid, description: t('inb.advance_for', { number: p.number }) });
		if (p.supplier.trn) q.set('supplier_trn', p.supplier.trn);
		return `/c/${cid}/expenses?${q}`;
	}

	async function convert() {
		if (!detail || !preview) return;
		busy = 'convert';
		try {
			const body: Record<string, unknown> = { ...convertChoices(conv, detail), allow_duplicate: conv.allow_duplicate };
			if (conv.advance_id) body.advance_id = conv.advance_id;
			if (needsReason(preview)) body.confirm = conv.confirm.trim();
			if (preview.purchase_order && conv.bill_po) body.purchase_order_id = preview.purchase_order.id;
			else if (conv.order) body.purchase_order_id = conv.order;
			// A document our customer raised for us is booked as our sale: no purchase options apply.
			if (detail.raised_by_buyer) delete body.purchase_order_id;
			else if (bill && conv.replace) {
				body.replaces = bill.id;
				body.replaces_updated_at = bill.updated_at;
				if (kept) body.kept = keptInput($state.snapshot(kept) as Kept);
			}
			const r = await post<{ inbound: InboundDetail; expense?: { id: string }; invoice?: { id: string } }>(`${base}/inbound/${detail.id}/convert`, body);
			detail = { ...detail, ...r.inbound, suggestion: detail.suggestion };
			toast(detail.raised_by_buyer ? t('ei.booked_sale') : t('inb.converted_toast'));
			await load();
		} catch (e) {
			// The expected bill is another one by now: shown again before it is booked, with the rest of the form as it was.
			if (e instanceof ApiError && (e.error === 'expense_changed' || e.fields?.replaces)) {
				toast(t('inb.bill_changed'), 'err');
				const url = previewUrl;
				const again = await get<InboundDetail>(url || `${base}/inbound/${detail.id}`).catch(() => null);
				if (again && url) refreshed = { url, data: again };
				else if (again) detail = again;
			} else toastError(e);
		} finally {
			busy = '';
		}
	}

	async function dismiss() {
		// A dismissed document stays listed but can never be booked: no undo.
		if (!detail || !(await ask({ title: t('inb.dismiss_q'), body: t('inb.dismiss_body'), confirm: t('inb.dismiss'), danger: true }))) return;
		busy = 'dismiss';
		try {
			await post(`${base}/inbound/${detail.id}/dismiss`);
			open = false;
			toast(t('inb.dismissed'));
			await load();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function downloadXml() {
		if (!detail) return;
		try {
			downloadBlob(await getBlob(`${base}/inbound/${detail.id}/xml`), `${detail.number ?? detail.id}.xml`);
		} catch (e) {
			toastError(e);
		}
	}

	/** Received e-invoices the provider holds for us (docs/INBOUND.md "From the provider"). */
	async function fetchNow() {
		busy = 'fetch';
		try {
			const r = await post<{ fetched: number }>(`${base}/inbound/fetch`);
			toast(t('mnd.fetched', { n: r.fetched }));
		} catch (e) {
			toastError(e);
		} finally {
			await load();
			busy = '';
		}
	}

	// --- Inbox ---------------------------------------------------------------------------------------
	let inbox = $state<{ enabled: boolean; created_at?: string } | null>(null);
	let inboxUrl = $state('');

	async function loadInbox() {
		try {
			inbox = await get(`${base}/inbox`);
		} catch {
			inbox = null;
		}
	}

	async function createInbox() {
		if (inbox?.enabled && !(await ask({ title: t('inb.inbox_replace_title'), body: t('inb.inbox_replace_body'), confirm: t('inb.inbox_replace') }))) return;
		try {
			inboxUrl = (await post<{ url: string }>(`${base}/inbox`)).url;
			await loadInbox();
		} catch (e) {
			toastError(e);
		}
	}

	async function disableInbox() {
		if (!(await ask({ title: t('inb.inbox_disable_title'), body: t('inb.inbox_disable_body'), confirm: t('inb.inbox_disable'), danger: true }))) return;
		try {
			await del(`${base}/inbox`);
			inboxUrl = '';
			await Promise.all([loadInbox(), load()]);
		} catch (e) {
			toastError(e);
		}
	}

	async function copy() {
		await navigator.clipboard.writeText(inboxUrl);
		toast(t('inb.copied'));
	}

	const tone = { ready: 'info', invalid: 'danger', converted: 'ok', dismissed: '' } as const;
	const dupText = (d: InboundSummary) => (d.duplicate_of?.kind === 'expense' ? t('inb.duplicate_expense') : t('inb.duplicate_inbound'));
</script>

<svelte:head><title>{t('inb.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('inb.title')}</h1>
			<p class="muted small">{t('inb.intro')}</p>
		</div>
		{#if canWrite()}
			<div class="row">
				<button class="btn" onclick={fetchNow} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'fetch' ? t('common.loading') : t('mnd.fetch')}</button>
				<input bind:this={picker} type="file" accept=".xml,application/xml,text/xml" multiple hidden onchange={upload} />
				<button class="btn primary" onclick={() => picker?.click()} disabled={!!busy}><Icon name="upload" size={18} />{t('inb.upload')}</button>
			</div>
		{/if}
	</div>

	<div class="stack loose">
		{#if problem}
			<div class="alert {problem.error ? 'danger' : 'warn'}" role="status">
				{problem.error ? t('inb.fetch_failed', { date: dateTime(problem.at), error: tc('err', problem.error) }) : t('inb.fetch_incomplete', { date: dateTime(problem.at), n: problem.incomplete ?? 0 })}
			</div>
		{/if}
		<section class="card flush" aria-live="polite">
			{#if error}
				<div class="alert danger" role="alert">{error}</div>
			{:else if !items}
				<div class="stack pad">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 52px"></div>{/each}</div>
			{:else if !items.length}
				<div class="empty"><h3>{t('inb.empty')}</h3><p>{t('inb.empty_sub')}</p></div>
			{:else}
				<ul class="list">
					{#each items as d (d.id)}
						<li>
							<button type="button" class="list-item item" onclick={() => openItem(d.id)}>
								<span class="doc" aria-hidden="true"><Icon name="file" /></span>
								<span class="grow stack tight">
									<span class="strong">{d.supplier_name ?? d.filename ?? t('inbst.invalid')}</span>
									<span class="small muted">
										{#if d.number}<span class="mono" dir="ltr">{d.number}</span>{' · '}{/if}{d.issue_date ? date(d.issue_date) : dateTime(d.received_at)}{' · '}{d.source === 'inbox' ? t('inb.source_inbox') : d.source === 'supplier' ? t('sup.from_portal') : d.source === 'asp' ? t('mnd.source_asp') : d.source === 'email' ? `${t('wf.in.email_copy')} · ${d.sender ?? ''}` : t('inb.source_upload')}
									</span>
									<span class="row tight-row">
										<span class="badge {tone[d.status]}">{tc('inbst', d.status)}</span>
										{#if d.kind === 'credit_note'}<span class="badge">{t('inb.credit_note')}</span>{/if}
										{#if d.raised_by_buyer}<span class="badge accent">{t('ei.raised_badge')}</span>{/if}
										{#if d.duplicate_of && d.status === 'ready'}<span class="badge warn">{t('inb.duplicate')}</span>{/if}
										{#if d.blocking?.length && d.status === 'ready'}<span class="badge danger">{t('mnd.needs_review')}</span>
										{:else if d.checks?.length}<span class="badge warn">{t('inb.checks_issues', { n: d.checks.length })}</span>{/if}
									</span>
								</span>
								{#if d.total}<span class="strong num">{money(d.total, d.currency ?? 'AED')}</span>{/if}
								<Icon name="chevron" size={18} />
							</button>
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		{#if isAdmin() && inbox}
			<section class="card stack">
				<h2>{t('inb.inbox_title')}</h2>
				<p class="small muted">{t('inb.inbox_intro')}</p>
				<p class="small">{inbox.enabled ? t('inb.inbox_on', { date: dateTime(inbox.created_at) }) : t('inb.inbox_off')}</p>
				{#if inboxUrl}
					<div class="stack tight">
						<div class="row">
							<input class="mono grow url" readonly value={inboxUrl} dir="ltr" aria-label={t('inb.inbox_title')} onfocus={(e) => e.currentTarget.select()} />
							<button class="btn" onclick={copy}><Icon name="copy" size={18} />{t('inb.copy')}</button>
						</div>
						<p class="small muted">{t('inb.inbox_url_once')}</p>
					</div>
				{/if}
				<div class="row">
					<button class="btn {inbox.enabled ? '' : 'primary'}" onclick={createInbox}>{inbox.enabled ? t('inb.inbox_replace') : t('inb.inbox_create')}</button>
					{#if inbox.enabled}<button class="btn ghost danger" onclick={disableInbox}>{t('inb.inbox_disable')}</button>{/if}
				</div>
			</section>
		{/if}
	</div>
</div>

<Modal bind:open title={detail?.number ? `${detail.supplier_name} · ${detail.number}` : t('inb.title')} wide>
	{#if detail && shown}
		{@const p = shown.parsed}
		<div class="stack">
			<div class="row">
				<span class="badge {tone[detail.status]}">{tc('inbst', detail.status)}</span>
				{#if p}
					{#if shown.blocking?.length}<span class="badge danger">{t('mnd.needs_review')}</span>
					{:else if shown.checks?.length}<span class="badge warn">{t('inb.checks_issues', { n: shown.checks.length })}</span>
					{:else}<span class="badge ok">{t('inb.checks_ok')}</span>{/if}
				{/if}
			</div>
			<!-- The server's English text in English (it may name the XML fault); its code translated otherwise. -->
			{#if detail.error}<div class="alert danger" role="alert">{(i18n.locale !== 'en' && tc('inberr', detail.error_code, { status: /HTTP (\d{3})/.exec(detail.error)?.[1] ?? '' })) || detail.error}</div>{/if}
			{#if detail.status === 'invalid' && ['no_xml', 'http_error', 'left'].includes(detail.error_code ?? '')}
				<div class="row">
					<label class="btn">
						<Icon name="upload" size={18} />{t('inb.upload_this')}
						<input class="sr-only" type="file" accept=".xml,text/xml,application/xml" disabled={!!busy} onchange={(e) => upload(e, detail!.id)} />
					</label>
				</div>
			{/if}
			{#if detail.duplicate_of && detail.status === 'ready'}<div class="alert warn" role="status">{dupText(detail)}</div>{/if}
			{#if p}
				{#if shown.checks?.length}
					<ul class="alert {shown.blocking?.length ? 'danger' : 'warn'} checks">
						{#each shown.checks as c (c)}<li>{tc('inbchk', c)}{#if shown.blocking?.includes(c)}<span class="badge danger tag">{t('mnd.blocking')}</span>{/if}</li>{/each}
						{#each shown.tax_base_gaps ?? [] as g (g.category + g.percent)}<li>{t('inb.tax_base_gap', { category: g.percent ? `${g.category} ${Number(g.percent)}%` : g.category, stated: money(g.stated, p.currency), lines: money(g.lines, p.currency) })}</li>{/each}
					</ul>
				{/if}
				<div class="grid c2 facts">
					<div><span class="label">{t('inb.supplier')}</span><p class="strong">{p.supplier.name}</p>{#if p.supplier.trn}<p class="small mono">TRN {p.supplier.trn}</p>{/if}</div>
					<div><span class="label">{t('inb.buyer')}</span><p>{p.buyer.name}</p>{#if p.buyer.trn}<p class="small mono">TRN {p.buyer.trn}</p>{/if}</div>
					<div><span class="label">{t('inb.issue_date')}</span><p>{date(p.issue_date)}</p></div>
					{#if p.due_date}<div><span class="label">{t('inb.due_date')}</span><p>{date(p.due_date)}</p></div>{/if}
				</div>
				<div class="table-wrap">
					<table class="table">
						<thead><tr><th>{t('inb.description')}</th><th class="num">{t('inb.qty')}</th><th class="num">{t('inb.price')}</th><th class="num">{t('inb.vat')}</th><th class="num">{t('inb.net')}</th></tr></thead>
						<tbody>
							{#each p.lines as l, i (i)}
								<tr>
									<td>{l.description}{#if detail.line_items?.[i]}<br /><span class="muted small">{t('inb.item', { name: detail.line_items[i]?.name ?? '' })}</span>{/if}</td>
									<td class="num">{l.quantity}{#if l.unit_code}&nbsp;<span class="muted small">{tc('unit', l.unit_code)}</span>{/if}</td>
									<td class="num">{l.unit_price ? money(l.unit_price, p.currency, 4) : '—'}</td>
									<td class="num">{l.tax_category ?? ''} {l.tax_percent ? `${l.tax_percent}%` : ''}</td>
									<td class="num">{money(l.net, p.currency)}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
				<dl class="totals">
					<dt>{t('inb.total_excl')}</dt><dd class="num">{money(p.tax_exclusive, p.currency)}</dd>
					<dt>{t('inb.vat')}</dt><dd class="num">{money(p.tax, p.currency)}</dd>
					{#if p.tax_aed && p.currency !== 'AED'}<dt>{t('inb.vat_aed')}</dt><dd class="num">{money(p.tax_aed)}</dd>{/if}
					<dt>{t('inb.total_incl')}</dt><dd class="num">{money(p.tax_inclusive, p.currency)}</dd>
					{#if p.tax_inclusive_aed && p.currency !== 'AED'}<dt>{t('inb.total_incl')} (AED)</dt><dd class="num">{money(p.tax_inclusive_aed)}</dd>{/if}
					<dt class="strong">{t('inb.payable')}</dt><dd class="num strong">{money(p.payable, p.currency)}</dd>
				</dl>

				{#if detail.currency_unsure && detail.status === 'ready' && canWrite()}
					<Field id="inb-currency" label={t('inb.currency_ask')} hint={t('inb.currency_hint')} bind:value={conv.currency} options={[{ value: '', label: '—' }, ...[...new Set([detail.parsed?.currency ?? 'AED', ...CURRENCIES])].map((c) => ({ value: c, label: c }))]} />
				{/if}
				{#if detail.raised_by_buyer && detail.status === 'ready' && canWrite()}
					<!-- Our customer raised it under self-billing (Executive Regulation Art. 59(9), 60(4)): our sale. -->
					<section class="stack convert">
						<span class="section-title">{t('ei.raised_title')}</span>
						<p class="small muted">{t('ei.raised_hint')}</p>
						{#if p.currency !== 'AED' && !p.exchange_rate}
							<Field id="inb-fx-sale" label={t('inb.exchange_rate')} bind:value={conv.exchange_rate} inputmode="decimal" dir="ltr" />
						{/if}
						{#if detail.duplicate_of}
							<label class="check"><input type="checkbox" bind:checked={conv.allow_duplicate} /><span>{t('inb.allow_duplicate')}</span></label>
						{/if}
						{#if shown.blocking?.length}
							<Field id="inb-confirm" label={t('mnd.confirm')} bind:value={conv.confirm} hint={t('mnd.confirm_hint')} />
						{/if}
					</section>
				{:else if detail.status === 'ready' && canWrite()}
					{#if p.kind === 'credit_note'}<p class="alert">{t('inb.credit_note_hint')}</p>{/if}
					<section class="stack convert">
							<span class="section-title">{t('inb.convert_title')}</span>
							{#if !preview}
								<p role="status">{refreshed?.url === previewUrl && refreshed.error ? refreshed.error : t('common.loading')}</p>
							{:else if preview.preview?.length}
								{#if preview.totals_match === false}<p class="alert" role="alert">{t('err.totals_mismatch')}</p>{/if}
								<div class="table-wrap">
									<table class="table">
										<caption class="small muted">{t('mnd.preview')}</caption>
										<thead><tr><th>{t('inb.description')}</th><th>{t('exp.treatment')}</th><th class="num">{t('inb.net')}</th><th class="num">{t('inb.vat')}</th></tr></thead>
										<tbody>
											{#each preview.preview as l, i (i)}
												<tr>
													<td>{l.description}</td>
													<td>{tc('treat', l.treatment)}</td>
													<td class="num">{money(l.net_amount, p.currency)}</td>
													<td class="num">{money(l.vat_amount, p.currency)}</td>
												</tr>
											{/each}
										</tbody>
									</table>
								</div>
							{/if}
							<div class="grid c2">
								<Field id="inb-cat" label={t('exp.category')} bind:value={conv.category} options={[{ value: '', label: t('mnd.per_line') }, ...EXPENSE_CATEGORIES.map((c) => ({ value: c, label: tc('cat', c) }))]} />
								<Field id="inb-treat" label={t('exp.treatment')} bind:value={conv.treatment} options={[{ value: '', label: t('mnd.as_document') }, ...EXPENSE_TREATMENTS.map((c) => ({ value: c, label: tc('treat', c) }))]} />
								{#if conv.treatment === 'import_goods'}
									<Field id="inb-customs" label={t('vr.customs')} bind:value={conv.customs} options={(['reverse_charge', 'suspended'] as const).map((c) => ({ value: c, label: t(`vr.customs.${c}`) }))} />
									{#if conv.customs !== 'suspended'}<Field id="inb-import" label={t('vr.import_value')} hint={t('vr.import_value_hint')} bind:value={conv.import_value} optional inputmode="decimal" dir="ltr" />{/if}
								{/if}
								{#if p.currency !== 'AED'}<Field id="inb-fx" label={t('inb.exchange_rate')} bind:value={conv.exchange_rate} inputmode="decimal" dir="ltr" />{/if}
							</div>
							{#if detail.duplicate_of}
								<label class="check"><input type="checkbox" bind:checked={conv.allow_duplicate} /><span>{t('inb.allow_duplicate')}</span></label>
							{/if}
							{#if needsReason(shown)}
								<Field id="inb-confirm" label={t('mnd.confirm')} bind:value={conv.confirm} hint={t('mnd.confirm_hint')} />
							{/if}
							{#if shown.advances?.length}
								<Field id="inb-advance" label={t('inb.advance', { amount: money(p.prepaid, p.currency) })} bind:value={conv.advance_id} options={[{ value: '', label: '—' }, ...shown.advances.map((a) => ({ value: a.id, label: `${date(a.date)} · ${a.supplier_name} · ${a.description} · ${money(a.balance, p.currency)}` }))]} />
							{:else if shown.advances}
								<div class="alert stack tight" role="alert">
									<p>{t('inb.no_advance')}</p>
									<a class="btn sm" href={advanceHref(p)}><Icon name="plus" size={16} />{t('inb.record_advance', { amount: money(p.prepaid, p.currency) })}</a>
								</div>
							{/if}
							{#if detail.source === 'email'}
								<p class="small muted">{t('wf.in.email_copy_hint', { sender: detail.sender ?? '' })}</p>
							{/if}
							{#if bill}
								<label class="check">
									<input type="checkbox" bind:checked={conv.replace} />
									<span>{t('wf.in.replaces', { date: date(bill.date), amount: money(bill.net_amount, bill.currency) })} · {bill.supplier_name}</span>
								</label>
								{#if bill.unsure}<p class="small muted">{t('inb.bill_unsure')}</p>{/if}
								{#if conv.replace && kept}<KeptFields {cid} bind:kept category={conv.category} />{/if}
							{/if}
							{#if p.kind === 'invoice' && p.order_reference && !shown.purchase_order}
								<p class="small">{t('po.unmatched', { number: p.order_reference })}</p>
							{/if}
							{#if shown.order_choices?.length}
								<Field id="inb-order" label={t('po.choose_order')} bind:value={conv.order} options={[{ value: '', label: t('po.without_order') }, ...shown.order_choices.map((o) => ({ value: o.id, label: `${o.number} · ${o.supplier_name} · ${money(o.total, p.currency)}` }))]} />
							{/if}
							{#if shown.purchase_order}
								<label class="check">
									<input type="checkbox" bind:checked={conv.bill_po} />
									<span>{t('po.match', { number: shown.purchase_order.number })} · <a href="/c/{cid}/purchase-orders/{shown.purchase_order.id}">{money(shown.purchase_order.total, p.currency)}</a></span>
								</label>
								<p class="small muted">{t('po.match_hint')}</p>
							{/if}
						</section>
				{/if}
			{/if}
			<div class="row between">
				<span class="row">
					{#if detail.status !== 'invalid' || detail.error}<button class="btn ghost" onclick={downloadXml}><Icon name="download" size={18} />{t('inb.download')}</button>{/if}
					{#if (detail.status === 'ready' || detail.status === 'invalid') && canWrite()}<button class="btn ghost" onclick={dismiss} disabled={!!busy}>{t('inb.dismiss')}</button>{/if}
				</span>
				{#if detail.status === 'converted' && detail.expense_id}
					<a class="btn primary" href="/c/{cid}/expenses?open={detail.expense_id}">{t('inb.open_expense')}</a>
				{:else if detail.status === 'converted' && detail.invoice_id}
					<a class="btn primary" href="/c/{cid}/invoices/{detail.invoice_id}">{t('ei.open_sale')}</a>
				{:else if detail.status === 'ready' && p && canWrite()}
					<button
						class="btn primary"
						onclick={convert}
						disabled={!!busy || unreadable(conv) || (!!shown.advances && !conv.advance_id) || !preview || (!!detail.currency_unsure && !conv.currency) || (!!detail.duplicate_of && !conv.allow_duplicate) || (needsReason(preview) && !conv.confirm.trim())}
					>
						<Icon name="receipt" size={18} />{detail.raised_by_buyer ? t('ei.book_sale') : t('inb.convert')}
					</button>
				{/if}
			</div>
		</div>
	{/if}
</Modal>

<style>
	.pad {
		padding: var(--s2);
	}
	.item {
		width: 100%;
		border: 0;
		background: none;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.doc {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		flex: none;
		border-radius: 14px;
		background: var(--surface-2);
		color: var(--muted);
	}
	.tight-row {
		gap: 6px;
	}
	.facts p {
		margin-block-start: 4px;
	}
	.checks {
		margin: 0;
		padding-inline-start: 32px;
	}
	.tag {
		margin-inline-start: 8px;
	}
	caption {
		text-align: start;
		padding-block-end: 4px;
	}
	.totals {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 6px 24px;
		margin: 0;
		margin-inline-start: auto;
		min-width: min(320px, 100%);
	}
	.totals dd {
		margin: 0;
	}
	.url {
		min-width: 0;
		font-size: 0.85rem;
	}
	.convert {
		padding-block-start: var(--s1);
	}
</style>
