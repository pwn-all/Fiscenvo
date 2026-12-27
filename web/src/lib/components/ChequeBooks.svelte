<script lang="ts">
	// Cheque books of the bank accounts (docs/BANK.md "Printing cheques"): the leaves' numbers, handed out in order and
	// never twice, voided leaves with their reason, and where each field prints on the leaf, in millimetres, checked
	// with a calibration print held against a real leaf. The fields are fixed: no layout designer.
	import { untrack } from 'svelte';
	import { downloadBlob, get, getBlob, post, put } from '#lib/api.ts';
	import { canWrite, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import type { BankAccount } from '#lib/bank.ts';
	import type { ChequeBook, ChequeLayout } from '#lib/cheques.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';

	let { cid, accounts, open = $bindable(false) }: { cid: string; accounts: BankAccount[]; open: boolean } = $props();
	const base = $derived(`/api/companies/${cid}/bank/cheque-books`);
	let books = $state<ChequeBook[] | null>(null);
	let form = $state({ account: '', first: '', last: '' });
	let errors = $state<Record<string, string>>({});
	let editing = $state<ChequeBook | null>(null);
	let layout = $state<ChequeLayout | null>(null);
	let voidForm = $state({ number: '', reason: '' });
	let busy = $state(false);
	const FIELDS = ['date', 'payee', 'words', 'figures', 'crossing'] as const;

	async function load() {
		try {
			books = (await get<{ items: ChequeBook[] }>(base)).items;
		} catch (e) {
			toastError(e);
		}
	}
	$effect(() => {
		void cid;
		untrack(() => {
			form.account = accounts[0]?.id ?? '';
			load();
		});
	});
	const name = (id: string) => accounts.find((a) => a.id === id)?.name ?? '—';

	async function add(e: SubmitEvent) {
		e.preventDefault();
		errors = {};
		busy = true;
		try {
			await post(base, { account_id: form.account, first: form.first.trim(), last: form.last.trim() });
			toast(t('chq.book_added'));
			form = { account: form.account, first: '', last: '' };
			await load();
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	function edit(b: ChequeBook) {
		editing = b;
		layout = structuredClone($state.snapshot(b.layout)) as ChequeLayout;
		voidForm = { number: b.next ?? '', reason: '' };
		errors = {};
	}

	async function saveLayout(e: SubmitEvent) {
		e.preventDefault();
		if (!editing || !layout) return;
		errors = {};
		busy = true;
		try {
			const saved = await put<ChequeBook>(`${base}/${editing.id}`, { layout: $state.snapshot(layout) });
			toast(t('chq.layout_saved'));
			editing = saved;
			await load();
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function calibrate(b: ChequeBook) {
		try {
			downloadBlob(await getBlob(`${base}/${b.id}/calibration`), 'cheque-calibration.pdf');
		} catch (e) {
			toastError(e);
		}
	}

	async function voidLeaf(e: SubmitEvent) {
		e.preventDefault();
		if (!editing) return;
		errors = {};
		if (busy) return;
		busy = true;
		try {
			editing = await post<ChequeBook>(`${base}/${editing.id}/void`, { number: voidForm.number.trim(), reason: voidForm.reason.trim() });
			toast(t('chq.voided'));
			voidForm = { number: editing.next ?? '', reason: '' };
			await load();
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

<Modal bind:open title={editing ? t('chq.book_layout', { account: name(editing.account_id) }) : t('chq.books')} wide>
	{#if editing && layout}
		<div class="stack">
			<ol class="steps small">
				<li>{t('chq.step_calibrate')}</li>
				<li>{t('chq.step_measure')}</li>
				<li>{t('chq.step_move')}</li>
			</ol>
			<form class="stack" onsubmit={saveLayout} novalidate>
				<div class="grid c4">
					<Field id="lay-w" label={t('chq.leaf_width')} type="number" step="0.1" bind:value={layout.width} error={errors['layout.width']} />
					<Field id="lay-h" label={t('chq.leaf_height')} type="number" step="0.1" bind:value={layout.height} />
					<Field id="lay-lang" label={t('chq.words_in')} bind:value={layout.language} options={[{ value: 'en', label: 'English' }, { value: 'ar', label: 'العربية' }]} error={errors['layout.language']} />
					<Field id="lay-font" label={t('chq.font')} type="number" step="0.5" bind:value={layout.font} error={errors['layout.font']} />
				</div>
				<table class="fields">
					<thead><tr><th>{t('chq.field')}</th><th>{t('chq.from_left')}</th><th>{t('chq.from_top')}</th></tr></thead>
					<tbody>
						{#each FIELDS as f (f)}
							<tr>
								<th scope="row">{tc('chq.field', f)}{#if errors[`layout.${f}`]}<span class="error small"> · {tc('v', errors[`layout.${f}`])}</span>{/if}</th>
								<td><input type="number" step="0.5" inputmode="decimal" dir="ltr" aria-label="{tc('chq.field', f)} · {t('chq.from_left')}" bind:value={layout[f].x} /></td>
								<td><input type="number" step="0.5" inputmode="decimal" dir="ltr" aria-label="{tc('chq.field', f)} · {t('chq.from_top')}" bind:value={layout[f].y} /></td>
							</tr>
						{/each}
					</tbody>
				</table>
				<div class="grid c3">
					<Field id="lay-pitch" label={t('chq.date_pitch')} type="number" step="0.1" bind:value={layout.date_pitch} error={errors['layout.date_pitch']} />
					<Field id="lay-ww" label={t('chq.words_width')} type="number" step="1" bind:value={layout.words_width} error={errors['layout.words_width']} />
					<Field id="lay-gap" label={t('chq.words_gap')} type="number" step="0.5" bind:value={layout.words_gap} />
				</div>
				<p class="hint">{t('chq.mm_hint')}</p>
				<div class="row end wrap">
					<button class="btn ghost" type="button" onclick={() => (editing = null)}>{t('common.back')}</button>
					<button class="btn" type="button" onclick={() => editing && calibrate(editing)}><Icon name="printer" size={16} />{t('chq.calibration')}</button>
					{#if canWrite()}<button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button>{/if}
				</div>
			</form>
			{#if canWrite()}
				<form class="card-inner stack tight" onsubmit={voidLeaf} novalidate>
					<strong>{t('chq.void')}</strong>
					<p class="hint">{t('chq.void_hint')}</p>
					<div class="grid c2">
						<Field id="void-no" field="number" label={t('chq.number')} bind:value={voidForm.number} dir="ltr" error={errors.number} />
						<Field id="void-reason" label={t('chq.reason')} bind:value={voidForm.reason} error={errors.reason} />
					</div>
					<div class="row end"><button class="btn danger" type="submit" disabled={busy}>{t('chq.void')}</button></div>
				</form>
			{/if}
			{#if editing.voided.length}
				<ul class="list">
					{#each editing.voided as v (v.number)}
						<li class="row between wrap item"><span class="mono">{v.number}</span><span class="small muted">{v.reason} · {v.by} · {date(v.at)}</span></li>
					{/each}
				</ul>
			{/if}
		</div>
	{:else}
		<div class="stack">
			<p class="hint">{t('chq.books_hint')}</p>
			{#if books?.length}
				<ul class="list">
					{#each books as b (b.id)}
						<li class="row between wrap item">
							<span class="stack tiny">
								<span class="strong">{name(b.account_id)} · <span class="mono">{b.first}–{b.last}</span></span>
								<span class="small muted">{b.next ? t('chq.book_next', { next: b.next, left: b.left }) : t('chq.book_used_up')}{#if b.voided.length}{' · '}{t('chq.voided_n', { n: b.voided.length })}{/if}</span>
							</span>
							<span class="row">
								<button class="btn sm" type="button" onclick={() => calibrate(b)}><Icon name="printer" size={16} />{t('chq.calibration')}</button>
								<button class="btn sm" type="button" onclick={() => edit(b)}>{t('chq.layout')}</button>
							</span>
						</li>
					{/each}
				</ul>
			{:else if books}
				<p class="small muted">{t('chq.no_books')}</p>
			{/if}
			{#if canWrite()}
				<form class="card-inner stack tight" onsubmit={add} novalidate>
					<strong>{t('chq.add_book')}</strong>
					<div class="grid c3">
						<Field id="book-acc" label={t('chq.account')} bind:value={form.account} options={accounts.map((a) => ({ value: a.id, label: a.name }))} error={errors.account_id} />
						<Field id="book-first" label={t('chq.first_leaf')} bind:value={form.first} dir="ltr" inputmode="numeric" error={errors.first} />
						<Field id="book-last" label={t('chq.last_leaf')} bind:value={form.last} dir="ltr" inputmode="numeric" error={errors.last} />
					</div>
					<div class="row end"><button class="btn primary" type="submit" disabled={busy || !form.account}>{t('chq.add_book')}</button></div>
				</form>
			{/if}
		</div>
	{/if}
</Modal>

<style>
	.item {
		padding-block: var(--s2);
		gap: var(--s1) var(--s2);
	}
	.steps {
		margin: 0;
		padding-inline-start: 1.2rem;
		display: grid;
		gap: var(--s1);
	}
	.fields {
		inline-size: 100%;
		border-collapse: collapse;
	}
	.fields th,
	.fields td {
		padding: var(--s1);
		text-align: start;
	}
	.fields input {
		inline-size: 100%;
		max-inline-size: 8rem;
	}
</style>
