<script lang="ts">
	// "Add with AI": text or a file → suggestions from the company AI → an editable review table →
	// the selected rows are saved in one request. Nothing is stored before the user confirms.
	import { ApiError, post } from '#lib/api.ts';
	import { errorText, isAdmin } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { isDecimal } from '#lib/validators.ts';
	import { ITEM_TYPES, TAX_CATEGORIES, UNIT_CODES, EXEMPTION_CODES } from '#lib/types.ts';
	import { hsDigits, type Item, type ItemData, type SuggestResult } from '#lib/items.ts';
	import Icon from './Icon.svelte';

	let { cid, onsaved }: { cid: string; onsaved: (items: Item[]) => void } = $props();

	const MAX_BYTES = 5 * 1024 * 1024;
	let text = $state('');
	let file = $state<{ name: string; dataUrl: string } | null>(null);
	let fileError = $state('');
	let busy = $state(false);
	let error = $state('');
	let needsSetup = $state(false);
	let notes = $state<string | null>(null);
	type Row = { item: ItemData; on: boolean; confidence: string; errors: Record<string, string> };
	let rows = $state<Row[] | null>(null);
	const chosen = $derived((rows ?? []).filter((r) => r.on));

	const read = (f: File, as: 'text' | 'url') =>
		new Promise<string>((resolve, reject) => {
			const r = new FileReader();
			r.onload = () => resolve(String(r.result));
			r.onerror = () => reject(r.error);
			if (as === 'text') r.readAsText(f);
			else r.readAsDataURL(f);
		});

	async function pick(input: HTMLInputElement) {
		fileError = '';
		const f = input.files?.[0];
		input.value = '';
		if (!f) return;
		if (f.size > MAX_BYTES) return void (fileError = t('v.file_too_large'));
		// Spreadsheets and text are read here and sent as text; images and PDFs go to the model as files.
		if (/\.(csv|tsv|txt)$/i.test(f.name) || f.type.startsWith('text/')) {
			text = [text.trim(), (await read(f, 'text')).slice(0, 20_000)].filter(Boolean).join('\n\n').slice(0, 20_000);
			return;
		}
		if (!['image/png', 'image/jpeg', 'image/webp', 'application/pdf'].includes(f.type)) return void (fileError = t('v.invalid_file'));
		file = { name: f.name, dataUrl: await read(f, 'url') };
	}

	async function suggest() {
		if (!text.trim() && !file) return void (error = t('v.required'));
		busy = true;
		error = '';
		needsSetup = false;
		try {
			const res = await post<SuggestResult>(`/api/companies/${cid}/items/suggest`, { text: text.trim() || undefined, file: file?.dataUrl });
			notes = res.notes ?? null;
			rows = res.suggestions.map((s) => ({ item: s.item, on: !Object.keys(s.errors).length, confidence: s.confidence, errors: s.errors }));
		} catch (e) {
			needsSetup = e instanceof ApiError && e.error === 'ai_not_configured';
			error = needsSetup ? '' : errorText(e);
		} finally {
			busy = false;
		}
	}

	/** Mirrors the server's checks for the fields the table edits. */
	function check(r: Row): Record<string, string> {
		const e: Record<string, string> = {};
		if (!r.item.name.trim()) e.name = 'required';
		if (r.item.price && !isDecimal(String(r.item.price), 4)) e.price = 'invalid_decimal';
		const hs = hsDigits(r.item.hs_code);
		if (hs && !/^\d{4,12}$/.test(hs)) e.hs_code = 'invalid';
		return e;
	}

	async function save() {
		if (!rows) return;
		let ok = true;
		for (const r of chosen) {
			r.errors = check(r);
			if (Object.keys(r.errors).length) ok = false;
		}
		if (!ok || !chosen.length) return;
		busy = true;
		error = '';
		try {
			const items = chosen.map((r) => ({
				...r.item,
				hs_code: r.item.item_type === 'S' ? undefined : hsDigits(r.item.hs_code) || undefined,
				price: String(r.item.price || '0')
			}));
			onsaved(await post<Item[]>(`/api/companies/${cid}/items/bulk`, { items }));
		} catch (e) {
			error = errorText(e);
			// Server errors come back as items.<index among chosen>.<field>.
			if (e instanceof ApiError) {
				for (const [k, code] of Object.entries(e.fields)) {
					const m = /^items\.(\d+)\.(.+)$/.exec(k);
					const target = m ? chosen[Number(m[1])] : chosen.length === 1 ? chosen[0] : undefined;
					if (target) target.errors = { ...target.errors, [m ? m[2] : k]: code };
				}
			}
		} finally {
			busy = false;
		}
	}
</script>

<div class="stack loose">
	{#if !rows}
		<p class="muted small">{t('items.ai_intro')}</p>
		<div class="field">
			<label for="ai-text">{t('items.ai_text')}</label>
			<textarea id="ai-text" rows="6" bind:value={text} maxlength={20000} placeholder={t('items.ai_placeholder')}></textarea>
		</div>
		<div class="row between">
			<label class="btn sm file">
				<Icon name="upload" size={16} />{file ? file.name : t('items.ai_file')}
				<input type="file" accept="image/png,image/jpeg,image/webp,application/pdf,.csv,.tsv,.txt,text/plain,text/csv" onchange={(e) => pick(e.currentTarget)} />
			</label>
			{#if file}<button type="button" class="btn ghost sm" onclick={() => (file = null)}><Icon name="x" size={16} />{t('items.ai_remove_file')}</button>{/if}
		</div>
		{#if fileError}<p class="err" role="alert">{fileError}</p>{:else}<p class="hint">{t('items.ai_file_hint')}</p>{/if}
		{#if needsSetup}
			<div class="alert warn" role="alert">
				{t('items.ai_setup')}
				{#if isAdmin()}<a href="/c/{cid}/settings?tab=ai">{t('items.ai_setup_link')}</a>{/if}
			</div>
		{/if}
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
		<p class="small muted">{t('items.ai_privacy')}</p>
		<div class="row end">
			<button type="button" class="btn primary" onclick={suggest} disabled={busy}><Icon name="chat" size={18} />{busy ? t('items.ai_reading') : t('items.ai_suggest')}</button>
		</div>
	{:else if !rows.length}
		<p class="muted">{t('items.ai_none')}</p>
		<div class="row end"><button type="button" class="btn" onclick={() => (rows = null)}>{t('common.back')}</button></div>
	{:else}
		<h3>{t('items.ai_review')}</h3>
		{#if notes}<div class="alert" role="status">{notes}</div>{/if}
		{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
		<ul class="review">
			{#each rows as r, i (i)}
				<li class:off={!r.on}>
					<label class="check pick">
						<input type="checkbox" bind:checked={r.on} aria-label={t('items.select')} />
						<span class="badge {r.confidence === 'high' ? 'ok' : r.confidence === 'medium' ? 'warn' : 'danger'}">{t(`items.confidence.${r.confidence}` as 'items.confidence.high')}</span>
					</label>
					<div class="cells">
						<div class="field name">
							<label for="s{i}-name">{t('items.name')}</label>
							<input id="s{i}-name" bind:value={r.item.name} aria-invalid={!!r.errors.name} disabled={!r.on} />
							{#if r.errors.name}<span class="err">{tc('v', r.errors.name)}</span>{/if}
						</div>
						<div class="field">
							<label for="s{i}-price">{t('items.price_short')} ({r.item.currency})</label>
							<input id="s{i}-price" bind:value={r.item.price} inputmode="decimal" dir="ltr" aria-invalid={!!r.errors.price} disabled={!r.on} />
							{#if r.errors.price}<span class="err">{tc('v', r.errors.price)}</span>{/if}
						</div>
						<div class="field">
							<label for="s{i}-unit">{t('items.unit')}</label>
							<select id="s{i}-unit" bind:value={r.item.unit_code} disabled={!r.on}>
								{#each UNIT_CODES as u (u)}<option value={u}>{tc('unit', u)}</option>{/each}
							</select>
						</div>
						<div class="field">
							<label for="s{i}-type">{t('items.type')}</label>
							<select id="s{i}-type" bind:value={r.item.item_type} disabled={!r.on}>
								{#each ITEM_TYPES as it (it)}<option value={it}>{tc('item', it)}</option>{/each}
							</select>
						</div>
						<div class="field">
							<label for="s{i}-tax">{t('items.vat')}</label>
							<select id="s{i}-tax" bind:value={r.item.tax_category} disabled={!r.on}>
								{#each TAX_CATEGORIES as c (c)}<option value={c}>{tc('tax', c)}</option>{/each}
							</select>
						</div>
						{#if r.item.tax_category === 'E'}
							<div class="field">
								<label for="s{i}-ex">{t('items.exemption')}</label>
								<select id="s{i}-ex" bind:value={r.item.exemption_code} aria-invalid={!!r.errors.exemption_code} disabled={!r.on}>
									<option value={undefined}>–</option>
									{#each EXEMPTION_CODES as c (c)}<option value={c}>{tc('ex', c)}</option>{/each}
								</select>
							</div>
						{/if}
						{#if r.item.item_type !== 'S'}
							<div class="field">
								<label for="s{i}-hs">{t('items.hs_code')}</label>
								<input id="s{i}-hs" bind:value={r.item.hs_code} inputmode="numeric" dir="ltr" aria-invalid={!!r.errors.hs_code} disabled={!r.on} />
								{#if r.errors.hs_code}<span class="err">{tc('v', r.errors.hs_code)}</span>{/if}
							</div>
						{/if}
					</div>
					{#if Object.keys(r.errors).some((k) => !['name', 'price', 'hs_code'].includes(k))}
						<p class="err">{Object.entries(r.errors).filter(([k]) => !['name', 'price', 'hs_code'].includes(k)).map(([k, c]) => `${k}: ${tc('v', c)}`).join(' · ')}</p>
					{/if}
				</li>
			{/each}
		</ul>
		<div class="row between">
			<button type="button" class="btn" onclick={() => (rows = null)}>{t('common.back')}</button>
			<button type="button" class="btn primary" onclick={save} disabled={busy || !chosen.length}>{busy ? t('common.loading') : t('items.ai_save', { n: chosen.length })}</button>
		</div>
	{/if}
</div>

<style>
	.file {
		position: relative;
		overflow: hidden;
		max-width: 100%;
	}
	.file input {
		position: absolute;
		inset: 0;
		opacity: 0;
		cursor: pointer;
	}
	.review {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--s1);
	}
	.review li {
		display: flex;
		flex-direction: column;
		gap: var(--s1);
		padding: 12px var(--s2);
		border-radius: var(--radius);
		background: var(--surface-2);
		transition: opacity 0.2s var(--ease);
	}
	.review li.off {
		opacity: 0.55;
	}
	.review :global(input:not([type='checkbox'])),
	.review select {
		background: var(--surface-3);
		min-height: 40px;
		padding-block: 8px;
	}
	.pick {
		min-height: 0;
		justify-content: space-between;
	}
	.cells {
		display: grid;
		gap: var(--s1);
		grid-template-columns: repeat(2, minmax(0, 1fr));
	}
	.cells .name {
		grid-column: 1 / -1;
	}
	@media (min-width: 900px) {
		.cells {
			grid-template-columns: repeat(5, minmax(0, 1fr));
		}
	}
</style>
