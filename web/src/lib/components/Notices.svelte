<script lang="ts">
	// Notices (regulatory deadlines from GET /filings, licence renewal). Each can be dismissed; the
	// choice is remembered per company on this device, keyed by notice so a new date shows again.
	import { fade } from 'svelte/transition';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { dismissedNotices, dismissNotice, noticeId as id, noticeTone as tone, type Notice } from '#lib/notices.ts';
	import Icon from './Icon.svelte';

	let { notices, cid }: { notices: Notice[]; cid: string } = $props();
	// Notices whose link opens what they are about (the others update a date).
	const OPENS = ['tax_unpaid', 'tax_credit_lapses', 'disclosure_due', 'vat_registration_required', 'vat_registration_expected',
		'vat_registration_voluntary', 'vat_deregistration_due', 'ct_registration_required', 'ct_exemption_apply_by', 'export_evidence_due', 'retention_due', 'retention_vat_due', 'cash_low',
		'archive_missing', 'archive_differs'];

	const read = () => dismissedNotices(cid);
	let dismissed = $state<string[]>(read());
	const shown = $derived(notices.filter((n) => !dismissed.includes(id(n))));

	function dismiss(n: Notice) {
		dismissed = dismissNotice(cid, n);
	}
</script>

{#if shown.length}
	<ul class="notices">
		{#each shown as n (id(n))}
			<li class="notice {tone(n)}" role="status" out:fade={{ duration: 180 }}>
				<Icon name={tone(n) === 'info' ? 'check' : 'alert'} size={16} />
				<span class="grow">{tc('notice', n.code, { date: date(n.date), n: n.n ?? 0 })}</span>
				{#if n.href}<a class="btn sm" href={n.href}>{n.cta ?? (OPENS.includes(n.code) ? t('cl.view') : t('notice.update_date'))}</a>{/if}
				<button type="button" class="close" aria-label={t('notice.dismiss')} title={t('notice.dismiss')} onclick={() => dismiss(n)}><Icon name="x" size={16} /></button>
			</li>
		{/each}
	</ul>
{/if}

<style>
	.notices {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 8px;
	}
	.notice {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 10px 10px 10px 16px;
		border-radius: var(--radius);
		background: var(--surface-2);
		font-size: 0.9rem;
	}
	:global([dir='rtl']) .notice {
		padding: 10px 16px 10px 10px;
	}
	.notice.warn {
		background: var(--warn-soft);
	}
	.notice.danger {
		background: var(--danger-soft);
	}
	.notice.warn > :global(svg:first-child) {
		color: var(--warn);
	}
	.notice.danger > :global(svg:first-child) {
		color: var(--danger);
	}
	.close {
		display: grid;
		place-items: center;
		flex: none;
		width: 32px;
		height: 32px;
		border: 0;
		border-radius: 50%;
		background: transparent;
		color: var(--muted);
		cursor: pointer;
		transition: background 0.15s var(--ease);
	}
	.close:hover {
		background: var(--surface-3);
		color: var(--text);
	}
</style>
