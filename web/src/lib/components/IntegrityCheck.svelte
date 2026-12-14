<script lang="ts">
	// The integrity check (docs/SECURITY-MODEL.md "Integrity chain", B159): the audit trail's and the posted documents'
	// hash chains walked on the server, each posted record compared with its last entry, and optionally the heads a
	// sealed file carried found again. Owners, admins and auditors.
	import { get } from '#lib/api.ts';
	import { dateTime } from '#lib/format.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, toastError } from '#lib/state.svelte.ts';
	import type { Integrity } from '#lib/types.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();

	let result = $state<Integrity | null>(null);
	let busy = $state(false);
	let anchors = $state({ audit: '', postings: '' });
	let errs = $state<Record<string, string>>({});

	async function run() {
		busy = true;
		errs = {};
		try {
			const q = new URLSearchParams();
			for (const k of ['audit', 'postings'] as const) if (anchors[k].trim()) q.set(k, anchors[k].trim());
			result = await get<Integrity>(`/api/companies/${cid}/integrity${q.size ? `?${q}` : ''}`);
		} catch (e) {
			errs = fieldErrors(e);
			if (!Object.keys(errs).length) toastError(e);
		} finally {
			busy = false;
		}
	}
</script>

<section class="card stack" aria-labelledby="ig-title">
	<div class="row between wrap">
		<div class="row"><Icon name="shield" /><h2 id="ig-title">{t('ig.title')}</h2></div>
		<button class="btn" type="button" onclick={run} disabled={busy}><Icon name="check" size={18} />{busy ? t('common.loading') : t('ig.run')}</button>
	</div>
	<p class="small muted">{t('ig.hint')}</p>
	<details>
		<summary class="small">{t('ig.anchors')}</summary>
		<div class="stack tight anchors">
			<p class="small muted">{t('ig.anchors_hint')}</p>
			<div class="grid c2">
				<Field id="ig-audit" label={t('ig.anchor_audit')} bind:value={anchors.audit} dir="ltr" placeholder="12:9f86d0…" optional error={errs.audit} />
				<Field id="ig-postings" label={t('ig.anchor_postings')} bind:value={anchors.postings} dir="ltr" placeholder="7:2c26b4…" optional error={errs.postings} />
			</div>
		</div>
	</details>
	{#if result}
		<div class="alert {result.ok ? 'ok' : 'danger'}" role="status">
			<Icon name={result.ok ? 'check' : 'alert'} size={18} />
			<span>{result.ok ? t('ig.ok') : t('ig.broken')}</span>
		</div>
		<div class="grid c2">
			{#each [['audit', result.audit, t('ig.audit_chain')], ['postings', result.postings, t('ig.postings_chain')]] as const as [key, chain, label] (key)}
				<div class="stack tight chain">
					<span class="strong">{label}</span>
					<span class="small">
						{t('ig.entries', { n: chain.entries })}{#if key === 'postings'}{' · '}{t('ig.records', { n: result.postings.records })}{/if}
					</span>
					{#if chain.head}
						<span class="small muted">{t('ig.head', { seq: chain.head.seq })}</span>
						<span class="small muted mono hash" dir="ltr">{chain.head.hash}</span>
					{/if}
					{#if chain.break}
						<span class="badge danger long">{t('ig.break', { seq: chain.break.seq, reason: tc('ig.reason', chain.break.reason) })}</span>
					{/if}
					{#if result.anchors[key]}
						{@const a = result.anchors[key]!}
						<span class="badge long {a.matches ? 'ok' : 'danger'}">#{a.seq} · {a.matches ? t('ig.anchor_ok') : t('ig.anchor_bad')}</span>
					{/if}
				</div>
			{/each}
		</div>
		{#if result.postings.changed_count}
			<h3>{t('ig.changed_title', { n: result.postings.changed_count })}</h3>
			<ul class="list">
				{#each result.postings.changed as c (c.seq)}
					<li class="row between wrap changed">
						<span class="stack tight">
							<span>{tc('ig.kind', c.kind)} <span class="small muted mono" dir="ltr">{c.record}</span></span>
							<span class="small muted">#{c.seq}</span>
						</span>
						<span class="badge danger">{tc('ig.changed', c.reason)}</span>
					</li>
				{/each}
			</ul>
		{/if}
		<p class="small muted">{t('ig.checked_at', { date: dateTime(result.checked_at) })}</p>
	{/if}
</section>

<style>
	.anchors {
		margin-block-start: var(--s1);
	}
	.chain {
		padding: var(--s1) var(--s2);
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
		min-width: 0;
	}
	.hash {
		overflow-wrap: anywhere;
	}
	.changed {
		padding-block: 8px;
	}
	/* A sentence in a badge wraps on a phone instead of running out of its card. */
	.long {
		white-space: normal;
		border-radius: var(--radius-sm);
	}
</style>
