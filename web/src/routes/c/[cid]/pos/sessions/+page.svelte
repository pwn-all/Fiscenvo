<script lang="ts">
	// Point of sale back office (docs/POS.md): register sessions with their X/Z reports, and the till's settings.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { downloadBlob, get, getBlob, put } from '#lib/api.ts';
	import { errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime, money } from '#lib/format.ts';
	import { reportFile, zNumber, type PosState, type SessionSummary } from '#lib/pos.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	let sessions = $state<SessionSummary[] | null>(null);
	let pos = $state<PosState | null>(null);
	let error = $state('');
	let prefix = $state('');
	let maxDiscount = $state('');
	let refunds = $state(false);
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	async function load(id: string) {
		error = '';
		try {
			[sessions, pos] = await Promise.all([get<SessionSummary[]>(`/api/companies/${id}/pos/sessions`), get<PosState>(`/api/companies/${id}/pos`)]);
			({ prefix, cashier_refunds: refunds } = pos.settings);
			maxDiscount = pos.settings.cashier_max_discount;
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		errors = {};
		try {
			pos = await put<PosState>(`/api/companies/${cid}/pos/settings`, {
				prefix: prefix.trim(),
				cashier_max_discount: maxDiscount.trim() || '0',
				cashier_refunds: refunds
			});
			toast(t('pos.settings_saved'));
		} catch (err) {
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function report(s: SessionSummary) {
		try {
			downloadBlob(await getBlob(`/api/companies/${cid}/pos/sessions/${s.id}/report`), reportFile(s));
		} catch (e) {
			toastError(e);
		}
	}
	const tone = (d: string | null) => (d === null || Number(d) === 0 ? '' : Number(d) > 0 ? 'info' : 'warn');
</script>

<svelte:head><title>{t('pos.history')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('pos.title')}</h1>
			<p class="muted small">{t('pos.sub')}</p>
		</div>
		<a class="btn primary" href="/c/{cid}/pos"><Icon name="cart" size={18} />{t('pos.open_till')}</a>
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	<div class="layout">
		<section class="card flush" aria-labelledby="sessions-title">
			<h2 id="sessions-title" class="head">{t('pos.history')}</h2>
			{#if !sessions}
				<div class="stack" style="padding: 16px">{#each [1, 2, 3] as i (i)}<div class="skeleton" style="height: 52px"></div>{/each}</div>
			{:else if !sessions.length}
				<p class="empty">{t('pos.history_empty')}</p>
			{:else}
				<ul class="list">
					{#each sessions as s (s.id)}
						<li class="list-item">
							<span class="grow stack tiny">
								<span class="strong"><span class="mono">{zNumber(s.number)}</span>{s.register ? ` · ${s.register}` : ''} · {s.cashier}</span>
								<span class="small muted">{dateTime(s.opened_at)}{s.closed_at ? ` → ${dateTime(s.closed_at)}` : ''}</span>
							</span>
							<span class="stack tiny end">
								{#if s.net_sales !== null}<span class="strong">{money(s.net_sales)}</span>{/if}
								{#if s.status === 'open'}
									<span class="badge ok">{tc('pos.status', s.status)}</span>
								{:else if s.difference !== null}
									<span class="badge {tone(s.difference)}">{t('pos.difference')} {money(s.difference)}</span>
								{/if}
							</span>
							<button class="btn sm icon" onclick={() => report(s)} title={s.status === 'closed' ? t('pos.z_report') : t('pos.x_report')} aria-label={s.status === 'closed' ? t('pos.z_report') : t('pos.x_report')}>
								<Icon name="download" size={16} />
							</button>
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		{#if pos}
			<form class="card stack loose" onsubmit={save} aria-labelledby="pos-settings-title">
				<h2 id="pos-settings-title">{t('pos.settings')}</h2>
				<fieldset class="stack loose" disabled={!isAdmin()}>
					<Field id="pos-prefix" label={t('pos.prefix')} bind:value={prefix} dir="ltr" maxlength={10} hint={t('pos.prefix_hint')} error={errors.prefix} />
					<Field id="pos-max" label={t('pos.max_discount')} bind:value={maxDiscount} inputmode="decimal" dir="ltr" hint={t('pos.max_discount_hint')} error={errors.cashier_max_discount} />
					<label class="check">
						<input type="checkbox" bind:checked={refunds} />
						<span class="stack tiny"><span>{t('pos.cashier_refunds')}</span><span class="hint">{t('pos.cashier_refunds_hint')}</span></span>
					</label>
				</fieldset>
				{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button></div>{/if}
			</form>
		{/if}
	</div>
</div>

<style>
	.layout {
		display: grid;
		gap: var(--s3);
		align-items: start;
	}
	@media (min-width: 1024px) {
		.layout {
			grid-template-columns: minmax(0, 1fr) 380px;
		}
	}
	.head {
		padding: var(--s2) var(--s3) 0;
	}
	.stack.tiny {
		gap: 2px;
	}
	.end {
		align-items: flex-end;
		text-align: end;
		white-space: nowrap;
	}
</style>
