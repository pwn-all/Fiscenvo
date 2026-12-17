<script lang="ts">
	// A new employee's pay terms in People's add and hire flows (docs/PEOPLE.md "Adding an employee"): set now, later
	// in Payroll, or not on payroll. Shown only to members who may change pay; the server refuses it from anyone else.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { money } from '#lib/format.ts';
	import type { PayTerms } from '#lib/people.ts';
	import Field from './Field.svelte';

	let { terms = $bindable(), errors = {}, partTime = false, offer = null, idp = 'pay' }: { terms: PayTerms; errors?: Record<string, string>; partTime?: boolean; offer?: string | null; idp?: string } = $props();
	const MODES = ['now', 'later', 'off'] as const;
</script>

<div class="stack">
	<div class="stack tight" role="radiogroup" aria-label={t('hx.pay_step')}>
		{#each MODES as m (m)}
			<label class="check"><input type="radio" name="{idp}-mode" value={m} bind:group={terms.mode} /><span class="stack tight"><span>{t(`hx.pay_${m}`)}</span>{#if terms.mode === m && m !== 'now'}<span class="hint">{t(`hx.pay_${m}_hint`)}</span>{/if}</span></label>
		{/each}
	</div>
	{#if errors.off_payroll}<p class="small err" role="alert">{t(`v.${errors.off_payroll}` as 'v.with_pay')}</p>{/if}
	{#if terms.mode === 'now'}
		<p class="small muted">{t('hx.pay_now_hint')}</p>
		{#if offer}<p class="small">{t('hx.pay_offer', { amount: money(offer) })}</p>{/if}
		<div class="grid c2">
			<Field id="{idp}-basic" label={t('prl.f_basic')} bind:value={terms.basic} inputmode="decimal" dir="ltr" error={errors['pay.basic']} />
			<Field id="{idp}-housing" label={t('prl.f_housing')} bind:value={terms.housing} optional inputmode="decimal" dir="ltr" error={errors['pay.housing']} />
			<Field id="{idp}-transport" label={t('prl.f_transport')} bind:value={terms.transport} optional inputmode="decimal" dir="ltr" error={errors['pay.transport']} />
			<Field id="{idp}-other" label={t('prl.f_other')} bind:value={terms.other_allowances} optional inputmode="decimal" dir="ltr" error={errors['pay.other_allowances']} />
			<Field id="{idp}-route" field="pay.routing_code" label={t('prl.f_routing')} bind:value={terms.routing_code} optional inputmode="numeric" dir="ltr" hint={t('prl.f_routing_hint')} error={errors['pay.routing_code']} />
			<Field id="{idp}-iban" label={t('prl.f_iban')} bind:value={terms.iban} optional dir="ltr" error={errors['pay.iban']} />
			{#if partTime}<Field id="{idp}-hours" label={t('hx.hours')} bind:value={terms.hours_per_week} optional inputmode="decimal" dir="ltr" hint={t('hx.hours_hint')} error={errors['pay.hours_per_week']} />{/if}
		</div>
	{/if}
</div>

<style>
	.err {
		color: var(--danger);
	}
</style>
