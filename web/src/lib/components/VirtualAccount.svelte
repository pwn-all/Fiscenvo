<script lang="ts">
	// A customer's virtual account (docs/VIRTUAL-ACCOUNTS.md): its own IBAN at the company's bank, opened on request
	// through a connected bank that offers them, printed on the customer's invoices and statements. Hidden when no
	// connection offers them and the customer has none. Owners and admins open, refresh and close it; accountants read
	// the bank's statement of it, kept in Files on request.
	import { untrack } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { canWrite, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';
	import Picker from './Picker.svelte';
	import Stepper from './Stepper.svelte';

	type Va = {
		id: string;
		status: 'pending' | 'active' | 'closing' | 'rejected' | 'closed';
		number: string | null;
		iban: string | null;
		currency: string | null;
		bank_account: string | null;
		provider: string;
		sandbox: boolean;
		sandbox_disconnected?: boolean;
		reason: string | null;
	};
	type Offer = { bank_account_id: string; name: string; currency: string; provider: string; sandbox: boolean };
	type Line = { id: string; date: string; amount: string; currency: string; description: string; reference: string | null };

	let { cid, customerId, name }: { cid: string; customerId: string; name: string } = $props();
	const url = $derived(`/api/companies/${cid}/customers/${customerId}/virtual-account`);
	let va = $state<Va | null>(null);
	let offers = $state<Offer[]>([]);
	let loaded = $state(false);
	let busy = $state('');

	async function load(path: string) {
		try {
			const r = await get<{ virtual_account: Va | null; offers: Offer[] }>(path);
			if (path !== url) return; // another customer's answer
			[va, offers, loaded] = [r.virtual_account, r.offers, true];
		} catch {
			loaded = true; // a member without the bank area: nothing to show
		}
	}
	$effect(() => {
		const path = url;
		untrack(() => load(path));
	});

	const live = $derived(!!va && ['pending', 'active', 'closing'].includes(va.status));
	const tone: Record<Va['status'], string> = { pending: 'info', active: 'ok', closing: 'warn', rejected: 'danger', closed: '' };
	const grouped = (iban: string) => iban.replace(/(.{4})/g, '$1 ').trim();
	// Names from the bank or the books in a sentence of the other direction keep their own order (bidi isolates).
	const iso = (s: string) => String.fromCharCode(0x2068) + s + String.fromCharCode(0x2069);

	// Opening: the account its payments arrive in, then a confirmation that says sandbox or live.
	let opening = $state(false);
	let step = $state(1);
	let account = $state('');
	const chosen = $derived(offers.find((o) => o.bank_account_id === account));
	function start() {
		[opening, step, account] = [true, 1, offers[0]?.bank_account_id ?? ''];
	}
	async function act(what: string, run: () => Promise<Va>) {
		busy = what;
		try {
			va = await run();
			if (!live) await load(url); // offers for a new one
		} catch (e) {
			toastError(e);
			await load(url);
		} finally {
			busy = '';
		}
	}
	async function open() {
		await act('open', () => post<Va>(url, { bank_account_id: account }));
		opening = false;
		if (va?.status === 'active') toast(t('va.opened_toast'));
	}
	async function close() {
		if (!(await ask({ title: t('va.close_title'), body: t('va.close_body'), confirm: t('common.close'), danger: true }))) return;
		await act('close', () => del<Va>(url));
		if (va?.status === 'closed') toast(t('va.closed_toast'));
	}
	async function copy(iban: string) {
		await navigator.clipboard.writeText(iban);
		toast(t('common.copied'));
	}

	// The bank's statement of it: evidence of who paid.
	let stmtOpen = $state(false);
	let from = $state(`${today().slice(0, 8)}01`);
	let to = $state(today());
	let lines = $state<Line[] | null>(null);
	async function statement(save: boolean) {
		busy = save ? 'save' : 'show';
		try {
			const r = await post<{ lines: Line[]; file_id: string | null }>(`${url}/statement`, { from, to, save });
			lines = r.lines;
			if (r.file_id) toast(t('va.saved'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
</script>

{#if loaded && (va || offers.length)}
	<section class="card stack va" aria-labelledby="va-title">
		<div class="row between wrap">
			<h3 id="va-title">{t('va.title')}</h3>
			{#if va}
				<span class="row tight">
					{#if va.sandbox}<span class="badge info">{t('va.sandbox')}</span>{/if}
					<span class="badge {tone[va.status]}">{tc('va.status', va.status)}</span>
				</span>
			{/if}
		</div>

		{#if va && va.status !== 'closed' && va.status !== 'rejected'}
			{#if va.sandbox_disconnected}
				<p class="alert warn" role="status">{t('va.sandbox_disconnected')}</p>
			{:else if va.iban}
				<p class="iban mono strong"><bdi dir="ltr">{grouped(va.iban)}</bdi></p>
			{/if}
			<p class="small muted">
				{#if va.number}{t('va.number', { number: va.number })}{' · '}{/if}{t('va.via', { account: iso(va.bank_account ?? '—'), bank: iso(va.provider) })}
			</p>
			{#if va.status === 'pending'}
				<p class="small">{va.reason === 'bank_unavailable' ? t('va.lost_note') : t('va.pending_note')}</p>
			{:else if va.status === 'closing'}
				<p class="small">{t('va.closing_note')}</p>
			{:else if va.iban && !va.sandbox_disconnected}
				<p class="small muted">{t('va.printed')}</p>
			{:else if !va.iban}
				<p class="small warn-text">{t('va.no_iban')}</p>
			{/if}
		{:else}
			{#if va?.status === 'rejected'}
				<p class="small">{t('va.rejected_note', { reason: va.reason ?? '—' })}</p>
			{/if}
			{#if offers.length}<p class="small muted">{t('va.intro')}</p>{/if}
		{/if}

		<div class="row end wrap">
			{#if va?.iban && va.status === 'active' && !va.sandbox_disconnected}
				<button class="btn sm ghost" onclick={() => copy(va!.iban!)}><Icon name="copy" size={16} />{t('va.copy')}</button>
			{/if}
			{#if va?.number && canWrite()}
				<button class="btn sm" onclick={() => ((lines = null), (stmtOpen = true))}><Icon name="file" size={16} />{t('va.statement')}</button>
			{/if}
			{#if isAdmin()}
				{#if va && (va.status === 'pending' || va.status === 'closing')}
					<button class="btn sm" disabled={!!busy} onclick={() => act('refresh', () => post<Va>(`${url}/refresh`))}><Icon name="refresh" size={16} />{t('va.refresh')}</button>
				{/if}
				{#if va?.status === 'active'}
					<button class="btn sm ghost danger" disabled={!!busy} onclick={close}>{t('common.close')}</button>
				{/if}
				{#if !live && offers.length}
					<button class="btn sm primary" onclick={start}><Icon name="plus" size={16} />{va ? t('va.open_again') : t('va.open')}</button>
				{/if}
			{/if}
		</div>
	</section>
{/if}

<Modal bind:open={opening} title={t('va.open')}>
	{#if opening}
		<div class="stack">
			<Stepper steps={[{ label: t('va.step_account'), done: step > 1 }, { label: t('va.step_confirm'), disabled: !chosen }]} current={step} onpick={(n) => (step = n === 2 && !chosen ? 1 : n)} />
			{#if step === 1}
				<Picker
					id="va-account"
					label={t('va.account')}
					bind:value={account}
					hint={t('va.account_hint')}
					options={offers.map((o) => ({ value: o.bank_account_id, label: `${o.name} · ${o.currency}`, hint: o.provider, badge: o.sandbox ? t('va.sandbox') : t('va.live'), tone: o.sandbox ? 'info' : 'warn' }))}
				/>
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (opening = false)}>{t('common.cancel')}</button>
					<button type="button" class="btn primary" disabled={!chosen} onclick={() => (step = 2)}>{t('common.next')}</button>
				</div>
			{:else if chosen}
				<p>{t('va.confirm_text', { bank: iso(chosen.provider), customer: iso(name), account: iso(`${chosen.name} (${chosen.currency})`) })}</p>
				<p class="alert {chosen.sandbox ? 'info' : 'warn'} small">
					<span class="badge {chosen.sandbox ? 'info' : 'warn'}">{chosen.sandbox ? t('va.sandbox') : t('va.live')}</span>
					{chosen.sandbox ? t('va.sandbox_note') : t('va.live_note')}
				</p>
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (step = 1)}>{t('common.back')}</button>
					<button type="button" class="btn primary" disabled={busy === 'open'} onclick={open}>{t('va.go')}</button>
				</div>
			{/if}
		</div>
	{/if}
</Modal>

<Modal bind:open={stmtOpen} title={t('va.statement')} wide>
	{#if stmtOpen}
		<div class="stack">
			<p class="small muted">{t('va.statement_sub')}</p>
			<div class="filters">
				<Field id="va-from" label={t('lg.from')} type="date" bind:value={from} />
				<Field id="va-to" label={t('lg.to')} type="date" bind:value={to} />
			</div>
			<div class="row end wrap">
				<button class="btn" disabled={!!busy} onclick={() => statement(false)}>{t('va.show')}</button>
				<button class="btn primary" disabled={!!busy} onclick={() => statement(true)}><Icon name="folder" size={16} />{t('va.save')}</button>
			</div>
			{#if lines && !lines.length}
				<p class="muted small">{t('va.no_lines')}</p>
			{:else if lines}
				<div class="table-wrap">
					<table class="table">
						<thead><tr><th>{t('rcv.details')}</th><th class="num">{t('lg.amount')}</th></tr></thead>
						<tbody>
							{#each lines as l, i (i)}
								<tr>
									<td>
										{l.description || '—'}
										<span class="small muted when">{date(l.date)}{#if l.reference}{' · '}<bdi class="mono">{l.reference}</bdi>{/if}</span>
									</td>
									<td class="num amount" class:neg={Number(l.amount) < 0}>{money(l.amount, l.currency)}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		</div>
	{/if}
</Modal>

<style>
	.va {
		margin-block-end: 12px;
	}
	.iban {
		font-size: 1.15rem;
		letter-spacing: 0.02em;
		overflow-wrap: anywhere;
		margin: 0;
	}
	.row.tight {
		gap: 6px;
	}
	.filters {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(160px, 1fr));
		gap: 12px;
	}
	.when {
		display: block;
	}
	.warn-text {
		color: var(--warn, #e0a030);
	}
	.neg {
		color: var(--danger, #d04040);
	}
	.amount {
		white-space: nowrap;
	}
	.alert .badge {
		margin-inline-end: 6px;
	}
</style>
