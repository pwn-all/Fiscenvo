<script lang="ts">
	// Dashboard card "Finish setting up" (owners and admins): the first-setup steps skipped or not done yet,
	// each a link back into the wizard's "Set up services" phase, until everything is done or it is hidden.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { showReminder, SETUP_STEPS, unfinished, type SetupStatus } from '#lib/setup.ts';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let status = $state<SetupStatus | null>(null);

	onMount(() => {
		// A bonus card: no request for other roles, and a failure hides it rather than the dashboard.
		if (isAdmin()) get<SetupStatus>(`/api/companies/${cid}/setup`).then((s) => (status = s), () => {});
	});

	async function hide() {
		try {
			status = await put<SetupStatus>(`/api/companies/${cid}/setup`, { dismissed: true });
			toast(t('onb.hidden'));
		} catch (e) {
			toastError(e);
		}
	}

	const left = $derived(status ? unfinished(status) : []);
</script>

{#if showReminder(status)}
	<section class="card stack" aria-labelledby="finish-setup-title">
		<div class="row between">
			<div class="stack tight">
				<h2 id="finish-setup-title">{t('onb.reminder')}</h2>
				<p class="small muted">{t('onb.reminder_sub')} {t('onb.progress', { done: SETUP_STEPS.length - left.length, total: SETUP_STEPS.length })}</p>
			</div>
			<div class="row">
				<button type="button" class="btn ghost sm" onclick={hide}>{t('onb.hide')}</button>
				<a class="btn primary sm" href="/onboarding?company={cid}">{t('onb.continue')}<Icon name="chevron" size={16} /></a>
			</div>
		</div>
		<ul class="row chips">
			{#each left as id (id)}
				<li>
					<a class="badge {status?.steps[id] === 'skipped' ? '' : 'accent'}" href="/onboarding?company={cid}&step={id}">
						{t(`onb.${id}.title`)}{#if status?.steps[id] === 'skipped'}<span class="sr-only"> · {t('onb.state.skipped')}</span>{/if}
					</a>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	.chips {
		list-style: none;
		margin: 0;
		padding: 0;
		flex-wrap: wrap;
		gap: 8px;
	}
	.chips a {
		text-decoration: none;
		padding: 6px 12px;
		font-size: 0.85rem;
	}
	.chips a:hover {
		background: var(--accent-soft);
		color: var(--accent);
	}
</style>
