<script lang="ts">
	// One receipt of an expense claim: photographed and read on the device (or by the company's AI),
	// then checked by the claimant. The photo is uploaded with the receipt when it is saved.
	import { onDestroy, onMount } from 'svelte';
	import { ApiError, get, getBlob, post, put } from '#lib/api.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateIsRight } from '#lib/datecheck.ts';
	import { selfAssessedVatAed } from '#lib/calc.ts';
	import { today } from '#lib/format.ts';
	import { clean, isDate, isDecimal, length, optTrn } from '#lib/validators.ts';
	import { CURRENCIES, EXPENSE_CATEGORIES, type EmployeeBenefit } from '#lib/types.ts';
	import BenefitFields from './BenefitFields.svelte';
	import type { ProjectList } from '#lib/projects.ts';
	import { fromScan, VAT_DOCUMENTS, type Claim, type ClaimReceipt, type ReceiptInput } from '#lib/claims.ts';
	import { readReceipt, ReceiptError } from '#lib/receipts/reader.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import DimsPicker from './DimsPicker.svelte';
	import CountrySelect from './CountrySelect.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		claimId,
		receipt = null,
		aiEnabled = false,
		readOnly = false,
		onsaved,
		oncancel,
		ondelete
	}: {
		cid: string;
		claimId: string;
		receipt?: ClaimReceipt | null;
		aiEnabled?: boolean;
		readOnly?: boolean;
		onsaved: (c: Claim) => void;
		oncancel: () => void;
		ondelete?: () => void;
	} = $props();

	// Read once: the parent remounts the form per receipt.
	const initial = () => ({
		date: receipt?.date ?? today(),
		supplier_name: receipt?.supplier_name ?? '',
		supplier_trn: receipt?.supplier_trn ?? '',
		supplier_country: receipt?.supplier_country ?? 'AE',
		document_number: receipt?.document_number ?? '',
		category: receipt?.category ?? 'travel',
		currency: receipt?.currency ?? 'AED',
		exchange_rate: receipt?.exchange_rate ?? '',
		tax_exchange_rate: receipt?.tax_exchange_rate ?? '',
		amount: receipt?.amount ?? '',
		vat_amount: receipt?.vat_amount ?? '',
		treatment: receipt?.treatment ?? '',
		vat_document: receipt?.vat_document ?? 'none',
		project_id: receipt?.project_id ?? '',
		notes: receipt?.notes ?? ''
	});
	let x = $state(initial());
	// svelte-ignore state_referenced_locally
	let paidInCash = $state(receipt?.paid_in_cash ?? false);
	// svelte-ignore state_referenced_locally
	let benefit = $state<EmployeeBenefit>({ exception: 'none', ...(receipt?.employee_benefit ?? {}) });
	// svelte-ignore state_referenced_locally
	let dims = $state({ ...(receipt?.dims ?? {}) });
	let filled = $state<string[]>([]);
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);

	const MAX_BYTES = 5 * 1024 * 1024;
	const ACCEPT = ['image/png', 'image/jpeg', 'image/webp', 'application/pdf'];
	let pending = $state<{ dataUrl: string; name: string; type: string } | null>(null);
	let existingUrl = $state<string | null>(null);
	let fileError = $state('');
	let projects = $state<{ id: string; name: string; active: boolean }[]>([]);

	onMount(() => {
		get<ProjectList>(`/api/companies/${cid}/projects`).then(
			(r) => (projects = r.projects.map((p) => ({ id: p.id, name: p.name, active: p.status === 'active' }))),
			() => {} // optional
		);
		if (receipt?.has_file)
			getBlob(`/api/companies/${cid}/claims/${claimId}/receipts/${receipt.id}/file`).then(
				(b) => (existingUrl = URL.createObjectURL(b)),
				() => {} // the preview is optional
			);
	});
	onDestroy(() => existingUrl && URL.revokeObjectURL(existingUrl));

	function readFile(file: File): Promise<string> {
		return new Promise((resolve, reject) => {
			const r = new FileReader();
			r.onload = () => resolve(String(r.result));
			r.onerror = () => reject(r.error);
			r.readAsDataURL(file);
		});
	}
	async function take(input: HTMLInputElement) {
		fileError = '';
		const file = input.files?.[0];
		input.value = '';
		if (!file) return null;
		if (!ACCEPT.includes(file.type)) return (fileError = t('v.invalid_file')), null;
		if (file.size > MAX_BYTES) return (fileError = t('v.file_too_large')), null;
		return { file, picked: { dataUrl: await readFile(file), name: file.name, type: file.type } };
	}

	let scanning = $state(false);
	let stage = $state('');
	let pct = $state(0);
	let scanNote = $state('');
	// The TRN, number and currency live under "more": opened when a scan fills them.
	const moreAtStart = () => !!receipt && (!!receipt.supplier_trn || receipt.currency !== 'AED');
	let moreOpen = $state(moreAtStart());
	function apply(suggestion: Record<string, unknown>) {
		const s = fromScan(suggestion);
		x.treatment = s.treatment ?? '';
		for (const [k, v] of Object.entries(s)) if (v) (x as Record<string, string>)[k] = v;
		filled = Object.keys(s);
		if (s.supplier_trn || (s.currency && s.currency !== 'AED')) moreOpen = true;
	}
	async function scan(e: Event, cloud: boolean) {
		const got = await take(e.target as HTMLInputElement);
		if (!got) return;
		pending = got.picked;
		scanning = true;
		scanNote = '';
		try {
			if (cloud) {
				const r = await post<{ suggestion: Record<string, unknown> }>(`/api/companies/${cid}/claims/extract`, { file: got.picked.dataUrl });
				apply(r.suggestion);
				scanNote = t('exp.scan_done');
			} else {
				const r = await readReceipt(got.file, (s, ratio) => ((stage = s), (pct = Math.round(ratio * 100))));
				apply(r.suggestion);
				scanNote = r.engine === 'gemini-nano' ? t('rcpt.done_nano') : t('rcpt.done_ocr');
			}
		} catch (err) {
			if (err instanceof ReceiptError) scanNote = err.code === 'pdf_unsupported' ? t('rcpt.pdf_unsupported') : t('rcpt.failed');
			else scanNote = err instanceof ApiError ? errorText(err) : t('rcpt.failed');
		} finally {
			scanning = false;
			stage = '';
		}
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		errors = clean({
			date: isDate(x.date) ? null : 'invalid_date',
			supplier_name: length(x.supplier_name, 1, 200),
			supplier_trn: optTrn(x.supplier_trn.trim()),
			amount: isDecimal(x.amount, 2) && Number(x.amount) > 0 ? null : 'invalid_decimal',
			vat_amount: !!x.treatment || !x.vat_amount.trim() || (isDecimal(x.vat_amount, 2) && Number(x.vat_amount) <= Number(x.amount)) ? null : 'out_of_range',
			exchange_rate: x.currency !== 'AED' && !(isDecimal(x.exchange_rate, 6) && Number(x.exchange_rate) > 0) ? 'invalid_decimal' : null,
			tax_exchange_rate: taxRate && (x.treatment || x.tax_exchange_rate.trim()) && !(isDecimal(x.tax_exchange_rate, 6) && Number(x.tax_exchange_rate) > 0) ? 'invalid_decimal' : null,
			notes: length(x.notes, 0, 500, false)
		});
		if (Object.keys(errors).length) return;
		if (!(await dateIsRight(x.date, receipt?.date))) return;
		const opt = (v: string) => v.trim() || null;
		const body: ReceiptInput & { file?: string } = {
			...x,
			supplier_trn: opt(x.supplier_trn)?.toUpperCase() ?? null,
			document_number: opt(x.document_number),
			exchange_rate: x.currency === 'AED' ? null : x.exchange_rate.trim(),
			tax_exchange_rate: taxRate ? x.tax_exchange_rate.trim() || null : null,
			treatment: (x.treatment || null) as ReceiptInput['treatment'],
			vat_amount: x.treatment ? '0' : x.vat_amount.trim() || '0',
			vat_document: x.vat_document as ReceiptInput['vat_document'],
			project_id: x.project_id || null,
			notes: opt(x.notes),
			employee_benefit: x.category === 'employee_benefits' ? benefit : null,
			paid_in_cash: paidInCash,
			dims,
			...(pending ? { file: pending.dataUrl } : {})
		};
		busy = true;
		error = '';
		try {
			const path = `/api/companies/${cid}/claims/${claimId}/receipts`;
			onsaved(receipt ? await put<Claim>(`${path}/${receipt.id}`, body) : await post<Claim>(path, body));
		} catch (err) {
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	const treatments = $derived((['', 'reverse_charge', 'import_goods'] as const).map((value) => ({ value, label: t(`ecl.treatment.${value || 'receipt'}`) })));
	const docs = $derived(x.treatment ? [
		{ value: 'full', label: t(x.treatment === 'import_goods' ? 'ecl.evidence.import_goods' : 'ecl.evidence.full'), hint: t('ecl.evidence.hint') },
		{ value: 'none', label: t('ecl.evidence.none') }
	] : VAT_DOCUMENTS.map((d) => ({ value: d, label: t(`ecl.doc.${d}`), hint: t(`ecl.doc.${d}_hint`) })));
	function chooseTreatment(value: string) {
		if (x.treatment === value) return;
		x.treatment = value;
		x.vat_document = 'none';
		if (value) moreOpen = true;
	}
	// An advance to a supplier is no expense an employee paid.
	const categories = $derived(EXPENSE_CATEGORIES.filter((c) => c !== 'supplier_advance').map((c) => ({ value: c, label: tc('cat', c) })));
	const currencies = CURRENCIES.map((c) => ({ value: c, label: c }));
	const hl = (k: string) => filled.includes(k);
	// Only a full tax invoice in another currency states an AED tax at its own rate (Art. 59(1)(k)).
	const taxRate = $derived(x.currency !== 'AED' && (!!x.treatment || x.vat_document === 'full'));
	const preview = $derived(pending?.type.startsWith('image/') ? pending.dataUrl : receipt?.file_type?.startsWith('image/') ? existingUrl : null);
</script>

<form class="stack loose" onsubmit={save} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	{#if !readOnly}
		<div class="card soft stack tight">
			<div class="row wrap">
				<label class="btn primary">
					<Icon name="camera" size={18} />{scanning && stage ? t('rcpt.scanning') : t('rcpt.scan')}
					<input class="sr-only" type="file" accept="image/*" capture="environment" onchange={(e) => scan(e, false)} disabled={scanning} />
				</label>
				{#if aiEnabled}
					<label class="btn">
						<Icon name="search" size={18} />{t('rcpt.scan_cloud')}
						<input class="sr-only" type="file" accept={ACCEPT.join(',')} onchange={(e) => scan(e, true)} disabled={scanning} />
					</label>
				{/if}
			</div>
			{#if scanning}
				<progress max="100" value={stage === 'reading' ? pct : undefined} aria-label={t('rcpt.scanning')}></progress>
			{/if}
			<p class="small muted" aria-live="polite">{scanNote || t('rcpt.privacy')}{#if aiEnabled && !scanNote}{' '}{t('rcpt.cloud_privacy')}{/if}</p>
		</div>
	{/if}

	<fieldset class="stack loose" disabled={readOnly}>
		<div class="grid c2">
			<div class:ai={hl('supplier_name')}><Field id="rc-merchant" field="supplier_name" label={t('ecl.r.merchant')} bind:value={x.supplier_name} error={errors.supplier_name} /></div>
			<div class:ai={hl('date')}><Field id="rc-date" label={t('ecl.r.date')} type="date" bind:value={x.date} error={errors.date} /></div>
			<div class="span2" class:ai={hl('treatment')}>
				<Picker id="rc-treatment" label={t('ecl.treatment')} value={x.treatment} options={treatments} onchange={chooseTreatment} error={errors.treatment} disabled={readOnly} />
			</div>
			<div class:ai={hl('amount')}><Field id="rc-amount" label={t('ecl.r.amount')} bind:value={x.amount} inputmode="decimal" dir="ltr" error={errors.amount} /></div>
			{#if x.treatment}
				<div class="small muted" dir="auto">
					{t('ecl.self_vat', { vat: selfAssessedVatAed(x.amount, x.currency === 'AED' ? '1' : x.tax_exchange_rate) || '—', cur: 'AED' })}
					{#if x.treatment === 'import_goods'}{t('ecl.goods_hint')}{/if}
				</div>
			{:else}
				<div class:ai={hl('vat_amount')}><Field id="rc-vat" label={t('ecl.r.vat')} bind:value={x.vat_amount} inputmode="decimal" dir="ltr" hint={t('ecl.r.vat_hint')} error={errors.vat_amount} /></div>
			{/if}
			<div class="span2" class:ai={hl('vat_document')}>
				<Picker id="rc-doc" label={t('ecl.r.document')} bind:value={x.vat_document} options={docs} disabled={readOnly} error={errors.vat_document} />
			</div>
			<div class:ai={hl('category')}><Field id="rc-category" label={t('ecl.r.category')} bind:value={x.category} options={categories} error={errors.category} /></div>
			{#if projects.length || x.project_id}
				<Field
					id="rc-project"
					label={t('ecl.r.project')}
					bind:value={x.project_id}
					options={[{ value: '', label: t('pj.none') }, ...projects.filter((p) => p.active || p.id === x.project_id).map((p) => ({ value: p.id, label: p.name }))]}
				/>
			{/if}
			<DimsPicker {cid} id="rc-dims" bind:value={dims} disabled={readOnly} error={errors.dims} />
			<div class="span2" class:ai={hl('notes')}><Field id="rc-notes" label={t('ecl.r.notes')} bind:value={x.notes} optional error={errors.notes} /></div>
			<div class="span2 stack tight">
				<label class="check"><input type="checkbox" bind:checked={paidInCash} disabled={readOnly} /><span>{t('cash.paid_in_cash')}</span></label>
				<span class="hint">{t('cash.receipt_hint')}</span>
			</div>
			{#if x.category === 'employee_benefits'}<div class="span2"><BenefitFields id="rc-benefit" bind:value={benefit} disabled={readOnly} /></div>{/if}
		</div>
		<details class="more" bind:open={moreOpen}>
			<summary>{t('ecl.r.trn')}, {t('ecl.r.number').toLowerCase()}, {t('ecl.r.currency').toLowerCase()}</summary>
			<div class="grid c2">
				<div class:ai={hl('supplier_trn')}>
					<Field id="rc-trn" label={t('ecl.r.trn')} bind:value={x.supplier_trn} optional inputmode="numeric" maxlength={15} dir="ltr" hint={t('ecl.r.trn_hint')} error={errors.supplier_trn} />
				</div>
				<div class:ai={hl('document_number')}><Field id="rc-number" label={t('ecl.r.number')} bind:value={x.document_number} optional dir="ltr" error={errors.document_number} /></div>
				<div class:ai={hl('supplier_country')}><CountrySelect id="rc-country" label={t('ecl.r.country')} bind:value={x.supplier_country} error={errors.supplier_country} /></div>
				<div class:ai={hl('currency')}><Field id="rc-currency" label={t('ecl.r.currency')} bind:value={x.currency} options={currencies} /></div>
				{#if x.currency !== 'AED'}
					<Field id="rc-rate" label={t('ecl.r.rate')} bind:value={x.exchange_rate} inputmode="decimal" dir="ltr" hint={t('ecl.r.rate_hint', { cur: x.currency })} error={errors.exchange_rate} />
					{#if taxRate}
						<Field id="rc-tax-rate" label={t(x.treatment ? 'ecl.tax_rate' : 'ecl.r.tax_rate')} bind:value={x.tax_exchange_rate} optional={!x.treatment} inputmode="decimal" dir="ltr" hint={x.treatment ? undefined : t('ecl.r.tax_rate_hint')} error={errors.tax_exchange_rate} />
					{/if}
				{/if}
			</div>
		</details>

		<div class="row attach">
			{#if preview}<img class="thumb" src={preview} alt={t('ecl.photo')} />{:else if pending || receipt?.has_file}<Icon name="file" size={28} />{/if}
			{#if pending}
				<span class="small">{t('exp.pending_file', { name: pending.name })}</span>
			{:else if existingUrl}
				<a class="small" href={existingUrl} target="_blank" rel="noopener">{t('ecl.open_photo')}</a>
			{/if}
			{#if !readOnly}
				<label class="btn sm">
					<Icon name="plus" size={16} />{pending || receipt?.has_file ? t('exp.replace') : t('exp.attach')}
					<input
						class="sr-only"
						type="file"
						accept={ACCEPT.join(',')}
						onchange={async (e) => {
							const got = await take(e.currentTarget);
							if (got) pending = got.picked;
						}}
					/>
				</label>
			{/if}
		</div>
		{#if fileError}<span class="err" role="alert">{fileError}</span>{/if}
	</fieldset>

	<div class="row between">
		{#if ondelete && !readOnly}<button type="button" class="btn ghost danger" onclick={ondelete}><Icon name="trash" size={18} />{t('ecl.remove_receipt')}</button>{:else}<span></span>{/if}
		<div class="row">
			<button type="button" class="btn" onclick={oncancel}>{readOnly ? t('common.close') : t('common.cancel')}</button>
			{#if !readOnly}<button type="submit" class="btn primary" disabled={busy || scanning}>{busy ? t('common.loading') : t('common.save')}</button>{/if}
		</div>
	</div>
</form>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
		min-width: 0;
	}
	.soft {
		background: var(--accent-soft);
		border-color: transparent;
	}
	.span2 {
		grid-column: 1 / -1;
	}
	.ai :global(input),
	.ai :global(select),
	.ai :global(button) {
		background: var(--accent-soft);
		border-color: var(--accent);
	}
	.thumb {
		width: 56px;
		height: 56px;
		object-fit: cover;
		border-radius: 8px;
		border: 1px solid var(--border);
	}
	.attach {
		gap: var(--s1) var(--s2);
	}
	label.btn {
		cursor: pointer;
	}
	.more summary {
		cursor: pointer;
		font-weight: 500;
		padding-block: 6px;
	}
	.more[open] summary {
		margin-block-end: var(--s1);
	}
</style>
