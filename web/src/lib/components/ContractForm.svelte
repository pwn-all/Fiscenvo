<script lang="ts">
	// Upload a contract (no `contract`), or check and edit its terms and links. AI reading only suggests terms;
	// nothing is stored as confirmed until a person saves. The server repeats every check.
	import { onMount, untrack } from 'svelte';
	import { del, get, getBlob, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { CURRENCIES, type AiSettings, type Expense, type InvoiceSummary } from '#lib/types.ts';
	import { dataUrl, type Contract } from '#lib/crm.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import LinkedFiles from './LinkedFiles.svelte';

	let {
		cid,
		contract = null,
		customers,
		customerId = '',
		onsaved,
		ondeleted
	}: {
		cid: string;
		contract?: Contract | null;
		customers: { id: string; name: string }[];
		customerId?: string;
		onsaved: (c: Contract) => void;
		ondeleted?: () => void;
	} = $props();

	const MAX_BYTES = 5 * 1024 * 1024;
	const initial = () => {
		const s = contract ? $state.snapshot(contract) : null;
		return {
			title: s?.title ?? '',
			party: s?.party ?? 'customer',
			customer_id: s ? (s.customer_id ?? '') : customerId,
			supplier_name: s?.supplier_name ?? '',
			parties: s?.parties ?? '',
			subject: s?.subject ?? '',
			value: s?.value ?? '',
			currency: s?.currency ?? 'AED',
			start_date: s?.start_date ?? '',
			end_date: s?.end_date ?? '',
			renewal: s?.renewal ?? 'none',
			notice_days: s?.notice_days?.toString() ?? '',
			status: s?.status ?? 'active',
			invoice_ids: s?.invoice_ids ?? [],
			expense_ids: s?.expense_ids ?? []
		};
	};
	let d = $state(initial());
	let version = untrack(() => contract?.updated_at);
	async function reload() {
		contract = await get<Contract>(`/api/companies/${cid}/contracts/${contract!.id}`);
		[d, version, error] = [initial(), contract.updated_at, ''];
	}
	let file = $state<File | null>(null);
	let busy = $state(false);
	let reading = $state(false);
	let error = $state('');
	let errors = $state<Record<string, string>>({});
	let invoices = $state<InvoiceSummary[]>([]);
	let expenses = $state<Expense[]>([]);
	let pick = $state('');
	let aiReady = $state(false);
	const readonly = !canWrite();
	const suggestion = $derived(contract?.suggestion ?? null);

	onMount(async () => {
		if (!contract) return;
		get<AiSettings>(`/api/companies/${cid}/ai`).then((s) => (aiReady = s.ai_enabled && s.provider !== 'none'), () => {});
		try {
			if (contract.party === 'customer') invoices = (await get<InvoiceSummary[]>(`/api/companies/${cid}/invoices?kind=invoice`)).filter((i) => i.status === 'issued');
			else expenses = await get<Expense[]>(`/api/companies/${cid}/expenses`);
		} catch {
			/* links stay editable by id only */
		}
	});

	const invoiceLabel = (i: InvoiceSummary) => `${i.number ?? ''} · ${date(i.issue_date)} · ${money(i.total, i.currency)}`;
	const expenseLabel = (x: Expense) => `${date(x.date)} · ${x.supplier_name} · ${money(x.totals.total_aed)}`;
	const linkable = $derived(
		d.party === 'customer'
			? invoices.filter((i) => i.customer_id === d.customer_id && !d.invoice_ids.includes(i.id)).map((i) => ({ value: i.id, label: invoiceLabel(i) }))
			: expenses.filter((x) => !d.expense_ids.includes(x.id)).map((x) => ({ value: x.id, label: expenseLabel(x) }))
	);

	function addLink() {
		if (!pick) return;
		if (d.party === 'customer') d.invoice_ids.push(pick);
		else d.expense_ids.push(pick);
		pick = '';
	}

	function terms() {
		const opt = (s: string) => s.trim() || null;
		return {
			title: d.title.trim(),
			party: d.party,
			customer_id: d.party === 'customer' ? d.customer_id || null : null,
			supplier_name: d.party === 'supplier' ? opt(d.supplier_name) : null,
			parties: opt(d.parties),
			subject: opt(d.subject),
			value: opt(d.value),
			currency: opt(d.currency),
			start_date: opt(d.start_date),
			end_date: opt(d.end_date),
			renewal: d.renewal,
			notice_days: d.notice_days.trim() === '' ? null : Number(d.notice_days),
			status: d.status,
			invoice_ids: d.party === 'customer' ? d.invoice_ids : [],
			expense_ids: d.party === 'supplier' ? d.expense_ids : []
		};
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		error = '';
		errors = {};
		busy = true;
		try {
			if (contract) {
				onsaved(await put<Contract>(`/api/companies/${cid}/contracts/${contract.id}`, { ...terms(), updated_at: version }));
				toast(t('ctr.saved'));
			} else {
				if (!file) {
					errors = { file: 'required' };
					return;
				}
				if (file.size > MAX_BYTES) {
					errors = { file: 'file_too_large' };
					return;
				}
				const body = { ...terms(), title: d.title.trim() || null, file: await dataUrl(file), filename: file.name };
				onsaved(await post<Contract>(`/api/companies/${cid}/contracts`, body));
				toast(t('ctr.uploaded'));
			}
		} catch (err) {
			if (contract && (await changedMeanwhile(err, reload))) return;
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	async function readWithAi() {
		if (!contract) return;
		reading = true;
		error = '';
		try {
			onsaved(await post<Contract>(`/api/companies/${cid}/contracts/${contract.id}/read`));
		} catch (err) {
			error = errorText(err);
		} finally {
			reading = false;
		}
	}

	function useSuggestion() {
		const s = suggestion;
		if (!s) return;
		if (s.title) d.title = s.title;
		if (s.parties) d.parties = s.parties;
		if (s.subject) d.subject = s.subject;
		if (s.value) d.value = String(s.value);
		if (s.currency) d.currency = s.currency;
		if (s.start_date) d.start_date = s.start_date;
		if (s.end_date) d.end_date = s.end_date;
		if (s.renewal) d.renewal = s.renewal;
		if (s.notice_days != null) d.notice_days = String(s.notice_days);
	}

	async function openFile() {
		if (!contract) return;
		// Opened before the await so popup blockers allow it.
		const w = window.open('', '_blank');
		try {
			const url = URL.createObjectURL(await getBlob(`/api/companies/${cid}/contracts/${contract.id}/file`));
			if (w) w.location.href = url;
			setTimeout(() => URL.revokeObjectURL(url), 60_000);
		} catch (err) {
			w?.close();
			toastError(err);
		}
	}

	async function remove() {
		if (!contract || !(await ask({ title: t('ctr.delete'), body: t('trash.confirm_body'), confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/contracts/${contract.id}`);
			toast(t('trash.moved'));
			ondeleted?.();
		} catch (err) {
			toastError(err);
		}
	}

	const linkedName = (id: string) =>
		d.party === 'customer'
			? (invoices.find((i) => i.id === id)?.number ?? id.slice(0, 8))
			: (expenses.find((x) => x.id === id) ? expenseLabel(expenses.find((x) => x.id === id)!) : id.slice(0, 8));
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	{#if contract}
		<div class="row between">
			<span class="small muted">{contract.filename} · {contract.uploaded_by}</span>
			<div class="row">
				<button type="button" class="btn sm" onclick={openFile}><Icon name="file" size={16} />{t('ctr.open_file')}</button>
				{#if canWrite() && aiReady}
					<button type="button" class="btn sm" onclick={readWithAi} disabled={reading}><Icon name="chat" size={16} />{reading ? t('ctr.reading') : t('ctr.read_ai')}</button>
				{/if}
			</div>
		</div>
		{#if suggestion}
			<section class="suggestion stack tight" aria-live="polite">
				<p class="small strong">{t('ctr.suggestion')}</p>
				<dl class="small">
					{#if suggestion.title}<dt>{t('ctr.title')}</dt><dd>{suggestion.title}</dd>{/if}
					{#if suggestion.parties}<dt>{t('ctr.parties')}</dt><dd>{suggestion.parties}</dd>{/if}
					{#if suggestion.subject}<dt>{t('ctr.subject')}</dt><dd>{suggestion.subject}</dd>{/if}
					{#if suggestion.value}<dt>{t('ctr.value')}</dt><dd>{money(String(suggestion.value), suggestion.currency ?? 'AED')}</dd>{/if}
					{#if suggestion.start_date}<dt>{t('ctr.start')}</dt><dd>{date(suggestion.start_date)}</dd>{/if}
					{#if suggestion.end_date}<dt>{t('ctr.end')}</dt><dd>{date(suggestion.end_date)}</dd>{/if}
					{#if suggestion.renewal}<dt>{t('ctr.renewal')}</dt><dd>{tc('ctr.renewal', suggestion.renewal)}</dd>{/if}
					{#if suggestion.notice_days != null}<dt>{t('ctr.notice_days')}</dt><dd>{suggestion.notice_days}</dd>{/if}
				</dl>
				{#if suggestion.confidence}<p class="small muted">{t('ctr.confidence', { c: tc('conf', suggestion.confidence) })}</p>{/if}
				{#if suggestion.notes}<p class="small">{suggestion.notes}</p>{/if}
				{#if canWrite()}<div><button type="button" class="btn sm" onclick={useSuggestion}><Icon name="check" size={16} />{t('ctr.use_suggestion')}</button></div>{/if}
			</section>
		{/if}
	{:else}
		<div class="field">
			<label for="ctr-file">{t('ctr.file')}</label>
			<input
				id="ctr-file"
				type="file"
				accept="application/pdf,image/png,image/jpeg,image/webp"
				aria-invalid={!!errors.file}
				aria-describedby="ctr-file-hint"
				onchange={(e) => (file = e.currentTarget.files?.[0] ?? null)}
			/>
			{#if errors.file}<span class="err" role="alert">{tc('v', errors.file)}</span>{:else}<span class="hint" id="ctr-file-hint">{t('ctr.upload_hint')}</span>{/if}
		</div>
	{/if}

	<fieldset class="stack plain" disabled={readonly}>
		<div class="grid c2">
			<Field id="ctr-title" label={t('ctr.title')} bind:value={d.title} optional={!contract} placeholder={file?.name ?? ''} error={errors.title} maxlength={200} />
			<Field
				id="ctr-party"
				label={t('ctr.party')}
				bind:value={d.party}
				error={errors.party}
				options={[
					{ value: 'customer', label: t('ctr.party.customer') },
					{ value: 'supplier', label: t('ctr.party.supplier') }
				]}
			/>
			{#if d.party === 'customer'}
				<Field
					id="ctr-customer"
					label={t('ctr.party.customer')}
					bind:value={d.customer_id}
					error={errors.customer_id}
					placeholder={t('common.select')}
					options={customers.map((c) => ({ value: c.id, label: c.name }))}
				/>
			{:else}
				<Field id="ctr-supplier" label={t('ctr.supplier_name')} bind:value={d.supplier_name} error={errors.supplier_name} maxlength={200} />
			{/if}
			{#if contract}
				<Field id="ctr-status" label={t('ctr.status')} bind:value={d.status} options={['active', 'terminated'].map((s) => ({ value: s, label: tc('ctr.status', s) }))} />
			{/if}
		</div>
		{#if contract}
			<Field id="ctr-parties" label={t('ctr.parties')} bind:value={d.parties} optional error={errors.parties} />
			<Field id="ctr-subject" label={t('ctr.subject')} type="textarea" rows={2} bind:value={d.subject} optional error={errors.subject} />
			<div class="grid c2">
				<Field id="ctr-value" label={t('ctr.value')} bind:value={d.value} inputmode="decimal" dir="ltr" optional error={errors.value} />
				<Field id="ctr-currency" label={t('crm.f_currency')} bind:value={d.currency} error={errors.currency} options={CURRENCIES.map((c) => ({ value: c, label: c }))} />
				<Field id="ctr-start" label={t('ctr.start')} type="date" bind:value={d.start_date} optional error={errors.start_date} />
				<Field id="ctr-end" label={t('ctr.end')} type="date" bind:value={d.end_date} optional error={errors.end_date} />
				<Field id="ctr-renewal" label={t('ctr.renewal')} bind:value={d.renewal} options={['none', 'auto', 'manual'].map((r) => ({ value: r, label: tc('ctr.renewal', r) }))} />
				<Field id="ctr-notice" label={t('ctr.notice_days')} bind:value={d.notice_days} inputmode="numeric" dir="ltr" optional hint={t('ctr.notice_hint')} error={errors.notice_days} />
			</div>

			<div class="stack tight">
				<span class="section-title">{d.party === 'customer' ? t('ctr.linked_invoices') : t('ctr.linked_expenses')}</span>
				{#if errors.invoice_ids || errors.expense_ids}<span class="err" role="alert">{tc('v', errors.invoice_ids ?? errors.expense_ids)}</span>{/if}
				{#if (d.party === 'customer' ? d.invoice_ids : d.expense_ids).length}
					<ul class="links">
						{#each d.party === 'customer' ? d.invoice_ids : d.expense_ids as id, i (id)}
							<li class="row between">
								{#if d.party === 'customer'}<a href="/c/{cid}/invoices/{id}">{linkedName(id)}</a>{:else}<span>{linkedName(id)}</span>{/if}
								{#if !readonly}
									<button
										type="button"
										class="btn ghost icon sm"
										aria-label={t('ctr.unlink', { name: linkedName(id) })}
										onclick={() => (d.party === 'customer' ? d.invoice_ids.splice(i, 1) : d.expense_ids.splice(i, 1))}><Icon name="x" size={16} /></button
									>
								{/if}
							</li>
						{/each}
					</ul>
				{:else}
					<p class="small muted">{t('ctr.nothing_linked')}</p>
				{/if}
				{#if !readonly && linkable.length}
					<Field id="ctr-link" label={t('ctr.link')} bind:value={pick} placeholder={t('common.select')} options={linkable} oninput={addLink} />
				{/if}
			</div>
		{/if}
	</fieldset>

	{#if !readonly}
		<div class="row between">
			{#if contract}<button type="button" class="btn ghost danger" onclick={remove}><Icon name="trash" size={16} />{t('trash.move')}</button>{:else}<span></span>{/if}
			<button class="btn primary" type="submit" disabled={busy}>{contract ? t('common.save') : t('ctr.upload')}</button>
		</div>
	{/if}
</form>

{#if contract?.id}<div class="linked-files"><LinkedFiles {cid} kind="contract" id={contract.id} /></div>{/if}

<style>
	.linked-files {
		margin-block-start: var(--s2);
	}
	.plain {
		border: 0;
		padding: 0;
		margin: 0;
		min-width: 0;
	}
	.suggestion {
		padding: var(--s2);
		border-radius: var(--radius-sm);
		background: var(--accent-soft);
	}
	dl {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 4px var(--s2);
		margin: 0;
	}
	dt {
		color: var(--muted, inherit);
		opacity: 0.75;
	}
	dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	.links {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.links li {
		padding-block: 4px;
		border-bottom: 1px solid var(--border);
	}
</style>
