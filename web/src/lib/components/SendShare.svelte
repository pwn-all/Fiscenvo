<script lang="ts">
	// "Send and share" card for an issued invoice, a quote, a sales order or a delivery note: the encrypted customer link, emailing the
	// document and the delivery history (manual, recurring and reminder emails).
	import { untrack } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, errorText, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import { splitEmails, type SalesCard } from '#lib/sales.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		kind,
		id,
		number,
		customerEmail = null,
		onsent
	}: { cid: string; kind: 'invoice' | 'quote' | 'sales-order' | 'delivery-note'; id: string; number: string; customerEmail?: string | null; onsent?: () => void } =
		$props();

	const base = $derived(`/api/companies/${cid}/${kind}s/${id}`);
	let card = $state<SalesCard | null>(null);
	let busy = $state<string | null>(null);
	let open = $state(false);
	let form = $state({ to: '', cc: '', subject: '', message: '', language: 'both', attach_xml: true });
	let errors = $state<Record<string, string>>({});
	let error = $state('');

	async function load() {
		try {
			card = await get<SalesCard>(`${base}/sales`);
		} catch (e) {
			toastError(e);
		}
	}

	$effect(() => {
		base;
		untrack(load);
	});

	async function createLink() {
		busy = 'link';
		try {
			await post(`${base}/share`);
			await load();
			if (card?.share) toast(t('share.refreshed'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	async function copy() {
		if (!card?.share) return;
		await navigator.clipboard.writeText(card.share.url);
		toast(t('share.copied'));
	}

	async function revoke() {
		if (!card?.share) return;
		const ok = await ask({ title: t('share.revoke_title'), body: t('share.revoke_body'), confirm: t('share.revoke'), danger: true });
		if (!ok) return;
		busy = 'revoke';
		try {
			await del(`/api/companies/${cid}/shares/${card.share.id}`);
			toast(t('share.revoked'));
			await load();
		} catch (e) {
			toastError(e);
		} finally {
			busy = null;
		}
	}

	function openSend() {
		form = { to: '', cc: '', subject: '', message: '', language: 'both', attach_xml: true };
		errors = {};
		error = '';
		open = true;
	}

	async function send(e: SubmitEvent) {
		e.preventDefault();
		busy = 'send';
		error = '';
		errors = {};
		try {
			await post(`${base}/email`, {
				to: splitEmails(form.to),
				cc: splitEmails(form.cc),
				subject: form.subject.trim() || undefined,
				message: form.message.trim() || undefined,
				language: form.language,
				attach_xml: kind === 'invoice' ? form.attach_xml : undefined
			});
			toast(t('mail.sent'));
			open = false;
			await load();
			onsent?.();
		} catch (err) {
			error = errorText(err);
			// "to.0" / "cc.1" → the field as a whole
			errors = Object.fromEntries(Object.entries(fieldErrors(err)).map(([k, v]) => [k.split('.')[0], v]));
			await load(); // a failed attempt is in the history too
		} finally {
			busy = null;
		}
	}

	const originLabel = (o: string) => tc('mailo', o);
</script>

<section class="card stack tight">
	<h2>{t('mail.card')}</h2>
	{#if !card}
		<div class="skeleton" style="height: 120px"></div>
	{:else}
		{#if card.origin?.quote}
			<p class="small"><a href="/c/{cid}/quotes/{card.origin.quote.id}">{t('share.origin_quote', { number: card.origin.quote.number })}</a></p>
		{:else if card.origin?.recurring}
			<p class="small">
				<a href="/c/{cid}/recurring/{card.origin.recurring.id}">{t('share.origin_recurring', { name: card.origin.recurring.name, date: date(card.origin.recurring.run_date) })}</a>
			</p>
		{/if}

		{#if canWrite()}
			<button class="btn primary" onclick={openSend} disabled={!card.email_enabled || !!busy}><Icon name="send" size={18} />{t('mail.send')}</button>
			{#if !card.email_enabled}<p class="small muted">{t('mail.disabled')}</p>{/if}
		{/if}

		<h3 class="sub">{t('share.title')}</h3>
		{#if card.share}
			<input class="mono" readonly value={card.share.url} dir="ltr" aria-label={t('share.title')} onfocus={(e) => e.currentTarget.select()} />
			<div class="row wrap">
				<button class="btn sm" onclick={copy}><Icon name="copy" size={16} />{t('share.copy')}</button>
				<a class="btn sm" href={card.share.url} target="_blank" rel="noopener noreferrer">{t('share.open')}</a>
				{#if canWrite()}
					<button class="btn sm" onclick={createLink} disabled={!!busy}><Icon name="refresh" size={16} />{t('share.refresh')}</button>
					<button class="btn sm ghost danger" onclick={revoke} disabled={!!busy}>{t('share.revoke')}</button>
				{/if}
			</div>
			<p class="small muted">{t('share.views', { n: card.share.views, date: date(card.share.expires_at) })}</p>
		{:else}
			<p class="small muted">{t('share.intro')}</p>
			{#if canWrite()}
				<button class="btn" onclick={createLink} disabled={!!busy}>{busy === 'link' ? t('common.loading') : t('share.create')}</button>
			{/if}
		{/if}

		<h3 class="sub">{t('mail.history')}</h3>
		{#if card.emails.length}
			<ul class="list log">
				{#each card.emails as m, i (i)}
					<li>
						<span class="row">
							<span class="badge {m.ok ? 'ok' : 'danger'}">{m.ok ? originLabel(m.origin) : t('mail.failed')}</span>
							<span class="small muted">{dateTime(m.at)}</span>
						</span>
						<span class="small mono to">{m.to.join(', ')}{m.cc.length ? ` · cc ${m.cc.join(', ')}` : ''}</span>
						{#if m.attachments.length}<span class="small muted">📎 {m.attachments.join(', ')}</span>{/if}
						{#if m.by && m.origin === 'manual'}<span class="small muted">{t('mail.by', { name: m.by })}</span>{/if}
						{#if m.error}<span class="small err">{m.error}</span>{/if}
					</li>
				{/each}
			</ul>
		{:else}
			<p class="small muted">{t('mail.none')}</p>
		{/if}
	{/if}
</section>

<Modal bind:open title={t('mail.title', { number })}>
	<form class="stack" onsubmit={send} novalidate>
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
		<Field
			id="mail-to"
			label={t('mail.to')}
			bind:value={form.to}
			optional={!!customerEmail}
			dir="ltr"
			inputmode="email"
			hint={customerEmail ? t('mail.to_hint', { email: customerEmail }) : t('mail.to_hint_none')}
			error={errors.to}
		/>
		<Field id="mail-cc" label={t('mail.cc')} bind:value={form.cc} optional dir="ltr" inputmode="email" error={errors.cc} />
		<Field id="mail-subject" label={t('mail.subject')} bind:value={form.subject} optional hint={t('mail.subject_hint')} error={errors.subject} />
		<Field id="mail-message" label={t('mail.message')} type="textarea" bind:value={form.message} optional rows={4} error={errors.message} />
		<Field
			id="mail-lang"
			label={t('mail.language')}
			bind:value={form.language}
			options={[
				{ value: 'both', label: t('mail.lang_both') },
				{ value: 'en', label: t('mail.lang_en') },
				{ value: 'ar', label: t('mail.lang_ar') }
			]}
		/>
		{#if kind === 'invoice'}
			<label class="check"><input type="checkbox" bind:checked={form.attach_xml} /><span>{t('mail.attach_xml')}</span></label>
		{/if}
		<div class="row end">
			<button type="button" class="btn" onclick={() => (open = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn primary" disabled={busy === 'send'}><Icon name="send" size={18} />{busy === 'send' ? t('common.loading') : t('mail.send')}</button>
		</div>
	</form>
</Modal>

<style>
	.sub {
		margin-block-start: var(--s1);
		font-size: 0.95rem;
		font-weight: 500;
	}
	.log li {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding-block: 8px;
	}
	.to {
		overflow-wrap: anywhere;
	}
	.wrap {
		flex-wrap: wrap;
	}
</style>
