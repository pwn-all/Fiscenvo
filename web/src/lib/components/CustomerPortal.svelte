<script lang="ts">
	// The customer's portal link (docs/PORTAL.md), or with `supplierId` a supplier's (docs/SUPPLIERS.md): create it
	// with an expiry, copy or email it, update its snapshot, revoke it. Owners, admins and accountants only.
	import { untrack } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import { splitEmails } from '#lib/sales.ts';
	import { blankTab, openWhatsapp, whatsappText } from '#lib/receivables.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	type PortalLink = { id: string; url: string; expires_at: string | null; views: number; last_viewed_at: string | null; refreshed_at: string; created_at: string };

	let {
		cid,
		customerId = '',
		supplierId = '',
		customerEmail = null
	}: { cid: string; customerId?: string; supplierId?: string; customerEmail?: string | null } = $props();

	const base = $derived(supplierId ? `/api/companies/${cid}/suppliers/${supplierId}/portal` : `/api/companies/${cid}/customers/${customerId}/portal`);
	const text = $derived(
		supplierId
			? { card: t('sup.portal_card'), intro: t('sup.portal_intro'), revoke: t('sup.revoke_body'), hint: t('sup.portal_hint') }
			: { card: t('portal.card'), intro: t('portal.intro'), revoke: t('portal.revoke_body'), hint: t('portal.stale_hint') }
	);
	let portal = $state<PortalLink | null>(null);
	let emailEnabled = $state(false);
	let loaded = $state(false);
	let busy = $state<string | null>(null);
	let expiry = $state('90');
	let open = $state(false);
	let form = $state({ to: '', cc: '', message: '', language: 'both' });
	let errors = $state<Record<string, string>>({});
	let error = $state('');

	async function load() {
		try {
			const r = await get<{ portal: PortalLink | null; email_enabled: boolean }>(base);
			portal = r.portal;
			emailEnabled = r.email_enabled;
			loaded = true;
		} catch (e) {
			toastError(e);
		}
	}

	$effect(() => {
		base;
		untrack(load);
	});

	async function save(days?: number) {
		busy = 'save';
		try {
			portal = await post<PortalLink>(base, days === undefined ? {} : { expires_days: days });
			toast(t('portal.updated_toast'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function copy() {
		if (!portal) return;
		await navigator.clipboard.writeText(portal.url);
		toast(t('share.copied'));
	}

	async function revoke() {
		const ok = await ask({ title: t('portal.revoke_title'), body: text.revoke, confirm: t('share.revoke'), danger: true });
		if (!ok) return;
		busy = 'revoke';
		try {
			await del(base);
			portal = null;
			toast(t('share.revoked'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function send(e: SubmitEvent) {
		e.preventDefault();
		busy = 'send';
		error = '';
		errors = {};
		try {
			const r = await post<{ portal: PortalLink }>(`${base}/email`, {
				to: splitEmails(form.to),
				cc: splitEmails(form.cc),
				message: form.message.trim() || undefined,
				language: form.language
			});
			portal = r.portal;
			toast(t('mail.sent'));
			open = false;
		} catch (err) {
			error = errorText(err);
			errors = Object.fromEntries(Object.entries(fieldErrors(err)).map(([k, v]) => [k.split('.')[0], v]));
		} finally {
			busy = null;
		}
	}

	/** The portal link on WhatsApp (customers only): created or refreshed, with a short text (docs/SALES.md "WhatsApp"). */
	async function whatsapp() {
		const tab = blankTab();
		busy = 'wa';
		try {
			const r = await post<{ url: string; phone: string | null; company: string; portal: PortalLink }>(`${base}/whatsapp`);
			portal = r.portal;
			if ((await openWhatsapp(tab, r.phone, whatsappText({ kind: 'portal', company: r.company, url: r.url }))) === 'copied') toast(t('rcv.wa_copied'));
		} catch (e) {
			tab?.close();
			toastError(e);
		} finally {
			busy = null;
		}
	}

	const expiryOptions = $derived([
		{ value: '30', label: t('portal.days', { n: 30 }) },
		{ value: '90', label: t('portal.days', { n: 90 }) },
		{ value: '365', label: t('portal.year') },
		{ value: '0', label: t('portal.never'), hint: t('portal.never_hint') }
	]);
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{text.card}</h2>
		<p class="small muted">{text.intro}</p>
	</div>
	{#if !loaded}
		<div class="skeleton" style="height: 120px"></div>
	{:else if portal}
		<input class="mono" readonly value={portal.url} dir="ltr" aria-label={text.card} onfocus={(e) => e.currentTarget.select()} />
		<div class="row wrap">
			<button class="btn sm primary" onclick={() => ((form = { to: '', cc: '', message: '', language: 'both' }), (open = true), (error = ''), (errors = {}))} disabled={!emailEnabled || !!busy}><Icon name="send" size={16} />{t('portal.email')}</button>
			{#if !supplierId}<button class="btn sm" onclick={whatsapp} disabled={!!busy}><Icon name="chat" size={16} />{t('rcv.whatsapp')}</button>{/if}
			<button class="btn sm" onclick={copy}><Icon name="copy" size={16} />{t('share.copy')}</button>
			<a class="btn sm" href={portal.url} target="_blank" rel="noopener noreferrer">{t('share.open')}</a>
			<button class="btn sm" onclick={() => save()} disabled={!!busy}><Icon name="refresh" size={16} />{t('share.refresh')}</button>
			<button class="btn sm ghost danger" onclick={revoke} disabled={!!busy}>{t('share.revoke')}</button>
		</div>
		{#if !emailEnabled}<p class="small muted">{t('mail.disabled')}</p>{/if}
		<p class="small muted">
			{t('portal.stats', { n: portal.views, date: dateTime(portal.refreshed_at) })} ·
			{portal.expires_at ? t('portal.expires', { date: date(portal.expires_at) }) : t('portal.never')}
		</p>
		<p class="small muted">{text.hint}</p>
	{:else}
		<div class="row wrap end-row">
			<div class="grow"><Picker id="portal-expiry" label={t('portal.expiry')} bind:value={expiry} options={expiryOptions} /></div>
			<button class="btn primary" onclick={() => save(Number(expiry))} disabled={!!busy}>{busy === 'save' ? t('common.loading') : t('portal.create')}</button>
		</div>
	{/if}
</section>

<Modal bind:open title={t('portal.email_title')}>
	<form class="stack" onsubmit={send} novalidate>
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
		<Field
			id="portal-to"
			label={t('mail.to')}
			bind:value={form.to}
			optional={!!customerEmail}
			dir="ltr"
			inputmode="email"
			hint={customerEmail ? t('mail.to_hint', { email: customerEmail }) : t('mail.to_hint_none')}
			error={errors.to}
		/>
		<Field id="portal-cc" label={t('mail.cc')} bind:value={form.cc} optional dir="ltr" inputmode="email" error={errors.cc} />
		<Field id="portal-message" label={t('mail.message')} type="textarea" bind:value={form.message} optional rows={4} error={errors.message} />
		<Field
			id="portal-lang"
			label={t('mail.language')}
			bind:value={form.language}
			options={[
				{ value: 'both', label: t('mail.lang_both') },
				{ value: 'en', label: t('mail.lang_en') },
				{ value: 'ar', label: t('mail.lang_ar') }
			]}
		/>
		<div class="row end">
			<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy === 'send'}><Icon name="send" size={18} />{busy === 'send' ? t('common.loading') : t('mail.send')}</button>
		</div>
	</form>
</Modal>

<style>
	.wrap {
		flex-wrap: wrap;
	}
	.end-row {
		align-items: flex-end;
	}
</style>
