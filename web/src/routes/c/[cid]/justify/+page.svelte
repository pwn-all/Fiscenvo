<script lang="ts">
	// "What was this payment for?": the facts behind a bank line or an invoice payment, what is missing,
	// an editable EN/AR cover letter, and one PDF (letter + invoices + contracts) or a ZIP of the originals.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { downloadBlob, get, post, postBlob, put } from '#lib/api.ts';
	import { canWrite, errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { AiSettings } from '#lib/types.ts';
	import type { Contract, Facts } from '#lib/crm.ts';
	import Modal from '#lib/components/Modal.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	const source = $derived({
		bank_tx_id: page.url.searchParams.get('tx'),
		invoice_id: page.url.searchParams.get('invoice'),
		payment_id: page.url.searchParams.get('payment')
	});
	const hasSource = $derived(!!(source.bank_tx_id || source.invoice_id));

	let facts = $state<Facts | null>(null);
	let error = $state('');
	let letterEn = $state('');
	let letterAr = $state('');
	let busy = $state(false);
	let drafting = $state(false);
	let previewUrl = $state<string | null>(null);
	let previewOpen = $state(false);
	let aiReady = $state(false);

	function entryLabel(p: Facts['payment']) {
		if (!p.recorded) return t('tot.due');
		switch (p.direction) {
			case 'credit': return t('cr.applied_entry');
			case 'cheque': return t('chq.cheque');
			case 'cheque_return': return t('chq.returned_entry');
			case 'reversal': return t('lg.reversal');
			default: return tc('jf.direction', p.direction);
		}
	}

	async function load(keepLetters = false) {
		error = '';
		try {
			const f = await post<Facts>(`/api/companies/${cid}/justification`, source);
			facts = f;
			if (!keepLetters) {
				letterEn = f.letter_en;
				letterAr = f.letter_ar;
			}
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		void cid;
		void source;
		untrack(() => {
			facts = null;
			if (hasSource) load();
			get<AiSettings>(`/api/companies/${cid}/ai`).then((s) => (aiReady = s.ai_enabled && s.provider !== 'none'), () => {});
		});
	});

	async function link(contractId: string) {
		if (!facts) return;
		try {
			const c = await get<Contract>(`/api/companies/${cid}/contracts/${contractId}`);
			// One payer can settle invoices of several customers: the contract takes its own customer's only.
			const own = facts.invoices.filter((i) => i.customer_id === c.customer_id).map((i) => i.id);
			const ids = [...new Set([...c.invoice_ids, ...own])];
			await put(`/api/companies/${cid}/contracts/${contractId}`, { invoice_ids: ids, updated_at: c.updated_at });
			toast(t('jf.contract_linked'));
			// The template letter changes with the contract; keep it only if the user edited it.
			const edited = letterEn !== facts.letter_en || letterAr !== facts.letter_ar;
			await load(edited);
		} catch (e) {
			toastError(e);
		}
	}

	async function draft() {
		drafting = true;
		try {
			const d = await post<{ letter_en: string; letter_ar: string }>(`/api/companies/${cid}/justification/draft`, source);
			letterEn = d.letter_en;
			letterAr = d.letter_ar;
			toast(t('jf.drafted'));
		} catch (e) {
			toastError(e);
		} finally {
			drafting = false;
		}
	}

	const body = () => ({ ...source, letter_en: letterEn, letter_ar: letterAr });
	const baseName = () => {
		const p = facts?.payment;
		const tag = (p?.reference || p?.date || facts?.invoices[0]?.number || 'payment').replace(/[^\w.-]+/g, '-');
		return `bank-response-${tag}`;
	};

	async function fetchFile(kind: 'pdf' | 'zip'): Promise<Blob | null> {
		busy = true;
		try {
			return await postBlob(`/api/companies/${cid}/justification/${kind}`, body());
		} catch (e) {
			toastError(e);
			return null;
		} finally {
			busy = false;
		}
	}

	async function download(kind: 'pdf' | 'zip') {
		const blob = await fetchFile(kind);
		if (blob) downloadBlob(blob, `${baseName()}.${kind}`);
	}

	async function preview() {
		const blob = await fetchFile('pdf');
		if (!blob) return;
		if (previewUrl) URL.revokeObjectURL(previewUrl);
		previewUrl = URL.createObjectURL(blob);
		previewOpen = true;
	}
</script>

<svelte:head><title>{t('jf.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('jf.title')}</h1>
			<p class="muted small">{t('jf.sub')}</p>
		</div>
	</div>

	{#if !hasSource}
		<div class="alert warn">{t('jf.no_source')}</div>
	{:else if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !facts}
		<div class="stack">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 80px"></div>{/each}</div>
	{:else}
		<div class="grid c2">
			<section class="card stack tight">
				<span class="section-title">{t('jf.payment')} · {entryLabel(facts.payment)}</span>
				<p class="amount num">{money(facts.payment.amount, facts.payment.currency)}</p>
				{#if facts.payment.date}
					<p class="small muted">
						{date(facts.payment.date)}{#if facts.payment.reference}{' · '}{t('jf.reference')} <span class="mono">{facts.payment.reference}</span>{/if}
					</p>
				{/if}
				{#if facts.payment.payer}<p class="small">{t('jf.payer')}: {facts.payment.payer}</p>{/if}
				{#if facts.payment.description}<p class="small muted desc">{facts.payment.description}</p>{/if}
			</section>
			<section class="card stack tight">
				<span class="section-title">{t('jf.customer')}</span>
				{#if facts.customer}
					<a class="strong" href="/c/{cid}/customers/{facts.customer.id}">{facts.customer.legal_name ?? facts.customer.name}</a>
					{#if facts.customer.trn}<p class="small">TRN <span class="mono">{facts.customer.trn}</span></p>{/if}
					{#if facts.customer.licence}<p class="small">{facts.customer.licence}{#if facts.customer.licence_authority}{' · '}{facts.customer.licence_authority}{/if}</p>{/if}
					{#if facts.customer.address}<p class="small muted">{facts.customer.address}</p>{/if}
				{:else}
					<p class="small muted">—</p>
				{/if}
			</section>
		</div>

		<section class="card stack tight docs">
			<span class="section-title">{t('jf.invoices')}</span>
			{#each facts.invoices as i (i.id)}
				<a class="row between" href="/c/{cid}/invoices/{i.id}"><span class="strong">{i.number ?? '—'}</span><span class="small muted">{date(i.issue_date)} · {money(i.total, i.currency)}</span></a>
			{:else}
				<div class="alert warn stack tight">
					<p>{t('jf.missing_invoice')}</p>
					<div><a class="btn sm" href="/c/{cid}/bank"><Icon name="bank" size={16} />{t('jf.go_bank')}</a></div>
				</div>
			{/each}

			<span class="section-title">{t('jf.contracts')}</span>
			{#each facts.contracts as c (c.id)}
				<p class="row between"><span class="strong">{c.title}</span><span class="small muted">{c.filename}{#if c.end_date}{' · '}{t('ctr.until', { date: date(c.end_date) })}{/if}</span></p>
			{:else}
				{#if facts.invoices.length}
					<div class="alert warn stack tight">
						<p>{t('jf.missing_contract')}</p>
						{#each facts.candidates as c (c.id)}
							<div class="row between">
								<span>{c.title}{#if c.start_date}{' · '}{date(c.start_date)}{/if}</span>
								{#if canWrite()}<button class="btn sm" onclick={() => link(c.id)}><Icon name="check" size={16} />{t('jf.link_contract')}</button>{/if}
							</div>
						{/each}
						{#if facts.customer && canWrite()}
							<div><a class="btn sm" href="/c/{cid}/customers/{facts.customer.id}?tab=contracts"><Icon name="upload" size={16} />{t('jf.upload_contract')}</a></div>
						{/if}
					</div>
				{:else}
					<p class="small muted">—</p>
				{/if}
			{/each}
			{#if !facts.missing.length}<div class="alert ok">{t('jf.complete')}</div>{/if}
		</section>

		<section class="card stack">
			<div class="row between">
				<p class="small muted">{t('jf.letter_hint')}</p>
				<div class="row">
					<button class="btn sm ghost" onclick={() => ((letterEn = facts!.letter_en), (letterAr = facts!.letter_ar))}>{t('jf.reset')}</button>
					{#if aiReady}
						<button class="btn sm" onclick={draft} disabled={drafting} aria-describedby="jf-ai-hint"><Icon name="chat" size={16} />{t('jf.draft_ai')}</button>
					{/if}
				</div>
			</div>
			{#if aiReady}<p class="small muted" id="jf-ai-hint">{t('jf.draft_ai_hint')}</p>{/if}
			<div class="grid c2 letters">
				<div class="field">
					<label for="letter-en">{t('jf.letter_en')}</label>
					<textarea id="letter-en" dir="ltr" lang="en" rows="16" bind:value={letterEn} maxlength={6000}></textarea>
				</div>
				<div class="field">
					<label for="letter-ar">{t('jf.letter_ar')}</label>
					<textarea id="letter-ar" dir="rtl" lang="ar" rows="16" bind:value={letterAr} maxlength={6000}></textarea>
				</div>
			</div>
			<div class="row end">
				<button class="btn" onclick={preview} disabled={busy}><Icon name="file" size={18} />{t('jf.preview')}</button>
				<button class="btn" onclick={() => download('zip')} disabled={busy}><Icon name="download" size={18} />{t('jf.zip')}</button>
				<button class="btn primary" onclick={() => download('pdf')} disabled={busy}><Icon name="download" size={18} />{t('jf.pdf')}</button>
			</div>
		</section>
	{/if}
</div>

<Modal bind:open={previewOpen} title={t('jf.preview_title')} wide>
	{#if previewOpen && previewUrl}<iframe class="preview" src={previewUrl} title={t('jf.preview_title')}></iframe>{/if}
</Modal>

<style>
	.amount {
		font-size: 1.6rem;
		margin: 0;
		letter-spacing: -0.02em;
	}
	.desc {
		overflow-wrap: anywhere;
	}
	p {
		margin: 0;
	}
	.docs {
		margin-block: var(--s2);
	}
	.docs a.row {
		color: inherit;
		padding-block: 4px;
	}
	.letters textarea {
		width: 100%;
		font-family: inherit;
		line-height: 1.5;
	}
	.preview {
		width: 100%;
		height: 70vh;
		border: 0;
		border-radius: var(--radius-sm);
		background: #fff;
	}
</style>
