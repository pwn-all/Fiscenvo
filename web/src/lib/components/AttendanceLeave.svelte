<script lang="ts">
	// Leave for managers (docs/ATTENDANCE.md): each employee's balances under the Labour Law, every request, and
	// leave recorded on someone's behalf (a sick day phoned in), approved at once.
	import { untrack } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import { LEAVE_KINDS, type Balances, type LeaveRequest, type Moved } from '#lib/attendance.ts';
	import Field from './Field.svelte';
	import LeaveMoved from './LeaveMoved.svelte';
	import Picker from './Picker.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	const base = $derived(`/api/companies/${cid}/attendance/leave`);
	type Data = { requests: LeaveRequest[]; balances: (Balances & { employee_id: string; name: string })[]; annual_leave_days: 'calendar' | 'working' | null };
	let data = $state<Data | null>(null);
	let error = $state('');
	let busy = $state(false);

	async function load() {
		try {
			data = await get<Data>(base);
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		cid;
		untrack(load);
	});

	const tone: Record<string, string> = { pending: 'warn', approved: 'ok', rejected: 'danger', cancelled: '' };
	let open = $state(false);
	let form = $state({ employee_id: '', kind: 'sick', from: '', to: '', paid: true, note: '' });
	let errors = $state<Record<string, string>>({});
	let moved = $state<Moved[]>([]);
	const people = $derived((data?.balances ?? []).map((b) => ({ value: b.employee_id, label: b.name })));
	const kinds = $derived(LEAVE_KINDS.map((k) => ({ value: k, label: t(`att.leave.${k}`), hint: t(`att.leave_hint.${k}`) })));

	async function record(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		try {
			const saved = await post<{ moved?: Moved[] }>(base, { ...form, to: form.to || form.from, note: form.note.trim() || null });
			moved = saved.moved ?? [];
			open = false;
			toast(t('att.leave_recorded'));
			load();
		} catch (err) {
			errors = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}
	async function cancel(l: LeaveRequest) {
		try {
			await del(`${base}/${l.id}`);
			toast(t('att.leave_cancelled'));
			load();
		} catch (e) {
			toastError(e);
		}
	}
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !data}
	<div class="skeleton" style="height: 220px"></div>
{:else}
	<div class="stack loose">
		{#if !data.annual_leave_days}<div class="alert warn" role="status">{t('att.choose_counting')}</div>{/if}
		<LeaveMoved {moved} />
		<section class="card flush" aria-labelledby="att-bal">
			<div class="row between pad">
				<h2 id="att-bal" class="card-title">{t('att.balances')}</h2>
				{#if canWrite('attendance')}<button type="button" class="btn" onclick={() => { form = { employee_id: people[0]?.value ?? '', kind: 'sick', from: '', to: '', paid: true, note: '' }; errors = {}; open = true; }}><Icon name="plus" size={18} />{t('att.record_leave')}</button>{/if}
			</div>
			<div class="table-wrap">
				<table class="table">
					<thead>
						<tr>
							<th>{t('att.employee')}</th>
							<th class="num">{t('att.accrued_h')}</th>
							<th class="num">{t('att.annual_taken')}</th>
							<th class="num">{t('att.pending')}</th>
							<th class="num">{t('att.annual_balance')}</th>
							<th class="num">{t('att.sick_used')}</th>
						</tr>
					</thead>
					<tbody>
						{#each data.balances as b (b.employee_id)}
							<tr>
								<td class="strong">{b.name}</td>
								<td class="num">{b.annual.accrued}{#if Number(b.annual.adjustment)}{' '}<span class="small muted">({Number(b.annual.adjustment) > 0 ? '+' : ''}{b.annual.adjustment})</span>{/if}</td>
								<td class="num">{b.annual.taken}{#if Number(b.annual.encashed)}{' '}<span class="small muted">({t('att.encashed', { n: b.annual.encashed })})</span>{/if}</td>
								<td class="num">{b.annual.pending}</td>
								<td class="num strong">{b.annual.balance}</td>
								<td class="num">{b.sick.full + b.sick.half + b.sick.unpaid} / {b.sick.max}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		</section>
		<p class="small muted">{t('att.balances_hint')}</p>

		<section class="card flush" aria-labelledby="att-reqs">
			<h2 id="att-reqs" class="card-title pad">{t('att.requests')}</h2>
			{#if !data.requests.length}
				<p class="empty small muted">{t('att.no_requests')}</p>
			{:else}
				<ul class="list">
					{#each data.requests as l (l.id)}
						<li class="list-item">
							<span class="grow stack tight">
								<span class="strong">{l.name} · {t(`att.leave.${l.kind}`)} · {t('att.days_n', { n: l.days })}</span>
								<span class="small muted">{date(l.from)}{#if l.to !== l.from}{' – '}{date(l.to)}{/if}{#if l.decision}{' · '}{l.decision.by_name}{/if}{#if l.decision?.comment}{' · '}“{l.decision.comment}”{/if}</span>
							</span>
							<span class="badge {tone[l.status]}">{tc('att.status', l.status)}</span>
							{#if canWrite('attendance') && (l.status === 'pending' || l.status === 'approved')}
								<button type="button" class="btn ghost sm" onclick={() => cancel(l)}>{t('att.cancel')}</button>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	</div>

	<Modal bind:open title={t('att.record_leave')}>
		<form class="stack" onsubmit={record} novalidate>
			<Picker id="rl-who" field="employee_id" label={t('att.employee')} bind:value={form.employee_id} options={people} error={errors.employee_id} />
			<Picker id="rl-kind" label={t('att.leave_kind')} bind:value={form.kind} options={kinds} error={errors.kind} />
			<div class="grid c2">
				<Field id="rl-from" label={t('att.from')} type="date" bind:value={form.from} error={errors.from} />
				<Field id="rl-to" label={t('att.to')} type="date" bind:value={form.to} optional error={errors.to} />
			</div>
			{#if form.kind === 'other'}
				<label class="check"><input type="checkbox" bind:checked={form.paid} />{t('att.paid_leave')}</label>
			{/if}
			<Field id="rl-note" label={t('att.note')} type="textarea" rows={2} bind:value={form.note} optional />
			<div class="row end">
				<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
				<button type="submit" class="btn primary" disabled={busy || !form.from || !form.employee_id}>{t('common.save')}</button>
			</div>
		</form>
	</Modal>
{/if}

<style>
	.pad {
		padding: var(--s2) var(--s2) 0;
	}
</style>
