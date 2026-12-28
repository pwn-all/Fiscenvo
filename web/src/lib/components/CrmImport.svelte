<script lang="ts">
	// CRM → Import: a company's CRM from Salesforce, HubSpot, Zoho CRM, Pipedrive, Dynamics 365, Freshsales,
	// Bitrix24, Kommo or any CSV (docs/CRM-IMPORT.md). Export files are read on this device and only the
	// records are sent; an API connection is read on the server. Stages and owners are matched, a dry run
	// shows what comes over, and one import writes it. Importing again brings only what is new.
	import { onDestroy } from 'svelte';
	import { del, get, post } from '#lib/api.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { t, tc } from '#lib/i18n/index.svelte.ts';
	import { app, errorText, fieldErrors, isAdmin, toast } from '#lib/state.svelte.ts';
	import { stageName } from '#lib/crm.ts';
	import { API_SOURCES, CRM_NAME, CRM_SOURCES, FIELDS, FILE_KINDS, PRESETS, TOO_BIG, bundleDates, counts, crmFile, mapColumns, readFile, toBundle, type CrmFile, type CrmSource, type FileKind, type ImportJob, type ImportOverview, type ImportReport } from '#lib/crmimport.ts';
	import { dateOrder, type DateFormat } from '#lib/importers.ts';
	import DateOrder from './DateOrder.svelte';
	import Field from './Field.svelte';
	import Icon from './Icon.svelte';
	import Modal from './Modal.svelte';
	import Picker from './Picker.svelte';
	import Stepper from './Stepper.svelte';

	let { cid, open = $bindable(false), resume = null, onimported }: { cid: string; open: boolean; resume?: string | null; onimported: () => void } = $props();

	const base = $derived(`/api/companies/${cid}/crm/import`);
	const STEPS = ['crmi.step.source', 'crmi.step.data', 'crmi.step.match', 'crmi.step.import'] as const;
	const COUNTS = ['customers', 'customers_matched', 'contacts', 'deals', 'notes', 'tasks', 'already'] as const;
	const ACTIVITIES = ['note', 'call', 'meeting', 'email', 'task'];
	let step = $state(1);
	let source = $state<CrmSource>('salesforce');
	let namespace = $state('');
	let adopt = $state<boolean>();
	let method = $state<'files' | 'api'>('files');
	let files = $state.raw<CrmFile[]>([]);
	let unreadable = $state<string[]>([]);
	let dateAnswer = $state<DateFormat | ''>('');
	let overview = $state<ImportOverview | null>(null);
	let conn = $state({ token: '', host: '', client_id: '', client_secret: '', sandbox: false });
	let errs = $state<Record<string, string>>({});
	let job = $state<ImportJob | null>(null);
	let report = $state<ImportReport | null>(null);
	let sourceCurrency = $state('');
	const matched = $derived(!!report && (!report.missing_currency || !!sourceCurrency));
	let stages = $state<Record<string, string>>({});
	let owners = $state<Record<string, string>>({});
	let error = $state('');
	let busy = $state(false);
	let timer: ReturnType<typeof setTimeout> | undefined;
	onDestroy(() => clearTimeout(timer));

	const appName = (s: CrmSource) => (s === 'other' ? t('crmi.src.other') : CRM_NAME[s]);
	const name = $derived(appName(source));
	const api = $derived(isAdmin() ? API_SOURCES[source] : undefined);
	const order = $derived(dateOrder(bundleDates(files)));
	const fmt = $derived(order.proven ?? dateAnswer);
	const bundle = $derived(method === 'files' && files.length ? toBundle(files, fmt) : null);
	const found = $derived(bundle ? counts(bundle) : null);
	const tooBig = $derived(!!bundle && JSON.stringify(bundle).length > TOO_BIG);
	const prior = $derived(overview?.unscoped?.[source] ?? 0);
	const ready = $derived((!prior || adopt !== undefined) && (method === 'files' ? !!namespace.trim() && !!found && Object.values(found).some((n) => n > 0) && !tooBig && (!order.sample || !!fmt) : job?.status === 'ready'));

	$effect(() => {
		if (open) void start();
	});

	/** Opens on the connection in progress (back from Salesforce, or a read still running), else afresh. */
	async function start() {
		error = '';
		try {
			overview = await get<ImportOverview>(base);
			const id = resume ?? overview.current?.id;
			const found = id && isAdmin() ? await get<ImportJob>(`${base}/jobs/${id}`).catch(() => null) : null;
			// A read in progress or ready; a failure only right after the Salesforce sign-in that caused it.
			if (found && (['fetching', 'ready'].includes(found.status) || (found.status === 'failed' && found.id === resume && !job))) {
				job = found;
				source = found.source;
				method = 'api';
				step = 2;
				poll();
			}
		} catch (e) {
			error = errorText(e);
		}
	}

	function poll() {
		clearTimeout(timer);
		if (!job || !['fetching', 'connecting'].includes(job.status)) return;
		timer = setTimeout(async () => {
			try {
				job = await get<ImportJob>(`${base}/jobs/${job!.id}`);
				poll();
			} catch (e) {
				error = errorText(e);
			}
		}, 2000);
	}

	function pickSource(s: string) {
		source = s as CrmSource;
		method = 'files';
		namespace = '';
		adopt = undefined;
		dateAnswer = '';
		files = [];
		unreadable = [];
		report = null;
		job = null; // another app's connection; a new one replaces it on the server
		errs = {};
	}

	async function addFiles(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const picked = [...(input.files ?? [])];
		input.value = '';
		report = null;
		for (const f of picked) {
			try {
				const tables = await readFile(f.name, await f.arrayBuffer(), source);
				const read = tables.filter((x) => x.csv.headers.length && x.csv.rows.length).map((x) => crmFile(source, x.name, x.csv));
				if (!read.length) throw new Error('empty');
				files = [...files.filter((x) => !read.some((r) => r.name === x.name)), ...read];
			} catch {
				unreadable = [...unreadable, f.name];
			}
		}
	}

	function setKind(i: number, kind: string) {
		const f = files[i]!;
		const k = kind as FileKind | 'skip';
		const mapped = k === 'skip' ? { mapping: {}, alt: {} } : mapColumns(source, k, f.csv.headers);
		files = files.with(i, { ...f, kind: k, activity: k === 'tasks' ? 'task' : 'note', ...mapped });
		report = null;
	}

	function setFile(i: number, patch: Partial<CrmFile>) {
		files = files.with(i, { ...files[i]!, ...patch });
		report = null;
	}

	async function connect() {
		busy = true;
		errs = {};
		error = '';
		try {
			const started = await post<{ id: string; status: ImportJob['status']; authorize_url: string | null }>(`${base}/connect`, { source, ...conn });
			if (started.authorize_url) {
				// Salesforce sends the browser back to /crm/import/callback, which returns here.
				sessionStorage.setItem('crm_import_return', JSON.stringify({ cid, id: started.id }));
				open = false; // no question about unsaved work on the way to the other app
				location.assign(started.authorize_url);
				return;
			}
			job = { id: started.id, source, status: started.status, error: null, counts: null, result: null };
			conn = { token: '', host: conn.host, client_id: '', client_secret: '', sandbox: conn.sandbox };
			poll();
		} catch (e) {
			errs = fieldErrors(e);
			if (!Object.keys(errs).length) error = errorText(e);
		} finally {
			busy = false;
		}
	}

	async function startOver() {
		clearTimeout(timer);
		if (job) await del(`${base}/jobs/${job.id}`).catch(() => {});
		job = null;
		report = null;
		files = [];
		unreadable = [];
		namespace = '';
		adopt = undefined;
		step = 1;
	}

	function body(dry_run: boolean) {
		const data = method === 'api' && job ? { job: job.id } : { source, namespace: namespace.trim(), bundle };
		return { ...data, adopt_legacy: prior ? adopt : undefined, stages, owners, source_currency: sourceCurrency, dry_run };
	}

	async function check() {
		busy = true;
		error = '';
		try {
			const r = await post<{ report: ImportReport }>(base, body(true));
			report = r.report;
			stages = Object.fromEntries(report.stages.map((s) => [s.source, s.target]));
			owners = Object.fromEntries(report.owners.map((o) => [o.source, o.target ?? app.me?.user.id ?? '']));
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = false;
		}
	}

	async function run() {
		if (!(await ask({ title: t('crmi.confirm_title'), body: t('crmi.confirm_body'), confirm: t('crmi.import') }))) return;
		busy = true;
		error = '';
		try {
			await post(base, body(false));
			toast(t('crmi.done'));
			job = null;
			report = null;
			files = [];
			namespace = '';
			adopt = undefined;
			step = 1;
			open = false;
			onimported();
		} catch (e) {
			error = errorText(e);
		} finally {
			busy = false;
		}
	}

	function go(n: number) {
		if (busy || n > step + 1 || (n > 2 && !ready) || (n === 4 && !matched)) return;
		if (n === 3 && step < 3) {
			sourceCurrency = '';
			report = null;
		}
		step = n;
		if (n >= 3) void check();
	}

	const kindOptions = $derived([...FILE_KINDS, 'skip'].map((k) => ({ value: k, label: tc('crmi.kind', k) })));
	const activityOptions = $derived(ACTIVITIES.map((a) => ({ value: a, label: tc('crmi.act', a) })));
	const columnOptions = (headers: string[]) => [{ value: -1, label: t('crmi.not_mapped') }, ...headers.map((h, i) => ({ value: i, label: h || `#${i + 1}` }))];
	const sourceOptions = $derived(
		CRM_SOURCES.map((s) => ({
			value: s,
			label: appName(s),
			hint: t(API_SOURCES[s] === 'oauth' ? 'crmi.hint.oauth' : API_SOURCES[s] ? 'crmi.hint.api' : 'crmi.hint.files'),
			badge: overview?.imported[s] ? t('crmi.imported_n', { n: overview.imported[s] }) : undefined
		}))
	);
	const pipelineOptions = $derived((report?.pipeline ?? []).map((s) => ({ value: s.id, label: stageName(s) })));
	const memberOptions = $derived((report?.members ?? []).map((m) => ({ value: m.id, label: m.email ? `${m.name} · ${m.email}` : m.name })));
	const hostField = $derived(source === 'pipedrive' || source === 'freshsales' || source === 'kommo');
</script>

<Modal bind:open title={t('crmi.title')} wide>
	<div class="stack">
		<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step, disabled: busy || i + 1 > step + 1 || (i >= 2 && !ready) || (i === 3 && !matched) }))} current={step} onpick={go} />
		{#if error}<div class="alert danger" role="alert" dir="auto">{error}</div>{/if}

		{#if step === 1}
			<Picker id="crmi-source" label={t('crmi.source')} value={source} options={sourceOptions} onchange={pickSource} />
			<fieldset class="stack tight">
				<legend class="label">{t('crmi.how')}</legend>
				<div class="methods">
					<label class="check method">
						<input type="radio" name="crmi-method" value="files" bind:group={method} />
						<span class="stack tight"><span><Icon name="upload" size={16} /> {t('crmi.method.files')}</span><span class="small muted">{t('crmi.method.files_hint')}</span></span>
					</label>
					{#if api}
						<label class="check method">
							<input type="radio" name="crmi-method" value="api" bind:group={method} />
							<span class="stack tight">
								<span><Icon name="key" size={16} /> {t(api === 'oauth' ? 'crmi.method.oauth' : 'crmi.method.api')}</span>
								<span class="small muted">{t(api === 'oauth' ? 'crmi.method.oauth_hint' : 'crmi.method.api_hint', { app: name })}</span>
							</span>
						</label>
					{/if}
				</div>
				{#if API_SOURCES[source] && !isAdmin()}<p class="small muted">{t('crmi.admin_only')}</p>{/if}
			</fieldset>
		{:else if step === 2 && method === 'files'}
			<Field id="crmi-namespace" label={t('crmi.namespace')} hint={t('crmi.namespace_hint')} bind:value={namespace} maxlength={200} oninput={() => { report = null; adopt = undefined; }} />
			<p class="small muted">{t(`crmi.where.${source}`)}</p>
			<div class="row">
				<label class="btn">
					<Icon name="upload" size={18} />{t('crmi.pick')}
					<input class="sr-only" type="file" multiple accept=".csv,.tsv,.txt,.xlsx,.xls,.zip,text/csv,application/zip,application/vnd.openxmlformats-officedocument.spreadsheetml.sheet,application/vnd.ms-excel" onchange={addFiles} />
				</label>
				<span class="small muted">{t('crmi.formats')}</span>
			</div>
			{#each unreadable as u (u)}<p class="err" role="alert">{t('crmi.bad_file', { name: u })}</p>{/each}
			{#if files.length}
				<ul class="stack tight plain">
					{#each files as f, i (f.name)}
						<li class="card file stack tight">
							<div class="row between">
								<span class="strong name" dir="auto">{f.name}</span>
								<span class="row">
									<span class="small muted">{t('crmi.rows', { n: f.csv.rows.length })}</span>
									<button type="button" class="btn ghost icon" aria-label={t('crmi.remove', { name: f.name })} onclick={() => ((files = files.filter((_, n) => n !== i)), (report = null))}><Icon name="trash" size={18} /></button>
								</span>
							</div>
							<div class="grid c2">
								<Picker id="crmi-kind-{i}" label={t('crmi.kind')} value={f.kind} options={kindOptions} onchange={(v) => setKind(i, v)} />
								{#if f.kind === 'notes' || f.kind === 'tasks'}
									<Picker id="crmi-act-{i}" label={t('crmi.activity')} value={f.activity} options={activityOptions} onchange={(v) => setFile(i, { activity: v })} />
								{/if}
							</div>
							{#if f.kind === 'skip'}
								<p class="small muted">{t('crmi.unknown_file')}</p>
							{:else}
								<details>
									<summary class="small">{t('crmi.columns')}</summary>
									<div class="columns">
										{#each FIELDS[f.kind] as field (field)}
											<label class="stack tight">
												<span class="small">{tc('crmi.f', field)}</span>
												<select value={f.mapping[field] ?? -1} onchange={(e) => setFile(i, { mapping: { ...f.mapping, [field]: Number(e.currentTarget.value) } })}>
													{#each columnOptions(f.csv.headers) as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
												</select>
											</label>
										{/each}
									</div>
								</details>
							{/if}
						</li>
					{/each}
				</ul>
				<div class="grid c2">
					<DateOrder id="crmi-date" {order} bind:value={dateAnswer} app={name} usual={source === 'other' ? undefined : PRESETS[source].date} oninput={() => (report = null)} />
				</div>
				{#if found}
					<p class="small"><strong>{t('crmi.found')}:</strong> {FILE_KINDS.filter((k) => found[k]).map((k) => `${tc('crmi.kind', k)} ${found[k]}`).join(' · ')}</p>
				{/if}
				{#if tooBig}<div class="alert warn" role="status">{t('crmi.too_big')}</div>{/if}
			{/if}
		{:else if step === 2}
			{#if !job || job.status === 'failed'}
				{#if job?.status === 'failed'}<div class="alert danger" role="alert" dir="auto">{t('crmi.failed', { error: job.error ?? '' })}</div>{/if}
				<p class="small muted">{tc('crmi.api', source)}</p>
				<form class="stack" onsubmit={(e) => (e.preventDefault(), connect())}>
					{#if source === 'salesforce'}
						<div class="callback stack tight">
							<span class="small">{t('crmi.callback_url')}</span>
							<code dir="ltr">{overview?.redirect_uri}</code>
						</div>
						<div class="grid c2">
							<Field id="crmi-client-id" label={t('crmi.client_id')} bind:value={conn.client_id} autocomplete="off" dir="ltr" error={errs.client_id} />
							<Field id="crmi-client-secret" label={t('crmi.client_secret')} type="password" bind:value={conn.client_secret} autocomplete="off" dir="ltr" error={errs.client_secret} />
							<Field id="crmi-domain" field="host" label={t('crmi.my_domain')} bind:value={conn.host} hint={t('crmi.my_domain_hint')} dir="ltr" error={errs.host} optional />
						</div>
						<label class="check"><input type="checkbox" bind:checked={conn.sandbox} /><span>{t('crmi.sandbox')}</span></label>
					{:else if source === 'bitrix24'}
						<Field id="crmi-token" label={t('crmi.webhook')} type="password" bind:value={conn.token} placeholder="https://…bitrix24.com/rest/1/…/" autocomplete="off" dir="ltr" error={errs.token} />
					{:else}
						<div class="grid c2">
							{#if hostField}
								<Field id="crmi-host" label={tc('crmi.host', source)} bind:value={conn.host} hint={tc('crmi.host_hint', source)} dir="ltr" error={errs.host} />
							{/if}
							<Field id="crmi-token" label={tc('crmi.token', source)} type="password" bind:value={conn.token} autocomplete="off" dir="ltr" error={errs.token} />
						</div>
					{/if}
					<p class="small muted"><Icon name="lock" size={14} /> {t('crmi.secret_note')}</p>
					<div class="row end"><button class="btn primary" type="submit" disabled={busy}><Icon name="globe" size={18} />{t('crmi.connect')}</button></div>
				</form>
			{:else if job.status === 'ready' && job.counts}
				<div class="alert ok" role="status"><Icon name="check" size={18} />{t('crmi.read', { app: appName(job.source) })}</div>
				<p class="small">{(['accounts', 'contacts', 'deals', 'notes', 'tasks'] as const).map((k) => `${tc('crmi.kind', k)} ${job!.counts![k] ?? 0}`).join(' · ')}</p>
				<button type="button" class="btn ghost sm" onclick={startOver}>{t('crmi.start_over')}</button>
			{:else}
				<div class="alert" role="status"><span class="spinner" aria-hidden="true"></span>{t('crmi.fetching', { app: appName(job.source) })}</div>
				<button type="button" class="btn ghost sm" onclick={startOver}>{t('crmi.start_over')}</button>
			{/if}
		{:else if !report}
			<div class="stack">{#each [1, 2] as n (n)}<div class="skeleton" style="height: 120px"></div>{/each}</div>
		{:else if step === 3}
			{#if report.missing_currency}
				<section class="stack tight">
					<Field id="crmi-currency" label={t('crmi.currency')} bind:value={sourceCurrency} placeholder="—" options={report.currencies.map((c) => ({ value: c, label: c }))} />
					<p class="small muted" dir="auto">{t('crmi.currency_hint', { n: report.missing_currency })}</p>
				</section>
			{/if}
			<section class="stack tight">
				<h3>{t('crmi.stages')}</h3>
				{#if report.stages.length}
					<p class="small muted">{t('crmi.stages_hint', { app: name })}</p>
					<div class="table-wrap">
						<table class="table">
							<thead><tr><th>{t('crmi.col.their_stage', { app: name })}</th><th class="num">{t('crmi.col.deals')}</th><th>{t('crmi.col.here')}</th></tr></thead>
							<tbody>
								{#each report.stages as s (s.source)}
									<tr>
										<td dir="auto">{s.source || '—'}</td>
										<td class="num">{s.deals}</td>
										<td>
											<select aria-label={t('crmi.col.here')} bind:value={stages[s.source]}>
												{#each pipelineOptions as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
											</select>
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{:else}
					<p class="small muted">{t('crmi.no_stages')}</p>
				{/if}
			</section>
			<section class="stack tight">
				<h3>{t('crmi.owners')}</h3>
				{#if report.owners.length}
					<p class="small muted">{t('crmi.owners_hint')}</p>
					<div class="table-wrap">
						<table class="table">
							<thead><tr><th>{t('crmi.col.their_stage', { app: name })}</th><th class="num">{t('crmi.col.records')}</th><th>{t('crmi.col.here')}</th></tr></thead>
							<tbody>
								{#each report.owners as o (o.source)}
									<tr>
										<td dir="auto">{o.label}</td>
										<td class="num">{o.records}</td>
										<td>
											<select aria-label={t('crmi.col.here')} bind:value={owners[o.source]}>
												{#each memberOptions as m (m.value)}<option value={m.value}>{m.label}</option>{/each}
											</select>
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{:else}
					<p class="small muted">{t('crmi.no_owners')}</p>
				{/if}
			</section>
		{:else}
			<h3>{t('crmi.will')}</h3>
			{#if report.missing_currency}
				<p dir="auto">{t('crmi.currency_review', { n: report.missing_currency, currency: sourceCurrency })}</p>
			{/if}
			<dl class="counts">
				{#each COUNTS as k (k)}
					<div><dt>{t(`crmi.count.${k}`)}</dt><dd>{report.counts[k]}</dd></div>
				{/each}
			</dl>
			{#if report.problems.length}
				<div class="alert warn" role="status">
					<strong>{t('crmi.problems')}</strong>
					<ul>{#each report.problems as p (p.code)}<li>{tc('crmi.problem', p.code)} ({p.count})</li>{/each}</ul>
				</div>
			{/if}
		{/if}

		{#if step === 2 && prior && (method === 'files' || job?.status === 'ready')}
			<fieldset class="stack tight">
				<legend class="label">{t('crmi.legacy')}</legend>
				<label class="check"><input type="radio" name="crmi-prior" value={true} bind:group={adopt} onchange={() => (report = null)} /><span>{t('crmi.legacy_link')}</span></label>
				<label class="check"><input type="radio" name="crmi-prior" value={false} bind:group={adopt} onchange={() => (report = null)} /><span>{t('crmi.legacy_separate')}</span></label>
			</fieldset>
		{/if}
		<div class="row between">
			{#if step > 1}<button type="button" class="btn ghost" onclick={() => (step -= 1)} disabled={busy}>{t('common.back')}</button>{:else}<span></span>{/if}
			{#if step < 4}
				<button type="button" class="btn primary" disabled={busy || (step === 2 && !ready) || (step === 3 && !matched)} onclick={() => go(step + 1)}>{t('common.next')}</button>
			{:else}
				<span class="row">
					<button type="button" class="btn" disabled={busy} onclick={check}><Icon name="refresh" size={18} />{t('crmi.check')}</button>
					<button type="button" class="btn primary" disabled={busy || !matched} onclick={run}><Icon name="database" size={18} />{t('crmi.import')}</button>
				</span>
			{/if}
		</div>
	</div>
</Modal>

<style>
	label.btn {
		cursor: pointer;
	}
	.plain {
		list-style: none;
		margin: 0;
		padding: 0;
	}
	fieldset {
		border: 0;
		padding: 0;
		margin: 0;
	}
	.methods {
		display: grid;
		gap: 8px;
		grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
	}
	.method {
		padding: 10px 12px;
		border-radius: 12px;
		background: var(--surface-2);
		align-items: flex-start;
	}
	.file {
		padding: 12px;
	}
	.name {
		overflow-wrap: anywhere;
	}
	.columns {
		display: grid;
		gap: 8px 12px;
		grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
		margin-block-start: 8px;
	}
	.columns select,
	td select {
		width: 100%;
		min-width: 9rem;
	}
	.callback code {
		overflow-wrap: anywhere;
		padding: 6px 8px;
		border-radius: 8px;
		background: var(--surface-2);
	}
	.counts {
		display: grid;
		gap: 6px 16px;
		grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
		margin: 0;
	}
	.counts div {
		display: flex;
		justify-content: space-between;
		gap: 8px;
	}
	.counts dd {
		margin: 0;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
	}
	.num {
		text-align: end;
		font-variant-numeric: tabular-nums;
	}
	.spinner {
		display: inline-block;
		width: 14px;
		height: 14px;
		margin-inline-end: 8px;
		border: 2px solid currentColor;
		border-inline-end-color: transparent;
		border-radius: 50%;
		animation: spin 0.8s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
</style>
