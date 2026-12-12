<script lang="ts">
	// Time and attendance (docs/ATTENDANCE.md). Every member linked to an employee record has their own clock;
	// owners and admins with the attendance area also see the team, timesheets, leave and the setup.
	import { page } from '$app/state';
	import { app, isAdmin, level } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import TimeClock from '#lib/components/TimeClock.svelte';
	import AttendanceTeam from '#lib/components/AttendanceTeam.svelte';
	import AttendanceSheets from '#lib/components/AttendanceSheets.svelte';
	import AttendanceLeave from '#lib/components/AttendanceLeave.svelte';
	import AttendanceSetup from '#lib/components/AttendanceSetup.svelte';

	type Tab = 'mine' | 'team' | 'sheets' | 'leave' | 'setup';
	const cid = $derived(page.params.cid!);
	const manager = $derived(isAdmin() && level('attendance') !== 'none');
	const tabs = $derived<{ id: Tab; label: string }[]>([
		...(app.company?.clocks ? [{ id: 'mine' as const, label: t('att.tab_mine') }] : []),
		...(manager
			? [
					{ id: 'team' as const, label: t('att.tab_team') },
					{ id: 'sheets' as const, label: t('att.tab_sheets') },
					{ id: 'leave' as const, label: t('att.tab_leave') },
					{ id: 'setup' as const, label: t('att.tab_setup') }
				]
			: [])
	]);
	let chosen = $state<Tab | null>((page.url.searchParams.get('tab') as Tab) || null);
	const tab = $derived(tabs.find((x) => x.id === chosen)?.id ?? tabs[0]?.id);
</script>

<svelte:head><title>{t('att.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('att.title')}</h1>
			<p class="muted small">{manager ? t('att.intro_manager') : t('att.intro')}</p>
		</div>
	</div>
	{#if tabs.length > 1}
		<div class="tabs" role="tablist">
			{#each tabs as x (x.id)}
				<button role="tab" aria-selected={tab === x.id} onclick={() => (chosen = x.id)}>{x.label}</button>
			{/each}
		</div>
	{/if}
	{#if tab === 'mine'}
		<TimeClock {cid} />
	{:else if tab === 'team'}
		<AttendanceTeam {cid} />
	{:else if tab === 'sheets'}
		<AttendanceSheets {cid} />
	{:else if tab === 'leave'}
		<AttendanceLeave {cid} />
	{:else if tab === 'setup'}
		<AttendanceSetup {cid} />
	{:else}
		<div class="alert" role="status">{t('att.not_linked')}</div>
	{/if}
</div>
