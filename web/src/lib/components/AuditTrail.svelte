<script lang="ts">
	// The audit trail and the amendments of a period (docs/SECURITY-MODEL.md "Audit log", docs/LEDGER.md "Amendments";
	// FTA RD 3.2.3): filtered on the server, paged by the last entry shown, exported as a sealed file. Admins only.
	import { untrack } from 'svelte';
	import { downloadBlob, get, getBlob } from '#lib/api.ts';
	import { dateTime } from '#lib/format.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toastError } from '#lib/state.svelte.ts';
	import type { Amendment, AuditEntry, Member } from '#lib/types.ts';
	import Field from './Field.svelte';

	let { cid, members }: { cid: string; members: Member[] } = $props();

	const PAGE = 50;
	// `revisions::KINDS`.
	const KINDS = [
		'expenses',
		'invoices',
		'customers',
		'items',
		'bank_transactions',
		'companies',
		'ct_profiles',
		'fixed_assets',
		'ledger_settings',
		'tax_settings',
		'suppliers',
		'supplier_checks',
		'supplier_check_settings',
		'employees',
		'bank_rules',
		'purchasing_settings',
		'payment_batch_settings',
		'recurring',
		'purchase_orders',
		'recurring_bills',
		'recurring_journals'
	];
	let tab = $state<'log' | 'amendments'>('log');
	let filters = $state({ from: '', to: '', user_id: '', action: '', record: '', kind: '' });
	let errs = $state<Record<string, string>>({});
	let entries = $state<AuditEntry[] | null>(null);
	let amendments = $state<Amendment[] | null>(null);
	let more = $state(false);
	let busy = $state(false);

	const base = $derived(`/api/companies/${cid}/audit`);
	const memberOpts = $derived([{ value: '', label: t('aud.all_members') }, ...members.map((m) => ({ value: m.user_id, label: m.name }))]);
	const kindOpts = [{ value: '', label: t('amd.all_kinds') }, ...KINDS.map((k) => ({ value: k, label: tc('amd.kind', k) }))];

	/** The query of the filters that apply to the tab, then `extra`. */
	function query(extra: Record<string, string> = {}) {
		const keys = tab === 'log' ? ['from', 'to', 'user_id', 'action', 'record'] : ['from', 'to', 'user_id', 'kind', 'record'];
		const q = new URLSearchParams();
		for (const k of keys) {
			const v = filters[k as keyof typeof filters].trim();
			if (v) q.set(k, v);
		}
		for (const [k, v] of Object.entries(extra)) q.set(k, v);
		return q.toString();
	}

	async function load(append = false) {
		busy = true;
		errs = {};
		try {
			if (tab === 'log') {
				const before: Record<string, string> = append && entries?.length ? { before: String(entries[entries.length - 1].id) } : {};
				const page = await get<AuditEntry[]>(`${base}?${query({ limit: String(PAGE), ...before })}`);
				entries = append ? [...(entries ?? []), ...page] : page;
				if (tab === 'log') more = page.length === PAGE;
			} else {
				const before: Record<string, string> = append && amendments?.length ? { before: amendments[amendments.length - 1].id } : {};
				const page = await get<Amendment[]>(`${base}/amendments?${query({ limit: String(PAGE), ...before })}`);
				amendments = append ? [...(amendments ?? []), ...page] : page;
				if (tab === 'amendments') more = page.length === PAGE;
			}
		} catch (e) {
			errs = fieldErrors(e);
			toastError(e);
		} finally {
			busy = false;
		}
	}

	$effect(() => {
		void tab;
		untrack(() => load());
	});

	async function exportAs(format: 'csv' | 'json') {
		const path = tab === 'log' ? `${base}/export` : `${base}/amendments`;
		try {
			downloadBlob(await getBlob(`${path}?${query({ format })}`), `${tab === 'log' ? 'audit-log' : 'amendments'}.${format}`);
		} catch (e) {
			toastError(e);
		}
	}

	function clear() {
		filters = { from: '', to: '', user_id: '', action: '', record: '', kind: '' };
		load();
	}

	const details = (d: unknown) => (d == null ? '' : typeof d === 'string' ? d : JSON.stringify(d));
	const label = (f: string) =>
		f
			.split('.')
			.map((p) => (/^\d+$/.test(p) ? String(Number(p) + 1) : p.replaceAll('_', ' ')))
			.join(' › ');
	const show = (v: unknown) => (v === null || v === undefined || v === '' ? '—' : typeof v === 'object' ? JSON.stringify(v) : String(v));
</script>

<section class="card stack">
	<div class="row between wrap">
		<h2>{t('aud.title')}</h2>
		<div class="row tight" role="tablist">
			{#each ['log', 'amendments'] as const as x (x)}
				<button type="button" role="tab" class="btn sm {tab === x ? 'primary' : 'ghost'}" aria-selected={tab === x} onclick={() => (tab = x)}>
					{t(x === 'log' ? 'aud.tab_log' : 'aud.tab_amendments')}
				</button>
			{/each}
		</div>
	</div>
	<p class="small muted">{tab === 'log' ? t('aud.hint') : t('amd.hint')}</p>
	<form
		class="stack tight"
		onsubmit={(e) => {
			e.preventDefault();
			load();
		}}
		novalidate
	>
		<div class="grid c3">
			<Field id="aud-from" label={t('aud.from')} type="date" bind:value={filters.from} error={errs.from} />
			<Field id="aud-to" label={t('aud.to')} type="date" bind:value={filters.to} error={errs.to} />
			<Field id="aud-member" label={t('aud.member')} bind:value={filters.user_id} options={memberOpts} />
			{#if tab === 'log'}
				<Field id="aud-action" label={t('aud.action')} bind:value={filters.action} dir="ltr" placeholder="invoice." hint={t('aud.action_hint')} error={errs.action} />
			{:else}
				<Field id="aud-kind" label={t('amd.kind')} bind:value={filters.kind} options={kindOpts} error={errs.kind} />
			{/if}
			<Field id="aud-record" label={t('aud.record')} bind:value={filters.record} dir="ltr" error={errs.record} />
		</div>
		<div class="row wrap">
			<button class="btn primary" type="submit" disabled={busy}>{t('aud.apply')}</button>
			<button class="btn ghost" type="button" onclick={clear} disabled={busy}>{t('aud.clear')}</button>
			<span class="grow"></span>
			<button class="btn ghost" type="button" onclick={() => exportAs('csv')}>{t('aud.export_csv')}</button>
			<button class="btn ghost" type="button" onclick={() => exportAs('json')}>{t('aud.export_json')}</button>
		</div>
		<p class="hint">{t('aud.export_hint')}</p>
	</form>

	{#if tab === 'log'}
		{#if !entries}
			<div class="skeleton" style="height: 120px"></div>
		{:else if !entries.length}
			<p class="empty">{t('team.audit_empty')}</p>
		{:else}
			<ol class="list">
				{#each entries as a (a.id)}
					<li class="stack tight rev">
						<span class="row wrap small">
							<code class="strong" dir="ltr">{a.action}</code>
							<span class="muted">{dateTime(a.at)} · <bdi>{a.actor ?? t('hist.unknown_user')}</bdi>{#if a.ip}{' · '}<span class="ip mono" dir="ltr">{a.ip}</span>{/if}</span>
						</span>
						{#if details(a.details)}<span class="small muted mono"><bdi dir="ltr">{details(a.details)}</bdi></span>{/if}
					</li>
				{/each}
			</ol>
		{/if}
	{:else if !amendments}
		<div class="skeleton" style="height: 120px"></div>
	{:else if !amendments.length}
		<p class="empty">{t('amd.none')}</p>
	{:else}
		<ol class="list">
			{#each amendments as r (r.id)}
				<li class="stack tight rev">
					<span class="small">
						<span class="badge">{tc('amd.kind', r.kind)}</span>
						<span class="strong">{r.user ?? t('hist.unknown_user')}</span>
						<span class="muted">· {dateTime(r.at)} · <span class="mono">{t('amd.record', { id: r.record_id.slice(0, 8) })}</span></span>
						{#if r.via}<span class="badge info">{t('hist.via', { name: r.via })}</span>{/if}
					</span>
					<dl class="changes">
						{#each r.changes as c (c.field)}
							<dt class="small muted">{label(c.field)}</dt>
							<dd class="small"><del>{show(c.old)}</del> <span class="muted">{t('hist.arrow')}</span> <ins>{show(c.new)}</ins></dd>
						{/each}
					</dl>
				</li>
			{/each}
		</ol>
	{/if}
	{#if more}
		<div><button class="btn" type="button" onclick={() => load(true)} disabled={busy}>{t('aud.more')}</button></div>
	{:else if (tab === 'log' ? entries : amendments)?.length}
		<p class="small muted">{t('aud.end')}</p>
	{/if}
</section>

<style>
	.rev {
		padding-block: 10px;
	}
	.changes {
		display: grid;
		grid-template-columns: minmax(8em, max-content) 1fr;
		gap: 2px var(--s2);
		margin: 0;
	}
	.changes dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	.grow {
		flex: 1;
	}
	.ip {
		overflow-wrap: normal;
		white-space: nowrap;
	}
	del {
		color: var(--muted);
	}
	ins {
		text-decoration: none;
		font-weight: 550;
	}
</style>
