<script lang="ts">
	// Sickness or maternity leave recorded for days before an approved month moves its later days on in the order they are
	// paid (docs/ATTENDANCE.md "Leave recorded late"): said when it is recorded.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { monthLabel } from '#lib/format.ts';
	import type { Moved } from '#lib/attendance.ts';

	let { moved }: { moved: Moved[] | undefined } = $props();
	const months = $derived((moved ?? []).map((m) => t('att.leave_moved_month', { month: `${monthLabel(m.month)} ${m.month.slice(0, 4)}`, n: m.days })).join(', '));
</script>

{#if months}<div class="alert warn" role="status">{t('att.leave_moved', { months })}</div>{/if}
