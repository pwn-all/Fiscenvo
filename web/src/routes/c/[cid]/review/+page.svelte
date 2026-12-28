<script module lang="ts">
	/** The revision of each record opened from the list: what the reviewer looked at, back on this page too. */
	const opened = new Map<string, number>();
</script>

<script lang="ts">
	// Records flagged for review. Notes stay sealed; the list shows only areas this member can see.
	import { page } from '$app/state';
	import { get, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { latest } from '#lib/latest.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { errorText, toastError } from '#lib/state.svelte.ts';

	type Note = { text: string; by: string; at: string };
	type Item = {
		kind: string;
		record_id: string;
		open: boolean;
		flagged_by: string;
		reason: string | null;
		notes: Note[];
		reviewed_by: string | null;
		reviewed_at: string | null;
		revision: number;
	};
	const key = (i: Item) => `${i.kind}:${i.record_id}`;

	const cid = $derived(page.params.cid!);
	let openOnly = $state(true);
	let items = $state<Item[] | null>(null);
	let picked = $state<Item | null>(null);
	/** What is typed about each record, until it is sent. */
	let drafts = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);

	const last = latest();
	async function load() {
		try {
			items = await last(get<Item[]>(`/api/companies/${cid}/review?open=${openOnly}`));
			error = '';
			if (picked) picked = items.find((i) => i.record_id === picked!.record_id && i.kind === picked!.kind) ?? null;
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		cid;
		openOnly;
		load();
	});

	// The record's own page, where there is one.
	const href = (i: Item): string | null =>
		(
			{
				invoice: `/c/${cid}/invoices/${i.record_id}`,
				expense: `/c/${cid}/expenses?open=${i.record_id}`,
				bank_transaction: `/c/${cid}/bank?line=${i.record_id}`,
				journal: `/c/${cid}/accounting?tab=journal`
			} as Record<string, string>
		)[i.kind] ?? null;

	async function mark(reviewed: boolean) {
		if (!picked) return;
		const item = picked;
		busy = true;
		try {
			const revision = opened.get(key(item)) ?? item.revision;
			await put(`/api/companies/${cid}/review/${item.kind}/${item.record_id}`, { reviewed, note: drafts[key(item)]?.trim() || null, revision });
			delete drafts[key(item)];
			opened.delete(key(item));
			await load();
		} catch (e) {
			if (await changedMeanwhile(e, () => (opened.delete(key(item)), load()))) return;
			toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<svelte:head><title>{t('rev.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('rev.title')}{#if items?.length}<span class="badge warn">{items.length}</span>{/if}</h1>
			<p class="muted small">{t('rev.sub')}</p>
		</div>
		<div class="pills" role="radiogroup">
			<button type="button" class="btn sm" class:primary={openOnly} onclick={() => (openOnly = true)}>{t('rev.open')}</button>
			<button type="button" class="btn sm" class:primary={!openOnly} onclick={() => (openOnly = false)}>{t('rev.closed')}</button>
		</div>
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	<div class="grid c2">
		<section class="card stack">
			{#if !items}
				<div class="skeleton" style="height: 120px"></div>
			{:else if !items.length}
				<p class="muted">{t('rev.empty')}</p>
			{:else}
				<ul class="list">
					{#each items as item (item.kind + item.record_id)}
						<li>
							<button type="button" class="row between wrap item" aria-current={picked?.record_id === item.record_id} onclick={() => (picked = item)}>
								<span>{tc('rev.kind', item.kind)}{#if item.reason}{' · '}{item.reason}{/if}</span>
								<span class="badge">{tc('rev.by', item.flagged_by)}</span>
							</button>
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		{#if picked}
			<aside class="card stack" aria-label={t('rev.note')}>
				<h2>{tc('rev.kind', picked.kind)}</h2>
				{#if href(picked)}<a class="btn sm" href={href(picked)} onclick={() => opened.set(key(picked!), picked!.revision)}>{t('rev.view')}</a>{:else}<p class="small muted" dir="ltr">{picked.record_id}</p>{/if}
				{#if picked.notes.length}
					<ul class="list">
						{#each picked.notes as n, i (i)}
							<li class="stack tight"><span>{n.text}</span><span class="small muted">{dateTime(n.at)}</span></li>
						{/each}
					</ul>
				{/if}
				<label class="stack tight">
					<span class="small">{t('rev.note')}</span>
					<textarea bind:value={() => drafts[key(picked!)] ?? '', (v) => (drafts[key(picked!)] = v)} rows="3"></textarea>
				</label>
				<div class="row end">
					<button class="btn primary" type="button" disabled={busy} onclick={() => mark(true)}>{t('rev.mark')}</button>
				</div>
			</aside>
		{/if}
	</div>
</div>

<style>
	.item {
		width: 100%;
		padding-block: 12px;
		background: none;
		border: 0;
		font: inherit;
		color: inherit;
		text-align: start;
		cursor: pointer;
	}
	.item[aria-current='true'] {
		font-weight: 600;
	}
</style>
