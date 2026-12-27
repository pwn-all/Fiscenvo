<script lang="ts">
	// Above figures made from the books: without payroll totals (Team → access) they leave the salaries out
	// (docs/SECURITY-MODEL.md "Payroll totals in the books").
	import { app } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
</script>

{#if app.company?.payroll_hidden}<div class="alert warn" role="status">{t('dash.payroll_left_out')}</div>{/if}
