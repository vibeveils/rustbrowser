//! Page JavaScript for the native app: one V8 isolate per page, each on its
//! own thread, running web/runtime.js (the DOM and window APIs) plus the
//! page's scripts.
//!
//! Isolation and limits:
//!  * a fresh isolate and context per document; nothing is shared between
//!    pages, tabs or navigations
//!  * the realm is plain ECMAScript plus five host functions (send, parse,
//!    exec, resolve, random); there is no file, process or network access
//!    from JS — everything goes through messages the browser validates
//!  * heap capped at 256 MB per page; a watchdog terminates any task that
//!    runs longer than 5 s (e.g. `while(true){}`), and the page's scripts
//!    are stopped for good
//!  * messages from a page are size-limited and rate-limited

use crate::app::{AppEvent, Sink};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RUNTIME: &str = include_str!("../../web/runtime.js");
pub const HEAP_LIMIT: usize = 256 << 20;
/// ArrayBuffer memory lives outside the V8 heap; it gets its own budget.
pub const BUFFER_LIMIT: usize = 512 << 20;
pub const TASK_LIMIT_MS: u64 = 5000;
const MAX_MESSAGE: usize = 64 << 20;

pub enum JsIn {
    Msg(String),
    Stop,
}

struct Shared {
    /// ms since the epoch when the current task started; 0 when idle
    busy_since: AtomicU64,
    /// paused by the user (developer tools / JS menu)
    paused: Mutex<bool>,
    wake: std::sync::Condvar,
    stopped: AtomicBool,
    killed: AtomicBool,
    reason: Mutex<String>,
    handle: Mutex<Option<v8::IsolateHandle>>,
}

/// Owned by the tab; dropping it shuts the page's JS down.
pub struct JsPage {
    tx: Sender<JsIn>,
    shared: Arc<Shared>,
}

impl JsPage {
    pub fn send(&self, msg: String) {
        let _ = self.tx.send(JsIn::Msg(msg));
    }

    /// Freeze the page's scripts: a running task stops at its next interrupt
    /// check (even inside an endless loop); no further events or timers run.
    pub fn pause(&self) {
        *self.shared.paused.lock().unwrap() = true;
        if let Some(h) = self.shared.handle.lock().unwrap().as_ref() {
            h.request_interrupt(pause_interrupt, Arc::as_ptr(&self.shared) as *mut c_void);
        }
    }

    pub fn resume(&self) {
        *self.shared.paused.lock().unwrap() = false;
        self.shared.wake.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        *self.shared.paused.lock().unwrap()
    }
}

/// Block the JS thread while the page is paused (time paused does not count
/// towards the 5 s task limit).
fn wait_while_paused(shared: &Shared) {
    let mut p = shared.paused.lock().unwrap();
    if !*p {
        return;
    }
    let was_busy = shared.busy_since.swap(0, Ordering::SeqCst);
    while *p && !shared.stopped.load(Ordering::SeqCst) {
        p = shared.wake.wait(p).unwrap();
    }
    if was_busy != 0 {
        shared.busy_since.store(now_ms(), Ordering::SeqCst);
    }
}

unsafe extern "C" fn pause_interrupt(_isolate: v8::UnsafeRawIsolatePtr, data: *mut c_void) {
    // SAFETY: data is the page's Shared, kept alive by the JS thread
    wait_while_paused(&*(data as *const Shared));
}

impl Drop for JsPage {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        *self.shared.paused.lock().unwrap() = false;
        self.shared.wake.notify_all();
        let _ = self.tx.send(JsIn::Stop);
        if self.shared.busy_since.load(Ordering::SeqCst) != 0 {
            if let Some(h) = self.shared.handle.lock().unwrap().as_ref() {
                h.terminate_execution();
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

static INIT: OnceLock<()> = OnceLock::new();
static PAGES: OnceLock<Mutex<Vec<Weak<Shared>>>> = OnceLock::new();

fn init() {
    INIT.get_or_init(|| {
        // Code generation from strings (eval, new Function) stays enabled:
        // the web platform allows it, and the realm has no privileges.
        v8::V8::set_flags_from_string("--stack-size=900 --no-expose-gc");
        let platform = v8::new_default_platform(0, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
        PAGES.get_or_init(|| Mutex::new(Vec::new()));
        // watchdog: terminate tasks that run too long
        std::thread::Builder::new()
            .name("js-watchdog".into())
            .spawn(|| loop {
                std::thread::sleep(Duration::from_millis(200));
                let now = now_ms();
                let mut list = PAGES.get().unwrap().lock().unwrap();
                list.retain(|w| w.strong_count() > 0);
                for w in list.iter() {
                    if let Some(s) = w.upgrade() {
                        let b = s.busy_since.load(Ordering::SeqCst);
                        if b != 0 && now.saturating_sub(b) > TASK_LIMIT_MS && !s.killed.swap(true, Ordering::SeqCst) {
                            *s.reason.lock().unwrap() = format!("A script on this page was stopped because it ran for more than {} seconds.", TASK_LIMIT_MS / 1000);
                            if let Some(h) = s.handle.lock().unwrap().as_ref() {
                                h.terminate_execution();
                            }
                        }
                    }
                }
            })
            .expect("watchdog thread");
    });
}

/// Per-isolate state reachable from host callbacks.
struct HostState {
    sink: Sink,
    tab: u32,
    load: u64,
    shared: Arc<Shared>,
    sent_this_second: u32,
    second: u64,
}

extern "C" fn near_heap_limit(data: *mut c_void, current: usize, _initial: usize) -> usize {
    // SAFETY: `data` is the Arc<Shared> pointer registered in run(), alive for the isolate's lifetime
    let shared = unsafe { &*(data as *const Shared) };
    if !shared.killed.swap(true, Ordering::SeqCst) {
        *shared.reason.lock().unwrap() = format!("A script on this page was stopped because it used more than {} MB of memory.", HEAP_LIMIT >> 20);
    }
    if let Some(h) = shared.handle.lock().unwrap().as_ref() {
        h.terminate_execution();
    }
    // a little headroom so V8 can unwind
    current + (32 << 20)
}

/// Start the JS runtime for a page. `start` is the runtime's start message.
pub fn spawn(tab: u32, load: u64, start: String, sink: Sink) -> JsPage {
    init();
    let (tx, rx) = channel::<JsIn>();
    let shared = Arc::new(Shared { busy_since: AtomicU64::new(0), paused: Mutex::new(false), wake: std::sync::Condvar::new(), stopped: AtomicBool::new(false), killed: AtomicBool::new(false), reason: Mutex::new(String::new()), handle: Mutex::new(None) });
    PAGES.get().unwrap().lock().unwrap().push(Arc::downgrade(&shared));
    let sh = shared.clone();
    let _ = tx.send(JsIn::Msg(start));
    std::thread::Builder::new()
        .name(format!("js-tab{}", tab))
        .stack_size(16 << 20)
        .spawn(move || {
            let sink2 = sink.clone();
            run(tab, load, rx, sh.clone(), sink);
            if sh.killed.load(Ordering::SeqCst) {
                let reason = sh.reason.lock().unwrap().clone();
                sink2(AppEvent::JsDead { tab, load, reason });
            }
        })
        .expect("js thread");
    JsPage { tx, shared }
}

fn str_arg(scope: &mut v8::PinScope, args: &v8::FunctionCallbackArguments, i: i32) -> String {
    args.get(i).to_string(scope).map(|s| s.to_rust_string_lossy(scope)).unwrap_or_default()
}

fn host_send(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, _rv: v8::ReturnValue) {
    let msg = str_arg(scope, &args, 0);
    let st = scope.get_slot_mut::<HostState>().unwrap();
    if msg.len() > MAX_MESSAGE {
        if !st.shared.killed.swap(true, Ordering::SeqCst) {
            *st.shared.reason.lock().unwrap() = "A script on this page was stopped because it sent too much data.".into();
        }
        scope.terminate_execution();
        return;
    }
    // console spam is rate-limited; everything else is delivered
    let sec = now_ms() / 1000;
    if sec != st.second {
        st.second = sec;
        st.sent_this_second = 0;
    }
    st.sent_this_second += 1;
    if st.sent_this_second > 500 && msg.starts_with("{\"op\":\"console\"") {
        return;
    }
    (st.sink)(AppEvent::Js { tab: st.tab, load: st.load, msg });
}

fn host_parse(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    let html = str_arg(scope, &args, 0);
    let ctx = str_arg(scope, &args, 1);
    let out = engine::js::parse_fragment(&html, &ctx);
    if let Some(s) = v8::String::new(scope, &out) {
        rv.set(s.into());
    }
}

fn host_resolve(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    let base = str_arg(scope, &args, 0);
    let rel = str_arg(scope, &args, 1);
    let r = if base.is_empty() {
        engine::url::Url::parse(rel.trim()).map(|u| u.serialize())
    } else {
        engine::url::Url::parse(&base).and_then(|b| b.join(rel.trim())).map(|u| u.serialize())
    };
    let s = v8::String::new(scope, &r.unwrap_or_default()).unwrap();
    rv.set(s.into());
}

fn host_random(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    let n = args.get(0).uint32_value(scope).unwrap_or(0).min(65536) as usize;
    let mut buf = vec![0u8; n];
    let _ = getrandom::getrandom(&mut buf);
    let arr = v8::Array::new(scope, n as i32);
    for (i, b) in buf.iter().enumerate() {
        let v = v8::Integer::new(scope, *b as i32);
        arr.set_index(scope, i as u32, v.into());
    }
    rv.set(arr.into());
}

/// Run a classic script in the global scope. Returns "" or an error message.
fn host_exec(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    let code = args.get(0).to_string(scope);
    let url = str_arg(scope, &args, 1);
    let code = match code {
        Some(c) => c,
        None => return,
    };
    let result = {
        v8::tc_scope!(let tc, scope);
        let name = v8::String::new(tc, &url).unwrap();
        let origin = v8::ScriptOrigin::new(tc, name.into(), 0, 0, false, 0, None, false, false, false, None);
        let ok = match v8::Script::compile(tc, code, Some(&origin)) {
            Some(script) => script.run(tc).is_some(),
            None => false,
        };
        if ok || tc.has_terminated() {
            String::new()
        } else if let Some(exc) = tc.exception() {
            let text = exc.to_string(tc).map(|s| s.to_rust_string_lossy(tc)).unwrap_or_else(|| "Error".into());
            let at = tc.message().map(|m| format!(" ({}:{})", url, m.get_line_number(tc).unwrap_or(0))).unwrap_or_default();
            format!("{}{}", text, at)
        } else {
            String::new()
        }
    };
    let s = v8::String::new(scope, &result).unwrap();
    rv.set(s.into());
}

fn set_fn(scope: &mut v8::PinScope, obj: v8::Local<v8::Object>, name: &str, f: impl v8::MapFnTo<v8::FunctionCallback>) {
    let key = v8::String::new(scope, name).unwrap();
    let func = v8::Function::new(scope, f).unwrap();
    obj.set(scope, key.into(), func.into());
}

// ---- ArrayBuffer allocator with a per-page budget

struct Budget {
    used: AtomicU64,
    shared: Arc<Shared>,
}

fn layout(len: usize) -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(len.max(1), 16).unwrap()
}

unsafe fn budget_alloc(b: &Budget, len: usize, zeroed: bool) -> *mut c_void {
    let used = b.used.fetch_add(len as u64, Ordering::SeqCst) + len as u64;
    if used > BUFFER_LIMIT as u64 {
        b.used.fetch_sub(len as u64, Ordering::SeqCst);
        if !b.shared.killed.swap(true, Ordering::SeqCst) {
            *b.shared.reason.lock().unwrap() = format!("A script on this page was stopped because it used more than {} MB of buffer memory.", BUFFER_LIMIT >> 20);
        }
        if let Some(h) = b.shared.handle.lock().unwrap().as_ref() {
            h.terminate_execution();
        }
        return std::ptr::null_mut();
    }
    let p = if zeroed { std::alloc::alloc_zeroed(layout(len)) } else { std::alloc::alloc(layout(len)) };
    if p.is_null() {
        b.used.fetch_sub(len as u64, Ordering::SeqCst);
    }
    p as *mut c_void
}
unsafe extern "C" fn ab_allocate(b: &Budget, len: usize) -> *mut c_void {
    budget_alloc(b, len, true)
}
unsafe extern "C" fn ab_allocate_uninit(b: &Budget, len: usize) -> *mut c_void {
    budget_alloc(b, len, false)
}
unsafe extern "C" fn ab_free(b: &Budget, data: *mut c_void, len: usize) {
    if !data.is_null() {
        std::alloc::dealloc(data as *mut u8, layout(len));
        b.used.fetch_sub(len as u64, Ordering::SeqCst);
    }
}
unsafe extern "C" fn ab_drop(b: *const Budget) {
    drop(Arc::from_raw(b));
}
static AB_VTABLE: v8::RustAllocatorVtable<Budget> = v8::RustAllocatorVtable { allocate: ab_allocate, allocate_uninitialized: ab_allocate_uninit, free: ab_free, drop: ab_drop };

fn run(tab: u32, load: u64, rx: std::sync::mpsc::Receiver<JsIn>, shared: Arc<Shared>, sink: Sink) {
    let budget = Arc::into_raw(Arc::new(Budget { used: AtomicU64::new(0), shared: shared.clone() }));
    // SAFETY: the allocator owns one Arc reference, released by ab_drop
    let allocator = unsafe { v8::new_rust_allocator(budget, &AB_VTABLE) };
    let params = v8::CreateParams::default().heap_limits(0, HEAP_LIMIT).array_buffer_allocator(allocator);
    let isolate = &mut v8::Isolate::new(params);
    *shared.handle.lock().unwrap() = Some(isolate.thread_safe_handle());
    isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
    isolate.add_near_heap_limit_callback(near_heap_limit, Arc::as_ptr(&shared) as *mut c_void);
    isolate.set_slot(HostState { sink, tab, load, shared: shared.clone(), sent_this_second: 0, second: 0 });
    v8::scope!(let hs, isolate);
    let context = v8::Context::new(hs, Default::default());
    let scope = &mut v8::ContextScope::new(hs, context);

    // bootstrap the runtime: (function(host){ ... }) → {receive, tick, flush}
    let (receive, tick, flush) = {
        v8::scope!(let s, scope);
        let host = v8::Object::new(s);
        set_fn(s, host, "send", host_send);
        set_fn(s, host, "parse", host_parse);
        set_fn(s, host, "exec", host_exec);
        set_fn(s, host, "resolve", host_resolve);
        set_fn(s, host, "random", host_random);
        let src = v8::String::new(s, RUNTIME).unwrap();
        let name = v8::String::new(s, "rwb:runtime.js").unwrap();
        let origin = v8::ScriptOrigin::new(s, name.into(), 0, 0, false, 0, None, false, false, false, None);
        let f = match v8::Script::compile(s, src, Some(&origin)).and_then(|sc| sc.run(s)).and_then(|v| v8::Local::<v8::Function>::try_from(v).ok()) {
            Some(f) => f,
            None => {
                eprintln!("rwb: JS runtime failed to load");
                return;
            }
        };
        let undef = v8::undefined(s).into();
        let api = match f.call(s, undef, &[host.into()]).and_then(|v| v8::Local::<v8::Object>::try_from(v).ok()) {
            Some(a) => a,
            None => return,
        };
        let get = |s: &mut v8::PinScope, n: &str| {
            let k = v8::String::new(s, n).unwrap();
            let v = api.get(s, k.into()).unwrap();
            v8::Global::new(s, v8::Local::<v8::Function>::try_from(v).unwrap())
        };
        (get(s, "receive"), get(s, "tick"), get(s, "flush"))
    };

    let mut deadline: i64 = -1;
    loop {
        let wait = if deadline < 0 { Duration::from_secs(3600) } else { Duration::from_millis((deadline - now_ms() as i64).max(0) as u64) };
        wait_while_paused(&shared);
        if shared.stopped.load(Ordering::SeqCst) {
            break;
        }
        let first = match rx.recv_timeout(wait) {
            Ok(JsIn::Msg(m)) => Some(m),
            Ok(JsIn::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => None,
        };
        // paused while we were waiting: hold the message until resumed
        wait_while_paused(&shared);
        shared.busy_since.store(now_ms().max(1), Ordering::SeqCst);
        let started = Instant::now();
        let mut stop = false;
        {
            v8::scope!(let s, scope);
            let undef: v8::Local<v8::Value> = v8::undefined(s).into();
            let call = |s: &mut v8::PinScope, f: &v8::Global<v8::Function>, arg: Option<&str>| -> Option<f64> {
                let f = v8::Local::new(s, f);
                v8::tc_scope!(let tc, s);
                let r = match arg {
                    Some(a) => {
                        let a = v8::String::new(tc, a)?;
                        f.call(tc, undef, &[a.into()])
                    }
                    None => f.call(tc, undef, &[]),
                };
                r.and_then(|v| v.number_value(tc))
            };
            match first {
                Some(m) => {
                    call(s, &receive, Some(&m));
                    // deliver whatever else is already queued in the same task batch
                    while started.elapsed() < Duration::from_millis(50) {
                        match rx.try_recv() {
                            Ok(JsIn::Msg(m)) => {
                                call(s, &receive, Some(&m));
                            }
                            Ok(JsIn::Stop) => {
                                stop = true;
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                }
                None => {
                    call(s, &tick, None);
                }
            }
            s.perform_microtask_checkpoint();
            deadline = call(s, &flush, None).map(|d| d as i64).unwrap_or(-1);
        }
        shared.busy_since.store(0, Ordering::SeqCst);
        if stop || shared.killed.load(Ordering::SeqCst) || scope.is_execution_terminating() {
            break;
        }
    }
    *shared.handle.lock().unwrap() = None;
}
