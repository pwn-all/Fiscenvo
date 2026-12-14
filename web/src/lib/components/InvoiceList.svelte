<script lang="ts">
	import { goto } from '$app/navigation';
	import { i18n, t } from '#lib/i18n/index.svelte.ts';
	import { display, labelOf, type FieldDef } from '#lib/custom.ts';
	import { date, money } from '#lib/format.ts';
	import type { InvoiceSummary } from '#lib/types.ts';
	import StatusBadges from './StatusBadges.svelte';
	import Icon from './Icon.svelte';

	// `fields`: custom fields shown as extra columns (docs/CUSTOMIZATION.md).
	let { items, cid, fields = [], names = {} }: { items: InvoiceSummary[]; cid: string; fields?: FieldDef[]; names?: Record<string, string> } = $props();
	const cell = (f: FieldDef, i: InvoiceSummary) => display(f, i.custom_fields?.[f.key], (b) => t(b ? 'cf.yes' : 'cf.no'), names);
	const href = (i: InvoiceSummary) => `/c/${cid}/invoices/${i.id}`;
</script>

<!-- Table on tablet/desktop, stacked rows on phones. -->
<div class="table-wrap wide">
	<table class="table">
		<thead>
			<tr>
				<th>{t('col.number')}</th>
				<th>{t('col.customer')}</th>
				<th>{t('col.date')}</th>
				<th>{t('col.due_date')}</th>
				<th class="num">{t('col.total')}</th>
				<th class="num">{t('col.due')}</th>
				{#each fields as f (f.key)}<th dir="auto">{labelOf(f, i18n.locale)}</th>{/each}
				<th>{t('col.status')}</th>
			</tr>
		</thead>
		<tbody>
			{#each items as i (i.id)}
				<tr class="link" onclick={() => goto(href(i))}>
					<td class="nowrap"><a href={href(i)} class="strong mono">{i.number ?? t('inv.draft_number')}</a></td>
					<td>{i.customer_name}</td>
					<td class="nowrap">{date(i.issue_date)}</td>
					<td class="nowrap">{date(i.due_date)}</td>
					<td class="num">{money(i.total, i.currency)}</td>
					<td class="num">{money(i.due, i.currency)}</td>
					{#each fields as f (f.key)}<td dir="auto">{cell(f, i)}</td>{/each}
					<td><StatusBadges status={i.status} payment={i.payment_status} overdue={i.overdue} einvoice={i.einvoice_status} einvoiceEnv={i.einvoice_env} kind={i.kind} debitNote={i.debit_note} creditNote={i.credit_note} einvoiceLate={i.einvoice_late} excluded={i.einvoice_excluded} /></td>
				</tr>
			{/each}
		</tbody>
	</table>
</div>

<ul class="list narrow">
	{#each items as i (i.id)}
		<li>
			<a class="list-item" href={href(i)}>
				<div class="grow stack tight">
					<div class="row between">
						<span class="strong">{i.customer_name}</span>
						<span class="num strong">{money(i.total, i.currency)}</span>
					</div>
					<div class="row between small muted">
						<span class="mono">{i.number ?? t('inv.draft_number')} · {date(i.issue_date)}</span>
						<StatusBadges status={i.status} payment={i.payment_status} overdue={i.overdue} einvoice={i.einvoice_status} einvoiceEnv={i.einvoice_env} kind={i.kind} debitNote={i.debit_note} creditNote={i.credit_note} einvoiceLate={i.einvoice_late} excluded={i.einvoice_excluded} />
					</div>
				</div>
				<Icon name="chevron" size={18} />
			</a>
		</li>
	{/each}
</ul>

<style>
	/* Extra custom-field columns must not squeeze the number and dates onto two lines. */
	.nowrap {
		white-space: nowrap;
	}
	.narrow {
		display: block;
	}
	.wide {
		display: none;
	}
	@media (min-width: 720px) {
		.narrow {
			display: none;
		}
		.wide {
			display: block;
		}
	}
	.list-item :global(svg) {
		color: var(--faint);
	}
</style>
