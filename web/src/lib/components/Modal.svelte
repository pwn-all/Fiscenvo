<script lang="ts">
	import { tick, untrack, type Snippet } from 'svelte';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { modals, saved } from '#lib/dialog.svelte.ts';
	import { discard, guardUnsaved, reloadBehind } from '#lib/unsaved.ts';
	import { endUnanswered } from '#lib/api.ts';
	import { isEdit, lightDismiss } from '#lib/dismiss.ts';
	import { hiddenProblems, problemsIn, type Problem } from '#lib/refusal.ts';
	import Icon from './Icon.svelte';

	let {
		open = $bindable(false),
		title,
		wide = false,
		dirty,
		children,
		onclose
	}: {
		open: boolean;
		title: string;
		wide?: boolean;
		/** Whether closing by hand would lose work; by default any edit made since the modal opened. */
		dirty?: boolean;
		children: Snippet;
		onclose?: () => void;
	} = $props();

	const uid = $props.id();
	let el: HTMLDialogElement;
	/** The forms here with something typed (null: fields outside a form), and those sent, until what they hold is saved. */
	const [typed, sent] = [new Set<HTMLFormElement | null>(), new Set<HTMLFormElement>()];
	const note = (e: Event) => void (isEdit(e) && typed.add((e.target as Element).closest('form')));
	/** A form taken away took what was typed there along. */
	const edited = () => [...typed, ...sent].some((f) => !f || f.isConnected);
	$effect(() => {
		if (saved.from.dialog !== el) return;
		if (sent.size) sent.clear();
		else typed.delete(null);
	});
	function submitted(e: SubmitEvent) {
		[problems, hidden] = [null, []];
		// One sent before and not saved (refused) is unsaved work again.
		for (const f of sent) typed.add(f);
		sent.clear();
		if (typed.delete(e.target as HTMLFormElement)) sent.add(e.target as HTMLFormElement);
	}
	/** Field errors of a refused form here, listed at the top (null: none shown). */
	let problems = $state<Problem[] | null>(null);
	/** Of them, the refused fields no control here shows: named, after the others. */
	let hidden: Problem[] = [];

	$effect(() => {
		if (open && !el.open) {
			typed.clear();
			sent.clear();
			problems = null;
			el.showModal();
			untrack(() => (modals.open = [...modals.open.filter((d) => d !== el), el]));
		}
		if (!open && el.open) {
			el.close();
			untrack(gone);
		}
	});
	$effect(() => () => untrack(gone));
	/** Closed: what was sent from here without an answer is settled, and what was behind may load again. */
	function gone() {
		modals.open = modals.open.filter((d) => d !== el);
		endUnanswered((w) => w.dialog === el);
	}

	// A form here refused with field errors (state.svelte.ts `toastError`): list them at the top, each linked to its
	// field, and move to the first. The list follows the fields (the page clears them when it sends again).
	let seen = modals.refused;
	$effect(() => {
		if (modals.refused === seen) return;
		seen = modals.refused;
		if (untrack(() => open && modals.open.at(-1) === el)) void tick().then(refused);
	});
	function refused() {
		// A collapsed section holding a refused field opens.
		for (const d of el.querySelectorAll<HTMLDetailsElement>('details:not([open])')) if (d.querySelector('[aria-invalid="true"]')) d.open = true;
		const shown = problemsIn(el);
		hidden = hiddenProblems(modals.fields, shown, (code) => tc('v', code));
		problems = [...shown, ...hidden];
		if (shown[0]) go(shown[0].id);
	}
	function go(id: string) {
		const field = el.querySelector<HTMLElement>(`[id="${id}"]`);
		field?.scrollIntoView({ block: 'center' });
		field?.focus({ preventScroll: true });
	}
	$effect(() => {
		if (!problems) return;
		const watch = new MutationObserver(() => {
			const now = problemsIn(el);
			if (problems?.length && !now.length && !hidden.length) problems = null;
			else if (problems?.length) problems = [...now, ...hidden];
		});
		watch.observe(el, { subtree: true, attributes: true, attributeFilter: ['aria-invalid'] });
		return () => watch.disconnect();
	});

	/** The user closes (backdrop, Esc, ×, swipe): unsaved work is discarded only once they agree. Code closing never asks. */
	async function dismiss() {
		if ((dirty ?? edited()) && !(await discard())) return;
		open = false;
	}

	// Back, a link or reloading asks the same question. A form that saved and moves on (`goto`) does not.
	guardUnsaved((how) => how !== 'goto' && open && (dirty ?? edited()));

	$effect(() => lightDismiss(el, dismiss));
</script>

<!-- Native <dialog>: focus trap, Esc and inert background for free. -->
<dialog
	bind:this={el}
	class:wide
	aria-labelledby="{uid}-title"
	oninput={note}
	onchange={note}
	onkeydown={(e) => {
		// Esc on unsaved work asks first. Handled on keydown: browsers let a page cancel `cancel` only once per user activation.
		if (e.key === 'Escape' && (dirty ?? edited()) && !e.defaultPrevented && !el.querySelector(':popover-open')) {
			e.preventDefault();
			dismiss();
		}
	}}
	oncancel={(e) => {
		// Other close requests (the Android back gesture).
		if (dirty ?? edited()) {
			e.preventDefault();
			dismiss();
		}
	}}
	onsubmit={submitted}
	onclose={(e) => {
		if (e.currentTarget.open) return; // the event comes late: it is open again, with the next question
		open = false;
		gone();
		onclose?.();
		reloadBehind();
	}}
>
	{#if open}
		<header data-handle>
			<h2 id="{uid}-title">{title}</h2>
			<button type="button" class="btn ghost icon" aria-label={t('common.close')} onclick={dismiss}>
				<Icon name="x" />
			</button>
		</header>
		<div class="body">
			{#if problems}
				<div class="alert danger summary" role="alert">
					<strong>{t('err.validation_failed')}</strong>
					{#if problems.length}
						<ul>
							{#each problems as p (p.id || p.label)}
								<li>
									{#if p.id}<a href="#{p.id}" onclick={(e) => (e.preventDefault(), go(p.id))}>{p.label || p.message}</a>{:else}<strong>{p.label}</strong>{/if}{#if p.label && p.message}: {p.message}{/if}
								</li>
							{/each}
						</ul>
					{/if}
				</div>
			{/if}
			{@render children()}
		</div>
	{/if}
</dialog>

<style>
	dialog {
		width: min(520px, calc(100vw - 24px));
		max-height: calc(100dvh - 24px);
		padding: 0;
		border: 1px solid var(--border);
		border-radius: 14px;
		background: var(--surface);
		color: var(--text);
		box-shadow: 0 20px 60px rgb(0 0 0 / 0.25);
	}
	dialog.wide {
		width: min(860px, calc(100vw - 24px));
	}
	dialog::backdrop {
		background: rgb(9 9 11 / 0.45);
		backdrop-filter: blur(2px);
	}
	/* The title and × stay in sight while a long form scrolls. */
	header {
		position: sticky;
		top: 0;
		z-index: 1;
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		padding: 12px 12px 4px var(--s3);
		background: var(--surface);
	}
	.body {
		padding: var(--s2) var(--s3) var(--s3);
	}
	.summary {
		margin-block-end: var(--s2);
	}
	.summary ul {
		margin: 6px 0 0;
		padding-inline-start: 20px;
	}
	.summary a {
		color: inherit;
		font-weight: 550;
	}
	@media (max-width: 639px) {
		/* A bottom sheet with backdrop left above it to tap; its header is the handle to swipe it down. */
		dialog {
			margin-block-end: 0;
			width: 100vw;
			max-width: 100vw;
			max-height: 88dvh;
			border-radius: 16px 16px 0 0;
		}
		.body {
			padding: var(--s2);
			padding-block-end: calc(var(--s2) + env(safe-area-inset-bottom));
		}
		header {
			padding-block-start: 18px;
			padding-inline-start: var(--s2);
			touch-action: none;
		}
		header::before {
			content: '';
			position: absolute;
			top: 6px;
			inset-inline-start: calc(50% - 20px);
			width: 40px;
			height: 5px;
			border-radius: 3px;
			background: var(--surface-3);
		}
	}
</style>
