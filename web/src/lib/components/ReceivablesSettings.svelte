<script lang="ts">
	// Getting paid (docs/STATEMENTS.md, docs/SALES.md "Payment reminders"): reminder levels before and after the due
	// date with their own text and escalation, monthly statements to customers, and credit control. Owners and admins.
	import { untrack } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Level, ReceivableSettings } from '#lib/receivables.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let s = $state<ReceivableSettings | null>(null);
	let errors = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	// The level being edited in full (texts); the others show their days and switches.
	let editing = $state<number | null>(null);

	async function load(id: string) {
		try {
			const got = await get<ReceivableSettings>(`/api/companies/${id}/sales/settings`);
			s = { ...got, reminders: { ...got.reminders, levels: got.reminders.levels.map((l) => ({ ...l })) } };
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});

	const addLevel = () => {
		if (!s) return;
		const last = s.reminders.levels.at(-1)?.days ?? 0;
		s.reminders.levels = [...s.reminders.levels, { days: Math.min(last + 14, 365) }];
		editing = s.reminders.levels.length - 1;
	};
	const blank = (v?: string | null) => (v && v.trim() ? v.trim() : undefined);

	async function save(e: SubmitEvent) {
		e.preventDefault();
		if (!s) return;
		busy = true;
		errors = {};
		try {
			const levels: Level[] = s.reminders.levels.map((l) => ({
				days: Number(l.days),
				subject: blank(l.subject),
				message_en: blank(l.message_en),
				message_ar: blank(l.message_ar),
				attach_statement: !!l.attach_statement,
				hold: !!l.hold
			}));
			const saved = await put<ReceivableSettings>(`/api/companies/${cid}/sales/settings`, {
				reminders: { enabled: s.reminders.enabled, message: blank(s.reminders.message), levels },
				statements: { ...s.statements, day: Number(s.statements.day), message: blank(s.statements.message) },
				credit: s.credit
			});
			s = saved;
			editing = null;
			toast(t('rem.saved'));
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	const when = (d: number) => (d > 0 ? t('rcv.level_after', { n: d }) : d < 0 ? t('rcv.level_before', { n: -d }) : t('rcv.level_on_due'));
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if s}
	<form class="stack loose" onsubmit={save} novalidate>
		<fieldset class="card stack" disabled={!isAdmin()}>
			<div class="stack tight">
				<h2>{t('rem.title')}</h2>
				<p class="small muted">{t('rcv.reminders_intro')}</p>
			</div>
			{#if !s.email_enabled}<div class="alert">{t('mail.disabled')}</div>{/if}
			<label class="check"><input type="checkbox" bind:checked={s.reminders.enabled} /><span>{t('rem.enabled')}</span></label>
			<ol class="levels">
				{#each s.reminders.levels as l, i (i)}
					<li class="level stack tight">
						<div class="row between wrap">
							<div class="row wrap grow">
								<span class="badge {l.days > 0 ? 'warn' : 'info'}">{t('rcv.level_n', { n: i + 1 })}</span>
								<span class="strong">{when(Number(l.days))}</span>
								{#if l.attach_statement}<span class="badge">{t('rcv.with_statement')}</span>{/if}
								{#if l.hold}<span class="badge danger">{t('rcv.puts_on_hold')}</span>{/if}
							</div>
							<div class="row">
								<button type="button" class="btn ghost sm" onclick={() => (editing = editing === i ? null : i)}>{editing === i ? t('common.close') : t('common.edit')}</button>
								<button type="button" class="btn ghost sm icon" aria-label={t('common.delete')} onclick={() => ((s!.reminders.levels = s!.reminders.levels.filter((_, n) => n !== i)), (editing = null))}><Icon name="trash" size={16} /></button>
							</div>
						</div>
						{#if errors[`reminders.levels.${i}.days`]}<p class="small err">{t('rcv.days_range')}</p>{/if}
						{#if editing === i}
							<div class="grid c2">
								<Field id="lv-days-{i}" label={t('rcv.days_from_due')} type="number" min="-30" max="365" bind:value={l.days} hint={t('rcv.days_hint')} error={errors[`reminders.levels.${i}.days`]} />
								<Field id="lv-subject-{i}" label={t('mail.subject')} bind:value={l.subject} optional maxlength={200} hint={t('mail.subject_hint')} error={errors[`reminders.levels.${i}.subject`]} />
							</div>
							<div class="grid c2">
								<Field id="lv-en-{i}" label={t('rcv.message_en')} type="textarea" rows={3} bind:value={l.message_en} optional dir="ltr" error={errors[`reminders.levels.${i}.message_en`]} />
								<Field id="lv-ar-{i}" label={t('rcv.message_ar')} type="textarea" rows={3} bind:value={l.message_ar} optional dir="rtl" error={errors[`reminders.levels.${i}.message_ar`]} />
							</div>
							<label class="check"><input type="checkbox" bind:checked={l.attach_statement} /><span>{t('rcv.attach_statement')}</span></label>
							<label class="check"><input type="checkbox" bind:checked={l.hold} /><span>{t('rcv.hold_on_level')}</span></label>
						{/if}
					</li>
				{/each}
			</ol>
			{#if s.reminders.levels.length < 6}
				<div><button type="button" class="btn sm" onclick={addLevel}><Icon name="plus" size={16} />{t('rcv.add_level')}</button></div>
			{/if}
			{#if errors['reminders.levels']}<p class="small err">{t('rcv.levels_required')}</p>{/if}
			<Field id="rem-msg" label={t('rcv.general_message')} type="textarea" rows={2} bind:value={s.reminders.message} optional hint={t('rcv.general_message_hint')} error={errors['reminders.message']} />
		</fieldset>

		<fieldset class="card stack" disabled={!isAdmin()}>
			<div class="stack tight">
				<h2>{t('rcv.monthly_title')}</h2>
				<p class="small muted">{t('rcv.monthly_intro')}</p>
			</div>
			<label class="check"><input type="checkbox" bind:checked={s.statements.enabled} /><span>{t('rcv.monthly_enabled')}</span></label>
			{#if s.statements.enabled}
				<div class="grid c3">
					<Field id="st-day" label={t('rcv.monthly_day')} type="number" min="1" max="28" bind:value={s.statements.day} error={errors['statements.day']} />
					<Field
						id="st-type"
						label={t('rcv.statement_type')}
						bind:value={s.statements.type}
						options={[
							{ value: 'activity', label: t('rcv.type.activity') },
							{ value: 'open', label: t('rcv.type.open') }
						]}
					/>
					<Field
						id="st-filter"
						label={t('rcv.send_to')}
						bind:value={s.statements.filter}
						options={[
							{ value: 'balance', label: t('rcv.filter.balance') },
							{ value: 'overdue', label: t('rcv.filter.overdue') },
							{ value: 'all', label: t('rcv.filter.all') }
						]}
					/>
				</div>
				<Field id="st-msg" label={t('mail.message')} type="textarea" rows={2} bind:value={s.statements.message} optional error={errors['statements.message']} />
			{/if}
		</fieldset>

		<fieldset class="card stack" disabled={!isAdmin()}>
			<div class="stack tight">
				<h2>{t('rcv.credit_title')}</h2>
				<p class="small muted">{t('rcv.credit_intro')}</p>
			</div>
			<div class="tabs seg" role="radiogroup" aria-label={t('rcv.credit_title')}>
				{#each ['off', 'warn', 'block'] as const as m (m)}
					<button type="button" role="radio" aria-checked={s.credit.mode === m} onclick={() => (s!.credit.mode = m)}>{t(`rcv.mode.${m}`)}</button>
				{/each}
			</div>
			<p class="small muted">{t(`rcv.mode_hint.${s.credit.mode}`)}</p>
			{#if s.credit.mode !== 'off'}
				<label class="check"><input type="checkbox" bind:checked={s.credit.include_orders} /><span>{t('rcv.include_orders')}</span></label>
			{/if}
		</fieldset>

		{#if isAdmin()}
			<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button></div>
		{:else}
			<p class="small muted">{t('rem.admin_only')}</p>
		{/if}
	</form>
{:else}
	<div class="skeleton" style="height: 200px"></div>
{/if}

<style>
	fieldset {
		margin: 0;
		min-inline-size: 0;
	}
	.levels {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--s1);
	}
	.level {
		padding: var(--s1) var(--s2);
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
	}
	.wrap {
		flex-wrap: wrap;
	}
	.tabs {
		margin: 0;
	}
	/* :hover too: a tapped radio keeps :hover on touch screens, and the app's tab hover would whiten the pill's text. */
	.tabs [aria-checked='true'],
	.tabs [aria-checked='true']:hover {
		background: var(--pill);
		color: var(--pill-text);
	}
	.err {
		color: var(--danger);
		margin: 0;
	}
</style>
