<script lang="ts">
	// A batch's expiry date, red once expired and amber inside the warning window.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';

	let { expiry, status }: { expiry: string; status: 'expired' | 'expiring' | null } = $props();
</script>

<span class="badge {status === 'expired' ? 'danger' : status === 'expiring' ? 'warn' : ''}" title={status ? t(`lot.${status}`) : undefined}>
	{status === 'expired' ? `${t('lot.expired')} · ` : status === 'expiring' ? `${t('lot.expiring')} · ` : ''}{date(expiry)}
</span>

<style>
	.badge {
		white-space: nowrap;
		width: fit-content;
	}
</style>
