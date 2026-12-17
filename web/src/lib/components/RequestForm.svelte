<script lang="ts">
	// Ask a member, a customer or supplier, or anyone else to upload a document by a deadline (docs/FILES.md
	// "Requests"): a private upload link, emailed when asked to, with a reminder before the deadline.
	import { untrack } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, level, toastError } from '#lib/state.svelte.ts';
	import { today } from '#lib/format.ts';
	import { folderOption, tree, type Folder, type PublicLink } from '#lib/files.ts';
	import type { Member } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import LinkReady from './LinkReady.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		folders,
		members,
		folderId = null,
		onmade
	}: { cid: string; folders: Folder[]; members: Member[]; folderId?: string | null; onmade?: (l: PublicLink) => void } = $props();

	let title = $state('');
	let message = $state('');
	let due = $state('');
	let who = $state<'member' | 'customer' | 'other'>('customer');
	let member = $state('');
	let customer = $state('');
	let name = $state('');
	let email = $state('');
	// svelte-ignore state_referenced_locally
	let folder = $state(folderId ?? '');
	let send = $state(true);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);
	let made = $state<(PublicLink & { emailed?: boolean }) | null>(null);
	let contacts = $state<{ id: string; name: string; email?: string | null }[]>([]);

	$effect(() => {
		if (who === 'customer' && !contacts.length && level('sales') !== 'none')
			untrack(() => get<{ id: string; name: string; email?: string | null }[]>(`/api/companies/${cid}/customers`).then((c) => (contacts = c), () => {}));
	});

	const whoOptions = [
		{ value: 'customer', label: t('fl.who.customer') },
		{ value: 'member', label: t('fl.who.member') },
		{ value: 'other', label: t('fl.who.other') }
	];
	const places = $derived([
		{ value: '', label: t('fl.top_level') },
		...tree(folders).filter((f) => f.can_write).map((f) => folderOption(f, t('fl.managed')))
	]);
	const people = $derived(members.map((m) => ({ value: m.user_id, label: `${m.name} · ${m.email}` })));
	const contactOptions = $derived(contacts.map((c) => ({ value: c.id, label: c.email ? `${c.name} · ${c.email}` : c.name })));
	const chosenContact = $derived(contacts.find((c) => c.id === customer));

	async function create(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		const body = {
			title,
			message: message || null,
			due_date: due || null,
			folder_id: folder || null,
			member_id: who === 'member' ? member || null : null,
			customer_id: who === 'customer' ? customer || null : null,
			name: who === 'other' ? name : null,
			email: who === 'other' || (who === 'customer' && email) ? email || null : null,
			send
		};
		try {
			made = await post<PublicLink & { emailed?: boolean }>(`/api/companies/${cid}/files/requests`, body);
			onmade?.(made);
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

{#if made}
	<LinkReady url={made.url ?? ''} emailed={send ? made.emailed : undefined} email={made.email} />
{:else}
	<form class="stack" onsubmit={create}>
		<p class="small muted">{t('fl.request_intro')}</p>
		<Field id="req-title" label={t('fl.request_what')} bind:value={title} placeholder={t('fl.request_what_ph')} maxlength={200} error={errors.title} />
		<div class="grid c2">
			<Field id="req-due" label={t('fl.due')} type="date" bind:value={due} min={today()} optional error={errors.due_date} />
			<Field id="req-folder" label={t('fl.into_folder')} bind:value={folder} options={places} error={errors.folder_id} />
		</div>
		<Picker id="req-who" field="recipient" label={t('fl.who')} bind:value={who} options={whoOptions} error={errors.recipient} />
		{#if who === 'member'}
			<Field id="req-member" label={t('fl.member')} bind:value={member} options={people} placeholder={t('fl.member')} error={errors.member_id} />
		{:else if who === 'customer'}
			<Field id="req-contact" field="customer_id" label={t('fl.contact')} bind:value={customer} options={contactOptions} placeholder={t('fl.contact')} error={errors.customer_id} />
			{#if customer && !chosenContact?.email}
				<Field id="req-contact-email" label={t('fl.person_email')} type="email" bind:value={email} error={errors.email} />
			{:else if errors.email}<p class="err small" role="alert">{tc('v', errors.email)}</p>{/if}
		{:else}
			<div class="grid c2">
				<Field id="req-name" label={t('fl.person_name')} bind:value={name} maxlength={200} error={errors.name} />
				<Field id="req-email" label={t('fl.person_email')} type="email" bind:value={email} error={errors.email} optional={!send} />
			</div>
		{/if}
		<Field id="req-message" label={t('fl.message')} type="textarea" bind:value={message} maxlength={2000} error={errors.message} />
		<label class="row check"><input type="checkbox" bind:checked={send} />{t('fl.send_email')}</label>
		<div class="row end">
			<button class="btn primary" disabled={busy}><Icon name="send" size={18} />{t('fl.request')}</button>
		</div>
	</form>
{/if}

<style>
	.check {
		gap: 8px;
	}
	.err {
		color: var(--danger);
	}
</style>
