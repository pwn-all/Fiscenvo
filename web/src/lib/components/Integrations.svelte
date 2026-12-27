<script lang="ts">
	// Settings → Integrations: API tokens, the MCP server URL and connection guides for AI assistants.
	import { del, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { app, fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { t } from '#lib/i18n/index.svelte.ts';
	import { date, dateTime } from '#lib/format.ts';
	import Field from './Field.svelte';
	import Modal from './Modal.svelte';
	import Icon from './Icon.svelte';
	import Messengers from './Messengers.svelte';

	let { cid }: { cid: string } = $props();

	type Scope = 'read' | 'write' | 'full';
	type Token = {
		id: string;
		name: string;
		scope: Scope;
		mine: boolean;
		user_name: string;
		client: string | null;
		created_at: string;
		expires_at: string | null;
		last_used_at: string | null;
		last_used_ip: string | null;
		expired: boolean;
		companies: string[];
	};

	let tokens = $state<Token[] | null>(null);
	let form = $state<{ name: string; scope: Scope; expires: string; companies: string[] }>({ name: '', scope: 'write', expires: '90', companies: [] });
	// A token reaches only companies where AI is switched on (the server checks it again).
	const mine = $derived(app.me?.companies ?? []);
	const aiOn = $derived(!!mine.find((c) => c.id === cid)?.ai_enabled);
	const eligible = $derived(mine.filter((c) => c.has_key && c.ai_enabled));
	const nameOf = (id: string) => mine.find((c) => c.id === id)?.name || t('aisc.other_company');
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);
	let created = $state<string | null>(null); // the new token, shown once
	let showCreated = $state(false);

	const mcpUrl = `${location.origin}/mcp`;
	const SCOPES: Scope[] = ['read', 'write', 'full'];
	// The date the guides below were checked against official documentation.
	const CHECKED = '2026-12-10';

	$effect(() => {
		form.companies = [cid];
		load();
	});

	async function load() {
		try {
			tokens = await get<Token[]>(`/api/companies/${cid}/tokens`);
		} catch (e) {
			toastError(e);
		}
	}

	async function create(e: SubmitEvent) {
		e.preventDefault();
		errs = { ...(form.name.trim() ? {} : { name: 'required' }), ...(form.companies.length ? {} : { company_ids: 'required' }) };
		if (Object.keys(errs).length) return;
		busy = true;
		try {
			const res = await post<{ token: string }>(`/api/companies/${cid}/tokens`, {
				name: form.name.trim(),
				scope: form.scope,
				expires_days: form.expires === 'never' ? null : Number(form.expires),
				company_ids: form.companies
			});
			created = res.token;
			showCreated = true;
			form.name = '';
			load();
		} catch (err) {
			errs = fieldErrors(err);
			toastError(err);
		} finally {
			busy = false;
		}
	}

	async function revoke(tok: Token) {
		const ok = await ask({ title: t('intg.revoke_title'), body: t('intg.revoke_body'), confirm: t('intg.revoke'), danger: true });
		if (!ok) return;
		try {
			await del(`/api/companies/${cid}/tokens/${tok.id}`);
			tokens = (tokens ?? []).filter((x) => x.id !== tok.id);
			toast(t('intg.revoked'));
		} catch (e) {
			toastError(e);
		}
	}

	async function copy(text: string) {
		await navigator.clipboard.writeText(text);
		toast(t('common.copied'));
	}

	const tokenText = $derived(created ?? '<TOKEN>');
	const guides = $derived([
		{ id: 'claude', title: t('intg.g.claude'), steps: t('intg.g.claude_steps'), code: null, verified: true },
		{
			id: 'claude_code',
			title: t('intg.g.claude_code'),
			steps: t('intg.g.claude_code_steps'),
			code: `claude mcp add --transport http fiscenvo ${mcpUrl}\n\n# or, with a token instead of OAuth:\nclaude mcp add --transport http fiscenvo ${mcpUrl} \\\n  --header "Authorization: Bearer ${tokenText}"`,
			verified: true
		},
		{
			id: 'gemini_cli',
			title: t('intg.g.gemini_cli'),
			steps: t('intg.g.gemini_cli_steps'),
			code: `gemini mcp add --transport http fiscenvo ${mcpUrl}\n# then, inside Gemini CLI:\n/mcp auth fiscenvo\n\n# or, with a token instead of OAuth:\ngemini mcp add --transport http fiscenvo ${mcpUrl} \\\n  --header "Authorization: Bearer ${tokenText}"`,
			verified: true
		},
		{ id: 'chatgpt', title: t('intg.g.chatgpt'), steps: t('intg.g.chatgpt_steps'), code: null, verified: false },
		{
			id: 'grok',
			title: t('intg.g.grok'),
			steps: t('intg.g.grok_steps'),
			code: `curl https://api.x.ai/v1/responses \\\n  -H "Authorization: Bearer $XAI_API_KEY" -H "Content-Type: application/json" \\\n  -d '{ "model": "grok-4.3", "input": "Which invoices are overdue?",\n        "tools": [{ "type": "mcp", "server_label": "fiscenvo",\n                    "server_url": "${mcpUrl}", "authorization": "${tokenText}" }] }'`,
			verified: true
		},
		{
			id: 'openai',
			title: t('intg.g.openai'),
			steps: t('intg.g.openai_steps'),
			code: `{ "type": "mcp", "server_label": "fiscenvo", "server_url": "${mcpUrl}",\n  "authorization": "${tokenText}", "require_approval": "always" }`,
			verified: true
		},
		{
			id: 'anthropic',
			title: t('intg.g.anthropic'),
			steps: t('intg.g.anthropic_steps'),
			code: `anthropic-beta: mcp-client-2025-11-20\n\n"mcp_servers": [{ "type": "url", "url": "${mcpUrl}", "name": "fiscenvo",\n                  "authorization_token": "${tokenText}" }],\n"tools": [{ "type": "mcp_toolset", "mcp_server_name": "fiscenvo" }]`,
			verified: true
		}
	]);
</script>

<div class="stack loose">
	<p class="muted">{t('intg.intro')}</p>

	<section class="card stack">
		<h2>{t('intg.mcp')}</h2>
		<p class="small muted">{t('intg.mcp_intro')}</p>
		<div class="row url">
			<input class="mono grow" readonly value={mcpUrl} dir="ltr" aria-label={t('intg.mcp_url')} onfocus={(e) => e.currentTarget.select()} />
			<button type="button" class="btn" onclick={() => copy(mcpUrl)}><Icon name="copy" size={18} />{t('common.copy')}</button>
		</div>
		<h3>{t('intg.guides')}</h3>
		<div class="guides">
			{#each guides as g (g.id)}
				<details>
					<summary>{g.title}</summary>
					<div class="stack tight body">
						<p class="small">{g.steps}</p>
						{#if g.code}
							<div class="code">
								<pre dir="ltr">{g.code}</pre>
								<button type="button" class="btn ghost sm icon" aria-label={t('common.copy')} onclick={() => copy(g.code ?? '')}><Icon name="copy" size={16} /></button>
							</div>
						{/if}
						<p class="small muted">{g.verified ? t('intg.checked', { date: date(CHECKED) }) : t('intg.unverified')}</p>
					</div>
				</details>
			{/each}
		</div>
	</section>

	<section class="card stack">
		<div class="stack tight">
			<h2>{t('intg.tokens')}</h2>
			<p class="small muted">{t('intg.tokens_intro')}</p>
		</div>
		{#if !aiOn}
			<div class="alert info" role="status">{t('aisc.tokens_off')} <a href="/c/{cid}/settings?tab=ai">{t('aisc.tokens_go')}</a></div>
		{:else}
		<form class="stack" onsubmit={create} novalidate>
			<Field id="tok-name" label={t('intg.name')} bind:value={form.name} hint={t('intg.name_hint')} error={errs.name} maxlength={80} />
			<fieldset class="stack tight" aria-describedby="tok-companies-hint">
				<legend class="label">{t('aisc.companies')}</legend>
				{#each eligible as c (c.id)}
					<label class="check"><input type="checkbox" value={c.id} bind:group={form.companies} /><span>{c.name}</span></label>
				{/each}
				<span id="tok-companies-hint" class="small muted">{t('aisc.companies_hint')}</span>
				{#if errs.company_ids}<span class="err" role="alert">{errs.company_ids === 'ai_disabled' ? t('err.ai_disabled') : t('aisc.pick_one')}</span>{/if}
			</fieldset>
			<fieldset class="stack tight">
				<legend class="label">{t('intg.scope')}</legend>
				{#each SCOPES as s (s)}
					<label class="check scope">
						<input type="radio" name="tok-scope" value={s} bind:group={form.scope} />
						<span class="stack tiny"><span>{t(`intg.scope.${s}`)}</span><span class="small muted">{t(`intg.scope_hint.${s}`)}</span></span>
					</label>
				{/each}
			</fieldset>
			<div class="row end">
				<Field
					id="tok-expires"
					label={t('intg.expires')}
					bind:value={form.expires}
					options={[
						{ value: '30', label: t('intg.days', { n: 30 }) },
						{ value: '90', label: t('intg.days', { n: 90 }) },
						{ value: '365', label: t('intg.days', { n: 365 }) },
						{ value: 'never', label: t('intg.never') }
					]}
				/>
				<button class="btn primary create" type="submit" disabled={busy}><Icon name="key" size={18} />{t('intg.create')}</button>
			</div>
		</form>
		{/if}

		{#if !tokens}
			<div class="skeleton" style="height: 80px"></div>
		{:else if !tokens.length}
			<p class="small muted">{t('intg.none')}</p>
		{:else}
			<ul class="list">
				{#each tokens as tok (tok.id)}
					<li class="row between token">
						<span class="stack tiny grow">
							<span class="row">
								<span class="strong">{tok.name}</span>
								<span class="badge {tok.scope === 'full' ? 'warn' : tok.scope === 'write' ? 'info' : ''}">{t(`intg.scope.${tok.scope}`)}</span>
								<span class="badge">{tok.client ? t('intg.connector') : t('intg.api_token')}</span>
								{#if tok.expired}<span class="badge danger">{t('intg.expired')}</span>{/if}
							</span>
							<span class="small muted">
								{#if !tok.mine}{t('intg.by', { name: tok.user_name })}{' · '}{/if}{t('intg.created_on', { date: date(tok.created_at) })}
								· {tok.last_used_at ? t('intg.last_used', { date: dateTime(tok.last_used_at), ip: tok.last_used_ip ?? '' }) : t('intg.never_used')}
								{#if tok.expires_at && !tok.expired}{' · '}{t('intg.expires_on', { date: date(tok.expires_at) })}{/if}
							</span>
							<span class="small muted">{t('aisc.companies')}: {tok.companies.map(nameOf).join(' · ')}</span>
						</span>
						<button type="button" class="btn sm danger" onclick={() => revoke(tok)}>{t('intg.revoke')}</button>
					</li>
				{/each}
			</ul>
		{/if}
	</section>
	<Messengers {cid} />
</div>

<Modal bind:open={showCreated} title={t('intg.created_title')} onclose={() => (created = null)}>
	<div class="stack">
		<div class="alert warn">{t('intg.created_body')}</div>
		<div class="secret">{created}</div>
		<div class="row end">
			<button type="button" class="btn" onclick={() => copy(created ?? '')}><Icon name="copy" size={18} />{t('common.copy')}</button>
			<button type="button" class="btn primary" onclick={() => (showCreated = false)}>{t('intg.done')}</button>
		</div>
	</div>
</Modal>

<style>
	.url {
		flex-wrap: nowrap;
	}
	.url input {
		flex: 1;
		width: auto;
		min-width: 0;
	}
	.stack.tiny {
		gap: 2px;
	}
	.scope {
		align-items: flex-start;
		padding-block: 6px;
	}
	.scope input {
		margin-block-start: 2px;
	}
	.create {
		align-self: flex-end;
	}
	.row.end :global(.field) {
		min-width: 160px;
	}
	.guides details {
		border-block-end: 1px solid var(--border);
	}
	.guides details:last-child {
		border-block-end: 0;
	}
	.guides summary {
		min-height: var(--tap);
		display: flex;
		align-items: center;
		cursor: pointer;
		font-weight: 500;
	}
	.guides .body {
		padding-block-end: var(--s2);
	}
	.code {
		position: relative;
	}
	.code pre {
		margin: 0;
		padding: 12px 44px 12px 14px;
		border-radius: var(--radius-sm);
		background: var(--surface-2);
		font-family: var(--mono);
		font-size: 0.8rem;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		text-align: left;
	}
	.code button {
		position: absolute;
		top: 6px;
		right: 6px;
	}
	.token {
		padding-block: 12px;
		gap: var(--s2);
	}
</style>
