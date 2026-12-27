<script lang="ts">
	// Bank page → Bank feeds: connections to banks through the operator's bank bridge. Hidden when no
	// bridge is configured. Owners and admins connect, map and disconnect; accountants sync.
	import { onMount } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { canWrite, fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { date, dateTime, money } from '#lib/format.ts';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';

	type Provider = {
		id: string;
		name: string;
		country?: string;
		auth: 'credentials' | 'redirect';
		fields: { name: string; label: string; secret: boolean; required: boolean }[];
		features?: string[];
	};
	type Balance = { bank: string; book: string; currency: string; difference: string | null } | null;
	type Connection = {
		id: string;
		provider: string;
		status: 'pending' | 'connected' | 'needs_reconnect' | 'error';
		last_sync_at: string | null;
		last_error: string | null;
		accounts: { id: string; name: string; iban?: string | null; currency: string; mapped_to: string | null }[];
		last: { accounts: { account: string; imported: number; duplicates: number; issues?: { line: string; code: string; booking_date: string }[]; balance: Balance }[] } | null;
		/** The bank's notifications: lines ahead of its statement. */
		events: { enabled: boolean; refused: boolean; last_at: string | null };
	};
	type Feeds = { configured: boolean; connections: Connection[]; bank_accounts: { id: string; name: string; currency: string }[] };

	let { cid, onsynced }: { cid: string; onsynced?: () => void } = $props();
	const url = $derived(`/api/companies/${cid}/bank-feeds`);
	let feeds = $state<Feeds | null>(null);
	let providers = $state<Provider[]>([]);
	let connecting = $state(false);
	let provider = $state('');
	let creds = $state<Record<string, string>>({});
	let errs = $state<Record<string, string>>({});
	let busy = $state('');
	let mapping = $state<Record<string, Record<string, string>>>({});

	const chosen = $derived(providers.find((p) => p.id === provider));
	const notifies = (c: Connection) => !!providers.find((p) => p.id === c.provider)?.features?.includes('events');
	const names = $derived(new Map(providers.map((p) => [p.id, p.name])));
	const tone: Record<Connection['status'], string> = { connected: 'ok', pending: 'info', needs_reconnect: 'warn', error: 'warn' };

	async function load() {
		try {
			feeds = await get<Feeds>(url);
			mapping = Object.fromEntries(feeds.connections.map((c) => [c.id, Object.fromEntries(c.accounts.map((a) => [a.id, a.mapped_to ?? '']))]));
			if (feeds.configured && isAdmin() && !providers.length) providers = (await get<{ providers: Provider[] }>(`${url}/providers`)).providers;
		} catch (e) {
			toastError(e);
		}
	}
	onMount(load);

	function startConnect(id = '') {
		connecting = true;
		provider = id || providers[0]?.id || '';
		creds = {};
		errs = {};
	}

	async function connect(e: SubmitEvent) {
		e.preventDefault();
		if (!chosen) return;
		busy = 'connect';
		errs = {};
		try {
			const credentials = Object.fromEntries(Object.entries(creds).filter(([, v]) => v.trim()));
			const res = await post<{ id: string; status: string; redirect_url?: string }>(url, { provider: chosen.id, credentials });
			if (res.status === 'redirect' && res.redirect_url) {
				// The bank's consent page sends the user to /bank-feeds/callback, which finishes here.
				sessionStorage.setItem('bankfeed_pending', JSON.stringify({ cid, id: res.id, at: Date.now() }));
				location.assign(res.redirect_url);
				return;
			}
			connecting = false;
			toast(t('bf.connected_toast'));
			await accounts(res.id);
		} catch (err) {
			errs = Object.fromEntries(Object.entries(fieldErrors(err)).map(([k, v]) => [k.replace('credentials.', ''), v]));
			if (!Object.keys(errs).length) toastError(err);
		} finally {
			busy = '';
		}
	}

	async function accounts(id: string) {
		busy = `acc:${id}`;
		try {
			await post(`${url}/${id}/accounts`);
			await load();
		} catch (e) {
			toastError(e);
			await load();
		} finally {
			busy = '';
		}
	}

	async function saveMapping(c: Connection) {
		busy = `map:${c.id}`;
		try {
			const m = Object.fromEntries(Object.entries(mapping[c.id] ?? {}).map(([k, v]) => [k, v || null]));
			await put(`${url}/${c.id}/mapping`, { mapping: m });
			toast(t('bf.mapping_saved'));
			await load();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	async function sync(c: Connection) {
		busy = `sync:${c.id}`;
		try {
			const r = await post<{ imported: number }>(`${url}/${c.id}/sync`);
			toast(t('bf.synced', { n: r.imported ?? 0 }));
			onsynced?.();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
			await load();
		}
	}

	async function setEvents(c: Connection, enabled: boolean) {
		busy = `ev:${c.id}`;
		try {
			await put(`${url}/${c.id}/events`, { enabled });
			toast(t(enabled ? 'bn.on' : 'bn.off'));
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
			await load();
		}
	}

	async function disconnect(c: Connection) {
		if (!(await ask({ title: t('bf.disconnect_title'), body: t('bf.disconnect_body'), confirm: t('bf.disconnect'), danger: true }))) return;
		busy = `del:${c.id}`;
		try {
			await del(`${url}/${c.id}`);
			toast(t('bf.disconnected'));
			await load();
		} catch (e) {
			toastError(e);
		} finally {
			busy = '';
		}
	}

	const options = (currency: string) => [
		{ value: '', label: t('bf.not_synced') },
		...(feeds?.bank_accounts ?? []).filter((b) => b.currency === currency).map((b) => ({ value: b.id, label: b.name }))
	];
</script>

{#if feeds?.configured}
	<section class="card stack feeds" aria-labelledby="bf-title">
		<div class="row between wrap">
			<div class="stack tiny">
				<h2 id="bf-title">{t('bf.title')}</h2>
				<p class="small muted">{t('bf.sub')}</p>
			</div>
			{#if isAdmin() && providers.length && !connecting}
				<button class="btn" onclick={() => startConnect()}><Icon name="plus" size={18} />{t('bf.connect')}</button>
			{/if}
		</div>

		{#if connecting}
			<form class="stack connect" onsubmit={connect} novalidate>
				<Field id="bf-provider" label={t('bf.provider')} bind:value={provider} options={providers.map((p) => ({ value: p.id, label: p.name }))} />
				{#each chosen?.fields ?? [] as f (f.name)}
					<Field
						id="bf-{f.name}"
						label={f.label}
						type={f.secret ? 'password' : 'text'}
						bind:value={creds[f.name]}
						autocomplete="off"
						dir="ltr"
						optional={!f.required}
						error={errs[f.name]}
					/>
				{/each}
				<p class="small muted">{chosen?.auth === 'redirect' ? t('bf.redirect_note') : t('bf.secret_note')}</p>
				<div class="row end">
					<button type="button" class="btn ghost" onclick={() => (connecting = false)}>{t('common.cancel')}</button>
					<button class="btn primary" type="submit" disabled={busy === 'connect' || !chosen}>{t('bf.connect_go')}</button>
				</div>
			</form>
		{/if}

		{#if !feeds.connections.length && !connecting}
			<p class="muted">{t('bf.none')}</p>
		{/if}

		{#each feeds.connections as c (c.id)}
			<div class="conn stack">
				<div class="row between wrap">
					<div class="stack tiny">
						<span class="strong">{names.get(c.provider) ?? c.provider}</span>
						<span class="small muted">
							{c.last_sync_at ? t('bf.last_sync', { date: dateTime(c.last_sync_at) }) : t('bf.never')}
							{#if c.last_error}· {tc('bf.error', c.last_error)}{/if}
						</span>
						{#if c.events.last_at}<span class="small muted">{t('bn.last', { date: dateTime(c.events.last_at) })}</span>{/if}
					</div>
					<span class="badge {tone[c.status]}">{tc('bf.status', c.status)}</span>
				</div>

				{#if c.accounts.length}
					<ul class="list accounts">
						{#each c.accounts as a (a.id)}
							{@const r = c.last?.accounts.find((x) => x.account === a.id)}
							<li class="stack tiny">
								<div class="row between wrap">
									<span>{a.name} <span class="small muted" dir="ltr">{a.iban ? `•••• ${a.iban.slice(-4)}` : ''} {a.currency}</span></span>
									{#if isAdmin()}
										<span class="map"><Field id="bf-map-{c.id}-{a.id}" label={t('bf.map_to')} bind:value={mapping[c.id][a.id]} options={options(a.currency)} /></span>
									{/if}
								</div>
								{#if r}
									<span class="small muted">
										{t('bf.result', { n: r.imported, d: r.duplicates })}
										{#if r.balance}
											· {t('bf.balance', { bank: money(r.balance.bank, r.balance.currency), book: money(r.balance.book, r.balance.currency) })}
											· {#if r.balance.difference && Number(r.balance.difference) !== 0}<span class="warn-text">{t('bf.difference', { amount: money(r.balance.difference, r.balance.currency) })}</span>{:else}{t('bf.balance_ok')}{/if}
										{/if}
									</span>
									{#each r.issues ?? [] as issue}
										<a class="small warn-text" href={`/c/${cid}/bank?line=${issue.line}`}>{date(issue.booking_date)} · {tc('bf.issue', issue.code)}</a>
									{/each}
								{/if}
							</li>
						{/each}
					</ul>
					{#if isAdmin() && !feeds.bank_accounts.length}<p class="small muted">{t('bf.no_bank_accounts')}</p>{/if}
				{/if}

				{#if c.events.refused}
					<p class="small muted">{t('bn.refused')}</p>
				{:else if isAdmin() && notifies(c) && c.status !== 'pending'}
					<div class="row between notify">
						<span class="stack tiny grow">
							<span id="bn-{c.id}">{t('bn.toggle')}</span>
							<span id="bn-hint-{c.id}" class="small muted">{t('bn.toggle_hint')}</span>
						</span>
						<button
							type="button"
							role="switch"
							class="switch"
							aria-checked={c.events.enabled}
							aria-labelledby="bn-{c.id}"
							aria-describedby="bn-hint-{c.id}"
							disabled={busy === `ev:${c.id}`}
							onclick={() => setEvents(c, !c.events.enabled)}
						>
							<span class="knob"></span>
						</button>
					</div>
				{/if}

				<div class="row end wrap">
					{#if isAdmin()}
						{#if c.status === 'needs_reconnect'}
							<button class="btn" onclick={() => startConnect(c.provider)}>{t('bf.reconnect')}</button>
						{:else if c.status !== 'pending'}
							<button class="btn ghost" disabled={busy === `acc:${c.id}`} onclick={() => accounts(c.id)}><Icon name="refresh" size={16} />{t('bf.accounts')}</button>
							{#if c.accounts.length}<button class="btn ghost" disabled={busy === `map:${c.id}`} onclick={() => saveMapping(c)}>{t('bf.save_mapping')}</button>{/if}
						{/if}
						<button class="btn ghost danger" disabled={busy === `del:${c.id}`} onclick={() => disconnect(c)}>{t('bf.disconnect')}</button>
					{/if}
					{#if canWrite() && (c.status === 'connected' || c.status === 'error')}
						<button class="btn primary" disabled={busy === `sync:${c.id}`} onclick={() => sync(c)}><Icon name="refresh" size={16} />{t('bf.sync')}</button>
					{/if}
				</div>
			</div>
		{/each}
	</section>
{/if}

<style>
	.feeds {
		margin-block: 16px;
	}
	.conn {
		border-top: 1px solid var(--line, rgba(255, 255, 255, 0.08));
		padding-top: 12px;
	}
	.accounts li {
		padding-block: 6px;
	}
	.map {
		min-width: 220px;
	}
	.warn-text {
		color: var(--warn, #e0a030);
	}
	.notify {
		flex-wrap: nowrap;
		gap: 16px;
	}
</style>
