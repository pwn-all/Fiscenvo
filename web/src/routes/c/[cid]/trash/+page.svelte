<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { ApiError, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import type { TrashItem, TrashType } from '#lib/types.ts';
	import Icon, { type IconName } from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	let items = $state<TrashItem[] | null>(null);
	let error = $state('');
	let busy = $state<string | null>(null);

	$effect(() => {
		const id = cid;
		untrack(async () => {
			items = null;
			try {
				items = await get<TrashItem[]>(`/api/companies/${id}/trash`);
			} catch (e) {
				error = errorText(e);
			}
		});
	});

	const icons: Record<TrashType, IconName> = { customer: 'users', invoice: 'file', expense: 'receipt', document: 'upload', file: 'file', folder: 'folder' };
	const daysLeft = (purge: string) => Math.max(0, Math.ceil((new Date(purge).getTime() - Date.now()) / 86_400_000));

	async function restore(it: TrashItem) {
		busy = it.id;
		try {
			const path = `/api/companies/${cid}/trash/${it.type}/${it.id}/restore`;
			try {
				await post(path);
			} catch (e) {
				if (!(e instanceof ApiError && e.error === 'duplicate' && it.type === 'expense')) throw e;
				if (!(await ask({ title: t('exp.duplicate_title'), body: t('exp.duplicate_body'), confirm: t('exp.duplicate_confirm') }))) return;
				await post(path, { allow_duplicate: true });
			}
			items = (items ?? []).filter((x) => x.id !== it.id);
			toast(t('trash.restored'));
		} catch (e) {
			if (e instanceof ApiError && e.error === 'period_locked') toast(t('trash.locked'), 'err');
			else toastError(e);
		} finally {
			busy = null;
		}
	}
</script>

<svelte:head><title>{t('trash.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('trash.title')}</h1>
			<p class="muted small">{t('trash.sub')} {t('trash.sub_kept')}</p>
		</div>
	</div>

	<section class="card flush" aria-live="polite">
		{#if error}
			<div class="alert danger" role="alert">{error}</div>
		{:else if !items}
			<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 44px"></div>{/each}</div>
		{:else if !items.length}
			<div class="empty">
				<h3>{t('trash.empty')}</h3>
				<p>{t('trash.empty_sub')}</p>
			</div>
		{:else}
			<ul class="list">
				{#each items as it (it.type + it.id)}
					<li class="list-item">
						<span class="type" aria-hidden="true"><Icon name={icons[it.type]} /></span>
						<span class="grow stack tight">
							<span class="strong">{it.label}</span>
							<span class="small muted">
								{tc('trash.type', it.type)} · {t('trash.deleted', { when: dateTime(it.deleted_at) })}{#if it.deleted_by}{' · '}{it.deleted_by}{/if}
							</span>
							{#if it.purge_at}
								<span class="small muted">{t('trash.purge', { date: date(it.purge_at), days: daysLeft(it.purge_at) })}</span>
							{:else}
								<span class="small muted"><span class="badge info">{t('trash.voided')}</span> {t('trash.kept')}</span>
							{/if}
						</span>
						{#if canWrite()}
							<button class="btn sm" onclick={() => restore(it)} disabled={busy === it.id}>
								<Icon name="refresh" size={16} />{busy === it.id ? t('common.loading') : t('trash.restore')}
							</button>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>
</div>

<style>
	.type {
		display: grid;
		place-items: center;
		width: 40px;
		height: 40px;
		border-radius: 10px;
		background: var(--surface-2);
		color: var(--muted);
		flex: none;
	}
</style>
