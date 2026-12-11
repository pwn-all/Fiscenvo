<script lang="ts">
	// Public pay page of an on-demand payment provider (docs/PLUGINS.md): the invoice carries this lasting
	// link, and each click on Pay asks the server for a fresh payment page at the provider for what is
	// due now. The provider sends the customer back here with `?result=success|cancel|failure`.
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { t, i18n } from '#lib/i18n/index.svelte.ts';
	import { money } from '#lib/format.ts';
	import LangSwitch from '#lib/components/LangSwitch.svelte';
	import Icon from '#lib/components/Icon.svelte';

	type Due = { seller: string; number: string | null; currency: string; total: string; due: string; provider: string };

	const p = page.params;
	const api = `/api/pay/${encodeURIComponent(p.install!)}/${encodeURIComponent(p.invoice!)}/${encodeURIComponent(p.token!)}`;
	const back = page.url.searchParams.get('result');
	let info = $state<Due | null>(null);
	let problem = $state<string | null>(null);
	let busy = $state(false);

	const message = (status: number, code?: string) =>
		status === 404 ? t('paypage.gone') : status === 429 ? t('paypage.limit') : code === 'busy' ? t('paypage.busy') : t('paypage.failed');

	async function load() {
		busy = true;
		try {
			const res = await fetch(api, { credentials: 'omit' });
			if (!res.ok) problem = message(res.status);
			else info = (await res.json()) as Due;
		} catch {
			problem = t('err.unknown');
		} finally {
			busy = false;
		}
	}

	async function pay() {
		busy = true;
		problem = null;
		try {
			const res = await fetch(api, {
				method: 'POST',
				credentials: 'omit',
				headers: { 'content-type': 'application/json' },
				body: JSON.stringify({ lang: i18n.locale === 'ar' ? 'ar' : 'en' })
			});
			const body = await res.json().catch(() => ({}));
			if (res.ok && typeof body.url === 'string' && body.url.startsWith('https://')) {
				location.assign(body.url);
				return; // stays busy while the browser leaves
			}
			if (body.error === 'nothing_due') await load();
			else problem = message(res.status, body.error);
		} catch {
			problem = t('err.unknown');
		}
		busy = false;
	}

	onMount(load);

	const paid = $derived(!!info && Number(info.due) <= 0);
	// Back from a finished checkout and not recorded yet: no second Pay button meanwhile.
	const confirming = $derived(!!info && !paid && back === 'success');
</script>

<svelte:head>
	<title>{info ? t('paypage.title', { number: info.number ?? '' }) : t('app.name')}</title>
	<meta name="robots" content="noindex, nofollow" />
	<meta name="referrer" content="no-referrer" />
</svelte:head>

<div class="pay">
	<header class="bar">
		<span class="strong">{info ? t('paypage.from', { company: info.seller }) : t('app.name')}</span>
		<LangSwitch compact />
	</header>
	<main class="center">
		<div class="card stack">
			{#if info}
				<h1>{t('paypage.title', { number: info.number ?? '' })}</h1>
				{#if paid}
					<p class="row"><Icon name="check" size={20} />{t('paypage.paid')}</p>
				{:else}
					<div class="stack tight">
						<span class="small muted">{t('paypage.due')}</span>
						<span class="amount" dir="ltr">{money(info.due, info.currency)}</span>
					</div>
					{#if back === 'success'}<p role="status">{t('paypage.back_success')}</p>{/if}
					{#if back === 'cancel'}<p role="status">{t('paypage.back_cancel')}</p>{/if}
					{#if back === 'failure'}<p role="status">{t('paypage.back_failure')}</p>{/if}
					{#if confirming}
						<button class="btn" onclick={load} disabled={busy}><Icon name="refresh" size={18} />{t('paypage.check')}</button>
					{:else}
						<button class="btn primary" onclick={pay} disabled={busy}>
							<Icon name="lock" size={18} />{busy ? t('paypage.going') : t('paypage.go', { provider: info.provider })}
						</button>
						<p class="small muted">{t('paypage.note', { provider: info.provider })}</p>
					{/if}
				{/if}
				{#if problem}<p class="err" role="alert">{problem}</p>{/if}
			{:else if problem}
				<Icon name="alert" size={24} />
				<p role="alert">{problem}</p>
			{:else}
				<p class="muted" aria-live="polite">{t('pub.loading')}</p>
			{/if}
		</div>
	</main>
</div>

<style>
	.pay {
		min-height: 100dvh;
		display: flex;
		flex-direction: column;
	}
	.bar {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--s2);
		flex-wrap: wrap;
		padding: var(--s2) var(--s3);
	}
	.center {
		flex: 1;
		display: grid;
		place-items: center;
		padding: var(--s3);
	}
	.card {
		width: 100%;
		max-width: 440px;
	}
	h1 {
		margin: 0;
		font-size: 1.25rem;
	}
	.amount {
		font-size: 2rem;
		font-weight: 600;
		text-align: start;
	}
	.btn {
		justify-content: center;
	}
</style>
