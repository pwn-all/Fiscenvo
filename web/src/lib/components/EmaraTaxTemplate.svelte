<script lang="ts">
	// The EmaraTax offline VAT 201 template the user downloaded, filled from the approved return and kept with it in the
	// tax archive (docs/TAX-FILING.md "EmaraTax offline template").
	import { ApiError, downloadBlob, postFile } from '#lib/api.ts';
	import { dataUrl } from '#lib/crm.ts';
	import { errorText, fieldErrors, toast } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import Icon from './Icon.svelte';

	// A qualifying e-commerce registrant's return splits box 1 in a way the known template does not carry: not filled.
	let { cid, start, ecommerce = false }: { cid: string; start: string; ecommerce?: boolean } = $props();
	let busy = $state(false);
	let error = $state('');
	let filled = $state<string | null>(null);

	async function pick(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		error = '';
		filled = null;
		// The server's limit (2 MB): a larger file is not sent at all.
		if (file.size > 2 * 1024 * 1024) {
			error = tc('v', 'too_large');
			return;
		}
		busy = true;
		try {
			const { blob, name } = await postFile(`/api/companies/${cid}/filings/vat/${start}/emaratax-template`, { file: await dataUrl(file) });
			filled = name ?? `VAT201-${start}.xlsx`;
			downloadBlob(blob, filled);
			toast(t('etx.filled_toast'));
		} catch (err) {
			const code = fieldErrors(err).file;
			// The card shows on an approved return only: not approved means it was reopened meanwhile.
			const reopened = err instanceof ApiError && err.error === 'not_approved';
			error = code ? tc('v', code) : reopened ? t('err.filing_changed') : errorText(err);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card stack" aria-labelledby="etx-title">
	<div class="stack tight">
		<div class="row head"><Icon name="upload" size={22} /><h2 id="etx-title">{t('etx.title')}</h2></div>
		<p class="small muted">{t('etx.sub')}</p>
	</div>
	{#if ecommerce}
		<p class="alert" role="note">{t('err.template_ecommerce')}</p>
	{:else}
		<ol class="steps stack">
			<li><span class="n" aria-hidden="true">1</span><span>{t('etx.step_download')}</span></li>
			<li>
				<span class="n" aria-hidden="true">2</span>
				<div class="stack tight">
					<span>{t('etx.step_fill')}</span>
					<div class="row">
						<label class="btn primary" aria-disabled={busy}>
							<Icon name="upload" size={18} />{busy ? t('common.loading') : t('etx.pick')}
							<input class="sr-only" type="file" accept=".xlsx,application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" onchange={pick} disabled={busy} />
						</label>
					</div>
					{#if error}<div class="alert danger" role="alert">{error}</div>{/if}
					{#if filled}<div class="alert ok" role="status"><Icon name="check" size={18} /> {t('etx.filled', { name: filled })}</div>{/if}
				</div>
			</li>
			<li><span class="n" aria-hidden="true">3</span><span>{t('etx.step_upload')}</span></li>
		</ol>
	{/if}
</section>

<style>
	/* The icon stays beside a title that wraps on phones. */
	.head {
		flex-wrap: nowrap;
		align-items: flex-start;
	}
	.head h2 {
		min-width: 0;
	}
	.steps {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.steps li {
		display: grid;
		grid-template-columns: 28px minmax(0, 1fr);
		gap: var(--s2);
		align-items: start;
	}
	.n {
		display: inline-grid;
		place-items: center;
		width: 26px;
		height: 26px;
		border-radius: 50%;
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 650;
		font-size: 0.85rem;
	}
	label.btn {
		cursor: pointer;
	}
	.alert {
		overflow-wrap: anywhere;
	}
</style>
