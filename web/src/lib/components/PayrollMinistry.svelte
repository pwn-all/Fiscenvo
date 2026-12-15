<script lang="ts">
	// Payroll → WPS: what MOHRE has on record through the bank (owners and admins; docs/PAYROLL.md "Through the
	// bank"): the employer's WPS status (its months show in the WPS table) and the workers it lists, compared with
	// the employees here as a review list. Each part shows only when the bank connection offers it.
	import { post } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money, monthLabel } from '#lib/format.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import type { PayrollBank, WageCheckItem } from '#lib/payroll.ts';
	import Icon from './Icon.svelte';

	let { cid, bank, onchange }: { cid: string; bank: PayrollBank; onchange: (b: PayrollBank) => void } = $props();

	const wps = $derived(bank.features.includes('wps_status'));
	const wage = $derived(bank.features.includes('wage_verification'));
	const employer = $derived(!!bank.settings.registration_number && !!bank.settings.emirates_id);
	const latest = $derived(bank.wps_status?.months.toSorted((a, b) => b.month.localeCompare(a.month))[0]);
	const KINDS = ['missing', 'extra', 'wage'] as const;
	const groups = $derived(KINDS.map((k) => ({ kind: k, items: (bank.wage_check?.items ?? []).filter((i) => i.kind === k) })).filter((g) => g.items.length));
	let busy = $state('');

	async function run(what: 'wps-status' | 'employees') {
		busy = what;
		try {
			onchange(await post<PayrollBank>(`/api/companies/${cid}/payroll/bank/${what}`, {}));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	function who(i: WageCheckItem) {
		if (i.kind !== 'missing') return i.name;
		return i.name ?? (i.emirates_id ? t('pbk.unknown_worker', { id: i.emirates_id }) : t('pbk.unified', { n: i.unified_number ?? '—' }));
	}
	function detail(i: WageCheckItem) {
		if (i.kind === 'wage') return t('pbk.wage_pair', { ministry: money(i.ministry), app: money(i.app) });
		if (i.kind === 'extra') return tc('pbk.reason', i.reason);
		const bits = [i.end_date ? t('pbk.left_on', { date: date(i.end_date) }) : '', i.name && i.emirates_id ? i.emirates_id : '', i.unified_number ? t('pbk.unified', { n: i.unified_number }) : ''];
		return bits.filter(Boolean).join(' · ');
	}
</script>

{#if (wps || wage) && !employer}
	<div class="alert" role="status">{t('pbk.employer_missing')}</div>
{:else}
	{#if wps}
		<section class="card stack tight" aria-labelledby="pbk-wps">
			<div class="row between wrap">
				<div class="stack tight grow">
					<h2 id="pbk-wps">{t('pbk.wps_title')}</h2>
					<p class="small muted">{t('pbk.wps_intro')}</p>
				</div>
				<button class="btn" onclick={() => run('wps-status')} disabled={!!busy}><Icon name="refresh" size={18} />{busy === 'wps-status' ? t('common.loading') : t('pbk.check_now')}</button>
			</div>
			{#if bank.wps_status}
				<p class="small">
					{#if latest}<span class="badge {latest.status === 'paid' ? 'ok' : 'warn'}">{t('pbk.latest', { month: `${monthLabel(latest.month)} ${latest.month.slice(0, 4)}`, status: tc('pbk.mst', latest.status) })}</span>{/if}
					<span class="muted">{t('pbk.checked_at', { date: dateTime(bank.wps_status.checked_at) })}</span>
				</p>
			{:else}
				<p class="small muted">{t('pbk.never')}</p>
			{/if}
		</section>
	{/if}
	{#if wage}
		<section class="card stack tight" aria-labelledby="pbk-wage">
			<div class="row between wrap">
				<div class="stack tight grow">
					<h2 id="pbk-wage">{t('pbk.wage_title')}</h2>
					<p class="small muted">{t('pbk.wage_intro')}</p>
				</div>
				<button class="btn" onclick={() => run('employees')} disabled={!!busy}><Icon name="users" size={18} />{busy === 'employees' ? t('common.loading') : t('pbk.compare')}</button>
			</div>
			{#if !bank.wage_check}
				<p class="small muted">{t('pbk.never')}</p>
			{:else}
				<p class="small muted">{t('pbk.checked_at', { date: dateTime(bank.wage_check.checked_at) })}</p>
				{#if !groups.length}
					<p class="small"><span class="badge ok">{t('pbk.wage_ok')}</span></p>
				{/if}
				{#each groups as g (g.kind)}
					<div class="stack tight">
						<span class="small strong">{tc('pbk.kind', g.kind)} <span class="badge warn">{g.items.length}</span></span>
						<ul class="list">
							{#each g.items as i, n (n)}
								<li class="row between wrap item">
									<span>{who(i)}</span>
									<span class="small muted" dir="auto">{detail(i)}</span>
								</li>
							{/each}
						</ul>
					</div>
				{/each}
			{/if}
		</section>
	{/if}
{/if}

<style>
	.item {
		padding-block: 6px;
		gap: var(--s1);
	}
</style>
