<script lang="ts">
	// The notification bell next to the avatar: the member's CRM tasks due today or earlier and the
	// company notices (licence renewal, low stock, expiring batches, regulatory deadlines), the most severe first. Refreshes on
	// navigation (with the notices) and every minute (tasks only); a task coming due while the app is open
	// shows a toast and, when switched on here, a browser notification. No web push: nothing arrives while
	// the app is closed. Suggestions (add a passkey, finish setting up) are here too, never strips atop the page.
	import { onMount, untrack } from 'svelte';
	import { page } from '$app/state';
	import { del, get, poll, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { answerPasskeyOffer, offerPasskey } from '#lib/passkeys.ts';
	import { showReminder, SETUP_STEPS, unfinished, type SetupStatus } from '#lib/setup.ts';
	import { app, canWrite, isAdmin, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { clock, date, dateTime, today } from '#lib/format.ts';
	import type { Task } from '#lib/crm.ts';
	import { dismissedNotices, dismissNotice, expiringNotice, fetchNotice, licenceNotice, lowStockNotice, noticeId, toInvoiceNotice, type Notice } from '#lib/notices.ts';
	import { becameDue, bellItems, bellMark, type BellItem, type Severity } from '#lib/notify.ts';
	import { recordHref } from '#lib/custom.ts';
	import Icon from './Icon.svelte';

	let { cid }: { cid: string } = $props();
	/** Notices automation rules sent this member (docs/CUSTOMIZATION.md). */
	type RuleAlert = { id: string; object: string; record_id: string | null; text: string; at: string };
	let ruleAlerts = $state<RuleAlert[]>([]);

	type BellTask = Task & { customer_name?: string | null; deal_title?: string | null };
	let tasks = $state<BellTask[]>([]);
	type ToInvoice = { count: number; overdue: number };
	type Einvoices = { refused: number; queued: number; late?: number };
	type FetchProblem = { error?: string; incomplete?: number; at: string };
	type Cheques = { to_deposit: number; to_fund: number; stale: number; bounced: number };
	let server = $state<{
		notices: Notice[];
		low_stock: number;
		expiring: number;
		to_invoice?: ToInvoice | null;
		hr?: { expiring: number; pending: number; certificates?: number; emiratisation?: number } | null;
		einvoices?: Einvoices | null;
		einvoices_in?: FetchProblem | null;
		cheques?: Cheques | null;
	}>({ notices: [], low_stock: 0, expiring: 0 });
	const read = () => dismissedNotices(cid); // mounted once per company ({#key cid} in the layout)
	let hidden = $state<string[]>(read());
	let now = $state(Date.now());
	let since = Date.now();
	const supported = typeof Notification !== 'undefined';
	let alerts = $state(supported && Notification.permission === 'granted' && localStorage.getItem('notify_browser') === '1');
	let menu: HTMLElement;

	async function refresh(notices: boolean) {
		try {
			const r = await poll<{
				tasks: BellTask[];
				notices?: Notice[];
				low_stock?: number;
				expiring?: number;
				to_invoice?: ToInvoice | null;
				hr_documents?: { expiring: number; pending: number; certificates?: number; emiratisation?: number } | null;
				einvoices?: Einvoices | null;
				einvoices_in?: FetchProblem | null;
				cheques?: Cheques | null;
				alerts?: RuleAlert[];
			}>(
				`/api/companies/${cid}/notifications${notices ? '?notices=true' : ''}`
			);
			tasks = r.tasks;
			ruleAlerts = r.alerts ?? [];
			// Document requests and signatures (files/links.rs) open their page with a plain "Open".
			if (r.notices)
				server = {
					notices: r.notices.map((n) =>
						n.code.startsWith('file_')
							? { ...n, cta: t('fl.notice_cta') }
							: // The e-invoicing phase and changes of registered data are kept in Settings → E-invoicing.
								n.code.startsWith('einvoicing_') && isAdmin()
								? { ...n, href: `/c/${cid}/settings?tab=einvoicing`, cta: t('mnd.open_settings') }
								: n
					),
					low_stock: r.low_stock ?? 0,
					expiring: r.expiring ?? 0,
					to_invoice: r.to_invoice,
					hr: r.hr_documents,
					einvoices: r.einvoices,
					einvoices_in: r.einvoices_in,
					cheques: r.cheques
				};
		} catch {
			// Offline or a passing error: the bell keeps what it showed.
		}
		now = Date.now();
		for (const x of becameDue(tasks, since, now)) announce(x);
		since = now;
	}

	function announce(x: BellTask) {
		toast(t('ntf.due_toast', { title: x.title }));
		if (alerts && Notification.permission === 'granted') new Notification(t('ntf.due_title'), { body: x.title, tag: x.id });
	}

	let setup = $state<SetupStatus | null>(null);
	const setupLeft = $derived(setup && showReminder(setup) ? unfinished(setup).length : 0);
	async function hideSetup() {
		try {
			setup = await put<SetupStatus>(`/api/companies/${cid}/setup`, { dismissed: true });
			toast(t('onb.hidden'));
		} catch (e) {
			toastError(e);
		}
	}
	let passkeyAnswered = $state(false);
	const passkey = $derived(!passkeyAnswered && offerPasskey(app.me?.user));
	function answerPasskey(later: boolean) {
		answerPasskeyOffer(later);
		passkeyAnswered = true;
	}
	const suggestions = $derived(Number(passkey) + Number(setupLeft > 0));

	onMount(() => {
		const timer = setInterval(() => refresh(false), 60_000);
		// Owners and admins: the first-setup steps left (a failure only leaves the suggestion out).
		if (isAdmin()) get<SetupStatus>(`/api/companies/${cid}/setup`).then((s) => (setup = s), () => {});
		return () => clearInterval(timer);
	});

	// Every navigation: close the panel and refresh, with the notices.
	$effect(() => {
		page.url.pathname;
		page.url.search;
		untrack(() => {
			menu?.hidePopover?.();
			refresh(true);
		});
	});

	const notices = $derived(
		[
			licenceNotice(app.company?.profile.licence_expiry, today(), isAdmin() ? `/c/${cid}/settings?tab=company#co-licence_expiry` : undefined),
			lowStockNotice(server.low_stock, today(), `/c/${cid}/inventory?tab=reorder`, t('stk.view_reorder')),
			toInvoiceNotice(server.to_invoice, today(), `/c/${cid}/deliveries?filter=to_invoice`, t('dlv.view_to_invoice')),
			expiringNotice(server.expiring, today(), `/c/${cid}/inventory?tab=lots`, t('lot.view_expiring')),
			// Employee documents (People, docs/PEOPLE.md): expiring within the reminder window, and uploads to approve.
			...(['expiring', 'pending'] as const).map((k): Notice | null =>
				server.hr?.[k] ? { code: `hr_${k}`, date: today(), n: server.hr[k], href: `/c/${cid}/people?tab=documents`, cta: t('hr.view_documents'), key: `hr_${k}:${today()}:${server.hr[k]}`, tone: k === 'expiring' ? 'warn' : 'info' } : null
			),
			// Certificates employees asked for; in May and November the Emiratis short of MoHRE's target.
			...(['certificates', 'emiratisation'] as const).map((k): Notice | null =>
				server.hr?.[k] ? { code: `hr_${k}`, date: today(), n: server.hr[k]!, href: `/c/${cid}/people`, cta: t('hx.view_people'), key: `hr_${k}:${today()}:${server.hr[k]}`, tone: k === 'emiratisation' ? 'warn' : 'info' } : null
			),
			// E-invoices the provider refused, those queued while it does not answer, and those past their deadline
			// unsent (docs/E-INVOICING.md).
			...(['refused', 'queued', 'late'] as const).map((k): Notice | null =>
				server.einvoices?.[k]
					? {
							code: `einvoice_${k}`,
							date: today(),
							n: server.einvoices[k],
							href: `/c/${cid}/invoices?filter=${({ refused: 'einvoice_refused', queued: 'einvoice_send', late: 'einvoice_late' } as const)[k]}`,
							cta: t('einv.open'),
							key: `einvoice_${k}:${today()}:${server.einvoices[k]}`,
							tone: k === 'queued' ? 'info' : 'danger'
						}
					: null
			),
			// Received e-invoices the last fetch could not bring in from the provider (docs/INBOUND.md).
			fetchNotice(server.einvoices_in, today(), `/c/${cid}/purchases`, t('einv.open')),
			// Cheques to deposit or fund within a week, stale and bounced ones (docs/BANK.md "Cheques").
			...(['to_deposit', 'to_fund', 'stale', 'bounced'] as const).map((k): Notice | null =>
				server.cheques?.[k]
					? {
							code: `cheque_${k}`,
							date: today(),
							n: server.cheques[k],
							href: `/c/${cid}/bank?view=cheques`,
							cta: t('chq.open_register'),
							key: `cheque_${k}:${today()}:${server.cheques[k]}`,
							tone: k === 'bounced' ? 'danger' : k === 'stale' ? 'warn' : 'info'
						}
					: null
			),
			...server.notices
		].filter((n): n is Notice => n !== null && !hidden.includes(noticeId(n)))
	);
	const items = $derived(bellItems(tasks, notices, now, today()));
	const mark = $derived.by(() => {
		const m = bellMark(items);
		const more = ruleAlerts.length + suggestions;
		return more ? { count: (m?.count ?? 0) + more, severity: m?.severity ?? ('info' as Severity) } : m;
	});
	const tone: Record<Severity, string> = { critical: 'danger', warning: 'warn', info: 'info' };

	function taskLabel(it: BellItem<BellTask> & { task: BellTask }): string {
		if (it.severity === 'critical') return t('ntf.overdue');
		if (it.severity === 'info') return t('ntf.later_today');
		return it.task.due_at ? t('ntf.due_now') : t('ntf.due_today');
	}
	// Today's tasks show their time; a date-only task due today needs no date next to "Due today".
	const when = (x: BellTask) => (x.due_at ? (x.due_date === today() ? clock(x.due_at) : dateTime(x.due_at)) : x.due_date === today() ? '' : date(x.due_date));

	async function change(x: BellTask, patch: Partial<Task>, message: string) {
		try {
			await put(`/api/companies/${cid}/crm/tasks/${x.id}`, { ...x, ...patch });
			toast(message);
			refresh(false);
		} catch (e) {
			if (await changedMeanwhile(e, () => refresh(false))) return;
			toastError(e);
		}
	}
	const done = (x: BellTask) => change(x, { done: true }, t('ntf.done_toast'));
	function snooze(x: BellTask) {
		const at = new Date(Math.max(Date.now(), x.due_at ? Date.parse(x.due_at) : 0) + 3_600_000).toISOString();
		change(x, { due_at: at }, t('ntf.snoozed', { time: clock(at) }));
	}
	function dismiss(n: Notice) {
		hidden = dismissNotice(cid, n);
	}
	async function dismissAlert(a: RuleAlert) {
		ruleAlerts = ruleAlerts.filter((x) => x.id !== a.id);
		await del(`/api/companies/${cid}/notifications/${a.id}`).catch(toastError);
	}

	async function toggleAlerts() {
		if (alerts) {
			alerts = false;
			localStorage.removeItem('notify_browser');
			return;
		}
		alerts = (await Notification.requestPermission()) === 'granted';
		if (alerts) localStorage.setItem('notify_browser', '1');
		else toast(t('ntf.browser_blocked'), 'err');
	}
</script>

<button type="button" class="bell" popovertarget="bell-menu" aria-label={mark?.count ? t('ntf.open_n', { n: mark.count }) : t('ntf.open')} title={t('ntf.title')}>
	<Icon name="bell" />
	{#if mark?.count}
		<span class="count {tone[mark.severity]}" aria-hidden="true">{mark.count > 9 ? '9+' : mark.count}</span>
	{:else if mark}
		<span class="dot {tone[mark.severity]}" aria-hidden="true"></span>
	{/if}
</button>

<div popover id="bell-menu" class="panel" bind:this={menu}>
	<div class="head">
		<h2 class="grow">{t('ntf.title')}</h2>
		{#if supported}
			<span id="bell-alerts" class="small muted" title={t('ntf.browser_hint')}>{t('ntf.browser')}</span>
			<button type="button" role="switch" class="switch" aria-checked={alerts} aria-labelledby="bell-alerts" aria-describedby="bell-alerts-hint" onclick={toggleAlerts}>
				<span class="knob"></span>
			</button>
			<span id="bell-alerts-hint" class="sr-only">{t('ntf.browser_hint')}</span>
		{/if}
	</div>
	{#if ruleAlerts.length}
		<p class="small muted rules">{t('rl.bell')}</p>
		<ul class="items">
			{#each ruleAlerts as a (a.id)}
				{@const href = recordHref(cid, a.object, a.record_id)}
				<li class="item info">
					<div class="row between">
						<span class="badge info"><Icon name="repeat" size={14} />{tc('rl.obj', a.object)}</span>
						<span class="small muted">{dateTime(a.at)}</span>
					</div>
					{#if href}<a class="title" {href} dir="auto">{a.text}</a>{:else}<p dir="auto">{a.text}</p>{/if}
					<div class="row"><button type="button" class="btn sm ghost" onclick={() => dismissAlert(a)}><Icon name="x" size={14} />{t('rl.dismiss')}</button></div>
				</li>
			{/each}
		</ul>
	{/if}
	{#if !items.length && !ruleAlerts.length && !suggestions}
		<div class="empty">
			<span class="ok"><Icon name="check" /></span>
			<strong>{t('ntf.empty')}</strong>
			<p class="small muted">{t('ntf.empty_sub')}</p>
		</div>
	{:else if items.length || suggestions}
		<ul class="items">
			{#each items as it (it.key)}
				<li class="item {tone[it.severity]}">
					{#if 'task' in it}
						{@const x = it.task}
						<div class="row between">
							<span class="badge {tone[it.severity]}"><Icon name={it.severity === 'critical' ? 'alert' : 'clock'} size={14} />{taskLabel(it)}</span>
							<span class="small muted">{when(x)}</span>
						</div>
						<a class="title" href="/c/{cid}/crm?tab=tasks&task={x.id}">{x.title}</a>
						{#if x.customer_name || x.deal_title}<span class="small muted">{[x.customer_name, x.deal_title].filter(Boolean).join(' · ')}</span>{/if}
						{#if canWrite('crm')}
							<div class="row">
								<button type="button" class="btn sm" onclick={() => done(x)}><Icon name="check" size={14} />{t('ntf.done')}</button>
								<button type="button" class="btn sm ghost" onclick={() => snooze(x)}><Icon name="clock" size={14} />{t('ntf.snooze')}</button>
							</div>
						{/if}
					{:else}
						{@const n = it.notice}
						<span class="badge {tone[it.severity]}"><Icon name={it.severity === 'info' ? 'check' : 'alert'} size={14} />{t(`ntf.${it.severity}`)}</span>
						<p>{tc('notice', n.code, { date: date(n.date), n: n.n ?? 0, title: n.title ?? '' })}</p>
						<div class="row">
							{#if n.href}<a class="btn sm" href={n.href}>{n.cta ?? (tc('notice_cta', n.code) === n.code ? t('notice.update_date') : tc('notice_cta', n.code))}</a>{/if}
							<button type="button" class="btn sm ghost" onclick={() => dismiss(n)}><Icon name="x" size={14} />{t('notice.dismiss')}</button>
						</div>
					{/if}
				</li>
			{/each}
			{#if passkey}
				<li class="item info">
					<span class="title row tip"><Icon name="key" size={16} />{t('pk.offer_title')}</span>
					<p class="small muted">{t('pk.offer_body')}</p>
					<div class="row">
						<a class="btn sm" href="/c/{cid}/settings?tab=security" onclick={() => answerPasskey(false)}>{t('pk.add')}</a>
						<button type="button" class="btn sm ghost" onclick={() => answerPasskey(true)}><Icon name="x" size={14} />{t('pk.offer_later')}</button>
					</div>
				</li>
			{/if}
			{#if setupLeft}
				<li class="item info">
					<span class="title row tip"><Icon name="sliders" size={16} />{t('onb.reminder')}</span>
					<p class="small muted">{t('onb.reminder_sub')} {t('onb.progress', { done: SETUP_STEPS.length - setupLeft, total: SETUP_STEPS.length })}</p>
					<div class="row">
						<a class="btn sm" href="/onboarding?company={cid}">{t('onb.continue')}</a>
						<button type="button" class="btn sm ghost" onclick={hideSetup}><Icon name="x" size={14} />{t('onb.hide')}</button>
					</div>
				</li>
			{/if}
		</ul>
	{/if}
</div>

<style>
	.rules {
		padding: 4px 10px 0;
	}
	.bell {
		position: relative;
		display: grid;
		place-items: center;
		width: 50px;
		height: 50px;
		border-radius: 50%;
		border: 1px solid var(--border);
		background: var(--surface);
		color: var(--text);
		cursor: pointer;
		transition:
			background 0.2s var(--ease),
			transform 0.2s var(--spring);
	}
	.bell:hover {
		background: var(--surface-2);
	}
	.bell:active {
		transform: scale(0.94);
	}
	.count,
	.dot {
		position: absolute;
		top: 2px;
		inset-inline-end: 2px;
		border: 2px solid var(--bg);
		background: var(--info);
	}
	.count {
		display: grid;
		place-items: center;
		min-width: 22px;
		height: 22px;
		padding: 0 5px;
		border-radius: 999px;
		color: var(--bg);
		font-size: 0.72rem;
		font-weight: 600;
	}
	.dot {
		width: 14px;
		height: 14px;
		border-radius: 50%;
	}
	.danger:is(.count, .dot) {
		background: var(--danger);
	}
	.warn:is(.count, .dot) {
		background: var(--warn);
	}

	/* The panel: a popover like the account menu. */
	.panel {
		position: fixed;
		inset: auto;
		top: calc(80px + env(safe-area-inset-top));
		inset-inline-end: 16px;
		margin: 0;
		width: min(380px, calc(100vw - 24px));
		max-height: calc(100dvh - 110px - env(safe-area-inset-top));
		overflow-y: auto;
		padding: 8px;
		border: 1px solid var(--border);
		border-radius: 24px;
		background: var(--surface);
		color: var(--text);
		box-shadow: 0 30px 60px -20px rgb(0 0 0 / 0.6);
	}
	.panel:popover-open {
		animation: pop 0.28s var(--spring);
	}
	.head {
		display: flex;
		align-items: center;
		gap: 10px;
		padding: 8px 10px 12px;
		margin-block-end: 6px;
		border-block-end: 1px solid var(--border);
	}
	.head h2 {
		margin: 0;
		font-size: 1.05rem;
	}
	.items {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 6px;
	}
	.item {
		display: flex;
		flex-direction: column;
		gap: 6px;
		padding: 12px;
		border-radius: 16px;
		background: var(--surface-2);
		border-inline-start: 3px solid var(--info);
	}
	.item.danger {
		border-inline-start-color: var(--danger);
	}
	.item.warn {
		border-inline-start-color: var(--warn);
	}
	.item > .badge {
		align-self: flex-start;
	}
	.item p {
		margin: 0;
		font-size: 0.9rem;
	}
	.title {
		color: var(--text);
		font-weight: 500;
		overflow-wrap: anywhere;
	}
	.tip {
		gap: 8px;
		flex-wrap: nowrap;
	}
	.empty {
		display: grid;
		justify-items: center;
		gap: 6px;
		padding: 24px 16px 20px;
		text-align: center;
	}
	.empty p {
		margin: 0;
	}
	.ok {
		display: grid;
		place-items: center;
		width: 44px;
		height: 44px;
		border-radius: 50%;
		background: var(--ok-soft);
		color: var(--ok);
	}
	@media (max-width: 639px) {
		.bell {
			width: 44px;
			height: 44px;
		}
		.panel {
			top: calc(70px + env(safe-area-inset-top));
			inset-inline-end: 12px;
			/* Above the tab bar. */
			max-height: calc(100dvh - 170px - env(safe-area-inset-top) - env(safe-area-inset-bottom));
		}
	}
</style>
