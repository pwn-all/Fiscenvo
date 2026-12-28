<script lang="ts">
	import { tick, untrack } from 'svelte';
	import { dialog } from '#lib/dialog.svelte.ts';
	import { giveFocusBack } from '#lib/focus.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import Modal from './Modal.svelte';

	let open = $state(false);
	let password = $state('');
	let day = $state('');
	const cur = $derived(dialog.current);

	$effect(() => {
		if (cur) {
			answer?.(); // asked again before the last one had closed
			answer = null;
			password = '';
			day = cur.date?.value ?? '';
			if (untrack(() => open)) {
				// Another question is still open, maybe under a later window (the sign-in over the page): opened anew, this
				// one is on top.
				open = false;
				void tick().then(() => (open = true));
			} else open = true;
		}
	});

	function finish(result: string | boolean) {
		const asked = cur;
		dialog.current = null;
		open = false;
		answer = () => asked?.resolve(result);
	}
	/** Given once closed: what is sent on it belongs to the form or page that asked, not to this dialog (api.ts). */
	let answer: (() => void) | null = null;
	function closed() {
		if (dialog.current) finish(false);
		answer?.();
		answer = null;
		giveFocusBack();
	}

	function submit(e: SubmitEvent) {
		e.preventDefault();
		if (cur?.password && !password) return;
		if (cur?.reason && password.trim().length < 3) return;
		if (cur?.date) return finish(day); // the browser refuses an empty one, or one before `min`
		finish(cur?.password ? password : cur?.reason ? password.trim() : true);
	}
</script>

<!-- Never guarded: asking here would replace the question being answered. -->
<Modal bind:open title={cur?.title ?? ''} dirty={false} onclose={closed}>
	<form class="stack" onsubmit={submit}>
		{#if cur?.body}<p class="muted">{cur.body}</p>{/if}
		{#if cur?.password}
			<div class="field">
				<label for="confirm-password">{t('team.password_prompt')}</label>
				<!-- svelte-ignore a11y_autofocus -->
				<input id="confirm-password" type="password" autocomplete="current-password" bind:value={password} autofocus required />
			</div>
		{:else if cur?.reason}
			<div class="field">
				<label for="confirm-reason">{cur.reason}</label>
				<!-- svelte-ignore a11y_autofocus -->
				<textarea id="confirm-reason" rows="3" maxlength="500" bind:value={password} autofocus required minlength="3"></textarea>
			</div>
		{:else if cur?.date}
			<div class="field">
				<label for="confirm-date">{cur.date.label}</label>
				<input id="confirm-date" type="date" min={cur.date.min} bind:value={day} required={!cur.date.optional} />
			</div>
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => finish(false)}>{t('common.cancel')}</button>
			{#if cur?.other}<button type="button" class="btn" onclick={() => finish('other')}>{cur.other}</button>{/if}
			<button type="submit" class="btn {cur?.danger ? 'danger solid' : 'primary'}">{cur?.confirm ?? t('common.confirm')}</button>
		</div>
	</form>
</Modal>
