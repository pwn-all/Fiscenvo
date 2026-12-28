<script lang="ts">
	// Accounting → Close (docs/LEDGER.md "Closing a period"): the checks of the period, own tasks, and closing the books to
	// its last day. A failing check or an open task leaves closing to an owner, with the reason.
	import { untrack } from 'svelte';
	import { ApiError, get, post, put } from '#lib/api.ts';
	import { canWrite, fieldErrors, isAdmin, isOwner, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { discard, guardUnsaved } from '#lib/unsaved.ts';
	import { closeTasks } from '#lib/ledger.ts';
	import { date, dateTime, today } from '#lib/format.ts';
	import type { CloseChecklist, CloseTask } from '#lib/types.ts';
	import ProviderBalance from '../ProviderBalance.svelte';
	import Field from '../Field.svelte';
	import Icon from '../Icon.svelte';

	let { cid, onchange }: { cid: string; onchange: () => void } = $props();
	// What to do with the accounts a check names; the others are clearing accounts on 1010.
	const ACCOUNTS: Record<string, 'cl.chk_archived' | 'cl.chk_sign'> = { bank_unreconciled: 'cl.chk_archived', reconciliation_not_signed: 'cl.chk_sign' };
	// The last day of the month before this one.
	const lastMonthEnd = () => {
		const d = new Date(today() + 'T00:00:00Z');
		d.setUTCDate(0);
		return d.toISOString().slice(0, 10);
	};
	let end = $state(lastMonthEnd());
	let c = $state<CloseChecklist | null>(null);
	let tasks = $state<CloseTask[]>([]);
	let members = $state<{ user_id: string; name: string }[]>([]);
	let busy = $state('');
	let reason = $state('');
	let needReason = $state(false);
	let errors = $state<Record<string, string>>({});

	let revision = 0;
	async function load(day: string) {
		const request = ++revision;
		c = null;
		needReason = false;
		reason = '';
		errors = {};
		if (!/^\d{4}-\d{2}-\d{2}$/.test(day)) return;
		try {
			const checklist = await get<CloseChecklist>(`/api/companies/${cid}/close/${day}`);
			if (request !== revision || day !== end) return;
			c = checklist;
			tasks = c.tasks.map((x) => ({ ...x }));
		} catch (e) {
			if (request === revision && day === end) toastError(e);
		}
	}
	// Tasks ticked, added or changed here and not saved yet.
	const unsaved = $derived(!!c && !c.closed && JSON.stringify(closeTasks(tasks)) !== JSON.stringify(closeTasks(c.tasks)));
	guardUnsaved(() => unsaved);
	let shown = ''; // the day whose checklist is on the screen
	async function change(day: string) {
		if (day === shown) return;
		if (unsaved && !(await discard())) {
			if (end === day) end = shown;
			return;
		}
		end = shown = day;
		load(day);
	}
	$effect(() => {
		const day = end;
		untrack(() => change(day));
	});
	$effect(() => {
		untrack(async () => {
			members = (await get<{ members: { user_id: string; name: string }[] }>(`/api/companies/${cid}/members`).catch(() => ({ members: [] }))).members;
		});
	});

	/** `true` when saved. */
	async function saveTasks() {
		busy = 'tasks';
		errors = {};
		try {
			c = await put<CloseChecklist>(`/api/companies/${cid}/close/${end}`, { tasks: closeTasks(tasks), updated_at: c?.updated_at });
			tasks = c.tasks.map((x) => ({ ...x }));
			toast(t('common.saved'));
			return true;
		} catch (e) {
			errors = fieldErrors(e);
			if (!Object.keys(errors).length) toastError(e);
			return false;
		} finally {
			busy = '';
		}
	}

	async function close() {
		// What is signed is what the screen shows: tasks not saved yet are saved first.
		if (unsaved && !(await saveTasks())) return;
		if (!(await ask({ title: t('cl.close_q', { date: date(end) }), body: t('cl.close_body', { date: date(end) }), confirm: t('cl.close'), danger: true }))) return;
		busy = 'close';
		errors = {};
		try {
			c = await post<CloseChecklist>(`/api/companies/${cid}/close/${end}/close`, { ...(needReason ? { reason } : {}), updated_at: c?.updated_at });
			tasks = c.tasks.map((x) => ({ ...x }));
			toast(t('cl.closed', { date: date(end) }));
			onchange();
		} catch (e) {
			if (e instanceof ApiError && e.error === 'close_checks_failed' && isOwner()) needReason = true;
			errors = fieldErrors(e);
			if (!Object.keys(errors).length) toastError(e);
		} finally {
			busy = '';
		}
	}
	const blocking = $derived(c?.checks.filter((x) => x.blocking) ?? []);
	const review = $derived(c?.checks.filter((x) => !x.blocking) ?? []);
</script>

<div class="stack">
<section class="card stack">
	<div class="stack tight">
		<h2>{t('cl.title')}</h2>
		<p class="small muted">{t('cl.hint')}</p>
	</div>
	<div class="grid c2">
		<Field id="cl-end" label={t('cl.period_end')} type="date" bind:value={end} disabled={!!busy} hint={c ? t('cl.covers', { from: date(c.period_start), to: date(c.period_end) }) : undefined} />
	</div>
	{#if c?.closed}<div class="alert ok" role="status"><Icon name="lock" size={16} /> {t('cl.closed', { date: date(c.books_closed_until ?? end) })}</div>{/if}
	{#if c?.signed}<p class="small muted">{t('cl.signed', { name: c.signed.by, date: dateTime(c.signed.at) })}{c.signed.override_reason ? ` · ${c.signed.override_reason}` : ''}</p>{/if}
	{#each c?.signed_before ?? [] as s, i (i)}<p class="small muted">{t('cl.signed_before', { name: s.by, date: s.at ? dateTime(s.at) : '' })}{s.override_reason ? ` · ${s.override_reason}` : ''}</p>{/each}
</section>

{#if !c}
	<div class="skeleton" style="height: 200px"></div>
{:else}
	{#each [{ title: t('cl.blocking'), list: blocking }, { title: t('cl.review'), list: review }] as group (group.title)}
		<section class="card flush">
			<div class="card-title pad"><h2>{group.title}</h2></div>
			<ul class="list">
				{#each group.list as x (x.key)}
					<li class="list-item row between check">
						<span class="row tight-gap grow">
							<span class="mark" class:ok={x.ok} class:bad={!x.ok && x.blocking} aria-hidden="true"><Icon name={x.ok ? 'check' : 'alert'} size={16} /></span>
							<span class="stack tight">{tc('cl.chk', x.key, { amount: x.amount ?? '' })}
								{#if !x.ok && x.remaining}
									{#if x.half_capital}<span class="small">{t('cl.reserve_half', { half: x.half_capital })}</span>{/if}
									<span class="small">{t('cl.reserve_journal', { amount: x.remaining })}</span>
								{/if}
								{#if x.comparison}<ProviderBalance balance={x.comparison} />{/if}{#if !x.ok && x.accounts?.length}<span class="small muted">{t(ACCOUNTS[x.key] ?? 'cl.chk_accounts', { names: x.accounts.join(', ') })}</span>{/if}</span>
						</span>
						{#if !x.ok}<span class="badge {x.blocking ? 'danger' : 'warn'}">{x.count}</span><a class="btn sm" href={x.href}>{t('cl.view')}</a>{/if}
					</li>
				{/each}
			</ul>
		</section>
	{/each}

	<section class="card stack">
		<h2>{t('cl.tasks')}</h2>
		{#each tasks as task, i (i)}
			<div class="grid c3 task">
				<Field id="cl-task-{i}" label={t('cl.task')} bind:value={task.title} maxlength={200} readonly={c.closed || !!busy || !canWrite()} error={errors[`tasks.${i}.title`]} />
				<Field id="cl-who-{i}" label={t('cl.assignee')} bind:value={task.assignee} options={[{ value: '', label: '—' }, ...members.map((m) => ({ value: m.user_id, label: m.name }))]} disabled={c.closed || !!busy || !canWrite()} />
				<label class="check done"><input type="checkbox" checked={task.status === 'done'} disabled={c.closed || !!busy || !canWrite()} onchange={(e) => (task.status = e.currentTarget.checked ? 'done' : 'open')} /><span>{t('cl.done')}{task.done_by ? ` · ${task.done_by}` : ''}</span></label>
			</div>
		{/each}
		{#if canWrite() && !c.closed}
			<div class="row wrap">
				<button class="btn" disabled={!!busy} onclick={() => (tasks = [...tasks, { title: '', assignee: null, status: 'open' }])}><Icon name="plus" size={16} />{t('cl.add_task')}</button>
				<button class="btn" onclick={saveTasks} disabled={!!busy}>{busy === 'tasks' ? t('common.loading') : t('cl.save')}</button>
			</div>
		{/if}
	</section>

	{#if isAdmin() && !c.closed}
		<section class="card stack">
			{#if needReason}
				<Field id="cl-reason" label={t('cl.reason')} type="textarea" rows={2} bind:value={reason} maxlength={500} error={errors.reason} />
			{/if}
			<div class="row end">
				<button class="btn primary" onclick={close} disabled={!!busy || end > today()}>
					<Icon name="lock" size={18} />{busy === 'close' ? t('common.loading') : needReason ? t('cl.override') : t('cl.close')}
				</button>
			</div>
		</section>
	{/if}
{/if}
</div>

<style>
	.pad {
		padding: var(--s2) var(--s2) 0;
		margin-block-end: var(--s1);
	}
	@media (min-width: 640px) {
		.pad {
			padding: var(--s3) var(--s3) 0;
		}
	}
	.check {
		gap: var(--s2);
	}
	.tight-gap {
		gap: 8px;
		align-items: center;
	}
	.mark {
		display: inline-flex;
		color: var(--warn);
	}
	.mark.ok {
		color: var(--ok);
	}
	.mark.bad {
		color: var(--danger);
	}
	.task {
		align-items: end;
		padding-block-end: var(--s2);
		border-block-end: 1px solid var(--border);
	}
	.done {
		padding-block-end: 10px;
	}
	.wrap {
		flex-wrap: wrap;
		gap: var(--s1);
	}
</style>
