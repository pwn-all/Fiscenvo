<script lang="ts">
	// One management pack, step by step (contents, schedule, recipients), with its delivery history.
	// Rules: docs/REPORTS.md. The server validates everything again.
	import { untrack } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import type { Member } from '#lib/types.ts';
	import { PACK_PERIODS, STANDARD, monthName, weekdayName, type Pack, type PackDef, type SavedReport } from '#lib/reports.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Stepper from './Stepper.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		pack,
		reports,
		members,
		onsaved,
		ondeleted
	}: { cid: string; pack: Pack | null; reports: SavedReport[]; members: Member[]; onsaved: (p: Pack) => void; ondeleted: () => void } = $props();

	const STEPS = ['mp.step.contents', 'mp.step.schedule', 'mp.step.recipients'] as const;
	const FIELD_STEP = (key: string) => (key.startsWith('schedule') ? 2 : ['members', 'emails', 'formats'].some((k) => key.startsWith(k)) ? 3 : 1);

	function initial(): PackDef {
		if (pack) {
			const p = pack;
			// Members who left and reports deleted since are not sent to any more: leave them out of the draft.
			return {
				name: p.name,
				reports: p.reports.filter((id) => reports.some((r) => r.id === id)),
				standard: [...p.standard],
				period: p.period,
				// Packs saved before the month was asked have month 0: start a switch to yearly at January.
				schedule: { ...p.schedule, month: p.schedule.month || 1 },
				members: p.members.filter((id) => members.some((m) => m.user_id === id)),
				emails: [...p.emails],
				formats: [...p.formats]
			};
		}
		return {
			name: '',
			reports: [],
			standard: [...STANDARD],
			period: 'last_month',
			schedule: { every: 'month', weekday: 1, day: 1, month: 1 },
			members: [],
			emails: [],
			formats: ['pdf', 'xlsx']
		};
	}
	// The editor is mounted per opened pack: its draft starts from the pack as it was then.
	let form = $state<PackDef>(untrack(initial));
	let emailsText = $state(untrack(() => form.emails.join('\n')));
	let version = untrack(() => pack?.updated_at);
	async function reload() {
		pack = await get<Pack>(`/api/companies/${cid}/report-packs/${pack!.id}`);
		[form, version] = [initial(), pack.updated_at];
		emailsText = form.emails.join('\n');
	}
	let step = $state(1);
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);

	function toggle(list: string[], value: string): string[] {
		return list.includes(value) ? list.filter((v) => v !== value) : [...list, value];
	}

	async function save() {
		busy = true;
		const body = { ...$state.snapshot(form), emails: emailsText.split(/[\s,;]+/).filter(Boolean), schedule: { ...form.schedule, day: Number(form.schedule.day), weekday: Number(form.schedule.weekday), month: Number(form.schedule.month ?? 1) } };
		try {
			const url = `/api/companies/${cid}/report-packs`;
			const saved = pack ? await put<Pack>(`${url}/${pack.id}`, { ...body, updated_at: version }) : await post<Pack>(url, body);
			toast(t('mp.saved'));
			errs = {};
			version = saved.updated_at;
			onsaved(saved);
		} catch (e) {
			if (pack && (await changedMeanwhile(e, reload))) return;
			errs = fieldErrors(e);
			const keys = Object.keys(errs);
			if (keys.length) step = Math.min(...keys.map(FIELD_STEP));
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (!pack || !(await ask({ title: t('mp.delete_confirm'), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/report-packs/${pack.id}`);
			toast(t('mp.deleted'));
			ondeleted();
		} catch (e) {
			toastError(e);
		}
	}

	const periodOpts = $derived(PACK_PERIODS.map((p) => ({ value: p, label: tc('mp.period', p) })));
	const everyOpts = $derived(['month', 'week', 'quarter', 'year'].map((e) => ({ value: e, label: tc('mp.every', e) })));
	const monthOpts = $derived(Array.from({ length: 12 }, (_, i) => ({ value: i + 1, label: monthName(i + 1) })));
	const weekdayOpts = $derived([1, 2, 3, 4, 5, 6, 7].map((n) => ({ value: n, label: weekdayName(n) })));
	const dayOpts = Array.from({ length: 28 }, (_, i) => ({ value: i + 1, label: String(i + 1) }));
	const err = (prefix: string) => Object.entries(errs).find(([k]) => k === prefix || k.startsWith(`${prefix}.`))?.[1];
</script>

<div class="stack loose">
	<Field id="mp-name-{pack?.id ?? 'new'}" label={t('mp.name')} bind:value={form.name} maxlength={100} error={errs.name} />
	<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step }))} current={step} onpick={(n) => (step = n)} />

	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			if (step < STEPS.length) step++;
			else save();
		}}
	>
		{#if step === 1}
			<fieldset class="stack tight">
				<legend class="label">{t('mp.statements')}</legend>
				<div class="choices">
					{#each STANDARD as s (s)}
						<label class="check"><input type="checkbox" checked={form.standard.includes(s)} onchange={() => (form.standard = toggle(form.standard, s))} /><span>{tc('mp.std', s)}</span></label>
					{/each}
				</div>
				{#if err('standard')}<span class="err" role="alert">{tc('v', err('standard'))}</span>{/if}
			</fieldset>
			<fieldset class="stack tight">
				<legend class="label">{t('mp.saved_reports')}</legend>
				{#if reports.length}
					<div class="choices">
						{#each reports as r (r.id)}
							<label class="check"><input type="checkbox" checked={form.reports.includes(r.id)} onchange={() => (form.reports = toggle(form.reports, r.id))} /><span dir="auto">{r.name}</span></label>
						{/each}
					</div>
				{:else}
					<p class="hint">{t('mp.no_saved')}</p>
				{/if}
				{#if err('reports')}<span class="err" role="alert">{tc('v', err('reports'))}</span>{/if}
			</fieldset>
			<Picker id="mp-period-{pack?.id ?? 'new'}" label={t('mp.period')} bind:value={form.period} options={periodOpts} hint={t('mp.period_hint')} error={errs.period} />
		{:else if step === 2}
			<div class="grid c2">
				<Picker id="mp-every-{pack?.id ?? 'new'}" label={t('mp.every')} value={form.schedule.every} options={everyOpts} error={errs['schedule.every']} onchange={(v) => (form.schedule.every = v as PackDef['schedule']['every'])} />
				{#if form.schedule.every === 'week'}
					<Field id="mp-weekday-{pack?.id ?? 'new'}" label={t('mp.weekday')} bind:value={form.schedule.weekday} options={weekdayOpts} error={errs['schedule.weekday']} />
				{:else}
					<Field id="mp-day-{pack?.id ?? 'new'}" label={t('mp.day')} bind:value={form.schedule.day} options={dayOpts} hint={t(form.schedule.every === 'quarter' ? 'mp.day_hint_quarter' : 'mp.day_hint')} error={errs['schedule.day']} />
				{/if}
				{#if form.schedule.every === 'year'}
					<Field id="mp-month-{pack?.id ?? 'new'}" label={t('mp.month')} bind:value={form.schedule.month} options={monthOpts} error={errs['schedule.month']} />
				{/if}
			</div>
		{:else}
			<fieldset class="stack tight">
				<legend class="label">{t('mp.members')}</legend>
				<div class="choices">
					{#each members as m (m.user_id)}
						<label class="check">
							<input type="checkbox" checked={form.members.includes(m.user_id)} onchange={() => (form.members = toggle(form.members, m.user_id))} />
							<span class="stack tight"><span dir="auto">{m.name}</span><span class="small muted" dir="ltr">{m.email}</span></span>
						</label>
					{/each}
				</div>
				{#if err('members')}<span class="err" role="alert">{tc('v', err('members'))}</span>{/if}
			</fieldset>
			<Field id="mp-emails-{pack?.id ?? 'new'}" type="textarea" rows={3} label={t('mp.emails')} bind:value={emailsText} dir="ltr" placeholder="cfo@example.com" hint={t('mp.emails_hint')} error={err('emails')} optional />
			<fieldset class="stack tight">
				<legend class="label">{t('mp.formats')}</legend>
				<div class="row wrap">
					{#each ['pdf', 'xlsx'] as f (f)}
						<label class="check"><input type="checkbox" checked={form.formats.includes(f)} onchange={() => (form.formats = toggle(form.formats, f))} /><span>{tc('mp.format', f)}</span></label>
					{/each}
				</div>
				{#if errs.formats}<span class="err" role="alert">{tc('v', errs.formats)}</span>{/if}
			</fieldset>
		{/if}

		<div class="row between actions">
			<span class="row">
				{#if step > 1}<button type="button" class="btn" onclick={() => step--}>{t('common.back')}</button>{/if}
				{#if pack && step === STEPS.length}<button type="button" class="btn ghost danger" onclick={remove}><Icon name="trash" size={18} />{t('mp.delete')}</button>{/if}
			</span>
			<button type="submit" class="btn primary" disabled={busy}>
				{#if step < STEPS.length}{t('common.next')}{:else if busy}{t('common.loading')}{:else}{t('common.save')}{/if}
			</button>
		</div>
	</form>

	{#if pack}
		<section class="stack tight">
			<h3>{t('mp.history')}</h3>
			{#if !pack.deliveries.length}
				<p class="small muted">{t('mp.no_history')}</p>
			{:else}
				<div class="table-wrap">
					<table class="table">
						<thead>
							<tr><th>{t('mp.col.when')}</th><th>{t('mp.col.period')}</th><th>{t('mp.col.how')}</th><th>{t('mp.col.status')}</th><th class="num">{t('mp.col.recipients')}</th></tr>
						</thead>
						<tbody>
							{#each pack.deliveries as d (d.id)}
								<tr>
									<td>{dateTime(d.at)}</td>
									<td>{date(d.period_start)} – {date(d.period_end)}</td>
									<td>{tc('mp.trigger', d.trigger)}</td>
									<td>
										<span class="badge {d.status === 'sent' ? 'ok' : d.status === 'partial' ? 'warn' : 'danger'}">{tc('mp.status', d.status)}</span>
										{#if d.error}<span class="small muted">{tc('mp.err', d.error)}</span>{/if}
									</td>
									<td class="num">{d.recipients}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		</section>
	{/if}
</div>

<style>
	.choices {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
		column-gap: var(--s2);
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	h3 {
		font-size: 1rem;
	}
</style>
