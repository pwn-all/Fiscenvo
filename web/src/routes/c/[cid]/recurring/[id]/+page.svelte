<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { del, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import type { Recurring } from '#lib/sales.ts';
	import Icon from '#lib/components/Icon.svelte';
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

	async function pause(paused: boolean) {
		busy = 'pause';
		try {
			r = await post<Recurring>(`${base}/pause`, { paused });
		} catch (e) {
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
			await del(base);
			toast(t('rec.deleted'));
			await goto(`/c/${cid}/recurring`);
		} catch (e) {
			toastError(e);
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
				<a href="/c/{cid}/recurring" class="small">← {t('rec.title')}</a>
				<div class="row">
					<h1>{r.name}</h1>
					<span class="badge {stateClass[phase]}">{t(stateKey[phase])}</span>
				</div>
				<p class="muted small">{r.customer_name} · {money(r.total, r.currency)} · {repeats}</p>
			</div>
			{#if canWrite()}
				<div class="row">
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

		<div class="grid c2">
			<section class="card stack tight">
				<h2>{t('rec.schedule')}</h2>
				<dl class="kv small">
					<dt>{t('rec.frequency')}</dt><dd>{repeats}</dd>
					<dt>{t('rec.start')}</dt><dd>{date(r.start_date)}</dd>
					{#if r.end_date}<dt>{t('rec.end')}</dt><dd>{date(r.end_date)}</dd>{/if}
					{#if r.max_runs}<dt>{t('rec.max_runs')}</dt><dd>{r.max_runs}</dd>{/if}
					<dt>{t('rec.auto_issue')}</dt><dd>{r.auto_issue ? '✓' : '—'}</dd>
					<dt>{t('rec.auto_send')}</dt><dd>{r.auto_send ? '✓' : '—'}{#if r.auto_send && r.send_to.length} · <span class="mono">{r.send_to.join(', ')}</span>{/if}</dd>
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
						{#each r.history as h (h.run_date)}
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
</style>
