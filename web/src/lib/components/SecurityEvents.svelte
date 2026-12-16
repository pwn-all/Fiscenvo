<script lang="ts">
	// Settings → Security: the user's recent security events (sign-ins, failures, factor changes).
	import { onMount } from 'svelte';
	import { get } from '#lib/api.ts';
	import { dateTime } from '#lib/format.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { paginate } from '#lib/paging.ts';
	import Pager from './Pager.svelte';

	type Event = { id: number; at: string; action: string; ip: string | null; method: string | null };
	const SIZE_KEY = 'security_events_page_size';
	// Events worth a second look are highlighted.
	const WARN = new Set(['user.new_sign_in', 'user.login_failed', 'user.totp_replayed', 'user.passkey_failed', 'user.recover_failed', 'session.revoked_suspicious', 'oauth.refresh_reused']);

	let events = $state<Event[] | null>(null);
	let page = $state(1);
	let size = $state([10, 25, 50].includes(Number(localStorage.getItem(SIZE_KEY))) ? Number(localStorage.getItem(SIZE_KEY)) : 10);
	const slice = $derived.by(() => {
		const { start, end } = paginate(events?.length ?? 0, page, size);
		return (events ?? []).slice(start, end);
	});

	onMount(async () => (events = await get<Event[]>('/api/auth/security-events').catch(() => [])));
</script>

<section class="card stack">
	<div class="stack tight">
		<h2>{t('sev.title')}</h2>
		<p class="small muted">{t('sev.hint')}</p>
	</div>
	{#if !events}
		<div class="skeleton" style="height: 80px"></div>
	{:else if !events.length}
		<p class="small muted">{t('sev.none')}</p>
	{:else}
		<ul class="list">
			{#each slice as e (e.id)}
				<li class="row between item">
					<span class="stack tiny grow">
						<span class="strong">
							{tc('sev', e.action)}{#if e.method}<span class="muted">{' · '}{tc('sev.method', e.method)}</span>{/if}
						</span>
						<span class="small muted">{dateTime(e.at)}{#if e.ip}{' · '}<span class="mono" dir="ltr">{e.ip}</span>{/if}</span>
					</span>
					{#if WARN.has(e.action)}<span class="badge warn">{t('sev.check')}</span>{/if}
				</li>
			{/each}
		</ul>
		<Pager total={events.length} bind:page bind:size storageKey={SIZE_KEY} />
	{/if}
</section>

<style>
	.item {
		padding-block: 10px;
	}
	.tiny {
		gap: 2px;
	}
</style>
