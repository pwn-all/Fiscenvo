<script lang="ts">
	// A VAT return whose period holds the day the company moved here: what the previous app's VAT report has for the days
	// before it (docs/TAX-FILING.md "The period you moved in"). A return no longer edited shows what was entered.
	import { date, money } from '#lib/format.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { previousRows, type PreviousForm } from '#lib/previousapp.ts';
	import type { Filing } from '#lib/types.ts';

	let {
		f,
		editable,
		form = $bindable(),
		errors,
		name
	}: {
		f: Filing;
		editable: boolean;
		form: PreviousForm;
		errors: Record<string, string>;
		/** A VAT group's return: whose figures they are. */
		name: (company: string) => string;
	} = $props();

	const rows = $derived(previousRows(!!f.vat?.emirate_split));
	const label = (id: string) => `${tc('box', id.replace('_online', ''))}${id.endsWith('_online') ? ` · ${t('vg.online')}` : ''}`;
	const boxNo = (id: string) => id.replace('_online', '');
	const noVat = (id: string) => id === '4' || id === '5';
	const err = (company: string, id: string, field: string) =>
		errors[`previous_app.${company}.${id}.${field}`] ?? errors[`previous_app.${company}.${id}`] ?? errors[`previous_app.${company}`];
</script>

{#snippet amount(company: string, id: string, field: 'amount' | 'vat', title: string)}
	{@const e = err(company, id, field)}
	<input class="figure" aria-label="{title}, {t('fw.col_box')} {boxNo(id)}{id.endsWith('_online') ? ` ${t('vg.online')}` : ''}" inputmode="decimal" dir="ltr" placeholder="0.00" bind:value={form[company]!.boxes[id]![field]} aria-invalid={!!e} />
	{#if e}<span class="err block" role="alert">{tc('v', e)}</span>{/if}
{/snippet}

<section class="card stack" id="previous-app">
	{#if editable}
		{#each f.previous_app_days ?? [] as d (d.company)}
			{@const x = form[d.company]}
			<div class="stack tight">
				<h2>{t('pva.title', { from: date(d.from), to: date(d.to) })}</h2>
				{#if f.vat?.group_trn}<p class="strong">{name(d.company)}</p>{/if}
				<p class="small muted">{t('pva.hint', { to: date(d.to) })}</p>
			</div>
			{#if x}
				<label class="check"><input type="checkbox" bind:checked={x.none} /><span>{t('pva.none')}</span></label>
				{#if !x.none}
					<div class="table-wrap">
						<table class="table entry">
							<thead><tr><th>{t('fw.col_box')}</th><th class="num">{t('fw.col_amount')}</th><th class="num">{t('fw.col_vat')}</th></tr></thead>
							<tbody>
								{#each rows as id (id)}
									<tr>
										<td><span class="boxno">{boxNo(id)}</span> {label(id)}</td>
										<td class="num"><span class="cap small muted" aria-hidden="true">{t('fw.col_amount')}</span>{@render amount(d.company, id, 'amount', t('fw.col_amount'))}</td>
										<td class="num"><span class="cap small muted" aria-hidden="true">{t('fw.col_vat')}</span>{#if noVat(id)}—{:else}{@render amount(d.company, id, 'vat', t('fw.col_vat'))}{/if}</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{/if}
			{/if}
		{/each}
	{:else}
		{#each f.vat?.previous_app ?? [] as d (d.company)}
			<div class="stack tight">
				<h2>{t('pva.title', { from: date(d.from), to: date(d.to) })}</h2>
				{#if f.vat?.group_trn}<p class="strong">{name(d.company)}</p>{/if}
			</div>
			{#if d.boxes.length}
				<div class="table-wrap">
					<table class="table">
						<thead><tr><th>{t('fw.col_box')}</th><th class="num">{t('fw.col_amount')}</th><th class="num">{t('fw.col_vat')}</th></tr></thead>
						<tbody>
							{#each d.boxes as b (b.box)}
								<tr><td><span class="boxno">{boxNo(b.box)}</span> {label(b.box)}</td><td class="num">{money(b.amount)}</td><td class="num">{noVat(b.box) ? '—' : money(b.vat)}</td></tr>
							{/each}
						</tbody>
					</table>
				</div>
			{:else}
				<p>{t('pva.confirmed_none')}</p>
			{/if}
		{/each}
	{/if}
</section>

<style>
	.figure {
		inline-size: 9.5em;
		max-inline-size: 100%;
		text-align: end;
	}
	.boxno {
		font-weight: 600;
		margin-inline-end: 4px;
	}
	.cap {
		display: none;
	}
	/* On a phone the box is named above its two fields. */
	@media (max-width: 639px) {
		.entry,
		.entry tbody {
			display: block;
			min-width: 0;
		}
		.entry thead {
			position: absolute;
			clip-path: inset(50%);
		}
		.entry tr {
			display: grid;
			grid-template-columns: repeat(2, minmax(0, 1fr));
			gap: var(--s1) var(--s2);
			padding-block: var(--s2);
		}
		.entry td {
			min-width: 0;
			padding: 0;
			border: 0;
			text-align: start;
		}
		.entry td:first-child {
			grid-column: 1 / -1;
		}
		.entry .cap {
			display: block;
		}
		.entry .figure {
			inline-size: 100%;
		}
	}
</style>
