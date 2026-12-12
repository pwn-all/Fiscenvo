<script lang="ts">
	// Settings → Customize → Automation rules (owners and admins; docs/CUSTOMIZATION.md): one card per rule
	// with its event, whose access it runs with and its last run; a card to set up a new one.
	import { untrack } from 'svelte';
	import { get } from '#lib/api.ts';
	import { errorText } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import type { Member } from '#lib/types.ts';
	import { loadFields, type FieldDef, type Rule, type Run } from '#lib/custom.ts';
	import SetupCard from './SetupCard.svelte';
	import RuleEditor from './RuleEditor.svelte';

	let { cid }: { cid: string } = $props();
	let rules = $state<Rule[] | null>(null);
	let runs = $state<Run[]>([]);
	let fields = $state<FieldDef[]>([]);
	let members = $state<Member[]>([]);
	let endpoints = $state<{ id: string; url: string; description: string }[]>([]);
	let stages = $state<{ id: string; name: string }[]>([]);
	let open = $state<Record<string, boolean>>({ new: false });
	let error = $state('');
	let fresh = $state(0); // remounts the new-rule editor after a save

	async function load(c: string) {
		try {
			const base = `/api/companies/${c}`;
			const [r, f, m, w, s] = await Promise.all([
				get<{ rules: Rule[]; runs: Run[] }>(`${base}/automation-rules`),
				loadFields(c, true),
				get<{ members: Member[] }>(`${base}/members`),
				get<{ endpoints: { id: string; url: string; description: string }[] }>(`${base}/webhooks`).catch(() => ({ endpoints: [] })),
				get<{ stages: { id: string; name: string }[] }>(`${base}/crm/settings`).catch(() => ({ stages: [] }))
			]);
			[rules, runs, fields, members, endpoints, stages] = [r.rules, r.runs, f, m.members, w.endpoints ?? [], s.stages ?? []];
			open = { new: false, ...Object.fromEntries(r.rules.map((x) => [x.id, false])) };
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const c = cid;
		untrack(() => load(c));
	});

	async function saved(r: Rule) {
		const full = await get<Rule>(`/api/companies/${cid}/automation-rules/${r.id}`);
		const i = rules!.findIndex((x) => x.id === r.id);
		if (i >= 0) rules![i] = full;
		else {
			rules!.push(full);
			open = { ...open, new: false, [r.id]: false };
			fresh++;
		}
	}
	// An opened rule fetches its own run log (the list carries the company's latest runs only).
	$effect(() => {
		for (const r of rules ?? []) {
			if (open[r.id] && !r.runs) {
				untrack(async () => {
					const full = await get<Rule>(`/api/companies/${cid}/automation-rules/${r.id}`);
					rules = rules!.map((x) => (x.id === r.id ? full : x));
				});
			}
		}
	});

	function status(r: Rule): string {
		const parts = [`${tc('rl.obj', r.object)} ${r.event === 'overdue' && r.days ? t('rl.ev.overdue_n', { n: r.days }) : r.event === 'invoice_due' && r.days !== null && r.days !== undefined ? t('rl.ev.invoice_due_n', { n: r.days }) : tc('rl.ev', r.event)}`];
		if (r.saved_by_name) parts.push(t('rl.saved_by', { name: r.saved_by_name }));
		const last = runs.find((x) => x.rule_id === r.id) ?? r.runs?.[0];
		parts.push(last ? t('rl.last', { when: dateTime(last.at), status: tc('rl.status', last.status) }) : t('rl.never'));
		return parts.join(' · ');
	}
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !rules}
	<div class="skeleton" style="height: 200px"></div>
{:else}
	<div class="stack">
		{#each rules as r (r.id)}
			<SetupCard id="rule-{r.id}" icon="repeat" title={r.active ? r.name : `${r.name} · ${t('rl.off')}`} status={status(r)} done={r.active} bind:open={open[r.id]}>
				<RuleEditor {cid} rule={r} {fields} {members} {endpoints} {stages} onsaved={saved} ondeleted={() => (rules = rules!.filter((x) => x.id !== r.id))} />
			</SetupCard>
		{/each}
		<SetupCard id="rule-new" icon="plus" title={t('rl.new')} status={t('rl.new_status')} bind:open={open.new}>
			{#key fresh}
				<RuleEditor {cid} rule={null} {fields} {members} {endpoints} {stages} onsaved={saved} ondeleted={() => {}} />
			{/key}
		</SetupCard>
		<p class="small muted">{t('rl.limits')}</p>
	</div>
{/if}
