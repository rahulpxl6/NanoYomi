//! Extensions' Android WebViews, run as hidden WebKit views in one hidden window.
//! Each live view can cost a WebKit process (100+ MB), so views close when the extension is done.

use crate::host::Host;
use futures::StreamExt;
use futures::channel::{mpsc, oneshot};
use gpui::{App, AppContext, Context, IntoElement, Render, Styled, Window, div, px, size};
#[cfg(not(target_os = "linux"))]
use gpui::{Bounds, WindowBounds, WindowHandle, WindowOptions};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

static CLEARING_COOKIES: AtomicBool = AtomicBool::new(false);
static COOKIE_EPOCH: AtomicU64 = AtomicU64::new(0);
static CREATE_LOCK: LazyLock<Arc<async_lock::Mutex<()>>> = LazyLock::new(|| Arc::new(async_lock::Mutex::new(())));

/// Serializes WebView construction so Windows `wait_with_pump` never re-enters `WEB_CONTEXT.borrow_mut()`.
pub fn create_lock() -> Arc<async_lock::Mutex<()>> {
    CREATE_LOCK.clone()
}

pub struct ClearCookiesGuard;

impl Drop for ClearCookiesGuard {
    fn drop(&mut self) {
        COOKIE_EPOCH.fetch_add(1, Ordering::Release);
        CLEARING_COOKIES.store(false, Ordering::Release);
    }
}

/// Suppresses cookie sync-back to `HostCookieJar` until the returned guard is dropped.
pub fn begin_cookie_clear() -> ClearCookiesGuard {
    COOKIE_EPOCH.fetch_add(1, Ordering::Release);
    CLEARING_COOKIES.store(true, Ordering::Release);
    ClearCookiesGuard
}

/// More than this means an extension is leaking views.
// Fixed cap. Queue instead if an extension ever needs more.
const MAX_VIEWS: usize = 6;
const MAX_KNOWN_COOKIES: usize = 4096;

#[derive(Hash, PartialEq, Eq, Clone, Debug)]
struct CookieKey {
    name: String,
    domain: String,
    path: String,
}

#[derive(Default)]
struct CookieCache {
    entries: HashMap<CookieKey, (String, u64)>,
    seq: u64,
}

impl CookieCache {
    fn insert(&mut self, key: CookieKey, value: String) -> bool {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        if let Some((cur, stamp)) = self.entries.get_mut(&key) {
            *stamp = seq;
            if *cur == value {
                return false;
            }
            *cur = value;
            return true;
        }
        if self.entries.len() >= MAX_KNOWN_COOKIES
            && let Some(oldest) = self.entries.iter().min_by_key(|(_, (_, s))| *s).map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, (value, seq));
        true
    }

    fn put_returning_prev(&mut self, key: CookieKey, value: String) -> Option<String> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        if let Some((cur, stamp)) = self.entries.get_mut(&key) {
            *stamp = seq;
            return Some(std::mem::replace(cur, value));
        }
        if self.entries.len() >= MAX_KNOWN_COOKIES
            && let Some(oldest) = self.entries.iter().min_by_key(|(_, (_, s))| *s).map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, (value, seq));
        None
    }

    fn remove(&mut self, key: &CookieKey) {
        self.entries.remove(key);
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

fn cookie_host_from_url(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if hostport.is_empty() {
        return None;
    }
    if let Some(after_open) = hostport.strip_prefix('[') {
        let (ipv6, tail) = after_open.split_once(']')?;
        if ipv6.is_empty() || !(tail.is_empty() || tail.starts_with(':')) {
            return None;
        }
        return Some(ipv6.to_ascii_lowercase());
    }
    let host = hostport.split_once(':').map_or(hostport, |(h, _)| h);
    let clean = host.trim().trim_end_matches('.').to_ascii_lowercase();
    (!clean.is_empty()).then_some(clean)
}

fn cookie_key_of(c: &wry::cookie::Cookie<'_>, fallback_domain: &str) -> (CookieKey, String) {
    let domain = c
        .domain()
        .unwrap_or(fallback_domain)
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let path = c.path().unwrap_or("/").to_string();
    (CookieKey { name: c.name().to_string(), domain, path }, c.value().to_string())
}

/// Runs in every view: console capture and the reply channel scripts use.
const BOOTSTRAP: &str = r#"(() => {
  // Stay out of other sites' frames. Turnstile checks its own window for tampering.
  try { if (window !== window.top && window.top.location.origin !== location.origin) return; } catch (e) { return; }
  if (window !== window.top && !window.webkit) return;
  const post = (m) => { try { (window.webkit ? window.webkit.messageHandlers.ipc : window.ipc).postMessage(JSON.stringify(m)); } catch (e) {} };
  Object.defineProperty(window, '__yomiPost', { value: post });
  // Android's shouldInterceptRequest. fetch() and async XMLHttpRequest wait for the extension's answer, sync XHR is only reported.
  const absolute = (url) => { try { return new URL(url, location.href).href; } catch (e) { return String(url); } };
  const pending = new Map();
  const chunks = new Map();
  // Ids are unique across frames, so an answer can go to every frame.
  const newId = () => Math.random().toString(36).slice(2) + Date.now().toString(36);
  const decodeB64 = (b64) => Uint8Array.from(atob(b64 || ''), (c) => c.charCodeAt(0));
  const decode = (a) => a.bodyBytes ? a.bodyBytes : decodeB64(a.body);
  Object.defineProperty(window, '__yomiIntercepted', { value: (id, answer) => { chunks.delete(id); const done = pending.get(id); if (done) { pending.delete(id); done(answer); } } });
  Object.defineProperty(window, '__yomiInterceptChunk', { value: (id, b64) => { if (!pending.has(id)) return; let list = chunks.get(id); if (!list) { list = []; chunks.set(id, list); } list.push(decodeB64(b64)); } });
  Object.defineProperty(window, '__yomiInterceptEnd', { value: (id, meta) => { if (!pending.has(id)) return; const list = chunks.get(id) || []; chunks.delete(id); let total = 0; for (const p of list) total += p.length; const out = new Uint8Array(total); let off = 0; for (const p of list) { out.set(p, off); off += p.length; } window.__yomiIntercepted(id, { ...meta, bodyBytes: out }); } });
  // The extension may answer a frame's own document too.
  if (window !== window.top && /^https?:/.test(location.href)) {
    const id = newId();
    const timer = setTimeout(() => window.__yomiIntercepted(id, null), 60000);
    pending.set(id, (a) => {
      clearTimeout(timer);
      if (!a || a.error) return;
      document.open();
      document.write(new TextDecoder().decode(decode(a)));
      document.close();
    });
    post({ t: 'request', id, url: location.href, method: 'GET', main: false });
  }
  const fetch0 = window.fetch;
  if (fetch0) window.fetch = function (input, init) {
    const self = this, args = arguments;
    const url = absolute(typeof input === 'string' ? input : (input && input.url) || String(input));
    const method = ((init && init.method) || (input && input.method) || 'GET').toUpperCase();
    const id = newId();
    const timer = setTimeout(() => window.__yomiIntercepted(id, null), 60000);
    const answer = new Promise((resolve) => { pending.set(id, (a) => { clearTimeout(timer); resolve(a); }); });
    post({ t: 'request', id, url, method, main: false });
    return answer.then((a) => {
      if (!a) return fetch0.apply(self, args);
      if (a.error) throw new TypeError('Failed to fetch');
      return new Response(decode(a), { status: a.status || 200, statusText: a.reason || 'OK', headers: a.headers || {} });
    });
  };
  const ask = (url, method) => {
    const id = newId();
    const timer = setTimeout(() => window.__yomiIntercepted(id, null), 60000);
    const answer = new Promise((resolve) => { pending.set(id, (a) => { clearTimeout(timer); resolve(a); }); });
    post({ t: 'request', id, url, method, main: false });
    return answer;
  };
  const XHR = XMLHttpRequest.prototype, open0 = XHR.open, send0 = XHR.send, abort0 = XHR.abort;
  const req = new WeakMap();
  XHR.open = function (method, url, async) {
    req.set(this, { url: absolute(url), method: String(method || 'GET').toUpperCase(), async: async !== false });
    return open0.apply(this, arguments);
  };
  XHR.abort = function () { const r = req.get(this); if (r) r.aborted = true; return abort0.apply(this, arguments); };
  // An answered request looks finished to the page, as when Android serves the extension's response.
  const finish = (xhr, r, a) => {
    const body = a.error ? new Uint8Array() : decode(a);
    const text = new TextDecoder().decode(body);
    const headers = a.headers || {};
    const type = xhr.responseType;
    let response = text;
    if (type === 'json') { try { response = JSON.parse(text); } catch (e) { response = null; } }
    else if (type === 'arraybuffer') response = body.buffer;
    else if (type === 'blob') response = new Blob([body], { type: headers['Content-Type'] || headers['content-type'] || '' });
    const fixed = { readyState: 4, status: a.error ? 0 : a.status || 200, statusText: a.error ? '' : a.reason || 'OK', responseURL: r.url, response, responseText: type === '' || type === 'text' ? text : '' };
    for (const k in fixed) Object.defineProperty(xhr, k, { configurable: true, get: () => fixed[k] });
    const lines = Object.keys(headers).map((k) => k.toLowerCase() + ': ' + headers[k]).join('\r\n');
    xhr.getAllResponseHeaders = () => (a.error ? '' : lines);
    xhr.getResponseHeader = (n) => { const k = Object.keys(headers).find((h) => h.toLowerCase() === String(n).toLowerCase()); return a.error || k === undefined ? null : String(headers[k]); };
    for (const e of ['readystatechange', a.error ? 'error' : 'load', 'loadend']) xhr.dispatchEvent(new ProgressEvent(e));
  };
  XHR.send = function () {
    const r = req.get(this), self = this, args = arguments;
    if (!r || !r.async) {
      if (r) post({ t: 'request', url: r.url, method: r.method, main: false });
      return send0.apply(this, args);
    }
    ask(r.url, r.method).then((a) => {
      if (r.aborted) return;
      if (!a) return send0.apply(self, args);
      finish(self, r, a);
    });
  };
  for (const level of ['log', 'info', 'warn', 'error', 'debug']) {
    const original = console[level];
    console[level] = function (...args) {
      try { post({ t: 'console', level: level === 'warn' ? 'warning' : level === 'info' ? 'log' : level, message: args.map(String).join(' '), source: location.href }); } catch (e) {}
      return original.apply(this, args);
    };
  }
})();"#;

enum CookieQueueItem {
    Cookies(String, Vec<String>),
    Notify { view: i64, kind: &'static str, fields: Value },
}

enum PostCookieOp {
    None,
    Sync { view: i64, wv: Rc<wry::WebView>, send_closed: bool },
    Seed { view: i64, wv: Rc<wry::WebView> },
}

fn cookies_of(views: &[(i64, Rc<wry::WebView>)]) -> Vec<(i64, String, Vec<wry::cookie::Cookie<'static>>)> {
    views
        .iter()
        .filter_map(|(id, wv)| {
            let url = wv.url().ok()?;
            let cookies = wv.cookies_for_url(&url).ok()?;
            Some((*id, url, cookies))
        })
        .collect()
}

struct PostCookieResult {
    view: i64,
    epoch: u64,
    snap: Option<(String, Vec<wry::cookie::Cookie<'static>>)>,
    seed: Vec<wry::cookie::Cookie<'static>>,
    send_closed: bool,
}

fn run_post_cookie_op_unlocked(op: PostCookieOp) -> Option<PostCookieResult> {
    let epoch = COOKIE_EPOCH.load(Ordering::Acquire);
    match op {
        PostCookieOp::None => None,
        PostCookieOp::Sync { view, wv, send_closed } => {
            if CLEARING_COOKIES.load(Ordering::Acquire) {
                return Some(PostCookieResult { view, epoch, snap: None, seed: Vec::new(), send_closed });
            }
            let snap = wv.url().ok().and_then(|url| wv.cookies_for_url(&url).ok().map(|c| (url, c)));
            Some(PostCookieResult { view, epoch, snap, seed: Vec::new(), send_closed })
        }
        PostCookieOp::Seed { view, wv } => {
            let seed = wv.cookies().unwrap_or_default();
            Some(PostCookieResult { view, epoch, snap: None, seed, send_closed: false })
        }
    }
}

fn apply_post_cookie_op(host: &mut WebViewHost, res: Option<PostCookieResult>) {
    let Some(PostCookieResult { view, epoch, snap, seed, send_closed }) = res else { return };
    if COOKIE_EPOCH.load(Ordering::Acquire) == epoch && !CLEARING_COOKIES.load(Ordering::Acquire) {
        for c in seed {
            let (key, val) = cookie_key_of(&c, "");
            host.known_cookies.insert(key, val);
        }
        if let Some((url, cookies)) = snap {
            let fallback = cookie_host_from_url(&url).unwrap_or_default();
            let fresh: Vec<String> = cookies
                .iter()
                .filter(|c| {
                    let (key, val) = cookie_key_of(c, &fallback);
                    host.known_cookies.insert(key, val)
                })
                .map(|c| c.to_string())
                .collect();
            if !fresh.is_empty() {
                let _ = host.cookie_tx.unbounded_send(CookieQueueItem::Cookies(url, fresh));
            }
        }
    }
    if send_closed {
        let _ = host.cookie_tx.unbounded_send(CookieQueueItem::Notify { view, kind: "presentClosed", fields: json!({}) });
    }
}

#[cfg(target_os = "linux")]
thread_local! {
    static LINUX_WEBVIEW_HOST: RefCell<Option<gpui::WeakEntity<WebViewHost>>> = const { RefCell::new(None) };
}

pub struct WebViewHost {
    host: Arc<Host>,
    views: HashMap<i64, Rc<wry::WebView>>,
    /// The view shown to the user (a captcha to tap), if any. The window is only visible then.
    presented: Option<i64>,
    /// Cookies the views already had or have handed to the host (bounded LRU to stop echo loops).
    known_cookies: CookieCache,
    cookie_wake: mpsc::UnboundedSender<()>,
    cookie_tx: mpsc::UnboundedSender<CookieQueueItem>,
}

impl Render for WebViewHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

pub fn start(cx: &mut App, host: Arc<Host>) {
    let Some(mut requests) = host.take_webview_requests() else { return };
    #[cfg(target_os = "linux")]
    native::start(cx);
    cx.spawn(async move |cx| {
        #[cfg(target_os = "linux")]
        let linux_host = cx.update(|cx| {
            let ent = cx.new(|cx| WebViewHost::new(host.clone(), cx));
            let weak = ent.downgrade();
            LINUX_WEBVIEW_HOST.with(|slot| *slot.borrow_mut() = Some(weak));
            ent
        });
        #[cfg(not(target_os = "linux"))]
        let mut window: Option<WindowHandle<WebViewHost>> = None;
        while let Some(msg) = requests.next().await {
            #[cfg(target_os = "linux")]
            let shown_done = {
                let (shown_done, post) = linux_host.update(cx, |this, _| this.handle(msg, None));
                let res = run_post_cookie_op_unlocked(post);
                if res.is_some() {
                    linux_host.update(cx, |this, _| apply_post_cookie_op(this, res));
                }
                shown_done
            };
            #[cfg(not(target_os = "linux"))]
            let shown_done = {
                let handle = match window {
                    Some(w) => w,
                    None => {
                        let host_for_view = host.clone();
                        let opened = cx.update(|cx| {
                            cx.open_window(
                                WindowOptions {
                                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(Default::default(), size(px(411.), px(891.))))),
                                    show: false,
                                    focus: false,
                                    ..Default::default()
                                },
                                |window, cx| {
                                    cx.new(|cx| {
                                        // Closing the captcha window means cancel. The window itself stays around.
                                        let this = cx.entity().downgrade();
                                        window.on_window_should_close(cx, move |_, cx| {
                                            if let Some(this) = this.upgrade() {
                                                let post = this.update(cx, |this: &mut WebViewHost, _| this.cancel_presented());
                                                let res = run_post_cookie_op_unlocked(post);
                                                if res.is_some() {
                                                    this.update(cx, |this: &mut WebViewHost, _| apply_post_cookie_op(this, res));
                                                }
                                            }
                                            false
                                        });
                                        WebViewHost::new(host_for_view, cx)
                                    })
                                },
                            )
                        }).await;
                        // Opening a window, even a hidden one, can steal focus. Give it back.
                        cx.update(|cx| {
                            let main = cx.windows().into_iter().find(|w| w.downcast::<WebViewHost>().is_none());
                            if let Some(main) = main {
                                let _ = main.update(cx, |_, window, _| window.activate_window());
                            }
                        });
                        match opened {
                            Ok(w) => *window.insert(w),
                            Err(e) => {
                                tracing::error!(target: "webviews", "webview window: {e}");
                                if msg["wv"].as_str() == Some("intercept")
                                    && let Some(p) = msg["bodyFile"].as_str()
                                    && let Some(safe) = safe_intercept_file(host.data_dir(), Path::new(p))
                                {
                                    let _ = std::fs::remove_file(safe);
                                }
                                continue;
                            }
                        }
                    }
                };
                let _create_guard = if msg["wv"].as_str() == Some("create") {
                    Some(create_lock().lock_arc().await)
                } else {
                    None
                };
                let (shown_done, post) = handle.update(cx, |this, window, _| this.handle(msg, Some(window))).unwrap_or((false, PostCookieOp::None));
                let res = run_post_cookie_op_unlocked(post);
                if res.is_some() {
                    let _ = handle.update(cx, |this, _, _| apply_post_cookie_op(this, res));
                }
                // The view is shown inside the app's window instead of this one.
                #[cfg(not(target_os = "linux"))]
                {
                    let shown = handle.update(cx, |this, _, _| this.shown()).ok().flatten();
                    cx.update(|cx| crate::challenge::sync_extension(cx, shown));
                }
                shown_done
            };
            if shown_done {
                // A captcha window just closed, so put the user back in the app's window.
                cx.update(|cx| {
                    let main = cx.windows().into_iter().find(|w| w.downcast::<WebViewHost>().is_none());
                    if let Some(main) = main {
                        let _ = main.update(cx, |_, window, _| window.activate_window());
                    }
                });
            }
        }
    })
    .detach();
}

/// The user clicked away from a view shown inside the app.
#[cfg(not(target_os = "linux"))]
pub fn cancel_shown(cx: &mut App) {
    let Some(window) = cx.windows().into_iter().find_map(|w| w.downcast::<WebViewHost>()) else { return };
    if let Ok(post) = window.update(cx, |this, _, _| this.cancel_presented()) {
        let res = run_post_cookie_op_unlocked(post);
        if res.is_some() {
            let _ = window.update(cx, |this, _, _| apply_post_cookie_op(this, res));
        }
    }
    crate::challenge::sync_extension(cx, None);
}

pub fn is_webview_window(cx: &App, id: gpui::WindowId) -> bool {
    cx.windows().iter().any(|w| w.window_id() == id && w.downcast::<WebViewHost>().is_some())
}

/// Tears down any open extension WebViews and their host window during application shutdown.
pub fn shutdown(cx: &mut App) {
    #[cfg(target_os = "linux")]
    {
        let weak = LINUX_WEBVIEW_HOST.with(|slot| slot.borrow_mut().take());
        if let Some(ent) = weak.and_then(|w| w.upgrade()) {
            ent.update(cx, |this, _| {
                this.presented = None;
                for (_, wv) in this.views.drain() {
                    native::close(&wv);
                }
                this.known_cookies.clear();
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let handles: Vec<WindowHandle<WebViewHost>> = cx
            .windows()
            .into_iter()
            .filter_map(|w| w.downcast::<WebViewHost>())
            .collect();
        for handle in handles {
            let _ = handle.update(cx, |this, window, _| {
                this.presented = None;
                #[cfg(windows)]
                for (id, wv) in &this.views {
                    native::cleanup(*id);
                    native::clear_isolated_world(wv);
                }
                #[cfg(target_os = "macos")]
                for id in this.views.keys() {
                    native::cleanup(*id);
                }
                this.hide_window();
                this.views.clear();
                this.known_cookies.clear();
                window.remove_window();
            });
        }
    }
}

/// Clears live WebView cookies/browsing data without deleting an active locked profile directory.
/// When no WebView is live, removes `<data_dir>/webview` and legacy `<data_dir>/EBWebView` on a worker thread.
/// Reports only WebView status; the caller composes the combined host + WebView message.
pub fn clear_browsing_data(cx: &mut App, data_dir: &Path) -> oneshot::Receiver<Result<String, String>> {
    let (tx, rx) = oneshot::channel();
    let mut live_view: Option<Rc<wry::WebView>> = None;
    #[cfg(target_os = "linux")]
    {
        let ent = LINUX_WEBVIEW_HOST.with(|slot| slot.borrow().as_ref().and_then(|w| w.upgrade()));
        if let Some(ent) = ent {
            live_view = ent.read(cx).views.values().next().cloned();
        }
    }
    #[cfg(not(target_os = "linux"))]
    if let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<WebViewHost>()) {
        let _ = handle.update(cx, |this, _, _| {
            live_view = this.views.values().next().cloned();
        });
    }
    if live_view.is_none() {
        live_view = crate::challenge::live_webview(cx);
    }
    if let Some(wv) = live_view {
        native::clear_browsing_data(&wv, tx);
        return rx;
    }
    let targets = [data_dir.join("webview"), data_dir.join("EBWebView")];
    std::thread::spawn(move || {
        let mut removed = 0usize;
        let mut errors = Vec::new();
        for dir in targets {
            if !dir.exists() {
                continue;
            }
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => removed += 1,
                Err(e) => errors.push(format!("{}: {e}", dir.file_name().unwrap_or_default().to_string_lossy())),
            }
        }
        let outcome = if errors.is_empty() {
            if removed > 0 {
                Ok("WebView profile data cleared.".into())
            } else {
                Ok("no WebView data on disk.".into())
            }
        } else {
            Err(format!("could not remove WebView data ({})", errors.join("; ")))
        };
        let _ = tx.send(outcome);
    });
    rx
}

/// Clears `WebViewHost`'s cached cookie deduplication table after host and WebView clears both finish.
pub fn clear_known_cookies(cx: &mut App) {
    #[cfg(target_os = "linux")]
    {
        let ent = LINUX_WEBVIEW_HOST.with(|slot| slot.borrow().as_ref().and_then(|w| w.upgrade()));
        if let Some(ent) = ent {
            ent.update(cx, |this, _| this.known_cookies.clear());
        }
    }
    #[cfg(not(target_os = "linux"))]
    if let Some(handle) = cx.windows().into_iter().find_map(|w| w.downcast::<WebViewHost>()) {
        let _ = handle.update(cx, |this, _, _| {
            this.known_cookies.clear();
        });
    }
}

impl WebViewHost {
    fn new(host: Arc<Host>, cx: &mut Context<Self>) -> Self {
        // Single FIFO cookie-sync loop: wakes on pageFinished / present / unpresent / cancel / destroy.
        // While a view is actively presented (interactive captcha/sign-in), also checks every 2s for JS-set cookies.
        let (cookie_wake, mut wake_rx) = mpsc::unbounded::<()>();
        let (cookie_tx, mut cookie_rx) = mpsc::unbounded::<CookieQueueItem>();
        let host_tx = host.clone();
        cx.spawn(async move |_, _| {
            while let Some(item) = cookie_rx.next().await {
                match item {
                    CookieQueueItem::Cookies(url, cookies) => {
                        if CLEARING_COOKIES.load(Ordering::Acquire) {
                            continue;
                        }
                        let _ = host_tx.set_cookies(&url, cookies).await;
                    }
                    CookieQueueItem::Notify { view, kind, mut fields } => {
                        fields["wvEvent"] = kind.into();
                        fields["view"] = view.into();
                        host_tx.notify(&fields);
                    }
                }
            }
        })
        .detach();
        let tx_loop = cookie_tx.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let presented = this.update(cx, |this: &mut Self, _| this.presented.is_some()).unwrap_or(false);
                if presented {
                    let tick = cx.background_executor().timer(std::time::Duration::from_secs(2));
                    futures::select! {
                        msg = wake_rx.next() => {
                            if msg.is_none() {
                                break;
                            }
                        }
                        _ = futures::FutureExt::fuse(tick) => {}
                    }
                } else if wake_rx.next().await.is_none() {
                    break;
                }
                if CLEARING_COOKIES.load(Ordering::Acquire) {
                    continue;
                }
                let epoch = COOKIE_EPOCH.load(Ordering::Acquire);
                let Ok(views) = this.update(cx, |this: &mut Self, _| {
                    this.views.iter().map(|(&id, wv)| (id, wv.clone())).collect::<Vec<_>>()
                }) else {
                    break;
                };
                // Reading WebView cookies pumps the OS event loop, so keep the GPUI app lock released.
                let snapshots = cookies_of(&views);
                drop(views);
                for (view_id, url, cookies) in snapshots {
                    if CLEARING_COOKIES.load(Ordering::Acquire) || COOKIE_EPOCH.load(Ordering::Acquire) != epoch {
                        break;
                    }
                    let fallback = cookie_host_from_url(&url).unwrap_or_default();
                    let Ok(fresh) = this.update(cx, |this: &mut Self, _| {
                        if CLEARING_COOKIES.load(Ordering::Acquire)
                            || COOKIE_EPOCH.load(Ordering::Acquire) != epoch
                            || !this.views.contains_key(&view_id)
                        {
                            return Vec::new();
                        }
                        cookies
                            .into_iter()
                            .filter(|c| {
                                let (key, val) = cookie_key_of(c, &fallback);
                                this.known_cookies.insert(key, val)
                            })
                            .map(|c| c.to_string())
                            .collect::<Vec<_>>()
                    }) else {
                        return;
                    };
                    if !fresh.is_empty() && !CLEARING_COOKIES.load(Ordering::Acquire) && COOKIE_EPOCH.load(Ordering::Acquire) == epoch {
                        let _ = tx_loop.unbounded_send(CookieQueueItem::Cookies(url, fresh));
                    }
                }
            }
        })
        .detach();
        WebViewHost { host, views: HashMap::new(), presented: None, known_cookies: CookieCache::default(), cookie_wake, cookie_tx }
    }

    fn event(&self, view: i64, kind: &str, mut fields: Value) {
        fields["wvEvent"] = kind.into();
        fields["view"] = view.into();
        self.host.notify(&fields);
    }

    #[cfg(not(target_os = "linux"))]
    fn shown(&self) -> Option<(i64, Rc<wry::WebView>, Arc<Host>)> {
        let id = self.presented?;
        Some((id, self.views.get(&id)?.clone(), self.host.clone()))
    }

    fn cancel_presented(&mut self) -> PostCookieOp {
        let post = if let Some(view) = self.presented.take() {
            COOKIE_EPOCH.fetch_add(1, Ordering::Release);
            if let Some(wv) = self.views.get(&view).cloned() {
                PostCookieOp::Sync { view, wv, send_closed: true }
            } else {
                let _ = self.cookie_tx.unbounded_send(CookieQueueItem::Notify { view, kind: "presentClosed", fields: json!({}) });
                PostCookieOp::None
            }
        } else {
            PostCookieOp::None
        };
        self.hide_window();
        post
    }

    fn hide_window(&self) {
        #[cfg(target_os = "linux")]
        for wv in self.views.values() {
            native::hide_window(wv);
        }
        for wv in self.views.values() {
            let _ = wv.set_visible(true);
        }
    }

    fn handle(&mut self, msg: Value, window: Option<&mut Window>) -> (bool, PostCookieOp) {
        debug("wv>", &msg.to_string());
        let view = msg["view"].as_i64().unwrap_or(-1);
        let s = |k: &str| msg[k].as_str().unwrap_or_default().to_string();
        let op = s("wv");
        if op == "create" {
            if let Some(old) = self.views.remove(&view) {
                COOKIE_EPOCH.fetch_add(1, Ordering::Release);
                if self.presented == Some(view) {
                    self.presented = None;
                    native::hide_window(&old);
                    let _ = self.cookie_tx.unbounded_send(CookieQueueItem::Notify {
                        view,
                        kind: "presentClosed",
                        fields: json!({}),
                    });
                }
                native::cleanup(view);
                native::clear_isolated_world(&old);
                native::stop(&old);
                #[cfg(target_os = "linux")]
                native::close(&old);
            }
            if self.views.len() >= MAX_VIEWS {
                tracing::warn!(target: "webviews", "refusing view {view}; {MAX_VIEWS} already open");
                self.event(view, "gone", json!({ "crashed": false }));
                return (false, PostCookieOp::None);
            }
            match self.build(view, msg["width"].as_f64().unwrap_or(411.), msg["height"].as_f64().unwrap_or(891.), window) {
                Ok(wv) => {
                    if self.views.is_empty() && self.presented.is_none() {
                        native::hide_window(&wv);
                    }
                    let rc = Rc::new(wv);
                    self.views.insert(view, rc.clone());
                    return (false, PostCookieOp::Seed { view, wv: rc });
                }
                Err(e) => {
                    tracing::warn!(target: "webviews", "webview {view}: {e}");
                    self.event(view, "gone", json!({ "crashed": true }));
                }
            }
            return (false, PostCookieOp::None);
        }
        if op == "cookies" {
            if CLEARING_COOKIES.load(Ordering::Acquire) {
                return (false, PostCookieOp::None);
            }
            COOKIE_EPOCH.fetch_add(1, Ordering::Release);
            // WebKit's cookie store is shared by every view, so any view will do.
            if let Some(wv) = self.views.values().next() {
                let url = s("url");
                let host = cookie_host_from_url(&url).unwrap_or_default();
                for raw in msg["cookies"].as_array().into_iter().flatten().filter_map(|c| c.as_str()) {
                    if let Ok(mut c) = wry::cookie::Cookie::parse(raw.to_string()) {
                        if c.domain().is_none() && !host.is_empty() {
                            c.set_domain(host.clone());
                        }
                        if c.path().is_none() {
                            c.set_path("/");
                        }
                        let (key, val) = cookie_key_of(&c, &host);
                        // Record before writing so the next cookie sync won't echo host-pushed cookies back;
                        // restore any prior cached value on failure.
                        let prev = self.known_cookies.put_returning_prev(key.clone(), val);
                        if wv.set_cookie(&c).is_err() {
                            match prev {
                                Some(old) => {
                                    self.known_cookies.insert(key, old);
                                }
                                None => self.known_cookies.remove(&key),
                            }
                        }
                    }
                }
            }
            return (false, PostCookieOp::None);
        }
        if op == "destroy" {
            COOKIE_EPOCH.fetch_add(1, Ordering::Release);
            let removed = self.views.remove(&view);
            native::cleanup(view);
            let post = if let Some(wv) = removed {
                native::clear_isolated_world(&wv);
                native::stop(&wv);
                #[cfg(not(target_os = "linux"))]
                let _ = wv.load_url("about:blank");
                #[cfg(target_os = "linux")]
                native::close(&wv);
                PostCookieOp::Sync { view, wv, send_closed: false }
            } else {
                PostCookieOp::None
            };
            if self.presented == Some(view) {
                self.presented = None;
                self.hide_window();
                return (true, post);
            }
            return (false, post);
        }
        if op == "unpresent" {
            if self.presented != Some(view) {
                return (false, PostCookieOp::None);
            }
            COOKIE_EPOCH.fetch_add(1, Ordering::Release);
            let post = self.views.get(&view).cloned().map_or(PostCookieOp::None, |wv| PostCookieOp::Sync { view, wv, send_closed: false });
            self.presented = None;
            self.hide_window();
            return (true, post);
        }
        if op == "present" {
            #[cfg(not(target_os = "linux"))]
            if self.views.contains_key(&view) {
                self.presented = Some(view);
                let _ = self.cookie_wake.unbounded_send(());
            }
            #[cfg(target_os = "linux")]
            {
                let Some(wv) = self.views.get(&view) else { return (false, PostCookieOp::None) };
                for (id, other) in &self.views {
                    let _ = other.set_visible(*id == view);
                }
                if let Some(window) = window.as_deref_mut() {
                    if let Ok(b) = wv.bounds() {
                        let s = b.size.to_logical::<f64>(window.scale_factor() as f64);
                        window.resize(size(px(s.width as f32), px(s.height as f32)));
                    }
                    window.set_window_title("Verify to continue");
                }
                native::show_window(wv);
                let host = self.host.clone();
                native::present(wv, "Verify to continue", move || host.notify(&json!({ "wvEvent": "presentClosed", "view": view })));
                if let Some(window) = window {
                    window.activate_window();
                }
                self.presented = Some(view);
                let _ = self.cookie_wake.unbounded_send(());
            }
            return (false, PostCookieOp::None);
        }
        if op == "intercept" {
            let id = s("id");
            let body_file = msg["bodyFile"].as_str().map(std::path::PathBuf::from);
            let deliver_fn = |wv: &wry::WebView, body_expr: &str| {
                let id_js = Value::from(id.as_str());
                let js = format!(
                    "(function deliver(w) {{ try {{ w.__yomiIntercepted && w.__yomiIntercepted({id_js}, {body_expr}); }} catch (e) {{}} \
                     try {{ for (let i = 0; i < w.frames.length; i++) deliver(w.frames[i]); }} catch (e) {{}} }})(window)"
                );
                let _ = wv.evaluate_script(&js);
            };
            let allowed_file = body_file.as_deref().and_then(|p| safe_intercept_file(self.host.data_dir(), p));
            let Some(wv) = self.views.get(&view) else {
                if let Some(p) = allowed_file {
                    let _ = std::fs::remove_file(p);
                }
                return (false, PostCookieOp::None);
            };
            if msg["pass"].as_bool() == Some(true) {
                deliver_fn(wv, "null");
            } else if msg["error"].as_bool() == Some(true) {
                deliver_fn(wv, r#"{"error":true}"#);
            } else {
                let meta = json!({
                    "status": msg["status"].as_i64().unwrap_or(200),
                    "reason": msg["reason"].as_str().unwrap_or("OK"),
                    "headers": msg["headers"].clone(),
                });
                let Some(path) = allowed_file else {
                    deliver_fn(wv, r#"{"error":true}"#);
                    return (false, PostCookieOp::None);
                };
                stream_intercept_file(wv, &id, &meta, &path);
                let _ = std::fs::remove_file(path);
            }
            return (false, PostCookieOp::None);
        }
        let Some(wv) = self.views.get(&view) else { return (false, PostCookieOp::None) };
        match op.as_str() {
            "settings" => {
                native::set_user_agent(wv, &s("userAgent"));
                if let Some(allow_images) = msg["images"].as_bool() {
                    native::set_images(view, wv, allow_images);
                }
            }
            "load" => {
                let mut headers = wry::http::HeaderMap::new();
                if let Some(map) = msg["headers"].as_object() {
                    for (k, v) in map {
                        if let (Ok(name), Ok(value)) =
                            (wry::http::HeaderName::try_from(k.as_str()), wry::http::HeaderValue::try_from(v.as_str().unwrap_or_default()))
                        {
                            headers.insert(name, value);
                        }
                    }
                }
                let url = s("url");
                let _ = if headers.is_empty() { wv.load_url(&url) } else { wv.load_url_with_headers(&url, headers) };
            }
            "loadHtml" => native::load_html(view, wv, &s("html"), &s("baseUrl"), msg["mimeType"].as_str()),
            "eval" => {
                let script = s("script");
                let js = match msg["cb"].as_i64() {
                    // Android hands back the result as JSON text. Promises aren't awaited.
                    Some(cb) => format!(
                        "(() => {{ let v; try {{ v = JSON.stringify((0, eval)({src})); }} catch (e) {{ v = 'null'; }} \
                         (window.webkit ? window.webkit.messageHandlers.ipc : window.ipc).postMessage(JSON.stringify({{ t: 'eval', cb: {cb}, value: v === undefined ? 'null' : v }})); }})()",
                        src = Value::from(script)
                    ),
                    None => script,
                };
                let _ = wv.evaluate_script(&js);
            }
            "addInterface" => {
                // window.<name>.<method>(...args) calls the Java object's @JavascriptInterface method.
                let name = Value::from(s("name"));
                let js = format!(
                    "window[{name}] = new Proxy({{}}, {{ get: (_, m) => typeof m !== 'string' || m === 'then' || m === 'toJSON' ? undefined : \
                     (...args) => {{ (window.webkit ? window.webkit.messageHandlers.ipc : window.ipc).postMessage(JSON.stringify({{ t: 'call', name: {name}, method: m, args }})); }} }});"
                );
                self.add_script(wv, &js);
                let _ = wv.evaluate_script(&js);
            }
            "removeInterface" | "removeListener" => {
                let name = Value::from(s("name"));
                let js = format!(
                    "(function r(w) {{ try {{ delete w[{name}]; }} catch (e) {{ w[{name}] = undefined; }} \
                     try {{ for (let i = 0; i < w.frames.length; i++) r(w.frames[i]); }} catch (e) {{}} }})(window)"
                );
                self.add_script(wv, &js);
                let _ = wv.evaluate_script(&js);
            }
            "addListener" => {
                // An AndroidX web message listener: window.<name>.postMessage(text).
                let name = Value::from(s("name"));
                let js = format!(
                    "window[{name}] = {{ onmessage: null, postMessage: (data) => (window.webkit ? window.webkit.messageHandlers.ipc : window.ipc).postMessage(JSON.stringify(\
                     {{ t: 'message', name: {name}, data: typeof data === 'string' ? data : String(data), origin: location.origin, main: window === window.top }})) }};"
                );
                self.add_script(wv, &js);
            }
            "addScript" => {
                let rules: Vec<String> = msg["rules"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(str::to_string)).collect();
                let script = s("script");
                let js = if rules.iter().any(|r| r == "*") {
                    script
                } else {
                    // Only in matching origins, like Chromium. The host checks origins too.
                    format!("if ({}) {{\n{script}\n}}", origin_check(&rules))
                };
                self.add_script(wv, &js);
            }
            "touch" => {
                // Real mouse events, because sites ignore scripted clicks.
                let (x, y) = (msg["x"].as_f64().unwrap_or(0.), msg["y"].as_f64().unwrap_or(0.));
                if x.is_finite() && y.is_finite() {
                    native::touch(wv, msg["action"].as_i64().unwrap_or(-1), x, y);
                }
            }
            "resize" => {
                #[cfg(target_os = "linux")]
                native::resize(wv, msg["width"].as_f64().unwrap_or(411.), msg["height"].as_f64().unwrap_or(891.));
                let _ = wv.set_bounds(rect(msg["width"].as_f64().unwrap_or(411.), msg["height"].as_f64().unwrap_or(891.)));
            }
            "stop" => native::stop(wv),
            _ => {}
        }
        (false, PostCookieOp::None)
    }

    fn add_script(&self, wv: &wry::WebView, js: &str) {
        native::add_script(wv, js);
    }

    fn build(&self, view: i64, width: f64, height: f64, _window: Option<&mut Window>) -> wry::Result<wry::WebView> {
        let ipc_host = self.host.clone();
        let load_host = self.host.clone();
        let cookie_wake = self.cookie_wake.clone();
        with_context(|context| {
            let b = builder(context)
                .with_bounds(rect(width, height))
                .with_initialization_script_for_main_only(BOOTSTRAP, false)
                .with_ipc_handler(move |req| {
                    let Ok(mut m) = serde_json::from_str::<Value>(req.body()) else { return };
                    let kind = m["t"].as_str().unwrap_or_default().to_string();
                    if let Some(o) = m.as_object_mut() {
                        o.remove("t");
                    }
                    m["wvEvent"] = kind.into();
                    m["view"] = view.into();
                    debug("wv<", &m.to_string());
                    ipc_host.notify(&m);
                })
                .with_on_page_load_handler(move |event, url| {
                    let kind = match event {
                        wry::PageLoadEvent::Started => "pageStarted",
                        wry::PageLoadEvent::Finished => {
                            let _ = cookie_wake.unbounded_send(());
                            "pageFinished"
                        }
                    };
                    debug("wv<", &format!("{kind} {view} {url}"));
                    load_host.notify(&json!({ "wvEvent": kind, "view": view, "url": url }));
                });
            // WebKitGTK can't be a child of gpui's window, so Linux gives each view its own GTK window.
            #[cfg(target_os = "linux")]
            let wv = native::build(b, width, height)?;
            #[cfg(not(target_os = "linux"))]
            let wv = b.build_as_child(_window.expect("the host window"))?;
            native::keep_running_hidden(&wv);
            native::prepare_image_blocker();
            Ok(wv)
        })
    }
}

/// WebKit calls wry doesn't wrap. Linux gets stand-ins for now, so pages that need them don't work there yet.
#[cfg(target_os = "macos")]
pub(crate) mod native {
    use objc2::MainThreadOnly;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSView};
    use objc2_foundation::{NSError, NSPoint, NSRect, NSSize, NSString, NSURL};
    use objc2_web_kit::{
        WKContentRuleList, WKContentRuleListStore, WKInactiveSchedulingPolicy, WKUserContentController,
        WKUserScript, WKUserScriptInjectionTime,
    };
    use std::cell::{Cell, RefCell};
    use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use wry::{WebView, WebViewExtMacOS};

    const BLOCK_IMAGES_JSON: &str =
        r#"[{"trigger":{"url-filter":".*","resource-type":["image"]},"action":{"type":"block"}}]"#;

    thread_local! {
        static BLOCK_IMAGES_RULE: RefCell<Option<Retained<WKContentRuleList>>> = const { RefCell::new(None) };
        static PENDING_CONTROLLERS: RefCell<Vec<(i64, Retained<WKUserContentController>)>> = const { RefCell::new(Vec::new()) };
        static COMPILING_RULE: Cell<bool> = const { Cell::new(false) };
    }

    // A separate script world shares the page's DOM, and the page can't see what runs in it.
    pub fn read_page(wv: &WebView, js: &str, done: impl FnOnce(String) + Send + 'static) {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            done("null".into());
            return;
        };
        let done_cell = std::cell::RefCell::new(Some(done));
        let handler = block2::RcBlock::new(move |value: *mut objc2::runtime::AnyObject, _: *mut NSError| {
            let text = unsafe { value.as_ref() }.and_then(|v| v.downcast_ref::<NSString>()).map(|s| s.to_string());
            if let Some(cb) = done_cell.borrow_mut().take() {
                cb(text.unwrap_or_else(|| "null".into()));
            }
        });
        let js = NSString::from_str(&format!("JSON.stringify(\n{js}\n)"));
        unsafe {
            let world = objc2_web_kit::WKContentWorld::defaultClientWorld(mtm);
            wv.webview().evaluateJavaScript_inFrame_inContentWorld_completionHandler(&js, None, &world, Some(&handler));
        }
    }

    pub fn prepare_image_blocker() {
        let already = BLOCK_IMAGES_RULE.with(|c| c.borrow().is_some()) || COMPILING_RULE.with(|c| c.get());
        if already {
            return;
        }
        let Some(mtm) = objc2::MainThreadMarker::new() else { return };
        let Some(store) = (unsafe { WKContentRuleListStore::defaultStore(mtm) }) else { return };
        COMPILING_RULE.with(|c| c.set(true));
        let block = block2::RcBlock::new(|list: *mut WKContentRuleList, _err: *mut NSError| {
            COMPILING_RULE.with(|c| c.set(false));
            if !list.is_null()
                && let Some(rule) = unsafe { Retained::retain(list) }
            {
                BLOCK_IMAGES_RULE.with(|cell| *cell.borrow_mut() = Some(rule.clone()));
                let waiting: Vec<_> = PENDING_CONTROLLERS.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
                for (_, ctrl) in waiting {
                    unsafe { ctrl.addContentRuleList(&rule) };
                }
            } else {
                // Avoid pinning controllers forever if compilation failed; next set_images(false) retries.
                PENDING_CONTROLLERS.with(|cell| cell.borrow_mut().clear());
            }
        });
        unsafe {
            store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                Some(&NSString::from_str("nano-block-images")),
                Some(&NSString::from_str(BLOCK_IMAGES_JSON)),
                Some(&*block),
            );
        }
    }

    pub fn set_images(view: i64, wv: &WebView, allow_images: bool) {
        let ctrl = wv.manager();
        if allow_images {
            PENDING_CONTROLLERS.with(|cell| {
                cell.borrow_mut().retain(|(id, c)| *id != view && !std::ptr::eq(Retained::as_ptr(c), Retained::as_ptr(&ctrl)));
            });
            if let Some(rule) = BLOCK_IMAGES_RULE.with(|cell| cell.borrow().clone()) {
                unsafe { ctrl.removeContentRuleList(&rule) };
            }
            return;
        }
        if let Some(rule) = BLOCK_IMAGES_RULE.with(|cell| cell.borrow().clone()) {
            unsafe { ctrl.addContentRuleList(&rule) };
            return;
        }
        PENDING_CONTROLLERS.with(|cell| {
            let mut list = cell.borrow_mut();
            if !list.iter().any(|(id, c)| *id == view && std::ptr::eq(Retained::as_ptr(c), Retained::as_ptr(&ctrl))) {
                list.push((view, ctrl));
            }
        });
        prepare_image_blocker();
    }

    pub fn cleanup(view: i64) {
        PENDING_CONTROLLERS.with(|cell| {
            cell.borrow_mut().retain(|(id, _)| *id != view);
        });
    }

    pub fn clear_isolated_world(_wv: &WebView) {}

    pub fn clear_browsing_data(wv: &WebView, tx: futures::channel::oneshot::Sender<Result<String, String>>) {
        let mut errs = Vec::new();
        match wv.cookies() {
            Ok(list) => {
                for c in list {
                    if let Err(e) = wv.delete_cookie(&c) {
                        errs.push(e.to_string());
                    }
                }
            }
            Err(e) => errs.push(e.to_string()),
        }
        let outcome = if errs.is_empty() {
            Ok("Cleared live WKWebView cookies.".into())
        } else {
            Err(format!("Failed to delete some WebView cookies: {}", errs.join("; ")))
        };
        let _ = tx.send(outcome);
    }

    /// A box in the app's window around a web view, so only that part of its page shows and takes clicks.
    pub struct Crop {
        frame: Retained<NSView>,
        app: Retained<NSView>,
        /// Where the view came from, to put it back.
        home: Retained<NSView>,
        was: NSRect,
        page: Retained<NSView>,
    }

    impl Crop {
        pub fn new(wv: &WebView, window: &impl HasWindowHandle) -> Option<Self> {
            let mtm = objc2::MainThreadMarker::new()?;
            let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else { return None };
            let app = unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }?;
            let page: Retained<NSView> = Retained::into_super(Retained::into_super(wv.webview()));
            let home = unsafe { page.superview() }?;
            let was = page.frame();
            let frame = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
            frame.setClipsToBounds(true);
            app.addSubview(&frame);
            frame.addSubview(&page);
            Some(Self { frame, app, home, was, page })
        }

        pub fn give_keys_back(&self) {
            if let Some(window) = self.app.window() {
                window.makeFirstResponder(Some(&self.app));
            }
        }

        /// Shows `frame` of the window, with the page's top left `offset` points above and left of it.
        pub fn place(&self, wv: &WebView, frame: [f32; 4], offset: (f32, f32), page: (f32, f32)) {
            let [x, y, width, height] = frame.map(f64::from);
            let y = if self.app.isFlipped() { y } else { self.app.frame().size.height - y - height };
            self.frame.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)));
            let _ = wv.set_bounds(wry::Rect {
                position: wry::dpi::LogicalPosition::new(-offset.0, -offset.1).into(),
                size: wry::dpi::LogicalSize::new(page.0, page.1).into(),
            });
        }
    }

    impl Drop for Crop {
        fn drop(&mut self) {
            self.home.addSubview(&self.page);
            self.page.setFrame(self.was);
            // An empty box left behind would still swallow clicks.
            self.frame.removeFromSuperview();
            self.give_keys_back();
        }
    }

    pub fn set_user_agent(wv: &WebView, ua: &str) {
        unsafe { wv.webview().setCustomUserAgent(Some(&NSString::from_str(ua))) };
    }

    pub fn load_html(_view: i64, wv: &WebView, html: &str, base: &str, _mime: Option<&str>) {
        unsafe {
            let base = NSURL::URLWithString(&NSString::from_str(base));
            let _ = wv.webview().loadHTMLString_baseURL(&NSString::from_str(html), base.as_deref());
        }
    }

    pub fn stop(wv: &WebView) {
        unsafe { wv.webview().stopLoading() };
    }

    /// Keeps the window drawn but invisible, behind everything. Pages only lazy-load images while on screen.
    pub fn hide_window(wv: &WebView) {
        if let Some(w) = wv.webview().window() {
            w.setAlphaValue(0.);
            w.setIgnoresMouseEvents(true);
            w.orderBack(None);
        }
    }

    /// Stops WebKit throttling hidden views or pausing covered pages and mutes audio via private API when present.
    pub fn keep_running_hidden(wv: &WebView) {
        let wk = wv.webview();
        unsafe {
            wk.configuration().preferences().setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
            let sel = objc2::sel!(_setWindowOcclusionDetectionEnabled:);
            let responds: bool = objc2::msg_send![&*wk, respondsToSelector: sel];
            if responds {
                let _: () = objc2::msg_send![&*wk, _setWindowOcclusionDetectionEnabled: false];
            } else {
                tracing::debug!(target: "webviews", "no occlusion switch in this WebKit");
            }
            let mute_sel = objc2::sel!(_setPageMuted:);
            let can_mute: bool = objc2::msg_send![&*wk, respondsToSelector: mute_sel];
            if can_mute {
                // _WKMediaMutedState is NSUInteger (_WKMediaAudioMuted = 1), not BOOL.
                let _: () = objc2::msg_send![&*wk, _setPageMuted: 1usize];
            }
        }
    }

    /// Runs `js` at document start in every frame of every later page.
    pub fn add_script(wv: &WebView, js: &str) {
        // GPUI calls this on the main thread, where WebKit objects have to be made.
        let Some(mtm) = objc2::MainThreadMarker::new() else { return };
        unsafe {
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(mtm),
                &NSString::from_str(js),
                WKUserScriptInjectionTime::AtDocumentStart,
                false,
            );
            wv.manager().addUserScript(&script);
        }
    }

    /// action is 0 down, 1 up, 2 move. (x, y) are CSS pixels from the top-left.
    pub fn touch(wv: &WebView, action: i64, x: f64, y: f64) {
        let kind = match action {
            0 => NSEventType::LeftMouseDown,
            1 => NSEventType::LeftMouseUp,
            2 => NSEventType::LeftMouseDragged,
            _ => return,
        };
        let wk = wv.webview();
        let Some(ns_window) = wk.window() else { return };
        // Window coordinates start at the bottom.
        let zoom = unsafe { wk.pageZoom() };
        let (x, y) = (x * zoom, y * zoom);
        let y = if wk.isFlipped() { y } else { wk.bounds().size.height - y };
        let point = wk.convertPoint_toView(NSPoint::new(x, y), None);
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            point,
            NSEventModifierFlags::empty(),
            0.,
            ns_window.windowNumber(),
            None,
            0,
            1,
            if kind == NSEventType::LeftMouseUp { 0. } else { 1. },
        );
        if let Some(event) = event {
            match kind {
                NSEventType::LeftMouseDown => wk.mouseDown(&event),
                NSEventType::LeftMouseUp => wk.mouseUp(&event),
                _ => wk.mouseDragged(&event),
            }
        }
    }
}

/// The WebView2 calls wry doesn't wrap.
#[cfg(windows)]
pub(crate) mod native {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, LazyLock, Mutex};
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, ClearBrowsingDataCompletedHandler, WebResourceRequestedEventHandler};
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{HSTRING, Interface, w};
    use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use wry::{WebView, WebViewExtWindows};

    struct FilterReg {
        webview: ICoreWebView2,
        token: i64,
        filter: String,
        kind: COREWEBVIEW2_WEB_RESOURCE_CONTEXT,
    }

    #[derive(Default)]
    struct ViewNativeState {
        filter_refs: HashMap<(String, i32), usize>,
        image: Option<(Arc<AtomicBool>, FilterReg)>,
        doc: Option<FilterReg>,
    }

    impl ViewNativeState {
        fn add_filter(&mut self, webview: &ICoreWebView2, filter: &str, kind: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> bool {
            let key = (filter.to_string(), kind.0);
            let count = self.filter_refs.entry(key.clone()).or_insert(0);
            if *count == 0
                && unsafe { webview.AddWebResourceRequestedFilter(&HSTRING::from(filter), kind) }.is_err()
            {
                self.filter_refs.remove(&key);
                return false;
            }
            *count += 1;
            true
        }

        fn release_filter(&mut self, webview: &ICoreWebView2, filter: &str, kind: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) {
            let key = (filter.to_string(), kind.0);
            if let Some(count) = self.filter_refs.get_mut(&key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.filter_refs.remove(&key);
                    let _ = unsafe { webview.RemoveWebResourceRequestedFilter(&HSTRING::from(filter), kind) };
                }
            }
        }

        fn remove_reg(&mut self, reg: FilterReg) {
            let _ = unsafe { reg.webview.remove_WebResourceRequested(reg.token) };
            self.release_filter(&reg.webview, &reg.filter, reg.kind);
        }
    }

    type EvalCb = Box<dyn FnOnce(String) + Send>;

    struct IsolatedWorld {
        context_id: Option<i64>,
        creating: bool,
        pending: Vec<(String, EvalCb)>,
    }

    thread_local! {
        // WebView2 COM objects are STA main-thread bound; keep registries thread-local.
        static VIEW_STATES: RefCell<HashMap<i64, ViewNativeState>> = RefCell::new(HashMap::new());
        static WORLD_IDS: RefCell<HashMap<usize, u64>> = RefCell::new(HashMap::new());
        static NEXT_WORLD_ID: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
        static ISOLATED_WORLDS: RefCell<HashMap<u64, IsolatedWorld>> = RefCell::new(HashMap::new());
    }
    #[derive(Default)]
    struct CropRegistry {
        views: HashSet<isize>,
        apps: HashMap<isize, usize>,
    }

    impl CropRegistry {
        fn insert(&mut self, view: isize, app: isize) {
            if self.views.insert(view) {
                *self.apps.entry(app).or_insert(0) += 1;
            }
        }

        fn remove(&mut self, view: isize, app: isize) {
            if self.views.remove(&view)
                && let Some(count) = self.apps.get_mut(&app)
            {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.apps.remove(&app);
                }
            }
        }

        fn blocks_hide(&self, view: isize, root: isize) -> bool {
            self.views.contains(&view) || self.apps.contains_key(&root)
        }
    }

    static CROPPED: LazyLock<Mutex<CropRegistry>> = LazyLock::new(Mutex::default);

    /// Every handler on a view gets every request that matches any of its filters, so each one checks the kind it wants.
    fn is_kind(args: &ICoreWebView2WebResourceRequestedEventArgs, kind: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> bool {
        let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
        unsafe { args.ResourceContext(&mut context) }.is_ok() && context == kind
    }

    /// Clips a web view in the app's window, so only part of its page shows and takes clicks.
    pub struct Crop {
        view: HWND,
        app: HWND,
        /// Where the view came from, to put it back.
        home: HWND,
        was: RECT,
        controller: ICoreWebView2Controller,
    }

    impl Crop {
        pub fn new(wv: &WebView, window: &impl HasWindowHandle) -> Option<Self> {
            let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
            let app = HWND(handle.hwnd.get() as *mut _);
            let controller = wv.controller();
            let mut view = HWND::default();
            unsafe { controller.ParentWindow(&mut view) }.ok()?;
            let home = unsafe { GetParent(view) }.ok()?;
            if view.0.is_null() || app.0.is_null() || view == app || home == app {
                return None;
            }
            let mut was = RECT::default();
            unsafe { GetClientRect(view, &mut was) }.ok()?;
            unsafe { SetParent(view, Some(app)) }.ok()?;
            CROPPED.lock().unwrap_or_else(|e| e.into_inner()).insert(view.0 as isize, app.0 as isize);
            Some(Self { view, app, home, was, controller })
        }

        pub fn give_keys_back(&self) {
            let _ = unsafe { SetFocus(Some(self.app)) };
        }

        /// Shows `frame` of the window, with the page's top left `offset` points above and left of it.
        pub fn place(&self, wv: &WebView, frame: [f32; 4], offset: (f32, f32), page: (f32, f32)) {
            let [x, y, width, height] = frame;
            let _ = wv.set_bounds(wry::Rect {
                position: wry::dpi::LogicalPosition::new(x - offset.0, y - offset.1).into(),
                size: wry::dpi::LogicalSize::new(page.0, page.1).into(),
            });
            // The region is in real pixels from the view's own corner.
            let scale = unsafe { GetDpiForWindow(self.view) } as f32 / 96.;
            let px = |v: f32| (v * scale).round() as i32;
            unsafe {
                let region = CreateRectRgn(px(offset.0), px(offset.1), px(offset.0 + width), px(offset.1 + height));
                SetWindowRgn(self.view, Some(region), true);
            }
        }
    }

    impl Drop for Crop {
        fn drop(&mut self) {
            CROPPED.lock().unwrap_or_else(|e| e.into_inner()).remove(self.view.0 as isize, self.app.0 as isize);
            unsafe {
                let view_ok = !self.view.0.is_null() && IsWindow(Some(self.view)).as_bool();
                let home_ok = !self.home.0.is_null() && IsWindow(Some(self.home)).as_bool();
                if view_ok {
                    SetWindowRgn(self.view, None, false);
                    if home_ok {
                        let _ = SetParent(self.view, Some(self.home));
                        let _ = SetWindowPos(self.view, None, 0, 0, self.was.right, self.was.bottom, SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                    let _ = self.controller.SetBounds(self.was);
                }
            }
            if !self.app.0.is_null() && unsafe { IsWindow(Some(self.app)).as_bool() } {
                self.give_keys_back();
            }
        }
    }

    pub fn prepare_image_blocker() {}

    pub fn set_images(view: i64, wv: &WebView, allow_images: bool) {
        if allow_images {
            VIEW_STATES.with(|states| {
                if let Some(state) = states.borrow_mut().get_mut(&view)
                    && let Some((flag, reg)) = state.image.take()
                {
                    flag.store(false, Ordering::Relaxed);
                    state.remove_reg(reg);
                }
            });
            return;
        }
        let already = VIEW_STATES.with(|states| {
            if let Some(state) = states.borrow_mut().get_mut(&view)
                && let Some((flag, _)) = &state.image
            {
                flag.store(true, Ordering::Relaxed);
                return true;
            }
            false
        });
        if already {
            return;
        }
        let flag = Arc::new(AtomicBool::new(true));
        let flag_cb = flag.clone();
        let (webview, env) = (wv.webview(), wv.environment());
        let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            if !flag_cb.load(Ordering::Relaxed) || !is_kind(&args, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE) {
                return Ok(());
            }
            unsafe {
                let response = env.CreateWebResourceResponse(None, 204, w!("No Content"), w!(""))?;
                args.SetResponse(&response)?;
            }
            Ok(())
        }));
        let filter = "*";
        let kind = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE;
        VIEW_STATES.with(|states| {
            let mut map = states.borrow_mut();
            let state = map.entry(view).or_default();
            if !state.add_filter(&webview, filter, kind) {
                return;
            }
            let mut token = 0i64;
            if unsafe { webview.add_WebResourceRequested(&handler, &mut token) }.is_ok() {
                state.image = Some((flag, FilterReg { webview, token, filter: filter.to_string(), kind }));
            } else {
                state.release_filter(&webview, filter, kind);
            }
        });
    }

    pub fn cleanup(view: i64) {
        VIEW_STATES.with(|states| {
            if let Some(mut state) = states.borrow_mut().remove(&view) {
                if let Some((flag, reg)) = state.image.take() {
                    flag.store(false, Ordering::Relaxed);
                    state.remove_reg(reg);
                }
                if let Some(reg) = state.doc.take() {
                    state.remove_reg(reg);
                }
            }
        });
    }

    pub fn clear_isolated_world(wv: &WebView) {
        let raw = wv.webview().as_raw() as usize;
        let pending = WORLD_IDS.with(|ids| {
            let Some(world_id) = ids.borrow_mut().remove(&raw) else {
                return Vec::new();
            };
            ISOLATED_WORLDS.with(|worlds| {
                worlds.borrow_mut().remove(&world_id).map_or_else(Vec::new, |mut w| std::mem::take(&mut w.pending))
            })
        });
        // Invoke callbacks strictly after releasing RefCell borrows.
        for (_, cb) in pending {
            cb("null".into());
        }
    }

    fn eval_in_context(webview: ICoreWebView2, key: u64, ctx_id: i64, js: &str, done: EvalCb) {
        let params = serde_json::json!({
            "expression": js,
            "contextId": ctx_id,
            "returnByValue": true,
            "awaitPromise": false,
        })
        .to_string();
        let done_cell = Arc::new(Mutex::new(Some(done)));
        let done_cb = done_cell.clone();
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |err, raw| {
            let out = if err.is_ok() {
                super::parse_cdp_eval(&raw, || {
                    ISOLATED_WORLDS.with(|worlds| {
                        if let Some(w) = worlds.borrow_mut().get_mut(&key) {
                            w.context_id = None;
                        }
                    });
                })
            } else {
                ISOLATED_WORLDS.with(|worlds| {
                    if let Some(w) = worlds.borrow_mut().get_mut(&key) {
                        w.context_id = None;
                    }
                });
                "null".into()
            };
            if let Some(cb) = done_cb.lock().unwrap_or_else(|e| e.into_inner()).take() {
                cb(out);
            }
            Ok(())
        }));
        if unsafe { webview.CallDevToolsProtocolMethod(w!("Runtime.evaluate"), &HSTRING::from(params), &handler) }.is_err() {
            ISOLATED_WORLDS.with(|worlds| {
                if let Some(w) = worlds.borrow_mut().get_mut(&key) {
                    w.context_id = None;
                }
            });
            if let Some(cb) = done_cell.lock().unwrap_or_else(|e| e.into_inner()).take() {
                cb("null".into());
            }
        }
    }

    fn fail_pending_world(key: u64) {
        let pending = ISOLATED_WORLDS.with(|worlds| {
            let mut map = worlds.borrow_mut();
            if let Some(w) = map.get_mut(&key) {
                w.creating = false;
                w.context_id = None;
                return std::mem::take(&mut w.pending);
            }
            Vec::new()
        });
        for (_, cb) in pending {
            cb("null".into());
        }
    }

    /// Evaluates `js` inside a CDP isolated world so Cloudflare Turnstile in the main world cannot detect reads.
    pub fn read_page(wv: &WebView, js: &str, done: impl FnOnce(String) + Send + 'static) {
        let webview = wv.webview();
        let raw = webview.as_raw() as usize;
        let key = WORLD_IDS.with(|ids| {
            let mut map = ids.borrow_mut();
            *map.entry(raw).or_insert_with(|| NEXT_WORLD_ID.with(|c| {
                let id = c.get();
                c.set(id + 1);
                id
            }))
        });
        let done: EvalCb = Box::new(done);
        let cached = ISOLATED_WORLDS.with(|worlds| {
            let mut map = worlds.borrow_mut();
            let entry = map.entry(key).or_insert_with(|| IsolatedWorld {
                context_id: None,
                creating: false,
                pending: Vec::new(),
            });
            if let Some(cid) = entry.context_id {
                return Some((cid, done));
            }
            entry.pending.push((js.to_string(), done));
            None
        });
        if let Some((cid, cb)) = cached {
            eval_in_context(webview, key, cid, js, cb);
            return;
        }
        let should_create = ISOLATED_WORLDS.with(|worlds| {
            let mut map = worlds.borrow_mut();
            let Some(entry) = map.get_mut(&key) else { return false };
            if entry.creating {
                false
            } else {
                entry.creating = true;
                true
            }
        });
        if !should_create {
            return;
        }
        let wv_for_world = webview.clone();
        let tree_handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |err, raw| {
            let frame_id = if err.is_ok() {
                serde_json::from_str::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v["frameTree"]["frame"]["id"].as_str().map(str::to_owned))
            } else {
                None
            };
            let Some(frame_id) = frame_id else {
                fail_pending_world(key);
                return Ok(());
            };
            let still_live = ISOLATED_WORLDS.with(|worlds| worlds.borrow().contains_key(&key));
            if !still_live {
                return Ok(());
            }
            let params = serde_json::json!({ "frameId": frame_id, "worldName": "kuroyomi" }).to_string();
            let wv_eval = wv_for_world.clone();
            let create_handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |err, raw| {
                let ctx_id = if err.is_ok() {
                    serde_json::from_str::<serde_json::Value>(&raw)
                        .ok()
                        .and_then(|v| v["executionContextId"].as_i64())
                } else {
                    None
                };
                let Some(ctx_id) = ctx_id else {
                    fail_pending_world(key);
                    return Ok(());
                };
                let pending = ISOLATED_WORLDS.with(|worlds| {
                    let mut map = worlds.borrow_mut();
                    // Do not resurrect an entry cleared while CDP world creation was in flight.
                    let Some(entry) = map.get_mut(&key) else {
                        return Vec::new();
                    };
                    entry.context_id = Some(ctx_id);
                    entry.creating = false;
                    std::mem::take(&mut entry.pending)
                });
                for (expr, cb) in pending {
                    eval_in_context(wv_eval.clone(), key, ctx_id, &expr, cb);
                }
                Ok(())
            }));
            if unsafe { wv_for_world.CallDevToolsProtocolMethod(w!("Page.createIsolatedWorld"), &HSTRING::from(params), &create_handler) }.is_err() {
                fail_pending_world(key);
            }
            Ok(())
        }));
        if unsafe { webview.CallDevToolsProtocolMethod(w!("Page.getFrameTree"), w!("{}"), &tree_handler) }.is_err() {
            fail_pending_world(key);
        }
    }

    pub fn clear_browsing_data(wv: &WebView, tx: futures::channel::oneshot::Sender<Result<String, String>>) {
        let tx = Arc::new(Mutex::new(Some(tx)));
        if let Ok(wv13) = wv.webview().cast::<ICoreWebView2_13>()
            && let Ok(profile) = unsafe { wv13.Profile() }
            && let Ok(profile2) = profile.cast::<ICoreWebView2Profile2>()
        {
            let tx_cb = tx.clone();
            let handler = ClearBrowsingDataCompletedHandler::create(Box::new(move |err| {
                let outcome = match err {
                    Ok(()) => Ok("Cleared WebView2 browsing data and cookies.".into()),
                    Err(e) => Err(format!("WebView2 clear failed: {e}")),
                };
                if let Some(sender) = tx_cb.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = sender.send(outcome);
                }
                Ok(())
            }));
            if unsafe { profile2.ClearBrowsingDataAll(&handler) }.is_ok() {
                return;
            }
        }
        // Fallback if WebView2 runtime lacks ICoreWebView2Profile2.
        let mut errs = Vec::new();
        match wv.cookies() {
            Ok(list) => {
                for c in list {
                    if let Err(e) = wv.delete_cookie(&c) {
                        errs.push(e.to_string());
                    }
                }
            }
            Err(e) => errs.push(e.to_string()),
        }
        let outcome = if errs.is_empty() {
            Ok("Cleared WebView2 cookies (profile clear API unavailable for disk cache).".into())
        } else {
            Err(format!("Failed to delete some WebView2 cookies: {}", errs.join("; ")))
        };
        if let Some(sender) = tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = sender.send(outcome);
        }
    }

    /// Chromium otherwise slows or pauses pages in a hidden or covered window.
    /// Mute audio at the engine level so maintenance pages or embeds never play sound.
    pub const BROWSER_ARGS: &str = "--mute-audio --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,CalculateNativeWinOcclusion \
        --disable-background-timer-throttling --disable-backgrounding-occluded-windows --disable-renderer-backgrounding";

    /// The host claims Mac Safari by default, which Turnstile rejects next to Chromium's real platform.
    pub fn set_user_agent(wv: &WebView, ua: &str) {
        if ua.contains("Macintosh") {
            return;
        }
        unsafe {
            if let Ok(settings) = wv.webview().Settings().and_then(|s| s.cast::<ICoreWebView2Settings2>()) {
                let _ = settings.SetUserAgent(&HSTRING::from(ua));
            }
        }
    }

    /// Navigates to `base` and answers that one request with `html`, so the page gets the site's origin, as on Android.
    pub fn load_html(view: i64, wv: &WebView, html: &str, base: &str, mime: Option<&str>) {
        let Some((target, filter)) = super::load_html_target(base) else {
            let _ = wv.load_html(html);
            return;
        };
        let (webview, env) = (wv.webview(), wv.environment());
        let body = Arc::new(Mutex::new(Some(html.as_bytes().to_vec())));
        let content_type = HSTRING::from(format!("Content-Type: {}", super::sanitize_load_mime(mime)));
        let served = Arc::new(AtomicBool::new(false));
        let target_cb = target.clone();
        let handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            if !is_kind(&args, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT) {
                return Ok(());
            }
            let req_uri = unsafe {
                let Ok(req) = args.Request() else { return Ok(()) };
                let mut uri = windows::core::PWSTR::null();
                if req.Uri(&mut uri).is_err() || uri.is_null() {
                    return Ok(());
                }
                let s = uri.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(uri.0 as *const _));
                s
            };
            if !super::matches_load_target(&req_uri, &target_cb) || served.swap(true, Ordering::SeqCst) {
                return Ok(());
            }
            let Some(bytes) = body.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return Ok(());
            };
            unsafe {
                let stream = SHCreateMemStream(Some(&bytes));
                let response = env.CreateWebResourceResponse(stream.as_ref(), 200, w!("OK"), &content_type)?;
                args.SetResponse(&response)?;
            }
            Ok(())
        }));
        let kind = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT;
        let registered = VIEW_STATES.with(|states| {
            let mut map = states.borrow_mut();
            let state = map.entry(view).or_default();
            if let Some(prev) = state.doc.take() {
                state.remove_reg(prev);
            }
            if !state.add_filter(&webview, &filter, kind) {
                return false;
            }
            let mut token = 0i64;
            if unsafe { webview.add_WebResourceRequested(&handler, &mut token) }.is_ok() {
                state.doc = Some(FilterReg { webview: webview.clone(), token, filter: filter.clone(), kind });
                true
            } else {
                state.release_filter(&webview, &filter, kind);
                false
            }
        });
        if !registered || unsafe { webview.Navigate(&HSTRING::from(target.as_str())) }.is_err() {
            VIEW_STATES.with(|states| {
                if let Some(state) = states.borrow_mut().get_mut(&view)
                    && let Some(prev) = state.doc.take()
                {
                    state.remove_reg(prev);
                }
            });
            let _ = wv.load_html(html);
        }
    }

    pub fn stop(wv: &WebView) {
        let _ = unsafe { wv.webview().Stop() };
    }

    fn root(wv: &WebView) -> HWND {
        unsafe { GetAncestor(wv.hwnd(), GA_ROOT) }
    }

    /// Shown but far off screen and out of the taskbar, so pages still draw and lazy-load.
    /// Never moves a cropped/reparented view's host window (which is the main app window).
    pub fn hide_window(wv: &WebView) {
        let view = wv.hwnd();
        let hwnd = root(wv);
        if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            return;
        }
        let blocked = CROPPED.lock().unwrap_or_else(|e| e.into_inner()).blocks_hide(view.0 as isize, hwnd.0 as isize);
        if blocked {
            return;
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (style | WS_EX_TOOLWINDOW.0 as isize | WS_EX_NOACTIVATE.0 as isize) & !(WS_EX_APPWINDOW.0 as isize));
            let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }

    pub fn keep_running_hidden(wv: &WebView) {
        let _ = unsafe { wv.controller().SetIsVisible(true) };
        unsafe {
            if let Ok(wv8) = wv.webview().cast::<ICoreWebView2_8>() {
                let _ = wv8.SetIsMuted(true);
            }
        }
    }

    /// Runs `js` at document start in every frame of every later page.
    pub fn add_script(wv: &WebView, js: &str) {
        let handler = webview2_com::AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(())));
        let _ = unsafe { wv.webview().AddScriptToExecuteOnDocumentCreated(&HSTRING::from(js), &handler) };
    }

    /// action is 0 down, 1 up, 2 move. (x, y) are CSS pixels from the top-left.
    /// Sent through DevTools, so the page sees trusted mouse events.
    pub fn touch(wv: &WebView, action: i64, x: f64, y: f64) {
        let Some(params) = super::finite_touch_params(action, x, y) else { return };
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
        let _ = unsafe { wv.webview().CallDevToolsProtocolMethod(w!("Input.dispatchMouseEvent"), &HSTRING::from(params), &done) };
    }

    #[cfg(test)]
    mod tests {
        use super::CropRegistry;

        #[test]
        fn crop_registry_blocks_hiding_cropped_view_or_app_until_all_dropped() {
            let mut reg = CropRegistry::default();
            reg.insert(10, 100);
            reg.insert(20, 100);
            assert!(reg.blocks_hide(10, 999));
            assert!(reg.blocks_hide(999, 100));
            assert!(!reg.blocks_hide(30, 200));

            reg.remove(10, 100);
            assert!(!reg.blocks_hide(10, 999));
            assert!(reg.blocks_hide(999, 100));

            reg.remove(20, 100);
            assert!(!reg.blocks_hide(999, 100));
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) mod native {
    use futures::StreamExt;
    use futures::channel::mpsc;
    use gpui::App;
    use gtk::prelude::*;
    use javascriptcore::ValueExt;
    use std::cell::{Cell, RefCell};
    use std::collections::HashSet;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use webkit2gtk::{SettingsExt, URIResponseExt, UserContentInjectedFrames, UserContentManagerExt, UserScript, UserScriptInjectionTime, WebResourceExt, WebViewExt};
    use wry::{WebView, WebViewBuilderExtUnix, WebViewExtUnix};

    static ACTIVE_GTK_VIEWS: AtomicUsize = AtomicUsize::new(0);
    static GTK_WAKE: OnceLock<Mutex<Option<mpsc::UnboundedSender<()>>>> = OnceLock::new();
    thread_local! {
        static GTK_WINDOWS: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
    }

    fn wake_gtk() {
        if let Some(m) = GTK_WAKE.get()
            && let Some(tx) = m.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        {
            let _ = tx.unbounded_send(());
        }
    }

    /// GTK has its own loop, so gpui's loop turns it only while at least one WebKit view exists (zero idle wakeups otherwise).
    pub fn start(cx: &mut App) {
        if let Err(e) = gtk::init() {
            tracing::warn!(target: "webviews", "gtk: {e}");
            return;
        }
        let (tx, mut rx) = mpsc::unbounded::<()>();
        let slot = GTK_WAKE.get_or_init(|| Mutex::new(None));
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        cx.spawn(async move |cx| {
            loop {
                if ACTIVE_GTK_VIEWS.load(Ordering::Acquire) == 0 && !gtk::events_pending() {
                    if rx.next().await.is_none() {
                        break;
                    }
                } else {
                    cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                }
                while gtk::events_pending() {
                    gtk::main_iteration_do(false);
                }
            }
        })
        .detach();
    }

    /// An offscreen window counts as shown, so WebKit doesn't slow the page down.
    pub fn build(b: wry::WebViewBuilder<'_>, width: f64, height: f64) -> wry::Result<WebView> {
        let window = gtk::OffscreenWindow::new();
        window.set_default_size(width as i32, height as i32);
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.add(&vbox);
        window.show_all();
        let wv = match b.build_gtk(&vbox) {
            Ok(wv) => wv,
            Err(e) => {
                unsafe { window.destroy() };
                return Err(e);
            }
        };
        let win_key = window.as_ptr() as usize;
        let inserted = GTK_WINDOWS.with(|set| set.borrow_mut().insert(win_key));
        if inserted {
            ACTIVE_GTK_VIEWS.fetch_add(1, Ordering::Release);
        }
        wake_gtk();
        if super::wv_debug_enabled() {
            wv.webview().connect_resource_load_started(|_, resource, _| {
                let uri = resource.uri().map(|u| u.to_string()).unwrap_or_default();
                let u = uri.clone();
                resource.connect_finished(move |r| {
                    let res = r.response();
                    let code = res.as_ref().map_or(0, |x| x.status_code());
                    let head = |k: &str| res.as_ref().and_then(|x| x.http_headers()).and_then(|h| h.one(k)).map(|v| v.to_string()).unwrap_or_default();
                    if code < 400 && !head("content-type").contains("text/html") && !u.contains("/api/") {
                        return;
                    }
                    super::debug("wk", &format!("{code} {u} mitigated={} type={} server={}", head("cf-mitigated"), head("content-type"), head("server")));
                });
                resource.connect_failed(move |_, e| super::debug("wk", &format!("failed {uri}: {e}")));
            });
        }
        Ok(wv)
    }

    /// Runs in a world of its own, so the page can't see it.
    pub fn read_page(wv: &WebView, js: &str, done: impl FnOnce(String) + Send + 'static) {
        let done_cell = std::cell::RefCell::new(Some(done));
        wv.webview().run_javascript_in_world(js, "nano", None::<&gtk::gio::Cancellable>, move |result| {
            let json = result.ok().and_then(|r| r.js_value()).and_then(|v| v.to_json(0));
            if let Some(cb) = done_cell.borrow_mut().take() {
                cb(json.map_or_else(|| "null".into(), |j| j.to_string()));
            }
        });
    }

    /// Set each time the offscreen page draws something new.
    pub fn watch_drawing(wv: &WebView) -> Rc<Cell<bool>> {
        let drawn = Rc::new(Cell::new(true));
        if let Some(window) = window(wv) {
            let drawn = drawn.clone();
            window.connect_damage_event(move |_, _| {
                drawn.set(true);
                false
            });
        }
        drawn
    }

    /// Part of the offscreen page as [left, top, width, height], ready for GPUI to draw.
    pub fn picture(wv: &WebView, part: [f32; 4]) -> Option<Arc<gpui::RenderImage>> {
        let page = wv.webview().toplevel()?.downcast::<gtk::OffscreenWindow>().ok()?.surface()?;
        let scale = page.device_scale().0;
        let [x, y, w, h] = part.map(f64::from);
        let (width, height) = ((w * scale).ceil() as i32, (h * scale).ceil() as i32);
        let copy = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, width, height).ok()?;
        let draw = gtk::cairo::Context::new(&copy).ok()?;
        draw.scale(scale, scale);
        draw.set_source_surface(&page, -x, -y).ok()?;
        draw.paint().ok()?;
        drop(draw);
        // Cairo's BGRA is what GPUI wants.
        let pixels = copy.take_data().ok()?.to_vec();
        let frame = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
        Some(Arc::new(gpui::RenderImage::new(vec![image::Frame::new(frame)])))
    }

    fn window(wv: &WebView) -> Option<gtk::Window> {
        wv.webview().toplevel()?.downcast().ok()
    }

    pub fn resize(wv: &WebView, width: f64, height: f64) {
        if let Some(w) = window(wv) {
            w.resize(width as i32, height as i32);
        }
    }

    pub fn close(wv: &WebView) {
        hide_window(wv);
        if let Some(w) = window(wv) {
            let win_key = w.as_ptr() as usize;
            let removed = GTK_WINDOWS.with(|set| set.borrow_mut().remove(&win_key));
            if removed {
                let _ = ACTIVE_GTK_VIEWS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_sub(1)));
            }
            unsafe { w.destroy() };
        }
        wake_gtk();
    }

    pub fn clear_isolated_world(_wv: &WebView) {}

    pub fn clear_browsing_data(wv: &WebView, tx: futures::channel::oneshot::Sender<Result<String, String>>) {
        let mut errs = Vec::new();
        match wv.cookies() {
            Ok(list) => {
                for c in list {
                    if let Err(e) = wv.delete_cookie(&c) {
                        errs.push(e.to_string());
                    }
                }
            }
            Err(e) => errs.push(e.to_string()),
        }
        let outcome = if errs.is_empty() {
            Ok("Cleared live WebKitGTK cookies.".into())
        } else {
            Err(format!("Failed to delete some WebView cookies: {}", errs.join("; ")))
        };
        let _ = tx.send(outcome);
    }

    pub fn prepare_image_blocker() {}

    pub fn set_images(_: i64, wv: &WebView, allow: bool) {
        if let Some(s) = WebViewExt::settings(&wv.webview()) {
            s.set_auto_load_images(allow);
        }
    }

    pub fn cleanup(_: i64) {}

    /// The host claims Mac Safari by default, which Turnstile rejects next to Linux's real platform.
    pub fn set_user_agent(wv: &WebView, agent: &str) {
        if agent.contains("Macintosh") {
            return;
        }
        if let Some(s) = WebViewExt::settings(&wv.webview()) {
            s.set_user_agent((!agent.is_empty()).then_some(agent));
        }
    }

    pub fn load_html(_view: i64, wv: &WebView, html: &str, base: &str, _mime: Option<&str>) {
        wv.webview().load_html(html, (!base.is_empty()).then_some(base));
    }

    pub fn stop(wv: &WebView) {
        wv.webview().stop_loading();
    }

    thread_local! {
        /// Views on show: the view, its window, and the offscreen box it came from.
        static SHOWN: RefCell<Vec<(gtk::Widget, gtk::Window, gtk::Box)>> = const { RefCell::new(Vec::new()) };
    }

    /// Moves the view into a real window for the user. Closing the window calls on_close, and the caller hides the view.
    pub fn present(wv: &WebView, title: &str, on_close: impl Fn() + 'static) {
        let widget: gtk::Widget = wv.webview().upcast();
        if SHOWN.with(|s| s.borrow().iter().any(|e| e.0 == widget)) {
            return;
        }
        let Some(home) = widget.parent().and_then(|p| p.downcast::<gtk::Box>().ok()) else { return };
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(title);
        window.set_default_size(widget.allocated_width().max(1), widget.allocated_height().clamp(1, 800));
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.add(&vbox);
        let _ = wv.reparent(&vbox);
        window.connect_delete_event(move |_, _| {
            on_close();
            glib::Propagation::Stop
        });
        window.show_all();
        window.present();
        SHOWN.with(|s| s.borrow_mut().push((widget, window, home)));
    }

    /// Puts the view back offscreen if it's on show.
    pub fn hide_window(wv: &WebView) {
        let widget: gtk::Widget = wv.webview().upcast();
        let entry = SHOWN.with(|s| {
            let mut s = s.borrow_mut();
            s.iter().position(|e| e.0 == widget).map(|i| s.remove(i))
        });
        if let Some((_, window, home)) = entry {
            let _ = wv.reparent(&home);
            unsafe { window.destroy() };
        }
    }

    pub fn show_window(_: &WebView) {}

    pub fn keep_running_hidden(wv: &WebView) {
        wv.webview().set_is_muted(true);
    }

    /// Runs at the start of every page, in every frame.
    pub fn add_script(wv: &WebView, js: &str) {
        if let Some(m) = wv.webview().user_content_manager() {
            m.add_script(&UserScript::new(js, UserContentInjectedFrames::AllFrames, UserScriptInjectionTime::Start, &[], &[]));
        }
    }

    /// action is 0 down, 1 up, 2 drag, 3 move. (x, y) are CSS pixels from the top-left. GDK events reach the page as trusted mouse events.
    pub fn touch(wv: &WebView, action: i64, x: f64, y: f64) {
        use glib::translate::{ToGlibPtr, ToGlibPtrMut};
        let widget = wv.webview();
        let Some(window) = widget.window() else { return };
        let Some(pointer) = gtk::gdk::Display::default().and_then(|d| d.default_seat()).and_then(|s| s.pointer()) else { return };
        // A down is preceded by a move, so the page has the pointer in place.
        let steps: &[gtk::gdk::EventType] = match action {
            0 => &[gtk::gdk::EventType::MotionNotify, gtk::gdk::EventType::ButtonPress],
            1 => &[gtk::gdk::EventType::ButtonRelease],
            2 | 3 => &[gtk::gdk::EventType::MotionNotify],
            _ => return,
        };
        for kind in steps {
            let mut event = gtk::gdk::Event::new(*kind);
            let held = if action == 3 || (action == 0 && *kind == gtk::gdk::EventType::MotionNotify) { 0 } else { gtk::gdk::ModifierType::BUTTON1_MASK.bits() };
            unsafe {
                let raw: *mut gtk::gdk::ffi::GdkEvent = event.to_glib_none_mut().0;
                if *kind == gtk::gdk::EventType::MotionNotify {
                    let e = raw as *mut gtk::gdk::ffi::GdkEventMotion;
                    (*e).window = window.to_glib_full();
                    (*e).send_event = 1;
                    (*e).x = x;
                    (*e).y = y;
                    (*e).x_root = x;
                    (*e).y_root = y;
                    (*e).state = held;
                } else {
                    let e = raw as *mut gtk::gdk::ffi::GdkEventButton;
                    (*e).window = window.to_glib_full();
                    (*e).send_event = 1;
                    (*e).x = x;
                    (*e).y = y;
                    (*e).x_root = x;
                    (*e).y_root = y;
                    (*e).state = held;
                    (*e).button = 1;
                }
                gtk::gdk::ffi::gdk_event_set_device(raw, pointer.to_glib_none().0);
                gtk::gdk::ffi::gdk_event_set_source_device(raw, pointer.to_glib_none().0);
            }
            widget.event(&event);
        }
    }
}

static WEB_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_data_dir(dir: PathBuf) {
    let _ = WEB_DATA_DIR.set(dir);
}

fn web_data_dir() -> Option<PathBuf> {
    WEB_DATA_DIR.get().cloned().or_else(|| crate::portable::data().map(|d| d.join("webview")))
}

thread_local! {
    /// Single shared WebContext so all WebViews share one browser profile and process.
    static WEB_CONTEXT: RefCell<Option<wry::WebContext>> = const { RefCell::new(None) };
}

/// Runs `f` with the single shared `wry::WebContext` (never dropped while views remain alive).
pub fn with_context<R>(f: impl FnOnce(&mut wry::WebContext) -> R) -> R {
    WEB_CONTEXT.with(|cell| {
        let mut guard = cell.borrow_mut();
        let ctx = guard.get_or_insert_with(|| wry::WebContext::new(web_data_dir()));
        f(ctx)
    })
}

/// Every WebView Nano makes starts here. WebView2 refuses a second view whose browser options differ.
pub fn builder(context: &mut wry::WebContext) -> wry::WebViewBuilder<'_> {
    let builder = wry::WebViewBuilder::new_with_web_context(context);
    #[cfg(windows)]
    let builder = wry::WebViewBuilderExtWindows::with_additional_browser_args(builder, native::BROWSER_ARGS);
    builder
}

/// JavaScript that's true when the page's origin matches one of Chromium's origin rules.
fn origin_check(rules: &[String]) -> String {
    let checks: Vec<String> = rules
        .iter()
        .map(|r| match r.split_once("://*.") {
            Some((scheme, host)) => format!(
                "(location.protocol === {} && (location.hostname === {h} || location.hostname.endsWith('.' + {h})))",
                Value::from(format!("{scheme}:")),
                h = Value::from(host.trim_end_matches('/'))
            ),
            None => format!("location.origin === {}", Value::from(r.trim_end_matches('/'))),
        })
        .collect();
    if checks.is_empty() { "false".into() } else { checks.join(" || ") }
}

/// Runs `js`, an expression, in an isolated world unseen by the page's scripts (Cloudflare Turnstile checks main world).
pub fn read_page(wv: &wry::WebView, js: &str, done: impl FnOnce(String) + Send + 'static) {
    native::read_page(wv, js, done);
}

fn wv_debug_enabled() -> bool {
    cfg!(debug_assertions) && std::env::var_os("NANO_WV_DEBUG").is_some()
}

/// With NANO_WV_DEBUG set in debug builds, logs a message with seconds since the first one, to see gaps between requests.
fn debug(dir: &str, text: &str) {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    if wv_debug_enabled() {
        let t = START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64();
        tracing::debug!(target: "webviews", "[{t:9.3}] {dir} {}", truncate(text, 300));
    }
}

fn truncate(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

fn rect(width: f64, height: f64) -> wry::Rect {
    wry::Rect {
        position: wry::dpi::LogicalPosition::new(0.0, 0.0).into(),
        size: wry::dpi::LogicalSize::new(width, height).into(),
    }
}

#[cfg(any(windows, test))]
fn finite_touch_params(action: i64, x: f64, y: f64) -> Option<String> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let (kind, buttons) = match action {
        0 => ("mousePressed", 1),
        1 => ("mouseReleased", 0),
        2 => ("mouseMoved", 1),
        _ => return None,
    };
    Some(serde_json::json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1 }).to_string())
}

const MAX_INTERCEPT_BYTES: u64 = 64 * 1024 * 1024;
const INTERCEPT_CHUNK_BYTES: usize = 48 * 1024;

#[cfg(any(windows, test))]
fn load_html_target(base: &str) -> Option<(String, String)> {
    let trimmed = base.trim().split('#').next()?.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "http" && scheme_lower != "https" {
        return None;
    }
    if rest.is_empty() {
        return None;
    }
    let has_path = rest.contains('/') || rest.contains('?');
    if !has_path {
        let target = format!("{trimmed}/");
        // Trailing slash before `*` prevents `https://example.com*` from matching `https://example.com.evil.com/`.
        let filter = format!("{trimmed}/*");
        return Some((target, filter));
    }
    let (auth_and_path, _query) = rest.split_once('?').map_or((rest, None), |(a, q)| (a, Some(q)));
    if !auth_and_path.contains('/') {
        let (auth, q) = rest.split_once('?')?;
        let target = format!("{scheme}://{auth}/?{q}");
        let filter = format!("{scheme}://{auth}/*");
        return Some((target, filter));
    }
    Some((trimmed.to_string(), format!("{trimmed}*")))
}

#[cfg(any(windows, test))]
fn matches_load_target(uri: &str, target: &str) -> bool {
    let norm = |s: &str| {
        let base = s.split('#').next().unwrap_or(s);
        let Some((scheme, rest)) = base.split_once("://") else { return base.to_string() };
        let scheme_l = scheme.to_ascii_lowercase();
        let (auth, tail) = rest.split_once('/').map_or((rest, ""), |(a, t)| (a, t));
        let auth_l = auth.to_ascii_lowercase();
        let auth_norm = if scheme_l == "https" {
            auth_l.strip_suffix(":443").unwrap_or(&auth_l)
        } else if scheme_l == "http" {
            auth_l.strip_suffix(":80").unwrap_or(&auth_l)
        } else {
            &auth_l
        };
        format!("{scheme_l}://{auth_norm}/{tail}")
    };
    norm(uri) == norm(target)
}

#[cfg(any(windows, test))]
fn parse_cdp_eval(raw: &str, on_stale_ctx: impl FnOnce()) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return "null".into();
    };
    if v.get("exceptionDetails").is_some() {
        let desc = v["exceptionDetails"]["exception"]["description"].as_str().unwrap_or("");
        if desc.contains("Cannot find context") || desc.contains("Execution context was destroyed") {
            on_stale_ctx();
        }
        return "null".into();
    }
    if v["error"]["code"].as_i64() == Some(-32000) || v["code"].as_i64() == Some(-32000) {
        on_stale_ctx();
        return "null".into();
    }
    match v["result"].get("value") {
        Some(val) => serde_json::to_string(val).unwrap_or_else(|_| "null".into()),
        None => "null".into(),
    }
}

#[cfg(any(windows, test))]
fn sanitize_load_mime(mime: Option<&str>) -> String {
    let base = mime
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let valid_media = base.contains('/')
        && !base.contains('\r')
        && !base.contains('\n')
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'+' | b'-'));
    let media = if !valid_media || base == "text/plain" {
        "text/html"
    } else {
        base.as_str()
    };
    // WebView.kt decodes base64 payloads into UTF-8 text before sending loadHtml.
    format!("{media}; charset=utf-8")
}

/// Verifies `candidate` resolves inside `<host_data_dir>/cache/wv-intercept` before reading or deleting it.
fn safe_intercept_file(data_dir: &std::path::Path, candidate: &std::path::Path) -> Option<std::path::PathBuf> {
    let dir = std::fs::canonicalize(data_dir.join("cache").join("wv-intercept")).ok()?;
    let file = std::fs::canonicalize(candidate).ok()?;
    if file.is_file() && file.starts_with(&dir) { Some(file) } else { None }
}

fn stream_intercept_file(wv: &wry::WebView, id: &str, meta: &Value, path: &std::path::Path) {
    use base64::Engine;
    use std::io::Read;

    let id_js = Value::from(id);
    let deliver_err = || {
        let js = format!(
            "(function d(w) {{ try {{ w.__yomiIntercepted && w.__yomiIntercepted({id_js}, {{\"error\":true}}); }} catch (e) {{}} \
             try {{ for (let i = 0; i < w.frames.length; i++) d(w.frames[i]); }} catch (e) {{}} }})(window)"
        );
        let _ = wv.evaluate_script(&js);
    };
    let Ok(f_meta) = std::fs::metadata(path) else {
        deliver_err();
        return;
    };
    if f_meta.len() > MAX_INTERCEPT_BYTES {
        tracing::warn!(target: "webviews", "refusing oversized intercepted body ({} bytes)", f_meta.len());
        deliver_err();
        return;
    }
    if f_meta.len() == 0 {
        let mut empty = meta.clone();
        empty["body"] = "".into();
        let js = format!(
            "(function d(w) {{ try {{ w.__yomiIntercepted && w.__yomiIntercepted({id_js}, {empty}); }} catch (e) {{}} \
             try {{ for (let i = 0; i < w.frames.length; i++) d(w.frames[i]); }} catch (e) {{}} }})(window)"
        );
        let _ = wv.evaluate_script(&js);
        return;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        deliver_err();
        return;
    };
    let mut buf = vec![0u8; INTERCEPT_CHUNK_BYTES];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let b64 = Value::from(base64::engine::general_purpose::STANDARD.encode(&buf[..n]));
                let js = format!(
                    "(function d(w) {{ try {{ w.__yomiInterceptChunk && w.__yomiInterceptChunk({id_js}, {b64}); }} catch (e) {{}} \
                     try {{ for (let i = 0; i < w.frames.length; i++) d(w.frames[i]); }} catch (e) {{}} }})(window)"
                );
                let _ = wv.evaluate_script(&js);
            }
            Err(_) => {
                deliver_err();
                return;
            }
        }
    }
    let js = format!(
        "(function d(w) {{ try {{ w.__yomiInterceptEnd && w.__yomiInterceptEnd({id_js}, {meta}); }} catch (e) {{}} \
         try {{ for (let i = 0; i < w.frames.length; i++) d(w.frames[i]); }} catch (e) {{}} }})(window)"
    );
    let _ = wv.evaluate_script(&js);
}

#[cfg(test)]
mod tests {
    #[test]
    fn safe_intercept_file_blocks_escape() {
        let base = std::env::temp_dir().join(format!("yomi-wv-safe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let inside = base.join("cache").join("wv-intercept");
        std::fs::create_dir_all(&inside).unwrap();
        let ok = inside.join("wv-1.bin");
        let wrong_dir = base.join("wv-intercept");
        std::fs::create_dir_all(&wrong_dir).unwrap();
        let wrong = wrong_dir.join("wv-1.bin");
        let outside = base.join("secret.txt");
        std::fs::write(&ok, b"hi").unwrap();
        std::fs::write(&wrong, b"nope").unwrap();
        std::fs::write(&outside, b"nope").unwrap();
        assert!(super::safe_intercept_file(&base, &ok).is_some());
        assert!(super::safe_intercept_file(&base, &wrong).is_none());
        assert!(super::safe_intercept_file(&base, &outside).is_none());
        assert!(super::safe_intercept_file(&base, &inside.join("../../secret.txt")).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn origin_rules_become_checks() {
        let c = super::origin_check(&["https://comix.to".into(), "https://*.example.com".into()]);
        assert!(c.contains(r#"location.origin === "https://comix.to""#));
        assert!(c.contains(r#"location.hostname.endsWith('.' + "example.com")"#));
        assert_eq!(super::origin_check(&[]), "false");
    }

    #[test]
    fn sanitize_load_mime_keeps_xml_svg_and_strips_crlf() {
        assert_eq!(super::sanitize_load_mime(None), "text/html; charset=utf-8");
        assert_eq!(super::sanitize_load_mime(Some("text/plain; charset=iso-8859-1")), "text/html; charset=utf-8");
        assert_eq!(super::sanitize_load_mime(Some("application/xhtml+xml; charset=utf-8")), "application/xhtml+xml; charset=utf-8");
        assert_eq!(super::sanitize_load_mime(Some("image/svg+xml\r\nX-Evil: 1")), "text/html; charset=utf-8");
    }

    #[test]
    fn touch_params_reject_non_finite_and_bad_actions() {
        assert!(super::finite_touch_params(0, f64::NAN, 10.0).is_none());
        assert!(super::finite_touch_params(0, 10.0, f64::INFINITY).is_none());
        assert!(super::finite_touch_params(2, f64::NEG_INFINITY, 10.0).is_none());
        assert!(super::finite_touch_params(99, 1.0, 2.0).is_none());
        let ok = super::finite_touch_params(0, 12.5, 34.0).unwrap();
        assert!(ok.contains("\"mousePressed\"") && ok.contains("12.5"));
    }

    #[test]
    fn cookie_host_and_cache_handle_ipv6_and_lru() {
        assert_eq!(super::cookie_host_from_url("http://[::1]:8080/foo").as_deref(), Some("::1"));
        assert_eq!(super::cookie_host_from_url("https://user:pw@Example.COM:443/a?b=1").as_deref(), Some("example.com"));
        assert_eq!(super::cookie_host_from_url("not-a-url"), None);
        assert_eq!(super::cookie_host_from_url("http://[::1]evil/foo"), None);

        let mut cache = super::CookieCache::default();
        let k = super::CookieKey { name: "cf_clearance".into(), domain: "example.com".into(), path: "/".into() };
        assert!(cache.insert(k.clone(), "v1".into()));
        assert!(!cache.insert(k.clone(), "v1".into()));
        assert!(cache.insert(k.clone(), "v2".into()));
        for i in 0..super::MAX_KNOWN_COOKIES {
            let ki = super::CookieKey { name: format!("c{i}"), domain: "example.com".into(), path: "/".into() };
            cache.insert(ki, "x".into());
        }
        assert_eq!(cache.len(), super::MAX_KNOWN_COOKIES);
        assert!(cache.insert(k, "v2".into()), "oldest key should have been evicted by LRU");
    }

    #[test]
    fn load_html_target_blocks_prefix_domain_spoofing() {
        assert!(super::load_html_target("httpfoo://example.com").is_none());
        let (target, filter) = super::load_html_target("https://example.com").unwrap();
        assert_eq!(target, "https://example.com/");
        assert_eq!(filter, "https://example.com/*");
        assert!(super::matches_load_target("https://EXAMPLE.com/#frag", &target));
        assert!(!super::matches_load_target("https://example.com.evil.com/", &target));

        let (t2, f2) = super::load_html_target("https://example.com/reader/1").unwrap();
        assert_eq!(f2, "https://example.com/reader/1*");
        assert!(super::matches_load_target("https://example.com/reader/1", &t2));
        assert!(super::matches_load_target("https://example.com:443/reader/1", &t2));
        assert!(!super::matches_load_target("https://example.com/reader/10", &t2));
    }

    #[test]
    fn parse_cdp_eval_handles_values_and_stale_context() {
        let mut invalidated = false;
        assert_eq!(super::parse_cdp_eval(r#"{"result":{"type":"boolean","value":true}}"#, || invalidated = true), "true");
        assert!(!invalidated);
        assert_eq!(super::parse_cdp_eval(r#"{"result":{"type":"object","value":[10,20,300,65]}}"#, || invalidated = true), "[10,20,300,65]");
        assert_eq!(super::parse_cdp_eval(r#"{"result":{"type":"undefined"}}"#, || invalidated = true), "null");
        assert_eq!(super::parse_cdp_eval(r#"{"exceptionDetails":{"exception":{"description":"Cannot find context with specified id"}}}"#, || invalidated = true), "null");
        assert!(invalidated);
        let mut inv2 = false;
        assert_eq!(super::parse_cdp_eval(r#"{"error":{"code":-32000,"message":"stale"}}"#, || inv2 = true), "null");
        assert!(inv2);
        let mut inv3 = false;
        assert_eq!(super::parse_cdp_eval(r#"{"code":-32000,"message":"top"}"#, || inv3 = true), "null");
        assert!(inv3);
    }
}
