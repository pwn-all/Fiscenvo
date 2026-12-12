<script lang="ts">
	// Amendment history of one record (docs/LEDGER.md "Amendments"): who changed it, when, and every
	// changed field before and after. Loaded when opened.
	import { get } from '#lib/api.ts';
	import { dateTime } from '#lib/format.ts';
	import { t } from '#lib/i18n/index.svelte.ts';

	type Change = { field: string; old: unknown; new: unknown };
	type Revision = { id: string; at: string; user: string | null; via: string | null; changes: Change[] };
	let { cid, kind, id }: { cid: string; kind: string; id: string } = $props();

	let revisions = $state<Revision[] | null>(null);
	let failed = $state(false);

	async function load(e: Event) {
		if (!(e.currentTarget as HTMLDetailsElement).open) return;
		failed = false;
		try {
			revisions = await get<Revision[]>(`/api/companies/${cid}/history/${kind}/${id}`);
		} catch {
			failed = true;
		}
	}

	// lines.0.unit_price → lines › 1 › unit price
	const label = (f: string) =>
		f
			.split('.')
			.map((p) => (/^\d+$/.test(p) ? String(Number(p) + 1) : p.replaceAll('_', ' ')))
			.join(' › ');
	const empty = (v: unknown) => v === null || v === undefined || v === '';
	const show = (v: unknown) => (typeof v === 'object' ? JSON.stringify(v) : String(v));
</script>

<details class="card history" ontoggle={load}>
	<summary class="strong">{t('hist.title')}</summary>
	<div class="stack tight body">
		<p class="small muted">{t('hist.hint')}</p>
		{#if failed}
			<p class="small err" role="alert">{t('hist.failed')}</p>
		{:else if !revisions}
			<div class="skeleton" style="height: 48px"></div>
		{:else if !revisions.length}
			<p class="small muted">{t('hist.none')}</p>
		{:else}
			<ol class="list">
				{#each revisions as r (r.id)}
					<li class="stack tight rev">
						<span class="small">
							<span class="strong">{r.user ?? t('hist.unknown_user')}</span>
							<span class="muted">· {dateTime(r.at)}</span>
							{#if r.via}<span class="badge info">{t('hist.via', { name: r.via })}</span>{/if}
						</span>
						<dl class="changes">
							{#each r.changes as c (c.field)}
								<dt class="small muted">{label(c.field)}</dt>
								<dd class="small">
									{#if empty(c.old)}<span class="muted">—</span>{:else}<del>{show(c.old)}</del>{/if}
									<span class="muted" aria-label={t('hist.to')}>{t('hist.arrow')}</span>
									{#if empty(c.new)}<span class="muted">—</span>{:else}<ins>{show(c.new)}</ins>{/if}
								</dd>
							{/each}
						</dl>
					</li>
				{/each}
			</ol>
		{/if}
	</div>
</details>

<style>
	/* Pages place the history after their last card; inside a stack the gap already spaces it. */
	.history {
		margin-block-start: var(--s3);
	}
	:global(.stack) > .history {
		margin-block-start: 0;
	}
	summary {
		cursor: pointer;
	}
	.body {
		margin-block-start: var(--s2);
	}
	.rev {
		padding-block: 10px;
	}
	.changes {
		margin: 0;
		display: grid;
		gap: 2px;
	}
	.changes dt {
		margin-block-start: 6px;
	}
	.changes dd {
		margin: 0;
		overflow-wrap: anywhere;
	}
	/* Each value is isolated, so the arrow follows the page direction even between Latin values. */
	del,
	ins,
	dd > span {
		unicode-bidi: isolate;
	}
	del {
		color: var(--danger);
	}
	ins {
		color: var(--ok);
		text-decoration: none;
	}
	.err {
		color: var(--danger);
	}
</style>
