<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { del, get, post, put } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, errorText, fieldErrors, isAdmin, isOwner, level, toast, toastError } from '#lib/state.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { date, lastDay, today } from '#lib/format.ts';
	import { isEmail } from '#lib/validators.ts';
	import type { Company, Invitation, Member, Role } from '#lib/types.ts';
	import AuditTrail from '#lib/components/AuditTrail.svelte';
	import Field from '#lib/components/Field.svelte';
	import Modal from '#lib/components/Modal.svelte';
	import RecoveryKit from '#lib/components/RecoveryKit.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import MemberAccess from '#lib/components/MemberAccess.svelte';
	import IntegrityCheck from '#lib/components/IntegrityCheck.svelte';

	const cid = $derived(page.params.cid!);
	let members = $state<Member[] | null>(null);
	let invitations = $state<Invitation[]>([]);
	let error = $state('');
	let busy = $state(false);

	let email = $state('');
	let role = $state<Role>('accountant');
	// An auditor (B161): an accountant who only reads, for a time; any member may have an end date.
	let auditor = $state(false);
	let validUntil = $state('');
	let inviteErrors = $state<Record<string, string>>({});
	let link = $state<{ email: string; url: string; emailed: boolean } | null>(null);
	let linkOpen = $state(false);
	let recoveryKey = $state<string | null>(null);
	let kitOpen = $state(false);
	let roleFor = $state<string | null>(null);
	let roleNext = $state<Role>('accountant');
	let rolePassword = $state('');

	async function load() {
		try {
			const res = await get<{ members: Member[]; invitations: Invitation[] }>(`/api/companies/${cid}/members`);
			members = res.members;
			invitations = res.invitations;
		} catch (e) {
			error = errorText(e);
		}
	}

	$effect(() => {
		cid;
		untrack(load);
	});

	async function refreshCompany() {
		app.company = await get<Company>(`/api/companies/${cid}`);
	}

	const inviteRoles = $derived<Role[]>(isOwner() ? ['admin', 'accountant', 'viewer', 'cashier', 'employee'] : ['accountant', 'viewer', 'cashier', 'employee']);
	const me = $derived(app.me?.user.id);
	const owners = $derived(members?.filter((m) => m.role === 'owner').length ?? 0);
	// An admin whose team area is view only manages nobody (docs/SECURITY-MODEL.md "Access per area").
	const manage = $derived(isAdmin() && level('team') === 'full');
	const canRevoke = (m: Member) =>
		manage && m.user_id !== me && (isOwner() ? !(m.role === 'owner' && owners <= 1) : ['accountant', 'viewer', 'cashier', 'employee'].includes(m.role));
	// Owners restrict admins and below, admins restrict accountants and viewers; never an owner or oneself.
	const canRestrict = (m: Member) => manage && m.user_id !== me && (isOwner() ? ['admin', 'accountant', 'viewer'] : ['accountant', 'viewer']).includes(m.role);
	const restricted = (m: Member) => !!m.access && Object.keys(m.access).length > 0;
	let accessFor = $state<Member | null>(null);

	async function invite(e: SubmitEvent) {
		e.preventDefault();
		inviteErrors = isEmail(email.trim()) ? {} : { email: 'invalid_email' };
		if (auditor && !validUntil) inviteErrors.valid_until = 'required';
		if (Object.keys(inviteErrors).length) return;
		busy = true;
		try {
			const body = { email: email.trim(), role: auditor ? 'accountant' : role, auditor, valid_until: validUntil || undefined };
			const res = await post<{ invitation: Invitation; token: string; emailed?: boolean }>(`/api/companies/${cid}/invitations`, body);
			invitations = [...invitations, res.invitation];
			link = { email: res.invitation.email, url: `${location.origin}/invite#${res.token}`, emailed: !!res.emailed };
			linkOpen = true;
			email = '';
			auditor = false;
			validUntil = '';
		} catch (err) {
			inviteErrors = fieldErrors(err);
			if (!Object.keys(inviteErrors).length) toastError(err);
		} finally {
			busy = false;
		}
	}

	async function copyLink() {
		await navigator.clipboard.writeText(link!.url);
		toast(t('common.copied'));
	}

	async function cancelInvite(inv: Invitation) {
		try {
			await del(`/api/companies/${cid}/invitations/${inv.id}`);
			invitations = invitations.filter((i) => i.id !== inv.id);
			toast(t('team.invite_cancelled'));
		} catch (e) {
			toastError(e);
		}
	}

	async function revoke(m: Member) {
		const ok = await ask({ title: t('team.revoke_title', { name: m.name }), body: t('team.revoke_body'), confirm: t('team.revoke'), danger: true });
		if (!ok) return;
		busy = true;
		try {
			await del(`/api/companies/${cid}/members/${m.user_id}`);
			toast(t('team.revoked'));
			await Promise.all([load(), refreshCompany()]);
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	// The last day of their access moves, or is lifted; an auditor's is always for a time.
	async function moveEnd(m: Member) {
		const day = await ask({
			title: t('ig.until_title', { name: m.name }),
			body: m.auditor ? undefined : t('ig.until_hint'),
			confirm: t('common.save'),
			date: { label: t('ig.until'), value: m.valid_until ? lastDay(m.valid_until) : '', min: today(), optional: !m.auditor }
		});
		if (day === false) return;
		try {
			await put(`/api/companies/${cid}/members/${m.user_id}/until`, { valid_until: day || null });
			toast(t('ig.until_saved'));
			await load();
		} catch (e) {
			toastError(e);
		}
	}

	// After a suspected compromise: their sessions end and the next sign-in asks for a new password first.
	async function requirePassword(m: Member) {
		const ok = await ask({ title: t('team.pw_title', { name: m.name }), body: t('team.pw_body'), confirm: t('team.pw_require'), danger: true });
		if (!ok) return;
		try {
			await post(`/api/companies/${cid}/members/${m.user_id}/require-password-change`);
			toast(t('team.pw_required'));
			await load();
		} catch (e) {
			toastError(e);
		}
	}

	async function regrant(m: Member) {
		try {
			await post(`/api/companies/${cid}/members/${m.user_id}/regrant`);
			toast(t('team.regranted'));
			await load();
		} catch (e) {
			toastError(e);
		}
	}

	async function rotate() {
		if (!(await ask({ title: t('team.rotate_title'), body: t('team.rotate_body'), confirm: t('team.rotate'), danger: true }))) return;
		busy = true;
		try {
			const { key_version } = await post<{ key_version: number }>(`/api/companies/${cid}/rotate-key`);
			if (app.company) app.company.key_version = key_version;
			toast(t('team.rotated', { v: key_version }));
			await load();
		} catch (e) {
			toastError(e);
		} finally {
			busy = false;
		}
	}

	async function changeRole(e: SubmitEvent, m: Member) {
		e.preventDefault();
		busy = true;
		try {
			await put(`/api/companies/${cid}/members/${m.user_id}/role`, { role: roleNext, password: rolePassword });
			const promoted = roleNext === 'owner' && m.role !== 'owner';
			rolePassword = '';
			roleFor = null;
			toast(t('cmp.role_save'));
			await load();
			await refreshCompany();
			// The new owner makes the new recovery key, so the one who handed over never holds it.
			if (promoted) toast(t('cmp.role_recovery'));
		} catch (err) {
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function newRecoveryKey() {
		const password = await ask({ title: t('team.recovery'), body: t('team.recovery_body'), confirm: t('common.continue'), password: true });
		if (typeof password !== 'string') return;
		try {
			recoveryKey = (await post<{ recovery_key: string }>(`/api/companies/${cid}/recovery-key`, { password })).recovery_key;
			kitOpen = true;
		} catch (e) {
			toastError(e);
		}
	}

	const roleBadge: Record<Role, string> = { owner: 'accent', admin: 'info', accountant: '', viewer: '', cashier: '', employee: '' };
</script>

<svelte:head><title>{t('team.title')} · {t('app.name')}</title></svelte:head>

<div class="page">
	<div class="page-head">
		<div class="stack tight">
			<h1>{t('team.title')}</h1>
			<p class="muted small">{t('team.roles_help')} {t('pos.cashier_help')} {t('team.roles_help_employee')}</p>
		</div>
	</div>

	{#if error}<div class="alert danger" role="alert">{error}</div>{/if}

	<div class="stack loose">
		<section class="card flush">
			<div class="card-title pad"><h2>{t('team.members')}</h2></div>
			{#if !members}
				<div class="stack" style="padding: 16px">{#each [1, 2] as i (i)}<div class="skeleton" style="height: 48px"></div>{/each}</div>
			{:else}
				<ul class="list">
					{#each members as m (m.user_id)}
						<li class="member">
							<span class="avatar" aria-hidden="true">{m.name.slice(0, 1).toUpperCase()}</span>
							<div class="grow stack tight">
								<span class="strong">{m.name}{#if m.user_id === me}<span class="muted small you">({t('team.you')})</span>{/if}</span>
								<span class="small muted">{m.email} · {t('team.joined', { date: date(m.joined_at) })}</span>
								<span class="row">
									<span class="badge {roleBadge[m.role]}">{tc('role', m.role)}</span>
									<span class="badge {m.has_key ? 'ok' : 'warn'}"><Icon name="key" size={12} />{m.has_key ? t('team.key_ok') : t('team.key_missing')}</span>
									{#if restricted(m)}<span class="badge info"><Icon name="lock" size={12} />{t('acc.custom')}</span>{/if}
									{#if m.password_change_required}<span class="badge warn">{t('team.pw_pending')}</span>{/if}
									{#if m.auditor}<span class="badge info"><Icon name="search" size={12} />{t('ig.badge_auditor')}</span>{/if}
									{#if m.valid_until}<span class="badge">{t('ig.badge_until', { date: date(lastDay(m.valid_until)) })}</span>{/if}
								</span>
							</div>
							<div class="row">
								{#if !m.has_key && manage}
									<button class="btn sm" onclick={() => regrant(m)}>{t('team.regrant')}</button>
								{/if}
								{#if canRestrict(m)}
									<button class="btn sm" onclick={() => (accessFor = m)}><Icon name="shield" size={16} />{t('acc.button')}</button>
								{/if}
								{#if canRevoke(m) && m.role !== 'owner'}
									<button class="btn sm" onclick={() => moveEnd(m)}><Icon name="clock" size={16} />{t('ig.until')}</button>
								{/if}
								{#if canRevoke(m) && !m.password_change_required}
									<button class="btn sm" onclick={() => requirePassword(m)}>{t('team.pw_require')}</button>
								{/if}
								{#if canRevoke(m)}
									<button class="btn sm danger" onclick={() => revoke(m)} disabled={busy}>{t('team.revoke')}</button>
								{/if}
								{#if isOwner()}
									<button class="btn sm" type="button" onclick={() => { roleFor = m.user_id; roleNext = m.role; }}>{t('cmp.role')}</button>
								{/if}
							</div>
							{#if isOwner() && roleFor === m.user_id}
								<form class="row wrap" style="flex: 1 1 100%" onsubmit={(e) => changeRole(e, m)}>
									<Field id="role-{m.user_id}" label={t('cmp.role')} bind:value={roleNext} options={(['owner', 'admin', 'accountant', 'viewer', 'cashier', 'employee'] as Role[]).map((r) => ({ value: r, label: tc('role', r) }))} />
									<Field id="role-pw-{m.user_id}" label={t('cmp.role_password')} type="password" bind:value={rolePassword} autocomplete="current-password" />
									<button class="btn sm primary" type="submit" disabled={busy}>{t('cmp.role_save')}</button>
								</form>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		{#if manage}
			<section class="card stack">
				<h2>{t('team.invite')}</h2>
				<form class="stack" onsubmit={invite} novalidate>
					<div class="invite">
						<div class="grow"><Field id="inv-email" label={t('team.invite_email')} type="email" bind:value={email} dir="ltr" error={inviteErrors.email} /></div>
						{#if !auditor}
							<Field id="inv-role" label={t('team.invite_role')} bind:value={role} options={inviteRoles.map((r) => ({ value: r, label: tc('role', r) }))} error={inviteErrors.role} />
						{/if}
						<Field id="inv-until" label={t('ig.until')} type="date" bind:value={validUntil} optional={!auditor} error={inviteErrors.valid_until} />
						<button type="submit" class="btn primary" disabled={busy}><Icon name="send" size={18} />{t('team.send')}</button>
					</div>
					<label class="check top">
						<input type="checkbox" bind:checked={auditor} />
						<span class="stack tight"><span>{t('ig.auditor')}</span><span class="small muted">{t('ig.auditor_hint')}</span></span>
					</label>
					{#if !auditor}<p class="hint">{t('ig.until_hint')}</p>{/if}
				</form>

				{#if invitations.length}
					<h3>{t('team.pending')}</h3>
					<ul class="list">
						{#each invitations as inv (inv.id)}
							<li class="row between pending">
								<span class="stack tight">
									<span>
										{inv.email} <span class="badge">{tc('role', inv.role)}</span>
										{#if inv.auditor}<span class="badge info">{t('ig.badge_auditor')}</span>{/if}
										{#if inv.valid_until}<span class="badge">{t('ig.badge_until', { date: date(lastDay(inv.valid_until)) })}</span>{/if}
									</span>
									<span class="small muted">{t('team.invited_by', { name: inv.invited_by })} · {t('team.expires', { date: date(inv.expires_at) })}</span>
								</span>
								<button class="btn sm ghost" onclick={() => cancelInvite(inv)}><Icon name="x" size={16} />{t('team.cancel_invite')}</button>
							</li>
						{/each}
					</ul>
				{/if}
			</section>
		{/if}

		{#if isOwner()}
			<section class="card stack">
				<div class="row"><Icon name="lock" /><h2>{t('team.security')}</h2></div>
				<p class="muted">{t('team.key_version', { v: app.company?.key_version ?? 1 })}</p>
				<div class="row">
					<button class="btn" onclick={rotate} disabled={busy}><Icon name="refresh" size={18} />{t('team.rotate')}</button>
					<button class="btn" onclick={newRecoveryKey}><Icon name="key" size={18} />{t('team.recovery')}</button>
				</div>
			</section>
		{/if}

		<!-- Owners, admins and auditors (B161): the audit trail and the integrity of the records. -->
		{#if isAdmin() || app.company?.auditor}
			<AuditTrail {cid} members={members ?? []} />
			<IntegrityCheck {cid} />
		{/if}
	</div>
</div>

<MemberAccess {cid} bind:member={accessFor} onsaved={load} />

<Modal bind:open={linkOpen} title={t('team.link_title')}>
	{#if link}
		<div class="stack">
			{#if link.emailed}<div class="alert ok" role="status">{t('team.emailed', { email: link.email })}</div>{/if}
			<p>{t('team.link_body', { email: link.email })}</p>
			<input readonly value={link.url} dir="ltr" aria-label={t('team.link_title')} onfocus={(e) => e.currentTarget.select()} />
			<div class="row end">
				<button class="btn primary" onclick={copyLink}><Icon name="copy" size={18} />{t('common.copy')}</button>
			</div>
		</div>
	{/if}
</Modal>

<Modal bind:open={kitOpen} title={t('team.recovery')}>
	{#if recoveryKey}
		<RecoveryKit
			{recoveryKey}
			companyName={app.company?.profile.legal_name ?? ''}
			continueLabel={t('common.close')}
			oncontinue={() => {
				kitOpen = false;
				recoveryKey = null;
			}}
		/>
	{/if}
</Modal>

<style>
	.pad {
		padding: var(--s2) var(--s2) 0;
	}
	@media (min-width: 640px) {
		.pad {
			padding: var(--s3) var(--s3) 0;
		}
	}
	.member {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: var(--s2);
		padding: 12px var(--s2);
	}
	@media (min-width: 640px) {
		.member {
			padding-inline: var(--s3);
		}
	}
	.avatar {
		display: grid;
		place-items: center;
		width: 40px;
		height: 40px;
		border-radius: 50%;
		background: var(--accent-soft);
		color: var(--accent);
		font-weight: 650;
		flex: none;
	}
	.invite {
		display: flex;
		flex-wrap: wrap;
		gap: var(--s1);
		align-items: flex-end;
	}
	.invite .grow {
		flex: 1 1 240px;
	}
	.pending {
		padding-block: 10px;
	}
	.you {
		margin-inline-start: 6px;
	}
	/* A box beside a label of several lines sits by its first line. */
	.check.top {
		align-items: flex-start;
	}
	.check.top input {
		margin-block-start: 2px;
	}
	.nowrap {
		white-space: nowrap;
	}
</style>
