<script lang="ts">
	// Create or edit a recurring invoice: the invoice editor (template mode, issue date = first run)
	// plus the schedule and automation settings.
	import { untrack } from 'svelte';
	import { post, put } from '#lib/api.ts';
	import { app, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import type { Invoice, InvoiceInput } from '#lib/types.ts';
	import { FREQUENCIES, splitEmails, type Recurring, type RecurringIn } from '#lib/sales.ts';
	import { firstDate } from '#lib/schedules.ts';
	import { addDays } from '#lib/dates.ts';
	import InvoiceEditor from './InvoiceEditor.svelte';
	import Field from './Field.svelte';

	let { cid, existing = null, onreload }: { cid: string; existing?: Recurring | null; onreload?: () => Promise<void> } = $props();

	const initial = () => ({
		name: existing?.name ?? '',
		frequency: existing?.frequency ?? 'monthly',
		interval: String(existing?.interval ?? 1),
		end_date: existing?.end_date ?? '',
		max_runs: existing?.max_runs ? String(existing.max_runs) : '',
		due_days: existing?.due_days != null ? String(existing.due_days) : '',
		auto_issue: existing?.auto_issue ?? false,
		auto_send: existing?.auto_send ?? false,
		send_to: existing?.send_to.join(', ') ?? '',
		message: existing?.message ?? '',
		subscription: !!existing?.subscription,
		plan: existing?.subscription?.plan ?? ''
	});
	let s = $state(initial());
	let errors = $state<Record<string, string>>({});
	// The editor reads its initial value once; the page mounts this form after loading `existing`.
	const template = untrack(() => (existing ? ({ ...existing.template, issue_date: existing.start_date } as unknown as Invoice) : null));
	// A number field binds a number, or null once emptied.
	const int = (v: string | number | null) => (String(v ?? '').trim() ? Number(v) : undefined);

	async function save(input: InvoiceInput) {
		errors = {};
		const schedule = { frequency: s.frequency, interval: int(s.interval) ?? 1, max_runs: int(s.max_runs), end_date: s.end_date || undefined };
		// A cancelled subscription makes nothing from that day on, whatever the end date says.
		const cancelled = existing?.subscription?.cancelled_on;
		const end = [s.end_date, cancelled && addDays(cancelled, -1)].filter(Boolean).sort()[0];
		const start = await firstDate({ ...schedule, start_date: input.issue_date, end_date: end }, !s.auto_issue ? 'draft' : s.auto_send ? 'send' : 'issue', existing);
		if (!start) return;
		const body: RecurringIn = {
			updated_at: existing?.updated_at,
			name: s.name.trim() || undefined,
			template: { ...input, issue_date: start },
			...schedule,
			start_date: start,
			due_days: int(s.due_days),
			auto_issue: s.auto_issue,
			auto_send: s.auto_issue && s.auto_send,
			send_to: splitEmails(s.send_to),
			message: s.message.trim() || undefined,
			subscription: s.subscription ? { plan: s.plan.trim() } : undefined
		};
		try {
			const r = existing
				? await put<Recurring>(`/api/companies/${cid}/recurring/${existing.id}`, body)
				: await post<Recurring>(`/api/companies/${cid}/recurring`, body);
			toast(t('rec.saved'));
			return `/c/${cid}/recurring/${r.id}`;
		} catch (e) {
			// Schedule fields are shown here; the editor shows the rest.
			errors = Object.fromEntries(Object.entries(fieldErrors(e)).map(([k, v]) => [k.split('.')[0], v]));
			throw e;
		}
	}
</script>

{#snippet schedule()}
	<section class="card stack">
		<h2>{t('rec.schedule')}</h2>
		<div class="grid c3">
			<Field id="rec-freq" label={t('rec.frequency')} bind:value={s.frequency} options={FREQUENCIES.map((f) => ({ value: f, label: tc('recf', f) }))} error={errors.frequency} />
			<Field id="rec-int" label={t('rec.interval')} bind:value={s.interval} type="number" min="1" max="52" hint={t('rec.interval_hint')} error={errors.interval} />
			<Field id="rec-name" label={t('rec.name')} bind:value={s.name} optional hint={t('rec.name_hint')} error={errors.name} />
			<Field id="rec-end" label={t('rec.end')} type="date" bind:value={s.end_date} optional error={errors.end_date} />
			<Field id="rec-max" label={t('rec.max_runs')} type="number" min="1" max="1000" bind:value={s.max_runs} optional error={errors.max_runs} />
			<Field
				id="rec-due"
				label={t('rec.due_days')}
				type="number"
				min="0"
				max="365"
				bind:value={s.due_days}
				optional
				hint={t('rec.due_days_hint', { n: app.company?.profile.payment_terms_days ?? 30 })}
				error={errors.due_days}
			/>
		</div>
		<label class="check">
			<input type="checkbox" bind:checked={s.subscription} disabled={!!existing?.subscription} />
			<span class="stack tiny"><span>{t('sub.toggle')}</span><span class="hint">{t('sub.toggle_hint')}</span></span>
		</label>
		{#if s.subscription}
			<div class="grid c2"><Field id="rec-plan" label={t('sub.plan')} bind:value={s.plan} maxlength={100} error={errors.subscription} /></div>
		{/if}
		<h3 class="sub">{t('rec.automation')}</h3>
		<label class="check">
			<input type="checkbox" bind:checked={s.auto_issue} onchange={() => (s.auto_send &&= s.auto_issue)} />
			<span class="stack tiny"><span>{t('rec.auto_issue')}</span><span class="hint">{t('rec.auto_issue_hint')}</span></span>
		</label>
		{#if errors.auto_issue}<p class="err" role="alert">{tc('v', errors.auto_issue)}</p>{/if}
		<label class="check">
			<input type="checkbox" bind:checked={s.auto_send} disabled={!s.auto_issue} />
			<span class="stack tiny"><span>{t('rec.auto_send')}</span><span class="hint">{t('rec.auto_send_hint')}</span></span>
		</label>
		{#if errors.auto_send}<p class="err" role="alert">{tc('v', errors.auto_send)}</p>{/if}
		{#if s.auto_send}
			<div class="grid c2">
				<Field id="rec-to" label={t('rec.send_to')} bind:value={s.send_to} optional dir="ltr" hint={t('rec.send_to_hint')} error={errors.send_to} />
				<Field id="rec-msg" label={t('rec.message')} type="textarea" rows={2} bind:value={s.message} optional error={errors.message} />
			</div>
		{/if}
	</section>
{/snippet}

<InvoiceEditor {cid} invoice={template} mode="template" onsave={save} {onreload} extra={schedule} />

<style>
	.sub {
		font-size: 1rem;
		font-weight: 500;
		margin-block-start: var(--s1);
	}
	.tiny {
		gap: 2px;
	}
</style>
