<script lang="ts">
	// Tax → Disclosures: every voluntary disclosure, newest first, with its deadline or its submission.
	import { onMount } from 'svelte';
	import { get } from '#lib/api.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, money } from '#lib/format.ts';
	import type { Disclosure } from '#lib/types.ts';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let list = $state<Disclosure[] | null>(null);
	onMount(async () => {
		list = await get<Disclosure[]>(`/api/companies/${cid}/disclosures`).catch((e) => {
			toastError(e);
			return [];
		});
	});
	const kindLabel = (k: string) => (k === 'vat' ? t('tx.vat_return') : k === 'excise' ? t('tx.excise_return') : t('tx.ct_return'));
	const tone = { draft: '', approved: 'info', submitted: 'ok' } as const;
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('vd.title')}</h2>
		<p class="small muted">{t('vd.hint')}</p>
	</div>
</section>
{#if !list}
	<div class="skeleton" style="height: 120px"></div>
{:else if !list.length}
	<p class="muted">{t('vd.none')}</p>
{:else}
	<section class="card flush">
		<ul class="list">
			{#each list as d (d.id)}
				<li>
					<a class="list-item row" href="/c/{cid}/tax/disclosures/{d.id}">
						<span class="grow stack tight">
							<span class="strong">{kindLabel(d.kind)} · {t('tx.period', { from: date(d.period_start), to: date(d.period_end) })}</span>
							<span class="small muted">
								{t('vd.difference')}: {money(d.difference)}
								· {d.status === 'submitted' ? `${t('vd.submitted_on')} ${date(d.submitted_on ?? '')}` : d.deadline ? `${t('vd.deadline')} ${date(d.deadline)}` : t('vd.closed')}
							</span>
						</span>
						<span class="badge {tone[d.status]}">{tc('vd.st', d.status)}</span>
						<Icon name="chevron" size={18} />
					</a>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<style>
	a.list-item {
		gap: var(--s2);
		color: inherit;
		text-decoration: none;
	}
</style>
