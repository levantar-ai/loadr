//! V8 implementation of [`VuScript`], selected with `js.engine: v8`.
//!
//! Each VU has its own context: globals, modules and microtasks. The isolate
//! around it (V8's heap and compiler, over 1 MB) is shared with other VUs once
//! there are more of them than [`Isolates`] hands out. One thread uses an isolate at a
//! time, under its `v8::Locker`, which moves V8's per-thread state (stack limit
//! included) there. VUs let go of it while they wait: see [`unlocked`].

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Once, Weak};
use std::time::{Duration, Instant};

use loadr_core::error::ScriptError;
use loadr_core::protocol::{RequestOptions, SocketRequest, Timings};
use loadr_core::script::{
    env, read_test_file, shows_env, HostHttpRequest, HostHttpResponse, ScriptHost, VuScript,
};
use loadr_core::session::{Payload, SessionCommand};
use parking_lot::{Mutex, MutexGuard};
use serde_json::json;
use url::{form_urlencoded, quirks, Url};

use crate::devtools::{Attached, DevTools};
use crate::globals;
use crate::host_bridge::HostCell;
use crate::node_resolve::Resolver;
use crate::protos;
use crate::remote;
use crate::signing;
use crate::source::Source;
use crate::webcrypto;

/// How often the watchdog looks for calls past their deadline.
const WATCHDOG_TICK: Duration = Duration::from_millis(10);

/// Extra heap granted once a VU hits its limit, so V8 can unwind the script
/// instead of aborting the whole process. Larger than any single V8 allocation.
const OOM_HEADROOM: usize = 2 << 30;

/// Run in every context before the user's module.
static PRELUDE: LazyLock<[(&str, Source); 4]> = LazyLock::new(|| {
    [
        ("loadr:prelude", Source::new(crate::PRELUDE)),
        ("loadr:web", Source::new(include_str!("web_globals.js"))),
        ("loadr:node", Source::new(include_str!("node_modules.js"))),
        ("loadr:require", Source::new(include_str!("require.js"))),
    ]
});

type Value<'s> = v8::Local<'s, v8::Value>;

// ---------------------------------------------------------------------------
// limits
// ---------------------------------------------------------------------------

/// Limits of one VU.
struct Watch {
    handle: v8::IsolateHandle,
    deadline: Mutex<Deadline>,
    out_of_memory: AtomicBool,
}

#[derive(Default)]
struct Deadline {
    at: Option<Instant>,
    expired: bool,
    /// The VU has the isolate, so terminating it hits no other VU.
    running: bool,
}

// shortcut: one thread scans every VU each tick, switch to a deadline queue if
// it shows up in profiles at very high VU counts.
static WATCHES: Mutex<Vec<Weak<Watch>>> = Mutex::new(Vec::new());

fn watchdog() {
    loop {
        std::thread::sleep(WATCHDOG_TICK);
        let now = Instant::now();
        WATCHES.lock().retain(|watch| {
            let Some(watch) = watch.upgrade() else {
                return false;
            };
            // Terminating under the lock keeps a late tick from killing the
            // VU's next call.
            let mut deadline = watch.deadline.lock();
            if deadline.at.is_some_and(|at| now > at) {
                deadline.at = None;
                deadline.expired = true;
                if deadline.running {
                    watch.handle.terminate_execution();
                }
            }
            true
        });
    }
}

unsafe extern "C" fn near_heap_limit(data: *mut c_void, current: usize, _initial: usize) -> usize {
    // SAFETY: `data` is the `Engine` that owns the isolate, see `Engine::new`.
    let engine = unsafe { &*(data as *const Engine) };
    let allowed = engine.memory_limit.saturating_mul(engine.vus());
    if current < allowed {
        return allowed;
    }
    running(|vu| {
        vu.watch.out_of_memory.store(true, Ordering::SeqCst);
        vu.watch.handle.terminate_execution();
    });
    current.saturating_add(OOM_HEADROOM)
}

/// V8 compresses its pointers where `Cargo.toml` says so, which saves over a
/// third of each VU's memory but limits the heaps of a process to 4 GB together.
unsafe extern "C" fn out_of_memory(_: *const c_char, _: &v8::OomDetails) {
    eprintln!(
        "error: V8 is out of memory. On x86-64 Linux all scripted VUs of a process \
         share 4 GB: run fewer of them, keep large data in a SharedArray, or spread the test \
         over several agents."
    );
}

fn init_v8() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // "Unprotected" because tokio's workers already exist: with memory
        // protection keys on, V8 segfaults on threads older than itself.
        let platform = v8::new_unprotected_default_platform(0, false).make_shared();
        // V8 15.8 ignores `terminate_execution` in some hot loops (for example
        // `new Array(1000).fill(1.5)`) once they are swapped to concurrently
        // compiled code, which defeats both limits. Covered by the test
        // `vu_survives_timeout_and_out_of_memory`; retry when bumping `v8`.
        v8::V8::set_flags_from_string("--no-concurrent-osr");
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
        std::thread::spawn(watchdog);
    });
}

// ---------------------------------------------------------------------------
// isolates
// ---------------------------------------------------------------------------

/// An isolate and the VUs that share it.
struct Engine {
    /// Held together with the isolate, whose own lock lets one thread keep the
    /// others waiting for as long as it likes.
    turn: Mutex<()>,
    isolate: v8::SharedIsolate,
    /// Heap for each VU.
    memory_limit: usize,
    vus: AtomicUsize,
    shared: bool,
    /// Heap in use after the last forced collection.
    collected: AtomicUsize,
    /// [`NATIVES`], in the form that contexts can share.
    natives: Vec<v8::Global<v8::FunctionTemplate>>,
}

impl Engine {
    fn new(memory_limit: usize, shared: bool) -> Result<Arc<Self>, ScriptError> {
        // The nursery defaults to 48 MiB. Scripts make little garbage per
        // iteration, so about the least that V8 allows saves memory at no
        // measured cost in throughput.
        let params = v8::CreateParams::default()
            .heap_limits(0, memory_limit)
            .set_max_young_generation_size_in_bytes(3 << 19);
        let mut isolate = v8::Isolate::new(params);
        isolate.set_host_import_module_dynamically_callback(import_dynamically);
        isolate.set_host_initialize_import_meta_object_callback(describe_module);
        isolate.set_oom_error_handler(out_of_memory);
        let natives = {
            v8::scope!(let scope, &mut isolate);
            (0..NATIVES.len() as u32)
                .map(|index| {
                    let data = v8::Integer::new_from_unsigned(scope, index);
                    let native = v8::FunctionTemplate::builder(call_native)
                        .data(data.into())
                        .constructor_behavior(v8::ConstructorBehavior::Throw)
                        .build(scope);
                    // Otherwise each function comes with an object of its own.
                    native.remove_prototype();
                    v8::Global::new(scope, native)
                })
                .collect()
        };
        // SAFETY: nothing is attached to the isolate, and no `Global` has been
        // opened.
        let isolate = unsafe { isolate.try_into_shared() }
            .map_err(|e| ScriptError::Runtime(format!("failed to create V8 isolate: {e}")))?;
        let engine = Arc::new(Engine {
            turn: Mutex::new(()),
            isolate,
            memory_limit,
            vus: AtomicUsize::new(0),
            shared,
            collected: AtomicUsize::new(0),
            natives,
        });
        engine
            .lock()
            .isolate
            .add_near_heap_limit_callback(near_heap_limit, engine.data());
        Ok(engine)
    }

    fn data(&self) -> *mut c_void {
        self as *const Engine as *mut c_void
    }

    fn vus(&self) -> usize {
        self.vus.load(Ordering::Relaxed).max(1)
    }

    fn lock(&self) -> Held<'_> {
        let turn = self.turn.lock();
        Held {
            isolate: self.isolate.lock(),
            turn,
        }
    }
}

/// An isolate locked by this thread. Fields drop in this order.
struct Held<'a> {
    isolate: v8::Locker<'a>,
    turn: MutexGuard<'a, ()>,
}

/// The isolates that VUs without a memory limit of their own share.
#[derive(Default)]
pub struct Isolates(Mutex<Vec<Arc<Engine>>>);

impl std::fmt::Debug for Isolates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Isolates")
    }
}

impl Isolates {
    fn pick(&self, memory_limit: usize) -> Result<Arc<Engine>, ScriptError> {
        // Two per core keep every core busy while some VUs wait their turn.
        static MAX: LazyLock<usize> =
            LazyLock::new(|| 2 * std::thread::available_parallelism().map_or(4, |n| n.get()));
        let mut engines = self.0.lock();
        let idlest = engines
            .iter()
            .min_by_key(|engine| engine.vus.load(Ordering::Relaxed))
            .filter(|engine| engines.len() >= *MAX || engine.vus.load(Ordering::Relaxed) == 0)
            .cloned();
        let engine = match idlest {
            Some(engine) => engine,
            None => {
                let engine = Engine::new(memory_limit, true)?;
                engines.push(Arc::clone(&engine));
                engine
            }
        };
        engine.vus.fetch_add(1, Ordering::Relaxed);
        Ok(engine)
    }
}

/// A VU's place in an isolate.
struct Seat(Arc<Engine>);

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.vus.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The VU that runs on this thread, for native functions and V8's callbacks.
struct Running<'a> {
    host: &'a HostCell,
    graph: &'a RefCell<ModuleGraph>,
    watch: &'a Watch,
    held: *mut Held<'a>,
    shared: bool,
}

thread_local! {
    static RUNNING: Cell<*const Running<'static>> = const { Cell::new(std::ptr::null()) };
}

/// `None` when no VU is running.
fn running<R>(f: impl FnOnce(&Running<'_>) -> R) -> Option<R> {
    // SAFETY: `run_guarded` sets the pointer to a local and resets it before
    // that goes away.
    unsafe { RUNNING.get().as_ref() }.map(f)
}

/// Let other VUs use the isolate while `f` blocks. `f` must not touch V8.
fn unlocked<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: as in `running`.
    let vu = unsafe { RUNNING.get().as_ref() };
    let Some(vu) = vu.filter(|vu| vu.shared) else {
        return f();
    };
    // SAFETY: `held` is a local of `run_guarded` on this thread, which is
    // waiting for the script, and so for us, to return.
    let Held { isolate, turn } = unsafe { &mut *vu.held };
    vu.watch.deadline.lock().running = false;
    let result = isolate.unlock(|| MutexGuard::unlocked(turn, f));
    let mut deadline = vu.watch.deadline.lock();
    deadline.running = true;
    if deadline.expired {
        vu.watch.handle.terminate_execution();
    }
    result
}

// ---------------------------------------------------------------------------
// V8VuScript
// ---------------------------------------------------------------------------

/// One VU's V8 context.
pub struct V8VuScript {
    context: v8::Global<v8::Context>,
    exports: v8::Global<v8::Object>,
    /// Forgets the timers that the previous call left behind.
    drop_timers: v8::Global<v8::Function>,
    vu: Vu,
    pub(crate) functions: HashSet<String>,
    devtools: Option<Attached>,
}

/// What a VU has before its context exists.
struct Vu {
    host: HostCell,
    graph: RefCell<ModuleGraph>,
    watch: Arc<Watch>,
    timeout: Duration,
    seat: Seat,
}

/// Debugged scripts may sit at a breakpoint for as long as it takes.
const DEBUG_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

impl V8VuScript {
    /// Create a context, install the standard library and evaluate the module.
    /// Without `isolates` the VU gets an isolate, and `memory_limit`, to itself.
    // shortcut: ArrayBuffer contents live outside V8's heap and are not counted
    // against `memory_limit`, add a counting allocator if scripts need it.
    pub fn new(
        source: &Source,
        name: &str,
        resolver: Arc<Resolver>,
        mut timeout: Duration,
        memory_limit: usize,
        isolates: Option<&Isolates>,
        devtools: Option<DevTools>,
    ) -> Result<Self, ScriptError> {
        init_v8();
        let engine = match isolates {
            Some(isolates) => isolates.pick(memory_limit)?,
            None => {
                let engine = Engine::new(memory_limit, false)?;
                engine.vus.fetch_add(1, Ordering::Relaxed);
                engine
            }
        };
        if matches!(devtools, Some(DevTools::Inspect(_))) {
            timeout = DEBUG_TIMEOUT;
        }
        let watch = Arc::new(Watch {
            handle: engine.isolate.thread_safe_handle(),
            deadline: Mutex::default(),
            out_of_memory: AtomicBool::new(false),
        });
        WATCHES.lock().push(Arc::downgrade(&watch));
        let vu = Vu {
            host: HostCell::new(),
            graph: RefCell::new(ModuleGraph {
                resolver: Arc::clone(&resolver),
                loaded: HashMap::new(),
                edges: HashMap::new(),
            }),
            watch,
            timeout,
            seat: Seat(engine),
        };
        let natives = &vu.seat.0.natives;
        let (context, exports, drop_timers, functions, devtools) = run_guarded(&vu, |isolate| {
            v8::scope!(let scope, isolate);
            // VUs that share an isolate must not run each other's promise
            // callbacks. The context keeps its queue alive.
            let microtasks = v8::MicrotaskQueue::new(scope, v8::MicrotasksPolicy::Auto);
            let queue: *const v8::MicrotaskQueue = &*microtasks;
            let options = v8::ContextOptions {
                microtask_queue: Some(queue.cast_mut()),
                ..Default::default()
            };
            let context = v8::Context::new(scope, options);
            let scope = &mut v8::ContextScope::new(scope, context);
            v8::tc_scope!(let tc, scope);
            let devtools = devtools.and_then(|devtools| devtools.attach(tc));
            let result = match init_module(tc, natives, source, name, devtools.as_ref()) {
                Ok(Some(loaded)) => Ok(loaded),
                Ok(None) => Err(caught(tc)),
                Err(e) => Err(e),
            };
            let (exports, functions) = match result {
                Ok(loaded) => loaded,
                Err(e) => {
                    if let Some(devtools) = devtools {
                        devtools.detach(context);
                    }
                    return Err(e);
                }
            };
            // For library code that looks at the script's `options`.
            let key = v8::String::new(tc, "__loadr_script").ok_or_else(|| caught(tc))?;
            context.global(tc).set(tc, key.into(), exports.into());
            let drop_timers = global_function(tc, "__loadr_drop_timers");
            let drop_timers = drop_timers.ok_or_else(|| caught(tc))?;
            Ok((
                v8::Global::new(tc, context),
                v8::Global::new(tc, exports),
                v8::Global::new(tc, drop_timers),
                functions,
                devtools,
            ))
        })?;
        if resolver.sources.any() {
            // Loading packages leaves megabytes of garbage in every VU. A shared
            // heap is only worth collecting again once it has doubled.
            let engine = &vu.seat.0;
            let mut held = engine.lock();
            let used = held.isolate.get_heap_statistics().used_heap_size();
            if used > 2 * engine.collected.load(Ordering::Relaxed) {
                held.isolate.low_memory_notification();
                let used = held.isolate.get_heap_statistics().used_heap_size();
                engine.collected.store(used, Ordering::Relaxed);
            }
        }
        Ok(V8VuScript {
            context,
            exports,
            drop_timers,
            vu,
            functions,
            devtools,
        })
    }
}

impl V8VuScript {
    /// Replaces the time that a call may take.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.vu.timeout = timeout;
    }

    /// The module's export `name` as JSON, `Null` if there is none.
    pub fn export(&self, name: &str) -> Result<serde_json::Value, ScriptError> {
        run_guarded(&self.vu, |isolate| {
            v8::scope_with_context!(let scope, isolate, &self.context);
            v8::tc_scope!(let tc, scope);
            let exports = v8::Local::new(tc, &self.exports);
            let value = v8::String::new(tc, name).and_then(|key| exports.get(tc, key.into()));
            match value {
                Some(value) => js_to_json(tc, value).map_err(|_| caught(tc)),
                None => Err(caught(tc)),
            }
        })
    }
}

impl Drop for V8VuScript {
    fn drop(&mut self) {
        if let Some(devtools) = self.devtools.take() {
            let mut held = self.vu.seat.0.lock();
            v8::scope_with_context!(let scope, &mut *held.isolate, &self.context);
            devtools.detach(scope.get_current_context());
        }
    }
}

impl VuScript for V8VuScript {
    fn call_function(
        &mut self,
        host: &mut dyn ScriptHost,
        name: &str,
        args: &[serde_json::Value],
    ) -> Result<serde_json::Value, ScriptError> {
        if !self.functions.contains(name) {
            return Err(ScriptError::NoSuchFunction(name.to_string()));
        }
        // SAFETY: the guard outlives the script execution and the host borrow
        // outlives the guard; scripts only run on this thread under `&mut self`.
        let _guard = unsafe { self.vu.host.attach(host) };
        run_guarded(&self.vu, |isolate| {
            v8::scope_with_context!(let scope, isolate, &self.context);
            v8::tc_scope!(let tc, scope);
            let drop_timers = v8::Local::new(tc, &self.drop_timers);
            let this = v8::undefined(tc).into();
            drop_timers.call(tc, this, &[]);
            if let Some(devtools) = &self.devtools {
                devtools.before_call();
            }
            let exports = v8::Local::new(tc, &self.exports);
            let returned = (|| {
                let key = v8::String::new(tc, name)?;
                let function: v8::Local<v8::Function> =
                    exports.get(tc, key.into())?.try_into().ok()?;
                let args = args
                    .iter()
                    .map(|arg| json_to_js(tc, arg).ok())
                    .collect::<Option<Vec<_>>>()?;
                let this = v8::undefined(tc).into();
                function.call(tc, this, &args)
            })();
            let result = match returned {
                Some(value) => settle(tc, value),
                None => Err(caught(tc)),
            };
            if let Some(devtools) = &self.devtools {
                devtools.after_call();
            }
            result
        })
    }

    fn eval(
        &mut self,
        host: &mut dyn ScriptHost,
        code: &str,
    ) -> Result<serde_json::Value, ScriptError> {
        // SAFETY: as in `call_function`.
        let _guard = unsafe { self.vu.host.attach(host) };
        run_guarded(&self.vu, |isolate| {
            v8::scope_with_context!(let scope, isolate, &self.context);
            v8::tc_scope!(let tc, scope);
            let drop_timers = v8::Local::new(tc, &self.drop_timers);
            let this = v8::undefined(tc).into();
            drop_timers.call(tc, this, &[]);
            if let Some(devtools) = &self.devtools {
                devtools.before_call();
            }
            // First try the snippet as a single expression so its value is
            // returned; fall back to statement form if it does not parse.
            let mut script = compile(
                tc,
                &format!(
                    "(function(response){{ return (\n{code}\n); }})(globalThis.__loadr_eval_response())"
                ),
            );
            if script.is_none() && !tc.has_terminated() {
                tc.reset();
                script = compile(
                    tc,
                    &format!(
                        "(function(response){{\n{code}\n}})(globalThis.__loadr_eval_response())"
                    ),
                );
            }
            let result = match script.and_then(|script| script.run(tc)) {
                Some(value) => settle(tc, value),
                None => Err(caught(tc)),
            };
            if let Some(devtools) = &self.devtools {
                devtools.after_call();
            }
            result
        })
    }

    fn has_function(&self, name: &str) -> bool {
        self.functions.contains(name)
    }
}

/// Lock the VU's isolate and run `f` with the wall-clock deadline armed, mapping
/// a forced termination to the limit that caused it.
fn run_guarded<R>(
    vu: &Vu,
    f: impl FnOnce(&mut v8::Isolate) -> Result<R, ScriptError>,
) -> Result<R, ScriptError> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            RUNNING.set(std::ptr::null());
        }
    }

    let Vu { watch, timeout, .. } = vu;
    let engine = &vu.seat.0;
    let mut held = engine.lock();
    *watch.deadline.lock() = Deadline {
        at: Some(Instant::now() + *timeout),
        expired: false,
        running: true,
    };
    let held: *mut Held<'_> = &mut held;
    let current = Running {
        host: &vu.host,
        graph: &vu.graph,
        watch,
        held,
        shared: engine.shared,
    };
    RUNNING.set((&raw const current).cast());
    let reset = Reset;
    // SAFETY: `unlocked` also uses `held`, but only from inside `f`, where it is
    // the callee and hands the isolate back before it returns.
    let isolate: &mut v8::Isolate = unsafe { &mut (*held).isolate };
    let result = f(isolate);
    drop(reset);
    let expired = std::mem::take(&mut *watch.deadline.lock()).expired;
    // Leave the isolate usable for the next call.
    isolate.cancel_terminate_execution();
    let out_of_memory = watch.out_of_memory.swap(false, Ordering::SeqCst);
    if out_of_memory {
        isolate.low_memory_notification();
        let limit = engine.memory_limit.saturating_mul(engine.vus());
        isolate.remove_near_heap_limit_callback(near_heap_limit, limit);
        isolate.add_near_heap_limit_callback(near_heap_limit, engine.data());
    }
    match result {
        Err(_) if out_of_memory => Err(ScriptError::OutOfMemory),
        _ if expired => Err(ScriptError::Timeout(*timeout)),
        result => result,
    }
}

/// Install the standard library and evaluate the user module, returning its
/// namespace and function-valued exports. `None` means a JS exception is pending.
#[allow(clippy::type_complexity)]
fn init_module<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    natives: &[v8::Global<v8::FunctionTemplate>],
    source: &Source,
    name: &str,
    devtools: Option<&Attached>,
) -> Result<Option<(v8::Local<'s, v8::Object>, HashSet<String>)>, ScriptError> {
    let evaluated = (|| {
        let global = scope.get_current_context().global(scope);
        for (name, native) in NATIVES.iter().zip(natives) {
            let function = v8::Local::new(scope, native).get_function(scope)?;
            let key = v8::String::new(scope, name)?;
            global.set(scope, key.into(), function.into())?;
        }
        for (name, source) in PRELUDE.iter() {
            let run = source.compile_function(scope, name, &[])?;
            run.call(scope, global.into(), &[])?;
            source.keep_code(|| run.create_code_cache());
        }
        let module = load_module(scope, name, source)?;
        module.instantiate_module(scope, resolve_module)?;
        if let Some(devtools) = devtools {
            devtools.pause_on_start();
        }
        Some((module, module.evaluate(scope)?))
    })();
    let Some((module, promise)) = evaluated else {
        return Ok(None);
    };
    if let Ok(promise) = v8::Local::<v8::Promise>::try_from(promise) {
        if run_timers(scope, promise).is_none() {
            return Ok(None);
        }
        match promise.state() {
            v8::PromiseState::Fulfilled => {}
            v8::PromiseState::Rejected => {
                let reason = promise.result(scope);
                return Err(exception_to_err(scope, reason));
            }
            v8::PromiseState::Pending => {
                return Err(ScriptError::Runtime(
                    "module evaluation did not complete; top-level await on values that \
                     never resolve is not supported"
                        .to_string(),
                ))
            }
        }
    }
    keep_module_code(scope, name, source);
    Ok((|| {
        let namespace = module.get_module_namespace().to_object(scope)?;
        let names = namespace.get_own_property_names(scope, Default::default())?;
        let mut functions = HashSet::new();
        for i in 0..names.length() {
            let key = names.get_index(scope, i)?;
            if namespace.get(scope, key)?.is_function() {
                functions.insert(key.to_rust_string_lossy(scope));
            }
        }
        Some((namespace, functions))
    })())
}

fn global_function<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
) -> Option<v8::Local<'s, v8::Function>> {
    let global = scope.get_current_context().global(scope);
    let key = v8::String::new(scope, name)?;
    global.get(scope, key.into())?.try_into().ok()
}

/// Handle timers and connections until `promise` settles or none are left.
/// `None` means a JS exception is pending.
fn run_timers(scope: &mut v8::PinScope<'_, '_>, promise: v8::Local<'_, v8::Promise>) -> Option<()> {
    while promise.state() == v8::PromiseState::Pending && run_next(scope)? {}
    Some(())
}

/// Handle the next timer or event, or wait a while for one; false if there is
/// nothing to wait for. V8 drains the microtask queue afterwards.
fn run_next(scope: &mut v8::PinScope<'_, '_>) -> Option<bool> {
    v8::scope!(let scope, scope);
    let next = global_function(scope, "__loadr_run_next")?;
    let this = v8::undefined(scope).into();
    Some(next.call(scope, this, &[])?.is_true())
}

fn sessions_held() -> bool {
    let host = running(|vu| vu.host.clone());
    host.is_some_and(|host| host.with_host(|h| h.sessions_held()).unwrap_or(false))
}

fn compile<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
) -> Option<v8::Local<'s, v8::Script>> {
    let source = v8::String::new(scope, source)?;
    v8::Script::compile(scope, source, None)
}

/// Let later VUs reuse the code of every module this one has loaded.
fn keep_module_code(scope: &mut v8::PinScope<'_, '_>, entry: &str, source: &Source) {
    let Ok((resolver, modules)) = graph(|graph| {
        let modules = graph.loaded.iter();
        let modules = modules.map(|(key, module)| (key.clone(), module.clone()));
        (Arc::clone(&graph.resolver), modules.collect::<Vec<_>>())
    }) else {
        return;
    };
    for (key, module) in modules {
        let file = resolver.sources.get(&key);
        let source = match &file {
            _ if key == entry => source,
            // CommonJS keeps its code in `run_commonjs`.
            Some(file) if file.is_esm.get() == Some(&true) => file,
            _ => continue,
        };
        let module = v8::Local::new(scope, module);
        source.keep_code(|| module.get_unbound_module_script(scope).create_code_cache());
    }
}

// ---------------------------------------------------------------------------
// imports
// ---------------------------------------------------------------------------

/// Bundle behind most of `node_modules.js`.
static NODE_BUNDLE: LazyLock<Source> =
    LazyLock::new(|| Source::new(include_str!("vendor/node.js")));
static HTML_BUNDLE: LazyLock<Source> =
    LazyLock::new(|| Source::new(include_str!("vendor/html.js")));
static STDLIB: LazyLock<Source> = LazyLock::new(|| Source::new(include_str!("stdlib.js")));
static DEVICES: LazyLock<Source> = LazyLock::new(|| Source::new(include_str!("vendor/devices.js")));
static BROWSER: LazyLock<Source> = LazyLock::new(|| Source::new(include_str!("browser.js")));
static EXPECT: LazyLock<Source> = LazyLock::new(|| Source::new(include_str!("expect.js")));
static RECORDER: LazyLock<Source> = LazyLock::new(|| Source::new(include_str!("recorder.js")));
static STREAMS: LazyLock<Source> = LazyLock::new(|| Source::new(include_str!("streams.js")));
static WEBCRYPTO: LazyLock<Source> = LazyLock::new(|| Source::new(include_str!("webcrypto.js")));

/// Every module a VU has loaded. Modules are keyed by
/// built-in name or absolute path.
struct ModuleGraph {
    resolver: Arc<Resolver>,
    loaded: HashMap<String, v8::Global<v8::Module>>,
    /// (importing script id, specifier) -> key in `loaded`.
    edges: HashMap<(i32, String), String>,
}

/// `f` must not call into V8.
fn graph<R>(f: impl FnOnce(&mut ModuleGraph) -> R) -> Result<R, Thrown> {
    running(|vu| f(&mut vu.graph.borrow_mut()))
        .ok_or_else(|| Thrown::Error("module graph is missing".to_string()))
}

/// Compile a module and, recursively, everything it imports. The whole graph
/// is loaded before linking because V8 forbids running CommonJS during it.
/// `None` means a JS exception is pending.
fn load_module<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    source: &Source,
) -> Option<v8::Local<'s, v8::Module>> {
    let module = source.compile_module(scope, name)?;
    let script_id = module.script_id()?;
    let global = v8::Global::new(scope, module);
    // Registered before its imports are followed, so cycles terminate.
    graph(|graph| graph.loaded.insert(name.to_string(), global)).ok()?;
    let requests = module.get_module_requests();
    for i in 0..requests.length() {
        let request = requests.get(scope, i)?.cast::<v8::ModuleRequest>();
        let specifier = request.get_specifier().to_rust_string_lossy(scope);
        match import(scope, &specifier, name) {
            Ok(key) => {
                graph(|graph| graph.edges.insert((script_id, specifier), key)).ok()?;
            }
            Err(thrown) => {
                thrown.throw(scope);
                return None;
            }
        }
    }
    Some(module)
}

/// Make sure what `specifier` refers to is loaded, and return its key.
fn import(
    scope: &mut v8::PinScope<'_, '_>,
    specifier: &str,
    referrer: &str,
) -> Result<String, Thrown> {
    let builtin = node_module(scope, specifier)?;
    let key = match builtin {
        Some(_) => specifier.to_string(),
        None => resolve_path(specifier, referrer, false)?,
    };
    if graph(|graph| graph.loaded.contains_key(&key))? {
        return Ok(key);
    }
    let source = match builtin {
        Some(source) => Arc::new(Source::new(&source)),
        None => file_as_module(scope, &key)?,
    };
    load_module(scope, &key, &source).ok_or(Thrown::Pending)?;
    Ok(key)
}

fn modules() -> Result<Arc<Resolver>, Thrown> {
    graph(|graph| Arc::clone(&graph.resolver))
}

fn resolve_path(specifier: &str, referrer: &str, require: bool) -> Result<String, Thrown> {
    if let Some(url) = remote::resolve(specifier, referrer) {
        return url.map_err(Thrown::Error);
    }
    let path = modules()?
        .resolve(specifier, referrer, require)
        .map_err(Thrown::Error)?;
    path.into_os_string()
        .into_string()
        .map_err(|path| Thrown::Error(format!("module path is not valid UTF-8: {path:?}")))
}

fn load_source(path: &str) -> Result<Arc<Source>, Thrown> {
    modules()?.sources.load(path).map_err(Thrown::Error)
}

/// A file's source as an ES module. CommonJS and JSON are run here and wrapped
/// in a module that re-exports `module.exports` and its keys, like Node does.
fn file_as_module(scope: &mut v8::PinScope<'_, '_>, path: &str) -> Result<Arc<Source>, Thrown> {
    let source = load_source(path)?;
    let is_esm = *source.is_esm.get_or_init(|| {
        v8::tc_scope!(let tc, scope);
        // `import`/`export` do not parse inside a function.
        source.compile_function(tc, path, &[]).is_none()
    });
    if is_esm {
        return Ok(source);
    }
    let exports = call_with_name(scope, "__loadr_require", path)?;
    let wrapper = as_module(scope, "__loadr_require", path, exports)?;
    Ok(Arc::new(Source::new(&wrapper)))
}

/// Source for a module that loadr provides (its own or a Node.js one), `None` for any other name.
fn node_module(scope: &mut v8::PinScope<'_, '_>, name: &str) -> Result<Option<String>, Thrown> {
    let exports = call_with_name(scope, "__loadr_node_module", name)?;
    if exports.is_undefined() {
        return Ok(None);
    }
    as_module(scope, "__loadr_node_module", name, exports).map(Some)
}

fn call_with_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    function: &str,
    name: &str,
) -> Result<Value<'s>, Thrown> {
    let global = scope.get_current_context().global(scope);
    let function: v8::Local<v8::Function> = get(scope, global, function)?
        .try_into()
        .map_err(|_| Thrown::Error(format!("{function} is not a function")))?;
    let name = string(scope, name)?;
    function
        .call(scope, global.into(), &[name])
        .ok_or(Thrown::Pending)
}

/// An ES module that re-exports `exports`, which `function(name)` returns, and
/// its keys.
fn as_module(
    scope: &mut v8::PinScope<'_, '_>,
    function: &str,
    name: &str,
    exports: Value<'_>,
) -> Result<String, Thrown> {
    let mut source = format!(
        "const m = globalThis.{function}({});\nexport default m;\n",
        json!(name)
    );
    if let (false, Ok(exports)) = (
        exports.is_array(),
        v8::Local::<v8::Object>::try_from(exports),
    ) {
        let names = exports
            .get_own_property_names(scope, Default::default())
            .ok_or(Thrown::Pending)?;
        for i in 0..names.length() {
            let name = names.get_index(scope, i).ok_or(Thrown::Pending)?;
            let name = json!(to_string(scope, name)?);
            if name != "default" {
                source.push_str(&format!(
                    "const _{i} = m[{name}];\nexport {{ _{i} as {name} }};\n"
                ));
            }
        }
    }
    Ok(source)
}

/// Link-time callback: everything was loaded by `load_module` already.
fn resolve_module<'s>(
    context: v8::Local<'s, v8::Context>,
    specifier: v8::Local<'s, v8::String>,
    _attributes: v8::Local<'s, v8::FixedArray>,
    referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);
    let specifier = specifier.to_rust_string_lossy(scope);
    let edge = (referrer.script_id()?, specifier);
    let module = graph(|graph| graph.loaded.get(graph.edges.get(&edge)?).cloned());
    Some(v8::Local::new(scope, module.ok()??))
}

/// Fills in `import.meta` when a module first uses it.
unsafe extern "C" fn describe_module(
    context: v8::Local<v8::Context>,
    module: v8::Local<v8::Module>,
    meta: v8::Local<v8::Object>,
) {
    v8::callback_scope!(unsafe scope, context);
    let mut described = || -> Result<(), Thrown> {
        let path = graph(|graph| {
            let mut loaded = graph.loaded.iter();
            let (name, _) = loaded.find(|(_, known)| **known == module)?;
            Some(graph.resolver.path_of(name))
        })?;
        let global = scope.get_current_context().global(scope);
        let describe = get(scope, global, "__loadr_describe_module")?;
        let describe = describe.cast::<v8::Function>();
        let path = string(scope, &path.unwrap_or_default())?;
        describe.call(scope, global.into(), &[meta.into(), path]);
        Ok(())
    };
    // A script that asks for more than there is gets `undefined`.
    let _ = described();
}

/// `import(specifier)`.
fn import_dynamically<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _options: v8::Local<'s, v8::Data>,
    referrer: v8::Local<'s, v8::Value>,
    specifier: v8::Local<'s, v8::String>,
    _attributes: v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>> {
    let referrer = referrer.to_rust_string_lossy(scope);
    let specifier = specifier.to_rust_string_lossy(scope);
    v8::tc_scope!(let tc, scope);
    let promise = match import(tc, &specifier, &referrer) {
        Ok(key) => (|| {
            let module = graph(|graph| graph.loaded.get(&key).cloned()).ok()??;
            let module = v8::Local::new(tc, module);
            module.instantiate_module(tc, resolve_module)?;
            let evaluated: v8::Local<v8::Promise> = module.evaluate(tc)?.try_into().ok()?;
            // Settles with the namespace once evaluation has finished.
            let namespace = v8::Function::builder(
                |_: &mut v8::PinScope<'_, '_>,
                 args: v8::FunctionCallbackArguments<'_>,
                 mut rv: v8::ReturnValue<'_, v8::Value>| rv.set(args.data()),
            )
            .data(module.get_module_namespace())
            .build(tc)?;
            evaluated.then(tc, namespace)
        })(),
        Err(thrown) => {
            thrown.throw(tc);
            None
        }
    };
    if promise.is_some() || tc.has_terminated() {
        return promise;
    }
    let reason = tc.exception()?;
    tc.reset();
    let resolver = v8::PromiseResolver::new(tc)?;
    resolver.reject(tc, reason);
    Some(resolver.get_promise(tc))
}

// ---------------------------------------------------------------------------
// results & errors
// ---------------------------------------------------------------------------

/// Resolve a returned value (waiting for a promise) to JSON. V8 has already
/// drained the microtask queue when the outermost call returned.
fn settle(
    tc: &mut v8::PinnedRef<'_, v8::TryCatch<'_, '_, v8::HandleScope<'_>>>,
    value: Value<'_>,
) -> Result<serde_json::Value, ScriptError> {
    // A termination inside a microtask does not fail the outer call.
    if tc.is_execution_terminating() {
        return Err(terminated());
    }
    let mut value = v8::Local::new(tc, value);
    if let Ok(promise) = v8::Local::<v8::Promise>::try_from(value) {
        if run_timers(tc, promise).is_none() {
            return Err(caught(tc));
        }
        if tc.is_execution_terminating() {
            return Err(terminated());
        }
        value = promise.result_if_settled(tc)?;
    }
    // The call lasts until the connections it opened are closed.
    while sessions_held() {
        match run_next(tc) {
            Some(true) => {}
            Some(false) => break,
            None => return Err(caught(tc)),
        }
        if tc.is_execution_terminating() {
            return Err(terminated());
        }
    }
    js_to_json(tc, value).map_err(|_| caught(tc))
}

trait SettledResult<'s> {
    fn result_if_settled(&self, scope: &mut v8::PinScope<'s, '_>)
        -> Result<Value<'s>, ScriptError>;
}

impl<'s> SettledResult<'s> for v8::Local<'_, v8::Promise> {
    fn result_if_settled(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
    ) -> Result<Value<'s>, ScriptError> {
        match self.state() {
            v8::PromiseState::Fulfilled => Ok(self.result(scope)),
            v8::PromiseState::Rejected => {
                let reason = self.result(scope);
                Err(exception_to_err(scope, reason))
            }
            v8::PromiseState::Pending => Err(ScriptError::Runtime(
                "async result is still pending: the returned promise never resolved \
                 (only timers and promise chains without external I/O are supported)"
                    .to_string(),
            )),
        }
    }
}

/// Placeholder that `run_guarded` replaces with the limit that was hit.
fn terminated() -> ScriptError {
    ScriptError::Runtime("script execution was terminated".to_string())
}

/// Map the exception held by a `TryCatch` to a `ScriptError`.
fn caught(tc: &mut v8::PinnedRef<'_, v8::TryCatch<'_, '_, v8::HandleScope<'_>>>) -> ScriptError {
    if tc.has_terminated() {
        return terminated();
    }
    let Some(exception) = tc.exception() else {
        return ScriptError::Runtime("script failed without an exception".to_string());
    };
    let location = tc.message().and_then(|message| {
        let line = message.get_line_number(tc)?;
        let name = message.get_script_resource_name(tc)?;
        Some(format!("{}:{line}", name.to_rust_string_lossy(tc)))
    });
    tc.reset();
    let error = exception_to_err(tc, exception);
    match (error, location) {
        // Syntax errors have no stack frames, so say where they are.
        (ScriptError::Exception(text), Some(location)) if !text.contains('\n') => {
            ScriptError::Exception(format!("{text}\n    at {location}"))
        }
        (error, _) => error,
    }
}

fn exception_to_err(scope: &mut v8::PinScope<'_, '_>, exception: Value<'_>) -> ScriptError {
    v8::tc_scope!(let tc, scope);
    if exception.is_native_error() {
        // V8's `stack` already starts with "Name: message".
        let stack = v8::String::new(tc, "stack")
            .and_then(|key| exception.to_object(tc)?.get(tc, key.into()))
            .filter(|stack| stack.is_string())
            .unwrap_or(exception);
        return ScriptError::Exception(stack.to_rust_string_lossy(tc).trim_end().to_string());
    }
    let description = v8::json::stringify(tc, exception)
        .map(|text| text.to_rust_string_lossy(tc))
        .unwrap_or_else(|| exception.type_repr().to_string());
    ScriptError::Exception(format!("uncaught value: {description}"))
}

// ---------------------------------------------------------------------------
// native functions
// ---------------------------------------------------------------------------

/// A failure inside a native function.
enum Thrown {
    Error(String),
    Type(String),
    Range(String),
    /// V8 already has an exception (or termination) pending.
    Pending,
}

impl Thrown {
    fn throw(self, scope: &mut v8::PinScope<'_, '_>) {
        let (text, build): (_, for<'s> fn(&v8::PinScope<'s, '_>, _) -> Value<'s>) = match self {
            Thrown::Error(text) => (text, v8::Exception::error),
            Thrown::Type(text) => (text, v8::Exception::type_error),
            Thrown::Range(text) => (text, v8::Exception::range_error),
            Thrown::Pending => return,
        };
        if let Some(text) = v8::String::new(scope, &text) {
            let exception = build(scope, text);
            scope.throw_exception(exception);
        }
    }
}

fn string<'s>(scope: &mut v8::PinScope<'s, '_>, text: &str) -> Result<Value<'s>, Thrown> {
    v8::String::new(scope, text)
        .map(Into::into)
        .ok_or_else(|| Thrown::Range("string is too long for V8".to_string()))
}

fn json_to_js<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: &serde_json::Value,
) -> Result<Value<'s>, Thrown> {
    match value {
        serde_json::Value::Null => return Ok(v8::null(scope).into()),
        serde_json::Value::Bool(value) => return Ok(v8::Boolean::new(scope, *value).into()),
        serde_json::Value::String(value) => return string(scope, value),
        serde_json::Value::Number(value) => {
            let value = value.as_f64().unwrap_or(f64::NAN);
            return Ok(v8::Number::new(scope, value).into());
        }
        // Every iteration gets one of these; larger values parse faster.
        serde_json::Value::Object(fields)
            if fields.len() <= 4 && !fields.values().any(|v| v.is_object() || v.is_array()) =>
        {
            let object = v8::Object::new(scope);
            for (key, value) in fields {
                let key = string(scope, key)?.cast::<v8::Name>();
                let value = json_to_js(scope, value)?;
                object.create_data_property(scope, key, value);
            }
            return Ok(object.into());
        }
        _ => {}
    }
    let text = string(scope, &value.to_string())?.cast::<v8::String>();
    v8::json::parse(scope, text).ok_or(Thrown::Pending)
}

/// Same contract as [`crate::convert::js_to_json`]: anything JSON cannot
/// represent becomes `Null`. Only a termination is an error.
fn js_to_json(
    scope: &mut v8::PinScope<'_, '_>,
    value: Value<'_>,
) -> Result<serde_json::Value, Thrown> {
    if value.is_null_or_undefined() {
        return Ok(serde_json::Value::Null);
    }
    v8::tc_scope!(let tc, scope);
    match v8::json::stringify(tc, value) {
        Some(text) => Ok(serde_json::from_str(&text.to_rust_string_lossy(tc)).unwrap_or_default()),
        None if tc.has_terminated() => {
            tc.rethrow();
            Err(Thrown::Pending)
        }
        None => {
            if tc.has_caught() {
                tracing::warn!("script value could not be converted to JSON");
            }
            Ok(serde_json::Value::Null)
        }
    }
}

fn to_string(scope: &mut v8::PinScope<'_, '_>, value: Value<'_>) -> Result<String, Thrown> {
    let text = value.to_string(scope).ok_or(Thrown::Pending)?;
    Ok(text.to_rust_string_lossy(scope))
}

/// `None` for a missing, `undefined` or `null` argument.
fn opt_string(
    scope: &mut v8::PinScope<'_, '_>,
    value: Value<'_>,
) -> Result<Option<String>, Thrown> {
    if value.is_null_or_undefined() {
        return Ok(None);
    }
    to_string(scope, value).map(Some)
}

/// Raw bytes of a string, byte array, typed array or `ArrayBuffer`.
fn to_bytes(scope: &mut v8::PinScope<'_, '_>, value: Value<'_>) -> Result<Vec<u8>, Thrown> {
    if value.is_string() {
        return Ok(value.to_rust_string_lossy(scope).into_bytes());
    }
    if let Ok(array) = v8::Local::<v8::Array>::try_from(value) {
        return (0..array.length())
            .map(|i| {
                let item = array.get_index(scope, i).ok_or(Thrown::Pending)?;
                let n = item.number_value(scope).ok_or(Thrown::Pending)?;
                if (0.0..=255.0).contains(&n) {
                    Ok(n as u8)
                } else {
                    Err(Thrown::Type(globals::BAD_BYTE.to_string()))
                }
            })
            .collect();
    }
    let view = if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
        v8::Uint8Array::new(scope, buffer, 0, buffer.byte_length()).map(Into::into)
    } else {
        v8::Local::<v8::ArrayBufferView>::try_from(value).ok()
    };
    let view: v8::Local<v8::ArrayBufferView> =
        view.ok_or_else(|| Thrown::Type(globals::NOT_BYTES.to_string()))?;
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    Ok(bytes)
}

fn from_bytes<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: Vec<u8>) -> Result<Value<'s>, Thrown> {
    let len = bytes.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);
    v8::Uint8Array::new(scope, buffer, 0, len)
        .map(Into::into)
        .ok_or(Thrown::Pending)
}

/// Own enumerable properties as string pairs; empty for `undefined`/`null`.
fn string_pairs(
    scope: &mut v8::PinScope<'_, '_>,
    value: Value<'_>,
) -> Result<Vec<(String, String)>, Thrown> {
    if value.is_null_or_undefined() {
        return Ok(Vec::new());
    }
    let object = value.to_object(scope).ok_or(Thrown::Pending)?;
    let names = object
        .get_own_property_names(scope, Default::default())
        .ok_or(Thrown::Pending)?;
    (0..names.length())
        .map(|i| {
            let key = names.get_index(scope, i).ok_or(Thrown::Pending)?;
            let value = object.get(scope, key).ok_or(Thrown::Pending)?;
            Ok((to_string(scope, key)?, to_string(scope, value)?))
        })
        .collect()
}

fn get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'_, v8::Object>,
    key: &str,
) -> Result<Value<'s>, Thrown> {
    let key = string(scope, key)?;
    object.get(scope, key).ok_or(Thrown::Pending)
}

/// The natives `prelude.js` builds on; a function's index is its `data`.
const NATIVES: &[&str] = &[
    "__loadr_sleep",
    "__loadr_check",
    "__loadr_group_push",
    "__loadr_group_pop",
    "__loadr_metric_add",
    "__loadr_log",
    "__loadr_env",
    "__loadr_env_names",
    "__loadr_protos",
    "__loadr_open",
    "__loadr_get_var",
    "__loadr_set_var",
    "__loadr_cookie_get",
    "__loadr_cookie_set",
    "__loadr_cookies_clear",
    "__loadr_vu_info",
    "__loadr_data_row",
    "__loadr_http",
    "__loadr_request",
    "__loadr_digest",
    "__loadr_hmac",
    "__loadr_random_bytes",
    "__loadr_uuidv4",
    "__loadr_b64encode",
    "__loadr_b64decode",
    "__loadr_resolve",
    "__loadr_load",
    "__loadr_bundle",
    "__loadr_declare_metric",
    "__loadr_http_batch",
    "__loadr_jar_header",
    "__loadr_jar_store",
    "__loadr_jar_remove",
    "__loadr_shared_length",
    "__loadr_shared_store",
    "__loadr_shared_item",
    "__loadr_file_open",
    "__loadr_file_read",
    "__loadr_csv_read",
    "__loadr_error_code",
    "__loadr_fail_test",
    "__loadr_test_options",
    "__loadr_execution",
    "__loadr_set_vu_tag",
    "__loadr_abort",
    "__loadr_secret",
    "__loadr_key_info",
    "__loadr_certificate",
    "__loadr_sign",
    "__loadr_pause",
    "__loadr_buffer_source",
    "__loadr_utf8_encode",
    "__loadr_utf8_decode",
    "__loadr_query_parse",
    "__loadr_query_format",
    "__loadr_url_parse",
    "__loadr_url_set",
    "__loadr_session_open",
    "__loadr_session_send",
    "__loadr_session_next",
    "__loadr_save_image",
    "__loadr_webcrypto",
    "__loadr_compress",
];

fn call_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let name = args
        .data()
        .uint32_value(scope)
        .and_then(|index| NATIVES.get(index as usize));
    let Some(name) = name else { return };
    match native(scope, name, &args) {
        Ok(value) => rv.set(value),
        Err(thrown) => thrown.throw(scope),
    }
}

fn native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Result<Value<'s>, Thrown> {
    let cell = running(|vu| vu.host.clone()).unwrap_or_default();
    let no_host = |_| Thrown::Error(globals::NO_HOST.to_string());
    let not_open = || Thrown::Error("the file is not open".to_string());
    match name {
        "__loadr_sleep" => {
            let seconds = args.get(0).number_value(scope).ok_or(Thrown::Pending)?;
            let left = running(|vu| {
                let at = vu.watch.deadline.lock().at;
                at.map_or(0.0, |at| {
                    at.saturating_duration_since(Instant::now()).as_secs_f64()
                })
            });
            let nap = left.map_or(seconds, |left| seconds.min(left));
            unlocked(|| cell.with_host(|h| h.sleep(nap))).map_err(no_host)?;
            if nap < seconds {
                running(|vu| {
                    vu.watch.deadline.lock().expired = true;
                    vu.watch.handle.terminate_execution();
                });
                return Err(Thrown::Pending);
            }
        }
        "__loadr_check" => {
            let name = to_string(scope, args.get(0))?;
            let pass = args.get(1).boolean_value(scope);
            let tags = string_pairs(scope, args.get(2))?;
            cell.with_host(|h| h.check(&name, pass, &tags))
                .map_err(no_host)?;
        }
        "__loadr_group_push" => {
            let name = to_string(scope, args.get(0))?;
            cell.with_host(|h| h.group_push(&name)).map_err(no_host)?;
        }
        "__loadr_group_pop" => cell.with_host(|h| h.group_pop()).map_err(no_host)?,
        "__loadr_metric_add" => {
            let name = to_string(scope, args.get(0))?;
            let kind = to_string(scope, args.get(1))?;
            let kind = globals::parse_metric_kind(&kind).map_err(Thrown::Type)?;
            let value = args.get(2).number_value(scope).ok_or(Thrown::Pending)?;
            let tags = string_pairs(scope, args.get(3))?;
            cell.with_host(|h| h.metric_add(&name, kind, value, &tags))
                .map_err(no_host)?
                .map_err(Thrown::Error)?;
        }
        "__loadr_log" => {
            let level = to_string(scope, args.get(0))?;
            let message = to_string(scope, args.get(1))?;
            globals::script_log(&cell, &level, &message);
        }
        "__loadr_env" => {
            // Without a host the module itself is being evaluated.
            let name = to_string(scope, args.get(0))?;
            let value = cell.with_host(|h| h.env_var(&name));
            let own = || env().remove(&name).filter(|_| shows_env(&name));
            if let Some(value) = value.unwrap_or_else(|_| own()) {
                return string(scope, &value);
            }
        }
        "__loadr_env_names" => {
            let own = || env().into_keys().filter(|name| shows_env(name));
            let names = cell.with_host(|h| h.env_names());
            let names = names.unwrap_or_else(|_| own().collect::<Vec<_>>());
            return json_to_js(scope, &names.into());
        }
        "__loadr_protos" => {
            let wanted = to_string(scope, args.get(0))?;
            let methods = protos::methods(&modules()?.base_dir, &wanted).map_err(Thrown::Error)?;
            return json_to_js(scope, &methods);
        }
        "__loadr_open" => {
            let path = to_string(scope, args.get(0))?;
            let mode = opt_string(scope, args.get(1))?;
            let bytes = match cell.with_host(|h| h.open_file(&path)) {
                Ok(bytes) => bytes,
                Err(_) => read_test_file(&modules()?.base_dir, &path),
            };
            let bytes = bytes.map_err(Thrown::Error)?;
            return if mode.as_deref() == Some("b") {
                from_bytes(scope, bytes)
            } else {
                string(scope, &String::from_utf8_lossy(&bytes))
            };
        }
        "__loadr_get_var" => {
            let name = to_string(scope, args.get(0))?;
            if let Some(value) = cell.with_host(|h| h.get_var(&name)).map_err(no_host)? {
                return json_to_js(scope, &value);
            }
        }
        "__loadr_set_var" => {
            let name = to_string(scope, args.get(0))?;
            let value = js_to_json(scope, args.get(1))?;
            cell.with_host(|h| h.set_var(&name, value))
                .map_err(no_host)?;
        }
        "__loadr_cookie_get" => {
            let url = to_string(scope, args.get(0))?;
            let name = to_string(scope, args.get(1))?;
            let cookie = cell.with_host(|h| h.cookie_get(&url, &name));
            if let Some(value) = cookie.map_err(no_host)? {
                return string(scope, &value);
            }
        }
        "__loadr_cookie_set" => {
            let url = to_string(scope, args.get(0))?;
            let name = to_string(scope, args.get(1))?;
            let value = to_string(scope, args.get(2))?;
            cell.with_host(|h| h.cookie_set(&url, &name, &value))
                .map_err(no_host)?;
        }
        "__loadr_cookies_clear" => cell.with_host(|h| h.cookies_clear()).map_err(no_host)?,
        "__loadr_vu_info" => {
            let (vu, iteration, scenario) = cell.with_host(|h| h.vu_info()).map_err(no_host)?;
            let info = json!({ "vu": vu, "iteration": iteration, "scenario": scenario });
            return json_to_js(scope, &info);
        }
        "__loadr_data_row" => {
            let source = to_string(scope, args.get(0))?;
            let row = cell
                .with_host(|h| h.data_row(&source))
                .map_err(no_host)?
                .map_err(Thrown::Error)?;
            return json_to_js(scope, &row);
        }
        "__loadr_http" => {
            let options = args.get(3);
            let mut call = [
                args.get(0),
                args.get(1),
                args.get(2),
                options,
                options,
                options,
                options,
            ];
            if let Ok(options) = v8::Local::<v8::Object>::try_from(options) {
                for (i, key) in ["headers", "tags", "name"].into_iter().enumerate() {
                    call[3 + i] = get(scope, options, key)?;
                }
            }
            let request = http_request(scope, call)?;
            let response = unlocked(|| cell.with_host(|h| h.http_request(request)));
            return response_object(scope, response.map_err(no_host)?);
        }
        "__loadr_request" => {
            let mut call = [args.get(0); 7];
            for (i, arg) in call.iter_mut().enumerate() {
                *arg = args.get(i as i32);
            }
            let request = http_request(scope, call)?;
            let protocol = opt_string(scope, args.get(7))?;
            let mut options = RequestOptions::default();
            if !args.get(8).is_undefined() {
                options.plugin = Some(js_to_json(scope, args.get(8))?);
            }
            let socket = js_to_json(scope, args.get(9))?;
            options.socket = Some(SocketRequest {
                read_bytes: socket["readBytes"].as_u64(),
                read_until_close: socket["readUntilClose"] == true,
                ..Default::default()
            });
            let result = unlocked(|| {
                cell.with_host(|h| h.protocol_request(request, protocol.as_deref(), options))
            });
            let (mut response, details) = result.map_err(no_host)?.map_err(Thrown::Error)?;
            let body = std::mem::take(&mut response.body);
            let object = response_object(scope, response)?;
            let object = object.to_object(scope).ok_or(Thrown::Pending)?;
            let store = v8::ArrayBuffer::new_backing_store_from_vec(body).make_shared();
            let body = v8::ArrayBuffer::with_backing_store(scope, &store).into();
            for (key, value) in [("body", body), ("details", json_to_js(scope, &details)?)] {
                let key = string(scope, key)?;
                object.set(scope, key, value).ok_or(Thrown::Pending)?;
            }
            return Ok(object.into());
        }
        "__loadr_digest" => {
            let algo = to_string(scope, args.get(0))?;
            let digest = globals::digest_bytes(&algo, &to_bytes(scope, args.get(1))?);
            let encoding = opt_string(scope, args.get(2))?;
            let text = globals::encode_digest(&algo, digest, encoding.as_deref());
            return string(scope, &text.map_err(Thrown::Type)?);
        }
        "__loadr_hmac" => {
            let algo = to_string(scope, args.get(0))?;
            let key = to_bytes(scope, args.get(1))?;
            let digest = globals::hmac_bytes(&algo, &key, &to_bytes(scope, args.get(2))?);
            let encoding = opt_string(scope, args.get(3))?;
            let text = globals::encode_digest(&algo, digest, encoding.as_deref());
            return string(scope, &text.map_err(Thrown::Type)?);
        }
        "__loadr_random_bytes" => {
            let n = args.get(0).number_value(scope).ok_or(Thrown::Pending)?;
            let bytes = globals::random_bytes(n).map_err(Thrown::Range)?;
            return from_bytes(scope, bytes);
        }
        "__loadr_uuidv4" => return string(scope, &uuid::Uuid::new_v4().to_string()),
        "__loadr_b64encode" => {
            let data = to_bytes(scope, args.get(0))?;
            let variant = opt_string(scope, args.get(1))?;
            let text = globals::b64_encode(&data, variant.as_deref()).map_err(Thrown::Type)?;
            return string(scope, &text);
        }
        "__loadr_b64decode" => {
            let data = to_string(scope, args.get(0))?;
            let variant = opt_string(scope, args.get(1))?;
            if args.get(2).is_true() {
                let bytes = globals::b64_decode_bytes(&data, variant.as_deref());
                return from_bytes(scope, bytes.map_err(Thrown::Type)?);
            }
            let text = globals::b64_decode(&data, variant.as_deref()).map_err(Thrown::Type)?;
            return string(scope, &text);
        }
        "__loadr_resolve" => {
            let specifier = to_string(scope, args.get(0))?;
            let referrer = to_string(scope, args.get(1))?;
            let path = resolve_path(&specifier, &referrer, true)?;
            return string(scope, &path);
        }
        "__loadr_load" => {
            // Scripts can call this directly, so it re-applies the path rules.
            let path = to_string(scope, args.get(0))?;
            let path = resolve_path(&path, &path, true)?;
            let source = load_source(&path)?;
            if path.ends_with(".json") {
                return source.text(scope).map(Into::into).ok_or(Thrown::Pending);
            }
            let parameters = ["exports", "require", "module", "__filename", "__dirname"];
            let run = source
                .compile_function(scope, &path, &parameters)
                .ok_or(Thrown::Pending)?;
            let values: Vec<_> = (1..=parameters.len() as i32).map(|i| args.get(i)).collect();
            run.call(scope, values[0], &values).ok_or(Thrown::Pending)?;
            source.keep_code(|| run.create_code_cache());
        }
        "__loadr_bundle" => {
            let name = to_string(scope, args.get(0))?;
            let source = match name.as_str() {
                "node" => &NODE_BUNDLE,
                "html" => &HTML_BUNDLE,
                "stdlib" => &STDLIB,
                "browser" => &BROWSER,
                "devices" => &DEVICES,
                "expect" => &EXPECT,
                "recorder" => &RECORDER,
                "webcrypto" => &WEBCRYPTO,
                "streams" => &STREAMS,
                _ => return Err(Thrown::Error(format!("unknown bundle {name}"))),
            };
            let parameters = ["exports", "require", "module"];
            let run = source
                .compile_function(scope, &format!("loadr:{name}"), &parameters)
                .ok_or(Thrown::Pending)?;
            let this = v8::undefined(scope).into();
            run.call(scope, this, &[args.get(1), args.get(2), args.get(3)])
                .ok_or(Thrown::Pending)?;
            source.keep_code(|| run.create_code_cache());
        }
        "__loadr_declare_metric" => {
            let name = to_string(scope, args.get(0))?;
            let kind = to_string(scope, args.get(1))?;
            let time = args.get(2).boolean_value(scope);
            modules()?.metrics.lock().insert(name, (kind, time));
        }
        "__loadr_http_batch" => {
            let calls = args.get(0).cast::<v8::Array>();
            let mut requests = Vec::new();
            let mut binary = Vec::new();
            for i in 0..calls.length() {
                let call = calls.get_index(scope, i).ok_or(Thrown::Pending)?;
                let call = call.cast::<v8::Array>();
                let mut args = [v8::undefined(scope).into(); 7];
                for (i, arg) in args.iter_mut().enumerate() {
                    *arg = call.get_index(scope, i as u32).ok_or(Thrown::Pending)?;
                }
                requests.push(http_request(scope, args)?);
                binary.push(match v8::Local::<v8::Object>::try_from(args[6]) {
                    Ok(options) => get(scope, options, "binary")?.is_true(),
                    Err(_) => false,
                });
            }
            let responses = unlocked(|| cell.with_host(|h| h.http_batch(requests)));
            let responses = responses.map_err(no_host)?.into_iter().zip(binary);
            let responses = responses
                .map(|(response, binary)| response_list(scope, response, binary))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(v8::Array::new_with_elements(scope, &responses).into());
        }
        "__loadr_jar_header" => {
            let jar = jar_id(scope, args.get(0));
            let url = to_string(scope, args.get(1))?;
            let header = cell.with_host(|h| h.jar_header(jar, &url));
            if let Some(header) = header.map_err(no_host)? {
                return string(scope, &header);
            }
        }
        "__loadr_jar_store" => {
            let jar = jar_id(scope, args.get(0));
            let url = to_string(scope, args.get(1))?;
            let cookie = to_string(scope, args.get(2))?;
            cell.with_host(|h| h.jar_store(jar, &url, &cookie))
                .map_err(no_host)?;
        }
        "__loadr_jar_remove" => {
            let jar = jar_id(scope, args.get(0));
            let url = to_string(scope, args.get(1))?;
            let name = opt_string(scope, args.get(2))?;
            cell.with_host(|h| h.jar_remove(jar, &url, name.as_deref()))
                .map_err(no_host)?;
        }
        "__loadr_shared_length" => {
            let name = to_string(scope, args.get(0))?;
            let length = modules()?.arrays.lock().get(&name).map(|a| a.len());
            if let Some(length) = length {
                return Ok(v8::Number::new(scope, length as f64).into());
            }
        }
        "__loadr_shared_store" => {
            let name = to_string(scope, args.get(0))?;
            let items = args.get(1).cast::<v8::Array>();
            let items: Arc<[String]> = (0..items.length())
                .map(|i| {
                    let item = items.get_index(scope, i).ok_or(Thrown::Pending)?;
                    to_string(scope, item)
                })
                .collect::<Result<_, _>>()?;
            // Another VU may have been first; everyone uses its copy.
            let modules = modules()?;
            let length = modules.arrays.lock().entry(name).or_insert(items).len();
            return Ok(v8::Number::new(scope, length as f64).into());
        }
        "__loadr_shared_item" => {
            let name = to_string(scope, args.get(0))?;
            let index = args.get(1).uint32_value(scope).ok_or(Thrown::Pending)?;
            let array = modules()?.arrays.lock().get(&name).cloned();
            if let Some(item) = array.as_ref().and_then(|a| a.get(index as usize)) {
                return string(scope, item);
            }
        }
        "__loadr_file_open" => {
            let path = to_string(scope, args.get(0))?;
            let modules = modules()?;
            return json_to_js(scope, &modules.files.open(&modules.base_dir, &path));
        }
        "__loadr_file_read" => {
            let path = to_string(scope, args.get(0))?;
            let [offset, length] = [1, 2].map(|i| args.get(i).integer_value(scope).unwrap_or(0));
            let bytes = modules()?
                .files
                .read(&path, offset as usize, length as usize);
            return from_bytes(scope, bytes.ok_or_else(not_open)?);
        }
        "__loadr_csv_read" => {
            let path = to_string(scope, args.get(0))?;
            let [offset, delimiter, width, count] =
                [1, 2, 3, 4].map(|i| args.get(i).integer_value(scope).unwrap_or(0) as usize);
            let files = &modules()?.files;
            let records = files.records(&path, offset, delimiter as u8, width, count);
            return json_to_js(scope, &records.ok_or_else(not_open)?);
        }
        "__loadr_error_code" => {
            let status = args.get(0).integer_value(scope).unwrap_or(0);
            let error = args.get(1).to_rust_string_lossy(scope);
            let error = args.get(1).is_string().then_some(error);
            let code = loadr_core::protocol::error_code(status, error.as_deref());
            return Ok(v8::Number::new(scope, code as f64).into());
        }
        "__loadr_fail_test" => {
            let reason = to_string(scope, args.get(0))?;
            cell.with_host(|h| h.fail_test(&reason)).map_err(no_host)?;
        }
        "__loadr_test_options" => {
            let options = cell.with_host(|h| h.test_options()).map_err(no_host)?;
            return json_to_js(scope, &options);
        }
        "__loadr_execution" => {
            let info = cell.with_host(|h| h.execution()).map_err(no_host)?;
            return json_to_js(scope, &info);
        }
        "__loadr_set_vu_tag" => {
            let name = to_string(scope, args.get(0))?;
            let value = opt_string(scope, args.get(1))?;
            cell.with_host(|h| h.set_vu_tag(&name, value.as_deref()))
                .map_err(no_host)?;
        }
        "__loadr_abort" => {
            let reason = to_string(scope, args.get(0))?;
            cell.with_host(|h| h.abort(&reason)).map_err(no_host)?;
        }
        "__loadr_secret" => {
            let name = to_string(scope, args.get(0))?;
            let secret = cell.with_host(|h| Ok(h.secret(&name)?.or_else(|| h.env_var(&name))));
            if let Some(secret) = secret.map_err(no_host)?.map_err(Thrown::Error)? {
                return string(scope, &secret);
            }
        }
        "__loadr_session_open" => {
            let protocol = to_string(scope, args.get(0))?;
            let options = js_to_json(scope, args.get(1))?;
            let tags = string_pairs(scope, args.get(2))?;
            let hold = args.get(3).is_true();
            let id = cell
                .with_host(|h| h.session_open(&protocol, options, tags, hold))
                .map_err(no_host)?
                .map_err(Thrown::Error)?;
            return Ok(v8::Number::new(scope, id.into()).into());
        }
        "__loadr_session_send" => {
            let id = args.get(0).uint32_value(scope).ok_or(Thrown::Pending)?;
            let kind = to_string(scope, args.get(1))?;
            let data = args.get(2);
            let payload = if data.is_undefined() {
                Payload::None
            } else if data.is_string() {
                Payload::Text(to_string(scope, data)?)
            } else if data.is_array_buffer() || data.is_array_buffer_view() {
                Payload::Binary(to_bytes(scope, data)?.into())
            } else {
                Payload::Json(js_to_json(scope, data)?)
            };
            cell.with_host(|h| h.session_send(id, SessionCommand { kind, payload }))
                .map_err(no_host)?;
        }
        "__loadr_session_next" => {
            let ms = args.get(0).number_value(scope).ok_or(Thrown::Pending)?;
            let wait = Duration::from_millis(ms.clamp(0.0, 1000.0) as u64);
            let next = unlocked(|| cell.with_host(|h| h.session_next(wait)));
            let Some((id, event)) = next.map_err(no_host)?.map_err(Thrown::Error)? else {
                return Ok(v8::undefined(scope).into());
            };
            let payload = match event.payload {
                Payload::None => v8::undefined(scope).into(),
                Payload::Text(text) => string(scope, &text)?,
                Payload::Binary(data) => from_bytes(scope, data.into())?,
                Payload::Json(value) => json_to_js(scope, &value)?,
            };
            let event = [
                v8::Number::new(scope, id.into()).into(),
                string(scope, event.kind)?,
                payload,
                v8::Boolean::new(scope, event.last).into(),
            ];
            return Ok(v8::Array::new_with_elements(scope, &event).into());
        }
        "__loadr_save_image" => {
            let path = to_string(scope, args.get(0))?;
            let data = to_string(scope, args.get(1))?;
            let data = globals::b64_decode_bytes(&data, None).map_err(Thrown::Type)?;
            cell.with_host(|h| h.save_image(&path, &data))
                .map_err(no_host)?
                .map_err(Thrown::Error)?;
        }
        "__loadr_certificate" => {
            let pem = to_bytes(scope, args.get(0))?;
            let about = crate::x509::parse(&pem).map_err(Thrown::Error)?;
            return json_to_js(scope, &about);
        }
        "__loadr_key_info" => {
            let pem = to_bytes(scope, args.get(0))?;
            let info = signing::key_info(&pem).map_err(Thrown::Error)?;
            return json_to_js(scope, &info);
        }
        "__loadr_sign" => {
            let hash = to_string(scope, args.get(0))?;
            let pem = to_bytes(scope, args.get(1))?;
            let data = to_bytes(scope, args.get(2))?;
            let pss = args.get(3).is_true();
            let signature = signing::sign(&hash, &pem, &data, pss).map_err(Thrown::Error)?;
            return from_bytes(scope, signature);
        }
        "__loadr_webcrypto" => {
            let operation = to_string(scope, args.get(0))?;
            let name = to_string(scope, args.get(1))?;
            let number = args.get(2).number_value(scope).ok_or(Thrown::Pending)?;
            let parts = (3..args.length())
                .map(|i| to_bytes(scope, args.get(i)))
                .collect::<Result<Vec<_>, _>>()?;
            let done = unlocked(|| webcrypto::run(&operation, &name, number as usize, &parts));
            return from_bytes(scope, done.map_err(Thrown::Error)?);
        }
        "__loadr_compress" => {
            let format = to_string(scope, args.get(0))?;
            let data = to_bytes(scope, args.get(1))?;
            let compressed = globals::compress(&format, &data).map_err(Thrown::Error)?;
            return from_bytes(scope, compressed);
        }
        "__loadr_pause" => {
            let ms = args.get(0).number_value(scope).ok_or(Thrown::Pending)?;
            // `clamp` passes NaN through, `as` turns it into 0.
            let pause = Duration::from_millis(ms.clamp(0.0, 50.0) as u64);
            unlocked(|| std::thread::sleep(pause));
        }
        "__loadr_buffer_source" => return string(scope, include_str!("vendor/buffer.js")),
        "__loadr_utf8_encode" => {
            let text = to_string(scope, args.get(0))?;
            return from_bytes(scope, text.into_bytes());
        }
        "__loadr_utf8_decode" => {
            let bytes = to_bytes(scope, args.get(0))?;
            let text = String::from_utf8_lossy(&bytes);
            if args.get(1).is_true() && matches!(text, std::borrow::Cow::Owned(_)) {
                return Err(Thrown::Type("the data is not valid utf-8".to_string()));
            }
            return string(scope, &text);
        }
        "__loadr_query_parse" => {
            let query = to_string(scope, args.get(0))?;
            let pairs: Vec<_> = form_urlencoded::parse(query.as_bytes()).collect();
            return json_to_js(scope, &json!(pairs));
        }
        "__loadr_query_format" => {
            let pairs = js_to_json(scope, args.get(0))?;
            let pairs: Vec<(String, String)> = serde_json::from_value(pairs).unwrap_or_default();
            let query = form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs)
                .finish();
            return string(scope, &query);
        }
        "__loadr_url_parse" => {
            let text = to_string(scope, args.get(0))?;
            let base = opt_string(scope, args.get(1))?;
            let url = match base {
                Some(base) => Url::parse(&base).and_then(|base| base.join(&text)),
                None => Url::parse(&text),
            };
            let url = url.map_err(|e| Thrown::Type(format!("Invalid URL '{text}': {e}")))?;
            return json_to_js(scope, &url_parts(&url));
        }
        "__loadr_url_set" => {
            let href = to_string(scope, args.get(0))?;
            let part = to_string(scope, args.get(1))?;
            let value = to_string(scope, args.get(2))?;
            let invalid = |e| Thrown::Type(format!("Invalid URL: {e}"));
            let mut url = Url::parse(&href).map_err(invalid)?;
            // The web's setters ignore values that do not fit, except `href`.
            let _ = match part.as_str() {
                "href" => {
                    url = Url::parse(&value).map_err(invalid)?;
                    Ok(())
                }
                "protocol" => quirks::set_protocol(&mut url, &value),
                "username" => quirks::set_username(&mut url, &value),
                "password" => quirks::set_password(&mut url, &value),
                "host" => quirks::set_host(&mut url, &value),
                "hostname" => quirks::set_hostname(&mut url, &value),
                "port" => quirks::set_port(&mut url, &value),
                "pathname" => {
                    quirks::set_pathname(&mut url, &value);
                    Ok(())
                }
                "search" => {
                    quirks::set_search(&mut url, &value);
                    Ok(())
                }
                "hash" => {
                    quirks::set_hash(&mut url, &value);
                    Ok(())
                }
                _ => Err(()),
            };
            return json_to_js(scope, &url_parts(&url));
        }
        other => return Err(Thrown::Error(format!("unknown native function {other}"))),
    }
    Ok(v8::undefined(scope).into())
}

fn url_parts(url: &Url) -> serde_json::Value {
    json!({
        "href": quirks::href(url),
        "origin": quirks::origin(url),
        "protocol": quirks::protocol(url),
        "username": quirks::username(url),
        "password": quirks::password(url),
        "host": quirks::host(url),
        "hostname": quirks::hostname(url),
        "port": quirks::port(url),
        "pathname": quirks::pathname(url),
        "search": quirks::search(url),
        "hash": quirks::hash(url),
    })
}

/// `None` (0 in scripts) is the VU's own jar.
fn jar_id(scope: &mut v8::PinScope<'_, '_>, value: Value<'_>) -> Option<u32> {
    value.uint32_value(scope).filter(|id| *id != 0)
}

/// `args` are the method, URL, body, headers, tags, metric name and the rarer options.
fn http_request<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: [Value<'s>; 7],
) -> Result<HostHttpRequest, Thrown> {
    let mut request = HostHttpRequest {
        method: to_string(scope, args[0])?,
        url: to_string(scope, args[1])?,
        headers: string_pairs(scope, args[3])?,
        tags: string_pairs(scope, args[4])?,
        name: opt_string(scope, args[5])?,
        ..Default::default()
    };
    if !args[2].is_null_or_undefined() {
        request.body = Some(to_bytes(scope, args[2])?);
    }
    if let Ok(params) = v8::Local::<v8::Object>::try_from(args[6]) {
        let jar = get(scope, params, "jar")?;
        request.jar = jar_id(scope, jar);
        let without = get(scope, params, "without_cookies")?;
        if without.is_array() {
            let names = js_to_json(scope, without)?;
            request.without_cookies = serde_json::from_value(names).unwrap_or_default();
        }
        let max_redirects = get(scope, params, "max_redirects")?;
        if max_redirects.is_number() {
            request.max_redirects = max_redirects.uint32_value(scope);
        }
        let discard = get(scope, params, "discard")?;
        if discard.is_boolean() {
            request.discard_body = Some(discard.is_true());
        }
        let expected = get(scope, params, "expected")?;
        if expected.is_array() {
            let ranges = js_to_json(scope, expected)?;
            request.expected_statuses = serde_json::from_value(ranges).ok();
        }
        let timeout = get(scope, params, "timeout")?;
        request.timeout_ms = if timeout.is_null_or_undefined() {
            None
        } else if timeout.is_number() {
            timeout.number_value(scope)
        } else if timeout.is_string() {
            let text = timeout.to_rust_string_lossy(scope);
            Some(globals::duration_ms(&text).map_err(Thrown::Type)?)
        } else {
            return Err(Thrown::Type(globals::BAD_TIMEOUT.to_string()));
        };
    }
    Ok(request)
}

fn ms_values(t: &Timings) -> [(&'static str, f64); 8] {
    [
        ("dns_ms", t.dns_ms),
        ("connect_ms", t.connect_ms),
        ("tls_ms", t.tls_ms),
        ("sending_ms", t.sending_ms),
        ("waiting_ms", t.waiting_ms),
        ("receiving_ms", t.receiving_ms),
        ("duration_ms", t.duration_ms),
        ("blocked_ms", t.blocked_ms),
    ]
}

/// The response for `prelude.js`.
fn response_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    response: HostHttpResponse,
) -> Result<Value<'s>, Thrown> {
    let mut headers = serde_json::Map::new();
    for (key, value) in response.headers {
        let key = key.to_ascii_lowercase();
        let merged = match headers.get(&key).and_then(|v| v.as_str()) {
            Some(existing) => format!("{existing}, {value}"),
            None => value,
        };
        headers.insert(key, merged.into());
    }
    let timings: serde_json::Map<_, _> = ms_values(&response.timings)
        .into_iter()
        .map(|(key, ms)| (key.to_string(), ms.into()))
        .collect();
    let value = json_to_js(
        scope,
        &json!({
            "status": response.status,
            "status_text": response.status_text,
            "headers": headers,
            "duration_ms": response.duration_ms,
            "timings": timings,
            "error": response.error,
            "url": response.url,
            "protocol": response.protocol_version,
        }),
    )?;
    // Set directly rather than through JSON: bodies can be large.
    let object = value.to_object(scope).ok_or(Thrown::Pending)?;
    let key = string(scope, "body")?;
    let body = string(scope, &String::from_utf8_lossy(&response.body))?;
    object.set(scope, key, body).ok_or(Thrown::Pending)?;
    Ok(value)
}

/// The response for `stdlib.js`, which takes it apart as the script asks for it:
/// status, status text, `name\nvalue` headers, body, error, URL, protocol, timings.
fn response_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    response: HostHttpResponse,
    binary: bool,
) -> Result<Value<'s>, Thrown> {
    let mut headers = String::new();
    for (name, value) in &response.headers {
        if !headers.is_empty() {
            headers.push('\n');
        }
        headers.extend([name.as_str(), "\n", value.as_str()]);
    }
    let body = if binary {
        let store = v8::ArrayBuffer::new_backing_store_from_vec(response.body).make_shared();
        v8::ArrayBuffer::with_backing_store(scope, &store).into()
    } else {
        string(scope, &String::from_utf8_lossy(&response.body))?
    };
    let error = match &response.error {
        Some(error) => string(scope, error)?,
        None => v8::null(scope).into(),
    };
    let mut values = vec![
        v8::Number::new(scope, response.status as f64).into(),
        string(scope, &response.status_text)?,
        string(scope, &headers)?,
        body,
        error,
        string(scope, &response.url)?,
        string(scope, &response.protocol_version)?,
    ];
    for (_, ms) in ms_values(&response.timings) {
        values.push(v8::Number::new(scope, ms).into());
    }
    if let Some(connection) = &response.connection {
        values.push(string(scope, connection)?);
    }
    Ok(v8::Array::new_with_elements(scope, &values).into())
}
