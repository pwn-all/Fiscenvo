<script lang="ts" module>
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { hostSuffix, isHost } from '#lib/plugins.ts';

	/** Plain description of a permission id; each site is "send HTTPS requests to <host>". */
	export const permText = (id: string) => {
		const suffix = hostSuffix(id);
		if (suffix) return t('plg.perm_net_named', { suffix });
		return isHost(id) ? t('plg.perm_net', { host: id.slice(4) }) : tc('plg.perm', id);
	};
</script>

<script lang="ts">
	// One checkbox per permission, grouped by catalogue group, each with its risk, the publisher's reason and the
	// required / owner-only / new markers. Critical permissions can be ticked by an owner only (docs/PLUGINS.md).
	// A host template (`net:*.myshopify.com`) also asks for the one site it may call, typed into `hosts`.
	import { groupPerms, isLabel, labelOf, RISK_TONE, type Perm } from '#lib/plugins.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	let {
		id,
		items,
		granted = $bindable(),
		hosts = $bindable({}),
		added = [],
		owner
	}: { id: string; items: Perm[]; granted: string[]; hosts?: Record<string, string>; added?: string[]; owner: boolean } = $props();
</script>

<div class="stack">
	{#each groupPerms(items) as g (g.group)}
		<fieldset class="stack tight">
			<legend class="label">{tc('plg.group', g.group)}</legend>
			<ul class="perms">
				{#each g.items as p (p.id)}
					{@const isNew = added.includes(p.id)}
					{@const suffix = hostSuffix(p.id)}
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
						{#if suffix && granted.includes(p.id)}
							{@const label = labelOf(hosts[p.id] ?? '', suffix)}
							{@const valid = isLabel(label)}
							<div class="host">
								<Field
									id="{id}-{p.id}-host"
									label={t('plg.host_label')}
									bind:value={hosts[p.id]}
									dir="ltr"
									placeholder="your-store.{suffix}"
									autocomplete="off"
									hint={valid ? t('plg.host_named', { host: `${label}.${suffix}` }) : t('plg.host_hint', { suffix })}
									error={label && !valid ? 'host_invalid' : null}
								/>
							</div>
						{/if}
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
	.host {
		margin-block-start: 8px;
		padding-inline-start: 28px;
	}
</style>
