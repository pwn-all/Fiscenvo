<script lang="ts">
	// Opt-in AML profile. Cases stay on this server; the pack is a file, not a filing to goAML.
	import { page } from '$app/state';
	import { get, post, put } from '#lib/api.ts';
	import { downloadBlob, getBlob } from '#lib/api.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money, today } from '#lib/format.ts';
	import { errorText, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import Field from '#lib/components/Field.svelte';

	type Settings = { profile: string; window_days: number; enabled_on: string | null };
	type Retention = { ended_on: string; last_action_on: string; on_hold: boolean };
	type Case = { id: string; name: string | null; report_kind: string; status: string; due_on: string; goaml_ref: string | null; ended_on: string | null; last_action_on: string | null; on_hold: boolean; reason: string | null };

	type Transfer = { id: string; name: string | null; date: string; amount: string };
	type Movement = {
		source_kind: string; source_id: string; date: string; direction: 'received' | 'paid'; name: string | null; identification: string | null;
		document: string | null; document_id: string | null; voucher: string | null; currency: string; amount: string; amount_aed: string;
	};
	const FIU = 'https://uaefiu.gov.ae/en/policies-guidance/frequently-asked-questions/';

	const cid = $derived(page.params.cid!);
	const base = $derived(`/api/companies/${cid}/aml`);
	let settings = $state<Settings | null>(null);
	let profile = $state('none');
	let enabled = $state('');
	let cases = $state<Case[] | null>(null);
	let evidence = $state<Record<string, string>>({});
	let retention = $state<Record<string, Retention>>({});
	let error = $state('');
	let busy = $state(false);
	let transfers = $state<Transfer[]>([]);
	const profiles = ['none', 'dpms', 'broker'];

	async function load() {
		try {
			const [s, list, local] = await Promise.all([
				get<Settings>(`${base}/settings`), get<Case[]>(`${base}/cases`), get<Transfer[]>(`${base}/transfers`)
			]);
			settings = s;
			profile = s.profile;
			enabled = s.enabled_on ?? '';
			cases = list;
			transfers = local;
			retention = Object.fromEntries(list.map((c) => [c.id, {
				ended_on: c.ended_on ?? '', last_action_on: c.last_action_on ?? '', on_hold: c.on_hold
			}]));
			error = '';
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		cid;
		load();
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		try {
			settings = await put<Settings>(`${base}/settings`, { profile, enabled_on: enabled || null });
			toast(t('common.saved'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function file(c: Case) {
		busy = true;
		try {
			await put(`${base}/cases/${c.id}`, { status: 'filed', evidence: (evidence[c.id] ?? '').trim() });
			await load();
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function notReportable(c: Case) {
		const reason = await ask({ title: t('aml.not_reportable_title'), body: t('aml.not_reportable_body'), reason: t('aml.reason'), confirm: t('aml.not_reportable') });
		if (!reason) return;
		busy = true;
		try {
			await put(`${base}/cases/${c.id}`, { status: 'not_reportable', reason });
			await load();
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function count(x: Transfer) {
		busy = true;
		try {
			await post(`${base}/transfers/${x.id}/count`);
			await load();
			toast(t('common.saved'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function saveRetention(c: Case) {
		const edit = retention[c.id]!;
		busy = true;
		try {
			// A date-only edit must leave a hold from another session in place.
			await put(`${base}/cases/${c.id}`, {
				ended_on: edit.ended_on === (c.ended_on ?? '') ? undefined : edit.ended_on || null,
				last_action_on: edit.last_action_on === (c.last_action_on ?? '') ? undefined : edit.last_action_on || null,
				on_hold: edit.on_hold === c.on_hold ? undefined : edit.on_hold
			});
			await load();
			toast(t('common.saved'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	/** What the report asks of each movement, read when a case's list is opened. */
	let movements = $state<Record<string, Movement[]>>({});
	async function show(c: Case, open: boolean) {
		if (!open) return;
		try {
			movements[c.id] = await get<Movement[]>(`${base}/cases/${c.id}/movements`);
		} catch (err) {
			toastError(err);
		}
	}
	const href = (m: Movement) =>
		!m.document_id || m.source_kind.startsWith('deal') ? undefined : m.source_kind.startsWith('expense') ? `/c/${cid}/expenses?open=${m.document_id}` : `/c/${cid}/invoices/${m.document_id}`;

	async function pack(c: Case, kind: 'pack' | 'goaml.xml') {
		try {
			const ext = kind === 'pack' ? 'csv' : 'xml';
			downloadBlob(await getBlob(`${base}/cases/${c.id}/${kind}`), `aml-${c.id}.${ext}`);
		} catch (err) {
			toastError(err);
		}
	}
</script>

<svelte:head><title>{t('aml.title')} · {t('app.name')}</title></svelte:head>

<div class="page stack">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('aml.title')}</h1>
			<p class="muted small">{t('aml.sub')}</p>
		</div>
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	{#if isAdmin()}
		<form class="card stack" onsubmit={save}>
			<Field id="aml-profile" label={t('aml.profile')} bind:value={profile} options={profiles.map((p) => ({ value: p, label: tc('aml.profile', p) }))} />
			<Field id="aml-from" label={t('aml.enabled')} type="date" bind:value={enabled} />
			<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{t('aml.save')}</button></div>
		</form>
	{:else if settings}
		<p class="card">{tc('aml.profile', settings.profile)}{#if settings.enabled_on}{' · '}<bdi>{date(settings.enabled_on)}</bdi>{/if}</p>
	{/if}

	<section class="card stack">
		<h2>{t('aml.cases')}</h2>
		<p class="small muted">{t('aml.pack_note')}</p>
		{#if !cases}
			<div class="skeleton" style="height: 80px"></div>
		{:else if !cases.length}
			<p class="muted">{t('aml.empty')}</p>
		{:else}
			<ul class="list">
				{#each cases as c (c.id)}
					<li class="stack tight entry">
						<div class="row between wrap">
							<span>{#if c.name}<strong>{c.name}</strong>{' · '}{/if}{tc('aml.kind', c.report_kind)} · {tc('aml.status', c.status)}</span>
							<span>{t('tx.due', { date: date(c.due_on) })}</span>
						</div>
						<div class="row wrap">
							<button class="btn sm" type="button" onclick={() => pack(c, 'goaml.xml')}>XML</button>
							<button class="btn sm" type="button" onclick={() => pack(c, 'pack')}>{t('aml.pack')}</button>
						</div>
						{#if c.reason}<p class="small" dir="auto">{t('aml.reason')}: {c.reason}</p>{/if}
						<details ontoggle={(e) => show(c, e.currentTarget.open)}>
							<summary>{t('aml.movements')}</summary>
							{#if !movements[c.id]}
								<div class="skeleton" style="height: 40px"></div>
							{:else}
								<ul class="list">
									{#each movements[c.id]! as m (m.source_kind + m.source_id)}
										<li class="row between wrap entry">
											<span class="stack tight">
												<span>{date(m.date)}{' · '}{t(`aml.${m.direction}`)}{#if m.name}{' · '}<bdi>{m.name}</bdi>{/if}</span>
												<span class="small muted">{#if m.document}{#if href(m)}<a href={href(m)}><bdi>{m.document}</bdi></a>{:else}<bdi>{m.document}</bdi>{/if}{' · '}{/if}{#if m.voucher}<bdi>{m.voucher}</bdi>{' · '}{/if}{#if m.identification}{t('aml.identity')} <bdi dir="ltr">{m.identification}</bdi>{:else}{t('aml.no_identity')}{/if}</span>
											</span>
											<span class="num"><bdi>{money(m.amount, m.currency)}</bdi>{#if m.currency !== 'AED'}{' = '}<bdi>{money(m.amount_aed)}</bdi>{/if}</span>
										</li>
									{/each}
								</ul>
							{/if}
						</details>
						{#if c.status !== 'filed' && c.status !== 'not_reportable' && isAdmin()}
							<label class="stack tight">
								<span class="small">{t('aml.evidence')}</span>
								<input bind:value={evidence[c.id]} />
							</label>
							<div class="row end"><button class="btn sm" type="button" disabled={busy} onclick={() => notReportable(c)}>{t('aml.not_reportable')}</button><button class="btn sm primary" type="button" disabled={busy} onclick={() => file(c)}>{t('aml.file')}</button></div>
						{/if}
						{#if isAdmin()}
							<details>
								<summary>{t('aml.retention')}{#if c.on_hold}{' '}<span class="badge warn">{t('aml.hold')}</span>{/if}</summary>
								<div class="stack">
									<p class="small muted">{t('aml.retain_hint')}</p>
									{#if c.status === 'filed' || c.status === 'not_reportable'}
										<div class="grid c2">
											<Field id="aml-end-{c.id}" type="date" max={today()} label={t('aml.end')} optional bind:value={retention[c.id]!.ended_on} />
											<Field id="aml-action-{c.id}" type="date" max={today()} label={t('aml.action')} optional bind:value={retention[c.id]!.last_action_on} />
										</div>
									{/if}
									<label class="check"><input type="checkbox" bind:checked={retention[c.id]!.on_hold} /><span>{t('aml.hold')}</span></label>
									<div class="row end"><button type="button" class="btn sm" disabled={busy} onclick={() => saveRetention(c)}>{t('common.save')}</button></div>
								</div>
							</details>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</section>

	{#if transfers.length}
		<section class="card stack">
			<h2>{t('aml.transfers')}</h2>
			<p class="small muted">{t('aml.transfers_hint')} <a href={FIU} target="_blank" rel="noreferrer">{t('aml.fiu')}</a></p>
			<ul class="list">
				{#each transfers as x (x.id)}
					<li class="row between wrap entry">
						<span>{#if x.name}<strong><bdi>{x.name}</bdi></strong>{' · '}{/if}{date(x.date)}{' · '}<bdi>{money(x.amount)}</bdi></span>
						{#if isAdmin()}<button class="btn sm" type="button" disabled={busy} onclick={() => count(x)}>{t('aml.transfer_count')}</button>{/if}
					</li>
				{/each}
			</ul>
		</section>
	{/if}
</div>

<style>
	.entry {
		padding-block: 12px;
	}
</style>
