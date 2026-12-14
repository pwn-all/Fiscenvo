<script lang="ts">
	// Settings → Payments: card payments through the company's own Stripe account (restricted key, write-only).
	// Self-contained (company id, on-done callback) so onboarding can embed it.
	import { onMount } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { allowed, canWrite, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { PaymentSettings } from '#lib/types.ts';
	import Field from './Field.svelte';

	let { cid, ondone }: { cid: string; ondone?: () => void } = $props();
	let paySet = $state<PaymentSettings | null>(null);
	let stripeKey = $state('');
	let errs = $state<Record<string, string>>({});

	onMount(async () => {
		try {
			paySet = await get<PaymentSettings>(`/api/companies/${cid}/payment-settings`);
		} catch (e) {
			toastError(e);
		}
	});

	// Stripe's balance as the statement of its clearing account (docs/BANK.md "Payment providers").
	let reading = $state(false);
	async function readBalance() {
		reading = true;
		try {
			const r = await post<{ skipped?: string; imported?: number; fees?: number }>(`/api/companies/${cid}/payments/balance-sync`);
			toast(r.skipped === 'not_configured' ? t('mny.balance_none') : t('mny.balance_synced', { imported: r.imported ?? 0, fees: r.fees ?? 0 }));
		} catch (e) {
			toastError(e);
		} finally {
			reading = false;
		}
	}

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!paySet) return;
		const key = stripeKey.trim();
		errs = paySet.provider === 'stripe' && !paySet.has_secret_key && !key ? { secret_key: 'required' } : {};
		if (key && !/^(sk|rk)_(test|live)_/.test(key)) errs = { secret_key: 'invalid' };
		if (Object.keys(errs).length) return;
		try {
			paySet = await put<PaymentSettings>(`/api/companies/${cid}/payment-settings`, { provider: paySet.provider, secret_key: key || undefined });
			stripeKey = '';
			toast(t('paym.saved'));
			ondone?.();
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		}
	}
</script>

<section class="card stack">
	<p class="muted">{t('paym.intro')}</p>
	{#if !paySet}
		<div class="skeleton" style="height: 120px"></div>
	{:else}
		<form class="stack" onsubmit={save} novalidate>
			<fieldset class="stack tight" disabled={!isAdmin()}>
				<legend class="label">{t('paym.provider')}</legend>
				{#each ['none', 'stripe'] as const as p (p)}
					{@const off = p !== 'none' && !allowed(p)}
					<label class="check"><input type="radio" name="pay-provider" value={p} bind:group={paySet.provider} disabled={off} /><span>{tc('payprov', p)}{#if off}<span class="muted">{` · ${t('res.blocked')}`}</span>{/if}</span></label>
				{/each}
				{#if !allowed('stripe')}<p class="small muted">{t('res.note')}</p>{/if}
				{#if errs.provider}<span class="err" role="alert">{tc('v', errs.provider)}</span>{/if}
			</fieldset>
			{#if paySet.provider === 'stripe'}
				<div class="row">
					{#if paySet.mode}<span class="badge {paySet.mode === 'live' ? 'ok' : 'warn'}">{tc('paymode', paySet.mode)}</span>{/if}
				</div>
				<Field
					id="pay-key"
					label={t('paym.secret_key')}
					type="password"
					bind:value={stripeKey}
					autocomplete="off"
					dir="ltr"
					placeholder="rk_live_…"
					hint={paySet.has_secret_key ? t('einv.api_key_set') : t('paym.key_hint')}
					error={errs.secret_key}
					disabled={!isAdmin()}
				/>
				<p class="small muted">{t('paym.guidance')}</p>
				{#if paySet.has_secret_key}<p class="small muted">{paySet.on_demand ? t('paym.on_demand') : t('paym.links')}</p>{/if}
				<p class="small muted">{t('mny.balance_hint')}</p>
				{#if paySet.has_secret_key && canWrite()}
					<div class="row"><button class="btn sm" type="button" onclick={readBalance} disabled={reading}>{t('mny.balance_sync')}</button></div>
				{/if}
			{/if}
			{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit">{t('common.save')}</button></div>{/if}
		</form>
	{/if}
</section>
