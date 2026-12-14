<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post, put } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { RecurringSummary, SalesSettings } from '#lib/sales.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import RecurringSchedules from '#lib/components/RecurringSchedules.svelte';

	const cid = $derived(page.params.cid!);
	// Invoices (Sales), bills (Purchases) and journals (Accounting) repeat alike (B090).
	type Kind = 'invoice' | 'bill' | 'journal';
	const asked = page.url.searchParams.get('kind');
	let kind = $state<Kind>(asked === 'bill' || asked === 'journal' ? asked : 'invoice');
	let items = $state<RecurringSummary[] | null>(null);
	let settings = $state<SalesSettings | null>(null);
	let rem = $state({ enabled: false, offsets: '', message: '' });
	let remErrors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state<string | null>(null);

	async function load(id: string) {
		try {
			items = await get<RecurringSummary[]>(`/api/companies/${id}/recurring`);
			settings = await get<SalesSettings>(`/api/companies/${id}/sales/settings`);
			rem = { enabled: settings.reminders.enabled, offsets: settings.reminders.offsets.join(', '), message: settings.reminders.message ?? '' };
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		const id = cid;
		if (kind !== 'invoice') return;
		untrack(() => {
			items = null;
			load(id);
		});
	});

	async function runNow() {
		busy = 'run';
		try {
			const r = await post<{ sales?: { recurring?: { created: number } } }>(`/api/companies/${cid}/automation/run`);
			toast(t('rec.ran', { n: r.sales?.recurring?.created ?? 0 }));
			await load(cid);
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function saveReminders(e: SubmitEvent) {
		e.preventDefault();
		busy = 'rem';
		remErrors = {};
		try {
			const offsets = rem.offsets
				.split(/[,;\s]+/)
				.filter(Boolean)
				.map(Number);
			if (offsets.some((n) => !Number.isInteger(n))) {
				remErrors = { offsets: 'invalid' };
				return;
			}
			settings = await put<SalesSettings>(`/api/companies/${cid}/sales/settings`, {
				reminders: { enabled: rem.enabled, offsets, message: rem.message.trim() || undefined }
			});
			rem.offsets = settings.reminders.offsets.join(', ');
			toast(t('rem.saved'));
		} catch (err) {
			remErrors = Object.fromEntries(Object.entries(fieldErrors(err)).map(([k, v]) => [k.split('.').pop()!, v]));
			toastError(err);
		} finally {
			busy = null;
		}
	}

	const phase = (r: RecurringSummary) => (r.last_error ? 'attention' : r.paused ? 'paused' : r.next_run ? 'active' : 'ended');
	const stateClass: Record<string, string> = { attention: 'danger', paused: 'warn', active: 'ok', ended: '' };
	const stateLabel = (s: string) => t(s === 'attention' ? 'rec.attention' : s === 'paused' ? 'rec.paused' : s === 'active' ? 'rec.active' : 'rec.ended');
	const repeats = (r: RecurringSummary) => tc('recf', r.frequency) + (r.interval > 1 ? ` · ${t('rec.every_n', { n: r.interval })}` : '');
	const href = (r: RecurringSummary) => `/c/${cid}/recurring/${r.id}`;
</script>

<svelte:head><title>{t('rec.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			{#if kind === 'invoice'}<a href="/c/{cid}/quotes" class="small">← {t('sq.title')}</a>{/if}
			<h1>{kind === 'invoice' ? t('rec.title') : kind === 'bill' ? t('wf.rec.title_bills') : t('wf.rec.title_journals')}</h1>
			{#if kind === 'invoice'}<p class="muted small">{t('rec.intro')}</p>{/if}
		</div>
		{#if canWrite() && kind === 'invoice'}
			<div class="row">
				<button class="btn" onclick={runNow} disabled={!!busy}><Icon name="refresh" size={18} />{t('rec.run_now')}</button>
				<a class="btn primary" href="/c/{cid}/recurring/new"><Icon name="plus" size={18} />{t('rec.new')}</a>
			</div>
		{/if}
	</div>

	<div class="tabs" role="tablist">
		{#each ['invoice', 'bill', 'journal'] as const as k (k)}
			<button role="tab" aria-selected={kind === k} onclick={() => (kind = k)}>{t(k === 'invoice' ? 'wf.rec.invoices' : k === 'bill' ? 'wf.rec.bills' : 'wf.rec.journals')}</button>
		{/each}
	</div>

	{#if kind !== 'invoice'}
		{#key kind}<RecurringSchedules {cid} {kind} />{/key}
	{:else}
	<div class="stack loose">
		<section class="card flush" aria-live="polite">
			{#if error}
				<div class="alert danger" role="alert">{error}</div>
			{:else if !items}
				<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 40px"></div>{/each}</div>
			{:else if items.length}
				<ul class="list">
					{#each items as r (r.id)}
						<li>
							<a class="list-item" href={href(r)}>
								<div class="grow stack tight">
									<div class="row between">
										<span class="strong">{r.name}</span>
										<span class="num strong">{money(r.total, r.currency)}</span>
									</div>
									<div class="row between small muted">
										<span>{repeats(r)}{r.next_run ? ` · ${t('rec.next')}: ${date(r.next_run)}` : ''} · {t('rec.runs', { n: r.runs })}</span>
										<span class="row">
											{#if r.auto_send}<span class="badge info"><Icon name="send" size={12} /></span>{/if}
											<span class="badge {stateClass[phase(r)]}">{stateLabel(phase(r))}</span>
										</span>
									</div>
								</div>
								<Icon name="chevron" size={18} />
							</a>
						</li>
					{/each}
				</ul>
			{:else}
				<div class="empty">
					<h3>{t('rec.empty')}</h3>
					<p>{t('rec.empty_sub')}</p>
					{#if canWrite()}<a class="btn primary" style="margin-top: 16px" href="/c/{cid}/recurring/new"><Icon name="plus" size={18} />{t('rec.new')}</a>{/if}
				</div>
			{/if}
		</section>

		{#if settings}
			<section class="card stack">
				<div class="stack tight">
					<h2>{t('rem.title')}</h2>
					<p class="small muted">{t('rem.intro')}</p>
				</div>
				{#if !settings.email_enabled}<div class="alert">{t('mail.disabled')}</div>{/if}
				<form class="stack" onsubmit={saveReminders} novalidate>
					<fieldset class="stack" disabled={!isAdmin()}>
						<label class="check"><input type="checkbox" bind:checked={rem.enabled} /><span>{t('rem.enabled')}</span></label>
						<div class="grid c2">
							<Field id="rem-offsets" label={t('rem.offsets')} bind:value={rem.offsets} dir="ltr" hint={t('rem.offsets_hint')} error={remErrors.offsets} />
							<Field id="rem-msg" label={t('rem.message')} type="textarea" rows={2} bind:value={rem.message} optional error={remErrors.message} />
						</div>
					</fieldset>
					{#if isAdmin()}
						<div class="row end"><button class="btn primary" type="submit" disabled={busy === 'rem'}>{t('common.save')}</button></div>
					{:else}
						<p class="small muted">{t('rem.admin_only')}</p>
					{/if}
				</form>
			</section>
		{/if}
	</div>
	{/if}
</div>

<style>
	.tabs {
		margin-block-end: var(--s2);
	}
</style>
