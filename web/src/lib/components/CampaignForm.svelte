<script lang="ts">
	// Build or edit an outreach campaign: goal, sequence, language and tone, limits and mode. The
	// server repeats every check and enforces the contact rules in code.
	import { untrack } from 'svelte';
	import { get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { errorText, fieldErrors } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { GOALS, blankCampaign, type Campaign, type CampaignInput } from '#lib/outreach.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid, campaign = null, onsaved }: { cid: string; campaign?: Campaign | null; onsaved: (c: Campaign) => void } = $props();

	const initial = (): CampaignInput => {
		if (!campaign) return blankCampaign();
		const s = $state.snapshot(campaign);
		return {
			name: s.name,
			goal: s.goal,
			goal_text: s.goal_text,
			steps: s.steps,
			language: s.language,
			tone: s.tone,
			signature: s.signature,
			max_touches: s.max_touches,
			send_from: s.send_from,
			send_until: s.send_until,
			end_date: s.end_date,
			mode: s.mode,
			overdue_days: s.overdue_days
		};
	};
	let d = $state(initial());
	let version = untrack(() => campaign?.updated_at);
	async function reload() {
		campaign = await get<Campaign>(`/api/companies/${cid}/outreach/campaigns/${campaign!.id}`);
		[d, version, error] = [initial(), campaign.updated_at, ''];
	}
	let busy = $state(false);
	let error = $state('');
	let errors = $state<Record<string, string>>({});
	const hours = Array.from({ length: 25 }, (_, h) => ({ value: h, label: `${String(h).padStart(2, '0')}:00` }));

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		const body = {
			...d,
			goal_text: d.goal_text?.trim() || null,
			signature: d.signature?.trim() || null,
			end_date: d.end_date || null,
			max_touches: Number(d.max_touches),
			send_from: Number(d.send_from),
			send_until: Number(d.send_until),
			overdue_days: d.overdue_days === null || String(d.overdue_days) === '' ? null : Number(d.overdue_days),
			steps: d.steps.map((s) => ({ channel: s.channel, delay_days: Number(s.delay_days) }))
		};
		busy = true;
		error = '';
		errors = {};
		try {
			const url = `/api/companies/${cid}/outreach/campaigns`;
			onsaved(campaign ? await put<Campaign>(`${url}/${campaign.id}`, { ...body, updated_at: version }) : await post<Campaign>(url, body));
		} catch (err) {
			if (campaign && (await changedMeanwhile(err, reload))) return;
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	<div class="grid c2">
		<Field id="oc-name" label={t('out.f_name')} bind:value={d.name} maxlength={120} error={errors.name} />
		<Field id="oc-goal" label={t('out.f_goal')} bind:value={d.goal} error={errors.goal} options={GOALS.map((g) => ({ value: g, label: tc('out.goal', g) }))} />
	</div>
	<Field
		id="oc-goal-text"
		label={t('out.f_goal_text')}
		type="textarea"
		rows={2}
		bind:value={d.goal_text}
		hint={t('out.f_goal_text_hint')}
		optional={d.goal !== 'custom'}
		maxlength={2000}
		error={errors.goal_text}
	/>

	<fieldset class="stack plain">
		<legend>{t('out.sequence')}</legend>
		<p class="small muted">{t('out.sequence_hint')}</p>
		<ol class="steps stack tight">
			{#each d.steps as s, i (i)}
				<li class="step row">
					<span class="n small muted">{t('out.step_n', { n: i + 1 })}</span>
					<div class="tabs seg" role="tablist" aria-label={t('out.step_n', { n: i + 1 })}>
						{#each ['email', 'call'] as const as ch (ch)}
							<button type="button" role="tab" aria-selected={s.channel === ch} onclick={() => (s.channel = ch)}>
								<Icon name={ch === 'email' ? 'send' : 'chat'} size={16} />{tc('out.channel', ch)}
							</button>
						{/each}
					</div>
					<label class="delay row small">
						<span>{t('out.delay')}</span>
						<input type="number" min="0" max="90" inputmode="numeric" dir="ltr" bind:value={s.delay_days} aria-invalid={!!errors[`steps.${i}.delay_days`]} />
					</label>
					{#if d.steps.length > 1}
						<button type="button" class="btn ghost icon" aria-label={t('out.remove_step', { n: i + 1 })} onclick={() => d.steps.splice(i, 1)}><Icon name="x" size={16} /></button>
					{/if}
				</li>
			{/each}
		</ol>
		{#if errors.steps}<p class="error small">{tc('v', errors.steps)}</p>{/if}
		{#if d.steps.length < 10}
			<div><button type="button" class="btn ghost" onclick={() => d.steps.push({ channel: 'email', delay_days: 3 })}><Icon name="plus" size={16} />{t('out.add_step')}</button></div>
		{/if}
	</fieldset>

	<div class="grid c2">
		<Field id="oc-lang" label={t('out.f_language')} bind:value={d.language} options={(['auto', 'en', 'ar'] as const).map((l) => ({ value: l, label: tc('out.lang', l) }))} />
		<Field id="oc-tone" label={t('out.f_tone')} bind:value={d.tone} maxlength={200} error={errors.tone} />
	</div>
	<Field id="oc-signature" label={t('out.f_signature')} type="textarea" rows={2} bind:value={d.signature} hint={t('out.f_signature_hint')} optional maxlength={500} error={errors.signature} />

	<fieldset class="stack plain">
		<legend>{t('out.limits')}</legend>
		<div class="grid c3">
			<Field id="oc-max" label={t('out.f_max_touches')} type="number" min="1" max="20" bind:value={d.max_touches} dir="ltr" error={errors.max_touches} />
			<Field id="oc-from" label={t('out.f_send_from')} bind:value={d.send_from} options={hours.slice(0, 24)} />
			<Field id="oc-until" label={t('out.f_send_until')} bind:value={d.send_until} options={hours.slice(1)} error={errors.send_until} />
		</div>
		<p class="small muted">{t('out.hours_hint')}</p>
		<div class="grid c2">
			<Field id="oc-end" label={t('out.f_end_date')} type="date" bind:value={d.end_date} optional error={errors.end_date} />
			<Field
				id="oc-overdue"
				label={t('out.f_overdue_days')}
				type="number"
				min="0"
				max="3650"
				bind:value={d.overdue_days}
				dir="ltr"
				hint={t('out.f_overdue_days_hint')}
				optional
				error={errors.overdue_days}
			/>
		</div>
	</fieldset>

	<fieldset class="stack tight plain" role="radiogroup" aria-labelledby="oc-mode-label">
		<legend id="oc-mode-label">{t('out.f_mode')}</legend>
		{#each ['approve', 'auto'] as const as m (m)}
			<label class="check mode">
				<input type="radio" name="oc-mode" value={m} checked={d.mode === m} onchange={() => (d.mode = m)} />
				<span class="stack tiny"><span class="strong">{tc('out.mode', m)}</span><span class="small muted">{tc('out.mode_hint', m)}</span></span>
			</label>
		{/each}
	</fieldset>
	<p class="small muted row note"><Icon name="shield" size={16} /><span>{t('out.rules_note')}</span></p>

	<div class="row end">
		<button class="btn primary" type="submit" disabled={busy}>{busy ? t('common.loading') : t('common.save')}</button>
	</div>
</form>

<style>
	.plain {
		border: 0;
		padding: 0;
		margin: 0;
		min-width: 0;
	}
	legend {
		font-weight: 600;
		margin-bottom: 6px;
	}
	.steps {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.step {
		gap: 10px;
		align-items: center;
		flex-wrap: wrap;
		padding: 8px 10px;
		border: 1px solid var(--border);
		border-radius: 12px;
	}
	.step .n {
		min-width: 56px;
	}
	.step .tabs {
		margin: 0;
	}
	.step .tabs button {
		min-height: 34px;
		padding: 0 12px;
		display: inline-flex;
		gap: 6px;
		align-items: center;
	}
	.delay {
		gap: 6px;
		align-items: center;
		margin-inline-start: auto;
	}
	.delay input {
		width: 72px;
	}
	.mode {
		align-items: flex-start;
	}
	.mode input {
		margin-block-start: 4px;
	}
	.note {
		gap: 8px;
		align-items: flex-start;
		flex-wrap: nowrap;
	}
	.note span {
		flex: 1;
		min-width: 0;
	}
	@media (max-width: 560px) {
		.delay {
			margin-inline-start: 0;
		}
	}
</style>
