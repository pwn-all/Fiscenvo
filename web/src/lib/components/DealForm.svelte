<script lang="ts">
	// Create or edit a deal; a won deal can become a quote or a draft invoice. The server repeats every check.
	import { goto } from '$app/navigation';
	import { ApiError, del, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, canWrite, errorText, fieldErrors, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { CURRENCIES } from '#lib/types.ts';
	import { people, stageName, type CrmSettings, type Deal, type Member } from '#lib/crm.ts';
	import Field from './Field.svelte';
	import FxRate from './FxRate.svelte';
	import Icon from './Icon.svelte';
	import LinkedFiles from './LinkedFiles.svelte';
	import CustomFields from './CustomFields.svelte';

	let {
		cid,
		deal = null,
		settings,
		members,
		customers,
		customerId = '',
		onsaved,
		ondeleted
	}: {
		cid: string;
		deal?: Deal | null;
		settings: CrmSettings;
		members: Member[];
		customers: { id: string; name: string }[];
		customerId?: string;
		onsaved: (d: Deal) => void;
		ondeleted?: () => void;
	} = $props();

	const initial = () => {
		const s = deal ? $state.snapshot(deal) : null;
		return {
			updated_at: s?.updated_at,
			title: s?.title ?? '',
			customer_id: s ? (s.customer_id ?? '') : customerId,
			value: s?.value ?? '',
			currency: s?.currency ?? 'AED',
			stage: s?.stage ?? settings.stages.find((x) => x.kind === 'open')?.id ?? '',
			probability: s?.probability_override?.toString() ?? '',
			expected_close: s?.expected_close ?? '',
			owner_id: (s ? s.owner_id : app.me?.user.id) ?? '',
			notes: s?.notes ?? '',
			custom_fields: { ...(s?.custom_fields ?? {}) } as Record<string, unknown>
		};
	};
	const saved = initial();
	let original = $state(JSON.stringify(saved));
	let d = $state(saved);
	async function reload() {
		deal = await get<Deal>(`/api/companies/${cid}/crm/deals/${deal!.id}`);
		[d, error] = [initial(), ''];
		original = JSON.stringify(d);
	}
	// The server makes documents from the saved deal: an unsaved change would be priced at a rate for another currency.
	const edited = $derived(JSON.stringify(d) !== original);
	let rate = $state('');
	let busy = $state(false);
	let error = $state('');
	let errors = $state<Record<string, string>>({});
	const readonly = !canWrite();
	const stage = $derived(settings.stages.find((x) => x.id === d.stage));

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		const body = {
			...d,
			customer_id: d.customer_id || null,
			value: d.value.trim() || '0',
			probability: d.probability.trim() === '' ? null : Number(d.probability),
			expected_close: d.expected_close || null,
			owner_id: d.owner_id || null,
			notes: d.notes.trim() || null
		};
		busy = true;
		error = '';
		errors = {};
		try {
			onsaved(deal ? await put<Deal>(`/api/companies/${cid}/crm/deals/${deal.id}`, body) : await post<Deal>(`/api/companies/${cid}/crm/deals`, body));
		} catch (err) {
			if (deal && (await changedMeanwhile(err, reload))) return;
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	async function createDocument(kind: 'quote' | 'invoice', another = false) {
		if (!deal || busy || edited) return;
		busy = true;
		try {
			const res = await post<{ deal: Deal; document: { kind: string; id: string } }>(`/api/companies/${cid}/crm/deals/${deal.id}/document`, {
				kind,
				updated_at: d.updated_at,
				currency: d.currency,
				exchange_rate: d.currency !== 'AED' && rate.trim() ? rate.trim() : null,
				another
			});
			toast(t(kind === 'quote' ? 'crm.quote_created' : 'crm.invoice_created'));
			await goto(kind === 'quote' ? `/c/${cid}/quotes/${res.document.id}` : `/c/${cid}/invoices/${res.document.id}/edit`);
		} catch (err) {
			if (err instanceof ApiError && err.error === 'deal_invoiced') {
				busy = false;
				if (await ask({ title: t('crm.another_title'), body: t('crm.another_body'), confirm: t('crm.another') })) await createDocument(kind, true);
				return;
			}
			if (await changedMeanwhile(err, reload)) return;
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (!deal || !(await ask({ title: t('crm.delete_deal'), body: t('trash.confirm_body'), confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/crm/deals/${deal.id}`);
			toast(t('trash.moved'));
			ondeleted?.();
		} catch (err) {
			toastError(err);
		}
	}

	const nameOf = (id: string) => stageName(settings.stages.find((x) => x.id === id) ?? { id, name: id });
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	<fieldset class="stack plain" disabled={readonly}>
		<Field id="deal-title" label={t('crm.f_title')} bind:value={d.title} error={errors.title} maxlength={200} />
		<div class="grid c2">
			<Field
				id="deal-customer"
				label={t('crm.f_customer')}
				bind:value={d.customer_id}
				error={errors.customer_id}
				options={[{ value: '', label: t('crm.no_customer') }, ...customers.map((c) => ({ value: c.id, label: c.name }))]}
			/>
			<Field id="deal-stage" label={t('crm.f_stage')} bind:value={d.stage} error={errors.stage} options={settings.stages.map((x) => ({ value: x.id, label: stageName(x) }))} />
			<Field id="deal-value" label={t('crm.f_value')} bind:value={d.value} inputmode="decimal" dir="ltr" error={errors.value} />
			<Field id="deal-currency" label={t('crm.f_currency')} bind:value={d.currency} error={errors.currency} options={CURRENCIES.map((c) => ({ value: c, label: c }))} />
			<Field
				id="deal-probability"
				label={t('crm.f_probability')}
				bind:value={d.probability}
				inputmode="numeric"
				dir="ltr"
				optional
				hint={t('crm.f_probability_hint', { n: stage?.probability ?? 0 })}
				error={errors.probability}
			/>
			<Field id="deal-close" label={t('crm.f_expected_close')} type="date" bind:value={d.expected_close} optional error={errors.expected_close} />
			<Field
				id="deal-owner"
				label={t('crm.f_owner')}
				bind:value={d.owner_id}
				error={errors.owner_id}
				options={people(members, deal?.owner_id, deal?.owner_name)}
			/>
		</div>
		<Field id="deal-notes" label={t('crm.f_notes')} type="textarea" rows={2} bind:value={d.notes} optional error={errors.notes} />
	</fieldset>

	{#if deal}
		{#if canWrite() && level('sales') !== 'none' && deal.customer_id && deal.stage_kind === 'open'}
			<div class="row">
				<a class="btn sm" href="/c/{cid}/customers/{deal.customer_id}?tab=calls&goal={encodeURIComponent(deal.title)}"><Icon name="phone" size={16} />{t('call.from_deal')}</a>
			</div>
		{/if}
		{#if deal.stage_kind === 'won' && canWrite() && canWrite('sales') && deal.customer_id}
			<section class="won stack tight">
				{#if edited}
					<p class="small" role="status" dir="auto">{t('crm.save_first')}</p>
				{:else}
					<p class="small">{t('crm.won_hint')}</p>
					{#if d.currency !== 'AED'}
						<FxRate {cid} id="deal-rate" label={t('crm.exchange_rate')} currency={d.currency} bind:value={rate} error={errors.exchange_rate} />
					{/if}
					<div class="row">
						<button type="button" class="btn sm" disabled={busy} onclick={() => createDocument('quote')}><Icon name="clipboard" size={16} />{t('crm.create_quote')}</button>
						<button type="button" class="btn sm" disabled={busy} onclick={() => createDocument('invoice')}><Icon name="file" size={16} />{t('crm.create_invoice')}</button>
					</div>
				{/if}
			</section>
		{/if}
		{#if deal.quote_ids.length || deal.order_ids.length || deal.invoice_ids.length}
			<div class="stack tight">
				<span class="section-title">{t('crm.documents')}</span>
				<div class="row">
					{#each deal.quote_ids as id, i (id)}<a class="btn sm ghost" href="/c/{cid}/quotes/{id}">{t('crm.open_quote')} {i + 1}</a>{/each}
					{#each deal.order_ids as id, i (id)}<a class="btn sm ghost" href="/c/{cid}/orders/{id}">{t('crm.open_order')} {i + 1}</a>{/each}
					{#each deal.invoice_ids as id, i (id)}<a class="btn sm ghost" href="/c/{cid}/invoices/{id}">{t('crm.open_invoice')} {i + 1}</a>{/each}
				</div>
			</div>
		{/if}
		{#if deal.history.length}
			<details>
				<summary class="small">{t('crm.history')}</summary>
				<ol class="history small muted">
					{#each deal.history.toReversed() as h (h.at + h.stage)}
						<li>{t('crm.history_line', { stage: nameOf(h.stage), when: dateTime(h.at), by: h.by_name ?? '—' })}</li>
					{/each}
				</ol>
			</details>
		{/if}
	{/if}

	{#if !readonly}
		<CustomFields {cid} record="deal" bind:values={d.custom_fields} {errors} fresh={!deal} idp="dl-cf" />
		<div class="row between">
			{#if deal}<button type="button" class="btn ghost danger" onclick={remove}><Icon name="trash" size={16} />{t('trash.move')}</button>{:else}<span></span>{/if}
			<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
		</div>
	{/if}
	{#if deal}<p class="small muted">{tc('crm.kind', deal.stage_kind)} · {deal.probability}%</p>{/if}
</form>

{#if deal?.id}<div class="linked-files"><LinkedFiles {cid} kind="deal" id={deal.id} /></div>{/if}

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
	.won {
		padding: var(--s2);
		border-radius: var(--radius-sm);
		background: var(--ok-soft);
	}
	.history {
		margin: var(--s1) 0 0;
		padding-inline-start: var(--s3);
	}
</style>
