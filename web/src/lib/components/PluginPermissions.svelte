<script lang="ts" module>
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { isHost } from '#lib/plugins.ts';

	/** Plain description of a permission id; each site is "send HTTPS requests to <host>". */
	export const permText = (id: string) => (isHost(id) ? t('plg.perm_net', { host: id.slice(4) }) : tc('plg.perm', id));
</script>

<script lang="ts">
	// One checkbox per permission, grouped by catalogue group, each with its risk, the publisher's reason and the
	// required / owner-only / new markers. Critical permissions can be ticked by an owner only (docs/PLUGINS.md).
	import { groupPerms, RISK_TONE, type Perm } from '#lib/plugins.ts';
	import Icon from './Icon.svelte';

	let {
		id,
		items,
		granted = $bindable(),
		added = [],
		owner
	}: { id: string; items: Perm[]; granted: string[]; added?: string[]; owner: boolean } = $props();
</script>

<div class="stack">
	{#each groupPerms(items) as g (g.group)}
		<fieldset class="stack tight">
			<legend class="label">{tc('plg.group', g.group)}</legend>
			<ul class="perms">
				{#each g.items as p (p.id)}
					{@const isNew = added.includes(p.id)}
					<li class:new={isNew}>
						<label class="check perm" for="{id}-{p.id}">
							<!-- An admin may take a critical permission away but not give it. -->
							<input id="{id}-{p.id}" type="checkbox" value={p.id} bind:group={granted} disabled={p.critical && !owner && !granted.includes(p.id)} />
							<span class="stack tiny grow">
								<span>{permText(p.id)}</span>
								<span class="row wrap tags">
									<span class="badge {RISK_TONE[p.risk]}">{tc('plg.risk', p.risk)}</span>
									{#if p.required}<span class="badge strong-badge">{t('plg.required')}</span>{/if}
									{#if p.critical}<span class="badge danger"><Icon name="lock" size={12} />{t('plg.owner_only')}</span>{/if}
									{#if isNew}<span class="badge accent">{t('plg.new')}</span>{/if}
									<code class="small muted" dir="ltr">{p.id}</code>
								</span>
								{#if p.reason}<span class="small muted reason">{t('plg.reason', { reason: p.reason })}</span>{/if}
							</span>
						</label>
					</li>
				{/each}
			</ul>
		</fieldset>
	{/each}
</div>

<style>
	.perms {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: 6px;
	}
	li {
		padding: 8px 12px;
		border: 1px solid var(--border);
		border-radius: var(--radius-sm);
	}
	li.new {
		border-color: var(--accent);
		background: var(--accent-soft);
	}
	.perm {
		align-items: flex-start;
		min-height: 0;
	}
	.perm input {
		flex: none;
		margin-block-start: 4px;
	}
	.tiny {
		gap: 4px;
	}
	.tags {
		gap: 6px;
	}
	.strong-badge {
		color: var(--text);
	}
	code,
	.reason {
		overflow-wrap: anywhere;
	}
</style>
