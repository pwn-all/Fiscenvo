<script lang="ts">
	// Management packs for owners and admins (docs/REPORTS.md): one setup card per pack with its schedule
	// and last delivery, "Send now", and a card to set up a new one.
	import { untrack } from 'svelte';
	import { get, post } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { errorText, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date } from '#lib/format.ts';
	import type { Member } from '#lib/types.ts';
	import { scheduleText, type Delivery, type Pack, type SavedReport } from '#lib/reports.ts';
	import SetupCard from './SetupCard.svelte';
	import PackEditor from './PackEditor.svelte';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	let packs = $state<Pack[] | null>(null);
	let reports = $state<SavedReport[]>([]);
	let members = $state<Member[]>([]);
	let open = $state<Record<string, boolean>>({ new: false });
	let error = $state('');
	let sending = $state('');

	async function load(c: string) {
		try {
			const [p, r, m] = await Promise.all([
				get<Pack[]>(`/api/companies/${c}/report-packs`),
				get<SavedReport[]>(`/api/companies/${c}/custom-reports`),
				get<{ members: Member[] }>(`/api/companies/${c}/members`)
			]);
			[packs, reports, members] = [p, r, m.members];
			open = { new: false, ...Object.fromEntries(p.map((x) => [x.id, false])) };
		} catch (e) {
			error = errorText(e);
		}
	}
	$effect(() => {
		const c = cid;
		untrack(() => load(c));
	});

	function put(p: Pack) {
		if (!packs) return;
		const i = packs.findIndex((x) => x.id === p.id);
		if (i >= 0) packs[i] = p;
		else packs.push(p);
	}

	function saved(p: Pack) {
		const created = !packs?.some((x) => x.id === p.id);
		put(p);
		if (created) open = { ...open, new: false, [p.id]: false };
	}

	async function send(p: Pack) {
		sending = p.id;
		try {
			const d = await post<Delivery>(`/api/companies/${cid}/report-packs/${p.id}/email`, { updated_at: p.updated_at });
			if (d.status === 'sent') toast(t('mp.sent', { n: d.recipients }));
			else toast(t('mp.not_sent', { reason: tc('mp.err', d.error ?? 'send_failed') }), 'err');
			put(await get<Pack>(`/api/companies/${cid}/report-packs/${p.id}`));
		} catch (e) {
			if (await changedMeanwhile(e, async () => put(await get<Pack>(`/api/companies/${cid}/report-packs/${p.id}`)))) return;
			toastError(e);
		} finally {
			sending = '';
		}
	}

	function status(p: Pack): string {
		const parts = [scheduleText(p.schedule), t('mp.next', { date: date(p.next_run) })];
		const last = p.deliveries[0];
		if (last) parts.push(`${tc('mp.status', last.status)} ${date(last.at)}`);
		return parts.join(' · ');
	}
</script>

{#if error}
	<div class="alert danger" role="alert">{error}</div>
{:else if !packs}
	<div class="skeleton" style="height: 200px"></div>
{:else}
	<div class="stack loose">
		<p class="muted">{t('mp.intro')}</p>
		{#each packs as p (p.id)}
			<SetupCard id="pack-{p.id}" icon="send" title={p.name} status={status(p)} done={p.deliveries[0]?.status === 'sent'} bind:open={open[p.id]}>
				{#snippet actions()}
					<button type="button" class="btn" onclick={() => send(p)} disabled={!!sending}>
						<Icon name="send" size={18} />{sending === p.id ? t('common.loading') : t('mp.send_now')}
					</button>
				{/snippet}
				<PackEditor {cid} pack={p} {reports} {members} onsaved={saved} ondeleted={() => (packs = packs!.filter((x) => x.id !== p.id))} />
			</SetupCard>
		{/each}
		<SetupCard id="pack-new" icon="plus" title={t('mp.new')} status={t('mp.new_status')} bind:open={open.new}>
			<PackEditor {cid} pack={null} {reports} {members} onsaved={saved} ondeleted={() => {}} />
		</SetupCard>
	</div>
{/if}
