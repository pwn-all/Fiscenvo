<script lang="ts">
	// "Set up services", the last phase of the onboarding wizard (owners and admins, docs/OPERATIONS.md "First
	// setup"): each service is set up now with its own Settings component, or skipped. The server says what is
	// done (from each service's configuration, or marked here); everything stays in Settings either way.
	import { onMount } from 'svelte';
	import { get, put } from '#lib/api.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { toastError } from '#lib/state.svelte.ts';
	import { nextStep, SETUP_STEPS, unfinished, type SetupStatus, type SetupStep, type StepState } from '#lib/setup.ts';
	import Icon, { type IconName } from './Icon.svelte';
	import SmtpSettings from './SmtpSettings.svelte';
	import EinvoicingSetup from './EinvoicingSetup.svelte';
	import AiSetup from './AiSetup.svelte';
	import AdjustingEntries from './ledger/AdjustingEntries.svelte';
	import PaymentsSetup from './PaymentsSetup.svelte';
	import PluginsSettings from './PluginsSettings.svelte';
	import PhoneSettings from './PhoneSettings.svelte';
	import MessengerBots from './MessengerBots.svelte';
	import BridgeSettings from './BridgeSettings.svelte';
	import FxSettings from './FxSettings.svelte';
	import MigrateWizard from './MigrateWizard.svelte';
	import MigrationApps from './MigrationApps.svelte';
	import UaepassSettings from './UaepassSettings.svelte';

	let { cid, focus = null, onfinish }: { cid: string; focus?: SetupStep | null; onfinish: () => void } = $props();
	const url = $derived(`/api/companies/${cid}/setup`);
	let status = $state<SetupStatus | null>(null);
	let open = $state<SetupStep | null>(null);
	let busy = $state(false);

	const ICONS: Record<SetupStep, IconName> = {
		email: 'send',
		einvoicing: 'file',
		corrections: 'shield',
		ai: 'sliders',
		payments: 'wallet',
		phone: 'phone',
		messengers: 'chat',
		bank: 'bank',
		fx: 'globe',
		migrate: 'database',
		crm: 'kanban',
		uaepass: 'key',
		team: 'users'
	};

	onMount(async () => {
		try {
			status = await get<SetupStatus>(url);
			open = focus;
			if (focus) requestAnimationFrame(() => document.getElementById(`onb-${focus}`)?.scrollIntoView({ block: 'start' }));
		} catch (e) {
			toastError(e);
		}
	});

	// A component saved its settings: the server re-reads what is configured.
	async function refresh() {
		status = await get<SetupStatus>(url).catch(() => status);
	}

	async function mark(step: SetupStep, state: StepState) {
		busy = true;
		try {
			status = await put<SetupStatus>(url, { step, state });
			// Done or skipped from the open step: on to the next one nobody touched yet.
			if (open === step) {
				open = nextStep(status, step);
				if (open) requestAnimationFrame(() => document.getElementById(`onb-${open}`)?.scrollIntoView({ block: 'start', behavior: 'smooth' }));
			}
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	const left = $derived(status ? unfinished(status) : SETUP_STEPS);
	const done = $derived(SETUP_STEPS.length - left.length);
	const skipped = $derived(status ? left.filter((id) => status!.steps[id] === 'skipped').length : 0);
</script>

<section class="stack loose" aria-labelledby="onb-title">
	<div class="stack tight">
		<h2 id="onb-title">{t('onb.title')}</h2>
		<p class="muted">{t('onb.sub')}</p>
	</div>

	<div class="stack tight" aria-live="polite">
		<div class="row between">
			<p class="small">
				{t('onb.progress', { done, total: SETUP_STEPS.length })}{#if skipped}<span class="muted">{` · ${t('onb.skipped_n', { n: skipped })}`}</span>{/if}
			</p>
			{#if left.length}<button type="button" class="btn ghost sm" onclick={onfinish}>{t('onb.later')}</button>{/if}
		</div>
		<div class="bar" role="progressbar" aria-label={t('onb.title')} aria-valuemin={0} aria-valuemax={SETUP_STEPS.length} aria-valuenow={done}>
			<span style="width: {(done / SETUP_STEPS.length) * 100}%"></span>
		</div>
	</div>

	{#if !status}
		<div class="skeleton" style="height: 320px"></div>
	{:else}
		<ol class="steps stack">
			{#each SETUP_STEPS as id (id)}
				{@const state = status.steps[id]}
				<li class="card step" id="onb-{id}">
					<div class="head">
						<span class="ico" class:ok={state === 'done'} aria-hidden="true"><Icon name={state === 'done' ? 'check' : ICONS[id]} size={20} /></span>
						<div class="text">
							<h3 class="row">
								{t(`onb.${id}.title`)}
								{#if state !== 'todo'}<span class="badge {state === 'done' ? 'ok' : ''}">{t(`onb.state.${state}`)}</span>{/if}
							</h3>
							<p class="small muted">{t(`onb.${id}.hint`)}</p>
						</div>
						{#if open !== id}
							<div class="row acts">
								{#if state === 'todo'}<button type="button" class="btn ghost" onclick={() => mark(id, 'skipped')} disabled={busy}>{t('onb.skip')}</button>{/if}
								<button type="button" class="btn {state === 'done' ? '' : 'primary'}" onclick={() => (open = id)}>
									{state === 'done' ? t('setup.change') : t('onb.setup_now')}
								</button>
							</div>
						{/if}
					</div>

					{#if open === id}
						<div class="body stack loose">
							{#if id === 'email'}
								<SmtpSettings {cid} />
							{:else if id === 'einvoicing'}
								<EinvoicingSetup {cid} ondone={refresh} />
							{:else if id === 'corrections'}
								{#key status}
									{#await get<{ adjusting_entries_only: boolean }>(`/api/companies/${cid}/ledger/settings`) then s}
										<AdjustingEntries {cid} on={s.adjusting_entries_only} onchange={refresh} />
									{/await}
								{/key}
							{:else if id === 'ai'}
								<AiSetup {cid} />
							{:else if id === 'payments'}
								<PaymentsSetup {cid} ondone={refresh} />
								<h4>{t('onb.payments.plugins')}</h4>
								<PluginsSettings {cid} />
							{:else if id === 'phone'}
								<PhoneSettings {cid} ondone={refresh} />
							{:else if id === 'messengers'}
								<MessengerBots {cid} ondone={refresh} />
							{:else if id === 'bank'}
								<div class="row between link">
									<p class="small grow">{t('onb.bank.note')}</p>
									<a class="btn" href="/c/{cid}/bank"><Icon name="bank" size={18} />{t('onb.bank.open')}</a>
								</div>
								<p class="small muted">{t('ibc.onboarding')}</p>
								<p class="small muted">{t('ddb.onboarding')}</p>
								<BridgeSettings {cid} ondone={refresh} />
								<div class="row between link">
									<p class="small grow">{t('pbk.onb_note')}</p>
									<a class="btn" href="/c/{cid}/payroll?tab=settings"><Icon name="wallet" size={18} />{t('pbk.title')}</a>
								</div>
							{:else if id === 'fx'}
								<FxSettings {cid} ondone={refresh} />
							{:else if id === 'migrate'}
								<MigrateWizard {cid} />
								<MigrationApps {cid} ondone={refresh} />
							{:else if id === 'crm'}
								<!-- CRM import is built on the CRM page (its own branch): this step only links there and
								     counts as done once the company has customers. -->
								<div class="row between link">
									<p class="small grow">{t('onb.crm.note')}</p>
									<a class="btn" href="/c/{cid}/crm"><Icon name="kanban" size={18} />{t('onb.crm.open')}</a>
								</div>
							{:else if id === 'uaepass'}
								<UaepassSettings {cid} />
							{:else if id === 'team'}
								<div class="row between link">
									<p class="small grow">{t('onb.team.note')}</p>
									<a class="btn" href="/c/{cid}/team"><Icon name="user-plus" size={18} />{t('onb.team.open')}</a>
								</div>
							{/if}
							<div class="row end foot">
								{#if state !== 'done'}<button type="button" class="btn ghost" onclick={() => mark(id, 'skipped')} disabled={busy}>{t('onb.skip')}</button>{/if}
								<button type="button" class="btn primary" onclick={() => mark(id, 'done')} disabled={busy}><Icon name="check" size={18} />{t('onb.done_next')}</button>
							</div>
						</div>
					{/if}
				</li>
			{/each}
		</ol>

		{#if !left.length}<div class="alert ok row" role="status"><Icon name="check" size={18} /><span class="grow">{t('onb.all_set')}</span></div>{/if}
	{/if}

	<div class="row end actions">
		<button type="button" class="btn {left.length ? '' : 'primary'}" onclick={onfinish}>{left.length ? t('onb.later') : t('onb.finish')}</button>
	</div>
</section>

<style>
	.steps {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	.head {
		display: grid;
		grid-template-columns: 44px minmax(0, 1fr) auto;
		align-items: center;
		gap: var(--s2);
	}
	/* Narrow screens: the buttons go under the title instead of squeezing it. */
	@media (max-width: 560px) {
		.head {
			grid-template-columns: 44px minmax(0, 1fr);
		}
		.acts {
			grid-column: 1 / -1;
			justify-content: flex-end;
		}
	}
	.ico {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		border-radius: 50%;
		background: var(--surface-2);
		color: var(--muted);
	}
	.ico.ok {
		background: var(--ok-soft);
		color: var(--ok);
	}
	.text {
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-width: 0;
	}
	h3 {
		font-size: 1.05rem;
		gap: 8px;
	}
	.body {
		margin-block-start: var(--s3);
		padding-block-start: var(--s3);
		border-block-start: 1px solid var(--border);
	}
	/* The Settings components embedded here are cards of their own: flat inside this one. */
	.body :global(.card) {
		box-shadow: none;
	}
	.link {
		flex-wrap: wrap;
	}
	.link p {
		margin: 0;
		min-width: 200px;
	}
	.foot,
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
	.bar {
		height: 6px;
		border-radius: 3px;
		background: var(--border);
		overflow: hidden;
	}
	.bar span {
		display: block;
		height: 100%;
		background: var(--accent);
		transition: width 0.25s;
	}
</style>
