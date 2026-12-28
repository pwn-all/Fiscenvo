//! The sandbox: an Extism (Wasmtime) instance per call and company, without WASI (no files, clock or
//! sockets), with memory and time limits, and the host functions a plugin reaches the books through.
//! Every host call re-reads the plugin's grant and checks the permission it needs; a member's call is
//! also limited by that member's role, background work by the accountant role at most.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use base64::Engine;
use extism::{CompiledPlugin, Function, PTR, Plugin, PluginBuilder, UserData};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use super::{Install, manifest};
use crate::access::Area;
use crate::company::{CompanyCtx, Role, open_doc, seal_doc};
use crate::error::{AppError, AppResult};
use crate::registry::{self, Access};
use crate::{AppState, ai, documents, invoices, mail};

/// 64 KiB pages: 32 MiB of linear memory.
const MEMORY_PAGES: u32 = 512;
/// The largest function and the most functions a module may have: compiling takes far longer than in proportion to them
/// (a large C++ library has 4,000 functions of up to 75 KiB).
const FUNCTION_MAX: u64 = 256 * 1024;
const FUNCTIONS: u32 = 50_000;
/// Compiles a company may cause an hour, and the modules kept compiled, by their size before compiling.
const COMPILES: u32 = 120;
const COMPILED_BYTES: usize = 64 * 1024 * 1024;
/// Function table elements a module may declare, all tables together (a Rust plugin has a few hundred).
const TABLE_ELEMENTS: u64 = 100_000;
/// WebAssembly instructions for a module's start-up code, which runs before the timeout's clock starts...
const INIT_FUEL: u64 = 100_000_000;
/// ...and for one call, a backstop to the timeout.
const CALL_FUEL: u64 = 50_000_000_000;
/// Wall time of one call, host calls included: the module is stopped when it runs past it, a host call
/// does not start after it and `http` and `ai` end at it (a background job's 2-minute lease outlives it).
const TIMEOUT: Duration = Duration::from_secs(20);
/// Calls of one company's plugins at a time on this server; the others wait their turn.
const COMPANY_CALLS: usize = 4;
/// A widget runs on every dashboard load, whoever loads it: little time, one run of a plugin at a time, and for all
/// companies together a quarter of the processor's cores.
const WIDGET_TIMEOUT: Duration = Duration::from_secs(2);
const WIDGET_FUEL: u64 = 10_000_000_000;
/// A plugin whose widgets ran out of time this often, each within the pause of the last, shows none for a while. Another
/// widget that ended in time does not clear it.
const WIDGET_STRIKES: u32 = 3;
const WIDGET_PAUSE: Duration = Duration::from_secs(10 * 60);
const MAX_OUTPUT: usize = 1024 * 1024;
const HTTP_CALLS: u32 = 20;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_REQUEST_MAX: usize = 1024 * 1024;
const HTTP_RESPONSE_MAX: usize = 2 * 1024 * 1024;
/// The plugin's own storage, all keys together.
const STORAGE_MAX: usize = 256 * 1024;
const FILE_MAX: usize = 5 * 1024 * 1024;
const HOST_FUNCTIONS: [&str; 10] =
    ["log", "setting", "secret", "storage_get", "storage_set", "http", "read", "write", "ai", "notify"];

/// Agent tools reachable through `read` (read access) and `write` (the others), each behind one
/// permission. They are the same functions the app and the assistant use: validation, roles and audit
/// apply as for a person.
const OPS: &[(&str, &str)] = &[
    ("search_customers", "customers.read"),
    ("list_invoices", "sales.read"),
    ("get_invoice", "sales.read"),
    ("list_quotes", "sales.read"),
    ("list_recurring", "sales.read"),
    ("list_expenses", "purchases.read"),
    ("list_purchase_orders", "purchases.read"),
    ("list_inbound_invoices", "purchases.read"),
    ("list_bank_accounts", "bank.read"),
    ("list_bank_transactions", "bank.read"),
    ("get_profit_and_loss", "ledger.read"),
    ("get_balance_sheet", "ledger.read"),
    ("get_trial_balance", "ledger.read"),
    ("get_account_ledger", "ledger.read"),
    ("list_budgets", "ledger.read"),
    ("get_budget_vs_actual", "ledger.read"),
    ("list_fixed_assets", "ledger.read"),
    ("get_vat_return", "tax.read"),
    ("get_tax_deadlines", "tax.read"),
    ("list_employees", "payroll.read"),
    ("get_payroll_summary", "payroll.read"),
    ("list_customer_timeline", "crm.read"),
    ("list_deals", "crm.read"),
    ("list_my_tasks", "crm.read"),
    ("create_customer", "customers.write"),
    ("update_customer", "customers.write"),
    ("create_invoice_draft", "sales.write"),
    ("update_invoice_draft", "sales.write"),
    ("create_credit_note_draft", "sales.write"),
    ("create_quote", "sales.write"),
    ("issue_invoice", "sales.issue"),
    ("create_expense", "purchases.write"),
    ("update_expense", "purchases.write"),
    ("create_purchase_order", "purchases.write"),
    ("record_payment", "payments.record"),
    ("create_journal_entry", "ledger.write"),
    ("add_customer_note", "crm.write"),
    ("create_task", "crm.write"),
    ("create_deal", "crm.write"),
    ("move_deal_stage", "crm.write"),
    ("categorise_bank_transaction", "bank.reconcile"),
    ("reconcile_bank_transaction", "bank.reconcile"),
    ("create_payroll_run", "payroll.write"),
    // Not agent tools: answered below.
    ("list_payments", "payments.read"),
    ("list_files", "files.read"),
    ("get_file", "files.read"),
];

/// Who started the call.
#[derive(Clone)]
pub enum Trigger {
    /// A member asked for one thing (a refund, a filing, an assistant's tool): their role applies, and no critical
    /// operation of the plugin's own runs.
    Member,
    /// A member pressed the plugin's button: their role applies, and a critical operation runs once they confirmed
    /// that one.
    Action(Arc<Mutex<Steps>>),
    /// A member opened a page that shows what the plugin answers (a widget, a payment's or a filing's
    /// status): their role applies and nothing may be changed (`write` and `notify` are refused).
    View,
    /// Events, schedules and webhooks, with the plugin's background grant (accountant at most).
    Background,
    /// A customer on an invoice's public pay link (an on-demand payment provider): the background grant,
    /// and nothing may be changed (as `View`).
    Public,
}

/// One press of a plugin's button. A critical step stops the run with its summary; confirmed, the action runs again from
/// its start: what it changed before stays done and answers as it did, the confirmed step runs, and the next critical
/// step stops it again.
#[derive(Serialize, Deserialize, Default)]
pub struct Steps {
    /// The step the member was shown last (`step_key` of it as shown); confirming sends it back.
    next: Option<String>,
    /// The changes made so far with their answers, by the plugin's own call.
    done: Vec<(String, Value)>,
    /// Which of them this run already came to: the same call twice in one run is two changes.
    #[serde(skip)]
    met: Vec<bool>,
}

impl Steps {
    fn repeated(&mut self, key: &str) -> Option<Value> {
        self.met.resize(self.done.len(), false);
        let i = (0..self.done.len()).find(|i| !self.met[*i] && self.done[*i].0 == key)?;
        self.met[i] = true;
        Some(self.done[i].1.clone())
    }

    fn note(&mut self, key: String, answer: &Value) {
        self.met.resize(self.done.len(), false);
        self.done.push((key, answer.clone()));
        self.met.push(true);
    }

    /// Whether the member confirmed exactly this step; otherwise it is the one to show them.
    fn confirmed(&mut self, key: String) -> bool {
        let yes = self.next.as_deref() == Some(key.as_str());
        self.next = (!yes).then_some(key);
        yes
    }
}

fn step_key(name: &str, input: &Value, summary: &str) -> String {
    let mut step = json!([name, input, summary]);
    step.sort_all_objects();
    crate::crypto::hex(&crate::crypto::sha256(step.to_string().as_bytes()))
}

/// What a call returned, or the critical operation it stopped at for want of a confirmation.
pub struct Outcome {
    pub value: Value,
    pub confirm: Option<Confirm>,
}

/// A critical step as a member is asked about it: the host's words in English, and what it does (`op`, for `plugin`)
/// with the facts by name, for an app in another language.
pub struct Confirm {
    pub summary: String,
    pub step: Value,
}

/// Per-call state the host functions see (Extism host context).
struct Host {
    st: AppState,
    ctx: CompanyCtx,
    install: Uuid,
    plugin: String,
    name: String,
    trigger: Trigger,
    /// A card-terminal export (`terminal_*`): the till's member, often a cashier, drives the terminal.
    terminal: bool,
    rt: tokio::runtime::Handle,
    confirm: Mutex<Option<Confirm>>,
    http_calls: AtomicU32,
    deadline: Instant,
}

impl Host {
    /// What is left of the call's time.
    fn left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

fn failed(message: impl Into<String>) -> AppError {
    let m: String = message.into();
    AppError::new(StatusCode::BAD_GATEWAY, "plugin_failed", m.chars().take(300).collect::<String>())
}

fn denied(what: &str) -> AppError {
    AppError::new(StatusCode::FORBIDDEN, "permission_denied", format!("The plugin may not {what}"))
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

/// A compiled module, the size it had before and its last use.
type Compiled = (Arc<CompiledPlugin>, usize, Instant);
/// Compiled modules by package hash (a widget's apart: its limits are compiled in, and a run that is stopped stops the
/// others of the same compiled module): instances are still fresh for every call.
static COMPILED: LazyLock<Mutex<HashMap<String, Compiled>>> = LazyLock::new(Default::default);
/// One compile at a time: it uses every core and no limit stops it.
static COMPILING: Semaphore = Semaphore::const_new(1);

/// Turns by company or install; those nobody holds or waits for are forgotten.
#[derive(Default)]
struct Turns(Mutex<HashMap<Uuid, Arc<Semaphore>>>);

impl Turns {
    async fn take(&self, id: Uuid, at_once: usize, wait: Duration) -> Option<OwnedSemaphorePermit> {
        let turns = {
            let mut all = self.0.lock().expect("turns");
            all.retain(|_, s| Arc::strong_count(s) > 1);
            all.entry(id).or_insert_with(|| Arc::new(Semaphore::new(at_once))).clone()
        };
        tokio::time::timeout(wait, turns.acquire_owned()).await.ok()?.ok()
    }
}

static CALLS: LazyLock<Turns> = LazyLock::new(Default::default);
static WIDGETS: LazyLock<Turns> = LazyLock::new(Default::default);
static ALL_WIDGETS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    Arc::new(Semaphore::new((cores / 4).max(1)))
});
/// Installs whose widgets ran out of time: how often, and when last.
static STRIKES: LazyLock<Mutex<HashMap<Uuid, (u32, Instant)>>> = LazyLock::new(Default::default);

fn busy() -> AppError {
    AppError::conflict("plugin_busy", "The company's plugins are busy: try again shortly")
}

/// The turn a call runs in, held until its module stops.
async fn turn(company: Uuid, install: Uuid, widget: bool) -> AppResult<Vec<OwnedSemaphorePermit>> {
    if !widget {
        return Ok(vec![CALLS.take(company, COMPANY_CALLS, TIMEOUT).await.ok_or_else(busy)?]);
    }
    let paused = |(strikes, at): &(u32, Instant)| *strikes >= WIDGET_STRIKES && at.elapsed() < WIDGET_PAUSE;
    if STRIKES.lock().expect("strikes").get(&install).is_some_and(paused) {
        return Err(busy());
    }
    let own = WIDGETS.take(install, 1, WIDGET_TIMEOUT).await.ok_or_else(busy)?;
    let all = tokio::time::timeout(WIDGET_TIMEOUT, ALL_WIDGETS.clone().acquire_owned()).await;
    Ok(vec![own, all.map_err(|_| busy())?.map_err(|_| busy())?])
}

fn widget_out_of_time(install: Uuid) {
    let mut strikes = STRIKES.lock().expect("strikes");
    strikes.retain(|_, (_, at)| at.elapsed() < WIDGET_PAUSE);
    let (n, at) = strikes.entry(install).or_insert((0, Instant::now()));
    (*n, *at) = (*n + 1, Instant::now());
}

fn functions() -> Vec<Function> {
    HOST_FUNCTIONS
        .iter()
        .map(|&name| {
            Function::new(name, [PTR], [PTR], UserData::new(()), move |plugin, inputs, outputs, _| {
                let host = plugin.host_context::<Arc<Host>>()?.clone();
                // The sandbox's timer only stops the module while it runs: no host call starts after it.
                if host.left().is_zero() {
                    return Err(extism::Error::msg("The plugin ran out of time"));
                }
                let raw: String = plugin.memory_get_val(&inputs[0])?;
                let arg: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                // A blocking-pool thread: waiting here for the database or the network is fine.
                let reply = match host.rt.block_on(dispatch(&host, name, arg)) {
                    Ok(v) => json!({ "ok": v }),
                    // Stops the module: nothing it does after a refused critical step may happen.
                    Err(AppError::Api { code: "confirmation_required", .. }) => {
                        return Err(extism::Error::msg("A member must confirm this action"));
                    }
                    Err(e) => error_json(e),
                };
                plugin.memory_set_val(&mut outputs[0], reply.to_string())?;
                Ok(())
            })
        })
        .collect()
}

fn error_json(e: AppError) -> Value {
    match e {
        AppError::Api { code, message, .. } => json!({ "error": code, "message": message }),
        AppError::Validation(fields) => {
            let fields: Map<String, Value> = fields.into_iter().map(|(k, c)| (k, json!(c))).collect();
            json!({ "error": "validation_failed", "fields": fields })
        }
        AppError::Internal(detail) => {
            tracing::warn!("plugin host call failed: {detail}");
            json!({ "error": "internal" })
        }
    }
}

fn cached(key: &str) -> Option<Arc<CompiledPlugin>> {
    let mut cache = COMPILED.lock().expect("cache");
    let (plugin, _, used) = cache.get_mut(key)?;
    *used = Instant::now();
    Some(plugin.clone())
}

fn keep_compiled(key: String, plugin: Arc<CompiledPlugin>, bytes: usize) {
    let mut cache = COMPILED.lock().expect("cache");
    while cache.values().map(|(_, b, _)| b).sum::<usize>() + bytes > COMPILED_BYTES
        && let Some(oldest) = cache.iter().min_by_key(|(_, (.., used))| *used).map(|(k, _)| k.clone())
    {
        cache.remove(&oldest);
    }
    cache.insert(key, (plugin, bytes, Instant::now()));
}

async fn compiled(st: &AppState, company: Uuid, hash: &str, widget: bool) -> AppResult<Arc<CompiledPlugin>> {
    let key = format!("{}{hash}", if widget { "widget:" } else { "" });
    if let Some(c) = cached(&key) {
        return Ok(c);
    }
    let compiling = COMPILING.acquire().await.map_err(|_| busy())?;
    if let Some(c) = cached(&key) {
        return Ok(c); // compiled while this call waited
    }
    st.guard.hit(&format!("plugin-compile:{company}"), COMPILES, 3600).await?;
    let wasm: Vec<u8> = sqlx::query_scalar("SELECT wasm FROM plugin_packages WHERE hash = $1")
        .bind(hash)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(AppError::not_found)?;
    let (timeout, fuel) = if widget { (WIDGET_TIMEOUT, WIDGET_FUEL) } else { (TIMEOUT, CALL_FUEL) };
    tokio::task::spawn_blocking(move || {
        // Held to the end of the compile, also when the request is gone.
        let _compiling = compiling;
        let bytes = wasm.len();
        check_module(&wasm).map_err(extism::Error::msg)?;
        let manifest = extism::Manifest::new([extism::Wasm::data(wasm)])
            .with_memory_max(MEMORY_PAGES)
            .with_timeout(timeout)
            .disallow_all_hosts();
        let plugin = Arc::new(CompiledPlugin::new(
            PluginBuilder::new(manifest)
                .with_wasi(false)
                .with_functions(functions())
                .with_cache_disabled()
                .with_fuel_limit(fuel)
                .with_initialization_fuel_limit(INIT_FUEL),
        )?);
        keep_compiled(key, plugin.clone(), bytes);
        Ok(plugin)
    })
    .await
    .map_err(|e| AppError::internal(format!("plugin compile task: {e}")))?
    .map_err(|e: extism::Error| failed(format!("The plugin module does not load: {e}")))
}

/// Refuses a module that could run or allocate before the sandbox's limits apply: Extism links a module
/// (instantiating it, with its start function and `_initialize`) before it attaches the memory limit, and
/// it limits neither tables nor garbage-collected objects. Nothing limits the time a compile takes either, so no module
/// may be made of what takes longest. A plugin built with the SDK passes.
pub(crate) fn check_module(wasm: &[u8]) -> Result<(), String> {
    use wasmparser::{CompositeInnerType, Encoding, Parser, Payload};
    let (mut memories, mut table_elements) = (0, 0u64);
    for payload in Parser::new(0).parse_all(wasm) {
        match payload.map_err(|e| e.to_string())? {
            Payload::Version { encoding: Encoding::Component, .. } => return Err("not a core module".into()),
            Payload::StartSection { .. } => return Err("a start function is not allowed".into()),
            Payload::ExportSection(exports) => {
                for e in exports {
                    if e.map_err(|e| e.to_string())?.name == "_initialize" {
                        return Err("an _initialize export is not allowed".into());
                    }
                }
            }
            Payload::FunctionSection(functions) if functions.count() > FUNCTIONS => {
                return Err(format!("at most {FUNCTIONS} functions are allowed"));
            }
            Payload::CodeSectionEntry(body) if body.range().end - body.range().start > FUNCTION_MAX => {
                return Err(format!("a function of at most {} KiB is allowed", FUNCTION_MAX / 1024));
            }
            Payload::TypeSection(types) => {
                for group in types {
                    let group = group.map_err(|e| e.to_string())?;
                    if group.types().any(|t| !matches!(t.composite_type.inner, CompositeInnerType::Func(_))) {
                        return Err("only function types are allowed".into());
                    }
                }
            }
            Payload::MemorySection(section) => {
                for m in section {
                    let m = m.map_err(|e| e.to_string())?;
                    memories += 1;
                    if memories > 1 || m.memory64 || m.shared || m.initial > u64::from(MEMORY_PAGES) {
                        return Err(format!("one memory of at most {MEMORY_PAGES} pages is allowed"));
                    }
                }
            }
            Payload::TableSection(section) => {
                for t in section {
                    let max = t.map_err(|e| e.to_string())?.ty.maximum.unwrap_or(u64::MAX);
                    table_elements = table_elements.saturating_add(max);
                }
                if table_elements > TABLE_ELEMENTS {
                    return Err(format!("tables must declare a maximum, {TABLE_ELEMENTS} elements in all"));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Runs `export` of the plugin with JSON `input` in a fresh instance. `lease` (the install's run lock) is
/// released only once the module has stopped, even if the caller is dropped before.
pub async fn call(
    st: &AppState,
    ctx: &CompanyCtx,
    install: &Install,
    export: &str,
    input: &Value,
    trigger: Trigger,
    lease: Option<crate::Lease>,
) -> AppResult<Outcome> {
    let widget = export == "widget";
    let ready = async {
        if !install.runnable(st) {
            return Err(AppError::conflict("plugin_disabled", "This plugin is switched off"));
        }
        let turn = turn(ctx.id, install.id, widget).await?;
        Ok((compiled(st, ctx.id, &install.hash, widget).await?, turn))
    };
    let (c, turn) = match ready.await {
        Ok(ready) => ready,
        Err(e) => {
            if let Some(lease) = lease {
                lease.release().await;
            }
            return Err(e);
        }
    };
    let host = Arc::new(Host {
        st: st.clone(),
        ctx: ctx.clone(),
        install: install.id,
        plugin: install.plugin_id.clone(),
        name: install.manifest.name.clone(),
        trigger,
        terminal: export.starts_with("terminal_"),
        rt: tokio::runtime::Handle::current(),
        confirm: Mutex::new(None),
        http_calls: AtomicU32::new(0),
        deadline: Instant::now() + if widget { WIDGET_TIMEOUT } else { TIMEOUT },
    });
    let (export, input, h, id) = (export.to_string(), input.to_string(), host.clone(), install.id);
    let run = crate::idempotency::within_blocking(move || -> AppResult<String> {
        let _turn = turn; // the next call waits until this module has stopped
        let (rt, started) = (h.rt.clone(), Instant::now());
        let ran = (|| {
            let mut plugin = Plugin::new_from_compiled(&c).map_err(|e| failed(e.to_string()))?;
            if !plugin.function_exists(&export) {
                return Err(AppError::conflict("not_supported", format!("The plugin does not implement {export}")));
            }
            plugin
                .call_with_host_context::<&str, String, Arc<Host>>(&export, &input, h)
                .map_err(|e| failed(format!("{e:#}")))
        })();
        // Out of fuel or time: a widget that failed early is no strike.
        if widget && ran.is_err() && started.elapsed() >= WIDGET_TIMEOUT / 4 {
            widget_out_of_time(id);
        }
        if let Some(lease) = lease {
            rt.block_on(lease.release());
        }
        ran
    });
    let out = tokio::task::spawn_blocking(run).await.map_err(|e| AppError::internal(format!("plugin task: {e}")))?;
    let confirm = host.confirm.lock().expect("confirm").take();
    if confirm.is_some() {
        return Ok(Outcome { value: Value::Null, confirm });
    }
    let out = out?;
    if out.len() > MAX_OUTPUT {
        return Err(failed("The plugin returned too much data"));
    }
    let value = if out.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&out).map_err(|_| failed("The plugin returned invalid JSON"))?
    };
    Ok(Outcome { value, confirm: None })
}

// ---------------------------------------------------------------------------
// Host functions
// ---------------------------------------------------------------------------

fn text(arg: &Value, key: &str, max: usize) -> AppResult<String> {
    let s = arg[key].as_str().unwrap_or_default();
    if s.is_empty() || s.chars().count() > max {
        return Err(AppError::field(key, "invalid"));
    }
    Ok(s.to_string())
}

async fn dispatch(h: &Host, name: &str, arg: Value) -> AppResult<Value> {
    // The grant as it is now: switching the plugin off, revoking a permission or the kill switch take
    // effect at the next host call.
    let row: Option<(Vec<String>, bool, bool)> = sqlx::query_as(
        "SELECT granted, enabled, EXISTS (SELECT 1 FROM plugin_grants g WHERE g.install_id = i.id) \
         FROM plugin_installs i WHERE id = $1 AND company_id = $2",
    )
    .bind(h.install)
    .bind(h.ctx.id)
    .fetch_optional(&h.st.db)
    .await?;
    let Some((granted, enabled, background)) = row else { return Err(denied("run: it was uninstalled")) };
    if !enabled || (matches!(h.trigger, Trigger::Background | Trigger::Public) && !background) {
        return Err(denied("run: it was switched off"));
    }
    let need =
        |perm: &str| if granted.iter().any(|g| g == perm) { Ok(()) } else { Err(denied(&format!("use {perm}"))) };
    if matches!(h.trigger, Trigger::View | Trigger::Public) && matches!(name, "write" | "notify") {
        return Err(denied("change anything while it is only shown"));
    }
    // Like `read` and `write`, these act for the member (or the background grant's role): not a viewer.
    // At the till a cashier drives the card terminal, through the plugin's own sites and keys only.
    let till = h.terminal && matches!(name, "http" | "secret") && granted.iter().any(|g| g == "pos.terminal");
    if matches!(name, "http" | "secret" | "ai" | "notify") && h.ctx.role < Role::Accountant && !till {
        return Err(denied(&format!("use {name} with the {} role", h.ctx.role.as_str())));
    }
    match name {
        "log" => {
            // No control characters: one plugin line stays one log line.
            let msg: String =
                arg["message"].as_str().unwrap_or_default().chars().filter(|c| !c.is_control()).take(2000).collect();
            tracing::info!(target: "plugins", plugin = %h.plugin, install = %h.install, level = arg["level"].as_str().unwrap_or("info"), "{msg}");
            Ok(Value::Null)
        }
        "setting" => Ok(settings(h, "settings").await?.remove(&text(&arg, "key", 40)?).unwrap_or(Value::Null)),
        "secret" => {
            need("secrets.store")?;
            Ok(settings(h, "secrets").await?.remove(&text(&arg, "key", 40)?).unwrap_or(Value::Null))
        }
        "storage_get" => Ok(storage(h, &text(&arg, "key", 100)?, None).await?),
        "storage_set" => storage(h, &text(&arg, "key", 100)?, Some(arg["value"].clone())).await,
        "http" => http(h, &granted, arg).await,
        "read" => op(h, &granted, arg, false).await,
        "write" => op(h, &granted, arg, true).await,
        "ai" => {
            need("ai.use")?;
            let settings = ai::load(&h.st, &h.ctx).await?;
            let prompt = text(&arg, "prompt", 50_000)?;
            let schema = arg["schema"].clone();
            if schema["type"] != "object" {
                return Err(AppError::field("schema", "invalid"));
            }
            let system = format!(
                "You answer a request from \"{}\", a plugin installed in an accounting app. {}",
                h.name,
                arg["system"].as_str().unwrap_or_default().chars().take(4000).collect::<String>()
            );
            let call = ai::json_call(&h.st, &h.ctx, &settings, "plugin", &system, vec![ai::Part::Text(prompt)], schema);
            tokio::time::timeout(h.left(), call)
                .await
                .unwrap_or_else(|_| Err(ai::ai_error("The plugin's time ran out")))
        }
        "notify" => {
            need("email.send")?;
            let key = step_key("notify", &arg, "");
            if let Some(answer) = repeated(h, &key) {
                return Ok(answer);
            }
            let answer = notify(h, &arg).await?;
            note(h, key, &answer);
            Ok(answer)
        }
        _ => Err(AppError::not_found()),
    }
}

/// The answer of a change this press of the button made before its last confirmation.
fn repeated(h: &Host, key: &str) -> Option<Value> {
    let Trigger::Action(steps) = &h.trigger else { return None };
    steps.lock().expect("steps").repeated(key)
}

fn note(h: &Host, key: String, answer: &Value) {
    if let Trigger::Action(steps) = &h.trigger {
        steps.lock().expect("steps").note(key, answer);
    }
}

/// The install's settings or secrets document, opened with the company key.
async fn settings(h: &Host, which: &str) -> AppResult<Map<String, Value>> {
    super::open_map(&h.st, &h.ctx, h.install, which).await
}

/// Reads one key, or (with `value`) writes it; `null` deletes it.
async fn storage(h: &Host, key: &str, value: Option<Value>) -> AppResult<Value> {
    let aad = "plugin_installs-storage";
    let Some(value) = value else {
        let enc: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT storage_enc FROM plugin_installs WHERE id = $1 AND company_id = $2")
                .bind(h.install)
                .bind(h.ctx.id)
                .fetch_one(&h.st.db)
                .await?;
        let mut map: Map<String, Value> =
            enc.map(|d| open_doc(&h.ctx.dek, aad, h.install, &d)).transpose()?.unwrap_or_default();
        return Ok(map.remove(key).unwrap_or(Value::Null));
    };
    let mut tx = h.ctx.begin(&h.st.db).await?;
    let enc: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT storage_enc FROM plugin_installs WHERE id = $1 AND company_id = $2 FOR UPDATE")
            .bind(h.install)
            .bind(h.ctx.id)
            .fetch_one(&mut *tx)
            .await?;
    let mut map: Map<String, Value> =
        enc.map(|d| open_doc(&h.ctx.dek, aad, h.install, &d)).transpose()?.unwrap_or_default();
    // The empty key is reserved for the host. Plugin calls require a nonempty key.
    // Keep the first installation salt under the row lock even if two callers initialize it.
    if key.is_empty()
        && let Some(salt) = map.get(key)
    {
        return Ok(salt.clone());
    }
    if value.is_null() {
        map.remove(key);
    } else {
        map.insert(key.to_string(), value);
    }
    let salt = map.remove("");
    if serde_json::to_vec(&map).map(|v| v.len()).unwrap_or(usize::MAX) > STORAGE_MAX {
        return Err(AppError::conflict("storage_full", "The plugin's storage is full (256 KiB)"));
    }
    if let Some(salt) = salt {
        map.insert(String::new(), salt);
    }
    sqlx::query("UPDATE plugin_installs SET storage_enc = $2 WHERE id = $1")
        .bind(h.install)
        .bind(seal_doc(&h.ctx.dek, aad, h.install, &map))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(if key.is_empty() { map.remove("").unwrap_or_default() } else { Value::Null })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HttpIn {
    method: String,
    url: String,
    headers: BTreeMap<String, String>,
    body: Option<String>,
}

/// Public addresses only (the resolver refuses private, loopback and metadata addresses when it dials),
/// https only, no redirects followed; tests pin host names to local fakes over plain http.
fn client(local: bool) -> &'static reqwest::Client {
    static PUBLIC: OnceLock<reqwest::Client> = OnceLock::new();
    static LOCAL: OnceLock<reqwest::Client> = OnceLock::new();
    (if local { &LOCAL } else { &PUBLIC }).get_or_init(|| crate::asp::client(local))
}

/// An HTTPS request to a host the plugin was granted (`net:<host>`), within the residency rules.
async fn http(h: &Host, granted: &[String], arg: Value) -> AppResult<Value> {
    let req: HttpIn = serde_json::from_value(arg).map_err(|_| AppError::field("request", "invalid"))?;
    let url = reqwest::Url::parse(&req.url).map_err(|_| AppError::field("url", "invalid"))?;
    let host = match url.host() {
        Some(url::Host::Domain(d)) => d.to_string(),
        _ => return Err(denied("call IP addresses")),
    };
    if url.scheme() != "https" || url.port_or_known_default() != Some(443) {
        return Err(AppError::field("url", "https_required"));
    }
    if !granted.iter().any(|g| g.strip_prefix("net:") == Some(host.as_str())) {
        return Err(denied(&format!("call {host}")));
    }
    h.st.cfg.residency_check(&host)?;
    if h.http_calls.fetch_add(1, Ordering::SeqCst) >= HTTP_CALLS {
        return Err(AppError::conflict("too_many_requests", "At most 20 requests per call"));
    }
    let method = match req.method.to_ascii_uppercase().as_str() {
        "" | "GET" => reqwest::Method::GET,
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "PATCH" => reqwest::Method::PATCH,
        "DELETE" => reqwest::Method::DELETE,
        _ => return Err(AppError::field("method", "invalid")),
    };
    if req.body.as_ref().is_some_and(|b| b.len() > HTTP_REQUEST_MAX) || req.headers.len() > 30 {
        return Err(AppError::field("request", "too_large"));
    }
    // Integration tests only: a granted host pinned to a local fake.
    let pinned = h.st.cfg.plugins.test_hosts.iter().find(|(name, _)| *name == host).map(|(_, addr)| *addr);
    let target = match pinned {
        Some(addr) => {
            format!("http://{addr}{}{}", url.path(), url.query().map(|q| format!("?{q}")).unwrap_or_default())
        }
        None => url.to_string(),
    };
    let mut builder = client(pinned.is_some()).request(method, &target).timeout(HTTP_TIMEOUT.min(h.left()));
    let json = req.headers.iter().any(|(k, v)| {
        ["accept", "content-type"].contains(&k.to_ascii_lowercase().as_str()) && v.to_ascii_lowercase().contains("json")
    });
    for (k, v) in &req.headers {
        let k = k.to_ascii_lowercase();
        if !["host", "content-length", "connection", "transfer-encoding", "upgrade"].contains(&k.as_str()) {
            builder = builder.header(k, v);
        }
    }
    if let Some(body) = req.body {
        builder = builder.body(body);
    }
    let mut res = builder.send().await.map_err(|e| {
        let kind = if e.is_timeout() {
            "timeout"
        } else if e.is_connect() {
            "connect_failed"
        } else {
            "request_failed"
        };
        AppError::new(StatusCode::BAD_GATEWAY, "http_failed", kind)
    })?;
    // A gateway's page in place of a JSON service is no answer: a payment plugin would read its 4xx as a refusal.
    if json && crate::web_page(&res) {
        return Err(AppError::new(StatusCode::BAD_GATEWAY, "http_failed", "web_page"));
    }
    let status = res.status().as_u16();
    let headers: Map<String, Value> = res
        .headers()
        .iter()
        .filter(|(k, _)| *k != reqwest::header::SET_COOKIE)
        .filter_map(|(k, v)| Some((k.to_string(), json!(v.to_str().ok()?))))
        .collect();
    let mut body = Vec::new();
    while let Some(chunk) =
        res.chunk().await.map_err(|_| AppError::new(StatusCode::BAD_GATEWAY, "http_failed", "read_failed"))?
    {
        body.extend_from_slice(&chunk);
        if body.len() > HTTP_RESPONSE_MAX {
            return Err(AppError::new(StatusCode::BAD_GATEWAY, "http_failed", "response_too_large"));
        }
    }
    tracing::info!(target: "security", plugin = %h.plugin, company = %h.ctx.id, host, status, "plugin http request");
    Ok(json!({ "status": status, "headers": headers, "body": String::from_utf8_lossy(&body) }))
}

/// `read` and `write`: one operation by name, behind its permission, the role and, for critical ones,
/// the member's confirmation.
async fn op(h: &Host, granted: &[String], arg: Value, write: bool) -> AppResult<Value> {
    let name = arg["op"].as_str().unwrap_or_default();
    let mut input = if arg["input"].is_object() { arg["input"].clone() } else { json!({}) };
    let Some(&(_, perm)) = OPS.iter().find(|(n, _)| *n == name) else { return Err(AppError::field("op", "invalid")) };
    if !granted.iter().any(|g| g == perm) {
        return Err(denied(&format!("use {perm}")));
    }
    let ctx = &h.ctx;
    // The member's role and access apply to these reads as to tools (payments are sales, files purchases):
    // a cashier's till call (`terminal_*`) reads no books.
    let area = if name == "list_payments" { Area::Sales } else { Area::Purchases };
    if ["list_payments", "list_files", "get_file"].contains(&name)
        && (ctx.role < Role::Viewer || !ctx.reaches(area, false))
    {
        return Err(denied(&format!("{name} with the member's access")));
    }
    match name {
        "list_payments" | "list_files" | "get_file" if write => return Err(AppError::field("op", "read_only")),
        "list_payments" => return list_payments(&h.st, ctx).await,
        "list_files" => return Ok(json!(documents::list(State(h.st.clone()), ctx.clone()).await?.0)),
        "get_file" => {
            let id: Uuid =
                input["id"].as_str().and_then(|s| s.parse().ok()).ok_or_else(|| AppError::field("id", "invalid"))?;
            let meta = documents::read(State(h.st.clone()), ctx.clone(), Path((ctx.id, id))).await?.0;
            if meta["size"].as_u64().unwrap_or(u64::MAX) > FILE_MAX as u64 {
                return Err(AppError::field("id", "too_large"));
            }
            let data = documents::load_file(&h.st, ctx, id).await?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
            return Ok(json!({ "file": meta, "data_base64": b64 }));
        }
        _ => {}
    }
    let tool = registry::find(name).ok_or_else(|| AppError::field("op", "invalid"))?;
    let access = registry::effective_access(tool, &input);
    if write == (access == Access::Read) {
        return Err(AppError::field("op", if write { "read_only" } else { "use_write" }));
    }
    if ctx.role < tool.min_role {
        return Err(denied(&format!("{name} with the {} role", ctx.role.as_str())));
    }
    if !crate::access::tool_allowed(ctx, tool) {
        return Err(denied(&format!("{name} with the member's access")));
    }
    let own_call = write.then(|| step_key(name, &input, ""));
    if let Some(answer) = own_call.as_ref().and_then(|k| repeated(h, k)) {
        return Ok(answer);
    }
    // Critical changes (issue, record a payment…); reading payroll is a critical grant, not an action.
    let critical = write && (manifest::is_critical(perm) || access == Access::Critical);
    if critical && matches!(h.trigger, Trigger::Background) {
        let details = json!({ "install_id": h.install, "plugin": h.plugin, "op": name });
        ctx.audit(&h.st.db, "plugin.critical", details).await;
    } else if critical {
        // The plugin's own words prove nothing: the member reads what the records say, and the change runs on exactly
        // those (a draft edited since is shown again).
        crate::agent::before_confirm(&h.st, ctx, name, &mut input)
            .await
            .map_err(|why| AppError::conflict("not_confirmable", why.to_string()))?;
        let (said, mut step) = crate::agent::described(&h.st, ctx, name, &mut input).await?;
        let summary = format!("{}: {said}", h.name);
        let key = step_key(name, &input, &summary);
        let confirmed = match &h.trigger {
            Trigger::Action(steps) => steps.lock().expect("steps").confirmed(key),
            _ => false,
        };
        if !confirmed {
            if step.is_object() {
                (step["op"], step["plugin"]) = (json!(name), json!(h.name));
            }
            *h.confirm.lock().expect("confirm") = Some(Confirm { summary, step });
            return Err(AppError::conflict("confirmation_required", "A member must confirm this action"));
        }
    }
    // Resolve only after checking the current grant and the invoking member's access.
    let creation = if matches!(name, "create_invoice_draft" | "create_credit_note_draft" | "create_task")
        && input.get("external_id").is_some()
    {
        let external = text(&input, "external_id", 512)?;
        // A private salt in sealed storage survives key rotation and the id remapping of a restore.
        let mut salt = storage(h, "", None).await?;
        if salt.is_null() {
            salt = storage(h, "", Some(json!(crate::crypto::hex(&crate::crypto::random_bytes::<16>())))).await?;
        }
        let bytes = json!([salt, name, external]).to_string();
        let digest = crate::crypto::hex(&crate::crypto::sha256(bytes.as_bytes()));
        if let Some(created) = previous_creation(h, name, &digest).await? {
            return Ok(json!({ "created": created }));
        }
        Some(digest)
    } else {
        None
    };
    if matches!(name, "create_invoice_draft" | "create_credit_note_draft") {
        crate::agent::plugin_lines(&mut input);
    }
    let (mut value, _) = registry::call_with_creation(&h.st, ctx, name, &input, creation.as_deref()).await?;
    // `crm.read` is no permission for payroll or people: a task a rule made of them quotes their fields.
    if name == "list_my_tasks"
        && let Some(tasks) = value["tasks"].as_array_mut()
    {
        let closed = |t: &Value| t["about"].as_str().and_then(crate::custom_fields::object_of);
        tasks.retain(|t| closed(t).is_none_or(|o| o.read_role < Role::Admin));
    }
    if let Some(key) = own_call {
        note(h, key, &value);
    }
    Ok(value)
}

/// Return just the identifiers and invoice summary needed to resume a sync. A trashed draft
/// still reserves its identity, so a replay cannot undo a member's deletion.
async fn previous_creation(h: &Host, name: &str, digest: &str) -> AppResult<Option<Value>> {
    if name == "create_task" {
        let task: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM crm_tasks WHERE company_id=$1 AND plugin_creation=$2")
                .bind(h.ctx.id)
                .bind(digest)
                .fetch_optional(&h.st.db)
                .await?;
        return Ok(task.map(|id| json!({ "id": id })));
    }
    let found: Option<(Uuid, bool)> =
        sqlx::query_as("SELECT id, deleted_at IS NULL FROM invoices WHERE company_id=$1 AND plugin_creation=$2")
            .bind(h.ctx.id)
            .bind(digest)
            .fetch_optional(&h.st.db)
            .await?;
    let Some((id, live)) = found else { return Ok(None) };
    // Permission to create a draft does not let the plugin read later edits.
    let existing = json!({ "id": id, "existing": true });
    if !live {
        return Ok(Some(existing));
    }
    let s = invoices::load_any(&h.st, &h.ctx, id, true).await?;
    if s.status != "draft" || s.created_at != s.updated_at {
        return Ok(Some(existing));
    }
    invoices::need_assets(&h.ctx, &s.doc.input)?;
    let t = s.doc.totals();
    Ok(Some(json!({ "id":id, "kind":s.kind, "status":s.status, "total":t.tax_inclusive,
        "vat":t.tax_total, "currency":s.doc.input.currency })))
}

/// Payments received and paid back, over issued invoices and credit notes.
async fn list_payments(st: &AppState, ctx: &CompanyCtx) -> AppResult<Value> {
    let mut out = Vec::new();
    for s in invoices::load_all(st, ctx).await?.into_iter().filter(|s| s.issued()) {
        for p in s.doc.payments.iter().filter(|p| p.applied_with.is_none()) {
            out.push(json!({
                "invoice_id": s.id, "kind": s.kind, "number": s.number, "currency": s.doc.input.currency,
                "payment_id": p.id, "date": p.date, "amount": p.amount, "method": p.method, "reference": p.reference,
            }));
        }
    }
    Ok(json!(out))
}

/// Emails the company's owners and admins, under the plugin's name.
async fn notify(h: &Host, arg: &Value) -> AppResult<Value> {
    let subject = text(arg, "subject", 120)?;
    let message = text(arg, "message", 4000)?;
    h.st.guard.hit(&format!("plugin-notify:{}", h.install), 10, 3600).await?;
    let to: Vec<String> = sqlx::query_scalar(
        "SELECT u.email FROM memberships m JOIN users u ON u.id = m.user_id \
         WHERE m.company_id = $1 AND (m.valid_until IS NULL OR m.valid_until > now()) AND m.role IN ('owner', 'admin')",
    )
    .bind(h.ctx.id)
    .fetch_all(&h.st.db)
    .await?;
    let body = format!(
        "{message}\n\n— Sent by the plugin \"{name}\" installed in your company. / أرسلتها الإضافة \"{name}\" المثبتة في شركتك.{}",
        mail::FOOTER,
        name = h.name
    );
    mail::send_later_with(
        crate::smtp::mailer(&h.st, &h.ctx).await.ok().flatten(),
        to,
        format!("[{}] {subject}", h.name),
        body,
    );
    h.ctx.audit(&h.st.db, "plugin.notified", json!({ "install_id": h.install, "plugin": h.plugin })).await;
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------
// Output checks (plugin output is data: shown under the plugin's name, never trusted)
// ---------------------------------------------------------------------------

fn short(v: &Value, max: usize) -> Option<String> {
    v.as_str().map(|s| s.chars().take(max).collect())
}

fn cell(v: &Value) -> Value {
    match v {
        Value::String(s) => json!(s.chars().take(200).collect::<String>()),
        Value::Number(_) | Value::Bool(_) | Value::Null => v.clone(),
        other => json!(other.to_string().chars().take(200).collect::<String>()),
    }
}

/// `{ columns, rows }` with at most `max_rows` rows of scalars.
pub fn table(v: &Value, max_rows: usize) -> Option<Value> {
    let columns: Vec<String> = v["columns"].as_array()?.iter().take(20).filter_map(|c| short(c, 100)).collect();
    let rows: Vec<Value> = v["rows"]
        .as_array()?
        .iter()
        .take(max_rows)
        .filter_map(|r| r.as_array().map(|r| json!(r.iter().take(columns.len()).map(cell).collect::<Vec<_>>())))
        .collect();
    Some(json!({ "columns": columns, "rows": rows }))
}

/// An action's answer: a message, an https link and a small table.
pub fn action_output(v: &Value) -> Value {
    let link = short(&v["link"], 2000).filter(|l| l.starts_with("https://") && reqwest::Url::parse(l).is_ok());
    json!({ "message": short(&v["message"], 2000), "link": link, "table": table(&v["table"], 200) })
}

/// A widget's data, in the shapes the dashboard draws: a number or string, or `{ value, caption }` (a
/// big number); an array of strings or flat objects (a list); `{ columns, rows }` (a table).
pub fn widget_output(v: &Value) -> Value {
    match v {
        Value::Number(_) => v.clone(),
        Value::String(_) => json!(short(v, 200)),
        Value::Array(items) => {
            json!(
                items
                    .iter()
                    .take(20)
                    .map(|i| match i {
                        Value::Object(o) => Value::Object(
                            o.iter().take(10).map(|(k, v)| (k.chars().take(40).collect(), cell(v))).collect()
                        ),
                        other => cell(other),
                    })
                    .collect::<Vec<_>>()
            )
        }
        Value::Object(o) if o.contains_key("columns") => table(v, 20).unwrap_or(Value::Null),
        Value::Object(o) if o.contains_key("value") => {
            json!({ "value": cell(&v["value"]), "caption": short(&v["caption"], 100) })
        }
        _ => Value::Null,
    }
}

/// A payment the provider reports, checked before it is recorded: `None` while it is neither paid nor
/// authorised, else `(reference, amount, date, authorized)`; the date is empty when the provider gave none
/// (the host dates it). An `authorized` one waits for `payment_capture` and is recorded only once that
/// reports it `paid`. A `paid` or `authorized` answer that cannot be recorded as it is (no or another
/// currency, a bad amount, date or reference) is an error: the link counts as unchecked, never as unpaid.
pub fn paid(v: &Value, currency: &str) -> AppResult<Option<(String, Decimal, String, bool)>> {
    let authorized = match v["status"].as_str() {
        Some("paid") => false,
        Some("authorized") => true,
        _ => return Ok(None),
    };
    let amount: Option<Decimal> = match &v["amount"] {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    };
    let date = match &v["date"] {
        Value::Null => Some(""),
        d => d.as_str().filter(|d| crate::validate::parse_date(d).is_some()),
    };
    let reference = short(&v["reference"], 100).filter(|r| !r.trim().is_empty());
    let currency_ok = v["currency"].as_str().is_some_and(|c| c.eq_ignore_ascii_case(currency));
    match (amount, date, reference) {
        (Some(a), Some(d), Some(r)) if a > Decimal::ZERO && a.normalize().scale() <= 2 && currency_ok => {
            Ok(Some((r, crate::calc::round2(a), d.to_string(), authorized)))
        }
        _ => Err(failed("The payment plugin reported a payment without a valid amount, currency, date and reference")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_op_is_a_tool_or_answered_here() {
        for (name, perm) in OPS {
            assert!(manifest::info(perm).is_some(), "{perm}");
            assert!(
                registry::find(name).is_some() || ["list_payments", "list_files", "get_file"].contains(name),
                "{name}"
            );
        }
    }

    #[test]
    fn modules_that_run_or_allocate_before_the_limits_are_refused() {
        let module = |sections: &[&[u8]]| [b"\0asm\x01\0\0\0".as_slice(), &sections.concat()].concat();
        let initialize = [&[7, 15, 1, 11][..], b"_initialize", &[0, 0]].concat();
        for (bad, why) in [
            (module(&[&[8, 1, 0]]), "start"),
            (module(&[&initialize]), "_initialize"),
            (module(&[&[1, 4, 1, 0x5e, 0x7f, 0]]), "function types"), // an array type
            (module(&[&[5, 4, 1, 0, 0x81, 4]]), "memory"),            // 513 pages
            (module(&[&[1, 4, 1, 0x60, 0, 0], &[3, 0xd4, 0x86, 3, 0xd1, 0x86, 3], &[0; 50_001]]), "functions"),
            (
                module(&[
                    &[1, 4, 1, 0x60, 0, 0],
                    &[3, 2, 1, 0],
                    &[10, 0x86, 0x80, 0x10, 1, 0x82, 0x80, 0x10, 0],
                    &[1; 262_144],
                    &[0x0b],
                ]),
                "KiB",
            ),
            (module(&[&[5, 5, 2, 0, 1, 0, 1]]), "memory"), // two memories
            (module(&[&[4, 4, 1, 0x70, 0, 1]]), "tables"), // no maximum
            (module(&[&[4, 7, 1, 0x70, 1, 1, 0x80, 0x89, 0x7a]]), "tables"), // 2,000,000 elements
        ] {
            let err = check_module(&bad).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        assert!(check_module(&module(&[&[4, 5, 1, 0x70, 1, 1, 1], &[5, 3, 1, 0, 17]])).is_ok());
        assert!(check_module(include_bytes!("../../tests/fixtures/hello.wasm")).is_ok());
        assert!(check_module(include_bytes!("../../tests/fixtures/probe.wasm")).is_ok());
    }

    #[test]
    fn a_confirmation_covers_one_step_and_changes_made_before_are_not_made_again() {
        let again = |s: &Steps| serde_json::from_value::<Steps>(serde_json::to_value(s).unwrap()).unwrap();
        let (a, b) = (step_key("issue_invoice", &json!({ "invoice": "A", "x": 1 }), "10.50"), "B".to_string());
        assert_eq!(a, step_key("issue_invoice", &json!({ "x": 1, "invoice": "A" }), "10.50"));
        assert_ne!(
            a,
            step_key("issue_invoice", &json!({ "invoice": "A", "x": 1 }), "94500.00"),
            "another amount shown"
        );
        // First run: a customer is made, then step A waits.
        let mut s = Steps::default();
        assert_eq!(s.repeated("customer"), None);
        s.note("customer".into(), &json!(1));
        assert!(!s.confirmed(a.clone()));
        // Confirmed: the customer is not made twice, A runs, B waits.
        let mut s = again(&s);
        assert_eq!(s.repeated("customer"), Some(json!(1)));
        assert_eq!(s.repeated("customer"), None, "a second one in the same run is another");
        assert!(s.confirmed(a.clone()));
        s.note(a.clone(), &json!(2));
        assert!(!s.confirmed(b.clone()));
        // Then B, and A once more would have to be confirmed again.
        let mut s = again(&s);
        assert_eq!((s.repeated("customer"), s.repeated(&a)), (Some(json!(1)), Some(json!(2))));
        assert!(s.confirmed(b) && !s.confirmed(a));
    }

    #[test]
    fn every_critical_op_has_a_card() {
        for (name, perm) in OPS {
            if manifest::is_critical(perm) && registry::find(name).is_some_and(|t| t.access != Access::Read) {
                assert!(crate::agent::Card::of(name).is_some(), "{name}");
            }
        }
    }

    #[test]
    fn output_is_trimmed_to_data() {
        let out = action_output(
            &json!({ "message": "ok", "link": "javascript:alert(1)", "table": { "columns": ["a"], "rows": [[1, 2], [{ "x": 1 }]] } }),
        );
        assert_eq!(out["link"], Value::Null);
        assert_eq!(out["table"]["rows"], json!([[1], ["{\"x\":1}"]]));
        assert_eq!(widget_output(&json!({ "html": "<script>" })), Value::Null);
        assert_eq!(
            widget_output(&json!({ "value": 42, "caption": "Open", "x": 1 })),
            json!({ "value": 42, "caption": "Open" })
        );
        assert_eq!(widget_output(&json!(["a", { "k": [1] }])), json!(["a", { "k": "[1]" }]));
        let v = json!({ "status": "paid", "amount": "105.50", "date": "2026-12-02", "reference": "T-1", "currency": "aed" });
        assert_eq!(paid(&v, "AED").unwrap().map(|p| (p.1.to_string(), p.3)), Some(("105.50".into(), false)));
        let mut held = v.clone();
        held["status"] = json!("authorized");
        assert_eq!(paid(&held, "AED").unwrap().map(|p| p.3), Some(true), "waits for a capture");
        let mut other = v.clone();
        other["currency"] = json!("USD");
        assert!(paid(&other, "AED").is_err());
        other.as_object_mut().unwrap().remove("currency");
        assert!(paid(&other, "AED").is_err(), "the currency must be stated");
        let paid_as = |amount: &str| json!({ "status": "paid", "amount": amount, "date": "2026-12-02", "reference": "T", "currency": "AED" });
        assert!(paid(&paid_as("-1"), "AED").is_err());
        assert!(paid(&paid_as("1.001"), "AED").is_err());
        assert_eq!(paid(&paid_as("105.000"), "AED").unwrap().unwrap().1.to_string(), "105.00");
        let mut undated = v.clone();
        undated.as_object_mut().unwrap().remove("date");
        assert_eq!(paid(&undated, "AED").unwrap().map(|p| p.2), Some(String::new()), "the host dates it");
        undated["date"] = json!("02/12/2026");
        assert!(paid(&undated, "AED").is_err(), "a date given must be valid");
        let pending = json!({ "status": "pending", "amount": "1", "date": "2026-12-02", "reference": "T" });
        assert_eq!(paid(&pending, "AED").unwrap(), None, "not paid yet, whatever else it says");
    }
}
