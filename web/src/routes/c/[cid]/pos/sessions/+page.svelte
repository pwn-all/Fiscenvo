<script lang="ts">
	// Point of sale back office (docs/POS.md): register sessions with their X/Z reports, and the till's settings.
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { downloadBlob, get, getBlob, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { canSell, errorText, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import { reportFile, zNumber, type PosCurrency, type PosRegister, type PosState, type SessionSummary } from '#lib/pos.ts';
	import type { Locations } from '#lib/inventory.ts';
	import { today } from '#lib/format.ts';
	import Field from '#lib/components/Field.svelte';
	import Icon from '#lib/components/Icon.svelte';

	const cid = $derived(page.params.cid!);
	let sessions = $state<SessionSummary[] | null>(null);
	let pos = $state<PosState | null>(null);
	let error = $state('');
	let prefix = $state('');
	let maxDiscount = $state('');
	let refunds = $state(false);
	let currencies = $state<PosCurrency[]>([]);
	let registers = $state<PosRegister[]>([]);
	let locations = $state<Locations['locations']>([]);
	let lists = $state<{ id: string; name: string; currency: string; archived: boolean }[]>([]);
	let tillList = $state('');
	let loyalty = $state({ on: false, earn: '1', value: '0.05', expiry: '' });
	let errors = $state<Record<string, string>>({});
	let busy = $state(false);

	async function load(id: string) {
		error = '';
		try {
			[sessions, pos] = await Promise.all([get<SessionSummary[]>(`/api/companies/${id}/pos/sessions`), get<PosState>(`/api/companies/${id}/pos`)]);
			({ prefix, cashier_refunds: refunds } = pos.settings);
			maxDiscount = pos.settings.cashier_max_discount;
			currencies = (pos.settings.currencies ?? []).map((c) => ({ ...c }));
			registers = (pos.settings.registers ?? []).map((r) => ({ name: r.name, location_id: r.location_id ?? '', price_list_id: r.price_list_id ?? '' }));
			tillList = pos.settings.price_list_id ?? '';
			const l = pos.settings.loyalty;
			loyalty = { on: !!l, earn: l?.earn ?? '1', value: l?.value ?? '0.05', expiry: l?.expiry_months ? String(l.expiry_months) : '' };
			lists = (await get<typeof lists>(`/api/companies/${id}/price-lists`).catch(() => [])).filter((l) => !l.archived && l.currency === 'AED');
			// A cashier cannot read the locations, nor see where registers sell from.
			locations = (await get<Locations>(`/api/companies/${id}/stock/locations`).catch(() => null))?.locations.filter((l) => !l.archived) ?? [];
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
				updated_at: pos?.settings.updated_at,
				prefix: prefix.trim(),
				cashier_max_discount: maxDiscount.trim() || '0',
				cashier_refunds: refunds,
				currencies: currencies.map((c) => ({ code: c.code.trim().toUpperCase(), rate: c.rate.trim(), date: c.date })),
				registers: registers.map((r) => ({ name: r.name.trim(), location_id: r.location_id || null, price_list_id: r.price_list_id || null })),
				price_list_id: tillList || null,
				loyalty: loyalty.on ? { earn: loyalty.earn.trim(), value: loyalty.value.trim(), expiry_months: loyalty.expiry.trim() ? Number(loyalty.expiry) : null } : null
			});
			toast(t('pos.settings_saved'));
		} catch (err) {
			if (await changedMeanwhile(err, () => load(cid))) return;
			errors = fieldErrors(err);
			if (!Object.keys(errors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	// Today's Central Bank rates into every currency row (docs/FX-RATES.md): the published rate and its day, as
	// VAT law requires; saved like a typed rate, and each sale still takes the rate of its own day.
	async function fillRates() {
		busy = true;
		try {
			let day = '';
			for (const c of currencies.filter((c) => /^[A-Za-z]{3}$/.test(c.code.trim()))) {
				const q = await get<{ rate: string; rate_date: string }>(`/api/companies/${cid}/fx?currency=${c.code.trim().toUpperCase()}&purpose=vat`);
				[c.rate, c.date, day] = [q.rate, q.rate_date, q.rate_date];
			}
			if (day) toast(t('fx.pos_filled', { date: date(day) }));
		} catch (err) {
			toastError(err);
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
		{#if canSell()}<a class="btn primary" href="/c/{cid}/pos"><Icon name="cart" size={18} />{t('pos.open_till')}</a>{/if}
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
					<div class="stack tight">
						<span class="label">{t('pos.currencies')}</span>
						<span class="hint">{t('pos.currencies_hint')}</span>
						{#each currencies as c, i (i)}
							<div class="row">
								<input class="code" bind:value={c.code} maxlength={3} dir="ltr" aria-label={t('pos.currency')} aria-invalid={!!errors[`currencies.${i}.code`]} />
								<input class="rate" bind:value={c.rate} inputmode="decimal" dir="ltr" placeholder="3.6725" aria-label={t('pos.rate')} aria-invalid={!!errors[`currencies.${i}.rate`]} />
								<input class="day" type="date" bind:value={c.date} aria-label={t('pos.rate_date')} aria-invalid={!!errors[`currencies.${i}.date`]} />
								<button type="button" class="btn ghost sm icon" onclick={() => currencies.splice(i, 1)} aria-label={t('pos.remove')}><Icon name="trash" size={16} /></button>
							</div>
						{/each}
						<div class="row">
							<button type="button" class="btn sm" onclick={() => currencies.push({ code: '', rate: '', date: today() })}><Icon name="plus" size={16} />{t('pos.add_currency')}</button>
							{#if currencies.length}<button type="button" class="btn sm ghost fill" onclick={fillRates} disabled={busy}><Icon name="refresh" size={16} />{t('fx.pos_fill')}</button>{/if}
						</div>
					</div>
					{#if locations.length}
						<div class="stack tight">
							<span class="label">{t('pos.registers')}</span>
							<span class="hint">{t('pos.registers_hint')}</span>
							{#each registers as r, i (i)}
								<div class="stack tiny register">
									<div class="row fx">
										<input class="grow" bind:value={r.name} maxlength={60} placeholder={t('pos.register_hint')} aria-label={t('pos.register')} aria-invalid={!!errors[`registers.${i}.name`]} />
										<button type="button" class="btn ghost sm icon" onclick={() => registers.splice(i, 1)} aria-label={t('pos.remove')}><Icon name="trash" size={16} /></button>
									</div>
									<div class="row fx">
										<select class="grow" bind:value={r.location_id} aria-label={t('pos.register_location')} aria-invalid={!!errors[`registers.${i}.location_id`]}>
											<option value="">{t('pos.default_location')}</option>
											{#each locations as l (l.id)}<option value={l.id}>{l.name || t('stk.main')}</option>{/each}
										</select>
										{#if lists.length}
											<select class="grow" bind:value={r.price_list_id} aria-label={t('pl.register_list')} aria-invalid={!!errors[`registers.${i}.price_list_id`]}>
												<option value="">{t('pl.till_default')}</option>
												{#each lists as l (l.id)}<option value={l.id}>{l.name}</option>{/each}
											</select>
										{/if}
									</div>
								</div>
							{/each}
							<div><button type="button" class="btn sm" onclick={() => registers.push({ name: '', location_id: '', price_list_id: '' })}><Icon name="plus" size={16} />{t('pos.add_register')}</button></div>
						</div>
					{/if}
					<div class="stack tight">
						<label class="check"><input type="checkbox" bind:checked={loyalty.on} /><span class="stack tight"><span>{t('loy.toggle')}</span><span class="hint">{t('loy.toggle_hint')}</span></span></label>
						{#if loyalty.on}
							<div class="grid c2">
								<Field id="loy-earn" label={t('loy.earn')} bind:value={loyalty.earn} inputmode="decimal" dir="ltr" error={errors['loyalty.earn']} />
								<Field id="loy-value" label={t('loy.value')} bind:value={loyalty.value} inputmode="decimal" dir="ltr" error={errors['loyalty.value']} />
								<Field id="loy-expiry" label={t('loy.expiry')} bind:value={loyalty.expiry} inputmode="numeric" dir="ltr" optional error={errors['loyalty.expiry_months']} />
							</div>
						{/if}
					</div>
					{#if lists.length}
						<label class="stack tight">
							<span class="label">{t('pl.till_list')}</span>
							<select bind:value={tillList} aria-invalid={!!errors.price_list_id}>
								<option value="">{t('pl.catalogue_prices')}</option>
								{#each lists as l (l.id)}<option value={l.id}>{l.name}</option>{/each}
							</select>
							<span class="hint">{t('pl.till_hint')}</span>
						</label>
					{/if}
				</fieldset>
				{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button></div>{/if}
			</form>
		{/if}
	</div>
</div>

<style>
	.layout {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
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
	.fx {
		flex-wrap: nowrap;
	}
	.fx .grow {
		min-width: 0;
	}
	.register + .register {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	/* Code and rate stay readable: the day goes to a second line where the card is narrow. An input's own least width is
	   that of twenty letters. */
	.rate,
	.day {
		min-width: 0;
	}
	.code {
		width: 76px;
		text-transform: uppercase;
	}
	.rate {
		flex: 1 0 7rem;
		width: auto;
	}
	.day {
		flex: 1 0 10rem;
		width: auto;
	}
	.fill {
		padding-block: 6px;
		white-space: normal;
	}
	.end {
		align-items: flex-end;
		text-align: end;
		white-space: nowrap;
	}
</style>
