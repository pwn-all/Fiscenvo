<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { del, get, post, seen } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, today } from '#lib/format.ts';
	import { decimalInput } from '#lib/calc.ts';
	import type { Recurring } from '#lib/sales.ts';
	import { resumeIsRight } from '#lib/schedules.ts';
	import Icon from '#lib/components/Icon.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import History from '#lib/components/History.svelte';

	const cid = $derived(page.params.cid!);
	const id = $derived(page.params.id!);
	const base = $derived(`/api/companies/${cid}/recurring/${id}`);
	let r = $state<Recurring | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);

	$effect(() => {
		const path = base;
		untrack(async () => {
			r = null;
			try {
				r = await get<Recurring>(path);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	const reload = async () => {
		changeOpen = cancelOpen = false;
		r = await get<Recurring>(base);
	};

	async function pause(paused: boolean) {
		const updated_at = r?.updated_at;
		if (!paused && r && !(await resumeIsRight(r, !r.auto_issue ? 'draft' : r.auto_send ? 'send' : 'issue'))) return;
		busy = 'pause';
		try {
			r = await post<Recurring>(`${base}/pause`, { paused, updated_at });
		} catch (e) {
			if (await changedMeanwhile(e, reload)) return;
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function remove() {
		const ok = await ask({ title: t('rec.delete_title'), body: t('rec.delete_body'), confirm: t('common.delete'), danger: true });
		if (!ok) return;
		busy = 'delete';
		try {
			await del(`${base}${seen(r)}`);
			toast(t('rec.deleted'));
			await goto(`/c/${cid}/recurring`);
		} catch (e) {
			if (await changedMeanwhile(e, reload)) return;
			toastError(e);
		} finally {
			busy = null;
		}
	}

	// --- Subscriptions: a change of plan (prorated if asked) or a cancellation (docs/SALES.md "Subscriptions") -----
	let changeOpen = $state(false);
	let ch = $state({ plan: '', prices: [] as string[], date: today(), prorate: true, reason: '' });
	let chErrors = $state<Record<string, string>>({});
	let changeError = $state('');
	function openChange() {
		if (!r) return;
		ch = { plan: r.subscription?.plan ?? '', prices: r.template.lines.map((l) => l.unit_price), date: today(), prorate: true, reason: '' };
		changeError = '';
		chErrors = {};
		changeOpen = true;
	}
	async function change(e: SubmitEvent) {
		e.preventDefault();
		if (!r) return;
		busy = 'change';
		try {
			const lines = r.template.lines.map((l, i) => ({ ...l, unit_price: decimalInput(ch.prices[i] ?? l.unit_price).trim() }));
			const out = await post<Recurring & { prorated_document_id?: string | null; prorated_credit_id?: string | null }>(`${base}/change`, {
				lines,
				plan: ch.plan.trim() || undefined,
				date: ch.date,
				prorate: ch.prorate,
				reason: ch.reason.trim() || undefined,
				updated_at: r.updated_at
			});
			changeOpen = false;
			if (out.prorated_credit_id) {
				r = out;
				toast(t('sub.two_drafts'));
				return;
			}
			if (out.prorated_document_id) {
				toast(t('sub.prorated_toast'));
				await goto(`/c/${cid}/invoices/${out.prorated_document_id}`);
				return;
			}
			r = out;
			toast(t('sub.changed_toast'));
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			chErrors = fieldErrors(err);
			changeError = Object.keys(chErrors).length ? '' : errorText(err);
		} finally {
			busy = null;
		}
	}
	let cancelOpen = $state(false);
	let cn = $state({ date: today(), reason: '' });
	async function cancelSub(e: SubmitEvent) {
		e.preventDefault();
		busy = 'cancel';
		try {
			r = await post<Recurring>(`${base}/cancel`, { date: cn.date, reason: cn.reason.trim() || undefined, updated_at: r?.updated_at });
			cancelOpen = false;
			toast(t('sub.cancelled_toast'));
		} catch (err) {
			if (await changedMeanwhile(err, reload)) return;
			toastError(err);
		} finally {
			busy = null;
		}
	}

	const repeats = $derived(r ? tc('recf', r.frequency) + (r.interval > 1 ? ` · ${t('rec.every_n', { n: r.interval })}` : '') : '');
	const phase = $derived(!r ? '' : r.last_error ? 'attention' : r.paused ? 'paused' : r.next_run ? 'active' : 'ended');
	const stateClass: Record<string, string> = { attention: 'danger', paused: 'warn', active: 'ok', ended: '' };
	const stateKey: Record<string, 'rec.attention' | 'rec.paused' | 'rec.active' | 'rec.ended'> = {
		attention: 'rec.attention',
		paused: 'rec.paused',
		active: 'rec.active',
		ended: 'rec.ended'
	};
</script>

<svelte:head><title>{r?.name ?? t('rec.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	{#if error}
		<div class="alert danger" role="alert">{error}</div>
	{:else if !r}
		<div class="stack"><div class="skeleton" style="height: 40px; width: 40%"></div><div class="skeleton" style="height: 320px"></div></div>
	{:else}
		<div class="page-head">
			<div class="stack tight">
				<a href="/c/{cid}/recurring" class="small"><span class="back-arrow">←</span> {t('rec.title')}</a>
				<div class="row">
					<h1>{r.name}</h1>
					<span class="badge {stateClass[phase]}">{t(stateKey[phase])}</span>
				</div>
				<p class="muted small">{r.customer_name} · {money(r.total, r.currency)} · {repeats}</p>
			</div>
			{#if canWrite()}
				<div class="row">
					{#if r.subscription && !r.subscription.cancelled_on && (!r.ends || r.ends > today())}
						<button class="btn" onclick={openChange} disabled={!!busy}>{t('sub.change')}</button>
						<button class="btn ghost" onclick={() => ((cn = { date: today(), reason: '' }), (cancelOpen = true))} disabled={!!busy}>{t('sub.cancel')}</button>
					{/if}
					<button class="btn danger ghost" onclick={remove} disabled={!!busy}><Icon name="trash" size={18} />{t('rec.delete')}</button>
					<a class="btn" href="/c/{cid}/recurring/{r.id}/edit"><Icon name="edit" size={18} />{t('common.edit')}</a>
					{#if r.paused}
						<button class="btn primary" onclick={() => pause(false)} disabled={!!busy}>{t('rec.resume')}</button>
					{:else if r.next_run}
						<button class="btn" onclick={() => pause(true)} disabled={!!busy}>{t('rec.pause')}</button>
					{/if}
				</div>
			{/if}
		</div>

		{#if r.last_error}<div class="alert danger" role="alert" style="margin-block-end: 16px">{r.last_error}</div>{/if}

		{#if r.subscription}
			<section class="card stack tight sub">
				<div class="row between wrap">
					<h2>{r.subscription.plan}</h2>
					<span class="row">
						<span class="badge info">{t('sub.mrr', { amount: money(r.mrr ?? '0') })}</span>
						{#if r.ends}<span class="badge warn">{t('sub.ends', { date: date(r.ends) })}</span>{/if}
					</span>
				</div>
				<ul class="log">
					{#each r.subscription.changes ?? [] as c, i (i)}
						<li class="row between wrap">
							<span class="small">{[date(c.date), c.reason].filter(Boolean).join(' · ')}</span>
							<span class="row tight wrap">
								<span class="num small">{money(c.mrr)}</span>
								{#if c.document_id}<a class="small" href="/c/{cid}/invoices/{c.document_id}">{c.credit_id ? t('cr.invoice') : t('sub.prorated')}</a>{/if}
								{#each [c.credit_id, ...(c.more_credits ?? [])].filter(Boolean) as credit (credit)}<a class="small" href="/c/{cid}/invoices/{credit}">{t('p.credit_note')}</a>{/each}
							</span>
						</li>
					{/each}
				</ul>
				<a class="small" href="/c/{cid}/reports/subscriptions">{t('sub.report_link')}</a>
			</section>
		{/if}

		<div class="grid c2">
			<section class="card stack tight">
				<h2>{t('rec.schedule')}</h2>
				<dl class="kv small">
					<dt>{t('rec.frequency')}</dt><dd>{repeats}</dd>
					<dt>{t('rec.start')}</dt><dd>{date(r.start_date)}</dd>
					{#if r.end_date}<dt>{t('rec.end')}</dt><dd>{date(r.end_date)}</dd>{/if}
					{#if r.max_runs}<dt>{t('rec.max_runs')}</dt><dd>{r.max_runs}</dd>{/if}
					<dt>{t('rec.auto_issue')}</dt><dd>{r.auto_issue ? '✓' : '—'}</dd>
					<dt>{t('rec.auto_send')}</dt><dd>{r.auto_send ? '✓' : '—'}{#if r.auto_send && r.send_to.length}{' · '}<span class="mono">{r.send_to.join(', ')}</span>{/if}</dd>
				</dl>
				<h3 class="sub">{t('rec.upcoming')}</h3>
				{#if r.upcoming.length && !r.paused}
					<ul class="dates">{#each r.upcoming as d (d)}<li class="badge">{date(d)}</li>{/each}</ul>
				{:else}
					<p class="small muted">—</p>
				{/if}
			</section>

			<section class="card flush">
				<div class="pad"><h2>{t('rec.history')}</h2></div>
				{#if r.history.length}
					<ul class="list">
						{#each r.history as h}
							<li>
								{#if h.invoice_id}
									<a class="list-item" href="/c/{cid}/invoices/{h.invoice_id}">
										<span class="grow stack tight">
											<span class="strong mono">{h.number ?? t('inv.draft_number')}</span>
											<span class="small muted">{date(h.run_date)} · {dateTime(h.created_at)}</span>
										</span>
										{#if h.status}<span class="badge {h.status === 'issued' ? 'ok' : ''}">{tc('status', h.status)}</span>{/if}
										<Icon name="chevron" size={18} />
									</a>
								{:else}
									<div class="list-item"><span class="small muted">{date(h.run_date)}</span></div>
								{/if}
							</li>
						{/each}
					</ul>
				{:else}
					<p class="small muted pad">{t('rec.no_history')}</p>
				{/if}
			</section>
		</div>
		<History {cid} kind="recurring" {id} />
		<Modal bind:open={changeOpen} title={t('sub.change_title')}>
			<form class="stack" onsubmit={change} novalidate>
				<p class="small muted">{t('sub.change_intro')}</p>
				<Field id="sub-plan" label={t('sub.plan')} bind:value={ch.plan} maxlength={100} />
				{#each r.template.lines as l, i (i)}
					<Field id="sub-price-{i}" label={t('sub.price', { line: l.description, currency: r.currency })} bind:value={ch.prices[i]} inputmode="decimal" dir="ltr" error={chErrors[`lines.${i}.unit_price`]} />
				{/each}
				<Field id="sub-date" label={t('sub.from')} type="date" bind:value={ch.date} error={chErrors.date} />
				<label class="check"><input type="checkbox" bind:checked={ch.prorate} /><span class="stack tight"><span>{t('sub.prorate')}</span><span class="small muted">{t('sub.prorate_hint')}</span></span></label>
				{#if changeError}<div class="alert danger" role="alert">{changeError}</div>{/if}
				<Field id="sub-reason" label={t('sub.reason')} bind:value={ch.reason} optional maxlength={500} />
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (changeOpen = false)}>{t('common.cancel')}</button>
					<button class="btn primary" disabled={!!busy}>{busy === 'change' ? t('common.loading') : t('sub.change')}</button>
				</div>
			</form>
		</Modal>
		<Modal bind:open={cancelOpen} title={t('sub.cancel_title')}>
			<form class="stack" onsubmit={cancelSub} novalidate>
				<p class="small muted">{t('sub.cancel_intro')}</p>
				<Field id="sub-cdate" label={t('sub.cancel_from')} type="date" bind:value={cn.date} />
				<Field id="sub-creason" label={t('sub.reason')} bind:value={cn.reason} optional maxlength={500} />
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (cancelOpen = false)}>{t('common.cancel')}</button>
					<button class="btn primary danger" disabled={!!busy}>{busy === 'cancel' ? t('common.loading') : t('sub.cancel')}</button>
				</div>
			</form>
		</Modal>
	{/if}
</div>

<style>
	/* Each value sits under its label. */
	.kv {
		margin: 0;
	}
	.kv dt {
		color: var(--muted);
	}
	.kv dd {
		margin: 2px 0 10px;
		overflow-wrap: anywhere;
	}
	.kv dd:last-child {
		margin-block-end: 0;
	}
	.sub {
		font-size: 1rem;
		font-weight: 500;
		margin-block-start: var(--s1);
	}
	.dates {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-wrap: wrap;
		gap: 6px;
	}
	.pad {
		padding: var(--s2) var(--s2) var(--s1);
	}
	@media (min-width: 640px) {
		.pad {
			padding: var(--s3) 28px var(--s1);
		}
	}
	.sub {
		margin-block-end: var(--s3);
	}
	.log {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 6px;
	}
	.end {
		justify-content: flex-end;
	}
</style>
