<script lang="ts">
	import { onMount } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { changedMeanwhile, present } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { canWrite, fieldErrors, toastError } from '#lib/state.svelte.ts';
	import { decimalInput } from '#lib/calc.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { addDays, date, money, today } from '#lib/format.ts';
	import Field from '../Field.svelte';
	import Modal from '../Modal.svelte';
	import DimsPicker from '../DimsPicker.svelte';

	let { cid }: { cid: string; } = $props();
	const url = $derived(`/api/companies/${cid}/ledger/leases`);
	const columns = ['payment', 'interest', 'depreciation', 'liability', 'current', 'non_current', 'carrying_amount'] as const;
	type Terms = { start: string; monthly: boolean; payment: string; annual_rate: string; options?: string; };
	type Lease = Terms & {
		id: string;
		updated_at?: string;
		name: string;
		exemption: string | null;
		modifications: Terms[];
		plan: { initial_liability: string; schedule: Record<string, string>[]; };
	};
	let list = $state<Lease[]>([]);
	let open = $state(false);
	let changing = $state<Lease | null>(null);
	let busy = $state(false);
	let errors = $state<Record<string, string>>({});
	function blank() { return { name: '', start: today().slice(0, 8) + '01', term_months: '60', payment: '', annual_rate: '', incentive: '', monthly: false, exemption: '', options: '', dims: {} as Record<string, string> }; }
	let f = $state(blank());
	function nextTerms(l: Lease) {
		const last = l.modifications.at(-1) ?? l;
		const interval = last.monthly ? 1 : 12;
		const periods = l.plan.schedule.filter((r) => r.date >= last.start);
		const boundaries = periods.filter((_, i) => (i + 1) % interval === 0 && i < periods.length - 1);
		const end = boundaries.find((r) => r.date >= today()) ?? boundaries.at(-1);
		if (!end) return null;
		return {
			start: addDays(end.date, 1),
			term_months: String(periods.length - periods.indexOf(end) - 1),
			payment: last.payment,
			annual_rate: last.annual_rate,
			monthly: last.monthly,
			options: last.options ?? ''
		};
	}
	function edit(l?: Lease) {
		f = { ...blank(), ...(l && nextTerms(l)) };
		changing = l ?? null;
		errors = {};
		open = true;
	}
	async function load() { try { list = await get<Lease[]>(url); } catch (e) { toastError(e); } }
	async function remove(l: Lease) {
		if (!(await ask({ title: t('fa.delete'), body: t('fa.deleteHint'), confirm: t('common.delete'), danger: true }))) return;
		try { await del(`${url}/${l.id}`); await load(); } catch (e) { toastError(e); }
	}
	onMount(() => { void load(); });
	async function save(e: SubmitEvent) {
		e.preventDefault(); busy = true;
		try {
			await post(changing ? `${url}/${changing.id}/modify` : url, { ...f, updated_at: changing?.updated_at, term_months: Number(f.term_months), payment: decimalInput(f.payment), annual_rate: decimalInput(f.annual_rate) || '0', incentive: decimalInput(f.incentive) || '0', exemption: f.exemption || null });
			open = false; await load();
		} catch (e) {
			const id = changing?.id;
			if (id && (await changedMeanwhile(e, async () => (await load(), edit(present(list, id)))))) return;
			errors = fieldErrors(e);
			toastError(e);
		} finally { busy = false; }
	}
</script>

<section class="stack">
	<div class="row between"><p class="muted small grow">{t('fa.leaseHint')}</p>
	{#if canWrite()}<button class="btn primary" onclick={()=>edit()}>{t('fa.newLease')}</button>{/if}</div>
	{#each list as l (l.id)}
		<section class="card stack">
			<div class="row between">
				<h2 class="h3">{l.name}</h2><span>{date(l.start)}</span>
				{#if l.exemption}<span class="badge">{tc('fa', l.exemption)}</span>
				{:else}
					<span>{t('fa.pv')} <strong>{money(l.plan.initial_liability)}</strong></span>
					{#if canWrite() && nextTerms(l)}<button class="btn sm" onclick={()=>edit(l)}>{t('fa.change')}</button>{/if}
				{/if}
				{#if canWrite()}<button class="btn sm" onclick={()=>remove(l)}>{t('common.delete')}</button>{/if}
			</div>
			{#if !l.exemption}
			<details>
				<summary>{t('fa.maturity')}</summary>
				<div class="table-wrap">
					<table class="table">
						<thead><tr><th>{t('items.date')}</th>{#each columns as c}<th class="num">{t(`fa.${c}`)}</th>{/each}</tr></thead>
						<tbody>{#each l.plan.schedule as r}<tr><td style="white-space: nowrap">{date(r.date)}</td>{#each columns as c}<td class="num">{money(r[c])}</td>{/each}</tr>{/each}</tbody>
					</table>
				</div>
			</details>
			{/if}
		</section>
	{:else}<p class="card muted">{t('fa.empty')}</p>{/each}
</section>
<Modal bind:open title={changing?t('fa.change'):t('fa.newLease')} wide>
	<form class="stack" onsubmit={save}>
		<p class="small muted">{t(changing?'fa.changeHint':'fa.leaseHint')}</p>
		<div class="grid c2">
			{#if !changing}
			<Field id="lease-name" label={t('fa.lease')} bind:value={f.name} error={errors.name}/>
			<Field id="lease-exemption" label={t('fa.exemption')} options={['','short_term','low_value'].map(value=>({value,label:value?tc('fa', value):t('common.none')}))} bind:value={f.exemption} error={errors.exemption}/>
			<DimsPicker {cid} id="lease-dims" bind:value={f.dims} error={errors.dims} />
			{/if}
			<Field id="lease-start" type="date" label={t('fa.start')} bind:value={f.start} error={errors.start}/>
			<Field id="lease-term" label={t('fa.term')} inputmode="numeric" bind:value={f.term_months} error={errors.term_months}/>
			{#each ['payment','annual_rate','incentive'] as k}
				<Field id={'lease-'+k} field={k} label={tc('fa', k)} inputmode="decimal" dir="ltr" bind:value={f[k as 'payment'|'annual_rate'|'incentive']} error={errors[k]}/>
			{/each}
			<Field id="lease-options" label={t('fa.options')} optional bind:value={f.options} error={errors.options}/>
		</div>
		<label class="check"><input type="checkbox" bind:checked={f.monthly}/>{t('fa.monthly')}</label>
		<div class="row end"><button class="btn primary" disabled={busy}>{t('common.save')}</button></div>
	</form>
</Modal>
