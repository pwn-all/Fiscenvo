<script lang="ts">
	// Settings → Email server: the mailbox where replies to outreach emails arrive (IMAP over TLS, owners
	// and admins only). The password is write-only: the server only says whether one is stored.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	type Mailbox = { configured: boolean; host?: string; port?: number; username?: string; folder?: string; has_password?: boolean };
	const blank = () => ({ host: '', port: 993, username: '', password: '', folder: 'INBOX' });

	let { cid }: { cid: string } = $props();
	const url = $derived(`/api/companies/${cid}/outreach/mailbox`);
	let current = $state<Mailbox | null>(null);
	let form = $state(blank());
	let errs = $state<Record<string, string>>({});
	let busy = $state<'' | 'save' | 'test' | 'remove'>('');

	function fill(m: Mailbox) {
		current = m;
		form = m.configured ? { host: m.host ?? '', port: m.port ?? 993, username: m.username ?? '', password: '', folder: m.folder ?? 'INBOX' } : blank();
	}

	onMount(async () => {
		try {
			fill(await get<Mailbox>(url));
		} catch (e) {
			toastError(e);
		}
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		errs = {};
		if (!form.host.trim()) errs.host = 'required';
		if (!form.username.trim()) errs.username = 'required';
		if (!form.password && !current?.has_password) errs.password = 'required';
		if (Object.keys(errs).length) return;
		busy = 'save';
		try {
			fill(await put<Mailbox>(url, { ...form, port: Number(form.port), password: form.password || null }));
			toast(t('out.mb_saved'));
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function test() {
		busy = 'test';
		try {
			const r = await post<{ messages: number }>(`${url}/test`);
			toast(t('out.mb_test_ok', { n: r.messages }));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}

	async function remove() {
		if (!(await ask({ title: t('out.mb_remove_title'), body: t('out.mb_remove_body'), confirm: t('out.mb_remove'), danger: true }))) return;
		busy = 'remove';
		try {
			await del(url);
			fill({ configured: false });
			toast(t('out.mb_removed'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = '';
		}
	}
</script>

<section class="card stack" aria-labelledby="mb-title">
	<h2 id="mb-title">{t('out.mb_title')}</h2>
	<p class="muted">{t('out.mb_intro')}</p>
	{#if !current}
		<div class="skeleton" style="height: 120px"></div>
	{:else}
		<div class="status row" class:on={current.configured}>
			<Icon name={current.configured ? 'check' : 'inbox'} size={18} />
			<span>{current.configured ? t('out.mb_status_on', { user: current.username ?? '', host: current.host ?? '' }) : t('out.mb_status_off')}</span>
		</div>
		<form class="stack" onsubmit={save} novalidate>
			<div class="grid host">
				<Field id="mb-host" label={t('out.mb_host')} bind:value={form.host} dir="ltr" placeholder="imap.example.ae" autocomplete="off" error={errs.host} />
				<Field id="mb-port" label={t('out.mb_port')} type="number" bind:value={form.port} dir="ltr" inputmode="numeric" min="1" max="65535" error={errs.port} />
			</div>
			<div class="grid c2">
				<Field id="mb-user" label={t('out.mb_username')} bind:value={form.username} dir="ltr" autocomplete="off" placeholder="billing@example.ae" error={errs.username} />
				<Field
					id="mb-pass"
					label={t('out.mb_password')}
					type="password"
					bind:value={form.password}
					dir="ltr"
					autocomplete="new-password"
					hint={current.has_password ? t('out.mb_password_set') : undefined}
					error={errs.password}
				/>
			</div>
			<Field id="mb-folder" label={t('out.mb_folder')} bind:value={form.folder} dir="ltr" error={errs.folder} />
			<p class="small muted row note"><Icon name="lock" size={16} /><span>{t('out.mb_tls_note')}</span></p>
			<div class="row end wrap">
				{#if current.configured}
					<button type="button" class="btn ghost danger" onclick={remove} disabled={!!busy}>{t('out.mb_remove')}</button>
					<button type="button" class="btn" onclick={test} disabled={!!busy}><Icon name="inbox" size={18} />{busy === 'test' ? t('common.loading') : t('out.mb_test')}</button>
				{/if}
				<button type="submit" class="btn primary" disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('common.save')}</button>
			</div>
		</form>
	{/if}
</section>

<style>
	.status {
		gap: 8px;
		align-items: center;
		padding: 10px 14px;
		border-radius: 12px;
		background: var(--surface-2, rgba(127, 127, 127, 0.08));
	}
	.status.on {
		color: var(--ok, inherit);
	}
	.grid.host {
		display: grid;
		gap: 12px;
		grid-template-columns: minmax(0, 1fr) 120px;
	}
	.note {
		gap: 8px;
		align-items: flex-start;
		flex-wrap: nowrap;
	}
	.note span {
		flex: 1;
		min-width: 0;
	}
	.wrap {
		flex-wrap: wrap;
		gap: 8px;
	}
	@media (max-width: 560px) {
		.grid.host {
			grid-template-columns: minmax(0, 1fr) 96px;
		}
	}
</style>
