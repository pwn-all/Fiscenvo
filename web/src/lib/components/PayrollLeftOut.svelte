<script lang="ts">
	// Above figures made from the books: without payroll totals (Team → access) they leave the salaries out
	// (docs/SECURITY-MODEL.md "Payroll totals in the books").
	import { onMount } from 'svelte';
	import { get } from '#lib/api.ts';
	import { app, level } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Company } from '#lib/types.ts';

	/** What the figures themselves say; left out, what the company said when it was opened. */
	let { hidden }: { hidden?: boolean } = $props();

	// Payroll can have run since: asked again by a member it would be hidden from.
	onMount(() => {
		const c = app.company;
		if (hidden !== undefined || !c || c.payroll_hidden || level('payroll') !== 'none') return;
		get<Company>(`/api/companies/${c.id}`).then((now) => void (app.company?.id === c.id && (app.company.payroll_hidden = now.payroll_hidden)), () => {});
	});
</script>

{#if hidden ?? app.company?.payroll_hidden}<div class="alert warn" role="status">{t('dash.payroll_left_out')}</div>{/if}
