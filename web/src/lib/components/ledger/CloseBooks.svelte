<script lang="ts">
	// "Close the books up to" a date (docs/LEDGER.md "Closing the books"): admins close or close further; moving the
	// date back reopens closed periods, the owner only and with a reason. The server checks all of it again.
	import { put } from '#lib/api.ts';
	import { errorText, fieldErrors, isAdmin, isOwner, level, toast } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { date, today } from '#lib/format.ts';
	import Field from '#lib/components/Field.svelte';

	let { cid, closed, onchange }: { cid: string; closed: string | null; onchange: () => void } = $props();

	let until = $state('');
	let reason = $state('');
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	$effect(() => {
		until = closed ?? '';
	});
	// Clearing the date or moving it back reopens periods that are closed now.
	const reopens = $derived(!!closed && (!until || until < closed));

	async function save(e: SubmitEvent) {
		e.preventDefault();
		// Only the owner reopens, with a reason; closing locks every module up to the date, so it is confirmed first.
		if (until && !reopens && !(await ask({ title: t('cl.close_q', { date: date(until) }), body: t('cl.close_body', { date: date(until) }), confirm: t('lg.close.save'), danger: true }))) return;
		errors = {};
		error = '';
		busy = true;
		try {
			await put(`/api/companies/${cid}/ledger/settings`, { books_closed_until: until || null, reason: reopens ? reason : undefined });
			toast(reopens ? t('lg.close.reopened') : t('lg.close.saved', { date: date(until) }));
			reason = '';
			onchange();
		} catch (err) {
			errors = fieldErrors(err);
			error = errorText(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="card stack" onsubmit={save} novalidate>
	<div class="row between">
		<h2>{t('lg.close.title')}</h2>
		{#if closed}<span class="badge warn">{t('lg.close.closed', { date: date(closed) })}</span>{:else}<span class="badge">{t('lg.close.none')}</span>{/if}
	</div>
	<p class="small muted">{t('lg.close.intro')}</p>
	{#if isAdmin() && level('accounting') === 'full'}
		<div class="grid c2">
			<Field id="lg-close-until" type="date" label={t('lg.close.until')} bind:value={until} max={today()} error={errors.books_closed_until} />
			{#if reopens && isOwner()}
				<Field id="lg-close-reason" label={t('lg.close.reason')} bind:value={reason} maxlength={500} error={errors.reason} />
			{/if}
		</div>
		{#if reopens && !isOwner()}<p class="alert warn small" role="status">{t('lg.close.owner_only')}</p>{/if}
		{#if error}<p class="alert danger small" role="alert">{error}</p>{/if}
		<p class="small muted">{t('lg.close.reopen_hint')}</p>
		<div class="row end">
			<button class="btn {reopens ? 'danger' : 'primary'}" disabled={busy || (until || null) === closed || (reopens && !isOwner())}>
				{reopens ? t('lg.close.reopen') : t('lg.close.save')}
			</button>
		</div>
	{/if}
	<p class="small muted">{t('lg.close.filed_note')}</p>
</form>
