//! Site checks and sign-ins in a web view inside the main window, with its cookies handed to the extension host.

use crate::catalog::small_button;
use crate::host::Host;
use crate::store::Store;
use crate::{theme, u};
use futures::channel::oneshot;
use gpui::{
    App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels, Render, Size,
    StatefulInteractiveElement, Styled, Subscription, WeakEntity, Window, WindowHandle, div, px, rgb,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

static HOST_LOCKS: LazyLock<Mutex<HashMap<String, Weak<async_lock::Mutex<()>>>>> = LazyLock::new(Mutex::default);
static CHECK_UI_LOCK: LazyLock<Arc<async_lock::Mutex<()>>> = LazyLock::new(|| Arc::new(async_lock::Mutex::new(())));

/// Normalizes a URL into a lowercase host key (IPv6-safe) for per-host challenge locking.
pub fn host_key_from_url(url: &str) -> String {
    let trimmed = url.trim();
    let rest = trimmed.split_once("://").map_or(trimmed, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if let Some(after) = hostport.strip_prefix('[')
        && let Some((v6, tail)) = after.split_once(']')
        && !v6.is_empty()
        && (tail.is_empty() || tail.starts_with(':'))
    {
        return format!("[{}]", v6.to_ascii_lowercase());
    }
    let host = hostport.split_once(':').map_or(hostport, |(h, _)| h).trim().trim_end_matches('.');
    if host.is_empty() {
        trimmed.to_ascii_lowercase()
    } else {
        host.to_ascii_lowercase()
    }
}

/// Returns a per-host async mutex so different sites can solve challenges concurrently without racing the same site.
pub fn host_lock(host_key: &str) -> Arc<async_lock::Mutex<()>> {
    let mut map = HOST_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if map.len() > 64 {
        map.retain(|_, w| w.strong_count() > 0);
    }
    if let Some(existing) = map.get(host_key).and_then(Weak::upgrade) {
        return existing;
    }
    let next = Arc::new(async_lock::Mutex::new(()));
    map.insert(host_key.to_string(), Arc::downgrade(&next));
    next
}

fn registrable_domain(host: &str) -> String {
    let clean = host.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if clean.is_empty() || clean.contains(':') || clean.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return clean;
    }
    let labels: Vec<&str> = clean.split('.').filter(|l| !l.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let tail2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    const MULTI_TLD: &[&str] = &[
        "co.uk", "org.uk", "ac.uk", "gov.uk", "com.au", "net.au", "org.au",
        "co.jp", "ne.jp", "or.jp", "com.br", "com.mx", "co.kr", "co.in",
        "com.tw", "com.hk", "co.nz", "co.za", "co.id", "com.sg", "com.ar",
        "com.tr", "com.vn", "co.th", "com.ph", "com.my", "com.pe", "com.co",
        "pages.dev", "github.io", "workers.dev", "netlify.app", "vercel.app",
        "blogspot.com", "wordpress.com",
    ];
    if MULTI_TLD.contains(&tail2.as_str()) && labels.len() >= 3 {
        labels[labels.len() - 3..].join(".")
    } else {
        tail2
    }
}

fn url_scheme_and_host(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme_l = scheme.to_ascii_lowercase();
    if scheme_l != "http" && scheme_l != "https" {
        return None;
    }
    let auth = rest.split(['/', '?', '#']).next()?;
    let hostport = auth.rsplit_once('@').map_or(auth, |(_, hp)| hp);
    let host = if let Some(after) = hostport.strip_prefix('[') {
        let (v6, tail) = after.split_once(']')?;
        if v6.is_empty() || !(tail.is_empty() || tail.starts_with(':')) {
            return None;
        }
        v6.to_ascii_lowercase()
    } else {
        let h = hostport.split_once(':').map_or(hostport, |(h, _)| h).trim().trim_end_matches('.');
        if h.is_empty() { return None; }
        h.to_ascii_lowercase()
    };
    Some((scheme_l, host))
}

fn filter_site_cookies(cookies: &[wry::cookie::Cookie<'static>], target_url: &str, visited_urls: &[String]) -> Vec<(String, Vec<String>)> {
    let mut allowed_bases: HashSet<String> = HashSet::new();
    let mut default_scheme = "https".to_string();
    if let Some((scheme, host)) = url_scheme_and_host(target_url) {
        default_scheme = scheme;
        allowed_bases.insert(registrable_domain(&host));
    }
    for u in visited_urls {
        if let Some((_, host)) = url_scheme_and_host(u) {
            let base = registrable_domain(&host);
            if base != "cloudflare.com" && base != "challenges.cloudflare.com" {
                allowed_bases.insert(base);
            }
        }
    }
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for c in cookies {
        let domain = c
            .domain()
            .map(|d| d.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .or_else(|| url_scheme_and_host(target_url).map(|(_, h)| h))
            .unwrap_or_default();
        if domain.is_empty() {
            continue;
        }
        let base = registrable_domain(&domain);
        if !allowed_bases.contains(&base) {
            continue;
        }
        let scheme = if c.secure() == Some(true) { "https" } else { default_scheme.as_str() };
        let host_fmt = if domain.contains(':') && !domain.starts_with('[') {
            format!("[{domain}]")
        } else {
            domain
        };
        let path = c.path().unwrap_or("/");
        let path_fmt = if path.starts_with('/') { path.to_string() } else { format!("/{path}") };
        let cookie_url = format!("{scheme}://{host_fmt}{path_fmt}");
        grouped.entry(cookie_url).or_default().push(c.to_string());
    }
    let mut out: Vec<(String, Vec<String>)> = grouped.into_iter().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

const PAGE_STATE_JS: &str = r#"(() => {
  const challenge = /just a moment|attention required|un instant|checking your browser/i.test(document.title || '')
    || !!document.querySelector('#challenge-form, #challenge-running, #challenge-stage, #cf-challenge-running, #cf-please-wait, .cf-browser-verification, [name="cf-turnstile-response"]');
  if (challenge) return 'challenge';
  if (document.readyState === 'complete' && !!document.body && document.body.innerText.trim().length > 0) return 'passed';
  return 'loading';
})()"#;

/// The checkbox as [left, top, width, height], or [] once it's solved.
const WIDGET_JS: &str = r#"(() => {
  const input = document.querySelector('[name="cf-turnstile-response"]');
  if (input?.value) return [];
  const box = input?.parentElement;
  if (!box) return null;
  let r = box.getBoundingClientRect();
  if (r.width < 100 || r.height < 60) return null;
  if (r.top < 0 || r.left < 0 || r.bottom > innerHeight || r.right > innerWidth) {
    box.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    r = box.getBoundingClientRect();
  }
  // Its frame is hidden from us, so trim a wide box to size.
  const style = getComputedStyle(box);
  const centred = /center|end|right/.test(style.justifyContent + ' ' + style.textAlign);
  const compact = r.height > 100;
  const width = centred ? r.width : Math.min(r.width, compact ? 150 : 300);
  const height = centred ? r.height : Math.min(r.height, compact ? 140 : 65);
  return [r.left, r.top, width, height].map(Math.round);
})()"#;

/// The checkbox alone is small enough to miss, so checks are zoomed in.
const ZOOM: f32 = 1.5;

const TIMEOUT: Duration = Duration::from_secs(120);
/// Most checks pass on their own by now. After this the window shows so you can click.
const SHOW_AFTER: Duration = Duration::from_secs(12);
/// Quick checks pass before this, so the pill only shows for slower ones.
const PILL_AFTER: Duration = Duration::from_secs(2);

/// A check closes itself when passed, a sign-in waits for you to close it.
enum Mode {
    Check(oneshot::Sender<Result<bool, String>>),
    SignIn(oneshot::Sender<()>),
    /// An extension's own view, borrowed while it wants a tap.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Extension,
}

type SignInSnapshot = (String, Arc<Mutex<Vec<wry::cookie::Cookie<'static>>>>, Arc<Mutex<Vec<String>>>);

pub struct Check {
    // Dropped before the view, so it can put the view back first.
    #[cfg(not(target_os = "linux"))]
    crop: Option<crate::webviews::native::Crop>,
    webview: Rc<wry::WebView>,
    extension: bool,
    title: &'static str,
    shown: bool,
    waiting: bool,
    site: String,
    root: WeakEntity<crate::Root>,
    store: Entity<Store>,
    /// Set when the user closes the panel's own window.
    #[cfg(target_os = "linux")]
    closed: Arc<std::sync::atomic::AtomicBool>,
    /// The checkbox as last drawn. Its web view stays offscreen.
    #[cfg(target_os = "linux")]
    picture: Option<Arc<gpui::RenderImage>>,
    /// The checkbox to crop to, once the page has one.
    widget: Option<[f32; 4]>,
    /// Ticked, so it hides while the page finishes.
    solved: bool,
    /// Shared final-snapshot slot for `SignIn` so closing between ticks keeps latest cookies.
    sign_in_snapshot: Option<SignInSnapshot>,
    /// Keeps per-host / single-slot UI locks alive until the panel finishes closing.
    _locks: Vec<async_lock::MutexGuardArc<()>>,
    _sub: Subscription,
}

impl Drop for Check {
    fn drop(&mut self) {
        if let Some((ref target_url, ref last_arc, ref visited_arc)) = self.sign_in_snapshot {
            let visited = visited_arc.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let snap = collect_scoped_cookies(&self.webview, target_url, &visited);
            if !snap.is_empty() {
                *last_arc.lock().unwrap_or_else(|e| e.into_inner()) = snap;
            }
        }
        crate::webviews::native::clear_isolated_world(&self.webview);
        // Tear down non-extension pages immediately so embedded iframes (like YouTube) stop and free memory.
        if !self.extension {
            crate::webviews::native::stop(&self.webview);
            #[cfg(not(target_os = "linux"))]
            let _ = self.webview.load_url("about:blank");
        }
        #[cfg(target_os = "linux")]
        if !self.extension {
            crate::webviews::native::close(&self.webview);
        }
        // Destroying a view that has the keyboard leaves macOS delivering each unused key up to three times
        #[cfg(not(target_os = "linux"))]
        let _ = self.webview.focus_parent();
        // A borrowed view goes back the way it came.
        if self.extension {
            let _ = self.webview.zoom(1.);
        }
    }
}

pub fn live_webview(cx: &App) -> Option<Rc<wry::WebView>> {
    let main = main_window(cx)?;
    main.read_with(cx, |root, cx| root.check.as_ref().map(|c| c.read(cx).webview.clone())).ok().flatten()
}

pub fn browser_user_agent(_extension_agent: String) -> String {
    if cfg!(target_os = "macos") {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Safari/605.1.15".into()
    } else {
        String::new()
    }
}

fn main_window(cx: &App) -> Option<WindowHandle<crate::Root>> {
    cx.windows().into_iter().find_map(|w| w.downcast::<crate::Root>())
}

/// Resolves `Ok(true)` once the clearance cookie reaches the host, or `Err(reason)` if unavailable/cancelled/timed out.
pub fn solve(cx: &mut App, host: Arc<Host>, url: String, user_agent: String) -> oneshot::Receiver<Result<bool, String>> {
    let (tx, rx) = oneshot::channel();
    cx.spawn(async move |cx| {
        let ui_guard = CHECK_UI_LOCK.lock_arc().await;
        let create_guard = crate::webviews::create_lock().lock_arc().await;
        cx.update(|cx| open(cx, host, url, user_agent, "Verify to continue", Mode::Check(tx), vec![ui_guard]));
        drop(create_guard);
    })
    .detach();
    rx
}

/// Opens the site to sign in under the same per-host & UI locks as `solve()`. Resolves once closed and cookies are flushed.
pub fn browse(cx: &mut App, source: &crate::Source) -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    let (host, url) = (source.host.clone(), source.base_url.clone());
    let hlock = host_lock(&host_key_from_url(&url));
    cx.spawn(async move |cx| {
        let host_guard = hlock.lock_arc().await;
        let ui_guard = CHECK_UI_LOCK.lock_arc().await;
        let create_guard = crate::webviews::create_lock().lock_arc().await;
        cx.update(|cx| {
            open(
                cx,
                host,
                url,
                browser_user_agent(String::new()),
                "Sign in, then close this",
                Mode::SignIn(tx),
                vec![host_guard, ui_guard],
            );
        });
        drop(create_guard);
    })
    .detach();
    rx
}

fn open(
    cx: &mut App,
    host: Arc<Host>,
    url: String,
    user_agent: String,
    title: &'static str,
    mode: Mode,
    locks: Vec<async_lock::MutexGuardArc<()>>,
) {
    let Some(main) = main_window(cx) else {
        tracing::warn!(target: "challenge", "main window unavailable for verification");
        match mode {
            Mode::Check(tx) => {
                let _ = tx.send(Err("Main window is not available for verification.".into()));
            }
            Mode::SignIn(_done) => {
                // Drop `done` without sending so callers (`browse.rs`/`manga.rs`) don't reload after open failure.
            }
            Mode::Extension => {}
        }
        return;
    };
    let _ = main.update(cx, |root, window, cx| {
        let built = crate::webviews::with_context(|context| {
            let mut builder = crate::webviews::builder(context).with_url(&url).with_bounds(rect(crate::titlebar::viewport(window)));
            if !user_agent.is_empty() {
                builder = builder.with_user_agent(&user_agent);
            }
            // Linux can't embed WebKitGTK in gpui's window, so the panel's view lives in its own window.
            #[cfg(target_os = "linux")]
            let built = crate::webviews::native::build(builder, 600., 724.);
            #[cfg(not(target_os = "linux"))]
            let built = builder.build_as_child(window);
            built
        });
        let webview = match built {
            Ok(wv) => wv,
            Err(e) => {
                tracing::warn!(target: "challenge", "system webview unavailable: {e}");
                match mode {
                    Mode::Check(tx) => {
                        let _ = tx.send(Err(format!("System WebView is unavailable: {e}")));
                    }
                    Mode::SignIn(_done) => {
                        // Drop `done` without sending so callers don't reload after open failure.
                    }
                    Mode::Extension => {}
                }
                return;
            }
        };
        let root_weak = cx.weak_entity();
        let store = root.store.clone();
        let check = cx.new(|cx| Check::new(Rc::new(webview), host, url, user_agent, title, mode, root_weak, store, locks, window, cx));
        root.check_sub = Some(cx.observe(&check, |_, _, cx| cx.notify()));
        root.check = Some(check);
        cx.notify();
    });
}

/// Shows the extension view that wants a tap, or takes it down.
#[cfg(not(target_os = "linux"))]
pub fn sync_extension(cx: &mut App, shown: Option<(i64, Rc<wry::WebView>, Arc<Host>)>) {
    let Some(main) = main_window(cx) else { return };
    let _ = main.update(cx, |root, window, cx| {
        if root.ext_check.as_ref().map(|c| c.0) == shown.as_ref().map(|s| s.0) {
            return;
        }
        root.ext_check = shown.map(|(id, webview, host)| {
            let (root_weak, store) = (cx.weak_entity(), root.store.clone());
            let check = cx.new(|cx| Check::new(webview, host, String::new(), String::new(), "Verify to continue", Mode::Extension, root_weak, store, Vec::new(), window, cx));
            let sub = cx.observe(&check, |_, _, cx| cx.notify());
            (id, check, sub)
        });
        cx.notify();
    });
}

impl Check {
    pub fn is_open(&self) -> bool {
        self.shown && !self.solved
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        webview: Rc<wry::WebView>,
        host: Arc<Host>,
        url: String,
        user_agent: String,
        title: &'static str,
        mode: Mode,
        root: WeakEntity<crate::Root>,
        store: Entity<Store>,
        locks: Vec<async_lock::MutexGuardArc<()>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Kept drawn off to the side so the page runs at full speed.
        crate::webviews::native::keep_running_hidden(&webview);
        #[cfg(not(target_os = "linux"))]
        let crop = crate::webviews::native::Crop::new(&webview, window);
        let sign_in = matches!(mode, Mode::SignIn(_));
        let extension = matches!(mode, Mode::Extension);
        #[cfg(target_os = "linux")]
        let can_crop = true;
        #[cfg(not(target_os = "linux"))]
        let can_crop = crop.is_some();
        if !sign_in && can_crop {
            let _ = webview.zoom(ZOOM.into());
        }
        let site = host_key_from_url(&url);
        let close_root = root.clone();
        #[cfg(target_os = "linux")]
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(target_os = "linux")]
        let watch_closed = closed.clone();

        let visited_shared = Arc::new(Mutex::new(vec![url.clone()]));
        let last_shared = Arc::new(Mutex::new(Vec::<wry::cookie::Cookie<'static>>::new()));
        let sign_in_snapshot = sign_in.then(|| (url.clone(), last_shared.clone(), visited_shared.clone()));

        // An extension watches its own page, so there are no cookies to wait for.
        let visited_task = visited_shared.clone();
        let last_task = last_shared.clone();
        let cookies = cx.spawn_in(window, async move |this, cx| {
            if extension {
                return;
            }
            let (mut tx, signed_in) = match mode {
                Mode::Check(tx) => (Some(tx), None),
                Mode::SignIn(done) => (None, Some(done)),
                Mode::Extension => (None, None),
            };
            // Record pre-existing cf_clearance values for the target site only (shared cookie store holds all sites).
            let target_base = url_scheme_and_host(&url).map(|(_, h)| registrable_domain(&h)).unwrap_or_default();
            let mut stale: Option<Vec<String>> = None;
            let mut deleted_stale = false;
            let mut challenge_ticks = 0u32;
            let started = std::time::Instant::now();
            // Single in-flight page-state eval prevents out-of-order races and unbounded pending queues.
            let state_code = Arc::new(std::sync::atomic::AtomicU8::new(0)); // 0=none, 1=loading, 2=passed, 3=challenge
            let state_in_flight = Arc::new(AtomicBool::new(false));
            let agent = Arc::new(Mutex::new(user_agent.clone()));
            let mut clear_ticks = 0;
            let mut shown = sign_in;
            let mut sign_in_tick = 0u32;
            if sign_in {
                let _ = this.update(cx, |this: &mut Check, cx| {
                    this.shown = true;
                    cx.notify();
                });
            }
            let finish = |cx: &mut gpui::AsyncWindowContext| {
                let _ = close_root.update(cx, |r: &mut crate::Root, cx| {
                    r.check = None;
                    cx.notify();
                });
            };
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                #[cfg(target_os = "linux")]
                if watch_closed.load(Ordering::Relaxed) {
                    finish(cx);
                    if sign_in {
                        break;
                    }
                    if let Some(tx) = tx.take() {
                        let _ = tx.send(Err("Verification was cancelled".into()));
                    }
                    return;
                }
                if !sign_in && !shown && started.elapsed() > PILL_AFTER {
                    let _ = this.update(cx, |this: &mut Check, cx| {
                        this.waiting = true;
                        cx.notify();
                    });
                }
                if !shown && started.elapsed() > SHOW_AFTER {
                    shown = true;
                    let _ = this.update(cx, |this: &mut Check, cx| {
                        this.shown = true;
                        cx.notify();
                    });
                }
                // Give up eventually, or every queued page waits behind it.
                if !sign_in && started.elapsed() > TIMEOUT {
                    finish(cx);
                    if let Some(tx) = tx.take() {
                        let _ = tx.send(Err("Verification timed out".into()));
                    }
                    return;
                }
                // Clone the Rc out of Check so cookies_for_url runs without holding a GPUI Entity borrow.
                let Ok((wv_rc, current_url)) = this.update(cx, |this: &mut Check, _| {
                    (this.webview.clone(), this.webview.url().ok())
                }) else {
                    break;
                };
                if let Some(cur) = current_url
                    && cur.starts_with("http")
                {
                    let mut v = visited_task.lock().unwrap_or_else(|e| e.into_inner());
                    if !v.iter().any(|u| u == &cur) && v.len() < 16 {
                        v.push(cur);
                    }
                }
                let visited_urls = visited_task.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if sign_in {
                    sign_in_tick = sign_in_tick.wrapping_add(1);
                    if sign_in_tick == 1 || sign_in_tick.is_multiple_of(3) {
                        let snap = collect_scoped_cookies(&wv_rc, &url, &visited_urls);
                        *last_task.lock().unwrap_or_else(|e| e.into_inner()) = snap;
                    }
                    if agent.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                        let agent_cb = agent.clone();
                        crate::webviews::read_page(&wv_rc, "navigator.userAgent", move |r| {
                            if let Ok(ua) = serde_json::from_str::<String>(&r)
                                && !ua.is_empty()
                            {
                                *agent_cb.lock().unwrap_or_else(|e| e.into_inner()) = ua;
                            }
                        });
                    }
                    continue;
                }
                let all_cookies = collect_scoped_cookies(&wv_rc, &url, &visited_urls);
                let url_cookies = all_cookies
                    .iter()
                    .filter(|c| {
                        c.name() == "cf_clearance"
                            && c.domain()
                                .map(|d| registrable_domain(d) == target_base)
                                .unwrap_or(false)
                    })
                    .map(|c| c.value().to_string())
                    .collect::<Vec<_>>();
                let stale_list = stale.get_or_insert_with(|| url_cookies.clone());
                match state_code.swap(0, Ordering::Relaxed) {
                    2 => {
                        clear_ticks += 1;
                        challenge_ticks = 0;
                    }
                    3 => {
                        clear_ticks = 0;
                        challenge_ticks += 1;
                    }
                    1 => {
                        clear_ticks = 0;
                    }
                    _ => {}
                }
                // Only clear this site's stale cf_clearance if an actual challenge page stays stuck for 4+ seconds.
                if !deleted_stale && challenge_ticks >= 4 && !url_cookies.is_empty() && url_cookies.iter().all(|v| stale_list.contains(v)) {
                    deleted_stale = true;
                    for c in all_cookies.iter().filter(|c| {
                        c.name() == "cf_clearance"
                            && c.domain()
                                .map(|d| registrable_domain(d) == target_base)
                                .unwrap_or(false)
                    }) {
                        let _ = wv_rc.delete_cookie(c);
                    }
                    let _ = wv_rc.load_url(&url);
                    continue;
                }
                let needs_agent = agent.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
                if let Some(a) = needs_agent.then(|| agent.clone()) {
                    crate::webviews::read_page(&wv_rc, "navigator.userAgent", move |r| {
                        if let Ok(ua) = serde_json::from_str::<String>(&r)
                            && !ua.is_empty()
                        {
                            *a.lock().unwrap_or_else(|e| e.into_inner()) = ua;
                        }
                    });
                }
                if !state_in_flight.swap(true, Ordering::AcqRel) {
                    let st = state_code.clone();
                    let fl = state_in_flight.clone();
                    crate::webviews::read_page(&wv_rc, PAGE_STATE_JS, move |r| {
                        let code = match r.trim().trim_matches('"') {
                            "passed" => 2,
                            "challenge" => 3,
                            _ => 1,
                        };
                        st.store(code, Ordering::Relaxed);
                        fl.store(false, Ordering::Release);
                    });
                }
                if !url_cookies.iter().any(|v| !stale_list.contains(v)) && clear_ticks < 2 {
                    continue;
                }
                let passed_agent = agent.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if passed_agent.is_empty() {
                    continue;
                }
                let groups = filter_site_cookies(&all_cookies, &url, &visited_urls);
                let mut ok = true;
                for (cookie_url, header_values) in groups {
                    if host.set_cookies(&cookie_url, header_values).await.is_err() {
                        ok = false;
                    }
                }
                if ok {
                    ok = host.call("setUserAgent", serde_json::json!({ "url": url, "userAgent": passed_agent })).await.is_ok();
                }
                finish(cx);
                if let Some(tx) = tx.take() {
                    let _ = tx.send(Ok(ok));
                }
                return;
            }
            if let Some(tx) = tx.take() {
                let _ = tx.send(Err("Verification was cancelled".into()));
            }
            // Closing the panel ends a sign-in, so hand over its final snapshot (including Check::drop capture).
            let final_cookies = last_task.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let final_visited = visited_task.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for (cookie_url, header_values) in filter_site_cookies(&final_cookies, &url, &final_visited) {
                let _ = host.set_cookies(&cookie_url, header_values).await;
            }
            let signed_in_agent = agent.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if !signed_in_agent.is_empty() {
                let _ = host.call("setUserAgent", serde_json::json!({ "url": url, "userAgent": signed_in_agent })).await;
            }
            if let Some(done) = signed_in {
                let _ = done.send(());
            }
        });
        cookies.detach();

        if !sign_in {
            Self::watch_widget(window, cx);
            #[cfg(target_os = "linux")]
            Self::draw_widget(crate::webviews::native::watch_drawing(&webview), window, cx);
        }

        let sub = cx.observe(&store, |_, _, cx| cx.notify());
        Check {
            webview,
            extension,
            title,
            shown: sign_in,
            waiting: false,
            site,
            root,
            store,
            #[cfg(target_os = "linux")]
            closed,
            #[cfg(not(target_os = "linux"))]
            crop,
            #[cfg(target_os = "linux")]
            picture: None,
            widget: None,
            solved: false,
            sign_in_snapshot,
            _locks: locks,
            _sub: sub,
        }
    }

    /// Copies the checkbox into the app's window whenever it changes.
    #[cfg(target_os = "linux")]
    fn draw_widget(drawn: Rc<std::cell::Cell<bool>>, window: &mut Window, cx: &mut Context<Self>) {
        cx.on_release(|this, cx| crate::drop_images(cx, None, this.picture.take().into_iter().collect())).detach();
        cx.spawn_in(window, async move |this, cx| {
            let mut last = None;
            loop {
                cx.background_executor().timer(Duration::from_millis(33)).await;
                let open = this.update_in(cx, |this: &mut Check, window, cx| {
                    let Some(widget) = this.widget.filter(|_| this.shown && !this.solved) else { return };
                    if !drawn.replace(false) && last == Some(widget) {
                        return;
                    }
                    // None while the page has its own window.
                    let Some(picture) = crate::webviews::native::picture(&this.webview, widget) else {
                        drawn.set(true);
                        return;
                    };
                    last = Some(widget);
                    let old = this.picture.replace(picture);
                    crate::drop_images(cx, Some(window), old.into_iter().collect());
                    cx.notify();
                });
                if open.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// The checkbox's picture, which passes the mouse on to the page.
    #[cfg(target_os = "linux")]
    fn drawn_widget(&self, at: (f32, f32), origin: (f32, f32), [ax, ay, aw, ah]: [f32; 4], cx: &mut Context<Self>) -> impl IntoElement {
        let send = move |this: &Self, action: i64, p: gpui::Point<Pixels>| {
            let (x, y) = (f32::from(p.x) - at.0 + ax, f32::from(p.y) - at.1 + ay);
            crate::webviews::native::touch(&this.webview, action, x.into(), y.into());
        };
        div()
            .id("check-widget")
            .occlude()
            .absolute()
            .left(px(at.0 - origin.0))
            .top(px(at.1 - origin.1))
            .w(px(aw))
            .h(px(ah))
            .cursor_pointer()
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                send(this, 0, e.position);
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseUpEvent, _, _| send(this, 1, e.position)))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseUpEvent, _, _| send(this, 1, e.position)))
            .on_mouse_move(cx.listener(move |this, e: &gpui::MouseMoveEvent, _, _| send(this, if e.dragging() { 2 } else { 3 }, e.position)))
            .children(self.picture.clone().map(|p| gpui::img(p).size_full()))
    }

    fn watch_widget(window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let answer = Arc::new(Mutex::new(None::<Option<Vec<f32>>>));
            let in_flight = Arc::new(AtomicBool::new(false));
            let started = std::time::Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let open = this.update(cx, |this: &mut Check, cx| {
                    if let Some(found) = answer.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        this.found(found, cx);
                    }
                    // Stop polling once the challenge widget is solved.
                    if this.solved {
                        return false;
                    }
                    // Waits a moment for the checkbox before falling back to the whole page.
                    if this.extension && !this.shown && (this.widget.is_some() || started.elapsed() > Duration::from_secs(2)) {
                        this.shown = true;
                        cx.notify();
                    }
                    if !in_flight.swap(true, Ordering::AcqRel) {
                        let answer = answer.clone();
                        let flag = in_flight.clone();
                        crate::webviews::read_page(&this.webview, WIDGET_JS, move |r| {
                            *answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(serde_json::from_str(&r).ok().flatten());
                            flag.store(false, Ordering::Release);
                        });
                    }
                    true
                });
                if !matches!(open, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn found(&mut self, found: Option<Vec<f32>>, cx: &mut Context<Self>) {
        // The page answers in its own pixels, before the zoom.
        let widget = found.as_deref().and_then(|f| <[f32; 4]>::try_from(f).ok()).map(|r| r.map(|v| v * ZOOM));
        // It drops out of the page while Cloudflare verifies, so the crop stays where it was.
        let widget = widget.or(self.widget);
        // No widget at all means the page is reloading, so a solved one stays solved.
        let solved = found.map_or(self.solved, |f| f.is_empty());
        if (widget, solved) == (self.widget, self.solved) {
            return;
        }
        #[cfg(not(target_os = "linux"))]
        if solved && !self.solved
            && let Some(crop) = &self.crop
        {
            crop.give_keys_back();
        }
        (self.widget, self.solved) = (widget, solved);
        cx.notify();
    }

    /// The checkbox to show on its own, if cropping works here.
    fn cropped(&self) -> Option<[f32; 4]> {
        #[cfg(not(target_os = "linux"))]
        self.crop.as_ref()?;
        self.widget
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_os = "linux"))]
        if self.extension {
            cx.defer(crate::webviews::cancel_shown);
            return;
        }
        let _ = self.root.update(cx, |r, cx| {
            r.check = None;
            cx.notify();
        });
    }

    /// Shows `frame` of the window, with the page's top left `offset` points above and left of it.
    fn place(&self, frame: [f32; 4], offset: (f32, f32), page: (f32, f32)) {
        let [x, y, w, h] = frame;
        #[cfg(not(target_os = "linux"))]
        if let Some(crop) = &self.crop {
            crop.place(&self.webview, frame, offset, page);
            return;
        }
        let _ = (w, h, offset);
        let _ = self.webview.set_bounds(bounds(x, y, page.0, page.1));
    }
}

/// The panel's rectangle, centred.
fn panel(viewport: Size<Pixels>) -> (f32, f32, f32, f32) {
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let w = f32::from(u(600.)).min(vw - f32::from(u(48.)));
    let h = f32::from(u(780.)).min(vh - f32::from(u(48.)));
    ((vw - w) / 2., (vh - h) / 2., w, h)
}

impl Render for Check {
    #[allow(refining_impl_trait)]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (x, y, w, h) = panel(crate::titlebar::viewport(window));
        let (left, top) = crate::titlebar::origin(window);
        let head = f32::from(u(56.));
        // Without a checkbox it still needs a window.
        #[cfg(target_os = "linux")]
        if !self.shown || self.solved || self.widget.is_some() {
            crate::webviews::native::hide_window(&self.webview);
        } else {
            let closed = self.closed.clone();
            crate::webviews::native::present(&self.webview, self.title, move || closed.store(true, Ordering::Relaxed));
        }
        let page = (w, h - head);
        let cropped = self.cropped();
        if self.shown && !self.solved {
            match cropped {
                Some([ax, ay, aw, ah]) => {
                    let view = crate::titlebar::viewport(window);
                    let box_x = left + (f32::from(view.width) - aw) / 2.;
                    let box_y = top + (f32::from(view.height) - ah) / 2.;
                    self.place([box_x.round(), box_y.round(), aw, ah], (ax, ay), page);
                    // Only a dim behind it, and a click there closes it.
                    let outside = div()
                        .id("check-outside")
                        .occlude()
                        .absolute()
                        .inset_0()
                        .bg(theme::scrim(0xCC))
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx)));
                    #[cfg(target_os = "linux")]
                    let outside = outside.child(self.drawn_widget((box_x.round(), box_y.round()), (left, top), [ax, ay, aw, ah], cx));
                    return outside.into_any_element();
                }
                None => self.place([left + x, top + y + head, w, h - head], (0., 0.), page),
            }
        } else {
            // Off to the side at full size so the page lays out normally.
            self.place([-10000., 0., w, h - head], (0., 0.), page);
            if !self.waiting || self.solved {
                return div().into_any_element();
            }
            return div()
                .id("check-pill")
                .occlude()
                .absolute()
                .bottom(u(if crate::update::pending(self.store.read(cx)).is_some() { 24. + 52. } else { 24. }))
                .right(u(24.))
                .h(u(40.))
                .pl(u(16.))
                .pr(u(5.))
                .gap(u(12.))
                .flex()
                .items_center()
                .rounded(u(20.))
                .bg(rgb(theme::surface()))
                .border_1()
                .border_color(rgb(theme::line()))
                .text_size(u(13.))
                .text_color(rgb(theme::muted()))
                .child(format!("Checking {}…", self.site))
                .child(small_button("check-show", "Show now", false).on_click(cx.listener(|this, _, _, cx| {
                    this.shown = true;
                    cx.notify();
                })))
                .into_any_element();
        }
        div()
            .id("check-scrim")
            .occlude()
            .absolute()
            .inset_0()
            .bg(theme::scrim(0x8C))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(w))
                    .h(px(h))
                    .flex()
                    .flex_col()
                    .bg(rgb(theme::surface()))
                    .border_1()
                    .border_color(rgb(theme::line()))
                    .rounded(u(12.))
                    .overflow_hidden()
                    .child(
                        div()
                            .h(px(head))
                            .flex_none()
                            .px(u(20.))
                            .flex()
                            .items_center()
                            .border_b_1()
                            .border_color(rgb(theme::rule()))
                            .child(div().flex_1().min_w_0().truncate().text_size(u(16.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(theme::text())).child(self.title))
                            .child(small_button("check-close", "Close", false).on_click(cx.listener(|this, _, _, cx| this.close(cx)))),
                    ),
            )
            .into_any_element()
    }
}

fn bounds(x: f32, y: f32, w: f32, h: f32) -> wry::Rect {
    wry::Rect {
        position: wry::dpi::LogicalPosition::new(f64::from(x), f64::from(y)).into(),
        size: wry::dpi::LogicalSize::new(f64::from(w), f64::from(h)).into(),
    }
}

fn collect_scoped_cookies(wv: &wry::WebView, target_url: &str, visited_urls: &[String]) -> Vec<wry::cookie::Cookie<'static>> {
    let mut query_urls: Vec<(String, String)> = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut add_url_and_base = |u: &str| {
        if let Some((scheme, host)) = url_scheme_and_host(u) {
            let base = registrable_domain(&host);
            if base == "cloudflare.com" {
                return;
            }
            let h_fmt = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.clone() };
            let exact = u.to_string();
            if seen_urls.insert(exact.clone()) {
                query_urls.push((exact, host.clone()));
            }
            let origin = format!("{scheme}://{h_fmt}/");
            if seen_urls.insert(origin.clone()) {
                query_urls.push((origin, host.clone()));
            }
            if !base.is_empty() && base != h_fmt {
                let base_url = format!("{scheme}://{base}/");
                if seen_urls.insert(base_url.clone()) {
                    query_urls.push((base_url, base));
                }
            }
        }
    };
    add_url_and_base(target_url);
    for u in visited_urls {
        add_url_and_base(u);
    }
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut out = Vec::new();
    for (u, fallback_host) in query_urls {
        if let Ok(list) = wv.cookies_for_url(&u) {
            for c in list {
                let dom = c
                    .domain()
                    .filter(|d| !d.trim().is_empty())
                    .unwrap_or(&fallback_host)
                    .trim()
                    .trim_start_matches('.')
                    .to_ascii_lowercase();
                let key = (c.name().to_string(), dom, c.path().unwrap_or("/").to_string());
                if seen.insert(key) {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn rect(s: Size<Pixels>) -> wry::Rect {
    bounds(0., 0., f32::from(s.width), f32::from(s.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_key_handles_ipv6_userinfo_and_case() {
        assert_eq!(host_key_from_url("https://User:Pw@Example.COM:443/manga"), "example.com");
        assert_eq!(host_key_from_url("http://[::1]:8080/test"), "[::1]");
        assert_eq!(host_key_from_url("https://site.org./"), "site.org");
    }

    #[test]
    fn per_host_locks_are_distinct_per_host_and_shared_for_same_host() {
        let a1 = host_lock("a.test");
        let a2 = host_lock("a.test");
        let b = host_lock("b.test");
        assert!(Arc::ptr_eq(&a1, &a2));
        assert!(!Arc::ptr_eq(&a1, &b));
    }

    #[test]
    fn site_cookie_filter_includes_sso_subdomains_and_groups_by_origin() {
        let c_main = wry::cookie::Cookie::build(("cf_clearance", "ok")).domain(".example.co.uk").path("/").secure(true).build();
        let c_sso = wry::cookie::Cookie::build(("session", "s1")).domain("auth.example.co.uk").path("/").secure(true).build();
        let c_other_uk = wry::cookie::Cookie::build(("track", "no")).domain("evil.co.uk").path("/").secure(true).build();
        let c_redir = wry::cookie::Cookie::build(("sso", "r1")).domain("login.partner.org").path("/").secure(true).build();
        let c_cf = wry::cookie::Cookie::build(("__cf_bm", "skip")).domain(".cloudflare.com").path("/").secure(true).build();
        let visited = vec!["https://www.example.co.uk/".into(), "https://login.partner.org/auth".into(), "https://challenges.cloudflare.com/".into()];
        let groups = filter_site_cookies(&[c_main, c_sso, c_other_uk, c_redir, c_cf], "https://www.example.co.uk/manga", &visited);
        let urls: Vec<&str> = groups.iter().map(|(u, _)| u.as_str()).collect();
        assert!(urls.contains(&"https://example.co.uk/"));
        assert!(urls.contains(&"https://auth.example.co.uk/"));
        assert!(urls.contains(&"https://login.partner.org/"));
        assert!(!urls.contains(&"https://evil.co.uk/"));
        assert!(!urls.contains(&"https://cloudflare.com/"));
    }
}
