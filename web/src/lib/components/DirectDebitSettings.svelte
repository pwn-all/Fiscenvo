<script lang="ts">
	// Settings → Payments → Direct debits (owners and admins): the switch and the bank account collections go into,
	// among those whose bank connection offers direct debits (docs/DIRECT-DEBITS.md).
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { fieldErrors, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import type { DdOverview } from '#lib/directdebits.ts';
	import Field from './Field.svelte';
	import SetupCard from './SetupCard.svelte';

	let { cid }: { cid: string } = $props();
	const url = $derived(`/api/companies/${cid}/direct-debits`);
	let o = $state<DdOverview | null>(null);
	let form = $state({ enabled: false, account_id: '' });
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);
	let open = $state(false);

	function fill(x: DdOverview) {
		o = x;
		form = { enabled: x.settings.enabled, account_id: x.settings.account_id ?? x.accounts[0]?.id ?? '' };
		errs = {};
	}

	onMount(async () => {
		try {
			fill(await get<DdOverview>(url));
		} catch (e) {
			toastError(e);
		}
	});

	const chosen = $derived(o?.accounts.find((a) => a.id === form.account_id) ?? null);
	const status = $derived(
		!o ? '' : o.settings.enabled && o.route ? t('ddb.status_on', { account: o.route.name, bank: o.route.provider_name }) : o.accounts.length ? t('ddb.status_off') : t('ddb.status_none')
	);

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		try {
			fill(await put<DdOverview>(`${url}/settings`, { enabled: form.enabled, account_id: form.account_id || null }));
			toast(t('ddb.saved'));
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}
</script>

{#if o}
	<SetupCard id="dd-settings" icon="bank" title={t('ddb.title')} {status} done={o.settings.enabled && !!o.route} bind:open>
		<p class="small muted">{t('ddb.intro')}</p>
		{#if !o.accounts.length}
			<p class="alert info small">{t('ddb.no_accounts')}</p>
		{:else}
			<form class="stack" onsubmit={save} novalidate>
				<fieldset class="stack" disabled={!isAdmin()}>
					<label class="check"><input type="checkbox" bind:checked={form.enabled} /><span>{t('ddb.enabled')}</span></label>
					<Field
						id="dd-account"
						label={t('ddb.account')}
						hint={t('ddb.account_hint')}
						bind:value={form.account_id}
						error={errs.account_id}
						options={o.accounts.map((a) => ({ value: a.id, label: `${a.name} · ${a.provider_name} · ${a.currency}` }))}
					/>
					{#if chosen}
						<p class="row wrap small">
							<span class="badge {chosen.sandbox ? 'warn' : 'ok'}">{chosen.sandbox ? t('ddb.sandbox') : t('ddb.live')}</span>
							<span class="muted">{chosen.sandbox ? t('ddb.sandbox_note') : t('ddb.live_note')}</span>
						</p>
					{/if}
				</fieldset>
				{#if isAdmin()}<div class="row end"><button class="btn primary" type="submit" disabled={busy}>{t('common.save')}</button></div>{/if}
			</form>
		{/if}
	</SetupCard>
{/if}
