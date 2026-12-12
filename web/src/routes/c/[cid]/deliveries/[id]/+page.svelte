<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { downloadBlob, get, getBlob, logoUrl, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, num, today } from '#lib/format.ts';
	import type { Locations } from '#lib/inventory.ts';
	import { deadlineState, DELIVERY_TONE, FILL_TONE, type Delivery, type Order } from '#lib/orders.ts';
	import DeliveryDocument from '#lib/components/DeliveryDocument.svelte';
	import DeliveryForm from '#lib/components/DeliveryForm.svelte';
	import SignaturePad from '#lib/components/SignaturePad.svelte';
	import SendShare from '#lib/components/SendShare.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const MAX_FILE = 2 * 1024 * 1024;
	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const base = $derived(`/api/companies/${cid}/delivery-notes/${id}`);
	let note = $state<Delivery | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);
	let logo = $state<string | null>(null);
	let locs = $state<Locations | null>(null);
	let proofUrl = $state<string | null>(null);

	async function load() {
		try {
			note = await get<Delivery>(base);
			if (note.proof?.file) {
				if (proofUrl) URL.revokeObjectURL(proofUrl);
				proofUrl = URL.createObjectURL(await getBlob(`${base}/proof`));
			}
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		base;
		const company = cid;
		untrack(async () => {
			note = null;
			error = '';
			proofUrl = null;
			await load();
			get<Locations>(`/api/companies/${company}/stock/locations`).then((l) => (locs = l), () => {});
			if (app.me?.companies.find((c) => c.id === company)?.has_logo) logo = await logoUrl(company);
		});
	});

	async function run<T>(key: string, f: () => Promise<T>): Promise<T | undefined> {
		busy = key;
		try {
			return await f();
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	// --- Deliver: stock leaves on this date ----------------------------------------------------------
	let deliverOpen = $state(false);
	let deliverDate = $state(today());
	let deliverError = $state('');
	async function deliver(e: SubmitEvent) {
		e.preventDefault();
		busy = 'deliver';
		deliverError = '';
		try {
			note = await post<Delivery>(`${base}/deliver`, { date: deliverDate });
			deliverOpen = false;
			toast(t('dlv.delivered_toast'));
		} catch (err) {
			deliverError = fieldErrors(err).date ? tc('v', fieldErrors(err).date) : errorText(err);
		} finally {
			busy = null;
		}
	}

	async function cancel() {
		const ok = await ask({ title: t('dlv.cancel_title'), body: t(note?.status === 'delivered' ? 'dlv.cancel_body_delivered' : 'dlv.cancel_body'), confirm: t('dlv.cancel'), danger: true });
		if (!ok) return;
		const n = await run('cancel', () => post<Delivery>(`${base}/cancel`));
		if (n) {
			note = n;
			toast(t('dlv.cancelled_toast'));
		}
	}

	async function invoice() {
		const r = await run('invoice', () => post<{ invoice_id: string }>(`${base}/invoice`));
		if (r) {
			toast(t('so.invoiced_toast'));
			await goto(`/c/${cid}/invoices/${r.invoice_id}`);
		}
	}

	async function pdf() {
		await run('pdf', async () => downloadBlob(await getBlob(`${base}/pdf`), `${note?.number ?? 'delivery'}.pdf`));
	}

	// --- Edit a draft: a standalone note's form, or an order's quantities ------------------------------
	let editOpen = $state(false);
	let order = $state<Order | null>(null);
	let qty = $state<Record<number, string>>({});
	let editErrors = $state<Record<string, string>>({});
	async function openEdit() {
		if (!note) return;
		editErrors = {};
		if (note.sales_order_id) {
			order = await get<Order>(`/api/companies/${cid}/sales-orders/${note.sales_order_id}`).catch(() => null);
			qty = Object.fromEntries(note.lines.map((l) => [l.line ?? 0, l.quantity]));
		}
		editOpen = true;
	}
	async function saveForm(body: object) {
		note = await put<Delivery>(base, body);
		editOpen = false;
		toast(t('dlv.saved_toast'));
	}
	async function saveQty(e: SubmitEvent) {
		e.preventDefault();
		if (!note) return;
		busy = 'edit';
		try {
			const lines = note.lines.map((l) => ({ line: l.line, quantity: (qty[l.line ?? 0] ?? '').trim() })).filter((l) => Number(l.quantity) > 0);
			note = await put<Delivery>(base, { date: note.date, location_id: note.location_id ?? undefined, lines });
			editOpen = false;
			toast(t('dlv.saved_toast'));
		} catch (err) {
			editErrors = fieldErrors(err);
			if (!Object.keys(editErrors).length) toastError(err);
		} finally {
			busy = null;
		}
	}
	const remaining = (line: number | null) => {
		const p = order?.progress.find((x) => x.line === line);
		return p ? num(String(Number(p.to_deliver) + Number(note?.lines.find((l) => l.line === line)?.quantity ?? 0))) : '';
	};

	// --- Proof of delivery ------------------------------------------------------------------------------
	let proof = $state({ received_by: '', received_at: today(), by: 'signature' as 'signature' | 'photo', file: '' });
	let proofErrors = $state<Record<string, string>>({});
	let pad = $state<SignaturePad>();
	function photo(e: Event & { currentTarget: HTMLInputElement }) {
		const f = e.currentTarget.files?.[0];
		proofErrors = {};
		if (!f) return;
		if (f.size > MAX_FILE || !/^image\/(png|jpeg|webp)$/.test(f.type)) {
			proofErrors = { file: f.size > MAX_FILE ? 'too_large' : 'invalid' };
			e.currentTarget.value = '';
			return;
		}
		const r = new FileReader();
		r.onload = () => (proof.file = String(r.result));
		r.readAsDataURL(f);
	}
	async function saveProof(e: SubmitEvent) {
		e.preventDefault();
		if (!proof.received_by.trim()) {
			proofErrors = { received_by: 'required' };
			return;
		}
		busy = 'proof';
		try {
			await post(`${base}/proof`, { received_by: proof.received_by.trim(), received_at: proof.received_at, file: proof.file || undefined });
			toast(t('dlv.proof_saved'));
			await load();
		} catch (err) {
			proofErrors = fieldErrors(err);
			if (!Object.keys(proofErrors).length) toastError(err);
		} finally {
			busy = null;
		}
	}

	const where = $derived(note?.location_id ? locs?.locations.find((l) => l.id === note!.location_id)?.name || t('stk.main') : null);
	const deadline = $derived(note ? deadlineState(note.deadline, note.overdue, today()) : null);
	const invoiceable = $derived(note?.status === 'delivered' && note.invoiced !== 'full');
</script>

<svelte:head><title>{note?.number ?? t('dlv.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !note || !app.company}
		<div class="stack"><div class="skeleton" style="height: 40px; width: 40%"></div><div class="skeleton" style="height: 480px"></div></div>
	{:else}
		<div class="page-head no-print">
			<div class="stack tight">
				{#if note.sales_order_id}
					<a href="/c/{cid}/orders/{note.sales_order_id}" class="small">← {note.order_number}</a>
				{:else}
					<a href="/c/{cid}/deliveries" class="small">← {t('dlv.title')}</a>
				{/if}
				<div class="row wrap">
					<h1 class="mono">{note.number}</h1>
					<span class="badge {DELIVERY_TONE[note.status]}">{tc('dls', note.status)}</span>
					{#if note.status === 'delivered'}<span class="badge {FILL_TONE[note.invoiced]}">{tc('so.invoiced', note.invoiced)}</span>{/if}
				</div>
				<p class="muted small">{note.customer?.name ?? ''} · {date(note.date)}{#if where} · {t('so.ships_from')}: {where}{/if}</p>
			</div>
			<div class="row actions">
				<button class="btn" onclick={() => print()}><Icon name="printer" size={18} />{t('view.print')}</button>
				<button class="btn" onclick={pdf} disabled={!!busy}><Icon name="download" size={18} />{t('view.pdf')}</button>
				{#if canWrite()}
					{#if note.status === 'draft'}
						<button class="btn" onclick={openEdit} disabled={!!busy}><Icon name="edit" size={18} />{t('common.edit')}</button>
						<button class="btn primary" onclick={() => { deliverDate = note!.date > today() ? today() : note!.date; deliverError = ''; deliverOpen = true; }} disabled={!!busy}><Icon name="box" size={18} />{t('dlv.deliver')}</button>
					{/if}
					{#if invoiceable}
						<button class="btn primary" onclick={invoice} disabled={!!busy}><Icon name="file" size={18} />{busy === 'invoice' ? t('common.loading') : t('dlv.invoice')}</button>
					{/if}
					{#if note.status === 'draft' || (note.status === 'delivered' && note.invoiced === 'none')}
						<button class="btn ghost danger" onclick={cancel} disabled={!!busy}>{t('dlv.cancel')}</button>
					{/if}
				{/if}
			</div>
		</div>

		{#if deadline && note.status === 'delivered'}
			<div class="alert {deadline === 'late' ? 'danger' : 'warn'} no-print deadline" role="status">
				<Icon name="alert" size={18} />
				<span>{t(deadline === 'late' ? 'dlv.deadline_late' : 'so.deadline_soon', { date: date(note.deadline) })} <span class="muted">{t('so.deadline_hint')}</span></span>
			</div>
		{/if}

		<div class="layout">
			<DeliveryDocument {note} seller={app.company.profile} {logo} location={where} {proofUrl} />
			<aside class="stack no-print">
				<section class="card stack">
					<h2>{t('dlv.proof')}</h2>
					{#if note.proof}
						<p>{t('dlv.received_by_name', { name: note.proof.received_by })} · {date(note.proof.received_at)}</p>
						{#if proofUrl}<img class="proof" src={proofUrl} alt={t('dlv.proof_image')} />{/if}
						<p class="small muted">{t('dlv.recorded', { name: note.proof.recorded_by, at: dateTime(note.proof.recorded_at) })}</p>
					{:else if note.status === 'delivered' && canWrite()}
						<form class="stack" onsubmit={saveProof} novalidate>
							<Field id="pf-by" label={t('dlv.received_by')} bind:value={proof.received_by} autocomplete="off" error={proofErrors.received_by} />
							<Field id="pf-at" label={t('dlv.received_at')} type="date" bind:value={proof.received_at} max={today()} error={proofErrors.received_at} />
							<div class="tabs seg" role="tablist" aria-label={t('dlv.proof')}>
								<button type="button" role="tab" aria-selected={proof.by === 'signature'} onclick={() => ((proof.by = 'signature'), (proof.file = ''))}>{t('dlv.signature')}</button>
								<button type="button" role="tab" aria-selected={proof.by === 'photo'} onclick={() => ((proof.by = 'photo'), (proof.file = ''))}>{t('dlv.photo')}</button>
							</div>
							{#if proof.by === 'signature'}
								<SignaturePad bind:this={pad} bind:value={proof.file} label={t('dlv.sign_here')} />
								<div class="row between small"><span class="muted">{t('dlv.sign_here')}</span><button type="button" class="btn ghost sm" onclick={() => pad?.clear()}>{t('dlv.clear')}</button></div>
							{:else}
								<label class="field">
									<span class="label">{t('dlv.photo')}</span>
									<input type="file" accept="image/png,image/jpeg,image/webp" capture="environment" onchange={photo} />
									{#if proofErrors.file}<span class="err small">{tc('v', proofErrors.file)}</span>{/if}
								</label>
								{#if proof.file}<img class="proof" src={proof.file} alt={t('dlv.proof_image')} />{/if}
							{/if}
							<p class="small muted">{t('dlv.proof_hint')}</p>
							<button class="btn primary" disabled={!!busy}>{busy === 'proof' ? t('common.loading') : t('dlv.proof_save')}</button>
						</form>
					{:else}
						<p class="small muted">{t(note.status === 'draft' ? 'dlv.proof_after' : 'dlv.no_proof')}</p>
					{/if}
				</section>
				{#if note.invoices.length}
					<section class="card stack tight">
						<h2>{t('so.invoices')}</h2>
						<ul class="mini">
							{#each note.invoices as i (i.id)}
								<li><a class="mono strong" href="/c/{cid}/invoices/{i.id}">{i.number ?? t('so.draft_invoice')}</a><span class="badge {i.status === 'issued' ? 'ok' : ''}">{tc('status', i.status)}</span></li>
							{/each}
						</ul>
					</section>
				{/if}
				{#if note.status !== 'draft'}
					<SendShare {cid} kind="delivery-note" id={note.id} number={note.number} customerEmail={note.customer?.email ?? null} />
				{/if}
			</aside>
		</div>

		<Modal bind:open={deliverOpen} title={t('dlv.deliver_title', { number: note.number })}>
			<form class="stack" onsubmit={deliver} novalidate>
				<p class="small muted">{t('dlv.deliver_intro')}</p>
				<Field id="dd-date" label={t('dlv.date')} type="date" bind:value={deliverDate} max={today()} />
				{#if deliverError}<div class="alert danger" role="alert">{deliverError}</div>{/if}
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (deliverOpen = false)}>{t('common.cancel')}</button>
					<button class="btn primary" disabled={!!busy}>{busy === 'deliver' ? t('common.loading') : t('so.deliver_confirm')}</button>
				</div>
			</form>
		</Modal>

		<Modal bind:open={editOpen} title={t('dlv.edit')} wide>
			{#if note.sales_order_id}
				<form class="stack" onsubmit={saveQty} novalidate>
					<div class="table-wrap">
						<table class="table">
							<thead><tr><th>{t('so.item')}</th><th class="num">{t('so.to_deliver')}</th><th class="num">{t('dlv.quantity')}</th></tr></thead>
							<tbody>
								{#each note.lines as l, i (i)}
									<tr>
										<td>{l.description}</td>
										<td class="num">{remaining(l.line)}</td>
										<td class="num qty"><input aria-label={t('dlv.quantity')} bind:value={qty[l.line ?? 0]} inputmode="decimal" dir="ltr" aria-invalid={!!editErrors[`lines.${i}.quantity`]} /></td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
					<div class="row end">
						<button type="button" class="btn ghost" onclick={() => (editOpen = false)}>{t('common.cancel')}</button>
						<button class="btn primary" disabled={!!busy}>{t('common.save')}</button>
					</div>
				</form>
			{:else if editOpen}
				<DeliveryForm {cid} {note} onsave={saveForm} />
			{/if}
		</Modal>
	{/if}
</div>

<style>
	.layout {
		display: grid;
		gap: var(--s3);
		grid-template-columns: minmax(0, 1fr);
		align-items: start;
	}
	@media (min-width: 1100px) {
		.layout {
			grid-template-columns: minmax(0, 1fr) 340px;
		}
	}
	.wrap {
		flex-wrap: wrap;
	}
	.deadline {
		display: flex;
		gap: 8px;
		align-items: flex-start;
		margin-block-end: var(--s2);
	}
	.proof {
		display: block;
		max-width: 100%;
		max-height: 180px;
		object-fit: contain;
		background: white;
		border: 1px solid var(--border);
		border-radius: var(--radius);
	}
	.mini {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 8px;
	}
	.mini li {
		display: flex;
		align-items: center;
		gap: 10px;
	}
	.qty input {
		width: 110px;
		text-align: end;
	}
	.end {
		justify-content: flex-end;
	}
	.field {
		margin: 0;
	}
	.err {
		color: var(--danger);
	}
	@media print {
		.layout {
			display: block;
		}
	}
</style>
