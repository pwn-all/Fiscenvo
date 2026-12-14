<script lang="ts">
	import { t } from '#lib/i18n/index.svelte.ts';
	import { DIRHAM } from '#lib/dirham.ts';
	import type { CompanyProfile } from '#lib/types.ts';
	import Field from './Field.svelte';
	import LogoPicker from './LogoPicker.svelte';

	let {
		profile = $bindable(),
		logo = $bindable(null),
		withLogo = true,
		errors = {}
	}: { profile: CompanyProfile; logo?: string | null; withLogo?: boolean; errors?: Record<string, string> } = $props();

	if (!profile.bank) profile.bank = {};
</script>

<div class="stack loose">
	{#if withLogo}
		<div class="stack tight">
			<span class="label">{t('f.logo')}</span>
			<LogoPicker bind:value={logo} />
		</div>
	{/if}
	<div class="field">
		<label for="co-brand_color">{t('f.brand_color')}</label>
		<div class="row">
			<input id="co-brand_color" type="color" bind:value={profile.brand_color} />
			<code>{profile.brand_color}</code>
		</div>
	</div>

	<fieldset class="stack">
		<legend class="section-title">{t('wiz.section_numbering')}</legend>
		<div class="grid c3">
			<Field id="co-invoice_prefix" label={t('f.invoice_prefix')} bind:value={profile.invoice_prefix} dir="ltr" maxlength={16} error={errors.invoice_prefix} />
			<Field id="co-credit_note_prefix" label={t('f.credit_note_prefix')} bind:value={profile.credit_note_prefix} dir="ltr" maxlength={16} error={errors.credit_note_prefix} />
			<Field id="co-payment_terms_days" label={t('f.payment_terms_days')} type="number" min="0" max="365" bind:value={profile.payment_terms_days} error={errors.payment_terms_days} />
		</div>
	</fieldset>

	<fieldset class="stack">
		<legend class="section-title">{t('wiz.section_bank')}</legend>
		<div class="grid c2">
			<Field id="co-bank_name" label={t('f.bank_name')} bind:value={profile.bank!.bank_name} optional />
			<Field id="co-account_name" label={t('f.account_name')} bind:value={profile.bank!.account_name} optional />
			<Field id="co-iban" label={t('f.iban')} bind:value={profile.bank!.iban} optional dir="ltr" placeholder="AE07 0331 2345 6789 0123 456" hint={t('h.iban')} error={errors['bank.iban']} />
			<Field id="co-swift" label={t('f.swift')} bind:value={profile.bank!.swift} optional dir="ltr" />
		</div>
	</fieldset>

	<Field id="co-invoice_footer" label={t('f.invoice_footer')} type="textarea" bind:value={profile.invoice_footer} optional maxlength={500} />

	<label class="check">
		<input type="checkbox" bind:checked={profile.einvoice_batch_lines} aria-describedby="co-batch-hint" />
		<span class="stack tight"><span>{t('ei.batch_lines')}</span><span id="co-batch-hint" class="small muted">{t('ei.batch_lines_hint')}</span></span>
	</label>
	<label class="row small"><input type="checkbox" bind:checked={profile.amount_in_words} />{t('vch.amount_in_words')}</label>
	<p class="hint">{t('vch.amount_in_words_hint')}</p>
	<label class="row small"><input type="checkbox" bind:checked={profile.dirham_sign} />{t('dh.toggle', { sign: DIRHAM })}</label>
	<p class="hint">{t('dh.hint')}</p>
</div>

<style>
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	legend {
		margin-block-end: var(--s1);
	}
</style>
