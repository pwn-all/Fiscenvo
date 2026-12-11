<script lang="ts">
	// Create or edit a follow-up task. The server repeats every check.
	import { del, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { Deal, Member, Task } from '#lib/crm.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		task = null,
		members,
		customers,
		deals,
		customerId = '',
		dealId = '',
		onsaved,
		ondeleted
	}: {
		cid: string;
		task?: Task | null;
		members: Member[];
		customers: { id: string; name: string }[];
		deals: Deal[];
		customerId?: string;
		dealId?: string;
		onsaved: (t: Task) => void;
		ondeleted?: () => void;
	} = $props();

	const initial = () => {
		const s = task ? $state.snapshot(task) : null;
		return {
			title: s?.title ?? '',
			notes: s?.notes ?? '',
			due_date: s?.due_date ?? '',
			assignee_id: s?.assignee_id ?? app.me?.user.id ?? '',
			customer_id: s?.customer_id ?? customerId,
			deal_id: s?.deal_id ?? dealId,
			done: s?.done ?? false
		};
	};
	let d = $state(initial());
	let busy = $state(false);
	let error = $state('');
	let errors = $state<Record<string, string>>({});
	const readonly = !canWrite();
	const dealOptions = $derived(deals.filter((x) => !d.customer_id || x.customer_id === d.customer_id));

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		const body = {
			...d,
			notes: d.notes.trim() || null,
			due_date: d.due_date || null,
			assignee_id: d.assignee_id || null,
			customer_id: d.customer_id || null,
			deal_id: d.deal_id || null
		};
		busy = true;
		error = '';
		errors = {};
		try {
			onsaved(task ? await put<Task>(`/api/companies/${cid}/crm/tasks/${task.id}`, body) : await post<Task>(`/api/companies/${cid}/crm/tasks`, body));
		} catch (err) {
			error = errorText(err);
			errors = fieldErrors(err);
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (!task || !(await ask({ title: t('crm.delete_task'), body: t('trash.confirm_body'), confirm: t('trash.move'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/crm/tasks/${task.id}`);
			toast(t('trash.moved'));
			ondeleted?.();
		} catch (err) {
			toastError(err);
		}
	}
</script>

<form class="stack" onsubmit={submit} novalidate>
	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
	<fieldset class="stack plain" disabled={readonly}>
		<Field id="task-title" label={t('crm.task_title')} bind:value={d.title} error={errors.title} maxlength={300} />
		<div class="grid c2">
			<Field id="task-due" label={t('crm.task_due')} type="date" bind:value={d.due_date} optional error={errors.due_date} />
			<Field
				id="task-assignee"
				label={t('crm.task_assignee')}
				bind:value={d.assignee_id}
				error={errors.assignee_id}
				options={members.map((m) => ({ value: m.user_id, label: m.name }))}
			/>
			<Field
				id="task-customer"
				label={t('crm.f_customer')}
				bind:value={d.customer_id}
				error={errors.customer_id}
				options={[{ value: '', label: t('crm.no_customer') }, ...customers.map((c) => ({ value: c.id, label: c.name }))]}
			/>
			<Field
				id="task-deal"
				label={t('crm.task_deal')}
				bind:value={d.deal_id}
				error={errors.deal_id}
				options={[{ value: '', label: t('crm.no_deal') }, ...dealOptions.map((x) => ({ value: x.id, label: x.title }))]}
			/>
		</div>
		<Field id="task-notes" label={t('crm.task_notes')} type="textarea" rows={2} bind:value={d.notes} optional error={errors.notes} />
		{#if task}<label class="check"><input type="checkbox" bind:checked={d.done} /><span>{t('crm.task_done_label', { title: d.title })}</span></label>{/if}
		<p class="small muted">{t('crm.reminder_hint')}</p>
	</fieldset>
	{#if !readonly}
		<div class="row between">
			{#if task}<button type="button" class="btn ghost danger" onclick={remove}><Icon name="trash" size={16} />{t('trash.move')}</button>{:else}<span></span>{/if}
			<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>
		</div>
	{/if}
</form>

<style>
	.plain {
		border: 0;
		padding: 0;
		margin: 0;
		min-width: 0;
	}
</style>
