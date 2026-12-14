<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { get, post } from '#lib/api.ts';
	import { canWrite, errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { RecurringSummary } from '#lib/sales.ts';
	import Icon from '#lib/components/Icon.svelte';
	import ReceivablesSettings from '#lib/components/ReceivablesSettings.svelte';

	const cid = $derived(page.params.cid!);
	let items = $state<RecurringSummary[] | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);

	async function load(id: string) {
		try {
			items = await get<RecurringSummary[]>(`/api/companies/${id}/recurring`);
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		const id = cid;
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
			<a href="/c/{cid}/quotes" class="small">← {t('sq.title')}</a>
			<h1>{t('rec.title')}</h1>
			<p class="muted small">{t('rec.intro')}</p>
		</div>
		{#if canWrite()}
			<div class="row">
				<button class="btn" onclick={runNow} disabled={!!busy}><Icon name="refresh" size={18} />{t('rec.run_now')}</button>
				<a class="btn primary" href="/c/{cid}/recurring/new"><Icon name="plus" size={18} />{t('rec.new')}</a>
			</div>
		{/if}
	</div>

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

		<ReceivablesSettings {cid} />
	</div>
</div>
