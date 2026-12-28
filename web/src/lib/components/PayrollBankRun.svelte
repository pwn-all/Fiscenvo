<script lang="ts">
	// A run's salaries paid through the bank (owners and admins; docs/PAYROLL.md "Through the bank"): sending the
	// approved run's WPS file after a confirmation that says whether the bank is its test environment or live,
	// then what the bank did with it. A run's file stays shown with its checks whatever the settings say now; a new one
	// is offered only while the chosen connection takes salary files.
	import { ApiError, post } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { uaeToday } from '#lib/dates.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import type { BankFile, PayrollBank, Run } from '#lib/payroll.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';

	let {
		cid,
		run,
		bank,
		onchange,
		onrefresh
	}: {
		cid: string;
		run: Run;
		bank: PayrollBank;
		onchange: (f: BankFile) => void;
		/** Reads the payroll bank settings and the run again (a confirmation refused because either changed). */
		onrefresh: () => void;
	} = $props();

	const url = $derived(`/api/companies/${cid}/payroll/runs/${run.id}/bank`);
	const offered = $derived(bank.features.includes('payroll_files'));
	const ready = $derived(offered && !!bank.settings.connection && !!bank.settings.account);
	const file = $derived(run.bank_file ?? null);
	// Sent again, a file goes as it was first sent: its account and kind of bank, not today's settings.
	const resend = $derived(file?.status === 'unknown');
	const sandbox = $derived(resend ? !!file?.sandbox : !!bank.sandbox);
	const account = $derived(
		resend
			? (bank.connections.filter((c) => c.provider === file?.provider).flatMap((c) => c.accounts).find((a) => a.id === file?.account)?.name ?? file?.account ?? '')
			: (bank.connections.find((c) => c.id === bank.settings.connection)?.accounts.find((a) => a.id === bank.settings.account)?.name ?? bank.settings.account ?? '')
	);
	const tone = { unknown: 'warn', processing: 'info', completed: 'ok', partial: 'warn', rejected: 'danger' } as const;

	// What the confirmation named: the file sent again, or the connection and account of a new one (the server refuses
	// either once changed, so a stale dialog never sends something else).
	let confirmed = $state<{ file_id: string | null; connection: string | null; account: string | null }>({ file_id: null, connection: null, account: null });
	let confirming = $state(false);
	let checked = $state(false);
	let valueDate = $state(uaeToday());
	// Not before the books take the payment: a loan it recovers may be lent on a later day.
	const firstDay = $derived([uaeToday(), run.payable_from ?? ''].sort().at(-1)!);
	let errs = $state<Record<string, string>>({});
	let busy = $state('');

	function ask() {
		confirmed = resend && file ? { file_id: file.id, connection: null, account: null } : { file_id: null, connection: bank.settings.connection ?? null, account: bank.settings.account ?? null };
		checked = false;
		valueDate = firstDay;
		errs = {};
		confirming = true;
	}

	async function send() {
		busy = 'send';
		errs = {};
		try {
			const f = await post<BankFile>(`${url}/submit`, { value_date: valueDate, mode: sandbox ? 'sandbox' : 'live', ...confirmed });
			onchange(f);
			confirming = false;
			if (f.status === 'rejected') toast(tc('pbk.st', f.status), 'err');
			else toast(t('pbk.sent_ok'));
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
			if (e instanceof ApiError && (e.error === 'bank_file_changed' || e.error === 'bank_mode_changed')) {
				// The account, the kind of bank or the run's file changed: shown as they are now, to be confirmed anew.
				confirming = false;
				onrefresh();
			}
		} finally {
			busy = '';
		}
	}

	async function check() {
		busy = 'check';
		try {
			const f = await post<BankFile>(`${url}/status`, {});
			onchange(f);
			if (f.error) toast(tc('err', f.error), 'err');
			else toast(t('pbk.checked'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}
</script>

{#if file || (offered && run.status === 'approved')}
	<section class="card soft stack tight" aria-labelledby="pbk-run">
		<div class="row between wrap">
			<span id="pbk-run" class="section-title">{t('pbk.run_title')}</span>
			{#if file}<span class="badge {tone[file.status]}">{tc('pbk.st', file.status)}</span>{/if}
		</div>
		{#if !ready && !file}
			<p class="small muted">{t('pbk.not_set_up')}</p>
		{:else if run.sif_at && (!file || file.status === 'rejected')}
			<p class="small">{t('pbk.sif_downloaded', { date: dateTime(run.sif_at) })}</p>
		{:else if ready && (!file || (file.status === 'rejected' && run.status === 'approved'))}
			{#if file}
				<p class="small">{t('pbk.rejected_hint')}{#if file.code}{' · '}{t('pbk.code', { code: file.code })}{/if}</p>
			{/if}
			<div class="row between wrap">
				<p class="small muted grow">{t('pbk.run_intro', { account })}</p>
				<button class="btn primary" onclick={ask} disabled={!!busy}><Icon name="send" size={18} />{file ? t('pbk.new_file') : t('pbk.send')}</button>
			</div>
		{:else if file}
			<p class="small">
				{t('pbk.sent', { date: dateTime(file.sent_at), name: file.by })}{#if file.reference}{' · '}<span dir="ltr">{t('pbk.reference', { reference: file.reference })}</span>{/if}
				· {t('pbk.value_date')}: {date(file.value_date)} · <span class="badge {file.sandbox ? 'info' : 'warn'}">{file.sandbox ? t('pbk.sandbox') : t('pbk.live')}</span>
			</p>
			{#if file.checked_at}<p class="small muted">{t('pbk.checked_at', { date: dateTime(file.checked_at) })}</p>{/if}
			{#if file.status === 'unknown'}<p class="small">{t('pbk.resend_hint')}</p>{/if}
			{#if file.status === 'completed' && run.status === 'approved'}<p class="small">{t('pbk.completed_hint')}</p>{/if}
			{#if file.status === 'rejected'}<p class="small">{t('pbk.rejected_hint')}{#if file.code}{' · '}{t('pbk.code', { code: file.code })}{/if}</p>{/if}
			{#if file.records.some((r) => r.status === 'rejected')}
				<div class="alert warn stack tight" role="status">
					<p class="small">{t('pbk.partial_hint')}</p>
					<ul class="small">
						{#each file.records.filter((r) => r.status === 'rejected') as r (r.row)}
							<li>{r.name ?? `#${r.row}`}{#if r.code}{' · '}<span dir="ltr">{r.code}</span>{/if}</li>
						{/each}
					</ul>
				</div>
			{/if}
			{#if file.status === 'unknown' || file.status === 'processing'}
				<div class="row wrap">
					<button class="btn" onclick={check} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'check' ? t('common.loading') : t('pbk.check')}</button>
					{#if file.status === 'unknown' && run.status === 'approved'}<button class="btn ghost" onclick={ask} disabled={!!busy}><Icon name="send" size={18} />{t('pbk.resend')}</button>{/if}
				</div>
			{/if}
		{/if}
	</section>
{/if}

<Modal bind:open={confirming} title={t('pbk.confirm_title')}>
	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			send();
		}}
	>
		<div class="alert {sandbox ? 'info' : 'danger'} mode" role="alert"><Icon name={sandbox ? 'shield' : 'wallet'} size={18} /><strong>{sandbox ? t('pbk.confirm_sandbox') : t('pbk.confirm_live')}</strong></div>
		<p>{t('pbk.confirm_summary', { n: run.totals.employees, amount: money(run.totals.net), account })}</p>
		{#if resend && file}
			<p class="small">{t('pbk.value_date')}: {date(file.value_date)}</p>
		{:else}
			<Field id="pbk-date" label={t('pbk.value_date')} type="date" bind:value={valueDate} min={firstDay} hint={firstDay > uaeToday() ? t('pbk.payable_from', { date: date(firstDay) }) : t('pbk.value_date_hint')} error={errs.value_date} />
		{/if}
		<label class="row tight check"><input type="checkbox" bind:checked />{t('pbk.confirm_check')}</label>
		<div class="row end wrap">
			<button type="button" class="btn" onclick={() => (confirming = false)}>{t('common.cancel')}</button>
			<button type="submit" class="btn {sandbox ? 'primary' : 'danger'}" disabled={!checked || !!busy}><Icon name="send" size={18} />{busy === 'send' ? t('common.loading') : t('pbk.send')}</button>
		</div>
	</form>
</Modal>

<style>
	.mode {
		display: flex;
		gap: var(--s2);
		align-items: flex-start;
	}
	.mode.info {
		border-color: transparent;
		background: var(--info-soft);
	}
	.check {
		align-items: flex-start;
		gap: var(--s2);
	}
	ul {
		margin: 0;
		padding-inline-start: 1.2em;
	}
</style>
