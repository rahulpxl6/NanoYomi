//! Talks to the JVM extension host over JSON lines on stdin and stdout.
//!
//! Launches `java.exe` / `java` directly (bypassing `yomi-host.bat`), attaches children to a
//! Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), tunes JDK 25+ flags (Compact
//! Object Headers, native access, GC/heap-uncommit ratios, optional AOT cache), and supervises
//! unexpected exits with bounded auto-respawn and extension/network state replay.

use futures::channel::oneshot;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

const MAIN_CLASS: &str = "yomi.host.MainKt";
pub const MIN_HEAP_MB: u32 = 96;
const MAX_AUTO_HEAP_MB: u32 = 256;
const MAX_RESTARTS_IN_WINDOW: usize = 5;
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const RESTART_BACKOFF_MS: [u64; 5] = [250, 500, 1000, 2000, 4000];
const STDIN_QUEUE_MAX: usize = 512;
const STDIN_EVENT_MAX: usize = 384;
const MAX_NON_JSON_LOG_CHARS: usize = 512;
const MAX_STDOUT_LINE_BYTES: usize = 4 * 1024 * 1024;

static JAVA_VERSION_CACHE: LazyLock<Mutex<HashMap<PathBuf, (u32, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static AOT_TRAINING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub enum HostError {
    /// Cloudflare wants a check. Solve it in a webview with exactly this user agent.
    Challenge { url: String, user_agent: String },
    Failed(String),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            HostError::Challenge { url, .. } => write!(f, "Cloudflare challenge at {url}"),
            HostError::Failed(e) => f.write_str(e),
        }
    }
}

type Reply = Result<Value, HostError>;
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Reply>>>>;
type Watched = Arc<Mutex<HashMap<u64, Arc<AtomicU8>>>>;

/// Owns a Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so child JVMs
/// terminate immediately if the parent process crashes or is forcefully killed.
#[cfg(windows)]
struct JobObject(isize);

#[cfg(windows)]
impl JobObject {
    fn new() -> Option<Self> {
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        unsafe {
            let job = match CreateJobObjectW(None, None) {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!(target: "host", "CreateJobObjectW failed: {e}");
                    return None;
                }
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Err(e) = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) {
                tracing::warn!(target: "host", "SetInformationJobObject failed: {e}");
                let _ = windows::Win32::Foundation::CloseHandle(job);
                return None;
            }
            Some(JobObject(job.0 as isize))
        }
    }

    fn assign(&self, child: &Child) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        unsafe {
            let job = HANDLE(self.0 as *mut _);
            let proc_h = HANDLE(child.as_raw_handle());
            if let Err(e) = AssignProcessToJobObject(job, proc_h) {
                tracing::warn!(target: "host", "AssignProcessToJobObject failed: {e}");
            }
        }
    }
}

#[cfg(windows)]
impl Drop for JobObject {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(self.0 as *mut _));
        }
    }
}

#[cfg(not(windows))]
struct JobObject;

#[cfg(not(windows))]
impl JobObject {
    fn new() -> Option<Self> {
        None
    }

    fn assign(&self, _child: &Child) {}
}

struct SpawnSpec {
    bin: PathBuf,
    data_dir: PathBuf,
    heap_mb: u32,
    job: Option<JobObject>,
}

struct StdinQueueInner {
    lines: VecDeque<String>,
    shutdown: bool,
    closed: bool,
}

/// Bounded FIFO stdin queue drained by a dedicated writer thread so `Host::notify`
/// never blocks the UI thread on a full OS pipe and never starves RPC calls or `shutdown`.
struct StdinQueue {
    inner: Mutex<StdinQueueInner>,
    cv: Condvar,
}

enum StdinPop {
    Line(String),
    Shutdown,
    Closed,
}

impl StdinQueue {
    fn new() -> Self {
        StdinQueue {
            inner: Mutex::new(StdinQueueInner {
                lines: VecDeque::new(),
                shutdown: false,
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn try_push_event(&self, line: String) -> bool {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed || q.shutdown || q.lines.len() >= STDIN_EVENT_MAX {
            return false;
        }
        q.lines.push_back(line);
        self.cv.notify_one();
        true
    }

    fn try_push_call(&self, line: String) -> Result<(), &'static str> {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed || q.shutdown {
            return Err("host is shutting down");
        }
        if q.lines.len() >= STDIN_QUEUE_MAX {
            return Err("host input queue is full");
        }
        q.lines.push_back(line);
        self.cv.notify_one();
        Ok(())
    }

    fn request_shutdown(&self) {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.shutdown = true;
        self.cv.notify_one();
    }

    fn close(&self) {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.closed = true;
        self.cv.notify_all();
    }

    fn pop(&self) -> StdinPop {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(line) = q.lines.pop_front() {
                if q.shutdown {
                    return StdinPop::Shutdown;
                }
                return StdinPop::Line(line);
            }
            if q.shutdown {
                return StdinPop::Shutdown;
            }
            if q.closed {
                return StdinPop::Closed;
            }
            q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn spawn_stdin_writer(generation: u64, mut stdin: ChildStdin, queue: Arc<StdinQueue>) {
    let _ = std::thread::Builder::new().name(format!("yomi-host-stdin-{generation}")).spawn(move || {
        loop {
            match queue.pop() {
                StdinPop::Line(line) => {
                    if writeln!(stdin, "{line}").and_then(|_| stdin.flush()).is_err() {
                        queue.close();
                        break;
                    }
                }
                StdinPop::Shutdown => {
                    let _ = writeln!(stdin, "{{\"id\":0,\"op\":\"shutdown\"}}").and_then(|_| stdin.flush());
                    queue.close();
                    break;
                }
                StdinPop::Closed => break,
            }
        }
        drop(stdin);
    });
}

struct LiveProcess {
    generation: u64,
    child: Child,
    stdin: Arc<StdinQueue>,
    #[cfg(test)]
    pid: u32,
}

#[derive(Default)]
struct ReplayState {
    doh_url: Option<(u64, String)>,
    data_saver: Option<(u64, Value)>,
    mangadex_auth: Option<(u64, Value)>,
    /// Per-host `setUserAgent` overrides (`host -> (seq, payload)`).
    user_agents: HashMap<String, (u64, Value)>,
    user_agents_cleared_seq: u64,
    /// Per-host `browserOnly` marks (`host -> (seq, payload)`).
    browser_only: HashMap<String, (u64, Value)>,
    browser_only_cleared_seq: u64,
    /// Keyed by raw jar path string; stores `(replay_seq, payload)` and skips removed files/tombstones.
    loaded_jars: HashMap<String, (u64, Value)>,
    /// Tracks latest `unload` sequence per package so a stale in-flight `load` never resurrects it.
    unloaded_seq: HashMap<String, u64>,
    recent_crashes: VecDeque<Instant>,
    seq: u64,
}

struct HostInner {
    spec: SpawnSpec,
    state: Mutex<Option<LiveProcess>>,
    replay: Mutex<ReplayState>,
    /// Requests from extensions that drive a WebView (persistent across host respawns).
    wv_tx: futures::channel::mpsc::UnboundedSender<Value>,
    webview_requests: Mutex<Option<futures::channel::mpsc::UnboundedReceiver<Value>>>,
    pending: Pending,
    /// Where each download's percent goes.
    watched: Watched,
    next_id: AtomicU64,
    shutting_down: AtomicBool,
    respawning: AtomicBool,
    auto_restart: AtomicBool,
    restart_count: AtomicU64,
    /// Monotonic generation ID assigned to each spawned child process.
    gen_seq: AtomicU64,
}

struct RespawnGuard(Arc<HostInner>);

impl Drop for RespawnGuard {
    fn drop(&mut self) {
        self.0.respawning.store(false, Ordering::Release);
    }
}

pub struct Host {
    inner: Arc<HostInner>,
}

impl Host {
    pub fn spawn(bin: &Path, data_dir: &Path, heap_mb: u32) -> std::io::Result<Arc<Host>> {
        let heap_mb = heap_mb.max(MIN_HEAP_MB);
        let spec = SpawnSpec {
            bin: bin.to_path_buf(),
            data_dir: data_dir.to_path_buf(),
            heap_mb,
            job: JobObject::new(),
        };
        let (wv_tx, wv_rx) = futures::channel::mpsc::unbounded();
        let inner = Arc::new(HostInner {
            spec,
            state: Mutex::new(None),
            replay: Mutex::new(ReplayState::default()),
            wv_tx,
            webview_requests: Mutex::new(Some(wv_rx)),
            pending: Arc::default(),
            watched: Arc::default(),
            next_id: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
            respawning: AtomicBool::new(false),
            auto_restart: AtomicBool::new(true),
            restart_count: AtomicU64::new(0),
            gen_seq: AtomicU64::new(1),
        });
        let (proc_live, stdout, stderr, aot_plan) = spawn_process(&inner.spec, 1)?;
        let generation = proc_live.generation;
        *inner.state.lock().unwrap_or_else(|e| e.into_inner()) = Some(proc_live);
        attach_io_threads(inner.clone(), generation, stdout, stderr);
        if let Some(plan) = aot_plan
            && !cfg!(test)
        {
            maybe_train_aot_async(plan);
        }
        Ok(Arc::new(Host { inner }))
    }

    /// Sends a request and waits for its reply. Safe to call from several places at once.
    pub async fn call(&self, op: &str, params: Value) -> Reply {
        let saved_load = (op == "load").then(|| params.clone());
        let saved_jar = saved_load
            .as_ref()
            .and_then(|v| v["jar"].as_str().map(str::to_owned));
        let replay_seq = {
            let mut r = self.inner.replay.lock().unwrap_or_else(|e| e.into_inner());
            r.seq = r.seq.wrapping_add(1);
            r.seq
        };
        let replay_payload = matches!(
            op,
            "setDoh" | "setDataSaver" | "setMangaDexAuth" | "setUserAgent" | "browserOnly" | "clearCookies" | "resetBrowserOnly"
        )
            .then(|| params.clone());
        let saved_unload_pkg = (op == "unload").then(|| params["pkg"].as_str().map(str::to_owned)).flatten();
        let reply = call_inner(&self.inner, op, params).await;
        if reply.is_ok() {
            let mut r = self.inner.replay.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(jar), Some(payload)) = (saved_jar, saved_load) {
                let pkg = Path::new(&jar)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(crate::extensions::package_of);
                let superseded = pkg
                    .as_deref()
                    .and_then(|p| r.unloaded_seq.get(p).copied())
                    .is_some_and(|u| replay_seq < u);
                if !superseded && r.loaded_jars.get(&jar).is_none_or(|(s, _)| replay_seq >= *s) {
                    r.loaded_jars.insert(jar, (replay_seq, payload));
                }
            } else if let Some(pkg) = saved_unload_pkg {
                if r.unloaded_seq.get(&pkg).is_none_or(|u| replay_seq >= *u) {
                    r.unloaded_seq.insert(pkg.clone(), replay_seq);
                }
                r.loaded_jars.retain(|jar, (s, _)| {
                    let same_pkg = Path::new(jar)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .and_then(crate::extensions::package_of)
                        .as_deref()
                        == Some(pkg.as_str());
                    !(same_pkg && *s <= replay_seq)
                });
            } else if let Some(p) = replay_payload {
                record_replay_state(&mut r, op, p, replay_seq);
            }
        }
        reply
    }

    /// Send the token as the request's "progress" to get its download's percent in `slot`.
    pub fn watch(&self, slot: Arc<AtomicU8>) -> u64 {
        let token = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        self.inner.watched.lock().unwrap_or_else(|e| e.into_inner()).insert(token, slot);
        token
    }

    pub fn unwatch(&self, token: u64) {
        self.inner.watched.lock().unwrap_or_else(|e| e.into_inner()).remove(&token);
    }

    /// Only the first caller gets the stream. It survives automatic host respawns.
    pub fn take_webview_requests(&self) -> Option<futures::channel::mpsc::UnboundedReceiver<Value>> {
        self.inner.webview_requests.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.spec.data_dir
    }

    pub fn notify(&self, event: &Value) {
        notify_inner(&self.inner, event);
    }

    pub async fn set_cookies(&self, url: &str, cookies: Vec<String>) -> Reply {
        self.call("setCookies", json!({ "url": url, "cookies": cookies })).await
    }

    pub async fn clear_cookies(&self) -> Reply {
        self.call("clearCookies", json!({})).await
    }

    pub async fn reset_browser_only(&self) -> Reply {
        self.call("resetBrowserOnly", json!({})).await
    }

    pub async fn set_doh(&self, url: &str) -> Reply {
        self.call("setDoh", json!({ "url": url })).await
    }

    pub async fn set_data_saver(&self, enabled: bool, quality: u32, proxy: &str, allow_http: bool) -> Reply {
        self.call("setDataSaver", json!({ "enabled": enabled, "quality": quality, "proxy": proxy, "allowHttp": allow_http })).await
    }

    pub async fn set_mangadex_auth(&self, access_token: &str, expires_at: i64) -> Reply {
        self.call("setMangaDexAuth", json!({ "accessToken": access_token, "expiresAt": expires_at })).await
    }

    /// Number of automatic crash/exit respawns performed since startup.
    #[cfg(test)]
    pub(crate) fn restart_count(&self) -> u64 {
        self.inner.restart_count.load(Ordering::Acquire)
    }

    /// Current child PID (if running).
    #[cfg(test)]
    pub(crate) fn child_pid(&self) -> Option<u32> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.pid)
    }

    #[cfg(test)]
    pub(crate) fn dummy_for_test(wv_tx: futures::channel::mpsc::UnboundedSender<Value>) -> Arc<Host> {
        Arc::new(Host {
            inner: Arc::new(HostInner {
                spec: SpawnSpec { bin: PathBuf::new(), data_dir: PathBuf::new(), heap_mb: MIN_HEAP_MB, job: None },
                state: Mutex::new(None),
                replay: Mutex::new(ReplayState::default()),
                wv_tx,
                webview_requests: Mutex::new(None),
                pending: Arc::default(),
                watched: Arc::default(),
                next_id: AtomicU64::new(1),
                shutting_down: AtomicBool::new(false),
                respawning: AtomicBool::new(false),
                auto_restart: AtomicBool::new(false),
                restart_count: AtomicU64::new(0),
                gen_seq: AtomicU64::new(1),
            }),
        })
    }

    /// Sends `shutdown` so the JVM flushes cookies/prefs and exits cleanly; force-kills only after 3.5s
    /// (matching `Main.kt`'s 3.0s coroutine drain window).
    pub fn shutdown(&self) {
        if self.inner.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(mut live) = self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        live.stdin.request_shutdown();
        for _ in 0..70 {
            if matches!(live.child.try_wait(), Ok(Some(_)) | Err(_)) {
                live.stdin.close();
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = live.child.kill();
        let _ = live.child.wait();
        live.stdin.close();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn notify_inner(inner: &Arc<HostInner>, event: &Value) {
    let line = event.to_string();
    let pushed = {
        let guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(|live| live.stdin.try_push_event(line))
    };
    if !pushed && !inner.shutting_down.load(Ordering::Acquire) {
        tracing::warn!(target: "host", "dropped host notification (queue full or host unavailable)");
    }
}

/// Removes an in-flight pending entry and sends a non-blocking `cancel` notification if the
/// caller's future is dropped before a reply arrives (e.g. reader timeout or cancelled download).
struct CancelOnDrop {
    inner: Arc<HostInner>,
    id: u64,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let removed = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id).is_some();
        if removed && !self.inner.shutting_down.load(Ordering::Acquire) {
            // Use the reserved call headroom so `cancel` is never dropped during an event burst.
            let line = json!({ "op": "cancel", "target": self.id }).to_string();
            let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(live) = guard.as_ref()
                && live.stdin.try_push_call(line).is_err()
            {
                tracing::warn!(target: "host", "failed to queue cancel for request {}", self.id);
            }
        }
    }
}

async fn call_inner(inner: &Arc<HostInner>, op: &str, mut params: Value) -> Reply {
    let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
    params["id"] = id.into();
    params["op"] = op.into();
    let line = params.to_string();
    let (tx, rx) = oneshot::channel();
    // Hold `state` while inserting into `pending` and queueing to `stdin` so an EOF drain on an
    // older generation can never drop a request that ends up written to the replacement process.
    let queued = {
        let guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(live) => {
                inner.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
                live.stdin.try_push_call(line)
            }
            None => Err("host is restarting"),
        }
    };
    if let Err(e) = queued {
        inner.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        return Err(HostError::Failed(format!("extension host is not running: {e}")));
    }
    let mut guard = CancelOnDrop { inner: inner.clone(), id, armed: true };
    let res = rx.await;
    guard.armed = false;
    res.unwrap_or_else(|_| Err(HostError::Failed("extension host dropped the request".into())))
}

fn attach_io_threads(
    inner: Arc<HostInner>,
    generation: u64,
    stdout: std::process::ChildStdout,
    stderr: std::process::ChildStderr,
) {
    let _ = std::thread::Builder::new().name(format!("yomi-host-stderr-{generation}")).spawn(move || {
        // Bytes, since Java on Windows may not write UTF-8, and stopping early would leave the host blocked on a full pipe.
        let (mut r, mut line) = (BufReader::new(stderr), Vec::new());
        while r.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            let text = String::from_utf8_lossy(&line);
            let trimmed = text.trim_end();
            if !trimmed.is_empty() {
                let short = trimmed.char_indices().nth(MAX_NON_JSON_LOG_CHARS).map_or(trimmed, |(i, _)| &trimmed[..i]);
                tracing::warn!(target: "host", "{}", crate::net::redact_log(short));
            }
            line.clear();
        }
    });

    let _ = std::thread::Builder::new().name(format!("yomi-host-stdout-{generation}")).spawn(move || {
        read_stdout_loop(stdout, &inner.wv_tx, inner.pending.clone(), inner.watched.clone());
        if inner.shutting_down.load(Ordering::Acquire) {
            tracing::info!(target: "host", "Extension host stopped cleanly.");
            fail_all_pending(&inner.pending, "extension host exited");
            return;
        }
        // Take the dead LiveProcess out of `state` *before* draining `pending` so no concurrent
        // call_inner can register into `pending` against a dead generation during backoff or pause.
        let dead = {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.as_ref().is_some_and(|live| live.generation == generation) {
                st.take()
            } else {
                None
            }
        };
        let status = if let Some(mut d) = dead {
            d.stdin.close();
            let _ = d.child.kill();
            d.child.wait().ok()
        } else {
            None
        };
        tracing::warn!(target: "host", "Extension host exited unexpectedly (gen={generation}, status={status:?}).");
        fail_all_pending(&inner.pending, "extension host exited unexpectedly; restarting");
        maybe_respawn(inner, generation);
    });
}

fn fail_all_pending(pending: &Pending, reason: &str) {
    for (_, tx) in pending.lock().unwrap_or_else(|e| e.into_inner()).drain() {
        let _ = tx.send(Err(HostError::Failed(reason.into())));
    }
}

fn maybe_respawn(inner: Arc<HostInner>, _dead_gen: u64) {
    if !inner.auto_restart.load(Ordering::Acquire) || inner.shutting_down.load(Ordering::Acquire) {
        return;
    }
    if inner.respawning.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("yomi-host-supervisor".into()).spawn(move || {
        let _guard = RespawnGuard(inner.clone());
        if inner.shutting_down.load(Ordering::Acquire) {
            return;
        }
        // If another live process is already active, do not respawn over it.
        if inner.state.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return;
        }
        let delay_ms = {
            let mut r = inner.replay.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            while r.recent_crashes.front().is_some_and(|t| now.saturating_duration_since(*t) > RESTART_WINDOW) {
                r.recent_crashes.pop_front();
            }
            if r.recent_crashes.len() >= MAX_RESTARTS_IN_WINDOW {
                tracing::error!(
                    target: "host",
                    "Extension host crashed {} times in {}s; auto-restart paused.",
                    MAX_RESTARTS_IN_WINDOW,
                    RESTART_WINDOW.as_secs()
                );
                fail_all_pending(&inner.pending, "extension host auto-restart paused after repeated crashes");
                return;
            }
            let idx = r.recent_crashes.len().min(RESTART_BACKOFF_MS.len() - 1);
            r.recent_crashes.push_back(now);
            RESTART_BACKOFF_MS[idx]
        };
        let mut slept = 0u64;
        while slept < delay_ms {
            if inner.shutting_down.load(Ordering::Acquire) {
                return;
            }
            let step = (delay_ms - slept).min(50);
            std::thread::sleep(Duration::from_millis(step));
            slept += step;
        }
        if inner.shutting_down.load(Ordering::Acquire) {
            return;
        }
        if let Some(mut dead) = inner.state.lock().unwrap_or_else(|e| e.into_inner()).take() {
            dead.stdin.close();
            let _ = dead.child.kill();
            let _ = dead.child.wait();
        }
        let next_gen = inner.gen_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let (mut new_proc, stdout, stderr, _) = match spawn_process(&inner.spec, next_gen) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(target: "host", "Extension host failed to restart: {e}");
                fail_all_pending(&inner.pending, "extension host failed to restart");
                return;
            }
        };
        {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            // Re-check shutdown under `state` lock so a concurrent `Host::shutdown()` never leaves an orphan JVM.
            if inner.shutting_down.load(Ordering::Acquire) {
                drop(st);
                new_proc.stdin.close();
                let _ = new_proc.child.kill();
                let _ = new_proc.child.wait();
                return;
            }
            *st = Some(new_proc);
            inner.restart_count.fetch_add(1, Ordering::Release);
        }
        // Release respawn guard BEFORE attaching IO threads so an immediate crash on `next_gen` can recover.
        drop(_guard);
        attach_io_threads(inner.clone(), next_gen, stdout, stderr);
        replay_state(inner);
    });
}

fn replay_host_key(params: &Value) -> String {
    let raw = params["url"]
        .as_str()
        .or_else(|| params["host"].as_str())
        .unwrap_or_default()
        .trim();
    let without_scheme = raw.split_once("://").map_or(raw, |(_, rest)| rest);
    let authority = without_scheme.split(['/', '?', '#']).next().unwrap_or(without_scheme);
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(after) = host_port.strip_prefix('[') {
        after.split_once(']').map_or(after, |(h, _)| h)
    } else if let Some((h, port)) = host_port.rsplit_once(':')
        && port.chars().all(|c| c.is_ascii_digit())
    {
        h
    } else {
        host_port
    };
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn record_replay_state(r: &mut ReplayState, op: &str, params: Value, seq: u64) {
    match op {
        "setDoh" => {
            if r.doh_url.as_ref().is_none_or(|(s, _)| seq >= *s) {
                r.doh_url = Some((seq, params["url"].as_str().unwrap_or_default().to_owned()));
            }
        }
        "setDataSaver" => {
            if r.data_saver.as_ref().is_none_or(|(s, _)| seq >= *s) {
                r.data_saver = Some((seq, params));
            }
        }
        "setMangaDexAuth" => {
            if r.mangadex_auth.as_ref().is_none_or(|(s, _)| seq >= *s) {
                r.mangadex_auth = Some((seq, params));
            }
        }
        "setUserAgent" => {
            let host = replay_host_key(&params);
            if !host.is_empty()
                && seq > r.user_agents_cleared_seq
                && r.user_agents.get(&host).is_none_or(|(s, _)| seq >= *s)
            {
                r.user_agents.insert(host, (seq, params));
            }
        }
        "browserOnly" => {
            let host = replay_host_key(&params);
            if !host.is_empty()
                && seq > r.browser_only_cleared_seq
                && r.browser_only.get(&host).is_none_or(|(s, _)| seq >= *s)
            {
                r.browser_only.insert(host, (seq, params));
            }
        }
        "clearCookies" => {
            if seq > r.user_agents_cleared_seq {
                r.user_agents_cleared_seq = seq;
            }
            r.user_agents.retain(|_, (s, _)| *s > seq);
            if seq > r.browser_only_cleared_seq {
                r.browser_only_cleared_seq = seq;
            }
            r.browser_only.retain(|_, (s, _)| *s > seq);
        }
        "resetBrowserOnly" => {
            if seq > r.browser_only_cleared_seq {
                r.browser_only_cleared_seq = seq;
            }
            r.browser_only.retain(|_, (s, _)| *s > seq);
        }
        _ => {}
    }
}

fn replay_state(inner: Arc<HostInner>) {
    let (doh, data_saver, md_auth, user_agents, browser_only, mut jars) = {
        let mut r = inner.replay.lock().unwrap_or_else(|e| e.into_inner());
        r.loaded_jars.retain(|jar, _| {
            let p = Path::new(jar);
            p.is_file() && !p.with_extension("removed").exists()
        });
        let jars: Vec<(String, Value)> = r.loaded_jars.iter().map(|(k, (_, v))| (k.clone(), v.clone())).collect();
        let uas: Vec<Value> = r.user_agents.values().map(|(_, v)| v.clone()).collect();
        let bos: Vec<Value> = r.browser_only.values().map(|(_, v)| v.clone()).collect();
        (
            r.doh_url.as_ref().map(|(_, u)| u.clone()),
            r.data_saver.as_ref().map(|(_, v)| v.clone()),
            r.mangadex_auth.as_ref().map(|(_, v)| v.clone()),
            uas,
            bos,
            jars,
        )
    };
    jars.sort_by(|a, b| a.0.cmp(&b.0));
    let mut reloaded = 0usize;
    let mut failed = 0usize;
    futures::executor::block_on(async {
        if let Some(url) = doh {
            if inner.shutting_down.load(Ordering::Acquire) {
                return;
            }
            let _ = call_inner(&inner, "setDoh", json!({ "url": url })).await;
        }
        if let Some(ds) = data_saver {
            if inner.shutting_down.load(Ordering::Acquire) {
                return;
            }
            let _ = call_inner(&inner, "setDataSaver", ds).await;
        }
        if let Some(md) = md_auth {
            if inner.shutting_down.load(Ordering::Acquire) {
                return;
            }
            let _ = call_inner(&inner, "setMangaDexAuth", md).await;
        }
        for ua in user_agents {
            if inner.shutting_down.load(Ordering::Acquire) {
                return;
            }
            let _ = call_inner(&inner, "setUserAgent", ua).await;
        }
        for bo in browser_only {
            if inner.shutting_down.load(Ordering::Acquire) {
                return;
            }
            let _ = call_inner(&inner, "browserOnly", bo).await;
        }
        for (jar, payload) in jars {
            if inner.shutting_down.load(Ordering::Acquire) {
                return;
            }
            match call_inner(&inner, "load", payload).await {
                Ok(_) => reloaded += 1,
                Err(e) => {
                    failed += 1;
                    tracing::warn!(target: "host", "failed to reload {jar} after restart: {e}");
                }
            }
        }
    });
    if !inner.shutting_down.load(Ordering::Acquire) {
        if failed == 0 {
            tracing::info!(target: "host", "Extension host restarted ({reloaded} extensions reloaded).");
        } else {
            tracing::info!(target: "host", "Extension host restarted ({reloaded} reloaded, {failed} failed).");
        }
    }
}

struct AotPlan {
    java: PathBuf,
    base_jvm_args: Vec<String>,
    classpath: String,
    cache_path: PathBuf,
    meta_path: PathBuf,
    fingerprint: String,
    gc_kind: &'static str,
    train_dir: PathBuf,
}

fn spawn_process(
    spec: &SpawnSpec,
    generation: u64,
) -> std::io::Result<(LiveProcess, std::process::ChildStdout, std::process::ChildStderr, Option<AotPlan>)> {
    let mut aot_plan = None;
    let mut cmd = if let Some(host_home) = resolve_host_home(&spec.bin) {
        let java = find_java(&host_home).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Could not find java runtime (checked bundled host/jre, JAVA_HOME, and PATH).",
            )
        })?;
        let classpath = build_classpath(&host_home)?;
        let (major, raw_ver) = java_version(&java);
        let gc_kind = if spec.heap_mb < 256 { "serial" } else { "g1" };
        let (active_aot, plan) = if major >= 25 {
            resolve_aot_cache(&host_home, &spec.data_dir, &java, &raw_ver, &classpath, spec.heap_mb, gc_kind)
        } else {
            (None, None)
        };
        aot_plan = plan;
        let args = build_jvm_args(spec.heap_mb, major, active_aot.as_deref());
        let mut c = Command::new(&java);
        c.args(&args).arg("-cp").arg(&classpath).arg(MAIN_CLASS).arg(&spec.data_dir);
        c
    } else {
        // Custom override script/executable (e.g., NANO_HOST in debug/test builds).
        let mut c = Command::new(&spec.bin);
        if let Some(jre) = spec.bin.parent().and_then(Path::parent).map(|d| d.join("jre")).filter(|j| j.exists()) {
            c.env("JAVA_HOME", jre);
        }
        c.arg(&spec.data_dir).env("YOMI_HOST_OPTS", format!("-Xmx{}m", spec.heap_mb));
        c
    };

    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Piped, not inherited: with no console of its own on Windows, the host's errors would go nowhere.
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(job) = &spec.job {
        job.assign(&child);
    }
    let stderr = child.stderr.take().expect("piped stderr");
    let stdout = child.stdout.take().expect("piped stdout");
    let stdin_pipe = child.stdin.take().expect("piped stdin");
    let stdin = Arc::new(StdinQueue::new());
    spawn_stdin_writer(generation, stdin_pipe, stdin.clone());
    #[cfg(test)]
    let pid = child.id();
    Ok((
        LiveProcess {
            generation,
            child,
            stdin,
            #[cfg(test)]
            pid,
        },
        stdout,
        stderr,
        aot_plan,
    ))
}

/// Resolves `<host_home>` when `path` is either `<host_home>` itself or `<host_home>/bin/yomi-host[.bat]`,
/// provided `<host_home>/lib` contains `yomi-host.jar`.
fn resolve_host_home(path: &Path) -> Option<PathBuf> {
    if path.is_dir() && path.join("lib/yomi-host.jar").is_file() {
        return Some(path.to_path_buf());
    }
    let parent = path.parent()?;
    if parent.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin"))
        && let Some(home) = parent.parent()
        && home.join("lib/yomi-host.jar").is_file()
    {
        return Some(home.to_path_buf());
    }
    None
}

fn find_java(host_home: &Path) -> Option<PathBuf> {
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    let bundled = host_home.join("jre/bin").join(exe);
    if bundled.is_file() {
        return Some(bundled);
    }
    if let Some(jh) = std::env::var_os("JAVA_HOME") {
        let trimmed = jh.to_string_lossy().trim_matches('"').to_owned();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed).join("bin").join(exe);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(exe);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn parse_major_version(raw: &str) -> u32 {
    let clean = raw.trim().trim_matches('"');
    let mut parts = clean.split(['.', '-', '_', '+']);
    let first = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(17);
    if first == 1 {
        parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(8)
    } else {
        first
    }
}

/// Reads `<java_home>/release` without spawning a subprocess; falls back to `java -version` only if missing.
fn java_version(java_exe: &Path) -> (u32, String) {
    if let Some(cached) = JAVA_VERSION_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(java_exe) {
        return cached.clone();
    }
    let from_release = java_exe
        .parent()
        .and_then(Path::parent)
        .map(|home| home.join("release"))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|txt| {
            txt.lines()
                .find_map(|l| l.strip_prefix("JAVA_VERSION="))
                .map(|v| v.trim().trim_matches('"').to_owned())
        });
    let result = match from_release {
        Some(raw) => (parse_major_version(&raw), raw),
        None => {
            let mut cmd = Command::new(java_exe);
            cmd.arg("-version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
            let raw = cmd
                .output()
                .ok()
                .and_then(|out| {
                    let s = String::from_utf8_lossy(&out.stderr).into_owned();
                    let s = if s.contains("version ") { s } else { String::from_utf8_lossy(&out.stdout).into_owned() };
                    s.split('"').nth(1).map(str::to_owned)
                })
                .unwrap_or_else(|| "17".into());
            (parse_major_version(&raw), raw)
        }
    };
    JAVA_VERSION_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(java_exe.to_path_buf(), result.clone());
    result
}

/// Builds a deterministic classpath (`yomi-host.jar` first, then lexicographically sorted `.jar`s)
/// so JDK 25 AOT caches match identically across launches.
fn build_classpath(host_home: &Path) -> std::io::Result<String> {
    let lib = host_home.join("lib");
    let mut jars: Vec<PathBuf> = std::fs::read_dir(&lib)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jar")))
        .collect();
    if jars.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("no JARs found in {}", lib.display()),
        ));
    }
    jars.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        (an != "yomi-host.jar", an).cmp(&(bn != "yomi-host.jar", bn))
    });
    let sep = if cfg!(windows) { ";" } else { ":" };
    Ok(jars.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join(sep))
}

fn build_jvm_args(heap_mb: u32, java_major: u32, aot_cache: Option<&Path>) -> Vec<String> {
    let heap_mb = heap_mb.max(MIN_HEAP_MB);
    let mut args = vec![
        "-Djava.awt.headless=true".into(),
        "-Xms16m".into(),
        format!("-Xmx{heap_mb}m"),
    ];
    if heap_mb < 256 {
        args.push("-XX:+UseSerialGC".into());
        args.push("-XX:MinHeapFreeRatio=15".into());
        args.push("-XX:MaxHeapFreeRatio=35".into());
    } else {
        args.push("-XX:+UseG1GC".into());
        args.push("-XX:MinHeapFreeRatio=15".into());
        args.push("-XX:MaxHeapFreeRatio=35".into());
        args.push("-XX:G1PeriodicGCInterval=60000".into());
    }
    args.extend([
        "-XX:TieredStopAtLevel=1".into(),
        "-Xss512k".into(),
        "-XX:ReservedCodeCacheSize=24m".into(),
        "-XX:MaxMetaspaceSize=96m".into(),
        // Exit immediately on real heap/metaspace OOM so the supervisor respawns a clean JVM.
        "-XX:+ExitOnOutOfMemoryError".into(),
    ]);
    if java_major >= 22 {
        args.push("--enable-native-access=ALL-UNNAMED".into());
    }
    if java_major >= 25 {
        args.push("-XX:+UseCompactObjectHeaders".into());
        if let Some(aot) = aot_cache {
            args.push(format!("-XX:AOTCache={}", aot.display()));
        }
    }
    args
}

/// Deterministic fingerprint covering host path, JDK version string, GC family, and JAR names+sizes
/// (intentionally omits `mtime` so archive extraction/reinstall preserves cache hits).
fn aot_fingerprint(host_home: &Path, java_version: &str, gc_kind: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    let canonical_home = std::fs::canonicalize(host_home).unwrap_or_else(|_| host_home.to_path_buf());
    feed(&mut h, canonical_home.to_string_lossy().as_bytes());
    feed(&mut h, b"|");
    feed(&mut h, java_version.as_bytes());
    feed(&mut h, b"|");
    feed(&mut h, gc_kind.as_bytes());
    feed(&mut h, b"|");
    if let Ok(entries) = std::fs::read_dir(host_home.join("lib")) {
        let mut items: Vec<(String, u64)> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let p = e.path();
                if !p.is_file() || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jar")) {
                    return None;
                }
                let meta = e.metadata().ok()?;
                Some((e.file_name().to_string_lossy().into_owned(), meta.len()))
            })
            .collect();
        items.sort();
        for (name, len) in items {
            feed(&mut h, name.as_bytes());
            feed(&mut h, &len.to_le_bytes());
        }
    }
    format!("{gc_kind}-{h:016x}")
}

fn resolve_aot_cache(
    host_home: &Path,
    data_dir: &Path,
    java: &Path,
    raw_ver: &str,
    classpath: &str,
    heap_mb: u32,
    gc_kind: &'static str,
) -> (Option<PathBuf>, Option<AotPlan>) {
    let fp = aot_fingerprint(host_home, raw_ver, gc_kind);
    let fname = format!("host-{gc_kind}.aot");
    let mname = format!("host-{gc_kind}.aot.meta");
    // Prefer a build-time cache shipped beside lib/ when present and matching.
    let packaged = host_home.join(&fname);
    let packaged_meta = host_home.join(&mname);
    if packaged.is_file() && std::fs::read_to_string(&packaged_meta).is_ok_and(|s| s.trim() == fp) {
        return (Some(packaged), None);
    }
    let cache_dir = data_dir.join("host-cache");
    let cache_path = cache_dir.join(&fname);
    let meta_path = cache_dir.join(&mname);
    if cache_path.is_file() && std::fs::read_to_string(&meta_path).is_ok_and(|s| s.trim() == fp) {
        return (Some(cache_path), None);
    }
    let plan = AotPlan {
        java: java.to_path_buf(),
        base_jvm_args: build_jvm_args(heap_mb, 25, None),
        classpath: classpath.to_owned(),
        cache_path,
        meta_path,
        fingerprint: fp,
        gc_kind,
        train_dir: cache_dir.join(format!("train-{}", std::process::id())),
    };
    (None, Some(plan))
}

fn maybe_train_aot_async(plan: AotPlan) {
    if AOT_TRAINING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("yomi-host-aot".into()).spawn(move || {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                AOT_TRAINING.store(false, Ordering::Release);
            }
        }
        let _reset = Reset;
        if let Err(e) = train_aot(&plan) {
            tracing::warn!(target: "host", "JDK 25 AOT cache generation skipped: {e}");
        }
    });
}

fn train_aot(plan: &AotPlan) -> std::io::Result<()> {
    let Some(parent) = plan.cache_path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent)?;
    let my_train_name = plan.train_dir.file_name().unwrap_or_default().to_owned();
    // Clean stale temp files and orphaned `train-<old_pid>` dirs left by killed training runs.
    if let Ok(entries) = std::fs::read_dir(parent) {
        let now = std::time::SystemTime::now();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().is_some_and(|e| e == "tmp") {
                let _ = std::fs::remove_file(p);
            } else if p.is_dir()
                && entry.file_name() != my_train_name
                && entry.file_name().to_string_lossy().starts_with("train-")
                && p.metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .is_some_and(|age| age > Duration::from_secs(600))
            {
                let _ = std::fs::remove_dir_all(p);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&plan.train_dir);
    std::fs::create_dir_all(&plan.train_dir)?;
    let tmp_aot = plan.cache_path.with_extension(format!("aot.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp_aot);
    struct TrainCleanup {
        train_dir: PathBuf,
        tmp_aot: PathBuf,
        keep_tmp: bool,
    }
    impl Drop for TrainCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.train_dir);
            if !self.keep_tmp {
                let _ = std::fs::remove_file(&self.tmp_aot);
            }
        }
    }
    let mut cleanup = TrainCleanup {
        train_dir: plan.train_dir.clone(),
        tmp_aot: tmp_aot.clone(),
        keep_tmp: false,
    };
    let mut cmd = Command::new(&plan.java);
    cmd.args(&plan.base_jvm_args)
        .arg(format!("-XX:AOTCacheOutput={}", tmp_aot.display()))
        .arg("-cp")
        .arg(&plan.classpath)
        .arg(MAIN_CLASS)
        .arg(&plan.train_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let job = JobObject::new();
    let mut child = cmd.spawn()?;
    if let Some(j) = &job {
        j.assign(&child);
    }
    let stderr_handle = child.stderr.take().map(|err| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut r = BufReader::new(err);
            let mut chunk = [0u8; 512];
            while let Ok(n) = std::io::Read::read(&mut r, &mut chunk) {
                if n == 0 {
                    break;
                }
                if buf.len() < 2048 {
                    buf.extend_from_slice(&chunk[..n.min(2048 - buf.len())]);
                }
            }
            String::from_utf8_lossy(&buf).trim().to_owned()
        })
    });
    let io_thread = match (child.stdin.take(), child.stdout.take()) {
        (Some(mut stdin), Some(stdout)) => Some(std::thread::spawn(move || {
            let _ = writeln!(stdin, "{{\"id\":1,\"op\":\"setCookies\",\"url\":\"https://example.com/\",\"cookies\":[\"a=1\"]}}");
            let _ = stdin.flush();
            let mut r = BufReader::new(stdout);
            let mut buf = Vec::new();
            while r.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
                let is_reply1 = serde_json::from_slice::<Value>(&buf)
                    .ok()
                    .is_some_and(|v| v["id"].as_u64() == Some(1));
                buf.clear();
                if is_reply1 {
                    break;
                }
            }
            let _ = writeln!(stdin, "{{\"id\":2,\"op\":\"shutdown\"}}");
            let _ = stdin.flush();
            drop(stdin);
            while r.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
                buf.clear();
            }
        })),
        _ => None,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        match child.try_wait()? {
            Some(s) => break s,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                drop(job);
                let _ = child.wait();
                if let Some(h) = io_thread {
                    let _ = h.join();
                }
                let _ = stderr_handle.and_then(|h| h.join().ok());
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "AOT training timed out after 60s"));
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    if let Some(h) = io_thread {
        let _ = h.join();
    }
    let stderr_tail = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    if !status.success() || !tmp_aot.is_file() {
        return Err(std::io::Error::other(format!("training process exited with {status} ({stderr_tail})")));
    }
    let size = std::fs::metadata(&tmp_aot)?.len();
    if size == 0 {
        return Err(std::io::Error::other("training produced an empty AOT cache"));
    }
    crate::fs_util::rename_retry(&tmp_aot, &plan.cache_path)?;
    cleanup.keep_tmp = true;
    if let Err(e) = crate::fs_util::atomic_write(&plan.meta_path, plan.fingerprint.as_bytes()) {
        let _ = std::fs::remove_file(&plan.cache_path);
        return Err(e);
    }
    tracing::info!(
        target: "host",
        "Built JDK 25 AOT cache ({}, {:.1} MB) for faster next launch.",
        plan.gc_kind,
        size as f64 / (1024.0 * 1024.0)
    );
    Ok(())
}

fn read_stdout_line_capped<R: BufRead>(r: &mut R, buf: &mut Vec<u8>) -> Result<Option<bool>, std::io::Error> {
    buf.clear();
    let mut overflow = false;
    loop {
        let avail = r.fill_buf()?;
        if avail.is_empty() {
            return Ok((!buf.is_empty() || overflow).then_some(overflow));
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            if !overflow {
                let take = (pos + 1).min(MAX_STDOUT_LINE_BYTES.saturating_sub(buf.len()));
                buf.extend_from_slice(&avail[..take]);
                if take < pos + 1 {
                    overflow = true;
                }
            }
            r.consume(pos + 1);
            return Ok(Some(overflow));
        }
        let n = avail.len();
        if !overflow {
            let take = n.min(MAX_STDOUT_LINE_BYTES.saturating_sub(buf.len()));
            buf.extend_from_slice(&avail[..take]);
            if take < n {
                overflow = true;
            }
        }
        r.consume(n);
    }
}

fn extract_prefix_id(prefix: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(&prefix[..prefix.len().min(256)]).ok()?;
    let rest = text.trim_start().strip_prefix('{')?.trim_start().strip_prefix("\"id\"")?.trim_start().strip_prefix(':')?.trim_start();
    let end = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if end == 0 { None } else { rest[..end].parse::<u64>().ok() }
}

fn read_stdout_loop<R: std::io::Read>(
    stdout: R,
    wv_tx: &futures::channel::mpsc::UnboundedSender<Value>,
    reader_pending: Pending,
    reader_watched: Watched,
) {
    let mut r = BufReader::new(stdout);
    let mut buf = Vec::new();
    while let Ok(Some(overflow)) = read_stdout_line_capped(&mut r, &mut buf) {
        if overflow {
            tracing::warn!(target: "host", "discarded oversized stdout line (>{MAX_STDOUT_LINE_BYTES} bytes) from extension host");
            if let Some(id) = extract_prefix_id(&buf)
                && let Some(tx) = reader_pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)
            {
                let _ = tx.send(Err(HostError::Failed(format!("extension host reply exceeded {MAX_STDOUT_LINE_BYTES}-byte limit"))));
            }
            continue;
        }
        let line = String::from_utf8_lossy(&buf);
        match serde_json::from_str::<Value>(&line) {
            Ok(msg) => {
                if msg.get("wv").is_some_and(|v| !v.is_null()) {
                    let _ = wv_tx.unbounded_send(msg);
                } else if let Some(token) = msg["progress"].as_u64() {
                    if let Some(slot) = reader_watched.lock().unwrap_or_else(|e| e.into_inner()).get(&token) {
                        slot.store(msg["pct"].as_u64().unwrap_or(0).min(100) as u8, Ordering::Relaxed);
                    }
                } else if let Some(id) = msg["id"].as_u64()
                    && let Some(tx) = reader_pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)
                {
                    let _ = tx.send(parse_reply(msg));
                }
            }
            Err(_) => {
                let trimmed = line.trim_end();
                if !trimmed.is_empty() {
                    let short = trimmed.char_indices().nth(MAX_NON_JSON_LOG_CHARS).map_or(trimmed, |(i, _)| &trimmed[..i]);
                    tracing::warn!(target: "host", "non-JSON stdout from extension host: {}", crate::net::redact_log(short));
                }
            }
        }
        buf.clear();
    }
}

fn parse_reply(msg: Value) -> Reply {
    if let Some(c) = msg.get("challenge").filter(|v| !v.is_null()) {
        return Err(HostError::Challenge {
            url: c["url"].as_str().unwrap_or_default().into(),
            user_agent: c["userAgent"].as_str().unwrap_or_default().into(),
        });
    }
    match msg.get("error").filter(|v| !v.is_null()) {
        Some(e) => Err(HostError::Failed(e.as_str().unwrap_or("unknown host error").into())),
        None => Ok(msg["result"].clone()),
    }
}

/// Settings uses this to say when a change needs a restart.
pub static LAUNCH_HEAP_MB: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

pub const HEAP_CHOICES_MB: [u32; 4] = [96, 128, 256, 512];

/// About 1/128 of the machine's memory, kept between 96 and 256 MB.
pub fn auto_heap_mb() -> u32 {
    static CACHED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| match sysinfo::System::new() {
        Ok(mut sys) => {
            sys.refresh_memory();
            heap_for(sys.total_memory())
        }
        Err(e) => {
            tracing::warn!(target: "host", "failed to query system memory: {e}");
            128
        }
    })
}

fn heap_for(total_bytes: u64) -> u32 {
    ((total_bytes / 128 / 1024 / 1024) as u32).clamp(MIN_HEAP_MB, MAX_AUTO_HEAP_MB)
}

#[cfg(test)]
#[test]
fn heap_scales_with_memory() {
    let gb = 1024 * 1024 * 1024;
    assert_eq!(heap_for(4 * gb), 96);
    assert_eq!(heap_for(16 * gb), 128);
    assert_eq!(heap_for(64 * gb), 256);
}

/// $NANO_HOST (debug/test builds only), then a `host` folder beside the app (a packaged build), then the dev build next to this crate.
pub fn host_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("NANO_HOST") {
        if cfg!(debug_assertions) || cfg!(test) {
            return p.into();
        }
        crate::diag::record(1, "host", "Ignoring NANO_HOST override in release build.");
    }
    let packaged = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("host")));
    packaged
        .filter(|p| p.join("lib/yomi-host.jar").is_file())
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../host/build/install/yomi-host"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_parsed() {
        assert_eq!(parse_reply(json!({"id":1,"result":[1,2]})).unwrap(), json!([1, 2]));
        assert_eq!(parse_reply(json!({"id":1,"result":true,"error":null,"challenge":null})).unwrap(), json!(true));
        assert!(matches!(parse_reply(json!({"id":1,"error":"boom"})), Err(HostError::Failed(e)) if e == "boom"));
        assert!(matches!(
            parse_reply(json!({"id":1,"error":"x","challenge":{"url":"https://a/","userAgent":"UA"}})),
            Err(HostError::Challenge { url, user_agent }) if url == "https://a/" && user_agent == "UA"
        ));
    }

    #[test]
    fn jvm_args_and_version_parsing_match_jdk_tiers() {
        assert_eq!(parse_major_version("\"25.0.5.1\""), 25);
        assert_eq!(parse_major_version("21.0.4+7"), 21);
        assert_eq!(parse_major_version("1.8.0_392"), 8);

        let a17 = build_jvm_args(64, 17, None);
        assert!(a17.contains(&"-Xmx96m".to_string()));
        assert!(a17.contains(&"-Xms16m".to_string()));
        assert!(a17.contains(&"-XX:+UseSerialGC".to_string()));
        assert!(a17.contains(&"-Xss512k".to_string()));
        assert!(!a17.iter().any(|s| s.contains("enable-native-access")));
        assert!(!a17.iter().any(|s| s.contains("UseCompactObjectHeaders")));

        let a25_serial = build_jvm_args(128, 25, Some(Path::new("C:\\c\\host-serial.aot")));
        assert!(a25_serial.contains(&"-XX:+UseSerialGC".to_string()));
        assert!(a25_serial.contains(&"--enable-native-access=ALL-UNNAMED".to_string()));
        assert!(a25_serial.contains(&"-XX:+UseCompactObjectHeaders".to_string()));
        assert!(a25_serial.contains(&"-XX:AOTCache=C:\\c\\host-serial.aot".to_string()));

        let a25_g1 = build_jvm_args(256, 25, None);
        assert!(a25_g1.contains(&"-XX:+UseG1GC".to_string()));
        assert!(a25_g1.contains(&"-XX:MinHeapFreeRatio=15".to_string()));
        assert!(a25_g1.contains(&"-XX:MaxHeapFreeRatio=35".to_string()));
        assert!(a25_g1.contains(&"-XX:G1PeriodicGCInterval=60000".to_string()));
    }

    #[test]
    fn classpath_is_deterministic_with_yomi_host_first() {
        let dir = std::env::temp_dir().join(format!("yomi-host-cp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        for name in ["zeta.jar", "yomi-host.jar", "alpha.jar", "ignore.txt"] {
            std::fs::write(dir.join("lib").join(name), b"x").unwrap();
        }
        let cp = build_classpath(&dir).unwrap();
        let sep = if cfg!(windows) { ';' } else { ':' };
        let names: Vec<&str> = cp.split(sep).map(|p| Path::new(p).file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, vec!["yomi-host.jar", "alpha.jar", "zeta.jar"]);
        assert_eq!(resolve_host_home(&dir), Some(dir.clone()));
        assert_eq!(resolve_host_home(&dir.join("bin/yomi-host.bat")), Some(dir.clone()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stdout_loop_survives_invalid_utf8_and_routes_following_reply() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"\xff\xfe garbage line\n");
        raw.extend_from_slice(b"{\"id\":7,\"result\":\"bad\xffbyte\"}\n");
        raw.extend_from_slice(b"{\"id\":8,\"result\":{\"ok\":true}}\n");

        let pending: Pending = Arc::default();
        let watched: Watched = Arc::default();
        let (tx7, rx7) = oneshot::channel();
        let (tx8, rx8) = oneshot::channel();
        pending.lock().unwrap().insert(7, tx7);
        pending.lock().unwrap().insert(8, tx8);
        let (wv_tx, _wv_rx) = futures::channel::mpsc::unbounded();

        read_stdout_loop(std::io::Cursor::new(raw), &wv_tx, pending, watched);

        let r7 = futures::executor::block_on(rx7).unwrap().unwrap();
        assert_eq!(r7, json!("bad\u{fffd}byte"));
        let r8 = futures::executor::block_on(rx8).unwrap().unwrap();
        assert_eq!(r8, json!({"ok": true}));
    }

    #[test]
    fn aot_fingerprint_and_replay_state_handle_ordering_and_tombstones() {
        let dir = std::env::temp_dir().join(format!("yomi-host-aot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(dir.join("lib/yomi-host.jar"), b"abc").unwrap();

        let fp1 = aot_fingerprint(&dir, "25.0.5.1", "serial");
        let fp2 = aot_fingerprint(&dir, "25.0.5.1", "serial");
        let fp_g1 = aot_fingerprint(&dir, "25.0.5.1", "g1");
        assert_eq!(fp1, fp2);
        assert_ne!(fp1, fp_g1);

        let (hit, plan) = resolve_aot_cache(&dir, &dir.join("data"), Path::new("java"), "25.0.5.1", "cp", 128, "serial");
        assert!(hit.is_none());
        let plan = plan.unwrap();
        assert!(plan.train_dir.to_string_lossy().contains(&std::process::id().to_string()));
        std::fs::create_dir_all(plan.cache_path.parent().unwrap()).unwrap();
        std::fs::write(&plan.cache_path, b"aot").unwrap();
        std::fs::write(&plan.meta_path, &plan.fingerprint).unwrap();
        let (hit2, plan2) = resolve_aot_cache(&dir, &dir.join("data"), Path::new("java"), "25.0.5.1", "cp", 128, "serial");
        assert_eq!(hit2, Some(plan.cache_path));
        assert!(plan2.is_none());

        let mut r = ReplayState::default();
        record_replay_state(&mut r, "setDoh", json!({"url": "https://new"}), 5);
        record_replay_state(&mut r, "setDoh", json!({"url": "https://stale"}), 3);
        assert_eq!(r.doh_url.as_ref().map(|(_, u)| u.as_str()), Some("https://new"));
        record_replay_state(&mut r, "setUserAgent", json!({"url": "https://Example.COM/ch1", "userAgent": "UA-new"}), 4);
        record_replay_state(&mut r, "setUserAgent", json!({"url": "https://example.com/ch2", "userAgent": "UA-old"}), 2);
        assert_eq!(r.user_agents["example.com"].1["userAgent"], "UA-new");
        record_replay_state(&mut r, "browserOnly", json!({"url": "https://Cf.Example.COM:443/x"}), 6);
        assert!(r.browser_only.contains_key("cf.example.com"));
        record_replay_state(&mut r, "resetBrowserOnly", json!({}), 7);
        assert!(r.browser_only.is_empty());
        record_replay_state(&mut r, "browserOnly", json!({"url": "https://Again.Example.COM/x"}), 8);
        record_replay_state(&mut r, "clearCookies", json!({}), 9);
        assert!(r.browser_only.is_empty());
        assert!(r.user_agents.is_empty());
        // Out-of-order stale browserOnly/setUserAgent (seq < 9) must not resurrect after clearCookies.
        record_replay_state(&mut r, "browserOnly", json!({"url": "https://stale.example.com/x"}), 8);
        record_replay_state(&mut r, "setUserAgent", json!({"url": "https://stale.example.com/", "userAgent": "UA-stale"}), 8);
        assert!(r.browser_only.is_empty());
        assert!(r.user_agents.is_empty());
        record_replay_state(&mut r, "browserOnly", json!({"url": "https://fresh.example.com/x"}), 11);
        assert!(r.browser_only.contains_key("fresh.example.com"));
        record_replay_state(&mut r, "setUserAgent", json!({"url": "https://post-clear.example.com:443/", "userAgent": "UA-after"}), 10);
        assert_eq!(r.user_agents["post-clear.example.com"].1["userAgent"], "UA-after");
        assert_eq!(replay_host_key(&json!({"url": "https://[::1]:8080/foo"})), "::1");
        assert_eq!(replay_host_key(&json!({"url": "https://Example.COM.:443/"})), "example.com");
        assert_eq!(extract_prefix_id(br#"{"id":42,"result":"huge..."#), Some(42));
        assert_eq!(extract_prefix_id(br#"{"result":"no-id"}"#), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round_trip_and_auto_respawn_with_real_host() {
        let bin = host_bin();
        if !bin.join("lib/yomi-host.jar").is_file() && !bin.is_file() {
            tracing::info!(target: "host", "skipping: {} not built", bin.display());
            return;
        }
        let dir = std::env::temp_dir().join(format!("yomi-host-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let host = Host::spawn(&bin, &dir, 128).unwrap();
        let pid1 = host.child_pid().expect("child pid");
        let ok = futures::executor::block_on(host.set_cookies("https://example.com/", vec!["a=1; Path=/".into()]));
        assert_eq!(ok.unwrap(), json!(true));
        let doh = futures::executor::block_on(host.set_doh("https://dns.google/dns-query"));
        assert_eq!(doh.unwrap(), json!(true));
        let ua = futures::executor::block_on(host.call("setUserAgent", json!({"url": "https://example.com/test", "userAgent": "KuroTest/1.0"})));
        assert_eq!(ua.unwrap(), json!(true));
        let bo = futures::executor::block_on(host.call("browserOnly", json!({"url": "https://cf.example.com/"})));
        assert_eq!(bo.unwrap(), json!(true));
        let bad = futures::executor::block_on(host.call("nope", json!({})));
        assert!(matches!(bad, Err(HostError::Failed(e)) if e.contains("unknown op")));

        // Kill child mid-session and confirm the supervisor auto-respawns it and replays state.
        #[cfg(windows)]
        {
            let mut cmd = Command::new("taskkill");
            cmd.args(["/F", "/PID", &pid1.to_string()]);
            std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
            let _ = cmd.output();
        }
        #[cfg(not(windows))]
        let _ = Command::new("kill").args(["-9", &pid1.to_string()]).output();

        let deadline = Instant::now() + Duration::from_secs(10);
        while host.restart_count() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(host.restart_count(), 1, "host supervisor should auto-respawn after crash");
        let pid2 = host.child_pid().expect("restarted child pid");
        assert_ne!(pid1, pid2);
        let after = futures::executor::block_on(host.set_cookies("https://example.com/", vec!["b=2; Path=/".into()]));
        assert_eq!(after.unwrap(), json!(true));
        let r = host.inner.replay.lock().unwrap();
        assert_eq!(r.doh_url.as_ref().map(|(_, u)| u.as_str()), Some("https://dns.google/dns-query"));
        assert_eq!(r.user_agents["example.com"].1["userAgent"], "KuroTest/1.0");
        drop(r);

        host.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stdin_queue_reserves_headroom_for_calls_and_prioritizes_shutdown() {
        let q = StdinQueue::new();
        for i in 0..STDIN_EVENT_MAX {
            assert!(q.try_push_event(format!("ev-{i}")));
        }
        assert!(!q.try_push_event("ev-overflow".into()), "events must drop at cap without blocking");
        for i in STDIN_EVENT_MAX..STDIN_QUEUE_MAX {
            assert!(q.try_push_call(format!("call-{i}")).is_ok());
        }
        assert!(q.try_push_call("call-overflow".into()).is_err());
        assert!(matches!(q.pop(), StdinPop::Line(ref s) if s == "ev-0"));
        q.request_shutdown();
        assert!(matches!(q.pop(), StdinPop::Shutdown));
        assert!(q.try_push_call("after-shutdown".into()).is_err());
        assert!(!q.try_push_event("after-shutdown".into()));
    }

    #[test]
    fn cancel_on_drop_clears_pending_and_queues_cancel_op() {
        let (wv_tx, _wv_rx) = futures::channel::mpsc::unbounded();
        let queue = Arc::new(StdinQueue::new());
        let inner = Arc::new(HostInner {
            spec: SpawnSpec { bin: PathBuf::new(), data_dir: PathBuf::new(), heap_mb: MIN_HEAP_MB, job: None },
            state: Mutex::new(None),
            replay: Mutex::new(ReplayState::default()),
            wv_tx,
            webview_requests: Mutex::new(None),
            pending: Arc::default(),
            watched: Arc::default(),
            next_id: AtomicU64::new(10),
            shutting_down: AtomicBool::new(false),
            respawning: AtomicBool::new(false),
            auto_restart: AtomicBool::new(false),
            restart_count: AtomicU64::new(0),
            gen_seq: AtomicU64::new(1),
        });
        let dummy = Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) { &["/C", "exit 0"][..] } else { &[][..] })
            .spawn()
            .unwrap();
        let mut dummy = dummy;
        let _ = dummy.wait();
        *inner.state.lock().unwrap() = Some(LiveProcess {
            generation: 1,
            child: dummy,
            stdin: queue.clone(),
            #[cfg(test)]
            pid: 0,
        });
        let (tx, _rx) = oneshot::channel();
        inner.pending.lock().unwrap().insert(42, tx);
        {
            let _guard = CancelOnDrop { inner: inner.clone(), id: 42, armed: true };
        }
        assert!(inner.pending.lock().unwrap().is_empty());
        let StdinPop::Line(line) = queue.pop() else { panic!("expected cancel line") };
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["op"], "cancel");
        assert_eq!(parsed["target"], 42);
    }
}
