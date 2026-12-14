<script lang="ts">
	import { dialog } from '#lib/dialog.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import Modal from './Modal.svelte';

	let open = $state(false);
	let password = $state('');
	const cur = $derived(dialog.current);

	$effect(() => {
		if (cur) {
			password = '';
			open = true;
		}
	});

	function finish(result: string | boolean) {
		cur?.resolve(result);
		dialog.current = null;
		open = false;
	}

	function submit(e: SubmitEvent) {
		e.preventDefault();
		if (cur?.password && !password) return;
		if (cur?.reason && password.trim().length < 3) return;
		finish(cur?.password ? password : cur?.reason ? password.trim() : true);
	}
</script>

<!-- Never guarded: asking here would replace the question being answered. -->
<Modal bind:open title={cur?.title ?? ''} dirty={false} onclose={() => dialog.current && finish(false)}>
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
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => finish(false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn {cur?.danger ? 'danger solid' : 'primary'}">{cur?.confirm ?? t('common.confirm')}</button>
		</div>
	</form>
</Modal>
