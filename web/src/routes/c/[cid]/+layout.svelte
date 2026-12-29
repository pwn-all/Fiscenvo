<script lang="ts">
	import { tick, untrack, type Snippet } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { api, ApiError, get, logoUrl, poll, post } from '#lib/api.ts';
	import { logout } from '#lib/auth.ts';
	import { hasDeviceKey } from '#lib/device.ts';
	import { reloads } from '#lib/dialog.svelte.ts';
	import { app, canWrite, didWork, errorText, isAdmin, isEmployee, level, loadMe, toast } from '#lib/state.svelte.ts';
	import { areaOf, areasOf } from '#lib/access.ts';
	import { i18n, t, tc, type Key } from '#lib/i18n/index.svelte.ts';
	import { en } from '#lib/i18n/dicts.ts';
	import { lightDismiss } from '#lib/dismiss.ts';
	import { settingsTabs } from '#lib/settings.ts';
	import { setTheme, ui } from '#lib/theme.svelte.ts';
	import { THEME_CHOICES } from '#lib/theme.ts';
	import { offerPasskey } from '#lib/passkeys.ts';
	import { useDirhamSign } from '#lib/format.ts';
	import type { Company } from '#lib/types.ts';
	import Icon, { type IconName } from '#lib/components/Icon.svelte';
	import Mark from '#lib/components/Mark.svelte';
	import LangSwitch from '#lib/components/LangSwitch.svelte';
	import Assistant from '#lib/components/Assistant.svelte';
	import Bell from '#lib/components/Bell.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import QuickSearch, { type Target } from '#lib/components/QuickSearch.svelte';

	let { children }: { children: Snippet } = $props();
	// Viewers, cashiers and employees keep no books (a cashier only sells at the point of sale, an employee
	// only submits their own expense claims).
	const readOnly = (role: string) => role === 'viewer' || role === 'cashier' || role === 'employee';

	const cid = $derived(page.params.cid!);
	// The user and auditor manual (RD 3.2.1); Arabic readers get the Arabic one.
	const manualUrl = $derived(`https://github.com/pwn-all/Fiscenvo/blob/main/docs/manual/${i18n.locale === 'ar' ? 'ar' : 'en'}.md`);
	let status = $state<'loading' | 'ready' | 'nokey' | 'error'>('loading');
	let error = $state('');
	let logo = $state<string | null>(null);
	// Expenses this member can approve, plus their own rejected ones (shown on the Approvals entry).
	let approvalCount = $state(0);
	let reviewCount = $state(0);
	// Expense claims this member can decide, plus their own rejected ones.
	let claimCount = $state(0);
	let sheet: HTMLDialogElement;
	let companyMenu: HTMLElement;
	let accountMenu: HTMLElement;

	$effect(() => {
		const id = cid;
		untrack(() => load(id));
	});

	async function load(id: string) {
		status = 'loading';
		logo = null;
		try {
			if (!app.me) await loadMe();
			const company = await get<Company>(`/api/companies/${id}`);
			if (id !== cid) return; // a slower answer for the company left meanwhile
			app.company = company;
			useDirhamSign(!!company.profile.dirham_sign);
			localStorage.setItem('last_company', id);
			status = 'ready';
			// Due automation (recurring invoices, bank rules…) needs the company key, so it runs while a member is here.
			if (!readOnly(app.company.role)) automate(id);
			refreshApprovals(id);
			if (app.me?.companies.find((c) => c.id === id)?.has_logo) {
				const url = await logoUrl(id);
				if (id === cid) logo = url;
			}
		} catch (e) {
			if (id !== cid) return;
			// The till sells offline (docs/POS.md): without the network it opens on the company it last kept,
			// for the browser that is still signed in (signing out drops the device key).
			const shell = localStorage.getItem(`pos-shell:${id}`);
			const offline = e instanceof ApiError && e.status === 0 && shell && page.url.pathname.startsWith(`/c/${id}/pos`);
			if (offline && (await hasDeviceKey())) {
				app.company = JSON.parse(shell);
				useDirhamSign(!!app.company?.profile.dirham_sign);
				status = 'ready';
				return;
			}
			if (e instanceof ApiError && e.error === 'no_key_access') status = 'nokey';
			else if (e instanceof ApiError && e.status === 401) return;
			else if (e instanceof ApiError && e.status === 404) {
				// Membership was revoked (or never existed): forget it and go back to the company picker.
				if (localStorage.getItem('last_company') === id) localStorage.removeItem('last_company');
				await loadMe();
				toast(t('err.no_access'), 'err');
				goto('/', { replaceState: true });
			}
			else {
				error = errorText(e);
				status = 'error';
			}
		}
	}

	const automate = (id: string) =>
		api('POST', `/api/companies/${id}/automation/run`, {}, true).then((r) => void (id === cid && didWork(r) && app.worked++), () => {});

	// A company restored from a backup sends and issues nothing on its own until someone says it is the live one.
	let resuming = $state(false);
	async function resumeAutomation() {
		const id = cid;
		resuming = true;
		try {
			await post(`/api/companies/${id}/automation/resume`);
			if (id === cid && app.company) app.company.automation_paused = false;
			toast(t('bk.resumed'));
			automate(id);
		} catch (e) {
			toast(errorText(e), 'err');
		} finally {
			resuming = false;
		}
	}

	function refreshApprovals(id: string) {
		// A cashier reaches the till only; everyone else has their own claims at least.
		if (app.company?.role !== 'cashier')
			poll<{ to_decide: number; rejected: number }>(`/api/companies/${id}/claims/count`).then(
				(c) => void (id === cid && (claimCount = c.to_decide + c.rejected)),
				() => {}
			);
		if (app.company && app.company.role !== 'cashier' && app.company.role !== 'employee')
			poll<{ open: number }>(`/api/companies/${id}/review/count`).then(
				(c) => void (id === cid && (reviewCount = c.open)),
				() => {}
			);
		if (!app.company || readOnly(app.company.role)) return void (approvalCount = 0);
		poll<{ pending: number; rejected: number }>(`/api/companies/${id}/expense-approvals/count`).then(
			(c) => void (id === cid && (approvalCount = c.pending + c.rejected)),
			() => {}
		);
	}

	// `en`: the English label, which the quick search also matches.
	type NavItem = Target & { exact?: boolean; badge?: number };
	type NavGroup = { key: string; label: string; en: string; icon: IconName; items: NavItem[] };
	const link = (path: string, key: Key, icon: IconName): NavItem => ({ href: `/c/${cid}${path}`, label: t(key), en: en[key], icon });
	const home = $derived<NavItem>({ ...link('', 'nav.dashboard', 'home'), exact: true });
	const invoices = $derived(link('/invoices', 'nav.invoices', 'file'));
	const documents = $derived(link('/documents', 'nav.documents', 'upload'));
	const customers = $derived(link('/customers', 'nav.customers', 'users'));
	const claims = $derived<NavItem>({ ...link('/claims', 'nav.claims', 'wallet'), badge: claimCount });
	// Self-service: the member's own HR record (docs/PEOPLE.md), when HR linked one to their login.
	const profile = $derived(link('/profile', 'hr.me_title', 'id'));
	// A cashier sees no books: the till and its sessions are all there is (docs/POS.md).
	const cashier = $derived(app.company?.role === 'cashier');
	const till = $derived(link('/pos', 'pos.nav', 'cart'));
	// Time and attendance: everyone's own clock (any role linked to an employee record), and the team's for owners
	// and admins with the attendance area (docs/ATTENDANCE.md).
	const time = $derived(link('/time', 'att.nav', 'clock'));
	const clocks = $derived(!!app.company?.clocks);
	const showTime = $derived(clocks || (isAdmin() && level('attendance') !== 'none'));
	// Areas an owner or admin closed to this member are left out (docs/SECURITY-MODEL.md "Access per area").
	const reachable = (i: NavItem) => areasOf(i.href.split('?')[0]!).every((a) => level(a) !== 'none');
	const withAccess = (entries: (NavItem | NavGroup)[]) =>
		entries.flatMap((e): (NavItem | NavGroup)[] => ('items' in e ? (e.items.some(reachable) ? [{ ...e, items: e.items.filter(reachable) }] : []) : reachable(e) ? [e] : []));
	// An employee reaches only their own claims, time, profile and security settings; a cashier only the till (and time).
	const own = $derived(isEmployee() ? (clocks ? [time, claims, profile] : [claims, profile]) : cashier ? (clocks ? [till, time] : [till]) : null);
	const nav = $derived<(NavItem | NavGroup)[]>(own ?? withAccess([
		home,
		{
			key: 'sales',
			label: t('nav.sales'),
			en: en['nav.sales'],
			icon: 'file',
			items: [invoices, link('/pos', 'pos.nav', 'cart'), link('/quotes', 'nav.quotes', 'clipboard'), link('/orders', 'so.nav', 'clipboard'), link('/deliveries', 'dlv.nav', 'box'), link('/recurring', 'nav.recurring', 'repeat'), link('/marketplaces', 'mkt.nav', 'globe'), customers, link('/crm', 'crm.nav', 'kanban'), link('/items', 'nav.items', 'box'), link('/projects', 'pj.nav', 'clock')]
		},
		{
			key: 'purchases',
			label: t('nav.purchases'),
			en: en['nav.purchases'],
			icon: 'receipt',
			items: [
				link('/expenses', 'nav.expenses', 'receipt'),
				documents,
				link('/purchases', 'nav.incoming', 'inbox'),
				link('/purchase-orders', 'nav.purchase_orders', 'cart'),
				link('/recurring?kind=bill', 'wf.rec.title_bills', 'repeat'),
				link('/suppliers', 'sup.nav', 'building'),
				link('/supplier-payments', 'spay.nav', 'send'),
				claims,
				link('/inventory', 'stk.nav', 'database'),
				{ ...link('/approvals', 'nav.approvals', 'approve'), badge: approvalCount }
			]
		},
		link('/files', 'fl.nav', 'folder'),
		link('/bank', 'nav.bank', 'bank'),
		link('/tax', 'nav.tax', 'chart'),
		link('/accounting', 'nav.accounting', 'book'),
		{
			// One pill for the registers, the review queue and AML: most companies use one of them at most.
			key: 'compliance',
			label: t('set.tab_compliance'),
			en: en['set.tab_compliance'],
			icon: 'shield',
			items: [...(isAdmin() ? [link('/registers', 'reg.nav', 'book')] : []), { ...link('/review', 'rev.nav', 'clipboard'), badge: reviewCount }, link('/aml', 'aml.nav', 'shield')]
		},
		{
			key: 'people',
			label: t('nav.people'),
			en: en['nav.people'],
			icon: 'users',
			items: [link('/people', 'hr.nav', 'users'), link('/recruitment', 'rcr.nav', 'briefcase'), link('/payroll', 'nav.payroll', 'wallet')]
		},
		...(showTime ? [time] : [])
	]));
	const settings = $derived(link('/settings', 'nav.settings', 'sliders'));
	const team = $derived(link('/team', 'nav.team', 'shield'));
	const trash = $derived(link('/trash', 'nav.trash', 'trash'));
	const pages = $derived<NavItem[]>([
		...nav.flatMap((e) => ('items' in e ? e.items.map((i) => ({ ...i, section: e.label, en: `${i.en} ${e.en}` })) : [e])),
		...(isEmployee() ? [settings] : cashier ? [] : [team, settings, trash].filter(reachable))
	]);
	// Quick search: the pages above, the settings tabs, and the main "new …" actions where the member may create.
	const creates = $derived(
		(
			[
				['/invoices/new', 'inv.new'],
				['/quotes/new', 'sq.new'],
				['/orders/new', 'so.new'],
				['/deliveries/new', 'dlv.new'],
				['/customers?new=1', 'cust.new'],
				['/items?new=1', 'items.new'],
				['/expenses?new=1', 'exp.new'],
				['/purchase-orders/new', 'po.new'],
				['/projects?new=1', 'pj.new']
			] as const
		)
			.map(([path, key]) => link(path, key, 'plus'))
			.filter((i) => reachable(i) && canWrite(areaOf(i.href.split('?')[0]!)))
	);
	const targets = $derived<Target[]>([
		...pages,
		...(cashier ? [] : settingsTabs().map((x) => ({ href: `${settings.href}?tab=${x.id}`, label: x.label, en: `${x.en} ${en['nav.settings']}`, icon: settings.icon, section: settings.label }))),
		...(isEmployee() || cashier ? [] : creates)
	]);
	const active = (item: NavItem) =>
		item.exact ? page.url.pathname === item.href : page.url.pathname.startsWith(item.href);
	const openIn = (g: NavGroup) => g.items.find(active);

	/** Group menus are popovers in the top layer: place each under its pill (works in RTL too). */
	function place(e: ToggleEvent) {
		const menu = e.currentTarget as HTMLElement;
		if (e.newState !== 'open') return;
		const r = document.querySelector(`[popovertarget="${menu.id}"]`)!.getBoundingClientRect();
		menu.style.top = `${r.bottom + 8}px`;
		menu.style.insetInlineStart = `${document.dir === 'rtl' ? innerWidth - r.right : r.left}px`;
	}

	// Phone tab bar: four destinations plus "More"; More takes over the pill on any other section.
	const tabs = $derived(own ?? [{ ...home, label: t('nav.home') }, invoices, documents, customers].filter(reachable));
	const elsewhere = $derived(pages.find((i) => active(i) && !tabs.some((x) => x.href === i.href)));

	const name = $derived(app.company?.profile.trade_name || app.company?.profile.legal_name || app.me?.companies.find((c) => c.id === cid)?.name || '');
	const others = $derived(app.me?.companies.filter((c) => c.id !== cid) ?? []);
	const initials = $derived(
		(app.me?.user.name ?? '')
			.split(/\s+/)
			.filter(Boolean)
			.slice(0, 2)
			.map((w) => w[0]!.toUpperCase())
			.join('')
	);

	// Refresh the approvals badge after each navigation, once the company is loaded.
	$effect(() => {
		page.url.pathname;
		if (status === 'ready') untrack(() => refreshApprovals(cid));
	});
	// Employees land on their time (or their claims): every other page would only show refusals (and is never rendered).
	const offLimits = $derived(isEmployee() && !['claims', 'settings', 'time', 'profile'].some((p) => page.url.pathname.startsWith(`/c/${cid}/${p}`)));
	$effect(() => {
		if (status === 'ready' && offLimits) untrack(() => goto(`/c/${cid}/${clocks ? 'time' : 'claims'}`, { replaceState: true }));
	});

	// A page of an area closed to this member shows a "no access" card instead; the dashboard (reports) is
	// the landing page, so without it the member lands on the first page they reach.
	const noAccess = $derived(status === 'ready' && !isEmployee() && !cashier && areasOf(page.url.pathname).some((a) => level(a) === 'none'));
	$effect(() => {
		const first = pages[0]?.href;
		if (noAccess && page.url.pathname === `/c/${cid}` && first && first !== `/c/${cid}`) untrack(() => goto(first, { replaceState: true }));
	});

	// A cashier lands on the till, wherever a link or the last visit points (their own time stays open).
	$effect(() => {
		const away = !page.url.pathname.startsWith(`/c/${cid}/pos`) && !(clocks && page.url.pathname.startsWith(`/c/${cid}/time`));
		if (status === 'ready' && cashier && away) goto(`/c/${cid}/pos`, { replaceState: true });
	});

	// Every section's name shows when they all fit beside the company's; else only the open one's (the others keep their
	// icon, the name is its tooltip). Measured with the names, again on any change of width, sections, language or page.
	// Narrower still, the sections scroll within their own bar, the open one in view: the bar never widens the page (in
	// Arabic it would scroll sideways), and the bell and the account menu stay on screen.
	let topBar = $state<HTMLElement>();
	let compact = $state(true);
	async function fit() {
		if (!topBar) return;
		compact = false;
		await tick();
		// The company's button gives way first: its name cut short below its own limit (260px) is squeezed too.
		const [company, name, pills] = ['.company', '.cname', '.pills'].map((s) => topBar!.querySelector<HTMLElement>(s));
		const squeezed = !!name && name.scrollWidth > name.clientWidth && (company?.clientWidth ?? 0) < 250;
		const crowded = !!pills && pills.scrollWidth > pills.clientWidth;
		compact = topBar.scrollWidth > topBar.clientWidth || crowded || squeezed;
		await tick();
		topBar.querySelector('.pills [aria-current="page"], .pills .on')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
	}
	$effect(() => {
		[nav, i18n.locale, page.url.pathname];
		untrack(() => void fit());
	});
	$effect(() => {
		if (!topBar) return;
		const watch = new ResizeObserver(() => void fit());
		watch.observe(topBar);
		return () => watch.disconnect();
	});

	// Close menus and the sheet whenever navigation happens (only then: not when loading finishes).
	$effect(() => {
		page.url.pathname;
		if (sheet?.open) sheet.close();
		companyMenu?.hidePopover?.();
		accountMenu?.hidePopover?.();
		document.querySelectorAll<HTMLElement>('.nav-menu').forEach((m) => m.hidePopover?.());
	});

	// Quick search: the palette (desktop, Ctrl/⌘+K or /) and the field atop the phone's sheet.
	let finding = $state(false);
	let sheetQuery = $state('');
	// Pages read `?new` and `?tab` when they mount: a pick on the page already open mounts it again (as does `reloads`).
	let mount = $state(0);
	async function go(href: string) {
		finding = false;
		sheet.close();
		const to = new URL(href, location.origin);
		const again = to.pathname === page.url.pathname && to.search !== page.url.search;
		// Another navigation may take over: then nothing is left to do.
		if (await goto(href).then(() => again, () => false)) mount++;
	}
	function hotkey(e: KeyboardEvent) {
		const el = e.target as HTMLElement;
		const typing = el.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName);
		const asked = ((e.ctrlKey || e.metaKey) && e.code === 'KeyK') || (e.key === '/' && !typing && !e.ctrlKey && !e.metaKey && !e.altKey);
		// Not over an open modal or sheet: picking would leave its work behind without asking.
		if (!asked || status !== 'ready' || document.querySelector('dialog[open]')) return;
		e.preventDefault();
		finding = true;
	}
	$effect(() => lightDismiss(sheet, () => sheet.close()));
</script>

<svelte:window onkeydown={hotkey} />

{#snippet brandMark()}
	{#if logo}<img src={logo} alt="" class="logo" />{:else}<Mark size={36} />{/if}
{/snippet}

<!-- Auto (the device's setting), light or dark: three buttons, the chosen one pressed. -->
{#snippet themeSwitch(where: string)}
	<div class="menu-item plain theme" role="group" aria-labelledby="theme-{where}">
		<Icon name={ui.theme === 'dark' ? 'moon' : 'sun'} /><span class="grow" id="theme-{where}">{t('theme.title')}</span>
		<span class="seg">
			{#each THEME_CHOICES as c (c)}
				<button type="button" aria-pressed={ui.choice === c} aria-label={t(`theme.${c}`)} title={t(`theme.${c}`)} onclick={() => setTheme(c)}>
					<Icon name={({ auto: 'monitor', light: 'sun', dark: 'moon' } as const)[c]} size={18} />
				</button>
			{/each}
		</span>
	</div>
{/snippet}

<div class="shell">
	<header class="top no-print" class:compact bind:this={topBar}>
		<button type="button" class="company" popovertarget="company-menu" aria-label={t('nav.switch_company')}>
			{@render brandMark()}
			<span class="cname" dir="auto">{name}</span>
			<Icon name="down" size={16} />
		</button>

		<nav class="pills" aria-label={t('nav.menu')}>
			{#each nav as entry, i ('items' in entry ? entry.key : entry.href)}
				{#if 'items' in entry}
					{@const current = openIn(entry)}
					<button type="button" class="pill" class:on={!!current} popovertarget="nav-{entry.key}" title={entry.label} style:view-transition-name={current ? 'nav-pill' : undefined}>
						<Icon name={current?.icon ?? entry.icon} size={19} /><span class="txt">{current?.label ?? entry.label}</span><Icon name="down" size={14} />
						{#if entry.items.some((i) => i.badge)}<span class="dot" aria-hidden="true"></span>{/if}
					</button>
				{:else}
					{@const on = active(entry)}
					<a href={entry.href} class="pill" class:first={i === 0} aria-current={on ? 'page' : undefined} title={entry.label} style:view-transition-name={on ? 'nav-pill' : undefined}>
						<Icon name={entry.icon} size={19} /><span class="txt">{entry.label}</span>
					</a>
				{/if}
				{#if i === 0}
					<button type="button" class="pill find" aria-label={t('common.search')} aria-haspopup="dialog" title="{t('common.search')} (Ctrl+K)" onclick={() => (finding = true)}>
						<Icon name="search" size={19} />
					</button>
				{/if}
			{/each}
		</nav>
		{#each nav as entry ('items' in entry ? entry.key : entry.href)}
			{#if 'items' in entry}
				<div popover id="nav-{entry.key}" class="menu nav-menu" ontoggle={place}>
					{#each entry.items as item (item.href)}
						<a class="menu-item" href={item.href} aria-current={active(item) ? 'page' : undefined}>
							<Icon name={item.icon} /><span class="grow">{item.label}</span>{#if item.badge}<span class="badge warn">{item.badge}</span>{/if}
						</a>
					{/each}
				</div>
			{/if}
		{/each}

		<div class="actions">
			<!-- Employees and cashiers reach no CRM or company notices: a bell only for their own clock-out reminder (or the
			     passkey suggestion). -->
			{#if status === 'ready' && ((!isEmployee() && !cashier) || clocks || offerPasskey(app.me?.user))}{#key cid}<Bell {cid} />{/key}{/if}
			<button type="button" class="avatar" popovertarget="account-menu" aria-label={app.me?.user.name ?? t('nav.account')}>{initials}</button>
		</div>
	</header>

	<div popover id="company-menu" class="menu start" bind:this={companyMenu}>
		<div class="menu-head">
			{@render brandMark()}
			<div class="grow">
				<div class="strong ellipsis" dir="auto">{name}</div>
				{#if app.company}<div class="small muted">{tc('role', app.company.role)}</div>{/if}
			</div>
		</div>
		{#if others.length}
			<p class="menu-label">{t('nav.switch_company')}</p>
			{#each others as c (c.id)}
				<a class="menu-item" href="/c/{c.id}"><Icon name="building" /><span class="grow ellipsis" dir="auto">{c.name}</span><span class="badge">{tc('role', c.role)}</span></a>
			{/each}
			<a class="menu-item" href="/c/{cid}/practice"><Icon name="clipboard" />{t('pr.menu')}</a>
		{/if}
		<a class="menu-item" href="/onboarding"><Icon name="plus" />{t('nav.create_company')}</a>
	</div>

	<div popover id="account-menu" class="menu end" bind:this={accountMenu}>
		{#if app.me}
			<div class="menu-head">
				<span class="avatar static">{initials}</span>
				<div class="grow">
					<div class="strong ellipsis" dir="auto">{app.me.user.name}</div>
					<div class="small muted ellipsis" dir="auto">{app.me.user.email}</div>
				</div>
			</div>
		{/if}
		{#if !isEmployee() && !cashier && reachable(team)}<a class="menu-item" href={team.href} aria-current={active(team) ? 'page' : undefined}><Icon name={team.icon} />{team.label}</a>{/if}
		{#if !isEmployee() && !cashier}<a class="menu-item" href={profile.href} aria-current={active(profile) ? 'page' : undefined}><Icon name={profile.icon} />{profile.label}</a>{/if}
		{#if !cashier}<a class="menu-item" href={settings.href} aria-current={active(settings) ? 'page' : undefined}><Icon name={settings.icon} />{settings.label}</a>{/if}
		{#if !isEmployee() && !cashier}<a class="menu-item" href={trash.href}><Icon name={trash.icon} />{trash.label}</a>{/if}
		{#if (app.me?.companies.filter((c) => !readOnly(c.role) && c.has_key).length ?? 0) >= 2}
			<a class="menu-item" href="/c/{cid}/group"><Icon name="chart" />{t('grp.menu')}</a>
		{/if}
		{@render themeSwitch('menu')}
		<div class="menu-item plain"><LangSwitch /></div>
		<a class="menu-item" href={manualUrl} target="_blank" rel="noopener noreferrer"><Icon name="book" />{t('nav.manual')}</a>
		<button type="button" class="menu-item" onclick={logout}><Icon name="logout" />{t('nav.logout')}</button>
	</div>

	<main class="main">
		{#if status === 'loading'}
			<div class="page stack" aria-busy="true" aria-live="polite">
				<span class="sr-only">{t('common.loading')}</span>
				<div class="skeleton" style="height: 40px; width: 40%"></div>
				<div class="grid c4">
					{#each [1, 2, 3, 4] as i (i)}<div class="skeleton" style="height: 120px"></div>{/each}
				</div>
				<div class="skeleton" style="height: 280px"></div>
			</div>
		{:else if status === 'nokey'}
			<div class="page narrow">
				<div class="card stack">
					<div class="row"><Icon name="lock" size={22} /><h1>{t('nokey.title')}</h1></div>
					<p>{t('nokey.body')}</p>
					<div class="row">
						<button class="btn" onclick={() => load(cid)}>{t('common.retry')}</button>
						<button class="btn ghost" onclick={() => goto('/')}>{t('nav.switch_company')}</button>
					</div>
				</div>
			</div>
		{:else if status === 'error'}
			<div class="page narrow">
				<div class="alert danger" role="alert">{error}</div>
				<button class="btn" style="margin-top: 16px" onclick={() => load(cid)}>{t('common.retry')}</button>
			</div>
		{:else if noAccess}
			<div class="page narrow">
				<div class="card stack">
					<div class="row"><Icon name="lock" size={22} /><h1>{t('acc.no_access_title')}</h1></div>
					<p>{t('acc.no_access_body')}</p>
					{#if pages[0]}<div class="row"><a class="btn" href={pages[0].href}>{pages[0].label}</a></div>{/if}
				</div>
			</div>
		{:else if !offLimits}
			{#if app.company?.automation_paused && !readOnly(app.company.role)}
				<div class="page no-print">
					<div class="alert warn row between wrap" role="status">
						<span class="grow">{t('bk.paused')}</span>
						{#if isAdmin() && canWrite('settings')}<button type="button" class="btn sm" disabled={resuming} onclick={resumeAutomation}>{t('bk.resume')}</button>{/if}
					</div>
				</div>
			{/if}
			{#key mount + reloads.n}{@render children()}{/key}
		{/if}
	</main>

	<!-- An auditor changes nothing, so starts no chat either (B161). -->
	{#if status === 'ready' && !isEmployee() && !cashier && !app.company?.auditor}{#key cid}<Assistant {cid} />{/key}{/if}

	<nav class="tabbar no-print" aria-label={t('nav.menu')}>
		{#each tabs as item (item.href)}
			{@const on = active(item)}
			<a href={item.href} class="tab" aria-current={on ? 'page' : undefined} aria-label={item.label} style:view-transition-name={on ? 'tab-pill' : undefined}>
				<Icon name={item.icon} /><span class="txt">{item.label}</span>
			</a>
		{/each}
		<button
			type="button"
			class="tab"
			aria-current={elsewhere ? 'page' : undefined}
			aria-label={elsewhere?.label ?? t('nav.more')}
			style:view-transition-name={elsewhere ? 'tab-pill' : undefined}
			onclick={() => sheet.showModal()}
		>
			<Icon name={elsewhere?.icon ?? 'more'} /><span class="txt">{elsewhere?.label ?? t('nav.more')}</span>
		</button>
	</nav>

	<dialog class="sheet" bind:this={sheet} aria-label={t('nav.menu')} onclose={() => (sheetQuery = '')}>
		<!-- Search and close stay on top while the sheet scrolls; swipe the header down to close. The header takes
		     focus on opening: the search field would raise the phone's keyboard over the tiles. -->
		<!-- svelte-ignore a11y_autofocus -->
		<header class="sheet-head" data-handle tabindex="-1" autofocus>
			<div class="grabber" aria-hidden="true"></div>
			<div class="row find">
				<div class="grow"><QuickSearch items={targets} onpick={go} bind:query={sheetQuery} /></div>
				<button type="button" class="btn ghost icon" aria-label={t('common.close')} onclick={() => sheet.close()}><Icon name="x" /></button>
			</div>
		</header>
		{#if !sheetQuery.trim()}
			<div class="tiles">
				{#each pages as item (item.href)}
					<a href={item.href} class="tile" aria-current={active(item) ? 'page' : undefined}>
						<span class="tile-icon"><Icon name={item.icon} />{#if item.badge}<span class="dot" aria-hidden="true"></span>{/if}</span>{item.label}{#if item.badge}<span class="sr-only"> ({item.badge})</span>{/if}
					</a>
				{/each}
			</div>
			<div class="sheet-list">
				{#each others as c (c.id)}
					<a class="menu-item" href="/c/{c.id}"><Icon name="building" /><span class="grow ellipsis" dir="auto">{c.name}</span><span class="badge">{tc('role', c.role)}</span></a>
				{/each}
				{#if others.length}<a class="menu-item" href="/c/{cid}/practice"><Icon name="clipboard" />{t('pr.menu')}</a>{/if}
				<a class="menu-item" href="/onboarding"><Icon name="plus" />{t('nav.create_company')}</a>
				<div class="menu-item plain"><LangSwitch /></div>
				{@render themeSwitch('sheet')}
				<a class="menu-item" href={manualUrl} target="_blank" rel="noopener noreferrer"><Icon name="book" />{t('nav.manual')}</a>
				<button type="button" class="menu-item" onclick={logout}><Icon name="logout" />{t('nav.logout')}</button>
				{#if app.me}<p class="small muted me">{app.me.user.name} · {app.me.user.email}</p>{/if}
			</div>
		{/if}
	</dialog>

	<Modal bind:open={finding} title={t('common.search')} dirty={false}>
		<QuickSearch items={targets} onpick={go} all autofocus />
	</Modal>
</div>

<style>
	.shell {
		min-height: 100dvh;
	}
	.logo {
		width: 36px;
		height: 36px;
		object-fit: contain;
		border-radius: 12px;
		background: white;
		flex: none;
	}
	.ellipsis {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	/* Top bar ------------------------------------------------------------------------ */
	.top {
		position: sticky;
		top: 0;
		z-index: 20;
		display: flex;
		align-items: center;
		gap: var(--s2);
		max-width: 1440px;
		margin-inline: auto;
		padding: 14px var(--s3);
		padding-block-start: calc(14px + env(safe-area-inset-top));
		background: color-mix(in srgb, var(--bg) 78%, transparent);
		backdrop-filter: blur(18px) saturate(1.4);
	}
	.company {
		display: flex;
		align-items: center;
		gap: 10px;
		min-width: 52px;
		max-width: 260px;
		padding: 4px 10px 4px 4px;
		border: 0;
		border-radius: 999px;
		background: none;
		color: var(--text);
		font: inherit;
		font-size: 1.15rem;
		font-weight: 500;
		cursor: pointer;
		transition: background 0.2s var(--ease);
	}
	:global([dir='rtl']) .company {
		padding: 4px 4px 4px 10px;
	}
	.company:hover {
		background: var(--surface);
	}
	.cname {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.pills {
		/* Holds the hidden names (absolute) too, so they scroll with it instead of widening the page. */
		position: relative;
		display: flex;
		gap: 2px;
		min-width: 0;
		margin-inline: auto;
		padding: 5px;
		overflow-x: auto;
		scrollbar-width: none;
		border-radius: 999px;
		background: var(--surface);
		border: 1px solid var(--border);
	}
	.pill {
		display: flex;
		align-items: center;
		gap: 8px;
		height: 46px;
		padding: 0 18px;
		border-radius: 999px;
		color: var(--text);
		font-size: 1rem;
		font-weight: 450;
		white-space: nowrap;
		text-decoration: none;
		transition:
			background 0.25s var(--ease),
			color 0.25s var(--ease);
	}
	.pill:hover {
		background: var(--surface-2);
		text-decoration: none;
	}
	.pill {
		border: 0;
		background: none;
		font: inherit;
		cursor: pointer;
	}
	.pill[aria-current='page'],
	.pill.on {
		background: var(--pill);
		color: var(--pill-text);
	}
	.menu-item[aria-current='page'] {
		background: var(--surface-2);
		font-weight: 500;
	}
	.nav-menu {
		width: 260px;
	}
	.pill.find {
		padding: 0 13px;
	}
	.actions {
		display: flex;
		flex: none;
		align-items: center;
		gap: 10px;
	}
	.avatar {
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
	.avatar:active {
		transform: scale(0.94);
	}
	.avatar {
		border: 0;
		background: linear-gradient(140deg, #d9eeff, #8ec5f7);
		color: var(--ink);
		font: inherit;
		font-weight: 600;
		letter-spacing: 0.02em;
	}
	.avatar.static {
		width: 44px;
		height: 44px;
		flex: none;
		cursor: default;
	}

	/* The dashboard pill keeps only its house icon unless it is the current page: room for the search button. */
	.pill.first:not([aria-current='page']) {
		padding: 0 14px;
	}
	.pill.first:not([aria-current='page']) .txt {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip: rect(0 0 0 0);
	}
	/* Russian and Spanish labels do not fit even in the 1440px header: their inactive pills always keep only the icon. */
	.pill:is(:lang(ru), :lang(es)):not([aria-current='page']):not(.on) {
		padding: 0 14px;
	}
	.pill:is(:lang(ru), :lang(es)):not([aria-current='page']):not(.on) .txt {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip: rect(0 0 0 0);
	}
	/* Below 1440px the inactive pills keep only their icon; the active one keeps its label (nine sections). Wider, the
	   same when the names do not all fit beside the company (`compact`: many sections, a long current page). */
	.top.compact .pill:not([aria-current='page']):not(.on) {
		padding: 0 14px;
	}
	.top.compact .pill:not([aria-current='page']):not(.on) .txt {
		position: absolute;
		width: 1px;
		height: 1px;
		overflow: hidden;
		clip: rect(0 0 0 0);
	}
	@media (max-width: 1439px) {
		.pill:not([aria-current='page']):not(.on) {
			padding: 0 14px;
		}
		.pill:not([aria-current='page']):not(.on) .txt {
			position: absolute;
			width: 1px;
			height: 1px;
			overflow: hidden;
			clip: rect(0 0 0 0);
		}
	}
	@media (max-width: 1023px) {
		/* The company's mark stays (it opens the switcher); its name and arrow go. */
		.cname,
		.company :global(svg:not(:first-child)) {
			display: none;
		}
		.top {
			padding-inline: var(--s2);
		}
	}

	/* Menus (popovers) ---------------------------------------------------------------- */
	.menu {
		position: fixed;
		inset: auto;
		top: calc(80px + env(safe-area-inset-top));
		margin: 0;
		width: min(320px, calc(100vw - 24px));
		padding: 8px;
		border: 1px solid var(--border);
		border-radius: 24px;
		background: var(--surface);
		color: var(--text);
		box-shadow: 0 30px 60px -20px rgb(0 0 0 / 0.6);
	}
	.menu:popover-open {
		animation: pop 0.28s var(--spring);
	}
	.menu.start {
		inset-inline-start: 16px;
	}
	.menu.end {
		inset-inline-end: 16px;
	}
	.menu-head {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 10px 10px 14px;
		margin-block-end: 6px;
		border-block-end: 1px solid var(--border);
	}
	.menu-label {
		padding: 8px 12px 4px;
		font-size: 0.78rem;
		color: var(--muted);
	}
	.menu-item {
		display: flex;
		align-items: center;
		gap: 12px;
		width: 100%;
		min-height: 46px;
		padding: 0 12px;
		border: 0;
		border-radius: 14px;
		background: none;
		color: var(--text);
		font: inherit;
		text-align: start;
		text-decoration: none;
		cursor: pointer;
		transition: background 0.15s var(--ease);
	}
	.menu-item:hover {
		background: var(--surface-2);
		text-decoration: none;
	}
	.menu-item.plain {
		cursor: default;
		padding-inline: 0;
	}
	.menu-item.plain:hover {
		background: none;
	}
	.menu-item.plain :global(.btn) {
		width: 100%;
		justify-content: flex-start;
		padding: 0 12px;
		gap: 12px;
		background: none;
		border-radius: 14px;
		font-weight: 400;
	}
	.menu-item.plain :global(.btn:hover) {
		background: var(--surface-2);
	}
	.menu-item.theme {
		padding-inline: 12px;
	}
	.seg {
		display: flex;
		gap: 2px;
		padding: 3px;
		border-radius: 999px;
		background: var(--surface-2);
	}
	.seg button {
		display: grid;
		place-items: center;
		width: 36px;
		height: 32px;
		border: 0;
		border-radius: 999px;
		background: none;
		color: var(--muted);
		cursor: pointer;
	}
	.seg button:not([aria-pressed='true']):hover {
		color: var(--text);
	}
	.seg button[aria-pressed='true'] {
		background: var(--pill);
		color: var(--pill-text);
	}

	.main {
		padding-block-end: calc(104px + env(safe-area-inset-bottom));
	}

	/* Phone ---------------------------------------------------------------------------- */
	.tabbar,
	.sheet {
		display: none;
	}
	@media (max-width: 639px) {
		.pills {
			display: none;
		}
		.cname,
		.company :global(svg:not(:first-child)) {
			display: initial;
		}
		.company {
			font-size: 1.05rem;
		}
		.avatar {
			width: 44px;
			height: 44px;
		}
		.top {
			justify-content: space-between;
			padding: 10px var(--s2);
			padding-block-start: calc(10px + env(safe-area-inset-top));
		}
		.tabbar {
			position: fixed;
			inset-inline: 0;
			inset-block-end: 0;
			z-index: 30;
			display: flex;
			align-items: center;
			justify-content: space-between;
			gap: 8px;
			padding: 12px var(--s2) calc(12px + env(safe-area-inset-bottom));
			background: var(--bg);
			border-start-start-radius: 28px;
			border-start-end-radius: 28px;
			box-shadow: 0 -1px 0 var(--border);
		}
		.tab {
			display: grid;
			place-items: center;
			flex: none;
			width: 50px;
			height: 50px;
			padding: 0;
			border: 0;
			border-radius: 999px;
			background: var(--surface);
			color: var(--text);
			font: inherit;
			font-weight: 500;
			text-decoration: none;
			cursor: pointer;
			transition: transform 0.2s var(--spring);
		}
		.tab:active {
			transform: scale(0.94);
		}
		.tab .txt {
			position: absolute;
			width: 1px;
			height: 1px;
			overflow: hidden;
			clip: rect(0 0 0 0);
		}
		.tab[aria-current='page'] {
			display: flex;
			gap: 6px;
			flex: 1;
			width: auto;
			min-width: 0;
			padding: 0 14px;
			font-size: 0.92rem;
			background: var(--pill);
			color: var(--pill-text);
		}
		.tab[aria-current='page'] .txt {
			position: static;
			width: auto;
			height: auto;
			clip: auto;
			overflow: hidden;
			text-overflow: ellipsis;
			white-space: nowrap;
		}
		.sheet[open] {
			display: flex;
			flex-direction: column;
			gap: var(--s2);
			margin: auto 0 0;
			width: 100vw;
			max-width: 100vw;
			max-height: 88dvh;
			padding: 0 var(--s2) calc(var(--s2) + env(safe-area-inset-bottom));
			border: 0;
			border-start-start-radius: 28px;
			border-start-end-radius: 28px;
			background: var(--surface);
			color: var(--text);
			overflow-y: auto;
			animation: sheet-up 0.38s var(--ease);
		}
		.sheet::backdrop {
			background: rgb(5 3 2 / 0.6);
			backdrop-filter: blur(4px);
		}
	}
	@keyframes sheet-up {
		from {
			transform: translateY(100%);
		}
	}
	.sheet-head {
		position: sticky;
		top: 0;
		z-index: 1;
		padding-block: 10px 4px;
		background: var(--surface);
		outline: none;
		touch-action: none;
	}
	.sheet-head .find {
		align-items: start;
	}
	.grabber {
		width: 40px;
		height: 5px;
		margin: 0 auto 8px;
		border-radius: 3px;
		background: var(--surface-3);
	}
	.tiles {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: 6px;
	}
	.tile {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 6px;
		padding: 10px 4px;
		border-radius: 20px;
		background: var(--surface-2);
		color: var(--text);
		font-size: 0.86rem;
		text-align: center;
		text-decoration: none;
	}
	.tile[aria-current='page'] {
		background: var(--pill);
		color: var(--pill-text);
	}
	.tile-icon {
		position: relative;
		display: grid;
		place-items: center;
		width: 40px;
		height: 40px;
	}
	/* Something waits for this member (approvals). */
	.dot {
		width: 8px;
		height: 8px;
		border-radius: 50%;
		background: var(--warn);
		flex: none;
	}
	.tile-icon .dot {
		position: absolute;
		top: 4px;
		inset-inline-end: 4px;
	}
	.sheet-list {
		display: flex;
		flex-direction: column;
	}
	.me {
		padding: 8px 12px 0;
		overflow-wrap: anywhere;
	}

	@media print {
		.main {
			padding: 0 !important;
		}
	}
</style>
