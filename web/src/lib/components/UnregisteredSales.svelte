<script lang="ts">
	// Sales billed without VAT before the company was registered, supplied since its registration took effect
	// (docs/TAX-FILING.md "Sales before a backdated registration"): the user says what each was. Taxable, zero-rated and
	// exempt ones are taken back by a credit note and charged by a debit note; one outside the scope is only recorded.
	import { ApiError, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import { EXEMPTION_CODES, type UnregisteredSale } from '#lib/types.ts';
	import Picker from './Picker.svelte';

	let {
		sales,
		company,
		onoutside,
		ondone
	}: {
		sales: UnregisteredSale[];
		/** The company holding a sale (a VAT group's return lists its members'). */
		company: (id: string) => string;
		/** Records the sales as outside the scope of VAT, with the return. */
		onoutside: (ids: string[]) => Promise<unknown>;
		/** The books changed: the return is read again. */
		ondone: () => Promise<unknown>;
	} = $props();

	const ANSWERS = ['included', 'on_top', 'zero', ...EXEMPTION_CODES, 'outside'] as const;
	const options = ANSWERS.map((value) => ({ value, label: value.startsWith('DL8.') ? `${t('urs.exempt')}: ${tc('ex', value)}` : tc('urs', value) }));
	let answers = $state<Record<string, string>>({});
	let all = $state('');
	let busy = $state(false);
	const answered = $derived(sales.filter((s) => answers[s.id]));

	function body(answer: string) {
		if (answer === 'included' || answer === 'on_top') return { price: answer };
		return answer === 'zero' ? { treatment: 'Z' } : { treatment: 'E', exemption_code: answer };
	}

	async function apply() {
		const charged = answered.filter((s) => answers[s.id] !== 'outside');
		const outside = answered.filter((s) => answers[s.id] === 'outside').map((s) => s.id);
		if (charged.length && !(await ask({ title: t('urs.confirm_title'), body: t('urs.confirm_body', { n: charged.length }), confirm: t('urs.apply') }))) return;
		busy = true;
		try {
			for (const s of charged) await post(`/api/companies/${company(s.id)}/invoices/${s.id}/charge-vat`, body(answers[s.id]!));
		} catch (e) {
			toastError(e as ApiError);
		}
		if (outside.length) await onoutside(outside);
		if (charged.length) await ondone();
		busy = false;
	}
</script>

<section class="card stack" id="sales-before-registration">
	<div class="stack tight">
		<h2>{t('urs.title')}</h2>
		<p class="small muted">{t('urs.hint')}</p>
	</div>
	{#if sales.length > 1}
		<Picker id="urs-all" label={t('urs.all')} bind:value={all} {options} placeholder={t('urs.choose')} onchange={() => (answers = Object.fromEntries(sales.map((s) => [s.id, all])))} />
	{/if}
	{#each sales as s (s.id)}
		<div class="sale">
			<a class="small" href="/c/{company(s.id)}/invoices/{s.id}"><span dir="ltr">{s.number}</span> · {s.date ? date(s.date) : ''} · <bdi>{s.customer ?? ''}</bdi> · <span class="num">{money(s.amount, s.currency)}</span></a>
			<Picker id="urs-{s.id}" label={t('urs.what')} value={answers[s.id] ?? ''} {options} placeholder={t('urs.choose')} onchange={(v: string) => (answers = { ...answers, [s.id]: v })} />
		</div>
	{/each}
	<div class="row"><button class="btn primary" onclick={apply} disabled={busy || !answered.length} aria-busy={busy}>{t('urs.apply')}</button></div>
</section>

<style>
	.sale {
		display: grid;
		grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
		align-items: end;
		gap: var(--s2);
	}
	@media (max-width: 640px) {
		.sale {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
