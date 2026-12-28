<script lang="ts">
	// The session ended while a page is open (api.ts, state.svelte.ts): signing in over it keeps the page and what is
	// typed in it. The backdrop hides the page meanwhile, and only signing in or leaving closes the dialog.
	import { afterAuth, leavePage, pageOwner } from '#lib/auth.ts';
	import { signedOut } from '#lib/dialog.svelte.ts';
	import { giveFocusBack } from '#lib/focus.ts';
	import { app, loadMe } from '#lib/state.svelte.ts';
	import { discard, hasUnsaved } from '#lib/unsaved.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import type { User } from '#lib/types.ts';
	import SignInForm from './SignInForm.svelte';

	let el: HTMLDialogElement;
	const owner = pageOwner();
	const email = app.me?.user.email ?? '';

	$effect(() => {
		const dialog = el;
		dialog.showModal();
		return () => dialog.close();
	});

	async function signedIn(user: User) {
		if (user.id === owner) {
			await loadMe().catch(() => {}); // the page goes on with what it knew
			el.close(); // while it is on the page: the focus goes back to the field it was in
			signedOut.reason = null;
			giveFocusBack();
			return;
		}
		// Another person: nothing of this page is theirs.
		await leavePage();
		await afterAuth();
	}
	async function leave() {
		if (!hasUnsaved() || (await discard())) await leavePage();
	}
</script>

<dialog bind:this={el} aria-labelledby="again-title" oncancel={(e) => e.preventDefault()} onclose={() => signedOut.reason && el?.showModal()}>
	<div class="stack">
		<h2 id="again-title">{t('auth.again_title')}</h2>
		{#if email}<p class="small muted">{t('auth.again_sub', { email })}</p>{/if}
		<SignInForm idp="again-" reason={signedOut.reason} who={email} onsignedin={signedIn} />
		<button type="button" class="btn ghost block" onclick={leave}>{t('auth.again_leave')}</button>
	</div>
</dialog>

<style>
	dialog {
		width: min(440px, calc(100vw - 24px));
		max-height: calc(100dvh - 24px);
		padding: var(--s3);
		border: 1px solid var(--border);
		border-radius: 14px;
		background: var(--surface);
		color: var(--text);
	}
	dialog::backdrop {
		background: var(--bg);
	}
</style>
