<script lang="ts">
	// Plugin buttons for a page (an invoice, a customer, the dashboard…): one button, or a "Plugins" menu when there
	// are several. Critical actions and steps come back with 409 confirmation_required, one at a time: confirmed, the
	// action runs on to the next. What a plugin returns is shown as data under its name, never followed as
	// instructions (docs/PLUGINS.md).
	import { untrack } from 'svelte';
	import { ApiError, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { i18n, t } from '#lib/i18n/index.svelte.ts';
	import { loc, type ActionContext, type ActionResult, type PluginAction } from '#lib/plugins.ts';
	import { canWrite, toast, toastError } from '#lib/state.svelte.ts';
	import { isHttpsUrl } from '#lib/validators.ts';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';

	let { cid, context, recordId, ondone }: { cid: string; context: ActionContext; recordId?: string; ondone?: () => void } = $props();
	const uid = $props.id();

	let actions = $state<PluginAction[]>([]);
	let busy = $state(false);
	let result = $state<{ title: string; name: string; r: ActionResult } | null>(null);
	let menu = $state<HTMLDivElement>();

	$effect(() => {
		const path = `/api/companies/${cid}/plugins/actions?context=${context}`;
		if (!canWrite()) return;
		// No plugins, plugins off or no access: simply no buttons.
		untrack(() => get<PluginAction[]>(path).then((a) => (actions = a), () => (actions = [])));
	});

	const label = (a: PluginAction) => loc(a.label, i18n.locale);

	async function run(a: PluginAction, confirmed?: { confirmation?: string }) {
		menu?.hidePopover();
		busy = true;
		try {
			const r = await post<ActionResult>(`/api/companies/${cid}/plugins/${a.install}/actions/${a.action}`, { record_id: recordId, confirm: confirmed ? true : undefined, confirmation: confirmed?.confirmation });
			const link = r.link && isHttpsUrl(r.link) ? r.link : undefined;
			ondone?.();
			if (link || r.table?.columns.length) result = { title: label(a), name: a.name, r: { ...r, link } };
			else toast(r.message ? `${a.name}: ${r.message}` : t('plg.done', { label: label(a) }));
		} catch (e) {
			if (e instanceof ApiError && e.error === 'confirmation_required') {
				busy = false;
				const summary = typeof e.data.summary === 'string' ? e.data.summary : '';
				const confirmation = typeof e.data.confirmation === 'string' ? e.data.confirmation : undefined;
				if (await ask({ title: t('plg.confirm_title', { label: label(a) }), body: summary, confirm: t('plg.confirm_run') })) await run(a, { confirmation });
				else if (confirmed) ondone?.(); // the steps confirmed before stay done
			} else {
				toastError(e);
				if (confirmed) ondone?.();
			}
		} finally {
			busy = false;
		}
	}

	/** The menu is a popover in the top layer: place it under its button (works in RTL too). */
	function place(e: ToggleEvent) {
		if (e.newState !== 'open' || !menu) return;
		const r = document.querySelector(`[popovertarget="${menu.id}"]`)!.getBoundingClientRect();
		menu.style.top = `${r.bottom + 8}px`;
		const start = document.dir === 'rtl' ? innerWidth - r.right : r.left;
		menu.style.insetInlineStart = `${Math.max(12, Math.min(start, innerWidth - menu.offsetWidth - 12))}px`;
	}
</script>

{#if actions.length === 1}
	<button type="button" class="btn" onclick={() => run(actions[0])} disabled={busy} title={actions[0].name}>
		<Icon name="box" size={18} />{label(actions[0])}
	</button>
{:else if actions.length > 1}
	<button type="button" class="btn" popovertarget="{uid}-menu" disabled={busy}><Icon name="box" size={18} />{t('plg.menu')}<Icon name="down" size={16} /></button>
	<div popover id="{uid}-menu" class="pmenu" bind:this={menu} ontoggle={place}>
		{#each actions as a (a.install + a.action)}
			<button type="button" class="item" onclick={() => run(a)}>
				<span class="stack grow">
					<span>{label(a)}</span>
					<span class="small muted">{a.name}</span>
				</span>
				{#if a.critical}<Icon name="lock" size={16} />{/if}
			</button>
		{/each}
	</div>
{/if}

<Modal open={result !== null} title={result ? `${result.name} · ${result.title}` : ''} wide onclose={() => (result = null)}>
	{#if result}
		<div class="stack">
			<p class="small muted">{t('plg.result_note', { name: result.name })}</p>
			{#if result.r.message}<p class="msg">{result.r.message}</p>{/if}
			{#if result.r.link}
				<div><a class="btn" href={result.r.link} target="_blank" rel="noopener noreferrer"><Icon name="arrow" size={18} />{t('plg.open_link')}</a></div>
			{/if}
			{#if result.r.table?.columns.length}
				<div class="table-wrap">
					<table class="table">
						<thead><tr>{#each result.r.table.columns as c, i (i)}<th>{c}</th>{/each}</tr></thead>
						<tbody>
							{#each result.r.table.rows as row, i (i)}<tr>{#each row as cell, j (j)}<td>{cell ?? ''}</td>{/each}</tr>{/each}
						</tbody>
					</table>
				</div>
			{/if}
			<div class="row end"><button type="button" class="btn primary" onclick={() => (result = null)}>{t('common.close')}</button></div>
		</div>
	{/if}
</Modal>

<style>
	.pmenu {
		position: fixed;
		inset: auto;
		margin: 0;
		width: min(300px, calc(100vw - 24px));
		padding: 8px;
		border: 1px solid var(--border);
		border-radius: 20px;
		background: var(--surface);
		color: var(--text);
		box-shadow: 0 30px 60px -20px rgb(0 0 0 / 0.6);
	}
	.item {
		display: flex;
		align-items: center;
		gap: 12px;
		width: 100%;
		min-height: 46px;
		padding: 6px 12px;
		border: 0;
		border-radius: 14px;
		background: none;
		color: var(--text);
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.item:hover,
	.item:focus-visible {
		background: var(--surface-2);
	}
	.item .stack {
		gap: 2px;
	}
	.msg {
		white-space: pre-line;
		overflow-wrap: anywhere;
	}
</style>
