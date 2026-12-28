<script lang="ts">
	// One automation rule, step by step: when (record and event), conditions, actions, and a dry run on a
	// record, with its run log (docs/CUSTOMIZATION.md). The server checks everything again, including that
	// the person saving reaches what the rule reads and changes.
	import { untrack } from 'svelte';
	import { del, get, post, put } from '#lib/api.ts';
	import { changedMeanwhile } from '#lib/changed.ts';
	import { ask } from '#lib/dialog.svelte.ts';
	import { fieldErrors, toast, toastError } from '#lib/state.svelte.ts';
	import { i18n, t, tc } from '#lib/i18n/index.svelte.ts';
	import { dateTime } from '#lib/format.ts';
	import { unclearAmount } from '#lib/calc.ts';
	import { stageName } from '#lib/crm.ts';
	import { weekdayName } from '#lib/reports.ts';
	import type { Member } from '#lib/types.ts';
	import {
		ACTIONS,
		DAYS,
		EVENTS,
		OBJECTS,
		OPS,
		RECORD_OF,
		RULE_FIELDS,
		WITH_CUSTOMER,
		emptyRule,
		fieldsOf,
		labelOf,
		linkOptions,
		recordHref,
		type Action,
		type Cond,
		type FieldDef,
		type ObjectKey,
		type Rule,
		type RuleDef,
		type TestResult
	} from '#lib/custom.ts';
	import Field from './Field.svelte';
	import Picker from './Picker.svelte';
	import Stepper from './Stepper.svelte';
	import Icon from './Icon.svelte';

	let {
		cid,
		rule,
		fields,
		members,
		endpoints,
		stages,
		onsaved,
		ondeleted
	}: {
		cid: string;
		rule: Rule | null;
		fields: FieldDef[];
		members: Member[];
		endpoints: { id: string; url: string; description: string }[];
		stages: { id: string; name: string }[];
		onsaved: (r: Rule) => void;
		ondeleted: () => void;
	} = $props();

	const STEPS = ['rl.step.when', 'rl.step.if', 'rl.step.then', 'rl.step.test'] as const;
	const stepOf = (key: string) => (key.startsWith('conditions') ? 2 : key.startsWith('actions') ? 3 : 1);

	function initial(): RuleDef {
		if (!rule) return emptyRule();
		const { id: _i, saved_by: _s, saved_by_name: _n, next_run: _r, runs: _l, updated_at: _u, ...def } = $state.snapshot(rule) as Rule;
		return def;
	}
	let form = $state<RuleDef>(untrack(initial));
	let version = untrack(() => rule?.updated_at);
	async function reload() {
		rule = await get<Rule>(`/api/companies/${cid}/automation-rules/${rule!.id}`);
		[form, version] = [initial(), rule.updated_at];
		loadRecords();
	}
	let step = $state(1);
	let errs = $state<Record<string, string>>({});
	let busy = $state(false);
	let records = $state<{ value: string; label: string }[]>([]);
	let sample = $state('');
	let result = $state<TestResult | null>(null);

	const custom = $derived(fieldsOf(fields, RECORD_OF[form.object]));
	const fieldName = (path: string) => {
		const f = path.startsWith('cf.') ? custom.find((x) => x.key === path.slice(3)) : null;
		return f ? labelOf(f, i18n.locale) : tc('rl.f', path);
	};
	const objectOpts = $derived(OBJECTS.map((o) => ({ value: o, label: tc('rl.obj', o) })));
	const eventOpts = $derived(EVENTS[form.object].map((e) => ({ value: e, label: tc('rl.ev', e), hint: ['daily', 'weekly'].includes(e) ? t('rl.ev_hint.daily') : undefined })));
	const condFields = $derived([...RULE_FIELDS[form.object].map((p) => ({ value: p, label: tc('rl.f', p) })), ...custom.map((f) => ({ value: `cf.${f.key}`, label: labelOf(f, i18n.locale) }))]);
	const opOpts = $derived(OPS.map((o) => ({ value: o, label: tc('rl.op', o) })));
	const actionOpts = $derived(
		ACTIONS.filter((a) => {
			if (a === 'add_tag') return custom.some((f) => f.type === 'multi_choice');
			if (a === 'assign_owner') return form.object === 'deal' || custom.some((f) => f.type === 'link' && f.link === 'member');
			if (a === 'set_field') return form.object === 'deal' || custom.length > 0;
			if (a === 'webhook') return endpoints.length > 0;
			return true;
		}).map((a) => ({ value: a, label: tc('rl.act', a) }))
	);
	const memberOpts = $derived(members.map((m) => ({ value: m.user_id, label: m.name })));
	const weekdayOpts = $derived([1, 2, 3, 4, 5, 6, 7].map((n) => ({ value: n, label: weekdayName(n) })));

	// Switching the record starts the event and the conditions afresh: fields differ per record.
	function setObject(o: string) {
		form.object = o as ObjectKey;
		form.event = EVENTS[form.object][0];
		form.conditions = [];
		result = null;
		sample = '';
		loadRecords();
	}
	async function loadRecords() {
		records = await linkOptions(cid, form.object).catch(() => []);
	}
	$effect(() => {
		untrack(loadRecords);
	});

	function newAction(kind: Action['kind']): Action {
		const base: Action = { kind, members: [] };
		if (kind === 'email') return { ...base, to: WITH_CUSTOMER.includes(form.object) ? 'customer' : 'members', subject: '', text: '' };
		if (kind === 'task') return { ...base, text: '', days: 1 };
		if (kind === 'add_tag') return { ...base, field: custom.find((f) => f.type === 'multi_choice')?.key ?? '', value: '' };
		if (kind === 'assign_owner') return { ...base, field: form.object === 'deal' ? null : (custom.find((f) => f.type === 'link' && f.link === 'member')?.key ?? ''), member: '' };
		if (kind === 'set_field') return { ...base, field: form.object === 'deal' && !custom.length ? 'stage' : (custom[0]?.key ?? 'stage'), value: '' };
		if (kind === 'webhook') return { ...base, endpoint: endpoints[0]?.id ?? '' };
		return { ...base, text: '' };
	}
	const toggle = (list: string[], v: string) => (list.includes(v) ? list.filter((x) => x !== v) : [...list, v]);
	const err = (prefix: string) => errs[prefix];
	const fieldOf = (key: string | null | undefined) => custom.find((f) => f.key === key);

	const isNumber = (c: Cond) => /^(totals\.|days_|price$|value$)/.test(c.field) || (c.field.startsWith('cf.') && fieldOf(c.field.slice(3))?.type === 'number');

	function body(): RuleDef {
		const def = $state.snapshot(form) as RuleDef;
		const range = DAYS[def.event];
		def.days = range ? (def.days === null || def.days === undefined || String(def.days) === '' ? range[0] : Number(def.days)) : null;
		def.weekday = def.event === 'weekly' ? Number(def.weekday) || 1 : null;
		def.field = def.event === 'field_changed' ? def.field || null : null;
		for (const a of def.actions) {
			if (a.kind === 'task') a.days = Number(a.days) || 0;
			if (a.member === '') a.member = null;
			const f = fieldOf(a.field);
			if (a.kind === 'set_field' && f?.type === 'yes_no') a.value = a.value === true || a.value === 'yes';
			if (a.kind === 'set_field' && a.value === '') a.value = null;
		}
		return def;
	}

	async function save() {
		// The server compares what is no number as text: one that could be two is refused here.
		errs = Object.fromEntries(form.conditions.flatMap((c, i) => (isNumber(c) && unclearAmount(c.value ?? '') ? [[`conditions.${i}.value`, 'invalid_decimal']] : [])));
		if (Object.keys(errs).length) return void (step = 2);
		busy = true;
		try {
			const saved = rule ? await put<Rule>(`/api/companies/${cid}/automation-rules/${rule.id}`, { ...body(), updated_at: version }) : await post<Rule>(`/api/companies/${cid}/automation-rules`, body());
			toast(t('rl.saved'));
			version = saved.updated_at;
			onsaved(saved);
		} catch (e) {
			if (rule && (await changedMeanwhile(e, reload))) return;
			errs = fieldErrors(e);
			const first = Object.keys(errs)[0];
			if (first) step = stepOf(first);
			else toastError(e);
		} finally {
			busy = false;
		}
	}
	async function test() {
		if (!sample) return;
		busy = true;
		try {
			result = await post<TestResult>(`/api/companies/${cid}/automation-rules/test`, { rule: body(), record_id: sample });
		} catch (e) {
			errs = fieldErrors(e);
			const first = Object.keys(errs)[0];
			if (first && first !== 'record_id') step = stepOf(first);
			toastError(e);
		} finally {
			busy = false;
		}
	}
	async function remove() {
		if (!rule || !(await ask({ title: t('rl.delete'), body: t('rl.delete_confirm', { name: rule.name }), confirm: t('common.delete'), danger: true }))) return;
		try {
			await del(`/api/companies/${cid}/automation-rules/${rule.id}`);
			toast(t('rl.deleted'));
			ondeleted();
		} catch (e) {
			toastError(e);
		}
	}
	const show = (v: unknown) => (v === null || v === undefined || v === '' ? '—' : Array.isArray(v) ? v.join(', ') : String(v));
</script>

<div class="stack loose">
	<Field id="rl-name-{rule?.id ?? 'new'}" label={t('rl.name')} bind:value={form.name} maxlength={100} error={errs.name} />
	<Stepper steps={STEPS.map((k, i) => ({ label: t(k), done: i + 1 < step }))} current={step} onpick={(n) => (step = n)} />

	<form
		class="stack"
		novalidate
		onsubmit={(e) => {
			e.preventDefault();
			if (step < STEPS.length) step++;
			else save();
		}}
	>
		{#if step === 1}
			<div class="grid c2">
				<Picker id="rl-object-{rule?.id ?? 'new'}" label={t('rl.object')} value={form.object} options={objectOpts} onchange={setObject} error={errs.object} />
				<Picker id="rl-event-{rule?.id ?? 'new'}" label={t('rl.event')} bind:value={form.event} options={eventOpts} error={errs.event} />
				{#if form.event === 'field_changed'}
					<Field id="rl-field-{rule?.id ?? 'new'}" label={t('rl.field')} bind:value={form.field} options={[{ value: '', label: t('rl.any_field') }, ...custom.map((f) => ({ value: f.key, label: labelOf(f, i18n.locale) }))]} error={errs.field} />
				{:else if DAYS[form.event]}
					<Field id="rl-days-{rule?.id ?? 'new'}" label={t(form.event === 'invoice_due' ? 'rl.days_before' : 'rl.days')} type="number" min={String(DAYS[form.event]![0])} max={String(DAYS[form.event]![1])} bind:value={form.days} error={errs.days} />
				{:else if form.event === 'weekly'}
					<Field id="rl-weekday-{rule?.id ?? 'new'}" label={t('rl.weekday')} bind:value={form.weekday} options={weekdayOpts} error={errs.weekday} />
				{/if}
			</div>
			<label class="check"><input type="checkbox" bind:checked={form.active} /><span>{t('rl.active')}</span></label>
		{:else if step === 2}
			{#if !form.conditions.length}<p class="small muted">{t('rl.cond.none')}</p>{/if}
			{#each form.conditions as c, i (i)}
				<div class="cond">
					<Field id="rl-c{i}-field" label={t('rl.field')} bind:value={c.field} options={condFields} error={err(`conditions.${i}.field`)} />
					<Field id="rl-c{i}-op" label=" " bind:value={c.op} options={opOpts} error={err(`conditions.${i}.op`)} />
					{#if c.op !== 'empty' && c.op !== 'not_empty'}
						{@const f = c.field.startsWith('cf.') ? fieldOf(c.field.slice(3)) : undefined}
						{#if f && (f.type === 'choice' || f.type === 'multi_choice')}
							<Field id="rl-c{i}-value" label={t('rl.cond.value')} bind:value={c.value} options={[{ value: '', label: '—' }, ...f.options.map((o) => ({ value: o, label: o }))]} error={err(`conditions.${i}.value`)} />
						{:else if c.field === 'stage' && stages.length}
							<Field id="rl-c{i}-value" label={t('rl.cond.value')} bind:value={c.value} options={[{ value: '', label: '—' }, ...stages.map((s) => ({ value: s.id, label: stageName(s) }))]} error={err(`conditions.${i}.value`)} />
						{:else}
							<Field id="rl-c{i}-value" label={t('rl.cond.value')} bind:value={c.value} inputmode={isNumber(c) ? 'decimal' : undefined} dir="auto" error={err(`conditions.${i}.value`)} />
						{/if}
					{:else}
						<span></span>
					{/if}
					<button type="button" class="btn ghost icon" aria-label={t('common.delete')} onclick={() => form.conditions.splice(i, 1)}><Icon name="trash" size={18} /></button>
				</div>
			{/each}
			{#if form.conditions.length < 10}
				<div><button type="button" class="btn" onclick={() => form.conditions.push({ field: condFields[0]?.value ?? 'status', op: 'eq', value: '' })}><Icon name="plus" size={18} />{t('rl.cond.add')}</button></div>
			{/if}
		{:else if step === 3}
			{#if err('actions')}<span class="err" role="alert">{tc('v', err('actions'))}</span>{/if}
			{#each form.actions as a, i (i)}
				{@const p = `actions.${i}.`}
				<section class="action stack">
					<div class="row between">
						<Picker id="rl-a{i}-kind" label={`${i + 1}.`} value={a.kind} options={actionOpts} onchange={(k) => (form.actions[i] = newAction(k as Action['kind']))} error={err(`${p}kind`)} />
						<button type="button" class="btn ghost icon" aria-label={t('rl.act.remove')} onclick={() => form.actions.splice(i, 1)}><Icon name="trash" size={18} /></button>
					</div>
					{#if a.kind === 'email'}
						<Field id="rl-a{i}-to" label={t('rl.to')} bind:value={a.to} options={[...(WITH_CUSTOMER.includes(form.object) ? [{ value: 'customer', label: t('rl.to.customer') }] : []), { value: 'members', label: t('rl.to.members') }]} error={err(`${p}to`)} />
					{/if}
					{#if a.kind === 'notify' || (a.kind === 'email' && a.to === 'members')}
						<fieldset class="stack tight">
							<legend class="label">{t('rl.members')}</legend>
							<div class="choices">
								{#each members as m (m.user_id)}
									<label class="check"><input type="checkbox" checked={a.members.includes(m.user_id)} onchange={() => (a.members = toggle(a.members, m.user_id))} /><span dir="auto">{m.name}</span></label>
								{/each}
							</div>
							{#if err(`${p}members`)}<span class="err" role="alert">{tc('v', err(`${p}members`))}</span>{:else}<span class="hint">{t('rl.members_hint')}</span>{/if}
						</fieldset>
					{/if}
					{#if a.kind === 'email'}
						<Field id="rl-a{i}-subject" label={t('rl.subject')} bind:value={a.subject} maxlength={200} dir="auto" error={err(`${p}subject`)} />
						<Field id="rl-a{i}-text" type="textarea" rows={4} label={t('rl.body')} bind:value={a.text} dir="auto" hint={`${t('rl.placeholders')} ${t('rl.email_hint')}`} error={err(`${p}text`)} />
					{:else if a.kind === 'notify'}
						<Field id="rl-a{i}-text" label={t('rl.notice')} bind:value={a.text} maxlength={500} dir="auto" hint={t('rl.placeholders')} error={err(`${p}text`)} />
					{:else if a.kind === 'task'}
						<Field id="rl-a{i}-text" label={t('rl.task_title')} bind:value={a.text} maxlength={300} dir="auto" hint={t('rl.placeholders')} error={err(`${p}text`)} />
						<div class="grid c2">
							<Field id="rl-a{i}-member" label={t('rl.assignee')} bind:value={a.member} options={[{ value: '', label: t('rl.assignee_default') }, ...memberOpts]} hint={t('rl.members_hint')} error={err(`${p}member`)} />
							<Field id="rl-a{i}-days" label={t('rl.due_in')} type="number" min="0" max="365" bind:value={a.days} error={err(`${p}days`)} />
						</div>
					{:else if a.kind === 'set_field'}
						{@const f = fieldOf(a.field)}
						<div class="grid c2">
							<Field id="rl-a{i}-field" label={t('rl.field')} bind:value={a.field} options={[...(form.object === 'deal' ? [{ value: 'stage', label: t('rl.stage_field') }] : []), ...custom.map((x) => ({ value: x.key, label: labelOf(x, i18n.locale) }))]} error={err(`${p}field`)} />
							{#if a.field === 'stage'}
								<Field id="rl-a{i}-value" label={t('rl.set_value')} bind:value={a.value} options={stages.map((s) => ({ value: s.id, label: stageName(s) }))} />
							{:else if f && (f.type === 'choice')}
								<Field id="rl-a{i}-value" label={t('rl.set_value')} bind:value={a.value} options={[{ value: '', label: '—' }, ...f.options.map((o) => ({ value: o, label: o }))]} />
							{:else if f?.type === 'yes_no'}
								<Field id="rl-a{i}-value" label={t('rl.set_value')} bind:value={a.value} options={[{ value: 'yes', label: t('cf.yes') }, { value: 'no', label: t('cf.no') }]} />
							{:else}
								<Field id="rl-a{i}-value" label={t('rl.set_value')} bind:value={a.value} type={f?.type === 'date' ? 'date' : 'text'} inputmode={f?.type === 'number' ? 'decimal' : undefined} dir="auto" optional />
							{/if}
						</div>
					{:else if a.kind === 'add_tag'}
						{@const f = fieldOf(a.field)}
						<div class="grid c2">
							<Field id="rl-a{i}-field" label={t('rl.tag_field')} bind:value={a.field} options={custom.filter((x) => x.type === 'multi_choice').map((x) => ({ value: x.key, label: labelOf(x, i18n.locale) }))} hint={t('rl.tag_field_hint')} error={err(`${p}field`)} />
							<Field id="rl-a{i}-value" label={t('rl.tag')} bind:value={a.value} options={[{ value: '', label: '—' }, ...(f?.options ?? []).map((o) => ({ value: o, label: o }))]} />
						</div>
					{:else if a.kind === 'assign_owner'}
						<div class="grid c2">
							{#if form.object !== 'deal'}
								<Field id="rl-a{i}-field" label={t('rl.owner_field')} bind:value={a.field} options={custom.filter((x) => x.type === 'link' && x.link === 'member').map((x) => ({ value: x.key, label: labelOf(x, i18n.locale) }))} hint={t('rl.owner_field_hint')} error={err(`${p}field`)} />
							{/if}
							<Field id="rl-a{i}-member" label={t('rl.owner')} bind:value={a.member} options={[{ value: '', label: '—' }, ...memberOpts]} error={err(`${p}member`)} />
						</div>
					{:else if a.kind === 'webhook'}
						<Field id="rl-a{i}-endpoint" label={t('rl.endpoint')} bind:value={a.endpoint} options={endpoints.map((e) => ({ value: e.id, label: e.description || e.url }))} hint={t('rl.webhook_hint')} error={err(`${p}endpoint`)} />
					{/if}
				</section>
			{/each}
			{#if form.actions.length < 10}
				<div><button type="button" class="btn" onclick={() => form.actions.push(newAction('notify'))}><Icon name="plus" size={18} />{t('rl.act.add')}</button></div>
			{/if}
			{#if !endpoints.length}<p class="small muted">{t('rl.no_endpoints')}</p>{/if}
		{:else}
			<section class="stack tight">
				<p class="small muted">{t('rl.test_hint')}</p>
				<div class="row test">
					<div class="grow"><Field id="rl-sample-{rule?.id ?? 'new'}" label={t('rl.test_record')} bind:value={sample} options={[{ value: '', label: '—' }, ...records]} error={err('record_id')} /></div>
					<button type="button" class="btn" onclick={test} disabled={!sample || busy}><Icon name="check" size={18} />{t('rl.test_run')}</button>
				</div>
				{#if result}
					<div class="alert {result.matched ? 'ok' : 'info'}" role="status">{result.matched ? t('rl.test_yes') : result.trigger ? t('rl.test_no') : t('rl.test_trigger_no')}</div>
					{#if result.conditions.length}
						<ul class="plain">
							{#each result.conditions as c, i (i)}
								<li class="row"><span class="badge {c.ok ? 'ok' : 'danger'}"><Icon name={c.ok ? 'check' : 'x'} size={14} /></span><span>{fieldName(c.field)} {tc('rl.op', c.op)} {show(c.value)}</span><span class="small muted">{t('rl.found', { value: show(c.actual) })}</span></li>
							{/each}
						</ul>
					{/if}
					<ul class="plain">
						{#each result.actions as a, i (i)}
							<li class="stack tight">
								<strong>{i + 1}. {tc('rl.act', a.kind)}{#if a.recipients}{' · '}{t('rl.test_recipients', { n: a.recipients })}{/if}</strong>
								{#if a.subject}<span dir="auto">{a.subject}</span>{/if}
								{#if a.text}<span class="small muted pre" dir="auto">{a.text}</span>{/if}
							</li>
						{/each}
					</ul>
				{/if}
			</section>
		{/if}

		<div class="row between actions">
			<span class="row">
				{#if step > 1}<button type="button" class="btn" onclick={() => step--}>{t('common.back')}</button>{/if}
				{#if rule && step === STEPS.length}<button type="button" class="btn ghost danger" onclick={remove}><Icon name="trash" size={18} />{t('rl.delete')}</button>{/if}
			</span>
			<button type="submit" class="btn primary" disabled={busy}>
				{#if step < STEPS.length}{t('common.next')}{:else if busy}{t('common.loading')}{:else}{t('common.save')}{/if}
			</button>
		</div>
	</form>

	{#if rule}
		<section class="stack tight">
			<h3>{t('rl.runs')}</h3>
			{#if !rule.runs?.length}
				<p class="small muted">{t('rl.no_runs')}</p>
			{:else}
				<div class="table-wrap">
					<table class="table">
						<thead><tr><th>{t('rl.col.when')}</th><th>{t('rl.col.trigger')}</th><th>{t('rl.col.record')}</th><th>{t('rl.col.status')}</th><th class="num">{t('rl.col.actions')}</th></tr></thead>
						<tbody>
							{#each rule.runs as r (r.id)}
								{@const href = recordHref(cid, rule.object, r.record_id)}
								<tr>
									<td>{dateTime(r.at)}</td>
									<td>{tc('rl.ev', r.trigger)}</td>
									<td>{#if href}<a {href} dir="ltr">{r.record_id?.slice(0, 8)}</a>{:else}—{/if}</td>
									<td>
										<span class="badge {r.status === 'ok' ? 'ok' : r.status === 'failed' ? 'danger' : 'warn'}">{tc('rl.status', r.status)}</span>
										{#if r.error}<span class="small muted">{tc('rl.err', r.error)}</span>{/if}
									</td>
									<td class="num">{r.actions}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		</section>
	{/if}
</div>

<style>
	.cond {
		display: grid;
		grid-template-columns: minmax(0, 1.2fr) minmax(0, 1fr) minmax(0, 1.2fr) auto;
		gap: var(--s1);
		align-items: end;
	}
	@media (max-width: 639px) {
		.cond {
			grid-template-columns: minmax(0, 1fr) auto;
		}
	}
	.action {
		padding: var(--s2);
		border: 1px solid var(--border);
		border-radius: 12px;
	}
	.choices {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
		column-gap: var(--s2);
	}
	.test {
		align-items: end;
	}
	.plain {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		gap: var(--s1);
	}
	.pre {
		white-space: pre-wrap;
	}
	.actions {
		padding-block-start: var(--s2);
		border-block-start: 1px solid var(--border);
	}
</style>
